//! Describe scheduled work without changing discovery, retry, or upload admission.

use super::{
    BackfillProgress, Job, JobState, Policy, QueueEntry, RequestAuthority, Runner, State, Status,
    Store, capture, status_for_destination, upload,
};
use crate::store::cloud_capture::sync::progress::Scan;
use antiburn_cloud_capture::CaptureState;

#[cfg(test)]
#[path = "../tests/runtime_progress_integration_tests.rs"]
mod tests;

impl Runner {
    /// Start a full normal refresh so an unresolved source cannot be behind its cursor.
    /// Keep the cursor of an explicit scan until it finishes.
    pub(super) fn request_backfill_refresh(&mut self) {
        self.next_reconcile = None;
        if self.backfill_revision.is_none() && !self.backfill_page {
            self.discovery_cursor = None;
        }
    }

    /// Mark the scanned version stale when capture finds different source bytes.
    pub(super) fn refresh_changed_source(&mut self, source_id: &str) -> Result<(), String> {
        if self.full_sync_pending
            && let Some(progress) = &mut self.backfill_progress
            && progress.refresh_changed_source(source_id)?
        {
            self.request_backfill_refresh();
        }
        if let Some(progress) = self
            .background_progress
            .as_mut()
            .filter(|run| !run.settled())
        {
            progress.refresh_changed_source(source_id)?;
        }
        Ok(())
    }

    /// Resume the same scan after restart. Check versions from the first source
    /// before the scan can settle, even if discovery already finished. A failed
    /// load leaves the runner unchanged so the next turn can try both scans.
    pub(super) fn restore_progress(
        &mut self,
        store: &Store,
        policy: &Policy,
        grant: &str,
    ) -> Result<(), String> {
        if self
            .backfill_progress
            .iter()
            .chain(&self.background_progress)
            .any(|run| run.matches(policy) && run.matches_grant(grant))
        {
            return Ok(());
        }
        let scans =
            Scan::saved(store, policy, grant).map_err(|_| "Could not read saved upload scans.")?;
        let mut backfill_progress = None;
        let mut background_progress = None;
        let mut backfill_revision = None;
        let mut full_sync_pending = false;
        let mut reset_discovery = false;
        for scan in scans {
            if !scan.settled {
                scan.restart_discovery(store)
                    .map_err(|_| "Could not resume saved upload discovery.")?;
                reset_discovery = true;
            }
            let progress = BackfillProgress::load(store, policy, grant, scan)?;
            if scan.background {
                background_progress = Some(progress);
            } else {
                full_sync_pending = !scan.settled;
                backfill_revision =
                    (!scan.finished && !scan.settled).then(|| policy.revision.clone());
                backfill_progress = Some(progress);
            }
        }
        self.backfill_progress = backfill_progress;
        self.background_progress = background_progress;
        self.backfill_revision = backfill_revision;
        self.full_sync_pending = full_sync_pending;
        if reset_discovery {
            self.candidates.clear();
            self.discovery_cursor = None;
            self.next_reconcile = None;
            self.backfill_page = false;
            self.background_page = false;
        }
        Ok(())
    }

    /// Save the scan identity before an upload can finish. A second request
    /// for the same active scan keeps its source and receipt rows.
    pub(super) fn schedule_backfill(
        &mut self,
        store: &Store,
        policy: &Policy,
        grant: &str,
        entries: &[QueueEntry],
    ) -> Result<(), String> {
        self.restore_progress(store, policy, grant)?;
        if self.full_sync_pending
            && self
                .backfill_progress
                .as_ref()
                .is_some_and(|run| run.matches(policy) && run.matches_grant(grant))
        {
            return Ok(());
        }
        self.backfill_progress = Some(BackfillProgress::start(
            store, policy, grant, false, entries,
        )?);
        self.backfill_revision = Some(policy.revision.clone());
        self.full_sync_pending = true;
        self.background_progress = None;
        self.background_page = false;
        self.discovery_unavailable = false;
        self.backfill_page = false;
        self.backfill_discovery_due = false;
        self.candidates.clear();
        self.discovery_cursor = None;
        self.next_reconcile = None;
        Ok(())
    }

    /// Bind scan counters and activity to the current grant and readable storage.
    pub(super) fn backfill_status(&self, mut status: Status, grant_id: Option<&str>) -> Status {
        let activity_available = self.state != State::Paused
            && self.route_denied_until.is_none()
            && status.storage_known
            && !status.paused
            && !matches!(
                status.status,
                State::ConsentRequired
                    | State::Paused
                    | State::ReauthRequired
                    | State::StorageUnavailable
            )
            && (status.status != State::Offline
                || status.full_sync_in_progress
                || status.background_sync_in_progress);
        status.full_sync_in_progress &= activity_available;
        status.background_sync_in_progress &= activity_available;
        let progress = self
            .backfill_progress
            .as_ref()
            .filter(|progress| grant_id.is_some_and(|grant| progress.matches_grant(grant)));
        status.backfill_in_progress = activity_available
            && progress.is_some()
            && self.backfill_revision.is_some()
            && self.backfill_revision == status.policy_revision;
        status.full_sync_in_progress |= status.storage_known
            && !status.paused
            && matches!(status.status, State::Ready | State::Syncing)
            && status.backfill_in_progress;
        status.upload_progress = progress.and_then(|progress| progress.status(&status));
        status.background_progress = self
            .background_progress
            .as_ref()
            .filter(|progress| {
                grant_id.is_some_and(|grant| progress.matches_grant(grant))
                    && !(progress.settled() && status.background_sync_in_progress)
            })
            .and_then(|progress| progress.status(&status));
        status
    }

    /// Finish each scan only after its final discovery page drains.
    pub(super) fn finish_backfill_scan(&mut self) -> Result<(), String> {
        if self.backfill_page && self.candidates.is_empty() && self.discovery_cursor.is_none() {
            if let Some(progress) = &mut self.backfill_progress {
                progress.finish()?;
                if progress.needs_refresh()? {
                    self.next_reconcile = None;
                }
            }
            self.backfill_revision = None;
            self.backfill_page = false;
        }
        self.finish_background_scan()
    }

    /// Recheck a source when its accepted version differs from the scan.
    pub(super) fn observe_backfill_acceptance(&mut self, job: &Job) -> Result<(), String> {
        if self.full_sync_pending
            && let Some(run) = &self.backfill_progress
            && run.matches_job(job)
            && run.needs_refresh()?
        {
            self.request_backfill_refresh();
        }
        Ok(())
    }

    /// Publish a closed failure without rereading failed storage. Retained
    /// counters are last-known values for the same account and service only.
    /// `storage_known: false` makes their current values explicitly unknown.
    pub(super) fn report_status(
        &mut self,
        store: &Store,
        host: &mut capture::Host,
        engine: &impl RequestAuthority,
        failed: bool,
        account_current: &dyn Fn() -> bool,
        publish: impl FnOnce(Status),
    ) -> Status {
        let failed = failed || self.finish_backfill_scan().is_err();
        if failed {
            self.backfill_revision = None;
            self.backfill_page = false;
            self.backfill_progress = None;
            self.full_sync_pending = false;
            self.background_progress = None;
            self.background_page = false;
        }
        let (session, origin) = engine
            .with_engine(|engine| {
                (
                    engine.session().cloned(),
                    engine.resource_origin().map(str::to_owned),
                )
            })
            .unwrap_or_default();
        let read = if failed {
            Err("Capture storage is unavailable.".to_owned())
        } else if !account_current() {
            Ok(Status {
                status: State::ReauthRequired,
                ..Status::default()
            })
        } else {
            let team = self.team.as_ref().map(|(id, _)| id.clone());
            status_for_destination(store, host, engine, self.state, team.as_deref(), Some(self))
        };
        let mut result = match read {
            Ok(value) => {
                let grant_id = session.as_ref().map(|session| session.grant_id.as_str());
                for progress in self
                    .backfill_progress
                    .iter_mut()
                    .chain(self.background_progress.iter_mut())
                {
                    if grant_id.is_some_and(|grant| progress.matches_grant(grant)) {
                        progress.log_progress();
                    }
                }
                let value = self.backfill_status(value, grant_id);
                self.last_status = Some(value.clone());
                self.last_status_origin = origin.clone();
                value
            }
            Err(_) => {
                self.state = State::StorageUnavailable;
                self.backfill_revision = None;
                self.backfill_page = false;
                self.backfill_progress = None;
                self.full_sync_pending = false;
                self.background_progress = None;
                self.background_page = false;
                let previous = self.last_status.as_ref().filter(|previous| {
                    account_current()
                        && self.last_status_origin == origin
                        && session.as_ref().is_some_and(|session| {
                            previous.account_id.as_deref() == Some(&session.user.id)
                                && previous.destination_id.as_deref()
                                    == Some(
                                        self.team
                                            .as_ref()
                                            .map_or(session.workspace.id.as_str(), |(id, _)| id),
                                    )
                        })
                });
                let mut value = previous.cloned().unwrap_or_default();
                if account_current()
                    && let Some(session) = session.as_ref()
                {
                    value.account_id = Some(session.user.id.clone());
                    value.destination_id = Some(
                        self.team
                            .as_ref()
                            .map_or(&session.workspace.id, |(id, _)| id)
                            .clone(),
                    );
                }
                value.status = State::StorageUnavailable;
                value.storage_known = false;
                value.automatic_recovery_count = None;
                value.retry_available = false;
                value.backfill_in_progress = false;
                value.full_sync_in_progress = false;
                value.background_sync_in_progress = false;
                value.upload_progress = None;
                value.background_progress = None;
                value.upload_transfer = None;
                value
            }
        };
        let same_grant = session.as_ref().is_none_or(|session| {
            engine
                .with_engine(|engine| {
                    engine
                        .session()
                        .is_some_and(|active| active.same_grant(session))
                })
                .unwrap_or(false)
        });
        if !account_current() || !same_grant {
            result = Status {
                status: if self.state == State::StorageUnavailable {
                    State::StorageUnavailable
                } else {
                    State::ReauthRequired
                },
                ..Status::default()
            };
        }
        publish(result.clone());
        result
    }

    /// Update active runs only. Later background work cannot change a settled
    /// explicit result, including a source that failed during that scan.
    pub(super) fn progress_trackers(&mut self) -> impl Iterator<Item = &mut BackfillProgress> {
        let full_sync_pending = self.full_sync_pending;
        self.backfill_progress
            .iter_mut()
            .filter(move |_| full_sync_pending)
            .chain(
                self.background_progress
                    .iter_mut()
                    .filter(|run| !run.settled()),
            )
    }

    /// Keep the current background scan until its uploads settle. A discovery
    /// turn after restart must not discard bytes from captures already accepted.
    pub(super) fn start_background_scan(
        &mut self,
        store: &Store,
        policy: &Policy,
        entries: &[QueueEntry],
    ) -> Result<(), String> {
        if self.full_sync_pending {
            return Ok(());
        }
        if let Some(grant) = &self.retry_grant
            && !self.background_progress.as_ref().is_some_and(|run| {
                run.matches(policy) && run.matches_grant(&grant.grant_id) && !run.settled()
            })
        {
            self.background_progress = Some(BackfillProgress::start(
                store,
                policy,
                &grant.grant_id,
                true,
                entries,
            )?);
        }
        Ok(())
    }

    /// Finish counters after the final page drains. Changed sources remain gaps
    /// until the scheduler's next sweep; counters never request extra source reads.
    pub(super) fn finish_background_scan(&mut self) -> Result<(), String> {
        if self.background_page && self.candidates.is_empty() && self.discovery_cursor.is_none() {
            if let Some(progress) = &mut self.background_progress {
                progress.finish()?;
            }
            self.background_page = false;
        }
        Ok(())
    }

    /// Keep activity independent of measurements. Saved work can resume before
    /// this process reaches a natural discovery boundary and starts counters.
    pub(super) fn update_runtime_progress(
        &mut self,
        policy: &Policy,
        grant_id: &str,
        pending_upload: Option<bool>,
        status: &mut Status,
    ) -> Result<(), String> {
        let discovery_scope =
            self.binding
                .as_ref()
                .is_some_and(|(account, destination, resource, revision)| {
                    account == &policy.account_id
                        && destination == &policy.destination_id
                        && resource == &policy.resource_origin
                        && revision == &policy.revision
                })
                && self.retry_grant.as_ref().is_some_and(|grant| {
                    grant.account_id == policy.account_id
                        && grant.destination_id == policy.destination_id
                        && grant.grant_id == grant_id
                });
        let discovery_pending = discovery_scope
            && (!self.candidates.is_empty()
                || self.discovery_cursor.is_some()
                || self.waiting_inventory.is_some());
        let full_scope = self
            .backfill_progress
            .as_ref()
            .is_some_and(|progress| progress.matches(policy) && progress.matches_grant(grant_id));
        let full_refresh_pending = full_scope
            && self.full_sync_pending
            && self
                .backfill_progress
                .as_ref()
                .map(BackfillProgress::needs_refresh)
                .transpose()?
                .unwrap_or(false);
        let background_scan = self
            .background_progress
            .as_mut()
            .filter(|run| run.matches(policy) && run.matches_grant(grant_id) && !run.settled());
        let background_refresh_pending = background_scan
            .as_deref()
            .map(BackfillProgress::needs_refresh)
            .transpose()?
            .unwrap_or(false);
        let can_settle = pending_upload == Some(false)
            && status.storage_known
            && !policy.paused
            && self.route_denied_until.is_none()
            && !matches!(
                self.state,
                State::ReauthRequired | State::Offline | State::StorageUnavailable | State::Paused
            )
            && (!discovery_pending || self.discovery_unavailable);
        if !full_scope || (can_settle && self.backfill_revision.is_none() && !full_refresh_pending)
        {
            self.full_sync_pending = false;
        }
        let can_discover = !self.discovery_unavailable && status.status != State::Offline;
        let backfill_requested =
            full_scope && self.backfill_revision.as_deref() == Some(&policy.revision);
        let active = pending_upload.is_some()
            && status.storage_known
            && !status.paused
            && self.route_denied_until.is_none()
            && !matches!(
                status.status,
                State::ConsentRequired
                    | State::Paused
                    | State::ReauthRequired
                    | State::StorageUnavailable
            )
            && (pending_upload == Some(true)
                || (can_discover
                    && (discovery_pending
                        || backfill_requested
                        || (discovery_scope && self.background_page)
                        || full_refresh_pending
                        || background_refresh_pending)));
        status.full_sync_in_progress = active && self.full_sync_pending;
        status.background_sync_in_progress = active && !self.full_sync_pending;
        if can_settle {
            if !self.full_sync_pending
                && full_scope
                && let Some(run) = &mut self.backfill_progress
            {
                run.settle()?;
            }
            if !self.background_page
                && !background_refresh_pending
                && let Some(run) = background_scan
            {
                run.settle()?;
            }
        }
        Ok(())
    }

    /// Count saved work only when the scheduler can resume it without user action.
    pub(super) fn has_scheduled_upload(
        &self,
        job: &Job,
        entry: Option<&QueueEntry>,
        is_empty_preparation: bool,
        state: State,
    ) -> bool {
        // One unsupported format does not stop other saved uploads.
        let recovery_state = if state == State::UploadUnavailable && !self.discovery_unavailable {
            State::Ready
        } else {
            state
        };
        entry.is_some_and(|entry| entry.state == CaptureState::Accepted)
            || self.will_recover_automatically(job, entry, is_empty_preparation, recovery_state)
            || (!matches!(
                recovery_state,
                State::RouteDenied | State::UploadUnavailable
            ) && ((job.state == JobState::Selected && entry.is_none())
                || (matches!(job.state, JobState::Pending | JobState::Queued)
                    && entry.is_some_and(|entry| entry.state == CaptureState::Queued)))
                && self.has_saved_probe_budget(&job.identity.capture_id)
                && !self
                    .unsupported_saved_uploads
                    .contains(&job.identity.capture_id)
                && !self
                    .retry_deadlines
                    .get(&job.identity.capture_id)
                    .is_some_and(|(_, reason)| {
                        matches!(
                            reason,
                            upload::Failure::Unavailable
                                | upload::Failure::Unauthorized
                                | upload::Failure::Rejected
                        )
                    }))
    }
}
