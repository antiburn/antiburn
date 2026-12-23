//! Feature-gated Cloud IPC for the existing onboarding and Settings surfaces.
//! The controller owns authentication and source-listing side effects. Renderer
//! snapshots contain no credentials and do not authorize content capture or upload.
//! One admission slot owns synchronous I/O. Cleanup waits asynchronously; browser
//! socket waiting runs separately and must recheck generations after admission.

mod auth;
#[cfg(any(unix, windows))]
mod device_broker;
mod engine;
mod file_sources;
pub mod folder_catalog;
pub(crate) mod folder_sync;
#[cfg(test)]
#[cfg(debug_assertions)]
mod http_tests;
mod loopback;
mod repository_checkout;
pub(crate) mod repository_origin;
pub(crate) mod session_sync;
mod state;
#[cfg(test)]
mod tests;
mod upload;
mod work;

use auth::{Config, EligibleWorkspace, Failure, HttpTransport, Identity, KeyringVault, Workspace};
use engine::{Engine, RequestAuthority, SharedEngine};
use serde::{Deserialize, Serialize};
use std::{
    collections::HashSet,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
    },
};
use tauri::{Emitter, Manager};
use tauri_plugin_opener::OpenerExt;
use work::BlockingWork;

/// Apply local path exclusions before reading source or checkout metadata.
fn is_ignored(path: &Path, ignored: &HashSet<String>) -> bool {
    ignored.iter().any(|excluded| {
        let excluded = Path::new(excluded);
        #[cfg(windows)]
        {
            antiburn_cloud_sync::policy::historical_path_is_under(path, excluded)
        }
        #[cfg(not(windows))]
        {
            path.starts_with(excluded)
        }
    })
}

/// Closed renderer-safe authentication outcomes, not permission to capture content.
#[derive(Clone, Copy, Debug, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AuthStatus {
    #[default]
    Idle,
    Opening,
    Waiting,
    Returned,
    SignedIn,
    SignedOut,
    Cancelled,
    Expired,
    BrowserFailed,
    Offline,
    Rejected,
    InvalidResponse,
    CredentialFailed,
    Unavailable,
    ReauthRequired,
}

/// Status of a browser access update, including when local access expires.
#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AccessUpdateStatus {
    Waiting,
    Denied,
    Failed,
}

/// Request replacement of the current grant for the installed release.
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccessUpdate {
    Required,
}

impl From<Failure> for AuthStatus {
    fn from(value: Failure) -> Self {
        match value {
            Failure::Offline | Failure::OfflineBeforeSend | Failure::Temporary { .. } => {
                Self::Offline
            }
            Failure::Rejected => Self::Rejected,
            Failure::InvalidResponse => Self::InvalidResponse,
            Failure::CredentialFailed => Self::CredentialFailed,
            Failure::Cancelled => Self::Cancelled,
            Failure::Unavailable => Self::Unavailable,
            Failure::ReauthRequired => Self::ReauthRequired,
        }
    }
}

/// Persisted nested setup position, separate from the host onboarding step.
#[derive(Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum Screen {
    #[default]
    Handoff,
    Identity,
    Folders,
    Complete,
}

/// Preferences for one account and personal destination, never durable content consent.
#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Draft {
    screen: Screen,
}

/// Untrusted renderer intent that must match the engine's current personal grant.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DestinationBinding {
    account_id: String,
    destination_id: String,
}

impl DestinationBinding {
    fn matches_grant(&self, session: &auth::Session) -> bool {
        self.account_id == session.user.id && self.destination_id == session.workspace.id
    }

    /// Reject a changed account, destination, or explicit team without fallback.
    fn matches(&self, session: &auth::Session) -> bool {
        self.matches_grant(session) && session.workspace.kind == auth::WorkspaceKind::Personal
    }
}

/// Expected device grant for an internal onboarding draft write.
#[derive(Clone, Deserialize, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct DraftGrantBinding {
    grant_id: String,
    grant_expires_at: i64,
}

/// Keep a completion bound to its grant. Older drafts have no grant binding.
#[derive(Default, Deserialize, Serialize)]
struct SavedDraft {
    screen: Screen,
    #[serde(default)]
    grant: Option<DraftGrantBinding>,
}

impl SavedDraft {
    fn decode(value: Option<String>) -> anyhow::Result<Self> {
        Ok(value
            .map(|value| serde_json::from_str(&value))
            .transpose()?
            .unwrap_or_default())
    }

    fn screen_for(&self, grant: &DraftGrantBinding) -> Screen {
        if self.grant.as_ref().is_none_or(|saved| saved == grant) {
            self.screen
        } else {
            Screen::Identity
        }
    }
}

impl DraftGrantBinding {
    fn for_session(session: &auth::Session) -> Self {
        Self {
            grant_id: session.grant_id.clone(),
            grant_expires_at: session.expires_at,
        }
    }
}

/// Reject a result from a replaced grant before any draft or policy write.
/// Other draft edits keep their existing account and destination binding.
fn validate_draft_grant(
    session: &auth::Session,
    expected_grant: Option<&DraftGrantBinding>,
    entering_folders: bool,
) -> Result<(), String> {
    let matches = match expected_grant {
        Some(grant) => session.matches_grant_identity(&grant.grant_id, grant.grant_expires_at),
        None => !entering_folders,
    };
    if !matches {
        return Err("Cloud device access changed. Check workspaces again.".into());
    }
    Ok(())
}

/// Renderer state for one current account. `auth_enabled` describes configured
/// service availability, not the binary's `cloud` feature or upload authority.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Snapshot {
    auth_enabled: bool,
    analytics_required: bool,
    dashboard_available: bool,
    access_update_available: bool,
    access_update: Option<AccessUpdateStatus>,
    capture_enabled: bool,
    folder_sync_version: u8,
    status: AuthStatus,
    reconnecting: bool,
    identity: Option<Identity>,
    expires_at: Option<i64>,
    grant_expires_at: Option<i64>,
    grant_id: Option<String>,
    destination: Option<Workspace>,
    session_receipt_scope: Option<SessionReceiptScope>,
    setup_error: Option<String>,
    draft: Draft,
}

/// Receipt display authority for Sessions. The key fences renderer reads
/// across account, service, and grant changes.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct SessionReceiptScope {
    key: String,
    expires_at: i64,
    live: bool,
}

/// Separate workers own account changes, sync mutations, and local listing.
/// Atomic generations invalidate queued work and fence stale replies.
pub(crate) struct Controller {
    auth_changes: BlockingWork,
    sync_work: BlockingWork,
    reads: BlockingWork,
    setup_ready: AtomicBool,
    engine: Mutex<Engine>,
    folder_sync: folder_sync::Host,
    session_sync: session_sync::WorkspaceCache,
    attempt_generation: AtomicU64,
    sign_in_generation: AtomicU64,
    account_generation: AtomicU64,
    account_admission: Arc<tokio::sync::Mutex<()>>,
    recorded_status: Mutex<AuthStatus>,
}

/// Supply UTC seconds for fixed grant deadlines and browser-attempt expiry.
fn now() -> i64 {
    time::OffsetDateTime::now_utc().unix_timestamp()
}

/// Initialize feature tables only inside admitted blocking work. Failed attempts
/// leave readiness false so a later read can retry; auth cleanup does not need them.
fn ensure_cloud_setup(ready: &AtomicBool, store: &crate::store::Store) -> Result<(), String> {
    if !ready.load(Ordering::Acquire) {
        store
            .initialize_cloud_setup()
            .map_err(|_| "Could not initialize Cloud setup. Try again.".to_owned())?;
        ready.store(true, Ordering::Release);
    }
    Ok(())
}

/// Read account-bound preferences in a blocking worker, never as content consent.
fn draft(app: &tauri::AppHandle, session: Option<&auth::Session>) -> Result<Draft, String> {
    let Some(session) = session else {
        return Ok(Draft::default());
    };
    let store = app.state::<crate::store::Store>();
    ensure_cloud_setup(&app.state::<Controller>().setup_ready, &store)?;
    let saved = store
        .cloud_draft(&session.user.id, &session.workspace.id)
        .and_then(SavedDraft::decode)
        .map_err(|_| "Could not read Cloud setup.")?;
    Ok(Draft {
        screen: saved.screen_for(&DraftGrantBinding::for_session(session)),
    })
}

/// Build safe view state in a blocking worker. Account generations hide stale
/// identity. Recheck expiry after store reads; setup failures do not hide cleanup.
fn snapshot(app: &tauri::AppHandle, engine: &Engine) -> Snapshot {
    let current = || {
        engine.generation
            == app
                .state::<Controller>()
                .account_generation
                .load(Ordering::Acquire)
    };
    let session = if current() { engine.session() } else { None };
    let (mut draft, mut setup_error) = match draft(app, session) {
        Ok(draft) => (draft, None),
        Err(error) => (Draft::default(), Some(error)),
    };
    if session.is_none() {
        draft.screen = Screen::Handoff;
    }
    let analytics_required = crate::analytics::cloud_required(app);
    let current = current();
    let session = session.filter(|_| current && engine.session().is_some());
    if !current || session.is_none() {
        draft = Draft::default();
        setup_error = None;
    }
    Snapshot {
        auth_enabled: engine.config.is_some(),
        analytics_required,
        dashboard_available: engine
            .config
            .as_ref()
            .is_some_and(|config| config.dashboard.is_some()),
        access_update_available: session.is_some_and(auth::Session::needs_access_update),
        access_update: engine.access_update.filter(|status| {
            current && (session.is_some() || matches!(status, AccessUpdateStatus::Waiting))
        }),
        capture_enabled: folder_sync::CAPTURE_SUPPORTED
            && setup_error.is_none()
            && session.is_some_and(|session| session.allows(auth::DeviceAction::CaptureWrite)),
        folder_sync_version: 1,
        status: if !current {
            AuthStatus::Cancelled
        } else if engine.status == AuthStatus::SignedIn && session.is_none() {
            AuthStatus::Offline
        } else {
            engine.status
        },
        reconnecting: current && session.is_none() && engine.reconnecting(),
        identity: session.map(Identity::from),
        expires_at: engine
            .attempt
            .as_ref()
            .filter(|_| current)
            .map(|attempt| attempt.expires_at),
        grant_expires_at: session.map(|session| session.expires_at),
        grant_id: session.map(|session| session.grant_id.clone()),
        destination: session.map(|session| session.workspace.clone()),
        session_receipt_scope: engine
            .session_receipt_principal()
            .filter(|_| current && folder_sync::CAPTURE_SUPPORTED)
            .map(|principal| SessionReceiptScope {
                key: serde_json::json!([
                    engine.generation,
                    principal.user.id,
                    principal.workspace.id,
                    principal.iss,
                    principal.resource,
                    principal.grant_id,
                    principal.expires_at
                ])
                .to_string(),
                expires_at: principal.expires_at,
                live: engine.status == AuthStatus::SignedIn && session.is_some(),
            }),
        setup_error,
        draft,
    }
}

/// Notify views without replaying operation outcomes when stored state is read.
fn emit_snapshot(app: &tauri::AppHandle, result: Snapshot) -> Snapshot {
    for window in ["onboarding", "main", "settings"] {
        let _ = app.emit_to(window, "cloud:changed", result.clone());
    }
    result
}

/// Record changed operation outcomes and notify views from admitted blocking work.
/// Read-only notifications use `emit_snapshot` so they do not replay analytics.
fn publish(app: &tauri::AppHandle, engine: &Engine) -> Snapshot {
    let result = snapshot(app, engine);
    let controller = app.state::<Controller>();
    if let Ok(mut previous) = controller.recorded_status.lock()
        && *previous != engine.status
    {
        use crate::analytics::event::OnboardingCloudStatus as Event;
        let event = match engine.status {
            AuthStatus::Idle => None,
            AuthStatus::Opening => Some(Event::Opening),
            AuthStatus::Waiting => Some(Event::Waiting),
            AuthStatus::Returned => Some(Event::Returned),
            AuthStatus::SignedIn => Some(Event::SignedIn),
            AuthStatus::SignedOut => Some(Event::SignedOut),
            AuthStatus::Cancelled => Some(Event::Cancelled),
            AuthStatus::Expired => Some(Event::Expired),
            AuthStatus::BrowserFailed => Some(Event::BrowserFailed),
            AuthStatus::Offline => Some(Event::Offline),
            AuthStatus::CredentialFailed => Some(Event::CredentialFailed),
            AuthStatus::Unavailable => Some(Event::Unavailable),
            AuthStatus::Rejected | AuthStatus::InvalidResponse | AuthStatus::ReauthRequired => {
                Some(Event::Failed)
            }
        };
        if let Some(event) = event {
            crate::analytics::record_cloud_status(app, event);
        }
        *previous = engine.status;
    }
    emit_snapshot(app, result)
}

/// Return whether a browser sign-in is in progress. This reads the last
/// published status, so it does not wait for Cloud work that holds the engine.
#[cfg(feature = "analytics")]
pub(crate) fn sign_in_pending(app: &tauri::AppHandle) -> bool {
    app.state::<Controller>()
        .recorded_status
        .lock()
        .is_ok_and(|status| {
            matches!(
                *status,
                AuthStatus::Opening | AuthStatus::Waiting | AuthStatus::Returned
            )
        })
}

/// Restore the analytics binding on the startup worker before analytics can
/// clean the queue or record launch. Do not start Cloud requests here.
pub(crate) fn prepare(app: &tauri::AppHandle, directory: &Path) {
    let config = Config::from_build();
    let state = state::StateStore::new(directory);
    let vault = KeyringVault::new(
        app.config().identifier.clone(),
        directory,
        config.as_ref(),
        #[cfg(windows)]
        state.clone(),
    );
    let engine = Engine::new(config, Box::new(vault), Box::new(HttpTransport), state)
        .with_identity_observer({
            let app = app.clone();
            move |change| match change {
                engine::IdentityChange::Resolved(user_id, interactive, traits) => {
                    crate::analytics::cloud_identity(&app, user_id, interactive, traits)
                }
                engine::IdentityChange::Uncertain => crate::analytics::cloud_identity_uncertain(),
            }
        })
        .with_access_observer({
            let app = app.clone();
            move || {
                invalidate_session_assessments(&app);
                folder_sync::notify_access_changed(&app)
            }
        });
    if cfg!(feature = "analytics") {
        engine.restore_identity();
    }
    app.manage(Controller {
        auth_changes: BlockingWork::default(),
        sync_work: BlockingWork::default(),
        reads: BlockingWork::new(4),
        setup_ready: AtomicBool::new(false),
        folder_sync: folder_sync::Host::new(directory),
        session_sync: session_sync::WorkspaceCache::default(),
        engine: Mutex::new(engine),
        attempt_generation: AtomicU64::new(0),
        sign_in_generation: AtomicU64::new(0),
        account_generation: AtomicU64::new(0),
        account_admission: Arc::default(),
        recorded_status: Mutex::new(AuthStatus::Idle),
    });
}

fn invalidate_session_assessments(app: &tauri::AppHandle) {
    for key in app
        .state::<crate::store::Store>()
        .invalidate_hygiene_snapshots()
    {
        crate::insights_worker::announce_hygiene(app, &key);
    }
}

/// Register capabilities on the main thread before starting account workers.
pub fn initialize(
    app: &tauri::AppHandle,
    directory: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    app.add_capability(include_str!("../../cloud-capabilities/account.json"))?;
    app.add_capability(include_str!("../../cloud-capabilities/session-sync.json"))?;
    app.add_capability(include_str!(
        "../../cloud-capabilities/onboarding-folder-access.json"
    ))?;
    #[cfg(debug_assertions)]
    app.add_capability(include_str!("../../cloud-capabilities/dev.json"))?;
    let config = app
        .state::<Controller>()
        .engine
        .try_lock()
        .map_err(|_| "Cloud is unavailable.")?
        .config
        .clone();
    #[cfg(any(unix, windows))]
    device_broker::start(app.clone(), directory.to_path_buf());
    if config.is_some() {
        tauri::async_runtime::spawn(recover_account(app.clone()));
    }
    folder_sync::start(app.clone(), config);
    Ok(())
}

/// Refresh native authority and notify all account surfaces, including when a
/// status read closes access. Callers must attach their event listener first.
#[tauri::command]
pub async fn cloud_status(
    app: tauri::AppHandle,
    retry_now: Option<bool>,
) -> Result<Snapshot, String> {
    let controller = app.state::<Controller>();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let work = controller.reads.clone();
    work.run(move || {
        let controller = app.state::<Controller>();
        let mut engine = controller
            .engine
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        let retry_now = retry_now == Some(true) && engine.generation == generation;
        Ok(refresh_account(&app, &mut engine, retry_now))
    })
    .await
}

fn refresh_account(app: &tauri::AppHandle, engine: &mut Engine, retry_now: bool) -> Snapshot {
    let controller = app.state::<Controller>();
    let generation = engine.generation;
    let current = || controller.account_generation.load(Ordering::Acquire) == generation;
    if !current() {
        return snapshot(app, engine);
    }
    let _ = if retry_now {
        engine.retry_refresh(now(), current)
    } else {
        engine.refresh(now(), current)
    };
    emit_snapshot(app, snapshot(app, engine))
}

/// Retry a previously active connection even when Settings is closed or sync
/// cannot start. Leave new sign-in attempts to their caller.
async fn recover_account(app: tauri::AppHandle) {
    loop {
        tokio::time::sleep(std::time::Duration::from_secs(30)).await;
        let work = app.state::<Controller>().reads.clone();
        let app = app.clone();
        let _ = work
            .run(move || {
                let controller = app.state::<Controller>();
                let mut engine = controller
                    .engine
                    .lock()
                    .map_err(|_| "Cloud is unavailable.")?;
                if engine.needs_refresh() {
                    refresh_account(&app, &mut engine, false);
                }
                // A failed local retirement must not leave Settings locked until restart.
                #[cfg(feature = "analytics")]
                if crate::analytics::retirement_pending()
                    && engine.generation == controller.account_generation.load(Ordering::Acquire)
                {
                    crate::analytics::cloud_identity(&app, None, false, None);
                    if !crate::analytics::retirement_pending() {
                        emit_snapshot(&app, snapshot(&app, &engine));
                    }
                }
                Ok(())
            })
            .await;
    }
}

/// Read current workspace choices without creating a grant or changing consent.
/// A missing service route fails closed.
#[tauri::command]
pub async fn cloud_workspaces(
    app: tauri::AppHandle,
    binding: DestinationBinding,
) -> Result<Vec<EligibleWorkspace>, String> {
    let started = std::time::Instant::now();
    let controller = app.state::<Controller>();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let work = controller.reads.clone();
    let read = work.run(move || {
        let controller = app.state::<Controller>();
        let current = || controller.account_generation.load(Ordering::Acquire) == generation;
        let mut engine =
            SharedEngine::new(&controller.engine, generation).with_session_sync_app(&app);
        let result = engine.eligible_workspaces(&binding, &current, &current);
        let result = engine
            .with_engine(|engine| {
                emit_snapshot(&app, snapshot(&app, engine));
                if result.is_ok()
                    && (!current()
                        || engine.generation != generation
                        || !engine
                            .session()
                            .is_some_and(|session| binding.matches(session)))
                {
                    return Err(Failure::Cancelled);
                }
                result
            })
            .map_err(|_| "Cloud is unavailable.")?;
        result.map_err(|failure| {
            match failure {
                Failure::Cancelled => "Cloud account changed.",
                Failure::ReauthRequired => {
                    "Could not verify Cloud access. Check your account status."
                }
                Failure::Rejected => "Cloud workspace access denied.",
                _ => "Could not verify Cloud workspaces.",
            }
            .into()
        })
    });
    let result = read.await;
    tracing::info!(
        event = "cloud_workspaces_checked",
        elapsed_ms = started.elapsed().as_millis() as u64,
        outcome = if result.is_ok() { "ok" } else { "failed" }
    );
    result
}

/// Open the configured browser dashboard without starting device approval.
/// The renderer cannot supply a URL or send device proof to the browser.
#[tauri::command]
pub async fn cloud_open_dashboard(app: tauri::AppHandle) -> Result<(), String> {
    let work = app.state::<Controller>().reads.clone();
    work.run(move || {
        let dashboard = Config::from_build()
            .and_then(|config| config.dashboard)
            .ok_or("The Cloud dashboard is not configured.")?;
        app.opener()
            .open_url(dashboard.as_str(), None::<&str>)
            .map_err(|_| "Could not open the Cloud dashboard.".into())
    })
    .await
}

/// Open browser approval after earlier changes finish. A queued attempt cannot
/// replace a newer cancellation or sign-out.
#[tauri::command]
pub async fn cloud_begin(
    app: tauri::AppHandle,
    access_update: Option<AccessUpdate>,
) -> Result<Snapshot, String> {
    let expected_generation = app
        .state::<Controller>()
        .attempt_generation
        .load(Ordering::Acquire);
    let work = app.state::<Controller>().auth_changes.clone();
    work.run(move || {
        let controller = app.state::<Controller>();
        let mut engine = controller
            .engine
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        if engine.generation != controller.account_generation.load(Ordering::Acquire) {
            return Err("Cloud sign-in was cancelled.".to_owned());
        }
        let started_at = now();
        let generation = claim_browser_attempt(
            &mut engine,
            &controller.attempt_generation,
            expected_generation,
            started_at,
            access_update.is_some(),
        )?;
        if controller.attempt_generation.load(Ordering::Acquire) != generation {
            return Err("Cloud sign-in was cancelled.".to_owned());
        }
        let account_generation = controller.account_generation.load(Ordering::Acquire);
        if engine.generation != account_generation {
            return Err("Cloud sign-in was cancelled.".to_owned());
        }
        if engine.config.is_none() {
            if access_update.is_some() {
                return Err("Cloud device access is unavailable.".into());
            }
            engine.status = if app
                .opener()
                .open_url("https://antiburn.com/cloud", None::<&str>)
                .is_ok()
            {
                AuthStatus::Idle
            } else {
                AuthStatus::BrowserFailed
            };
            return Ok(publish(&app, &engine));
        }
        let account_current =
            || controller.account_generation.load(Ordering::Acquire) == account_generation;
        let begun = match &access_update {
            Some(AccessUpdate::Required) => {
                engine.begin_access_update(started_at, generation, account_current)
            }
            None => engine.begin_account_sign_in(started_at, generation, account_current),
        };
        let (url, listener, attempt) = match begun {
            Ok(Some(value)) => value,
            Ok(None) => return Ok(publish(&app, &engine)),
            Err(error) => {
                if access_update.is_some() && engine.session().is_some() {
                    engine.access_update = Some(AccessUpdateStatus::Failed);
                } else {
                    engine.status = error.into();
                }
                return Ok(publish(&app, &engine));
            }
        };
        // A replacement sign-in cannot inherit queued account work from the
        // previous connection, even for the same user.
        let account_generation = if attempt.upgrade.is_some() {
            account_generation
        } else {
            if !advance_account_generation(&controller, &mut engine, account_generation) {
                return Ok(snapshot(&app, &engine));
            }
            #[cfg(feature = "analytics")]
            crate::analytics::identify::end_session();
            engine.generation
        };
        if !launch_account_browser(
            &mut engine,
            &attempt,
            || {
                controller.attempt_generation.load(Ordering::Acquire) == generation
                    && controller.account_generation.load(Ordering::Acquire) == account_generation
            },
            || app.opener().open_url(url, None::<&str>),
        )
        .map_err(|_| "Could not cancel Cloud sign-in.")?
        {
            return Ok(publish(&app, &engine));
        }
        if attempt.upgrade.is_none() {
            engine.status = AuthStatus::Waiting;
            controller
                .sign_in_generation
                .store(generation, Ordering::Release);
        }
        let config = engine.config.clone().ok_or("Cloud is unavailable.")?;
        let result = publish(&app, &engine);
        let callback_app = app.clone();
        tauri::async_runtime::spawn(async move {
            let current = || {
                let controller = callback_app.state::<Controller>();
                controller.attempt_generation.load(Ordering::Acquire) == generation
                    && controller.account_generation.load(Ordering::Acquire) == account_generation
            };
            let callback = listener.wait(&config, &attempt, current).await;
            if !current() {
                return;
            }
            let work = callback_app.state::<Controller>().auth_changes.clone();
            let result = work
                .run(move || {
                    let controller = callback_app.state::<Controller>();
                    let current = || {
                        controller.attempt_generation.load(Ordering::Acquire) == generation
                            && controller.account_generation.load(Ordering::Acquire)
                                == account_generation
                    };
                    let mut engine = controller
                        .engine
                        .lock()
                        .map_err(|_| "Cloud is unavailable.")?;
                    if !current() {
                        return Ok(());
                    }
                    let replaced = if let Some(callback) = callback {
                        complete_browser_return(
                            &mut engine,
                            &attempt,
                            callback,
                            now(),
                            current,
                            |engine| {
                                publish(&callback_app, engine);
                            },
                        )
                    } else {
                        if let Err(error) = engine.cancel(generation) {
                            engine.status = error.into();
                        } else if attempt.upgrade.is_some() {
                            engine.access_update = Some(AccessUpdateStatus::Failed);
                        } else {
                            engine.status = AuthStatus::Expired;
                        }
                        false
                    };
                    let _ = controller.sign_in_generation.compare_exchange(
                        generation,
                        0,
                        Ordering::AcqRel,
                        Ordering::Acquire,
                    );
                    if (replaced
                        && advance_account_generation(&controller, &mut engine, account_generation))
                        || (!replaced && current())
                    {
                        publish(&callback_app, &engine);
                    }
                    Ok(())
                })
                .await;
            if result.is_err() {
                tracing::warn!(event = "cloud_callback_worker_unavailable");
            }
        });
        Ok(result)
    })
    .await
}

/// Reject live overlaps before making a listener stale. Retire an expired
/// attempt through normal cancellation.
/// The caller holds the engine lock across the generation claim and attempt start.
fn claim_browser_attempt(
    engine: &mut Engine,
    attempt_generation: &AtomicU64,
    expected: u64,
    started_at: i64,
    access_update: bool,
) -> Result<u64, String> {
    let expired = match &engine.attempt {
        Some(attempt) if attempt.expires_at <= started_at => Some(attempt.generation),
        Some(attempt) if access_update || attempt.upgrade.is_some() => {
            return Err("Cloud browser approval is already in progress.".into());
        }
        _ => None,
    };
    let generation = expected + 1;
    attempt_generation
        .compare_exchange(expected, generation, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| "Cloud sign-in was cancelled.".to_owned())?;
    if let Some(expired) = expired {
        engine
            .cancel(expired)
            .map_err(|_| "Could not cancel Cloud sign-in.".to_owned())?;
    }
    Ok(generation)
}

fn advance_account_generation(controller: &Controller, engine: &mut Engine, current: u64) -> bool {
    let _admission = controller.account_admission.blocking_lock();
    if controller
        .account_generation
        .compare_exchange(current, current + 1, Ordering::AcqRel, Ordering::Acquire)
        .is_err()
    {
        return false;
    }
    engine.generation = current + 1;
    true
}

/// Report a validated browser return before the token exchange can block.
fn complete_browser_return(
    engine: &mut Engine,
    attempt: &auth::Attempt,
    callback: auth::Callback,
    returned_at: i64,
    current: impl Fn() -> bool,
    notify_returned: impl FnOnce(&Engine),
) -> bool {
    if !current() {
        return false;
    }
    if attempt.upgrade.is_none() && matches!(callback, auth::Callback::Code(_)) {
        engine.status = AuthStatus::Returned;
        notify_returned(engine);
    }
    match engine.callback(attempt, callback, returned_at, &current) {
        Ok(()) => {
            let traits = engine.pending_traits.take();
            let upgraded = attempt.upgrade.is_some() && engine.access_update.is_none();
            if (attempt.upgrade.is_none() || upgraded)
                && current()
                && engine.status == AuthStatus::SignedIn
                && let Some(session) = engine.session()
            {
                engine.observe_identity(engine::IdentityChange::Resolved(
                    Some(&session.user.id),
                    !upgraded,
                    traits,
                ));
            }
            upgraded
        }
        Err(_) if attempt.upgrade.is_some() => {
            engine.access_update = Some(AccessUpdateStatus::Failed);
            false
        }
        Err(error) => {
            engine.status = error.into();
            false
        }
    }
}

/// A capability probe can finish after cancel or sign-out starts. If the
/// opener has not run, close this pending attempt without a revocation warning.
fn launch_account_browser(
    engine: &mut Engine,
    attempt: &auth::Attempt,
    current: impl FnOnce() -> bool,
    open: impl FnOnce() -> Result<(), tauri_plugin_opener::Error>,
) -> Result<bool, Failure> {
    if !current() {
        engine.abort_browser_launch(attempt)?;
        if attempt.upgrade.is_none() {
            engine.status = AuthStatus::Cancelled;
        }
        return Ok(false);
    }
    if let Err(error) = open() {
        if browser_launch_did_not_start(&error) {
            engine.abort_browser_launch(attempt)?;
        } else {
            engine.cancel(attempt.generation)?;
        }
        if attempt.upgrade.is_some() {
            engine.access_update = Some(AccessUpdateStatus::Failed);
        } else {
            engine.status = AuthStatus::BrowserFailed;
        }
        return Ok(false);
    }
    Ok(true)
}

/// A native missing-launcher error proves no handoff. Launcher exit failures and
/// other errors can follow browser launch.
fn browser_launch_did_not_start(error: &tauri_plugin_opener::Error) -> bool {
    matches!(
        error,
        tauri_plugin_opener::Error::Io(error)
            if error.kind() == std::io::ErrorKind::NotFound && error.raw_os_error().is_some()
    )
}

/// Invalidate only browser work immediately, before any cleanup admission wait.
/// This memory-only operation does not revoke established auth or remove requests.
pub fn invalidate_pending(app: &tauri::AppHandle) {
    if let Some(controller) = app.try_state::<Controller>() {
        controller.attempt_generation.fetch_add(1, Ordering::AcqRel);
    }
}

/// Cancel browser approval without changing established access or saved uploads.
#[tauri::command]
pub async fn cloud_cancel(app: tauri::AppHandle) -> Result<Snapshot, String> {
    let generation = app
        .state::<Controller>()
        .attempt_generation
        .fetch_add(1, Ordering::AcqRel)
        + 1;
    cancel_browser_attempt(app, generation).await
}

async fn cancel_browser_attempt(
    app: tauri::AppHandle,
    generation: u64,
) -> Result<Snapshot, String> {
    let work = app.state::<Controller>().auth_changes.clone();
    work.run(move || {
        let controller = app.state::<Controller>();
        let mut engine = controller
            .engine
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        if controller.attempt_generation.load(Ordering::Acquire) != generation {
            return Ok(snapshot(&app, &engine));
        }
        if let Err(error) = engine.cancel(generation) {
            engine.status = error.into();
        }
        Ok(publish(&app, &engine))
    })
    .await
}

/// Fence account/browser work before waiting for cleanup admission. Desktop state
/// closes access and removes saved local proof without waiting for Cloud.
/// Source bytes stay intact.
#[tauri::command]
pub async fn cloud_sign_out(app: tauri::AppHandle) -> Result<Snapshot, String> {
    invalidate_pending(&app);
    invalidate_session_assessments(&app);
    let owner = app.clone();
    let controller = owner.state::<Controller>();
    let cleanup = move |generation| {
        let controller = app.state::<Controller>();
        let mut engine = controller
            .engine
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        if !engine.allows_account_cleanup(
            generation,
            controller.account_generation.load(Ordering::Acquire),
        ) {
            return Ok(snapshot(&app, &engine));
        }
        match engine.sign_out() {
            Ok(Some(proof)) => {
                engine.revoke_in_background(proof);
            }
            Ok(None) => {}
            Err(error) => engine.status = error.into(),
        }
        engine.generation = generation;
        Ok(publish(&app, &engine))
    };
    run_sign_out(
        controller.account_admission.clone(),
        &controller.account_generation,
        controller.auth_changes.clone(),
        cleanup,
    )
    .await
}

/// Once sign-out advances the generation, the task owns both fences and cleanup
/// even if the caller stops waiting. Keep admission until identify delivery
/// releases its first-poll lock, but never wait for the auth lane under it.
async fn run_sign_out<T: Send + 'static>(
    admission: Arc<tokio::sync::Mutex<()>>,
    account_generation: &AtomicU64,
    work: BlockingWork,
    cleanup: impl FnOnce(u64) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let admission = admission.lock_owned().await;
    let generation = account_generation.fetch_add(1, Ordering::AcqRel) + 1;
    #[cfg(feature = "analytics")]
    let fence = tokio::task::spawn_blocking(move || {
        let _admission = admission;
        crate::analytics::identify::end_session();
    });
    #[cfg(not(feature = "analytics"))]
    drop(admission);
    tokio::spawn(async move {
        #[cfg(feature = "analytics")]
        fence
            .await
            .map_err(|_| "Cloud is unavailable.".to_owned())?;
        work.run(move || cleanup(generation)).await
    })
    .await
    .map_err(|_| "Cloud is unavailable.".to_owned())?
}

/// Save the onboarding screen. This never changes a folder choice or grants
/// permission to upload. Entering the editor requires the reviewed device grant.
#[tauri::command]
pub async fn cloud_save_draft(
    app: tauri::AppHandle,
    value: Draft,
    binding: DestinationBinding,
    expected_grant: Option<DraftGrantBinding>,
) -> Result<Snapshot, String> {
    if value.screen == Screen::Complete {
        return Err("Start syncing to complete Cloud setup.".into());
    }
    let folder_step = expected_grant.is_some() && value.screen == Screen::Folders;
    let started = std::time::Instant::now();
    let controller = app.state::<Controller>();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let work = controller.sync_work.clone();
    let save = work.run(move || {
        let controller = app.state::<Controller>();
        let engine = controller
            .engine
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        let session = engine
            .session()
            .ok_or("Connect to Cloud before choosing folders.")?;
        if engine.generation != generation
            || generation != controller.account_generation.load(Ordering::Acquire)
            || !binding.matches(session)
        {
            return Err("Cloud account changed. Choose folders again.".to_owned());
        }
        let store = app.state::<crate::store::Store>();
        ensure_cloud_setup(&controller.setup_ready, &store)?;
        let session = session.clone();
        let grant = DraftGrantBinding::for_session(&session);
        // The writer may be busy. Let sign-out proceed while we wait, then
        // fence the draft against the account and grant inside the transaction.
        drop(engine);
        let mut admission = None;
        store
            .update_cloud_draft(&binding.account_id, &binding.destination_id, |stored| {
                admission = Some(controller.account_admission.try_lock()?);
                anyhow::ensure!(
                    generation == controller.account_generation.load(Ordering::Acquire)
                        && grant.grant_expires_at > now(),
                    "Device access changed"
                );
                let previous = SavedDraft::decode(stored)?.screen_for(&grant);
                if previous == Screen::Complete {
                    return Ok(None);
                }
                validate_draft_grant(
                    &session,
                    expected_grant.as_ref(),
                    value.screen == Screen::Folders && previous != Screen::Folders,
                )
                .map_err(anyhow::Error::msg)?;
                Ok(Some(serde_json::to_string(&SavedDraft {
                    screen: value.screen,
                    grant: Some(grant),
                })?))
            })
            .map_err(|error| {
                tracing::warn!(
                    event = "cloud_setup_save_failed",
                    folder_step,
                    sqlite_code = crate::storage_health::sqlite_contention(&error),
                );
                "Could not save workspace setup."
            })?;
        drop(admission);
        let engine = controller
            .engine
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        if generation != controller.account_generation.load(Ordering::Acquire) {
            return Err("Cloud account changed. Choose folders again.".into());
        }
        Ok(publish(&app, &engine))
    });
    let result = save.await;
    if folder_step {
        tracing::info!(
            event = "cloud_folder_step_saved",
            elapsed_ms = started.elapsed().as_millis() as u64,
            outcome = if result.is_ok() { "ok" } else { "failed" }
        );
    }
    result
}

/// Read the exact pending sign-in generation while leaving Cloud onboarding.
/// The token exchange can hold the engine lock, so this read uses the generation
/// that native sign-in published when it opened the browser.
pub(crate) async fn onboarding_requires_cancel(
    app: tauri::AppHandle,
    requested: crate::store::OnboardingState,
) -> Result<Option<u64>, String> {
    if requested == crate::store::OnboardingState::CloudUnavailable {
        return Ok(None);
    }
    let work = app.state::<Controller>().reads.clone();
    work.run(move || {
        let controller = app.state::<Controller>();
        let generation = controller.sign_in_generation.load(Ordering::Acquire);
        if generation == 0 || generation != controller.attempt_generation.load(Ordering::Acquire) {
            return Ok(None);
        }
        app.state::<crate::store::Store>()
            .onboarding_state()
            .map(|state| {
                (state == crate::store::OnboardingState::CloudUnavailable).then_some(generation)
            })
            .map_err(|_| "Could not read onboarding progress.".to_owned())
    })
    .await
}

/// Invalidate this handoff before local completion. Browser cleanup can wait
/// for the token exchange without holding up the Sessions window.
pub(crate) fn cancel_onboarding_browser(app: tauri::AppHandle, generation: u64) {
    let controller = app.state::<Controller>();
    if controller
        .attempt_generation
        .compare_exchange(
            generation,
            generation + 1,
            Ordering::AcqRel,
            Ordering::Acquire,
        )
        .is_ok()
    {
        tauri::async_runtime::spawn(cancel_browser_attempt(app, generation + 1));
    }
}
