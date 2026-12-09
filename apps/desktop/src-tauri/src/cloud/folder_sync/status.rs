//! Bind worker activity and durable upload counts to the current editor revision.

use super::{Access, Availability, Binding, Host, account_access, lock_reviewed_account};
use antiburn_cloud_sync::{
    policy::{BytesLeft, CoverageGap, PolicyOwner, PolicySnapshot, PolicyStore, SyncProgress},
    queue::{Queue, Service},
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use std::{collections::BTreeSet, sync::atomic::Ordering};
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

/// One request for the current approval revision. A finished request keeps the
/// counts and coverage from its own pass even after a background pass starts.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Check {
    id: u64,
    phase: CheckPhase,
    accepted_at: i64,
    started_at: Option<i64>,
    finished_at: Option<i64>,
    result: Option<CheckResult>,
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct CheckResult {
    coverage_pending: bool,
    coverage_gaps: BTreeSet<CoverageGap>,
    uploads_left: usize,
}

impl From<SyncProgress> for CheckResult {
    fn from(progress: SyncProgress) -> Self {
        Self {
            coverage_pending: progress.coverage.discovering,
            coverage_gaps: progress.coverage.gaps,
            uploads_left: progress.uploads_left,
        }
    }
}

#[derive(Clone, Copy)]
struct ScanResult {
    finished_at: i64,
    /// A successful pass can still leave gaps in coverage.
    succeeded: bool,
}

#[derive(Default)]
pub(super) struct Checks {
    last_id: u64,
    check: Option<(Scope, Check)>,
    scanning: Option<Scope>,
    last_scan: Option<(Scope, ScanResult)>,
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
                result: None,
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

    fn finish(
        &mut self,
        scope: Scope,
        id: Option<u64>,
        success: bool,
        result: Option<CheckResult>,
    ) {
        self.scanning = None;
        let finished_at = super::super::now();
        if let Some((current, check)) = &mut self.check
            && *current == scope
            && Some(check.id) == id
        {
            check.phase = if result.is_some() {
                CheckPhase::Finished
            } else {
                CheckPhase::Failed
            };
            check.finished_at = Some(finished_at);
            check.result = result;
        }
        self.last_scan = Some((
            scope,
            ScanResult {
                finished_at,
                succeeded: success,
            },
        ));
    }

    fn last_scan_for(&self, scope: &Scope) -> Option<ScanResult> {
        self.last_scan
            .as_ref()
            .filter(|(current, _)| current == scope)
            .map(|(_, result)| *result)
    }

    fn reset(&mut self) {
        let finished_at = super::super::now();
        if let Some(scope) = self.scanning.take() {
            self.last_scan = Some((
                scope,
                ScanResult {
                    finished_at,
                    succeeded: false,
                },
            ));
        }
        if let Some((_, check)) = &mut self.check
            && matches!(check.phase, CheckPhase::Running | CheckPhase::Requested)
        {
            check.phase = CheckPhase::Failed;
            check.finished_at = Some(finished_at);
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

/// Finish only the request ID accepted by this pass. Read its result before
/// the worker can start another pass.
pub(super) async fn finish(
    host: &Host,
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    revision: i64,
    id: Option<u64>,
    success: bool,
) {
    let result = if success && id.is_some() {
        let cached = host.editor_access().cached(account);
        let owner = account.owner.clone();
        queue
            .read(move |tx| {
                anyhow::ensure!(saved_revision(tx, &owner)? == revision);
                anyhow::ensure!(!Queue::paused_in(tx, &owner)?);
                let policy = PolicyStore::load(tx, &owner)?;
                Ok::<_, anyhow::Error>(CheckResult::from(progress_with_access(
                    tx,
                    &owner,
                    &policy,
                    cached.as_ref(),
                )?))
            })
            .await
            .ok()
    } else {
        None
    };
    checks(host).finish(Scope::new(account, revision), id, success, result);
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

/// Add a known workspace access gap without treating an unchecked list as a
/// denial. Use the same queue snapshot for approvals, counts, and coverage.
fn progress_with_access(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    policy: &PolicySnapshot,
    cached_access: Option<&Access>,
) -> anyhow::Result<SyncProgress> {
    let mut progress = Queue::policy_progress_in(tx, owner)?;
    if cached_access.is_some_and(|access| {
        access.has_destination_gap(policy.approvals.iter().map(|approval| &approval.workspace))
    }) {
        progress.coverage.gaps.insert(CoverageGap::WorkspaceAccess);
    }
    Ok(progress)
}

/// Current upload state and coverage for the account and saved folder choices.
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
    coverage_pending: bool,
    coverage_gaps: BTreeSet<CoverageGap>,
    discovering: bool,
    preparing_sessions: usize,
    uploading_sessions: usize,
    last_checked_at: Option<i64>,
    check: Option<Check>,
    sessions_left: usize,
    uploads_left: usize,
    awaiting_confirmation: u64,
    retrying: u64,
    bytes_left: Option<u64>,
    minimum_bytes_left: Option<u64>,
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
    let generation = account.generation;
    let handle = app.clone();
    let snapshot = host
        .queue()
        .await?
        .read(move |tx| {
            let controller = handle.state::<Controller>();
            let host = &controller.folder_sync;
            let owner = &account.owner;
            let (revision, scanning, last_scan, check) = {
                // A finished pass can have committed new coverage after an
                // older read began. Sample the phase with the SQLite snapshot.
                let worker = checks(host);
                let revision = saved_revision(tx, owner)?;
                let scope = Scope::new(&account, revision);
                let scanning = worker.scanning.as_ref() == Some(&scope);
                let check = worker
                    .check
                    .as_ref()
                    .filter(|(current, _)| *current == scope)
                    .map(|(_, check)| check.clone());
                (revision, scanning, worker.last_scan_for(&scope), check)
            };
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
            let policy = PolicyStore::load(tx, owner)?;
            let progress = progress_with_access(tx, owner, &policy, editor_access.as_ref())?;
            let transfers = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            let (preparing_sessions, uploading_sessions) =
                active_session_counts(tx, owner, active)?;
            let worker_ready = host.ready.load(Ordering::Acquire);
            let paused = Queue::paused_in(tx, owner)?;
            let routing = progress.routing_pending
                && last_scan.is_none_or(|scan| scan.succeeded)
                && !progress
                    .coverage
                    .gaps
                    .contains(&CoverageGap::WorkspaceAccess)
                && !progress
                    .coverage
                    .gaps
                    .contains(&CoverageGap::StorageUnavailable);
            let discovering = worker_ready && !paused && (scanning || routing);
            let coverage_complete = worker_ready
                && !scanning
                && last_scan.is_some_and(|scan| scan.succeeded)
                && progress.coverage.is_complete();
            let (bytes_left, minimum_bytes_left) = match progress.bytes_left {
                BytesLeft::Exact(bytes) if coverage_complete => (Some(bytes), None),
                BytesLeft::Exact(bytes) | BytesLeft::Measured(bytes) if bytes > 0 => {
                    (None, Some(bytes))
                }
                _ => (None, None),
            };
            Ok::<_, anyhow::Error>(UploadStatus {
                sequence,
                saved_revision: revision,
                has_approvals: !policy.approvals.is_empty(),
                paused,
                worker_ready,
                device_access: account.availability != Availability::DeviceAccess,
                coverage_complete,
                coverage_pending: progress.coverage.discovering,
                coverage_gaps: progress.coverage.gaps,
                discovering,
                preparing_sessions,
                uploading_sessions,
                last_checked_at: last_scan.map(|scan| scan.finished_at),
                check,
                sessions_left: progress.sessions_left,
                uploads_left: progress.uploads_left,
                awaiting_confirmation: transfers.awaiting_confirmation,
                retrying: transfers.retrying,
                bytes_left,
                minimum_bytes_left,
                onboarding_complete: account.grant.draft_screen(tx)? == super::Screen::Complete,
            })
        })
        .await
        .map_err(|_| "Could not check upload status.")?;
    if controller.account_generation.load(Ordering::Acquire) != generation {
        return Err("Cloud account changed.".into());
    }
    Ok(snapshot)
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

/// Count each source once per stage. Ignore activity for deliveries no longer owed.
/// Uploading activity starts only when the transport starts a part body.
fn active_session_counts(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    active: Vec<(String, UploadStage)>,
) -> rusqlite::Result<(usize, usize)> {
    if active.is_empty() {
        return Ok((0, 0));
    }
    let mut source = tx.prepare_cached(
        "SELECT source_id FROM sync_deliveries
         WHERE capture_id = ?1 AND issuer = ?2 AND resource = ?3 AND account_id = ?4
           AND state IN ('selected', 'frozen')",
    )?;
    let mut preparing = BTreeSet::<String>::new();
    let mut uploading = BTreeSet::<String>::new();
    for (capture_id, stage) in active {
        let source_id = source
            .query_row(
                params![capture_id, owner.issuer, owner.resource, owner.account_id],
                |row| row.get(0),
            )
            .optional()?;
        if let Some(source_id) = source_id {
            match stage {
                UploadStage::Preparing => preparing.insert(source_id),
                UploadStage::Uploading => uploading.insert(source_id),
            };
        }
    }
    Ok((preparing.len(), uploading.len()))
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
#[path = "tests/status_integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn scope() -> Scope {
        Scope {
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
        }
    }

    #[test]
    fn a_manual_check_waits_for_the_next_pass_and_coalesces_by_revision() {
        let scope = scope();
        let mut checks = Checks::default();
        let old_pass = checks.start(scope.clone());
        let id = checks.request(scope.clone());
        assert_eq!(checks.request(scope.clone()), id);
        checks.finish(scope.clone(), old_pass, true, None);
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
        checks.finish(scope, next, true, None);
        assert!(checks.check.as_ref().unwrap().1.phase == CheckPhase::Requested);
        let next = checks.start(replacement.clone());
        checks.finish(
            replacement.clone(),
            next,
            true,
            Some(CheckResult {
                coverage_pending: true,
                coverage_gaps: [CoverageGap::UnknownActivity].into(),
                uploads_left: 1,
            }),
        );
        checks.start(replacement.clone());
        checks.finish(replacement, None, true, None);
        let check = checks.check.unwrap().1;
        assert!(check.phase == CheckPhase::Finished);
        let result = check.result.unwrap();
        assert!(result.coverage_pending);
        assert!(result.coverage_gaps.contains(&CoverageGap::UnknownActivity));
        assert_eq!(result.uploads_left, 1);
    }

    #[test]
    fn a_failed_or_interrupted_scan_replaces_the_previous_success() {
        let scope = scope();
        let mut checks = Checks::default();
        assert!(checks.last_scan_for(&scope).is_none());

        checks.start(scope.clone());
        checks.finish(scope.clone(), None, true, None);
        assert!(checks.last_scan_for(&scope).unwrap().succeeded);

        let next_revision = Scope {
            revision: 2,
            ..scope.clone()
        };
        assert!(checks.last_scan_for(&next_revision).is_none());

        checks.start(scope.clone());
        checks.finish(scope.clone(), None, false, None);
        assert!(!checks.last_scan_for(&scope).unwrap().succeeded);

        checks.start(scope.clone());
        checks.finish(scope.clone(), None, true, None);
        assert!(checks.last_scan_for(&scope).unwrap().succeeded);

        checks.start(scope.clone());
        checks.reset();
        assert!(!checks.last_scan_for(&scope).unwrap().succeeded);
        assert!(checks.scanning.is_none());
    }
}
