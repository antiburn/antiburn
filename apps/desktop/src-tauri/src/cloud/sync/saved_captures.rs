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
    collections::BTreeSet,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

const CODEX_STATE_WAIT: Duration = Duration::from_secs(60);

impl Runner {
    /// Acknowledge only after SQLite commits acceptance and progress. Keep a
    /// failed receipt and retry it separately from uploads and other receipts.
    pub(super) fn reconcile_receipt(
        &mut self,
        store: &Store,
        spool: &mut Spool,
        entry: &QueueEntry,
        status_app: Option<&tauri::AppHandle>,
    ) {
        let id = &entry.identity.capture_id;
        let now = Instant::now();
        if self
            .receipt_retry_at
            .get(id)
            .is_some_and(|deadline| *deadline > now)
        {
            return;
        }
        let result = (|| {
            let job = store
                .cloud_sync_job(id)
                .map_err(|_| "read_saved_job")?
                .filter(|job| job.identity == entry.identity)
                .ok_or("saved_job")?;
            store
                .accept_cloud_sync(entry)
                .map_err(|_| "save_acceptance")?;
            if let Some(app) = status_app {
                super::session_sync::notify(app);
            }
            self.observe_backfill_acceptance(&job)
                .map_err(|_| "refresh_progress")?;
            spool
                .acknowledge_accepted(&entry.identity)
                .map_err(|_| "acknowledge")
        })();
        if let Err(reason) = result {
            self.receipt_retry_at
                .insert(id.clone(), now + RESERVATION_RETRY_DELAY);
            tracing::warn!(event = "cloud_sync_receipt_deferred", reason);
        } else {
            self.receipt_retry_at.remove(id);
        }
    }

    pub(super) fn discard_excluded_codex(
        &mut self,
        store: &Store,
        spool: &mut Spool,
        entries: &mut Vec<QueueEntry>,
    ) -> bool {
        let now = Instant::now();
        let mut due: BTreeSet<_> = self
            .codex_discard_retries
            .iter()
            .filter(|(_, until)| **until <= now)
            .map(|(id, _)| id.clone())
            .collect();
        due.extend(
            entries
                .iter()
                .filter(|entry| {
                    entry.state != CaptureState::Accepted
                        && entry
                            .identity
                            .source_id
                            .split_once('/')
                            .is_some_and(|(_, key)| key.starts_with("codex/"))
                        && !self
                            .codex_discard_retries
                            .contains_key(&entry.identity.capture_id)
                })
                .map(|entry| entry.identity.capture_id.clone()),
        );
        let mut failed = false;
        for id in due {
            let Ok(Some(job)) = store.cloud_sync_job(&id) else {
                continue;
            };
            if job.state != JobState::CodexExcluded {
                self.codex_discard_retries.remove(&id);
                continue;
            }
            // Inventory can omit a damaged record. Retry its exact saved exclusion;
            // cancel checks the full identity and layout again before release.
            let result = spool.is_absent(&job.identity).and_then(|absent| {
                if absent {
                    Ok(())
                } else {
                    spool.cancel(&job.identity)
                }
            });
            match result {
                Ok(()) => {
                    self.codex_discard_retries.remove(&id);
                    entries.retain(|entry| entry.identity != job.identity);
                }
                Err(error) => {
                    self.codex_discard_retries
                        .insert(id, now + RESERVATION_RETRY_DELAY);
                    failed = true;
                    tracing::warn!(event = "cloud_codex_discard_deferred", failure = ?error);
                }
            }
        }
        failed
    }

    pub(super) fn observe_codex_exclusion(&mut self, source_id: &str) -> Result<(), String> {
        for progress in self.progress_trackers() {
            progress.observe_exclusion(source_id)?;
        }
        Ok(())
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
                self.observe_codex_exclusion(&job.identity.source_id)?;
            }
            _ => {
                let state = if matches!(
                    job.state,
                    JobState::Selected | JobState::WaitingForLocalCapacity
                ) {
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
                )?;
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

/// Check the saved request after a crash. A pending job can already have the
/// reservation reply. The caller must also verify the identity and empty directory.
pub(super) fn can_restore_reservation(job: &Job, entry: &QueueEntry) -> bool {
    match job.state {
        JobState::Pending => {
            entry.state == CaptureState::Preparing && entry.reservation_request.is_some()
        }
        JobState::Selected | JobState::WaitingForLocalCapacity => entry.can_replay_reservation(),
        _ => false,
    }
}

/// Restore a saved request for replay or a confirmed reservation for capture
/// after fresh source and folder checks. Interrupt preparations that contain bytes.
/// Omit jobs that fail a second spool read from this turn. The caller must
/// also skip their returned source IDs when saving selections on this turn.
pub(super) fn restore_jobs(
    store: &Store,
    spool: &Spool,
    jobs: &mut Vec<Job>,
    entries: &[QueueEntry],
) -> Result<BTreeSet<String>, String> {
    let mut unverified_sources = BTreeSet::new();
    for job in jobs.iter_mut() {
        if job.state.codex_held()
            || job.state == JobState::Fenced
            || job.state.recovering_preparation()
        {
            continue;
        }
        if let Some(entry) = entries.iter().find(|entry| entry.identity == job.identity) {
            let state = match entry.state {
                CaptureState::Preparing => {
                    let waiting = job.state == JobState::WaitingForCapacity
                        && entry.reservation_id.is_none()
                        || job.state == JobState::WaitingForReservation
                            && entry.reservation_request.is_some();
                    if waiting || can_restore_reservation(job, entry) {
                        match spool.is_empty_preparation(entry) {
                            Ok(true) if waiting => continue,
                            Ok(true) => {
                                let retry_at = super::now();
                                store
                                    .defer_cloud_sync_reservation_replay(job, retry_at)
                                    .map_err(
                                        |_| "Could not restore the saved reservation request.",
                                    )?;
                                job.state = JobState::WaitingForReservation;
                                job.reservation_retry_at = Some(retry_at);
                                continue;
                            }
                            Ok(false) => {}
                            Err(error) => {
                                unverified_sources.insert(job.identity.source_id.clone());
                                tracing::warn!(
                                    event = "cloud_sync_reservation_check_deferred",
                                    failure = ?error
                                );
                                continue;
                            }
                        }
                    }
                    JobState::Interrupted
                }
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
                job.reservation_retry_at = None;
            }
        } else if matches!(
            job.state,
            JobState::Selected | JobState::WaitingForCapacity | JobState::WaitingForReservation
        ) && !spool.is_absent(&job.identity).unwrap_or(false)
        {
            // An omitted inventory entry can still own the saved request.
            unverified_sources.insert(job.identity.source_id.clone());
        }
    }
    jobs.retain(|job| !unverified_sources.contains(&job.identity.source_id));
    Ok(unverified_sources)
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

/// Honor saved exclusions before checking mutable Codex state.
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
    if store
        .cloud_sync_codex_source_excluded(policy, &job.identity.source_id)
        .map_err(|_| CaptureError::Busy)?
    {
        return Err(CaptureError::SourceExcluded);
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
