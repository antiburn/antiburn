use super::*;
use std::{sync::mpsc, time::Duration};
use tokio::sync::oneshot;

#[tokio::test]
async fn cloud_changes_wait_off_thread_and_reads_can_finish_first() {
    let changes = BlockingWork::default();
    let reads = BlockingWork::new(2);
    let running = changes.clone();
    let (started, start) = oneshot::channel();
    let (release, wait) = mpsc::channel();
    let runtime_thread = std::thread::current().id();
    let first = tokio::spawn(async move {
        running
            .run(move || {
                assert_ne!(std::thread::current().id(), runtime_thread);
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5))
                    .map_err(|_| "test release".to_owned())
            })
            .await
    });
    start.await.unwrap();
    assert_eq!(
        changes
            .try_run::<(), _>(|| panic!("the sync worker is still running"))
            .await
            .unwrap(),
        None
    );
    let second = tokio::spawn(async move { changes.run(|| Ok("saved")).await });
    assert_eq!(reads.run(|| Ok("read")).await.unwrap(), "read");
    assert!(!second.is_finished());
    release.send(()).unwrap();
    first.await.unwrap().unwrap();
    assert_eq!(second.await.unwrap().unwrap(), "saved");
}

#[tokio::test]
async fn cloud_cancelled_awaiter_cannot_admit_a_second_change() {
    let work = BlockingWork::default();
    let running = work.clone();
    let (started, start) = oneshot::channel();
    let (release, wait) = mpsc::channel();
    let caller = tokio::spawn(async move {
        running
            .run(move || {
                started.send(()).unwrap();
                wait.recv_timeout(Duration::from_secs(5))
                    .map_err(|_| "test release".to_owned())
            })
            .await
    });
    start.await.unwrap();
    caller.abort();
    assert!(caller.await.unwrap_err().is_cancelled());
    assert_eq!(work.0.available_permits(), 0);
    release.send(()).unwrap();
    work.run(|| Ok(())).await.unwrap();
}

#[tokio::test]
async fn cloud_lazy_sqlite_setup_runs_off_runtime_and_retries_failed_initialization() {
    let runtime_thread = std::thread::current().id();
    BlockingWork::default()
        .run(move || {
            use std::sync::atomic::{AtomicBool, Ordering};
            assert_ne!(std::thread::current().id(), runtime_thread);
            let directory = tempfile::tempdir().unwrap();
            let store = crate::store::Store::open_in_memory(directory.path()).unwrap();
            let ready = AtomicBool::new(false);
            assert!(store.cloud_draft("account", "personal").is_err());
            store
                .lock()
                .execute_batch("CREATE TABLE cloud_sync_job (invalid INTEGER);")
                .unwrap();
            assert!(super::super::ensure_cloud_setup(&ready, &store).is_err());
            assert!(!ready.load(Ordering::Acquire));
            assert!(store.cloud_draft("account", "personal").is_err());
            store
                .lock()
                .execute_batch("DROP TABLE cloud_sync_job;")
                .unwrap();
            super::super::ensure_cloud_setup(&ready, &store)?;
            assert!(ready.load(Ordering::Acquire));
            assert_eq!(store.cloud_draft("account", "personal").unwrap(), None);
            Ok(())
        })
        .await
        .unwrap();
}
