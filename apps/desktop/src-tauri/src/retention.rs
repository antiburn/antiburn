//! Local session-data retention and its low-frequency scheduler.

use std::{
    path::PathBuf,
    time::{Duration, SystemTime, UNIX_EPOCH},
};

use anyhow::Result;
use tauri::{AppHandle, Manager};

use crate::store::{Revision, Store};

const CLEANUP_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// Delay the sweep and checkpoint until after launch.
const STORAGE_UPKEEP_DELAY: Duration = Duration::from_secs(10 * 60);

/// Reconcile exclusions before readers and scans can start. The retention
/// scheduler retries failed expiry work against the last committed index.
pub(crate) async fn open_store(data_dir: PathBuf) -> Result<Store> {
    // A previous process can still be closing the database. Drop the failed
    // connection before waiting. Never skip cleanup to expose sessions sooner.
    let mut delay = Duration::from_millis(100);
    let started = std::time::Instant::now();
    loop {
        match prepare_store(data_dir.clone()).await {
            Err(error) => {
                let Some(sqlite_code) = crate::storage_health::sqlite_contention(&error) else {
                    return Err(error);
                };
                if started.elapsed() >= Duration::from_secs(15) {
                    return Err(error);
                }
                if delay == Duration::from_millis(100) {
                    tracing::info!(event = "startup_waiting_for_store", sqlite_code);
                }
                tokio::time::sleep(delay).await;
                delay = (delay * 2).min(Duration::from_secs(1));
            }
            Ok(store) => return Ok(store),
        }
    }
}

async fn prepare_store(data_dir: PathBuf) -> Result<Store> {
    let store = crate::ssh_cleanup::open_store(data_dir).await?;
    let cleanup_store = store.clone();
    tauri::async_runtime::spawn_blocking(move || -> Result<()> {
        let excluded = crate::repositories::reconcile_startup_exclusions(&cleanup_store)?;
        let expired = match cleanup_store.apply_session_retention(unix_now()) {
            Ok((removed, _)) => removed,
            Err(error) => {
                tracing::warn!(event = "session_retention_failed", error = %error);
                0
            }
        };
        if excluded > 0 || expired > 0 {
            refresh_repository_counts(&cleanup_store);
        }
        Ok(())
    })
    .await??;
    Ok(store)
}

/// Repeat cleanup once per day after startup. Storage upkeep
/// starts after [`STORAGE_UPKEEP_DELAY`] and also repeats once per day.
pub fn spawn_scheduler(app: &AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval = tokio::time::interval_at(
            tokio::time::Instant::now() + CLEANUP_INTERVAL,
            CLEANUP_INTERVAL,
        );
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        tokio::time::sleep(STORAGE_UPKEEP_DELAY).await;
        run_blocking(&app, clear_leftover_rows).await;
        run_blocking(&app, checkpoint_wal).await;
        loop {
            interval.tick().await;
            run_blocking(&app, cleanup).await;
            run_blocking(&app, clear_leftover_rows).await;
            run_blocking(&app, checkpoint_wal).await;
        }
    })
}

/// Run SQLite work on a blocking worker, never on the async runtime.
async fn run_blocking(app: &AppHandle, work: fn(&AppHandle)) {
    let app = app.clone();
    if let Err(error) = tauri::async_runtime::spawn_blocking(move || work(&app)).await {
        tracing::warn!(event = "retention_task_failed", error = %error);
    }
}

fn clear_leftover_rows(app: &AppHandle) {
    let started = std::time::Instant::now();
    match app.state::<Store>().clear_leftover_rows() {
        Ok(removed) => tracing::info!(
            event = "leftover_rows_cleared",
            removed,
            elapsed_ms = started.elapsed().as_millis() as u64,
        ),
        Err(error) => tracing::warn!(event = "leftover_rows_failed", error = %error),
    }
}

fn checkpoint_wal(app: &AppHandle) {
    let started = std::time::Instant::now();
    match app.state::<Store>().checkpoint_wal() {
        Ok(checkpoint) => tracing::info!(
            event = "storage_upkeep",
            busy = checkpoint.busy,
            log_frames = checkpoint.log_frames,
            checkpointed_frames = checkpoint.checkpointed_frames,
            elapsed_ms = started.elapsed().as_millis() as u64,
        ),
        Err(error) => tracing::warn!(event = "storage_upkeep_failed", error = %error),
    }
}

/// Notify views and refresh derived repository counts after session removal.
/// `revision` is the store revision at or after the purge: every purged row
/// is absent at it.
pub fn note_removed(app: &AppHandle, removed: usize, revision: Revision) {
    if removed == 0 {
        return;
    }
    refresh_repository_counts(&app.state::<Store>());
    // Retention knows only the count, not the keys: a broad removal. The
    // registry checks every live entry that predates the revision.
    crate::session_lifecycle::report(
        app,
        crate::session_lifecycle::SyncObservation::Removed {
            scope: crate::session_lifecycle::RemovalScope::Broad,
            reason: crate::session_lifecycle::RemovalReason::Purged,
            revision,
        },
    );
}

fn refresh_repository_counts(store: &Store) {
    if let Err(error) = crate::repositories::refresh_session_counts(store) {
        tracing::warn!(event = "retention_repository_counts_failed", error = %error);
    }
}

fn cleanup(app: &AppHandle) {
    let result = app.state::<Store>().apply_session_retention(unix_now());
    match result {
        Ok((removed, revision)) => note_removed(app, removed, revision),
        Err(error) => tracing::warn!(event = "session_retention_failed", error = %error),
    }
}

pub fn unix_now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

#[cfg(test)]
#[path = "tests/startup_retention_integration_tests.rs"]
mod tests;
