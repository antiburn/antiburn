use super::super::saved_work::retry_and_wake;
use super::*;
use std::{
    future::Future,
    os::unix::fs::PermissionsExt,
    task::{Context, Waker},
};
use tokio::sync::Notify;

fn interrupt_reserved_preparation(fixture: &mut Fixture, session: &str) -> QueueEntry {
    *fixture.service.change_source_on_reserve.lock().unwrap() =
        Some(fixture.root.join(format!("{session}.jsonl")));
    fixture.runner.next_reconcile = None;
    fixture.turn();
    let source = format!("{}/{session}", fixture.policy.roots[0].source_scope_id);
    let entry = fixture
        .host
        .spool()
        .unwrap()
        .entries()
        .unwrap()
        .into_iter()
        .find(|entry| entry.identity.source_id == source)
        .unwrap();
    assert_eq!(entry.state, CaptureState::Preparing);
    assert_eq!(entry.reservation_id.as_deref(), Some("reservation"));
    assert!(
        fixture
            .host
            .spool()
            .unwrap()
            .is_empty_preparation(&entry)
            .unwrap()
    );
    assert_eq!(saved_job(fixture, &entry).state, JobState::Interrupted);
    entry
}

fn saved_job(fixture: &Fixture, entry: &QueueEntry) -> Job {
    fixture
        .store
        .cloud_sync_job(&entry.identity.capture_id)
        .unwrap()
        .unwrap()
}

fn preparation_directory(fixture: &Fixture, entry: &QueueEntry) -> PathBuf {
    fixture
        ._directory
        .path()
        .join("cloud-capture-v1")
        .join(&entry.identity.capture_id)
}

/// Stop the worker after it saves the reservation reply and before it writes capture bytes.
fn stop_after_reservation(fixture: &mut Fixture) -> QueueEntry {
    let base = fixture._directory.path();
    *fixture.service.reserve_database.lock().unwrap() = Some(base.join("antiburn-debug.sqlite3"));
    let current = || {
        let requests = fixture.service.reserve_identities.lock().unwrap();
        let Some(identity) = requests.first() else {
            return true;
        };
        let record = base
            .join("cloud-capture-v1")
            .join(&identity.capture_id)
            .join("record.json");
        let entry: QueueEntry = serde_json::from_slice(&fs::read(record).unwrap()).unwrap();
        entry.reservation_id.is_none()
    };
    fixture
        .runner
        .turn(
            &fixture.store,
            &mut fixture.host,
            &mut fixture.engine,
            &current,
            (&|| true, None),
            &mut fixture.cache,
        )
        .unwrap();
    let spool = fixture.host.spool().unwrap();
    let entry = spool.entries().unwrap().remove(0);
    assert_eq!(entry.reservation_id.as_deref(), Some("reservation"));
    assert!(entry.reservation_request.is_some());
    assert!(spool.is_empty_preparation(&entry).unwrap());
    assert_eq!(saved_job(fixture, &entry).state, JobState::Pending);
    entry
}

#[test]
fn oversized_capture_releases_its_only_spool_slot_after_cancellation() {
    const CAPACITY: usize = 256 * 1024;
    const RECORD_BYTES: usize = 32 * 1024;
    let mut fixture = Fixture::new(CAPS_SMALL, 0);
    fixture
        .host
        .configure_limits(antiburn_cloud_capture::Limits {
            source_bytes: CAPACITY as u64,
            capture_bytes: CAPACITY as u64,
            queue_entries: 1,
            ..Default::default()
        })
        .unwrap();
    let path = fixture.root.join("session.jsonl");
    let record = fs::read_to_string(&path).unwrap();
    let line = record.trim_end();
    let mut transcript = String::new();
    for index in 0..(CAPACITY / RECORD_BYTES) {
        // The transcript fits by one byte. Its generated metadata exceeds the cap.
        let length = RECORD_BYTES - usize::from(index == 0);
        transcript.push_str(line);
        transcript.push_str(&" ".repeat(length - line.len() - 1));
        transcript.push('\n');
    }
    assert_eq!(transcript.len(), CAPACITY - 1);
    fs::write(path, transcript).unwrap();
    write_source(
        &fixture.root,
        &fixture.project,
        "z-ready",
        "unrelated session",
    );

    fixture.turn();
    let entry = fixture.host.spool().unwrap().entries().unwrap().remove(0);
    assert!(entry.identity.source_id.ends_with("/session"));
    assert_eq!(
        saved_job(&fixture, &entry).state,
        JobState::CancellingPreparation
    );
    assert!(
        fixture
            .host
            .spool()
            .unwrap()
            .is_empty_preparation(&entry)
            .unwrap()
    );
    assert!(fixture.service.cancellations.lock().unwrap().ids.is_empty());

    fixture.turn();
    assert_eq!(
        fixture.service.cancellations.lock().unwrap().ids.as_slice(),
        std::slice::from_ref(&entry.identity.capture_id)
    );
    assert_eq!(saved_job(&fixture, &entry).state, JobState::Abandoned);
    assert!(
        fixture
            .host
            .spool()
            .unwrap()
            .is_absent(&entry.identity)
            .unwrap()
    );
    fixture.accept_first();
    fixture.runner.next_reconcile = None;
    fixture.turn();
    {
        let sent = fixture.service.reserve_identities.lock().unwrap();
        assert_eq!(sent.len(), 2);
        assert!(sent[1].source_id.ends_with("/z-ready"));
    }

    write_source(
        &fixture.root,
        &fixture.project,
        "session",
        "smaller version",
    );
    fixture.runner.next_reconcile = None;
    fixture.accept_count(2);
}

#[test]
fn pending_reserved_preparation_resumes_its_exact_request_after_restart() {
    for explicit_retry in [false, true] {
        let mut fixture = Fixture::new(READY, 0);
        let saved = stop_after_reservation(&mut fixture);
        fixture.restart_scheduler();
        if explicit_retry {
            let status = fixture.published_status();
            assert_eq!(status.automatic_recovery_count, Some(1));
            assert!(!status.retry_available);
            let retried = retry_saved_jobs(
                &fixture.store,
                fixture.host.spool().unwrap(),
                &fixture.policy,
                &|| true,
            )
            .unwrap();
            assert_eq!(
                retried.capture_ids,
                BTreeSet::from([saved.identity.capture_id.clone()])
            );
            assert_eq!(
                saved_job(&fixture, &saved).state,
                JobState::WaitingForReservation
            );
        }
        fixture.turn();
        let captured = fixture.host.spool().unwrap().entries().unwrap().remove(0);
        assert_eq!(captured.state, CaptureState::Queued);
        assert_eq!(captured.identity, saved.identity);
        assert_eq!(captured.reservation_id, saved.reservation_id);
        assert_eq!(captured.reservation_request, saved.reservation_request);
        fixture.accept_first();
        assert_eq!(saved_job(&fixture, &saved).state, JobState::Accepted);
        assert_eq!(
            *fixture.service.reserve_identities.lock().unwrap(),
            vec![saved.identity; 2]
        );
        assert!(fixture.service.cancellations.lock().unwrap().ids.is_empty());
    }
}

#[test]
fn pending_reserved_preparation_keeps_its_id_when_the_source_changes() {
    let mut fixture = Fixture::new(READY, 0);
    let saved = stop_after_reservation(&mut fixture);
    write_source(
        &fixture.root,
        &fixture.project,
        "session",
        "new version after the crash",
    );
    fixture.restart_scheduler();
    fixture.turn();
    assert_eq!(saved_job(&fixture, &saved).state, JobState::Interrupted);
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
    assert!(fixture.service.cancellations.lock().unwrap().ids.is_empty());
    assert_eq!(
        fixture.host.spool().unwrap().entries().unwrap(),
        vec![saved.clone()]
    );
    retry_preparation(&mut fixture, &saved);
}

#[test]
fn pending_reserved_preparation_cannot_retry_without_folder_or_empty_directory_proof() {
    for staged in [false, true] {
        let mut fixture = Fixture::new(READY, 0);
        let saved = stop_after_reservation(&mut fixture);
        let id = &saved.identity.capture_id;
        let directory = fixture._directory.path().join("cloud-capture-v1").join(id);
        if staged {
            fs::copy(directory.join("record.json"), directory.join("record.next")).unwrap();
        } else {
            fixture
                .store
                .lock()
                .execute(
                    "UPDATE cloud_sync_job SET record_json=json_remove(record_json,'$.recorded_project_paths')
                     WHERE capture_id=?1",
                    [id],
                )
                .unwrap();
        }
        let files = saved_files(&directory);
        let requests = fixture.service.requests.load(Ordering::Acquire);
        fixture.restart_scheduler();
        fixture.turn();
        assert_eq!(
            saved_job(&fixture, &saved).state,
            if staged {
                JobState::Interrupted
            } else {
                JobState::Fenced
            }
        );
        assert_eq!(fixture.service.requests.load(Ordering::Acquire), requests);
        assert_eq!(saved_files(&directory), files);
    }
}

fn retry_preparation(fixture: &mut Fixture, entry: &QueueEntry) {
    assert_eq!(
        retry_saved_jobs(
            &fixture.store,
            fixture.host.spool().unwrap(),
            &fixture.policy,
            &|| true,
        )
        .unwrap()
        .capture_ids,
        BTreeSet::from([entry.identity.capture_id.clone()])
    );
    assert_eq!(
        saved_job(fixture, entry).state,
        JobState::CancellingPreparation
    );
}

#[test]
fn reserved_preparation_retries_after_restart_and_keeps_the_accepted_receipt() {
    let mut fixture = Fixture::new(READY, 0);
    fixture.accept_first();
    let source_id = format!("{}/session", fixture.policy.roots[0].source_scope_id);
    let accepted = fixture
        .store
        .cloud_sync_source("account", "personal", &fixture.service.origin, &source_id)
        .unwrap()
        .unwrap();
    write_source(
        &fixture.root,
        &fixture.project,
        "session",
        "changed version",
    );
    let old = interrupt_reserved_preparation(&mut fixture, "session");
    let manual = fixture.published_status();
    assert!(manual.retry_available);
    assert_eq!(manual.interrupted_count, 1);
    assert_eq!(manual.recovery_required_count, 0);
    assert_eq!(manual.automatic_recovery_count, Some(0));

    fixture.turn();
    assert!(fixture.service.cancellations.lock().unwrap().ids.is_empty());
    retry_preparation(&mut fixture, &old);
    retry_preparation(&mut fixture, &old);
    let scheduled = fixture.published_status();
    assert!(!scheduled.retry_available);
    assert_eq!(scheduled.automatic_recovery_count, Some(1));

    fixture.restart_scheduler();
    assert_eq!(
        saved_job(&fixture, &old).state,
        JobState::CancellingPreparation
    );
    fixture.turn();
    assert_eq!(saved_job(&fixture, &old).state, JobState::Abandoned);
    assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
    assert_eq!(
        fixture.service.cancellations.lock().unwrap().ids.as_slice(),
        std::slice::from_ref(&old.identity.capture_id)
    );
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 2);

    fixture.turn();
    let replacement = fixture.host.spool().unwrap().entries().unwrap().remove(0);
    assert_ne!(replacement.identity.capture_id, old.identity.capture_id);
    assert_eq!(replacement.identity.source_id, old.identity.source_id);
    assert_eq!(replacement.state, CaptureState::Queued);
    assert_eq!(
        fixture
            .store
            .cloud_sync_source("account", "personal", &fixture.service.origin, &source_id)
            .unwrap(),
        Some(accepted)
    );
}

#[test]
fn reserved_preparation_keeps_unconfirmed_cancellation_and_allows_other_uploads() {
    let mut fixture = Fixture::new(READY, 0);
    let old = interrupt_reserved_preparation(&mut fixture, "session");
    let path = fixture
        ._directory
        .path()
        .join("cloud-capture-v1")
        .join(&old.identity.capture_id);
    let original = saved_files(&path);

    // Only 204 proves cancellation. A 409 can mean that Cloud accepted the capture.
    for status in [200, 202, 404, 409] {
        fixture.service.cancellations.lock().unwrap().status = Some(status);
        retry_preparation(&mut fixture, &old);
        fixture.turn();
        assert_eq!(saved_job(&fixture, &old).state, JobState::Interrupted);
        assert_eq!(saved_files(&path), original);
        assert_eq!(fixture.published_status().automatic_recovery_count, Some(0));
    }
    write_source(&fixture.root, &fixture.project, "second", "healthy upload");
    fixture.runner.next_reconcile = None;
    fixture.accept_first();
    assert_eq!(fixture.service.cancellations.lock().unwrap().ids.len(), 4);
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 2);
    assert_eq!(saved_files(&path), original);
    assert_eq!(saved_job(&fixture, &old).state, JobState::Interrupted);
}

#[test]
fn reserved_preparation_denial_defers_only_the_denied_destination() {
    let mut fixture = Fixture::new(READY, 0);
    let first = interrupt_reserved_preparation(&mut fixture, "session");
    write_source(&fixture.root, &fixture.project, "second", "another upload");
    let second = interrupt_reserved_preparation(&mut fixture, "second");
    let scheduled = retry_saved_jobs(
        &fixture.store,
        fixture.host.spool().unwrap(),
        &fixture.policy,
        &|| true,
    )
    .unwrap();
    assert_eq!(
        scheduled.capture_ids,
        BTreeSet::from([
            first.identity.capture_id.clone(),
            second.identity.capture_id.clone()
        ])
    );

    fixture.sign_in_again();
    fixture.service.cancellations.lock().unwrap().status = Some(403);
    let started = Instant::now();
    fixture.turn();
    let deadline = fixture.runner.route_denied_until.unwrap();
    assert!(deadline >= started + Duration::from_secs(90));
    assert!(deadline <= Instant::now() + Duration::from_secs(90));
    let status = fixture.published_status();
    assert_eq!(status.status, State::RouteDenied);
    assert!(status.retry_available);
    assert_eq!(status.automatic_recovery_count, Some(0));
    assert!(fixture.engine.session().is_some());

    write_source(&fixture.root, &fixture.project, "third", "healthy upload");
    fixture.runner.next_reconcile = None;
    let requests = fixture.service.requests.load(Ordering::Acquire);
    fixture.turn();
    fixture.turn();
    assert_eq!(fixture.service.requests.load(Ordering::Acquire), requests);
    assert_eq!(fixture.runner.route_denied_until, Some(deadline));
    let entries = fixture.host.spool().unwrap().entries().unwrap();
    for entry in [&first, &second] {
        assert!(entries.contains(entry));
        assert_eq!(
            saved_job(&fixture, entry).state,
            JobState::CancellingPreparation
        );
    }

    fixture.authority.other_team.store(true, Ordering::Release);
    fixture
        .store
        .save_cloud_sync_policy_for_membership(
            (
                "account",
                "team",
                &fixture.service.origin,
                &fixture.service.origin,
                Some(("membership-0", "Team")),
            ),
            &[SourceSelection {
                source_kind: SourceKind::ClaudeJsonl,
                path: fixture.root.to_str().unwrap().into(),
            }],
            &fixture.policy.projects,
            &BTreeMap::new(),
            || true,
        )
        .unwrap();
    let personal = std::mem::replace(
        &mut fixture.runner,
        Runner {
            team: Some(("team".into(), "membership-0".into())),
            ..Runner::default()
        },
    );
    fixture.turn();
    assert!(
        fixture
            .host
            .spool()
            .unwrap()
            .entries()
            .unwrap()
            .iter()
            .any(|entry| entry.identity.destination_id == "team"
                && entry.state == CaptureState::Queued)
    );

    fixture.runner = personal;
    fixture.service.cancellations.lock().unwrap().status = None;
    fixture.runner.route_denied_until = Some(Instant::now());
    fixture.turn();
    fixture.turn();
    assert_eq!(
        fixture.service.cancellations.lock().unwrap().ids,
        [
            first.identity.capture_id.clone(),
            first.identity.capture_id.clone(),
            second.identity.capture_id.clone()
        ]
    );
    assert_eq!(saved_job(&fixture, &first).state, JobState::Abandoned);
    assert_eq!(saved_job(&fixture, &second).state, JobState::Abandoned);
}

#[test]
fn reserved_preparation_replays_confirmation_after_upload_authority_changes() {
    let mut fixture = Fixture::new(READY, 0);
    let old = interrupt_reserved_preparation(&mut fixture, "session");
    retry_preparation(&mut fixture, &old);
    fixture.service.cancellations.lock().unwrap().fence_on_reply =
        Some(fixture.content_generation.clone());
    fixture.turn();
    assert_eq!(
        saved_job(&fixture, &old).state,
        JobState::CancellingPreparation
    );
    assert_eq!(
        fixture.host.spool().unwrap().entries().unwrap(),
        vec![old.clone()]
    );

    fixture
        .store
        .set_cloud_device_upload_enabled(false)
        .unwrap();
    fixture.restart_scheduler();
    fixture.turn();
    assert_eq!(fixture.service.cancellations.lock().unwrap().ids.len(), 1);
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
    assert_eq!(
        saved_job(&fixture, &old).state,
        JobState::CancellingPreparation
    );

    fixture.store.set_cloud_device_upload_enabled(true).unwrap();
    fixture.turn();
    assert_eq!(
        fixture.service.cancellations.lock().unwrap().ids,
        [
            old.identity.capture_id.clone(),
            old.identity.capture_id.clone()
        ]
    );
    assert_eq!(saved_job(&fixture, &old).state, JobState::Abandoned);
    assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
}

#[test]
fn reserved_preparation_keeps_its_team_binding_when_membership_changes() {
    let mut fixture = Fixture::for_workspace(
        READY,
        0,
        Workspace {
            id: "team".into(),
            name: "Team".into(),
            kind: WorkspaceKind::Team,
        },
    );
    let old = interrupt_reserved_preparation(&mut fixture, "session");
    retry_preparation(&mut fixture, &old);
    fixture.authority.membership.fetch_add(1, Ordering::AcqRel);
    fixture.turn();

    let status = fixture.published_status();
    assert!(!status.retry_available);
    assert!(fixture.service.cancellations.lock().unwrap().ids.is_empty());
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
    assert_eq!(
        saved_job(&fixture, &old).state,
        JobState::CancellingPreparation
    );
    assert_eq!(fixture.host.spool().unwrap().entries().unwrap(), vec![old]);
}

#[test]
fn missing_reserved_preparation_needs_saved_confirmation_to_finish_after_restart() {
    let mut fixture = Fixture::new(READY, 0);
    let old = interrupt_reserved_preparation(&mut fixture, "session");
    retry_preparation(&mut fixture, &old);
    let base = fixture._directory.path();
    let path = base.join("cloud-capture-v1").join(&old.identity.capture_id);
    let detached = base.join("saved-preparation");
    fs::rename(&path, &detached).unwrap();
    fixture.restart_scheduler();
    fixture.turn();
    assert_eq!(
        saved_job(&fixture, &old).state,
        JobState::CancellingPreparation
    );
    let held = fixture.published_status();
    assert!(!held.retry_available);
    assert_eq!(held.automatic_recovery_count, Some(0));
    assert_eq!(held.recovery_required_count, 1);
    assert!(fixture.service.cancellations.lock().unwrap().ids.is_empty());
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);

    // Simulate exit after HTTP 204 and local release, before the host retires the ID.
    fs::rename(&detached, &path).unwrap();
    upload::HttpTransport::new(
        &mut fixture.engine,
        &|| true,
        &|| true,
        &fixture.service.origin,
        None,
    )
    .cancel_preparation(&old.identity, old.reservation_id.as_deref().unwrap())
    .unwrap();
    let job = saved_job(&fixture, &old);
    fixture
        .store
        .set_cloud_sync_job_state(&job, JobState::CancellationConfirmed)
        .unwrap();
    fixture
        .host
        .spool()
        .unwrap()
        .cancel_empty_preparation(&old)
        .unwrap();
    fixture.restart_scheduler();
    fixture.turn();
    assert_eq!(saved_job(&fixture, &old).state, JobState::Abandoned);
    assert_eq!(fixture.service.cancellations.lock().unwrap().ids.len(), 1);
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
}

#[test]
fn confirmed_cancellation_retries_a_validated_delete_marker_with_the_spool_open() {
    let mut fixture = Fixture::new(READY, 0);
    let saved = interrupt_reserved_preparation(&mut fixture, "session");
    retry_preparation(&mut fixture, &saved);
    let job = saved_job(&fixture, &saved);
    fixture
        .store
        .set_cloud_sync_job_state(&job, JobState::CancellationConfirmed)
        .unwrap();

    // Model a filesystem failure after the spool renames the confirmed preparation.
    let directory = preparation_directory(&fixture, &saved);
    let marker = directory.with_file_name(format!(".delete-{}", saved.identity.capture_id));
    fs::rename(directory, &marker).unwrap();
    fs::set_permissions(&marker, fs::Permissions::from_mode(0o500)).unwrap();
    let files = saved_files(&marker);
    fixture.turn();
    assert_eq!(
        saved_job(&fixture, &saved).state,
        JobState::CancellationConfirmed
    );
    assert!(
        !fixture
            .host
            .spool()
            .unwrap()
            .is_absent(&saved.identity)
            .unwrap()
    );
    assert_eq!(saved_files(&marker), files);

    fs::set_permissions(&marker, fs::Permissions::from_mode(0o700)).unwrap();
    fixture.turn();
    assert_eq!(saved_job(&fixture, &saved).state, JobState::Abandoned);
    assert!(
        fixture
            .host
            .spool()
            .unwrap()
            .is_absent(&saved.identity)
            .unwrap()
    );
    assert!(fixture.service.cancellations.lock().unwrap().ids.is_empty());
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
}

#[test]
fn suppressed_reservation_keeps_its_cleanup_intent_when_storage_recovers() {
    let mut fixture = Fixture::new(RESERVE_OFFLINE, 0);
    fixture.turn();
    let saved = fixture.host.spool().unwrap().entries().unwrap().remove(0);
    assert!(saved.can_replay_reservation());
    let job = saved_job(&fixture, &saved);
    fixture
        .store
        .defer_cloud_sync_reservation_replay(&job, now())
        .unwrap();
    let job = saved_job(&fixture, &saved);
    let directory = preparation_directory(&fixture, &saved);
    let files = saved_files(&directory);
    fixture.service.mode.store(SUPPRESSED, Ordering::Release);
    let reserves = fixture.service.reserves.clone();
    let current = || {
        if reserves.load(Ordering::Acquire) == 2 {
            fs::set_permissions(&directory, fs::Permissions::from_mode(0o500)).unwrap();
        }
        true
    };
    fixture
        .runner
        .replay_waiting_reservation(
            &fixture.store,
            fixture.host.spool().unwrap(),
            &job,
            &mut fixture.engine,
            (&|| true, &current),
        )
        .unwrap();
    assert_eq!(saved_job(&fixture, &saved).state, JobState::Suppressed);
    assert_eq!(saved_files(&directory), files);

    fs::set_permissions(&directory, fs::Permissions::from_mode(0o700)).unwrap();
    fixture.restart_scheduler();
    fixture
        .store
        .set_cloud_device_upload_enabled(false)
        .unwrap();
    fixture.turn();
    assert!(
        fixture
            .host
            .spool()
            .unwrap()
            .is_absent(&saved.identity)
            .unwrap()
    );
    assert_eq!(reserves.load(Ordering::Acquire), 2);
    assert_eq!(saved_job(&fixture, &saved).state, JobState::Suppressed);
}

fn cancelled_record(entry: &QueueEntry) -> Vec<u8> {
    let mut cancelled = entry.clone();
    cancelled.state = CaptureState::Cancelled;
    serde_json::to_vec(&cancelled).unwrap()
}

fn write_private_file(path: &Path, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
    fs::set_permissions(path, fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn paused_worker_finishes_interrupted_cancellation_for_a_suppressed_preparation() {
    for short_write in [false, true] {
        let mut fixture = Fixture::new(RESERVE_OFFLINE, 0);
        fixture.turn();
        let saved = fixture.host.spool().unwrap().entries().unwrap().remove(0);
        assert!(saved.can_replay_reservation());
        fixture
            .store
            .suppress_cloud_sync(&saved_job(&fixture, &saved))
            .unwrap();
        let path = preparation_directory(&fixture, &saved);
        let mut cancelled = cancelled_record(&saved);
        if short_write {
            cancelled.truncate(cancelled.len() - 8);
        }
        // Model a short write or failed sync before the record replacement.
        write_private_file(&path.join("record.next"), &cancelled);
        fixture
            .store
            .set_cloud_device_upload_enabled(false)
            .unwrap();
        fixture.restart_scheduler();
        assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
        assert_eq!(fs::read(path.join("record.next")).unwrap(), cancelled);

        let requests = fixture.service.requests.load(Ordering::Acquire);
        fixture.turn();
        assert!(
            fixture
                .host
                .spool()
                .unwrap()
                .is_absent(&saved.identity)
                .unwrap()
        );
        assert_eq!(fixture.service.requests.load(Ordering::Acquire), requests);
        assert_eq!(saved_job(&fixture, &saved).state, JobState::Suppressed);
    }
}

#[test]
fn paused_worker_keeps_unproved_or_nonempty_interrupted_cancellations() {
    enum Case {
        NoSuppression,
        OtherIdentity,
        OtherReservation,
        UnverifiedPrefix,
        StagedChunk,
    }
    for case in [
        Case::NoSuppression,
        Case::OtherIdentity,
        Case::OtherReservation,
        Case::UnverifiedPrefix,
        Case::StagedChunk,
    ] {
        let mut fixture = Fixture::new(READY, 0);
        let saved = interrupt_reserved_preparation(&mut fixture, "session");
        if !matches!(case, Case::NoSuppression) {
            fixture
                .store
                .suppress_cloud_sync(&saved_job(&fixture, &saved))
                .unwrap();
        }
        let path = preparation_directory(&fixture, &saved);
        let mut cancelled = cancelled_record(&saved);
        match case {
            Case::OtherIdentity => {
                let mut other = saved.clone();
                other.identity.account_id = "other-account".into();
                cancelled = cancelled_record(&other);
            }
            Case::OtherReservation => {
                let mut other = saved.clone();
                other.reservation_id = Some("other-reservation".into());
                cancelled = cancelled_record(&other);
            }
            Case::UnverifiedPrefix => cancelled.truncate(12),
            Case::StagedChunk => {
                write_private_file(&path.join("chunk-transcript-00000.gz"), b"synthetic bytes");
            }
            Case::NoSuppression => {}
        }
        write_private_file(&path.join("record.next"), &cancelled);
        let files = saved_files(&path);
        fixture
            .store
            .set_cloud_device_upload_enabled(false)
            .unwrap();
        fixture.restart_scheduler();

        let requests = fixture.service.requests.load(Ordering::Acquire);
        fixture.turn();
        assert_eq!(saved_files(&path), files);
        assert_eq!(fixture.service.requests.load(Ordering::Acquire), requests);
    }
}

#[test]
fn explicit_retry_reports_a_preparation_read_error_and_advances_other_jobs() {
    for retry_other in [false, true] {
        let mut fixture = Fixture::new(READY, 0);
        let unreadable = interrupt_reserved_preparation(&mut fixture, "session");
        let other = retry_other.then(|| {
            write_source(
                &fixture.root,
                &fixture.project,
                "second",
                "healthy preparation",
            );
            interrupt_reserved_preparation(&mut fixture, "second")
        });
        let record = preparation_directory(&fixture, &unreadable).join("record.json");
        let bytes = fs::read(&record).unwrap();
        let current = || {
            // Reject this record on the second read, after inventory succeeds.
            fs::set_permissions(&record, fs::Permissions::from_mode(0o644)).unwrap();
            true
        };
        let result = retry_saved_jobs(
            &fixture.store,
            fixture.host.spool().unwrap(),
            &fixture.policy,
            &current,
        );
        let problem = if let Some(other) = other {
            let retried = result.unwrap();
            assert_eq!(
                retried.capture_ids,
                BTreeSet::from([other.identity.capture_id.clone()])
            );
            assert_eq!(
                saved_job(&fixture, &other).state,
                JobState::CancellingPreparation
            );
            retried.error.unwrap()
        } else {
            result.unwrap_err()
        };
        assert!(problem.contains("Could not verify one or more saved capture preparations"));
        assert_eq!(
            saved_job(&fixture, &unreadable).state,
            JobState::Interrupted
        );
        assert_eq!(fs::read(record).unwrap(), bytes);
    }
}

#[test]
fn explicit_retry_wakes_earlier_work_after_a_codex_exclusion_write_fails() {
    let mut fixture = Fixture::new(CODEX_AND_PI, 0);
    let root = fixture.select_codex();
    let [earlier, later] = [
        (CODEX_PARENT, JobState::Interrupted),
        (CODEX_CHILD, JobState::CodexEligibilityUnverified),
    ]
    .map(|(id, state)| {
        write_codex_rollout(&root, &fixture.project, id, "cli".into());
        let identity = fixture.stage_legacy_codex(&root, id).identity;
        let job = fixture
            .store
            .cloud_sync_job(&identity.capture_id)
            .unwrap()
            .unwrap();
        fixture.store.set_cloud_sync_job_state(&job, state).unwrap();
        identity.capture_id
    });
    let database = root.parent().unwrap().join("state_5.sqlite");
    create_codex_state(&database)
        .execute("INSERT INTO threads VALUES (?1, 'cli')", [CODEX_PARENT])
        .unwrap();
    exclude_codex_child(&database);
    fixture
        .store
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_retry_exclusion BEFORE UPDATE ON cloud_sync_job
         WHEN json_extract(NEW.record_json,'$.state')='codex_excluded'
         BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
        )
        .unwrap();

    let deadline = Instant::now() + Duration::from_secs(300);
    for id in [&earlier, &later] {
        fixture
            .runner
            .retry_deadlines
            .insert(id.clone(), (deadline, upload::Failure::Offline));
    }
    let entries = fixture.host.spool().unwrap().entries().unwrap();
    let wake = Notify::new();
    let retried = retry_and_wake(
        &fixture.store,
        fixture.host.spool().unwrap(),
        &fixture.policy,
        &|| true,
        &wake,
    )
    .unwrap();
    assert_eq!(retried.capture_ids, BTreeSet::from([earlier.clone()]));
    assert!(retried.excluded_sources.is_empty());
    assert_eq!(
        retried.error.as_deref(),
        Some("Could not save Codex capture eligibility.")
    );
    assert!(
        std::pin::pin!(wake.notified())
            .poll(&mut Context::from_waker(Waker::noop()))
            .is_ready()
    );

    let grant_id = fixture.engine.session().unwrap().grant_id.clone();
    fixture
        .runner
        .retry_status(&retried, &grant_id, |state, runner| {
            status_for_destination(
                &fixture.store,
                &mut fixture.host,
                &fixture.engine,
                state,
                None,
                runner,
            )
        })
        .unwrap();
    assert!(!fixture.runner.retry_deadlines.contains_key(&earlier));
    assert_eq!(fixture.runner.retry_deadlines[&later].0, deadline);
    assert_eq!(fixture.host.spool().unwrap().entries().unwrap(), entries);
    fixture.accept_first();
    for (id, state) in [
        (earlier, JobState::Accepted),
        (later, JobState::CodexEligibilityUnverified),
    ] {
        assert_eq!(
            fixture.store.cloud_sync_job(&id).unwrap().unwrap().state,
            state
        );
    }
}

#[test]
fn explicit_retry_keeps_recovery_intent_when_retiring_the_id_fails() {
    let mut fixture = Fixture::new(RESERVE_OFFLINE, 0);
    fixture.turn();
    make_legacy_empty_preparation(&mut fixture);
    let saved = fixture.host.spool().unwrap().entries().unwrap().remove(0);
    fixture
        .store
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_retry_retirement BEFORE UPDATE ON cloud_sync_job
         WHEN json_extract(NEW.record_json,'$.state')='abandoned'
         BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
        )
        .unwrap();

    let retried = retry_saved_jobs(
        &fixture.store,
        fixture.host.spool().unwrap(),
        &fixture.policy,
        &|| true,
    )
    .unwrap();
    assert_eq!(
        retried.capture_ids,
        BTreeSet::from([saved.identity.capture_id.clone()])
    );
    assert_eq!(
        retried.error.as_deref(),
        Some("Could not finish capture recovery. Retry again.")
    );
    assert_eq!(saved_job(&fixture, &saved).state, JobState::Recovering);
    assert!(
        fixture
            .host
            .spool()
            .unwrap()
            .is_absent(&saved.identity)
            .unwrap()
    );

    fixture
        .store
        .lock()
        .execute_batch("DROP TRIGGER reject_retry_retirement")
        .unwrap();
    fixture.turn();
    assert_eq!(saved_job(&fixture, &saved).state, JobState::Abandoned);
}

#[test]
fn reservation_restore_skips_an_unreadable_preparation_and_keeps_its_saved_retry() {
    let mut fixture = Fixture::new(RESERVE_OFFLINE, 0);
    fixture.turn();
    let unreadable = fixture.host.spool().unwrap().entries().unwrap().remove(0);
    fixture
        .store
        .defer_cloud_sync_reservation_replay(&saved_job(&fixture, &unreadable), now() + 300)
        .unwrap();
    let waiting = saved_job(&fixture, &unreadable);

    write_source(&fixture.root, &fixture.project, "second", "healthy source");
    fixture.runner.next_reconcile = None;
    fixture.turn();
    let spool = fixture.host.spool().unwrap();
    let entries = spool.entries().unwrap();
    let other = entries.iter().find(|entry| **entry != unreadable).unwrap();
    fixture
        .store
        .set_cloud_sync_job_state(&saved_job(&fixture, other), JobState::Pending)
        .unwrap();
    let record = preparation_directory(&fixture, &unreadable).join("record.json");
    let moved = fixture._directory.path().join("saved-record.json");
    fs::rename(&record, &moved).unwrap();

    let mut jobs = vec![waiting.clone(), saved_job(&fixture, other)];
    let unverified = restore_jobs(
        &fixture.store,
        fixture.host.spool().unwrap(),
        &mut jobs,
        &entries,
    )
    .unwrap();
    assert_eq!(
        unverified,
        BTreeSet::from([waiting.identity.source_id.clone()])
    );
    assert_eq!(saved_job(&fixture, &unreadable), waiting);
    assert_eq!(jobs, vec![saved_job(&fixture, other)]);
    assert_eq!(jobs[0].state, JobState::WaitingForReservation);

    fs::rename(moved, record).unwrap();
    fixture.service.mode.store(READY, Ordering::Release);
    fixture.turn();
    let requests = fixture.service.reserve_identities.lock().unwrap();
    assert_eq!(requests.len(), 3);
    assert_eq!(requests[2], other.identity);
}
