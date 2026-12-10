//! Find local work folders without consulting the session index or changing consent.

pub(super) mod access;
mod roots;
mod route;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) mod unix_paths;
mod walk;
mod worktrees;

pub use roots::FolderRoots;
pub(super) use route::{
    inspect_route_folders, missing_route_folder, verify_delivery_folders,
    verify_delivery_live_origins,
};
pub use worktrees::WorktreeCount;
pub(super) use worktrees::{CheckoutCandidate, CheckoutDisplay};

use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use tokio::{
    sync::Semaphore,
    task::JoinHandle,
    time::{Instant, timeout_at},
};
use walk::Walk;

const PAGE_VISITS: usize = 128;
const PAGE_TIME: Duration = Duration::from_millis(100);
const INSPECT_TIME: Duration = Duration::from_secs(2);
const PICK_TIME: Duration = Duration::from_secs(120);
const STALL_TIME: Duration = Duration::from_secs(2);
static FILESYSTEM_SLOTS: Semaphore = Semaphore::const_new(2);
pub(super) const MAX_AUTOMATIC_ROWS: usize = 384;

/// A device-local folder ID. A ready ID binds the canonical path and opened
/// directory. A blocked ID identifies a display row and grants no authority.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FolderId(String);

impl FolderId {
    /// Return the opaque ID for a host response or saved folder choice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Restore a local editor ID. This supplies no directory access.
    pub(super) fn from_saved(value: &str) -> Self {
        Self(value.to_owned())
    }

    fn for_display(path: &Path) -> Self {
        Self(format!(
            "folder-display-v1:{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(path.as_os_str().as_encoded_bytes()))
        ))
    }

    fn verified(path: &Path, identity: &access::DirectoryIdentity) -> Self {
        let mut hash = Sha256::new();
        hash.update(identity.volume.to_le_bytes());
        hash.update(identity.file.to_le_bytes());
        hash.update(identity.created.as_secs().to_le_bytes());
        hash.update(identity.created.subsec_nanos().to_le_bytes());
        hash.update(path.as_os_str().as_encoded_bytes());
        Self(format!(
            "folder-v2:{}",
            URL_SAFE_NO_PAD.encode(hash.finalize())
        ))
    }
}

/// The result of applying local access policy and trying to open a directory.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FolderAccess {
    Ready,
    RequiresGrant(String),
    Denied,
    Missing,
    Unsupported,
    Unavailable,
}

/// A folder suggestion or an explicit choice. `path` is canonical only when
/// `access` is `Ready`. Recheck access and identity before using a saved choice.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Folder {
    pub id: FolderId,
    pub path: PathBuf,
    pub parent_id: Option<FolderId>,
    pub access: FolderAccess,
    /// A local `.git` file or directory was present. This does not prove Git
    /// ownership, an origin, or a live worktree count.
    pub has_git_marker: bool,
}

impl Folder {
    fn blocked(path: PathBuf, access: FolderAccess) -> Self {
        Self {
            id: FolderId::for_display(&path),
            path,
            parent_id: None,
            access,
            has_git_marker: false,
        }
    }
}

/// Verify one absolute local path without prompting for protected access.
/// Approval callers must match a current `Ready` ID to the reviewed ID.
pub async fn inspect_folder(path: &Path, granted_dirs: &HashSet<String>) -> Folder {
    let policy = access::AccessPolicy::new(antiburn_local::paths::home_dir(), granted_dirs.clone());
    inspect(path, policy).await
}

/// Verify a saved row without opening an OS-protected location.
pub(super) async fn inspect_saved_folder(path: &Path, roots: &FolderRoots) -> Folder {
    let mut policy = access::AccessPolicy::new(roots.home.clone(), HashSet::new());
    policy.protected_roots.clone_from(&roots.protected);
    inspect(path, policy).await
}

async fn inspect(path: &Path, policy: access::AccessPolicy) -> Folder {
    let deadline = Instant::now() + INSPECT_TIME;
    let Ok(permit) = timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
        return Folder::blocked(path.to_owned(), FolderAccess::Unavailable);
    };
    let permit = permit.expect("catalog slots stay open");
    let owned_path = path.to_owned();
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        if Instant::now() >= deadline {
            return Folder::blocked(owned_path, FolderAccess::Unavailable);
        }
        match policy.inspect_folder(&owned_path) {
            Ok(folder) => folder,
            Err(access) => Folder::blocked(owned_path, access),
        }
    });
    match timeout_at(deadline, task).await {
        Ok(Ok(folder)) if Instant::now() < deadline => folder,
        _ => Folder::blocked(path.to_owned(), FolderAccess::Unavailable),
    }
}

/// Results for the folder the user picked and its verified immediate
/// checkouts. The latter are review rows and give no upload authority.
pub(super) struct FolderPick {
    pub folder: Folder,
    pub children: Vec<Folder>,
}

/// Inspect exactly the path chosen by the user. The caller keeps the
/// initiating window in front while macOS can ask for access. Do not call
/// from a background read or use a cached OS decision as permission.
pub(super) async fn inspect_folder_pick(path: &Path, roots: &FolderRoots) -> FolderPick {
    inspect_pick(path, roots, PICK_TIME, true).await
}

/// Recheck a manual choice during its foreground confirmation. Do not
/// enumerate children or use this to restore saved permissions in the worker.
pub(super) async fn inspect_folder_review(path: &Path, roots: &FolderRoots) -> Folder {
    inspect_pick(path, roots, INSPECT_TIME, false).await.folder
}

async fn inspect_pick(
    path: &Path,
    roots: &FolderRoots,
    timeout: Duration,
    review_children: bool,
) -> FolderPick {
    let unavailable = || FolderPick {
        folder: Folder::blocked(path.to_owned(), FolderAccess::Unavailable),
        children: Vec::new(),
    };
    let deadline = Instant::now() + timeout;
    let Ok(Ok(permit)) =
        timeout_at(Instant::now() + INSPECT_TIME, FILESYSTEM_SLOTS.acquire()).await
    else {
        return unavailable();
    };
    let mut policy = access::AccessPolicy::new(roots.home.clone(), HashSet::new());
    policy.protected_roots.clone_from(&roots.protected);
    policy.selected = Some(path.to_owned());
    let path_to_open = path.to_owned();
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let (folder, entries) = match policy.inspect_directory(&path_to_open) {
            Ok(result) => result,
            Err(access) => {
                return FolderPick {
                    folder: Folder::blocked(path_to_open, access),
                    children: Vec::new(),
                };
            }
        };
        let end = (Instant::now() + INSPECT_TIME).min(deadline);
        let mut children = Vec::new();
        for entry in entries.take(if review_children { PAGE_VISITS } else { 0 }) {
            if children.len() == walk::MAX_REVIEW_CHILDREN || Instant::now() >= end {
                break;
            }
            let Ok((path, kind)) = entry else {
                continue;
            };
            if !walk::skip_child(&path, policy.home.as_deref())
                && matches!(
                    kind.verified(&policy, &path),
                    Ok(access::EntryKind::Directory)
                )
                && let Ok(mut child) = policy.inspect_folder(&path)
                && worktrees::check_checkout(&policy, &child) == worktrees::CheckoutCheck::Verified
                && Instant::now() < end
            {
                child.parent_id = Some(folder.id.clone());
                children.push(child);
            }
        }
        FolderPick { folder, children }
    });
    match timeout_at(deadline, task).await {
        Ok(Ok(pick)) => pick,
        _ => unavailable(),
    }
}

fn background_grants(mut granted_dirs: HashSet<String>) -> HashSet<String> {
    // macOS can reset Files and Folders access without notifying the app.
    if cfg!(target_os = "macos") {
        granted_dirs.clear();
    }
    granted_dirs
}

/// Whether another page can advance the crawl under the same access policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogStatus {
    More,
    Complete,
    /// The crawl stopped at its total size limit and found no other gaps.
    Limited,
    /// At least one location could not be checked, even if the crawl also
    /// reached a size limit. Start a new crawl to retry.
    Incomplete,
}

/// Display rows and newly proved parent IDs in discovery order. A later
/// page can add a direct parent to an existing checkout row.
#[derive(Debug)]
pub struct FolderPage {
    pub folders: Vec<Folder>,
    pub suggestion_ids: Vec<FolderId>,
    /// Immediate children were checked for these parents, regardless of gaps elsewhere.
    pub checked_parents: Vec<PathBuf>,
    pub status: CatalogStatus,
}

/// An in-memory continuation. Drop it to release directory handles after
/// any active page returns. Start a new catalog after access or seed changes.
pub struct FolderCatalog {
    access: Arc<access::AccessPolicy>,
    walk: Option<Walk>,
    pending: Option<PendingPage>,
    progress_budget: Duration,
}

struct PendingPage {
    task: JoinHandle<(Walk, FolderPage, Duration)>,
    progress_deadline: Instant,
}

impl FolderCatalog {
    /// Start a read-only crawl with device-local recorded working folders.
    /// This excludes protected roots, even if the OS allowed access earlier.
    pub fn new(roots: FolderRoots, recorded: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut access = access::AccessPolicy::new(roots.home.clone(), HashSet::new());
        access.protected_roots.clone_from(&roots.protected);
        Self {
            access: Arc::new(access),
            walk: Some(Walk::new(roots, recorded)),
            pending: None,
            progress_budget: STALL_TIME,
        }
    }

    /// Check previous suggestions even if the recent hints no longer include
    /// them. Use the same access rules as the initial crawl.
    pub(super) fn recheck_parents(&mut self, paths: Vec<PathBuf>) {
        if let Some(walk) = &mut self.walk {
            walk.recheck_parents(paths);
        }
    }

    /// Check a bounded page on a blocking worker. Return `More` with no rows if
    /// a slot is unavailable or the worker has not returned by the page deadline.
    /// Only launched pages use the stall budget. An OS call in progress keeps
    /// its slot until it returns, even if the crawl ends as `Incomplete`.
    pub async fn next_page(&mut self) -> Result<FolderPage, tokio::task::JoinError> {
        self.next_page_with_slots(&FILESYSTEM_SLOTS).await
    }

    async fn next_page_with_slots(
        &mut self,
        slots: &'static Semaphore,
    ) -> Result<FolderPage, tokio::task::JoinError> {
        let page_deadline = Instant::now() + PAGE_TIME;
        if self.pending.is_none() {
            let Ok(permit) = timeout_at(page_deadline, slots.acquire()).await else {
                return Ok(empty_page(CatalogStatus::More));
            };
            let permit = permit.expect("catalog slots stay open");
            let progress_deadline = Instant::now() + self.progress_budget;
            let deadline = page_deadline.min(progress_deadline);
            let access = Arc::clone(&self.access);
            let mut walk = self.walk.take().expect("catalog has a continuation");
            let task = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let budget = deadline.saturating_duration_since(Instant::now());
                let visits = walk.visits();
                let page = walk.advance(&access, PAGE_VISITS, budget);
                let progressed = walk.visits() > visits || page.status != CatalogStatus::More;
                let progress_budget = if progressed {
                    STALL_TIME
                } else {
                    progress_deadline.saturating_duration_since(Instant::now())
                };
                (walk, page, progress_budget)
            });
            self.pending = Some(PendingPage {
                task,
                progress_deadline,
            });
        }
        let pending = self.pending.as_mut().expect("catalog page started");
        if Instant::now() >= pending.progress_deadline && !pending.task.is_finished() {
            pending.task.abort();
            self.pending = None;
            self.walk = Some(Walk::failed());
            return Ok(empty_page(CatalogStatus::Incomplete));
        }
        let deadline = page_deadline.min(pending.progress_deadline);
        let Ok(finished) = timeout_at(deadline, &mut pending.task).await else {
            return Ok(empty_page(CatalogStatus::More));
        };
        self.pending = None;
        let (walk, page, progress_budget) = match finished {
            Ok(result) => result,
            Err(error) => {
                self.walk = Some(Walk::failed());
                return Err(error);
            }
        };
        if progress_budget.is_zero() {
            self.walk = Some(Walk::failed());
            return Ok(empty_page(CatalogStatus::Incomplete));
        }
        self.progress_budget = progress_budget;
        self.walk = Some(walk);
        Ok(page)
    }

    /// Check a folder's current linked worktree count without running Git.
    /// The main checkout and other clones do not count. An unresolved check
    /// returns its failure state instead of a zero. The check uses background
    /// access rules even if the user verified `folder` during a selection.
    pub fn linked_worktree_count(
        &self,
        folder: &Folder,
    ) -> impl Future<Output = WorktreeCount> + Send + use<> {
        count_linked_worktrees(Arc::clone(&self.access), folder)
    }
}

/// Check the editor's visible catalog under the same no-prompt rules as the
/// crawl. The worker holds its slot until any in-flight filesystem call ends.
/// If the worker does not return, callers can keep their previous evidence.
pub(super) async fn checkout_display(
    home: Option<PathBuf>,
    candidates: Vec<CheckoutCandidate>,
) -> Option<worktrees::CheckoutScan> {
    if candidates.is_empty() {
        return Some(worktrees::CheckoutScan {
            rows: BTreeMap::new(),
            checked: 0,
        });
    }
    let deadline = Instant::now() + worktrees::CHECK_TIME;
    let Ok(permit) = timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
        return None;
    };
    let permit = permit.expect("catalog slots stay open");
    let task = tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let access = access::AccessPolicy::new(home, HashSet::new());
        worktrees::display(&access, candidates, deadline.into_std())
    });
    timeout_at(deadline + PAGE_TIME, task).await.ok()?.ok()
}

fn count_linked_worktrees(
    access: Arc<access::AccessPolicy>,
    folder: &Folder,
) -> impl Future<Output = WorktreeCount> + Send + use<> {
    let folder = folder.clone();
    async move {
        let deadline = Instant::now() + worktrees::CHECK_TIME;
        let Ok(permit) = timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
            return WorktreeCount::Incomplete;
        };
        let permit = permit.expect("catalog slots stay open");
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            worktrees::count(&access, &folder, deadline.into_std())
        });
        match timeout_at(deadline, task).await {
            Ok(result) => result.unwrap_or(WorktreeCount::Unavailable),
            Err(_) => WorktreeCount::Incomplete,
        }
    }
}

impl Drop for FolderCatalog {
    fn drop(&mut self) {
        if let Some(pending) = &self.pending {
            pending.task.abort();
        }
    }
}

fn empty_page(status: CatalogStatus) -> FolderPage {
    FolderPage {
        folders: Vec::new(),
        suggestion_ids: Vec::new(),
        checked_parents: Vec::new(),
        status,
    }
}
