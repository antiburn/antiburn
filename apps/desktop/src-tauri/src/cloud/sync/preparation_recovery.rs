//! Retry saved captures and release verified empty preparations.

use super::saved_captures::{
    check_job_codex_state, check_saved_codex_eligibility, verify_codex_source,
};
use super::{Job, JobState, Policy, RequestAuthority, Runner, State, Store, upload};
use antiburn_cloud_capture::{CaptureState, Error as CaptureError, QueueEntry, Spool};
use std::collections::BTreeSet;

impl Runner {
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
            if route_denied && job.state == JobState::CancellingPreparation {
                continue;
            }
            let entry = entry_for_job(entries, job);
            let action = saved_retry(job, entry, empty_preparation(spool, entry)?);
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
                finish_empty_recovery(store, spool, &job, entry)?;
                self.request_backfill_refresh();
                if !route_denied {
                    self.state = State::Ready;
                }
            }
            return Ok(true);
        }
        Ok(false)
    }
}

#[derive(Debug, Default)]
pub(super) struct SavedRetries {
    pub(super) capture_ids: BTreeSet<String>,
    pub(super) excluded_sources: Vec<String>,
}

/// Apply Retry to the exact saved policy. Release only a verified empty local
/// preparation. Save intent before any release or reservation cancellation.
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
    let mut retried = SavedRetries::default();
    let mut codex_problem = None;
    for mut job in store
        .cloud_sync_jobs(&policy.account_id, &policy.destination_id, origin)
        .map_err(|_| "Could not read saved capture jobs.")?
    {
        if !current() {
            return Err("Cloud upload controls changed. Saved captures are kept.".into());
        }
        if !job.allowed(policy) {
            continue;
        }
        let entry = entry_for_job(&entries, &job);
        let is_empty = empty_preparation(spool, entry)?;
        let action = saved_retry(&job, entry, is_empty);
        if action == Some(SavedRetry::VerifyCodex) {
            let empty = is_empty;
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
                    if next == JobState::Recovering {
                        finish_empty_recovery(store, spool, &job, entry)?;
                    }
                    retried.capture_ids.insert(job.identity.capture_id);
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
            continue;
        }
        let Some(action) = action else { continue };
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
                if action == SavedRetry::RecoverEmpty && current() {
                    finish_empty_recovery(store, spool, &job, entry)?;
                }
            }
            SavedRetry::Requeue => {
                store
                    .set_cloud_sync_job_state(&job, JobState::Queued)
                    .map_err(|_| "Could not retry saved capture state.")?;
            }
            SavedRetry::ClearDelay | SavedRetry::VerifyCodex => {}
        }
        retried.capture_ids.insert(job.identity.capture_id);
    }
    if retried.capture_ids.is_empty()
        && let Some(problem) = codex_problem
    {
        return Err(problem.into());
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
        if entry.identity != job.identity || entry.reservation_id.is_some() != cancelled {
            return Err("Saved capture recovery bindings changed.".into());
        }
        spool
            .cancel_empty_preparation(entry)
            .map_err(|_| "Could not finish empty capture recovery. Saved captures are kept.")?;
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
        (JobState::Recovering | JobState::CancellationConfirmed, None) => {
            Some(SavedRetry::RecoverEmpty)
        }
        (JobState::Recovering, Some(entry)) if is_empty && entry.reservation_id.is_none() => {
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
            Some(if entry.reservation_id.is_some() {
                SavedRetry::CancelReservation
            } else {
                SavedRetry::RecoverEmpty
            })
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

/// A queue record without a manifest can still have staged bytes.
pub(super) fn empty_preparation(spool: &Spool, entry: Option<&QueueEntry>) -> Result<bool, String> {
    let Some(entry) = entry else { return Ok(false) };
    spool
        .is_empty_preparation(entry)
        .map_err(|_| "Could not verify the saved capture preparation.".into())
}
