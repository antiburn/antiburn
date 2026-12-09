//! Retry saved captures and release verified empty preparations.

use super::discovery::{Selection, reopen_waiting_source};
use super::saved_captures::{
    can_restore_reservation, check_job_codex_state, check_saved_codex_eligibility,
    verify_codex_source,
};
use super::{Job, JobState, Policy, RequestAuthority, Runner, SourceProblem, State, Store, upload};
use crate::store::cloud_capture::SourceKind;
use antiburn_cloud_capture::{CaptureState, Error as CaptureError, QueueEntry, Spool};
use std::{collections::BTreeSet, time::Instant};

impl Runner {
    /// Finish the current inventory slice, then rotate among due waits and selections.
    pub(super) fn next_reservation_job<'a>(
        &self,
        jobs: &'a [Job],
        policy: &Policy,
    ) -> Option<&'a Job> {
        let time = super::now();
        let instant = Instant::now();
        jobs.iter()
            .filter(|job| {
                (job.state == JobState::Selected
                    || job.reservation_retry_at.is_some_and(|at| at <= time))
                    && job.allowed(policy)
                    && self.can_probe_saved_upload(&job.identity.capture_id, instant)
            })
            .min_by_key(|job| {
                let other_inventory = self
                    .waiting_inventory
                    .as_ref()
                    .is_some_and(|(owner, _)| *owner != job.identity.capture_id);
                let order = match &self.reservation_cursor {
                    Some(last) => (
                        job.identity.source_id <= *last,
                        job.identity.source_id.as_str(),
                    ),
                    None => (job.state == JobState::Selected, ""),
                };
                (other_inventory, order)
            })
    }

    /// On restart, reconcile the saved request before discovery opens its source.
    pub(super) fn replay_precedes_discovery(
        &self,
        jobs: &[Job],
        entries: &[QueueEntry],
        policy: &Policy,
    ) -> bool {
        self.reservation_cursor.is_none()
            && self.next_reservation_job(jobs, policy).is_some_and(|job| {
                job.state == JobState::WaitingForReservation
                    && entry_for_job(entries, job).is_some_and(QueueEntry::can_replay_reservation)
            })
    }

    /// Reopen the saved source without losing its inventory position. Return true
    /// when the worker can check ready selections, even if this scan needs another turn.
    pub(super) fn reopen_saved_selection(
        &mut self,
        store: &Store,
        policy: &Policy,
        job: &Job,
        current: &dyn Fn() -> bool,
    ) -> Result<bool, String> {
        let candidate = check_job_codex_state(store, policy, job)
            .and_then(|()| reopen_waiting_source(policy, job, &mut self.waiting_inventory));
        if matches!(candidate, Err(CaptureError::SpoolCapacity)) {
            // A failed inventory write has already discarded the connection.
            self.waiting_inventory = None;
        }
        if !current() {
            return Ok(false);
        }
        self.candidates
            .retain(|selection| selection.candidate.source_id() != job.identity.source_id);
        match candidate {
            Ok(None) => self.continue_discovery = true,
            Ok(Some(candidate)) => {
                self.waiting_inventory = None;
                self.candidates.push_front(Selection {
                    candidate,
                    scope: job.source_scope_id.clone(),
                    project: job.project_path.clone(),
                    repository_origin: job.repository_origin.clone(),
                    observation: job.observation_key.clone(),
                    sqlite_generation: None,
                    recorded_paths: job.recorded_project_paths.clone().unwrap_or_default(),
                    folder_group_id: None,
                });
            }
            Err(
                error @ (CaptureError::SourceExcluded
                | CaptureError::Busy
                | CaptureError::CodexStatePending
                | CaptureError::EligibilityUnverified),
            ) => {
                self.hold_saved_codex(store, job, error)?;
                return Ok(false);
            }
            Err(CaptureError::SpoolCapacity) => {
                // Keep this job for retry and continue with other candidates.
                self.defer_blocked_source(job)?;
            }
            Err(error) => {
                self.waiting_inventory = None;
                if job.state == JobState::Selected {
                    if !matches!(
                        error,
                        CaptureError::Io(std::io::ErrorKind::NotFound)
                            | CaptureError::SourceChanged
                    ) {
                        self.defer_blocked_source(job)?;
                        return Ok(false);
                    }
                    store
                        .abandon_cloud_sync_selection(job)
                        .map_err(|_| "Could not save the changed session selection.")?;
                } else {
                    store
                        .set_cloud_sync_job_state(job, JobState::Interrupted)
                        .map_err(|_| "Could not save the changed capture source state.")?;
                }
                self.state = State::Interrupted;
                self.observe_backfill_problem(
                    &job.identity.source_id,
                    Some(SourceProblem::Blocked),
                )?;
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Resolve uncertain reservation delivery without capturing source bytes.
    /// Codex needs current state and header proof before this request can run.
    /// Only a later turn with fresh source and folder proof may start capture.
    /// Return true when a pending inventory check can yield to ready selections.
    pub(super) fn replay_waiting_reservation(
        &mut self,
        store: &Store,
        spool: &mut Spool,
        job: &Job,
        engine: &mut impl RequestAuthority,
        authority: (&dyn Fn() -> bool, &dyn Fn() -> bool),
    ) -> Result<bool, String> {
        let (account_current, current) = authority;
        if !account_current() || !current() {
            return Ok(false);
        }
        let origin = job
            .resource_origin
            .as_deref()
            .ok_or("Confirm Cloud sync for this service.")?;
        let issuer = job
            .issuer_origin
            .as_deref()
            .ok_or("Confirm Cloud sync for this service.")?;
        let policy = store
            .cloud_sync_policy_for_origins(
                &job.identity.account_id,
                &job.identity.destination_id,
                origin,
                issuer,
            )
            .map_err(|_| "Could not read Cloud sync consent.")?;
        let Some(policy) = policy.filter(|policy| !policy.paused && job.allowed(policy)) else {
            return Ok(false);
        };
        let is_codex = policy.roots.iter().any(|root| {
            root.source_scope_id == job.source_scope_id
                && root.source_kind == SourceKind::CodexJsonl
        });
        let candidate = if is_codex {
            let eligibility = check_job_codex_state(store, &policy, job)
                .and_then(|()| reopen_waiting_source(&policy, job, &mut self.waiting_inventory));
            if !matches!(eligibility, Ok(None)) {
                self.waiting_inventory = None;
            }
            if !current() || !account_current() {
                return Ok(false);
            }
            match eligibility {
                Ok(None) => {
                    self.continue_discovery = true;
                    self.state = State::Syncing;
                    return Ok(true);
                }
                Ok(Some(candidate)) => Some(candidate),
                Err(CaptureError::SpoolCapacity) => {
                    self.defer_blocked_source(job)?;
                    return Ok(true);
                }
                Err(error) => {
                    self.hold_saved_codex(store, job, error)?;
                    return Ok(false);
                }
            }
        } else {
            None
        };
        // A candidate enables the transport's source check immediately before reserve.
        let source = candidate.as_ref().map(upload::Source::from_candidate);
        let codex_state = || {
            check_job_codex_state(store, &policy, job)?;
            if let Some(candidate) = &candidate {
                antiburn_cloud_capture::reopen_codex_with_policy(
                    candidate.source_path(),
                    candidate.native_session_id(),
                    &super::metadata_limits(),
                    super::super::file_sources::check_codex_header,
                )?;
            }
            Ok(())
        };
        let mut transport =
            upload::HttpTransport::new(engine, account_current, current, origin, source)
                .with_membership_generation(job.membership_generation.as_deref())
                .with_codex_state(&codex_state);
        let result = spool.replay_reservation(&job.identity, &mut transport);
        if !current() || !account_current() {
            return Ok(false);
        }
        if let Some(error) = transport.codex_failure.take() {
            self.hold_saved_codex(store, job, error)?;
            return Ok(false);
        }
        if result.is_ok() {
            self.continue_upload = true;
            self.state = State::Syncing;
            return Ok(false);
        }
        self.state = super::transport_state(transport.failure, &result);
        match transport.failure {
            Some(upload::Failure::Offline | upload::Failure::Backpressure) => {
                let delay = transport
                    .retry_after
                    .unwrap_or(super::RESERVATION_RETRY_DELAY);
                let retry_at = super::now().saturating_add(delay.as_secs() as i64 + 1);
                store
                    .defer_cloud_sync_reservation_replay(job, retry_at)
                    .map_err(|_| "Could not save the reservation retry time.")?;
            }
            Some(upload::Failure::RouteDenied) => self.defer_route_denial(transport.retry_after),
            Some(upload::Failure::Unauthorized) => {}
            Some(upload::Failure::SourceSuppressed) => {
                store
                    .suppress_cloud_sync(job)
                    .map_err(|_| "Could not save the Cloud deletion outcome.")?;
                if let Some(app) = engine.session_sync_app() {
                    super::session_sync::notify(app);
                }
                let mut entries = spool
                    .entries()
                    .map_err(|_| "Could not read saved captures.")?;
                discard_suppressed_preparations(store, spool, &mut entries);
            }
            _ => {
                store
                    .set_cloud_sync_job_state(job, JobState::Interrupted)
                    .map_err(|_| "Could not save interrupted capture state.")?;
            }
        }
        Ok(false)
    }

    /// Finish one saved recovery per turn. The caller clears expired route
    /// deadlines first. A denial defers the saved intent; other failures keep
    /// the entry and return the job to manual Retry.
    pub(super) fn recover_preparation(
        &mut self,
        store: &Store,
        spool: &mut Spool,
        policy: &Policy,
        snapshots: (&[Job], &[QueueEntry]),
        engine: &mut impl RequestAuthority,
        authority: (&dyn Fn() -> bool, &dyn Fn() -> bool),
    ) -> Result<bool, String> {
        let (jobs, entries) = snapshots;
        let (account_current, current) = authority;
        let route_denied = self.route_denied_until.is_some();
        for job in jobs
            .iter()
            .filter(|job| job.state.recovering_preparation() && job.allowed(policy))
        {
            if !self.can_probe_saved_upload(&job.identity.capture_id, Instant::now()) {
                continue;
            }
            if route_denied && job.state == JobState::CancellingPreparation {
                continue;
            }
            let entry = entry_for_job(entries, job);
            let action = saved_retry(job, entry, empty_preparation(spool, job, entry));
            if action.is_none() || !account_current() || !current() {
                continue;
            }
            let mut job = job.clone();
            if action == Some(SavedRetry::CancelReservation) {
                let reservation = entry
                    .and_then(|entry| entry.reservation_id.as_deref())
                    .ok_or("The saved reservation is unavailable.")?;
                let origin = job
                    .resource_origin
                    .as_deref()
                    .ok_or("Confirm Cloud sync for this service.")?;
                let mut transport =
                    upload::HttpTransport::new(engine, account_current, current, origin, None)
                        .with_membership_generation(job.membership_generation.as_deref());
                let result = transport.cancel_preparation(&job.identity, reservation);
                if !account_current() || !current() {
                    return Ok(true);
                }
                if transport.failure == Some(upload::Failure::RouteDenied) {
                    self.defer_route_denial(transport.retry_after);
                    return Ok(true);
                }
                let next = if result.is_ok() {
                    JobState::CancellationConfirmed
                } else {
                    JobState::Interrupted
                };
                store
                    .set_cloud_sync_job_state(&job, next)
                    .map_err(|_| "Could not save capture cancellation progress.")?;
                job.state = next;
                if next == JobState::Interrupted {
                    self.state = State::Interrupted;
                    return Ok(true);
                }
            }
            if account_current() && current() {
                if finish_empty_recovery(store, spool, &job, entry).is_err() {
                    self.retry_deadlines.insert(
                        job.identity.capture_id.clone(),
                        (
                            Instant::now() + super::RESERVATION_RETRY_DELAY,
                            upload::Failure::Unavailable,
                        ),
                    );
                    tracing::warn!(event = "cloud_sync_preparation_recovery_deferred");
                    self.state = State::Interrupted;
                    continue;
                }
                // A size rejection cannot make the checked version eligible.
                // Let the current discovery pass advance to the remaining sources.
                if self
                    .size_rejection(&job.identity.source_id, &job.observation_key)
                    .is_none()
                {
                    self.request_backfill_refresh();
                }
                if !route_denied {
                    self.state = State::Ready;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }
}

/// Use the terminal job as local cleanup intent. A failed release leaves the
/// entry for another turn and never makes it eligible for reservation replay.
pub(super) fn discard_suppressed_preparations(
    store: &Store,
    spool: &mut Spool,
    entries: &mut Vec<QueueEntry>,
) {
    entries.retain(|entry| {
        if !matches!(
            entry.state,
            CaptureState::Preparing | CaptureState::Cancelled
        ) {
            return true;
        }
        if !suppressed_job(store, &entry.identity.capture_id)
            .is_some_and(|job| job.identity == entry.identity)
        {
            return true;
        }
        match spool.is_empty_preparation(entry) {
            Ok(true) if spool.cancel(&entry.identity).is_ok() => false,
            Ok(false) => true,
            _ => {
                tracing::warn!(event = "cloud_sync_suppressed_cleanup_deferred");
                true
            }
        }
    });
    // Normal inventory hides preparations with an interrupted record write.
    let Ok(ids) = spool.damaged_capture_ids() else {
        tracing::warn!(event = "cloud_sync_suppressed_cleanup_deferred");
        return;
    };
    for id in ids {
        if let Some(job) = suppressed_job(store, &id)
            && spool.finish_suppressed_preparation(&job.identity).is_err()
        {
            tracing::warn!(event = "cloud_sync_suppressed_cleanup_deferred");
        }
    }
}

fn suppressed_job(store: &Store, id: &str) -> Option<Job> {
    match store.cloud_sync_job(id) {
        Ok(job) => job.filter(|job| job.state == JobState::Suppressed),
        Err(_) => {
            tracing::warn!(event = "cloud_sync_suppressed_job_read_failed");
            None
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct SavedRetries {
    pub(super) capture_ids: BTreeSet<String>,
    pub(super) excluded_sources: Vec<String>,
    pub(super) error: Option<String>,
}

/// Apply Retry to the exact saved policy. Release only a verified empty local
/// preparation. Save intent before any release or reservation cancellation.
/// If some jobs can advance, return their IDs even when another operation fails.
pub(super) fn retry_saved_jobs(
    store: &Store,
    spool: &mut Spool,
    policy: &Policy,
    current: &dyn Fn() -> bool,
) -> Result<SavedRetries, String> {
    if policy.paused {
        return Err("Confirm the changed Cloud folders before retrying saved work.".into());
    }
    let origin = policy
        .resource_origin
        .as_deref()
        .ok_or("Confirm Cloud sync for this service.")?;
    let entries = spool
        .entries()
        .map_err(|_| "Could not read saved captures.")?;
    if !current() {
        return Err("Cloud upload controls changed. Saved captures are kept.".into());
    }
    let mut retried = SavedRetries::default();
    let mut codex_problem = None;
    let mut candidates = Vec::new();
    store
        .visit_cloud_sync_jobs(&policy.account_id, &policy.destination_id, origin, |job| {
            if job.allowed(policy) {
                let entry = entry_for_job(&entries, &job);
                let empty = match check_empty_preparation(spool, &job, entry) {
                    Ok(empty) => empty,
                    Err(_) => {
                        retried.error.get_or_insert_with(|| {
                            "Could not verify one or more saved capture preparations. Saved captures are kept."
                                .into()
                        });
                        return Ok(());
                    }
                };
                if let Some(action) = saved_retry(&job, entry, empty) {
                    candidates.push((job, entry, empty, action));
                }
            }
            Ok(())
        })
        .map_err(|_| "Could not read saved capture jobs.")?;
    let applied = candidates.into_iter().try_for_each(|(mut job, entry, empty, action)| {
        if !current() {
            return Err("Cloud upload controls changed. Saved captures are kept.".into());
        }
        if action == SavedRetry::VerifyCodex {
            let local = job.state == JobState::CodexLocalEligibilityUnverified;
            let result = if empty || local {
                check_job_codex_state(store, policy, &job)
                    .and_then(|()| verify_codex_source(policy, &job))
            } else {
                check_saved_codex_eligibility(store, spool, policy, &job)
            };
            if !current() {
                return Err("Cloud upload controls changed. Saved captures are kept.".into());
            }
            match result {
                Ok(()) if local => {
                    store
                        .defer_cloud_sync_local_capture(&job, super::now())
                        .map_err(|_| "Could not save verified Codex capture eligibility.")?;
                    retried.capture_ids.insert(job.identity.capture_id);
                }
                Ok(()) if empty && entry.is_some_and(QueueEntry::can_replay_reservation) => {
                    store
                        .defer_cloud_sync_reservation_replay(&job, super::now())
                        .map_err(|_| "Could not save the reservation retry time.")?;
                    retried.capture_ids.insert(job.identity.capture_id);
                }
                Ok(()) if empty => {
                    let next = if entry.is_some_and(|entry| entry.reservation_id.is_some()) {
                        JobState::CancellingPreparation
                    } else {
                        JobState::Recovering
                    };
                    store
                        .set_cloud_sync_job_state(&job, next)
                        .map_err(|_| "Could not save capture recovery intent.")?;
                    job.state = next;
                    retried.capture_ids.insert(job.identity.capture_id.clone());
                    if next == JobState::Recovering {
                        finish_empty_recovery(store, spool, &job, entry)?;
                    }
                }
                Ok(()) => {
                    store
                        .set_cloud_sync_job_state(&job, JobState::Queued)
                        .map_err(|_| "Could not save verified Codex capture eligibility.")?;
                    retried.capture_ids.insert(job.identity.capture_id);
                }
                Err(CaptureError::SourceExcluded) => {
                    store
                        .set_cloud_sync_job_state(&job, JobState::CodexExcluded)
                        .map_err(|_| "Could not save Codex capture eligibility.")?;
                    retried.excluded_sources.push(job.identity.source_id);
                    retried.capture_ids.insert(job.identity.capture_id);
                }
                Err(error) => {
                    codex_problem.get_or_insert(match error {
                        CaptureError::Busy => "Codex state is busy. Try again in a moment.",
                        CaptureError::CodexStatePending => {
                            "Codex state is unavailable or has not recorded this session yet. Try again when it is available."
                        }
                        _ => "Could not verify Codex capture eligibility. Saved captures are kept.",
                    });
                }
            }
            return Ok(());
        }
        match action {
            SavedRetry::RecoverEmpty | SavedRetry::CancelReservation => {
                if !job.state.recovering_preparation() {
                    let next = if action == SavedRetry::RecoverEmpty {
                        JobState::Recovering
                    } else {
                        JobState::CancellingPreparation
                    };
                    store
                        .set_cloud_sync_job_state(&job, next)
                        .map_err(|_| "Could not save capture recovery intent.")?;
                    job.state = next;
                }
            }
            SavedRetry::Requeue => {
                store
                    .set_cloud_sync_job_state(&job, JobState::Queued)
                    .map_err(|_| "Could not retry saved capture state.")?;
            }
            SavedRetry::ReplayReservation => {
                store
                    .defer_cloud_sync_reservation_replay(&job, super::now())
                    .map_err(|_| "Could not save the reservation retry time.")?;
            }
            SavedRetry::ClearDelay | SavedRetry::VerifyCodex => {}
        }
        retried.capture_ids.insert(job.identity.capture_id.clone());
        if action == SavedRetry::RecoverEmpty && current() {
            // The worker can finish the saved intent if local release fails.
            finish_empty_recovery(store, spool, &job, entry)?;
        }
        Ok::<_, String>(())
    });
    if let Err(error) = applied {
        retried.error = Some(error);
    }
    if retried.capture_ids.is_empty()
        && let Some(error) = retried
            .error
            .take()
            .or_else(|| codex_problem.map(str::to_owned))
    {
        return Err(error);
    }
    Ok(retried)
}

/// Finish a saved decision using only the spool record. A reserved record needs
/// saved confirmation from Cloud before the spool can release it.
pub(super) fn finish_empty_recovery(
    store: &Store,
    spool: &mut Spool,
    job: &Job,
    entry: Option<&QueueEntry>,
) -> Result<(), String> {
    let cancelled = match job.state {
        JobState::Recovering => false,
        JobState::CancellationConfirmed => true,
        _ => return Err("Capture recovery proof is unavailable.".into()),
    };
    if let Some(entry) = entry {
        if entry.identity != job.identity
            || entry.reservation_id.is_some() != cancelled
            || entry.can_replay_reservation()
        {
            return Err("Saved capture recovery bindings changed.".into());
        }
        spool
            .cancel_empty_preparation(entry)
            .map_err(|_| "Could not finish empty capture recovery. Saved captures are kept.")?;
    } else if !spool
        .is_absent(&job.identity)
        .map_err(|_| "Could not verify that capture storage was released.")?
    {
        return Err("The saved capture still has local files.".into());
    }
    store
        .abandon_cloud_sync_preparing(job)
        .map_err(|_| "Could not finish capture recovery. Retry again.".into())
}

/// The saved work that Retry can advance without replacing any capture bytes.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SavedRetry {
    VerifyCodex,
    RecoverEmpty,
    CancelReservation,
    Requeue,
    ReplayReservation,
    ClearDelay,
}

/// Use the same saved evidence to offer Retry and to apply it.
pub(super) fn saved_retry(
    job: &Job,
    entry: Option<&QueueEntry>,
    is_empty: bool,
) -> Option<SavedRetry> {
    if entry.is_some_and(|entry| entry.identity != job.identity) {
        return None;
    }
    match (job.state, entry) {
        (JobState::CodexLocalEligibilityUnverified, None) => Some(SavedRetry::VerifyCodex),
        (JobState::CodexEligibilityUnverified, Some(entry))
            if is_empty
                || matches!(
                    entry.state,
                    CaptureState::Queued | CaptureState::AwaitingIntegrity
                ) =>
        {
            Some(SavedRetry::VerifyCodex)
        }
        (JobState::Recovering | JobState::CancellationConfirmed, None) if is_empty => {
            Some(SavedRetry::RecoverEmpty)
        }
        (JobState::Recovering, Some(entry))
            if is_empty && entry.reservation_id.is_none() && !entry.can_replay_reservation() =>
        {
            Some(SavedRetry::RecoverEmpty)
        }
        (JobState::CancellationConfirmed, Some(entry))
            if is_empty && entry.reservation_id.is_some() =>
        {
            Some(SavedRetry::RecoverEmpty)
        }
        (JobState::CancellingPreparation, Some(entry))
            if is_empty && entry.reservation_id.is_some() =>
        {
            Some(SavedRetry::CancelReservation)
        }
        (JobState::Interrupted | JobState::Pending | JobState::Fenced, Some(entry)) if is_empty => {
            Some(
                if can_restore_reservation(job, entry) || entry.can_replay_reservation() {
                    SavedRetry::ReplayReservation
                } else if entry.reservation_id.is_some() {
                    SavedRetry::CancelReservation
                } else {
                    SavedRetry::RecoverEmpty
                },
            )
        }
        (JobState::Fenced | JobState::Interrupted | JobState::Queued, Some(entry))
            if matches!(
                entry.state,
                CaptureState::Queued | CaptureState::AwaitingIntegrity
            ) =>
        {
            Some(if job.state == JobState::Queued {
                SavedRetry::ClearDelay
            } else {
                SavedRetry::Requeue
            })
        }
        _ => None,
    }
}

/// Find by capture ID so a record with different bindings cannot appear missing.
pub(super) fn entry_for_job<'a>(entries: &'a [QueueEntry], job: &Job) -> Option<&'a QueueEntry> {
    entries
        .iter()
        .find(|entry| entry.identity.capture_id == job.identity.capture_id)
}

/// Check for staged files. Only saved release intent permits an absent directory
/// to complete recovery. A damaged record can be absent from the inventory.
pub(super) fn empty_preparation(spool: &Spool, job: &Job, entry: Option<&QueueEntry>) -> bool {
    check_empty_preparation(spool, job, entry).unwrap_or(false)
}

fn check_empty_preparation(
    spool: &Spool,
    job: &Job,
    entry: Option<&QueueEntry>,
) -> Result<bool, CaptureError> {
    match entry {
        Some(entry) => spool.is_empty_preparation(entry),
        None if matches!(
            job.state,
            JobState::Recovering | JobState::CancellationConfirmed
        ) =>
        {
            spool.is_absent(&job.identity)
        }
        None => Ok(false),
    }
}
