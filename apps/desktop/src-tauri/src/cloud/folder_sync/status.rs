//! Bind worker activity and durable upload counts to the current editor revision.

use super::{
    Access, Availability, Binding, CAPTURE_SUPPORTED, Host, account_access, lock_reviewed_account,
};
use antiburn_cloud_sync::{
    policy::{BytesLeft, CoverageGap, PolicyOwner, PolicyStore, SyncProgress, Workspace},
    queue::{AcceptedSource, Delivery, Queue, Service},
    runtime::{DeliveryActivity, SyncObserver},
};
use rusqlite::{OptionalExtension, Transaction, params};
use serde::Serialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::atomic::Ordering,
};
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

    fn delivery_scope(&self) -> DeliveryScope {
        DeliveryScope {
            owner: self.owner.clone(),
            generation: self.generation,
            revision: self.revision,
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct DeliveryScope {
    owner: PolicyOwner,
    /// The controller changes this generation when the grant changes.
    generation: u64,
    revision: i64,
}

impl DeliveryScope {
    fn same_account(&self, scope: &Scope) -> bool {
        self.generation == scope.generation && self.owner == scope.owner
    }
}

#[derive(Default)]
struct Completions {
    scope: Option<DeliveryScope>,
    pending: BTreeMap<String, AcceptedSource>,
    new_uploads: BTreeSet<String>,
    uploaded: BTreeSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub(super) enum CheckPhase {
    Requested,
    Running,
    Finished,
    Failed,
    Cancelled,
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
    sessions_left: usize,
}

impl From<SyncProgress> for CheckResult {
    fn from(progress: SyncProgress) -> Self {
        Self {
            coverage_pending: progress.coverage.discovering,
            coverage_gaps: progress.coverage.gaps,
            sessions_left: progress.sessions_left,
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
    deliveries: BTreeMap<u64, (DeliveryScope, bool)>,
    completions: Completions,
    next_batch: Option<DeliveryScope>,
    pause_epoch: u64,
}

impl Checks {
    fn pending(&self) -> Option<(Scope, u64)> {
        let (scope, check) = self.check.as_ref()?;
        (check.phase == CheckPhase::Requested).then(|| (scope.clone(), check.id))
    }

    fn fail_pending(&mut self, expected: &(Scope, u64)) -> bool {
        if self.pending().as_ref() != Some(expected) {
            return false;
        }
        self.reset();
        true
    }

    fn syncing(&self, scope: &Scope) -> bool {
        self.scanning
            .as_ref()
            .is_some_and(|scan| scan.generation == scope.generation && scan.owner == scope.owner)
            || self
                .deliveries
                .values()
                .any(|(delivery, _)| delivery.same_account(scope))
            || self.check.as_ref().is_some_and(|(current, check)| {
                *current == *scope
                    && matches!(check.phase, CheckPhase::Requested | CheckPhase::Running)
            })
    }

    fn request(&mut self, scope: Scope, routing: bool) -> Option<u64> {
        if routing || self.syncing(&scope) {
            return None;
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
        Some(self.last_id)
    }

    fn start(&mut self, scope: Scope, no_owed_work: bool) -> Option<u64> {
        let completions = &mut self.completions;
        if no_owed_work
            && completions.pending.is_empty()
            && !self
                .deliveries
                .values()
                .any(|(delivery, _)| delivery.same_account(&scope))
        {
            // Keep the previous count until the worker finds real work again.
            self.next_batch = Some(scope.delivery_scope());
        }
        self.scanning = Some(scope.clone());
        let (current, check) = self.check.as_mut()?;
        if *current != scope || check.phase != CheckPhase::Requested {
            return None;
        }
        check.phase = CheckPhase::Running;
        check.started_at = Some(super::super::now());
        Some(check.id)
    }

    fn claim(&mut self, id: u64, scope: DeliveryScope, preparing: bool) {
        let completions = &mut self.completions;
        if self.next_batch.as_ref() == Some(&scope) {
            self.next_batch = None;
            *completions = Completions {
                scope: Some(scope.clone()),
                ..Completions::default()
            };
        }
        self.deliveries.insert(id, (scope, preparing));
    }

    fn pause_changed(&mut self, scope: &Scope) {
        self.pause_epoch += 1;
        self.completions.pending.clear();
        if let Some((current, check)) = &mut self.check
            && current == scope
            && check.phase == CheckPhase::Requested
        {
            check.phase = CheckPhase::Cancelled;
            check.finished_at = Some(super::super::now());
        }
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

    /// Count fresh receipts once all routes found for their source are settled.
    /// Unrelated discovery does not change the proof in this queue snapshot.
    fn publish_completions_in(
        &mut self,
        tx: &Transaction<'_>,
        generation: u64,
    ) -> anyhow::Result<bool> {
        let completions = &mut self.completions;
        let Some(scope) = &completions.scope else {
            return Ok(false);
        };
        if completions.pending.is_empty() {
            return Ok(false);
        }
        if generation != scope.generation
            || saved_revision(tx, &scope.owner)? != scope.revision
            || Queue::paused_in(tx, &scope.owner)?
        {
            completions.pending.clear();
            return Ok(false);
        }
        if Queue::routing_ready_in(tx, &scope.owner)? {
            return Ok(false);
        }
        let mut settled = Vec::new();
        for source in completions.pending.values() {
            if !source.routing_pending_in(tx, &scope.owner)? {
                settled.push((
                    source.source_id.clone(),
                    source.is_current_in(tx, &scope.owner)?,
                ));
            }
        }
        let before = completions.uploaded.len();
        for (id, valid) in settled {
            completions.pending.remove(&id);
            if valid {
                completions.uploaded.insert(id);
            }
        }
        Ok(before != completions.uploaded.len())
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

/// Admit a worker pass in the same queue read as the policy and pause check.
pub(super) fn start(
    host: &Host,
    app: &AppHandle,
    account: &Access,
    revision: i64,
    no_owed_work: bool,
) -> Option<u64> {
    let id = checks(host).start(Scope::new(account, revision), no_owed_work);
    notify(app);
    id
}

/// Finish only the request ID accepted by this pass. Read its result before
/// the worker can start another pass. Transfers and coverage gaps do not
/// require another pass over the same source inventory.
pub(super) async fn finish(
    host: &Host,
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    revision: i64,
    id: Option<u64>,
    success: bool,
) -> bool {
    let result = if success {
        let cached = host.editor_access().cached(account);
        let owner = account.owner.clone();
        queue
            .read(move |tx| {
                anyhow::ensure!(saved_revision(tx, &owner)? == revision);
                anyhow::ensure!(!Queue::paused_in(tx, &owner)?);
                let approved = PolicyStore::approved_workspaces(tx, &owner)?;
                progress_with_access(tx, &owner, &approved, cached.as_ref())
            })
            .await
            .ok()
    } else {
        None
    };
    let idle = result.as_ref().is_some_and(discovery_idle);
    checks(host).finish(
        Scope::new(account, revision),
        id,
        success,
        result.map(CheckResult::from),
    );
    host.status_wake.notify_one();
    notify(app);
    idle
}

fn discovery_idle(progress: &SyncProgress) -> bool {
    // A missing or unreadable root has no final cursor. Only the host
    // knows whether it attempted every page. Keep the gap in user status.
    !progress.routing_pending
        && (!progress.coverage.discovering
            || progress.coverage.gaps.contains(&CoverageGap::SourceAccess)
            || progress
                .coverage
                .gaps
                .contains(&CoverageGap::UnsupportedSource))
}

/// Capture the request before waiting for account or queue access.
pub(super) fn pending(host: &Host) -> Option<(Scope, u64)> {
    checks(host).pending()
}

/// A refused pass cannot end a request that arrived while it waited.
pub(super) fn fail_pending(host: &Host, app: &AppHandle, expected: Option<(Scope, u64)>) {
    if expected.is_some_and(|request| checks(host).fail_pending(&request)) {
        notify(app);
    }
}

pub(super) fn reset(host: &Host, app: &AppHandle) {
    checks(host).reset();
    notify(app);
}

pub(super) fn notify(app: &AppHandle) {
    let _ = app.emit(EVENT, ());
}

/// Keep claim activity and completion proofs in the Desktop worker across windows.
pub(super) struct ObserveSync(pub(super) AppHandle);

impl SyncObserver for ObserveSync {
    fn claim(
        &self,
        tx: &Transaction<'_>,
        delivery: &Delivery,
        preparing: bool,
    ) -> Option<Box<dyn DeliveryActivity>> {
        let controller = self.0.state::<super::Controller>();
        let host = &controller.folder_sync;
        let generation = controller.account_generation.load(Ordering::Acquire);
        let owner = PolicyOwner {
            issuer: delivery.service.issuer.clone(),
            resource: delivery.service.resource.clone(),
            account_id: delivery.identity.account_id.clone(),
        };
        let revision = saved_revision(tx, &owner).ok()?;
        let scope = DeliveryScope {
            owner,
            generation,
            revision,
        };
        let id = host.status_sequence.fetch_add(1, Ordering::AcqRel) + 1;
        let pause_epoch = {
            let mut worker = checks(host);
            worker.claim(id, scope.clone(), preparing);
            worker.pause_epoch
        };
        notify(&self.0);
        Some(Box::new(ObservedDelivery {
            app: self.0.clone(),
            id,
            scope,
            pause_epoch,
        }))
    }
}

struct ObservedDelivery {
    app: AppHandle,
    id: u64,
    scope: DeliveryScope,
    pause_epoch: u64,
}

impl DeliveryActivity for ObservedDelivery {
    fn accepted(&self, source: AcceptedSource) {
        super::super::session_sync::notify(&self.app);
        let controller = self.app.state::<super::Controller>();
        let host = &controller.folder_sync;
        let mut worker = checks(host);
        if worker.pause_epoch != self.pause_epoch
            || controller.account_generation.load(Ordering::Acquire) != self.scope.generation
        {
            return;
        }
        if let Some(current) = &worker.completions.scope
            && current != &self.scope
            && (current.generation, current.revision)
                >= (self.scope.generation, self.scope.revision)
        {
            return;
        }
        if worker.completions.scope.as_ref() != Some(&self.scope) {
            worker.completions = Completions {
                scope: Some(self.scope.clone()),
                ..Completions::default()
            };
        }
        let completions = &mut worker.completions;
        if source.newly_uploaded {
            completions.new_uploads.insert(source.source_id.clone());
        }
        if source.settled() && completions.new_uploads.contains(&source.source_id) {
            completions.pending.insert(source.source_id.clone(), source);
            host.status_wake.notify_one();
        }
    }
}

impl Drop for ObservedDelivery {
    fn drop(&mut self) {
        checks(&self.app.state::<super::Controller>().folder_sync)
            .deliveries
            .remove(&self.id);
        notify(&self.app);
    }
}

/// Publish verified completions for the routes Desktop has found for each source.
pub(super) async fn publish_completions(app: &AppHandle, queue: &Queue) {
    if checks(&app.state::<super::Controller>().folder_sync)
        .completions
        .pending
        .is_empty()
    {
        return;
    }
    let handle = app.clone();
    let published = queue
        .read(move |tx| {
            let controller = handle.state::<super::Controller>();
            let mut worker = checks(&controller.folder_sync);
            worker.publish_completions_in(tx, controller.account_generation.load(Ordering::Acquire))
        })
        .await;
    if published.unwrap_or(false) {
        notify(app);
    }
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
/// `approved` holds the workspaces that have at least one approval.
pub(super) fn progress_with_access(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    approved: &BTreeSet<Workspace>,
    cached_access: Option<&Access>,
) -> anyhow::Result<SyncProgress> {
    let mut progress = Queue::policy_progress_in(tx, owner)?;
    if cached_access.is_some_and(|access| access.has_destination_gap(approved)) {
        progress.coverage.gaps.insert(CoverageGap::WorkspaceAccess);
    }
    Ok(progress)
}

/// Current upload state and coverage for the account and saved folder choices.
#[derive(Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct UploadStatus {
    sequence: u64,
    saved_revision: i64,
    has_approvals: bool,
    has_held_recovery: bool,
    has_held_upload: bool,
    paused: bool,
    worker_ready: bool,
    device_access: bool,
    coverage_complete: bool,
    coverage_pending: bool,
    coverage_gaps: BTreeSet<CoverageGap>,
    discovering: bool,
    syncing: bool,
    preparing: bool,
    waiting_for_cloud: bool,
    sessions_uploaded: usize,
    uploading: usize,
    last_checked_at: Option<i64>,
    check: Option<Check>,
    sessions_left: usize,
    awaiting_confirmation: u64,
    retrying: bool,
    measured_bytes_left: Option<u64>,
    bytes_complete: bool,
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
    if !CAPTURE_SUPPORTED {
        return Ok(UploadStatus {
            sequence,
            // A grant update cannot enable capture on this platform.
            device_access: true,
            ..UploadStatus::default()
        });
    }
    let editor_access = host.editor_access().cached(&account);
    let generation = account.generation;
    let handle = app.clone();
    let queue = host.queue().await?;
    let snapshot =
        queue
            .read(move |tx| {
                let controller = handle.state::<Controller>();
                let host = &controller.folder_sync;
                let owner = &account.owner;
                let (
                    revision,
                    scanning,
                    last_scan,
                    check,
                    active_sync,
                    preparing,
                    sessions_uploaded,
                ) = {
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
                    let delivery_scope = scope.delivery_scope();
                    let preparing = worker
                        .deliveries
                        .values()
                        .any(|(current, preparing)| *current == delivery_scope && *preparing);
                    let sessions_uploaded =
                        if worker.completions.scope.as_ref() == Some(&delivery_scope) {
                            worker.completions.uploaded.len()
                        } else {
                            0
                        };
                    (
                        revision,
                        scanning,
                        worker.last_scan_for(&scope),
                        check,
                        worker.syncing(&scope),
                        preparing,
                        sessions_uploaded,
                    )
                };
                let service = Service {
                    issuer: owner.issuer.clone(),
                    resource: owner.resource.clone(),
                };
                let active = host
                    .uploads
                    .lock()
                    .unwrap_or_else(|error| error.into_inner())
                    .values()
                    .filter(|upload| {
                        upload.generation == account.generation
                            && upload.service == service
                            && upload.account_id == owner.account_id
                            && !upload.finalizing
                    })
                    .map(|upload| upload.capture_id.clone())
                    .collect();
                let approved = PolicyStore::approved_workspaces(tx, owner)?;
                let progress = progress_with_access(tx, owner, &approved, editor_access.as_ref())?;
                let transfers = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
                let uploading = uploading_session_count(tx, owner, active)?;
                let worker_ready = host.ready.load(Ordering::Acquire);
                let paused = Queue::paused_in(tx, owner)?;
                let routing = worker_ready && !paused && Queue::routing_ready_in(tx, owner)?;
                let syncing =
                    worker_ready && (active_sync || (!paused && transfers.confirming) || routing);
                let waiting_for_cloud = worker_ready
                    && !paused
                    && !syncing
                    && progress.sessions_left > 0
                    && transfers.waiting_for_cloud;
                let discovering = worker_ready && !paused && (scanning || routing);
                let coverage_complete = worker_ready
                    && !scanning
                    && last_scan.is_some_and(|scan| scan.succeeded)
                    && progress.coverage.is_complete();
                let (measured_bytes_left, bytes_complete) = match progress.bytes_left {
                    BytesLeft::Exact(bytes) => (Some(bytes), coverage_complete && !discovering),
                    BytesLeft::Measured(bytes) => (Some(bytes), false),
                    BytesLeft::Unknown => (None, false),
                };
                Ok::<_, anyhow::Error>(UploadStatus {
                    sequence,
                    saved_revision: revision,
                    has_approvals: !approved.is_empty(),
                    has_held_recovery: Queue::has_held_recovery_in(tx, owner)?,
                    has_held_upload: transfers.has_held_upload,
                    paused,
                    worker_ready,
                    device_access: account.availability != Availability::DeviceAccess,
                    coverage_complete,
                    coverage_pending: progress.coverage.discovering,
                    coverage_gaps: progress.coverage.gaps,
                    discovering,
                    syncing,
                    preparing,
                    waiting_for_cloud,
                    sessions_uploaded,
                    uploading,
                    last_checked_at: last_scan.map(|scan| scan.finished_at),
                    check,
                    sessions_left: progress.sessions_left,
                    awaiting_confirmation: transfers.awaiting_confirmation,
                    retrying: transfers.retrying > 0,
                    measured_bytes_left,
                    bytes_complete,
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
    if !CAPTURE_SUPPORTED {
        return Err("Cloud sync is unavailable.".into());
    }
    let host = &app.state::<super::Controller>().folder_sync;
    let admission = lock_reviewed_account(&app, &account).await?;
    let admission = host
        .queue()
        .await?
        .write({
            let handle = app.clone();
            move |tx| {
                anyhow::ensure!(saved_revision(tx, &account.owner)? == revision);
                if Queue::paused_in(tx, &account.owner)? != paused {
                    Queue::set_paused_in(tx, &account.owner, paused)?;
                    let host = &handle.state::<super::Controller>().folder_sync;
                    let mut worker = checks(host);
                    worker.pause_changed(&Scope::new(&account, revision));
                }
                Ok::<_, anyhow::Error>(admission)
            }
        })
        .await
        .map_err(|_| "Could not save the device upload setting.")?;
    drop(admission);
    host.wake.notify_one();
    notify(&app);
    super::super::session_sync::notify(&app);
    Ok(())
}

/// Only approved folders need a discovery pass. Recovery alone wakes the
/// transfer worker on commit and returns no check ID, as does a busy worker.
#[tauri::command]
pub(crate) async fn cloud_folder_sync_now(
    app: AppHandle,
    binding: Binding,
    revision: i64,
) -> Result<Option<u64>, String> {
    let account = account_access(&app, binding).await?;
    let host = &app.state::<super::Controller>().folder_sync;
    if account.availability == Availability::DeviceAccess || !host.ready.load(Ordering::Acquire) {
        return Err("Cloud sync is unavailable.".into());
    }
    let handle = app.clone();
    let pending = std::sync::Arc::new(std::sync::OnceLock::new());
    let requested = pending.clone();
    let accepted = host
        .queue()
        .await?
        .write(move |tx| {
            let controller = handle.state::<super::Controller>();
            anyhow::ensure!(
                controller.account_generation.load(Ordering::Acquire) == account.generation
            );
            anyhow::ensure!(
                saved_revision(tx, &account.owner)? == revision
                    && !Queue::paused_in(tx, &account.owner)?
            );
            let service = Service {
                issuer: account.owner.issuer.clone(),
                resource: account.owner.resource.clone(),
            };
            let busy = Queue::routing_ready_in(tx, &account.owner)?
                || Queue::upload_progress_in(tx, &service, &account.owner.account_id)?.confirming;
            let host = &controller.folder_sync;
            let mut worker = checks(host);
            anyhow::ensure!(host.ready.load(Ordering::Acquire));
            let scope = Scope::new(&account, revision);
            if busy || worker.syncing(&scope) {
                return Ok(None);
            }
            // A dispatch can hold account admission during a busy check.
            // Acquire it only to admit a new request, then check the account again.
            let admission = controller.account_admission.clone().try_lock_owned()?;
            anyhow::ensure!(
                controller.account_generation.load(Ordering::Acquire) == account.generation
            );
            let retried = Queue::retry_held_requests_in(tx, &account.owner)?;
            if !PolicyStore::has_approvals(tx, &account.owner)? {
                anyhow::ensure!(retried > 0);
                return Ok(Some((None, admission)));
            }
            let id = worker.request(scope.clone(), false);
            if let Some(id) = id {
                requested.get_or_init(|| (scope, id));
            }
            Ok::<_, anyhow::Error>(Some((id, admission)))
        })
        .await
        .map_err(|_| {
            // A failed SQLite commit must not leave a manual check pending.
            fail_pending(host, &app, pending.get().cloned());
            "Could not start a sync check. Try again."
        })?;
    let id = accepted.and_then(|(id, _admission)| id);
    if id.is_some() {
        host.wake.notify_one();
        notify(&app);
    }
    Ok(id)
}

/// Count each source session once while any of its owed deliveries sends a part body.
fn uploading_session_count(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    active: BTreeSet<String>,
) -> rusqlite::Result<usize> {
    if active.is_empty() {
        return Ok(0);
    }
    let mut owed = tx.prepare_cached(
        "SELECT source_id FROM sync_deliveries
         WHERE capture_id = ?1 AND issuer = ?2 AND resource = ?3 AND account_id = ?4
           AND state = 'frozen'",
    )?;
    let mut sessions = BTreeSet::new();
    for capture_id in active {
        let source = owed
            .query_row(
                params![capture_id, owner.issuer, owner.resource, owner.account_id],
                |row| row.get::<_, String>(0),
            )
            .optional()?;
        sessions.extend(source);
    }
    Ok(sessions.len())
}

/// Identify one active part upload or finalization in the current account generation.
pub(super) struct ActiveUpload {
    pub generation: u64,
    pub service: Service,
    pub account_id: String,
    pub capture_id: String,
    pub finalizing: bool,
}

/// Hold activity until the admitted finalization or PUT finishes.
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
        super::super::session_sync::notify(app);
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
        super::super::session_sync::notify(&self.app);
    }
}

#[cfg(test)]
#[path = "tests/status_integration_tests.rs"]
pub(super) mod integration_tests;

#[cfg(test)]
#[path = "tests/status_tests.rs"]
mod tests;
