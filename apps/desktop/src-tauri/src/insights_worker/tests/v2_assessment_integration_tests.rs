use super::*;
use crate::dto::{SessionHygienePayload, SessionHygieneStatus};
use antiburn_local::discovery::agents::opencode::{
    db_session_admission_revision_connection_with_identity,
    db_session_fingerprint_snapshot_with_identity,
};
use antiburn_local::discovery::source_version::SourceStat;
use rusqlite::Connection;
use std::path::PathBuf;

struct Family {
    directory: std::sync::Arc<tempfile::TempDir>,
    writer: Connection,
    path: PathBuf,
    identity: String,
}

impl Family {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("sessions.db");
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch("PRAGMA journal_mode=WAL").unwrap();
        writer.execute_batch(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/../../../crates/antiburn-local/src/discovery/agents/tests/fixtures/opencode_pinned_mixed.sql"
        ))).unwrap();
        writer.execute_batch(
            "INSERT INTO session_v2 (id, parent_id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES ('ses_parent',NULL,'project','parent','/repo','Parent','2',1000,1000),
                    ('ses_child','ses_parent','project','child','/repo','Child','2',1000,1000),
                    ('ses_quiet',NULL,'project','quiet','/repo','Quiet','2',1000,1000);
             INSERT INTO session_message
                SELECT 'message_' || id,id,'user',0,1000,1000,'{\"text\":\"input\"}' FROM session_v2;
             INSERT INTO session_message
                SELECT 'response_' || id,id,'assistant',1,1001,1001,
                  '{\"agent\":\"build\",\"model\":{\"id\":\"claude-opus-4-6\",\"providerID\":\"anthropic\"},\"time\":{\"created\":1001,\"completed\":1002},\"tokens\":{\"input\":10,\"output\":2,\"reasoning\":0,\"cache\":{\"read\":0,\"write\":0}},\"cost\":0.01,\"content\":[{\"type\":\"text\",\"text\":\"output\"}]}'
                FROM session_v2;
             UPDATE session_v2 SET tokens_input=10,tokens_output=2,cost=0.01;"
        ).unwrap();
        let file = std::fs::File::open(&path).unwrap();
        let identity = SourceStat::opencode_database_identity(&file).unwrap();
        Self {
            directory: std::sync::Arc::new(directory),
            writer,
            path,
            identity,
        }
    }

    fn admit(&self, store: &Store, id: &str, now: i64) -> SessionKey {
        let scope = db_session_admission_revision_connection_with_identity(
            &self.writer,
            id,
            &self.identity,
        )
        .unwrap();
        let mut row = record(id);
        row.key = SessionKey::new("native", "opencode", id);
        row.source_kind = "providerDb".into();
        row.source_label = crate::store::selected_source::opencode_v2_source_label(id);
        row.updated_at_epoch = Some(now);
        row.cwd = Some("/repo".into());
        row.activity_cursor = format!(
            "opencode-admission-v2:{}",
            serde_json::json!([self.path, id, self.identity, scope])
        );
        row.source_fingerprint = None;
        store
            .upsert_sessions(std::slice::from_ref(&row), &["opencode"])
            .unwrap();
        row.key
    }

    fn confirm(&self, store: &Store, key: &SessionKey, now: i64) {
        let pending = store.pending_source_fingerprint(key).unwrap().unwrap();
        let (_, (hash, rows)) = db_session_fingerprint_snapshot_with_identity(
            &self.path,
            key.provider_session_id(),
            &self.identity,
            &|| false,
        )
        .unwrap();
        assert!(
            store
                .complete_source_fingerprint(
                    &pending,
                    &format!("sv1:db:{hash}:{rows}"),
                    now,
                    || false
                )
                .unwrap()
        );
    }
}

fn displayed(store: &Store, key: &SessionKey) -> SessionHygienePayload {
    let keys = std::slice::from_ref(key);
    let rows = store.hygiene_page(keys).unwrap();
    let mut payload = crate::commands::session_hygiene_payload(rows[0].0.clone(), rows[0].1);
    store
        .hygiene_progress(
            keys,
            &rows,
            store.check_preferences_revision().unwrap(),
            std::slice::from_mut(&mut payload),
        )
        .unwrap();
    payload
}

#[test]
fn opencode_v1_preserves_dated_results_only_while_the_database_matches() {
    let family = Family::new();
    let key = SessionKey::new("native", "opencode", "ses_v1");
    let mut row = record("ses_v1");
    row.key = key.clone();
    row.source_kind = "providerDb".into();
    row.source_label = "opencode:ses_v1".into();
    row.source_fingerprint = None;
    row.activity_cursor = format!(
        "opencode-admission-v2:{}",
        serde_json::json!([family.path, "ses_v1", family.identity, "revision"])
    );
    let store = store();
    store.upsert_sessions(&[row], &["opencode"]).unwrap();
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: key.agent.clone(),
        session_id: key.session_id.clone(),
        kind: SourceKind::Sqlite,
        capabilities: SourceCapabilities::opencode(),
    })
    .evidence(&TurnFacts::default());
    store.lock().execute(
        "UPDATE session_evidence SET evidence_json = ?1, analyzed_at_epoch = 1, published_fence = 0",
        [serde_json::to_string(&evidence).unwrap()],
    ).unwrap();
    let payload = displayed(&store, &key);
    assert_eq!(payload.evidence_state, "stale");
    assert_eq!(payload.checked_at_epoch, Some(1));
    assert_eq!(payload.wait_reason, Some("fingerprint"));
    assert!(!payload.badges.is_empty());
    let _directory = family.directory.clone();
    family.replace_database();
    let payload = displayed(&store, &key);
    assert_eq!(payload.evidence_state, "failed");
    assert!(payload.badges.is_empty());
}

#[test]
fn opencode_progress_prepares_one_state_query_per_page_shape() {
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let family = Family::new();
    let store = store();
    let parent = family.admit(&store, "ses_parent", 1);
    let preferences = store.check_preferences_revision().unwrap();
    let reads = std::sync::Arc::new(AtomicUsize::new(0));
    let count = reads.clone();
    store
        .lock()
        .authorizer(Some(move |context: AuthContext<'_>| {
            if matches!(
                context.action,
                AuthAction::Read {
                    table_name: "current_session",
                    column_name: "incarnation"
                }
            ) {
                count.fetch_add(1, Ordering::Relaxed);
            }
            Authorization::Allow
        }));
    for size in [50, 500] {
        let mut keys: Vec<_> = (0..size)
            .map(|i| SessionKey::new("native", "opencode", format!("missing-{i}")))
            .collect();
        keys[size - 1] = parent.clone();
        let rows = store.hygiene_page(&keys).unwrap();
        let mut payloads = vec![crate::commands::session_hygiene_payload(None, None); size];
        reads.store(0, Ordering::Relaxed);
        store
            .hygiene_progress(&keys, &rows, preferences, &mut payloads)
            .unwrap();
        assert_eq!(reads.load(Ordering::Relaxed), 1);
        assert!(
            payloads[..size - 1]
                .iter()
                .all(|payload| payload.evidence_state == "failed")
        );
        assert_eq!(payloads[size - 1].wait_reason, Some("fingerprint"));
    }
}

#[test]
fn progress_rechecks_changed_and_deleted_sessions_in_request_order() {
    let family = Family::new();
    let store = store();
    let parent = family.admit(&store, "ses_parent", 1);
    let quiet = family.admit(&store, "ses_quiet", 1);
    let keys = [
        parent.clone(),
        SessionKey::new("wsl:other", "opencode", "ses_parent"),
        quiet.clone(),
        SessionKey::new("native", "codex", "ses_parent"),
        parent,
    ];
    let rows = store.hygiene_page(&keys).unwrap();
    let mut payloads = vec![crate::commands::session_hygiene_payload(None, None); keys.len()];
    for payload in &mut payloads {
        payload.wait_for("retry");
    }
    store.delete_session(&quiet).unwrap();
    store
        .lock()
        .execute(
            "UPDATE session SET source_generation = source_generation + 1
          WHERE session_id = 'ses_parent'",
            [],
        )
        .unwrap();
    store
        .hygiene_progress(
            &keys,
            &rows,
            store.check_preferences_revision().unwrap(),
            &mut payloads,
        )
        .unwrap();
    assert_eq!(payloads[0].wait_reason, Some("snapshot"));
    assert_eq!(payloads[1].wait_reason, Some("retry"));
    assert_eq!(payloads[2].evidence_state, "failed");
    assert_eq!(payloads[3].wait_reason, Some("retry"));
    assert_eq!(payloads[4].wait_reason, Some("snapshot"));
}

async fn run(store: &Store, now: i64, before_publish: impl FnOnce() + Send + 'static) -> bool {
    let change = Mutex::new(Some(before_publish));
    let runner = |row: &SessionRecord, signal: PassSignal, fence| -> PassFuture {
        let pass = run_record_pass(row, signal, fence, store.clone());
        let change = change.lock().unwrap().take().unwrap();
        Box::pin(async move {
            let result = pass.await;
            change();
            result
        })
    };
    process_next(store, &move || now, &runner, &|_| {}, &|_, _| {}, &|| {})
        .await
        .unwrap()
}

#[tokio::test]
async fn a_new_claim_during_a_page_read_keeps_the_last_check_for_the_same_family() {
    let family = Family::new();
    let store = store();
    let key = family.admit(&store, "ses_parent", 1);
    family.confirm(&store, &key, 1);
    assert!(run(&store, 1, || {}).await);
    let keys = std::slice::from_ref(&key);
    let rows = store.hygiene_page(keys).unwrap();
    let mut payload = displayed(&store, &key);
    assert_eq!(payload.evidence_state, "ready");
    let badges = serde_json::to_value(&payload.badges).unwrap();
    family
        .writer
        .execute(
            "UPDATE session_message SET time_updated = 2000 WHERE id = 'message_ses_parent'",
            [],
        )
        .unwrap();
    family.admit(&store, "ses_parent", 32);
    store
        .claim_next_evidence_by_recency(&["opencode"], 32, LEASE_SECS)
        .unwrap()
        .unwrap();
    store
        .hygiene_progress(
            keys,
            &rows,
            store.check_preferences_revision().unwrap(),
            std::slice::from_mut(&mut payload),
        )
        .unwrap();
    assert_eq!(payload.evidence_state, "stale");
    assert_eq!(payload.wait_reason, Some("snapshot"));
    assert_eq!(payload.checked_at_epoch, Some(1));
    assert_eq!(serde_json::to_value(payload.badges).unwrap(), badges);
    assert!(payload.unused_resources.is_none());
    assert_eq!(
        store.evidence(&key).unwrap().unwrap().status,
        EvidenceStatus::Processing
    );
}

#[tokio::test]
async fn continuous_wal_edits_do_not_postpone_assessments_or_publish_unverified_rows() {
    let family = Family::new();
    let state = tempfile::tempdir().unwrap();
    let mut store = Store::open(state.path()).unwrap();
    let parent = family.admit(&store, "ses_parent", 1);
    let quiet = family.admit(&store, "ses_quiet", 0);
    family.confirm(&store, &quiet, 0);
    let mut last = None;
    let mut observed = 0;
    let mut longest = 0;
    let mut waiting = 0;
    let mut last_badges = None;
    for now in (0..43_200).step_by(5) {
        if now == 21_600 {
            drop(store);
            store = Store::open(state.path()).unwrap();
            store
                .reconcile_evidence_revisions(&["opencode"], analysis::projection_revisions())
                .unwrap();
        }
        family.writer.execute(
            "UPDATE session_message SET data = json_object('text', CAST(?1 AS TEXT)), time_updated = ?1
              WHERE id = CASE WHEN ?1 % 10 = 0 THEN 'message_ses_parent' ELSE 'message_ses_child' END",
            [now],
        ).unwrap();
        family.admit(&store, "ses_parent", now + 1);
        if !run(&store, now, || {}).await {
            waiting += 1;
            continue;
        }
        if now == 0 {
            assert!(run(&store, now, || {}).await);
            assert!(
                store
                    .evidence(&quiet)
                    .unwrap()
                    .unwrap()
                    .published_fence
                    .is_some()
            );
        }
        let payload = displayed(&store, &parent);
        assert_eq!(payload.evidence_state, "stale");
        assert_eq!(payload.checked_at_epoch, Some(now));
        last_badges = Some(payload.badges);
        assert!(payload.unused_resources.is_none());
        longest = longest.max(now - last.unwrap_or(0));
        last = Some(now);
        observed += 1;
        let row = store.evidence(&parent).unwrap().unwrap();
        assert!(row.published_fence.is_none() && row.evidence_json.is_none());
        assert_eq!(
            store
                .count_turn_rows_for_session(&parent, row.claim_fence)
                .unwrap(),
            0
        );
    }
    assert!(observed >= 360 && waiting > 0 && longest <= 120);
    assert!(43_200 - last.unwrap() <= 120);
    eprintln!("assessments={observed} waiting={waiting} longest_wait_seconds={longest}");
    family.confirm(&store, &parent, 43_200);
    assert!(run(&store, 43_200, || {}).await);
    assert!(
        store
            .evidence(&parent)
            .unwrap()
            .unwrap()
            .published_fence
            .is_some()
    );
    assert_eq!(
        serde_json::to_value(last_badges.unwrap()).unwrap(),
        serde_json::to_value(displayed(&store, &parent).badges).unwrap()
    );
    assert!(!run(&store, 43_320, || {}).await);
}

#[tokio::test]
async fn idle_pending_families_wait_for_the_hash_and_unreadable_sources_never_pass() {
    let family = Family::new();
    let store = store();
    let parent = family.admit(&store, "ses_parent", 1);
    assert!(!run(&store, 181, || {}).await);
    assert_eq!(displayed(&store, &parent).wait_reason, Some("fingerprint"));
    family.admit(&store, "ses_parent", 200);
    family
        .writer
        .execute_batch("DROP TABLE session_message")
        .unwrap();
    assert!(run(&store, 200, || {}).await);
    let row = store.evidence(&parent).unwrap().unwrap();
    assert!(row.published_fence.is_none() && row.evidence_json.is_none());
    assert!(matches!(
        row.status,
        EvidenceStatus::Failed | EvidenceStatus::Pending
    ));
    assert!(!run(&store, 201, || {}).await);
    let payload = displayed(&store, &parent);
    assert!(payload.checked_at_epoch.is_none());
    assert!(
        payload
            .badges
            .iter()
            .all(|badge| badge.status == SessionHygieneStatus::NotAssessed)
    );
}

#[tokio::test]
async fn replacing_a_closed_database_invalidates_the_last_assessment() {
    let family = Family::new();
    let store = store();
    let key = family.admit(&store, "ses_parent", 1);
    assert!(run(&store, 1, || {}).await);
    assert_eq!(displayed(&store, &key).checked_at_epoch, Some(1));
    let _directory = family.directory.clone();
    family.replace_database();
    assert!(displayed(&store, &key).checked_at_epoch.is_none());
}

#[tokio::test]
async fn late_assessments_cannot_restore_an_invalidated_family() {
    for change in [
        "account",
        "preferences",
        "access",
        "delete",
        "family",
        "source",
        // Windows prevents replacement while the assessment holds its reader.
        #[cfg(not(windows))]
        "replace",
    ] {
        let family = Family::new();
        let store = store();
        let key = family.admit(&store, "ses_parent", 1);
        assert!(run(&store, 1, || {}).await);
        assert_eq!(displayed(&store, &key).checked_at_epoch, Some(1));
        let target = store.clone();
        let session = key.clone();
        // Keep the replaced file on disk after the callback returns.
        let _directory = family.directory.clone();
        assert!(
            run(&store, 31, move || {
                match change {
                    "account" => {
                        assert_eq!(target.invalidate_hygiene_snapshots().len(), 1);
                    }
                    "preferences" => {
                        target
                            .set_check_enabled(DetectorId::SessionsOverDepth, false)
                            .unwrap();
                    }
                    "access" => target.add_scan_root("/synthetic").unwrap(),
                    "delete" => {
                        target.delete_session(&session).unwrap();
                        family.admit(&target, "ses_parent", 31);
                    }
                    "family" => {
                        family
                            .writer
                            .execute("DELETE FROM session_v2 WHERE id='ses_child'", [])
                            .unwrap();
                        family.admit(&target, "ses_parent", 31);
                    }
                    "source" => {
                        target
                            .lock()
                            .execute("UPDATE session SET fingerprint_source_path = NULL", [])
                            .unwrap();
                    }
                    "replace" => {
                        family.replace_database();
                    }
                    _ => unreachable!(),
                }
                assert!(
                    displayed(&target, &session).checked_at_epoch.is_none(),
                    "{change}"
                );
            })
            .await
        );
        assert!(
            displayed(&store, &key).checked_at_epoch.is_none(),
            "{change}"
        );
        assert!(
            store
                .evidence(&key)
                .unwrap()
                .unwrap()
                .published_fence
                .is_none()
        );
    }
}

impl Family {
    fn replace_database(self) {
        // Windows denies rename while SQLite holds its writer handle.
        drop(self.writer);
        std::fs::rename(&self.path, self.path.with_extension("old")).unwrap();
        std::fs::write(&self.path, b"replacement").unwrap();
    }
}

#[test]
fn wal_rewrite_during_read_cannot_mix_the_hash_and_child_records() {
    use antiburn_local::analysis::{
        NormalizedRecord, RecordSink, SessionSummary, SourceFormat, observe_opencode_v2,
    };
    struct Rewrite<'a> {
        writer: &'a Connection,
        child_records: usize,
        child: bool,
    }
    impl RecordSink for Rewrite<'_> {
        fn begin_source(&mut self, id: &str) {
            self.child = id == "ses_child";
            if !self.child {
                self.writer
                    .execute(
                        "DELETE FROM session_message WHERE session_id='ses_child'",
                        [],
                    )
                    .unwrap();
            }
        }
        fn record(&mut self, _: NormalizedRecord) {
            if self.child {
                self.child_records += 1;
            }
        }
        fn finish(&mut self, _: SessionSummary) {}
    }
    let family = Family::new();
    let fingerprint = || {
        db_session_fingerprint_snapshot_with_identity(
            &family.path,
            "ses_parent",
            &family.identity,
            &|| false,
        )
        .unwrap()
        .1
    };
    let before = fingerprint();
    let input = SessionInput {
        agent: "opencode".into(),
        session_id: "ses_parent".into(),
        source: RawSource::Sqlite(family.path.clone()),
        source_format: SourceFormat::OpenCodeSqliteV2,
        fork_parent_session_id: None,
    };
    let mut sink = Rewrite {
        writer: &family.writer,
        child_records: 0,
        child: false,
    };
    let started = Instant::now();
    let observed = observe_opencode_v2(&input, &family.identity, &|| false, &mut sink).unwrap();
    assert!(started.elapsed() < Duration::from_secs(20));
    assert_eq!(
        observed.fingerprint,
        format!("sv1:db:{}:{}", before.0, before.1)
    );
    assert_ne!(fingerprint(), before);
    assert!(sink.child_records > 0);
}

#[tokio::test]
async fn activity_before_publication_keeps_the_first_deadline_and_only_the_latest_generation() {
    let family = Family::new();
    let store = store();
    let key = family.admit(&store, "ses_parent", 1);
    family.confirm(&store, &key, 1);
    let target = store.clone();
    let path = family.path.clone();
    let writer = Connection::open(&path).unwrap();
    let identity = family.identity.clone();
    assert!(
        run(&store, 1, move || {
            let session = SessionKey::new("native", "opencode", "ses_parent");
            let initial = target.evidence(&session).unwrap().unwrap();
            for now in 2..=8 {
                writer
                    .execute(
                        "UPDATE session_v2 SET time_updated = ?1 WHERE id='ses_child'",
                        [now],
                    )
                    .unwrap();
                let mut row = target.session(&session).unwrap().unwrap();
                let scope = db_session_admission_revision_connection_with_identity(
                    &writer,
                    "ses_parent",
                    &identity,
                )
                .unwrap();
                row.activity_cursor = format!(
                    "opencode-admission-v2:{}",
                    serde_json::json!([path, "ses_parent", identity, scope])
                );
                row.source_fingerprint = None;
                target.upsert_sessions(&[row], &["opencode"]).unwrap();
                let held = target.evidence(&session).unwrap().unwrap();
                assert_eq!(held.status, EvidenceStatus::Processing);
                assert_eq!(held.claim_fence, initial.claim_fence);
                assert_eq!(held.lease_expires_at_epoch, initial.lease_expires_at_epoch);
                assert_eq!(held.next_attempt_at_epoch, Some(31));
            }
            assert!(
                target
                    .claim_next_evidence_by_recency(&["opencode"], 32, LEASE_SECS)
                    .unwrap()
                    .is_none()
            );
        })
        .await
    );
    let payload = displayed(&store, &key);
    assert_eq!(payload.checked_at_epoch, Some(1));
    assert_eq!(payload.retry_at_epoch, Some(31));
    assert!(!run(&store, 30, || {}).await);
    family.confirm(&store, &key, 31);
    assert!(run(&store, 31, || {}).await);
    let row = store.evidence(&key).unwrap().unwrap();
    assert!(row.published_fence.is_some());
    assert_eq!(
        row.analyzed_generation,
        store.source_generation_batch(&[key]).unwrap()[0]
    );
}

#[test]
fn a_superseded_snapshot_failure_releases_the_lease_without_failing_the_next_generation() {
    let family = Family::new();
    let store = store();
    let key = family.admit(&store, "ses_parent", 1);
    family.confirm(&store, &key, 1);
    family.admit(&store, "ses_parent", 301);
    let claim = store
        .claim_next_evidence_by_recency(&["opencode"], 301, LEASE_SECS)
        .unwrap()
        .unwrap();
    let pending = store
        .claim_source_fingerprints(302, &Default::default(), 1, 302, || false)
        .unwrap()
        .pop()
        .unwrap();
    assert!(
        store
            .complete_source_fingerprint(&pending, "changed", 302, || false)
            .unwrap()
    );
    assert!(
        store
            .renew_evidence_lease(&claim, || 308, LEASE_SECS)
            .unwrap()
    );
    let held = store.evidence(&key).unwrap().unwrap();
    assert_eq!(held.claimed_at_epoch, Some(301));
    assert_eq!(held.lease_expires_at_epoch, Some(308 + LEASE_SECS));
    assert_eq!(held.next_attempt_at_epoch, Some(331));
    let fail = || {
        store
            .fail_evidence(
                &claim,
                EvidenceFailure::Failed {
                    revisions: analysis::projection_revisions(),
                },
                EVIDENCE_ERROR_SOURCE_MISSING,
            )
            .unwrap()
    };
    assert!(!fail());
    let released = store.evidence(&key).unwrap().unwrap();
    assert_eq!(released.status, EvidenceStatus::Pending);
    assert_eq!(released.retry_count, 0);
    assert_eq!(released.next_attempt_at_epoch, Some(331));
    assert!(released.lease_expires_at_epoch.is_none());
    assert!(
        store
            .claim_next_evidence_by_recency(&["opencode"], 330, LEASE_SECS)
            .unwrap()
            .is_none()
    );
    let next = store
        .claim_next_evidence_by_recency(&["opencode"], 331, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert!(next.source_generation > claim.source_generation);
    assert!(!fail());
    let after = store.evidence(&key).unwrap().unwrap();
    assert_eq!(after.claim_fence, next.claim_fence);
    assert_eq!(after.status, EvidenceStatus::Processing);
}

#[test]
fn membership_change_revokes_a_snapshot_lease_even_after_more_activity() {
    let family = Family::new();
    let store = store();
    let key = family.admit(&store, "ses_parent", 1);
    let claim = store
        .claim_next_evidence_by_recency(&["opencode"], 1, LEASE_SECS)
        .unwrap()
        .unwrap();
    family
        .writer
        .execute(
            "UPDATE session_v2 SET parent_id=NULL WHERE id='ses_child'",
            [],
        )
        .unwrap();
    family.admit(&store, "ses_parent", 2);
    family
        .writer
        .execute(
            "UPDATE session_v2 SET parent_id='ses_parent' WHERE id='ses_child'",
            [],
        )
        .unwrap();
    family.admit(&store, "ses_parent", 3);
    assert!(
        !store
            .renew_evidence_lease(&claim, || 3, LEASE_SECS)
            .unwrap()
    );
    let row = store.evidence(&key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Pending);
    assert!(row.lease_expires_at_epoch.is_none());
}

#[tokio::test]
async fn data_only_wal_commit_after_read_rechecks_the_entire_family() {
    for changed in ["ses_child", "ses_quiet"] {
        let family = Family::new();
        let store = store();
        let key = family.admit(&store, "ses_parent", 1);
        family.confirm(&store, &key, 1);
        let writer = Connection::open(&family.path).unwrap();
        let revision = || {
            db_session_admission_revision_connection_with_identity(
                &family.writer,
                "ses_parent",
                &family.identity,
            )
            .unwrap()
        };
        let before = revision();
        assert!(run(&store, 1, move || {
            assert_eq!(writer.execute(
                "UPDATE session_message SET data = '{\"text\":\"other\"}' WHERE session_id = ?1 AND type = 'user'",
                [changed],
            ).unwrap(), 1);
        }).await);
        assert_eq!(revision(), before);
        let row = store.evidence(&key).unwrap().unwrap();
        if changed == "ses_child" {
            assert!(row.published_fence.is_none() && row.evidence_json.is_none());
            assert_eq!(row.status, EvidenceStatus::Pending);
            assert_eq!(row.next_attempt_at_epoch, Some(31));
            let payload = displayed(&store, &key);
            assert_eq!(payload.evidence_state, "stale");
            assert_eq!(payload.checked_at_epoch, Some(1));
            assert_eq!(payload.retry_at_epoch, Some(31));
            assert!(payload.unused_resources.is_none());
        } else {
            assert!(row.published_fence.is_some());
        }
    }
}

#[tokio::test]
async fn shrink_before_first_strict_hash_reopens_a_snapshot_size_failure() {
    for hash_during_pass in [false, true] {
        let family = Family::new();
        let store = store();
        let key = family.admit(&store, "ses_parent", 1);
        family
            .writer
            .execute(
                "UPDATE session_message SET data = zeroblob(8388609) WHERE id='message_ses_child'",
                [],
            )
            .unwrap();
        let target = store.clone();
        let session = key.clone();
        let fixture = Arc::new(Mutex::new(family));
        let reader = fixture.clone();
        let shrink = move || {
            let family = reader.lock().unwrap();
            family.writer.execute(
                "UPDATE session_message SET data = '{\"text\":\"input\"}' WHERE id='message_ses_child'", [],
            ).unwrap();
            family.confirm(&target, &session, 2);
        };
        if hash_during_pass {
            assert!(run(&store, 1, shrink).await);
        } else {
            assert!(run(&store, 1, || {}).await);
            let failed = store.evidence(&key).unwrap().unwrap();
            assert_eq!(failed.status, EvidenceStatus::Failed);
            assert_eq!(
                failed.last_error.as_deref(),
                Some(crate::store::FINGERPRINT_SIZE_LIMIT_ERROR)
            );
            shrink();
        }
        assert_eq!(
            store.evidence(&key).unwrap().unwrap().status,
            EvidenceStatus::Pending
        );
        assert!(run(&store, 31, || {}).await);
        assert!(
            store
                .evidence(&key)
                .unwrap()
                .unwrap()
                .published_fence
                .is_some()
        );
    }
}

#[tokio::test]
async fn strict_claim_mismatch_keeps_only_the_observed_assessment() {
    let family = Family::new();
    let store = store();
    let key = family.admit(&store, "ses_parent", 1);
    family.confirm(&store, &key, 1);
    family.writer.execute("UPDATE session_message SET data = '{\"text\":\"rewrite\"}' WHERE id='message_ses_child'", []).unwrap();
    assert!(run(&store, 1, || {}).await);
    assert_eq!(displayed(&store, &key).checked_at_epoch, Some(1));
    assert!(
        store
            .evidence(&key)
            .unwrap()
            .unwrap()
            .published_fence
            .is_none()
    );
    family
        .writer
        .execute(
            "UPDATE session_message SET data = zeroblob(8388609) WHERE id='message_ses_child'",
            [],
        )
        .unwrap();
    assert!(run(&store, 31, || {}).await);
    assert_eq!(displayed(&store, &key).evidence_state, "failed");
}
