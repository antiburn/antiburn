//! Account-scoped Cloud status for indexed desktop sessions.

use super::{Controller, Policy, Selection, Status, auth, ensure_cloud_setup};
use crate::cloud::engine::{RequestAuthority, SharedEngine};
use crate::store::{
    SessionRecord, Store,
    cloud_capture::{
        SourceKind,
        sync::{CaptureSessionBinding, source_record_in},
    },
    native_tool_results::source_delivery::opencode_v2::OpenCodeV2AdmittedSource,
    selected_source::opencode_v2_source_label,
};
use antiburn_cloud_capture::{Candidate, CaptureIdentity};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use std::{
    collections::BTreeMap,
    hash::{DefaultHasher, Hash, Hasher},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};
use tauri::{AppHandle, Emitter, Manager};

#[cfg(test)]
#[path = "tests/session_sync_integration_tests.rs"]
mod tests;

/// Invalidate row evidence without exposing source, workspace, or account identifiers.
pub(in crate::cloud) fn notify(app: &AppHandle) {
    let _ = app.emit_to("main", "cloud:session-sync-changed", ());
}

/// Store the aggregated worker result and report changes relevant to row evidence.
pub(super) fn record_status(controller: &Controller, generation: u64, status: &Status) -> bool {
    let Ok(mut published) = controller.sync.published_status.lock() else {
        return true;
    };
    let signature = |status: &Status| {
        (
            status.status,
            status.accepted_count,
            status.suppressed_count,
            status.storage_known,
            status.device_upload_enabled,
        )
    };
    let mut changed = false;
    for item in std::iter::once(status).chain(&status.team_statuses) {
        if let Some(id) = item.destination_id.as_ref() {
            changed |= published.generation != generation
                || published
                    .destinations
                    .get(id)
                    .is_none_or(|last| signature(last) != signature(item));
        }
        published.record(generation, item);
    }
    changed
}

const WORKSPACE_EVIDENCE_TTL: Duration = Duration::from_secs(5);
static WORKSPACE_CHECKS: AtomicU64 = AtomicU64::new(0);

/// Order overlapping network checks before dispatch.
pub(in crate::cloud) fn begin_workspace_check() -> u64 {
    WORKSPACE_CHECKS.fetch_add(1, Ordering::Relaxed)
}

/// Reuse an authoritative workspace check across adjacent renderer batches.
pub(super) struct WorkspaceEvidence {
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
pub(super) struct WorkspaceTimeout {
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
        Err(auth::Failure::Offline | auth::Failure::OfflineBeforeSend)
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

/// Validated memberships with optional display names for older saved proof.
type TeamWorkspaces = BTreeMap<String, Option<String>>;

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
                teams.get(destination).and_then(Option::as_deref)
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
                .filter(|entry| {
                    entry.workspace.kind == auth::WorkspaceKind::Team
                        && entry.membership_generation.is_some()
                })
                .map(|entry| {
                    (
                        entry.workspace.id.clone(),
                        Some(entry.workspace.name.clone()),
                    )
                })
                .collect(),
        ),
        // For this route, Rejected is a confirmed workspace denial.
        Err(auth::Failure::Rejected) => Some(TeamWorkspaces::new()),
        Err(_) => None,
    }
}

fn saved_workspaces(store: &Store, principal: &auth::Session) -> anyhow::Result<TeamWorkspaces> {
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
            let name = names.remove(&id).flatten();
            (id, name)
        })
        .collect())
}

fn save_workspaces(
    store: &Store,
    principal: &auth::Session,
    teams: &TeamWorkspaces,
    current: &dyn Fn() -> bool,
) -> anyhow::Result<bool> {
    let ids = serde_json::to_string(&teams.keys().collect::<Vec<_>>())?;
    let names = serde_json::to_string(teams)?;
    store.durable_cloud_transaction(|transaction| {
        if !current() {
            return Ok(false);
        }
        let changed = transaction.execute(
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
        let names_changed = transaction.execute(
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
        Ok(changed != 0 || names_changed != 0)
    })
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
    if update_workspace_evidence(
        &store,
        &controller.sync.session_workspaces,
        generation,
        principal,
        check,
        teams,
        current,
    ) {
        notify(app);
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
    let already_saved = same_teams && previous.is_some_and(|cached| cached.saved);
    let result = if already_saved {
        Ok(false)
    } else {
        save_workspaces(store, principal, &teams, current)
    };
    if !current() {
        return false;
    }
    let changed = previous.is_some() && !same_teams || matches!(result, Ok(true));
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

/// Account and content fences qualify the one transfer owned by the scheduler.
pub(super) struct ActiveTransfer {
    identity: CaptureIdentity,
    resource: String,
    account_generation: u64,
    content_generation: u64,
}

/// Clear the worker's active status on success, retry, cancellation, or failure.
pub(in crate::cloud) struct TransferGuard {
    app: AppHandle,
}

impl Drop for TransferGuard {
    fn drop(&mut self) {
        if let Ok(mut active) = self.app.state::<Controller>().sync.session_transfer.lock() {
            *active = None;
        }
        notify(&self.app);
    }
}

/// Observe a dispatched transfer or finalization without changing its admission.
pub(in crate::cloud) fn begin_transfer(
    app: &AppHandle,
    identity: &CaptureIdentity,
    resource: &str,
    account_generation: u64,
) -> Option<TransferGuard> {
    let controller = app.state::<Controller>();
    let mut slot = controller.sync.session_transfer.lock().ok()?;
    if slot.is_some() || controller.account_generation.load(Ordering::Acquire) != account_generation
    {
        return None;
    }
    *slot = Some(ActiveTransfer {
        identity: identity.clone(),
        resource: resource.into(),
        account_generation,
        content_generation: controller.sync.generation.load(Ordering::Acquire),
    });
    drop(slot);
    notify(app);
    Some(TransferGuard { app: app.clone() })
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
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord, Serialize)]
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

struct Scope {
    id: String,
    destination: String,
    kind: SourceKind,
    root: String,
    service_bound: bool,
}

/// Derive a candidate key from the indexed locator and the exact saved source root.
/// During discovery the native candidate must independently prove the same key.
fn source_key(scope: &Scope, agent: &str, id: &str, local: &LocalSource) -> Option<String> {
    if scope.kind.upload_names().0 != agent {
        return None;
    }
    let path = Path::new(&local.label);
    let root = Path::new(&scope.root);
    let file_in_root = local.kind == "file" && path.is_absolute() && path.starts_with(root);
    let scope_id = &scope.id;
    match scope.kind {
        SourceKind::ClaudeJsonl if file_in_root => {
            let file = path.file_name()?.to_str()?;
            let parent = path.parent()?;
            if parent.file_name()?.to_str()? == "subagents" {
                let child = file.strip_suffix(".jsonl")?;
                if child != id {
                    return None;
                }
                let session = parent.parent()?.file_name()?.to_str()?;
                Some(format!("{scope_id}/{session}/subagents/{child}"))
            } else {
                (file.strip_suffix(".jsonl")? == id).then(|| format!("{scope_id}/{id}"))
            }
        }
        SourceKind::CodexJsonl if file_in_root => Some(format!("{scope_id}/codex/{id}")),
        SourceKind::PiJsonl if file_in_root => Some(format!("{scope_id}/pi/{id}")),
        SourceKind::CursorCliAgentJsonl
            if file_in_root || local.label.starts_with("cursor-store:") =>
        {
            Some(format!("{scope_id}/cursor/cli/{id}"))
        }
        SourceKind::CursorIdeComposer if local.kind == "inline" => {
            let workspace = root.file_name()?.to_str()?;
            (local.label == format!("cursor-desktop:{workspace}:{id}"))
                .then(|| format!("{scope_id}/cursor/ide/{id}"))
        }
        SourceKind::OpenCodeSqliteV2
            if local.kind == "providerDb" && local.label == opencode_v2_source_label(id) =>
        {
            let admission = OpenCodeV2AdmittedSource::from_activity_cursor(&local.cursor, id)?;
            if admission.database_path != root {
                return None;
            }
            let filename = root.file_name()?.to_str()?;
            Some(format!(
                "{scope_id}/opencode/{}/{}",
                URL_SAFE_NO_PAD.encode(filename),
                URL_SAFE_NO_PAD.encode(id),
            ))
        }
        _ => None,
    }
}

fn locator_version(local: &LocalSource, id: &str) -> String {
    // File and Composer locators are already qualified by the stored label.
    // The OpenCode locator also carries an admitted database incarnation.
    OpenCodeV2AdmittedSource::from_activity_cursor(&local.cursor, id)
        .map(|source| source.file_identity)
        .unwrap_or_default()
}

fn local_source_revision(local: &LocalSource, id: &str) -> String {
    let mut hash = DefaultHasher::new();
    (
        &local.kind,
        &local.label,
        local.incarnation,
        locator_version(local, id),
    )
        .hash(&mut hash);
    format!("{:016x}", hash.finish())
}

/// Return an opaque revision for the displayed row. Transcript appends leave its source identity intact.
pub(crate) fn activity_source_revision(
    store: &Store,
    row: &SessionRecord,
) -> rusqlite::Result<Option<String>> {
    if row.key.environment_key != "native" || row.wsl_distro.is_some() {
        return Ok(None);
    }
    let id = &row.key.session_id;
    Ok(local_source(&store.lock(), &row.key.agent, id)?
        .filter(|local| local.kind == row.source_kind && local.label == row.source_label)
        .map(|local| local_source_revision(&local, id)))
}

fn selection_scope(policy: &Policy, selection: &Selection) -> Option<Scope> {
    let root = policy
        .roots
        .iter()
        .find(|root| root.source_scope_id == selection.scope)?;
    Some(Scope {
        id: selection.scope.clone(),
        destination: policy.destination_id.clone(),
        kind: root.source_kind,
        root: root.path.clone(),
        service_bound: true,
    })
}

fn indexed_binding(
    db: &Connection,
    scope: &Scope,
    candidate: &Candidate,
) -> rusqlite::Result<Option<CaptureSessionBinding>> {
    let agent = scope.kind.upload_names().0;
    let child = candidate.native_agent_id().map(|id| format!("agent-{id}"));
    let id = child
        .as_deref()
        .unwrap_or_else(|| candidate.native_session_id());
    let Some(local) = local_source(db, agent, id)? else {
        return Ok(None);
    };
    if source_key(scope, agent, id, &local).as_deref() != Some(candidate.source_id())
        || (local.kind == "file" && Path::new(&local.label) != candidate.source_path())
        || (scope.kind == SourceKind::CursorCliAgentJsonl && local.kind != "file")
        || (scope.kind == SourceKind::OpenCodeSqliteV2
            && Path::new(&scope.root) != candidate.source_path())
    {
        return Ok(None);
    }
    Ok(Some(CaptureSessionBinding {
        agent: agent.into(),
        session_id: id.into(),
        incarnation: local.incarnation,
        locator_version: locator_version(&local, id),
        source_label: local.label,
    }))
}

/// Freeze local display evidence before the worker prepares a new capture.
/// Missing index evidence never prevents an otherwise authorized capture.
pub(super) fn capture_binding(
    store: &Store,
    policy: &Policy,
    selection: &Selection,
    candidate: &Candidate,
) -> Option<CaptureSessionBinding> {
    let scope = selection_scope(policy, selection)?;
    match indexed_binding(&store.lock(), &scope, candidate) {
        Ok(binding) => binding,
        Err(error) => {
            tracing::warn!(event = "cloud_session_capture_index_failed", kind = ?error.sqlite_error_code());
            None
        }
    }
}

/// Publish new bindings without making a reporting failure block capture.
pub(super) fn record_bindings<'a>(
    app: Option<&AppHandle>,
    store: &Store,
    policy: &Policy,
    page: impl Iterator<Item = &'a Selection>,
    current: &dyn Fn() -> bool,
) {
    match bind_page(store, policy, page, current) {
        Ok(true) => {
            if let Some(app) = app {
                notify(app);
            }
        }
        Ok(false) => {}
        Err(error) => {
            tracing::warn!(event = "cloud_session_binding_failed", kind = ?error.sqlite_error_code())
        }
    }
}

/// Bind a bounded discovery page before job deduplication can skip accepted sources.
/// A different local incarnation may never replace an existing binding for a receipt.
fn bind_page<'a>(
    store: &Store,
    policy: &Policy,
    page: impl Iterator<Item = &'a Selection>,
    current: &dyn Fn() -> bool,
) -> rusqlite::Result<bool> {
    if !current() {
        return Ok(false);
    }
    let mut connection = store.lock();
    let tx = connection.transaction()?;
    let mut changed = false;
    for selection in page {
        let candidate = &selection.candidate;
        let Some(scope) = selection_scope(policy, selection) else {
            continue;
        };
        let Some(binding) = indexed_binding(&tx, &scope, candidate)? else {
            continue;
        };
        if let Some(receipt) = source_record_in(
            &tx,
            &policy.account_id,
            &scope.destination,
            candidate.source_id(),
        )? && !receipt.is_ok_and(|source| {
            source.resource_origin == policy.resource_origin
                && source.observation_key.as_deref() == Some(&selection.observation)
        }) {
            continue;
        }
        changed |= tx.execute(
            "INSERT INTO cloud_session_binding
                (source_scope_id, source_id, agent, session_id, incarnation, source_label, locator_version)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7) ON CONFLICT DO NOTHING",
            params![scope.id, candidate.source_id(), binding.agent, binding.session_id,
                binding.incarnation, binding.source_label, binding.locator_version],
        )? > 0;
    }
    if !current() {
        return Ok(false);
    }
    tx.commit()?;
    Ok(changed)
}

fn read_scopes(db: &Connection, account: &auth::Session) -> rusqlite::Result<Vec<Scope>> {
    db.prepare_cached(
        "SELECT source_scope_id, destination_id, source_kind, root_path, 1
         FROM cloud_sync_service_scope WHERE account_id = ?1 AND resource_origin = ?2
         UNION ALL
         SELECT source_scope_id, destination_id, source_kind, root_path, 0
         FROM cloud_sync_scope WHERE account_id = ?1 AND EXISTS (
             SELECT 1 FROM cloud_sync_source AS source
             WHERE source.account_id = cloud_sync_scope.account_id
               AND source.destination_id = cloud_sync_scope.destination_id
               AND source.source_id GLOB cloud_sync_scope.source_scope_id || '/*'
         )",
    )?
    .query_map(params![account.user.id, account.resource], |row| {
        let kind: String = row.get(2)?;
        let kind = serde_json::from_str(&kind).map_err(|error| {
            rusqlite::Error::FromSqlConversionFailure(
                2,
                rusqlite::types::Type::Text,
                Box::new(error),
            )
        })?;
        Ok(Scope {
            id: row.get(0)?,
            destination: row.get(1)?,
            kind,
            root: row.get(3)?,
            service_bound: row.get(4)?,
        })
    })?
    .collect()
}

fn classify(
    db: &Connection,
    account: &auth::Session,
    scopes: &[Scope],
    teams: &TeamAccess,
    transfer: Option<&CaptureIdentity>,
    session: &SessionIdentity,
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
    if session
        .source_revision
        .as_ref()
        .is_some_and(|expected| expected != &local_source_revision(&local, &session.session_id))
    {
        status.copy = CopyStatus::Unknown;
        return Ok(status);
    }
    let version = locator_version(&local, &session.session_id);
    for scope in scopes {
        let Some(id) = source_key(scope, &session.agent, &session.session_id, &local) else {
            continue;
        };
        let personal = scope.destination == account.workspace.id;
        let receipt = source_record_in(db, &account.user.id, &scope.destination, &id)?;
        let active = transfer.filter(|capture| {
            capture.destination_id == scope.destination && capture.source_id == id
        });
        if receipt.is_none() && active.is_none() {
            continue;
        }
        let receipt = receipt.transpose();
        if receipt.as_ref().is_ok_and(|source| {
            source.as_ref().is_some_and(|state| {
                state.resource_origin.as_deref() == Some(&account.resource) && state.suppressed
            })
        }) {
            continue;
        }
        let bound: bool = db.query_row(
            "SELECT EXISTS(SELECT 1 FROM cloud_session_binding
             WHERE source_scope_id = ?1 AND source_id = ?2 AND agent = ?3
               AND session_id = ?4 AND incarnation = ?5 AND source_label = ?6 AND locator_version = ?7)",
            params![scope.id, id, session.agent, session.session_id, local.incarnation, local.label, version],
            |row| row.get(0),
        )?;
        let receipt_unverified = !receipt.as_ref().is_ok_and(|source| {
            source
                .as_ref()
                .is_none_or(|state| state.resource_origin.as_deref() == Some(&account.resource))
        });
        let has_fingerprint = receipt
            .ok()
            .flatten()
            .is_some_and(|state| state.fingerprint.is_some());
        let accepted = if scope.service_bound && !receipt_unverified && has_fingerprint {
            db.query_row(
                "SELECT EXISTS(
                    SELECT 1 FROM cloud_sync_job AS job
                    LEFT JOIN cloud_session_capture_binding AS capture USING (capture_id)
                    WHERE job.account_id = ?1 AND job.destination_id = ?2 AND job.source_id = ?3
                      AND CASE WHEN json_valid(job.record_json) THEN
                          json_extract(job.record_json, '$.state') = 'accepted'
                          AND json_extract(job.record_json, '$.issuer_origin') = ?4
                          AND json_extract(job.record_json, '$.resource_origin') = ?5
                      ELSE 0 END
                      AND CASE WHEN capture.capture_id IS NULL THEN ?6
                          ELSE capture.agent = ?7 AND capture.session_id = ?8
                            AND capture.incarnation = ?9 AND capture.source_label = ?10
                            AND capture.locator_version = ?11 END
                )",
                params![
                    account.user.id,
                    scope.destination,
                    id,
                    account.iss,
                    account.resource,
                    bound,
                    session.agent,
                    session.session_id,
                    local.incarnation,
                    local.label,
                    version
                ],
                |row| row.get(0),
            )?
        } else {
            false
        };
        let active_matches = if let Some(capture) = active {
            db.query_row(
                "SELECT agent = ?2 AND session_id = ?3 AND incarnation = ?4
                    AND source_label = ?5 AND locator_version = ?6
                 FROM cloud_session_capture_binding WHERE capture_id = ?1",
                params![
                    capture.capture_id,
                    session.agent,
                    session.session_id,
                    local.incarnation,
                    local.label,
                    version
                ],
                |row| row.get::<_, bool>(0),
            )
            .optional()?
            .unwrap_or(bound)
        } else {
            false
        };
        let verified_binding =
            scope.service_bound && !receipt_unverified && (bound || accepted || active_matches);
        status.workspace_check_required |= verified_binding && !personal;
        let access = if personal {
            Some(true)
        } else {
            teams.allows(&scope.destination)
        };
        if access == Some(false) {
            continue;
        }
        if !verified_binding || access.is_none() {
            status.workspace_check_pending |= verified_binding && access.is_none();
            if status.copy == CopyStatus::Local {
                status.copy = CopyStatus::Unknown;
            }
            continue;
        }
        let workspace = || {
            if personal {
                SessionWorkspace::Personal
            } else {
                SessionWorkspace::Team {
                    name: teams.display_name(&scope.destination).map(str::to_owned),
                }
            }
        };
        if active_matches && (personal || matches!(teams, TeamAccess::Current(_))) {
            status.uploading = true;
            status.upload_workspace = Some(workspace());
        }
        if accepted {
            status.copy = CopyStatus::Synced;
            status.synced_workspaces.push(workspace());
        } else if has_fingerprint && !active_matches && status.copy == CopyStatus::Local {
            status.copy = CopyStatus::Unknown;
        }
    }
    status.synced_workspaces.sort_unstable();
    status.synced_workspaces.dedup();
    Ok(status)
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
    let reads = app.state::<Controller>().reads.clone();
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
    let mut authority =
        SharedEngine::new(&controller.engine, generation).with_session_sync_app(app);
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
    let scopes = read_scopes(&store.lock(), &account)
        .map_err(|_| "Could not read Cloud source bindings.")?;
    let transfer = controller
        .sync
        .session_transfer
        .lock()
        .ok()
        .and_then(|slot| {
            slot.as_ref()
                .filter(|active| {
                    active.account_generation == generation
                        && active.content_generation
                            == controller.sync.generation.load(Ordering::Acquire)
                        && controller.sync.device_admission_open()
                        && active.identity.account_id == account.user.id
                        && active.resource == account.resource
                })
                .map(|active| active.identity.clone())
        });
    let classify_page = |teams: &TeamAccess| {
        let db = store.lock();
        sessions
            .iter()
            .map(|session| classify(&db, &account, &scopes, teams, transfer.as_ref(), session))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| "Could not read Cloud session status.")
    };
    let mut statuses = classify_page(&TeamAccess::Unchecked)?;
    if statuses.iter().any(|status| status.workspace_check_pending) {
        let teams = read_workspaces(
            &controller,
            &store,
            &mut authority,
            &account,
            live,
            &current,
        )?;
        statuses = classify_page(&teams)?;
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
    let cache = &controller.sync.session_workspaces;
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
            &controller.sync.session_workspace_timeout,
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
        Err(auth::Failure::Offline | auth::Failure::OfflineBeforeSend) => {
            let ids = cached()
                .map(Ok)
                .unwrap_or_else(|| saved_workspaces(store, principal))
                .map_err(|_| "Could not read saved Cloud workspace access.")?;
            Ok(TeamAccess::Saved(ids))
        }
        Err(_) => Ok(TeamAccess::Unchecked),
    }
}
