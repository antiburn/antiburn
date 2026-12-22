//! Convert provider reads to durable Cloud routing observations.

use super::{
    Access, SavedEditor,
    source_scan::matches_open_store,
    sources::{ListedSource, SourceRead, read_source},
};
use crate::cloud::{
    Controller,
    folder_catalog::{FolderAccess, inspect_route_folders, missing_route_folder, route_directory},
    repository_checkout::{is_git_metadata_path, lookup_checkout_origin},
    repository_origin::RepositoryOrigin,
    session_sync::IndexedBinding,
    work::BlockingWork,
};
use antiburn_cloud_capture::{Candidate, Limits, ProjectSelection, activity::ActivityEvidence};
use antiburn_cloud_sync::policy::{PolicyOwner, PolicyStore};
use antiburn_cloud_sync::{
    policy::{
        Activity, CoverageGap, FolderEvidence, ObservationFence, PolicySnapshot, RepositoryId,
        RouteEvidence, Routing, SourceEvidence, historical_path_is_under, resolve,
    },
    queue::{FolderProof, LiveOriginProof, Queue, SourceObservation},
};
use std::{collections::BTreeSet, path::Path};
use tauri::{AppHandle, Manager};

/// Keep the bounded page's read evidence until lookup decides which exports to measure.
pub(super) struct Pending {
    pub observation: SourceObservation,
    pub candidate: Candidate,
    pub measurement: Option<antiburn_cloud_capture::LookupMeasurement>,
    binding: Option<IndexedBinding>,
    measure: bool,
}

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
) -> Result<Option<Pending>, CoverageGap> {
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
    let policy_revision = policy.revision;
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
    prepare((source, read_at_ms, binding), saved, policy, fence, queue)
        .await
        .map(Some)
}

/// Bind a verified lookup without measuring an export for other destinations.
pub(super) async fn bind_preview(
    app: &AppHandle,
    account: &Access,
    pending: &Pending,
) -> Result<(), CoverageGap> {
    let Some(binding) = pending.binding.clone() else {
        return Ok(());
    };
    let digest = pending
        .observation
        .lookup_digest()
        .ok_or(CoverageGap::IncompleteEvidence)?;
    let handle = app.clone();
    let owner = account.owner.clone();
    let generation = account.generation;
    let source_id = pending.observation.source_id.clone();
    app.state::<Controller>()
        .sync_work
        .run(move || {
            super::super::session_sync::bind_observation(
                &handle,
                &owner,
                generation,
                binding,
                &source_id,
                &format!("lookup-v1:{digest}"),
            )
        })
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)
}

/// Keep the page pending until Sessions can use the restored receipt.
pub(super) async fn finish(
    app: &AppHandle,
    account: &Access,
    pending: Pending,
    limits: Limits,
    restored: bool,
) -> Result<SourceObservation, CoverageGap> {
    if restored {
        bind_preview(app, account, &pending).await?;
    }
    let reads = &app.state::<Controller>().sync_work;
    let generation = account.generation;
    let binding = pending.binding.clone();
    let observation = measure(pending, limits, reads).await;
    if let Some(binding) = binding
        && !observation.source_version.is_empty()
    {
        let measured = observation.source_version.clone();
        let handle = app.clone();
        let owner = account.owner.clone();
        let source_id = observation.source_id.clone();
        if reads
            .run(move || {
                super::super::session_sync::bind_observation(
                    &handle, &owner, generation, binding, &source_id, &measured,
                )
            })
            .await
            .is_err()
        {
            tracing::warn!("Could not save the session Cloud observation");
        }
    }
    Ok(observation)
}

/// The editor saves the home proof and its approvals in one transaction.
/// A stale or paused scan must skip title admission.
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
async fn prepare(
    (read, read_at_ms, binding): (SourceRead, i64, Option<IndexedBinding>),
    saved: &SavedEditor,
    policy: &PolicySnapshot,
    fence: ObservationFence,
    queue: &Queue,
) -> Result<Pending, CoverageGap> {
    let SourceRead {
        locator,
        candidate,
        project,
        activity,
        relationship,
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
    let measure = file_generation.is_none()
        && !capture_folders.is_empty()
        && matches!(resolve(policy, &evidence), Routing::Matched(destinations) if !destinations.is_empty());
    let mut observation = SourceObservation {
        fence,
        source_id,
        locator,
        source_version: file_generation.unwrap_or_default(),
        verified_no_work: false,
        title_fingerprint,
        evidence,
        capture_folders,
        recorded_cwds: Some(recorded_cwds.clone()),
        folder_proofs: folder_proofs.into_iter().collect(),
        pi_origin_cwd,
    };
    if observation.bind_relationship(&relationship).is_err() {
        queue
            .abandon_observation(observation.fence)
            .await
            .map_err(|_| CoverageGap::StorageUnavailable)?;
        return Err(CoverageGap::IncompleteEvidence);
    }
    let indexed = binding.clone();
    if measure
        && queue
            .verify_accepted_activity_if(
                policy,
                &mut observation,
                move |tx, owner, source, version| match &indexed {
                    Some(binding) => binding.matches_version(tx, owner, source, version),
                    None => Ok(true),
                },
            )
            .await
            .is_err()
    {
        queue
            .abandon_observation(observation.fence)
            .await
            .map_err(|_| CoverageGap::StorageUnavailable)?;
        return Err(CoverageGap::StorageUnavailable);
    }
    Ok(Pending {
        observation,
        candidate,
        measurement: None,
        binding,
        measure,
    })
}

async fn measure(pending: Pending, limits: Limits, reads: &BlockingWork) -> SourceObservation {
    let Pending {
        mut observation,
        candidate,
        measure,
        ..
    } = pending;
    if measure && !observation.verified_no_work && observation.source_version.is_empty() {
        let recorded_cwds = observation.recorded_cwds.clone().unwrap_or_default();
        let folders = observation.capture_folders.clone();
        let version = reads
            .run(move || {
                let selection = ProjectSelection::new(folders)
                    .map_err(|_| "Could not verify the session folder.")?;
                let (mut admitted, current_cwds) = selection
                    .admit_for_routing(&candidate, &limits)
                    .map_err(|_| "Could not verify the session source.")?
                    .ok_or("Could not verify the session folder.")?;
                if current_cwds != recorded_cwds {
                    return Err("The recorded session folders changed.".into());
                }
                admitted
                    .capture_version(&limits)
                    .map_err(|_| "Could not verify the session version.".into())
            })
            .await;
        observation.source_version = version.unwrap_or_default();
    }
    observation
}

#[cfg(test)]
pub(super) async fn make_observation(
    input: (SourceRead, i64, Option<IndexedBinding>),
    saved: &SavedEditor,
    policy: &PolicySnapshot,
    limits: Limits,
    reads: &BlockingWork,
    fence: ObservationFence,
    queue: &Queue,
) -> Result<SourceObservation, CoverageGap> {
    let pending = prepare(input, saved, policy, fence, queue).await?;
    Ok(measure(pending, limits, reads).await)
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
    let before = match route_directory(path).await {
        Err(FolderAccess::Missing) => return Ok(None),
        Ok(directory) => directory,
        Err(_) => return Err(()),
    };
    let (checkout, origin) = lookup_checkout_origin(path).await.route()?;
    let proofs = inspect_route_folders(path.to_owned(), checkout)
        .await
        .ok_or(())?;
    if route_directory(path).await != Ok(before) {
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
    match super::selection::choice_at(saved, policy, &proof.path)? {
        Some(choice) => Ok(choice.id.clone()),
        None if policy.choices.contains_key(&proof.directory_id) => Err(()),
        None => Ok(proof.directory_id.clone()),
    }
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

#[cfg(test)]
#[path = "tests/observe_integration_tests.rs"]
mod tests;
