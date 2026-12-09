//! Find local work folders without consulting the session index or changing consent.

mod access;
mod roots;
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
static FILESYSTEM_SLOTS: Semaphore = Semaphore::const_new(2);

/// A device-local path ID. Renaming a folder changes its ID. This is not
/// evidence that the contents or the OS permissions are unchanged.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FolderId(String);

impl FolderId {
    /// Return the opaque ID for a host response or saved folder choice.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn for_path(path: &Path) -> Self {
        Self(format!(
            "folder-v1:{}",
            URL_SAFE_NO_PAD.encode(Sha256::digest(path.as_os_str().as_encoded_bytes()))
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

/// Whether another page can advance the crawl under the same access policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogStatus {
    More,
    Complete,
    /// The crawl stopped at its total size limit.
    Limited,
    /// At least one location could not be checked. Start a new crawl to retry.
    Incomplete,
}

/// Changes to the caller's current folder list. Merge by ID. A later page can
/// return a row again when the crawl finds a closer parent.
#[derive(Debug)]
pub struct FolderPage {
    pub folders: Vec<Folder>,
    pub status: CatalogStatus,
}

/// An in-memory continuation. Drop it to release directory handles after
/// any active page returns. Start a new catalog after access or seed changes.
pub struct FolderCatalog {
    access: Arc<access::AccessPolicy>,
    walk: Option<Walk>,
    pending: Option<JoinHandle<(Walk, FolderPage)>>,
}

impl FolderCatalog {
    /// Start a read-only crawl. Pass only device-local selections and recorded
    /// paths. `granted_dirs` contains current protected-folder grants, using
    /// the names from `antiburn_local::paths::protected`.
    pub fn new(
        roots: FolderRoots,
        selected: impl IntoIterator<Item = PathBuf>,
        recorded: impl IntoIterator<Item = PathBuf>,
        granted_dirs: HashSet<String>,
    ) -> Self {
        let access = Arc::new(access::AccessPolicy {
            home: roots.home.clone(),
            granted_dirs,
        });
        Self {
            access,
            walk: Some(Walk::new(roots, selected, recorded)),
            pending: None,
        }
    }

    /// Check a bounded page on a blocking worker. Return `More` with no rows
    /// if the worker has not returned by the deadline. A later call receives
    /// the same page. An OS call in progress keeps its slot until it returns.
    pub async fn next_page(&mut self) -> Result<FolderPage, tokio::task::JoinError> {
        let deadline = Instant::now() + PAGE_TIME;
        if self.pending.is_none() {
            let Ok(permit) = timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
                return Ok(waiting_page());
            };
            let permit = permit.expect("catalog slots stay open");
            let access = Arc::clone(&self.access);
            let mut walk = self.walk.take().expect("catalog has a continuation");
            self.pending = Some(tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let budget = deadline.saturating_duration_since(Instant::now());
                let page = walk.advance(&access, PAGE_VISITS, budget);
                (walk, page)
            }));
        }
        let task = self.pending.as_mut().expect("catalog page started");
        let Ok(finished) = timeout_at(deadline, task).await else {
            return Ok(waiting_page());
        };
        self.pending = None;
        let (walk, page) = match finished {
            Ok(result) => result,
            Err(error) => {
                self.walk = Some(Walk::failed());
                return Err(error);
            }
        };
        self.walk = Some(walk);
        Ok(page)
    }

    /// Check a folder's current linked worktree count without running Git.
    /// The main checkout and other clones do not count. An unresolved check
    /// returns its failure state instead of a zero.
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
        if let Some(task) = &self.pending {
            task.abort();
        }
    }
}

fn waiting_page() -> FolderPage {
    FolderPage {
        folders: Vec::new(),
        status: CatalogStatus::More,
    }
}
