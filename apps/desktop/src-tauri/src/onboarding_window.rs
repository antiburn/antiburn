//! Own the native onboarding window and its renderer lifecycle.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager, WebviewUrl, WebviewWindow, WebviewWindowBuilder};
use tokio::sync::watch;

use crate::store::{OnboardingState, Store};
use crate::window_lifecycle::{self, ManagedWindowReadiness};
use crate::window_placement::{center_on_active_monitor, resize_on_current_monitor};
use crate::window_readiness::{OpenAction, WindowReadiness, renderer_generation_script};

pub(crate) const LABEL: &str = "onboarding";
const URL: &str = "onboarding.html";
const VISIBILITY_EVENT: &str = "onboarding:visibility";
const WIDTH: f64 = 860.0;
const HEIGHT: f64 = 620.0;
const PRESENTATION_TIMEOUT: Duration = Duration::from_secs(10);
const PRESENTATION_ERROR: &str = "The Sessions window could not open.";

pub(crate) struct OnboardingWindowState {
    completion: watch::Sender<u64>,
    transition: Mutex<()>,
    promotion_later_session: AtomicBool,
    dismissal_recorded: AtomicBool,
    readiness: Mutex<WindowReadiness>,
    main_presentation_changed: watch::Sender<()>,
}

impl OnboardingWindowState {
    pub(crate) fn load(store: &Store) -> Self {
        let completed = store.onboarding_state().unwrap_or_default() == OnboardingState::Completed;
        Self {
            completion: watch::channel(u64::from(completed)).0,
            transition: Mutex::default(),
            promotion_later_session: AtomicBool::new(completed),
            dismissal_recorded: AtomicBool::new(false),
            readiness: Mutex::default(),
            main_presentation_changed: watch::channel(()).0,
        }
    }

    #[cfg(debug_assertions)]
    fn reset(&self, store: &Store) -> anyhow::Result<()> {
        let _transition = self
            .transition
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        store.reset_onboarding()?;
        self.set_completed(false);
        self.promotion_later_session.store(false, Ordering::Release);
        self.dismissal_recorded.store(false, Ordering::Release);
        self.readiness().reset();
        Ok(())
    }

    pub(crate) fn promotion_later_session(&self) -> bool {
        self.promotion_later_session.load(Ordering::Acquire)
    }

    pub(crate) fn completed(&self) -> bool {
        self.completed_revision().is_some()
    }

    /// Return the current revision when onboarding is complete.
    fn completed_revision(&self) -> Option<u64> {
        let revision = *self.completion.borrow();
        (revision % 2 == 1).then_some(revision)
    }

    /// Reject progress writes from a renderer that no longer owns setup.
    pub(crate) fn check_renderer(&self, generation: u64) -> anyhow::Result<()> {
        anyhow::ensure!(
            self.readiness().active_generation() == Some(generation),
            "This setup window has been replaced."
        );
        Ok(())
    }

    /// Save progress and open the completion gate while serialized with Reset.
    pub(crate) fn save(
        &self,
        store: &Store,
        generation: u64,
        requested: OnboardingState,
    ) -> anyhow::Result<(OnboardingState, OnboardingState, u64)> {
        let _transition = self
            .transition
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        self.check_renderer(generation)?;
        let (previous, saved) = store.set_onboarding_state(requested).inspect_err(|error| {
            tracing::warn!(
                event = "onboarding_progress_save_failed",
                completing = requested == OnboardingState::Completed,
                io_kind = ?error.downcast_ref::<std::io::Error>().map(std::io::Error::kind),
            );
        })?;
        if saved == OnboardingState::Completed && !self.completed() {
            self.set_completed(true);
        }
        Ok((previous, saved, *self.completion.borrow()))
    }

    // Odd revisions indicate completion. Each transition invalidates requests from the previous revision.
    fn set_completed(&self, completed: bool) {
        self.completion.send_if_modified(|revision| {
            if (*revision % 2 == 1) == completed {
                return false;
            }
            *revision += 1;
            true
        });
    }
}

impl ManagedWindowReadiness for OnboardingWindowState {
    fn readiness(&self) -> MutexGuard<'_, WindowReadiness> {
        self.readiness
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

pub(crate) fn is_completed(app: &AppHandle) -> bool {
    app.try_state::<OnboardingWindowState>()
        .is_some_and(|state| state.completed())
}

pub(crate) fn completion_revision(app: &AppHandle) -> Option<u64> {
    app.try_state::<OnboardingWindowState>()
        .map(|state| *state.completion.borrow())
}

/// Restart the native onboarding flow from Welcome in development builds.
#[cfg(debug_assertions)]
pub(crate) fn reset(app: &AppHandle) -> anyhow::Result<()> {
    app.state::<OnboardingWindowState>()
        .reset(&app.state::<Store>())?;
    let window_app = app.clone();
    app.run_on_main_thread(move || {
        if reopen_after_reset(&window_app).is_err() {
            tracing::warn!(event = "onboarding_reopen_failed");
        }
    })?;
    Ok(())
}

#[cfg(debug_assertions)]
fn reopen_after_reset(app: &AppHandle) -> anyhow::Result<()> {
    crate::popover::retire_for_onboarding(app);
    crate::main_window::reset_for_onboarding(app);
    crate::tray::sync_onboarding(app);
    app.emit("onboarding:changed", ())?;
    open(app)?;
    Ok(())
}

/// Open a fresh renderer or focus the current window.
pub(crate) fn open(app: &AppHandle) -> tauri::Result<()> {
    let state = app.state::<OnboardingWindowState>();
    let existing = app.get_webview_window(LABEL);
    let action = {
        let mut readiness = state.readiness();
        if existing.is_none() {
            readiness.reset();
        }
        readiness.request_open(Instant::now())
    };
    match (existing, action) {
        (Some(window), OpenAction::Reveal) => show(&window),
        (
            Some(window),
            OpenAction::StartLoading { generation } | OpenAction::Rebuild { generation },
        ) => {
            state.readiness().defer_build_until_destroyed(generation);
            if let Err(error) = window.destroy() {
                window_lifecycle::cancel_load::<OnboardingWindowState>(app, generation);
                return Err(error);
            }
            Ok(())
        }
        (None, OpenAction::StartLoading { generation }) => build(app, generation),
        _ => Ok(()),
    }
}

pub(crate) fn rebuild_after_destroy(app: &AppHandle) {
    if app.get_webview_window(LABEL).is_some() {
        return;
    }
    if let Some(generation) =
        window_lifecycle::begin_deferred_build::<OnboardingWindowState>(app, Instant::now())
        && !app.state::<OnboardingWindowState>().completed()
        && let Err(error) = build(app, generation)
    {
        ::tracing::warn!(event = "onboarding_window_rebuild_failed", error = %error);
    }
}

fn build(app: &AppHandle, generation: u64) -> tauri::Result<()> {
    app.state::<OnboardingWindowState>()
        .dismissal_recorded
        .store(false, Ordering::Release);
    let scale = crate::interface_scale::current(app);
    let (width, height) = preferred_dimensions(scale);
    let builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::App(URL.into()))
        .initialization_script(crate::interface_scale::append_initialization_script(
            renderer_generation_script(generation),
            scale,
        ))
        .title("Welcome to antiburn")
        .inner_size(width, height)
        .resizable(false)
        .maximizable(false)
        .zoom_hotkeys_enabled(false)
        .visible(false)
        .on_page_load(move |window, payload| {
            #[cfg(feature = "memory-probe")]
            if payload.event() == tauri::webview::PageLoadEvent::Finished {
                crate::memory_probe::report_web_content(&window, generation);
            }
            window_lifecycle::trace_page_load::<OnboardingWindowState>(window, payload, LABEL);
        });
    #[cfg(target_os = "macos")]
    let builder = builder
        .title_bar_style(tauri::TitleBarStyle::Overlay)
        .hidden_title(true);

    let window = match builder.build() {
        Ok(window) => window,
        Err(error) => {
            window_lifecycle::cancel_load::<OnboardingWindowState>(app, generation);
            return Err(error);
        }
    };
    if let Err(error) = crate::interface_scale::apply_window(&window, scale) {
        ::tracing::warn!(event = "interface_scale_apply_failed", window = LABEL, error = %error);
    }
    center_on_active_monitor(&window, width, height);
    window_lifecycle::arm_stale_warning::<OnboardingWindowState>(app, generation, LABEL);
    Ok(())
}

fn preferred_dimensions(scale: crate::interface_scale::InterfaceScale) -> (f64, f64) {
    (WIDTH * scale.factor(), HEIGHT * scale.factor())
}

pub(crate) fn reconcile_interface_scale(
    app: &AppHandle,
    scale: crate::interface_scale::InterfaceScale,
) -> tauri::Result<()> {
    let Some(window) = app.get_webview_window(LABEL) else {
        return Ok(());
    };
    let (width, height) = preferred_dimensions(scale);
    resize_on_current_monitor(&window, width, height)
}

pub(crate) fn renderer_ready(window: &WebviewWindow, generation: u64) {
    let ready_window = window.clone();
    if let Err(error) = window.run_on_main_thread(move || {
        if window_lifecycle::renderer_ready::<OnboardingWindowState>(
            ready_window.app_handle(),
            LABEL,
            generation,
            Instant::now(),
        ) && let Err(error) = show(&ready_window)
        {
            ::tracing::warn!(event = "onboarding_window_reveal_failed", error = %error);
        }
    }) {
        ::tracing::warn!(event = "onboarding_window_reveal_failed", error = %error);
    }
}

fn show(window: &WebviewWindow) -> tauri::Result<()> {
    window.show()?;
    window.unminimize()?;
    window.set_focus()?;
    emit_visibility_changed(window);
    Ok(())
}

pub(crate) fn emit_visibility_changed(window: &WebviewWindow) {
    emit_visibility(window, crate::main_window::is_visible(window));
}

pub(crate) fn on_close_requested(window: &WebviewWindow) {
    emit_visibility(window, false);
    let app = window.app_handle().clone();
    let state = app.state::<OnboardingWindowState>();
    if state.completed() || state.dismissal_recorded.swap(true, Ordering::AcqRel) {
        return;
    }
    tauri::async_runtime::spawn_blocking(move || {
        if let Ok(state) = app.state::<Store>().onboarding_state() {
            crate::analytics::record_onboarding_dismissed(&app, state);
        }
    });
}

fn emit_visibility(window: &WebviewWindow, visible: bool) {
    if let Err(error) = window.emit_to(LABEL, VISIBILITY_EVENT, visible) {
        ::tracing::debug!(event = "onboarding_window_visibility_emit_failed", error = %error);
    }
}

#[tauri::command]
pub(crate) fn get_onboarding_window_visible(window: WebviewWindow) -> bool {
    window.label() == LABEL && crate::main_window::is_visible(&window)
}

pub(crate) fn notify_main_presentation_changed(app: &AppHandle) {
    if let Some(state) = app.try_state::<OnboardingWindowState>() {
        state.main_presentation_changed.send_replace(());
    }
}

/// Keep onboarding open until Sessions is visible.
pub(crate) async fn finish(app: &AppHandle, completion: u64) -> Result<(), String> {
    use crate::main_window::{self, on_main_value};

    let mut changes = app
        .state::<OnboardingWindowState>()
        .main_presentation_changed
        .subscribe();
    let revision = on_main_value(app, move |app| {
        if !is_completed(app) || completion_revision(app) != Some(completion) {
            return Err(PRESENTATION_ERROR.to_owned());
        }
        crate::tray::sync_onboarding(app);
        crate::notifications::maybe_initialize_authorization(app);
        main_window::open_sessions_after_onboarding(app)
    })
    .await??;

    let deadline = Instant::now() + PRESENTATION_TIMEOUT;
    let wait = async {
        loop {
            if on_main_value(app, move |app| {
                if completion_revision(app) != Some(completion) {
                    return Err(PRESENTATION_ERROR.to_owned());
                }
                close_after_main_presentation(app, deadline, revision)
            })
            .await??
            {
                return Ok(());
            }
            changes
                .changed()
                .await
                .map_err(|_| PRESENTATION_ERROR.to_owned())?;
        }
    };
    tokio::time::timeout(PRESENTATION_TIMEOUT, wait)
        .await
        .map_err(|_| PRESENTATION_ERROR.to_owned())?
}

fn close_after_main_presentation(
    app: &AppHandle,
    deadline: Instant,
    revision: u64,
) -> Result<bool, String> {
    if Instant::now() >= deadline || !crate::main_window::has_presented_target(app, revision) {
        return Ok(false);
    }
    let sessions = app
        .get_webview_window(crate::main_window::LABEL)
        .ok_or(PRESENTATION_ERROR)?;
    sessions.set_focus().map_err(|error| error.to_string())?;
    if let Some(window) = app.get_webview_window(LABEL) {
        emit_visibility(&window, false);
        window.destroy().map_err(|error| error.to_string())?;
    }
    Ok(true)
}

#[cfg(test)]
#[path = "tests/onboarding_window_integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn onboarding_capability_is_scoped_to_its_window() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/onboarding.json")).unwrap();
        assert_eq!(capability["windows"], serde_json::json!([LABEL]));
        let permissions = capability["permissions"].as_array().unwrap();
        for required in [
            "allow-get-onboarding-state",
            "allow-get-local-tools-status",
            "allow-open-settings-window",
            "allow-set-onboarding-state",
            "allow-get-onboarding-window-visible",
            "allow-get-settings",
            "allow-set-interface-scale",
            "allow-note-interaction",
            "allow-window-ready",
        ] {
            assert!(permissions.contains(&serde_json::json!(required)));
        }
        for excluded in [
            "default",
            "allow-set-settings",
            "allow-scan-now",
            "allow-get-cli-install-state",
            "allow-test-cli-installation",
            "allow-repair-cli-installation",
        ] {
            assert!(!permissions.contains(&serde_json::json!(excluded)));
        }
        for config in [
            include_str!("../tauri.conf.json"),
            include_str!("../tauri.debug.conf.json"),
        ] {
            let config: serde_json::Value = serde_json::from_str(config).unwrap();
            assert!(
                config["app"]["security"]["capabilities"]
                    .as_array()
                    .unwrap()
                    .contains(&capability["identifier"])
            );
        }
    }
}

/// Let only the debug preview label reveal, drag, or close its own native window.
/// These UI operations cannot mutate credentials, onboarding progress, or sources.
#[tauri::command]
#[cfg(feature = "cloud")]
pub(crate) fn cloud_preview_window(window: WebviewWindow, action: &str) -> Result<(), String> {
    if !cfg!(debug_assertions) || window.label() != "cloud-dev" {
        return Err("Cloud preview is unavailable.".to_owned());
    }
    let result = match action {
        "ready" => window.show().and_then(|()| window.set_focus()),
        "close" => window.destroy(),
        "drag" => window.start_dragging(),
        _ => return Err("Unknown preview action.".to_owned()),
    };
    result.map_err(|error| error.to_string())
}
