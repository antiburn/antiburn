//! Keep native folder locators separate from renderer labels.

use super::super::folder_catalog::{
    CatalogStatus, CheckoutCandidate, CheckoutDisplay, Folder, FolderAccess, FolderId, FolderPage,
    FolderPick, FolderRoots, MAX_AUTOMATIC_ROWS, checkout_display, inspect_folder_review,
    inspect_saved_folder,
};
use crate::store::{Store, folder_session_evidence::FolderSessionCounts};
use antiburn_cloud_sync::policy::route_paths_equal;
use antiburn_local::discovery::session_history::local_absolute_path;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::time::{Instant, timeout};

const MAX_ROWS: usize = 512;
const MAX_RETIRED_ROWS: usize = 384;
const CHECKOUT_RESPONSE_TIME: Duration = Duration::from_millis(150);
const CHECKOUT_RECHECK_TIME: Duration = Duration::from_secs(60);

type Rows = BTreeMap<String, Folder>;
type CheckoutRows = BTreeMap<FolderId, CheckoutDisplay>;

#[cfg(test)]
#[path = "tests/catalog_tests.rs"]
mod tests;

/// Collect the device-local crawl separately from account-bound choices.
/// Failed or limited rechecks do not prove that an unseen row is gone.
pub(super) struct Suggestions {
    pub(super) status: CatalogStatus,
    revision: u64,
    order: Vec<String>,
    parents: Vec<String>,
    rows: Rows,
    settled: BTreeSet<String>,
    seen: BTreeSet<String>,
    seen_parents: BTreeSet<String>,
    pending: Vec<Folder>,
    pending_parents: Vec<String>,
}

impl Default for Suggestions {
    fn default() -> Self {
        Self {
            status: CatalogStatus::More,
            revision: 0,
            order: Vec::new(),
            parents: Vec::new(),
            rows: Rows::new(),
            settled: BTreeSet::new(),
            seen: BTreeSet::new(),
            seen_parents: BTreeSet::new(),
            pending: Vec::new(),
            pending_parents: Vec::new(),
        }
    }
}

impl Suggestions {
    /// Return previously proved parents in their display order.
    pub(super) fn parent_paths(&self) -> Vec<PathBuf> {
        self.parents
            .iter()
            .filter_map(|id| self.rows.get(id).map(|row| row.path.clone()))
            .collect()
    }

    /// Merge a page in first-seen order.
    pub(super) fn merge(&mut self, page: FolderPage) -> bool {
        // A completed crawl can find Git metadata changes under the same IDs.
        let mut changed = self.status != page.status || page.status != CatalogStatus::More;
        self.status = page.status;
        for folder in page.folders {
            let id = folder.id.as_str().to_owned();
            self.seen.insert(id.clone());
            if self.rows.get(&id) == Some(&folder) {
                continue;
            }
            if !self.rows.contains_key(&id) {
                if self.rows.values().any(|row| row.path == folder.path) {
                    self.rows.retain(|id, row| {
                        row.path != folder.path
                            && (self.seen.contains(id) || !row.path.starts_with(&folder.path))
                    });
                    self.order.retain(|id| self.rows.contains_key(id));
                    self.parents.retain(|id| self.rows.contains_key(id));
                }
                if self.rows.len() >= MAX_AUTOMATIC_ROWS {
                    self.pending.push(folder);
                    continue;
                }
                self.order.push(id.clone());
            }
            self.rows.insert(id, folder);
            changed = true;
        }
        for id in page.suggestion_ids {
            let id = id.as_str().to_owned();
            self.seen_parents.insert(id.clone());
            if self.rows.contains_key(&id) && !self.parents.contains(&id) {
                self.parents.push(id);
                changed = true;
            } else if !self.rows.contains_key(&id) {
                self.pending_parents.push(id);
            }
        }
        if !page.checked_parents.is_empty() {
            let checked: BTreeSet<_> = page.checked_parents.into_iter().collect();
            for (id, row) in &self.rows {
                if row
                    .path
                    .parent()
                    .is_some_and(|parent| checked.contains(parent))
                {
                    changed |= self.settled.insert(id.clone());
                }
            }
            let count = self.parents.len() + self.rows.len();
            self.parents.retain(|id| {
                self.seen_parents.contains(id) || !checked.contains(&self.rows[id].path)
            });
            self.rows.retain(|id, row| {
                self.seen.contains(id)
                    || self.parents.contains(id)
                    || row
                        .path
                        .parent()
                        .is_none_or(|parent| !checked.contains(parent))
            });
            self.order.retain(|id| self.rows.contains_key(id));
            changed |= count != self.parents.len() + self.rows.len();
        }
        if self.status == CatalogStatus::Complete {
            let previous = (self.rows.len(), self.parents.len());
            self.rows.retain(|id, _| self.seen.contains(id));
            self.order.retain(|id| self.rows.contains_key(id));
            self.parents.retain(|id| self.seen_parents.contains(id));
            changed |= previous != (self.rows.len(), self.parents.len());
            for folder in self.pending.drain(..) {
                let id = folder.id.as_str().to_owned();
                if !self.rows.contains_key(&id) {
                    self.order.push(id.clone());
                }
                self.rows.insert(id, folder);
                changed = true;
            }
            for id in self.pending_parents.drain(..) {
                if self.rows.contains_key(&id) {
                    self.parents.push(id);
                }
            }
        }
        if self.status != CatalogStatus::More {
            self.settled.extend(self.rows.keys().cloned());
            self.seen.clear();
            self.seen_parents.clear();
            self.pending.clear();
            self.pending_parents.clear();
        }
        if changed {
            self.settled.retain(|id| self.rows.contains_key(id));
            self.revision += 1;
        }
        changed
    }
}

/// The map key identifies the editor row. Serde ignores legacy `directory_id`.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct SavedFolder {
    pub(super) path: PathBuf,
}

/// The editor can display labels and status. It cannot recover filesystem
/// locators from this type or send a label back as an approval.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FolderRow {
    id: String,
    parent_id: Option<String>,
    /// Another catalog row represents this checkout in automatic lists.
    #[serde(skip_serializing_if = "Option::is_none")]
    primary_checkout_id: Option<String>,
    /// Both checkout rows have the same verified fetch origin.
    #[serde(skip_serializing_if = "Option::is_none")]
    same_origin_as_primary: Option<bool>,
    /// Do not offer this checkout for automatic review before grouping finishes.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    checkout_pending: bool,
    name: String,
    display_path: String,
    kind: &'static str,
    /// The existing hosts use this field to block every non-ready folder.
    access: &'static str,
    /// The editor uses this state to choose the recovery action.
    access_state: &'static str,
    /// The first no-prompt check has not returned yet.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    access_pending: bool,
    counts: Counts,
    #[serde(skip_serializing_if = "Option::is_none")]
    session_count: Option<Count>,
}

#[derive(Default, Serialize)]
struct Counts {
    #[serde(skip_serializing_if = "Option::is_none")]
    worktrees: Option<u32>,
}

#[derive(Serialize)]
#[serde(
    tag = "status",
    rename_all = "kebab-case",
    rename_all_fields = "camelCase"
)]
enum Count {
    LowerBound {
        exact: u64,
        subtree: u64,
        expires_at_epoch: i64,
    },
}

/// Share one read across snapshots with the same checkout candidates. Keep the
/// last resolved candidates and grouping while another read is in progress.
#[derive(Default)]
struct CheckoutCache {
    snapshot: Option<Arc<CheckoutSnapshot>>,
    checked_at: Option<Instant>,
    pending: bool,
}

#[derive(Clone, PartialEq, Eq)]
struct CheckoutSnapshot {
    candidates: BTreeMap<FolderId, CheckoutCandidate>,
    rows: CheckoutRows,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum CheckoutRead {
    CrawlPending,
    BudgetReached,
    Complete,
}

impl CheckoutSnapshot {
    fn new(candidates: Vec<CheckoutCandidate>, rows: CheckoutRows) -> Self {
        Self {
            candidates: candidates
                .into_iter()
                .map(|candidate| (candidate.editor_id.clone(), candidate))
                .collect(),
            rows,
        }
    }
}

impl CheckoutCache {
    /// An empty result settles the candidates too. A timeout does not replace the last result.
    fn finish(
        &mut self,
        snapshot: Option<CheckoutSnapshot>,
        read: CheckoutRead,
        picked: &BTreeSet<String>,
    ) -> bool {
        let snapshot = snapshot.map(|checked| {
            if read == CheckoutRead::Complete {
                return checked;
            }
            let has_origin_groups = self
                .snapshot
                .as_ref()
                .is_some_and(|previous| previous.rows.values().any(|row| row.verified_origin));
            let allow_origin_groups = read == CheckoutRead::BudgetReached && !has_origin_groups;
            // A later page can find a better primary for a fetch origin.
            // A budget stop can publish the first proved groups, but cannot change existing ones.
            let mut previous = self
                .snapshot
                .as_deref()
                .cloned()
                .unwrap_or_else(|| CheckoutSnapshot::new(Vec::new(), CheckoutRows::new()));
            for (id, candidate) in checked.candidates {
                let row = checked.rows.get(&id);
                if previous.candidates.get(&id) == Some(&candidate)
                    || (!allow_origin_groups
                        && !picked.contains(id.as_str())
                        && row.is_none_or(|row| row.verified_origin))
                {
                    continue;
                }
                previous.candidates.insert(id.clone(), candidate);
                if let Some(row) = row {
                    previous.rows.insert(id, row.clone());
                } else {
                    previous.rows.remove(&id);
                }
            }
            previous
        });
        let changed = if let Some(snapshot) =
            snapshot.filter(|snapshot| self.snapshot.as_deref() != Some(snapshot))
        {
            self.snapshot = Some(Arc::new(snapshot));
            true
        } else {
            false
        };
        self.checked_at = Some(Instant::now());
        self.pending = false;
        changed
    }
}

/// One device-local crawl per editor host. A snapshot merges pages by ID.
/// Confirmed folder paths are saved separately with the policy.
#[derive(Clone, Default)]
pub(super) struct Catalog {
    rows: Rows,
    order: Vec<String>,
    suggestions: Vec<String>,
    suggestions_revision: Option<u64>,
    crawl_pending: bool,
    automatic: BTreeSet<String>,
    unsettled: BTreeSet<String>,
    picked: BTreeSet<String>,
    saved: BTreeSet<String>,
    saved_pending: BTreeSet<String>,
    retry_saved_at: Option<Instant>,
    count_paths: Vec<PathBuf>,
    counts: Option<Arc<FolderSessionCounts>>,
    checkouts: Arc<Mutex<CheckoutCache>>,
}

impl Catalog {
    pub(super) fn folders(&self) -> &Rows {
        &self.rows
    }

    pub(super) fn suggestion_ids(&self) -> Vec<String> {
        self.suggestions.clone()
    }

    /// Keep saved choices visible even when the current crawl cannot open them.
    pub(super) fn restore(&mut self, saved: &BTreeMap<String, SavedFolder>, roots: &FolderRoots) {
        let ids = saved.keys().cloned().collect();
        if self.saved == ids {
            return;
        }
        self.saved = ids;
        self.retry_saved_at = None;
        self.suggestions_revision = None;
        self.saved_pending.retain(|id| self.saved.contains(id));
        for (id, saved) in saved {
            if !self.rows.contains_key(id) {
                if let Some(old) = self
                    .rows
                    .values()
                    .find(|row| route_paths_equal(&row.path, &saved.path))
                    .map(|row| row.id.as_str().to_owned())
                {
                    let mut row = self.rows.remove(&old).expect("existing folder");
                    row.id = FolderId::from_saved(id);
                    self.rows.insert(id.clone(), row);
                    for key in self.order.iter_mut().filter(|key| **key == old) {
                        key.clone_from(id);
                    }
                    if self.picked.remove(&old) {
                        self.picked.insert(id.clone());
                    }
                    continue;
                }
                self.order.push(id.clone());
                self.rows.insert(
                    id.clone(),
                    Folder {
                        id: FolderId::from_saved(id),
                        path: saved.path.clone(),
                        parent_id: None,
                        access: roots.saved_access(&saved.path),
                        has_git_marker: false,
                    },
                );
                if self.rows[id].access == FolderAccess::Unavailable {
                    self.saved_pending.insert(id.clone());
                }
            }
        }
        self.invalidate_checkouts();
        self.refresh_parents();
    }

    /// Return saved rows whose current directory still needs a no-prompt check.
    pub(super) fn saved_checks(&mut self) -> Vec<(String, PathBuf)> {
        let now = Instant::now();
        if self.retry_saved_at.is_some_and(|retry| retry > now) {
            return Vec::new();
        }
        self.retry_saved_at = Some(now + CHECKOUT_RECHECK_TIME);
        self.saved
            .iter()
            .filter_map(|id| {
                let row = &self.rows[id];
                (!self.picked.contains(id) && row.access != FolderAccess::Ready)
                    .then(|| (id.clone(), row.path.clone()))
            })
            .collect()
    }

    pub(super) fn refresh_saved_access(&mut self, id: &str, checked: Folder) -> bool {
        if !self.saved.contains(id) || self.picked.contains(id) {
            return false;
        }
        let was_pending = self.saved_pending.remove(id);
        let previous = self.rows[id].access.clone();
        if self.recover_access(id, checked).is_err() {
            return false;
        }
        was_pending || self.rows[id].access != previous
    }

    pub(super) fn copy_display_counts(&mut self, checked: Catalog) {
        self.count_paths = checked.count_paths;
        self.counts = checked.counts;
    }

    pub(super) fn saved_folder(&self, id: &str) -> SavedFolder {
        SavedFolder {
            path: self.rows[id].path.clone(),
        }
    }

    pub(super) async fn verify_folder(
        &self,
        id: &str,
        roots: &FolderRoots,
        foreground: bool,
    ) -> bool {
        let Some(row) = self
            .rows
            .get(id)
            .filter(|row| row.access == FolderAccess::Ready)
        else {
            return false;
        };
        let path = &row.path;
        let folder = if foreground && self.picked.contains(id) {
            inspect_folder_review(path, roots).await
        } else {
            inspect_saved_folder(path, roots).await
        };
        folder.access == FolderAccess::Ready && route_paths_equal(&folder.path, path)
    }

    /// Keep old automatic rows available to current drafts while removing
    /// them from the suggestions list after a completed recheck.
    pub(super) fn merge_suggestions(&mut self, suggestions: &Suggestions) {
        if self.suggestions_revision == Some(suggestions.revision) {
            return;
        }
        let previous_checkouts = self.checkout_candidates();
        let crawl_pending = suggestions.status == CatalogStatus::More;
        let crawl_changed = self.crawl_pending != crawl_pending;
        self.crawl_pending = crawl_pending;
        self.suggestions_revision = Some(suggestions.revision);
        let mut editor_ids = BTreeMap::new();
        for id in &suggestions.order {
            let folder = &suggestions.rows[id];
            let editor_id = self
                .picked
                .iter()
                .find(|picked| route_paths_equal(&self.rows[*picked].path, &folder.path))
                .cloned()
                .unwrap_or_else(|| self.insert(folder.clone()));
            editor_ids.insert(id, editor_id);
        }
        let automatic = editor_ids.values().cloned().collect::<BTreeSet<_>>();
        self.unsettled = editor_ids
            .iter()
            .filter(|(id, _)| !suggestions.settled.contains(id.as_str()))
            .map(|(_, editor_id)| editor_id.clone())
            .collect();
        for id in &self.automatic {
            if !automatic.contains(id)
                && !self.picked.contains(id)
                && !self.saved.contains(id)
                && let Some(row) = self.rows.get_mut(id)
            {
                row.access = FolderAccess::Unavailable;
            }
        }
        self.automatic = automatic;
        self.suggestions = suggestions
            .parents
            .iter()
            .filter_map(|id| editor_ids.get(id).cloned())
            .collect();
        let mut retired = self.order.iter().rev().filter(|id| {
            !self.automatic.contains(*id) && !self.picked.contains(*id) && !self.saved.contains(*id)
        });
        let expired: Vec<_> = retired.by_ref().skip(MAX_RETIRED_ROWS).cloned().collect();
        if !expired.is_empty() {
            for id in expired {
                self.rows.remove(&id);
            }
            self.order.retain(|id| self.rows.contains_key(id));
        }
        self.refresh_parents();
        if crawl_changed || previous_checkouts != self.checkout_candidates() {
            self.invalidate_checkouts();
        } else if suggestions.status != CatalogStatus::More {
            self.checkouts
                .lock()
                .expect("checkout cache lock")
                .checked_at = None;
        }
    }

    pub(super) fn remember_pick(&mut self, pick: FolderPick) -> Result<String, String> {
        if self.picked.len() >= MAX_ROWS {
            return Err("The added folder list reached its limit.".into());
        }
        let id = self.insert(pick.folder);
        self.picked.insert(id.clone());
        self.suggestions_revision = None;
        self.add_children(pick.children);
        self.invalidate_checkouts();
        self.refresh_parents();
        Ok(id)
    }

    fn add_children(&mut self, children: Vec<Folder>) {
        for child in children {
            if self.picked.len() == MAX_ROWS {
                break;
            }
            let id = self.insert(child);
            self.picked.insert(id);
        }
    }

    /// A recovery check cannot move a saved choice to another location.
    pub(super) fn recover_access(&mut self, id: &str, checked: Folder) -> Result<(), String> {
        let old = self.rows.get_mut(id).ok_or("The folder list changed.")?;
        self.saved_pending.remove(id);
        if checked.access != FolderAccess::Ready {
            let changed = old.access != checked.access;
            old.access = checked.access;
            if changed {
                self.invalidate_checkouts();
            }
            return Ok(());
        }
        if !route_paths_equal(&old.path, &checked.path) {
            old.access = FolderAccess::Missing;
            self.invalidate_checkouts();
            return Ok(());
        }
        let mut checked = checked;
        checked.id = old.id.clone();
        checked.parent_id = old.parent_id.clone();
        self.rows.insert(id.into(), checked);
        self.invalidate_checkouts();
        self.refresh_parents();
        Ok(())
    }

    pub(super) fn recover_pick(&mut self, id: &str, pick: FolderPick) -> Result<(), String> {
        self.recover_access(id, pick.folder)?;
        if self.rows[id].access == FolderAccess::Ready {
            self.picked.insert(id.to_owned());
            self.suggestions_revision = None;
            self.add_children(pick.children);
            self.invalidate_checkouts();
            self.refresh_parents();
        }
        Ok(())
    }

    fn insert(&mut self, mut folder: Folder) -> String {
        if let Some(row) = self
            .rows
            .values()
            .find(|row| route_paths_equal(&row.path, &folder.path))
        {
            folder.id = row.id.clone();
        }
        let id = folder.id.as_str().to_owned();
        if folder.access == FolderAccess::Ready {
            self.saved_pending.remove(&id);
        }
        if !self.rows.contains_key(&id) {
            self.order.push(id.clone());
        }
        self.rows.insert(id.clone(), folder);
        id
    }

    fn refresh_parents(&mut self) {
        let candidates: BTreeMap<_, _> = self
            .rows
            .values()
            .filter(|row| row.access == FolderAccess::Ready || self.saved.contains(row.id.as_str()))
            .map(|row| {
                let id = row.id.as_str();
                (
                    row.path.as_path(),
                    (&row.id, self.picked.contains(id) || self.saved.contains(id)),
                )
            })
            .collect();
        let parents: BTreeMap<_, _> = self
            .rows
            .iter()
            .map(|(id, folder)| {
                let parent =
                    folder
                        .path
                        .ancestors()
                        .skip(1)
                        .enumerate()
                        .find_map(|(depth, path)| {
                            let candidate = candidates.get(path);
                            #[cfg(windows)]
                            let candidate = candidate.or_else(|| {
                                candidates
                                    .iter()
                                    .find(|(candidate, _)| route_paths_equal(candidate, path))
                                    .map(|(_, value)| value)
                            });
                            let (parent, explicit) = candidate?;
                            (depth == 0 || *explicit).then(|| (*parent).clone())
                        });
                (id.clone(), parent)
            })
            .collect();
        for (id, parent) in parents {
            if let Some(folder) = self.rows.get_mut(&id) {
                folder.parent_id = parent;
            }
        }
    }

    /// Count from a single local index snapshot. Do not infer the working
    /// directory of records that have no source-owned CWD.
    pub(super) async fn rows(
        &mut self,
        app: &AppHandle,
        inspected: bool,
    ) -> (Vec<FolderRow>, bool) {
        let store = app.state::<Store>().inner().clone();
        let home = app.path().home_dir().ok();
        let mut paths: Vec<_> = self
            .rows
            .values()
            .filter(|folder| folder.access == FolderAccess::Ready)
            .map(|folder| folder.path.clone())
            .collect();
        paths.sort_unstable();
        paths.dedup();
        if self.count_paths != paths {
            self.count_paths = paths.clone();
            self.counts = None;
        }
        let previous = self
            .counts
            .as_ref()
            .map(|counts| (counts.revision, counts.checked_at, counts.expires_at));
        let now = super::super::now();
        let session_count =
            tokio::task::spawn_blocking(move || store.folder_session_counts(&paths, now, previous));
        let candidates = self.checkout_candidates();
        let (session_count, ()) = tokio::join!(
            session_count,
            self.checkout_rows(app, home.clone(), candidates, inspected)
        );
        match session_count {
            Ok(Ok(Some(counts))) => self.counts = Some(Arc::new(counts)),
            Ok(Ok(None)) => {}
            _ => self.counts = None,
        }
        let (checkouts, grouping) = {
            let cache = self.checkouts.lock().expect("checkout cache lock");
            (cache.snapshot.clone(), cache.pending)
        };
        (
            self.display_rows(home.as_deref(), checkouts.as_deref()),
            grouping,
        )
    }

    /// A changed candidate set starts a new read. An old worker can only
    /// update its own snapshots.
    fn invalidate_checkouts(&mut self) {
        let mut snapshot = self
            .checkouts
            .lock()
            .expect("checkout cache lock")
            .snapshot
            .clone();
        if let Some(previous) = &mut snapshot {
            let candidates: BTreeMap<_, _> = self
                .checkout_candidates()
                .into_iter()
                .map(|candidate| (candidate.editor_id.clone(), candidate))
                .collect();
            let is_current = |id: &FolderId, candidate: &CheckoutCandidate| {
                candidates.get(id) == Some(candidate)
            };
            if previous
                .candidates
                .iter()
                .any(|(id, candidate)| !is_current(id, candidate))
            {
                let previous = Arc::make_mut(previous);
                previous
                    .candidates
                    .retain(|id, candidate| is_current(id, candidate));
                previous
                    .rows
                    .retain(|id, _| previous.candidates.contains_key(id));
            }
        }
        self.checkouts = Arc::new(Mutex::new(CheckoutCache {
            snapshot,
            ..Default::default()
        }));
    }

    /// Reuse the last grouping when the new read is slow. The renderer keeps
    /// independent choices available while automatic rows wait for evidence.
    async fn checkout_rows(
        &self,
        app: &AppHandle,
        home: Option<PathBuf>,
        candidates: Vec<CheckoutCandidate>,
        inspected: bool,
    ) {
        if candidates.is_empty() {
            return;
        }
        let (has_previous, task) = {
            let mut cache = self.checkouts.lock().expect("checkout cache lock");
            let has_previous = cache
                .snapshot
                .as_ref()
                .is_some_and(|snapshot| !snapshot.candidates.is_empty());
            let stale = cache
                .checked_at
                .is_none_or(|checked| checked.elapsed() >= CHECKOUT_RECHECK_TIME);
            let task = if stale && !cache.pending {
                cache.pending = true;
                let cache = Arc::downgrade(&self.checkouts);
                let app = app.clone();
                let crawl_pending = self.crawl_pending;
                let picked = self.picked.clone();
                Some(tokio::spawn(async move {
                    let scan = checkout_display(home, candidates.clone()).await;
                    let read = if crawl_pending {
                        CheckoutRead::CrawlPending
                    } else if scan
                        .as_ref()
                        .is_some_and(|scan| scan.checked == candidates.len())
                    {
                        CheckoutRead::Complete
                    } else {
                        CheckoutRead::BudgetReached
                    };
                    let snapshot = scan.map(|scan| {
                        CheckoutSnapshot::new(
                            candidates.into_iter().take(scan.checked).collect(),
                            scan.rows,
                        )
                    });
                    let Some(cache) = cache.upgrade() else {
                        return;
                    };
                    let changed = cache
                        .lock()
                        .expect("checkout cache lock")
                        .finish(snapshot, read, &picked);
                    if changed || read == CheckoutRead::BudgetReached {
                        let _ = app.emit(super::EVENT_CHANGED, ());
                    }
                }))
            } else {
                None
            };
            (has_previous, task)
        };
        let Some(task) = task else {
            return;
        };
        if inspected {
            let _ = task.await;
        } else if !has_previous {
            let _ = timeout(CHECKOUT_RESPONSE_TIME, task).await;
        }
    }

    /// Review-only rows outside the current catalog cannot represent a checkout.
    fn checkout_candidates(&self) -> Vec<CheckoutCandidate> {
        self.order
            .iter()
            .filter(|id| {
                (self.automatic.contains(*id) && !self.unsettled.contains(*id))
                    || self.picked.contains(*id)
                    || self.saved.contains(*id)
            })
            .filter_map(|id| {
                let folder = &self.rows[id];
                if folder.access != FolderAccess::Ready || !folder.has_git_marker {
                    return None;
                }
                Some(CheckoutCandidate {
                    editor_id: folder.id.clone(),
                    path: folder.path.clone(),
                })
            })
            .collect()
    }

    fn display_rows(
        &self,
        home: Option<&Path>,
        snapshot: Option<&CheckoutSnapshot>,
    ) -> Vec<FolderRow> {
        let candidates: BTreeMap<_, _> = self
            .checkout_candidates()
            .into_iter()
            .map(|candidate| (candidate.editor_id.clone(), candidate))
            .collect();
        let matches_snapshot = |id: &FolderId| {
            candidates.get(id).is_some_and(|candidate| {
                snapshot.and_then(|snapshot| snapshot.candidates.get(id)) == Some(candidate)
            })
        };
        // Keep one proved member visible if a refresh has removed its primary.
        let mut surviving_primaries = BTreeMap::new();
        if let Some(snapshot) = snapshot {
            for id in &self.order {
                let id = &self.rows[id].id;
                if matches_snapshot(id)
                    && let Some(primary) = snapshot
                        .rows
                        .get(id)
                        .and_then(|checkout| checkout.primary_id.as_ref())
                    && !matches_snapshot(primary)
                {
                    surviving_primaries.entry(primary).or_insert(id);
                }
            }
        }
        self.order
            .iter()
            .filter_map(|id| self.rows.get(id))
            .map(|folder| {
                let id = folder.id.as_str();
                let access = folder.access == FolderAccess::Ready;
                let checkout = snapshot.and_then(|snapshot| snapshot.rows.get(&folder.id));
                let checkout = checkout.filter(|_| matches_snapshot(&folder.id));
                let previous_primary = checkout.and_then(|checkout| checkout.primary_id.as_ref());
                let replacement = previous_primary.and_then(|id| surviving_primaries.get(id));
                let primary = replacement
                    .copied()
                    .or_else(|| previous_primary.filter(|id| matches_snapshot(id)))
                    .filter(|id| *id != &folder.id);
                // The foreground picker already verified its immediate checkout children.
                let checkout_pending = (access
                    && folder.has_git_marker
                    && !matches_snapshot(&folder.id)
                    && !self.picked.contains(id))
                    || self.saved_pending.contains(id);
                let session_count = self
                    .counts
                    .as_ref()
                    .filter(|_| access)
                    .and_then(|counts| {
                        let path = local_absolute_path(folder.path.to_str()?)?;
                        Some((counts.counts.get(&path)?, counts.expires_at))
                    })
                    .filter(|(count, _)| count.subtree > 0)
                    .map(|(count, expires_at_epoch)| Count::LowerBound {
                        exact: count.exact,
                        subtree: count.subtree,
                        expires_at_epoch,
                    });
                FolderRow {
                    id: id.into(),
                    parent_id: folder
                        .parent_id
                        .as_ref()
                        .map(|parent| parent.as_str().into()),
                    primary_checkout_id: primary.map(|id| id.as_str().into()),
                    same_origin_as_primary: checkout
                        .filter(|checkout| primary.is_some() && checkout.same_origin_as_primary)
                        .map(|_| true),
                    checkout_pending,
                    name: path_name(&folder.path),
                    display_path: display_path(&folder.path, home),
                    kind: if folder.has_git_marker || checkout.is_some() {
                        "repository"
                    } else {
                        "folder"
                    },
                    access: if access { "ready" } else { "requires-access" },
                    access_pending: self.saved_pending.contains(id),
                    access_state: match folder.access {
                        FolderAccess::Ready => "ready",
                        FolderAccess::RequiresGrant(_) => "requires-access",
                        FolderAccess::Denied => "denied",
                        FolderAccess::Missing => "missing",
                        FolderAccess::Unsupported => "unsupported",
                        FolderAccess::Unavailable => "unavailable",
                    },
                    counts: Counts {
                        worktrees: checkout
                            .filter(|_| replacement.is_none())
                            .and_then(|checkout| checkout.count),
                    },
                    session_count,
                }
            })
            .collect()
    }
}

/// Format a path for the editor without changing the catalog's lookup path.
fn display_path(path: &Path, home: Option<&Path>) -> String {
    if cfg!(any(target_os = "linux", target_os = "macos"))
        && let Some(home) = home.filter(|home| home.is_absolute())
        && let Ok(suffix) = path.strip_prefix(home)
    {
        return if suffix.as_os_str().is_empty() {
            "~".into()
        } else {
            Path::new("~").join(suffix).to_string_lossy().into_owned()
        };
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};

        // Keep UNC and device paths out of the local-drive display conversion.
        if matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::VerbatimDisk(_))
        ) {
            return crate::commands::presentable(path.to_path_buf())
                .to_string_lossy()
                .into_owned();
        }
    }
    path.to_string_lossy().into_owned()
}

fn path_name(path: &Path) -> String {
    path.file_name().map_or_else(
        || display_path(path, None),
        |name| name.to_string_lossy().into_owned(),
    )
}
