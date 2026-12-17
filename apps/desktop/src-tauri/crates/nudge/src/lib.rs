//! `antiburn-nudge` — a self-contained, cross-platform floating **notification**
//! for the antiburn desktop app.
//!
//! This crate is the **mechanism**: it owns the notification window, positions it
//! at the OS-native corner, shows it without stealing focus, pushes a [`Nudge`]
//! payload to the notification webview, and reports which CTA was clicked back to
//! the app via a caller-supplied callback. The app decides when to send a
//! nudge and where each action goes.
//!
//! The seam between crate and app is intentionally tiny:
//! - [`NudgeManager::with_placement`] — created once at app setup with callbacks.
//! - [`NudgeManager::show`] / [`NudgeManager::dismiss`].
//! - the [`commands::nudge_action`] / [`commands::nudge_dismiss`] commands the
//!   notification webview calls.
//!
//! The crate↔frontend contract is two strings: the window label [`NUDGE_LABEL`]
//! and the [`NUDGE_SHOW_EVENT`] event carrying a [`Nudge`] and its generation.
//!
//! Types use the default `Wry` runtime — this is an in-repo crate for the
//! antiburn app, so there's no need to be generic over the runtime.

pub mod commands;
mod gate;
mod geometry;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
pub mod model;
#[cfg(windows)]
mod win;
mod window;

use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, TryLockError};
use std::time::Duration;

use tauri::{AppHandle, Emitter, Manager};

pub use gate::{NotificationGate, NotificationGateState};
pub use model::{Nudge, NudgeAction, NudgeActionEvent, NudgeActionTarget, NudgeKind, NudgeTone};

/// Register the platform support this crate needs while building the Tauri app.
///
/// On macOS this installs the `tauri-nspanel` plugin so the notification window
/// can be subclassed into a non-activating floating `NSPanel` (it never steals
/// key focus). A no-op on other platforms. Call once, before `.run()`.
pub fn register<R: tauri::Runtime>(builder: tauri::Builder<R>) -> tauri::Builder<R> {
    #[cfg(target_os = "macos")]
    {
        builder.plugin(tauri_nspanel::init())
    }
    #[cfg(not(target_os = "macos"))]
    {
        builder
    }
}

/// The notification window's label. The frontend renders the notification view
/// when its window has this label.
pub const NUDGE_LABEL: &str = "nudge";

/// The webview accepts only events newer than its last displayed generation.
pub const NUDGE_SHOW_EVENT: &str = "nudge:show";

/// Event emitted to the notification webview carrying a `bool`: whether the
/// cursor is currently over the notification.
///
/// macOS only, and deliberately not a replacement for the webview's own
/// `mouseenter`/`mouseleave` — a backstop for the states in which those never
/// fire because AppKit is routing mouse-moved events to some other antiburn
/// window that holds key (see `macos::start_hover_watch`). The frontend treats
/// whichever signal arrives first as the hover edge and ignores the other.
pub const NUDGE_HOVER_EVENT: &str = "nudge:hover";

type ActionCallback = Arc<dyn Fn(NudgeActionEvent) + Send + Sync + 'static>;
type PlacementProvider = Arc<dyn Fn() -> NudgePlacement + Send + Sync + 'static>;
pub(crate) type KeyCallback = Arc<dyn Fn() + Send + Sync + 'static>;

#[derive(Default)]
pub(crate) struct ExpectedKeyRelease(AtomicU64);

impl ExpectedKeyRelease {
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn arm(&self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }

    fn take(&self) -> bool {
        self.0
            .fetch_update(Ordering::SeqCst, Ordering::SeqCst, |pending| {
                pending.checked_sub(1)
            })
            .is_ok()
    }
}

/// Leave enough time for a dismissing IPC command to return before destroying
/// the webview that sent it. A replacement nudge cancels the task.
const TEARDOWN_DELAY: Duration = Duration::from_secs(1);

#[derive(Default)]
struct TeardownGeneration(AtomicU64);

impl TeardownGeneration {
    fn advance(&self) -> u64 {
        self.0.fetch_add(1, Ordering::SeqCst) + 1
    }

    fn is_current(&self, generation: u64) -> bool {
        self.0.load(Ordering::SeqCst) == generation
    }

    fn current(&self) -> u64 {
        self.0.load(Ordering::SeqCst)
    }
}

/// Keep the payload and its generation together. A replacement advances the
/// teardown counter before it can publish its payload.
#[derive(Clone, serde::Serialize)]
struct PendingNudge {
    #[serde(flatten)]
    nudge: Nudge,
    generation: u64,
}

impl PendingNudge {
    fn generation_for(&self, displayed_id: &str) -> Option<u64> {
        (self.nudge.id == displayed_id).then_some(self.generation)
    }
}

/// Where the notification should appear when it is revealed.
#[derive(Debug, Clone)]
pub enum NudgePlacement {
    /// Platform-native notification corner.
    NativeCorner,
    /// Anchor under the antiburn menu-bar item. Only used on macOS; other
    /// platforms fall back to [`Self::NativeCorner`].
    MenuBarAnchor { rect: tauri::Rect },
}

/// Owns the notification window and the app's callbacks. Store one in Tauri
/// managed state at setup.
pub struct NudgeManager {
    app: AppHandle,
    on_action: ActionCallback,
    on_key_acquiring: Option<KeyCallback>,
    on_key_released: Option<KeyCallback>,
    on_unexpected_key_lost: Option<KeyCallback>,
    expected_key_release: Arc<ExpectedKeyRelease>,
    placement: PlacementProvider,
    interface_scale_bits: AtomicU64,
    content_height_bits: AtomicU64,
    /// The nudge currently meant to be on screen, if any. Retained so it can be
    /// re-delivered when the notification webview signals it is ready (its
    /// `listen()` may not have been attached when [`Self::show`] first emitted).
    /// Cleared on [`Self::dismiss`].
    pending: Mutex<Option<PendingNudge>>,
    /// Serializes window creation/reuse with the final teardown check and
    /// destruction. The generation remains the cheap stale-task filter; this
    /// gate closes the check-then-destroy race with a replacement `show`.
    lifecycle: Mutex<()>,
    teardown_generation: TeardownGeneration,
}

impl NudgeManager {
    /// Capture the app handle, on-action callback, and placement provider. The
    /// provider is evaluated at reveal time so it can reflect the latest user
    /// setting and current tray rect.
    pub fn with_placement(
        app: &AppHandle,
        on_action: impl Fn(NudgeActionEvent) + Send + Sync + 'static,
        placement: impl Fn() -> NudgePlacement + Send + Sync + 'static,
        interface_scale: f64,
    ) -> tauri::Result<Self> {
        Ok(Self {
            app: app.clone(),
            on_action: Arc::new(on_action),
            on_key_acquiring: None,
            on_key_released: None,
            on_unexpected_key_lost: None,
            expected_key_release: Arc::new(ExpectedKeyRelease::default()),
            placement: Arc::new(placement),
            interface_scale_bits: AtomicU64::new(
                normalize_interface_scale(interface_scale).to_bits(),
            ),
            content_height_bits: AtomicU64::new(168.0_f64.to_bits()),
            pending: Mutex::new(None),
            lifecycle: Mutex::new(()),
            teardown_generation: TeardownGeneration::default(),
        })
    }

    /// Register a callback that runs before the notification takes key.
    ///
    /// The app can record which window is about to yield key before AppKit
    /// queues that window's focus-loss event. The callback runs on the main
    /// thread and never runs outside macOS.
    #[must_use]
    pub fn on_key_acquiring(mut self, callback: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_key_acquiring = Some(Arc::new(callback));
        self
    }

    /// Register a callback that runs after the notification releases
    /// key-window status it held — on mouse-leave, or on a hide while it is
    /// key. `resignKeyWindow` hands key to no other window, so the app must
    /// decide which of its windows takes key back; the crate stays
    /// policy-free. The callback runs on the main thread. It never fires
    /// outside macOS, where the notification never takes key at all.
    #[must_use]
    pub fn on_key_released(mut self, callback: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_key_released = Some(Arc::new(callback));
        self
    }

    /// Register a callback for a key loss not initiated by this manager.
    ///
    /// The app uses this event to cancel a pending focus restoration when the
    /// reader changes applications or AppKit selects another key window.
    #[must_use]
    pub fn on_unexpected_key_lost(mut self, callback: impl Fn() + Send + Sync + 'static) -> Self {
        self.on_unexpected_key_lost = Some(Arc::new(callback));
        self
    }

    /// Present `nudge`: position the notification at the OS-native corner,
    /// reveal it without taking focus, and push the payload to the webview.
    /// Call on a blocking worker. Window creation can wait for the event loop
    /// while this method holds the lifecycle lock.
    pub fn show(&self, nudge: Nudge) {
        let Ok(_lifecycle) = self.lifecycle.lock() else {
            return;
        };
        // Invalidate a dismiss task before it can retire the window this show
        // is about to reuse (or the new one it is about to create).
        let generation = self.teardown_generation.advance();
        let Ok(window) = window::get_or_create_nudge_window(&self.app, self.interface_scale())
        else {
            return;
        };
        // Hide first so the whole size/position/reveal cycle is invisible — even
        // when a new nudge replaces one that's still on screen. This is what keeps
        // the notification from visibly resizing (wobbling) on show. The
        // notification is *revealed* via [`Self::reveal`] only after the frontend
        // sizes it. A replaced notification can be key (hovered); this hide
        // releases that key, so the callback fires.
        window::hide(
            &window,
            Arc::clone(&self.expected_key_release),
            self.on_key_released.clone(),
        );
        // Retain the payload so it can be re-delivered if the notification
        // webview's listener wasn't attached yet (see [`Self::on_nudge_ready`]).
        let delivery = PendingNudge { nudge, generation };
        if let Ok(mut pending) = self.pending.lock() {
            *pending = Some(delivery.clone());
        }
        let _ = self.app.emit_to(NUDGE_LABEL, NUDGE_SHOW_EVENT, &delivery);
    }

    /// Re-emit the pending nudge, if one is still meant to be on screen. Called
    /// by the `nudge_ready` command once the notification webview has attached
    /// its listener, so a nudge emitted before the webview was ready still
    /// appears. A no-op once the notification has been dismissed (pending is
    /// cleared then).
    pub fn on_nudge_ready(&self) {
        let pending = self.pending.lock().ok().and_then(|guard| guard.clone());
        if let Some(delivery) = pending {
            let _ = self.app.emit_to(NUDGE_LABEL, NUDGE_SHOW_EVENT, &delivery);
        }
    }

    /// Size the (hidden) notification to `height`, place it on the active
    /// monitor, and order it front without activating — sized and positioned
    /// before it's shown, so it never resizes on screen. Called by the
    /// `nudge_reveal` command once the frontend has measured its content.
    pub fn reveal(&self, height: f64, generation: u64) {
        self.with_current_generation(generation, move |manager| {
            if !manager.is_showing() {
                return;
            }
            manager
                .content_height_bits
                .store(height.to_bits(), Ordering::Release);
            if let Some(window) = manager.app.get_webview_window(NUDGE_LABEL) {
                window::reveal(
                    &window,
                    height,
                    (manager.placement)(),
                    manager.interface_scale(),
                );
            }
        });
    }

    /// Resize the already-visible notification to `height` (e.g. when it expands
    /// or collapses on hover). On macOS the frame animates with the system ease;
    /// elsewhere it snaps. Called by the `nudge_resize` command after the
    /// frontend remeasures its content.
    pub fn resize(&self, height: f64, generation: u64) {
        self.with_current_generation(generation, move |manager| {
            manager
                .content_height_bits
                .store(height.to_bits(), Ordering::Release);
            if let Some(window) = manager.app.get_webview_window(NUDGE_LABEL) {
                window::resize(&window, height, manager.interface_scale());
            }
        });
    }

    fn interface_scale(&self) -> f64 {
        normalize_interface_scale(f64::from_bits(
            self.interface_scale_bits.load(Ordering::Acquire),
        ))
    }

    /// Apply a host-provided scale to a retained notification without creating one.
    pub fn reconcile_interface_scale(&self, interface_scale: f64) -> tauri::Result<()> {
        let interface_scale = normalize_interface_scale(interface_scale);
        self.interface_scale_bits
            .store(interface_scale.to_bits(), Ordering::Release);
        let Some(window) = self.app.get_webview_window(NUDGE_LABEL) else {
            return Ok(());
        };
        window::apply_interface_scale(&window, interface_scale)?;
        let height = f64::from_bits(self.content_height_bits.load(Ordering::Acquire));
        window::place_existing(&window, height, (self.placement)(), interface_scale)
    }

    /// Acquire or release key-window status in step with the frontend's own
    /// hover state (macOS only; a no-op elsewhere, where the notification
    /// never takes key at all — see [`window::show`]). An unprompted `show`
    /// deliberately never takes key (see `macos::show`'s doc for why), so
    /// continuous `mouseMoved`-driven hover CSS only works once the user's
    /// cursor has genuinely entered the notification — at which point taking
    /// key carries none of the keystroke-theft risk a forced acquire on
    /// appearance would. Called by the `nudge_set_hovered` command from
    /// `NudgeView.tsx`'s `onMouseEnter`/`onMouseLeave`.
    pub fn set_hovered(&self, hovered: bool) {
        #[cfg(target_os = "macos")]
        {
            if let Some(window) = self.app.get_webview_window(NUDGE_LABEL) {
                macos::set_hovered(
                    &window,
                    hovered,
                    self.on_key_acquiring.clone(),
                    Arc::clone(&self.expected_key_release),
                    self.on_key_released.clone(),
                );
            }
        }
        #[cfg(not(target_os = "macos"))]
        {
            let _ = (hovered, &self.on_key_acquiring);
        }
    }

    /// Hide the notification without invoking any action.
    pub fn dismiss(&self) {
        let generation = self.teardown_generation.current();
        self.with_current_generation(generation, Self::dismiss_locked);
    }

    fn dismiss_displayed(&self, displayed_id: &str) {
        let generation = self
            .pending
            .lock()
            .ok()
            .and_then(|pending| pending.as_ref()?.generation_for(displayed_id));
        if let Some(generation) = generation {
            self.with_current_generation(generation, Self::dismiss_locked);
        }
    }

    /// Check the sender's generation under the lifecycle lock. If window creation
    /// holds the lock, wait on a worker so the event loop can finish creation.
    fn with_current_generation(&self, generation: u64, apply: impl FnOnce(&Self) + Send + 'static) {
        let _lifecycle = match self.lifecycle.try_lock() {
            Ok(lifecycle) => lifecycle,
            Err(TryLockError::WouldBlock) => {
                let app = self.app.clone();
                tauri::async_runtime::spawn_blocking(move || {
                    let Some(manager) = app.try_state::<NudgeManager>() else {
                        return;
                    };
                    let Ok(_lifecycle) = manager.lifecycle.lock() else {
                        return;
                    };
                    if !manager.teardown_generation.is_current(generation) {
                        return;
                    }
                    apply(&manager);
                });
                return;
            }
            Err(TryLockError::Poisoned(_)) => return,
        };
        if self.teardown_generation.is_current(generation) {
            apply(self);
        }
    }

    fn dismiss_locked(&self) {
        // Clear the retained payload so a later `nudge_ready` (e.g. a dev
        // webview reload) doesn't resurrect a nudge the user already dismissed.
        if let Ok(mut pending) = self.pending.lock() {
            *pending = None;
        }
        if let Some(window) = self.app.get_webview_window(NUDGE_LABEL) {
            window::hide(
                &window,
                Arc::clone(&self.expected_key_release),
                self.on_key_released.clone(),
            );
        }
        self.schedule_teardown();
    }

    fn schedule_teardown(&self) {
        let generation = self.teardown_generation.advance();
        Self::schedule_teardown_attempt(self.app.clone(), generation, TEARDOWN_DELAY);
    }

    fn schedule_teardown_attempt(app: AppHandle, generation: u64, delay: Duration) {
        tauri::async_runtime::spawn_blocking(move || {
            std::thread::sleep(delay);
            let check_app = app.clone();
            let _ = app.run_on_main_thread(move || {
                let Some(manager) = check_app.try_state::<NudgeManager>() else {
                    return;
                };
                let _lifecycle = match manager.lifecycle.try_lock() {
                    Ok(lifecycle) => lifecycle,
                    Err(TryLockError::WouldBlock) => {
                        Self::schedule_teardown_attempt(
                            check_app.clone(),
                            generation,
                            Duration::from_millis(25),
                        );
                        return;
                    }
                    Err(TryLockError::Poisoned(_)) => return,
                };
                if !manager.teardown_generation.is_current(generation) || manager.is_showing() {
                    return;
                }
                if let Some(window) = check_app.get_webview_window(NUDGE_LABEL) {
                    window::destroy(&window);
                }
            });
        });
    }

    /// Whether a nudge is currently on screen or in flight to the webview — a
    /// `show` has fired and no `dismiss` (via CTA, timeout, or the app) has
    /// cleared it yet. Tracks the retained `pending` payload, so it flips to
    /// `false` the moment the notification is dismissed. Callers that must not
    /// stack on or replace a visible notification (e.g. a tray-hover trigger)
    /// gate on this.
    pub fn is_showing(&self) -> bool {
        self.pending.lock().map(|p| p.is_some()).unwrap_or(false)
    }

    /// Open the destination before releasing focus. A replacement that arrives
    /// during dispatch owns its own dismissal.
    fn handle_action(&self, event: NudgeActionEvent, displayed_id: &str) {
        (self.on_action)(event);
        self.dismiss_displayed(displayed_id);
    }

    /// Handle the native notification window's queued focus-loss event.
    ///
    /// Expected events follow this manager's own resign or hide operation and
    /// need no policy callback. Every other event reports an external key loss.
    pub fn on_window_focus_lost(&self) {
        if self.expected_key_release.take() {
            return;
        }
        if let Some(callback) = &self.on_unexpected_key_lost {
            callback();
        }
    }

    /// Whether the notification currently holds key-window status (macOS
    /// only; always `false` elsewhere, where the notification never takes
    /// key at all — see [`window::show`]). A live query, not an event or a
    /// flag, so it can't go stale or race: unlike `WindowEvent::Focused`,
    /// which tao delivers through a queued event pipeline well after the
    /// AppKit call that triggered it returns, and unlike mere *visibility*,
    /// which stays true for as long as the notification sits on screen —
    /// long after any key handoff it caused has been superseded by an
    /// unrelated, genuine focus change. The app uses this to tell "another
    /// antiburn window lost key focus because the notification just took it"
    /// apart from a real focus loss.
    pub fn is_nudge_key(&self) -> bool {
        #[cfg(target_os = "macos")]
        {
            self.app
                .get_webview_window(NUDGE_LABEL)
                .is_some_and(|w| macos::is_key(&w))
        }
        #[cfg(not(target_os = "macos"))]
        {
            false
        }
    }
}

fn normalize_interface_scale(value: f64) -> f64 {
    if value.is_finite() && value > 0.0 {
        value
    } else {
        1.0
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ExpectedKeyRelease, Nudge, NudgeKind, NudgeTone, PendingNudge, TeardownGeneration,
    };

    #[test]
    fn ready_replay_keeps_the_original_generation_after_replacement() {
        let counter = TeardownGeneration::default();
        let first = PendingNudge {
            nudge: Nudge::new("first", NudgeKind::Test, NudgeTone::Info, "Test", "", ""),
            generation: counter.advance(),
        };
        let replay = first.clone();
        let replacement = counter.advance();
        let event = serde_json::to_value(replay).unwrap();
        assert_eq!(event["id"], "first");
        assert_eq!(event["generation"], first.generation);
        assert!(first.generation < replacement);
        assert!(!counter.is_current(first.generation));
    }

    #[test]
    fn delayed_click_cannot_dismiss_a_replacement_during_or_after_show() {
        let counter = TeardownGeneration::default();
        let show = |id: &str| PendingNudge {
            nudge: Nudge::new(id, NudgeKind::Test, NudgeTone::Info, "Test", "", ""),
            generation: counter.advance(),
        };
        let first = show("first");
        let clicked_id = first.nudge.id.as_str();
        let replacement = show("replacement");
        // The old payload can still be pending while the worker builds the new window.
        assert!(!counter.is_current(first.generation_for(clicked_id).unwrap()));
        assert_eq!(replacement.generation_for(clicked_id), None);
        assert!(counter.is_current(replacement.generation_for("replacement").unwrap()));
    }

    #[test]
    fn an_expected_key_release_matches_exactly_one_focus_loss() {
        let expected = ExpectedKeyRelease::default();
        assert!(!expected.take());
        expected.arm();
        assert!(expected.take());
        assert!(!expected.take());
    }

    #[test]
    fn repeated_expected_releases_match_repeated_focus_losses() {
        let expected = ExpectedKeyRelease::default();
        expected.arm();
        expected.arm();
        assert!(expected.take());
        assert!(expected.take());
        assert!(!expected.take());
    }

    #[test]
    fn a_replacement_nudge_invalidates_the_pending_teardown() {
        let generation = TeardownGeneration::default();
        let dismissed = generation.advance();
        assert!(generation.is_current(dismissed));

        let shown = generation.advance();
        assert!(generation.is_current(shown));
        assert!(!generation.is_current(dismissed));
    }
}
