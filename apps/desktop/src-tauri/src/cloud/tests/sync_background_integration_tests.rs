use super::*;

fn background(status: &Status) -> serde_json::Value {
    serde_json::to_value(status).unwrap()["backgroundProgress"].clone()
}

#[test]
fn cloud_scheduler_background_counts_acceptance_and_retains_transferred_bytes() {
    let mut fixture = Fixture::new(READY, 0);
    write_source(
        &fixture.root,
        &fixture.project,
        "second",
        "second synthetic session",
    );
    let mut observed = Vec::new();
    let mut plans = BTreeMap::new();
    for _ in 0..20 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
        for entry in fixture.host.spool().unwrap().entries().unwrap() {
            let progress = entry.progress().unwrap();
            if progress.negotiated {
                plans.insert(entry.identity.capture_id, progress.required_transfer_bytes);
            }
        }
        if background(observed.last().unwrap())["uploaded"] == 2
            && !observed.last().unwrap().background_sync_in_progress
        {
            break;
        }
    }
    assert!(observed[0].background_sync_in_progress);
    assert!(
        observed
            .iter()
            .all(|status| status.upload_progress.is_none())
    );
    assert_eq!(plans.len(), 2);
    let total: u64 = plans.values().sum();
    let completed = observed.last().unwrap();
    assert_eq!(background(completed)["uploaded"], 2);
    assert_eq!(background(completed)["total"], 2);
    let group_id = &completed.saved_folders.as_ref().unwrap()[0].group_id;
    assert_eq!(background(completed)["folderFound"][group_id], 2);
    assert_eq!(
        background(completed)["transfer"],
        serde_json::json!({ "sentBytes": total, "totalBytes": total })
    );
    assert!(!completed.background_sync_in_progress);
    assert!(!completed.full_sync_in_progress);
    assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
    for _ in 0..3 {
        assert_eq!(
            background(&fixture.published_status()),
            background(completed)
        );
    }
}

#[test]
fn cloud_scheduler_background_saved_verification_restores_its_scan_without_settings() {
    let mut fixture = Fixture::new(READY, 0);
    write_source(&fixture.root, &fixture.project, "second", "another session");
    fixture.accept_first();
    fixture
        .service
        .mode
        .store(VERIFY_PENDING, Ordering::Release);
    for _ in 0..6 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn();
    }
    let before = background(&fixture.published_status());
    assert_eq!(before["uploaded"], 1);
    assert_eq!(before["total"], 2);
    let bytes = &before["transfer"]["sentBytes"];
    assert!(bytes.as_u64().unwrap() > 0);
    assert_eq!(bytes, &before["transfer"]["totalBytes"]);

    fixture.restart_scheduler();
    // A regular discovery turn can run before the pending integrity poll.
    fixture.runner.next_integrity_poll = Some(Instant::now() + Duration::from_secs(60));
    fixture.turn();
    let status = fixture.published_status();
    assert!(status.background_sync_in_progress);
    assert_eq!(background(&status), before);
    assert!(status.upload_progress.is_none());
    assert!(
        status
            .automatic_recovery_count
            .is_some_and(|count| count > 0)
    );
    assert!(!status.full_sync_in_progress);
    fixture.service.mode.store(READY, Ordering::Release);
    fixture.runner.next_integrity_poll = None;
    fixture.turn();
    let completed = background(&fixture.published_status());
    assert_eq!(completed["uploaded"], 2);
    assert_eq!(completed["transfer"], before["transfer"]);
}

fn next_pending_verification(fixture: &mut Fixture) -> QueueEntry {
    for _ in 0..10 {
        fixture.turn();
        if let Some(entry) = fixture
            .host
            .spool()
            .unwrap()
            .entries()
            .unwrap()
            .into_iter()
            .find(|entry| entry.state == CaptureState::AwaitingIntegrity)
        {
            return entry;
        }
    }
    panic!("the capture did not reach integrity verification");
}

fn background_scan_with_one_frozen_source() -> (Fixture, QueueEntry) {
    let mut fixture = Fixture::new(VERIFY_PENDING, 0);
    write_source(
        &fixture.root,
        &fixture.project,
        "z-second",
        "second session",
    );
    let first = next_pending_verification(&mut fixture);
    assert!(first.identity.source_id.ends_with("/session"));
    assert_eq!(background(&fixture.published_status())["found"], 2);
    (fixture, first)
}

#[test]
fn cloud_scheduler_background_rechecks_missing_and_healthy_sources_after_an_early_receipt() {
    for remove_first in [false, true] {
        let (mut fixture, first) = background_scan_with_one_frozen_source();
        let first_bytes = first.progress().unwrap().required_transfer_bytes;
        assert!(first_bytes > 0);

        fixture.restart_scheduler();
        if remove_first {
            fs::remove_file(fixture.root.join("session.jsonl")).unwrap();
        }
        fixture.service.mode.store(READY, Ordering::Release);
        fixture.turn();
        let early = fixture.published_status();
        assert_eq!(early.accepted_count, 1);
        assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
        let progress = background(&early);
        assert_eq!(progress["found"], 2);
        assert_eq!(progress["scanIncomplete"], false);
        assert_eq!(progress["uploaded"], 0);
        assert_eq!(progress["blocked"], 0);
        assert_eq!(
            progress["transfer"],
            serde_json::json!({ "sentBytes": first_bytes, "totalBytes": null })
        );

        fixture
            .service
            .mode
            .store(VERIFY_PENDING, Ordering::Release);
        let second = next_pending_verification(&mut fixture);
        assert!(second.identity.source_id.ends_with("/z-second"));
        let second_bytes = second.progress().unwrap().required_transfer_bytes;
        assert!(second_bytes > 0);
        fixture.service.mode.store(READY, Ordering::Release);
        fixture.runner.next_integrity_poll = None;
        fixture.turn();
        let completed = fixture.published_status();
        assert_eq!(completed.accepted_count, 2);
        assert!(!completed.background_sync_in_progress);
        assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
        assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 2);
        let progress = background(&completed);
        let bytes = first_bytes + second_bytes;
        assert_eq!(progress["transfer"]["sentBytes"], bytes);
        if remove_first {
            assert_eq!(progress["uploaded"], 1);
            assert_eq!(progress["found"], 2);
            assert_eq!(progress["blocked"], 1);
            assert_eq!(progress["scanIncomplete"], true);
            assert!(progress["total"].is_null());
            assert!(progress["transfer"]["totalBytes"].is_null());
        } else {
            assert_eq!(progress["uploaded"], 2);
            assert_eq!(progress["total"], 2);
            assert_eq!(progress["blocked"], 0);
            assert_eq!(progress["scanIncomplete"], false);
            assert_eq!(progress["transfer"]["totalBytes"], bytes);
        }
        fixture.restart_scheduler();
        assert_eq!(background(&fixture.published_status()), progress);
    }
}

#[test]
fn cloud_scheduler_background_keeps_a_missing_source_blocked_after_a_late_receipt() {
    let (mut fixture, first) = background_scan_with_one_frozen_source();
    fs::remove_file(fixture.root.join("session.jsonl")).unwrap();
    fixture.restart_scheduler();
    fixture.runner.next_integrity_poll = Some(Instant::now() + Duration::from_secs(60));
    fixture.turn();
    assert_eq!(background(&fixture.published_status())["blocked"], 1);

    fixture.service.mode.store(READY, Ordering::Release);
    fixture.accept_first();
    let status = fixture.published_status();
    assert_eq!(status.accepted_count, 1);
    let progress = background(&status);
    assert_eq!(progress["uploaded"], 0);
    assert_eq!(progress["blocked"], 1);
    assert_eq!(progress["scanIncomplete"], true);
    assert!(progress["total"].is_null());
    assert_eq!(
        progress["transfer"]["sentBytes"],
        first.progress().unwrap().required_transfer_bytes
    );
}

#[test]
fn cloud_scheduler_background_late_receipt_preserves_a_rediscovered_version() {
    let (mut fixture, old) = background_scan_with_one_frozen_source();
    let old_bytes = old.progress().unwrap().required_transfer_bytes;
    fixture.runner.next_integrity_poll = Some(Instant::now() + Duration::from_secs(60));
    fixture.turn();
    assert_eq!(background(&fixture.published_status())["total"], 2);
    write_source(
        &fixture.root,
        &fixture.project,
        "session",
        "changed before restart",
    );
    let metadata = fs::metadata(fixture.root.join("session.jsonl")).unwrap();
    let version = antiburn_cloud_capture::file_generation_key(&[metadata]).unwrap();
    fixture.restart_scheduler();
    fixture.runner.next_integrity_poll = Some(Instant::now() + Duration::from_secs(60));
    fixture.turn();
    let discovered = background(&fixture.published_status());
    assert_eq!(discovered["total"], 2);
    assert_eq!(discovered["uploaded"], 0);
    let observed_version: String = fixture
        .store
        .lock()
        .query_row(
            "SELECT observation FROM cloud_upload_scan_source WHERE source_id=?",
            [&old.identity.source_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(observed_version, version);

    fixture.service.mode.store(READY, Ordering::Release);
    fixture.accept_first();
    let accepted_old = background(&fixture.published_status());
    assert_eq!(accepted_old["uploaded"], 0);
    assert_eq!(accepted_old["blocked"], 0);
    assert_eq!(accepted_old["total"], 2);
    assert_eq!(accepted_old["scanIncomplete"], false);
    assert_eq!(accepted_old["transfer"]["sentBytes"], old_bytes);

    fixture
        .service
        .mode
        .store(VERIFY_PENDING, Ordering::Release);
    fixture.runner.next_reconcile = None;
    let new = next_pending_verification(&mut fixture);
    assert_eq!(new.identity.source_id, old.identity.source_id);
    assert_ne!(new.identity.capture_id, old.identity.capture_id);
    fixture.service.mode.store(READY, Ordering::Release);
    fixture.runner.next_integrity_poll = None;
    fixture.turn();
    let accepted_new = background(&fixture.published_status());
    assert_eq!(accepted_new["uploaded"], 1);
    assert_eq!(accepted_new["total"], 2);
    assert_eq!(accepted_new["blocked"], 0);
    assert_eq!(
        accepted_new["transfer"]["sentBytes"],
        old_bytes + new.progress().unwrap().required_transfer_bytes
    );
}

#[test]
fn cloud_scheduler_background_retained_receipt_counts_bytes_before_rediscovery() {
    let mut fixture = Fixture::new(VERIFY_PENDING, 0);
    for id in ["z-second", "zz-third"] {
        write_source(&fixture.root, &fixture.project, id, "another session");
    }
    let first = next_pending_verification(&mut fixture);
    let first_bytes = first.progress().unwrap().required_transfer_bytes;
    assert!(first_bytes > 0);
    fixture
        .store
        .lock()
        .execute_batch(
            "CREATE TRIGGER delay_receipt BEFORE INSERT ON cloud_upload_scan_transfer
         WHEN NEW.terminal BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END;",
        )
        .unwrap();
    fixture.service.mode.store(READY, Ordering::Release);
    fixture.runner.next_integrity_poll = None;
    fixture.turn();
    fixture.turn();
    let entries = fixture.host.spool().unwrap().entries().unwrap();
    assert!(
        entries
            .iter()
            .any(|entry| entry.identity == first.identity && entry.state == CaptureState::Accepted)
    );
    assert!(
        entries
            .iter()
            .any(|entry| entry.state == CaptureState::Queued)
    );
    let before = background(&fixture.published_status());
    assert_eq!(before["found"], 3);
    assert_eq!(before["uploaded"], 0);
    fixture
        .store
        .lock()
        .execute_batch("DROP TRIGGER delay_receipt")
        .unwrap();
    fs::remove_file(fixture.root.join("session.jsonl")).unwrap();

    fixture.restart_scheduler();
    fixture.turn();
    let early = fixture.published_status();
    let progress = background(&early);
    assert_eq!(early.accepted_count, 1);
    assert_eq!(progress["found"], 3);
    assert!(progress["total"].is_null());
    assert_eq!(progress["uploaded"], 0);
    assert_eq!(progress["blocked"], 0);
    let entries = fixture.host.spool().unwrap().entries().unwrap();
    assert_eq!(entries.len(), 1);
    assert_ne!(entries[0].identity.source_id, first.identity.source_id);
    let second_bytes = entries[0].progress().unwrap().confirmed_upload_bytes;
    assert_eq!(
        progress["transfer"],
        serde_json::json!({ "sentBytes": first_bytes + second_bytes, "totalBytes": null })
    );
}

#[test]
fn cloud_scheduler_rechecks_finished_scans_after_restart_before_crediting_receipts() {
    for (full_sync, progress_key) in [(false, "backgroundProgress"), (true, "uploadProgress")] {
        for remove_source in [false, true] {
            let progress =
                |status: &Status| serde_json::to_value(status).unwrap()[progress_key].clone();
            let mut fixture = Fixture::new(READY, 0);
            fixture.accept_first();
            assert_eq!(background(&fixture.published_status())["uploaded"], 1);
            write_source(
                &fixture.root,
                &fixture.project,
                "z-second",
                "before restart",
            );
            fixture
                .service
                .mode
                .store(VERIFY_PENDING, Ordering::Release);
            if full_sync {
                fixture.schedule_backfill();
            } else {
                fixture.runner.next_reconcile = None;
            }
            let old = next_pending_verification(&mut fixture);
            assert!(old.identity.source_id.ends_with("/z-second"));
            let old_bytes = old.progress().unwrap().required_transfer_bytes;
            assert!(old_bytes > 0);
            let before = progress(&fixture.published_status());
            assert_eq!(before["total"], 2);
            assert_eq!(before["uploaded"], 1);

            if remove_source {
                fs::remove_file(fixture.root.join("z-second.jsonl")).unwrap();
            } else {
                write_source(
                    &fixture.root,
                    &fixture.project,
                    "z-second",
                    "changed while closed",
                );
            }
            fixture.restart_scheduler();
            fixture.service.mode.store(READY, Ordering::Release);
            fixture.turn();
            let early = fixture.published_status();
            assert_eq!(early.accepted_count, 2);
            assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
            let resumed = progress(&early);
            assert_eq!(resumed["uploaded"], 1);
            assert_eq!(resumed["found"], 2);
            assert!(resumed["total"].is_null());
            assert_eq!(
                resumed["transfer"],
                serde_json::json!({ "sentBytes": old_bytes, "totalBytes": null })
            );
            assert_eq!(early.full_sync_in_progress, full_sync);
            assert_eq!(early.background_sync_in_progress, !full_sync);

            if remove_source {
                fixture.turn();
                let completed = fixture.published_status();
                let missing = progress(&completed);
                assert_eq!(missing["uploaded"], 1);
                assert_eq!(missing["found"], 2);
                assert_eq!(missing["blocked"], 1);
                assert_eq!(missing["scanIncomplete"], true);
                assert_eq!(missing["transfer"], resumed["transfer"]);
                assert!(!completed.full_sync_in_progress);
                assert!(!completed.background_sync_in_progress);
            } else {
                fixture
                    .service
                    .mode
                    .store(VERIFY_PENDING, Ordering::Release);
                let new = next_pending_verification(&mut fixture);
                assert_eq!(new.identity.source_id, old.identity.source_id);
                assert_ne!(new.identity.capture_id, old.identity.capture_id);
                let rediscovered = progress(&fixture.published_status());
                assert_eq!(rediscovered["uploaded"], 1);
                assert_eq!(rediscovered["total"], 2);
                fixture.service.mode.store(READY, Ordering::Release);
                fixture.runner.next_integrity_poll = None;
                fixture.turn();
                let completed = fixture.published_status();
                let uploaded = progress(&completed);
                let bytes = old_bytes + new.progress().unwrap().required_transfer_bytes;
                assert_eq!(uploaded["uploaded"], 2);
                assert_eq!(uploaded["total"], 2);
                assert_eq!(
                    uploaded["transfer"],
                    serde_json::json!({ "sentBytes": bytes, "totalBytes": bytes })
                );
                assert!(!completed.full_sync_in_progress);
                assert!(!completed.background_sync_in_progress);
            }
        }
    }
}

#[test]
fn cloud_scheduler_background_ready_cursor_has_activity_without_guessed_counts() {
    let mut fixture = Fixture::new(READY, 0);
    fixture.runner.state = State::Ready;
    fixture
        .runner
        .observe_retry_grant(fixture.engine.session().unwrap());
    fixture.runner.binding = Some((
        fixture.policy.account_id.clone(),
        fixture.policy.destination_id.clone(),
        fixture.policy.resource_origin.clone(),
        fixture.policy.revision.clone(),
    ));
    fixture.runner.discovery_cursor = Some(DiscoveryCursor::default());
    let status = fixture.published_status();
    assert!(status.background_sync_in_progress);
    assert!(status.background_progress.is_none());
    assert_eq!(status.queued_count, 0);
    assert!(!status.backfill_in_progress);
    for state in [State::Fenced, State::Interrupted, State::UploadUnavailable] {
        fixture.runner.state = state;
        assert!(fixture.published_status().background_sync_in_progress);
    }
    fixture.runner.binding.as_mut().unwrap().3 = "old-policy".into();
    assert!(!fixture.published_status().background_sync_in_progress);
}

#[test]
fn cloud_scheduler_full_sync_keeps_ownership_until_verification_finishes() {
    let mut fixture = Fixture::new(VERIFY_PENDING, 0);
    fixture.schedule_backfill();
    let mut observed = Vec::new();
    for _ in 0..6 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
    }
    let pending = observed.last().unwrap();
    assert!(!pending.backfill_in_progress);
    assert!(pending.full_sync_in_progress);
    assert!(!pending.background_sync_in_progress);
    assert!(pending.background_progress.is_none());
    assert_eq!(
        serde_json::to_value(pending).unwrap()["uploadProgress"]["uploaded"],
        0
    );
    fixture
        .store
        .set_cloud_device_upload_enabled(false)
        .unwrap();
    fixture.turn_published(&mut observed);
    assert!(!observed.last().unwrap().full_sync_in_progress);
    fixture.store.set_cloud_device_upload_enabled(true).unwrap();
    fixture.service.mode.store(READY, Ordering::Release);
    fixture.runner.next_integrity_poll = None;
    fixture.turn_published(&mut observed);
    let completed = observed.last().unwrap();
    assert!(!completed.full_sync_in_progress);
    assert!(!completed.background_sync_in_progress);
    assert_eq!(
        serde_json::to_value(completed).unwrap()["uploadProgress"]["uploaded"],
        1
    );
}

#[test]
fn cloud_scheduler_background_new_sweep_resets_bytes_and_preserves_explicit_result() {
    let mut fixture = Fixture::new(READY, 0);
    fixture.schedule_backfill();
    let mut observed = Vec::new();
    for _ in 0..10 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
        if serde_json::to_value(observed.last().unwrap()).unwrap()["uploadProgress"]["uploaded"]
            == 1
        {
            break;
        }
    }
    let explicit =
        serde_json::to_value(observed.last().unwrap()).unwrap()["uploadProgress"].clone();
    let group_id = saved_team_folder_id(fixture.project.to_str().unwrap());
    assert_eq!(explicit["folderFound"][&group_id], 1);
    write_source(
        &fixture.root,
        &fixture.project,
        "second",
        "second synthetic session",
    );
    fixture.runner.next_reconcile = None;
    fixture.turn_published(&mut observed);
    let next = observed.last().unwrap();
    assert!(next.background_sync_in_progress);
    assert!(!next.full_sync_in_progress);
    assert_eq!(background(next)["uploaded"], 1);
    assert_eq!(background(next)["folderFound"][&group_id], 2);
    assert_eq!(background(next)["transfer"]["sentBytes"], 0);
    assert_eq!(
        serde_json::to_value(next).unwrap()["uploadProgress"],
        explicit
    );
    for _ in 0..10 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
        if background(observed.last().unwrap())["uploaded"] == 2
            && !observed.last().unwrap().background_sync_in_progress
        {
            break;
        }
    }
    let completed = observed.last().unwrap();
    assert_eq!(background(completed)["uploaded"], 2);
    assert_eq!(background(completed)["folderFound"][&group_id], 2);
    assert!(!completed.background_sync_in_progress);
    assert_eq!(
        serde_json::to_value(completed).unwrap()["uploadProgress"],
        explicit
    );
    fixture.runner.next_reconcile = None;
    fixture.turn_published(&mut observed);
    assert_eq!(
        background(observed.last().unwrap())["transfer"],
        serde_json::json!({ "sentBytes": 0, "totalBytes": 0 })
    );
}

#[test]
fn cloud_scheduler_background_errors_and_pause_do_not_claim_active_uploads() {
    let mut fixture = Fixture::new(CAPS_MISSING, 0);
    let mut observed = Vec::new();
    fixture.turn_published(&mut observed);
    let blocked = observed.last().unwrap();
    assert_eq!(background(blocked)["unsupported"], 0);
    assert_eq!(background(blocked)["total"], serde_json::Value::Null);
    assert_eq!(background(blocked)["scanIncomplete"], true);
    assert!(!blocked.background_sync_in_progress);
    assert!(!blocked.full_sync_in_progress);

    let mut fixture = Fixture::new(RESERVE_CAPACITY, 0);
    fixture.turn_published(&mut observed);
    let active = observed.last().unwrap().clone();
    assert!(active.background_sync_in_progress);
    let paused = active.with_device_upload_enabled(false);
    assert!(!paused.background_sync_in_progress);
    assert!(!paused.full_sync_in_progress);
    assert!(paused.background_progress.is_none());
}

#[test]
fn cloud_scheduler_background_hides_counters_after_grant_change_or_storage_failure() {
    let mut fixture = Fixture::new(READY, 0);
    fixture.accept_first();
    assert!(fixture.published_status().background_progress.is_some());
    fixture.sign_in_again();
    assert!(fixture.published_status().background_progress.is_none());
    let unavailable = fixture.runner.report_status(
        &fixture.store,
        &mut fixture.host,
        &fixture.engine,
        true,
        &|| true,
        |_| {},
    );
    assert!(!unavailable.storage_known);
    assert!(!unavailable.background_sync_in_progress);
    assert!(!unavailable.full_sync_in_progress);
    assert!(unavailable.background_progress.is_none());
}

#[test]
fn cloud_scheduler_background_keeps_totals_unknown_when_discovery_has_gaps() {
    let mut fixture = Fixture::new(READY, 0);
    write_source(
        &fixture.root,
        &fixture.root,
        "partial",
        "outside the saved folder",
    );
    fs::OpenOptions::new()
        .append(true)
        .open(fixture.root.join("partial.jsonl"))
        .unwrap()
        .write_all(b"{\"type\":\n")
        .unwrap();
    let mut observed = Vec::new();
    for _ in 0..10 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
    }
    let completed = observed.last().unwrap();
    assert_eq!(background(completed)["uploaded"], 1);
    assert_eq!(background(completed)["total"], serde_json::Value::Null);
    assert_eq!(background(completed)["scanIncomplete"], true);
    assert_eq!(
        background(completed)["transfer"]["totalBytes"],
        serde_json::Value::Null
    );
    assert!(!completed.background_sync_in_progress);
}

#[test]
fn cloud_scheduler_background_counts_a_changed_session_once() {
    let mut fixture = Fixture::new(READY, 0);
    fixture.accept_first();
    assert_eq!(background(&fixture.published_status())["uploaded"], 1);
    write_source(&fixture.root, &fixture.project, "session", "changed");
    fixture.runner.next_reconcile = None;
    fixture.turn();
    let progress = background(&fixture.published_status());
    let group_id = saved_team_folder_id(fixture.project.to_str().unwrap());
    assert_eq!(progress["folderFound"][&group_id], 1);
    assert_eq!(progress["uploaded"], 0);
}

#[test]
fn cloud_scheduler_background_retains_bytes_when_an_accepted_entry_needs_cleanup() {
    let mut fixture = Fixture::new(VERIFY_PENDING, 0);
    let mut observed = Vec::new();
    for _ in 0..6 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
    }
    let entry = fixture.host.spool().unwrap().entries().unwrap().remove(0);
    let total = entry.progress().unwrap().required_transfer_bytes;
    fixture.service.mode.store(READY, Ordering::Release);
    let current = || true;
    let mut transport = upload::HttpTransport::new(
        &mut fixture.engine,
        &current,
        &current,
        &fixture.service.origin,
        None,
    );
    let accepted = fixture
        .host
        .spool()
        .unwrap()
        .resume_step(&entry.identity, &mut transport)
        .unwrap();
    assert_eq!(accepted.entry.state, CaptureState::Accepted);
    fixture.turn_published(&mut observed);
    let completed = observed.last().unwrap();
    assert_eq!(background(completed)["uploaded"], 1);
    assert_eq!(
        background(completed)["transfer"],
        serde_json::json!({ "sentBytes": total, "totalBytes": total })
    );
    assert!(fixture.host.spool().unwrap().entries().unwrap().is_empty());
}

#[test]
fn cloud_scheduler_full_sync_replaces_background_context_without_losing_saved_work() {
    let mut fixture = Fixture::new(READY, 0);
    let mut observed = Vec::new();
    fixture.turn_published(&mut observed);
    let capture = fixture
        .host
        .spool()
        .unwrap()
        .entries()
        .unwrap()
        .remove(0)
        .identity;
    assert!(observed.last().unwrap().background_sync_in_progress);
    fixture.schedule_backfill();
    let started = fixture.published_status();
    assert!(started.full_sync_in_progress);
    assert!(!started.background_sync_in_progress);
    assert!(started.background_progress.is_none());
    assert_eq!(
        fixture.host.spool().unwrap().entries().unwrap()[0].identity,
        capture
    );
    for _ in 0..10 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
    }
    let completed = observed.last().unwrap();
    assert!(!completed.full_sync_in_progress);
    assert!(!completed.background_sync_in_progress);
    assert_eq!(
        serde_json::to_value(completed).unwrap()["uploadProgress"]["uploaded"],
        1
    );
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
}

#[test]
fn cloud_scheduler_background_inactive_flags_override_a_previous_syncing_state() {
    let mut fixture = Fixture::new(READY, 0);
    fixture.accept_first();
    let completed = fixture.published_status();
    assert_eq!(completed.status, State::Syncing);
    let wire = serde_json::to_value(completed).unwrap();
    assert_eq!(
        wire.get("backgroundSyncInProgress"),
        Some(&serde_json::json!(false))
    );
    assert_eq!(
        wire.get("fullSyncInProgress"),
        Some(&serde_json::json!(false))
    );
}

#[test]
fn cloud_scheduler_background_does_not_add_bytes_to_a_settled_blocked_explicit_source() {
    let mut fixture = Fixture::new(CAPS_SMALL, 0);
    write_source(
        &fixture.root,
        &fixture.project,
        "session",
        &"x".repeat(256 * 1024),
    );
    fixture.schedule_backfill();
    let mut observed = Vec::new();
    fixture.turn_published(&mut observed);
    let settled = serde_json::to_value(observed.last().unwrap()).unwrap()["uploadProgress"].clone();
    assert_eq!(settled["blocked"], 1);
    assert!(!observed.last().unwrap().full_sync_in_progress);
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 0);
    write_source(
        &fixture.root,
        &fixture.project,
        "session",
        "changed synthetic source",
    );
    fixture.runner.next_reconcile = None;
    for _ in 0..10 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
        assert_eq!(
            serde_json::to_value(observed.last().unwrap()).unwrap()["uploadProgress"],
            settled
        );
        if background(observed.last().unwrap())["uploaded"] == 1 {
            break;
        }
    }
    let completed = background(observed.last().unwrap());
    assert_eq!(completed["uploaded"], 1);
    assert_eq!(completed["total"], 1);
    let bytes = &completed["transfer"];
    assert!(bytes["sentBytes"].as_u64().unwrap() > 0);
    assert_eq!(bytes["sentBytes"], bytes["totalBytes"]);
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
}

#[test]
fn cloud_scheduler_background_keeps_activity_after_a_blocked_page_until_a_healthy_later_page() {
    let mut fixture = Fixture::new(READY, 0);
    let database = fixture.select_opencode(513);
    let connection = rusqlite::Connection::open(database).unwrap();
    connection
        .execute(
            "UPDATE session_v2 SET directory=?1",
            [fixture.project.to_str().unwrap()],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session_message
             SELECT 'broken-' || id, id, 'user', 1, ?1
             FROM session_v2 WHERE id <> 'session-0512'",
            [r#"{"files":[{"uri":"media:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}]}"#],
        )
        .unwrap();
    drop(connection);
    let mut observed = Vec::new();
    fixture.turn_published(&mut observed);
    assert_eq!(observed[0].status, State::Fenced);
    assert!(fixture.runner.discovery_cursor.is_some());
    assert!(observed[0].background_sync_in_progress);
    assert_eq!(background(&observed[0])["total"], serde_json::Value::Null);
    for _ in 0..80 {
        fixture.runner.next_integrity_poll = None;
        fixture.turn_published(&mut observed);
        if background(observed.last().unwrap())["uploaded"] == 1 {
            break;
        }
    }
    assert_eq!(background(observed.last().unwrap())["uploaded"], 1);
    assert_eq!(fixture.service.reserves.load(Ordering::Acquire), 1);
}
