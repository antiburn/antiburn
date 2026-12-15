use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI64},
};

use rusqlite::{Connection, Error, ffi};
use tokio::sync::Notify;
use tokio::task::spawn_blocking;

use super::{
    super::{AdmissionIo, IncrementalAdmission, tests::record},
    *,
};
use crate::session_lifecycle::Observation;
use crate::store::{ScannedSession, SessionCommitOutcome, SessionCommitRejection, database_path};

#[tokio::test(start_paused = true)]
async fn a_busy_session_write_recovers_after_an_earlier_session_commits() {
    let (data, store, write_fence, first, first_guard) = spawn_blocking(|| {
        let data = tempfile::tempdir().unwrap();
        let store = Store::open(data.path()).unwrap();
        store.lock().busy_timeout(Duration::ZERO).unwrap();
        let write_fence = store.capture_destructive_write_epoch();
        let first = record("claude-code", "first", Some(1_000));
        let guard = store
            .begin_session_write_at(write_fence, &first.key, &first.source_label)
            .unwrap();
        (data, store, write_fence, first, Arc::new(guard))
    })
    .await
    .unwrap();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let mut admission = IncrementalAdmission {
        io: AdmissionIo::Test {
            cancel: Arc::new(AtomicBool::new(false)),
            reports: reports.clone(),
            now: Arc::new(AtomicI64::new(1_000)),
            cancel_after_report: false,
            storage_app: None,
        },
        store: &store,
        previous_records: HashMap::new(),
        evidence_agents: Vec::new(),
        write_fence,
        error: None,
        outcomes: HashMap::new(),
        list_changed: false,
        #[cfg(feature = "cloud")]
        folder_counts_dirty: false,
    };
    assert!(admission.commit(&first_guard, &first, true).await);

    let database = database_path(data.path());
    let fixture_store = store.clone();
    static BUSY: Notify = Notify::const_new();
    let (blocker, second, second_guard) = spawn_blocking(move || {
        let second = record("claude-code", "second", Some(1_001));
        let guard = fixture_store
            .begin_session_write_at(write_fence, &second.key, &second.source_label)
            .unwrap();
        let blocker = Connection::open(database).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        fixture_store
            .lock()
            .busy_handler(Some(|_| {
                BUSY.notify_one();
                false
            }))
            .unwrap();
        (blocker, second, Arc::new(guard))
    })
    .await
    .unwrap();

    let events = crate::trace_capture::LogCapture::default();
    let capture = tracing::subscriber::set_default(events.clone());
    let saved = {
        let mut save = std::pin::pin!(admission.commit(&second_guard, &second, true));
        // A blocked BEGIN IMMEDIATE has no transaction to roll back.
        tokio::select! {
            biased;
            () = BUSY.notified() => {}
            result = &mut save => panic!("session write finished before contention: {result}"),
        }
        spawn_blocking(move || blocker.execute_batch("ROLLBACK").unwrap())
            .await
            .unwrap();
        save.await
    };
    drop(capture);
    assert!(saved);
    let recoveries = events.events("scan_store_recovered");
    assert_eq!(recoveries.len(), 1);
    assert_eq!(recoveries[0].fields["stage"], "\"save_session\"");
    assert_eq!(
        recoveries[0].fields["sqlite_code"],
        ffi::SQLITE_BUSY.to_string()
    );
    assert_eq!(recoveries[0].fields["retries"], "1");
    admission.finish().unwrap();
    spawn_blocking(move || {
        assert!(store.session(&first.key).unwrap().is_some());
        assert!(store.session(&second.key).unwrap().is_some());
        drop(store);
        data.close().unwrap();
    })
    .await
    .unwrap();
    let reports = reports.lock().unwrap();
    assert_eq!(
        reports
            .iter()
            .filter(|event| matches!(event, Observation::IndexChanged { .. }))
            .count(),
        2
    );
}

// SQLite's busy handler accepts a function pointer. Keep the other connection
// on this test thread and commit it only when the scan requests the writer.
thread_local! {
    static WRITER: RefCell<Option<Connection>> = const { RefCell::new(None) };
}

fn writer_committed() -> bool {
    WRITER.with_borrow(Option::is_none)
}

fn block_until_writer_wait(store: &Store, sql: &str) {
    let writer = Connection::open(database_path(store.state_dir())).unwrap();
    assert_eq!(
        writer
            .query_row("PRAGMA journal_mode", [], |row| row.get::<_, String>(0))
            .unwrap(),
        "wal"
    );
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    writer.execute_batch(sql).unwrap();
    assert!(WRITER.replace(Some(writer)).is_none());
    store
        .lock()
        .busy_handler(Some(|_| {
            let Some(writer) = WRITER.take() else {
                return false;
            };
            writer.execute_batch("COMMIT").is_ok()
        }))
        .unwrap();
}

#[test]
fn a_waiting_scan_checks_the_committed_binding_and_owner_before_saving() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(data.path()).unwrap();
    let session = record("claude-code", "contended", Some(1_000));
    store
        .upsert_sessions(std::slice::from_ref(&session), &[])
        .unwrap();
    for cancelled in [false, true] {
        let guard = store
            .begin_session_write(&session.key, &session.source_label)
            .unwrap();
        block_until_writer_wait(&store, "UPDATE session SET source_label = 'replacement'");
        let outcome = store
            .save_scanned_session(
                &guard,
                ScannedSession {
                    record: &session,
                    evidence_agents: &[],
                    source_confirmed: false,
                    folder_evidence: None,
                    checkout: None,
                },
                || cancelled && writer_committed(),
            )
            .unwrap();
        assert!(writer_committed());
        let rejection = if cancelled {
            SessionCommitRejection::Superseded
        } else {
            SessionCommitRejection::SourceChanged
        };
        assert_eq!(outcome, SessionCommitOutcome::Rejected(rejection));
        assert_eq!(
            store.session(&session.key).unwrap().unwrap().source_label,
            "replacement"
        );
    }
}

#[test]
fn a_waiting_delete_preserves_a_replacement_and_respects_cancellation() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(data.path()).unwrap();
    let session = record("claude-code", "replaced", Some(1000));
    store
        .upsert_sessions(std::slice::from_ref(&session), &[])
        .unwrap();
    let group = crate::store::ExcludedSessionGroup {
        source_kind: session.source_kind.clone(),
        source_label: session.source_label.clone(),
        cwd: None,
        project_root: "/synthetic/project".into(),
    };
    for (sql, rejection) in [
        (
            "UPDATE session SET incarnation = incarnation + 1",
            SessionCommitRejection::SourceChanged,
        ),
        ("", SessionCommitRejection::Superseded),
    ] {
        let guard = store
            .begin_session_write(&session.key, &session.source_label)
            .unwrap();
        block_until_writer_wait(&store, sql);
        let outcome = store
            .delete_scanned_session(&guard, Some(&group), || {
                rejection == SessionCommitRejection::Superseded && writer_committed()
            })
            .unwrap();
        assert!(writer_committed());
        assert_eq!(outcome, SessionCommitOutcome::Rejected(rejection));
        assert!(store.session(&session.key).unwrap().is_some());
        assert_eq!(
            store
                .lock()
                .query_row("SELECT COUNT(*) FROM excluded_session_group", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            0
        );
    }
}

#[test]
fn superseded_attempts_do_not_request_the_wal_writer() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(data.path()).unwrap();
    let session = record("claude-code", "superseded", Some(1000));
    let old = store
        .begin_session_write(&session.key, &session.source_label)
        .unwrap();
    let _current = store
        .begin_session_write(&session.key, &session.source_label)
        .unwrap();
    store.lock().busy_timeout(Duration::ZERO).unwrap();
    let writer = Connection::open(database_path(data.path())).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let expected = SessionCommitOutcome::Rejected(SessionCommitRejection::Superseded);
    assert_eq!(
        store
            .upsert_session_if_current(&old, &session, &[])
            .unwrap(),
        expected
    );
    assert_eq!(
        store.delete_scanned_session(&old, None, || false).unwrap(),
        expected
    );
}

#[test]
fn cancellation_during_a_writer_wait_preserves_fingerprint_work() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(data.path()).unwrap();
    store
        .lock()
        .execute(
            "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
            source_format, admission_revision, fingerprint_source_path,
            fingerprint_next_attempt_at_epoch, first_seen_at, last_seen_at)
         VALUES ('native', 'opencode', 'synthetic', 'providerDb', 'opencode:synthetic',
            '\"open_code_v2_sqlite\"', 'revision', '/synthetic/opencode.db',
            100, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    block_until_writer_wait(&store, "");
    assert!(
        store
            .claim_source_fingerprints(100, &HashSet::new(), 1, 100, writer_committed)
            .unwrap()
            .is_empty()
    );
    assert!(writer_committed());
    let work = store
        .claim_source_fingerprints(100, &HashSet::new(), 1, 100, || false)
        .unwrap();
    assert_eq!(work.len(), 1);
    block_until_writer_wait(&store, "");
    assert!(
        !store
            .complete_source_fingerprint(&work[0], "hash", 100, writer_committed)
            .unwrap()
    );
    assert!(writer_committed());
    assert!(
        store
            .pending_source_fingerprint(&work[0].key)
            .unwrap()
            .is_some()
    );
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), None);
}

#[test]
fn cancellation_during_a_writer_wait_discards_folder_deferrals() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(data.path()).unwrap();
    let session = record("claude-code", "deferred", Some(1000));
    let (rows, _) = store
        .upsert_sessions(std::slice::from_ref(&session), &[])
        .unwrap();
    let generation = store.repository_policy_snapshot().unwrap().generation;
    let path = antiburn_local::repositories::DeferredProtectedPath {
        protected_dir: "Documents".into(),
        cwd: "/synthetic/Documents/project".into(),
    };
    let changes = HashMap::from([(session.key, (rows[0].1, Some(path)))]);
    block_until_writer_wait(&store, "");
    assert_eq!(
        store
            .publish_session_project_deferrals_if_current(generation, &changes, || {
                !writer_committed()
            })
            .unwrap(),
        None
    );
    assert!(writer_committed());
    assert!(store.deferred_permission_dirs().unwrap().is_empty());
    assert!(
        store
            .publish_session_project_deferrals_if_current(generation, &changes, || true)
            .unwrap()
            .unwrap()
            .1
    );
}

#[test]
fn idle_scan_checks_do_not_require_the_wal_writer() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(data.path()).unwrap();
    let generation = store.repository_policy_snapshot().unwrap().generation;
    let reader = store.open_reader(Duration::ZERO).unwrap();
    let writer = Connection::open(database_path(data.path())).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(
        reader
            .claim_source_fingerprints(100, &HashSet::new(), 2, 100, || false)
            .unwrap()
            .is_empty()
    );
    assert!(
        reader
            .publish_session_project_deferrals_if_current(generation, &HashMap::new(), || true)
            .unwrap()
            .is_some()
    );
    assert!(reader.upsert_sessions(&[], &[]).unwrap().0.is_empty());
}

fn sqlite_failure(code: i32) -> anyhow::Error {
    anyhow::Error::new(Error::SqliteFailure(ffi::Error::new(code), None)).context("fixture write")
}

#[tokio::test(start_paused = true)]
async fn retries_are_bounded_and_permanent_failures_return_immediately() {
    for (code, expected_attempts) in [
        (ffi::SQLITE_BUSY_SNAPSHOT, 4),
        (ffi::SQLITE_LOCKED, 4),
        (ffi::SQLITE_FULL, 1),
        (ffi::SQLITE_READONLY, 1),
    ] {
        let attempts = Cell::new(0);
        let result = retry(
            "test",
            || false,
            || {
                attempts.set(attempts.get() + 1);
                std::future::ready(Err::<(), _>(sqlite_failure(code)))
            },
        )
        .await;
        assert!(result.is_err());
        assert_eq!(attempts.get(), expected_attempts);
    }
}

#[tokio::test(start_paused = true)]
async fn stop_during_backoff_prevents_another_attempt() {
    let stopped = Cell::new(false);
    let attempts = Cell::new(0);
    let failed = Notify::new();
    let (result, ()) = tokio::join!(
        retry(
            "test",
            || stopped.get(),
            || {
                attempts.set(attempts.get() + 1);
                failed.notify_one();
                std::future::ready(Err::<(), _>(sqlite_failure(ffi::SQLITE_BUSY)))
            }
        ),
        async {
            failed.notified().await;
            stopped.set(true);
        }
    );
    assert!(result.is_err());
    assert_eq!(attempts.get(), 1);
}
