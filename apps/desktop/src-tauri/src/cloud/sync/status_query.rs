//! Read sync status without interrupting the sync worker.

use super::{
    Controller, DestinationBinding, RequestAuthority, Runner, SharedEngine, State, Status, Store,
    auth, can_return_sync_status, eligible_team, ensure_cloud_setup, has_folders, record_status,
    retry_policy_for_revision, saved_policy_status, saved_team_runner_status, saved_team_statuses,
};
use std::sync::{Arc, atomic::Ordering};
use tauri::{AppHandle, Emitter, Manager};

/// Notify only account surfaces. Other windows do not receive local project paths.
pub(super) fn emit_status(app: &AppHandle, generation: u64, status: Status) -> Status {
    let controller = app.state::<Controller>();
    if controller.account_generation.load(Ordering::Acquire) != generation {
        return Status {
            status: State::ReauthRequired,
            device_upload_enabled: status.device_upload_enabled,
            ..Status::default()
        };
    }
    let session_evidence_changed = record_status(&controller, generation, &status);
    for window in ["onboarding", "main", "settings"] {
        let _ = app.emit_to(window, "cloud:sync-changed", status.clone());
    }
    if session_evidence_changed {
        super::session_sync::notify(app);
    }
    status
}

type TeamEligibility = (
    auth::Session,
    Result<Vec<auth::EligibleWorkspace>, auth::Failure>,
);

/// Prefer a fresh local read when the spool is free. A running scan leaves
/// scoped status that readers can use without waiting for the next turn.
pub(super) async fn read(app: AppHandle) -> Result<Status, String> {
    let controller = app.state::<Controller>();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let work = controller.sync_work.clone();
    let reads = controller.reads.clone();
    let read_app = app.clone();
    let eligibility = reads
        .run(move || team_eligibility(&read_app, generation))
        .await?
        .map(Arc::new);
    let local_app = app.clone();
    let local_eligibility = eligibility.clone();
    if let Some(status) = work
        .try_run(move || {
            let status = read_exact(&local_app, generation, local_eligibility.as_deref())?;
            if record_status(&local_app.state::<Controller>(), generation, &status) {
                super::session_sync::notify(&local_app);
            }
            Ok(status)
        })
        .await?
    {
        return Ok(status);
    }
    reads
        .run(move || read_published(&app, generation, eligibility.as_deref()))
        .await
}

/// The saved policy revision and account generation must still match the
/// published view. Team permission must still match the current grant.
fn read_published(
    app: &AppHandle,
    generation: u64,
    eligibility: Option<&TeamEligibility>,
) -> Result<Status, String> {
    let controller = app.state::<Controller>();
    let store = app.state::<Store>();
    let current = || controller.account_generation.load(Ordering::Acquire) == generation;
    let engine = controller
        .engine
        .lock()
        .map_err(|_| "Cloud is unavailable.")?;
    if ensure_cloud_setup(&controller.setup_ready, &store).is_err() {
        return Ok(Status {
            status: State::StorageUnavailable,
            ..Status::default()
        });
    }
    let device_enabled = controller
        .sync
        .device_upload_enabled(&store)
        .unwrap_or(false);
    let closed = || Status {
        status: State::ReauthRequired,
        device_upload_enabled: device_enabled,
        ..Status::default()
    };
    let Some(session) = engine
        .session()
        .filter(|_| engine.generation == generation && current())
    else {
        return Ok(closed());
    };
    let policy = store
        .cloud_sync_policy_for_origins(
            &session.user.id,
            &session.workspace.id,
            &session.resource,
            &session.iss,
        )
        .map_err(|_| "Could not read Cloud sync consent.")?;
    let published = |destination_id: &str, revision: &str| {
        controller
            .sync
            .published_status
            .lock()
            .ok()?
            .get(generation, &session.user.id, destination_id, Some(revision))
            .cloned()
    };
    let mut status = match policy {
        Some(policy) => published(&session.workspace.id, &policy.revision)
            .filter(|status| status.source_confirmation_required == policy.paused)
            .unwrap_or_else(|| saved_policy_status(&policy, State::Ready)),
        None => Status {
            account_id: Some(session.user.id.clone()),
            destination_id: Some(session.workspace.id.clone()),
            ..Status::default()
        },
    };
    status.team_statuses = saved_team_statuses(
        &store,
        Some(session),
        |policy| published(&policy.destination_id, &policy.revision),
        eligibility
            .filter(|(checked, _)| session.same_grant(checked))
            .map(|(_, result)| result),
    )?;
    if !current() || engine.session().is_none() {
        return Ok(closed());
    }
    Ok(status.with_device_upload_enabled(device_enabled))
}

/// Only signed-in accounts with saved Team folders need this request. Release
/// shared state before making the HTTP request.
fn team_eligibility(app: &AppHandle, generation: u64) -> Result<Option<TeamEligibility>, String> {
    let controller = app.state::<Controller>();
    let current = || controller.account_generation.load(Ordering::Acquire) == generation;
    let mut engine = SharedEngine::new(&controller.engine, generation).with_session_sync_app(app);
    let principal = engine
        .with_engine(|engine| {
            if engine.generation != generation || !current() {
                return None;
            }
            engine
                .session()
                .filter(|session| session.workspace.kind == auth::WorkspaceKind::Personal)
                .cloned()
        })
        .map_err(|_| "Cloud is unavailable.")?;
    let Some(principal) = principal else {
        return Ok(None);
    };
    let store = app.state::<Store>();
    // Let the local status read report setup failures through its usual path.
    if ensure_cloud_setup(&controller.setup_ready, &store).is_err() {
        return Ok(None);
    }
    let policies = store
        .saved_team_sync_policies(
            &principal.user.id,
            &principal.workspace.id,
            &principal.resource,
            &principal.iss,
        )
        .map_err(|_| "Could not read saved team consent.")?;
    if !policies.iter().any(has_folders) {
        return Ok(None);
    }
    let binding = DestinationBinding {
        account_id: principal.user.id.clone(),
        destination_id: principal.workspace.id.clone(),
    };
    let result = engine.eligible_workspaces(&binding, &current);
    Ok(Some((principal, result)))
}

/// Read the current spool and runner state. Call on the sync worker. A local
/// device control can omit Team eligibility because it makes no service request.
pub(super) fn read_exact(
    app: &AppHandle,
    generation: u64,
    eligibility: Option<&TeamEligibility>,
) -> Result<Status, String> {
    let controller = app.state::<Controller>();
    let store = app.state::<Store>();
    let device_enabled = ensure_cloud_setup(&controller.setup_ready, &store)
        .and_then(|()| controller.sync.device_upload_enabled(&store));
    let authority = SharedEngine::new(&controller.engine, generation);
    let account_current = || controller.account_generation.load(Ordering::Acquire) == generation;
    let (active_generation, principal) = authority
        .with_engine(|engine| (engine.generation, engine.session().cloned()))
        .map_err(|_| "Cloud is unavailable.")?;
    if active_generation != generation || !account_current() {
        return Ok(Status {
            status: State::ReauthRequired,
            device_upload_enabled: matches!(device_enabled, Ok(true)),
            ..Status::default()
        });
    }
    let setup_failed = device_enabled.is_err();
    let mut host = controller
        .capture
        .lock()
        .map_err(|_| "Session capture is unavailable.")?;
    let mut runner = controller
        .sync
        .runner
        .lock()
        .map_err(|_| "Cloud sync is unavailable.")?;
    let mut result = runner.report_status(
        &store,
        &mut host,
        &authority,
        setup_failed,
        &account_current,
        |_| {},
    );
    if !setup_failed {
        let mut runners = controller
            .sync
            .team_runners
            .lock()
            .map_err(|_| "Cloud sync is unavailable.")?;
        let eligible = eligibility
            .filter(|(checked, _)| {
                principal
                    .as_ref()
                    .is_some_and(|active| active.same_grant(checked))
            })
            .map(|(_, result)| result);
        result.team_statuses = saved_team_statuses(
            &store,
            principal.as_ref(),
            |policy| {
                let session = principal.as_ref()?;
                if policy.paused || !eligible.is_some_and(Result::is_ok) {
                    return saved_team_runner_status(&runners, session, policy);
                }
                // saved_team_statuses checked membership before this read.
                // Its first status after restart can precede the first Team turn.
                let team = (
                    policy.destination_id.clone(),
                    policy.membership_generation.clone()?,
                );
                let runner = runners
                    .entry((session.user.id.clone(), team.0.clone()))
                    .or_default();
                if runner.team.as_ref() != Some(&team) {
                    *runner = Runner {
                        team: Some(team),
                        ..Runner::default()
                    };
                }
                runner.observe_retry_grant(session);
                Some(runner.report_status(
                    &store,
                    &mut host,
                    &authority,
                    false,
                    &account_current,
                    |_| {},
                ))
            },
            eligible,
        )?;
    }
    let device_enabled = !setup_failed && controller.sync.device_upload_enabled(&store)?;
    if !authority
        .with_engine(|engine| {
            account_current()
                && principal.as_ref().is_none_or(|saved| {
                    engine
                        .session()
                        .is_some_and(|active| active.same_grant(saved))
                })
        })
        .map_err(|_| "Cloud is unavailable.")?
    {
        return Ok(Status {
            status: State::ReauthRequired,
            device_upload_enabled: device_enabled,
            ..Status::default()
        });
    }
    Ok(result.with_device_upload_enabled(device_enabled))
}

/// An identical request reads the latest progress instead of waiting for or
/// restarting its own scan. It still checks exact policy and account authority.
pub(super) fn active_backfill(
    app: &AppHandle,
    binding: &DestinationBinding,
    revision: &str,
    generation: u64,
    current: &dyn Fn() -> bool,
) -> Result<Option<Status>, String> {
    let controller = app.state::<Controller>();
    let published = || {
        Ok::<_, String>(
            controller
                .sync
                .published_status
                .lock()
                .map_err(|_| "Cloud sync is unavailable.")?
                .get(
                    generation,
                    &binding.account_id,
                    &binding.destination_id,
                    Some(revision),
                )
                .cloned(),
        )
    };
    if !published()?.is_some_and(|status| status.storage_known && status.full_sync_in_progress) {
        return Ok(None);
    }
    let mut authority = SharedEngine::new(&controller.engine, generation);
    let principal = authority
        .with_engine(|engine| {
            if engine.generation != generation || !current() {
                return None;
            }
            engine
                .session()
                .filter(|session| session.user.id == binding.account_id)
                .cloned()
        })
        .map_err(|_| "Cloud is unavailable.")?;
    let Some(principal) = principal else {
        return Ok(None);
    };
    let store = app.state::<Store>();
    let policy = retry_policy_for_revision(&store, &principal, binding, revision)?;
    if policy.paused || !controller.sync.device_upload_enabled(&store)? {
        return Ok(None);
    }
    if policy.is_team() {
        // Pausing uploads must not cancel rotation of the account credential.
        let account_current =
            || controller.account_generation.load(Ordering::Acquire) == generation;
        let (membership, _) = eligible_team(
            &mut authority,
            &binding.account_id,
            &binding.destination_id,
            &account_current,
        )?;
        if policy.membership_generation.as_deref() != Some(&membership) {
            return Err("The Team membership changed. Saved work is kept.".into());
        }
    }
    let view = published()?;
    let policy = retry_policy_for_revision(&store, &principal, binding, revision)?;
    if !can_return_sync_status(&authority, &principal, current) || policy.paused {
        return Ok(None);
    }
    Ok(view)
}
