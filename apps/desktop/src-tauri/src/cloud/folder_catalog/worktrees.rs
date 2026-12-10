use std::{
    ffi::OsStr,
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    Folder, FolderAccess,
    access::{AccessPolicy, DirectoryIdentity, EntryKind, bounded_path},
};

const MAX_REGISTRATIONS: usize = 512;
const MAX_POINTER_BYTES: usize = 8192;
pub(super) const CHECK_TIME: Duration = Duration::from_secs(2);

/// Result of checking live linked worktrees for a local checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeCount {
    NotRepository,
    /// Live linked worktrees only. The stored repository count includes the main checkout.
    Exact(u32),
    /// The registration or time limit prevented a complete count.
    Incomplete,
    /// Access failed or the Git layout could not be verified.
    Unavailable,
}

pub(super) fn count(policy: &AccessPolicy, folder: &Folder, deadline: Instant) -> WorktreeCount {
    if folder.access != FolderAccess::Ready {
        return WorktreeCount::Unavailable;
    }
    match check(policy, folder, deadline, MAX_REGISTRATIONS) {
        Ok(Some(count)) => WorktreeCount::Exact(count),
        Ok(None) => WorktreeCount::NotRepository,
        Err(failure) => failure,
    }
}

/// Read Git's registration and checkout pointers directly. A Git process
/// could follow configuration or worktree paths outside the access policy.
fn check(
    policy: &AccessPolicy,
    folder: &Folder,
    deadline: Instant,
    registration_limit: usize,
) -> Result<Option<u32>, WorktreeCount> {
    require_time(deadline)?;
    let (checked, _) = policy
        .inspect_directory(&folder.path)
        .map_err(|_| WorktreeCount::Unavailable)?;
    if checked.id != folder.id {
        return Err(WorktreeCount::Unavailable);
    }
    let common = common_directory(policy, &checked.path)?;
    require_time(deadline)?;
    let Some(common) = common else {
        return Ok(None);
    };
    let common_id = policy
        .directory_identity(&common)
        .map_err(|_| WorktreeCount::Unavailable)?;
    let registrations = common.join("worktrees");
    let kind = marker_kind(policy, &registrations)?;
    require_time(deadline)?;
    match kind {
        None => {
            recheck_common(policy, &common, &common_id)?;
            require_time(deadline)?;
            return Ok(Some(0));
        }
        Some(EntryKind::Directory) => {}
        Some(_) => return Err(WorktreeCount::Unavailable),
    }
    let (_, entries) = policy
        .open_directory(&registrations)
        .map_err(|_| WorktreeCount::Unavailable)?;
    let mut count = 0;
    let mut entries = entries.enumerate();
    loop {
        require_time(deadline)?;
        let Some((index, entry)) = entries.next() else {
            recheck_common(policy, &common, &common_id)?;
            require_time(deadline)?;
            return Ok(Some(count));
        };
        if index == registration_limit {
            return Err(WorktreeCount::Incomplete);
        }
        let (path, kind) = entry.map_err(|_| WorktreeCount::Unavailable)?;
        if kind == EntryKind::Link {
            return Err(WorktreeCount::Unavailable);
        }
        if kind == EntryKind::Directory && live_checkout(policy, &common, &path)?.is_some() {
            count += 1;
        }
    }
}

fn recheck_common(
    policy: &AccessPolicy,
    common: &Path,
    id: &DirectoryIdentity,
) -> Result<(), WorktreeCount> {
    match policy.directory_identity(common) {
        Ok(current) if current == *id => Ok(()),
        _ => Err(WorktreeCount::Unavailable),
    }
}

fn common_directory(
    policy: &AccessPolicy,
    checkout: &Path,
) -> Result<Option<PathBuf>, WorktreeCount> {
    let marker = checkout.join(".git");
    let Some(kind) = marker_kind(policy, &marker)? else {
        return Ok(None);
    };
    let common = if kind == EntryKind::Directory {
        if marker_kind(policy, &marker.join("commondir"))?.is_some() {
            return Err(WorktreeCount::Unavailable);
        }
        verify_head(policy, &marker)?;
        marker
    } else if kind == EntryKind::File {
        let git_dir = checkout_reference(policy, checkout, &marker)?;
        let (git_dir, _) = policy
            .open_directory(&git_dir)
            .map_err(|_| WorktreeCount::Unavailable)?;
        let registrations = git_dir.parent().ok_or(WorktreeCount::Unavailable)?;
        if registrations.file_name() != Some(OsStr::new("worktrees")) {
            return Err(WorktreeCount::Unavailable);
        }
        let common = registrations.parent().ok_or(WorktreeCount::Unavailable)?;
        if live_checkout(policy, common, &git_dir)?.as_deref() != Some(checkout) {
            return Err(WorktreeCount::Unavailable);
        }
        common.to_path_buf()
    } else {
        return Err(WorktreeCount::Unavailable);
    };
    for name in ["objects", "refs"] {
        policy
            .open_directory(&common.join(name))
            .map_err(|_| WorktreeCount::Unavailable)?;
    }
    Ok(Some(common))
}

/// A live registration needs a readable checkout with the exact reverse
/// pointer. A registration with no `gitdir`, a removed checkout, or a new
/// clone in its place does not count.
fn live_checkout(
    policy: &AccessPolicy,
    common: &Path,
    registration: &Path,
) -> Result<Option<PathBuf>, WorktreeCount> {
    let Some(bytes) = policy
        .read_regular(&registration.join("gitdir"), MAX_POINTER_BYTES)
        .map_err(|_| WorktreeCount::Unavailable)?
    else {
        return Ok(None);
    };
    let marker = pointer(registration, &bytes, b"")?;
    if marker.file_name() != Some(OsStr::new(".git")) {
        return Err(WorktreeCount::Unavailable);
    }
    let checkout = marker.parent().ok_or(WorktreeCount::Unavailable)?;
    let (checkout, _) = match policy.open_directory(checkout) {
        Ok(directory) => directory,
        Err(FolderAccess::Missing) => return Ok(None),
        Err(_) => return Err(WorktreeCount::Unavailable),
    };
    let marker = checkout.join(".git");
    match marker_kind(policy, &marker)? {
        Some(EntryKind::File) => {}
        None | Some(EntryKind::Directory) => return Ok(None),
        Some(_) => return Err(WorktreeCount::Unavailable),
    }
    let reference = checkout_reference(policy, &checkout, &marker)?;
    let (reference, _) = match policy.open_directory(&reference) {
        Ok(directory) => directory,
        Err(FolderAccess::Missing) => return Ok(None),
        Err(_) => return Err(WorktreeCount::Unavailable),
    };
    if reference != registration {
        return Ok(None);
    }
    let bytes = read_required(policy, &registration.join("commondir"))?;
    let declared_common = pointer(registration, &bytes, b"")?;
    let (declared_common, _) = policy
        .open_directory(&declared_common)
        .map_err(|_| WorktreeCount::Unavailable)?;
    if declared_common != common {
        return Err(WorktreeCount::Unavailable);
    }
    verify_head(policy, registration)?;
    Ok(Some(checkout))
}

fn marker_kind(policy: &AccessPolicy, marker: &Path) -> Result<Option<EntryKind>, WorktreeCount> {
    policy.kind(marker).map_err(|_| WorktreeCount::Unavailable)
}

fn checkout_reference(
    policy: &AccessPolicy,
    checkout: &Path,
    marker: &Path,
) -> Result<PathBuf, WorktreeCount> {
    let bytes = read_required(policy, marker)?;
    pointer(checkout, &bytes, b"gitdir: ")
}

fn read_required(policy: &AccessPolicy, path: &Path) -> Result<Vec<u8>, WorktreeCount> {
    policy
        .read_regular(path, MAX_POINTER_BYTES)
        .map_err(|_| WorktreeCount::Unavailable)?
        .ok_or(WorktreeCount::Unavailable)
}

fn verify_head(policy: &AccessPolicy, git_dir: &Path) -> Result<(), WorktreeCount> {
    let bytes = read_required(policy, &git_dir.join("HEAD"))?;
    let head = line(&bytes)?;
    if head
        .strip_prefix("ref: refs/")
        .is_some_and(|name| !name.is_empty())
        || (matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        Ok(())
    } else {
        Err(WorktreeCount::Unavailable)
    }
}

/// Allow leading `..` in Git's relative pointers. Do not collapse `name/..`:
/// following it could pass through a symlink.
fn pointer(base: &Path, bytes: &[u8], prefix: &[u8]) -> Result<PathBuf, WorktreeCount> {
    let value = bytes
        .strip_prefix(prefix)
        .ok_or(WorktreeCount::Unavailable)?;
    let path = Path::new(line(value)?);
    let mut resolved = if path.is_absolute() {
        PathBuf::new()
    } else {
        base.to_path_buf()
    };
    let mut started = path.is_absolute();
    for component in path.components() {
        match component {
            Component::ParentDir if !started && resolved.pop() => {}
            Component::CurDir if !started => {}
            Component::Prefix(_) | Component::RootDir if path.is_absolute() => {
                resolved.push(component.as_os_str());
            }
            Component::Normal(name) => {
                started = true;
                resolved.push(name);
            }
            _ => return Err(WorktreeCount::Unavailable),
        }
    }
    if bounded_path(&resolved) {
        Ok(resolved)
    } else {
        Err(WorktreeCount::Unavailable)
    }
}

fn line(bytes: &[u8]) -> Result<&str, WorktreeCount> {
    let bytes = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| WorktreeCount::Unavailable)?;
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(WorktreeCount::Unavailable);
    }
    Ok(text)
}

fn require_time(deadline: Instant) -> Result<(), WorktreeCount> {
    if Instant::now() < deadline {
        Ok(())
    } else {
        Err(WorktreeCount::Incomplete)
    }
}

#[cfg(test)]
#[path = "../tests/folder_catalog_worktree_tests.rs"]
mod tests;
