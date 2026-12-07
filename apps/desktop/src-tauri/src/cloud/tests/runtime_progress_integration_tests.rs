use super::*;
use crate::store::cloud_capture::{
    SourceKind, SourceSelection,
    sync::{ProjectSelection, progress::Observation},
};
use std::{collections::BTreeMap, time::Instant};

fn policy(store: &Store) -> Policy {
    let root = SourceSelection {
        source_kind: SourceKind::ClaudeJsonl,
        path: "/example/sources".into(),
    };
    let project = ProjectSelection {
        source_kind: root.source_kind,
        source_path: root.path.clone(),
        project_path: "/example/project".into(),
    };
    store
        .save_cloud_sync_policy(
            "account",
            "personal",
            "https://cloud.example",
            &[root],
            &[project],
            &BTreeMap::new(),
        )
        .unwrap()
}

fn observe_source(store: &Store, policy: &Policy, scan: &Scan, session: &str) -> String {
    let source_id = format!("{}/{session}", policy.roots[0].source_scope_id);
    scan.observe(
        store,
        policy,
        [Observation {
            source_id: &source_id,
            version: "example-version",
            folder_id: Some("example-folder"),
        }]
        .into_iter(),
        false,
    )
    .unwrap();
    source_id
}

#[test]
fn restore_progress_retries_both_scans_after_one_cannot_load() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = policy(&store);
    let mut explicit = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    explicit.finish(&store).unwrap();
    let background = Scan::start(&store, &policy, "grant", true, &[]).unwrap();
    let source = observe_source(&store, &policy, &background, "session");
    // The refresh write still works, but the background aggregate cannot load.
    store
        .lock()
        .execute(
            "UPDATE cloud_upload_scan_source SET folder_id=x'00' WHERE source_id=?1",
            [&source],
        )
        .unwrap();

    let next_reconcile = Instant::now();
    let mut runner = Runner {
        discovery_cursor: Some(Default::default()),
        next_reconcile: Some(next_reconcile),
        backfill_page: true,
        background_page: true,
        ..Runner::default()
    };
    assert!(runner.restore_progress(&store, &policy, "grant").is_err());
    assert!(runner.backfill_progress.is_none() && runner.background_progress.is_none());
    assert!(runner.discovery_cursor.is_some());
    assert_eq!(runner.next_reconcile, Some(next_reconcile));
    assert!(runner.backfill_page && runner.background_page);

    store
        .lock()
        .execute(
            "UPDATE cloud_upload_scan_source SET folder_id='example-folder' WHERE source_id=?1",
            [&source],
        )
        .unwrap();
    runner.restore_progress(&store, &policy, "grant").unwrap();
    assert!(runner.backfill_progress.is_some() && runner.background_progress.is_some());
    assert!(runner.discovery_cursor.is_none() && runner.next_reconcile.is_none());
    assert!(!runner.backfill_page && !runner.background_page);
}

#[test]
fn upload_progress_publishes_exclusion_without_waiting_for_another_turn() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = policy(&store);
    let mut scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    let source = observe_source(&store, &policy, &scan, "session");
    store
        .lock()
        .execute(
            "UPDATE cloud_upload_scan_source SET accepted=1 WHERE source_id=?1",
            [&source],
        )
        .unwrap();
    scan.finish(&store).unwrap();
    let mut progress = BackfillProgress::load(&store, &policy, "grant", scan).unwrap();
    let status = Status {
        status: State::Ready,
        storage_known: true,
        account_id: Some(policy.account_id),
        destination_id: Some(policy.destination_id),
        policy_revision: Some(policy.revision),
        ..Status::default()
    };
    let published = |progress: &BackfillProgress| {
        serde_json::to_value(progress.status(&status).unwrap()).unwrap()
    };
    let before = published(&progress);
    assert_eq!(before["total"], 1);
    assert_eq!(before["uploaded"], 1);

    progress.observe_exclusion(&source).unwrap();
    let after = published(&progress);
    assert_eq!(after["total"], 0);
    assert_eq!(after["uploaded"], 0);
}

#[test]
fn restored_scans_report_an_incomplete_pass_without_staying_active() {
    for background in [false, true] {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        store.initialize_cloud_setup().unwrap();
        let policy = policy(&store);
        let mut scan = Scan::start(&store, &policy, "grant", background, &[]).unwrap();
        let checked = observe_source(&store, &policy, &scan, "checked");
        observe_source(&store, &policy, &scan, "unchecked");
        store
            .lock()
            .execute(
                "INSERT INTO cloud_sync_source VALUES (?1, ?2, ?3, json_object(
                     'resource_origin', ?4, 'observation_key', 'example-version',
                     'suppressed', json('false'), 'fingerprint', json_object(
                         'account_id', ?1, 'destination_id', ?2, 'source_id', ?3,
                         'source_fingerprint', ?5)))",
                rusqlite::params![
                    policy.account_id,
                    policy.destination_id,
                    checked,
                    policy.resource_origin,
                    "a".repeat(64)
                ],
            )
            .unwrap();
        scan.finish(&store).unwrap();

        let new_runner = || Runner {
            state: State::Ready,
            ..Runner::default()
        };
        Scan::invalidate_unsettled_scans(&store).unwrap();
        let mut runner = new_runner();
        runner.restore_progress(&store, &policy, "grant").unwrap();
        let tracker = if background {
            &mut runner.background_progress
        } else {
            &mut runner.backfill_progress
        }
        .as_mut()
        .unwrap();
        tracker.begin_refresh().unwrap();
        observe_source(&store, &policy, &scan, "checked");
        tracker.defer_refresh().unwrap();
        assert!(!tracker.needs_refresh().unwrap());

        let published = |runner: &mut Runner, pending_upload| {
            let mut status = Status {
                status: State::Ready,
                storage_known: true,
                account_id: Some(policy.account_id.clone()),
                destination_id: Some(policy.destination_id.clone()),
                policy_revision: Some(policy.revision.clone()),
                ..Status::default()
            };
            runner
                .update_runtime_progress(&policy, "grant", Some(pending_upload), &mut status)
                .unwrap();
            runner.backfill_status(status, Some("grant"))
        };
        let uploading = published(&mut runner, true);
        assert_eq!(uploading.full_sync_in_progress, !background);
        assert_eq!(uploading.background_sync_in_progress, background);
        let assert_idle = |status: Status| {
            assert!(!status.full_sync_in_progress && !status.background_sync_in_progress);
            assert!(!status.backfill_in_progress);
            let progress = if background {
                status.background_progress
            } else {
                status.upload_progress
            };
            let progress = serde_json::to_value(progress.unwrap()).unwrap();
            assert_eq!(progress["uploaded"], 1);
            assert_eq!(progress["found"], 2);
            assert_eq!(progress["blocked"], 0);
            assert_eq!(progress["scanIncomplete"], true);
            assert!(progress["total"].is_null());
            assert!(progress["transfer"]["totalBytes"].is_null());
        };
        assert_idle(published(&mut runner, false));
        assert!(!runner.full_sync_pending);
        assert!(Scan::saved(&store, &policy, "grant").unwrap()[0].settled);
        drop(runner);
        drop(store);

        let store = Store::open(directory.path()).unwrap();
        Scan::invalidate_unsettled_scans(&store).unwrap();
        let mut runner = new_runner();
        runner.restore_progress(&store, &policy, "grant").unwrap();
        assert_idle(published(&mut runner, false));
        runner
            .schedule_backfill(&store, &policy, "grant", &[])
            .unwrap();
        let replacement = Scan::saved(&store, &policy, "grant").unwrap().remove(0);
        assert!(!replacement.finished && !replacement.settled);
        assert!(runner.full_sync_pending);
    }
}
