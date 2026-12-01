//! Bound synchronous Cloud work before it enters Tokio's blocking pool.

use std::sync::Arc;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, TryAcquireError};

/// A lane admits blocking operations in order. A running closure keeps its slot
/// if the caller stops waiting. Independent reads can use a separate lane.
#[derive(Clone)]
pub(super) struct BlockingWork(Arc<Semaphore>);

impl Default for BlockingWork {
    fn default() -> Self {
        Self::new(1)
    }
}

impl BlockingWork {
    pub(super) fn new(slots: usize) -> Self {
        Self(Arc::new(Semaphore::new(slots)))
    }

    pub(super) async fn run<T, F>(&self, operation: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, String> + Send + 'static,
    {
        let permit = self
            .0
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| "Cloud is unavailable.".to_owned())?;
        Self::spawn(permit, operation).await
    }

    /// Read exact worker-owned state only when it can run immediately. The
    /// caller supplies a published view when that worker is running.
    pub(super) async fn try_run<T, F>(&self, operation: F) -> Result<Option<T>, String>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, String> + Send + 'static,
    {
        match self.0.clone().try_acquire_owned() {
            Ok(permit) => Self::spawn(permit, operation).await.map(Some),
            Err(TryAcquireError::NoPermits) => Ok(None),
            Err(TryAcquireError::Closed) => Err("Cloud is unavailable.".into()),
        }
    }

    async fn spawn<T, F>(permit: OwnedSemaphorePermit, operation: F) -> Result<T, String>
    where
        T: Send + 'static,
        F: FnOnce() -> Result<T, String> + Send + 'static,
    {
        tauri::async_runtime::spawn_blocking(move || {
            let _permit = permit;
            operation()
        })
        .await
        .map_err(|_| "Cloud is unavailable.".to_owned())?
    }
}

#[cfg(test)]
#[path = "tests/work_tests.rs"]
mod tests;
