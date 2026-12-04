use super::*;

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
