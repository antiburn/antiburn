//! Account-scoped Cloud status for indexed desktop sessions.

use super::engine::{RequestAuthority, SharedEngine};
use super::{Controller, auth, ensure_cloud_setup};
use crate::store::{
    SessionKey, SessionRecord, Store,
    cloud_capture::SourceKind,
    selected_source::{OpenCodeDatabaseBinding, opencode_v2_source_label},
};
use antiburn_cloud_capture::{Candidate, SourceLocator};
use antiburn_cloud_sync::policy::{
    PolicyOwner, PolicyStore, route_path_is_under, route_paths_equal,
};
use antiburn_local::discovery::{SourceStat, source_path_access};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(test)]
#[path = "session_sync/tests_integration_tests.rs"]
mod tests;

/// Invalidate row evidence without exposing source, workspace, or account identifiers.
pub(super) fn notify(app: &AppHandle) {
    let _ = app.emit_to("main", "cloud:session-sync-changed", ());
}

#[derive(Default)]
pub(super) struct WorkspaceCache {
    evidence: Mutex<Option<WorkspaceEvidence>>,
    timeout: Mutex<Option<WorkspaceTimeout>>,
    visible: Mutex<VisibleSessions>,
}

#[derive(Default)]
struct VisibleSessions {
    generation: u64,
    owner: Option<PolicyOwner>,
    requested: BTreeMap<String, Instant>,
}

impl VisibleSessions {
    fn scope(&mut self, generation: u64, owner: &PolicyOwner, now: Instant) {
        if self.generation != generation || self.owner.as_ref() != Some(owner) {
            self.requested.clear();
            self.generation = generation;
            self.owner = Some(owner.clone());
        }
        self.requested
            .retain(|_, time| now.duration_since(*time) < Duration::from_secs(60));
    }

    fn record(&mut self, sessions: &[SessionIdentity], now: Instant) {
        for session in sessions {
            if session.agent == "opencode"
                && session.remote_host_id.is_none()
                && session.wsl_distro.is_none()
                && session.source_revision.is_some()
            {
                let key = SessionKey::new("native", "opencode", &session.session_id);
                self.requested
                    .insert(key.provider_session_id().to_owned(), now);
            }
        }
        while self.requested.len() > 200 {
            if let Some(id) = self
                .requested
                .iter()
                .min_by_key(|(_, time)| **time)
                .map(|(id, _)| id.clone())
            {
                self.requested.remove(&id);
            }
        }
    }

    fn prioritize(&self, ids: &mut [String]) -> usize {
        ids.sort_by_key(|id| !self.requested.contains_key(id));
        ids.partition_point(|id| self.requested.contains_key(id))
    }
}

/// Order temporary OpenCode lookup work only. Inventory and cursor inputs must stay sorted.
pub(super) fn prioritize_visible(app: &AppHandle, ids: &mut [String]) -> usize {
    let controller = app.state::<Controller>();
    let Ok(engine) = controller.engine.try_lock() else {
        return 0;
    };
    let generation = controller.account_generation.load(Ordering::Acquire);
    let Ok(mut visible) = controller.session_sync.visible.lock() else {
        return 0;
    };
    let Some(account) = engine.session().filter(|_| engine.generation == generation) else {
        *visible = VisibleSessions::default();
        return 0;
    };
    visible.scope(generation, &receipt_owner(account), Instant::now());
    drop(engine);
    visible.prioritize(ids)
}

fn receipt_owner(account: &auth::Session) -> PolicyOwner {
    PolicyOwner {
        issuer: account.iss.clone(),
        resource: account.resource.clone(),
        account_id: account.user.id.clone(),
    }
}

/// Invalidate in-flight renderer reads when an authoritative Team list changes.
fn notify_workspaces(app: &AppHandle) {
    let _ = app.emit_to("main", "cloud:session-sync-workspaces-changed", ());
}

const WORKSPACE_EVIDENCE_TTL: Duration = Duration::from_secs(5);
static WORKSPACE_CHECKS: AtomicU64 = AtomicU64::new(0);

/// Order overlapping network checks before dispatch.
pub(in crate::cloud) fn begin_workspace_check() -> u64 {
    WORKSPACE_CHECKS.fetch_add(1, Ordering::Relaxed)
}

/// Reuse an authoritative workspace check across adjacent renderer batches.
struct WorkspaceEvidence {
    generation: u64,
    principal: auth::Session,
    checked_at: Instant,
    check: u64,
    teams: TeamWorkspaces,
    saved: bool,
}

impl WorkspaceEvidence {
    fn matches(&self, generation: u64, principal: &auth::Session) -> bool {
        self.generation == generation && self.principal.same_grant(principal)
    }

    fn fresh(&self, now: Instant) -> bool {
        now.duration_since(self.checked_at) < WORKSPACE_EVIDENCE_TTL
    }
}

/// Share a recent connectivity failure across renderer batches for one grant.
struct WorkspaceTimeout {
    generation: u64,
    principal: auth::Session,
    completed: Instant,
}

fn workspace_lookup(
    timeout: &std::sync::Mutex<Option<WorkspaceTimeout>>,
    generation: u64,
    principal: &auth::Session,
    now: impl Fn() -> Instant,
    fetch: impl FnOnce() -> Result<(), auth::Failure>,
) -> Result<(), auth::Failure> {
    if timeout.lock().ok().is_some_and(|recent| {
        recent.as_ref().is_some_and(|recent| {
            recent.generation == generation
                && recent.principal.same_grant(principal)
                && now().duration_since(recent.completed) < WORKSPACE_EVIDENCE_TTL
        })
    }) {
        return Err(auth::Failure::Offline);
    }
    let result = fetch();
    if matches!(
        result,
        Err(auth::Failure::Offline
            | auth::Failure::OfflineBeforeSend
            | auth::Failure::Temporary { .. })
    ) && let Ok(mut timeout) = timeout.lock()
    {
        *timeout = Some(WorkspaceTimeout {
            generation,
            principal: principal.clone(),
            completed: now(),
        });
    }
    result
}

#[derive(Debug, PartialEq, Eq)]
enum TeamAccess {
    Unchecked,
    Current(TeamWorkspaces),
    Saved(TeamWorkspaces),
}

type TeamWorkspaces = BTreeMap<String, TeamProof>;

/// Older saved names qualify delivery receipts but cannot prove a lookup generation.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
enum TeamProof {
    Verified { name: String, generation: String },
    Legacy(Option<String>),
}

impl TeamAccess {
    fn allows(&self, destination: &str) -> Option<bool> {
        match self {
            Self::Unchecked => None,
            Self::Current(teams) => Some(teams.contains_key(destination)),
            Self::Saved(teams) => teams.contains_key(destination).then_some(true),
        }
    }

    fn display_name(&self, destination: &str) -> Option<&str> {
        match self {
            Self::Unchecked => None,
            Self::Current(teams) | Self::Saved(teams) => {
                teams.get(destination).and_then(|proof| match proof {
                    TeamProof::Verified { name, .. } => Some(name.as_str()),
                    TeamProof::Legacy(name) => name.as_deref(),
                })
            }
        }
    }
}

fn team_workspaces(
    result: &Result<Vec<auth::EligibleWorkspace>, auth::Failure>,
) -> Option<TeamWorkspaces> {
    match result {
        Ok(workspaces) => Some(
            workspaces
                .iter()
                .filter(|entry| entry.workspace.kind == auth::WorkspaceKind::Team)
                .filter_map(|entry| {
                    Some((
                        entry.workspace.id.clone(),
                        TeamProof::Verified {
                            name: entry.workspace.name.clone(),
                            generation: entry.membership_generation.clone()?,
                        },
                    ))
                })
                .collect(),
        ),
        // For this route, Rejected is a confirmed workspace denial.
        Err(auth::Failure::Rejected) => Some(TeamWorkspaces::new()),
        Err(_) => None,
    }
}

fn saved_workspaces(store: &Store, principal: &auth::Session) -> anyhow::Result<TeamWorkspaces> {
    if workspace_recheck_marker(store, principal)?.try_exists()? {
        return Ok(TeamWorkspaces::new());
    }
    let saved: Option<(String, Option<String>)> = store
        .lock()
        .query_row(
            "SELECT team_ids_json, team_names_json FROM cloud_session_workspace_access
             LEFT JOIN cloud_session_workspace_names
                USING (account_id, issuer_origin, resource_origin, personal_destination_id)
             WHERE account_id = ?1 AND issuer_origin = ?2 AND resource_origin = ?3
               AND personal_destination_id = ?4",
            params![
                principal.user.id,
                principal.iss,
                principal.resource,
                principal.workspace.id
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((ids_json, names_json)) = saved else {
        return Ok(TeamWorkspaces::new());
    };
    let ids: Vec<String> = serde_json::from_str(&ids_json)?;
    let mut names: TeamWorkspaces = names_json
        .and_then(|json| serde_json::from_str(&json).ok())
        .unwrap_or_default();
    Ok(ids
        .into_iter()
        .map(|id| {
            let proof = names.remove(&id).unwrap_or(TeamProof::Legacy(None));
            (id, proof)
        })
        .collect())
}

/// Fence offline fallback across a restart if SQLite cannot save a live list.
fn workspace_recheck_marker(store: &Store, principal: &auth::Session) -> anyhow::Result<PathBuf> {
    let scope = serde_json::to_vec(&(
        &principal.user.id,
        &principal.iss,
        &principal.resource,
        &principal.workspace.id,
    ))?;
    let hash = URL_SAFE_NO_PAD.encode(Sha256::digest(scope));
    Ok(store
        .state_dir()
        .join(format!("cloud-session-workspace-recheck-{hash}")))
}

fn persist_workspaces(
    store: &Store,
    principal: &auth::Session,
    teams: &TeamWorkspaces,
    current: &dyn Fn() -> bool,
) -> anyhow::Result<()> {
    let marker = workspace_recheck_marker(store, principal)?;
    // If the marker cannot be written, still try SQLite. Either write alone
    // prevents an obsolete positive proof from returning after restart.
    let fenced = (|| -> std::io::Result<()> {
        std::fs::File::create(&marker)?.sync_all()?;
        std::fs::File::open(store.state_dir())?.sync_all()
    })();
    let result = save_workspaces(store, principal, teams, current);
    if result.is_ok() && current() {
        match std::fs::remove_file(marker) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    if fenced.is_err() && result.is_err() {
        tracing::warn!("Could not invalidate saved Cloud workspace access on disk");
    }
    result
}

fn save_workspaces(
    store: &Store,
    principal: &auth::Session,
    teams: &TeamWorkspaces,
    current: &dyn Fn() -> bool,
) -> anyhow::Result<()> {
    let ids = serde_json::to_string(&teams.keys().collect::<Vec<_>>())?;
    let names = serde_json::to_string(teams)?;
    let transaction = &mut *store.lock();
    let transaction = transaction.transaction()?;
    {
        if !current() {
            return Ok(());
        }
        transaction.execute(
            "INSERT INTO cloud_session_workspace_access VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT DO UPDATE SET team_ids_json = excluded.team_ids_json
             WHERE team_ids_json <> excluded.team_ids_json",
            params![
                principal.user.id,
                principal.iss,
                principal.resource,
                principal.workspace.id,
                ids
            ],
        )?;
        transaction.execute(
            "INSERT INTO cloud_session_workspace_names VALUES (?1, ?2, ?3, ?4, ?5)
             ON CONFLICT DO UPDATE SET team_names_json = excluded.team_names_json
             WHERE team_names_json <> excluded.team_names_json",
            params![
                principal.user.id,
                principal.iss,
                principal.resource,
                principal.workspace.id,
                names
            ],
        )?;
        anyhow::ensure!(current(), "Cloud account changed");
        transaction.commit()?;
        Ok(())
    }
}

/// Save passive proof from a current, complete workspace response. This data
/// only qualifies a local receipt. It cannot admit a capture or service request.
pub(in crate::cloud) fn record_workspace_access(
    app: &AppHandle,
    generation: u64,
    principal: &auth::Session,
    check: u64,
    result: &Result<Vec<auth::EligibleWorkspace>, auth::Failure>,
    current: &dyn Fn() -> bool,
) {
    let Some(teams) = team_workspaces(result) else {
        return;
    };
    let controller = app.state::<Controller>();
    let store = app.state::<Store>();
    if !current() || ensure_cloud_setup(&controller.setup_ready, &store).is_err() {
        return;
    }
    // Request guards can take the engine and store locks. Only recheck account
    // generation while saving the already validated workspace result.
    let account_current = || controller.account_generation.load(Ordering::Acquire) == generation;
    if update_workspace_evidence(
        &store,
        &controller.session_sync.evidence,
        generation,
        principal,
        check,
        teams,
        &account_current,
    ) {
        notify_workspaces(app);
    }
}

fn update_workspace_evidence(
    store: &Store,
    cache: &std::sync::Mutex<Option<WorkspaceEvidence>>,
    generation: u64,
    principal: &auth::Session,
    check: u64,
    teams: TeamWorkspaces,
    current: &dyn Fn() -> bool,
) -> bool {
    let Ok(mut cache) = cache.lock() else {
        return false;
    };
    if !current() || cache.as_ref().is_some_and(|cached| cached.check > check) {
        return false;
    }
    let previous = cache
        .as_ref()
        .filter(|cached| cached.matches(generation, principal));
    let same_teams = previous.is_some_and(|cached| cached.teams == teams);
    let now = Instant::now();
    let changed = !same_teams || previous.is_some_and(|cached| !cached.fresh(now));
    let already_saved = same_teams && previous.is_some_and(|cached| cached.saved);
    let result = if already_saved {
        Ok(())
    } else {
        persist_workspaces(store, principal, &teams, current)
    };
    if !current() {
        return false;
    }
    *cache = Some(WorkspaceEvidence {
        generation,
        principal: principal.clone(),
        checked_at: Instant::now(),
        check,
        teams,
        saved: result.is_ok(),
    });
    if result.is_err() {
        tracing::warn!("Could not save Cloud workspace access for Sessions");
    }
    changed
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionIdentity {
    agent: String,
    session_id: String,
    wsl_distro: Option<String>,
    remote_host_id: Option<String>,
    source_revision: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum CopyStatus {
    Local,
    Synced,
    Unknown,
}

/// Display evidence for an active upload or accepted copy in an accessible workspace.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(tag = "kind", rename_all = "camelCase")]
enum SessionWorkspace {
    Personal,
    Team { name: Option<String> },
}

/// Copy status and active work can refer to different versions of one source.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionStatus {
    copy: CopyStatus,
    uploading: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    upload_workspace: Option<SessionWorkspace>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    synced_workspaces: Vec<SessionWorkspace>,
    workspace_check_pending: bool,
    workspace_check_required: bool,
}

struct LocalSource {
    kind: String,
    label: String,
    cursor: String,
    incarnation: i64,
}

fn local_source(
    db: &Connection,
    agent: &str,
    session_id: &str,
) -> rusqlite::Result<Option<LocalSource>> {
    db.query_row(
        "SELECT source_kind, source_label, activity_cursor, incarnation FROM session
         WHERE environment_key = 'native' AND agent = ?1 AND session_id = ?2 AND wsl_distro IS NULL",
        params![agent, session_id],
        |row| Ok(LocalSource {
            kind: row.get(0)?,
            label: row.get(1)?,
            cursor: row.get(2)?,
            incarnation: row.get(3)?,
        }),
    ).optional()
}

fn locator_version(local: &LocalSource, id: &str) -> String {
    // File and Composer locators are already qualified by the stored label.
    // The OpenCode locator also carries an admitted database incarnation.
    OpenCodeDatabaseBinding::from_activity_cursor(&local.cursor, id)
        .map(|source| source.file_identity)
        .unwrap_or_default()
}

fn local_source_revision(local: &LocalSource, id: &str) -> String {
    revision_for_locator(local, &locator_version(local, id))
}

fn revision_for_locator(local: &LocalSource, locator: &str) -> String {
    let mut hash = Sha256::new();
    hash.update(local.incarnation.to_le_bytes());
    for component in [local.kind.as_str(), local.label.as_str(), locator] {
        hash.update((component.len() as u64).to_le_bytes());
        hash.update(component.as_bytes());
    }
    URL_SAFE_NO_PAD.encode(&hash.finalize()[..12])
}

/// Derive the revision from the same snapshot as the displayed activity row.
pub(crate) fn activity_source_revision(row: &SessionRecord, incarnation: i64) -> Option<String> {
    if row.key.environment_key != "native" || row.wsl_distro.is_some() {
        return None;
    }
    Some(local_source_revision(
        &LocalSource {
            kind: row.source_kind.clone(),
            label: row.source_label.clone(),
            cursor: row.activity_cursor.clone(),
            incarnation,
        },
        row.key.provider_session_id(),
    ))
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct IndexedBinding {
    key: SessionKey,
    revision: String,
}

impl IndexedBinding {
    /// A receipt can predate indexing. Only skip measurement after discovery
    /// has bound this exact version to the current local session.
    pub(super) fn matches_version(
        &self,
        db: &Connection,
        owner: &PolicyOwner,
        source_id: &str,
        version: &str,
    ) -> rusqlite::Result<bool> {
        db.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM cloud_session_observation_binding
                WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
                  AND source_id = ?4 AND source_version = ?5
                  AND agent = ?6 AND session_id = ?7 AND source_revision = ?8
             )",
            params![
                owner.issuer,
                owner.resource,
                owner.account_id,
                source_id,
                version,
                self.key.agent,
                self.key.session_id,
                self.revision
            ],
            |row| row.get(0),
        )
    }
}

/// Identify the exact indexed source of a candidate from an authorized provider read.
pub(super) fn indexed_binding(
    store: &Store,
    locator: &SourceLocator,
    candidate: &Candidate,
    root: &Path,
) -> anyhow::Result<Option<IndexedBinding>> {
    use SourceKind::*;
    let kind = SourceKind::from(locator.format);
    let agent = kind.upload_names().0;
    let native_id = locator
        .native_agent_id
        .as_ref()
        .map(|id| format!("agent-{id}"))
        .unwrap_or_else(|| locator.native_session_id.clone());
    let path = candidate.source_path();
    let raw = SessionKey::new("native", agent, &native_id);
    let database = if kind == OpenCodeSqliteV2 {
        if !source_path_access(path).is_allowed() {
            return Ok(None);
        }
        let Some(file_identity) = std::fs::File::open(path)
            .ok()
            .and_then(|file| SourceStat::opencode_database_identity(&file))
        else {
            return Ok(None);
        };
        Some(OpenCodeDatabaseBinding {
            database_path: path.to_owned(),
            file_identity,
        })
    } else {
        None
    };
    let key = if let Some(database) = &database {
        store.opencode_database_session_key(database, &native_id)?
    } else if kind.is_codex_or_pi() {
        let Some(key) = store.file_store_session_key(&raw, path, root, false)? else {
            return Ok(None);
        };
        key
    } else {
        raw
    };
    let Some(local) = local_source(&store.lock(), agent, &key.session_id)? else {
        return Ok(None);
    };
    let label = Path::new(&local.label);
    let matches = match kind {
        ClaudeJsonl | CodexJsonl | PiJsonl => {
            local.kind == "file" && route_paths_equal(label, path)
        }
        CursorCliAgentJsonl => {
            matches!(local.kind.as_str(), "file" | "inline")
                && label.is_absolute()
                && route_paths_equal(label, path)
                && route_path_is_under(label, root)
        }
        CursorIdeComposer => {
            local.kind == "inline"
                && root
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|workspace| {
                        local.label == format!("cursor-desktop:{workspace}:{native_id}")
                    })
        }
        OpenCodeSqliteV2 => {
            local.kind == "providerDb"
                && local.label == opencode_v2_source_label(&key.session_id)
                && OpenCodeDatabaseBinding::from_activity_cursor(&local.cursor, &native_id)
                    == database
        }
    };
    Ok(matches.then(|| IndexedBinding {
        revision: local_source_revision(&local, &native_id),
        key,
    }))
}

/// Save the exact observed source version before routing can deduplicate it.
/// Only a fresh lookup can replace a binding after the index row changes.
pub(super) fn bind_observation(
    app: &AppHandle,
    owner: &PolicyOwner,
    generation: u64,
    binding: IndexedBinding,
    source_id: &str,
    source_version: &str,
) -> Result<(), String> {
    let controller = app.state::<Controller>();
    let store = app.state::<Store>();
    ensure_cloud_setup(&controller.setup_ready, &store)?;
    let connection = store.lock();
    if controller.account_generation.load(Ordering::Acquire) != generation {
        return Err("The Cloud account changed.".into());
    }
    let changed =
        save_observation_binding(&connection, owner, &binding, source_id, source_version)?;
    drop(connection);
    if changed {
        notify(app);
    }
    Ok(())
}

/// Reject a stale index revision before attaching a measured version to it.
pub(super) fn save_observation_binding(
    connection: &Connection,
    owner: &PolicyOwner,
    binding: &IndexedBinding,
    source_id: &str,
    source_version: &str,
) -> Result<bool, String> {
    let lookup = source_version.starts_with("lookup-v1:");
    if source_version.is_empty()
        || !local_source(connection, &binding.key.agent, &binding.key.session_id)
            .map_err(|_| "Could not check the indexed source.")?
            .is_some_and(|source| {
                local_source_revision(&source, binding.key.provider_session_id())
                    == binding.revision
            })
    {
        if lookup {
            return Err("The indexed session changed during Cloud lookup.".into());
        }
        return Ok(false);
    }
    let changed = connection
        .execute(
            "INSERT INTO cloud_session_observation_binding VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
             ON CONFLICT DO UPDATE SET
                 agent = excluded.agent, session_id = excluded.session_id,
                 source_revision = excluded.source_revision
             WHERE ?9 AND (agent, session_id, source_revision)
                       <> (excluded.agent, excluded.session_id, excluded.source_revision)",
            params![
                owner.issuer,
                owner.resource,
                owner.account_id,
                source_id,
                source_version,
                binding.key.agent,
                binding.key.session_id,
                binding.revision,
                lookup
            ],
        )
        .map_err(|_| "Could not save the Cloud session binding.")?;
    Ok(changed != 0)
}

/// Recover the exact pre-migration revision for accepted receipts only.
/// A reboot can change the Cloud scope, so never move the original binding.
fn previous_receipt_revision(
    db: &Connection,
    key: &SessionKey,
    local: &LocalSource,
) -> rusqlite::Result<Option<String>> {
    if key.agent != "opencode"
        || local.kind != "providerDb"
        || local.label != opencode_v2_source_label(&key.session_id)
    {
        return Ok(None);
    }
    let id = key.provider_session_id();
    let Some(binding) = OpenCodeDatabaseBinding::from_activity_cursor(&local.cursor, id) else {
        return Ok(None);
    };
    if !binding.file_identity.starts_with("mac-volume:") {
        return Ok(None);
    }
    db.query_row(
        "SELECT p.file_identity FROM opencode_previous_locator p
         JOIN opencode_database_alias a USING (session_id)
         WHERE p.session_id = ?1 AND p.incarnation = ?2
           AND a.canonical_id = p.session_id AND a.stable_id = ?3",
        params![
            key.session_id,
            local.incarnation,
            binding.session_key(id).session_id
        ],
        |row| Ok(revision_for_locator(local, &row.get::<_, String>(0)?)),
    )
    .optional()
}

/// Older queue stores have delivery receipts only.
fn lookup_revision(
    tx: &rusqlite::Transaction<'_>,
    owner: &PolicyOwner,
) -> anyhow::Result<Option<i64>> {
    let available: bool = tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'sync_lookup_receipts')",
        [],
        |row| row.get(0),
    )?;
    if !available {
        return Ok(None);
    }
    Ok(Some(PolicyStore::revision(tx, owner)?))
}

/// Only the current indexed incarnation can use a server lookup. A lookup
/// receipt never proves that this device has an active transfer.
fn add_lookup_receipts(
    db: &Connection,
    account: &auth::Session,
    teams: &TeamAccess,
    session: &SessionIdentity,
    policy_revision: i64,
    status: &mut SessionStatus,
) -> rusqlite::Result<()> {
    let mut query = db.prepare_cached(
        "SELECT receipt.destination_id, receipt.membership_generation
         FROM sync_lookup_receipts AS receipt
         JOIN cloud_session_observation_binding AS binding USING (issuer, resource, account_id, source_id)
         WHERE binding.issuer = ?1 AND binding.resource = ?2 AND binding.account_id = ?3
           AND binding.agent = ?4 AND binding.session_id = ?5 AND binding.source_revision = ?6
           AND binding.source_version = 'lookup-v1:' || receipt.activity_sha256
           AND receipt.revision = ?7
           AND NOT EXISTS (
               SELECT 1 FROM sync_deliveries AS delivery
                WHERE delivery.capture_id = receipt.capture_id
                 AND delivery.issuer = receipt.issuer AND delivery.resource = receipt.resource
                 AND delivery.account_id = receipt.account_id AND delivery.destination_id = receipt.destination_id
                 AND delivery.state IN ('cancelled', 'deleted', 'suppressed')
           )",
    )?;
    let mut rows = query.query(params![
        account.iss,
        account.resource,
        account.user.id,
        session.agent,
        session.session_id,
        session.source_revision,
        policy_revision
    ])?;
    while let Some(row) = rows.next()? {
        let destination: String = row.get(0)?;
        let membership: Option<String> = row.get(1)?;
        let workspace = if destination == account.workspace.id {
            if membership.is_some() {
                continue;
            }
            SessionWorkspace::Personal
        } else {
            let Some(expected) = membership else { continue };
            status.workspace_check_required = true;
            let proof = match teams {
                TeamAccess::Unchecked => None,
                TeamAccess::Current(teams) if !teams.contains_key(&destination) => continue,
                TeamAccess::Current(teams) | TeamAccess::Saved(teams) => teams.get(&destination),
            };
            let Some(TeamProof::Verified { name, generation }) = proof else {
                status.workspace_check_pending = true;
                if status.copy == CopyStatus::Local {
                    status.copy = CopyStatus::Unknown;
                }
                continue;
            };
            if generation != &expected {
                continue;
            }
            SessionWorkspace::Team {
                name: Some(name.clone()),
            }
        };
        status.copy = CopyStatus::Synced;
        status.synced_workspaces.push(workspace);
    }
    Ok(())
}

fn classify(
    db: &Connection,
    account: &auth::Session,
    teams: &TeamAccess,
    transfers: &BTreeSet<String>,
    session: &SessionIdentity,
    lookup_revision: Option<i64>,
) -> rusqlite::Result<SessionStatus> {
    let mut status = SessionStatus {
        copy: CopyStatus::Local,
        uploading: false,
        upload_workspace: None,
        synced_workspaces: Vec::new(),
        workspace_check_pending: false,
        workspace_check_required: false,
    };
    if session.wsl_distro.is_some() || session.remote_host_id.is_some() {
        return Ok(status);
    }
    let Some(local) = local_source(db, &session.agent, &session.session_id)? else {
        status.copy = CopyStatus::Unknown;
        return Ok(status);
    };
    let key = SessionKey::new("native", &session.agent, &session.session_id);
    let revision = local_source_revision(&local, key.provider_session_id());
    if session.source_revision.as_deref() != Some(revision.as_str()) {
        status.copy = CopyStatus::Unknown;
        return Ok(status);
    }
    let previous = previous_receipt_revision(db, &key, &local)?;
    let mut query = db.prepare_cached(
        "SELECT delivery.destination_id, delivery.capture_id,
                binding.source_revision = ?6 OR
                    (delivery.state = 'accepted' AND binding.source_revision IS ?7),
                delivery.state = 'accepted' AND delivery.receipt IS NOT NULL,
                delivery.state = 'frozen'
         FROM cloud_session_observation_binding AS binding
         JOIN sync_deliveries AS delivery USING (issuer, resource, account_id, source_id)
         WHERE binding.issuer = ?1 AND binding.resource = ?2 AND binding.account_id = ?3
           AND binding.agent = ?4 AND binding.session_id = ?5
           AND json_extract(CAST(delivery.selection AS TEXT), '$.source_version') = binding.source_version
           AND delivery.state IN ('accepted', 'frozen')",
    )?;
    let mut rows = query.query(params![
        account.iss,
        account.resource,
        account.user.id,
        session.agent,
        session.session_id,
        revision,
        previous
    ])?;
    while let Some(row) = rows.next()? {
        let destination: String = row.get(0)?;
        let capture: String = row.get(1)?;
        let bound: bool = row.get(2)?;
        let accepted: bool = row.get(3)?;
        let active = row.get::<_, bool>(4)? && transfers.contains(&capture);
        if !accepted && !active {
            continue;
        }
        let personal = destination == account.workspace.id;
        let access = if personal {
            Some(true)
        } else {
            teams.allows(&destination)
        };
        if access == Some(false) {
            status.workspace_check_required |= bound;
            continue;
        }
        if !bound || access.is_none() {
            status.workspace_check_required |= bound;
            status.workspace_check_pending |= bound && access.is_none();
            if accepted && status.copy == CopyStatus::Local {
                status.copy = CopyStatus::Unknown;
            }
            continue;
        }
        let workspace = if personal {
            SessionWorkspace::Personal
        } else {
            SessionWorkspace::Team {
                name: teams.display_name(&destination).map(str::to_owned),
            }
        };
        status.workspace_check_required |= !personal;
        if active && (personal || matches!(teams, TeamAccess::Current(_))) {
            status.uploading = true;
            if status
                .upload_workspace
                .as_ref()
                .is_none_or(|previous| &workspace < previous)
            {
                status.upload_workspace = Some(workspace.clone());
            }
        }
        if accepted {
            status.copy = CopyStatus::Synced;
            status.synced_workspaces.push(workspace);
        }
    }
    if let Some(revision) = lookup_revision {
        add_lookup_receipts(db, account, teams, session, revision, &mut status)?;
    }
    status.synced_workspaces.sort_unstable();
    status.synced_workspaces.dedup();
    if status.copy == CopyStatus::Local && has_unbound_receipt(db, account, &key)? {
        status.copy = CopyStatus::Unknown;
    }
    Ok(status)
}

/// A provider ID can make an old receipt a candidate for reconciliation only.
/// Never use this lookup to grant a badge or Synced membership.
fn has_unbound_receipt(
    db: &Connection,
    account: &auth::Session,
    key: &SessionKey,
) -> rusqlite::Result<bool> {
    let formats: &[&str] = match key.agent.as_str() {
        "claude-code" => &["ClaudeJsonl"],
        "codex" => &["CodexJsonl"],
        "pi" => &["PiJsonl"],
        "opencode" => &["OpenCodeSqliteV2"],
        "cursor" => &["CursorIdeComposer", "CursorCliAgentJsonl"],
        _ => return Ok(false),
    };
    let mut query = db.prepare_cached(
        "SELECT EXISTS(
           SELECT 1 FROM sync_deliveries AS delivery
           WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND state = 'accepted'
             AND receipt IS NOT NULL
             AND json_extract(CAST(selection AS TEXT), '$.locator.format') = ?4
             AND COALESCE('agent-' || json_extract(CAST(selection AS TEXT), '$.locator.native_agent_id'),
                          json_extract(CAST(selection AS TEXT), '$.locator.native_session_id')) = ?5
             AND NOT EXISTS (
               SELECT 1 FROM cloud_session_observation_binding AS binding
               WHERE binding.issuer = delivery.issuer AND binding.resource = delivery.resource
                 AND binding.account_id = delivery.account_id AND binding.source_id = delivery.source_id
                 AND binding.source_version = json_extract(CAST(delivery.selection AS TEXT), '$.source_version')
             )
         )",
    )?;
    for format in formats {
        if query.query_row(
            params![
                account.iss,
                account.resource,
                account.user.id,
                format,
                key.provider_session_id()
            ],
            |row| row.get(0),
        )? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Return classifications in request order for a bounded page of loaded rows.
/// An absent response says that the account is no longer available.
#[tauri::command]
pub(crate) async fn cloud_session_sync(
    app: AppHandle,
    sessions: Vec<SessionIdentity>,
) -> Result<Option<Vec<SessionStatus>>, String> {
    if sessions.len() > 50
        || sessions.iter().any(|session| {
            session.agent.len() > 128
                || session.session_id.len() > 512
                || session
                    .source_revision
                    .as_ref()
                    .is_some_and(|revision| revision.len() != 16)
        })
    {
        return Err("Invalid Cloud session status request.".into());
    }
    let controller = app.state::<Controller>();
    if !super::folder_sync::CAPTURE_SUPPORTED {
        return Ok(None);
    }
    controller.folder_sync.queue().await?;
    let reads = controller.reads.clone();
    reads.run(move || read(&app, &sessions)).await
}

fn read(
    app: &AppHandle,
    sessions: &[SessionIdentity],
) -> Result<Option<Vec<SessionStatus>>, String> {
    use crate::cloud::AuthStatus;
    let controller = app.state::<Controller>();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let current = || controller.account_generation.load(Ordering::Acquire) == generation;
    let mut authority = SharedEngine::new(&controller.engine, generation)
        .with_session_sync_app(app)
        .with_background_auth_notifications();
    let principal = authority
        .with_engine(|engine| {
            (current() && engine.generation == generation)
                .then(|| {
                    engine.session_receipt_principal().map(|account| {
                        (
                            account.clone(),
                            engine.status == AuthStatus::SignedIn && engine.session().is_some(),
                        )
                    })
                })
                .flatten()
        })
        .map_err(|_| "Cloud is unavailable.")?;
    let Some((account, live)) = principal else {
        return Ok(None);
    };
    let store = app.state::<Store>();
    ensure_cloud_setup(&controller.setup_ready, &store)?;
    let owner = receipt_owner(&account);
    if let Ok(mut visible) = controller.session_sync.visible.lock()
        && current()
    {
        let now = Instant::now();
        visible.scope(generation, &owner, now);
        visible.record(sessions, now);
    }
    let classify_page = |teams: &TeamAccess| {
        let mut db = store.lock();
        let tx = db.transaction()?;
        let revision = lookup_revision(&tx, &owner)?;
        let transfers = if live && !antiburn_cloud_sync::queue::Queue::paused_in(&tx, &owner)? {
            super::folder_sync::session_transfers(&controller.folder_sync, generation, &owner)
        } else {
            BTreeSet::new()
        };
        sessions
            .iter()
            .map(|session| classify(&tx, &account, teams, &transfers, session, revision))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(anyhow::Error::from)
    };
    let read_error = |_| "Could not read Cloud session status.".to_string();
    let mut statuses = classify_page(&TeamAccess::Unchecked).map_err(read_error)?;
    if statuses.iter().any(|status| status.workspace_check_pending) {
        let teams = read_workspaces(
            &controller,
            &store,
            &mut authority,
            &account,
            live,
            &current,
        )?;
        statuses = classify_page(&teams).map_err(read_error)?;
    }
    authority
        .with_engine(|engine| {
            if !current()
                || engine.generation != generation
                || !engine
                    .session_receipt_principal()
                    .is_some_and(|session| session.same_grant(&account))
            {
                return None;
            }
            if engine.status != AuthStatus::SignedIn || engine.session().is_none() {
                for status in &mut statuses {
                    status.uploading = false;
                    status.upload_workspace = None;
                }
            }
            Some(statuses)
        })
        .map_err(|_| "Cloud is unavailable.".into())
}

/// Reuse fresh proof across nearby batches. Only a connectivity failure permits
/// use of older positive proof.
fn read_workspaces(
    controller: &Controller,
    store: &Store,
    authority: &mut SharedEngine<'_>,
    principal: &auth::Session,
    live: bool,
    current: &dyn Fn() -> bool,
) -> Result<TeamAccess, String> {
    let generation = authority.expected_generation();
    let cache = &controller.session_sync.evidence;
    let cached = |fresh: bool| {
        cache.lock().ok().and_then(|cache| {
            cache
                .as_ref()
                .filter(|evidence| {
                    evidence.matches(generation, principal)
                        && (!fresh || evidence.fresh(Instant::now()))
                })
                .map(|evidence| evidence.teams.clone())
        })
    };
    if live && let Some(ids) = cached(true) {
        return Ok(TeamAccess::Current(ids));
    }
    let result = if live {
        workspace_lookup(
            &controller.session_sync.timeout,
            generation,
            principal,
            Instant::now,
            || {
                authority
                    .eligible_workspaces(
                        &crate::cloud::DestinationBinding {
                            account_id: principal.user.id.clone(),
                            destination_id: principal.workspace.id.clone(),
                        },
                        current,
                        current,
                    )
                    .map(|_| ())
            },
        )
    } else {
        Err(auth::Failure::Offline)
    };
    classify_workspace_result(store, principal, || cached(false), result)
}

fn classify_workspace_result(
    store: &Store,
    principal: &auth::Session,
    cached: impl FnOnce() -> Option<TeamWorkspaces>,
    result: Result<(), auth::Failure>,
) -> Result<TeamAccess, String> {
    match result {
        Ok(()) | Err(auth::Failure::Rejected) => cached()
            .map(TeamAccess::Current)
            .ok_or_else(|| "Could not verify Cloud workspace access.".to_owned()),
        Err(
            auth::Failure::Offline
            | auth::Failure::OfflineBeforeSend
            | auth::Failure::Temporary { .. },
        ) => {
            let ids = cached()
                .map(Ok)
                .unwrap_or_else(|| saved_workspaces(store, principal))
                .map_err(|_| "Could not read saved Cloud workspace access.")?;
            Ok(TeamAccess::Saved(ids))
        }
        Err(_) => Ok(TeamAccess::Unchecked),
    }
}
