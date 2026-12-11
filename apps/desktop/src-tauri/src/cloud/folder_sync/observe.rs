//! Convert provider reads to durable Cloud routing observations.

use super::{
    Access, SavedEditor,
    source_scan::matches_open_store,
    sources::{ListedSource, SourceRead, read_source},
};
#[cfg(not(windows))]
use crate::cloud::repository_checkout::lookup_checkout_origin;
use crate::cloud::{
    Controller,
    folder_catalog::{FolderAccess, inspect_folder, inspect_route_folders, missing_route_folder},
    repository_checkout::is_git_metadata_path,
    repository_origin::RepositoryOrigin,
    work::BlockingWork,
};
use antiburn_cloud_capture::{Limits, ProjectSelection, activity::ActivityEvidence};
#[cfg(unix)]
use antiburn_cloud_sync::policy::{PolicyOwner, PolicyStore};
use antiburn_cloud_sync::{
    policy::{
        Activity, CoverageGap, FolderEvidence, ObservationFence, PolicySnapshot, RepositoryId,
        RouteEvidence, Routing, SourceEvidence, historical_path_is_under, resolve,
        route_paths_equal,
    },
    queue::{FolderProof, LiveOriginProof, Queue, SourceObservation},
};
use std::{
    collections::{BTreeSet, HashSet},
    path::Path,
};
use tauri::{AppHandle, Manager};

/// Check one candidate under an observation fence. If the store is busy, retain
/// the input cursor. An unreadable source leaves a coverage gap.
pub(super) async fn observe(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
    (source, root): (ListedSource, &Path),
    limits: Limits,
) -> Result<Option<SourceObservation>, CoverageGap> {
    let controller = app.state::<Controller>();
    let reads = &controller.sync_work;
    let source_id = source.source_id().to_owned();
    let Some(fence) = queue
        .begin_observation(&account.owner, &source_id)
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)?
    else {
        return Ok(None);
    };
    let read_at_ms = unix_millis();
    let app = app.clone();
    let generation = account.generation;
    let owner = account.owner.clone();
    #[cfg(unix)]
    let policy_revision = policy.revision;
    #[cfg(unix)]
    let codex_title_home = saved
        .codex_title_homes
        .get(&source.locator.source_scope_id)
        .cloned();
    let read = {
        let app = app.clone();
        let limits = limits.clone();
        let root = root.to_owned();
        reads
            .run(move || {
                let controller = app.state::<crate::cloud::Controller>();
                let locator = source.locator.clone();
                let current = || {
                    controller
                        .account_generation
                        .load(std::sync::atomic::Ordering::Acquire)
                        == generation
                        && antiburn_local::discovery::source_path_access(&locator.location)
                            .is_allowed()
                };
                Ok((|| {
                    if !matches_open_store(&owner, &locator, &source.candidate) {
                        return Err(None);
                    }
                    let binding = super::super::session_sync::indexed_binding(
                        &app.state::<crate::store::Store>(),
                        &locator,
                        &source.candidate,
                        &root,
                    )
                    .ok()
                    .flatten();
                    let read =
                        read_source(source, &limits, &current).map_err(|(_, activity)| activity)?;
                    if !matches_open_store(&owner, &locator, &read.candidate) {
                        return Err(Some(read.activity));
                    }
                    #[cfg(unix)]
                    let read = {
                        let mut read = read;
                        read.title_fingerprint = super::source_scan::observe_title(
                            &app,
                            &owner,
                            &locator,
                            &read.candidate,
                            || {
                                codex_title_home.as_ref().filter(|_| {
                                    let store = app.state::<crate::store::Store>();
                                    store.lock().transaction().is_ok_and(|tx| {
                                        codex_title_policy_is_current(&tx, &owner, policy_revision)
                                    })
                                })
                            },
                            &limits,
                            &current,
                        )
                        .and_then(|section| {
                            antiburn_cloud_capture::title::fingerprint(
                                &section,
                                &locator.native_session_id,
                            )
                            .map(str::to_owned)
                        });
                        read
                    };
                    let binding = binding.filter(|before| {
                        super::super::session_sync::indexed_binding(
                            &app.state::<crate::store::Store>(),
                            &locator,
                            &read.candidate,
                            &root,
                        )
                        .ok()
                        .flatten()
                        .as_ref()
                            == Some(before)
                    });
                    Ok((read, binding))
                })())
            })
            .await
    };
    let (source, binding) = match read {
        Ok(Ok(read)) => read,
        Ok(Err(activity)) => {
            if let Some(activity) = activity {
                save_read_activity(queue, &fence, activity, read_at_ms).await?;
            }
            queue
                .abandon_observation(fence)
                .await
                .map_err(|_| CoverageGap::StorageUnavailable)?;
            return Err(CoverageGap::SourceAccess);
        }
        Err(_) => {
            queue
                .interrupt_observation(fence)
                .await
                .map_err(|_| CoverageGap::StorageUnavailable)?;
            return Err(CoverageGap::SourceAccess);
        }
    };
    let observation = make_observation(
        (source, read_at_ms),
        saved,
        policy,
        limits,
        reads,
        fence,
        queue,
    )
    .await?;
    if let Some(binding) = binding {
        let handle = app.clone();
        let owner = account.owner.clone();
        let source_id = observation.source_id.clone();
        let source_version = observation.source_version.clone();
        if reads
            .run(move || {
                super::super::session_sync::bind_observation(
                    &handle,
                    &owner,
                    generation,
                    binding,
                    &source_id,
                    &source_version,
                )
            })
            .await
            .is_err()
        {
            tracing::warn!("Could not save the session Cloud observation");
        }
    }
    Ok(Some(observation))
}

/// The editor saves the home proof and its approvals in one transaction.
/// A stale or paused scan must skip title admission.
#[cfg(unix)]
pub(super) fn codex_title_policy_is_current(
    tx: &rusqlite::Transaction<'_>,
    owner: &PolicyOwner,
    revision: i64,
) -> bool {
    PolicyStore::revision(tx, owner).is_ok_and(|current| current == revision)
        && Queue::paused_in(tx, owner).is_ok_and(|paused| !paused)
}

/// Save the first-read boundary before measuring an export or checking CWDs.
/// The caller must submit the observation under this same read fence.
pub(super) async fn make_observation(
    (read, read_at_ms): (SourceRead, i64),
    saved: &SavedEditor,
    policy: &PolicySnapshot,
    limits: Limits,
    reads: &BlockingWork,
    fence: ObservationFence,
    queue: &Queue,
) -> Result<SourceObservation, CoverageGap> {
    let SourceRead {
        locator,
        candidate,
        project,
        activity,
        pi_routing,
        file_generation,
        title_fingerprint,
    } = read;
    let activity = save_read_activity(queue, &fence, activity, read_at_ms).await?;
    let mut routes = Vec::new();
    let mut capture_folders = Vec::new();
    let mut folder_proofs = BTreeSet::new();
    let mut pi_origin_cwd = None;
    let mut routes_complete = project.scan_complete();
    let mut recorded_cwds = project.project_paths().to_vec();

    for path in project.project_paths() {
        match cwd_route(path, saved, policy).await {
            Ok(Some(CwdRoute {
                routes: mut cwd_routes,
                proofs,
            })) => {
                capture_folders.push(path.to_owned());
                folder_proofs.extend(proofs);
                routes.append(&mut cwd_routes);
            }
            Ok(None) => {}
            Err(()) => {
                routes_complete = false;
                break;
            }
        }
        if capture_folders.len() > 100 || folder_proofs.len() > 128 {
            routes_complete = false;
            break;
        }
    }
    if let Some(pi) = pi_routing {
        if capture_folders.is_empty()
            && routes_complete
            && let Some(proof) = pi.git_origin
            && let Some(origin) = repository(&proof.fetch_url)
            && missing_route_folder(pi.recorded_cwd.clone()).await
        {
            pi_origin_cwd = Some(pi.recorded_cwd.clone());
            routes.push(RouteEvidence::PiOrigin(
                historical_origin_route(&pi.recorded_cwd, saved, policy, origin),
                proof,
            ));
        }
        for action in pi.repository_actions {
            if let Some(target) = repository(action.repository_url()) {
                routes.push(RouteEvidence::PiRepositoryAction(target, action));
            }
        }
        // A Pi write records a lexical target. Today's directory cannot prove
        // which directory the tool wrote to.
    }
    if !serde_json::to_vec(&routes).is_ok_and(|encoded| encoded.len() <= 8 * 1024)
        || !serde_json::to_vec(&(&capture_folders, &folder_proofs, &recorded_cwds))
            .is_ok_and(|encoded| encoded.len() <= 24 * 1024)
    {
        routes_complete = false;
    }
    if !routes_complete {
        routes.clear();
        capture_folders.clear();
        recorded_cwds.clear();
        folder_proofs.clear();
        pi_origin_cwd = None;
    }
    let evidence = SourceEvidence {
        source_scope: locator.source_scope_id.clone(),
        read_at_ms,
        activity,
        routes,
        routes_complete,
    };
    let source_id = candidate.source_id().to_owned();
    let source_version = if let Some(version) = file_generation {
        version
    } else if capture_folders.is_empty()
        || !matches!(resolve(policy, &evidence), Routing::Matched(destinations) if !destinations.is_empty())
    {
        String::new()
    } else {
        let folders = capture_folders.clone();
        let routed_cwds = recorded_cwds.clone();
        let version = reads
            .run(move || {
                let selection = ProjectSelection::new(folders)
                    .map_err(|_| "Could not verify the session folder.")?;
                let (mut admitted, current_cwds) = selection
                    .admit_for_routing(&candidate, &limits)
                    .map_err(|_| "Could not verify the session source.")?
                    .ok_or("Could not verify the session folder.")?;
                if current_cwds != routed_cwds {
                    return Err("The recorded session folders changed.".into());
                }
                admitted
                    .capture_version(&limits)
                    .map_err(|_| "Could not verify the session version.".into())
            })
            .await;
        version.unwrap_or_default()
    };
    Ok(SourceObservation {
        fence,
        source_id,
        locator,
        source_version,
        title_fingerprint,
        evidence,
        capture_folders,
        recorded_cwds: Some(recorded_cwds),
        folder_proofs: folder_proofs.into_iter().collect(),
        pi_origin_cwd,
    })
}

async fn save_read_activity(
    queue: &Queue,
    fence: &ObservationFence,
    activity: ActivityEvidence,
    read_at_ms: i64,
) -> Result<Option<Activity>, CoverageGap> {
    let activity = match activity {
        ActivityEvidence::Verified {
            latest_unix_millis,
            fingerprint,
        } => Some(Activity {
            id: fingerprint,
            unix_millis: latest_unix_millis,
            first_read_at_ms: read_at_ms,
        }),
        ActivityEvidence::Unknown => None,
    };
    match queue
        .record_observed_activity(fence, activity, read_at_ms)
        .await
    {
        Ok(activity) => Ok(activity),
        Err(_) => {
            let _ = queue.interrupt_observation(fence.clone()).await;
            Err(CoverageGap::StorageUnavailable)
        }
    }
}

/// Use the exact live directory and the verified Git boundary. Never use
/// ancestry across an unreviewed checkout, a link, or an unreadable directory.
struct CwdRoute {
    routes: Vec<RouteEvidence>,
    proofs: Vec<FolderProof>,
}

async fn cwd_route(
    path: &Path,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
) -> Result<Option<CwdRoute>, ()> {
    if cfg!(windows) && is_git_metadata_path(path) {
        return Err(());
    }
    let grants = HashSet::new();
    let folder = inspect_folder(path, &grants).await;
    match folder.access {
        FolderAccess::Missing => return Ok(None),
        FolderAccess::Ready if route_paths_equal(&folder.path, path) => {}
        _ => return Err(()),
    }
    #[cfg(not(windows))]
    let (checkout, origin) = lookup_checkout_origin(path).await.route()?;
    // Windows has no verified Git-origin lookup. Its folder proof still stops
    // at a Git marker, so a parent approval cannot cross into a checkout.
    #[cfg(windows)]
    let (checkout, origin): (_, Option<RepositoryOrigin>) = (None, None);
    let proofs = inspect_route_folders(path.to_owned(), checkout)
        .await
        .ok_or(())?;
    if proofs
        .first()
        .is_none_or(|proof| proof.directory_id != folder.id.as_str())
    {
        return Err(());
    }
    let folders: Vec<_> = proofs
        .iter()
        .map(|proof| folder_key(proof, saved, policy))
        .collect::<Result<_, _>>()?;
    let mut routes = vec![RouteEvidence::OwnedCwd(FolderEvidence {
        folders: folders.clone(),
        checkout_origin: None,
    })];
    if let Some(origin) = origin {
        let checkout = proofs
            .last()
            .filter(|proof| proof.checkout_root)
            .ok_or(())?;
        routes.push(RouteEvidence::LiveCheckoutOrigin {
            folders,
            proof: LiveOriginProof {
                cwd: path.to_owned(),
                checkout: checkout.clone(),
                repository: RepositoryId(origin.as_label().into()),
            },
        });
    }
    Ok(Some(CwdRoute { routes, proofs }))
}

fn folder_key(
    proof: &FolderProof,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
) -> Result<String, ()> {
    let mut choices = saved.folders.iter().filter(|(id, folder)| {
        route_paths_equal(&folder.path, &proof.path) && policy.choices.contains_key(*id)
    });
    let mut mismatched = false;
    for (id, folder) in &mut choices {
        if folder.directory_id.as_ref() == Some(&proof.directory_id) {
            return Ok(id.clone());
        }
        mismatched = true;
    }
    if mismatched {
        return Err(());
    }
    Ok(proof.directory_id.clone())
}

/// A historical route can use a repository approval only where it does not
/// bypass an existing folder choice. Compare paths for this restriction only.
fn historical_origin_route(
    cwd: &Path,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
    origin: RepositoryId,
) -> FolderEvidence {
    let folders = saved
        .folders
        .iter()
        .filter(|(id, folder)| {
            policy.choices.contains_key(*id) && historical_path_is_under(cwd, &folder.path)
        })
        .map(|(id, _)| id.clone())
        .collect();
    FolderEvidence {
        folders,
        checkout_origin: Some(origin),
    }
}

fn repository(value: &str) -> Option<RepositoryId> {
    let mut bytes = value.as_bytes().to_vec();
    bytes.push(0);
    RepositoryOrigin::from_fetch_urls(&bytes).map(|origin| RepositoryId(origin.as_label().into()))
}

pub(super) fn unix_millis() -> i64 {
    let now = time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000;
    i64::try_from(now).unwrap_or(i64::MAX)
}

#[cfg(all(test, unix))]
#[path = "tests/observe_integration_tests.rs"]
mod tests;
