//! The antiburn desktop shell.
//!
//! The shell owns windows, the menu-bar item, local persistence, and the IPC
//! surface; every analysis, discovery, and pricing decision belongs to the
//! [`antiburn_local`] engine. Keeping that split sharp is what lets the engine
//! stay independent of any service of ours, and independently testable.
//!
//! # Modules
//!
//! - [`agents`] — translating between the engine's two names for an agent.
//! - [`analysis`] — turning a located transcript into what the views render.
//! - [`app_link`] — the screens that an operating-system link can open.
//! - [`app_presence`] — applying tray and Dock visibility preferences.
//! - [`commands`] — the IPC surface exposed to the webview.
//! - [`diagnostics_export`] — the privacy-scoped support document.
//! - [`dto`] — the shapes that cross that boundary.
//! - [`export`] — the derived-only session export document.
//! - [`global_click`] — dismissing the popover on clicks outside the app.
//! - [`notifications`] — the policy on what may interrupt a reader.
//! - [`nudges`] — presentation glue between that policy and the window.
//! - [`popover`] — the tray-anchored popover window and its show/hide policy.
//! - [`provider_usage`] — per-provider totals derived from local sessions.
//! - [`repositories`] — which repositories on this machine antiburn watches.
//! - [`scan`] — the background scan and its scheduling policy.
//! - [`settings`] — the standalone settings window.
//! - [`startup_registration`] — applying the packaged app's launch-at-login preference.
//! - [`storage_health`] — whether the local database still accepts writes.
//! - [`store`] — the app's local SQLite database.
//! - [`tray`] — the menu-bar item and its click and menu handling.
//! - [`updates`] — whether, and when, the release feed may be contacted.
//! - [`usage_alerts`] — the usage milestone monitor.
//! - [`window_placement`] — where the app's ordinary windows open.
//!
//! # Local by construction
//!
//! antiburn needs no connection to any service of ours — no antiburn account,
//! server, or backend, ever. Everything runs on this machine, as the reader.
//! The provider limit figures on the Usage
//! surface are read from a file an agent already wrote, and one switch, on
//! by default, runs that agent so it
//! refreshes the file — the agent goes online on its own account, exactly as
//! it would if the reader ran it, and this crate still only reads the file it
//! leaves behind. The shell downloads a public pricing catalog from models.dev.
//! The request contains no session data or credentials. Notifications are antiburn's own
//! window, fed by a local event; nothing about one leaves the machine. The one
//! call this crate makes to a service of ours is the updater plugin —
//! registered in release builds only, so a development run makes no such
//! request at all — and the app never depends on it. The content security
//! policy limits the webview to local application and IPC connections.

pub mod agent_config;
pub mod agent_integrations;
mod agent_memory;
mod agents;
mod analysis;
mod analytics;
mod app_link;
mod app_presence;
#[cfg(all(test, target_os = "macos"))]
mod benchmark_usage;
pub mod check_store;
pub mod cli_install;
mod commands;
mod consent;
mod diagnostics_export;
mod dto;
mod fork_lineage;
mod global_click;
mod hud;
mod hud_commands;
mod hud_token_map;
mod insights_ipc;
mod insights_report;
mod insights_worker;
mod installed_checks;
mod interface_scale;
mod jev;
pub mod published_evidence_reader;
pub use jev::client::evaluate_custom as evaluate_custom_system_one;
pub use jev::config as jev_config;
#[cfg(feature = "cloud")]
mod cloud;
#[cfg(feature = "cloud")]
pub use cloud::folder_catalog;
#[cfg(all(debug_assertions, feature = "cloud"))]
mod cloud_dev;
pub mod jev_cloudflare;
pub mod jev_ollama;
mod launch_intent;
mod local_tools;
mod main_window;
#[cfg(feature = "memory-probe")]
mod memory_probe;
mod notifications;
mod nudges;
mod onboarding_window;
mod opencode_live;
mod popover;
mod popover_peek;
mod provider_accounts;
mod provider_usage;
pub mod remediation;
#[cfg(test)]
#[path = "../eval/replay/mod.rs"]
mod replay;
mod repositories;
mod retention;
mod runtime_pricing;
mod runtime_pricing_config;
mod scan;
mod session_folder_paths;
mod session_lifecycle;
mod session_projection;
mod settings;
mod ssh_cleanup;
mod startup_registration;
mod storage_health;
mod store;
#[cfg(test)]
#[path = "store/burn_checks/trace_capture_tests.rs"]
mod trace_capture;
// This bridge keeps the CH-007 evidence readers reachable. The insights
// commands consume the backlog reader, but `Store::evidence` still has no
// production caller outside tests, so the re-export stays until CH-013's
// privacy review reads rows through it or retires it.
pub use store::Store;
mod tray;
mod updates;
mod usage_alerts;
mod webview_defaults;
mod window_lifecycle;
mod window_placement;
mod window_readiness;

include!("app_commands.rs");

use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Instant;

use tauri::{Manager, RunEvent, WindowEvent};

#[cfg(all(feature = "memory-probe", feature = "distribution"))]
compile_error!("memory-probe and distribution features cannot be enabled together");

/// Handles of the app's background tasks, kept so it can abort them on exit
/// rather than leaving them running against a store that is going away.
#[derive(Default)]
pub(crate) struct Schedulers(Mutex<Vec<tauri::async_runtime::JoinHandle<()>>>);

#[derive(Default)]
struct WindowRebuildState(AtomicUsize);

#[derive(Default)]
enum LaunchState {
    #[default]
    Preparing,
    Pending(LaunchRequest),
    Ready,
}

/// What an open request asks the shell to show.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LaunchRequest {
    /// The main window, or onboarding until the reader completes it.
    Surface,
    /// The screen that a link names.
    Link(app_link::AppLink),
}

#[derive(Default)]
pub(crate) struct RepeatedLaunch {
    state: Mutex<LaunchState>,
    last_link: Mutex<Option<Instant>>,
}

impl RepeatedLaunch {
    /// Return whether the caller can open now. Until the store and all window
    /// state are ready, keep one request. A link replaces an ordinary open.
    pub(crate) fn open_now(&self, request: LaunchRequest) -> bool {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        match (&*state, request) {
            (LaunchState::Ready, _) => return true,
            (LaunchState::Pending(LaunchRequest::Link(_)), LaunchRequest::Surface) => {}
            _ => *state = LaunchState::Pending(request),
        }
        false
    }

    /// Accept opens from now on, and return the request that arrived earlier.
    fn finish_setup(&self) -> Option<LaunchRequest> {
        let mut state = self.state.lock().unwrap_or_else(|error| error.into_inner());
        match std::mem::replace(&mut *state, LaunchState::Ready) {
            LaunchState::Pending(request) => Some(request),
            LaunchState::Preparing | LaunchState::Ready => None,
        }
    }

    /// Record that a link arrived, even if the app rejects it.
    pub(crate) fn note_link(&self, now: Instant) {
        *self
            .last_link
            .lock()
            .unwrap_or_else(|error| error.into_inner()) = Some(now);
    }

    /// Return whether a link and the open event at `opened_at` belong to one
    /// action. The link can arrive before the event or after it.
    #[cfg(any(target_os = "macos", test))]
    pub(crate) fn link_claims_open(&self, opened_at: Instant, limit: std::time::Duration) -> bool {
        self.last_link
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .is_some_and(|link| link + limit >= opened_at)
    }
}

/// The Overview's own read-only store handle, managed apart from the
/// writer [`store::Store`] so `app.state::<store::Store>()` keeps naming the
/// writer everywhere else. See [`store::Store::open_reader`].
pub(crate) struct UiReadStore(pub(crate) store::Store);

/// How long a UI-reader connection waits on SQLite's own busy retry before
/// giving up, matching the export and report readers' own timeout.
const UI_READ_STORE_BUSY_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(5);

impl WindowRebuildState {
    fn begin(&self) {
        self.0.fetch_add(1, Ordering::AcqRel);
    }

    fn finish(&self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

impl Schedulers {
    pub(crate) fn push(&self, handle: tauri::async_runtime::JoinHandle<()>) {
        if let Ok(mut handles) = self.0.lock() {
            handles.push(handle);
        }
    }
}

/// Builds and runs the application. Returns only when the app exits.
///
/// # Panics
///
/// Panics if Tauri cannot build the application. A failed startup task
/// logs the error and exits before the shell accepts launch requests.
pub fn run() {
    macro_rules! command_handlers {
        ($( $(#[$meta:meta])* $handler:path => $name:literal, )*) => {
            tauri::generate_handler![$($(#[$meta])* $handler),*]
        };
    }

    let log_directory_name = if cfg!(debug_assertions) {
        "antiburn-debug"
    } else {
        "antiburn"
    };
    let trace_guard = antiburn_trace::init(&antiburn_trace::TraceConfig {
        log_directory_name,
        debug_build: cfg!(debug_assertions),
    });
    ::tracing::info!(event = "app_started", version = env!("CARGO_PKG_VERSION"));
    let retention_log_dir = trace_guard.log_dir.clone();
    let mut trace_guard = Some(trace_guard);

    // `register` installs the non-activating-panel support the notification
    // window needs on macOS; a no-op elsewhere.
    let builder = antiburn_nudge::register(
        tauri::Builder::default()
            .manage(RepeatedLaunch::default())
            // Register first so a second process exits before it starts any
            // background scheduler or scan.
            .plugin(tauri_plugin_single_instance::init(|app, args, _cwd| {
                if launch_intent::from_args(&args) == launch_intent::LaunchIntent::Background {
                    return;
                }
                // The deep-link plugin already received these arguments.
                if app_link::is_link_launch(app, &args) {
                    return;
                }
                if app
                    .state::<RepeatedLaunch>()
                    .open_now(LaunchRequest::Surface)
                {
                    main_window::on_main(app, |app| {
                        ::tracing::info!(
                            event = "main_window_open_source",
                            source = "second_instance"
                        );
                        if let Err(error) =
                            open_launch_surface(app, main_window::OpenTrigger::Interaction)
                        {
                            ::tracing::warn!(
                                event = "launch_surface_open_failed",
                                trigger = "second_instance",
                                error = %error
                            );
                        }
                    });
                }
            })),
    )
    .plugin(tauri_plugin_deep_link::init())
    .plugin(tauri_plugin_dialog::init())
    .plugin(tauri_plugin_clipboard_manager::init())
    .plugin(tauri_plugin_opener::init())
    .plugin(webview_defaults::plugin())
    .invoke_handler(with_app_commands!(command_handlers))
    .on_window_event(on_window_event)
    .setup(|app| {
        // The main window makes antiburn an ordinary application. Apply
        // this before any window exists so macOS never changes identity.
        #[cfg(target_os = "macos")]
        app.set_activation_policy(tauri::ActivationPolicy::Regular);

        // Capture the platform launch event while setup still runs inside
        // applicationDidFinishLaunching on macOS.
        let launch_intent = launch_intent::current();
        app_link::install(app.handle());

        // Local state lives under the app's own data directory. The engine
        // never chooses this location; the shell does, and hands it to the
        // engine's state helpers as an explicit argument.
        let data_dir = app.path().app_data_dir()?;
        let handle = app.handle().clone();
        tauri::async_runtime::spawn(async move {
            if let Err(error) = start_desktop(&handle, data_dir, launch_intent).await {
                ::tracing::error!(event = "desktop_startup_failed", error = %error);
                handle.exit(1);
            }
        });
        Ok(())
    });

    #[cfg(not(feature = "memory-probe"))]
    let app = builder.build(tauri::generate_context!());
    #[cfg(feature = "memory-probe")]
    let app = builder.build(tauri::generate_context!("tauri.memory-probe.conf.json"));
    let app = app.expect("failed to build the antiburn application");
    let mut retention_cleanup = retention_log_dir.map(|log_dir| {
        tauri::async_runtime::spawn_blocking(move || {
            match antiburn_trace::clean_old_logs(&log_dir, antiburn_trace::DEFAULT_LOG_MAX_AGE) {
                Ok(removed) => ::tracing::info!(event = "log_retention_cleaned", removed),
                Err(error) => ::tracing::warn!(event = "log_retention_failed", error = %error),
            }
        })
    });
    app.run(move |app, event| match event {
        RunEvent::ExitRequested { api, code, .. } if should_prevent_exit(code) => {
            api.prevent_exit();
        }
        RunEvent::Exit => {
            installed_checks::shutdown(app);
            #[cfg(target_os = "macos")]
            if let Some(manager) = app.try_state::<popover_peek::PopoverPeekManager>() {
                manager.shutdown();
            }
            if let Some(insights) = app.try_state::<insights_ipc::InsightsController>() {
                insights.cancel();
            }
            abort_schedulers(app.try_state::<Schedulers>().as_deref());
            finish_retention_cleanup(&mut retention_cleanup);
            if let Some(mut guard) = trace_guard.take() {
                guard.flush();
            }
        }
        #[cfg(target_os = "macos")]
        RunEvent::Reopen {
            has_visible_windows,
            ..
        } => {
            let launch = app.state::<RepeatedLaunch>();
            // A link that just arrived already selected the window.
            if !launch.open_now(LaunchRequest::Surface)
                || launch.link_claims_open(Instant::now(), main_window::LINK_ACTION_LIMIT)
            {
                return;
            }
            ::tracing::info!(
                event = "main_window_open_source",
                source = "dock_reopen",
                has_visible_windows
            );
            if let Err(error) = open_launch_surface(app, main_window::OpenTrigger::Interaction) {
                ::tracing::warn!(
                    event = "launch_surface_open_failed",
                    trigger = "dock",
                    error = %error
                );
            }
        }
        _ => {}
    });
}

/// Finish retention and seed the registry before any window or scan can read sessions.
async fn start_desktop(
    app: &tauri::AppHandle,
    data_dir: std::path::PathBuf,
    intent: launch_intent::LaunchIntent,
) -> Result<(), String> {
    let store = retention::open_store(data_dir)
        .await
        .map_err(commands::fail)?;
    let worker = app.clone();
    tauri::async_runtime::spawn_blocking(move || prepare_desktop(&worker, store))
        .await
        .map_err(commands::fail)?;
    main_window::on_main_value(app, move |app| {
        finish_startup(app, intent).map_err(commands::fail)
    })
    .await?
}

/// Load persisted state on a blocking worker before the shell starts its schedulers.
fn prepare_desktop(app: &tauri::AppHandle, store: Store) {
    app.manage(runtime_pricing::PricingState::load(store.state_dir()));
    app.manage(remediation::RemediationController::new(
        store.state_dir().to_owned(),
    ));
    app.manage(main_window::MainWindowState::load(&store));
    app.manage(onboarding_window::OnboardingWindowState::load(&store));
    app.manage(insights_worker::WorkerHandle::default());
    app.manage(jev::worker::WorkerHandle::default());
    app.manage(installed_checks::InstalledChecks::default());
    app.manage(insights_ipc::InsightsController::default());
    let evidence_reconcile_started = std::time::Instant::now();
    match store
        .reconcile_evidence_revisions(&agents::evidence_cohort(), analysis::projection_revisions())
    {
        Ok(requeued) => ::tracing::info!(
            event = "evidence_reconciled",
            requeued,
            elapsed_ms = evidence_reconcile_started.elapsed().as_millis() as u64
        ),
        Err(error) => ::tracing::error!(event = "evidence_reconcile_failed", error = %error),
    }
    if let Err(error) =
        store.reconcile_remediations(time::OffsetDateTime::now_utc().unix_timestamp())
    {
        ::tracing::error!(event = "remediation_reconcile_failed", error = %error);
    }
    let source_resume_purge_started = std::time::Instant::now();
    match store.purge_stale_source_resume(analysis::resume_revisions()) {
        Ok(removed) => ::tracing::info!(
            event = "source_resume_purged",
            removed,
            elapsed_ms = source_resume_purge_started.elapsed().as_millis() as u64
        ),
        Err(error) => ::tracing::error!(event = "source_resume_purge_failed", error = %error),
    }

    // The Overview's charts read through their own connection so they
    // never queue behind the insights worker's writer-mutex bursts. Fall
    // back to a writer clone on failure, so a reader that cannot open
    // still leaves the app usable.
    match store.open_reader(UI_READ_STORE_BUSY_TIMEOUT) {
        Ok(reader) => {
            ::tracing::info!(event = "ui_read_store_opened");
            app.manage(UiReadStore(reader));
        }
        Err(error) => {
            ::tracing::warn!(event = "ui_read_store_fallback", error = %error);
            app.manage(UiReadStore(store.clone()));
        }
    }

    app.manage(usage_alerts::LiveUsage::from_store(&store));
    app.manage(session_lifecycle::SessionEvents::seeded(
        &store,
        scan::unix_now(),
    ));
    app.manage(store);
    #[cfg(feature = "cloud")]
    cloud::prepare(app, app.state::<Store>().state_dir());
    analytics::install(app);
    analytics::record(
        app,
        analytics::event::EventName::AppLaunched,
        analytics::event::Facts::default(),
    );
}

/// Install native callbacks and open the requested surface on the event loop.
fn finish_startup(
    app: &tauri::AppHandle,
    launch_intent: launch_intent::LaunchIntent,
) -> Result<(), Box<dyn std::error::Error>> {
    #[cfg(feature = "cloud")]
    cloud::initialize(app, app.state::<Store>().state_dir())?;
    jev::settings::restore_at_launch(app);
    // Apply the persisted theme before any window shows, so the first
    // paint is already in the reader's chosen appearance. "system" and
    // anything unrecognized mean: follow the OS.
    let settings = app.state::<store::Store>().settings_snapshot();
    app.set_theme(match settings.theme.as_str() {
        "light" => Some(tauri::Theme::Light),
        "dark" => Some(tauri::Theme::Dark),
        _ => None,
    });
    startup_registration::reconcile(app, settings.launch_at_login);
    app.manage(scan::ScanController::default());
    #[cfg(feature = "cloud")]
    cloud::folder_sync::preload(app);
    app.manage(commands::session_stream::ActivityStreamState::default());
    app.manage(Schedulers::default());
    app.manage(popover::PopoverState::default());
    app.manage(popover_peek::manager(
        interface_scale::current(app).factor(),
    ));
    app.manage(updates::UpdaterState::default());
    app.manage(notifications::NotificationState::default());
    app.manage(storage_health::StorageHealth::default());
    app.manage(settings::PendingPane::default());
    app.manage(settings::SettingsWindowState::default());
    app.manage(WindowRebuildState::default());
    app.manage(antiburn_nudge::NotificationGate::default());

    tray::create(app)?;
    tray::install_usage_meter(app);
    app_presence::apply_at_launch(app, &settings);
    // After the tray, and on the main thread: the monitor reaches the
    // menu-bar item to unlight it. The popover itself is lazy, and its
    // dismissal path already treats a missing window as idle.
    global_click::install(app);
    main_window::install_visibility_observers(app);

    // The HUD follows the desk it is on: a display that disconnects
    // sends it to one still connected, and the display coming back
    // takes it again. The watcher idles while the HUD is closed.
    hud::spawn_display_watcher(app);
    #[cfg(target_os = "macos")]
    hud::restore_if_enabled(app);

    // Registered before the update scheduler starts, so the first
    // automatic check can see whether there is anything to check with.
    install_updater(app);

    // The notification window's manager and the chime player. The
    // webview itself is created only when policy delivers a nudge.
    nudges::init(app)?;
    // Request Focus authorization only when the saved preferences permit it.
    notifications::maybe_initialize_authorization(app);
    local_tools::start(app);
    cli_install::start(app);
    agent_integrations::desktop::start(app, |app, validation| {
        let runtime = match validation {
            agent_integrations::desktop::CliValidation::Fresh => cli_install::resolve_cli(app),
            agent_integrations::desktop::CliValidation::Cached => {
                cli_install::inspect_cli(app).map_err(|error| error.to_string())
            }
        };
        runtime.map(|runtime| agent_integrations::lifecycle::CliConnection {
            executable: runtime.executable,
            version: runtime.version,
            sha256: runtime.sha256,
            delivery_protocols: runtime.delivery_protocols,
        })
    });
    // Only file metadata, but keep it off the launch path.
    tauri::async_runtime::spawn_blocking(provider_usage::live::sources::log_cli_location);
    let snapshot = app.state::<usage_alerts::LiveUsage>().snapshot();
    tray::sync_usage(app, &snapshot, settings.live_usage_active(), true);
    if let Some(schedulers) = app.try_state::<Schedulers>() {
        analytics::install_schedulers(app, &schedulers);
        schedulers.push(runtime_pricing::spawn_scheduler(app));
        schedulers.push(session_lifecycle::spawn(app));
        schedulers.push(session_projection::spawn(app));
        schedulers.push(scan::spawn_scheduler(app));
        schedulers.push(scan::live_poll::spawn_live_poll(app));
        schedulers.push(retention::spawn_scheduler(app));
        schedulers.push(insights_worker::spawn(app));
        installed_checks::start(app);
        schedulers.push(updates::spawn_scheduler(app));
        schedulers.push(usage_alerts::spawn_scheduler(app));
    }

    // A link, Dock open, or second launch during preparation needs only one window.
    let pending = app.state::<RepeatedLaunch>().finish_setup();
    if let Some(LaunchRequest::Link(link)) = pending {
        app_link::open(app, link);
    } else if launch_intent == launch_intent::LaunchIntent::Explicit || pending.is_some() {
        let trigger = if launch_intent == launch_intent::LaunchIntent::Explicit {
            main_window::OpenTrigger::ColdLaunch
        } else {
            main_window::OpenTrigger::Interaction
        };
        if let Err(error) = open_launch_surface(app, trigger) {
            ::tracing::warn!(
                event = "launch_surface_open_failed",
                trigger = "startup",
                error = %error
            );
        }
    } else {
        popover::prewarm(app);
    }

    Ok(())
}

/// Keep the tray process alive when a window is destroyed.
///
/// `AppHandle::exit` carries a code and remains the explicit cross-platform
/// quit path. AppKit termination bypasses this window-destruction request.
fn should_prevent_exit(code: Option<i32>) -> bool {
    code.is_none()
}

/// Open onboarding until the reader completes it.
pub(crate) fn open_launch_surface(
    app: &tauri::AppHandle,
    trigger: main_window::OpenTrigger,
) -> tauri::Result<()> {
    if app
        .state::<onboarding_window::OnboardingWindowState>()
        .completed()
    {
        main_window::open(app, trigger)
    } else {
        onboarding_window::open(app)
    }
}

/// Stop every background task. Safe to call when none ever started.
fn abort_schedulers(schedulers: Option<&Schedulers>) {
    let Some(schedulers) = schedulers else {
        return;
    };
    stop_schedulers(schedulers);
}

pub(crate) fn stop_schedulers(schedulers: &Schedulers) {
    let Ok(mut handles) = schedulers.0.lock() else {
        return;
    };
    for handle in handles.drain(..) {
        handle.abort();
    }
}

/// Wait for the bounded retention sweep before tracing stops.
fn finish_retention_cleanup(handle: &mut Option<tauri::async_runtime::JoinHandle<()>>) {
    if let Some(handle) = handle.take()
        && let Err(error) = tauri::async_runtime::block_on(handle)
    {
        ::tracing::warn!(event = "log_retention_join_failed", error = %error);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ClosePolicy {
    Allow,
    HideMain,
    QuitApp,
    HidePopover,
    HideNudge,
}

fn close_policy(label: &str, quit_when_main_closes: bool) -> ClosePolicy {
    if label == main_window::LABEL {
        if quit_when_main_closes {
            ClosePolicy::QuitApp
        } else {
            ClosePolicy::HideMain
        }
    } else if label == popover::LABEL {
        ClosePolicy::HidePopover
    } else if label == antiburn_nudge::NUDGE_LABEL {
        ClosePolicy::HideNudge
    } else {
        ClosePolicy::Allow
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ManagedWindow {
    Main,
    Onboarding,
    Popover,
    Settings,
}

impl ManagedWindow {
    fn rebuild_after_destroy(self, app: &tauri::AppHandle) {
        match self {
            Self::Main => main_window::rebuild_after_destroy(app),
            Self::Onboarding => onboarding_window::rebuild_after_destroy(app),
            Self::Popover => popover::rebuild_after_destroy(app),
            Self::Settings => settings::rebuild_after_destroy(app),
        }
    }
}

fn rebuild_after_destroy_for_label(label: &str) -> Option<ManagedWindow> {
    match label {
        main_window::LABEL => Some(ManagedWindow::Main),
        onboarding_window::LABEL => Some(ManagedWindow::Onboarding),
        popover::LABEL => Some(ManagedWindow::Popover),
        settings::LABEL => Some(ManagedWindow::Settings),
        _ => None,
    }
}

/// Queue a replacement after the current window event returns.
fn defer_rebuild_after_destroy(app: &tauri::AppHandle, window: ManagedWindow) {
    app.state::<WindowRebuildState>().begin();
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        // `run_on_main_thread` runs inline when called from the main thread.
        // The async task forces the rebuild onto a later event-loop turn.
        let rebuild_app = app.clone();
        let finish_app = app.clone();
        if let Err(error) = app.run_on_main_thread(move || {
            window.rebuild_after_destroy(&rebuild_app);
            finish_app.state::<WindowRebuildState>().finish();
        }) {
            app.state::<WindowRebuildState>().finish();
            ::tracing::error!(event = "window_rebuild_schedule_failed", error = %error);
        }
    });
}

/// Window policy shared by every window the shell creates.
fn on_window_event(window: &tauri::Window, event: &WindowEvent) {
    if window.label() == main_window::LABEL
        && matches!(event, WindowEvent::Focused(_) | WindowEvent::Resized(_))
        && let Some(main_window) = window.app_handle().get_webview_window(main_window::LABEL)
    {
        main_window::emit_visibility_changed(&main_window);
    }
    if window.label() == onboarding_window::LABEL
        && let Some(onboarding) = window
            .app_handle()
            .get_webview_window(onboarding_window::LABEL)
    {
        match event {
            WindowEvent::Focused(_) | WindowEvent::Resized(_) => {
                onboarding_window::emit_visibility_changed(&onboarding);
            }
            WindowEvent::CloseRequested { .. } => {
                onboarding_window::on_close_requested(&onboarding)
            }
            _ => {}
        }
    }
    if let Some(manager) = window
        .app_handle()
        .try_state::<popover_peek::PopoverPeekManager>()
    {
        manager.handle_anchor_event(window, event);
        #[cfg(not(target_os = "macos"))]
        if window.label() == popover_peek::LABEL && matches!(event, WindowEvent::Destroyed) {
            manager.handle_companion_destroyed();
            if manager.state().target.is_some() {
                let app = window.app_handle().clone();
                tauri::async_runtime::spawn(async move {
                    main_window::on_main(&app, popover_peek::rebuild_if_targeted);
                });
            }
        }
    }
    match event {
        // A popover is dismissed by looking away from it. Anything else that
        // takes focus — another app, the settings window — closes it.
        WindowEvent::Focused(false) if window.label() == popover::LABEL => {
            popover::hide_on_focus_loss(window);
        }
        WindowEvent::Focused(false) if window.label() == antiburn_nudge::NUDGE_LABEL => {
            if let Some(manager) = window
                .app_handle()
                .try_state::<antiburn_nudge::NudgeManager>()
            {
                manager.on_window_focus_lost();
            }
        }
        WindowEvent::CloseRequested { api, .. } => {
            let quit_when_main_closes = cfg!(not(target_os = "macos"))
                && window
                    .app_handle()
                    .try_state::<store::Store>()
                    .map(|store| store.settings_snapshot())
                    .is_some_and(|settings| !settings.tray_shown());
            match close_policy(window.label(), quit_when_main_closes) {
                ClosePolicy::Allow => {}
                ClosePolicy::HideMain => {
                    api.prevent_close();
                    if let Some(window) = window.app_handle().get_webview_window(main_window::LABEL)
                    {
                        main_window::close(&window);
                    }
                }
                ClosePolicy::QuitApp => {
                    api.prevent_close();
                    main_window::exit_after_placement_flush(window.app_handle());
                }
                ClosePolicy::HidePopover => {
                    api.prevent_close();
                    // Through `popover::hide` rather than `window.hide()`, so
                    // this path answers to the pin like every dismissal does.
                    popover::hide(window.app_handle());
                }
                ClosePolicy::HideNudge => {
                    api.prevent_close();
                    if let Some(manager) = window
                        .app_handle()
                        .try_state::<antiburn_nudge::NudgeManager>()
                    {
                        manager.dismiss();
                    }
                }
            }
        }
        WindowEvent::Destroyed => {
            if let Some(rebuild) = rebuild_after_destroy_for_label(window.label()) {
                defer_rebuild_after_destroy(window.app_handle(), rebuild);
            }
        }
        WindowEvent::Moved(_) | WindowEvent::Resized(_) if window.label() == main_window::LABEL => {
            main_window::schedule_placement_save(window.app_handle());
        }
        WindowEvent::Moved(_) | WindowEvent::ScaleFactorChanged { .. }
            if window.label() == settings::LABEL =>
        {
            let app = window.app_handle();
            if let Err(error) =
                settings::reconcile_interface_scale(app, interface_scale::current(app))
            {
                ::tracing::error!(event = "settings_minimum_size_failed", error = %error);
            }
        }
        _ => {}
    }
}

/// Registers the GitHub Releases updater.
///
/// Development builds never install it, so `pnpm dev` makes no request to a
/// service of ours at all. A release build without a configured signing public key
/// does not install it either: an updater that cannot verify what it downloads
/// is worse than none. Either way the app starts, and
/// [`updates::supported`] reports the truth — it is set from *here*, on the one
/// path where registration actually succeeded, so nothing downstream can claim
/// an update capability this build does not have.
fn install_updater(app: &tauri::AppHandle) {
    #[cfg(not(debug_assertions))]
    {
        if !updates::signing_key_configured(app) {
            ::tracing::warn!(event = "updater_disabled_no_public_key");
            return;
        }
        match app.plugin(tauri_plugin_updater::Builder::new().build()) {
            Ok(()) => {
                if let Some(state) = app.try_state::<updates::UpdaterState>() {
                    state.note_registered();
                }
                ::tracing::info!(event = "updater_registered");
            }
            Err(error) => ::tracing::warn!(
                event = "updater_registration_failed",
                error = %error
            ),
        }
    }
    #[cfg(debug_assertions)]
    {
        // The plugin is the only surface that talks to a service of ours;
        // a development run must not carry it at all.
        let _ = app;
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ClosePolicy, Schedulers, abort_schedulers, close_policy, finish_retention_cleanup,
        rebuild_after_destroy_for_label, should_prevent_exit,
    };
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn launch_requests_wait_for_preparation_and_coalesce() {
        use super::LaunchRequest::Surface;

        let launch = super::RepeatedLaunch::default();
        assert!(!launch.open_now(Surface));
        assert!(!launch.open_now(Surface));
        assert_eq!(launch.finish_setup(), Some(Surface));
        assert!(launch.open_now(Surface));

        let background = super::RepeatedLaunch::default();
        assert_eq!(background.finish_setup(), None);
        assert!(background.open_now(Surface));
    }

    #[test]
    fn a_link_claims_only_the_open_event_of_its_own_action() {
        use std::time::{Duration, Instant};

        let limit = Duration::from_millis(200);
        let activated_at = Instant::now();
        let launch = super::RepeatedLaunch::default();
        assert!(!launch.link_claims_open(activated_at, limit));

        launch.note_link(activated_at + Duration::from_millis(50));
        assert!(launch.link_claims_open(activated_at, limit));
        launch.note_link(activated_at);
        assert!(launch.link_claims_open(activated_at + limit, limit));
        let later = activated_at + Duration::from_secs(1);
        assert!(!launch.link_claims_open(later, limit));
    }

    #[test]
    fn a_link_during_preparation_replaces_an_ordinary_open_in_either_order() {
        use super::LaunchRequest::{Link, Surface};

        let link = Link(super::app_link::AppLink::SignIn);
        for requests in [[link, Surface], [Surface, link], [link, link]] {
            let launch = super::RepeatedLaunch::default();
            for request in requests {
                assert!(!launch.open_now(request));
            }
            assert_eq!(launch.finish_setup(), Some(link));
            assert!(launch.open_now(link));
        }
    }

    #[test]
    fn default_windows_can_request_session_limit_allocations() {
        let permissions = include_str!("../permissions/default.toml");
        assert!(
            permissions
                .lines()
                .any(|line| line.trim() == "\"allow-get-session-limit-allocations\",")
        );
    }

    /// Settings → Agents, Sessions, Privacy, and Checks use the app's
    /// default set, so every command those panes call must be in it, or in
    /// a capability that names the settings window.
    #[test]
    fn settings_window_has_permissions_for_settings_commands() {
        let defaults = include_str!("../permissions/default.toml");
        for expected in [
            "allow-agent-session-locations",
            "allow-get-settings",
            "allow-set-settings",
            "allow-get-scan-status",
            "allow-scan-now",
            "allow-scan-history",
            "allow-cancel-scan",
            "allow-app-info",
            "allow-list-session-folders",
            "allow-list-repositories",
            "allow-refresh-repositories",
            "allow-get-folder-permissions",
            "allow-recheck-folder-permissions",
            "allow-get-consent-diagnostics",
            "allow-open-folder-access-settings",
            "allow-open-analytics-documentation",
            "allow-open-privacy-guide",
            "allow-request-folder-access",
            "allow-get-check-availability",
            "allow-open-main-window-section",
        ] {
            let line = format!("\"{expected}\",");
            assert!(
                defaults.lines().any(|candidate| candidate.trim() == line),
                "missing {expected}"
            );
        }
        let default_capability = include_str!("../capabilities/default.json");
        assert!(default_capability.contains("\"settings\""));
        assert!(default_capability.contains("\"default\""));
    }

    #[test]
    fn sessions_settings_windows_can_open_the_cloud_waitlist() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/sessions-waitlist.json")).unwrap();
        assert_eq!(
            capability["windows"],
            serde_json::json!(["main", "settings"])
        );
        assert_eq!(
            capability["permissions"],
            serde_json::json!(["allow-open-cloud-waitlist"])
        );
        for source in [
            include_str!("../tauri.conf.json"),
            include_str!("../tauri.debug.conf.json"),
        ] {
            let config: serde_json::Value = serde_json::from_str(source).unwrap();
            assert!(
                config["app"]["security"]["capabilities"]
                    .as_array()
                    .unwrap()
                    .contains(&capability["identifier"])
            );
        }
    }

    #[test]
    fn retired_ssh_commands_have_no_registered_handlers_or_default_permissions() {
        let defaults = include_str!("../permissions/default.toml");
        let main = include_str!("../capabilities/main.json");
        let commands = include_str!("app_commands.rs");
        for retired in [
            "get_remote_hosts",
            "get_remote_sync_status",
            "check_remote_host",
            "add_remote_host",
            "update_remote_host",
            "set_remote_host_sync_enabled",
            "remove_remote_host",
            "scan_remote_host",
            "set_remote_sync_interval",
            "open_remote_helper_downloads",
        ] {
            let permission = format!("\"allow-{}\"", retired.replace('_', "-"));
            assert!(!defaults.contains(&permission), "retired {permission}");
            assert!(!main.contains(&permission), "retired main {permission}");
            assert!(
                !commands.contains(&format!("\"{retired}\"")),
                "retired {retired}"
            );
        }
    }

    #[test]
    fn main_window_capability_includes_window_actions_without_broad_defaults() {
        let capability = include_str!("../capabilities/main.json");
        for expected in [
            "\"core:webview:allow-internal-toggle-devtools\"",
            "\"core:event:allow-listen\"",
            "\"core:event:allow-unlisten\"",
            "\"core:window:allow-start-dragging\"",
            "\"core:window:allow-internal-toggle-maximize\"",
            "\"allow-get-settings\"",
            "\"allow-get-main-window-visible\"",
            "\"allow-list-recent-sessions\"",
            "\"allow-get-session-analysis\"",
            "\"allow-get-subagent-analysis\"",
            "\"allow-get-live-usage\"",
            "\"allow-start-live-usage\"",
            "\"allow-refresh-live-usage\"",
            "\"allow-get-live-sessions\"",
            "\"allow-get-live-sessions-for\"",
            "\"allow-get-session-limit-allocations\"",
            "\"allow-get-session-hygiene\"",
            "\"allow-set-settings\"",
            "\"allow-reveal-source\"",
            "\"allow-delete-session-data\"",
            "\"allow-existing-main-window-session-targets\"",
            "\"dialog:allow-confirm\"",
            "\"allow-main-window-ready\"",
            "\"allow-main-window-health-ack\"",
            "\"allow-main-window-pending-health-check\"",
            "\"allow-report-main-window-render-status\"",
            "\"allow-report-main-window-render-failure\"",
            "\"allow-request-main-window-recovery\"",
            "\"allow-peek-main-window-navigation-target\"",
            "\"allow-acknowledge-main-window-navigation-target\"",
            // The Overview's step settings (Agents, Sessions, Checks).
            "\"dialog:allow-open\"",
            "\"allow-agent-session-locations\"",
            "\"allow-scan-now\"",
            "\"allow-open-folder-access-settings\"",
            "\"allow-get-consent-diagnostics\"",
            "\"allow-get-folder-permissions\"",
            "\"allow-list-repositories\"",
            "\"allow-list-session-folders\"",
            "\"allow-recheck-folder-permissions\"",
            "\"allow-refresh-repositories\"",
            "\"allow-app-info\"",
            "\"allow-scan-history\"",
            "\"allow-cancel-scan\"",
            "\"allow-get-check-availability\"",
            "\"allow-open-main-window-section\"",
        ] {
            assert!(capability.contains(expected), "missing {expected}");
        }
        for excluded in ["\"default\"", "dialog:default", "opener:default"] {
            assert!(!capability.contains(excluded), "unexpected {excluded}");
        }
    }

    const CLOUD_ACCOUNT_COMMANDS: &[&str] = &[
        "cloud_begin",
        "cloud_cancel",
        "cloud_folder_sync_inspect",
        "cloud_folder_sync_now",
        "cloud_folder_sync_read",
        "cloud_folder_sync_refresh_workspaces",
        "cloud_folder_sync_request_access",
        "cloud_folder_sync_save",
        "cloud_folder_sync_set_paused",
        "cloud_folder_sync_status",
        "cloud_open_dashboard",
        "cloud_save_draft",
        "cloud_sign_out",
        "cloud_status",
        "cloud_workspaces",
    ];

    #[test]
    fn cloud_commands_require_the_explicit_feature() {
        macro_rules! names {
            ($( $(#[$meta:meta])* $handler:path => $name:literal, )*) => {
                &[$($(#[$meta])* $name,)*]
            };
        }
        let commands: &[&str] = with_app_commands!(names);
        let mut registered = commands
            .iter()
            .copied()
            .filter(|name| name.starts_with("cloud_"))
            .collect::<Vec<_>>();
        registered.sort_unstable();
        let mut expected = Vec::new();
        if cfg!(feature = "cloud") {
            expected.extend_from_slice(CLOUD_ACCOUNT_COMMANDS);
            expected.push("cloud_preview_window");
            expected.push("cloud_session_sync");
            expected.sort_unstable();
        }
        assert_eq!(registered, expected);
    }

    #[test]
    fn bundle_configs_grant_no_cloud_capability_and_register_one_exact_scheme() {
        // The Tauri CLI merges each override into the base configuration. An
        // absent key keeps the base scheme, and a null value removes it.
        let scheme = |name: &str| Some(serde_json::json!({ "desktop": { "schemes": [name] } }));
        for (source, deep_link) in [
            (include_str!("../tauri.conf.json"), scheme("antiburn")),
            (
                include_str!("../tauri.debug.conf.json"),
                scheme("antiburn-debug"),
            ),
            (
                include_str!("../tauri.memory-probe.conf.json"),
                Some(serde_json::Value::Null),
            ),
            (include_str!("../tauri.release.conf.json"), None),
            (include_str!("../tauri.sidecar.conf.json"), None),
        ] {
            let config: serde_json::Value = serde_json::from_str(source).unwrap();
            assert_eq!(
                config.pointer("/plugins/deep-link"),
                deep_link.as_ref(),
                "{source}"
            );
            if let Some(capabilities) = config["app"]["security"]["capabilities"].as_array() {
                assert!(capabilities.iter().all(|capability| {
                    !capability
                        .as_str()
                        .is_some_and(|name| name.starts_with("cloud-"))
                }));
            }
        }
        let permissions = include_str!("../capabilities/onboarding.json");
        assert!(!permissions.contains("allow-cloud-"));
        let cargo = include_str!("../Cargo.toml");
        assert!(cargo.contains("default = []"));
        assert!(cargo.contains("distribution = []"));
    }

    #[test]
    #[cfg(feature = "cloud")]
    fn cloud_account_capability_reaches_existing_onboarding_and_settings() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../cloud-capabilities/account.json")).unwrap();
        assert_eq!(
            capability["windows"],
            serde_json::json!(["main", "settings", "onboarding"])
        );
        let mut permissions = capability["permissions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|value| value.as_str().unwrap())
            .collect::<Vec<_>>();
        permissions.sort_unstable();
        let mut expected = CLOUD_ACCOUNT_COMMANDS
            .iter()
            .map(|command| format!("allow-{}", command.replace('_', "-")))
            .collect::<Vec<_>>();
        expected.sort_unstable();
        assert_eq!(permissions, expected);
    }

    #[test]
    fn checks_settings_capability_also_covers_the_main_window() {
        let capability = include_str!("../capabilities/checks-settings.json");
        assert!(capability.contains("\"main\""), "missing main window");
        assert!(
            capability.contains("\"settings\""),
            "missing settings window"
        );
        for command in [
            "get_system_one_settings",
            "test_system_one_connection",
            "save_system_one_connection",
            "remove_system_one_connection",
            "retry_system_one_connection_operation",
            "switch_system_one_connection",
            "refresh_system_one_limits",
            "remove_system_one_credential",
        ] {
            assert!(include_str!("app_commands.rs").contains(command));
            assert!(
                capability.contains(&format!("allow-{}", command.replace('_', "-"))),
                "missing permission for {command}"
            );
        }
        for command in [
            "run_check_backfill",
            "set_check_history_days",
            "get_burn_check_target_evidence",
        ] {
            assert!(!include_str!("app_commands.rs").contains(command));
            assert!(!capability.contains(&format!("allow-{}", command.replace('_', "-"))));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn bundled_app_is_not_an_lsui_element_agent() {
        assert!(!include_str!("../Info.plist").contains("LSUIElement"));
    }

    #[test]
    fn window_destruction_stays_resident_but_explicit_exit_lands() {
        assert!(should_prevent_exit(None));
        assert!(!should_prevent_exit(Some(0)));
    }

    #[test]
    fn retention_cleanup_finishes_before_shutdown_continues() {
        let completed = Arc::new(AtomicBool::new(false));
        let worker_completed = Arc::clone(&completed);
        let mut handle = Some(tauri::async_runtime::spawn_blocking(move || {
            worker_completed.store(true, Ordering::Release);
        }));

        finish_retention_cleanup(&mut handle);

        assert!(completed.load(Ordering::Acquire));
        assert!(handle.is_none());
    }

    #[tokio::test]
    async fn a_scheduler_stop_leaves_the_claim_reclaimable() {
        use std::sync::Mutex;
        use std::sync::mpsc;
        use std::time::Duration;

        use crate::analysis::{EvidencePass, PassOutcome, PassSignal, SessionAnalysis};
        use crate::insights_worker::{
            PassFuture, WorkerHandle, WorkerLoopSignals, continue_before_claim, worker_loop,
        };
        use crate::store::{EvidenceStatus, SessionKey, SessionRecord, Store};

        let store = Arc::new(
            Store::open_in_memory(std::path::Path::new("/tmp/antiburn-stop-test")).unwrap(),
        );
        let key = SessionKey::new("native", "claude-code", "shutdown");
        store
            .upsert_sessions(
                &[SessionRecord {
                    key: key.clone(),
                    source_kind: "file".into(),
                    source_label: "/tmp/shutdown.jsonl".into(),
                    wsl_distro: None,
                    title: None,
                    title_source: None,
                    cwd: None,
                    recorded_cwd: Some(String::new()),
                    project_root: None,
                    surface: "cli".into(),
                    updated_at_epoch: Some(100),
                    activity_cursor: String::new(),
                    activity_source: "event".into(),
                    subagent_count: 0,
                    fork_parent_session_id: None,
                    source_fingerprint: Some("sv1:shutdown".into()),
                }],
                &crate::agents::evidence_cohort(),
            )
            .unwrap();
        let handle = Arc::new(WorkerHandle::default());
        let (release, blocked) = mpsc::channel();
        let blocked = Arc::new(Mutex::new(blocked));
        let (entered, pass_entered) = mpsc::channel();
        let pass_blocked = Arc::clone(&blocked);
        let (completed, pass_completed) = mpsc::channel();
        let runner = move |_: &SessionRecord, _: PassSignal, _: i64| {
            let blocked = Arc::clone(&pass_blocked);
            let entered = entered.clone();
            let completed = completed.clone();
            Box::pin(async move {
                let job = tauri::async_runtime::spawn_blocking(move || {
                    entered.send(()).unwrap();
                    blocked.lock().unwrap().recv().unwrap();
                });
                let (settled, wait_for_settle) = tokio::sync::oneshot::channel();
                tauri::async_runtime::spawn(async move {
                    job.await.unwrap();
                    let _ = settled.send(());
                    completed.send(()).unwrap();
                });
                let _ = wait_for_settle.await;
                EvidencePass {
                    analysis: SessionAnalysis::unavailable(),
                    source_fingerprint: None,
                    evidence: None,
                    outcome: PassOutcome::SourceMissing,
                    source_outcomes: Vec::new(),
                    tool_result_observations: Vec::new(),
                    tool_result_observations_complete: false,
                    native_tool_result_source_format: None,
                }
            }) as PassFuture
        };
        let announced = Arc::new(Mutex::new(Vec::new()));
        let task_announced = Arc::clone(&announced);
        let task_store = Arc::clone(&store);
        let task_handle = Arc::clone(&handle);
        struct DropSignal(Option<tokio::sync::oneshot::Sender<()>>);
        impl Drop for DropSignal {
            fn drop(&mut self) {
                if let Some(sender) = self.0.take() {
                    let _ = sender.send(());
                }
            }
        }
        let (dropped, worker_dropped) = tokio::sync::oneshot::channel();
        let task = tauri::async_runtime::spawn(async move {
            let _drop_signal = DropSignal(Some(dropped));
            worker_loop(
                &task_store,
                &task_handle,
                &|| 100,
                &runner,
                &|key| task_announced.lock().unwrap().push(key.clone()),
                &WorkerLoopSignals {
                    report_changed: &|| {},
                    backlog: &|_| {},
                    before_claim: &continue_before_claim,
                },
                &|_, _| {},
            )
            .await;
        });
        pass_entered
            .recv_timeout(Duration::from_secs(1))
            .expect("the blocking pass starts");
        let processing = store.evidence(&key).unwrap().unwrap();
        assert_eq!(processing.status, EvidenceStatus::Processing);
        let analysis_before = store.analysis(&key).unwrap();
        let schedulers = Schedulers::default();
        schedulers.push(task);

        abort_schedulers(Some(&schedulers));
        tokio::time::timeout(Duration::from_secs(1), worker_dropped)
            .await
            .expect("the async worker stops")
            .expect("the async worker reports its drop");
        assert_eq!(store.evidence(&key).unwrap().unwrap(), processing);
        release.send(()).unwrap();
        pass_completed
            .recv_timeout(Duration::from_secs(1))
            .expect("the blocking job fully settles after worker abort");
        assert_eq!(store.analysis(&key).unwrap(), analysis_before);
        assert_eq!(store.evidence(&key).unwrap().unwrap(), processing);
        assert!(announced.lock().unwrap().is_empty());

        store
            .reconcile_evidence_revisions(
                &crate::agents::evidence_cohort(),
                crate::analysis::projection_revisions(),
            )
            .unwrap();
        assert_eq!(
            store.evidence(&key).unwrap().unwrap().status,
            EvidenceStatus::Pending
        );
    }

    #[test]
    fn only_transient_windows_intercept_close() {
        assert_eq!(
            close_policy(super::main_window::LABEL, false),
            ClosePolicy::HideMain
        );
        assert_eq!(
            close_policy(super::main_window::LABEL, true),
            ClosePolicy::QuitApp
        );
        assert_eq!(
            close_policy(super::popover::LABEL, false),
            ClosePolicy::HidePopover
        );
        assert_eq!(
            close_policy(super::settings::LABEL, false),
            ClosePolicy::Allow
        );
        assert_eq!(
            close_policy(super::onboarding_window::LABEL, true),
            ClosePolicy::Allow
        );
        assert_eq!(
            close_policy(antiburn_nudge::NUDGE_LABEL, false),
            ClosePolicy::HideNudge
        );
    }

    #[test]
    fn only_managed_windows_select_their_deferred_rebuild_handler() {
        let cases = [
            (super::main_window::LABEL, super::ManagedWindow::Main),
            (
                super::onboarding_window::LABEL,
                super::ManagedWindow::Onboarding,
            ),
            (super::popover::LABEL, super::ManagedWindow::Popover),
            (super::settings::LABEL, super::ManagedWindow::Settings),
        ];

        for (label, expected) in cases {
            let actual = rebuild_after_destroy_for_label(label)
                .expect("a managed window selects a rebuild handler");
            assert_eq!(actual, expected);
        }
        assert!(rebuild_after_destroy_for_label("unmanaged").is_none());
    }
}
