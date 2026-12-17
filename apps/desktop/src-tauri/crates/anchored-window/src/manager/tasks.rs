use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::Serialize;
#[cfg(not(target_os = "macos"))]
use tauri::Emitter;

use crate::REQUEST_EVENT;
use crate::geometry::CursorProximity;
use crate::lifecycle::Lifecycle;
use crate::model::AnchoredWindowRenderRequest;
use crate::platform;

use super::{AnchoredWindowManager, Inner};

const CURSOR_POLL_INTERVAL: Duration = Duration::from_millis(50);

pub(super) struct CursorExitTracker {
    bridge_delay: Duration,
    outside_delay: Duration,
    started_at: Option<Instant>,
    outside_since: Option<Instant>,
    engaged: bool,
}

impl CursorExitTracker {
    pub(super) fn new(bridge_delay: Duration, outside_delay: Duration) -> Self {
        Self {
            bridge_delay,
            outside_delay,
            started_at: None,
            outside_since: None,
            engaged: false,
        }
    }

    pub(super) fn update(&mut self, now: Instant, proximity: Option<CursorProximity>) -> bool {
        let started_at = *self.started_at.get_or_insert(now);
        if !self.engaged {
            if proximity == Some(CursorProximity::Inside) {
                self.engaged = true;
                return false;
            }
            if proximity.is_none() {
                return false;
            }
            return now.checked_duration_since(started_at).unwrap_or_default() >= self.bridge_delay;
        }

        match proximity {
            Some(CursorProximity::Inside | CursorProximity::WithinTolerance) | None => {
                self.outside_since = None;
                false
            }
            Some(CursorProximity::Outside) => {
                let outside_since = *self.outside_since.get_or_insert(now);
                now.checked_duration_since(outside_since)
                    .unwrap_or_default()
                    >= self.outside_delay
            }
        }
    }
}

impl<T, P> AnchoredWindowManager<T, P>
where
    T: Clone + PartialEq + Send + Sync + Serialize + 'static,
    P: Clone + Send + Sync + Serialize + 'static,
{
    /// Delay concealment so the pointer can cross from the anchor to the companion.
    pub fn conceal_after(&self, app: &tauri::AppHandle, delay: Duration) {
        let Some((generation, task_token)) = self.reserve_conceal_task() else {
            return;
        };
        let manager = Arc::downgrade(&self.inner);
        let app_handle = app.clone();
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let task = tauri::async_runtime::spawn(async move {
            if start_rx.await.is_ok() {
                Self::run_delayed_conceal(manager, app_handle, delay, generation, task_token).await;
            }
        });
        let installed = self.install_task_when(task_token, task, |lifecycle| {
            lifecycle.generation == generation && lifecycle.target.is_some()
        });
        if installed && start_tx.send(()).is_err() {
            tracing::warn!("the anchored-window concealment task stopped before startup");
        }
    }

    fn reserve_conceal_task(&self) -> Option<(u64, u64)> {
        let mut lifecycle = self.lock_lifecycle();
        lifecycle.target.as_ref()?;
        let generation = lifecycle.generation;
        let task_token = lifecycle.reserve_task();
        Some((generation, task_token))
    }

    async fn run_delayed_conceal(
        manager: Weak<Inner<T, P>>,
        app: tauri::AppHandle,
        delay: Duration,
        generation: u64,
        task_token: u64,
    ) {
        let Some(pointer_exit) = manager
            .upgrade()
            .and_then(|inner| inner.config.pointer_exit)
        else {
            tokio::time::sleep(delay).await;
            if !Self::wait_for_cursor_exit(&manager, |owner| owner.cursor_is_over_companion(&app))
                .await
            {
                return;
            }
            let Some(inner) = manager.upgrade() else {
                return;
            };
            Self { inner }.dispatch_frame(&app, move |manager, app| {
                manager.finish_scheduled_conceal(app, generation, task_token);
            });
            return;
        };

        if !Self::wait_for_cursor_policy(&manager, delay, pointer_exit.outside_delay, |owner| {
            owner.cursor_location(&app, pointer_exit.edge_tolerance)
        })
        .await
        {
            return;
        }
        let Some(inner) = manager.upgrade() else {
            return;
        };
        Self { inner }.dispatch_frame(&app, move |manager, app| {
            manager.finish_scheduled_conceal(app, generation, task_token);
        });
    }

    pub(super) async fn wait_for_cursor_policy(
        manager: &Weak<Inner<T, P>>,
        bridge_delay: Duration,
        outside_delay: Duration,
        mut cursor_location: impl FnMut(&Self) -> Option<CursorProximity>,
    ) -> bool {
        let mut tracker = CursorExitTracker::new(bridge_delay, outside_delay);
        loop {
            let location = {
                let Some(inner) = manager.upgrade() else {
                    return false;
                };
                cursor_location(&Self { inner })
            };
            if tracker.update(Instant::now(), location) {
                return true;
            }
            tokio::time::sleep(CURSOR_POLL_INTERVAL).await;
        }
    }

    fn finish_scheduled_conceal(&self, app: &tauri::AppHandle, generation: u64, task_token: u64) {
        let _frame_update = self.lock_frame_update();
        let transition = {
            let mut lifecycle = self.lock_lifecycle();
            lifecycle
                .conceal_scheduled(generation, task_token)
                .map(|request| (request, lifecycle.renderer_ready))
        };
        let Some((_request, ready)) = transition else {
            return;
        };
        let render_request = self.lock_lifecycle().render_request();
        if let Err(error) = self.emit_state(app) {
            tracing::warn!(%error, "failed to emit anchored-window concealment state");
        }
        if let Err(error) = self.deliver_conceal_request(app, &render_request, ready) {
            tracing::warn!(%error, "failed to deliver anchored-window concealment");
        }
    }

    pub(super) async fn wait_for_cursor_exit(
        manager: &Weak<Inner<T, P>>,
        mut cursor_is_inside: impl FnMut(&Self) -> Option<bool>,
    ) -> bool {
        loop {
            let cursor_is_inside = {
                let Some(inner) = manager.upgrade() else {
                    return false;
                };
                cursor_is_inside(&Self { inner })
            };
            if let Some(false) = cursor_is_inside {
                return true;
            }
            tokio::time::sleep(Duration::from_millis(150)).await;
        }
    }

    pub(super) fn deliver_conceal_request(
        &self,
        app: &tauri::AppHandle,
        request: &AnchoredWindowRenderRequest<T, P>,
        renderer_ready: bool,
    ) -> tauri::Result<()> {
        let Some(window) = self.companion(app) else {
            if self.lock_lifecycle().concealed(request.generation) {
                self.emit_state(app)?;
            }
            return Ok(());
        };
        if !renderer_ready {
            platform::hide(&window)?;
            if self.lock_lifecycle().concealed(request.generation) {
                let emit_result = self.emit_state(app);
                self.schedule_renderer_retirement(app, request.generation);
                emit_result?;
            }
            return Ok(());
        }

        self.install_conceal_fallback(app, request.generation);
        window.emit(REQUEST_EVENT, request)?;
        let delivered = self.lock_lifecycle().mark_delivered(request.generation);
        debug_assert!(
            delivered,
            "the frame update serializes concealment delivery"
        );
        Ok(())
    }

    fn force_concealed(&self, app: &tauri::AppHandle, generation: u64, task_token: u64) {
        let _frame_update = self.lock_frame_update();
        if !self
            .lock_lifecycle()
            .fallback_task_is_current(generation, task_token)
        {
            return;
        }
        if let Some(window) = self.companion(app)
            && let Err(error) = platform::hide(&window)
        {
            tracing::warn!(%error, "failed to hide anchored window after fallback");
            return;
        }
        let concealed = self
            .lock_lifecycle()
            .fallback_concealed(generation, task_token);
        if concealed {
            if let Err(error) = self.emit_state(app) {
                tracing::warn!(%error, "failed to emit anchored-window fallback state");
            }
            self.schedule_renderer_retirement(app, generation);
        }
    }

    fn install_conceal_fallback(&self, app: &tauri::AppHandle, generation: u64) {
        let Some(task_token) = self.reserve_fallback_task(generation) else {
            return;
        };
        let manager = Arc::downgrade(&self.inner);
        let app_handle = app.clone();
        let delay = self.inner.config.conceal_fallback;
        let (start_tx, start_rx) = tokio::sync::oneshot::channel();
        let task = tauri::async_runtime::spawn(async move {
            if start_rx.await.is_err() {
                return;
            }
            tokio::time::sleep(delay).await;
            if let Some(inner) = manager.upgrade() {
                Self { inner }.dispatch_frame(&app_handle, move |manager, app| {
                    manager.force_concealed(app, generation, task_token);
                });
            }
        });
        let installed = self.install_task_when(task_token, task, |lifecycle| {
            lifecycle.fallback_is_current(generation)
        });
        if installed && start_tx.send(()).is_err() {
            tracing::warn!("the anchored-window fallback task stopped before startup");
        }
    }

    fn reserve_fallback_task(&self, generation: u64) -> Option<u64> {
        let mut lifecycle = self.lock_lifecycle();
        lifecycle
            .fallback_is_current(generation)
            .then(|| lifecycle.reserve_task())
    }

    fn install_task_when(
        &self,
        task_token: u64,
        task: tauri::async_runtime::JoinHandle<()>,
        is_current: impl FnOnce(&Lifecycle<T, P>) -> bool,
    ) -> bool {
        let result = {
            let mut lifecycle = self.lock_lifecycle();
            if is_current(&lifecycle) {
                lifecycle.install_task(task_token, task)
            } else {
                Err(task)
            }
        };
        match result {
            Ok(()) => true,
            Err(task) => {
                task.abort();
                false
            }
        }
    }
}
