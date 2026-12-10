use std::cell::Cell;
use std::collections::HashMap;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicI64},
};

use rusqlite::{Connection, Error, ffi};
use tokio::sync::Notify;

use super::{
    super::{AdmissionIo, IncrementalAdmission, tests::record},
    *,
};
use crate::session_lifecycle::Observation;
use crate::store::database_path;

#[tokio::test]
async fn a_busy_session_write_recovers_after_an_earlier_session_commits() {
    let data = tempfile::tempdir().unwrap();
    let store = Store::open(data.path()).unwrap();
    store.lock().busy_timeout(Duration::ZERO).unwrap();
    let reports = Arc::new(Mutex::new(Vec::new()));
    let mut admission = IncrementalAdmission {
        io: AdmissionIo::Test {
            cancel: Arc::new(AtomicBool::new(false)),
            reports: reports.clone(),
            now: Arc::new(AtomicI64::new(1_000)),
            cancel_after_report: false,
        },
        store: &store,
        previous_records: HashMap::new(),
        evidence_agents: Vec::new(),
        write_fence: store.capture_destructive_write_epoch(),
        error: None,
        outcomes: HashMap::new(),
        list_changed: false,
        #[cfg(feature = "cloud")]
        folder_counts_dirty: false,
    };
    let first = record("claude-code", "first", Some(1_000));
    let first_guard = Arc::new(
        store
            .begin_session_write(&first.key, &first.source_label)
            .unwrap(),
    );
    assert!(admission.commit(&first_guard, &first, true).await);

    let blocker = Connection::open(database_path(data.path())).unwrap();
    blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
    let second = record("claude-code", "second", Some(1_001));
    let second_guard = Arc::new(
        store
            .begin_session_write(&second.key, &second.source_label)
            .unwrap(),
    );
    let (saved, ()) = tokio::join!(admission.commit(&second_guard, &second, true), async {
        tokio::time::sleep(Duration::from_millis(100)).await;
        blocker.execute_batch("ROLLBACK").unwrap();
    });
    assert!(saved);
    admission.finish().unwrap();
    assert!(store.session(&first.key).unwrap().is_some());
    assert!(store.session(&second.key).unwrap().is_some());
    let reports = reports.lock().unwrap();
    assert_eq!(
        reports
            .iter()
            .filter(|event| matches!(event, Observation::IndexChanged { .. }))
            .count(),
        2
    );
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
