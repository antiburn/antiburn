use std::collections::{BTreeMap, BTreeSet};

use tauri::Manager;

use super::{
    Controller, DestinationBinding, Engine, Policy, Runner, SavedFolder, State, Status, Store,
    auth, capture, emit_status,
};
use crate::cloud::{projects, workspace_grants};

/// Run one exact Team policy per tick using the account engine. Old policies
/// without a membership generation are visible, but never enter this runner.
pub(super) fn turn_team_workspace(
    app: &tauri::AppHandle,
    store: &Store,
    engine: &mut Engine,
    host: &mut capture::Host,
    cache: &mut projects::Cache,
    current: &dyn Fn() -> bool,
    account_current: &dyn Fn() -> bool,
) -> Result<(), String> {
    let controller = app.state::<Controller>();
    let Some(session) = engine.session().cloned() else {
        return Ok(());
    };
    let policies = store
        .saved_team_sync_policies(
            &session.user.id,
            &session.workspace.id,
            &session.resource,
            &session.iss,
        )
        .map_err(|_| "Could not read team folder consent.")?;
    let mut runners = controller
        .sync
        .team_runners
        .lock()
        .map_err(|_| "Cloud sync is unavailable.")?;
    if !policies.iter().any(|policy| {
        policy.membership_generation.is_some() && !policy.paused && !policy.projects.is_empty()
    }) {
        runners.clear();
        return Ok(());
    }
    let binding = DestinationBinding {
        account_id: session.user.id.clone(),
        destination_id: session.workspace.id.clone(),
    };
    let eligible = engine.eligible_workspaces(&binding, account_current);
    if !current() {
        return Ok(());
    }
    let destinations = verified_team_turns(
        &policies,
        &session,
        &mut runners,
        eligible.as_deref().map_err(|error| *error),
        |status| {
            if current() {
                emit_status(app, status.with_device_upload_enabled(true));
            }
        },
    );
    if destinations.is_empty() {
        return Ok(());
    }
    let mut cursor = controller
        .sync
        .team_cursor
        .lock()
        .map_err(|_| "Cloud sync is unavailable.")?;
    let policy = destinations
        .iter()
        .copied()
        .find(|policy| {
            cursor
                .as_ref()
                .is_none_or(|previous| &policy.destination_id > previous)
        })
        .unwrap_or(destinations[0]);
    *cursor = Some(policy.destination_id.clone());
    let Some(generation) = &policy.membership_generation else {
        return Ok(());
    };
    let runner = runners
        .entry((session.user.id.clone(), policy.destination_id.clone()))
        .or_default();
    let team = (policy.destination_id.clone(), generation.clone());
    if runner.team.as_ref() != Some(&team) {
        *runner = Runner {
            team: Some(team),
            ..Runner::default()
        };
    }
    let failed = runner
        .turn(store, host, engine, current, account_current, cache)
        .is_err();
    let live = runner.report_status(store, host, engine, failed, account_current, |_| {});
    if current()
        && engine
            .session()
            .is_some_and(|current_anchor| current_anchor.same_grant(&session))
    {
        emit_status(
            app,
            team_policy_status(policy, Some(live), eligible.as_deref().ok())
                .with_device_upload_enabled(true),
        );
    }
    Ok(())
}

/// A failed lookup is not evidence of removal. Keep scheduling state only for
/// the saved Team binding, but do not return any Team to run without fresh proof.
pub(super) fn verified_team_turns<'a>(
    policies: &'a [Policy],
    session: &auth::Session,
    runners: &mut BTreeMap<(String, String), Runner>,
    eligible: Result<&[auth::EligibleWorkspace], auth::Failure>,
    mut publish: impl FnMut(Status),
) -> Vec<&'a Policy> {
    let destinations = policies
        .iter()
        .filter(|policy| {
            !policy.paused
                && !policy.projects.is_empty()
                && eligible.is_ok_and(|entries| team_has_proof(policy, entries))
        })
        .collect::<Vec<_>>();
    runners.retain(|(account, id), runner| {
        if account != &session.user.id {
            return false;
        }
        if destinations
            .iter()
            .any(|policy| &policy.destination_id == id)
        {
            return true;
        }
        if let Some(policy) = policies.iter().find(|policy| &policy.destination_id == id) {
            if let Err(error) = eligible
                && !policy.paused
                && !policy.projects.is_empty()
                && runner.team.as_ref().is_some_and(|(team, generation)| {
                    team == id && Some(generation) == policy.membership_generation.as_ref()
                })
            {
                let live = runner.last_status.clone().filter(|_| {
                    runner.last_status_origin.as_deref() == Some(&session.resource)
                        && runner.has_retry_grant(session, id)
                });
                let status = runner.backfill_status(
                    team_lookup_failed(policy, live, error),
                    Some(&session.grant_id),
                );
                runner.last_status = Some(status.clone());
                publish(status);
                return true;
            }
            publish(team_policy_status(policy, None, eligible.ok()));
        }
        false
    });
    destinations
}

fn team_has_proof(policy: &Policy, entries: &[auth::EligibleWorkspace]) -> bool {
    policy
        .membership_generation
        .as_ref()
        .is_some_and(|generation| {
            entries.iter().any(|entry| {
                entry.workspace.kind == auth::WorkspaceKind::Team
                    && entry.workspace.id == policy.destination_id
                    && entry.membership_generation.as_ref() == Some(generation)
            })
        })
}

/// Do not present retained counters as authority to retry after a failed lookup.
fn team_lookup_failed(policy: &Policy, live: Option<Status>, error: auth::Failure) -> Status {
    let mut status = team_policy_status(policy, live, None);
    status.status = match error {
        auth::Failure::Offline | auth::Failure::OfflineBeforeSend => State::Offline,
        _ => State::ReauthRequired,
    };
    status.retry_available = false;
    status.upload_progress = None;
    status
}

pub(super) fn saved_team_folder_id(path: &str) -> String {
    format!("saved-{}", projects::group_id("saved-team-folder", path))
}

/// Name exact saved paths so Settings can revoke a rule without rediscovery.
pub(super) fn saved_folders(policy: &Policy) -> Vec<SavedFolder> {
    policy
        .projects
        .iter()
        .map(|project| &project.project_path)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|path| SavedFolder {
            group_id: saved_team_folder_id(path),
            path: path.clone(),
        })
        .collect()
}

/// Restore the local permission even when no current Team proof exists. Show
/// confirmation only with fresh eligibility for the exact Team.
pub(super) fn team_policy_status(
    policy: &Policy,
    live: Option<Status>,
    eligible: Option<&[auth::EligibleWorkspace]>,
) -> Status {
    let generation = eligible
        .into_iter()
        .flatten()
        .find(|entry| {
            entry.workspace.id == policy.destination_id
                && entry.workspace.kind == auth::WorkspaceKind::Team
        })
        .and_then(|entry| entry.membership_generation.as_deref());
    let folder_confirmation_required = !policy.projects.is_empty()
        && generation.is_some_and(|generation| policy.needs_team_membership(generation));
    let mut status = live
        .filter(|value| {
            !folder_confirmation_required
                && value.account_id.as_deref() == Some(&policy.account_id)
                && value.destination_id.as_deref() == Some(&policy.destination_id)
                && value.policy_revision.as_deref() == Some(&policy.revision)
        })
        .unwrap_or(Status {
            status: State::ReauthRequired,
            ..Status::default()
        });
    status.account_id = Some(policy.account_id.clone());
    status.destination_id = Some(policy.destination_id.clone());
    status.consent_version = Some(policy.consent_version.clone());
    status.policy_revision = Some(policy.revision.clone());
    status.workspace_name = policy.workspace_name.clone();
    status.team_statuses.clear();
    status.folder_confirmation_required = folder_confirmation_required;
    status.saved_folders = Some(saved_folders(policy));
    status.paused = policy.paused;
    status.source_confirmation_required = policy.paused;
    status.projects = policy.projects.clone();
    status.project_choices = policy.project_choices.clone();
    status
}

/// Read saved Team consent and recovery for the unexpired Personal principal.
/// Explicit status reads can check eligibility. No provider files are read.
pub(super) fn saved_team_statuses(
    store: &Store,
    anchor: Option<&auth::Session>,
    runners: &BTreeMap<(String, String), Runner>,
    installation: (&mut Engine, &str),
    current: Option<&dyn Fn() -> bool>,
) -> Result<Vec<Status>, String> {
    let Some(anchor) =
        anchor.filter(|session| session.workspace.kind == auth::WorkspaceKind::Personal)
    else {
        return Ok(Vec::new());
    };
    let policies = store
        .saved_team_sync_policies(
            &anchor.user.id,
            &anchor.workspace.id,
            &anchor.resource,
            &anchor.iss,
        )
        .map_err(|_| "Could not read saved team consent.")?;
    let eligible = current
        .filter(|_| policies.iter().any(|policy| !policy.projects.is_empty()))
        .map(|current| {
            let binding = DestinationBinding {
                account_id: anchor.user.id.clone(),
                destination_id: anchor.workspace.id.clone(),
            };
            installation.0.eligible_workspaces(&binding, current)
        });
    let registered = store
        .cloud_workspace_slots(&anchor.iss, &anchor.resource)
        .map_err(|_| "Could not read saved workspace connections.")?;
    let mut statuses: Vec<_> = policies
        .iter()
        .map(|policy| {
            let key = (policy.account_id.clone(), policy.destination_id.clone());
            let live = runners
                .get(&key)
                .filter(|runner| {
                    runner.last_status_origin.as_deref() == Some(&anchor.resource)
                        && runner.has_retry_grant(anchor, &policy.destination_id)
                        && runner.team.as_ref().is_some_and(|(id, generation)| {
                            id == &policy.destination_id
                                && Some(generation) == policy.membership_generation.as_ref()
                        })
                })
                .and_then(|runner| runner.last_status.clone());
            let mut status = match &eligible {
                Some(Ok(entries)) => {
                    let live = live.filter(|_| team_has_proof(policy, entries));
                    team_policy_status(policy, live, Some(entries))
                }
                Some(Err(error)) => team_lookup_failed(policy, live, *error),
                None => team_policy_status(policy, live, None),
            };
            status.recovery = Some(if registered.contains(&key) {
                workspace_grants::recovery(installation.0, installation.1, &key)
            } else {
                Default::default()
            });
            status
        })
        .collect();
    // The browser can lose its callback before the user saves any folder consent.
    // Report recovery for that slot without creating or implying a policy.
    for key in registered {
        if key.0 != anchor.user.id
            || key.1 == anchor.workspace.id
            || policies.iter().any(|policy| policy.destination_id == key.1)
        {
            continue;
        }
        let recovery = workspace_grants::recovery(installation.0, installation.1, &key);
        if recovery.local_reset_available || recovery.remote_revocation_unconfirmed {
            statuses.push(Status {
                status: State::ReauthRequired,
                account_id: Some(key.0),
                destination_id: Some(key.1),
                recovery: Some(recovery),
                ..Status::default()
            });
        }
    }
    Ok(statuses)
}
