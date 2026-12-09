//! Account-scoped Cloud status for indexed desktop sessions.

use super::{Controller, Policy, Selection, Status, auth, ensure_cloud_setup};
use crate::cloud::engine::{RequestAuthority, SharedEngine};
use crate::store::{
    Store,
    cloud_capture::{SourceKind, sync::source_record_in},
    native_tool_results::source_delivery::opencode_v2::OpenCodeV2AdmittedSource,
    selected_source::opencode_v2_source_label,
};
use antiburn_cloud_capture::CaptureIdentity;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use std::{path::Path, sync::atomic::Ordering};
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

/// Reuse a successful workspace read across adjacent renderer batches.
pub(super) struct WorkspaceEvidence {
    generation: u64,
    principal: auth::Session,
    checked_at: Instant,
    workspaces: Vec<auth::EligibleWorkspace>,
}

impl WorkspaceEvidence {
    fn for_grant(
        &self,
        generation: u64,
        principal: &auth::Session,
        now: Instant,
    ) -> Option<&[auth::EligibleWorkspace]> {
        (self.generation == generation
            && self.principal.same_grant(principal)
            && now.duration_since(self.checked_at) < WORKSPACE_EVIDENCE_TTL)
            .then_some(self.workspaces.as_slice())
    }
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

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionIdentity {
    agent: String,
    session_id: String,
    wsl_distro: Option<String>,
    remote_host_id: Option<String>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
enum CopyStatus {
    Local,
    Synced,
    Unknown,
}

/// Copy status and active work can refer to different versions of one source.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SessionStatus {
    copy: CopyStatus,
    uploading: bool,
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
        let Some(root) = policy
            .roots
            .iter()
            .find(|root| root.source_scope_id == selection.scope)
        else {
            continue;
        };
        let scope = Scope {
            id: selection.scope.clone(),
            destination: policy.destination_id.clone(),
            kind: root.source_kind,
            root: root.path.clone(),
            service_bound: true,
        };
        let agent = scope.kind.upload_names().0;
        let child = candidate.native_agent_id().map(|id| format!("agent-{id}"));
        let id = child
            .as_deref()
            .unwrap_or_else(|| candidate.native_session_id());
        let Some(local) = local_source(&tx, agent, id)? else {
            continue;
        };
        if source_key(&scope, agent, id, &local).as_deref() != Some(candidate.source_id())
            || (local.kind == "file" && Path::new(&local.label) != candidate.source_path())
            || (scope.kind == SourceKind::CursorCliAgentJsonl && local.kind != "file")
            || (scope.kind == SourceKind::OpenCodeSqliteV2
                && Path::new(&scope.root) != candidate.source_path())
        {
            continue;
        }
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
            params![scope.id, candidate.source_id(), agent, id, local.incarnation, local.label,
                locator_version(&local, id)],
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
    teams: Option<&[auth::EligibleWorkspace]>,
    transfer: Option<&CaptureIdentity>,
    session: &SessionIdentity,
) -> rusqlite::Result<SessionStatus> {
    let mut status = SessionStatus {
        copy: CopyStatus::Local,
        uploading: false,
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
    for scope in scopes {
        let Some(id) = source_key(scope, &session.agent, &session.session_id, &local) else {
            continue;
        };
        let personal = scope.destination == account.workspace.id;
        let receipt = source_record_in(db, &account.user.id, &scope.destination, &id)?;
        let is_transferring = transfer.is_some_and(|capture| {
            capture.destination_id == scope.destination && capture.source_id == id
        });
        if receipt.is_none() && !is_transferring {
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
            params![scope.id, id, session.agent, session.session_id, local.incarnation, local.label,
                locator_version(&local, &session.session_id)],
            |row| row.get(0),
        )?;
        let receipt_unverified = !receipt.as_ref().is_ok_and(|source| {
            source
                .as_ref()
                .is_none_or(|state| state.resource_origin.as_deref() == Some(&account.resource))
        });
        let verified_binding = scope.service_bound && bound && !receipt_unverified;
        status.workspace_check_required |= verified_binding && !personal;
        if !personal
            && teams.is_some_and(|workspaces| {
                !workspaces.iter().any(|workspace| {
                    workspace.workspace.id == scope.destination
                        && workspace.workspace.kind == auth::WorkspaceKind::Team
                        && workspace.membership_generation.is_some()
                })
            })
        {
            continue;
        }
        if !verified_binding || (!personal && teams.is_none()) {
            status.workspace_check_pending |= verified_binding && !personal && teams.is_none();
            if status.copy == CopyStatus::Local {
                status.copy = CopyStatus::Unknown;
            }
            continue;
        }
        status.uploading |= is_transferring;
        if receipt
            .ok()
            .flatten()
            .is_some_and(|state| state.fingerprint.is_some())
        {
            let accepted: bool = db.query_row(
                "SELECT EXISTS(SELECT 1 FROM cloud_sync_job
                 WHERE account_id = ?1 AND destination_id = ?2 AND source_id = ?3
                   AND json_valid(record_json)
                   AND json_extract(record_json, '$.state') = 'accepted'
                   AND json_extract(record_json, '$.issuer_origin') = ?4
                   AND json_extract(record_json, '$.resource_origin') = ?5)",
                params![
                    account.user.id,
                    scope.destination,
                    id,
                    account.iss,
                    account.resource
                ],
                |row| row.get(0),
            )?;
            if accepted {
                status.copy = CopyStatus::Synced;
            } else if status.copy == CopyStatus::Local {
                status.copy = CopyStatus::Unknown;
            }
        }
    }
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
        || sessions
            .iter()
            .any(|session| session.agent.len() > 128 || session.session_id.len() > 512)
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
    let mut authority = SharedEngine::new(&controller.engine, generation);
    let account = authority
        .with_engine(|engine| {
            (current() && engine.generation == generation && engine.status == AuthStatus::SignedIn)
                .then(|| engine.session().cloned())
                .flatten()
        })
        .map_err(|_| "Cloud is unavailable.")?;
    let Some(account) = account else {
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
    let classify_page = |teams: Option<&[auth::EligibleWorkspace]>| {
        let db = store.lock();
        sessions
            .iter()
            .map(|session| classify(&db, &account, &scopes, teams, transfer.as_ref(), session))
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|_| "Could not read Cloud session status.")
    };
    let mut statuses = classify_page(None)?;
    if statuses.iter().any(|status| status.workspace_check_pending)
        && let Some(teams) = read_workspaces(&controller, &mut authority, &account, &current)
    {
        statuses = classify_page(Some(&teams))?;
    }
    authority
        .with_engine(|engine| {
            (current()
                && engine.generation == generation
                && engine.status == AuthStatus::SignedIn
                && engine
                    .session()
                    .is_some_and(|session| session.same_grant(&account)))
            .then_some(statuses)
        })
        .map_err(|_| "Cloud is unavailable.".into())
}

/// Keep Team evidence within the account fence. A failed read leaves no
/// reusable workspace proof, so the next request can retry.
fn read_workspaces(
    controller: &Controller,
    authority: &mut SharedEngine<'_>,
    principal: &auth::Session,
    current: &dyn Fn() -> bool,
) -> Option<Vec<auth::EligibleWorkspace>> {
    let generation = authority.expected_generation();
    if let Some(workspaces) = controller
        .sync
        .session_workspaces
        .lock()
        .ok()?
        .as_ref()
        .and_then(|cached| cached.for_grant(generation, principal, Instant::now()))
    {
        return Some(workspaces.to_vec());
    }
    let workspaces = authority
        .eligible_workspaces(
            &crate::cloud::DestinationBinding {
                account_id: principal.user.id.clone(),
                destination_id: principal.workspace.id.clone(),
            },
            current,
        )
        .ok()?;
    if !current() {
        return None;
    }
    *controller.sync.session_workspaces.lock().ok()? = Some(WorkspaceEvidence {
        generation,
        principal: principal.clone(),
        checked_at: Instant::now(),
        workspaces: workspaces.clone(),
    });
    Some(workspaces)
}
