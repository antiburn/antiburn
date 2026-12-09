use super::*;
use std::time::{Duration, SystemTime};

#[test]
fn alternating_provisional_receipts_yield_without_an_unbounded_resume_loop() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "alternating-receipts");
    let mut transport = FakeTransport {
        keep_only_latest_receipt: true,
        ..FakeTransport::default()
    };
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let entry = queue.resume(&id, &mut transport).unwrap();
    assert_eq!(entry.state, CaptureState::Queued);
    assert_eq!(
        transport.uploaded.len(),
        entry.upload_plan.as_ref().unwrap().chunks.len() + 1
    );
    assert_eq!(transport.complete_calls, 0);
    assert_eq!(transport.reserve_calls, 1);
}

#[test]
fn missing_confirmation_after_a_successful_part_is_transient_and_keeps_bytes() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "missing-confirmation");
    let mut transport = FakeTransport {
        lose_latest_receipt: true,
        ..FakeTransport::default()
    };
    let saved = queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let directory = temp.path().join("spool/missing-confirmation");
    let before = saved_chunks(&directory, saved.manifest.as_ref().unwrap());
    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::Transport(TransportError::Offline))
    ));
    assert_eq!(
        saved_chunks(&directory, saved.manifest.as_ref().unwrap()),
        before
    );
    assert_eq!(queue.entries().unwrap()[0].identity, id);
    assert_eq!(transport.reserve_calls, 1);
}

#[test]
fn expired_parts_refill_the_same_capture_after_finalization_and_restart() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "expired-parts");
    let mut transport = FakeTransport::default();
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let awaiting = queue.resume(&id, &mut transport).unwrap();
    assert_eq!(awaiting.state, CaptureState::AwaitingIntegrity);
    assert!(awaiting.completion_submitted);
    let directory = temp.path().join("spool/expired-parts");
    let before = saved_chunks(&directory, awaiting.manifest.as_ref().unwrap());
    transport.confirmed.clear();
    drop(queue);
    let mut queue = spool(&temp);
    let step = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(step.entry.identity, id);
    assert_eq!(step.entry.state, CaptureState::Queued);
    assert!(!step.entry.completion_submitted);
    assert_eq!(step.entry.manifest, awaiting.manifest);
    assert_eq!(step.entry.upload_plan, awaiting.upload_plan);
    assert_eq!(
        saved_chunks(&directory, step.entry.manifest.as_ref().unwrap()),
        before
    );
    assert_eq!(
        queue.resume(&id, &mut transport).unwrap().state,
        CaptureState::AwaitingIntegrity
    );
    assert_eq!(transport.complete_calls, 2);
    assert_eq!(transport.reserve_calls, 1);
    assert_eq!(transport.negotiate_calls, 1);
    transport.accepted = true;
    assert_eq!(
        queue.resume_step(&id, &mut transport).unwrap().entry.state,
        CaptureState::Accepted
    );
}
use std::os::unix::fs::MetadataExt;

#[test]
fn saved_plan_survives_restart_without_repeating_negotiation() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "saved-plan");
    let mut transport = FakeTransport::default();
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let first = queue.resume_step(&id, &mut transport).unwrap();
    let plan = first.entry.upload_plan.unwrap();
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.status_calls, 2);
    assert_eq!(transport.uploaded.len(), 1);
    drop(queue);

    let mut queue = spool(&temp);
    transport.bad_hash = true;
    transport.reuse_stream = Some("capture-metadata".into());
    let second = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(second.entry.upload_plan.as_ref(), Some(&plan));
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.status_calls, 4);
    assert_eq!(transport.uploaded.len(), 2);
    assert_eq!(transport.complete_calls, 0);

    transport.accept_on_complete = true;
    let accepted = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(accepted.entry.state, CaptureState::Accepted);
    assert_eq!(accepted.entry.upload_plan.as_ref(), Some(&plan));
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.status_calls, 6);
    assert_eq!(transport.complete_calls, 1);
}

#[test]
fn lost_negotiation_response_retries_only_until_the_plan_is_durable() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "lost-negotiation");
    let mut transport = FakeTransport {
        fail_negotiate_after_registration: true,
        ..FakeTransport::default()
    };
    let entry = queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let directory = temp.path().join("spool/lost-negotiation");
    let manifest = entry.manifest.unwrap();
    let chunks = saved_chunks(&directory, &manifest);
    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::Transport(TransportError::Offline))
    ));
    assert_eq!(transport.manifest.as_ref(), Some(&manifest));
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.status_calls, 0);
    assert!(queue.entries().unwrap()[0].upload_plan.is_none());
    drop(queue);

    let mut queue = spool(&temp);
    queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(transport.negotiate_calls, 2);
    assert!(queue.entries().unwrap()[0].upload_plan.is_some());
    drop(queue);

    let mut queue = spool(&temp);
    queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(transport.negotiate_calls, 2);
    assert_eq!(transport.status_calls, 4);
    assert_eq!(transport.reserve_calls, 1);
    assert_eq!(saved_chunks(&directory, &manifest), chunks);
}

#[test]
fn failed_plan_save_blocks_status_and_upload_until_negotiation_is_durable() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "plan-save-failure");
    let mut transport = FakeTransport::default();
    let saved = queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let directory = temp.path().join("spool/plan-save-failure");
    let chunks = saved_chunks(&directory, saved.manifest.as_ref().unwrap());
    let next = directory.join("record.next");
    fs::create_dir(&next).unwrap();

    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::Io(_))
    ));
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.status_calls, 0);
    assert!(transport.uploaded.is_empty());
    assert_eq!(queue.entries().unwrap(), vec![saved.clone()]);
    assert_eq!(
        saved_chunks(&directory, saved.manifest.as_ref().unwrap()),
        chunks
    );
    fs::remove_dir(next).unwrap();
    drop(queue);

    let mut queue = spool(&temp);
    queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(transport.negotiate_calls, 2);
    assert_eq!(transport.reserve_calls, 1);
    assert!(queue.entries().unwrap()[0].upload_plan.is_some());
}

#[test]
fn saved_plan_rejects_changed_status_bindings_and_receipts_without_writes() {
    for failure in 0..5 {
        let temp = temporary();
        let mut queue = spool(&temp);
        let id = identity("main", "status-binding");
        let mut transport = FakeTransport::default();
        queue
            .capture(
                id.clone(),
                &candidate("main"),
                BTreeMap::new(),
                &mut transport,
            )
            .unwrap();
        let saved = queue.resume_step(&id, &mut transport).unwrap().entry;
        let directory = temp.path().join("spool/status-binding");
        let record = fs::File::open(directory.join("record.json")).unwrap();
        let inode = record.metadata().unwrap().ino();
        let chunks = saved_chunks(&directory, saved.manifest.as_ref().unwrap());
        match failure {
            0 => transport.bad_identity = true,
            1 => transport.bad_manifest_digest = true,
            2 => transport.change_plan = true,
            3 => transport.bad_receipt_hash = true,
            4 => transport.duplicate_receipt = true,
            _ => unreachable!(),
        }
        assert!(matches!(
            queue.resume_step(&id, &mut transport),
            Err(Error::InvalidServerStatus)
        ));
        assert_eq!(transport.negotiate_calls, 1);
        assert_eq!(transport.status_calls, 3);
        assert_eq!(transport.uploaded.len(), 1);
        assert_eq!(transport.complete_calls, 0);
        assert_eq!(queue.entries().unwrap(), vec![saved.clone()]);
        assert_eq!(
            fs::metadata(directory.join("record.json")).unwrap().ino(),
            inode
        );
        assert_eq!(
            saved_chunks(&directory, saved.manifest.as_ref().unwrap()),
            chunks
        );
    }
}

#[test]
fn invalid_saved_plan_blocks_network_and_keeps_saved_chunks() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "invalid-saved-plan");
    let mut transport = FakeTransport::default();
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let saved = queue.resume_step(&id, &mut transport).unwrap().entry;
    let directory = temp.path().join("spool/invalid-saved-plan");
    let chunks = saved_chunks(&directory, saved.manifest.as_ref().unwrap());
    let path = directory.join("record.json");
    let mut record = serde_json::to_value(&saved).unwrap();
    record["upload_plan"]["manifest_sha256"] = "0".repeat(64).into();
    let bytes = serde_json::to_vec(&record).unwrap();
    fs::write(&path, &bytes).unwrap();

    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::CorruptSpool)
    ));
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.status_calls, 2);
    assert_eq!(transport.uploaded.len(), 1);
    assert_eq!(fs::read(path).unwrap(), bytes);
    assert_eq!(
        saved_chunks(&directory, saved.manifest.as_ref().unwrap()),
        chunks
    );
}

#[test]
fn unchanged_integrity_polls_keep_the_record_until_acceptance_is_durable() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "unchanged-status");
    let mut transport = FakeTransport {
        reuse_all: true,
        ..FakeTransport::default()
    };
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let pending = queue.resume_step(&id, &mut transport).unwrap().entry;
    assert_eq!(pending.state, CaptureState::AwaitingIntegrity);
    assert!(pending.completion_submitted);
    let directory = temp.path().join("spool/unchanged-status");
    let path = directory.join("record.json");
    let record = fs::File::open(&path).unwrap();
    let inode = record.metadata().unwrap().ino();
    let bytes = fs::read(&path).unwrap();
    let chunks = saved_chunks(&directory, pending.manifest.as_ref().unwrap());

    for _ in 0..3 {
        assert_eq!(
            queue.resume_step(&id, &mut transport).unwrap().entry,
            pending
        );
        assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    }
    drop(queue);
    let mut queue = spool(&temp);
    assert_eq!(
        queue.resume_step(&id, &mut transport).unwrap().entry,
        pending
    );
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.status_calls, 6);
    assert_eq!(transport.complete_calls, 1);
    assert!(transport.uploaded.is_empty());
    assert_eq!(fs::metadata(&path).unwrap().ino(), inode);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(
        saved_chunks(&directory, pending.manifest.as_ref().unwrap()),
        chunks
    );

    transport.accepted = true;
    let accepted = queue.resume_step(&id, &mut transport).unwrap().entry;
    assert_eq!(accepted.state, CaptureState::Accepted);
    assert_ne!(fs::metadata(&path).unwrap().ino(), inode);
    let durable: QueueEntry = serde_json::from_slice(&fs::read(&path).unwrap()).unwrap();
    assert_eq!(durable, accepted);
    assert!(accepted.server_status.as_ref().unwrap().integrity_accepted);
    assert_eq!(
        saved_chunks(&directory, pending.manifest.as_ref().unwrap()),
        chunks
    );
    assert!(matches!(queue.cancel(&id), Err(Error::AlreadyAccepted)));
    drop(queue);
    let mut queue = spool(&temp);
    assert_eq!(queue.entries().unwrap(), vec![accepted]);
    queue.acknowledge_accepted(&id).unwrap();
    assert!(!directory.exists());
}

#[test]
fn deadline_retires_receipts_and_renews_the_unfinished_frozen_capture() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "deadline");
    let deadline = SystemTime::now() + Duration::from_secs(24 * 60 * 60);
    let first = UploadAttempt::new("00000000-0000-4000-8000-000000000001", deadline).unwrap();
    let replacement = UploadAttempt::new(
        "00000000-0000-4000-8000-000000000002",
        deadline + Duration::from_secs(24 * 60 * 60),
    )
    .unwrap();
    let mut transport = FakeTransport {
        attempt: Some(first.clone()),
        replacement_attempt: Some(replacement.clone()),
        ..FakeTransport::default()
    };
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let first_part = queue.resume_step(&id, &mut transport).unwrap();
    let entry = first_part.entry;
    let directory = temp.path().join("spool/deadline");
    let chunks = saved_chunks(&directory, entry.manifest.as_ref().unwrap());
    assert!(first_part.progress.confirmed_upload_bytes > 0);
    queue
        .retire_expired_attempts(deadline - Duration::from_nanos(1))
        .unwrap();
    assert_eq!(queue.entries().unwrap(), vec![entry.clone()]);
    queue.retire_expired_attempts(deadline).unwrap();
    drop(queue);

    let mut queue = spool(&temp);
    let retired = queue.entries().unwrap().remove(0);
    assert!(retired.attempt_retired);
    assert_eq!(retired.upload_attempt, Some(first));
    assert_eq!(retired.manifest, entry.manifest);
    assert_eq!(retired.upload_plan, entry.upload_plan);
    assert_eq!(retired.progress().unwrap().confirmed_upload_bytes, 0);
    assert_eq!(
        saved_chunks(&directory, retired.manifest.as_ref().unwrap()),
        chunks
    );
    let renewed = queue.resume_step(&id, &mut transport).unwrap().entry;
    assert!(!renewed.attempt_retired);
    assert_eq!(renewed.upload_attempt, Some(replacement));
    assert_eq!(renewed.upload_plan, entry.upload_plan);
    assert_eq!(renewed.progress().unwrap().confirmed_upload_bytes, 0);
    assert_eq!(transport.renew_calls, 1);
    assert_eq!(transport.uploaded.len(), 1);
    transport.accept_on_complete = true;
    let accepted = queue.resume(&id, &mut transport).unwrap();
    assert_eq!(accepted.state, CaptureState::Accepted);
    assert_eq!(accepted.identity, id);
    assert_eq!(accepted.manifest, entry.manifest);
    assert_eq!(transport.reserve_calls, 1);
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(
        saved_chunks(&directory, accepted.manifest.as_ref().unwrap()),
        chunks
    );
    queue.acknowledge_accepted(&id).unwrap();
    assert!(!directory.exists());
}

#[test]
fn first_attempt_renewal_clears_unbound_receipts_but_keeps_submitted_finalization() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "first-attempt");
    let mut transport = FakeTransport::default();
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let submitted = queue.resume(&id, &mut transport).unwrap();
    assert!(submitted.upload_attempt.is_none());
    assert!(submitted.completion_submitted);
    let progress = submitted.progress().unwrap();
    assert!(progress.confirmed_upload_bytes > 0);
    let directory = temp.path().join("spool").join(&id.capture_id);
    let manifest = submitted.manifest.as_ref().unwrap();
    let chunks = saved_chunks(&directory, manifest);
    let confirmed = transport.confirmed.clone();

    let first = UploadAttempt::new(
        "00000000-0000-4000-8000-000000000011",
        SystemTime::now() + Duration::from_secs(3600),
    )
    .unwrap();
    transport.replacement_attempt = Some(first.clone());
    transport.lose_status_after_renewal = true;
    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::Transport(TransportError::Offline))
    ));
    assert_eq!(transport.renew_calls, 1);
    drop(queue);

    let mut queue = spool(&temp);
    let renewed = queue.entries().unwrap().remove(0);
    assert_eq!(
        renewed,
        QueueEntry {
            upload_attempt: Some(first),
            server_status: None,
            ..submitted.clone()
        }
    );
    assert_eq!(renewed.progress().unwrap().confirmed_upload_bytes, 0);

    // Only status for the newly bound attempt restores credit.
    transport.attempt = renewed.upload_attempt.clone();
    transport.confirmed = confirmed;
    transport.bad_manifest_digest = true;
    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::InvalidServerStatus)
    ));
    assert_eq!(queue.entries().unwrap(), vec![renewed.clone()]);
    transport.bad_manifest_digest = false;
    let verified = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(verified.progress, progress);
    assert_eq!(verified.entry.server_status, submitted.server_status);
    assert_eq!(verified.entry.upload_attempt, renewed.upload_attempt);
    assert!(verified.entry.completion_submitted);

    transport.accepted = true;
    let accepted = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(accepted.entry.state, CaptureState::Accepted);
    assert_eq!(accepted.progress, progress);
    assert_eq!(transport.complete_calls, 1);
    assert_eq!(saved_chunks(&directory, manifest), chunks);
}

#[test]
fn an_expired_status_reply_cannot_restore_part_credit_or_erase_finalization_intent() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "late-status");
    let mut transport = FakeTransport::default();
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let submitted = queue.resume(&id, &mut transport).unwrap();
    assert!(submitted.completion_submitted);
    assert!(submitted.progress().unwrap().confirmed_upload_bytes > 0);
    let uploaded = transport.uploaded.len();

    // The status reply is the first response with a deadline. It has already passed.
    transport.attempt = Some(
        UploadAttempt::new(
            "00000000-0000-4000-8000-000000000009",
            SystemTime::UNIX_EPOCH,
        )
        .unwrap(),
    );
    let retired = queue.resume_step(&id, &mut transport).unwrap();
    assert!(retired.entry.attempt_retired);
    assert!(retired.entry.server_status.is_none());
    assert_eq!(retired.progress.confirmed_upload_bytes, 0);
    assert_eq!(queue.entries().unwrap(), vec![retired.entry.clone()]);
    drop(queue);
    // A previous writer could save the late response after retiring the attempt.
    let mut stale = retired.entry.clone();
    stale.server_status = submitted.server_status;
    fs::write(
        temp.path().join("spool/late-status/record.json"),
        serde_json::to_vec(&stale).unwrap(),
    )
    .unwrap();
    let mut queue = spool(&temp);
    assert_eq!(queue.entries().unwrap(), vec![retired.entry.clone()]);

    let parts = std::mem::take(&mut transport.confirmed);
    let partial = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(partial.entry, retired.entry);
    assert_eq!(partial.entry.state, CaptureState::AwaitingIntegrity);
    assert!(partial.entry.completion_submitted);
    assert_eq!(transport.uploaded.len(), uploaded);
    assert_eq!(transport.renew_calls, 0);
    assert_eq!(transport.complete_calls, 1);

    transport.confirmed = parts;
    transport.accepted = true;
    let accepted = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(accepted.entry.state, CaptureState::Accepted);
    assert_eq!(
        accepted.progress.confirmed_upload_bytes,
        accepted.progress.required_transfer_bytes
    );
    assert_eq!(queue.entries().unwrap(), vec![accepted.entry]);
}

#[test]
fn startup_expiry_keeps_finalization_intent_and_checks_acceptance_before_renewal() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "offline-finalize");
    let mut transport = FakeTransport {
        fail_complete: true,
        ..FakeTransport::default()
    };
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    assert!(matches!(
        queue.resume(&id, &mut transport),
        Err(Error::Transport(TransportError::Offline))
    ));
    let mut pending = queue.entries().unwrap().remove(0);
    let directory = temp.path().join("spool/offline-finalize");
    let chunks = saved_chunks(&directory, pending.manifest.as_ref().unwrap());
    assert_eq!(pending.state, CaptureState::AwaitingIntegrity);
    assert!(!pending.completion_submitted);
    drop(queue);

    // Model the time that passed while Desktop was closed.
    pending.upload_attempt = Some(
        UploadAttempt::new(
            "00000000-0000-4000-8000-000000000003",
            SystemTime::UNIX_EPOCH + Duration::from_secs(1),
        )
        .unwrap(),
    );
    fs::write(
        directory.join("record.json"),
        serde_json::to_vec(&pending).unwrap(),
    )
    .unwrap();
    transport.attempt = pending.upload_attempt.clone();
    let mut queue = spool(&temp);
    let retired = queue.entries().unwrap().remove(0);
    assert!(retired.attempt_retired);
    assert_eq!(retired.state, CaptureState::AwaitingIntegrity);
    assert_eq!(retired.upload_plan, pending.upload_plan);
    assert_eq!(
        saved_chunks(&directory, pending.manifest.as_ref().unwrap()),
        chunks
    );
    transport.accepted = true;
    let accepted = queue.resume_step(&id, &mut transport).unwrap().entry;
    assert_eq!(accepted.state, CaptureState::Accepted);
    assert_eq!(transport.renew_calls, 0);
    assert_eq!(transport.complete_calls, 1);
    assert_eq!(
        saved_chunks(&directory, pending.manifest.as_ref().unwrap()),
        chunks
    );
}

#[test]
fn repeating_an_attempt_id_cannot_move_its_fixed_deadline() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "fixed-deadline");
    let deadline = SystemTime::now() + Duration::from_secs(60);
    let mut transport = FakeTransport {
        attempt: Some(
            UploadAttempt::new("00000000-0000-4000-8000-000000000004", deadline).unwrap(),
        ),
        ..FakeTransport::default()
    };
    let entry = queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    transport.attempt.as_mut().unwrap().expires_at = deadline + Duration::from_secs(1);
    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::InvalidServerStatus)
    ));
    assert_eq!(queue.entries().unwrap(), vec![entry]);
    assert!(transport.uploaded.is_empty());
}

#[test]
fn a_renewal_followed_by_a_lost_plan_reply_saves_only_the_new_attempt() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "lost-plan-after-renewal");
    let deadline = SystemTime::now() + Duration::from_secs(3600);
    let mut transport = FakeTransport {
        attempt: Some(
            UploadAttempt::new("00000000-0000-4000-8000-000000000007", deadline).unwrap(),
        ),
        fail_negotiate_after_registration: true,
        ..FakeTransport::default()
    };
    let saved = queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let directory = temp.path().join("spool").join(&id.capture_id);
    let chunks = saved_chunks(&directory, saved.manifest.as_ref().unwrap());
    let replacement = UploadAttempt::new(
        "00000000-0000-4000-8000-000000000008",
        deadline + Duration::from_secs(86400),
    )
    .unwrap();
    transport.replacement_attempt = Some(replacement.clone());
    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::Transport(TransportError::Offline))
    ));
    drop(queue);

    let entry = spool(&temp).entries().unwrap().remove(0);
    assert_eq!(entry.upload_attempt, Some(replacement));
    assert_eq!(entry.manifest, saved.manifest);
    assert!(entry.upload_plan.is_none());
    assert!(entry.server_status.is_none());
    assert_eq!(transport.status_calls, 0);
    assert!(transport.uploaded.is_empty());
    assert_eq!(
        saved_chunks(&directory, entry.manifest.as_ref().unwrap()),
        chunks
    );
}

#[test]
fn live_finalization_renewal_clears_receipts_before_resuming_a_replacement() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "idle-finalize-replacement");
    let deadline = SystemTime::now() + Duration::from_secs(3600);
    let first = UploadAttempt::new("00000000-0000-4000-8000-000000000012", deadline).unwrap();
    let replacement = UploadAttempt::new(
        "00000000-0000-4000-8000-000000000013",
        deadline + Duration::from_secs(86400),
    )
    .unwrap();
    let mut transport = FakeTransport {
        attempt: Some(first.clone()),
        replacement_attempt: Some(replacement.clone()),
        ..FakeTransport::default()
    };
    let frozen = queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let manifest = frozen.manifest.as_ref().unwrap();
    let directory = temp.path().join("spool").join(&id.capture_id);
    let chunks = saved_chunks(&directory, manifest);
    for _ in manifest.chunks() {
        assert!(
            queue
                .resume_step(&id, &mut transport)
                .unwrap()
                .uploaded_chunk
                .is_some()
        );
    }
    let confirmed = queue.entries().unwrap().remove(0);
    let progress = confirmed.progress().unwrap();
    assert!(progress.confirmed_upload_bytes > 0);
    assert_eq!(
        progress.confirmed_upload_bytes,
        progress.required_transfer_bytes
    );

    let old_receipts = transport.confirmed.clone();
    transport.finalize_conflict = true;
    let renewed = queue.resume_step(&id, &mut transport).unwrap();
    assert_eq!(transport.renew_calls, 1);
    assert_eq!(transport.complete_calls, 1);
    assert_eq!(renewed.entry.upload_attempt, Some(replacement.clone()));
    assert_eq!(renewed.entry.state, CaptureState::Queued);
    assert!(!renewed.entry.completion_submitted);
    assert!(renewed.entry.server_status.is_none());
    assert_eq!(renewed.progress.confirmed_upload_bytes, 0);
    assert_eq!(renewed.entry.upload_plan, confirmed.upload_plan);
    assert_eq!(saved_chunks(&directory, manifest), chunks);
    drop(queue);

    let mut queue = spool(&temp);
    assert_eq!(queue.entries().unwrap(), vec![renewed.entry.clone()]);
    for (attempt, accepted) in [
        (Some(first.clone()), false),
        (Some(first), true),
        (None, true),
    ] {
        transport.attempt = attempt;
        transport.confirmed = old_receipts.clone();
        transport.accepted = accepted;
        assert!(matches!(
            queue.resume_step(&id, &mut transport),
            Err(Error::InvalidServerStatus)
        ));
        assert_eq!(queue.entries().unwrap(), vec![renewed.entry.clone()]);
        assert!(matches!(
            queue.acknowledge_accepted(&id),
            Err(Error::NotAccepted)
        ));
    }
    assert_eq!(saved_chunks(&directory, manifest), chunks);
    transport.attempt = Some(replacement);
    transport.confirmed.clear();
    transport.accepted = false;
    transport.finalize_conflict = false;
    transport.accept_on_complete = true;
    let uploaded = transport.uploaded.clone();
    let accepted = queue.resume(&id, &mut transport).unwrap();
    assert_eq!(accepted.state, CaptureState::Accepted);
    assert_eq!(&transport.uploaded[uploaded.len()..], &uploaded);
    assert_eq!(transport.complete_calls, 2);
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(saved_chunks(&directory, manifest), chunks);
}

#[test]
fn pending_status_and_a_conflicting_finalize_renew_only_the_retired_attempt() {
    for submitted in [false, true] {
        let temp = temporary();
        let mut queue = spool(&temp);
        let id = identity("main", "pending-status");
        let deadline = SystemTime::now() + Duration::from_secs(3600);
        let replacement = UploadAttempt::new(
            "00000000-0000-4000-8000-000000000006",
            deadline + Duration::from_secs(86400),
        )
        .unwrap();
        let mut transport = FakeTransport {
            attempt: Some(
                UploadAttempt::new("00000000-0000-4000-8000-000000000005", deadline).unwrap(),
            ),
            replacement_attempt: Some(replacement.clone()),
            fail_complete: !submitted,
            ..FakeTransport::default()
        };
        queue
            .capture(
                id.clone(),
                &candidate("main"),
                BTreeMap::new(),
                &mut transport,
            )
            .unwrap();
        assert_eq!(queue.resume(&id, &mut transport).is_ok(), submitted);
        let pending = queue.entries().unwrap().remove(0);
        assert_eq!(pending.state, CaptureState::AwaitingIntegrity);
        let directory = temp.path().join("spool/pending-status");
        let chunks = saved_chunks(&directory, pending.manifest.as_ref().unwrap());
        queue.retire_expired_attempts(deadline).unwrap();
        transport.finalize_conflict = true;
        let probe = queue.resume_step(&id, &mut transport).unwrap();
        let renewed = if submitted {
            assert_eq!(probe.entry.state, CaptureState::AwaitingIntegrity);
            assert_eq!(transport.renew_calls, 0);
            queue
                .replay_finalization(&id, FinalizationReplay::Pending, &mut transport)
                .unwrap()
        } else {
            probe
        };
        assert_eq!(renewed.entry.state, CaptureState::Queued);
        assert_eq!(renewed.entry.upload_attempt, Some(replacement));
        assert_eq!(renewed.entry.upload_plan, pending.upload_plan);
        assert!(!renewed.entry.completion_submitted);
        assert_eq!(renewed.progress.confirmed_upload_bytes, 0);
        assert_eq!(transport.renew_calls, 1);
        assert_eq!(transport.complete_calls, 2);
        assert_eq!(
            saved_chunks(&directory, pending.manifest.as_ref().unwrap()),
            chunks
        );
        drop(queue);
        assert_eq!(spool(&temp).entries().unwrap(), vec![renewed.entry]);
    }
}

#[test]
fn replay_finalization_needs_the_same_spool_lock_at_dispatch_and_reply() {
    for replace_before_dispatch in [false, true] {
        let temp = temporary();
        let mut queue = spool(&temp);
        let id = identity("main", "finalization-lock");
        let spool_path = temp.path().join("spool");
        let record = spool_path.join("finalization-lock/record.json");
        let mut transport = FakeTransport {
            fail_complete: true,
            ..Default::default()
        };
        queue
            .capture(
                id.clone(),
                &candidate("main"),
                BTreeMap::new(),
                &mut transport,
            )
            .unwrap();
        assert!(matches!(
            queue.resume(&id, &mut transport),
            Err(Error::Transport(TransportError::Offline))
        ));
        assert_eq!(transport.complete_calls, 1);
        let original = fs::read(&record).unwrap();

        let original_lock = spool_path.join("queue.lock");
        let stale_lock = temp.path().join("old-lock");
        let replace_lock = move || {
            fs::rename(&original_lock, stale_lock).unwrap();
            use std::os::unix::fs::OpenOptionsExt;
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(original_lock)
                .unwrap();
        };
        if replace_before_dispatch {
            replace_lock();
        } else {
            transport.before_complete_reply = Some(Box::new(replace_lock));
        }

        assert!(matches!(
            queue.replay_finalization(&id, FinalizationReplay::Pending, &mut transport),
            Err(Error::Busy)
        ));
        assert_eq!(
            transport.complete_calls,
            if replace_before_dispatch { 1 } else { 2 }
        );
        assert_eq!(transport.renew_calls, 0);
        assert_eq!(fs::read(record).unwrap(), original);
    }
}

#[test]
fn saved_status_requires_spool_ownership_for_dispatch_and_writes() {
    enum LockLoss {
        Dispatch,
        StatusReply,
        Checkpoint,
    }

    for loss in [
        LockLoss::Dispatch,
        LockLoss::StatusReply,
        LockLoss::Checkpoint,
    ] {
        let temp = temporary();
        let mut queue = spool(&temp);
        let id = identity("main", "status-lock");
        let root = temp.path().join("spool");
        let directory = root.join(&id.capture_id);
        let record = directory.join("record.json");
        let deadline = SystemTime::now() + Duration::from_secs(3600);
        let mut transport = FakeTransport {
            reuse_all: true,
            attempt: Some(
                UploadAttempt::new("00000000-0000-4000-8000-000000000017", deadline).unwrap(),
            ),
            ..Default::default()
        };
        queue
            .capture(
                id.clone(),
                &candidate("main"),
                BTreeMap::new(),
                &mut transport,
            )
            .unwrap();
        let pending = queue.resume_step(&id, &mut transport).unwrap().entry;
        let manifest = pending.manifest.as_ref().unwrap();
        let chunks = saved_chunks(&directory, manifest);
        let before = fs::read(&record).unwrap();
        let status_calls = transport.status_calls;

        let replace_lock = move || {
            use std::os::unix::fs::OpenOptionsExt;
            let path = root.join("queue.lock");
            fs::remove_file(&path).unwrap();
            fs::OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(path)
                .unwrap();
        };
        match loss {
            LockLoss::Dispatch => replace_lock(),
            LockLoss::StatusReply => {
                transport.accepted = true;
                transport.before_status_reply = Some(Box::new(replace_lock));
            }
            LockLoss::Checkpoint => {
                transport.before_status_reply = Some(Box::new(replace_lock));
                transport.lose_status_after_renewal = true;
                transport.replacement_attempt = Some(
                    UploadAttempt::new(
                        "00000000-0000-4000-8000-000000000018",
                        deadline + Duration::from_secs(3600),
                    )
                    .unwrap(),
                );
            }
        }

        assert!(matches!(
            queue.resume_step(&id, &mut transport),
            Err(Error::Busy)
        ));
        assert_eq!(
            transport.status_calls - status_calls,
            usize::from(matches!(loss, LockLoss::StatusReply))
        );
        assert_eq!(
            transport.renew_calls,
            usize::from(matches!(loss, LockLoss::Checkpoint))
        );
        assert_eq!(fs::read(record).unwrap(), before);
        assert_eq!(saved_chunks(&directory, manifest), chunks);
    }
}

#[test]
fn failed_acceptance_save_keeps_pending_state_and_every_saved_chunk() {
    let temp = temporary();
    let mut queue = spool(&temp);
    let id = identity("main", "acceptance-save-failure");
    let mut transport = FakeTransport {
        reuse_all: true,
        ..FakeTransport::default()
    };
    queue
        .capture(
            id.clone(),
            &candidate("main"),
            BTreeMap::new(),
            &mut transport,
        )
        .unwrap();
    let pending = queue.resume_step(&id, &mut transport).unwrap().entry;
    let directory = temp.path().join("spool/acceptance-save-failure");
    let chunks = saved_chunks(&directory, pending.manifest.as_ref().unwrap());
    let path = directory.join("record.json");
    let bytes = fs::read(&path).unwrap();
    let next = directory.join("record.next");
    fs::create_dir(&next).unwrap();
    transport.accepted = true;

    assert!(matches!(
        queue.resume_step(&id, &mut transport),
        Err(Error::Io(_))
    ));
    assert_eq!(queue.entries().unwrap(), vec![pending.clone()]);
    assert_eq!(fs::read(&path).unwrap(), bytes);
    assert_eq!(
        saved_chunks(&directory, pending.manifest.as_ref().unwrap()),
        chunks
    );
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.complete_calls, 1);
    fs::remove_dir(next).unwrap();
    drop(queue);

    let mut queue = spool(&temp);
    assert_eq!(queue.entries().unwrap(), vec![pending]);
    let accepted = queue.resume_step(&id, &mut transport).unwrap().entry;
    assert_eq!(accepted.state, CaptureState::Accepted);
    assert_eq!(
        serde_json::from_slice::<QueueEntry>(&fs::read(path).unwrap()).unwrap(),
        accepted
    );
    assert_eq!(transport.negotiate_calls, 1);
    assert_eq!(transport.complete_calls, 1);
}
