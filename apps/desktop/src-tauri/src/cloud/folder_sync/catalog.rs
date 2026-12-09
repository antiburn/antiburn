//! Keep native folder locators separate from renderer labels.

use super::super::folder_catalog::{
    CatalogStatus, Folder, FolderAccess, FolderCatalog, FolderId, FolderRoots, WorktreeCount,
    inspect_selected_folder,
};
use crate::store::{Store, folder_session_evidence::FolderSessionCounts};
use antiburn_local::discovery::session_history::local_absolute_path;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::{Path, PathBuf},
};
use tauri::{AppHandle, Manager};

const MAX_ROWS: usize = 512;

type Rows = BTreeMap<String, Folder>;

/// Keep the editor ID and directory identity separate. Access recovery can
/// change the latter from unknown to verified without dropping a draft row.
#[derive(Clone, Deserialize, Serialize)]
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
    access: &'static str,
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
#[serde(tag = "status", rename_all = "kebab-case")]
enum Count {
    LowerBound { exact: u64, subtree: u64 },
}

/// One device-local crawl per editor host. A snapshot merges pages by ID.
/// Confirmed folder paths are saved separately with the policy.
#[derive(Default)]
pub(super) struct Catalog {
    walk: Option<FolderCatalog>,
    finished: Option<CatalogStatus>,
    rows: Rows,
    picked: BTreeSet<PathBuf>,
    retired: BTreeSet<String>,
    directory_ids: BTreeMap<String, FolderId>,
    count_paths: Vec<PathBuf>,
    counts: Option<FolderSessionCounts>,
    worktrees: BTreeMap<String, u32>,
}

impl Catalog {
    pub(super) fn folders(&self) -> &Rows {
        &self.rows
    }

    pub(super) fn suggestion_ids(&self) -> Vec<String> {
        self.rows
            .keys()
            .filter(|id| !self.retired.contains(*id))
            .cloned()
            .collect()
    }

    /// Keep saved choices visible even when the current crawl cannot open them.
    pub(super) fn restore(&mut self, saved: &BTreeMap<String, SavedFolder>) {
        for (id, saved) in saved {
            self.rows.entry(id.clone()).or_insert_with(|| Folder {
                id: FolderId::from_saved(id),
                path: saved.path.clone(),
                parent_id: None,
                access: FolderAccess::Unavailable,
                has_git_marker: false,
            });
            if let Some(directory_id) = &saved.directory_id {
                self.directory_ids
                    .entry(id.clone())
                    .or_insert_with(|| FolderId::from_saved(directory_id));
            }
        }
        self.refresh_parents();
    }

    pub(super) fn saved_folder(&self, id: &str) -> SavedFolder {
        SavedFolder {
            path: self.rows[id].path.clone(),
            directory_id: self.directory_ids.get(id).map(|id| id.as_str().into()),
        }
    }

    pub(super) async fn verify_folder(&mut self, id: &str, grants: &HashSet<String>) -> bool {
        let Some(expected) = self.directory_ids.get(id) else {
            return false;
        };
        let folder = inspect_selected_folder(&self.rows[id].path, grants).await;
        folder.access == FolderAccess::Ready && &folder.id == expected
    }

    /// Advance at most one bounded page. Cached local paths only seed the
    /// filesystem crawl. They do not grant source or upload access.
    pub(super) async fn next(
        &mut self,
        app: &AppHandle,
        saved: impl IntoIterator<Item = PathBuf>,
        refresh: bool,
    ) -> Result<CatalogStatus, String> {
        if refresh {
            self.walk = None;
            self.finished = None;
            self.worktrees.clear();
        }
        if let Some(status) = self.finished {
            return Ok(status);
        }
        if self.walk.is_none() {
            let store = app.state::<Store>().inner().clone();
            let (grants, recorded) = tokio::task::spawn_blocking(move || {
                let grants = store.repository_policy_snapshot()?.granted_dirs;
                let recorded = store.cloud_recent_worktree_cwds()?;
                Ok::<_, anyhow::Error>((grants, recorded))
            })
            .await
            .map_err(|_| "Could not read local folder access.")?
            .map_err(|_| "Could not read local folder access.")?;
            let roots = FolderRoots::from_desktop(app, &grants)
                .await
                .map_err(|_| "Could not find work folders.")?;
            let seeds: BTreeSet<_> = saved
                .into_iter()
                .chain(self.picked.iter().cloned())
                .collect();
            self.walk = Some(FolderCatalog::new(
                roots,
                seeds,
                recorded.into_iter().map(PathBuf::from),
                grants,
            ));
        }
        let page = self
            .walk
            .as_mut()
            .expect("a catalog was opened")
            .next_page()
            .await
            .map_err(|_| "Could not check work folders.")?;
        for id in page.removed_ids {
            if let Some(row) = self.rows.get_mut(id.as_str())
                && !self.directory_ids.contains_key(id.as_str())
            {
                self.retired.insert(id.as_str().into());
                row.access = FolderAccess::Unavailable;
            }
        }
        for folder in page.folders {
            self.insert(folder)?;
        }
        self.refresh_parents();
        self.finished = (page.status != CatalogStatus::More).then_some(page.status);
        Ok(page.status)
    }

    pub(super) fn remember_pick(&mut self, folder: Folder) -> Result<String, String> {
        let id = self.insert(folder.clone())?;
        self.picked.insert(folder.path);
        self.refresh_parents();
        Ok(id)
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
            old.access = FolderAccess::Unavailable;
            return Err("The folder changed. Choose it again.".into());
        }
        self.directory_ids.insert(id.into(), checked.id.clone());
        let mut checked = checked;
        checked.id = old.id.clone();
        checked.parent_id = old.parent_id.clone();
        self.rows.insert(id.into(), checked);
        self.retired.remove(id);
        self.walk = None;
        self.finished = None;
        self.refresh_parents();
        Ok(())
    }

    fn insert(&mut self, mut folder: Folder) -> Result<String, String> {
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
        if self.rows.len() == MAX_ROWS && !self.rows.contains_key(&id) {
            return Err("The work folder list reached its limit.".into());
        }
        if matches!(folder.access, FolderAccess::RequiresGrant(_))
            && self
                .rows
                .get(&id)
                .is_some_and(|row| row.access == FolderAccess::Ready)
        {
            // A background probe defers protected paths even after access.
            return Ok(id);
        }
        if verified {
            self.directory_ids.insert(id.clone(), folder.id);
            for (key, row) in &mut self.rows {
                if key != &id && row.path == folder.path {
                    row.access = FolderAccess::Unavailable;
                    self.retired.insert(key.clone());
                }
            }
        }
        self.retired.remove(&id);
        folder.id = editor_id;
        self.rows.insert(id.clone(), folder);
        Ok(id)
    }

    fn refresh_parents(&mut self) {
        let parents: BTreeMap<_, _> = self
            .rows
            .iter()
            .map(|(id, folder)| {
                let parent = self
                    .rows
                    .values()
                    .filter(|row| row.path != folder.path && folder.path.starts_with(&row.path))
                    .max_by_key(|row| {
                        (
                            row.path.components().count(),
                            row.access == FolderAccess::Ready,
                        )
                    })
                    .map(|row| row.id.clone());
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
            .map(|counts| (counts.revision, counts.expires_at));
        let now = super::super::now();
        match tokio::task::spawn_blocking(move || {
            store.folder_session_counts(&paths, now, previous)
        })
        .await
        {
            Ok(Ok(Some(counts))) => self.counts = Some(counts),
            Ok(Ok(None)) => {}
            _ => self.counts = None,
        }
        let worktree_check = inspected
            .and_then(|id| self.walk.as_ref().zip(self.rows.get(id)))
            .filter(|(_, folder)| folder.has_git_marker)
            .map(|(walk, folder)| {
                let mut inspected = folder.clone();
                if let Some(id) = self.directory_ids.get(folder.id.as_str()) {
                    inspected.id = id.clone();
                }
                (
                    folder.id.as_str().to_owned(),
                    walk.linked_worktree_count(&inspected),
                )
            });
        if let Some((id, check)) = worktree_check {
            if let WorktreeCount::Exact(count) = check.await {
                self.worktrees.insert(id, count);
            } else {
                self.worktrees.remove(&id);
            }
        }
        self.rows
            .values()
            .map(|folder| {
                let id = folder.id.as_str();
                let access = folder.access == FolderAccess::Ready;
                let session_count = self
                    .counts
                    .as_ref()
                    .filter(|_| access)
                    .and_then(|counts| {
                        let path = local_absolute_path(folder.path.to_str()?)?;
                        counts.counts.get(&path)
                    })
                    .filter(|count| count.subtree > 0)
                    .map(|count| Count::LowerBound {
                        exact: count.exact,
                        subtree: count.subtree,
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
