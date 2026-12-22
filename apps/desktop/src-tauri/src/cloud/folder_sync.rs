//! Native host for the onboarding and Settings folder editor.

mod authority;
mod catalog;
mod observe;
mod opencode_inventory;
mod reconcile;
mod selection;
mod source_scan;
mod sources;
pub(crate) mod status;
mod store_identity;
mod store_migration;
mod worker;

pub(super) use worker::start;

use super::{
    AuthStatus, Controller, DestinationBinding, DraftGrantBinding, SavedDraft, Screen,
    auth::{DeviceAction, EligibleWorkspace, Failure, Session, WorkspaceKind},
    engine::{Engine, RequestAuthority, SharedEngine},
    folder_catalog::{
        CatalogStatus, FolderCatalog, FolderPage, FolderRoots, inspect_folder_pick,
        inspect_saved_folder,
    },
    upload,
};
use antiburn_cloud_sync::{
    policy::{
        FolderChoice, FolderDecision, PolicyOwner, PolicySnapshot, PolicyStore, RepositoryId,
        SaveAuthority, Workspace,
    },
    queue::Queue,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use catalog::{Catalog, FolderRow, SavedFolder, Suggestions};
use selection::Selection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Listener, Manager};
use tauri_plugin_dialog::{DialogExt, FilePath};
use tokio::sync::{Mutex, Notify, OnceCell};
use tokio::time::Instant;

// Desktop capture needs source discovery and folder identity checks that the
// headless worker does not provide.
pub(super) const CAPTURE_SUPPORTED: bool = cfg!(any(unix, windows));
const EVENT_CHANGED: &str = "cloud:folder-sync-changed";
const INITIAL_EDITOR_RETRY_DELAY: Duration = Duration::from_secs(5);
const MAX_EDITOR_RETRY_DELAY: Duration = Duration::from_secs(30);

// One desktop process owns one profile. Preserve the legacy source key across
// remounts without using a saved device number for live file checks.
#[cfg(target_os = "macos")]
static SPOOL_DEVICES: std::sync::OnceLock<(u64, u64)> = std::sync::OnceLock::new();

#[cfg(target_os = "macos")]
pub(super) fn legacy_spool_device() -> Option<(u64, u64)> {
    SPOOL_DEVICES.get().copied()
}

/// Refresh open folder views and upload status after Cloud access changes.
pub(super) fn notify_access_changed(app: &AppHandle) {
    app.state::<Controller>()
        .folder_sync
        .access_changed
        .notify_one();
    let _ = app.emit(EVENT_CHANGED, ());
    status::notify(app);
}

/// Hold one account-bound editor catalog and one connection to the shared
/// queue. The durable approval revision belongs to SQLite.
pub(super) struct Host {
    directory: PathBuf,
    queue: OnceCell<Queue>,
    ready: AtomicBool,
    catalog: Mutex<CatalogState>,
    roots: OnceCell<FolderRoots>,
    suggestions: Mutex<Suggestions>,
    catalog_started: AtomicBool,
    local_scan_changed: Notify,
    sources_changed: Notify,
    access_changed: Notify,
    editor_access: std::sync::Mutex<EditorAccess>,
    editor_check_done: Notify,
    sequence: AtomicU64,
    status_sequence: AtomicU64,
    checks: std::sync::Mutex<status::Checks>,
    status_wake: tokio::sync::Notify,
    uploads: std::sync::Mutex<BTreeMap<u64, status::ActiveUpload>>,
    lookup_delays: reconcile::Delays,
    wake: Notify,
}

#[derive(Default)]
struct CatalogState {
    owner: Option<PolicyOwner>,
    account_generation: Option<u64>,
    grant: Option<(String, i64)>,
    saved_revision: Option<i64>,
    access_requests: BTreeMap<String, u64>,
    counts_sequence: u64,
    catalog: Catalog,
}

impl CatalogState {
    fn matches(&self, account: &Access) -> bool {
        self.owner.as_ref() == Some(&account.owner)
            && self.account_generation == Some(account.generation)
            && self.grant.as_ref().is_some_and(|(id, expires)| {
                id == &account.grant.grant_id && *expires == account.grant.grant_expires_at
            })
    }

    fn bind_account(&mut self, account: &Access) {
        if !self.matches(account) {
            *self = Self {
                owner: Some(account.owner.clone()),
                account_generation: Some(account.generation),
                grant: Some((
                    account.grant.grant_id.clone(),
                    account.grant.grant_expires_at,
                )),
                ..Self::default()
            };
        }
    }
}

impl Host {
    pub(super) fn new(directory: &Path) -> Self {
        Self {
            directory: directory.into(),
            queue: OnceCell::new(),
            ready: AtomicBool::new(false),
            catalog: Mutex::default(),
            roots: OnceCell::new(),
            suggestions: Mutex::default(),
            catalog_started: AtomicBool::new(false),
            local_scan_changed: Notify::new(),
            sources_changed: Notify::new(),
            access_changed: Notify::new(),
            editor_access: std::sync::Mutex::default(),
            editor_check_done: Notify::new(),
            sequence: AtomicU64::new(0),
            status_sequence: AtomicU64::new(0),
            checks: std::sync::Mutex::default(),
            status_wake: tokio::sync::Notify::new(),
            uploads: std::sync::Mutex::default(),
            lookup_delays: reconcile::Delays::default(),
            wake: Notify::new(),
        }
    }

    pub(super) async fn queue(&self) -> Result<&Queue, String> {
        self.queue
            .get_or_try_init(|| async {
                open_queue(crate::store::database_path(&self.directory))
                    .await
                    .map_err(|_| "Could not open folder sync storage.".to_owned())
            })
            .await
    }

    fn changed(&self, app: &AppHandle) {
        self.wake.notify_one();
        let _ = app.emit(EVENT_CHANGED, ());
        status::notify(app);
        super::session_sync::notify(app);
    }

    async fn roots(&self, app: &AppHandle) -> &FolderRoots {
        self.roots
            .get_or_init(|| FolderRoots::from_desktop(app))
            .await
    }
}

/// Snapshot worker activity for the exact account and service under review.
pub(super) fn session_transfers(
    host: &Host,
    generation: u64,
    owner: &PolicyOwner,
) -> BTreeSet<String> {
    host.uploads
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .values()
        .filter(|upload| {
            upload.generation == generation
                && upload.service.issuer == owner.issuer
                && upload.service.resource == owner.resource
                && upload.account_id == owner.account_id
        })
        .map(|upload| upload.capture_id.clone())
        .collect()
}

/// A scan can change the hint order even if it only updates existing rows.
fn scan_affects_hints(payload: &str) -> bool {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Changes {
        list_changed: bool,
        re_described: usize,
    }
    match serde_json::from_str::<Changes>(payload) {
        Ok(changes) => changes.list_changed || changes.re_described > 0,
        Err(_) => true,
    }
}

/// Start the one device-local suggestion task after Desktop registers the
/// local scanner. This path never opens the Cloud queue or checks an account.
pub(crate) fn preload(app: &AppHandle) {
    let controller = app.state::<Controller>();
    if controller
        .folder_sync
        .catalog_started
        .swap(true, Ordering::AcqRel)
    {
        return;
    }
    let handle = app.clone();
    app.listen(crate::scan::EVENT_FINISHED, move |event| {
        if !scan_affects_hints(event.payload()) {
            return;
        }
        let controller = handle.state::<Controller>();
        let host = &controller.folder_sync;
        host.local_scan_changed.notify_one();
        host.sources_changed.notify_one();
    });
    tauri::async_runtime::spawn(crawl_folders(app.clone()));
}

/// Coalesce productive scans without moving the deadline for new folders
/// that have no indexed sessions.
async fn wait_for_hints(changed: &Notify, recheck: Instant) -> bool {
    let earliest = Instant::now() + Duration::from_secs(5);
    tokio::time::sleep_until(earliest.min(recheck)).await;
    Instant::now() >= recheck
        || tokio::time::timeout_at(recheck, changed.notified())
            .await
            .is_err()
}

async fn crawl_folders(app: AppHandle) {
    let controller = app.state::<Controller>();
    let host = &controller.folder_sync;
    let mut roots = host.roots(&app).await.clone();
    let mut previous = None;
    let mut recheck = Instant::now();
    loop {
        let store = app.state::<crate::store::Store>().inner().clone();
        let hints = tokio::task::spawn_blocking(move || store.cloud_recent_worktree_cwds())
            .await
            .ok()
            .and_then(Result::ok);
        if previous.is_none()
            || hints
                .as_ref()
                .is_some_and(|hints| previous.as_ref() != Some(hints))
        {
            let mut walk =
                FolderCatalog::new(roots.clone(), hints.iter().flatten().map(PathBuf::from));
            walk.recheck_parents(host.suggestions.lock().await.parent_paths());
            if hints.is_some() {
                previous = hints;
            }
            loop {
                let mut page = walk.next_page().await.unwrap_or_else(|_| FolderPage {
                    folders: Vec::new(),
                    suggestion_ids: Vec::new(),
                    checked_parents: Vec::new(),
                    status: CatalogStatus::Incomplete,
                });
                if previous.is_none() && page.status == CatalogStatus::Complete {
                    page.status = CatalogStatus::Incomplete;
                }
                let done = page.status != CatalogStatus::More;
                if done {
                    let delay = if page.status == CatalogStatus::Incomplete || roots.retry_config {
                        Duration::from_secs(120)
                    } else {
                        Duration::from_secs(600)
                    };
                    recheck = Instant::now() + delay;
                }
                if host.suggestions.lock().await.merge(page) {
                    let _ = app.emit(EVENT_CHANGED, ());
                }
                if done {
                    break;
                }
            }
        }
        if wait_for_hints(&host.local_scan_changed, recheck).await {
            previous = None;
        }
        if roots.retry_config {
            let retry = FolderRoots::from_desktop(&app).await;
            if !retry.retry_config {
                roots = retry;
                previous = None;
            }
        }
    }
}

/// Set up only the new editor and source tables beside the standalone queue.
async fn open_queue(path: PathBuf) -> anyhow::Result<Queue> {
    use anyhow::Context;
    let queue = Queue::open_desktop(path)
        .await
        .context("Open the Desktop sync queue")?;
    queue
        .write(|transaction| {
            transaction.execute_batch(
                "CREATE TABLE IF NOT EXISTS cloud_store_alias (
                    stable TEXT PRIMARY KEY NOT NULL,
                    original TEXT UNIQUE NOT NULL
                ) STRICT;
                CREATE TABLE IF NOT EXISTS cloud_folder_editor (
                    owner TEXT PRIMARY KEY NOT NULL,
                    json TEXT NOT NULL
                ) STRICT;
                CREATE TABLE IF NOT EXISTS cloud_project_store (
                    location TEXT PRIMARY KEY NOT NULL,
                    scope TEXT NOT NULL
                ) STRICT;
                CREATE TABLE IF NOT EXISTS cloud_project_home (
                    scope TEXT PRIMARY KEY NOT NULL,
                    home TEXT NOT NULL
                ) STRICT;
                CREATE TABLE IF NOT EXISTS cloud_codex_state_seen (
                    scope TEXT PRIMARY KEY NOT NULL
                ) STRICT;
                CREATE TABLE IF NOT EXISTS cloud_opencode_inventory (
                    scope TEXT NOT NULL,
                    revision INTEGER NOT NULL,
                    sweep INTEGER NOT NULL,
                    page INTEGER NOT NULL,
                    total INTEGER NOT NULL,
                    ids TEXT NOT NULL,
                    PRIMARY KEY(scope, page)
                ) STRICT;
                CREATE INDEX IF NOT EXISTS cloud_opencode_checkpoint
                  ON cloud_opencode_inventory(scope, sweep + page);
                CREATE INDEX IF NOT EXISTS cloud_session_receipt_locator
                  ON sync_deliveries (
                    issuer, resource, account_id,
                    json_extract(CAST(selection AS TEXT), '$.locator.format'),
                    COALESCE('agent-' || json_extract(CAST(selection AS TEXT), '$.locator.native_agent_id'),
                             json_extract(CAST(selection AS TEXT), '$.locator.native_session_id'))
                  ) WHERE state = 'accepted' AND receipt IS NOT NULL;",
            )?;
            store_migration::restore(transaction)?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .context("Initialize the folder editor tables")?;
    Ok(queue)
}

/// Verify the Personal anchor and the exact grant from the account snapshot.
#[derive(Clone, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Binding {
    account_id: String,
    destination_id: String,
    grant_id: String,
    grant_expires_at: i64,
}

impl Binding {
    fn matches(&self, session: &Session) -> bool {
        self.account_id == session.user.id
            && self.destination_id == session.workspace.id
            && session.workspace.kind == WorkspaceKind::Personal
            && session.matches_grant_identity(&self.grant_id, self.grant_expires_at)
    }

    fn draft_grant(&self) -> DraftGrantBinding {
        DraftGrantBinding {
            grant_id: self.grant_id.clone(),
            grant_expires_at: self.grant_expires_at,
        }
    }

    fn draft_screen(&self, transaction: &rusqlite::Transaction<'_>) -> anyhow::Result<Screen> {
        let saved = crate::store::Store::cloud_draft_in(
            transaction,
            &self.account_id,
            &self.destination_id,
        )?;
        Ok(SavedDraft::decode(saved)?.screen_for(&self.draft_grant()))
    }
}

#[derive(Clone)]
struct Access {
    owner: PolicyOwner,
    generation: u64,
    access_revision: u64,
    grant: Binding,
    availability: Availability,
    workspaces: Vec<EligibleWorkspace>,
}

impl Access {
    fn from_session(engine: &Engine, session: &Session, grant: Binding) -> Self {
        Self {
            owner: PolicyOwner {
                resource: session.resource.clone(),
                issuer: session.iss.clone(),
                account_id: session.user.id.clone(),
            },
            generation: engine.generation,
            access_revision: engine.access_revision(),
            grant,
            availability: if session.allows(DeviceAction::CaptureWrite) {
                Availability::Ready
            } else {
                Availability::DeviceAccess
            },
            workspaces: Vec::new(),
        }
    }

    fn same_grant(&self, other: &Self) -> bool {
        self.generation == other.generation && self.grant == other.grant
    }

    fn same_editor_access(&self, other: &Self) -> bool {
        self.same_grant(other) && self.access_revision == other.access_revision
    }

    /// Notify the account view if the session is lost, even if a newer editor
    /// check has started. Require live access to use this workspace result.
    fn verify_check(
        &self,
        engine: &Engine,
        notify_account: impl FnOnce(),
    ) -> Result<(), &'static str> {
        let session = engine.session();
        if engine.status == AuthStatus::ReauthRequired || session.is_none() {
            notify_account();
            return Err(if engine.status == AuthStatus::ReauthRequired {
                "Cloud workspace sign-in required."
            } else if engine.reconnecting() {
                "Cloud is reconnecting."
            } else {
                "Cloud access changed."
            });
        }
        if engine.access_revision() != self.access_revision
            || !session.is_some_and(|session| self.grant.matches(session))
        {
            return Err("Cloud access changed.");
        }
        Ok(())
    }

    /// A checked list can rule out an approval. An unknown list cannot.
    fn has_destination_gap<'a>(&self, approved: impl IntoIterator<Item = &'a Workspace>) -> bool {
        !self.workspaces.is_empty()
            && approved.into_iter().any(|destination| {
                !self.workspaces.iter().any(|entry| {
                    entry.workspace.id == destination.id
                        && entry.membership_generation == destination.membership_generation
                })
            })
    }

    /// Pin the grant and exact eligible membership list to the editor revision.
    /// A count or status refresh alone does not change this value.
    fn review_revision(&self, saved_revision: i64) -> Result<String, String> {
        let memberships: BTreeMap<_, _> = self
            .workspaces
            .iter()
            .map(|entry| (&entry.workspace.id, &entry.membership_generation))
            .collect();
        let json = serde_json::to_vec(&(
            &self.owner,
            &self.grant.grant_id,
            self.grant.grant_expires_at,
            memberships,
        ))
        .map_err(|_| "Could not verify the Cloud workspace list.")?;
        Ok(format!(
            "{saved_revision}:{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(json))
        ))
    }
}

/// Keep the last checked workspaces and reject replies after a newer check starts.
#[derive(Default)]
struct EditorAccess {
    latest_check: u64,
    checking: bool,
    saved: Option<Access>,
    retry: Option<EditorRetry>,
}

#[derive(Clone, Copy)]
struct EditorRetry {
    at: Instant,
    delay: Duration,
}

impl EditorAccess {
    fn start(&mut self) -> u64 {
        self.latest_check += 1;
        self.checking = true;
        self.latest_check
    }

    fn end(&mut self, check: u64) -> bool {
        if check != self.latest_check {
            return false;
        }
        self.checking = false;
        true
    }

    fn cached(&self, account: &Access) -> Option<Access> {
        self.saved
            .as_ref()
            .filter(|saved| saved.same_editor_access(account))
            .cloned()
    }

    /// Let a read retry an expired failure only if no check is already running.
    fn cached_for_read(&self, account: &Access, now: Instant) -> Option<Access> {
        self.cached(account)
            .filter(|_| self.checking || self.retry.is_none_or(|retry| now < retry.at))
    }

    /// Increase the delay after each transient failure for the same grant.
    fn finish(&mut self, check: u64, access: &Access, retry: bool, now: Instant) -> bool {
        if check != self.latest_check {
            return false;
        }
        self.retry = retry.then(|| {
            let delay = self
                .retry
                .filter(|_| {
                    self.saved
                        .as_ref()
                        .is_some_and(|saved| saved.same_grant(access))
                })
                .map_or(INITIAL_EDITOR_RETRY_DELAY, |previous| {
                    (previous.delay * 2).min(MAX_EDITOR_RETRY_DELAY)
                });
            EditorRetry {
                at: now + delay,
                delay,
            }
        });
        if access.availability == Availability::WorkspaceAccess
            && self
                .saved
                .as_ref()
                .is_some_and(|saved| saved.same_editor_access(access))
        {
            return false;
        }
        self.saved = Some(access.clone());
        true
    }
}

/// Clear the active check and wake waiting reads even if the check fails.
struct EditorCheck<'a> {
    host: &'a Host,
    id: u64,
}

impl Drop for EditorCheck<'_> {
    fn drop(&mut self) {
        let ended = self.host.editor_access().end(self.id);
        if ended {
            self.host.editor_check_done.notify_waiters();
        }
    }
}

impl Host {
    fn editor_access(&self) -> std::sync::MutexGuard<'_, EditorAccess> {
        self.editor_access
            .lock()
            .unwrap_or_else(|error| error.into_inner())
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Availability {
    Ready,
    DeviceAccess,
    WorkspaceAccess,
    CaptureUnavailable,
}

impl Availability {
    fn with_capture_worker(self, worker_ready: bool) -> Self {
        match self {
            Self::Ready if !CAPTURE_SUPPORTED || !worker_ready => Self::CaptureUnavailable,
            _ => self,
        }
    }

    fn blocked_reason(self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::DeviceAccess => Some("device-access"),
            Self::WorkspaceAccess => Some("workspace-access"),
            Self::CaptureUnavailable => Some("capture-unavailable"),
        }
    }
}

/// Verify the signed-in grant for a status read without contacting Cloud.
async fn account_access(app: &AppHandle, binding: Binding) -> Result<Access, String> {
    let app = app.clone();
    let reads = app.state::<Controller>().reads.clone();
    reads
        .run(move || {
            let controller = app.state::<Controller>();
            let generation = controller.account_generation.load(Ordering::Acquire);
            let engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            let session = engine
                .session()
                .filter(|session| engine.generation == generation && binding.matches(session))
                .ok_or("Sign in to Cloud again.")?;
            Ok(Access::from_session(&engine, session, binding))
        })
        .await
}

/// Refresh workspace membership independently of the folder crawl.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_refresh_workspaces(
    app: AppHandle,
    binding: Binding,
) -> Result<(), String> {
    let access = access(&app, binding, AccessCheck::Refresh).await?;
    if access.availability == Availability::WorkspaceAccess {
        return Err("Could not refresh workspaces.".into());
    }
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccessCheck {
    Read,
    Refresh,
    Save,
}

enum EditorCheckStart<'a> {
    Cached(Access),
    Check(Access, EditorCheck<'a>),
    Wait,
}

/// Let a read wait for an active check without holding a blocking slot.
/// Saves always check fresh workspace access.
async fn access(app: &AppHandle, binding: Binding, mode: AccessCheck) -> Result<Access, String> {
    let controller = app.state::<Controller>();
    let generation = controller.account_generation.load(Ordering::Acquire);
    loop {
        // Subscribe before the attempt so completion cannot race the wait.
        let done = controller.folder_sync.editor_check_done.notified();
        if let Some(access) = check_access(app, &binding, mode, generation).await? {
            return Ok(access);
        }
        done.await;
    }
}

/// Return `None` when a read must wait and check the current account again.
async fn check_access(
    app: &AppHandle,
    binding: &Binding,
    mode: AccessCheck,
    generation: u64,
) -> Result<Option<Access>, String> {
    let app = app.clone();
    let binding = binding.clone();
    let reads = app.state::<Controller>().reads.clone();
    reads
        .run(move || {
            let controller = app.state::<Controller>();
            let account_current =
                || controller.account_generation.load(Ordering::Acquire) == generation;
            let host = &controller.folder_sync;
            let mut engine =
                SharedEngine::new(&controller.engine, generation).with_session_sync_app(&app);
            let start = engine
                .with_engine(|engine| -> Result<EditorCheckStart<'_>, &str> {
                    let session = engine
                        .session()
                        .filter(|session| {
                            account_current()
                                && engine.generation == generation
                                && binding.matches(session)
                        })
                        .ok_or("Sign in to Cloud again.")?;
                    let account = Access::from_session(engine, session, binding.clone());
                    let mut editor = host.editor_access();
                    if mode == AccessCheck::Read {
                        if let Some(cached) = editor.cached_for_read(&account, Instant::now()) {
                            return Ok(EditorCheckStart::Cached(cached));
                        }
                        if editor.checking {
                            return Ok(EditorCheckStart::Wait);
                        }
                    }
                    // Start under the same engine lock that applies workspace 401s.
                    let check = EditorCheck {
                        host,
                        id: editor.start(),
                    };
                    Ok(EditorCheckStart::Check(account, check))
                })
                .map_err(|_| "Cloud is unavailable.")??;
            let (mut access, check) = match start {
                EditorCheckStart::Cached(access) => return Ok(Some(access)),
                EditorCheckStart::Check(access, check) => (access, check),
                EditorCheckStart::Wait => return Ok(None),
            };
            let current = || account_current() && host.editor_access().latest_check == check.id;
            let (availability, retry) = if access.availability == Availability::DeviceAccess {
                (Availability::DeviceAccess, false)
            } else {
                let destination = DestinationBinding {
                    account_id: binding.account_id.clone(),
                    destination_id: binding.destination_id.clone(),
                };
                match engine.eligible_workspaces_with_revision(
                    &destination,
                    &account_current,
                    &current,
                ) {
                    Ok((eligible, revision)) => {
                        access.workspaces = eligible;
                        access.access_revision = revision;
                        match upload::capabilities(
                            &mut engine,
                            &binding.account_id,
                            (&binding.destination_id, None),
                            &account_current,
                            &current,
                            Some(revision),
                        ) {
                            Ok(()) => (Availability::Ready, false),
                            Err(error) => (
                                Availability::CaptureUnavailable,
                                matches!(
                                    error,
                                    upload::Failure::Offline | upload::Failure::Backpressure
                                ),
                            ),
                        }
                    }
                    Err(error) => (
                        Availability::WorkspaceAccess,
                        matches!(
                            error,
                            Failure::Offline
                                | Failure::OfflineBeforeSend
                                | Failure::Temporary { .. }
                        ),
                    ),
                }
            };
            access.availability = availability;
            let result = engine
                .with_engine(|engine| {
                    if !account_current() || engine.generation != generation {
                        return Err("Cloud account changed.");
                    }
                    access.verify_check(engine, || {
                        super::emit_snapshot(&app, super::snapshot(&app, engine));
                    })?;
                    let mut editor = host.editor_access();
                    if check.id != editor.latest_check {
                        let cached = (mode != AccessCheck::Save)
                            .then(|| editor.cached(&access))
                            .flatten()
                            .map(|cached| (cached, false, None));
                        if cached.is_none() && mode != AccessCheck::Read {
                            return Err("A newer workspace check is in progress.");
                        }
                        return Ok(cached);
                    }
                    let changed = editor.finish(check.id, &access, retry, Instant::now());
                    Ok(Some((access, changed, editor.retry.map(|retry| retry.at))))
                })
                .map_err(|_| "Cloud is unavailable.")??;
            let Some((access, changed, retry_at)) = result else {
                return Ok(None);
            };
            let check_id = check.id;
            drop(check);
            if let Some(retry_at) = retry_at {
                notify_editor_retry(&app, generation, check_id, retry_at);
            }
            if changed {
                notify_access_changed(&app);
            }
            Ok(Some(access))
        })
        .await
}

/// Wake the open editor through its existing watch. A closed editor does not read.
fn notify_editor_retry(app: &AppHandle, generation: u64, check: u64, retry_at: Instant) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep_until(retry_at).await;
        let controller = app.state::<Controller>();
        let still_due = {
            let editor = controller.folder_sync.editor_access();
            editor.latest_check == check && editor.retry.is_some_and(|retry| retry.at == retry_at)
        };
        if controller.account_generation.load(Ordering::Acquire) == generation && still_due {
            let _ = app.emit(EVENT_CHANGED, ());
        }
    });
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedEditor {
    revision: i64,
    selection: Selection,
    folders: BTreeMap<String, SavedFolder>,
    /// Local companion proofs. An existing source scope keeps the home that
    /// was observed when it first gained title access.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    codex_title_homes: BTreeMap<String, antiburn_cloud_capture::title::CodexTitleHome>,
}

struct FolderReview {
    expected_revision: i64,
    policy_revision: i64,
    selection: Selection,
    folders: BTreeMap<String, SavedFolder>,
    choices: BTreeMap<String, FolderChoice>,
    authority: SaveAuthority,
    codex_title_homes: BTreeMap<String, antiburn_cloud_capture::title::CodexTitleHome>,
    onboarding: Option<Binding>,
}

impl FolderReview {
    /// Commit the editor choices and their dated approvals together. A stale
    /// editor revision never changes policy or creates an upload.
    fn commit(
        self,
        transaction: &rusqlite::Transaction<'_>,
        owner: &PolicyOwner,
        approved_at_ms: i64,
    ) -> anyhow::Result<Option<SavedEditor>> {
        let mut saved = read_saved(transaction, owner)?;
        if saved.revision != self.expected_revision {
            return Ok(None);
        }
        if let Some(binding) = &self.onboarding
            && (binding.grant_expires_at <= approved_at_ms / 1000
                || binding.draft_screen(transaction)? != Screen::Folders)
        {
            return Ok(None);
        }
        let previous = PolicyStore::load(transaction, owner)?;
        let paths = self
            .folders
            .iter()
            .map(|(id, folder)| (id.clone(), folder.path.clone()))
            .collect();
        Queue::set_folder_paths_in(transaction, owner, &paths)?;
        let policy = Queue::save_policy_in(
            transaction,
            owner,
            self.policy_revision,
            self.choices,
            &self.authority,
            approved_at_ms,
        )?;
        let approved_scopes: BTreeSet<_> = policy
            .approvals
            .iter()
            .map(|approval| approval.source_scope.as_str())
            .collect();
        if previous.revision != policy.revision {
            // No inventory from the previous revision can resume, even if
            // the last approval was removed and discovery will not run.
            for approval in &previous.approvals {
                opencode_inventory::retire_in(transaction, &approval.source_scope)?;
            }
        }
        saved
            .codex_title_homes
            .retain(|scope, _| approved_scopes.contains(scope.as_str()));
        // A scope-wide proof must not grant title access to an older approval.
        for (scope, home) in self.codex_title_homes {
            if approved_scopes.contains(scope.as_str())
                && !previous
                    .approvals
                    .iter()
                    .any(|approval| approval.source_scope == scope)
            {
                saved.codex_title_homes.entry(scope).or_insert(home);
            }
        }
        saved.revision = saved
            .revision
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("Folder revision limit reached."))?;
        saved.selection = self.selection;
        saved.folders = self.folders;
        write_saved(transaction, owner, &saved)?;
        if let Some(binding) = self.onboarding {
            crate::store::Store::write_cloud_draft_in(
                transaction,
                &binding.account_id,
                &binding.destination_id,
                &serde_json::to_string(&SavedDraft {
                    screen: Screen::Complete,
                    grant: Some(binding.draft_grant()),
                })?,
            )?;
        }
        Ok(Some(saved))
    }
}

async fn load(queue: &Queue, owner: &PolicyOwner) -> Result<(PolicySnapshot, SavedEditor), String> {
    let owner = owner.clone();
    queue
        .read(move |transaction| {
            let mut policy = PolicyStore::load(transaction, &owner)?;
            let mut saved = read_saved(transaction, &owner)?;
            selection::restore(&mut policy, &mut saved);
            Ok::<_, anyhow::Error>((policy, saved))
        })
        .await
        .map_err(|_| "Could not read folder sync status.".into())
}

fn read_saved(
    transaction: &rusqlite::Transaction<'_>,
    owner: &PolicyOwner,
) -> anyhow::Result<SavedEditor> {
    use rusqlite::OptionalExtension;
    let key = serde_json::to_string(owner)?;
    let json: Option<String> = transaction
        .query_row(
            "SELECT json FROM cloud_folder_editor WHERE owner = ?1",
            [&key],
            |row| row.get(0),
        )
        .optional()?;
    Ok(json
        .map(|json| serde_json::from_str(&json))
        .transpose()?
        .unwrap_or_default())
}

fn write_saved(
    transaction: &rusqlite::Transaction<'_>,
    owner: &PolicyOwner,
    saved: &SavedEditor,
) -> anyhow::Result<()> {
    let json = serde_json::to_string(saved)?;
    anyhow::ensure!(
        json.len() <= 512 * 1024,
        "The folder selection is too large."
    );
    transaction.execute(
        "INSERT INTO cloud_folder_editor (owner, json) VALUES (?1, ?2)
         ON CONFLICT (owner) DO UPDATE SET json = excluded.json",
        rusqlite::params![serde_json::to_string(owner)?, json],
    )?;
    Ok(())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Inputs {
    folders: Vec<FolderRow>,
    suggestion_ids: Vec<String>,
    workspaces: Vec<WorkspaceRow>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct WorkspaceRow {
    id: String,
    kind: WorkspaceKind,
    label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_reason: Option<&'static str>,
}

/// A display snapshot has no upload authority. Only saved policy changes its
/// revision; the sequence orders count and status refreshes.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    sequence: u64,
    revision: String,
    catalog_pending: bool,
    inputs: Inputs,
    saved: Selection,
    needs_approval_ids: Vec<String>,
    availability: Availability,
    workspace_count: Option<usize>,
}

/// Reload the catalog and the saved decision under the same account grant.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_read(
    app: AppHandle,
    binding: Binding,
    refresh: bool,
) -> Result<Snapshot, String> {
    let account = if refresh {
        access(&app, binding, AccessCheck::Refresh).await?
    } else {
        access(&app, binding, AccessCheck::Read).await?
    };
    snapshot(&app, &account, refresh, None).await
}

async fn snapshot(
    app: &AppHandle,
    account: &Access,
    _refresh: bool,
    inspected: Option<&str>,
) -> Result<Snapshot, String> {
    let controller = app.state::<Controller>();
    let host = &controller.folder_sync;
    ensure_current(&controller, account)?;
    // Platforms without a worker can show the catalog without opening the
    // shared queue or creating upload policy.
    let (policy, saved) = if CAPTURE_SUPPORTED {
        load(host.queue().await?, &account.owner).await?
    } else {
        (PolicySnapshot::default(), SavedEditor::default())
    };
    let mut state = host.catalog.lock().await;
    ensure_current(&controller, account)?;
    state.bind_account(account);
    if state
        .saved_revision
        .is_some_and(|revision| revision > saved.revision)
    {
        return Err("The folder list changed.".into());
    }
    state.saved_revision = Some(saved.revision);
    let default_roots = FolderRoots {
        home: antiburn_local::paths::home_dir(),
        ..FolderRoots::default()
    };
    state
        .catalog
        .restore(&saved.folders, host.roots.get().unwrap_or(&default_roots));
    let status = {
        let suggestions = host.suggestions.lock().await;
        state.catalog.merge_suggestions(&suggestions);
        suggestions.status
    };
    let checks = state.catalog.saved_checks();
    if !checks.is_empty() {
        tauri::async_runtime::spawn(check_saved_folders(
            app.clone(),
            account.clone(),
            saved.revision,
            checks,
        ));
    }
    let sequence = host.sequence.fetch_add(1, Ordering::AcqRel) + 1;
    let mut checked = state.catalog.clone();
    let suggestion_ids = checked.suggestion_ids();
    drop(state);
    let (rows, grouping) = checked.rows(app, inspected.is_some()).await;
    {
        let mut state = host.catalog.lock().await;
        if state.matches(account) && state.counts_sequence < sequence {
            state.catalog.copy_display_counts(checked);
            state.counts_sequence = sequence;
        }
    }
    let app = app.clone();
    let account = account.clone();
    let account = controller
        .reads
        .run(move || {
            let controller = app.state::<Controller>();
            let engine = controller
                .engine
                .lock()
                .map_err(|_| "Could not verify Cloud access.")?;
            if controller.account_generation.load(Ordering::Acquire) != account.generation
                || engine.generation != account.generation
                || engine.access_revision() != account.access_revision
                || !engine
                    .session()
                    .is_some_and(|session| account.grant.matches(session))
            {
                return Err("Cloud access changed.".into());
            }
            Ok(controller
                .folder_sync
                .editor_access()
                .cached(&account)
                .unwrap_or(account))
        })
        .await?;
    let workspaces = workspace_rows(&account, &policy);
    let availability = account
        .availability
        .with_capture_worker(host.ready.load(Ordering::Acquire));
    let needs_approval_ids = policy
        .choices
        .values()
        .filter(|choice| match &choice.decision {
            FolderDecision::Blocked { .. } => true,
            FolderDecision::Approved { workspace, .. } => account.workspaces.iter().any(|entry| {
                entry.workspace.id == workspace.id
                    && entry.membership_generation != workspace.membership_generation
            }),
            _ => false,
        })
        .map(|choice| choice.id.clone())
        .collect();
    Ok(Snapshot {
        sequence,
        revision: account.review_revision(saved.revision)?,
        catalog_pending: status == CatalogStatus::More || grouping,
        inputs: Inputs {
            folders: rows,
            suggestion_ids,
            workspaces,
        },
        saved: saved.selection,
        needs_approval_ids,
        availability,
        workspace_count: (!account.workspaces.is_empty()).then_some(account.workspaces.len()),
    })
}

async fn check_saved_folders(
    app: AppHandle,
    account: Access,
    revision: i64,
    checks: Vec<(String, PathBuf)>,
) {
    let controller = app.state::<Controller>();
    let host = &controller.folder_sync;
    let roots = host.roots(&app).await;
    for chunk in checks.chunks(16) {
        let mut changed = false;
        for (id, path) in chunk {
            if ensure_current(&controller, &account).is_err() {
                return;
            }
            let checked = inspect_saved_folder(path, roots).await;
            let mut state = host.catalog.lock().await;
            if !state.matches(&account) || state.saved_revision != Some(revision) {
                return;
            }
            changed |= state.catalog.refresh_saved_access(id, checked);
        }
        if changed {
            let _ = app.emit(EVENT_CHANGED, ());
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PickedFolder {
    folder_id: String,
    snapshot: Snapshot,
}

/// Keep the OS picker result in Rust. A renderer path cannot authorize a read.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_inspect(
    app: AppHandle,
    caller: tauri::WebviewWindow,
    binding: Binding,
) -> Result<Option<PickedFolder>, String> {
    let account = access(&app, binding, AccessCheck::Read).await?;
    let controller = app.state::<Controller>();
    let request = begin_folder_access(&controller, &account, caller.label()).await?;
    let (send, receive) = tokio::sync::oneshot::channel();
    let picker = app.clone();
    let parent = caller.clone();
    app.run_on_main_thread(move || {
        picker
            .dialog()
            .file()
            .set_title("Choose a folder")
            .set_parent(&parent)
            .pick_folder(move |result| {
                let _ = send.send(result);
            });
    })
    .map_err(|_| "Could not open the folder picker.")?;
    let Some(selected) = receive
        .await
        .map_err(|_| "Could not open the folder picker.")?
    else {
        return Ok(None);
    };
    let FilePath::Path(path) = selected else {
        return Err("Choose a local folder.".into());
    };
    let folder = foreground_folder_pick(&app, &caller, &account, request, &path).await?;
    let mut state = controller.folder_sync.catalog.lock().await;
    check_folder_access(&controller, &account, &state, caller.label(), request)?;
    let id = state.catalog.remember_pick(folder)?;
    drop(state);
    let snapshot = snapshot(&app, &account, false, Some(&id)).await?;
    Ok(Some(PickedFolder {
        folder_id: id,
        snapshot,
    }))
}

/// Recheck access for the exact saved or picked row. The caller stays in
/// front while the OS can request permission. This changes no upload choice.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_request_access(
    app: AppHandle,
    caller: tauri::WebviewWindow,
    binding: Binding,
    folder_id: String,
) -> Result<Snapshot, String> {
    let account = access(&app, binding, AccessCheck::Read).await?;
    let controller = app.state::<Controller>();
    let request = begin_folder_access(&controller, &account, caller.label()).await?;
    let path = {
        let state = controller.folder_sync.catalog.lock().await;
        check_folder_access(&controller, &account, &state, caller.label(), request)?;
        state
            .catalog
            .folders()
            .get(&folder_id)
            .ok_or("The folder list changed.")?
            .path
            .clone()
    };
    let checked = foreground_folder_pick(&app, &caller, &account, request, &path).await?;
    {
        let mut state = controller.folder_sync.catalog.lock().await;
        check_folder_access(&controller, &account, &state, caller.label(), request)?;
        state.catalog.recover_pick(&folder_id, checked)?;
    }
    snapshot(&app, &account, false, Some(&folder_id)).await
}

async fn foreground_folder_pick(
    app: &AppHandle,
    caller: &tauri::WebviewWindow,
    account: &Access,
    request: (u64, Option<i64>),
    path: &Path,
) -> Result<super::folder_catalog::FolderPick, String> {
    let controller = app.state::<Controller>();
    let roots = controller.folder_sync.roots(app).await;
    {
        let state = controller.folder_sync.catalog.lock().await;
        check_folder_access(&controller, account, &state, caller.label(), request)?;
    }
    caller
        .set_focus()
        .map_err(|_| "Could not focus the folder editor.")?;
    Ok(inspect_folder_pick(path, roots).await)
}

async fn begin_folder_access(
    controller: &Controller,
    account: &Access,
    window: &str,
) -> Result<(u64, Option<i64>), String> {
    let host = &controller.folder_sync;
    let mut state = host.catalog.lock().await;
    ensure_current(controller, account)?;
    state.bind_account(account);
    let request = host.sequence.fetch_add(1, Ordering::AcqRel);
    state.access_requests.insert(window.to_owned(), request);
    Ok((request, state.saved_revision))
}

fn check_folder_access(
    controller: &Controller,
    account: &Access,
    state: &CatalogState,
    window: &str,
    (request, revision): (u64, Option<i64>),
) -> Result<(), String> {
    ensure_current(controller, account)?;
    if state.access_requests.get(window) != Some(&request) || state.saved_revision != revision {
        return Err("The folder list changed.".into());
    }
    Ok(())
}

#[derive(Serialize)]
#[serde(tag = "outcome", rename_all = "kebab-case")]
pub(crate) enum SaveResult {
    Saved { revision: String, saved: Selection },
    Conflict,
    Blocked { reason: &'static str },
}

/// Save the reviewed choices against the exact account and source inventory.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_save(
    app: AppHandle,
    caller: tauri::WebviewWindow,
    binding: Binding,
    confirmation: selection::Confirmation,
) -> Result<SaveResult, String> {
    if matches!(confirmation.mode, selection::Mode::Onboarding)
        && caller.label() != crate::onboarding_window::LABEL
    {
        return Err("This window cannot finish Cloud setup.".into());
    }
    let account = access(&app, binding, AccessCheck::Save).await?;
    save_confirmed(&app, &caller, &account, confirmation).await
}

async fn save_confirmed(
    app: &AppHandle,
    caller: &tauri::WebviewWindow,
    account: &Access,
    confirmation: selection::Confirmation,
) -> Result<SaveResult, String> {
    use super::repository_checkout::lookup_checkout_origin;

    if !CAPTURE_SUPPORTED {
        return Ok(SaveResult::Blocked {
            reason: "capture-unavailable",
        });
    }

    let (expected, _) = confirmation
        .expected_revision
        .split_once(':')
        .ok_or("The folder list changed.")?;
    let expected = expected
        .parse::<i64>()
        .map_err(|_| "The folder list changed.")?;
    let controller = app.state::<Controller>();
    let host = &controller.folder_sync;
    let queue = host.queue().await?;
    let roots = host.roots(app).await;
    let (policy, saved) = load(queue, &account.owner).await?;
    if saved.revision != expected {
        return Ok(SaveResult::Conflict);
    }
    let catalog = {
        let state = host.catalog.lock().await;
        if !state.matches(account) || state.saved_revision != Some(expected) {
            return Ok(SaveResult::Conflict);
        }
        state.catalog.clone()
    };
    let approve = selection::verify(catalog.folders(), &confirmation)?;
    let replacements = &confirmation.replaced_checkout_approvals;
    if replacements.keys().any(|id| {
        !policy.choices.get(id).is_some_and(|choice| {
            matches!(
                choice.decision,
                FolderDecision::Approved {
                    inherited: true,
                    ..
                }
            )
        })
    }) {
        return Ok(SaveResult::Conflict);
    }
    let onboarding = matches!(confirmation.mode, selection::Mode::Onboarding);
    if !approve.is_empty() && !host.ready.load(Ordering::Acquire) {
        return Ok(SaveResult::Blocked {
            reason: "capture-unavailable",
        });
    }
    if !approve.is_empty()
        && let Some(reason) = account.availability.blocked_reason()
    {
        return Ok(SaveResult::Blocked { reason });
    }
    if !approve.is_empty() && account.review_revision(expected)? != confirmation.expected_revision {
        return Ok(SaveResult::Conflict);
    }
    let (scopes, codex_title_homes) = if approve.is_empty() {
        (BTreeSet::new(), BTreeMap::new())
    } else {
        let inventory = source_scan::inventory(app, account, &controller.sync_work).await?;
        if !inventory.can_save_scopes() {
            return Ok(SaveResult::Blocked {
                reason: "capture-unavailable",
            });
        }
        (
            inventory.roots.into_keys().collect(),
            inventory.codex_title_homes,
        )
    };
    if !approve.is_empty() && scopes.is_empty() {
        return Ok(SaveResult::Blocked {
            reason: "capture-unavailable",
        });
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(12);
    let origins = tokio::time::timeout_at(deadline, async {
        let mut origins = BTreeMap::new();
        for id in approve.iter().chain(replacements.keys()) {
            if !catalog
                .verify_folder(id, roots, caller.is_focused().unwrap_or(false))
                .await
            {
                return None;
            }
            let folder = &catalog.folders()[id];
            if folder.has_git_marker
                && let Some((checkout, Some(origin))) = lookup_checkout_origin(&folder.path)
                    .await
                    .verified_checkout()
                && checkout == folder.path
            {
                if !catalog
                    .verify_folder(id, roots, caller.is_focused().unwrap_or(false))
                    .await
                {
                    return None;
                }
                origins.insert(id.clone(), RepositoryId(origin.as_label().to_owned()));
            }
        }
        Some(origins)
    })
    .await
    .ok()
    .flatten();
    let Some(origins) = origins else {
        return Ok(SaveResult::Blocked {
            reason: "folder-access",
        });
    };
    if !confirmation.replacement_origins_match(&policy, &origins) {
        return Ok(SaveResult::Conflict);
    }
    let workspaces = account
        .workspaces
        .iter()
        .map(|entry| {
            let workspace = Workspace {
                owner: account.owner.clone(),
                id: entry.workspace.id.clone(),
                membership_generation: entry.membership_generation.clone(),
            };
            (workspace.id.clone(), workspace)
        })
        .collect();
    let mut state = host.catalog.lock().await;
    if !state.matches(account)
        || state.saved_revision != Some(expected)
        || selection::verify(state.catalog.folders(), &confirmation)
            .ok()
            .as_ref()
            != Some(&approve)
        || confirmation
            .selection
            .reviewed_ids
            .iter()
            .chain(replacements.keys())
            .any(|id| catalog.saved_folder(id) != state.catalog.saved_folder(id))
    {
        return Ok(SaveResult::Conflict);
    }
    let (choices, authority) = selection::bind(
        &confirmation,
        state.catalog.folders(),
        &policy,
        &approve,
        &workspaces,
        &scopes,
        &origins,
    )?;
    let folders = confirmation
        .selection
        .reviewed_ids
        .iter()
        .map(|id| (id.clone(), state.catalog.saved_folder(id)))
        .collect();
    let review = FolderReview {
        expected_revision: expected,
        policy_revision: policy.revision,
        selection: confirmation.selection,
        folders,
        choices,
        authority,
        codex_title_homes,
        onboarding: onboarding.then(|| account.grant.clone()),
    };
    let Some(saved) = commit_review(app, queue, account, review).await? else {
        return Ok(SaveResult::Conflict);
    };
    state.saved_revision = Some(saved.revision);
    drop(state);
    host.changed(app);
    Ok(SaveResult::Saved {
        revision: account.review_revision(saved.revision)?,
        saved: saved.selection,
    })
}

/// A scan may hold the writer while the user signs out. Check the account
/// after acquiring SQLite and hold admission through commit. If an account
/// read is busy, release SQLite before waiting and retry only unused reviews.
async fn commit_review(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    mut review: FolderReview,
) -> Result<Option<SavedEditor>, String> {
    enum ReviewAttempt {
        Busy(Box<FolderReview>),
        Finished(Option<SavedEditor>, tokio::sync::OwnedMutexGuard<()>),
    }
    let mut delays = [50, 150, 350, 750].into_iter();
    loop {
        let app = app.clone();
        let grant = account.grant.clone();
        let generation = account.generation;
        let owner = account.owner.clone();
        let attempt = queue
            .write(move |transaction| {
                let controller = app.state::<Controller>();
                let Ok(engine) = controller.engine.try_lock() else {
                    return Ok(ReviewAttempt::Busy(Box::new(review)));
                };
                let Ok(admission) = controller.account_admission.clone().try_lock_owned() else {
                    return Ok(ReviewAttempt::Busy(Box::new(review)));
                };
                let approved_at = observe::unix_millis();
                if controller.account_generation.load(Ordering::Acquire) != generation
                    || grant.grant_expires_at <= approved_at / 1000
                    || !engine
                        .session()
                        .is_some_and(|session| grant.matches(session))
                {
                    return Ok(ReviewAttempt::Finished(None, admission));
                }
                drop(engine);
                let saved = review.commit(transaction, &owner, approved_at)?;
                Ok::<_, anyhow::Error>(ReviewAttempt::Finished(saved, admission))
            })
            .await
            .map_err(|_| "Could not save the folder choices.".to_owned())?;
        match attempt {
            ReviewAttempt::Finished(saved, _admission) => return Ok(saved),
            ReviewAttempt::Busy(pending) => review = *pending,
        }
        let delay = delays.next().ok_or("Account busy. Try saving again.")?;
        tokio::time::sleep(Duration::from_millis(delay)).await;
    }
}

/// Keep an unavailable workspace visible while its saved folder choice exists.
fn workspace_rows(account: &Access, policy: &PolicySnapshot) -> Vec<WorkspaceRow> {
    let mut rows = BTreeMap::new();
    for entry in &account.workspaces {
        let workspace = &entry.workspace;
        rows.insert(
            workspace.id.clone(),
            WorkspaceRow {
                id: workspace.id.clone(),
                kind: workspace.kind.clone(),
                label: workspace.name.clone(),
                unavailable_reason: None,
            },
        );
    }
    let known: BTreeSet<_> = policy
        .approvals
        .iter()
        .map(|approval| &approval.workspace)
        .collect();
    for workspace in known {
        rows.entry(workspace.id.clone())
            .or_insert_with(|| unavailable_workspace(workspace));
    }
    rows.into_values().collect()
}

fn unavailable_workspace(workspace: &Workspace) -> WorkspaceRow {
    let personal = workspace.membership_generation.is_none();
    WorkspaceRow {
        id: workspace.id.clone(),
        kind: if personal {
            WorkspaceKind::Personal
        } else {
            WorkspaceKind::Team
        },
        label: if personal {
            "Personal"
        } else {
            "Team workspace"
        }
        .into(),
        unavailable_reason: Some("workspace-access"),
    }
}

fn ensure_current(controller: &Controller, access: &Access) -> Result<(), String> {
    let current = controller.account_generation.load(Ordering::Acquire);
    if current != access.generation
        || !controller
            .engine
            .lock()
            .map_err(|_| "Could not verify the Cloud account.")?
            .session()
            .is_some_and(|session| access.grant.matches(session))
    {
        return Err("Cloud account changed.".into());
    }
    Ok(())
}

/// Hold the reviewed account through the SQLite commit, even if the renderer
/// disconnects during the save. Take the engine lock before the admission lock.
async fn lock_reviewed_account(
    app: &AppHandle,
    access: &Access,
) -> Result<tokio::sync::OwnedMutexGuard<()>, String> {
    let app = app.clone();
    let generation = access.generation;
    let grant = access.grant.clone();
    let reads = app.state::<Controller>().reads.clone();
    reads
        .run(move || {
            let controller = app.state::<Controller>();
            let engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            let admission = controller.account_admission.clone().blocking_lock_owned();
            if controller.account_generation.load(Ordering::Acquire) != generation
                || !engine
                    .session()
                    .is_some_and(|session| grant.matches(session))
            {
                return Err("Cloud account changed.".into());
            }
            Ok(admission)
        })
        .await
}

#[cfg(test)]
#[path = "folder_sync/tests/editor_integration_tests.rs"]
mod tests;

#[cfg(all(test, debug_assertions))]
#[path = "folder_sync/tests/receipt_integration_tests.rs"]
mod receipts;
