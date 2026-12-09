//! Bind worker activity and durable upload counts to the current editor revision.

use super::{Access, Availability, Binding, Host, account_access, lock_reviewed_account};
use antiburn_cloud_sync::{
    policy::{BytesLeft, PolicyOwner, PolicyStore},
    queue::{Queue, Service},
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Emitter, Manager};

pub(super) const EVENT: &str = "cloud:folder-sync-status-changed";

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Scope {
    owner: PolicyOwner,
    grant: Binding,
    generation: u64,
    revision: i64,
}

impl Scope {
    fn new(account: &Access, revision: i64) -> Self {
        Self {
            owner: account.owner.clone(),
            grant: account.grant.clone(),
            generation: account.generation,
            revision,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum CheckPhase {
    Requested,
    Running,
    Finished,
    Failed,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Check {
    id: u64,
    phase: CheckPhase,
    accepted_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
}

#[derive(Default)]
pub(super) struct Checks {
    last_id: u64,
    check: Option<(Scope, Check)>,
    scanning: Option<Scope>,
    last_scan: Option<(Scope, i64)>,
}

impl Checks {
    fn request(&mut self, scope: Scope) -> u64 {
        if let Some((current, check)) = &self.check
            && *current == scope
            && matches!(check.phase, CheckPhase::Requested | CheckPhase::Running)
        {
            return check.id;
        }
        self.last_id += 1;
        self.check = Some((
            scope,
            Check {
                id: self.last_id,
                phase: CheckPhase::Requested,
                accepted_at: super::super::now(),
                started_at: None,
                finished_at: None,
            },
        ));
        self.last_id
    }

    fn start(&mut self, scope: Scope) -> Option<u64> {
        self.scanning = Some(scope.clone());
        let (current, check) = self.check.as_mut()?;
        if *current != scope || check.phase != CheckPhase::Requested {
            return None;
        }
        check.phase = CheckPhase::Running;
        check.started_at = Some(super::super::now());
        Some(check.id)
    }

    fn finish(&mut self, scope: Scope, id: Option<u64>, success: bool) {
        self.scanning = None;
        let finished_at = super::super::now();
        if success {
            self.last_scan = Some((scope.clone(), finished_at));
        }
        if let Some((current, check)) = &mut self.check
            && *current == scope
            && Some(check.id) == id
        {
            check.phase = if success {
                CheckPhase::Finished
            } else {
                CheckPhase::Failed
            };
            check.finished_at = Some(finished_at);
        }
    }

    fn reset(&mut self) {
        self.scanning = None;
        if let Some((_, check)) = &mut self.check
            && matches!(check.phase, CheckPhase::Running | CheckPhase::Requested)
        {
            check.phase = CheckPhase::Failed;
            check.finished_at = Some(super::super::now());
        }
    }
}

fn checks(host: &Host) -> std::sync::MutexGuard<'_, Checks> {
    host.checks
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

/// Report a worker pass only after it opens a current policy snapshot. A
/// request received after this point waits for the next pass.
pub(super) fn start(host: &Host, app: &AppHandle, account: &Access, revision: i64) -> Option<u64> {
    let id = checks(host).start(Scope::new(account, revision));
    notify(app);
    id
}

/// Finish only the request ID accepted by this pass.
pub(super) fn finish(
    host: &Host,
    app: &AppHandle,
    account: &Access,
    revision: i64,
    id: Option<u64>,
    success: bool,
) {
    checks(host).finish(Scope::new(account, revision), id, success);
    notify(app);
}

pub(super) fn reset(host: &Host, app: &AppHandle) {
    checks(host).reset();
    notify(app);
}

pub(super) fn notify(app: &AppHandle) {
    let _ = app.emit(EVENT, ());
}

/// Read the saved revision without returning the editor's paths or choices.
pub(super) fn saved_revision(tx: &Transaction<'_>, owner: &PolicyOwner) -> anyhow::Result<i64> {
    Ok(tx
        .query_row(
            "SELECT json_extract(json, '$.revision') FROM cloud_folder_editor WHERE owner = ?1",
            [serde_json::to_string(owner)?],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UploadStatus {
    sequence: u64,
    saved_revision: i64,
    has_approvals: bool,
    paused: bool,
    worker_ready: bool,
    device_access: bool,
    coverage_complete: bool,
    discovering: bool,
    uploading: bool,
    preparing: bool,
    last_checked_at: Option<i64>,
    check: Option<Check>,
    sessions_left: usize,
    uploads_left: usize,
    awaiting_confirmation: u64,
    retrying: u64,
    bytes_left: Option<u64>,
    onboarding_complete: bool,
}

/// Read only current account authority, the queue, and worker activity.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_status(
    app: AppHandle,
    binding: Binding,
) -> Result<UploadStatus, String> {
    use super::super::Controller;

    let controller = app.state::<Controller>();
    let host = &controller.folder_sync;
    let sequence = host.status_sequence.fetch_add(1, Ordering::AcqRel) + 1;
    let account = account_access(&app, binding).await?;
    let editor_access = host.editor_access().cached(&account);
    let owner = account.owner.clone();
    let grant = account.grant.clone();
    let service = Service {
        issuer: owner.issuer.clone(),
        resource: owner.resource.clone(),
    };
    let active: Vec<_> = host
        .uploads
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .values()
        .filter(|upload| {
            upload.generation == account.generation
                && upload.service == service
                && upload.account_id == owner.account_id
        })
        .map(|upload| (upload.capture_id.clone(), upload.stage))
        .collect();
    let (
        revision,
        has_approvals,
        paused,
        progress,
        transfers,
        destination_gap,
        onboarding_complete,
        uploading,
        preparing,
    ) = host
        .queue()
        .await?
        .read(move |tx| {
            let revision = saved_revision(tx, &owner)?;
            let policy = PolicyStore::load(tx, &owner)?;
            let destination_gap = editor_access.as_ref().is_some_and(|access| {
                access.has_destination_gap(policy.approvals.iter().map(|entry| &entry.workspace))
            });
            let progress = Queue::policy_progress_in(tx, &owner)?;
            let transfers = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            let mut uploading = false;
            let mut preparing = false;
            for (capture_id, stage) in active {
                let owed: bool = tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM sync_deliveries
                     WHERE capture_id = ?1 AND issuer = ?2 AND resource = ?3 AND account_id = ?4
                       AND state IN ('selected', 'frozen'))",
                    params![capture_id, owner.issuer, owner.resource, owner.account_id],
                    |row| row.get(0),
                )?;
                if owed {
                    match stage {
                        UploadStage::Preparing => preparing = true,
                        UploadStage::Uploading => uploading = true,
                    }
                }
            }
            Ok::<_, anyhow::Error>((
                revision,
                !policy.approvals.is_empty(),
                Queue::paused_in(tx, &owner)?,
                progress,
                transfers,
                destination_gap,
                grant.draft_screen(tx)? == super::Screen::Complete,
                uploading,
                preparing,
            ))
        })
        .await
        .map_err(|_| "Could not check upload status.")?;
    if controller.account_generation.load(Ordering::Acquire) != account.generation {
        return Err("Cloud account changed.".into());
    }
    let scope = Scope::new(&account, revision);
    let worker = checks(host);
    Ok(UploadStatus {
        sequence,
        saved_revision: revision,
        has_approvals,
        paused,
        worker_ready: host.ready.load(Ordering::Acquire),
        device_access: account.availability != Availability::DeviceAccess,
        coverage_complete: progress.coverage.is_complete() && !destination_gap,
        discovering: worker.scanning.as_ref() == Some(&scope),
        uploading,
        preparing,
        last_checked_at: worker
            .last_scan
            .as_ref()
            .filter(|(current, _)| *current == scope)
            .map(|(_, finished_at)| *finished_at),
        check: worker
            .check
            .as_ref()
            .filter(|(current, _)| *current == scope)
            .map(|(_, check)| *check),
        sessions_left: progress.sessions_left,
        uploads_left: progress.uploads_left,
        awaiting_confirmation: transfers.awaiting_confirmation,
        retrying: transfers.retrying,
        bytes_left: match progress.bytes_left {
            BytesLeft::Exact(bytes) if !destination_gap => Some(bytes),
            _ => None,
        },
        onboarding_complete,
    })
}

/// Save pause without waiting for Cloud, catalog access, or discovery.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_set_paused(
    app: AppHandle,
    binding: Binding,
    revision: i64,
    paused: bool,
) -> Result<(), String> {
    let account = account_access(&app, binding).await?;
    let host = &app.state::<super::Controller>().folder_sync;
    let admission = lock_reviewed_account(&app, &account).await?;
    let admission = host
        .queue()
        .await?
        .write(move |tx| {
            anyhow::ensure!(saved_revision(tx, &account.owner)? == revision);
            Queue::set_paused_in(tx, &account.owner, paused)?;
            Ok::<_, anyhow::Error>(admission)
        })
        .await
        .map_err(|_| "Could not save the device upload setting.")?;
    drop(admission);
    host.wake.notify_one();
    notify(&app);
    Ok(())
}

/// Accept a manual check for this saved approval revision. The worker
/// acknowledges the same ID when it starts, regardless of any older pass.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_now(
    app: AppHandle,
    binding: Binding,
    revision: i64,
) -> Result<u64, String> {
    let account = account_access(&app, binding).await?;
    let host = &app.state::<super::Controller>().folder_sync;
    if account.availability == Availability::DeviceAccess || !host.ready.load(Ordering::Acquire) {
        return Err("Cloud sync is unavailable.".into());
    }
    let handle = app.clone();
    let id = host
        .queue()
        .await?
        .read(move |tx| {
            let controller = handle.state::<super::Controller>();
            // The queue has already admitted this read. Do not hold account
            // admission while waiting behind another queue operation.
            let _admission = controller.account_admission.try_lock()?;
            anyhow::ensure!(
                controller.account_generation.load(Ordering::Acquire) == account.generation
            );
            anyhow::ensure!(
                saved_revision(tx, &account.owner)? == revision
                    && !Queue::paused_in(tx, &account.owner)?
                    && !PolicyStore::load(tx, &account.owner)?.approvals.is_empty()
            );
            Ok::<_, anyhow::Error>(
                checks(&controller.folder_sync).request(Scope::new(&account, revision)),
            )
        })
        .await
        .map_err(|_| "Could not start a sync check. Try again.")?;
    host.wake.notify_one();
    notify(&app);
    Ok(id)
}

/// The worker reports preparation and body sending as separate actions.
#[derive(Clone, Copy)]
pub(super) enum UploadStage {
    Preparing,
    Uploading,
}

pub(super) struct ActiveUpload {
    pub generation: u64,
    pub service: Service,
    pub account_id: String,
    pub capture_id: String,
    pub stage: UploadStage,
}

/// Hold activity only while the worker prepares a capture or sends a PUT body.
pub(super) struct UploadActivity {
    app: AppHandle,
    key: u64,
}

impl UploadActivity {
    pub(super) fn start(app: &AppHandle, upload: ActiveUpload) -> Self {
        let host = &app.state::<super::Controller>().folder_sync;
        let key = host.status_sequence.fetch_add(1, Ordering::AcqRel) + 1;
        host.uploads
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .insert(key, upload);
        notify(app);
        Self {
            app: app.clone(),
            key,
        }
    }
}

impl Drop for UploadActivity {
    fn drop(&mut self) {
        self.app
            .state::<super::Controller>()
            .folder_sync
            .uploads
            .lock()
            .unwrap_or_else(|error| error.into_inner())
            .remove(&self.key);
        notify(&self.app);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_manual_check_waits_for_the_next_pass_and_coalesces_by_revision() {
        let scope = Scope {
            owner: PolicyOwner {
                resource: "https://cloud.example.test".into(),
                issuer: "https://cloud.example.test".into(),
                account_id: "account".into(),
            },
            grant: Binding {
                account_id: "account".into(),
                destination_id: "personal".into(),
                grant_id: "grant".into(),
                grant_expires_at: 1,
            },
            generation: 1,
            revision: 1,
        };
        let mut checks = Checks::default();
        let old_pass = checks.start(scope.clone());
        let id = checks.request(scope.clone());
        assert_eq!(checks.request(scope.clone()), id);
        checks.finish(scope.clone(), old_pass, true);
        assert!(checks.check.as_ref().unwrap().1.phase == CheckPhase::Requested);
        let next = checks.start(scope.clone());
        assert_eq!(next, Some(id));
        assert!(checks.check.as_ref().unwrap().1.phase == CheckPhase::Running);

        let replacement = Scope {
            revision: 2,
            ..scope.clone()
        };
        let replacement_id = checks.request(replacement.clone());
        assert_ne!(replacement_id, id);
        checks.finish(scope, next, true);
        assert!(checks.check.as_ref().unwrap().1.phase == CheckPhase::Requested);
        let next = checks.start(replacement.clone());
        checks.finish(replacement, next, true);
        assert!(checks.check.unwrap().1.phase == CheckPhase::Finished);
    }
}
