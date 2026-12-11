use std::cell::Cell;
use std::collections::HashMap;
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
use crate::store::database_path;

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
    let write_rolled_back = Arc::new(Notify::new());
    let rollback_signal = write_rolled_back.clone();
    let (blocker, second, second_guard) = spawn_blocking(move || {
        let second = record("claude-code", "second", Some(1_001));
        let guard = fixture_store
            .begin_session_write_at(write_fence, &second.key, &second.source_label)
            .unwrap();
        let blocker = Connection::open(database).unwrap();
        blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
        fixture_store
            .lock()
            .rollback_hook(Some(move || rollback_signal.notify_one()));
        (blocker, second, Arc::new(guard))
    })
    .await
    .unwrap();

    let events = crate::trace_capture::LogCapture::default();
    let capture = tracing::subscriber::set_default(events.clone());
    let saved = {
        let mut save = std::pin::pin!(admission.commit(&second_guard, &second, true));
        // Wait for the failed write to roll back before releasing the writer lock.
        tokio::select! {
            biased;
            () = write_rolled_back.notified() => {}
            result = &mut save => panic!("session write finished before rollback: {result}"),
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
