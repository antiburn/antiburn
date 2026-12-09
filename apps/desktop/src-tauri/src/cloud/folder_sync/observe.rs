//! Convert provider reads to durable Cloud routing observations.

use super::{
    Access, SavedEditor,
    sources::{ListedSource, SourceRead, read_source},
};
use crate::cloud::{
    folder_catalog::{FolderAccess, inspect_folder, inspect_route_folders, missing_route_folder},
    repository_checkout::{CheckoutOrigin, lookup_checkout_origin},
    repository_origin::RepositoryOrigin,
    work::BlockingWork,
};
use antiburn_cloud_capture::{Limits, ProjectSelection, activity::ActivityEvidence};
use antiburn_cloud_sync::{
    policy::{
        Activity, CoverageGap, FolderEvidence, ObservationFence, PolicySnapshot, RepositoryId,
        RouteEvidence, Routing, SourceEvidence, resolve,
    },
    queue::{FolderProof, Queue, SourceObservation},
};
use std::{
    collections::{BTreeSet, HashSet},
    path::{Path, PathBuf},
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
    source: ListedSource,
    limits: Limits,
    reads: &BlockingWork,
) -> Result<Option<SourceObservation>, CoverageGap> {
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
    let read = {
        let app = app.clone();
        let limits = limits.clone();
        reads
            .run(move || {
                let controller = app.state::<crate::cloud::Controller>();
                let path = source.locator.location.clone();
                let current = || {
                    controller
                        .account_generation
                        .load(std::sync::atomic::Ordering::Acquire)
                        == generation
                        && antiburn_local::discovery::source_path_access(&path).is_allowed()
                };
                read_source(source, &limits, &current)
                    .map_err(|_| "Could not verify the session source.".into())
            })
            .await
    };
    let Ok(read) = read else {
        queue
            .abandon_observation(fence)
            .await
            .map_err(|_| CoverageGap::StorageUnavailable)?;
        return Err(CoverageGap::SourceAccess);
    };
    Ok(Some(
        make_observation(read, saved, policy, limits, reads, fence, read_at_ms).await,
    ))
}

async fn make_observation(
    read: SourceRead,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
    limits: Limits,
    reads: &BlockingWork,
    fence: ObservationFence,
    read_at_ms: i64,
) -> SourceObservation {
    let SourceRead {
        locator,
        candidate,
        project,
        activity,
        pi_routing,
        file_generation,
    } = read;
    let mut routes = Vec::new();
    let mut capture_folders = Vec::new();
    let mut folder_proofs = BTreeSet::new();
    let mut pi_origin_cwd = None;
    let mut routes_complete = project.scan_complete();

    for path in project.project_paths() {
        match cwd_route(path, saved, policy).await {
            Ok(Some((evidence, proofs))) => {
                capture_folders.push(path.to_owned());
                folder_proofs.extend(proofs);
                routes.push(RouteEvidence::OwnedCwd(evidence));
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
        || !serde_json::to_vec(&(&capture_folders, &folder_proofs))
            .is_ok_and(|encoded| encoded.len() <= 24 * 1024)
    {
        routes_complete = false;
    }
    if !routes_complete {
        routes.clear();
        capture_folders.clear();
        folder_proofs.clear();
        pi_origin_cwd = None;
    }
    let activity = match activity {
        ActivityEvidence::Verified {
            latest_unix_millis,
            fingerprint,
        } => Some(Activity {
            id: fingerprint,
            unix_millis: latest_unix_millis,
            first_read_at_ms: read_at_ms,
        }),
        _ => None,
    };
    let mut evidence = SourceEvidence {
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
        let version = reads
            .run(move || {
                let selection = ProjectSelection::new(folders)
                    .map_err(|_| "Could not verify the session folder.")?;
                let mut admitted = selection
                    .admit_with_limits(&candidate, &limits)
                    .map_err(|_| "Could not verify the session source.")?
                    .ok_or("Could not verify the session folder.")?;
                admitted
                    .capture_version(&limits)
                    .map_err(|_| "Could not verify the session version.".into())
            })
            .await;
        version.unwrap_or_default()
    };
    if source_version.is_empty() {
        evidence.activity = None;
    }
    SourceObservation {
        fence,
        source_id,
        locator,
        source_version,
        evidence,
        capture_folders,
        folder_proofs: folder_proofs.into_iter().collect(),
        pi_origin_cwd,
    }
}

/// Use the exact live directory and the verified Git boundary. Never use
/// ancestry across an unreviewed checkout, a link, or an unreadable directory.
async fn cwd_route(
    path: &Path,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
) -> Result<Option<(FolderEvidence, Vec<FolderProof>)>, ()> {
    let grants = HashSet::new();
    let folder = inspect_folder(path, &grants).await;
    match folder.access {
        FolderAccess::Missing => return Ok(None),
        FolderAccess::Ready if folder.path == path => {}
        _ => return Err(()),
    }
    let checkout = match lookup_checkout_origin(path).await {
        CheckoutOrigin::Plain => None,
        CheckoutOrigin::UnverifiedGit => return Err(()),
        CheckoutOrigin::Verified { checkout, .. } => Some(checkout),
    };
    let proofs = inspect_route_folders(path.to_owned(), checkout)
        .await
        .ok_or(())?;
    if proofs
        .first()
        .is_none_or(|proof| proof.directory_id != folder.id.as_str())
    {
        return Err(());
    }
    let folders = proofs
        .iter()
        .map(|proof| folder_key(proof, saved, policy))
        .collect::<Result<_, _>>()?;
    Ok(Some((
        FolderEvidence {
            folders,
            checkout_origin: None,
        },
        proofs,
    )))
}

fn folder_key(
    proof: &FolderProof,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
) -> Result<String, ()> {
    let mut choices = saved
        .folders
        .iter()
        .filter(|(id, folder)| folder.path == proof.path && policy.choices.contains_key(*id));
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

fn historical_path_is_under(cwd: &Path, folder: &Path) -> bool {
    #[cfg(target_os = "macos")]
    {
        // A missing path cannot tell us which spelling the volume would open.
        fn normalize(path: &Path) -> PathBuf {
            let folded = PathBuf::from(path.to_string_lossy().to_lowercase());
            for alias in ["/etc", "/tmp", "/var"] {
                if let Ok(suffix) = folded.strip_prefix(alias) {
                    return Path::new("/private").join(&alias[1..]).join(suffix);
                }
            }
            folded
        }
        let cwd = normalize(cwd);
        let folder = normalize(folder);
        let mut path = cwd.components();
        folder.components().all(|component| {
            path.next().is_some_and(|part| {
                // The file system can treat distinct Unicode spellings as equal.
                part == component
                    || !part.as_os_str().to_string_lossy().is_ascii()
                    || !component.as_os_str().to_string_lossy().is_ascii()
            })
        })
    }
    #[cfg(not(target_os = "macos"))]
    cwd.starts_with(folder)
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
