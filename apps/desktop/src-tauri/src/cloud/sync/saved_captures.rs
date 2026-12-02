//! Recover saved uploads and verify Codex eligibility before dispatch.

use super::super::{file_sources, upload};
use super::discovery::reopen_waiting_source;
use super::project_directories::exact_project_directories;
use super::{RESERVATION_RETRY_DELAY, Runner, State, backfill_progress::SourceProblem};
use crate::{
    session_folder_paths::SessionFolderPaths,
    store::{
        Store,
        cloud_capture::{
            SourceKind,
            sync::{Job, JobState, Policy},
        },
    },
};
use antiburn_cloud_capture::{CaptureState, Error as CaptureError, QueueEntry, Spool};
use antiburn_local::discovery::agents::codex::{
    CodexState, CodexThreadState, codex_thread_state_for_root,
};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CODEX_STATE_WAIT: Duration = Duration::from_secs(60);

impl Runner {
    pub(super) fn retire_saved_codex(
        &mut self,
        store: &Store,
        spool: &mut Spool,
        entries: &mut Vec<QueueEntry>,
    ) {
        self.codex_retention_retries
            .retain(|id, _| entries.iter().any(|entry| entry.identity.capture_id == *id));
        let now = Instant::now();
        if self
            .codex_retention_sync_retry
            .is_none_or(|until| until <= now)
        {
            self.codex_retention_sync_retry = spool.sync_codex_exclusions().err().map(|error| {
                tracing::warn!(event = "cloud_codex_retention_sync_deferred", failure = ?error);
                now + RESERVATION_RETRY_DELAY
            });
        }
        entries.retain(|entry| {
            let identity = &entry.identity;
            if entry.state == CaptureState::Accepted
                || !identity.source_id.split_once('/').is_some_and(|(_, key)| key.starts_with("codex/"))
                || self.codex_retention_retries.get(&identity.capture_id).is_some_and(|until| *until > now)
            {
                return true;
            }
            let job = store.cloud_sync_job(&identity.capture_id);
            if !matches!(job, Ok(Some(job)) if job.identity == *identity && job.state == JobState::CodexExcluded) {
                return true;
            }
            match spool.retire_excluded_codex(identity) {
                Ok(()) => {
                    self.codex_retention_retries.remove(&identity.capture_id);
                    false
                }
                Err(error) => {
                    self.codex_retention_retries.insert(identity.capture_id.clone(), now + RESERVATION_RETRY_DELAY);
                    tracing::warn!(event = "cloud_codex_retention_deferred", failure = ?error);
                    true
                }
            }
        });
    }

    pub(super) fn observe_codex_exclusion(&mut self, source_id: &str) {
        for progress in self.progress_trackers() {
            progress.observe_exclusion(source_id);
        }
    }

    pub(super) fn hold_saved_codex(
        &mut self,
        store: &Store,
        job: &Job,
        error: CaptureError,
    ) -> Result<(), String> {
        let id = &job.identity.capture_id;
        let now = Instant::now();
        if matches!(error, CaptureError::Busy)
            || (matches!(error, CaptureError::CodexStatePending)
                && *self.codex_state_waits.entry(id.clone()).or_insert(now) + CODEX_STATE_WAIT
                    > now)
        {
            self.defer_saved_codex(id, now);
            return Ok(());
        }
        self.codex_state_waits.remove(id);
        match error {
            CaptureError::SourceExcluded => {
                store
                    .set_cloud_sync_job_state(job, JobState::CodexExcluded)
                    .map_err(|_| "Could not save Codex capture eligibility.")?;
                self.observe_codex_exclusion(&job.identity.source_id);
            }
            _ => {
                let state = if job.state == JobState::WaitingForLocalCapacity {
                    JobState::CodexLocalEligibilityUnverified
                } else {
                    JobState::CodexEligibilityUnverified
                };
                store
                    .set_cloud_sync_job_state(job, state)
                    .map_err(|_| "Could not save Codex capture eligibility.")?;
                self.observe_backfill_problem(
                    &job.identity.source_id,
                    Some(SourceProblem::Blocked),
                );
                self.state = State::Interrupted;
            }
        }
        Ok(())
    }

    fn defer_saved_codex(&mut self, id: &str, now: Instant) {
        self.retry_deadlines.insert(
            id.into(),
            (now + RESERVATION_RETRY_DELAY, upload::Failure::Offline),
        );
        self.state = State::Syncing;
    }
}

/// Recover a crash between spool publication and host progress. A preparing
/// entry remains interrupted; repeating `capture` cannot resume its native reads.
pub(super) fn restore_jobs(
    store: &Store,
    jobs: &mut [Job],
    entries: &[QueueEntry],
) -> Result<(), String> {
    for job in jobs {
        if job.state.codex_held() || matches!(job.state, JobState::Fenced | JobState::Recovering) {
            continue;
        }
        if let Some(entry) = entries.iter().find(|entry| entry.identity == job.identity) {
            let state = match entry.state {
                CaptureState::Preparing if job.state == JobState::WaitingForCapacity => {
                    JobState::WaitingForCapacity
                }
                CaptureState::Preparing => JobState::Interrupted,
                CaptureState::Queued | CaptureState::AwaitingIntegrity
                    if job.state == JobState::Interrupted =>
                {
                    continue;
                }
                CaptureState::Queued | CaptureState::AwaitingIntegrity => JobState::Queued,
                CaptureState::Accepted | CaptureState::Cancelled => continue,
            };
            if state != job.state {
                store
                    .set_cloud_sync_job_state(job, state)
                    .map_err(|_| "Could not restore saved capture progress.")?;
                job.state = state;
                if state != JobState::WaitingForCapacity {
                    job.reservation_retry_at = None;
                }
            }
        }
    }
    Ok(())
}

fn upload_codex_state<T>(
    store: &Store,
    root: &str,
    state: std::io::Result<CodexState<T>>,
) -> Result<Option<T>, CaptureError> {
    let state = state.map_err(file_sources::codex_state_error)?;
    let present = matches!(state, CodexState::Present(_));
    let required = store
        .cloud_sync_codex_state_required(root, present)
        .map_err(|_| CaptureError::Busy)?;
    match state {
        CodexState::Missing if required => Err(CaptureError::CodexStatePending),
        CodexState::Missing => Ok(None),
        CodexState::Present(result) => result.map(Some).map_err(file_sources::codex_state_error),
    }
}

pub(super) fn read_upload_codex_thread(
    store: &Store,
    policy: &Policy,
    scope: &str,
    id: &str,
) -> Result<Option<CodexThreadState>, CaptureError> {
    let root = policy
        .roots
        .iter()
        .find(|root| root.source_scope_id == scope && root.source_kind == SourceKind::CodexJsonl)
        .ok_or(CaptureError::EligibilityUnverified)?;
    upload_codex_state(
        store,
        &root.path,
        codex_thread_state_for_root(Path::new(&root.path), id),
    )
}

pub(super) fn check_saved_codex_eligibility(
    store: &Store,
    spool: &Spool,
    policy: &Policy,
    job: &Job,
) -> Result<(), CaptureError> {
    let root = policy
        .roots
        .iter()
        .find(|root| root.source_scope_id == job.source_scope_id)
        .ok_or(CaptureError::InvalidIdentity)?;
    if root.source_kind != SourceKind::CodexJsonl {
        return Ok(());
    }
    spool.check_saved_codex_header(&job.identity, file_sources::check_codex_header)?;
    check_job_codex_state(store, policy, job)
}

pub(super) fn check_job_codex_state(
    store: &Store,
    policy: &Policy,
    job: &Job,
) -> Result<(), CaptureError> {
    let root = policy
        .roots
        .iter()
        .find(|root| root.source_scope_id == job.source_scope_id)
        .ok_or(CaptureError::InvalidIdentity)?;
    if root.source_kind != SourceKind::CodexJsonl {
        return Ok(());
    }
    let id = job
        .identity
        .source_id
        .strip_prefix(&job.source_scope_id)
        .and_then(|key| key.strip_prefix("/codex/"))
        .ok_or(CaptureError::InvalidIdentity)?;
    match read_upload_codex_thread(store, policy, &job.source_scope_id, id)? {
        Some(CodexThreadState::Excluded) => Err(CaptureError::SourceExcluded),
        Some(CodexThreadState::Unrecorded) => Err(CaptureError::CodexStatePending),
        Some(CodexThreadState::Eligible) | None => Ok(()),
    }
}

#[derive(Debug, Default)]
pub(super) struct SavedRetries {
    pub(super) capture_ids: BTreeSet<String>,
    pub(super) excluded_sources: Vec<String>,
}

/// Apply an explicit Retry without changing saved upload bytes. A record without
/// a reservation is before payload capture. Keep every later interrupted record.
/// Recovery intent survives a crash between spool cancellation and the terminal
/// host write; the old capture ID can never be reused.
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
        let entry = entries.iter().find(|entry| entry.identity == job.identity);
        let action = saved_retry(&job, entry);
        if action == Some(SavedRetry::VerifyCodex) {
            let empty = entry.is_some_and(empty_preparation);
            let local = job.state == JobState::CodexLocalEligibilityUnverified;
            let result = if empty || local {
                check_job_codex_state(store, policy, &job)
                    .and_then(|()| reopen_waiting_source(policy, &job).map(|_| ()))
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
                    store
                        .set_cloud_sync_job_state(&job, JobState::Recovering)
                        .map_err(|_| "Could not save capture recovery intent.")?;
                    job.state = JobState::Recovering;
                    finish_empty_recovery(store, spool, &job, entry)?;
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
        } else if action == Some(SavedRetry::RecoverEmpty) {
            if job.state != JobState::Recovering {
                store
                    .set_cloud_sync_job_state(&job, JobState::Recovering)
                    .map_err(|_| "Could not save capture recovery intent.")?;
                job.state = JobState::Recovering;
            }
            finish_empty_recovery(store, spool, &job, entry)?;
            retried.capture_ids.insert(job.identity.capture_id);
        } else if action == Some(SavedRetry::Requeue) {
            store
                .set_cloud_sync_job_state(&job, JobState::Queued)
                .map_err(|_| "Could not retry saved capture state.")?;
            retried.capture_ids.insert(job.identity.capture_id);
        } else if action == Some(SavedRetry::ClearDelay) {
            retried.capture_ids.insert(job.identity.capture_id);
        }
    }
    if retried.capture_ids.is_empty()
        && let Some(problem) = codex_problem
    {
        return Err(problem.into());
    }
    Ok(retried)
}

/// Finish an already persisted decision using only the spool record, never source.
pub(super) fn finish_empty_recovery(
    store: &Store,
    spool: &mut antiburn_cloud_capture::Spool,
    job: &Job,
    entry: Option<&QueueEntry>,
) -> Result<(), String> {
    if entry.is_some() {
        spool
            .cancel(&job.identity)
            .map_err(|_| "Could not finish empty capture recovery. Saved captures are kept.")?;
    }
    store
        .abandon_cloud_sync_preparing(job)
        .map_err(|_| "Could not finish capture recovery. Retry again.".into())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SavedRetry {
    VerifyCodex,
    RecoverEmpty,
    Requeue,
    ClearDelay,
}

/// Use the same saved evidence to offer Retry and to apply it.
pub(super) fn saved_retry(job: &Job, entry: Option<&QueueEntry>) -> Option<SavedRetry> {
    match (job.state, entry) {
        (JobState::CodexLocalEligibilityUnverified, None) => Some(SavedRetry::VerifyCodex),
        (JobState::CodexEligibilityUnverified, Some(entry))
            if matches!(
                entry.state,
                CaptureState::Queued | CaptureState::AwaitingIntegrity
            ) =>
        {
            Some(SavedRetry::VerifyCodex)
        }
        (JobState::Recovering, None) => Some(SavedRetry::RecoverEmpty),
        (JobState::CodexEligibilityUnverified, Some(entry)) if empty_preparation(entry) => {
            Some(SavedRetry::VerifyCodex)
        }
        (
            JobState::Interrupted | JobState::Pending | JobState::Recovering | JobState::Fenced,
            Some(entry),
        ) if empty_preparation(entry) => Some(SavedRetry::RecoverEmpty),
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

/// Only this saved shape permits explicit retry to replace an empty preparation.
/// It never authorizes automatic rereading of source.
pub(super) fn empty_preparation(entry: &QueueEntry) -> bool {
    matches!(
        entry.state,
        CaptureState::Preparing | CaptureState::Cancelled
    ) && entry.reservation_id.is_none()
        && entry.manifest.is_none()
        && entry.upload_plan.is_none()
        && entry.server_status.is_none()
        && !entry.completion_submitted
}

/// Retry a waiting capture with the same project directory binding.
pub(super) fn waiting_project_directories(job: &Job) -> Vec<PathBuf> {
    if job.repository_origin.is_some() {
        vec![PathBuf::from(&job.project_path)]
    } else {
        exact_project_directories(job.project_folders.iter().map(String::as_str))
    }
}

pub(super) fn saved_job_paths_allowed(job: &Job, paths: &SessionFolderPaths<'_>) -> bool {
    let Some(recorded) = job.recorded_project_paths.as_ref() else {
        return false;
    };
    let approved = job.project_folders.iter().map(Path::new);
    recorded.iter().all(|path| {
        paths.allows_upload(Path::new(path), approved.clone())
            && paths.includes_path(Path::new(path))
    })
}
