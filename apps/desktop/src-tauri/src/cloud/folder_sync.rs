//! Native host for the onboarding and Settings folder editor.

mod authority;
mod catalog;
mod observe;
mod selection;
mod source_scan;
mod sources;
mod worker;

pub(super) use worker::start;

use super::{
    Controller, DestinationBinding,
    auth::{DeviceAction, EligibleWorkspace, Session, WorkspaceKind},
    engine::{RequestAuthority, SharedEngine},
    folder_catalog::{CatalogStatus, FolderAccess, inspect_folder, inspect_selected_folder},
};
use antiburn_cloud_sync::{
    policy::{
        BytesLeft, FolderChoice, FolderDecision, PolicyOwner, PolicySnapshot, PolicyStore,
        RepositoryId, SaveAuthority, SyncProgress, Workspace,
    },
    queue::Queue,
};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use catalog::{Catalog, FolderRow, SavedFolder};
use selection::Selection;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::sync::{Mutex, Notify, OnceCell};

const EVENT_CHANGED: &str = "cloud:folder-sync-changed";

/// Hold one account-bound editor catalog and one connection to the shared
/// queue. The durable approval revision belongs to SQLite.
pub(super) struct Host {
    directory: PathBuf,
    queue: OnceCell<Queue>,
    ready: AtomicBool,
    catalog: Mutex<CatalogState>,
    sequence: AtomicU64,
    wake: Notify,
}

#[derive(Default)]
struct CatalogState {
    owner: Option<PolicyOwner>,
    catalog: Catalog,
}

impl CatalogState {
    fn bind_owner(&mut self, owner: &PolicyOwner) {
        if self.owner.as_ref() != Some(owner) {
            self.owner = Some(owner.clone());
            self.catalog = Catalog::default();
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
            sequence: AtomicU64::new(0),
            wake: Notify::new(),
        }
    }

    async fn queue(&self) -> Result<&Queue, String> {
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
    }
}

/// Set up only the new editor and source tables beside the standalone queue.
async fn open_queue(path: PathBuf) -> anyhow::Result<Queue> {
    let queue = Queue::open(path).await?;
    queue
        .write(|transaction| {
            transaction.execute_batch(
                "CREATE TABLE IF NOT EXISTS cloud_folder_editor (
                    owner TEXT PRIMARY KEY NOT NULL,
                    json TEXT NOT NULL
                ) STRICT;
                CREATE TABLE IF NOT EXISTS cloud_codex_state_seen (
                    scope TEXT PRIMARY KEY NOT NULL
                ) STRICT;",
            )?;
            Ok::<_, anyhow::Error>(())
        })
        .await?;
    Ok(queue)
}

/// Verify the Personal anchor and the exact grant from the account snapshot.
#[derive(Clone, Deserialize)]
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
}

struct Access {
    owner: PolicyOwner,
    generation: u64,
    grant: Binding,
    availability: Availability,
    workspaces: Vec<EligibleWorkspace>,
}

impl Access {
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

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
enum Availability {
    Ready,
    DeviceAccess,
    WorkspaceAccess,
    CaptureUnavailable,
}

impl Availability {
    fn blocked_reason(self) -> Option<&'static str> {
        match self {
            Self::Ready => None,
            Self::DeviceAccess => Some("device-access"),
            Self::WorkspaceAccess => Some("workspace-access"),
            Self::CaptureUnavailable => Some("capture-unavailable"),
        }
    }
}

/// Never use a renderer workspace ID as proof of Team authority.
async fn access(app: &AppHandle, binding: Binding) -> Result<Access, String> {
    let app = app.clone();
    let reads = app.state::<Controller>().reads.clone();
    reads
        .run(move || {
            let controller = app.state::<Controller>();
            let generation = controller.account_generation.load(Ordering::Acquire);
            let current = || controller.account_generation.load(Ordering::Acquire) == generation;
            let mut engine = SharedEngine::new(&controller.engine, generation);
            let session = engine
                .with_engine(|engine| {
                    engine
                        .session()
                        .filter(|session| current() && binding.matches(session))
                        .cloned()
                })
                .ok()
                .flatten()
                .ok_or("Sign in to Cloud again.")?;
            let owner = PolicyOwner {
                resource: session.resource.clone(),
                issuer: session.iss.clone(),
                account_id: session.user.id.clone(),
            };
            let mut workspaces = Vec::new();
            let availability = if !session.allows(DeviceAction::CaptureWrite) {
                Availability::DeviceAccess
            } else if !controller.folder_sync.ready.load(Ordering::Acquire) {
                Availability::CaptureUnavailable
            } else {
                let destination = DestinationBinding {
                    account_id: binding.account_id.clone(),
                    destination_id: binding.destination_id.clone(),
                };
                match engine.eligible_workspaces(&destination, &current) {
                    Ok(eligible) => {
                        workspaces = eligible;
                        if super::upload::capabilities(
                            &mut engine,
                            &binding.account_id,
                            (&binding.destination_id, None),
                            &current,
                            &current,
                        )
                        .is_ok()
                        {
                            Availability::Ready
                        } else {
                            Availability::CaptureUnavailable
                        }
                    }
                    Err(_) => Availability::WorkspaceAccess,
                }
            };
            if !engine
                .with_engine(|engine| {
                    current()
                        && engine
                            .session()
                            .is_some_and(|session| binding.matches(session))
                })
                .unwrap_or_default()
            {
                return Err("Cloud account changed.".into());
            }
            Ok(Access {
                owner,
                generation,
                grant: binding,
                availability,
                workspaces,
            })
        })
        .await
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedEditor {
    revision: i64,
    selection: Selection,
    folders: BTreeMap<String, SavedFolder>,
}

struct FolderReview {
    expected_revision: i64,
    policy_revision: i64,
    selection: Selection,
    folders: BTreeMap<String, SavedFolder>,
    choices: BTreeMap<String, FolderChoice>,
    authority: SaveAuthority,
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
        let paths = self
            .folders
            .iter()
            .map(|(id, folder)| (id.clone(), folder.path.clone()))
            .collect();
        Queue::set_folder_paths_in(transaction, owner, &paths)?;
        Queue::save_policy_in(
            transaction,
            owner,
            self.policy_revision,
            self.choices,
            &self.authority,
            approved_at_ms,
        )?;
        saved.revision = saved
            .revision
            .checked_add(1)
            .ok_or_else(|| anyhow::anyhow!("Folder revision limit reached."))?;
        saved.selection = self.selection;
        saved.folders = self.folders;
        write_saved(transaction, owner, &saved)?;
        Ok(Some(saved))
    }
}

async fn load(
    queue: &Queue,
    owner: &PolicyOwner,
) -> Result<(PolicySnapshot, SavedEditor, SyncProgress, bool), String> {
    let owner = owner.clone();
    queue
        .read(move |transaction| {
            let policy = PolicyStore::load(transaction, &owner)?;
            let saved = read_saved(transaction, &owner)?;
            let progress = Queue::policy_progress_in(transaction, &owner)?;
            let paused = Queue::paused_in(transaction, &owner)?;
            Ok::<_, anyhow::Error>((policy, saved, progress, paused))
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

#[derive(Serialize)]
#[serde(
    tag = "state",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum Status {
    Idle,
    Paused,
    Discovering {
        uploads_left: usize,
    },
    Current {
        sessions_left: usize,
        uploads_left: usize,
        bytes_left: Option<u64>,
    },
    Incomplete {
        reason: &'static str,
    },
}

/// A display snapshot has no upload authority. Only saved policy changes its
/// revision; the sequence orders count and status refreshes.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Snapshot {
    sequence: u64,
    revision: String,
    inputs: Inputs,
    saved: Selection,
    needs_approval_ids: Vec<String>,
    availability: Availability,
    device_upload_enabled: bool,
    has_approvals: bool,
    status: Status,
}

/// Reload the catalog and the saved decision under the same account grant.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_read(
    app: AppHandle,
    binding: Binding,
    refresh: bool,
) -> Result<Snapshot, String> {
    let account = access(&app, binding).await?;
    snapshot(&app, &account, refresh, None).await
}

async fn snapshot(
    app: &AppHandle,
    account: &Access,
    refresh: bool,
    inspected: Option<&str>,
) -> Result<Snapshot, String> {
    let controller = app.state::<Controller>();
    let host = &controller.folder_sync;
    let mut state = host.catalog.lock().await;
    ensure_current(&controller, account)?;
    state.bind_owner(&account.owner);
    let queue = host.queue().await?;
    let (policy, saved, progress, paused) = load(queue, &account.owner).await?;
    state.catalog.restore(&saved.folders);
    let status = state
        .catalog
        .next(
            app,
            saved.folders.values().map(|folder| folder.path.clone()),
            refresh,
        )
        .await?;
    let rows = state.catalog.rows(app, status, inspected).await;
    let workspaces = workspace_rows(account, &policy);
    ensure_current(&controller, account)?;
    if status == CatalogStatus::More {
        let _ = app.emit(EVENT_CHANGED, ());
    }
    let has_approvals = !policy.approvals.is_empty();
    let status = if !has_approvals {
        Status::Idle
    } else if paused {
        Status::Paused
    } else if account.availability != Availability::Ready
        || policy.approvals.iter().any(|approval| {
            !account.workspaces.iter().any(|entry| {
                entry.workspace.id == approval.workspace.id
                    && entry.membership_generation == approval.workspace.membership_generation
            })
        })
    {
        Status::Incomplete {
            reason: "workspace-access",
        }
    } else if !progress.coverage.gaps.is_empty() {
        use antiburn_cloud_sync::policy::CoverageGap;
        let reason = if progress
            .coverage
            .gaps
            .contains(&CoverageGap::WorkspaceAccess)
        {
            "workspace-access"
        } else if progress
            .coverage
            .gaps
            .contains(&CoverageGap::UnknownActivity)
        {
            "activity"
        } else {
            "source"
        };
        Status::Incomplete { reason }
    } else if progress.coverage.is_complete() {
        Status::Current {
            sessions_left: progress.sessions_left,
            uploads_left: progress.uploads_left,
            bytes_left: match progress.bytes_left {
                BytesLeft::Exact(bytes) => Some(bytes),
                _ => None,
            },
        }
    } else {
        // A complete catalog is not proof that the provider stores were checked.
        Status::Discovering {
            uploads_left: progress.uploads_left,
        }
    };
    let suggestion_ids = state.catalog.suggestion_ids();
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
        sequence: host.sequence.fetch_add(1, Ordering::AcqRel) + 1,
        revision: account.review_revision(saved.revision)?,
        inputs: Inputs {
            folders: rows,
            suggestion_ids,
            workspaces,
        },
        saved: saved.selection,
        needs_approval_ids,
        availability: account.availability,
        device_upload_enabled: !paused,
        has_approvals,
        status,
    })
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct PickedFolder {
    folder_id: String,
    snapshot: Snapshot,
}

/// Inspect a picker result without granting Cloud consent.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_inspect(
    app: AppHandle,
    binding: Binding,
    path: PathBuf,
) -> Result<PickedFolder, String> {
    let account = access(&app, binding).await?;
    let grants = folder_grants(&app).await?;
    let folder = inspect_selected_folder(&path, &grants).await;
    if matches!(
        folder.access,
        FolderAccess::Missing | FolderAccess::Unsupported
    ) {
        return Err("Choose an available local folder.".into());
    }
    let controller = app.state::<Controller>();
    let mut state = controller.folder_sync.catalog.lock().await;
    ensure_current(&controller, &account)?;
    state.bind_owner(&account.owner);
    let id = state.catalog.remember_pick(folder)?;
    drop(state);
    let snapshot = snapshot(&app, &account, false, Some(&id)).await?;
    Ok(PickedFolder {
        folder_id: id,
        snapshot,
    })
}

/// Recheck access for the exact catalog row. This operation changes no upload
/// choice. If the OS requires access, use the same prompt as local analysis.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_request_access(
    app: AppHandle,
    caller: tauri::WebviewWindow,
    binding: Binding,
    folder_id: String,
) -> Result<Snapshot, String> {
    let account = access(&app, binding).await?;
    let controller = app.state::<Controller>();
    let path = {
        let state = controller.folder_sync.catalog.lock().await;
        if state.owner.as_ref() != Some(&account.owner) {
            return Err("The folder list changed.".into());
        }
        state
            .catalog
            .folders()
            .get(&folder_id)
            .ok_or("The folder list changed.")?
            .path
            .clone()
    };
    let mut grants = folder_grants(&app).await?;
    if let FolderAccess::RequiresGrant(dir) = inspect_folder(&path, &grants).await.access {
        crate::commands::request_folder_access(app.clone(), caller, dir).await?;
        grants = folder_grants(&app).await?;
    }
    let checked = inspect_selected_folder(&path, &grants).await;
    {
        let mut state = controller.folder_sync.catalog.lock().await;
        ensure_current(&controller, &account)?;
        if state.owner.as_ref() != Some(&account.owner) {
            return Err("The folder list changed.".into());
        }
        state.catalog.recover_access(&folder_id, checked)?;
    }
    snapshot(&app, &account, false, Some(&folder_id)).await
}

async fn folder_grants(app: &AppHandle) -> Result<HashSet<String>, String> {
    let store = app.state::<crate::store::Store>().inner().clone();
    app.state::<Controller>()
        .reads
        .run(move || {
            store
                .granted_dirs()
                .map_err(|_| "Could not read local folder access.".into())
        })
        .await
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
    binding: Binding,
    confirmation: selection::Confirmation,
) -> Result<SaveResult, String> {
    let account = access(&app, binding).await?;
    save_confirmed(&app, &account, confirmation).await
}

async fn save_confirmed(
    app: &AppHandle,
    account: &Access,
    confirmation: selection::Confirmation,
) -> Result<SaveResult, String> {
    use super::repository_checkout::{CheckoutOrigin, lookup_checkout_origin};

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
    let grants = folder_grants(app).await?;
    let mut state = host.catalog.lock().await;
    if state.owner.as_ref() != Some(&account.owner) {
        return Ok(SaveResult::Conflict);
    }
    let (policy, saved, _, _) = load(queue, &account.owner).await?;
    if saved.revision != expected {
        return Ok(SaveResult::Conflict);
    }
    let approve = selection::verify(state.catalog.folders(), &confirmation)?;
    if !approve.is_empty()
        && let Some(reason) = account.availability.blocked_reason()
    {
        return Ok(SaveResult::Blocked { reason });
    }
    if !approve.is_empty() && account.review_revision(expected)? != confirmation.expected_revision {
        return Ok(SaveResult::Conflict);
    }
    let scopes = if approve.is_empty() {
        BTreeSet::new()
    } else {
        source_scan::inventory(app, account, &controller.sync_work)
            .await?
            .roots
            .into_keys()
            .collect()
    };
    if !approve.is_empty() && scopes.is_empty() {
        return Ok(SaveResult::Blocked {
            reason: "capture-unavailable",
        });
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(12);
    let origins = tokio::time::timeout_at(deadline, async {
        let mut origins = BTreeMap::new();
        for id in &approve {
            if !state.catalog.verify_folder(id, &grants).await {
                return None;
            }
            let folder = &state.catalog.folders()[id];
            if folder.has_git_marker
                && let CheckoutOrigin::Verified {
                    checkout,
                    origin: Some(origin),
                } = lookup_checkout_origin(&folder.path).await
                && checkout == folder.path
            {
                if !state.catalog.verify_folder(id, &grants).await {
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
    };
    let admission = lock_reviewed_account(app, account).await?;
    let owner = account.owner.clone();
    let (saved, admission) = queue
        .write(move |transaction| {
            let saved = review.commit(transaction, &owner, observe::unix_millis())?;
            Ok::<_, anyhow::Error>((saved, admission))
        })
        .await
        .map_err(|_| "Could not save the folder choices.".to_owned())?;
    drop(admission);
    drop(state);
    let Some(saved) = saved else {
        return Ok(SaveResult::Conflict);
    };
    host.changed(app);
    Ok(SaveResult::Saved {
        revision: account.review_revision(saved.revision)?,
        saved: saved.selection,
    })
}

/// Pause this device without changing the review decisions or their dates.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_set_paused(
    app: AppHandle,
    binding: Binding,
    paused: bool,
) -> Result<Snapshot, String> {
    let account = access(&app, binding).await?;
    let controller = app.state::<Controller>();
    let host = &controller.folder_sync;
    let queue = host.queue().await?;
    let owner = account.owner.clone();
    let admission = lock_reviewed_account(&app, &account).await?;
    let admission = queue
        .write(move |transaction| {
            Queue::set_paused_in(transaction, &owner, paused)?;
            Ok::<_, anyhow::Error>(admission)
        })
        .await
        .map_err(|_| "Could not save the device upload setting.")?;
    drop(admission);
    host.changed(&app);
    snapshot(&app, &account, false, None).await
}

/// Ask the current worker to reconcile saved approvals without renewing them.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_now(
    app: AppHandle,
    binding: Binding,
) -> Result<Snapshot, String> {
    let account = access(&app, binding).await?;
    app.state::<Controller>().folder_sync.changed(&app);
    snapshot(&app, &account, false, None).await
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

#[cfg(all(test, unix, debug_assertions))]
#[path = "folder_sync/tests/receipt_integration_tests.rs"]
mod receipts;
