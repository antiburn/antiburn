//! Recover saved uploads and verify Codex eligibility before dispatch.

use super::super::{file_sources, upload};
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
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CODEX_STATE_WAIT: Duration = Duration::from_secs(60);

impl Runner {
    pub(super) fn discard_excluded_codex(
        &mut self,
        store: &Store,
        spool: &mut Spool,
        entries: &mut Vec<QueueEntry>,
    ) -> bool {
        self.codex_discard_retries
            .retain(|id, _| entries.iter().any(|entry| entry.identity.capture_id == *id));
        let now = Instant::now();
        let mut failed = false;
        entries.retain(|entry| {
            let identity = &entry.identity;
            if entry.state == CaptureState::Accepted
                || !identity.source_id.split_once('/').is_some_and(|(_, key)| key.starts_with("codex/"))
                || self.codex_discard_retries.get(&identity.capture_id).is_some_and(|until| *until > now)
            {
                return true;
            }
            let job = store.cloud_sync_job(&identity.capture_id);
            if !matches!(job, Ok(Some(job)) if job.identity == *identity && job.state == JobState::CodexExcluded) {
                return true;
            }
            match spool.cancel(identity) {
                Ok(()) => {
                    self.codex_discard_retries.remove(&identity.capture_id);
                    false
                }
                Err(error) => {
                    self.codex_discard_retries.insert(identity.capture_id.clone(), now + RESERVATION_RETRY_DELAY);
                    failed = true;
                    tracing::warn!(event = "cloud_codex_discard_deferred", failure = ?error);
                    true
                }
            }
        });
        failed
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
        if job.state.codex_held()
            || job.state == JobState::Fenced
            || job.state.recovering_preparation()
        {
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

pub(super) fn verify_codex_source(policy: &Policy, job: &Job) -> Result<(), CaptureError> {
    let root = policy
        .roots
        .iter()
        .find(|root| root.source_scope_id == job.source_scope_id)
        .ok_or(CaptureError::InvalidIdentity)?;
    let (scope, key) = job
        .identity
        .source_id
        .split_once('/')
        .ok_or(CaptureError::InvalidIdentity)?;
    if scope != root.source_scope_id || root.source_kind != SourceKind::CodexJsonl {
        return Err(CaptureError::InvalidIdentity);
    }
    let limits = file_sources::root_limits(root.source_kind, super::metadata_limits());
    file_sources::reopen(root.source_kind, Path::new(&root.path), key, &limits)?;
    Ok(())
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
