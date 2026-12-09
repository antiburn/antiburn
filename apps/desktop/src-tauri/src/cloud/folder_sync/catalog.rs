//! Keep native folder locators separate from renderer labels.

use super::super::folder_catalog::{
    CatalogStatus, Folder, FolderAccess, FolderId, FolderPage, FolderPick, FolderRoots,
    MAX_AUTOMATIC_ROWS, WorktreeCount, inspect_folder_review, inspect_saved_folder,
    linked_worktree_count,
};
use crate::store::{Store, folder_session_evidence::FolderSessionCounts};
use antiburn_local::discovery::session_history::local_absolute_path;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    sync::Arc,
};
use tauri::{AppHandle, Manager};

const MAX_ROWS: usize = 512;
const MAX_RETIRED_ROWS: usize = 384;

type Rows = BTreeMap<String, Folder>;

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

    /// Merge a page in first-seen order. A new identity replaces an old
    /// automatic row at the same path and requires its own review.
    pub(super) fn merge(&mut self, page: FolderPage) -> bool {
        let mut changed = self.status != page.status;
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
            self.seen.clear();
            self.seen_parents.clear();
            self.pending.clear();
            self.pending_parents.clear();
        }
        if changed {
            self.revision += 1;
        }
        changed
    }
}

/// Keep the editor ID and directory identity separate. Access recovery can
/// change the latter from unknown to verified without dropping a draft row.
#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
pub(super) struct SavedFolder {
    pub(super) path: PathBuf,
    pub(super) directory_id: Option<String>,
}

/// The editor can display labels and status. It cannot recover filesystem
/// locators from this type or send a label back as an approval.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct FolderRow {
    id: String,
    parent_id: Option<String>,
    name: String,
    display_path: String,
    kind: &'static str,
    /// The existing hosts use this field to block every non-ready folder.
    access: &'static str,
    /// The editor uses this state to choose the recovery action.
    access_state: &'static str,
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

/// One device-local crawl per editor host. A snapshot merges pages by ID.
/// Confirmed folder paths are saved separately with the policy.
#[derive(Clone, Default)]
pub(super) struct Catalog {
    rows: Rows,
    order: Vec<String>,
    suggestions: Vec<String>,
    suggestions_revision: Option<u64>,
    automatic: BTreeSet<String>,
    picked: BTreeSet<String>,
    saved: BTreeSet<String>,
    directory_ids: BTreeMap<String, FolderId>,
    count_paths: Vec<PathBuf>,
    counts: Option<Arc<FolderSessionCounts>>,
    worktrees: BTreeMap<String, u32>,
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
        for (id, saved) in saved {
            if !self.rows.contains_key(id) {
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
            }
            if let Some(directory_id) = &saved.directory_id {
                self.directory_ids
                    .entry(id.clone())
                    .or_insert_with(|| FolderId::from_saved(directory_id));
            }
        }
        self.refresh_parents();
    }

    /// Return saved rows whose current directory still needs a no-prompt check.
    pub(super) fn saved_checks(&self) -> Vec<(String, PathBuf)> {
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
        let previous = self.rows[id].access.clone();
        if !self.directory_ids.contains_key(id) && checked.access == FolderAccess::Ready {
            // Legacy choices need explicit review before adopting an identity.
            self.rows.get_mut(id).expect("saved row exists").access = FolderAccess::Missing;
        } else if self.recover_access(id, checked).is_err() {
            return false;
        }
        self.rows[id].access != previous
    }

    pub(super) fn copy_display_counts(&mut self, checked: Catalog) {
        self.count_paths = checked.count_paths;
        self.counts = checked.counts;
        self.worktrees = checked.worktrees;
    }

    pub(super) fn saved_folder(&self, id: &str) -> SavedFolder {
        SavedFolder {
            path: self.rows[id].path.clone(),
            directory_id: self.directory_ids.get(id).map(|id| id.as_str().into()),
        }
    }

    pub(super) async fn verify_folder(
        &self,
        id: &str,
        roots: &FolderRoots,
        foreground: bool,
    ) -> bool {
        let Some(expected) = self.directory_ids.get(id) else {
            return false;
        };
        let path = &self.rows[id].path;
        let folder = if foreground && self.picked.contains(id) {
            inspect_folder_review(path, roots).await
        } else {
            inspect_saved_folder(path, roots).await
        };
        folder.access == FolderAccess::Ready && &folder.id == expected
    }

    /// Keep old automatic rows available to current drafts while removing
    /// them from the suggestions list after a completed recheck.
    pub(super) fn merge_suggestions(&mut self, suggestions: &Suggestions) {
        if self.suggestions_revision == Some(suggestions.revision) {
            return;
        }
        self.suggestions_revision = Some(suggestions.revision);
        let mut editor_ids = BTreeMap::new();
        for id in &suggestions.order {
            let editor_id = if self.picked.contains(id) {
                id.clone()
            } else {
                self.insert(suggestions.rows[id].clone())
            };
            editor_ids.insert(id, editor_id);
        }
        let automatic = editor_ids.values().cloned().collect::<BTreeSet<_>>();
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
                self.directory_ids.remove(&id);
            }
            self.order.retain(|id| self.rows.contains_key(id));
        }
        self.refresh_parents();
    }

    pub(super) fn remember_pick(&mut self, pick: FolderPick) -> Result<String, String> {
        if self.picked.len() >= MAX_ROWS {
            return Err("The added folder list reached its limit.".into());
        }
        let id = self.insert(pick.folder);
        self.picked.insert(id.clone());
        self.suggestions_revision = None;
        self.add_children(pick.children);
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

    /// Upgrade the same editor row only if the opened directory agrees with
    /// its earlier identity. A replacement needs a new explicit choice.
    pub(super) fn recover_access(&mut self, id: &str, checked: Folder) -> Result<(), String> {
        let old = self.rows.get_mut(id).ok_or("The folder list changed.")?;
        if checked.access != FolderAccess::Ready {
            old.access = checked.access;
            return Ok(());
        }
        if self
            .directory_ids
            .get(id)
            .is_some_and(|expected| expected != &checked.id)
        {
            old.access = FolderAccess::Missing;
            return Ok(());
        }
        self.directory_ids.insert(id.into(), checked.id.clone());
        let mut checked = checked;
        checked.id = old.id.clone();
        checked.parent_id = old.parent_id.clone();
        self.rows.insert(id.into(), checked);
        self.refresh_parents();
        Ok(())
    }

    pub(super) fn recover_pick(&mut self, id: &str, pick: FolderPick) -> Result<(), String> {
        self.recover_access(id, pick.folder)?;
        if self.rows[id].access == FolderAccess::Ready {
            self.picked.insert(id.to_owned());
            self.suggestions_revision = None;
            self.add_children(pick.children);
            self.refresh_parents();
        }
        Ok(())
    }

    fn insert(&mut self, mut folder: Folder) -> String {
        let verified = folder.access == FolderAccess::Ready;
        let existing = self.rows.iter().find(|(id, row)| {
            row.path == folder.path
                && self
                    .directory_ids
                    .get(*id)
                    .is_some_and(|known| known == &folder.id)
        });
        let editor_id = existing.map_or_else(|| folder.id.clone(), |(_, row)| row.id.clone());
        let id = editor_id.as_str().to_owned();
        if verified {
            self.directory_ids.insert(id.clone(), folder.id);
            for (key, row) in &mut self.rows {
                if key != &id && row.path == folder.path {
                    row.access = FolderAccess::Missing;
                }
            }
        }
        if !self.rows.contains_key(&id) {
            self.order.push(id.clone());
        }
        folder.id = editor_id;
        self.rows.insert(id.clone(), folder);
        id
    }

    fn refresh_parents(&mut self) {
        let candidates: BTreeMap<_, _> = self
            .rows
            .values()
            .filter(|row| row.access == FolderAccess::Ready)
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
                            let (parent, explicit) = candidates.get(path)?;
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
        _status: CatalogStatus,
        inspected: Option<&str>,
    ) -> Vec<FolderRow> {
        let store = app.state::<Store>().inner().clone();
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
        match tokio::task::spawn_blocking(move || {
            store.folder_session_counts(&paths, now, previous)
        })
        .await
        {
            Ok(Ok(Some(counts))) => self.counts = Some(Arc::new(counts)),
            Ok(Ok(None)) => {}
            _ => self.counts = None,
        }
        let worktree_check = inspected
            .and_then(|id| self.rows.get(id))
            .filter(|folder| folder.has_git_marker)
            .map(|folder| {
                let mut inspected = folder.clone();
                if let Some(id) = self.directory_ids.get(folder.id.as_str()) {
                    inspected.id = id.clone();
                }
                (
                    folder.id.as_str().to_owned(),
                    linked_worktree_count(&inspected),
                )
            });
        if let Some((id, check)) = worktree_check {
            if let WorktreeCount::Exact(count) = check.await {
                self.worktrees.insert(id, count);
            } else {
                self.worktrees.remove(&id);
            }
        }
        self.order
            .iter()
            .filter_map(|id| self.rows.get(id))
            .map(|folder| {
                let id = folder.id.as_str();
                let access = folder.access == FolderAccess::Ready;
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
                    name: path_name(&folder.path),
                    display_path: folder.path.to_string_lossy().into_owned(),
                    kind: if folder.has_git_marker {
                        "repository"
                    } else {
                        "folder"
                    },
                    access: if access { "ready" } else { "requires-access" },
                    access_state: match folder.access {
                        FolderAccess::Ready => "ready",
                        FolderAccess::RequiresGrant(_) => "requires-access",
                        FolderAccess::Denied => "denied",
                        FolderAccess::Missing => "missing",
                        FolderAccess::Unsupported => "unsupported",
                        FolderAccess::Unavailable => "unavailable",
                    },
                    counts: Counts {
                        worktrees: self.worktrees.get(id).copied(),
                    },
                    session_count,
                }
            })
            .collect()
    }
}

fn path_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}
