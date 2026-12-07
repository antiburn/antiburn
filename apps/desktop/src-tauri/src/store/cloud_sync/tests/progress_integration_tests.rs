use super::*;
use crate::store::cloud_capture::{SourceKind, SourceSelection, sync::ProjectSelection};
use antiburn_cloud_capture::{
    AcceptedSourceFingerprint, CAPTURE_VERSION, CHUNK_BYTES, CaptureManifest, CaptureState,
    CapturedStream, Chunk, ChunkDisposition, PlannedChunk, UploadPlan,
};
use rusqlite::hooks::{AuthAction, AuthContext, Authorization};

const ORIGIN: &str = "https://cloud.example";

fn sync_settings(connection: &Connection) -> (i64, bool) {
    (
        connection
            .pragma_query_value(None, "synchronous", |row| row.get(0))
            .unwrap(),
        connection
            .pragma_query_value(None, "fullfsync", |row| row.get(0))
            .unwrap(),
    )
}

#[test]
fn durable_cloud_transaction_flushes_the_wal_and_restores_settings_after_errors() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let journal: String = store
        .lock()
        .pragma_query_value(None, "journal_mode", |row| row.get(0))
        .unwrap();
    assert_eq!(journal, "wal");
    store.lock().execute_batch(
        "CREATE TABLE durable_parent (id INTEGER PRIMARY KEY);
         CREATE TABLE durable_child (parent INTEGER REFERENCES durable_parent(id) DEFERRABLE INITIALLY DEFERRED);",
    ).unwrap();
    for (sync, flush) in [(1, false), (2, true)] {
        {
            let connection = store.lock();
            connection.pragma_update(None, "synchronous", sync).unwrap();
            connection.pragma_update(None, "fullfsync", flush).unwrap();
        }
        let written = store
            .durable_cloud_transaction(|tx| {
                assert_eq!(sync_settings(tx), (3, true));
                Ok(tx.execute("INSERT INTO durable_parent VALUES (?)", [sync])?)
            })
            .unwrap();
        assert_eq!(written, 1);
        assert_eq!(sync_settings(&store.lock()), (sync, flush));

        let operation_error: Result<()> = store.durable_cloud_transaction(|tx| {
            tx.execute("INSERT INTO durable_parent VALUES (99)", [])?;
            anyhow::bail!("synthetic operation error");
        });
        assert!(operation_error.is_err());
        assert_eq!(sync_settings(&store.lock()), (sync, flush));
        let commit_error = store.durable_cloud_transaction(|tx| {
            tx.execute("INSERT INTO durable_child VALUES (99)", [])?;
            Ok(())
        });
        assert!(commit_error.is_err());
        assert_eq!(sync_settings(&store.lock()), (sync, flush));
        let panic = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _: Result<()> =
                store.durable_cloud_transaction(|_| panic!("synthetic operation panic"));
        }));
        assert!(panic.is_err());
        assert_eq!(sync_settings(&store.lock()), (sync, flush));
    }
    assert_eq!(
        store
            .lock()
            .query_row("SELECT count(*) FROM durable_parent", [], |r| r
                .get::<_, usize>(0))
            .unwrap(),
        2
    );
    assert_eq!(
        store
            .lock()
            .query_row("SELECT count(*) FROM durable_child", [], |r| r
                .get::<_, usize>(0))
            .unwrap(),
        0
    );
}

#[test]
fn durable_cloud_transaction_keeps_its_result_when_pragma_restore_fails() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store
        .lock()
        .execute_batch("CREATE TABLE durable_rows (id INTEGER PRIMARY KEY);")
        .unwrap();
    for fails in [false, true] {
        let connection = store.lock();
        connection.pragma_update(None, "synchronous", 1).unwrap();
        connection.pragma_update(None, "fullfsync", false).unwrap();
        drop(connection);
        let result = store.durable_cloud_transaction(|tx| {
            let written = tx.execute("INSERT INTO durable_rows VALUES (?)", [fails])?;
            tx.authorizer(Some(|context: AuthContext<'_>| match context.action {
                AuthAction::Pragma {
                    pragma_name: "synchronous" | "fullfsync",
                    pragma_value: Some(_),
                } => Authorization::Deny,
                _ => Authorization::Allow,
            }));
            if fails {
                anyhow::bail!("synthetic operation error");
            }
            Ok(written)
        });
        let connection = store.lock();
        connection.authorizer(None::<fn(AuthContext<'_>) -> Authorization>);
        assert_eq!(sync_settings(&connection), (3, true));
        if fails {
            assert_eq!(result.unwrap_err().to_string(), "synthetic operation error");
        } else {
            assert_eq!(result.unwrap(), 1);
        }
    }
    assert_eq!(
        store
            .lock()
            .query_row("SELECT COUNT(*), MIN(id) FROM durable_rows", [], |row| {
                Ok((row.get::<_, usize>(0)?, row.get::<_, i64>(1)?))
            })
            .unwrap(),
        (1, 0)
    );
}

fn policy(store: &Store, destination: &str, membership: Option<(&str, &str)>) -> Policy {
    let root = SourceSelection {
        source_kind: SourceKind::ClaudeJsonl,
        path: "/example/sources".into(),
    };
    let folder = ProjectSelection {
        source_kind: root.source_kind,
        source_path: root.path.clone(),
        project_path: "/example/project".into(),
    };
    store
        .save_cloud_sync_policy_for_membership(
            ("account", destination, ORIGIN, ORIGIN, membership),
            &[root],
            &[folder],
            &BTreeMap::new(),
            || true,
        )
        .unwrap()
}

fn observe(
    scan: &Scan,
    store: &Store,
    policy: &Policy,
    ids: &[String],
    version: &str,
    folder: &str,
) {
    scan.observe(
        store,
        policy,
        ids.iter().map(|id| Observation {
            source_id: id,
            version,
            folder_id: Some(folder),
        }),
        false,
    )
    .unwrap();
}

fn save_matching_receipts(store: &Store, policy: &Policy, ids: &[String], version: &str) {
    let mut db = store.lock();
    let tx = db.transaction().unwrap();
    for id in ids {
        let source = SourceState {
            resource_origin: policy.resource_origin.clone(),
            fingerprint: Some(AcceptedSourceFingerprint {
                account_id: policy.account_id.clone(),
                destination_id: policy.destination_id.clone(),
                source_id: id.clone(),
                source_fingerprint: "a".repeat(64),
            }),
            observation_key: Some(version.into()),
            suppressed: false,
        };
        tx.execute(
            "INSERT INTO cloud_sync_source VALUES (?1,?2,?3,?4)",
            params![
                policy.account_id,
                policy.destination_id,
                id,
                serde_json::to_string(&source).unwrap()
            ],
        )
        .unwrap();
    }
    tx.commit().unwrap();
}

#[test]
fn upload_scan_counts_overlapping_pages_and_restores_more_than_4096_sources() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = policy(&store, "personal", None);
    let ids: Vec<_> = (0..4101)
        .map(|index| format!("{}/session-{index}", policy.roots[0].source_scope_id))
        .collect();
    save_matching_receipts(&store, &policy, &ids, "v1");
    let scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    observe(&scan, &store, &policy, &ids[..3000], "v1", "parent");
    observe(&scan, &store, &policy, &ids[2000..], "v1", "child");
    let partial = scan.counts(&store).unwrap();
    assert_eq!(
        (partial.accepted, partial.found, partial.finished),
        (4101, 4101, false)
    );
    assert_eq!(partial.total_bytes, None);
    assert_eq!(partial.folders.values().sum::<usize>(), 4101);

    drop(store);
    let store = Store::open(directory.path()).unwrap();
    let mut same = Scan::saved(&store, &policy, "grant").unwrap().remove(0);
    assert_eq!(scan.id, same.id);
    same.restart_discovery(&store).unwrap();
    assert_eq!(same.counts(&store).unwrap().accepted, 4101);
    observe(&same, &store, &policy, &ids, "v1", "parent");
    observe(&same, &store, &policy, &ids[4100..], "v2", "child");
    same.finish(&store).unwrap();
    let changed = same.counts(&store).unwrap();
    assert_eq!(
        (changed.accepted, changed.found, changed.finished),
        (4100, 4101, true)
    );
    assert_eq!(changed.total_bytes, None);
    assert_eq!(changed.folders["parent"], 4100);
    assert_eq!(changed.folders["child"], 1);
    assert!(
        Scan::saved(&store, &policy, "other-sign-in")
            .unwrap()
            .is_empty()
    );
    assert!(
        Scan::saved(
            &store,
            &Policy {
                issuer_origin: Some("https://other.example".into()),
                ..policy.clone()
            },
            "grant"
        )
        .unwrap()
        .is_empty()
    );
}

#[test]
fn upload_scan_credits_a_missing_source_only_after_fresh_discovery() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = policy(&store, "personal", None);
    let ids = [format!("{}/session", policy.roots[0].source_scope_id)];
    let mut scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    observe(&scan, &store, &policy, &ids, "v1", "project");
    scan.begin_refresh(&store).unwrap();
    scan.refresh(&store, &ids[0]).unwrap();
    scan.finish_refresh(&store).unwrap();
    assert!(scan.needs_refresh(&store).unwrap());
    assert_eq!(scan.counts(&store).unwrap().blocked, 0);

    scan.begin_refresh(&store).unwrap();
    scan.finish(&store).unwrap();
    scan.finish_refresh(&store).unwrap();
    save_matching_receipts(&store, &policy, &ids, "v1");
    let missing = scan.counts(&store).unwrap();
    assert_eq!((missing.accepted, missing.blocked), (0, 1));
    assert!(missing.incomplete);
    assert_eq!(missing.total_bytes, None);
    assert!(!scan.needs_refresh(&store).unwrap());

    scan.observe(
        &store,
        &policy,
        std::iter::once(Observation {
            source_id: &ids[0],
            version: "v1",
            folder_id: Some("project"),
        }),
        true,
    )
    .unwrap();
    let found = scan.counts(&store).unwrap();
    assert_eq!((found.found, found.accepted, found.blocked), (1, 1, 0));
    assert!(found.finished && !found.incomplete);
    assert_eq!(found.total_bytes, Some(0));
}

#[test]
fn upload_scan_defers_unchecked_sources_until_a_pass_can_verify_them() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = policy(&store, "personal", None);
    let ids = ["checked", "later-found", "later-missing"]
        .map(|source| format!("{}/{source}", policy.roots[0].source_scope_id));
    save_matching_receipts(&store, &policy, &ids, "v1");
    let mut scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    observe(&scan, &store, &policy, &ids, "v1", "project");
    scan.finish(&store).unwrap();
    scan.restart_discovery(&store).unwrap();
    scan.begin_refresh(&store).unwrap();
    observe(&scan, &store, &policy, &ids[..1], "v1", "project");

    scan.defer_refresh(&store).unwrap();
    assert!(scan.needs_refresh(&store).unwrap());
    assert!(!scan.has_active_refresh(&store).unwrap());
    let partial = scan.counts(&store).unwrap();
    assert_eq!(
        (partial.found, partial.accepted, partial.blocked),
        (3, 1, 0)
    );
    assert!(partial.incomplete);
    assert_eq!(partial.total_bytes, None);

    Scan::invalidate_unsettled_scans(&store).unwrap();
    scan.restart_discovery(&store).unwrap();
    let deferred: usize = store
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM cloud_upload_scan_source
             WHERE scan_id=?1 AND refresh_needed=?2",
            [scan.id, DEFERRED_REFRESH],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(deferred, 2);
    scan.begin_refresh(&store).unwrap();
    assert!(scan.has_active_refresh(&store).unwrap());
    observe(&scan, &store, &policy, &ids[..2], "v1", "project");
    scan.finish_refresh(&store).unwrap();
    assert!(!scan.needs_refresh(&store).unwrap());
    let complete = scan.counts(&store).unwrap();
    assert_eq!((complete.accepted, complete.blocked), (2, 1));
    assert!(complete.incomplete);

    observe(&scan, &store, &policy, &ids[2..], "v1", "project");
    let recovered = scan.counts(&store).unwrap();
    assert_eq!((recovered.accepted, recovered.blocked), (3, 0));
    assert!(!recovered.incomplete);
    assert_eq!(recovered.total_bytes, Some(0));
}

#[test]
fn upload_scan_separates_bytes_from_acceptance_and_keeps_only_current_chunk_receipts() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let first = policy(&store, "personal", None);
    let second = policy(&store, "team", Some(("member", "Example Team")));
    let ids: Vec<_> = (0..98)
        .map(|index| format!("{}/session-{index}", first.roots[0].source_scope_id))
        .collect();
    save_matching_receipts(&store, &first, &ids[..97], "v1");
    let mut scan = Scan::start(&store, &first, "grant", false, &[]).unwrap();
    observe(&scan, &store, &first, &ids, "v1", "project");
    scan.finish(&store).unwrap();
    let job = store
        .enqueue_cloud_sync(
            &first,
            &first.roots[0].source_scope_id,
            "/example/project",
            &ids[97],
            "v1",
        )
        .unwrap()
        .unwrap();
    let plan = |attempt, parts: &[(&str, u64)]| CaptureTransfer {
        job: &job,
        matches_queued_job: false,
        observation: Cow::Borrowed(&job.observation_key),
        attempt_id: Some(attempt),
        parts: parts
            .iter()
            .map(|(id, bytes)| (id.to_string(), *bytes))
            .collect(),
        progress: TransferProgress {
            negotiated: true,
            total_compressed_bytes: 5_000_000,
            reused_bytes: 3_000_000,
            required_transfer_bytes: 2_000_000,
            confirmed_upload_bytes: parts.iter().map(|(_, bytes)| bytes).sum(),
        },
    };
    let chunks = [("transcript/0", 500_000), ("transcript/1", 1_500_000)];
    for parts in [&chunks[..], &chunks[..1], &chunks[..], &chunks[..]] {
        let transfer = plan("first", parts);
        let confirmed = transfer.progress.confirmed_upload_bytes;
        scan.replace_transfers(&store, std::slice::from_ref(&transfer))
            .unwrap();
        let writes = store.lock().total_changes();
        scan.replace_transfers(&store, std::slice::from_ref(&transfer))
            .unwrap();
        assert_eq!(store.lock().total_changes(), writes);
        let counts = scan.counts(&store).unwrap();
        assert_eq!((counts.accepted, counts.found), (97, 98));
        assert_eq!(
            (counts.confirmed_bytes, counts.total_bytes),
            (confirmed, Some(2_000_000))
        );
    }
    let mut other = Scan::start(&store, &second, "grant", false, &[]).unwrap();
    observe(&other, &store, &second, &ids, "v1", "project");
    other.finish(&store).unwrap();
    let independent = other.counts(&store).unwrap();
    assert!(
        Scan::saved(
            &store,
            &Policy {
                membership_generation: Some("new-member".into()),
                ..second.clone()
            },
            "grant"
        )
        .unwrap()
        .is_empty()
    );
    assert_eq!(
        (
            independent.accepted,
            independent.found,
            independent.bytes_measured
        ),
        (0, 98, false)
    );
    scan.replace_transfers(&store, &[]).unwrap();
    assert_eq!(scan.counts(&store).unwrap().total_bytes, None);
    scan.replace_transfers(&store, &[plan("first", &chunks[..1])])
        .unwrap();
    scan.settle(&store).unwrap();
    scan.replace_transfers(&store, &[plan("first", &chunks)])
        .unwrap();
    assert_eq!(scan.counts(&store).unwrap().confirmed_bytes, 500_000);
    scan.replace_transfers(&store, &[plan("replacement", &chunks)])
        .unwrap();
    assert_eq!(scan.counts(&store).unwrap().confirmed_bytes, 0);

    // A capture can read v2 after the scan found v1. Its accepted bytes remain
    // known, but its completed plan cannot supply a total for v1 after restart.
    let mut changed = Scan::start(&store, &first, "grant", true, &[]).unwrap();
    let captured = plan("first", &chunks);
    store
        .durable_cloud_transaction(|tx| write_transfer(tx, changed.id, &captured, true))
        .unwrap();
    save_matching_receipts(&store, &first, &ids[97..], "v2");
    observe(&changed, &store, &first, &ids[97..], "v1", "project");
    changed.finish(&store).unwrap();
    assert_eq!(changed.counts(&store).unwrap().total_bytes, None);
    changed.settle(&store).unwrap();
    let loaded = Scan::saved(&store, &first, "grant")
        .unwrap()
        .into_iter()
        .find(|scan| scan.background)
        .unwrap();
    let counts = loaded.counts(&store).unwrap();
    assert_eq!(
        (counts.confirmed_bytes, counts.total_bytes),
        (2_000_000, None)
    );

    let mut rescan = Scan::start(&store, &first, "grant", false, &[]).unwrap();
    observe(&rescan, &store, &first, &ids[..97], "v1", "project");
    observe(&rescan, &store, &first, &ids[97..], "v2", "project");
    rescan.finish(&store).unwrap();
    let unchanged = rescan.counts(&store).unwrap();
    assert_eq!(
        (
            unchanged.found,
            unchanged.accepted,
            unchanged.confirmed_bytes,
            unchanged.total_bytes
        ),
        (98, 98, 0, Some(0))
    );
    assert!(unchanged.bytes_measured);
    rescan.incomplete(&store).unwrap();
    let partial = rescan.counts(&store).unwrap();
    assert!(partial.incomplete);
    assert_eq!(partial.total_bytes, None);
}

fn sqlite_capture(job: &Job, captured_digest: &str) -> QueueEntry {
    let chunk_digest = "b".repeat(64);
    let manifest = CaptureManifest {
        version: CAPTURE_VERSION,
        identity: job.identity.clone(),
        compression: "gzip-mtime0-os255-level6".into(),
        chunk_expanded_bytes: CHUNK_BYTES,
        metadata_fingerprint: "c".repeat(64),
        source_fingerprint: "d".repeat(64),
        streams: vec![CapturedStream {
            stream_id: "native-rows".into(),
            role: "native_rows".into(),
            schema: "antiburn-sqlite-native".into(),
            expanded_bytes: 64,
            expanded_sha256: captured_digest.into(),
            chunks: vec![Chunk {
                index: 0,
                expanded_bytes: 64,
                expanded_sha256: captured_digest.into(),
                compressed_bytes: 32,
                compressed_sha256: chunk_digest.clone(),
            }],
        }],
    };
    let plan = UploadPlan {
        identity: job.identity.clone(),
        manifest_sha256: manifest.sha256().unwrap(),
        plan_id: "plan".into(),
        chunks: vec![PlannedChunk {
            key: manifest.chunks().next().unwrap().0,
            compressed_sha256: chunk_digest,
            disposition: ChunkDisposition::Upload,
        }],
        required_transfer_bytes: 32,
        reused_bytes: 0,
    };
    QueueEntry {
        identity: job.identity.clone(),
        state: CaptureState::Queued,
        reservation_id: Some("reservation".into()),
        reservation_request: None,
        upload_attempt: None,
        attempt_retired: false,
        manifest: Some(manifest),
        upload_plan: Some(plan),
        server_status: None,
        completion_submitted: false,
    }
}

#[cfg(unix)]
fn sqlite_capture_with_confirmed_parts(job: &Job, captured_digest: &str) -> QueueEntry {
    use antiburn_cloud_capture::{PartReceipt, ServerStatus};

    let mut entry = sqlite_capture(job, captured_digest);
    let plan = entry.upload_plan.as_ref().unwrap();
    entry.server_status = Some(ServerStatus {
        identity: entry.identity.clone(),
        manifest_sha256: plan.manifest_sha256.clone(),
        plan_id: plan.plan_id.clone(),
        uploaded_parts: vec![PartReceipt {
            key: plan.chunks[0].key.clone(),
            compressed_sha256: plan.chunks[0].compressed_sha256.clone(),
        }],
        integrity_accepted: false,
    });
    entry
}

#[test]
fn upload_scan_uses_the_frozen_sqlite_version_for_provisional_plans() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = policy(&store, "personal", None);
    let scope = &policy.roots[0].source_scope_id;
    let ids = [format!("{scope}/opencode/session")];
    let job = store
        .enqueue_cloud_sync(&policy, scope, "/example/project", &ids[0], "selected")
        .unwrap()
        .unwrap();
    let captured_digest = "a".repeat(64);
    let entry = sqlite_capture(&job, &captured_digest);
    let transfer = CaptureTransfer::read(&job, &entry).unwrap();
    let mut scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    observe(&scan, &store, &policy, &ids, "selected", "project");
    scan.finish(&store).unwrap();
    scan.replace_transfers(&store, &[transfer]).unwrap();
    assert_eq!(scan.counts(&store).unwrap().total_bytes, None);

    let captured = format!("opencode-native-v1:{captured_digest}");
    observe(&scan, &store, &policy, &ids, &captured, "project");
    assert_eq!(scan.counts(&store).unwrap().total_bytes, Some(32));
}

#[cfg(unix)]
#[test]
fn upload_scan_keeps_tracked_sqlite_bytes_when_another_version_matches() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = policy(&store, "personal", None);
    let scope = &policy.roots[0].source_scope_id;
    let ids = [format!("{scope}/opencode/session")];
    let saved_version = format!("opencode-native-v1:{}", "a".repeat(64));
    save_matching_receipts(&store, &policy, &ids, &saved_version);
    let captured_digest = "b".repeat(64);
    let captured_version = format!("opencode-native-v1:{captured_digest}");
    let job = store
        .enqueue_cloud_sync(
            &policy,
            scope,
            "/example/project",
            &ids[0],
            &captured_version,
        )
        .unwrap()
        .unwrap();
    let mut entry = sqlite_capture_with_confirmed_parts(&job, &captured_digest);
    entry.state = CaptureState::AwaitingIntegrity;
    entry.completion_submitted = true;
    let transfer = [CaptureTransfer::read(&job, &entry).unwrap()];
    let mut scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    observe(&scan, &store, &policy, &ids, &saved_version, "project");
    scan.finish(&store).unwrap();
    scan.replace_transfers(&store, &transfer).unwrap();
    let untracked = scan.counts(&store).unwrap();
    assert_eq!((untracked.accepted, untracked.total_bytes), (1, Some(0)));

    observe(&scan, &store, &policy, &ids, &captured_version, "project");
    scan.replace_transfers(&store, &transfer).unwrap();
    let pending = scan.counts(&store).unwrap();
    assert_eq!((pending.accepted, pending.confirmed_bytes), (0, 32));
    assert!(pending.has_provisional);

    observe(&scan, &store, &policy, &ids, &saved_version, "project");
    scan.replace_transfers(&store, &transfer).unwrap();
    let rediscovered = scan.counts(&store).unwrap();
    assert_eq!(
        (rediscovered.accepted, rediscovered.confirmed_bytes),
        (1, 32)
    );
    assert!(rediscovered.has_provisional);

    entry.state = CaptureState::Accepted;
    entry.server_status.as_mut().unwrap().integrity_accepted = true;
    store.accept_cloud_sync(&entry).unwrap();
    scan.replace_transfers(&store, &[]).unwrap();
    let accepted = scan.counts(&store).unwrap();
    assert_eq!((accepted.accepted, accepted.confirmed_bytes), (1, 32));
    assert_eq!(accepted.total_bytes, Some(32));
    assert!(!accepted.has_provisional);
    assert!(!scan.needs_refresh(&store).unwrap());
}

#[cfg(unix)]
#[test]
fn upload_scan_counts_first_plan_after_another_version_matches() {
    for publish_plan in [true, false] {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(directory.path()).unwrap();
        store.initialize_cloud_setup().unwrap();
        let policy = policy(&store, "personal", None);
        let scope = &policy.roots[0].source_scope_id;
        let ids = [format!("{scope}/opencode/session")];
        let saved_version = format!("opencode-native-v1:{}", "a".repeat(64));
        save_matching_receipts(&store, &policy, &ids, &saved_version);
        let captured_digest = "b".repeat(64);
        let captured_version = format!("opencode-native-v1:{captured_digest}");
        let job = store
            .enqueue_cloud_sync(
                &policy,
                scope,
                "/example/project",
                &ids[0],
                &captured_version,
            )
            .unwrap()
            .unwrap();
        store
            .set_cloud_sync_job_state(&job, JobState::Queued)
            .unwrap();
        let job = store
            .cloud_sync_job(&job.identity.capture_id)
            .unwrap()
            .unwrap();
        let mut scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
        observe(&scan, &store, &policy, &ids, &captured_version, "project");
        scan.finish(&store).unwrap();
        scan.replace_transfers(&store, &[]).unwrap();
        assert_eq!(scan.counts(&store).unwrap().total_bytes, None);

        observe(&scan, &store, &policy, &ids, &saved_version, "project");
        let before_plan = scan.counts(&store).unwrap();
        assert_eq!(
            (before_plan.accepted, before_plan.total_bytes),
            (1, Some(0))
        );

        let mut entry = sqlite_capture_with_confirmed_parts(&job, &captured_digest);
        if publish_plan {
            let transfer = CaptureTransfer::read(&job, &entry).unwrap();
            scan.replace_transfers(&store, &[transfer]).unwrap();
            let provisional = scan.counts(&store).unwrap();
            assert_eq!((provisional.accepted, provisional.confirmed_bytes), (1, 32));
            assert_eq!(provisional.total_bytes, Some(32));
            assert!(provisional.has_provisional);
        }

        entry.state = CaptureState::Accepted;
        entry.completion_submitted = true;
        entry.server_status.as_mut().unwrap().integrity_accepted = true;
        store.accept_cloud_sync(&entry).unwrap();
        scan.replace_transfers(&store, &[]).unwrap();
        let accepted = scan.counts(&store).unwrap();
        assert_eq!((accepted.accepted, accepted.confirmed_bytes), (1, 32));
        assert_eq!(accepted.total_bytes, Some(32));
        assert!(!accepted.has_provisional);
        assert!(!scan.needs_refresh(&store).unwrap());
    }
}
