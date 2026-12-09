//! Convert provider reads to durable Cloud routing observations.

use super::{
    Access, SavedEditor,
    sources::{ListedSource, SourceRead, read_source},
};
use crate::cloud::{
    folder_catalog::{FolderAccess, inspect_folder, inspect_write_parent},
    repository_checkout::{CheckoutOrigin, lookup_checkout_origin},
    repository_origin::RepositoryOrigin,
    work::BlockingWork,
};
use antiburn_cloud_capture::{
    Limits, ProjectSelection, activity::ActivityEvidence, routing::RepositoryActionTarget,
};
use antiburn_cloud_sync::{
    policy::{
        Activity, CoverageGap, FolderEvidence, ObservationFence, PolicySnapshot, RepositoryId,
        RouteEvidence, Routing, SourceEvidence, resolve,
    },
    queue::{Queue, SourceObservation},
};
use std::{
    collections::{BTreeMap, HashSet},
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
    let mut routes_complete = project.scan_complete();
    let known: BTreeMap<_, _> = saved
        .folders
        .iter()
        .filter_map(|(id, folder)| Some((folder.directory_id.as_deref()?, id.as_str())))
        .collect();

    for path in project.project_paths() {
        match cwd_route(path, &known).await {
            Ok(Some((evidence, path))) => {
                capture_folders.push(path);
                routes.push(RouteEvidence::OwnedCwd(evidence));
            }
            Ok(None) => {}
            Err(()) => routes_complete = false,
        }
    }
    if let Some(pi) = pi_routing {
        if capture_folders.is_empty()
            && routes_complete
            && !saved
                .folders
                .values()
                .any(|folder| folder.path == pi.recorded_cwd)
            && let Some(proof) = pi.git_origin
            && let Some(origin) = repository(&proof.fetch_url)
        {
            routes.push(RouteEvidence::PiOrigin(
                FolderEvidence {
                    folders: Vec::new(),
                    checkout_origin: Some(origin),
                },
                proof,
            ));
        }
        for action in pi.repository_actions {
            let RepositoryActionTarget::GitFetch { url, .. } = &action;
            if let Some(target) = repository(url) {
                routes.push(RouteEvidence::PiFetch(target, action));
            }
        }
        for write in pi.successful_writes {
            let Some(parent) = inspect_write_parent(&write.path).await else {
                continue;
            };
            match cwd_route(&parent.path, &known).await {
                Ok(Some((evidence, _))) => routes.push(RouteEvidence::PiWrite(evidence, write)),
                Ok(None) => {}
                Err(()) => routes_complete = false,
            }
        }
    }
    if !serde_json::to_vec(&routes).is_ok_and(|encoded| encoded.len() <= 8 * 1024) {
        routes.clear();
        routes_complete = false;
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
    }
}

/// Use the exact live directory and the verified Git boundary. Never use
/// ancestry across an unreviewed checkout, a link, or an unreadable directory.
async fn cwd_route(
    path: &Path,
    known: &BTreeMap<&str, &str>,
) -> Result<Option<(FolderEvidence, PathBuf)>, ()> {
    let grants = HashSet::new();
    let folder = inspect_folder(path, &grants).await;
    match folder.access {
        FolderAccess::Missing => return Ok(None),
        FolderAccess::Ready => {}
        _ => return Err(()),
    }
    let mut folders = vec![folder_key(&folder, known)];
    let origin = match lookup_checkout_origin(&folder.path).await {
        CheckoutOrigin::Plain => None,
        CheckoutOrigin::UnverifiedGit => return Err(()),
        CheckoutOrigin::Verified { checkout, origin } => {
            if checkout != folder.path {
                let checkout = inspect_folder(&checkout, &grants).await;
                if checkout.access != FolderAccess::Ready {
                    return Err(());
                }
                folders.push(folder_key(&checkout, known));
            }
            origin.map(|origin| RepositoryId(origin.as_label().into()))
        }
    };
    let current = inspect_folder(path, &grants).await;
    if current.access != FolderAccess::Ready || current.id != folder.id {
        return Err(());
    }
    Ok(Some((
        FolderEvidence {
            folders,
            checkout_origin: origin,
        },
        folder.path,
    )))
}

fn folder_key(
    folder: &crate::cloud::folder_catalog::Folder,
    known: &BTreeMap<&str, &str>,
) -> String {
    known
        .get(folder.id.as_str())
        .copied()
        .unwrap_or(folder.id.as_str())
        .into()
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
