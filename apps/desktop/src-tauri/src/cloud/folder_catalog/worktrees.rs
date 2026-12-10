use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::{OsStr, OsString},
    path::{Component, Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    Folder, FolderAccess, FolderId,
    access::{AccessPolicy, DirectoryIdentity, EntryKind, bounded_path, same_directory_name},
};
use crate::cloud::repository_origin::RepositoryOrigin;

const MAX_REGISTRATIONS: usize = 512;
const MAX_POINTER_BYTES: usize = 8192;
const MAX_CONFIG_BYTES: usize = 64 * 1024;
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

#[derive(PartialEq, Eq, PartialOrd, Ord)]
struct CommonDirectory {
    path: PathBuf,
    identity: DirectoryIdentity,
}

struct Checkout {
    common: CommonDirectory,
    repository: Option<(RepositoryOrigin, OsString)>,
    identity: DirectoryIdentity,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
enum CheckoutGroup<'a> {
    Origin(&'a str),
    CommonDirectory(&'a CommonDirectory),
}

/// A current editor row and its expected native directory identity.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::cloud) struct CheckoutCandidate {
    pub(in crate::cloud) editor_id: FolderId,
    pub(in crate::cloud) directory_id: FolderId,
    pub(in crate::cloud) path: PathBuf,
}

/// Display evidence for one verified checkout. The primary ID is another row
/// in the same snapshot. Each row carries the same exact group count when
/// available, so a separately selected secondary row can display it.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::cloud) struct CheckoutDisplay {
    pub(in crate::cloud) primary_id: Option<FolderId>,
    pub(in crate::cloud) same_origin_as_primary: bool,
    pub(in crate::cloud) verified_origin: bool,
    pub(in crate::cloud) count: Option<u32>,
}

/// Display groups for the checked prefix. The remaining candidates are unknown.
pub(in crate::cloud) struct CheckoutScan {
    pub(in crate::cloud) rows: BTreeMap<FolderId, CheckoutDisplay>,
    pub(in crate::cloud) checked: usize,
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

/// Group verified fetch origins across clones for display. A checkout with no
/// verified origin can only group with other such checkouts in its common directory.
/// The deadline can stop verification before all candidates have been checked.
pub(super) fn display(
    policy: &AccessPolicy,
    candidates: Vec<CheckoutCandidate>,
    deadline: Instant,
) -> CheckoutScan {
    let mut checkouts = Vec::new();
    let mut checked = 0;
    for candidate in candidates {
        if Instant::now() >= deadline {
            break;
        }
        let verified = verify_checkout(policy, &candidate.path, &candidate.directory_id);
        if Instant::now() >= deadline {
            break;
        }
        checked += 1;
        if let Ok(Some(checkout)) = verified {
            checkouts.push((candidate, checkout));
        }
    }
    let mut groups = BTreeMap::<_, Vec<_>>::new();
    for (candidate, checkout) in &checkouts {
        let (group, name_matches) = checkout.repository.as_ref().map_or(
            (CheckoutGroup::CommonDirectory(&checkout.common), false),
            |(origin, name)| {
                (
                    CheckoutGroup::Origin(origin.as_label()),
                    Some(name.as_os_str()) == candidate.path.file_name(),
                )
            },
        );
        // An epoch timestamp does not establish a usable checkout age.
        let birthdate = (!checkout.identity.created.is_zero()).then_some(checkout.identity.created);
        groups.entry(group).or_default().push((
            (
                !name_matches,
                birthdate.is_none(),
                birthdate,
                &candidate.path,
                &candidate.editor_id,
            ),
            &checkout.common,
        ));
    }

    let mut display = BTreeMap::new();
    let mut counts = BTreeMap::new();
    for (group, mut members) in groups {
        members.sort_unstable_by_key(|(rank, _)| *rank);
        let ((_, _, _, _, primary), _) = members[0];
        let common_directories: BTreeSet<_> = members.iter().map(|(_, common)| *common).collect();
        let count = common_directories
            .into_iter()
            .try_fold(0_u32, |sum, common| {
                let count = *counts.entry(common).or_insert_with(|| {
                    count_registrations(policy, common, deadline, MAX_REGISTRATIONS).ok()
                });
                sum.checked_add(count?)
            });
        for ((_, _, _, _, id), _) in members {
            let verified_origin = matches!(group, CheckoutGroup::Origin(_));
            display.insert(
                id.clone(),
                CheckoutDisplay {
                    primary_id: (id != primary).then(|| primary.clone()),
                    same_origin_as_primary: id != primary && verified_origin,
                    verified_origin,
                    count,
                },
            );
        }
    }
    CheckoutScan {
        rows: display,
        checked,
    }
}

/// Verify a checkout for display without launching Git or looking for an
/// ancestor checkout. All metadata reads use the caller's folder access rules.
pub(super) fn check_checkout(policy: &AccessPolicy, folder: &Folder) -> CheckoutCheck {
    match verify_checkout(policy, &folder.path, &folder.id) {
        Ok(Some(_)) => CheckoutCheck::Verified,
        Ok(None) | Err(CheckoutError::Invalid) => CheckoutCheck::NotCheckout,
        Err(CheckoutError::Protected) => CheckoutCheck::Excluded,
        Err(CheckoutError::Unavailable) => CheckoutCheck::Incomplete,
    }
}

/// Bind the checkout and common metadata to guarded directory identities.
/// Do not use the local repository name as evidence of a shared directory.
fn verify_checkout(
    policy: &AccessPolicy,
    path: &Path,
    expected: &FolderId,
) -> Result<Option<Checkout>, CheckoutError> {
    let marker = path.join(".git");
    let Some(kind) = marker_kind(policy, &marker)? else {
        return Ok(None);
    };
    let identity = policy.directory_identity(path)?;
    if &FolderId::verified(path, &identity) != expected {
        return Err(CheckoutError::Unavailable);
    }
    let (git, common) = checkout_metadata(policy, path, marker, kind)?;
    let config = verify_config(policy, &common.path.join("config"), git != common.path)?;
    let worktree_config = verify_config(policy, &git.join("config.worktree"), false)?;
    if policy.directory_identity(path)? != identity
        || policy.directory_identity(&common.path)? != common.identity
    {
        return Err(CheckoutError::Unavailable);
    }
    let repository = config
        .as_deref()
        .and_then(|config| fetch_repository(config, worktree_config.as_deref()));
    Ok(Some(Checkout {
        common,
        repository,
        identity,
    }))
}

fn verify_config(
    policy: &AccessPolicy,
    path: &Path,
    allow_bare: bool,
) -> Result<Option<Vec<u8>>, CheckoutError> {
    let bytes = policy.read_regular(path, MAX_CONFIG_BYTES)?;
    if bytes
        .as_deref()
        .is_some_and(|bytes| !config_allows_checkout(bytes, allow_bare))
    {
        return Err(CheckoutError::Unavailable);
    }
    Ok(bytes)
}

/// Read one supported fetch origin and its name for display. A worktree
/// config that can change the URL leaves both unknown.
fn fetch_repository(
    config: &[u8],
    worktree_config: Option<&[u8]>,
) -> Option<(RepositoryOrigin, OsString)> {
    if let Some(worktree_config) = worktree_config
        && fetch_url(worktree_config, true)?.is_some()
    {
        return None;
    }
    let url = fetch_url(config, false)??;
    let mut value = url.as_bytes().to_vec();
    value.push(0);
    let origin = RepositoryOrigin::from_fetch_urls(&value)?;
    let name = url.rsplit(['/', ':']).next()?;
    Some((origin, name.strip_suffix(".git").unwrap_or(name).into()))
}

/// Distinguish a missing URL from a section or value we cannot classify.
fn fetch_url(bytes: &[u8], worktree_config: bool) -> Option<Option<&str>> {
    let mut origin = false;
    let mut url = None;
    for line in std::str::from_utf8(bytes)
        .ok()?
        .trim_start_matches('\u{feff}')
        .lines()
    {
        let line = line.trim();
        if let Some(header) = line.strip_prefix('[') {
            if worktree_config
                && header
                    .split([' ', '\t', '.', ']'])
                    .next()
                    .is_some_and(|name| name.eq_ignore_ascii_case("url"))
            {
                return None;
            }
            origin = origin_section(header)?;
        } else if origin {
            let key = line.split([' ', '\t', '=']).next().unwrap_or_default();
            if !key.eq_ignore_ascii_case("url") {
                continue;
            }
            let value = line[key.len()..].trim_start().strip_prefix('=')?.trim();
            if url.replace(value).is_some() {
                return None;
            }
        }
    }
    Some(url)
}

/// Git folds case in the legacy dotted subsection form. A quoted subsection
/// keeps its case. Reject syntax we cannot classify without Git.
fn origin_section(header: &str) -> Option<bool> {
    let (section, trailing) = header.split_once(']')?;
    let trailing = trailing.trim_start();
    if !trailing.is_empty() && !trailing.starts_with(['#', ';']) {
        return None;
    }
    let section = section.trim_end();
    if section.eq_ignore_ascii_case("remote.origin") {
        return Some(true);
    }
    let Some((name, subsection)) = section.split_once([' ', '\t']) else {
        return Some(false);
    };
    if !name.eq_ignore_ascii_case("remote") {
        return Some(false);
    }
    let subsection = subsection.trim().strip_prefix('"')?.strip_suffix('"')?;
    if subsection.contains(['\\', '"']) {
        return None;
    }
    Some(subsection == "origin")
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
    if !policy
        .inspect_folder(&folder.path)
        .is_ok_and(|current| current.id == folder.id)
    {
        return Err(WorktreeCount::Unavailable);
    }
    let Some(checkout) = verify_checkout(policy, &folder.path, &folder.id)? else {
        require_time(deadline)?;
        return Ok(None);
    };
    count_registrations(policy, &checkout.common, deadline, registration_limit).map(Some)
}

fn count_registrations(
    policy: &AccessPolicy,
    common: &CommonDirectory,
    deadline: Instant,
    registration_limit: usize,
) -> Result<u32, WorktreeCount> {
    require_time(deadline)?;
    let registrations = common.path.join("worktrees");
    let kind = marker_kind(policy, &registrations)?;
    require_time(deadline)?;
    match kind {
        None => {
            recheck_common(policy, &common.path, &common.identity)?;
            require_time(deadline)?;
            return Ok(0);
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
            recheck_common(policy, &common.path, &common.identity)?;
            require_time(deadline)?;
            return Ok(count);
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
        if kind == EntryKind::Directory
            && live_checkout(policy, &common.path, &path, None)?.is_some()
        {
            verify_config(policy, &path.join("config.worktree"), false)?;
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
    marker: PathBuf,
    kind: EntryKind,
) -> Result<(PathBuf, CommonDirectory), CheckoutError> {
    let (git, path) = if kind == EntryKind::Directory {
        (marker.clone(), marker)
    } else if kind == EntryKind::File {
        let git_dir = checkout_reference(policy, checkout, &marker)?;
        policy.lexical_check(&git_dir)?;
        if git_dir.parent().and_then(Path::file_name) != Some(OsStr::new("worktrees")) {
            return Err(CheckoutError::Unavailable);
        }
        let (git_dir, _) = policy.open_directory(&git_dir)?;
        let registrations = git_dir.parent().ok_or(CheckoutError::Unavailable)?;
        if registrations.file_name() != Some(OsStr::new("worktrees")) {
            return Err(CheckoutError::Unavailable);
        }
        let common = registrations.parent().ok_or(CheckoutError::Unavailable)?;
        let common = common.to_path_buf();
        (git_dir, common)
    } else {
        return Err(CheckoutError::Invalid);
    };
    let identity = policy.directory_identity(&path)?;
    for name in ["objects", "refs"] {
        let entry = path.join(name);
        if marker_kind(policy, &entry)?.is_none() {
            return Err(CheckoutError::Invalid);
        }
        policy.open_directory(&entry)?;
    }
    if git == path {
        if marker_kind(policy, &git.join("commondir"))?.is_some() {
            return Err(CheckoutError::Unavailable);
        }
        verify_head(policy, &git)?;
    } else if live_checkout(policy, &path, &git, Some(checkout))?.as_deref() != Some(checkout) {
        return Err(CheckoutError::Unavailable);
    }
    Ok((git, CommonDirectory { path, identity }))
}

/// A live registration needs a readable checkout with the exact reverse
/// pointer. A registration with no `gitdir`, a removed checkout, or a new
/// clone in its place does not count.
fn live_checkout(
    policy: &AccessPolicy,
    common: &Path,
    registration: &Path,
    expected_checkout: Option<&Path>,
) -> Result<Option<PathBuf>, CheckoutError> {
    let Some(bytes) = policy.read_regular(&registration.join("gitdir"), MAX_POINTER_BYTES)? else {
        return Ok(None);
    };
    let marker = pointer(registration, &bytes, b"")?;
    if marker.file_name() != Some(OsStr::new(".git")) {
        return Err(CheckoutError::Unavailable);
    }
    let checkout = marker.parent().ok_or(CheckoutError::Unavailable)?;
    policy.lexical_check(checkout)?;
    if expected_checkout.is_some_and(|expected| !same_directory_name(checkout, expected)) {
        return Ok(None);
    }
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
    policy.lexical_check(&reference)?;
    if !same_directory_name(&reference, registration) {
        return Ok(None);
    }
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
    policy.lexical_check(&declared_common)?;
    if !same_directory_name(&declared_common, common) {
        return Err(CheckoutError::Unavailable);
    }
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
