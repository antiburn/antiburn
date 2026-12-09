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
const MAX_CONFIG_BYTES: usize = 64 * 1024;
pub(super) const CHECK_TIME: Duration = Duration::from_secs(2);

/// Result of checking live linked worktrees for a local checkout.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorktreeCount {
    NotRepository,
    Exact(u32),
    /// The registration or time limit prevented a complete count.
    Incomplete,
    /// Access failed or the Git layout could not be verified.
    Unavailable,
}

/// An incomplete check cannot retire an existing suggestion. An excluded
/// checkout points into a protected location and must stay out of suggestions.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CheckoutCheck {
    Verified,
    NotCheckout,
    Excluded,
    Incomplete,
}

enum CheckoutError {
    Invalid,
    Protected,
    Unavailable,
}

impl From<FolderAccess> for CheckoutError {
    fn from(access: FolderAccess) -> Self {
        match access {
            FolderAccess::RequiresGrant(_) => Self::Protected,
            _ => Self::Unavailable,
        }
    }
}

impl From<CheckoutError> for WorktreeCount {
    fn from(_: CheckoutError) -> Self {
        Self::Unavailable
    }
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

/// Verify a checkout for display without launching Git or looking for an
/// ancestor checkout. All metadata reads use the caller's folder access rules.
pub(super) fn check_checkout(policy: &AccessPolicy, folder: &Folder) -> CheckoutCheck {
    let check = || -> Result<(), CheckoutError> {
        let Some((git, common)) = checkout_metadata(policy, &folder.path)? else {
            return Err(CheckoutError::Invalid);
        };
        for (path, allow_bare) in [
            (common.join("config"), git != common),
            (git.join("config.worktree"), false),
        ] {
            let config = policy.read_regular(&path, MAX_CONFIG_BYTES)?;
            if config.is_some_and(|bytes| !config_allows_checkout(&bytes, allow_bare)) {
                return Err(CheckoutError::Unavailable);
            }
        }
        if policy.inspect_folder(&folder.path)?.id != folder.id {
            return Err(CheckoutError::Unavailable);
        }
        Ok(())
    };
    match check() {
        Ok(()) => CheckoutCheck::Verified,
        Err(CheckoutError::Invalid) => CheckoutCheck::NotCheckout,
        Err(CheckoutError::Protected) => CheckoutCheck::Excluded,
        Err(CheckoutError::Unavailable) => CheckoutCheck::Incomplete,
    }
}

/// Accept local config that cannot redirect the worktree. Skip includes and
/// continued lines because this check must not read another config file.
fn config_allows_checkout(bytes: &[u8], allow_bare: bool) -> bool {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return false;
    };
    let mut core = false;
    for line in text.trim_start_matches('\u{feff}').lines() {
        let mut line = line.trim();
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        if line.ends_with('\\') || line.contains('\0') {
            return false;
        }
        if let Some(section) = line.strip_prefix('[') {
            let Some((section, rest)) = section.split_once(']') else {
                return false;
            };
            let name = section
                .split([' ', '\t', '.'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            if matches!(name.as_str(), "include" | "includeif") {
                return false;
            }
            core = name == "core";
            line = rest.trim_start();
        }
        if !core {
            continue;
        }
        let key = line.split([' ', '\t', '=']).next().unwrap_or_default();
        if key.eq_ignore_ascii_case("worktree") {
            return false;
        }
        if !allow_bare && key.eq_ignore_ascii_case("bare") {
            let value = line[key.len()..]
                .trim_start()
                .strip_prefix('=')
                .and_then(|value| value.split(['#', ';']).next())
                .unwrap_or_default()
                .trim();
            if !value.eq_ignore_ascii_case("false") && !matches!(value, "0" | "no" | "off") {
                return false;
            }
        }
    }
    true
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
    let common = checkout_metadata(policy, &checked.path)?;
    require_time(deadline)?;
    let Some((_, common)) = common else {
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
        let kind = kind
            .verified(policy, &path)
            .map_err(|_| WorktreeCount::Unavailable)?;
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

fn checkout_metadata(
    policy: &AccessPolicy,
    checkout: &Path,
) -> Result<Option<(PathBuf, PathBuf)>, CheckoutError> {
    let marker = checkout.join(".git");
    let Some(kind) = marker_kind(policy, &marker)? else {
        return Ok(None);
    };
    let (git, common) = if kind == EntryKind::Directory {
        if marker_kind(policy, &marker.join("commondir"))?.is_some() {
            return Err(CheckoutError::Unavailable);
        }
        verify_head(policy, &marker)?;
        (marker.clone(), marker)
    } else if kind == EntryKind::File {
        let git_dir = checkout_reference(policy, checkout, &marker)?;
        let (git_dir, _) = policy.open_directory(&git_dir)?;
        let registrations = git_dir.parent().ok_or(CheckoutError::Unavailable)?;
        if registrations.file_name() != Some(OsStr::new("worktrees")) {
            return Err(CheckoutError::Unavailable);
        }
        let common = registrations.parent().ok_or(CheckoutError::Unavailable)?;
        if live_checkout(policy, common, &git_dir)?.as_deref() != Some(checkout) {
            return Err(CheckoutError::Unavailable);
        }
        let common = common.to_path_buf();
        (git_dir, common)
    } else {
        return Err(CheckoutError::Invalid);
    };
    for name in ["objects", "refs"] {
        let path = common.join(name);
        if marker_kind(policy, &path)?.is_none() {
            return Err(CheckoutError::Invalid);
        }
        policy.open_directory(&path)?;
    }
    Ok(Some((git, common)))
}

/// A live registration needs a readable checkout with the exact reverse
/// pointer. A removed checkout or a new clone in its place does not count.
fn live_checkout(
    policy: &AccessPolicy,
    common: &Path,
    registration: &Path,
) -> Result<Option<PathBuf>, CheckoutError> {
    let bytes = read_required(policy, &registration.join("gitdir"))?;
    let marker = pointer(registration, &bytes, b"")?;
    if marker.file_name() != Some(OsStr::new(".git")) {
        return Err(CheckoutError::Unavailable);
    }
    let checkout = marker.parent().ok_or(CheckoutError::Unavailable)?;
    let (checkout, _) = match policy.open_directory(checkout) {
        Ok(directory) => directory,
        Err(FolderAccess::Missing) => return Ok(None),
        Err(access) => return Err(access.into()),
    };
    let marker = checkout.join(".git");
    match marker_kind(policy, &marker)? {
        Some(EntryKind::File) => {}
        None | Some(EntryKind::Directory) => return Ok(None),
        Some(_) => return Err(CheckoutError::Unavailable),
    }
    let reference = checkout_reference(policy, &checkout, &marker)?;
    let (reference, _) = match policy.open_directory(&reference) {
        Ok(directory) => directory,
        Err(FolderAccess::Missing) => return Ok(None),
        Err(access) => return Err(access.into()),
    };
    if reference != registration {
        return Ok(None);
    }
    let bytes = read_required(policy, &registration.join("commondir"))?;
    let declared_common = pointer(registration, &bytes, b"")?;
    let (declared_common, _) = policy.open_directory(&declared_common)?;
    if declared_common != common {
        return Err(CheckoutError::Unavailable);
    }
    verify_head(policy, registration)?;
    Ok(Some(checkout))
}

fn marker_kind(policy: &AccessPolicy, marker: &Path) -> Result<Option<EntryKind>, CheckoutError> {
    policy.kind(marker).map_err(CheckoutError::from)
}

fn checkout_reference(
    policy: &AccessPolicy,
    checkout: &Path,
    marker: &Path,
) -> Result<PathBuf, CheckoutError> {
    let bytes = read_required(policy, marker)?;
    pointer(checkout, &bytes, b"gitdir: ")
}

fn read_required(policy: &AccessPolicy, path: &Path) -> Result<Vec<u8>, CheckoutError> {
    policy
        .read_regular(path, MAX_POINTER_BYTES)?
        .ok_or(CheckoutError::Invalid)
}

fn verify_head(policy: &AccessPolicy, git_dir: &Path) -> Result<(), CheckoutError> {
    let bytes = read_required(policy, &git_dir.join("HEAD"))?;
    let head = line(&bytes)?;
    if head
        .strip_prefix("ref: refs/")
        .is_some_and(|name| !name.is_empty())
        || (matches!(head.len(), 40 | 64) && head.bytes().all(|byte| byte.is_ascii_hexdigit()))
    {
        Ok(())
    } else {
        Err(CheckoutError::Invalid)
    }
}

/// Allow leading `..` in Git's relative pointers. Do not collapse `name/..`:
/// following it could pass through a symlink.
fn pointer(base: &Path, bytes: &[u8], prefix: &[u8]) -> Result<PathBuf, CheckoutError> {
    let value = bytes.strip_prefix(prefix).ok_or(CheckoutError::Invalid)?;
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
            _ => return Err(CheckoutError::Unavailable),
        }
    }
    if bounded_path(&resolved) {
        Ok(resolved)
    } else {
        Err(CheckoutError::Unavailable)
    }
}

fn line(bytes: &[u8]) -> Result<&str, CheckoutError> {
    let bytes = bytes
        .strip_suffix(b"\r\n")
        .or_else(|| bytes.strip_suffix(b"\n"))
        .unwrap_or(bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| CheckoutError::Unavailable)?;
    if text.is_empty() || text.chars().any(char::is_control) {
        return Err(CheckoutError::Invalid);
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
