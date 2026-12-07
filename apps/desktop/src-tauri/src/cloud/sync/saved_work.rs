//! Handle explicit retry and backfill requests for one destination.

use super::super::{emit_snapshot, snapshot};
use super::{
    Controller, DestinationBinding, Policy, RequestAuthority, Runner, SharedEngine, State, Status,
    Store, auth, can_return_sync_status, eligible_team, emit_status, ensure_cloud_setup,
    has_folders,
    preparation_recovery::{SavedRetries, retry_saved_jobs},
    retry_policy_for_revision, status_for_destination, status_query, team_policy_status,
};
use antiburn_cloud_capture::Spool;
use std::{collections::BTreeSet, sync::atomic::Ordering};
use tauri::Manager;
use tokio::sync::Notify;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SyncWork {
    Retry,
    Backfill,
}

impl Runner {
    /// Clear retry timers only for saved jobs admitted by the current policy.
    pub(super) fn retry(&mut self, saved: &BTreeSet<String>) -> State {
        if !saved.is_empty() {
            self.retry_deadlines.retain(|id, _| !saved.contains(id));
            self.conflict_attempts.retain(|id, _| !saved.contains(id));
            self.finalization_submissions
                .retain(|id| !saved.contains(id));
            self.finalization_replays
                .retain(|id, _| !saved.contains(id));
            self.next_integrity_poll = None;
            self.route_denied_until = None;
            self.state = State::Ready;
        }
        self.state
    }

    /// Keep the existing scan. A status error must not leave retry limits set.
    pub(super) fn retry_status(
        &mut self,
        saved: &SavedRetries,
        grant_id: &str,
        read_status: impl FnOnce(State, Option<&mut Self>) -> Result<Status, String>,
    ) -> Result<Status, String> {
        let state = self.retry(&saved.capture_ids);
        for source in &saved.excluded_sources {
            self.observe_codex_exclusion(source)?;
        }
        let status = read_status(state, Some(self))?;
        Ok(self.backfill_status(status, Some(grant_id)))
    }
}

/// Wake the worker for every Retry that made work ready, even if a later write
/// or status read fails. The caller holds the worker permit until it clears delays.
pub(super) fn retry_and_wake(
    store: &Store,
    spool: &mut Spool,
    policy: &Policy,
    current: &dyn Fn() -> bool,
    wake: &Notify,
) -> Result<SavedRetries, String> {
    let retried = retry_saved_jobs(store, spool, policy, current)?;
    if !retried.capture_ids.is_empty() {
        wake.notify_one();
    }
    Ok(retried)
}

/// Change saved work under the sync worker permit. An active backfill can
/// return its current status without waiting for that permit.
pub(super) async fn change_saved_upload_work(
    app: tauri::AppHandle,
    binding: DestinationBinding,
    expected_policy_revision: String,
    action: SyncWork,
) -> Result<Status, String> {
    let controller = app.state::<Controller>();
    let work = controller.sync_work.clone();
    let wake = controller.sync.wake.clone();
    let generation = controller.account_generation.load(Ordering::Acquire);
    if action == SyncWork::Backfill {
        let read_app = app.clone();
        let read_binding = DestinationBinding {
            account_id: binding.account_id.clone(),
            destination_id: binding.destination_id.clone(),
        };
        let read_revision = expected_policy_revision.clone();
        if let Some(status) = controller
            .reads
            .run(move || {
                let controller = read_app.state::<Controller>();
                let current = || {
                    controller.account_generation.load(Ordering::Acquire) == generation
                        && controller.sync.device_admission_open()
                };
                status_query::active_backfill(
                    &read_app,
                    &read_binding,
                    &read_revision,
                    generation,
                    &current,
                )
            })
            .await?
        {
            return Ok(status);
        }
    }
    let (result, retry_error) = work
        .run(move || {
            let controller = app.state::<Controller>();
            let account_current =
                || controller.account_generation.load(Ordering::Acquire) == generation;
            let current = || account_current() && controller.sync.device_admission_open();
            let engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            if !current() || engine.generation != generation {
                return Err("Cloud account changed. Saved work is kept.".into());
            }
            let session = engine
                .session()
                .filter(|session| session.user.id == binding.account_id)
                .cloned()
                .ok_or("Cloud account changed. Saved work is kept.")?;
            if action == SyncWork::Retry && !session.allows(auth::DeviceAction::CaptureWrite) {
                return Err("Update device access before retrying saved uploads.".into());
            }
            drop(engine);
            let mut authority = SharedEngine::new(&controller.engine, generation);
            let store = app.state::<Store>();
            ensure_cloud_setup(&controller.setup_ready, &store)?;
            if !controller.sync.device_upload_enabled(&store)? {
                return Err("Turn on uploads on this device first.".into());
            }
            let policy =
                retry_policy_for_revision(&store, &session, &binding, &expected_policy_revision)?;
            if policy.paused {
                return Err("Confirm the changed Cloud folders first.".into());
            }
            if action == SyncWork::Backfill && !has_folders(&policy) {
                return Err("Save folders before starting backfill.".into());
            }
            let team = if binding.matches(&session) {
                if policy.is_team() {
                    return Err("The saved Cloud destination changed.".into());
                }
                None
            } else {
                let saved = policy
                    .membership_generation
                    .as_deref()
                    .filter(|_| policy.team_grant_id.is_none())
                    .ok_or("Confirm the Team folders again before retrying.")?;
                let (live, _) = eligible_team(
                    &mut authority,
                    &binding.account_id,
                    &binding.destination_id,
                    &account_current,
                )?;
                if live != saved {
                    return Err("The Team membership changed. Saved work is kept.".into());
                }
                Some((binding.destination_id.clone(), live))
            };
            let still_authorized = || can_return_sync_status(&authority, &session, &current);
            if !still_authorized() {
                return Err("Cloud account changed. Saved work is kept.".into());
            }
            let mut host = controller
                .capture
                .lock()
                .map_err(|_| "Session capture is unavailable.")?;
            if action == SyncWork::Backfill {
                // Verify storage before queueing the scan so a failed request
                // cannot also report that it started.
                let mut status = status_for_destination(
                    &store,
                    &mut host,
                    &authority,
                    State::Ready,
                    team.as_ref().map(|(id, _)| id.as_str()),
                    None,
                )?;
                if !still_authorized() {
                    return Err("Cloud upload controls changed.".into());
                }
                let entries = host
                    .spool()?
                    .entries()
                    .map_err(|_| "Could not read saved captures.")?;
                if let Some(team) = &team {
                    let mut runners = controller
                        .sync
                        .team_runners
                        .lock()
                        .map_err(|_| "Cloud sync is unavailable.")?;
                    let runner = runners
                        .entry((binding.account_id.clone(), binding.destination_id.clone()))
                        .or_default();
                    if runner.team.as_ref() != Some(team) {
                        *runner = Runner {
                            team: Some(team.clone()),
                            ..Runner::default()
                        };
                    }
                    runner.observe_retry_grant(&session);
                    runner.schedule_backfill(&store, &policy, &session.grant_id, &entries)?;
                    status = team_policy_status(&policy, Some(status), None);
                    status = runner.backfill_status(status, Some(&session.grant_id));
                    runner.last_status = Some(status.clone());
                    runner.last_status_origin = Some(session.resource.clone());
                } else {
                    let mut runner = controller
                        .sync
                        .runner
                        .lock()
                        .map_err(|_| "Cloud sync is unavailable.")?;
                    runner.observe_retry_grant(&session);
                    runner.schedule_backfill(&store, &policy, &session.grant_id, &entries)?;
                    status = runner.backfill_status(status, Some(&session.grant_id));
                }
                if !still_authorized() {
                    return Err("Cloud account or upload controls changed.".into());
                }
                let status = emit_status(&app, generation, status.with_device_upload_enabled(true));
                wake.notify_one();
                return Ok((status, None));
            }
            let retried = retry_and_wake(&store, host.spool()?, &policy, &still_authorized, &wake)?;
            let mut read_status = |state, runner: Option<&mut Runner>| {
                if !still_authorized() {
                    return Err(retried
                        .error
                        .clone()
                        .unwrap_or_else(|| "Cloud account changed. Saved work is kept.".into()));
                }
                status_for_destination(
                    &store,
                    &mut host,
                    &authority,
                    state,
                    team.as_ref().map(|(id, _)| id.as_str()),
                    runner,
                )
            };
            let result = if let Some(team) = &team {
                let mut runners = controller
                    .sync
                    .team_runners
                    .lock()
                    .map_err(|_| "Cloud sync is unavailable.")?;
                if let Some(runner) = runners
                    .get_mut(&(binding.account_id.clone(), binding.destination_id.clone()))
                    .filter(|runner| runner.team.as_ref() == Some(team))
                {
                    runner.retry_status(&retried, &session.grant_id, read_status)?
                } else {
                    read_status(State::Ready, None)?
                }
            } else {
                let mut runner = controller
                    .sync
                    .runner
                    .lock()
                    .map_err(|_| "Cloud sync is unavailable.")?;
                runner.retry_status(&retried, &session.grant_id, read_status)?
            };
            let result = if team.is_some() {
                team_policy_status(&policy, Some(result), None)
            } else {
                result
            }
            .with_device_upload_enabled(true);
            authority
                .with_engine(|engine| emit_snapshot(&app, snapshot(&app, engine)))
                .map_err(|_| "Cloud is unavailable.")?;
            if !still_authorized() {
                return Err("Cloud account changed. Saved work is kept.".into());
            }
            Ok((emit_status(&app, generation, result), retried.error))
        })
        .await?;
    if let Some(error) = retry_error {
        return Err(error);
    }
    Ok(result)
}
