//! Find local work folders without consulting the session index or changing consent.

mod access;
mod roots;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod unix_paths;
mod walk;
mod worktrees;

pub use roots::FolderRoots;
pub use worktrees::WorktreeCount;

use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use access::AccessPolicy;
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
const STALL_TIME: Duration = Duration::from_secs(2);
static FILESYSTEM_SLOTS: Semaphore = Semaphore::const_new(2);

/// A device-local folder ID. A ready ID binds the canonical path and opened
/// directory. A blocked ID identifies a display row and grants no authority.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FolderId(String);

impl FolderId {
    /// Return the opaque ID for a host response or saved folder choice.
    pub fn as_str(&self) -> &str {
        &self.0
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
    let policy = AccessPolicy::background(antiburn_local::paths::home_dir(), granted_dirs.clone());
    inspect(path, policy).await
}

/// Verify a path during a current user action. The OS can ask for access
/// again even if the app previously saved a grant. Do not call on startup
/// or from a background refresh.
pub async fn inspect_selected_folder(path: &Path, granted_dirs: &HashSet<String>) -> Folder {
    let policy = AccessPolicy::selected(antiburn_local::paths::home_dir(), granted_dirs.clone());
    inspect(path, policy).await
}

async fn inspect(path: &Path, policy: AccessPolicy) -> Folder {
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

/// Changes to the caller's current folder list. Remove retired IDs, then
/// merge rows by ID. A later page can report a closer parent.
#[derive(Debug)]
pub struct FolderPage {
    pub folders: Vec<Folder>,
    pub removed_ids: Vec<FolderId>,
    pub status: CatalogStatus,
}

/// An in-memory continuation. Drop it to release directory handles after
/// any active page returns. Start a new catalog after access or seed changes.
pub struct FolderCatalog {
    access: Arc<AccessPolicy>,
    walk: Option<Walk>,
    pending: Option<PendingPage>,
    progress_budget: Duration,
}

struct PendingPage {
    task: JoinHandle<(Walk, FolderPage, Duration)>,
    progress_deadline: Instant,
}

impl FolderCatalog {
    /// Start a read-only crawl. Pass only device-local selections and recorded
    /// paths. On macOS, the background crawl ignores `granted_dirs`.
    pub fn new(
        roots: FolderRoots,
        selected: impl IntoIterator<Item = PathBuf>,
        recorded: impl IntoIterator<Item = PathBuf>,
        granted_dirs: HashSet<String>,
    ) -> Self {
        let access = Arc::new(AccessPolicy::background(roots.home.clone(), granted_dirs));
        Self {
            access,
            walk: Some(Walk::new(roots, selected, recorded)),
            pending: None,
            progress_budget: STALL_TIME,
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
    pub async fn linked_worktree_count(&self, folder: &Folder) -> WorktreeCount {
        let deadline = Instant::now() + worktrees::CHECK_TIME;
        let Ok(permit) = timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
            return WorktreeCount::Incomplete;
        };
        let permit = permit.expect("catalog slots stay open");
        let access = Arc::clone(&self.access);
        let folder = folder.clone();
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
        removed_ids: Vec::new(),
        status,
    }
}
