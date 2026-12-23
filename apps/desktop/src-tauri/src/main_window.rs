//! Shell policy for the ordinary main window.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard};
use std::time::{Duration, Instant};

use antiburn_main_window::Placement;
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};
use tauri_plugin_dialog::{DialogExt, MessageDialogButtons};

use crate::dto::{BurnCheckSamplePayload, BurnCheckSampleSurface, OpenBurnCheckSampleOutcome};
use crate::remediation::BurnCheckSampleSession;
use crate::store::{RepositoryRecord, SessionKey, Store};
use crate::window_lifecycle::{self, ManagedWindowReadiness};
use crate::window_readiness::{
    HealthAckAction, RetainedOpenAction, TerminalRetry, WindowReadiness, renderer_generation_script,
};

pub use antiburn_main_window::LABEL;

/// Event carrying whether the retained renderer can present work.
pub const VISIBILITY_CHANGED_EVENT: &str = "main:visibility-changed";

/// Event carrying the latest destination requested for the main window.
pub const NAVIGATION_TARGET_EVENT: &str = "main:navigation-target";

const SAMPLE_HANDLE_TTL: Duration = Duration::from_secs(10 * 60);
const SAMPLE_HANDLE_LIMIT: usize = 512;
const NAVIGATION_EXISTENCE_LIMIT: usize = 101;
const MISSING_SAMPLE_TITLE: &str = "Untitled session";

/// A destination in the retained main window.
#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub enum MainWindowSection {
    Overview,
    Activity,
    BurnChecks,
}

/// Event asking the retained renderer to report its committed health.
pub const HEALTH_CHECK_EVENT: &str = "main:health-check";

/// This timeout remains provisional until hidden-open measurements calibrate it.
pub const HEALTH_ACK_TIMEOUT: Duration = Duration::from_millis(300);

/// A replacement must report readiness within this provisional bound.
pub const RECOVERY_LOAD_TIMEOUT: Duration = Duration::from_secs(10);

const MAX_CONSECUTIVE_AUTOMATIC_RECOVERIES: u32 = 2;
const MAX_FAILURE_REPORTS_PER_GENERATION: u32 = 5;
const PLACEMENT_KEY: &str = "internal:mainWindowPlacementV1";
const PLACEMENT_WRITE_DELAY: Duration = Duration::from_millis(350);

/// Identity-only target for one local session.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTarget {
    agent: String,
    session_id: String,
    wsl_distro: Option<String>,
    remote_host_id: Option<String>,
}

/// One exact destination requested from outside the retained renderer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationDestination {
    section: MainWindowSection,
    target: Option<SessionTarget>,
}

/// The entry path of a targeted session request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum SessionEntry {
    Popover,
    BurnCheckSample,
}

/// Revisioned request shared by the event and renderer recovery paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct NavigationTargetRequest {
    revision: u64,
    destination: NavigationDestination,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_entry: Option<SessionEntry>,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_visit: Option<crate::analytics::session::SessionVisitId>,
}

#[derive(Clone, Debug)]
struct SampleTarget {
    handle: String,
    target: SessionTarget,
    incarnation: Option<u64>,
    created_at: Instant,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SampleTargetError {
    Expired,
    Unavailable,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RendererStatus {
    Healthy,
    Fallback,
    Degraded,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RenderFailureKind {
    RenderFallback,
    SessionDetail,
    WindowError,
    UnhandledRejection,
    ResponderInstallFailed,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum RenderFailureCategory {
    TypeError,
    ReferenceError,
    RangeError,
    SyntaxError,
    DomException,
    InvokeError,
    NonErrorValue,
    Unknown,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
pub enum RenderErrorName {
    Error,
    TypeError,
    ReferenceError,
    RangeError,
    SyntaxError,
    EvalError,
    #[serde(rename = "URIError")]
    UriError,
    AggregateError,
    #[serde(rename = "DOMException")]
    DomException,
    Other,
}

#[derive(Clone, Copy, Debug, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct RenderFailureReport {
    kind: RenderFailureKind,
    category: RenderFailureCategory,
    error_name: RenderErrorName,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct HealthCheckRequest {
    request_id: u64,
    generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum LoadFailureCause {
    DestroyFailed,
    BuildFailed,
    ReplacementHung,
    VerificationTimeout,
    FallbackAck,
}

impl LoadFailureCause {
    const fn as_str(self) -> &'static str {
        match self {
            Self::DestroyFailed => "destroy_failed",
            Self::BuildFailed => "build_failed",
            Self::ReplacementHung => "replacement_hung",
            Self::VerificationTimeout => "verification_timeout",
            Self::FallbackAck => "fallback_ack",
        }
    }

    const fn verifies_ready(self) -> bool {
        matches!(self, Self::VerificationTimeout | Self::FallbackAck)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum DialogState {
    #[default]
    None,
    Pending,
    Open {
        token: u64,
    },
}

#[derive(Debug, Default)]
struct RecoveryLedger {
    consecutive_failures: u32,
    dialog: DialogState,
    next_dialog_token: u64,
}

#[derive(Debug, Default)]
struct NavigationTargetState {
    pending: Option<NavigationTargetRequest>,
    acknowledged: Option<(u64, u64)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TargetAck {
    RetiredNow,
    RecordedRetained,
    StaleRevision,
    StaleGeneration,
    AlreadyRetired,
}

impl TargetAck {
    const fn as_str(self) -> &'static str {
        match self {
            Self::RetiredNow => "retired_now",
            Self::RecordedRetained => "recorded_retained",
            Self::StaleRevision => "stale_revision",
            Self::StaleGeneration => "stale_generation",
            Self::AlreadyRetired => "already_retired",
        }
    }
}

#[cfg(target_os = "macos")]
static APPLICATION_HIDDEN: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Observe visibility changes that do not produce Tauri focus events.
#[cfg(target_os = "macos")]
pub fn install_visibility_observers(app: &AppHandle) {
    use block2::RcBlock;
    use objc2::MainThreadMarker;
    use objc2_app_kit::{
        NSApplication, NSApplicationDidHideNotification, NSApplicationDidUnhideNotification,
        NSWindowDidDeminiaturizeNotification, NSWindowDidMiniaturizeNotification,
    };
    use objc2_foundation::{NSNotification, NSNotificationCenter};

    if let Some(main_thread) = MainThreadMarker::new() {
        APPLICATION_HIDDEN.store(
            NSApplication::sharedApplication(main_thread).isHidden(),
            Ordering::Release,
        );
    }
    let center = NSNotificationCenter::defaultCenter();
    // SAFETY: AppKit provides these immutable names on all supported macOS versions.
    let notifications = unsafe {
        [
            (NSApplicationDidHideNotification, Some(true)),
            (NSApplicationDidUnhideNotification, Some(false)),
            (NSWindowDidMiniaturizeNotification, None),
            (NSWindowDidDeminiaturizeNotification, None),
        ]
    };
    for (name, hidden) in notifications {
        let app = app.clone();
        let handler = RcBlock::new(move |_notification: core::ptr::NonNull<NSNotification>| {
            if let Some(hidden) = hidden {
                APPLICATION_HIDDEN.store(hidden, Ordering::Release);
            }
            if let Some(window) = app.get_webview_window(LABEL) {
                emit_visibility_changed(&window);
            }
            if let Some(window) = app.get_webview_window(crate::onboarding_window::LABEL) {
                crate::onboarding_window::emit_visibility_changed(&window);
            }
        });
        // SAFETY: AppKit posts these notifications on the main thread.
        let observer = unsafe {
            center.addObserverForName_object_queue_usingBlock(Some(name), None, None, &handler)
        };
        // The observers remain registered for the app lifetime.
        std::mem::forget(observer);
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install_visibility_observers(_app: &AppHandle) {}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OpenTrigger {
    ColdLaunch,
    Interaction,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum OpenKind {
    ColdLaunch,
    FirstOpen,
    WarmReopen,
}

impl OpenKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::ColdLaunch => "cold_launch",
            Self::FirstOpen => "first_open",
            Self::WarmReopen => "warm_reopen",
        }
    }
}

#[derive(Debug, Default)]
struct Presentation {
    has_revealed: bool,
    restore_after_activation: bool,
    pending: Option<(OpenKind, Instant)>,
}

/// The open-request instant a revealed generation settled its content
/// against. [`MainWindowState::finish_reveal`] sets this from the same
/// `pending` entry `main_window_renderer_ready` and `main_window_revealed`
/// already timed, so it survives `finish_reveal` taking `pending` for its
/// own report.
#[derive(Debug, Clone, Copy)]
struct ContentOrigin {
    generation: u64,
    kind: OpenKind,
    requested_at: Instant,
    reported: bool,
}

#[derive(Default)]
struct PlacementWriteQueue {
    pending: Option<String>,
    active: bool,
    terminal_action: Option<PlacementTerminalAction>,
}

impl PlacementWriteQueue {
    fn enqueue(
        &mut self,
        encoded: Option<String>,
        terminal_action: Option<PlacementTerminalAction>,
    ) -> (bool, Option<PlacementTerminalAction>) {
        if let Some(encoded) = encoded {
            self.pending = Some(encoded);
        }
        if terminal_action.is_some() {
            self.terminal_action = terminal_action;
        }
        if self.active {
            return (false, None);
        }
        if self.pending.is_none() {
            return (false, self.terminal_action.take());
        }
        self.active = true;
        (true, None)
    }

    fn next(&mut self) -> (Option<String>, Option<PlacementTerminalAction>) {
        if let Some(encoded) = self.pending.take() {
            return (Some(encoded), None);
        }
        self.active = false;
        (None, self.terminal_action.take())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PlacementTerminalAction {
    Exit,
    Restart,
}

/// Renderer, presentation, recovery, target, and placement state.
pub struct MainWindowState {
    readiness: Mutex<WindowReadiness>,
    presentation: Mutex<Presentation>,
    placement: Mutex<Option<Placement>>,
    placement_generation: AtomicU64,
    placement_writes: Mutex<PlacementWriteQueue>,
    terminal_requested: AtomicBool,
    recovery: Mutex<RecoveryLedger>,
    renderer_status: Mutex<Option<(u64, RendererStatus)>>,
    failure_reports: Mutex<(u64, u32)>,
    navigation_target: Mutex<NavigationTargetState>,
    navigation_target_revision: AtomicU64,
    sample_targets: Mutex<VecDeque<SampleTarget>>,
    content_origin: Mutex<Option<ContentOrigin>>,
}

impl MainWindowState {
    pub fn load(store: &Store) -> Self {
        Self {
            readiness: Mutex::new(WindowReadiness::default()),
            presentation: Mutex::new(Presentation::default()),
            placement: Mutex::new(
                store
                    .internal_value(PLACEMENT_KEY)
                    .and_then(|raw| serde_json::from_str(&raw).ok()),
            ),
            placement_generation: AtomicU64::new(0),
            placement_writes: Mutex::new(PlacementWriteQueue::default()),
            terminal_requested: AtomicBool::new(false),
            recovery: Mutex::new(RecoveryLedger::default()),
            renderer_status: Mutex::new(None),
            failure_reports: Mutex::new((0, 0)),
            navigation_target: Mutex::new(NavigationTargetState::default()),
            navigation_target_revision: AtomicU64::new(0),
            sample_targets: Mutex::new(VecDeque::new()),
            content_origin: Mutex::new(None),
        }
    }

    fn begin_terminal_action(&self) -> bool {
        !self.terminal_requested.swap(true, Ordering::AcqRel)
    }

    pub fn issue_sample_handle(
        &self,
        agent: String,
        session_id: String,
        wsl_distro: Option<String>,
        remote_host_id: Option<String>,
        now: Instant,
    ) -> Result<String, String> {
        self.issue_sample_handle_for_incarnation(
            agent,
            session_id,
            wsl_distro,
            remote_host_id,
            None,
            now,
        )
    }

    fn issue_sample_handle_for_incarnation(
        &self,
        agent: String,
        session_id: String,
        wsl_distro: Option<String>,
        remote_host_id: Option<String>,
        incarnation: Option<u64>,
        now: Instant,
    ) -> Result<String, String> {
        let mut targets = lock(&self.sample_targets);
        targets
            .retain(|entry| now.saturating_duration_since(entry.created_at) <= SAMPLE_HANDLE_TTL);
        if let Some(index) = targets.iter().position(|entry| {
            entry.target.agent == agent
                && entry.target.session_id == session_id
                && entry.target.wsl_distro == wsl_distro
                && entry.incarnation == incarnation
                && entry.target.remote_host_id == remote_host_id
        }) {
            let mut entry = targets.remove(index).expect("the matched sample exists");
            entry.created_at = now;
            let handle = entry.handle.clone();
            targets.push_back(entry);
            return Ok(handle);
        }
        let mut bytes = [0_u8; 16];
        getrandom::fill(&mut bytes).map_err(|_| "unable to create sample handle".to_owned())?;
        let handle: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        while targets.len() >= SAMPLE_HANDLE_LIMIT {
            targets.pop_front();
        }
        targets.push_back(SampleTarget {
            handle: handle.clone(),
            target: SessionTarget {
                agent,
                session_id,
                wsl_distro,
                remote_host_id,
            },
            incarnation,
            created_at: now,
        });
        Ok(handle)
    }

    #[cfg(test)]
    pub fn resolve_sample_handle(
        &self,
        handle: &str,
        now: Instant,
    ) -> Result<SessionTarget, SampleTargetError> {
        self.resolve_sample_handle_with_incarnation(handle, now)
            .map(|(target, _)| target)
    }

    fn resolve_sample_handle_with_incarnation(
        &self,
        handle: &str,
        now: Instant,
    ) -> Result<(SessionTarget, Option<u64>), SampleTargetError> {
        let targets = lock(&self.sample_targets);
        let entry = targets
            .iter()
            .find(|entry| entry.handle == handle)
            .ok_or(SampleTargetError::Unavailable)?;
        if now.saturating_duration_since(entry.created_at) > SAMPLE_HANDLE_TTL {
            return Err(SampleTargetError::Expired);
        }
        Ok((entry.target.clone(), entry.incarnation))
    }

    fn request_navigation_target(
        &self,
        destination: NavigationDestination,
    ) -> NavigationTargetRequest {
        self.request_navigation(destination, None, None)
    }

    fn request_navigation(
        &self,
        destination: NavigationDestination,
        session_entry: Option<SessionEntry>,
        session_visit: Option<crate::analytics::session::SessionVisitId>,
    ) -> NavigationTargetRequest {
        let request = NavigationTargetRequest {
            revision: next_atomic_nonzero(&self.navigation_target_revision),
            destination,
            session_entry,
            session_visit,
        };
        let mut state = lock(&self.navigation_target);
        state.pending = Some(request.clone());
        state.acknowledged = None;
        request
    }

    fn clear_navigation_target(&self, revision: u64) {
        let mut state = lock(&self.navigation_target);
        if state
            .pending
            .as_ref()
            .is_some_and(|request| request.revision == revision)
        {
            state.pending = None;
            state.acknowledged = None;
        }
    }

    fn peek_navigation_target(
        &self,
        caller_generation: u64,
        active_generation: Option<u64>,
    ) -> Option<NavigationTargetRequest> {
        if active_generation != Some(caller_generation) {
            return None;
        }
        lock(&self.navigation_target).pending.clone()
    }

    fn record_target_applied(
        &self,
        generation: u64,
        revision: u64,
        active_generation: Option<u64>,
        ready_generation: Option<u64>,
        presented: bool,
    ) -> TargetAck {
        if active_generation != Some(generation) {
            return TargetAck::StaleGeneration;
        }
        let mut state = lock(&self.navigation_target);
        let Some(pending) = state.pending.as_ref() else {
            return TargetAck::AlreadyRetired;
        };
        if pending.revision != revision {
            return TargetAck::StaleRevision;
        }
        state.acknowledged = Some((generation, revision));
        if ready_generation == Some(generation) && presented {
            state.pending = None;
            TargetAck::RetiredNow
        } else {
            TargetAck::RecordedRetained
        }
    }

    fn retire_target_on_reveal(&self, revealed_generation: u64) -> bool {
        let mut state = lock(&self.navigation_target);
        let Some(revision) = state.pending.as_ref().map(|request| request.revision) else {
            return false;
        };
        if state.acknowledged != Some((revealed_generation, revision)) {
            return false;
        }
        state.pending = None;
        true
    }

    fn invalidate_target_application(&self, doomed_generation: u64) {
        let mut state = lock(&self.navigation_target);
        if state
            .acknowledged
            .is_some_and(|(generation, _)| generation == doomed_generation)
        {
            state.acknowledged = None;
        }
    }

    fn note_open_request(&self, trigger: OpenTrigger, now: Instant) -> OpenKind {
        let mut presentation = lock(&self.presentation);
        let kind = if presentation.has_revealed {
            OpenKind::WarmReopen
        } else if trigger == OpenTrigger::ColdLaunch {
            OpenKind::ColdLaunch
        } else {
            OpenKind::FirstOpen
        };
        presentation.pending.get_or_insert((kind, now)).0
    }

    fn cancel_open_request(&self) {
        lock(&self.presentation).pending = None;
    }

    fn note_closed(&self) {
        let mut presentation = lock(&self.presentation);
        presentation.restore_after_activation = presentation.has_revealed;
    }

    #[cfg(any(target_os = "macos", test))]
    fn should_restore_after_activation(
        &self,
        main_visible: bool,
        main_minimized: bool,
        another_window_owns_activation: bool,
    ) -> bool {
        let presentation = lock(&self.presentation);
        presentation.has_revealed
            && (main_minimized || (presentation.restore_after_activation && !main_visible))
            && !another_window_owns_activation
    }

    fn finish_reveal(&self, now: Instant, generation: Option<u64>) -> (OpenKind, Duration) {
        let mut presentation = lock(&self.presentation);
        presentation.has_revealed = true;
        presentation.restore_after_activation = false;
        let (kind, requested_at) = presentation
            .pending
            .take()
            .unwrap_or((OpenKind::WarmReopen, now));
        drop(presentation);
        // Write on every reveal, even a generationless one, so a stale
        // origin from an earlier generation cannot satisfy a late
        // `mark_content_ready` for a reveal that never named one.
        *lock(&self.content_origin) = generation.map(|generation| ContentOrigin {
            generation,
            kind,
            requested_at,
            reported: false,
        });
        (kind, now.saturating_duration_since(requested_at))
    }

    fn has_revealed_target(&self, revision: u64) -> bool {
        let Some(generation) = self.readiness().ready_generation() else {
            return false;
        };
        *lock(&self.renderer_status) == Some((generation, RendererStatus::Healthy))
            && lock(&self.content_origin).is_some_and(|origin| origin.generation == generation)
            && lock(&self.navigation_target).acknowledged == Some((generation, revision))
    }

    /// Marks this generation's first settled content after a reveal.
    /// Returns the open kind and the elapsed time since the same
    /// open-request instant [`Self::finish_reveal`] reported, or `None` for
    /// a generation that never reached [`Self::finish_reveal`], a stale one,
    /// or a repeat report.
    fn mark_content_ready(&self, generation: u64, now: Instant) -> Option<(OpenKind, Duration)> {
        let mut origin = lock(&self.content_origin);
        let origin = origin.as_mut()?;
        if origin.generation != generation || origin.reported {
            return None;
        }
        origin.reported = true;
        Some((
            origin.kind,
            now.saturating_duration_since(origin.requested_at),
        ))
    }

    fn request_details(&self, now: Instant) -> (OpenKind, Duration) {
        let presentation = lock(&self.presentation);
        let (kind, requested_at) = presentation.pending.unwrap_or((OpenKind::WarmReopen, now));
        (kind, now.saturating_duration_since(requested_at))
    }

    fn placement(&self) -> Option<Placement> {
        lock(&self.placement).clone()
    }

    fn remember_placement(&self, applied: Option<Placement>) {
        let mut placement = lock(&self.placement);
        if placement.is_none() {
            *placement = applied;
        }
    }

    fn accept_renderer_status(&self, generation: u64, status: RendererStatus) -> bool {
        if self.readiness().active_generation() != Some(generation) {
            return false;
        }
        *lock(&self.renderer_status) = Some((generation, status));
        if status == RendererStatus::Healthy {
            lock(&self.recovery).consecutive_failures = 0;
        }
        true
    }

    fn accept_failure_report(&self, generation: u64) -> bool {
        if self.readiness().active_generation() != Some(generation) {
            return false;
        }
        let mut reports = lock(&self.failure_reports);
        if reports.0 != generation {
            *reports = (generation, 0);
        }
        if reports.1 >= MAX_FAILURE_REPORTS_PER_GENERATION {
            return false;
        }
        reports.1 += 1;
        true
    }

    fn increment_failures(&self) -> u32 {
        let mut recovery = lock(&self.recovery);
        recovery.consecutive_failures = recovery.consecutive_failures.saturating_add(1);
        recovery.consecutive_failures
    }

    fn defer_or_open_dialog(&self, reveal_was_pending: bool) -> bool {
        if reveal_was_pending {
            true
        } else {
            lock(&self.recovery).dialog = DialogState::Pending;
            false
        }
    }

    fn begin_dialog(&self) -> Option<u64> {
        let mut recovery = lock(&self.recovery);
        if matches!(recovery.dialog, DialogState::Open { .. }) {
            return None;
        }
        let token = next_nonzero(&mut recovery.next_dialog_token);
        recovery.dialog = DialogState::Open { token };
        Some(token)
    }

    fn consume_dialog(&self, token: u64) -> bool {
        let mut recovery = lock(&self.recovery);
        if recovery.dialog != (DialogState::Open { token }) {
            return false;
        }
        recovery.dialog = DialogState::None;
        true
    }

    fn reset_after_informed_retry(&self) {
        lock(&self.recovery).consecutive_failures = 0;
        *lock(&self.renderer_status) = None;
        *lock(&self.failure_reports) = (0, 0);
    }
}

impl ManagedWindowReadiness for MainWindowState {
    fn readiness(&self) -> MutexGuard<'_, WindowReadiness> {
        lock(&self.readiness)
    }
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn next_nonzero(value: &mut u64) -> u64 {
    *value = value.wrapping_add(1);
    if *value == 0 {
        *value = 1;
    }
    *value
}

fn next_atomic_nonzero(value: &AtomicU64) -> u64 {
    loop {
        let current = value.load(Ordering::Acquire);
        let next = if current == u64::MAX { 1 } else { current + 1 };
        if value
            .compare_exchange(current, next, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
        {
            return next;
        }
    }
}

#[cfg(target_os = "macos")]
fn debug_assert_main_thread() {
    debug_assert!(objc2::MainThreadMarker::new().is_some());
}

#[cfg(not(target_os = "macos"))]
fn debug_assert_main_thread() {}

/// Run one lifecycle decision and its native effect on the main thread.
pub(crate) fn on_main(app: &AppHandle, task: impl FnOnce(&AppHandle) + Send + 'static) {
    let handle = app.clone();
    if let Err(error) = app.run_on_main_thread(move || {
        debug_assert_main_thread();
        task(&handle);
    }) {
        ::tracing::debug!(event = "main_window_dispatch_failed", error = %error);
    }
}

/// Compute one command value on the main thread without blocking it.
pub(crate) async fn on_main_value<T: Send + 'static>(
    app: &AppHandle,
    task: impl FnOnce(&AppHandle) -> T + Send + 'static,
) -> Result<T, String> {
    let (sender, receiver) = tokio::sync::oneshot::channel();
    let handle = app.clone();
    app.run_on_main_thread(move || {
        debug_assert_main_thread();
        let _ = sender.send(task(&handle));
    })
    .map_err(|error| error.to_string())?;
    receiver
        .await
        .map_err(|_| "the application stopped before the main-window command ran".to_owned())
}

/// Open the main window or coalesce with its active renderer load.
pub fn open(app: &AppHandle, trigger: OpenTrigger) -> tauri::Result<()> {
    debug_assert_main_thread();
    let now = Instant::now();
    let state = app.state::<MainWindowState>();
    let open_kind = state.note_open_request(trigger, now);
    ::tracing::info!(
        event = "main_window_open_requested",
        window = LABEL,
        open_kind = open_kind.as_str()
    );

    let presented = app
        .get_webview_window(LABEL)
        .as_ref()
        .is_some_and(is_visible);
    let action = state.readiness().request_open_retained(now, presented);
    match action {
        RetainedOpenAction::Reveal => reveal(app.get_webview_window(LABEL).as_ref()),
        RetainedOpenAction::AwaitReady | RetainedOpenAction::AwaitVerification => Ok(()),
        RetainedOpenAction::StartLoading { generation } => {
            if build(app, generation).is_err() {
                resolve_load_failure(app, generation, LoadFailureCause::BuildFailed);
            }
            Ok(())
        }
        RetainedOpenAction::Rebuild { generation } => {
            arm_recovery_watchdog(app, generation);
            let Some(window) = app.get_webview_window(LABEL) else {
                if build(app, generation).is_err() {
                    resolve_load_failure(app, generation, LoadFailureCause::BuildFailed);
                }
                return Ok(());
            };
            if !state.readiness().defer_build_until_destroyed(generation) {
                return Ok(());
            }
            if window.destroy().is_err() {
                resolve_load_failure(app, generation, LoadFailureCause::DestroyFailed);
            }
            Ok(())
        }
        RetainedOpenAction::Verify {
            generation,
            request_id,
        } => {
            let (open_kind, elapsed) = state.request_details(now);
            ::tracing::info!(
                event = "main_window_health_check_started",
                window = LABEL,
                generation,
                request_id,
                open_kind = open_kind.as_str(),
                elapsed_ms = elapsed.as_millis() as u64
            );
            let request = HealthCheckRequest {
                request_id,
                generation,
            };
            if let Err(error) = app.emit_to(LABEL, HEALTH_CHECK_EVENT, request) {
                ::tracing::debug!(event = "main_window_health_check_emit_failed", error = %error);
            }
            arm_health_timeout(app, generation, request_id);
            Ok(())
        }
        RetainedOpenAction::AttendTerminal => {
            show_terminal_dialog(app);
            Ok(())
        }
    }
}

/// Open the main window and route its renderer to one exact session.
///
/// `async` keeps the window build off the calling webview's IPC callback. See
/// [`crate::commands::open_settings_window`] for what a synchronous command
/// costs on Windows.
#[tauri::command]
pub async fn open_main_window_session(
    app: AppHandle,
    target: SessionTarget,
    session_visit: Option<crate::analytics::session::SessionVisitId>,
) -> Result<(), String> {
    let completion = crate::onboarding_window::completion_revision(&app);
    on_main_value(&app, move |app| {
        if !crate::onboarding_window::is_completed(app) {
            return crate::onboarding_window::open(app).map_err(|error| error.to_string());
        }
        if crate::onboarding_window::completion_revision(app) != completion {
            return Ok(());
        }
        route_session_target(app, target, SessionEntry::Popover, session_visit)
    })
    .await?
}

/// Return the bounded navigation targets that still exist in the local index.
#[tauri::command]
pub async fn existing_main_window_session_targets(
    window: WebviewWindow,
    targets: Vec<SessionTarget>,
) -> Result<Vec<SessionTarget>, String> {
    if window.label() != LABEL {
        return Err("main-window session targets are unavailable to this window".to_owned());
    }
    if targets.len() > NAVIGATION_EXISTENCE_LIMIT {
        return Err("too many main-window session targets".to_owned());
    }
    let app = window.app_handle().clone();
    tauri::async_runtime::spawn_blocking(move || {
        existing_session_targets(&app.state::<crate::UiReadStore>().0, targets)
    })
    .await
    .map_err(|error| error.to_string())?
}

fn existing_session_targets(
    store: &Store,
    targets: Vec<SessionTarget>,
) -> Result<Vec<SessionTarget>, String> {
    let keys = targets
        .iter()
        .map(|target| {
            SessionKey::for_origin(
                &target.agent,
                &target.session_id,
                target.wsl_distro.as_deref(),
                target.remote_host_id.as_deref(),
            )
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (presence, _) = store
        .session_presence_for_keys(&keys)
        .map_err(|error| error.to_string())?;
    let present = presence
        .into_iter()
        .map(|row| row.key)
        .collect::<BTreeSet<_>>();
    Ok(targets
        .into_iter()
        .zip(keys)
        .filter_map(|(target, key)| present.contains(&key).then_some(target))
        .collect())
}

fn route_session_target(
    app: &AppHandle,
    target: SessionTarget,
    entry: SessionEntry,
    visit: Option<crate::analytics::session::SessionVisitId>,
) -> Result<(), String> {
    ::tracing::info!(
        event = "main_window_open_source",
        source = match entry {
            SessionEntry::Popover => "popover_session",
            SessionEntry::BurnCheckSample => "burn_check_sample",
        }
    );
    let state = app.state::<MainWindowState>();
    let request = state.request_navigation(
        NavigationDestination {
            section: MainWindowSection::Activity,
            target: Some(target),
        },
        Some(entry),
        visit,
    );
    if let Err(error) = open(app, OpenTrigger::Interaction) {
        state.clear_navigation_target(request.revision);
        return Err(error.to_string());
    }
    app.emit_to(LABEL, NAVIGATION_TARGET_EVENT, request)
        .map_err(|error| error.to_string())
}

/// Mint bounded renderer samples while retaining exact identities in Rust.
pub(crate) fn sample_payloads_from_store(
    state: &MainWindowState,
    store: &Store,
    repositories: &[RepositoryRecord],
    samples: &[BurnCheckSampleSession],
    now_epoch: i64,
) -> Result<Vec<BurnCheckSamplePayload>, String> {
    Ok(
        sample_payloads_with_keys_from_store(state, store, repositories, samples, now_epoch)?
            .into_iter()
            .map(|(_, payload)| payload)
            .collect(),
    )
}

pub(crate) fn sample_payloads_with_keys_from_store(
    state: &MainWindowState,
    store: &Store,
    repositories: &[RepositoryRecord],
    samples: &[BurnCheckSampleSession],
    now_epoch: i64,
) -> Result<Vec<(SessionKey, BurnCheckSamplePayload)>, String> {
    let keys = samples.iter().map(sample_key).collect::<Vec<_>>();
    let mut records = store
        .session_records_for_session_keys(&keys)
        .map_err(|error| error.to_string())?
        .into_iter()
        .map(|record| (record.key.clone(), record))
        .collect::<HashMap<_, _>>();
    let available = samples
        .iter()
        .filter(|sample| records.contains_key(&sample_key(sample)))
        .collect::<Vec<_>>();
    let selected = select_sample_sessions(available);
    let keys = selected
        .iter()
        .map(|sample| sample_key(sample))
        .collect::<Vec<_>>();
    let hygiene = store
        .hygiene_page(&keys)
        .map_err(|error| error.to_string())?;
    let (enabled_checks, check_preferences_revision) = store
        .check_preferences_snapshot()
        .map_err(|error| error.to_string())?;
    let enabled_selection =
        antiburn_local::insights::DetectorSelection::from_enabled(enabled_checks.iter().copied());
    let rows = keys
        .iter()
        .map(|key| {
            records
                .remove(key)
                .map(|record| (record, None))
                .ok_or("session metadata is unavailable")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let entries = crate::commands::session_stream::keyed_activity_entries(
        store,
        repositories,
        &rows,
        now_epoch,
    )
    .map_err(|error| error.to_string())?;
    let now = Instant::now();
    let payloads = selected
        .into_iter()
        .zip(entries)
        .zip(hygiene)
        .map(|((sample, (key, activity)), (evidence, generation))| {
            let navigation_handle = match sample.incarnation {
                Some(incarnation) => state.issue_sample_handle_for_incarnation(
                    sample.agent.clone(),
                    sample.session_id.clone(),
                    activity.wsl_distro.clone(),
                    activity.remote_host_id.clone(),
                    Some(incarnation),
                    now,
                )?,
                None => state.issue_sample_handle(
                    sample.agent.clone(),
                    sample.session_id.clone(),
                    activity.wsl_distro.clone(),
                    activity.remote_host_id.clone(),
                    now,
                )?,
            };
            let hygiene = crate::commands::session_hygiene_payload_with_selection(
                evidence,
                generation,
                &enabled_selection,
            );
            Ok((
                key,
                BurnCheckSamplePayload {
                    navigation_handle,
                    title: sample_title(activity.title.as_deref()),
                    agent: activity.agent,
                    surface: sample_surface(&activity.surface),
                    observed_at_ms: sample.observed_at_ms,
                    repo: activity.repo,
                    timestamp: activity.timestamp,
                    is_active: activity.is_active,
                    has_fork_parent: activity.has_fork_parent,
                    fork_child_count: activity.fork_child_count,
                    cost: activity.cost,
                    models: activity.models,
                    model_runs: activity.model_runs,
                    hygiene,
                },
            ))
        })
        .collect::<Result<Vec<_>, String>>()?;
    if store
        .check_preferences_revision()
        .map_err(|error| error.to_string())?
        != check_preferences_revision
    {
        return Err("check preferences changed while publishing session samples".to_owned());
    }
    Ok(payloads)
}

fn sample_key(sample: &BurnCheckSampleSession) -> SessionKey {
    SessionKey::new(
        sample.environment_key.clone(),
        sample.agent.clone(),
        sample.session_id.clone(),
    )
}

fn select_sample_sessions(
    mut samples: Vec<&BurnCheckSampleSession>,
) -> Vec<&BurnCheckSampleSession> {
    samples.sort_by_key(|sample| {
        (
            std::cmp::Reverse(sample.observed_at_ms),
            &sample.environment_key,
            &sample.agent,
            &sample.session_id,
        )
    });
    let mut seen = BTreeSet::new();
    samples
        .retain(|sample| seen.insert((&sample.environment_key, &sample.agent, &sample.session_id)));
    samples
}

fn sample_title(title: Option<&str>) -> String {
    title
        .filter(|title| !title.trim().is_empty())
        .unwrap_or(MISSING_SAMPLE_TITLE)
        .to_owned()
}

fn sample_surface(surface: &str) -> BurnCheckSampleSurface {
    match surface {
        "cli" => BurnCheckSampleSurface::Cli,
        "ide_desktop" => BurnCheckSampleSurface::IdeDesktop,
        _ => BurnCheckSampleSurface::Unknown,
    }
}

/// Resolve one opaque sample route and use the standard revisioned session controller.
#[tauri::command]
pub async fn open_burn_check_sample(
    window: WebviewWindow,
    app: AppHandle,
    navigation_handle: String,
) -> Result<OpenBurnCheckSampleOutcome, String> {
    if window.label() != LABEL {
        return Err("burn check samples are unavailable to this window".to_owned());
    }
    let action_app = app.clone();
    let target = match tauri::async_runtime::spawn_blocking(move || {
        resolve_sample_for_open(
            &action_app.state::<MainWindowState>(),
            &action_app.state::<Store>(),
            &navigation_handle,
            Instant::now(),
        )
    })
    .await
    .map_err(|error| error.to_string())??
    {
        Ok(target) => target,
        Err(outcome) => return Ok(outcome),
    };
    on_main_value(&app, move |app| {
        route_session_target(app, target, SessionEntry::BurnCheckSample, None)
    })
    .await??;
    Ok(OpenBurnCheckSampleOutcome::Opened)
}

fn resolve_sample_for_open(
    state: &MainWindowState,
    store: &Store,
    handle: &str,
    now: Instant,
) -> Result<Result<SessionTarget, OpenBurnCheckSampleOutcome>, String> {
    let (target, expected_incarnation) =
        match state.resolve_sample_handle_with_incarnation(handle, now) {
            Ok(target) => target,
            Err(SampleTargetError::Expired) => {
                return Ok(Err(OpenBurnCheckSampleOutcome::Expired));
            }
            Err(SampleTargetError::Unavailable) => {
                return Ok(Err(OpenBurnCheckSampleOutcome::Unavailable));
            }
        };
    let key = SessionKey::for_origin(
        &target.agent,
        &target.session_id,
        target.wsl_distro.as_deref(),
        target.remote_host_id.as_deref(),
    )
    .map_err(str::to_owned)?;
    let (presence, _) = store
        .session_presence_for_keys(std::slice::from_ref(&key))
        .map_err(|error| error.to_string())?;
    let current_incarnation = presence
        .iter()
        .find(|presence| presence.key == key)
        .map(|presence| presence.incarnation.0);
    if current_incarnation.is_some()
        && expected_incarnation.is_none_or(|expected| Some(expected) == current_incarnation)
    {
        Ok(Ok(target))
    } else {
        Ok(Err(OpenBurnCheckSampleOutcome::Deleted))
    }
}

/// Open the main window and route its renderer to a top-level section.
///
/// `async` keeps the window build off the calling webview's IPC callback. See
/// [`crate::commands::open_settings_window`] for what a synchronous command
/// costs on Windows.
#[tauri::command]
pub async fn open_main_window_section(
    window: WebviewWindow,
    app: AppHandle,
    section: MainWindowSection,
) -> Result<(), String> {
    let destination = section_navigation_destination(window.label(), section)?;
    let completion = crate::onboarding_window::completion_revision(&app);
    on_main_value(&app, move |app| {
        if !crate::onboarding_window::is_completed(app) {
            return crate::onboarding_window::open(app).map_err(|error| error.to_string());
        }
        if crate::onboarding_window::completion_revision(app) != completion {
            return Ok(());
        }
        route_section_target(app, destination, "popover_section").map(|_| ())
    })
    .await?
}

pub(crate) fn open_sessions_after_onboarding(app: &AppHandle) -> Result<u64, String> {
    route_section_target(
        app,
        NavigationDestination {
            section: MainWindowSection::Activity,
            target: None,
        },
        "onboarding",
    )
}

fn section_navigation_destination(
    caller: &str,
    section: MainWindowSection,
) -> Result<NavigationDestination, String> {
    if caller != crate::popover::LABEL {
        return Err("main-window sections are unavailable to this window".to_owned());
    }
    Ok(NavigationDestination {
        section,
        target: None,
    })
}

fn route_section_target(
    app: &AppHandle,
    destination: NavigationDestination,
    source: &'static str,
) -> Result<u64, String> {
    let state = app.state::<MainWindowState>();
    let request = state.request_navigation_target(destination);
    let revision = request.revision;
    ::tracing::info!(event = "main_window_open_source", source);
    if let Err(error) = open(app, OpenTrigger::Interaction) {
        state.clear_navigation_target(revision);
        return Err(error.to_string());
    }
    app.emit_to(LABEL, NAVIGATION_TARGET_EVENT, request)
        .map_err(|error| error.to_string())?;
    Ok(revision)
}

/// Peek at the latest destination after the main renderer installs its listener.
#[tauri::command]
pub async fn peek_main_window_navigation_target(
    window: WebviewWindow,
    generation: u64,
) -> Result<Option<NavigationTargetRequest>, String> {
    if window.label() != LABEL {
        return Err("main-window navigation targets are unavailable to this window".to_owned());
    }
    let app = window.app_handle().clone();
    on_main_value(&app, move |app| {
        let state = app.try_state::<MainWindowState>()?;
        let active = state.readiness().active_generation();
        state.peek_navigation_target(generation, active)
    })
    .await
}

#[tauri::command]
pub fn acknowledge_main_window_navigation_target(
    window: WebviewWindow,
    generation: u64,
    revision: u64,
) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("main-window navigation targets are unavailable to this window".to_owned());
    }
    let app = window.app_handle().clone();
    on_main(&app, move |app| {
        let Some(state) = app.try_state::<MainWindowState>() else {
            return;
        };
        let (active, ready) = {
            let readiness = state.readiness();
            (readiness.active_generation(), readiness.ready_generation())
        };
        let presented = app
            .get_webview_window(LABEL)
            .as_ref()
            .is_some_and(is_visible);
        let outcome = state.record_target_applied(generation, revision, active, ready, presented);
        if matches!(outcome, TargetAck::RetiredNow | TargetAck::RecordedRetained) {
            crate::onboarding_window::notify_main_presentation_changed(app);
        }
        ::tracing::info!(
            event = "main_window_target_ack",
            window = LABEL,
            generation,
            revision,
            outcome = outcome.as_str()
        );
    });
    Ok(())
}

#[tauri::command]
pub fn main_window_health_ack(
    window: WebviewWindow,
    request_id: u64,
    generation: u64,
    healthy: bool,
) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("main-window health is unavailable to this window".to_owned());
    }
    let app = window.app_handle().clone();
    on_main(&app, move |app| {
        let Some(state) = app.try_state::<MainWindowState>() else {
            return;
        };
        let action = state
            .readiness()
            .health_ack(request_id, generation, healthy);
        match action {
            HealthAckAction::ArmReveal => {
                ::tracing::info!(
                    event = "main_window_health_ack",
                    window = LABEL,
                    generation,
                    request_id,
                    healthy = true
                );
                if state.readiness().take_armed_reveal(generation)
                    && let Err(error) = reveal(app.get_webview_window(LABEL).as_ref())
                {
                    ::tracing::error!(event = "window_reveal_failed", window = LABEL, error = %error);
                }
            }
            HealthAckAction::RecoverEligible => {
                ::tracing::info!(
                    event = "main_window_health_ack",
                    window = LABEL,
                    generation,
                    request_id,
                    healthy = false
                );
                resolve_load_failure(app, generation, LoadFailureCause::FallbackAck);
            }
            HealthAckAction::None => {
                ::tracing::debug!(
                    event = "main_window_health_ack_ignored",
                    window = LABEL,
                    generation,
                    request_id
                );
            }
        }
    });
    Ok(())
}

#[tauri::command]
pub async fn main_window_pending_health_check(
    window: WebviewWindow,
    generation: u64,
) -> Result<Option<HealthCheckRequest>, String> {
    if window.label() != LABEL {
        return Err("main-window health is unavailable to this window".to_owned());
    }
    let app = window.app_handle().clone();
    on_main_value(&app, move |app| {
        let state = app.try_state::<MainWindowState>()?;
        let (request_id, active_generation) = state.readiness().pending_health_check()?;
        (active_generation == generation).then_some(HealthCheckRequest {
            request_id,
            generation: active_generation,
        })
    })
    .await
}

#[tauri::command]
pub fn report_main_window_render_status(
    window: WebviewWindow,
    generation: u64,
    status: RendererStatus,
) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("main-window status is unavailable to this window".to_owned());
    }
    let app = window.app_handle().clone();
    on_main(&app, move |app| {
        let Some(state) = app.try_state::<MainWindowState>() else {
            return;
        };
        if !state.accept_renderer_status(generation, status) {
            ::tracing::debug!(
                event = "main_window_render_status_ignored",
                window = LABEL,
                generation
            );
            return;
        }
        crate::onboarding_window::notify_main_presentation_changed(app);
        ::tracing::info!(
            event = "main_window_render_status",
            window = LABEL,
            generation,
            status = ?status
        );
    });
    Ok(())
}

#[tauri::command]
pub fn report_main_window_render_failure(
    window: WebviewWindow,
    generation: u64,
    report: RenderFailureReport,
) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("main-window diagnostics are unavailable to this window".to_owned());
    }
    let app = window.app_handle().clone();
    on_main(&app, move |app| {
        let Some(state) = app.try_state::<MainWindowState>() else {
            return;
        };
        if !state.accept_failure_report(generation) {
            ::tracing::debug!(
                event = "main_window_render_failure_dropped",
                window = LABEL,
                generation
            );
            return;
        }
        if report.kind == RenderFailureKind::ResponderInstallFailed {
            let _ = state.accept_renderer_status(generation, RendererStatus::Degraded);
        }
        ::tracing::warn!(
            event = "main_window_render_failure",
            window = LABEL,
            generation,
            kind = ?report.kind,
            category = ?report.category,
            error_name = ?report.error_name
        );
    });
    Ok(())
}

#[tauri::command]
pub fn request_main_window_recovery(window: WebviewWindow, generation: u64) -> Result<(), String> {
    if window.label() != LABEL {
        return Err("main-window recovery is unavailable to this window".to_owned());
    }
    let app = window.app_handle().clone();
    on_main(&app, move |app| {
        let Some(state) = app.try_state::<MainWindowState>() else {
            return;
        };
        let Some(replacement) = state.readiness().begin_recovery(generation, Instant::now()) else {
            return;
        };
        start_recovery_replacement(app, generation, replacement);
    });
    Ok(())
}

/// Builds the hidden main window and applies the saved placement.
fn build(app: &AppHandle, generation: u64) -> tauri::Result<()> {
    let state = app.state::<MainWindowState>();
    let placement = state.placement();
    let (open_kind, elapsed) = state.request_details(Instant::now());
    ::tracing::info!(
        event = "main_window_create_started",
        window = LABEL,
        generation,
        open_kind = open_kind.as_str(),
        elapsed_ms = elapsed.as_millis() as u64
    );
    window_lifecycle::arm_stale_warning::<MainWindowState>(app, generation, LABEL);
    let interface_scale = crate::interface_scale::current(app);
    let built = antiburn_main_window::build(
        app,
        crate::interface_scale::append_initialization_script(
            renderer_generation_script(generation),
            interface_scale,
        ),
        placement.as_ref(),
        interface_scale.factor(),
        move |window, payload| {
            #[cfg(feature = "memory-probe")]
            if payload.event() == tauri::webview::PageLoadEvent::Finished {
                crate::memory_probe::report_web_content(&window, generation);
            }
            window_lifecycle::trace_page_load::<MainWindowState>(window, payload, LABEL);
        },
    )?;
    crate::interface_scale::apply_window(&built.window, interface_scale)?;
    let applied = built
        .placement
        .or_else(|| antiburn_main_window::capture(&built.window, None));
    state.remember_placement(applied);
    Ok(())
}

/// Build a deferred replacement after its old label is removed.
pub fn rebuild_after_destroy(app: &AppHandle) {
    debug_assert_main_thread();
    if app.get_webview_window(LABEL).is_some() {
        ::tracing::debug!(
            event = "main_window_destroyed_stale_ignored",
            window = LABEL
        );
        return;
    }
    let generation = window_lifecycle::begin_deferred_build::<MainWindowState>(app, Instant::now());
    let Some(generation) = generation else {
        return;
    };
    if build(app, generation).is_err() {
        resolve_load_failure(app, generation, LoadFailureCause::BuildFailed);
    }
}

/// Accept readiness only from the main renderer's active generation.
pub fn renderer_ready(window: &WebviewWindow, generation: u64) {
    if window.label() != LABEL {
        return;
    }
    let app = window.app_handle().clone();
    on_main(&app, move |app| renderer_ready_on_main(app, generation));
}

fn renderer_ready_on_main(app: &AppHandle, generation: u64) {
    let Some(state) = app.try_state::<MainWindowState>() else {
        return;
    };
    if !window_lifecycle::renderer_ready::<MainWindowState>(app, LABEL, generation, Instant::now())
    {
        return;
    }
    let Some(window) = app.get_webview_window(LABEL) else {
        return;
    };
    if let Err(error) =
        crate::interface_scale::apply_window(&window, crate::interface_scale::current(app))
    {
        ::tracing::error!(event = "interface_scale_apply_failed", window = LABEL, error = %error);
        return;
    }
    let (open_kind, elapsed) = state.request_details(Instant::now());
    ::tracing::info!(
        event = "main_window_renderer_ready",
        window = LABEL,
        generation,
        open_kind = open_kind.as_str(),
        elapsed_ms = elapsed.as_millis() as u64
    );
    if let Err(error) = reveal(app.get_webview_window(LABEL).as_ref()) {
        ::tracing::error!(event = "window_reveal_failed", window = LABEL, error = %error);
    }
}

/// Record when the main window's first activity and cached usage state
/// settle after a reveal. Mirrors [`crate::popover::content_ready`].
pub fn content_ready(window: &WebviewWindow, generation: u64) {
    let app = window.app_handle();
    // Ends the insights worker's launch-time ramp throttle regardless of
    // whether this report is the one that gets logged below: the window
    // having content is what the ramp waits for, not the log dedup.
    crate::insights_worker::notify_ramp(app);
    let Some(state) = app.try_state::<MainWindowState>() else {
        return;
    };
    if let Some((open_kind, elapsed)) = state.mark_content_ready(generation, Instant::now()) {
        // Give the requested renderer the first paint before building a hidden webview.
        if matches!(open_kind, OpenKind::ColdLaunch | OpenKind::FirstOpen) {
            on_main(app, crate::popover::prewarm);
        }
        ::tracing::info!(
            event = "main_window_content_ready",
            window = LABEL,
            generation,
            open_kind = open_kind.as_str(),
            elapsed_ms = elapsed.as_millis() as u64
        );
    }
}

fn reveal(window: Option<&WebviewWindow>) -> tauri::Result<()> {
    let Some(window) = window else {
        return Ok(());
    };
    if !crate::onboarding_window::is_completed(window.app_handle()) {
        return Ok(());
    }
    antiburn_main_window::reveal(window)?;
    let state = window.app_handle().state::<MainWindowState>();
    let ready_generation = state.readiness().ready_generation();
    let (open_kind, elapsed) = state.finish_reveal(Instant::now(), ready_generation);
    if let Some(generation) = ready_generation {
        state.retire_target_on_reveal(generation);
    }
    // This marks native show and focus completion. It does not mark a painted frame.
    ::tracing::info!(
        event = "main_window_revealed",
        window = LABEL,
        open_kind = open_kind.as_str(),
        elapsed_ms = elapsed.as_millis() as u64
    );
    emit_visibility_changed(window);
    Ok(())
}

fn arm_health_timeout(app: &AppHandle, generation: u64, request_id: u64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(HEALTH_ACK_TIMEOUT).await;
        on_main(&app, move |app| {
            let Some(state) = app.try_state::<MainWindowState>() else {
                return;
            };
            if !state.readiness().verification_timeout(request_id) {
                return;
            }
            ::tracing::warn!(
                event = "main_window_health_timeout",
                window = LABEL,
                generation,
                request_id,
                timeout_ms = HEALTH_ACK_TIMEOUT.as_millis() as u64
            );
            resolve_load_failure(app, generation, LoadFailureCause::VerificationTimeout);
        });
    });
}

fn arm_recovery_watchdog(app: &AppHandle, generation: u64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(RECOVERY_LOAD_TIMEOUT).await;
        on_main(&app, move |app| {
            let Some(state) = app.try_state::<MainWindowState>() else {
                return;
            };
            if state.readiness().loading_generation() != Some(generation) {
                return;
            }
            ::tracing::warn!(
                event = "main_window_recovery_watchdog",
                window = LABEL,
                generation,
                timeout_ms = RECOVERY_LOAD_TIMEOUT.as_millis() as u64
            );
            resolve_load_failure(app, generation, LoadFailureCause::ReplacementHung);
        });
    });
}

fn resolve_load_failure(app: &AppHandle, generation: u64, cause: LoadFailureCause) {
    debug_assert_main_thread();
    let Some(state) = app.try_state::<MainWindowState>() else {
        return;
    };
    let current = if cause.verifies_ready() {
        state.readiness().ready_generation()
    } else {
        state.readiness().loading_generation()
    };
    if current != Some(generation) {
        ::tracing::debug!(
            event = "main_window_failure_ignored",
            window = LABEL,
            generation,
            cause = cause.as_str()
        );
        return;
    }

    let failures = state.increment_failures();
    if failures > MAX_CONSECUTIVE_AUTOMATIC_RECOVERIES {
        let reveal_was_pending = if cause.verifies_ready() {
            state.readiness().enter_terminal()
        } else {
            let window_exists = app.get_webview_window(LABEL).is_some();
            let Some(reveal_was_pending) = state
                .readiness()
                .enter_terminal_from_loading(generation, window_exists)
            else {
                return;
            };
            reveal_was_pending
        };
        state.cancel_open_request();
        ::tracing::error!(
            event = "main_window_recovery_terminal",
            window = LABEL,
            generation,
            cause = cause.as_str(),
            failures
        );
        if state.defer_or_open_dialog(reveal_was_pending) {
            show_terminal_dialog(app);
        }
        return;
    }

    match cause {
        LoadFailureCause::VerificationTimeout | LoadFailureCause::FallbackAck => {
            let Some(replacement) = state.readiness().begin_recovery(generation, Instant::now())
            else {
                return;
            };
            start_recovery_replacement(app, generation, replacement);
        }
        LoadFailureCause::DestroyFailed => {
            let Some(retry) = state
                .readiness()
                .destroy_failed_retry(generation, Instant::now())
            else {
                return;
            };
            ::tracing::warn!(
                event = "main_window_destroy_failed",
                window = LABEL,
                generation = retry
            );
            arm_recovery_watchdog(app, retry);
            if let Some(window) = app.get_webview_window(LABEL)
                && window.destroy().is_err()
            {
                resolve_load_failure(app, retry, LoadFailureCause::DestroyFailed);
            }
        }
        LoadFailureCause::BuildFailed => {
            let Some(fresh) = state
                .readiness()
                .build_failed_retry(generation, Instant::now())
            else {
                return;
            };
            ::tracing::warn!(
                event = "main_window_build_retry",
                window = LABEL,
                generation = fresh
            );
            arm_recovery_watchdog(app, fresh);
            if let Some(window) = app.get_webview_window(LABEL) {
                if !state.readiness().defer_build_until_destroyed(fresh) {
                    return;
                }
                if window.destroy().is_err() {
                    resolve_load_failure(app, fresh, LoadFailureCause::DestroyFailed);
                }
            } else if build(app, fresh).is_err() {
                resolve_load_failure(app, fresh, LoadFailureCause::BuildFailed);
            }
        }
        LoadFailureCause::ReplacementHung => {
            let Some(fresh) = state
                .readiness()
                .replace_hung_loading(generation, Instant::now())
            else {
                return;
            };
            arm_recovery_watchdog(app, fresh);
            if let Some(window) = app.get_webview_window(LABEL) {
                if !state.readiness().defer_build_until_destroyed(fresh) {
                    return;
                }
                if window.destroy().is_err() {
                    resolve_load_failure(app, fresh, LoadFailureCause::DestroyFailed);
                }
            } else if build(app, fresh).is_err() {
                resolve_load_failure(app, fresh, LoadFailureCause::BuildFailed);
            }
        }
    }
}

fn start_recovery_replacement(app: &AppHandle, doomed: u64, replacement: u64) {
    let state = app.state::<MainWindowState>();
    ::tracing::warn!(
        event = "main_window_recovery_started",
        window = LABEL,
        generation = replacement,
        replaced_generation = doomed
    );
    flush_placement(app);
    state.invalidate_target_application(doomed);
    arm_recovery_watchdog(app, replacement);
    if let Some(window) = app.get_webview_window(LABEL) {
        if !state.readiness().defer_build_until_destroyed(replacement) {
            return;
        }
        if window.destroy().is_err() {
            resolve_load_failure(app, replacement, LoadFailureCause::DestroyFailed);
        }
    } else if build(app, replacement).is_err() {
        resolve_load_failure(app, replacement, LoadFailureCause::BuildFailed);
    }
}

fn show_terminal_dialog(app: &AppHandle) {
    let Some(state) = app.try_state::<MainWindowState>() else {
        return;
    };
    if !state.readiness().is_terminal() {
        return;
    }
    let Some(token) = state.begin_dialog() else {
        return;
    };
    let callback_app = app.clone();
    app.dialog()
        .message("The main window failed to load.")
        .title("antiburn")
        .buttons(MessageDialogButtons::OkCancelCustom(
            "Try Again".to_owned(),
            "Dismiss".to_owned(),
        ))
        .show(move |try_again| {
            on_main(&callback_app, move |app| {
                handle_dialog_result(app, token, try_again);
            });
        });
}

fn handle_dialog_result(app: &AppHandle, token: u64, try_again: bool) {
    let Some(state) = app.try_state::<MainWindowState>() else {
        return;
    };
    if !state.consume_dialog(token) {
        ::tracing::debug!(
            event = "main_window_dialog_result_stale",
            window = LABEL,
            token
        );
        return;
    }
    if !try_again {
        return;
    }
    let Some(retry) = state.readiness().retry_from_terminal(Instant::now()) else {
        ::tracing::debug!(
            event = "main_window_terminal_retry_ignored",
            window = LABEL,
            token
        );
        return;
    };
    state.reset_after_informed_retry();
    state.note_open_request(OpenTrigger::Interaction, Instant::now());
    let generation = match retry {
        TerminalRetry::RebuildAfterDestroy { generation }
        | TerminalRetry::StartLoading { generation } => generation,
    };
    ::tracing::info!(
        event = "main_window_terminal_retry",
        window = LABEL,
        generation
    );
    arm_recovery_watchdog(app, generation);
    match retry {
        TerminalRetry::RebuildAfterDestroy { generation } => {
            if !state.readiness().defer_build_until_destroyed(generation) {
                return;
            }
            if let Some(window) = app.get_webview_window(LABEL) {
                if window.destroy().is_err() {
                    resolve_load_failure(app, generation, LoadFailureCause::DestroyFailed);
                }
            } else {
                let generation = begin_terminal_retry_build(state.inner(), Instant::now());
                if let Some(generation) = generation
                    && build(app, generation).is_err()
                {
                    resolve_load_failure(app, generation, LoadFailureCause::BuildFailed);
                }
            }
        }
        TerminalRetry::StartLoading { generation } => {
            if build(app, generation).is_err() {
                resolve_load_failure(app, generation, LoadFailureCause::BuildFailed);
            }
        }
    }
}

fn begin_terminal_retry_build(state: &MainWindowState, now: Instant) -> Option<u64> {
    let mut readiness = state.readiness();
    readiness.begin_deferred_build(now)
}

#[cfg(debug_assertions)]
pub(crate) fn reset_for_onboarding(app: &AppHandle) {
    let state = app.state::<MainWindowState>();
    *lock(&state.navigation_target) = NavigationTargetState::default();
    if let Some(window) = app.get_webview_window(LABEL) {
        close(&window);
    } else {
        state.readiness().cancel_pending_reveal();
    }
    crate::onboarding_window::notify_main_presentation_changed(app);
}

/// Cancel pending reveal and verification requests, then hide the renderer.
pub fn close(window: &WebviewWindow) {
    debug_assert_main_thread();
    let state = window.app_handle().state::<MainWindowState>();
    state.readiness().cancel_pending_reveal();
    state.readiness().cancel_pending_verification();
    state.cancel_open_request();
    state.note_closed();
    ::tracing::info!(event = "main_window_closed", window = LABEL);
    flush_placement(window.app_handle());
    let _ = antiburn_main_window::conceal(window);
    emit_visibility_changed(window);
}

/// Read whether the main window can present work without treating blur as hidden.
pub fn is_visible(window: &WebviewWindow) -> bool {
    #[cfg(target_os = "macos")]
    let application_hidden = APPLICATION_HIDDEN.load(Ordering::Acquire);
    #[cfg(not(target_os = "macos"))]
    let application_hidden = false;
    visible_from_window_state(
        window.is_visible().unwrap_or(false),
        window.is_minimized().unwrap_or(true),
        application_hidden,
    )
}

const fn visible_from_window_state(
    visible: bool,
    minimized: bool,
    application_hidden: bool,
) -> bool {
    visible && !minimized && !application_hidden
}

/// Check that the healthy, visible renderer acknowledges the navigation target.
pub(crate) fn has_presented_target(app: &AppHandle, revision: u64) -> bool {
    app.state::<MainWindowState>().has_revealed_target(revision)
        && app
            .get_webview_window(LABEL)
            .as_ref()
            .is_some_and(is_visible)
}

/// Emit the current presentation visibility to the retained renderer.
pub fn emit_visibility_changed(window: &WebviewWindow) {
    crate::onboarding_window::notify_main_presentation_changed(window.app_handle());
    if let Err(error) = window.emit(VISIBILITY_CHANGED_EVENT, is_visible(window)) {
        ::tracing::debug!(event = "main_window_visibility_emit_failed", error = %error);
    }
}

/// Return main-window presentation visibility only to the main renderer.
#[tauri::command]
pub fn get_main_window_visible(window: WebviewWindow) -> Result<bool, String> {
    if window.label() != LABEL {
        return Err("main-window visibility is unavailable to this window".to_owned());
    }
    Ok(is_visible(&window))
}

/// The maximum time between a link and another open event for the same action.
/// macOS activates the app some milliseconds before it delivers the link.
#[cfg(target_os = "macos")]
pub(crate) const LINK_ACTION_LIMIT: Duration = Duration::from_millis(200);

/// Restore a closed or minimized main window after the app becomes active.
///
/// The restore waits for [`LINK_ACTION_LIMIT`]. If a link caused the
/// activation, the link alone selects the window. A Dock click does not wait,
/// because `RunEvent::Reopen` opens the window for it.
#[cfg(target_os = "macos")]
pub(crate) fn restore_after_activation(app: &AppHandle) {
    let Some(state) = app.try_state::<MainWindowState>() else {
        return;
    };
    let main_visible = window_is_visible(app, LABEL);
    let main_minimized = app
        .get_webview_window(LABEL)
        .is_some_and(|window| window.is_minimized().unwrap_or(false));
    let another_window_owns_activation = window_is_visible(app, crate::settings::LABEL)
        || window_is_visible(app, crate::onboarding_window::LABEL)
        || [
            crate::popover::LABEL,
            crate::popover_peek::LABEL,
            antiburn_hud::OVERLAY_LABEL,
            antiburn_hud::DETAIL_LABEL,
            antiburn_nudge::NUDGE_LABEL,
        ]
        .into_iter()
        .any(|label| window_is_focused(app, label))
        || hud_owns_activation(app);
    let restore = state.should_restore_after_activation(
        main_visible,
        main_minimized,
        another_window_owns_activation,
    );
    ::tracing::info!(
        event = "app_activated",
        main_visible,
        main_minimized,
        another_window_owns_activation,
        detail_requested = antiburn_hud::detail_requested(),
        hud_dragging = antiburn_hud::drag_in_progress(),
        hud_cursor = ?app
            .get_webview_window(antiburn_hud::OVERLAY_LABEL)
            .and_then(|window| antiburn_hud::cursor_report(&window)),
        activation_event = activation_event_kind(),
        restore
    );
    if !restore {
        return;
    }
    let activated_at = Instant::now();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(LINK_ACTION_LIMIT).await;
        on_main(&app, move |app| {
            finish_activation_restore(app, activated_at)
        });
    });
}

/// Open the main window for an activation, unless a link or a Dock click
/// already selected a window.
#[cfg(target_os = "macos")]
fn finish_activation_restore(app: &AppHandle, activated_at: Instant) {
    let link_opens = app
        .state::<crate::RepeatedLaunch>()
        .link_claims_open(activated_at, LINK_ACTION_LIMIT);
    let presented = app
        .get_webview_window(LABEL)
        .as_ref()
        .is_some_and(is_visible);
    if link_opens || presented {
        return;
    }
    ::tracing::info!(event = "main_window_open_source", source = "app_activation");
    if let Err(error) = open(app, OpenTrigger::Interaction) {
        ::tracing::warn!(event = "main_window_activation_restore_failed", error = %error);
    }
}

#[cfg(target_os = "macos")]
fn window_is_visible(app: &AppHandle, label: &str) -> bool {
    app.get_webview_window(label)
        .is_some_and(|window| window.is_visible().unwrap_or(true))
}

/// A click on the HUD activates the app, but the HUD panel never takes
/// focus. The cursor over the HUD is the sign that the HUD owns the
/// activation, so the main window stays where it was. A drag of the HUD
/// owns the activation for its whole run, wherever the cursor reads.
#[cfg(target_os = "macos")]
fn hud_owns_activation(app: &AppHandle) -> bool {
    if antiburn_hud::detail_requested() {
        return true;
    }
    if antiburn_hud::drag_in_progress() && window_is_visible(app, antiburn_hud::OVERLAY_LABEL) {
        return true;
    }
    [antiburn_hud::OVERLAY_LABEL, antiburn_hud::DETAIL_LABEL]
        .into_iter()
        .filter_map(|label| app.get_webview_window(label))
        .filter(|window| window.is_visible().unwrap_or(false))
        .any(|window| antiburn_hud::cursor_inside(&window).unwrap_or(false))
}

/// The AppKit event that the activation arrives with, for the log. A mouse
/// event names a click; a key event names a switch; none names the Dock or
/// another process.
#[cfg(target_os = "macos")]
fn activation_event_kind() -> &'static str {
    use objc2_app_kit::{NSApplication, NSEventType};
    use objc2_foundation::MainThreadMarker;

    let Some(mtm) = MainThreadMarker::new() else {
        return "off-main-thread";
    };
    let Some(event) = NSApplication::sharedApplication(mtm).currentEvent() else {
        return "none";
    };
    match event.r#type() {
        NSEventType::LeftMouseDown | NSEventType::RightMouseDown | NSEventType::OtherMouseDown => {
            "mouse-down"
        }
        NSEventType::LeftMouseUp | NSEventType::RightMouseUp | NSEventType::OtherMouseUp => {
            "mouse-up"
        }
        NSEventType::KeyDown | NSEventType::KeyUp | NSEventType::FlagsChanged => "key",
        NSEventType::AppKitDefined
        | NSEventType::SystemDefined
        | NSEventType::ApplicationDefined => "system",
        _ => "other",
    }
}

#[cfg(target_os = "macos")]
fn window_is_focused(app: &AppHandle, label: &str) -> bool {
    app.get_webview_window(label)
        .is_some_and(|window| window.is_focused().unwrap_or(false))
}

/// Debounce a move or resize into one durable placement write.
pub fn schedule_placement_save(app: &AppHandle) {
    let generation = app
        .state::<MainWindowState>()
        .placement_generation
        .fetch_add(1, Ordering::AcqRel)
        .wrapping_add(1);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(PLACEMENT_WRITE_DELAY).await;
        if app
            .state::<MainWindowState>()
            .placement_generation
            .load(Ordering::Acquire)
            != generation
        {
            return;
        }
        let persist_app = app.clone();
        let _ = app.run_on_main_thread(move || {
            let encoded = capture_current_placement(&persist_app, false);
            queue_placement_write(&persist_app, encoded, None);
        });
    });
}

/// Capture the latest normal bounds and queue a durable write.
pub fn flush_placement(app: &AppHandle) {
    app.state::<MainWindowState>()
        .placement_generation
        .fetch_add(1, Ordering::AcqRel);
    let encoded = capture_current_placement(app, true);
    queue_placement_write(app, encoded, None);
}

/// Persist the final placement before a deliberate exit.
pub fn exit_after_placement_flush(app: &AppHandle) {
    let state = app.state::<MainWindowState>();
    if !state.begin_terminal_action() {
        return;
    }
    state.placement_generation.fetch_add(1, Ordering::AcqRel);
    let encoded = capture_current_placement(app, true);
    queue_placement_write(app, encoded, Some(PlacementTerminalAction::Exit));
}

/// Persist the final placement before an update restart.
pub fn restart_after_placement_flush(app: &AppHandle) {
    let restart_app = app.clone();
    if let Err(error) =
        app.run_on_main_thread(move || restart_after_placement_flush_on_main(&restart_app))
    {
        ::tracing::error!(event = "application_restart_schedule_failed", error = %error);
    }
}

fn restart_after_placement_flush_on_main(app: &AppHandle) {
    let state = app.state::<MainWindowState>();
    if !state.begin_terminal_action() {
        return;
    }
    state.placement_generation.fetch_add(1, Ordering::AcqRel);
    let encoded = capture_current_placement(app, true);
    queue_placement_write(app, encoded, Some(PlacementTerminalAction::Restart));
}

fn capture_current_placement(app: &AppHandle, include_unchanged: bool) -> Option<String> {
    let window = app.get_webview_window(LABEL)?;
    let state = app.state::<MainWindowState>();
    let previous = state.placement();
    let placement = antiburn_main_window::capture(&window, previous.as_ref())?;
    let changed = previous.as_ref() != Some(&placement);
    if changed {
        *lock(&state.placement) = Some(placement.clone());
    }
    (changed || include_unchanged)
        .then(|| serde_json::to_string(&placement).ok())
        .flatten()
}

fn queue_placement_write(
    app: &AppHandle,
    encoded: Option<String>,
    terminal_action: Option<PlacementTerminalAction>,
) {
    let (start_worker, immediate_action) =
        lock(&app.state::<MainWindowState>().placement_writes).enqueue(encoded, terminal_action);
    if let Some(action) = immediate_action {
        run_terminal_action(app, action);
        return;
    }
    if !start_worker {
        return;
    }
    let worker_app = app.clone();
    let store = (*app.state::<Store>()).clone();
    tauri::async_runtime::spawn_blocking(move || {
        loop {
            let (encoded, terminal_action) =
                lock(&worker_app.state::<MainWindowState>().placement_writes).next();
            let Some(encoded) = encoded else {
                if let Some(action) = terminal_action {
                    run_terminal_action(&worker_app, action);
                }
                break;
            };
            store.set_internal_value(PLACEMENT_KEY, &encoded);
        }
    });
}

fn run_terminal_action(app: &AppHandle, action: PlacementTerminalAction) {
    match action {
        PlacementTerminalAction::Exit => app.exit(0),
        PlacementTerminalAction::Restart => app.restart(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_readiness::{OpenAction, ReadyAction};

    #[path = "activity_integration_tests.rs"]
    mod activity;

    fn state() -> MainWindowState {
        MainWindowState {
            readiness: Mutex::new(WindowReadiness::default()),
            presentation: Mutex::new(Presentation::default()),
            placement: Mutex::new(None),
            placement_generation: AtomicU64::new(0),
            placement_writes: Mutex::new(PlacementWriteQueue::default()),
            terminal_requested: AtomicBool::new(false),
            recovery: Mutex::new(RecoveryLedger::default()),
            renderer_status: Mutex::new(None),
            failure_reports: Mutex::new((0, 0)),
            navigation_target: Mutex::new(NavigationTargetState::default()),
            navigation_target_revision: AtomicU64::new(0),
            sample_targets: Mutex::new(VecDeque::new()),
            content_origin: Mutex::new(None),
        }
    }

    fn target(id: &str) -> SessionTarget {
        SessionTarget {
            agent: "codex".to_owned(),
            session_id: id.to_owned(),
            wsl_distro: None,
            remote_host_id: None,
        }
    }

    fn stored_session(id: &str, wsl_distro: Option<&str>) -> crate::store::SessionRecord {
        crate::store::SessionRecord {
            key: SessionKey::for_session("codex", id, wsl_distro),
            source_kind: "file".to_owned(),
            source_label: format!("/sessions/{id}.jsonl"),
            wsl_distro: wsl_distro.map(str::to_owned),
            title: None,
            title_source: None,
            cwd: None,
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".to_owned(),
            updated_at_epoch: Some(1),
            activity_cursor: String::new(),
            activity_source: "mtime".to_owned(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: None,
        }
    }

    fn session_destination(id: &str) -> NavigationDestination {
        NavigationDestination {
            section: MainWindowSection::Activity,
            target: Some(target(id)),
        }
    }

    const fn section_destination(section: MainWindowSection) -> NavigationDestination {
        NavigationDestination {
            section,
            target: None,
        }
    }

    fn ready_generation(state: &MainWindowState, now: Instant, reveal: bool) -> u64 {
        let generation = match state.readiness().request_open(now) {
            OpenAction::StartLoading { generation } => generation,
            _ => panic!("idle must load"),
        };
        if !reveal {
            state.readiness().cancel_pending_reveal();
        }
        state.readiness().renderer_ready(generation, now);
        generation
    }

    #[test]
    fn a_terminal_action_starts_once() {
        let state = state();

        assert!(state.begin_terminal_action());
        assert!(!state.begin_terminal_action());
    }

    #[test]
    fn placement_writes_coalesce_before_a_terminal_action() {
        let mut queue = PlacementWriteQueue::default();

        assert_eq!(queue.enqueue(Some("first".to_owned()), None), (true, None));
        assert_eq!(queue.next(), (Some("first".to_owned()), None));
        assert_eq!(
            queue.enqueue(Some("second".to_owned()), None),
            (false, None)
        );
        assert_eq!(
            queue.enqueue(
                Some("latest".to_owned()),
                Some(PlacementTerminalAction::Restart)
            ),
            (false, None)
        );
        assert_eq!(queue.next(), (Some("latest".to_owned()), None));
        assert_eq!(queue.next(), (None, Some(PlacementTerminalAction::Restart)));
    }

    #[test]
    fn onboarding_handoff_requires_a_healthy_revealed_renderer() {
        let state = state();
        let now = Instant::now();
        let first = ready_generation(&state, now, true);
        let sessions =
            state.request_navigation_target(section_destination(MainWindowSection::Activity));
        assert_eq!(
            state.record_target_applied(first, sessions.revision, Some(first), Some(first), false),
            TargetAck::RecordedRetained,
        );
        state.accept_renderer_status(first, RendererStatus::Healthy);
        assert!(!state.has_revealed_target(sessions.revision));
        state.finish_reveal(now, Some(first));
        assert!(state.retire_target_on_reveal(first));
        assert!(state.has_revealed_target(sessions.revision));

        state.readiness().reset();
        let replacement = ready_generation(&state, now, true);
        assert_ne!(first, replacement);
        state.finish_reveal(now, Some(replacement));
        state.accept_renderer_status(replacement, RendererStatus::Healthy);
        assert!(!state.has_revealed_target(sessions.revision));

        let retry =
            state.request_navigation_target(section_destination(MainWindowSection::Activity));
        state.record_target_applied(
            replacement,
            retry.revision,
            Some(replacement),
            Some(replacement),
            true,
        );
        state.accept_renderer_status(replacement, RendererStatus::Fallback);
        assert!(!state.has_revealed_target(retry.revision));
        state.accept_renderer_status(replacement, RendererStatus::Healthy);
        assert!(state.has_revealed_target(retry.revision));
    }

    #[test]
    fn onboarding_handoff_waits_for_sessions_on_an_already_visible_main_window() {
        let state = state();
        let now = Instant::now();
        let generation = ready_generation(&state, now, true);
        state.accept_renderer_status(generation, RendererStatus::Healthy);
        state.finish_reveal(now, Some(generation));

        let checks =
            state.request_navigation_target(section_destination(MainWindowSection::BurnChecks));
        let acknowledge = |revision| {
            state.record_target_applied(
                generation,
                revision,
                Some(generation),
                Some(generation),
                true,
            )
        };
        assert_eq!(acknowledge(checks.revision), TargetAck::RetiredNow);

        let sessions =
            state.request_navigation_target(section_destination(MainWindowSection::Activity));
        assert!(!state.has_revealed_target(sessions.revision));
        assert_eq!(acknowledge(checks.revision), TargetAck::StaleRevision);
        assert!(!state.has_revealed_target(sessions.revision));

        assert_eq!(acknowledge(sessions.revision), TargetAck::RetiredNow);
        assert!(state.has_revealed_target(sessions.revision));
        state.request_navigation_target(section_destination(MainWindowSection::BurnChecks));
        assert!(!state.has_revealed_target(sessions.revision));
    }

    #[test]
    fn content_ready_reports_once_for_the_revealed_generation_and_ignores_others() {
        let state = state();
        let now = Instant::now();
        state.note_open_request(OpenTrigger::Interaction, now);
        state.finish_reveal(now, Some(7));

        // A stale generation never reported here reports nothing.
        assert_eq!(state.mark_content_ready(6, now), None);

        let (kind, elapsed) = state
            .mark_content_ready(7, now + Duration::from_millis(50))
            .expect("the revealed generation reports once");
        assert_eq!(kind, OpenKind::FirstOpen);
        assert_eq!(elapsed, Duration::from_millis(50));

        // A repeat report for the same generation reports nothing.
        assert_eq!(
            state.mark_content_ready(7, now + Duration::from_millis(60)),
            None
        );
    }

    #[test]
    fn a_reveal_with_no_generation_leaves_content_ready_unreported() {
        let state = state();
        let now = Instant::now();
        state.finish_reveal(now, None);
        assert_eq!(state.mark_content_ready(1, now), None);
    }

    #[test]
    fn a_generationless_reveal_clears_a_stale_origin_from_an_earlier_generation() {
        let state = state();
        let now = Instant::now();
        state.finish_reveal(now, Some(7));

        // A later reveal with no generation must clear the earlier origin,
        // not leave it standing for a late report to match against.
        state.finish_reveal(now, None);

        assert_eq!(state.mark_content_ready(7, now), None);
    }

    #[test]
    fn open_kind_moves_from_first_request_to_warm_reopen() {
        let state = state();
        let now = Instant::now();
        assert_eq!(
            state.note_open_request(OpenTrigger::Interaction, now),
            OpenKind::FirstOpen
        );
        assert_eq!(state.finish_reveal(now, None).0, OpenKind::FirstOpen);
        assert_eq!(
            state.note_open_request(OpenTrigger::Interaction, now),
            OpenKind::WarmReopen
        );
    }

    #[test]
    fn coalesced_open_keeps_the_first_request_kind_and_time() {
        let state = state();
        let first = Instant::now();
        state.note_open_request(OpenTrigger::ColdLaunch, first);
        state.note_open_request(OpenTrigger::Interaction, first + Duration::from_secs(1));
        let (kind, elapsed) = state.finish_reveal(first + Duration::from_secs(2), None);
        assert_eq!(kind, OpenKind::ColdLaunch);
        assert_eq!(elapsed, Duration::from_secs(2));
    }

    #[test]
    fn reveal_before_ack_retires_at_ack_time() {
        let state = state();
        let now = Instant::now();
        let generation = ready_generation(&state, now, true);
        let request = state.request_navigation_target(session_destination("requested"));
        assert!(!state.retire_target_on_reveal(generation));
        assert_eq!(
            state.record_target_applied(
                generation,
                request.revision,
                Some(generation),
                Some(generation),
                true,
            ),
            TargetAck::RetiredNow
        );
        assert_eq!(
            state.peek_navigation_target(generation, Some(generation)),
            None
        );
    }

    #[test]
    fn ack_before_reveal_retains_then_retires() {
        let state = state();
        let now = Instant::now();
        let generation = ready_generation(&state, now, false);
        let request = state.request_navigation_target(session_destination("requested"));
        assert_eq!(
            state.record_target_applied(
                generation,
                request.revision,
                Some(generation),
                Some(generation),
                false,
            ),
            TargetAck::RecordedRetained
        );
        assert!(state.retire_target_on_reveal(generation));
        assert_eq!(
            state.peek_navigation_target(generation, Some(generation)),
            None
        );
    }

    #[test]
    fn loading_generation_ack_is_retained_until_ready_reveal() {
        let state = state();
        let now = Instant::now();
        let generation = match state.readiness().request_open(now) {
            OpenAction::StartLoading { generation } => generation,
            _ => panic!("idle must load"),
        };
        let request = state.request_navigation_target(session_destination("during-load"));

        assert_eq!(
            state
                .record_target_applied(generation, request.revision, Some(generation), None, true,),
            TargetAck::RecordedRetained
        );
        assert_eq!(
            state.peek_navigation_target(generation, Some(generation)),
            Some(request)
        );
        assert!(matches!(
            state.readiness().renderer_ready(generation, now),
            ReadyAction::Reveal { .. }
        ));
        assert!(state.retire_target_on_reveal(generation));
        assert_eq!(
            state.peek_navigation_target(generation, Some(generation)),
            None
        );
    }

    #[test]
    fn doomed_generation_ack_cannot_retire_a_retained_target() {
        let state = state();
        let now = Instant::now();
        let doomed = ready_generation(&state, now, false);
        let request = state.request_navigation_target(session_destination("survives"));
        assert_eq!(
            state.record_target_applied(
                doomed,
                request.revision,
                Some(doomed),
                Some(doomed),
                false,
            ),
            TargetAck::RecordedRetained
        );
        state.invalidate_target_application(doomed);
        let replacement = state.readiness().begin_recovery(doomed, now).unwrap();
        assert_eq!(
            state.record_target_applied(doomed, request.revision, None, None, true),
            TargetAck::StaleGeneration
        );
        assert_eq!(
            state.peek_navigation_target(replacement, Some(replacement)),
            Some(request)
        );
    }

    #[test]
    fn a_newer_target_survives_stale_ack_and_revision_clear() {
        let state = state();
        let now = Instant::now();
        let generation = ready_generation(&state, now, true);
        let first = state.request_navigation_target(session_destination("first"));
        let second = state.request_navigation_target(session_destination("second"));
        assert_eq!(
            state.record_target_applied(
                generation,
                first.revision,
                Some(generation),
                Some(generation),
                true,
            ),
            TargetAck::StaleRevision
        );
        state.clear_navigation_target(first.revision);
        assert_eq!(
            state.peek_navigation_target(generation, Some(generation)),
            Some(second)
        );
    }

    #[test]
    fn accepted_recovery_state_changes_do_not_clear_the_target() {
        let state = state();
        let now = Instant::now();
        let generation = ready_generation(&state, now, false);
        let request = state.request_navigation_target(session_destination("retained"));
        state.invalidate_target_application(generation);
        let replacement = state.readiness().begin_recovery(generation, now).unwrap();
        let retry = state
            .readiness()
            .build_failed_retry(replacement, now)
            .unwrap();
        assert_eq!(
            state.peek_navigation_target(retry, Some(retry)),
            Some(request.clone())
        );
        assert_eq!(
            state.record_target_applied(retry, request.revision, Some(retry), Some(retry), true,),
            TargetAck::RetiredNow
        );
    }

    #[test]
    fn terminal_dismiss_and_retry_retain_the_target() {
        let state = state();
        let now = Instant::now();
        let generation = match state.readiness().request_open(now) {
            OpenAction::StartLoading { generation } => generation,
            _ => panic!("idle must load"),
        };
        let request = state.request_navigation_target(session_destination("terminal"));
        state
            .readiness()
            .enter_terminal_from_loading(generation, false);
        let token = state.begin_dialog().unwrap();
        assert!(state.consume_dialog(token));
        let retry = state.readiness().retry_from_terminal(now).unwrap();
        let retry_generation = match retry {
            TerminalRetry::RebuildAfterDestroy { generation }
            | TerminalRetry::StartLoading { generation } => generation,
        };
        assert_eq!(
            state.peek_navigation_target(retry_generation, Some(retry_generation)),
            Some(request)
        );
    }

    #[test]
    fn absent_handle_terminal_retry_releases_readiness_before_build_failure() {
        let state = state();
        let now = Instant::now();
        let generation = match state.readiness().request_open(now) {
            OpenAction::StartLoading { generation } => generation,
            _ => panic!("idle must load"),
        };
        state
            .readiness()
            .enter_terminal_from_loading(generation, true);
        let TerminalRetry::RebuildAfterDestroy { generation } =
            state.readiness().retry_from_terminal(now).unwrap()
        else {
            panic!("the terminal retry must defer its build")
        };
        assert!(state.readiness().defer_build_until_destroyed(generation));

        assert_eq!(begin_terminal_retry_build(&state, now), Some(generation));
        let readiness = state
            .readiness
            .try_lock()
            .expect("build failure handling must reacquire readiness");
        assert_eq!(readiness.loading_generation(), Some(generation));
    }

    #[test]
    fn renderer_diagnostics_reject_unknown_closed_schema_values() {
        let report = serde_json::json!({
            "kind": "unknown_kind",
            "category": "unknown",
            "errorName": "Other"
        });
        assert!(serde_json::from_value::<RenderFailureReport>(report).is_err());
    }

    #[test]
    fn healthy_status_resets_only_the_matching_active_generation() {
        let state = state();
        let now = Instant::now();
        let generation = ready_generation(&state, now, true);
        lock(&state.recovery).consecutive_failures = 2;
        assert!(!state.accept_renderer_status(generation + 1, RendererStatus::Healthy));
        assert_eq!(lock(&state.recovery).consecutive_failures, 2);
        assert!(state.accept_renderer_status(generation, RendererStatus::Fallback));
        assert_eq!(lock(&state.recovery).consecutive_failures, 2);
        assert!(state.accept_renderer_status(generation, RendererStatus::Healthy));
        assert_eq!(lock(&state.recovery).consecutive_failures, 0);
    }

    #[test]
    fn failure_reports_are_bounded_per_generation() {
        let state = state();
        let now = Instant::now();
        let generation = ready_generation(&state, now, true);
        for _ in 0..MAX_FAILURE_REPORTS_PER_GENERATION {
            assert!(state.accept_failure_report(generation));
        }
        assert!(!state.accept_failure_report(generation));
        assert!(!state.accept_failure_report(generation + 1));
    }

    #[test]
    fn hidden_terminal_dialog_is_deferred_and_each_surface_gets_a_token() {
        let state = state();
        assert!(!state.defer_or_open_dialog(false));
        assert_eq!(lock(&state.recovery).dialog, DialogState::Pending);
        let first = state.begin_dialog().unwrap();
        assert!(first > 0);
        assert_eq!(state.begin_dialog(), None);
        assert!(state.consume_dialog(first));
        let second = state.begin_dialog().unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn stale_dialog_results_change_no_recovery_state() {
        let state = state();
        lock(&state.recovery).consecutive_failures = 3;
        let token = state.begin_dialog().unwrap();
        assert!(!state.consume_dialog(token + 1));
        assert_eq!(lock(&state.recovery).consecutive_failures, 3);
        assert_eq!(lock(&state.recovery).dialog, DialogState::Open { token });
    }

    #[test]
    fn navigation_target_keeps_only_the_latest_request() {
        let state = state();
        state.request_navigation_target(section_destination(MainWindowSection::Overview));
        state.request_navigation_target(section_destination(MainWindowSection::BurnChecks));
        let latest = state.request_navigation_target(session_destination("latest-session"));

        assert_eq!(latest.revision, 3);
        assert_eq!(state.peek_navigation_target(1, Some(1)), Some(latest));
    }

    #[test]
    fn session_navigation_serializes_as_one_correlated_destination() {
        let state = state();
        let request = state.request_navigation_target(session_destination("correlated"));

        assert_eq!(
            serde_json::to_value(request).unwrap(),
            serde_json::json!({
                "revision": 1,
                "destination": {
                    "section": "activity",
                    "target": {
                        "agent": "codex",
                        "sessionId": "correlated",
                        "wslDistro": null,
                        "remoteHostId": null,
                    },
                },
            })
        );
    }

    #[test]
    fn existing_targets_use_exact_environment_identity() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).expect("open store");
        store
            .upsert_sessions(
                &[
                    stored_session("shared", None),
                    stored_session("shared", Some("Ubuntu")),
                ],
                &crate::agents::evidence_cohort(),
            )
            .expect("seed sessions");
        let native = target("shared");
        let wsl = SessionTarget {
            agent: "codex".to_owned(),
            session_id: "shared".to_owned(),
            wsl_distro: Some("Ubuntu".to_owned()),
            remote_host_id: None,
        };
        let missing = target("missing");

        let reader = store
            .open_reader(crate::UI_READ_STORE_BUSY_TIMEOUT)
            .unwrap();
        let _writer = store.lock();
        let targets = vec![wsl.clone(), missing, native.clone(), wsl.clone()];
        assert_eq!(
            existing_session_targets(&reader, targets).unwrap(),
            vec![wsl.clone(), native, wsl]
        );
    }

    #[test]
    fn section_names_match_the_renderer_ids() {
        for (section, id) in [
            (MainWindowSection::Overview, "\"overview\""),
            (MainWindowSection::Activity, "\"activity\""),
            (MainWindowSection::BurnChecks, "\"burnChecks\""),
        ] {
            assert_eq!(serde_json::to_string(&section).unwrap(), id);
            assert_eq!(
                serde_json::from_str::<MainWindowSection>(id).unwrap(),
                section
            );
        }
    }

    fn failed_sample(agent: &str, id: &str, observed_at_ms: i64) -> BurnCheckSampleSession {
        BurnCheckSampleSession {
            environment_key: "native".to_owned(),
            agent: agent.to_owned(),
            session_id: id.to_owned(),
            observed_at_ms,
            incarnation: None,
        }
    }

    #[test]
    fn failed_sessions_include_all_agents_in_recency_order() {
        let samples = [
            failed_sample("claude-code", "claude-old", 1),
            failed_sample("claude-code", "claude-middle", 4),
            failed_sample("claude-code", "claude-new", 5),
            failed_sample("codex", "codex-old", 2),
            failed_sample("codex", "codex-new", 3),
        ];
        let selected = select_sample_sessions(samples.iter().collect());
        assert_eq!(
            selected
                .iter()
                .map(|sample| sample.session_id.as_str())
                .collect::<Vec<_>>(),
            [
                "claude-new",
                "claude-middle",
                "codex-new",
                "codex-old",
                "claude-old"
            ]
        );
    }

    #[test]
    fn failed_sessions_keep_all_available_agents() {
        let samples = [
            failed_sample("claude-code", "one", 4),
            failed_sample("claude-code", "two", 5),
            failed_sample("codex", "three", 3),
            failed_sample("cursor", "four", 2),
            failed_sample("pi", "five", 1),
        ];
        let selected = select_sample_sessions(samples.iter().collect());
        assert_eq!(
            selected
                .iter()
                .map(|sample| sample.agent.as_str())
                .collect::<Vec<_>>(),
            ["claude-code", "claude-code", "codex", "cursor", "pi"]
        );
    }

    #[test]
    fn failed_sessions_deduplicate_exact_identities_and_order_ties_stably() {
        let mut wsl = failed_sample("codex", "shared", 1);
        wsl.environment_key = "wsl:ubuntu".to_owned();
        let samples = [
            wsl,
            failed_sample("codex", "shared", 1),
            failed_sample("codex", "shared", 2),
            failed_sample("claude-code", "shared", 1),
        ];
        let selected = select_sample_sessions(samples.iter().collect());
        assert_eq!(selected.len(), 3);
        assert_eq!(selected[0].observed_at_ms, 2);
        assert_eq!(selected[1].agent, "claude-code");
        assert_eq!(selected[2].environment_key, "wsl:ubuntu");
        let reversed = select_sample_sessions(samples.iter().rev().collect());
        assert_eq!(selected, reversed);
        assert!(select_sample_sessions(Vec::new()).is_empty());
    }

    #[test]
    fn sample_payloads_skip_deleted_sessions_and_keep_each_target_independent() {
        let state = state();
        let directory = tempfile::tempdir().expect("create test directory");
        let store = Store::open(directory.path()).expect("open store");
        let samples = [
            failed_sample("claude-code", "deleted", 10),
            failed_sample("claude-code", "claude", 9),
            failed_sample("codex", "codex", 8),
        ];
        let records = samples[1..]
            .iter()
            .map(|sample| crate::store::SessionRecord {
                key: sample_key(sample),
                source_kind: "file".to_owned(),
                source_label: format!("/synthetic/{}.jsonl", sample.session_id),
                wsl_distro: None,
                title: Some(format!("{} review", sample.agent)),
                title_source: Some("explicit".to_owned()),
                cwd: Some("/synthetic/demo".to_owned()),
                recorded_cwd: Some(String::new()),
                project_root: None,
                surface: "cli".to_owned(),
                updated_at_epoch: Some(10),
                activity_cursor: String::new(),
                activity_source: "event".to_owned(),
                subagent_count: 0,
                fork_parent_session_id: None,
                source_fingerprint: None,
            })
            .collect::<Vec<_>>();
        store.upsert_sessions(&records, &[]).unwrap();
        let first = sample_payloads_from_store(&state, &store, &[], &samples, 1000).unwrap();
        let second = sample_payloads_from_store(&state, &store, &[], &samples, 1000).unwrap();
        let keyed =
            sample_payloads_with_keys_from_store(&state, &store, &[], &samples, 1000).unwrap();
        assert_eq!(first.len(), 2);
        assert_eq!(second.len(), 2);
        assert_eq!(keyed.len(), 2);
        assert_eq!(keyed[0].0.session_id, "claude");
        assert_eq!(keyed[1].0.session_id, "codex");
        assert_eq!(keyed[0].1.agent, "claude-code");
        assert_eq!(keyed[1].1.agent, "codex");
        assert_eq!(first[0].agent, "claude-code");
        assert_eq!(first[1].agent, "codex");
        assert_eq!(first[0].navigation_handle, second[0].navigation_handle);
        assert_eq!(first[0].repo, "demo");
        assert_eq!(first[0].hygiene.evidence_state, "pending");
        assert!(first[0].cost.is_none());
        let encoded = serde_json::to_string(&first).unwrap();
        assert!(!encoded.contains("sessionId"));
        assert!(!encoded.contains("environmentKey"));
        assert!(!encoded.contains("wslDistro"));
        assert!(!encoded.contains("/synthetic/"));
    }

    #[test]
    fn reused_sample_handles_receive_a_fresh_lifetime() {
        let state = state();
        let now = Instant::now();
        let handle = state
            .issue_sample_handle("codex".into(), "session".into(), None, None, now)
            .unwrap();
        let refreshed_at = now + SAMPLE_HANDLE_TTL - Duration::from_secs(1);
        let reused = state
            .issue_sample_handle("codex".into(), "session".into(), None, None, refreshed_at)
            .unwrap();
        assert_eq!(handle, reused);
        assert!(
            state
                .resolve_sample_handle(&handle, refreshed_at + SAMPLE_HANDLE_TTL)
                .is_ok()
        );
        assert_eq!(
            state.resolve_sample_handle(
                &handle,
                refreshed_at + SAMPLE_HANDLE_TTL + Duration::from_secs(1)
            ),
            Err(SampleTargetError::Expired)
        );
    }

    #[test]
    fn reused_sample_handles_survive_new_samples_in_a_full_cache() {
        let state = state();
        let now = Instant::now();
        let handle = state
            .issue_sample_handle("codex".into(), "selected".into(), None, None, now)
            .unwrap();
        let mut oldest_unused = String::new();
        for index in 1..SAMPLE_HANDLE_LIMIT {
            let issued = state
                .issue_sample_handle("codex".into(), format!("old-{index}"), None, None, now)
                .unwrap();
            if index == 1 {
                oldest_unused = issued;
            }
        }
        let reused = state
            .issue_sample_handle("codex".into(), "selected".into(), None, None, now)
            .unwrap();
        assert_eq!(handle, reused);
        for index in 0..303 {
            state
                .issue_sample_handle(
                    "claude-code".into(),
                    format!("new-{index}"),
                    None,
                    None,
                    now,
                )
                .unwrap();
        }
        assert!(state.resolve_sample_handle(&handle, now).is_ok());
        assert_eq!(
            state.resolve_sample_handle(&oldest_unused, now),
            Err(SampleTargetError::Unavailable)
        );
        assert_eq!(lock(&state.sample_targets).len(), SAMPLE_HANDLE_LIMIT);
    }

    #[test]
    fn sample_handles_are_opaque_bounded_and_expire() {
        let state = state();
        let now = Instant::now();
        let handle = state
            .issue_sample_handle("codex".to_owned(), "private-id".to_owned(), None, None, now)
            .unwrap();

        assert!(!handle.contains("private-id"));
        assert_eq!(handle.len(), 32);
        assert_eq!(
            state.resolve_sample_handle("missing", now),
            Err(SampleTargetError::Unavailable)
        );
        assert_eq!(
            state.resolve_sample_handle(&handle, now + SAMPLE_HANDLE_TTL + Duration::from_secs(1)),
            Err(SampleTargetError::Expired)
        );
    }

    #[test]
    fn sample_payload_titles_keep_stored_titles_and_use_a_neutral_fallback() {
        assert_eq!(
            sample_title(Some("Review the release")),
            "Review the release"
        );
        assert_eq!(sample_title(Some("  ")), MISSING_SAMPLE_TITLE);
        assert_eq!(sample_title(None), MISSING_SAMPLE_TITLE);
    }

    #[test]
    fn sample_payload_surfaces_are_limited_to_safe_categories() {
        assert_eq!(sample_surface("cli"), BurnCheckSampleSurface::Cli);
        assert_eq!(
            sample_surface("ide_desktop"),
            BurnCheckSampleSurface::IdeDesktop
        );
        assert_eq!(
            sample_surface("provider-private-value"),
            BurnCheckSampleSurface::Unknown
        );
    }

    #[test]
    fn sample_navigation_reports_a_deleted_session() {
        let state = state();
        let store = Store::open_in_memory(std::path::Path::new("/tmp/antiburn-sample-test"))
            .expect("open store");
        let now = Instant::now();
        let handle = state
            .issue_sample_handle("codex".to_owned(), "deleted".to_owned(), None, None, now)
            .unwrap();

        assert!(matches!(
            resolve_sample_for_open(&state, &store, &handle, now),
            Ok(Err(OpenBurnCheckSampleOutcome::Deleted))
        ));
    }

    #[test]
    fn a_sample_handle_cannot_open_a_recreated_session() {
        let state = state();
        let store = Store::open_in_memory(std::path::Path::new("/tmp/antiburn-sample-test"))
            .expect("open store");
        let record = crate::store::SessionRecord {
            key: SessionKey::new("native", "claude-code", "same-id"),
            source_kind: "file".into(),
            source_label: "/sessions/same-id.jsonl".into(),
            wsl_distro: None,
            title: None,
            title_source: None,
            cwd: None,
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".into(),
            updated_at_epoch: Some(1),
            activity_cursor: "first".into(),
            activity_source: "event".into(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: None,
        };
        store
            .upsert_sessions(std::slice::from_ref(&record), &[])
            .unwrap();
        let (presence, _) = store
            .session_presence_for_keys(std::slice::from_ref(&record.key))
            .unwrap();
        let handle = state
            .issue_sample_handle_for_incarnation(
                "claude-code".into(),
                "same-id".into(),
                None,
                None,
                Some(presence[0].incarnation.0),
                Instant::now(),
            )
            .unwrap();

        store.delete_session(&record.key).unwrap();
        store
            .upsert_sessions(std::slice::from_ref(&record), &[])
            .unwrap();

        assert!(matches!(
            resolve_sample_for_open(&state, &store, &handle, Instant::now()),
            Ok(Err(OpenBurnCheckSampleOutcome::Deleted))
        ));
    }

    #[test]
    fn popover_section_navigation_is_scoped_and_recoverable() {
        for section in [
            MainWindowSection::Overview,
            MainWindowSection::Activity,
            MainWindowSection::BurnChecks,
        ] {
            let destination =
                section_navigation_destination(crate::popover::LABEL, section).unwrap();
            assert_eq!(destination, section_destination(section));
            for caller in [crate::settings::LABEL, LABEL, "untrusted"] {
                assert!(section_navigation_destination(caller, section).is_err());
            }
        }
        let state = state();
        let destination =
            section_navigation_destination(crate::popover::LABEL, MainWindowSection::Activity)
                .unwrap();
        let request = state.request_navigation_target(destination);
        assert_eq!(
            lock(&state.navigation_target).pending,
            Some(request.clone())
        );
        let json = serde_json::to_value(request).unwrap();
        assert!(json["destination"].get("remoteHostId").is_none());
    }

    #[test]
    fn a_later_external_session_request_wins_over_sample_navigation() {
        let state = state();
        let sample = state.request_navigation_target(session_destination("sample"));
        let external = state.request_navigation_target(NavigationDestination {
            section: MainWindowSection::Activity,
            target: Some(SessionTarget {
                agent: "claude-code".to_owned(),
                session_id: "external".to_owned(),
                wsl_distro: None,
                remote_host_id: None,
            }),
        });

        assert!(external.revision > sample.revision);
        assert_eq!(lock(&state.navigation_target).pending, Some(external));
    }

    #[test]
    fn close_during_load_cancels_the_pending_reveal() {
        let state = state();
        let started = Instant::now();
        let generation = match state.readiness().request_open(started) {
            OpenAction::StartLoading { generation } => generation,
            _ => panic!("idle must load"),
        };
        assert!(state.readiness().cancel_pending_reveal());
        assert_eq!(
            state
                .readiness()
                .renderer_ready(generation, started + Duration::from_secs(1)),
            ReadyAction::StayHidden {
                loading_for: Duration::from_secs(1)
            }
        );
    }

    #[test]
    fn presentation_visibility_excludes_minimized_but_not_blurred_windows() {
        assert!(visible_from_window_state(true, false, false));
        assert!(!visible_from_window_state(true, true, false));
        assert!(!visible_from_window_state(false, false, false));
        assert!(!visible_from_window_state(true, false, true));
    }

    #[test]
    fn activation_restores_closed_or_minimized_main_without_other_surfaces() {
        let state = state();
        let now = Instant::now();
        assert!(!state.should_restore_after_activation(false, false, false));
        state.note_open_request(OpenTrigger::Interaction, now);
        state.finish_reveal(now, None);
        assert!(state.should_restore_after_activation(true, true, false));
        assert!(!state.should_restore_after_activation(true, true, true));
        state.note_closed();
        assert!(state.should_restore_after_activation(false, false, false));
    }
}
