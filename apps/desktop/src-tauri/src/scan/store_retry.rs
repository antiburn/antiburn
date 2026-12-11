use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use tokio::time::Instant;

use super::{Store, store_task};
use crate::storage_health::sqlite_contention;

const BACKOFF: [Duration; 3] = [
    Duration::from_millis(50),
    Duration::from_millis(150),
    Duration::from_millis(350),
];
const RETRY_WINDOW: Duration = Duration::from_secs(1);

/// Run a read or atomic write on the blocking pool. Each retry starts after the
/// previous call has released its connection and rolled back any transaction.
pub(super) async fn blocking<T: Send + 'static>(
    store: &Store,
    stage: &'static str,
    stopped: impl Fn() -> bool,
    operation: impl Fn(Store) -> anyhow::Result<T> + Send + Sync + 'static,
) -> anyhow::Result<T> {
    let operation = Arc::new(operation);
    retry(stage, stopped, || {
        let operation = Arc::clone(&operation);
        store_task(store, move |store| operation(store))
    })
    .await
}

/// Retry only SQLite contention. The short window is in addition to SQLite's
/// own busy handler. If that handler already waited, leave recovery to the
/// scheduler instead of making it wait again.
pub(super) async fn retry<T, F: Future<Output = anyhow::Result<T>>>(
    stage: &'static str,
    stopped: impl Fn() -> bool,
    mut operation: impl FnMut() -> F,
) -> anyhow::Result<T> {
    let started = Instant::now();
    let mut delays = BACKOFF.into_iter();
    let mut retries = 0;
    let mut last_busy_code = None;
    loop {
        let error = match operation().await {
            Ok(value) => {
                if let Some(sqlite_code) = last_busy_code {
                    ::tracing::info!(event = "scan_store_recovered", stage, sqlite_code, retries);
                }
                return Ok(value);
            }
            Err(error) => error,
        };
        let Some(code) = sqlite_contention(&error) else {
            return Err(error);
        };
        let Some(delay) = delays
            .next()
            .filter(|delay| started.elapsed() + *delay < RETRY_WINDOW)
        else {
            ::tracing::warn!(
                event = "scan_store_busy",
                stage,
                sqlite_code = code,
                retries
            );
            return Err(error);
        };
        if stopped() {
            return Err(error);
        }
        tokio::time::sleep(delay).await;
        if stopped() {
            return Err(error);
        }
        last_busy_code = Some(code);
        retries += 1;
    }
}

#[cfg(test)]
#[path = "tests/store_retry_integration_tests.rs"]
mod tests;
