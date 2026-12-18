//! Check the live directory identities used by Cloud folder routes.

use super::{
    FILESYSTEM_SLOTS, FolderAccess, INSPECT_TIME,
    access::{AccessPolicy, EntryKind},
    background_grants,
};
use crate::cloud::repository_checkout::{is_git_metadata_path, lookup_checkout_origin};
use crate::store::cloud_capture::valid_project_path;
use antiburn_cloud_sync::{
    policy::route_paths_equal,
    queue::{Delivery, FolderProof},
};
use std::{
    collections::HashSet,
    io::ErrorKind,
    path::{Path, PathBuf},
};
use tokio::time::{Instant, timeout_at};

/// Compare only within a single route read. This identity never enters a proof.
#[derive(PartialEq, Eq)]
pub(in crate::cloud) struct RouteDirectory(super::access::DirectoryIdentity);

/// Guard the lookup of a Git origin against a swap of the directory it describes.
pub(in crate::cloud) async fn route_directory(path: &Path) -> Result<RouteDirectory, FolderAccess> {
    let deadline = Instant::now() + INSPECT_TIME;
    let Ok(Ok(permit)) = timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
        return Err(FolderAccess::Unavailable);
    };
    let path = path.to_owned();
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let access = background_access();
        let folder = access.inspect_folder(&path)?;
        if !route_paths_equal(&folder.path, &path) {
            return Err(FolderAccess::Unsupported);
        }
        access.directory_identity(&path).map(RouteDirectory)
    });
    timeout_at(deadline, task)
        .await
        .map_err(|_| FolderAccess::Unavailable)?
        .map_err(|_| FolderAccess::Unavailable)?
}

/// Open each directory in nearest-first order. Stop at the verified checkout
/// root. An unreadable or changed boundary invalidates the read.
pub(in crate::cloud) async fn inspect_route_folders(
    cwd: PathBuf,
    checkout: Option<PathBuf>,
) -> Option<Vec<FolderProof>> {
    let deadline = Instant::now() + INSPECT_TIME;
    let permit = timeout_at(deadline, FILESYSTEM_SLOTS.acquire())
        .await
        .ok()?
        .ok()?;
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let access = background_access();
        let mut proofs = Vec::new();
        for path in cwd.ancestors() {
            if Instant::now() >= deadline {
                return None;
            }
            let proof = inspect_proof(&access, path)?;
            if proof.checkout_root
                != checkout
                    .as_deref()
                    .is_some_and(|checkout| route_paths_equal(checkout, path))
            {
                return None;
            }
            let stop = proof.checkout_root;
            proofs.push(proof);
            if stop {
                break;
            }
        }
        if checkout.is_some() && !proofs.last()?.checkout_root {
            return None;
        }
        Some(proofs)
    });
    timeout_at(deadline, task).await.ok()?.ok()?
}

/// Confirm that a missing CWD is absent, rather than an unreadable directory,
/// another file type, or a link. Use the background folder access policy.
pub(in crate::cloud) async fn missing_route_folder(path: PathBuf) -> bool {
    let deadline = Instant::now() + INSPECT_TIME;
    let Ok(Ok(permit)) = timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
        return false;
    };
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        Instant::now() < deadline && folder_is_missing(&background_access(), &path)
    });
    matches!(timeout_at(deadline, task).await, Ok(Ok(true)))
}

/// Reopen the exact path and check the boundary. Older proofs contain a
/// boot-specific directory ID that cannot establish access. A pinned Pi repository
/// action uses no live folder. A historical Pi origin requires continued absence.
pub(in crate::cloud) fn verify_delivery_folders(
    delivery: &Delivery,
    granted_dirs: &HashSet<String>,
) -> bool {
    let access = AccessPolicy::new(
        antiburn_local::paths::home_dir(),
        background_grants(granted_dirs.clone()),
    );
    if let Some(path) = &delivery.pi_origin_cwd {
        return folder_is_missing(&access, path);
    }
    delivery.approved_folders.iter().all(|cwd| {
        delivery
            .folder_proofs
            .iter()
            .any(|proof| route_paths_equal(&proof.path, cwd))
    }) && delivery.folder_proofs.iter().all(|proof| {
        inspect_proof(&access, &proof.path).is_some_and(|current| {
            route_paths_equal(&current.path, &proof.path)
                && current.checkout_root == proof.checkout_root
        })
    })
}

/// Recheck the live Git origin before dispatch. A missing or changed checkout
/// cannot send content.
pub(in crate::cloud) async fn verify_delivery_live_origins(delivery: &Delivery) -> bool {
    for proof in &delivery.live_origins {
        let Ok(before) = route_directory(&proof.checkout.path).await else {
            return false;
        };
        if !matches!(
            lookup_checkout_origin(&proof.cwd).await.verified_checkout(),
            Some((checkout, Some(origin)))
                if route_paths_equal(&checkout, &proof.checkout.path)
                    && origin.as_label() == proof.repository.0
        ) || route_directory(&proof.checkout.path).await != Ok(before)
        {
            return false;
        }
    }
    true
}

fn background_access() -> AccessPolicy {
    AccessPolicy::new(antiburn_local::paths::home_dir(), HashSet::new())
}

fn inspect_proof(access: &AccessPolicy, path: &Path) -> Option<FolderProof> {
    if cfg!(windows) && is_git_metadata_path(path) {
        return None;
    }
    let folder = access.inspect_folder(path).ok()?;
    if !route_paths_equal(&folder.path, path) {
        return None;
    }
    let checkout_root = match access.kind(&path.join(".git")).ok()? {
        Some(EntryKind::File | EntryKind::Directory) => true,
        None => false,
        _ => return None,
    };
    if folder.has_git_marker != checkout_root {
        return None;
    }
    Some(FolderProof {
        path: folder.path,
        directory_id: folder.id.as_str().into(),
        checkout_root,
    })
}

fn folder_is_missing(access: &AccessPolicy, path: &Path) -> bool {
    if !path.to_str().is_some_and(valid_project_path) || access.check(path).is_err() {
        return false;
    }
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    let missing = super::unix_paths::open_directory(path)
        .is_err_and(|error| error.kind() == ErrorKind::NotFound);
    #[cfg(windows)]
    let missing =
        std::fs::symlink_metadata(path).is_err_and(|error| error.kind() == ErrorKind::NotFound);
    missing
}

#[cfg(test)]
#[path = "tests/route_integration_tests.rs"]
mod tests;
