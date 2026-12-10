use std::{
    collections::{HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    CatalogStatus, Folder, FolderAccess, FolderId, FolderPage, FolderRoots,
    access::{AccessPolicy, DirectoryEntries, EntryKind, bounded_path, same_directory_name},
    worktrees::{CheckoutCheck, check_checkout},
};

const MAX_SEEDS: usize = 512;
use super::MAX_AUTOMATIC_ROWS;
const MAX_VISITS: usize = 16_384;
const MAX_HINT_ANCESTORS: usize = 16;
const GHQ_DEPTH: usize = 3;
pub(super) const MAX_REVIEW_CHILDREN: usize = 64;

enum Seed {
    Container(PathBuf),
    Ghq(PathBuf),
    Recorded(PathBuf, usize),
}

struct Directory {
    folder: Folder,
    entries: DirectoryEntries,
    depth: usize,
    complete: bool,
}

/// Own one bounded walk. Retain open directory iterators only along the
/// ghq host and owner layout. Ordinary candidates get one directory level.
#[derive(Default)]
pub(super) struct Walk {
    seeds: VecDeque<Seed>,
    directories: Vec<Directory>,
    visited: HashMap<PathBuf, usize>,
    recorded: HashSet<PathBuf>,
    folders: HashMap<PathBuf, FolderId>,
    parents: HashMap<FolderId, usize>,
    parent_links: HashSet<FolderId>,
    visits: usize,
    limited: bool,
    gaps: bool,
}

impl Walk {
    pub(super) fn new(roots: FolderRoots, recorded: impl IntoIterator<Item = PathBuf>) -> Self {
        let mut walk = Self {
            gaps: roots.ghq_incomplete,
            ..Self::default()
        };
        if let Some(home) = roots.home.as_ref() {
            for name in ["dev", "code", "IdeaProjects"] {
                walk.seeds.push_back(Seed::Container(home.join(name)));
            }
            if cfg!(target_os = "macos") {
                walk.seeds
                    .push_back(Seed::Container(home.join("Developer")));
            }
            if cfg!(windows) {
                walk.seeds
                    .push_back(Seed::Container(home.join("source").join("repos")));
            }
        }
        if cfg!(windows)
            && let Some(documents) = roots.documents
        {
            walk.seeds
                .push_back(Seed::Container(documents.join("GitHub")));
        }
        if let Some(projects) = roots.projects {
            walk.seeds.push_back(Seed::Container(projects));
        }
        for path in roots.ghq_roots.into_iter().take(MAX_SEEDS) {
            walk.seeds.push_back(Seed::Ghq(path));
        }
        walk.add_recorded(recorded);
        walk
    }

    pub(super) fn add_recorded(&mut self, recorded: impl IntoIterator<Item = PathBuf>) {
        for path in recorded {
            if !bounded_path(&path) {
                self.gaps = true;
                continue;
            }
            if self.recorded.contains(&path) {
                continue;
            }
            if self.recorded.len() == MAX_SEEDS {
                self.limited = true;
                break;
            }
            self.recorded.insert(path.clone());
            self.seeds
                .push_back(Seed::Recorded(path, MAX_HINT_ANCESTORS));
        }
    }

    pub(super) fn recheck_parents(&mut self, paths: Vec<PathBuf>) {
        self.seeds.extend(
            paths
                .into_iter()
                .take(MAX_AUTOMATIC_ROWS)
                .map(Seed::Container),
        );
    }

    pub(super) fn failed() -> Self {
        Self {
            gaps: true,
            ..Self::default()
        }
    }

    pub(super) fn visits(&self) -> usize {
        self.visits
    }

    pub(super) fn advance(
        &mut self,
        policy: &AccessPolicy,
        page_visits: usize,
        page_time: Duration,
    ) -> FolderPage {
        let deadline = Instant::now() + page_time;
        let mut page = FolderPage {
            folders: Vec::new(),
            suggestion_ids: Vec::new(),
            checked_parents: Vec::new(),
            status: CatalogStatus::More,
        };
        for _ in 0..page_visits {
            if !self.has_work() || Instant::now() >= deadline {
                break;
            }
            if self.visits == MAX_VISITS || self.folders.len() == MAX_AUTOMATIC_ROWS {
                self.limited = true;
                self.seeds.clear();
                self.directories.clear();
                break;
            }
            self.visits += 1;
            self.visit(policy, &mut page, deadline);
        }
        page.status = if self.has_work() {
            CatalogStatus::More
        } else if self.gaps {
            CatalogStatus::Incomplete
        } else if self.limited {
            CatalogStatus::Limited
        } else {
            CatalogStatus::Complete
        };
        page
    }

    fn has_work(&self) -> bool {
        !self.seeds.is_empty() || !self.directories.is_empty()
    }

    fn visit(&mut self, policy: &AccessPolicy, page: &mut FolderPage, deadline: Instant) {
        if let Some(dir) = self.directories.last_mut() {
            let Some(entry) = dir.entries.next() else {
                if dir.complete {
                    page.checked_parents.push(dir.folder.path.clone());
                }
                self.directories.pop();
                return;
            };
            let parent = dir.folder.clone();
            let depth = dir.depth;
            let Ok((path, kind)) = entry else {
                self.gaps = true;
                self.directories.pop();
                return;
            };
            if skip_child(&path, policy.home.as_deref()) {
                return;
            }
            match kind.verified(policy, &path) {
                Ok(EntryKind::Directory) => {}
                Err(FolderAccess::Denied | FolderAccess::Unavailable) => {
                    self.gaps = true;
                    dir.complete = false;
                    return;
                }
                _ => return,
            }
            let (child, entries) = match policy.inspect_directory(&path) {
                Ok(result) => result,
                Err(FolderAccess::Denied | FolderAccess::Unavailable) => {
                    self.gaps = true;
                    dir.complete = false;
                    return;
                }
                Err(_) => return,
            };
            let checkout = check_checkout(policy, &child);
            if Instant::now() >= deadline {
                self.gaps = true;
                dir.complete = false;
                return;
            }
            if checkout == CheckoutCheck::Incomplete {
                self.gaps = true;
                dir.complete = false;
            }
            if checkout == CheckoutCheck::Verified
                && !self.publish(policy, parent, child.clone(), page, deadline)
            {
                self.directories
                    .last_mut()
                    .expect("current directory")
                    .complete = false;
            }
            if depth > 1 {
                self.descend(child, entries, depth - 1);
            }
        } else if let Some(seed) = self.seeds.pop_front() {
            let (path, depth, protected_is_gap) = match seed {
                Seed::Container(path) => (path, 1, false),
                Seed::Ghq(path) => (path, GHQ_DEPTH, true),
                Seed::Recorded(path, remaining) => {
                    self.visit_recorded(policy, &path, remaining, page, deadline);
                    return;
                }
            };
            if is_candidate(&path, policy.home.as_deref()) {
                match self.inspect(policy, &path) {
                    Ok((folder, entries)) => self.descend(folder, entries, depth),
                    Err(FolderAccess::RequiresGrant(_)) => {
                        self.gaps |= protected_is_gap;
                        page.checked_parents.push(path);
                    }
                    Err(FolderAccess::Missing | FolderAccess::Unsupported) => {
                        page.checked_parents.push(path);
                    }
                    Err(_) => {}
                }
            }
        }
    }

    fn visit_recorded(
        &mut self,
        policy: &AccessPolicy,
        path: &Path,
        remaining: usize,
        page: &mut FolderPage,
        deadline: Instant,
    ) {
        if !is_candidate(path, policy.home.as_deref()) {
            return;
        }
        let Ok((folder, _)) = self.inspect(policy, path) else {
            return;
        };
        let Some(parent) = folder.path.parent() else {
            return;
        };
        match check_checkout(policy, &folder) {
            CheckoutCheck::Verified => {
                if is_candidate(parent, policy.home.as_deref())
                    && let Ok((parent, entries)) = self.inspect(policy, parent)
                    && Instant::now() < deadline
                {
                    self.publish(policy, parent.clone(), folder, page, deadline);
                    self.descend(parent, entries, 1);
                }
            }
            CheckoutCheck::NotCheckout if !folder.has_git_marker && remaining > 1 => {
                self.seeds
                    .push_front(Seed::Recorded(parent.to_owned(), remaining - 1));
            }
            CheckoutCheck::Incomplete => self.gaps = true,
            CheckoutCheck::Excluded | CheckoutCheck::NotCheckout => {}
        }
    }

    fn inspect(
        &mut self,
        policy: &AccessPolicy,
        path: &Path,
    ) -> Result<(Folder, DirectoryEntries), FolderAccess> {
        let result = policy.inspect_directory(path);
        if matches!(
            result,
            Err(FolderAccess::Denied | FolderAccess::Unavailable)
        ) {
            self.gaps = true;
        }
        result
    }

    fn descend(&mut self, folder: Folder, entries: DirectoryEntries, depth: usize) {
        let checked = self.visited.entry(folder.path.clone()).or_default();
        if *checked < depth {
            *checked = depth;
            self.directories.push(Directory {
                folder,
                entries,
                depth,
                complete: true,
            });
        }
    }

    fn publish(
        &mut self,
        policy: &AccessPolicy,
        parent: Folder,
        mut child: Folder,
        page: &mut FolderPage,
        deadline: Instant,
    ) -> bool {
        if !is_candidate(&parent.path, policy.home.as_deref())
            || !policy
                .inspect_folder(&parent.path)
                .is_ok_and(|checked| checked.id == parent.id)
        {
            self.gaps = true;
            return false;
        }
        if Instant::now() >= deadline {
            self.gaps = true;
            return false;
        }
        let new_parent = !self.folders.contains_key(&parent.path);
        let new_child = !self.folders.contains_key(&child.path);
        let new_link = !self.parent_links.contains(&child.id);
        if self.folders.len() + usize::from(new_parent) + usize::from(new_child)
            > MAX_AUTOMATIC_ROWS
            || (new_link && self.parents.get(&parent.id) == Some(&MAX_REVIEW_CHILDREN))
        {
            self.limited = true;
            return false;
        }
        if [&parent, &child].iter().any(|folder| {
            self.folders
                .get(&folder.path)
                .is_some_and(|id| id != &folder.id)
        }) {
            self.gaps = true;
            return false;
        }
        if let std::collections::hash_map::Entry::Vacant(entry) =
            self.parents.entry(parent.id.clone())
        {
            entry.insert(0);
            page.suggestion_ids.push(parent.id.clone());
        }
        if new_parent {
            self.folders.insert(parent.path.clone(), parent.id.clone());
            page.folders.push(parent.clone());
        }
        child.parent_id = Some(parent.id.clone());
        if new_link {
            *self.parents.get_mut(&parent.id).expect("parent was added") += 1;
            self.parent_links.insert(child.id.clone());
            self.folders.insert(child.path.clone(), child.id.clone());
            // An existing suggestion can later gain its own parent.
            page.folders.push(child);
        }
        true
    }
}

fn is_candidate(path: &Path, home: Option<&Path>) -> bool {
    let is_home = |path: &Path| home.is_some_and(|home| same_directory_name(path, home));
    path.file_name().is_some()
        && !is_home(path)
        && !path
            .ancestors()
            .take_while(|path| !is_home(path))
            .filter(|path| path.file_name().is_some())
            .any(|path| skip_child(path, home))
}

pub(super) fn skip_child(path: &Path, home: Option<&Path>) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    name.starts_with('.')
        || (cfg!(target_os = "macos")
            && path
                .parent()
                .zip(home)
                .is_some_and(|(parent, home)| same_directory_name(parent, home))
            && name.eq_ignore_ascii_case("Library"))
        || [
            "build",
            "deriveddata",
            "dist",
            "node_modules",
            "out",
            "pods",
            "target",
            "vendor",
        ]
        .iter()
        .any(|skipped| name.eq_ignore_ascii_case(skipped))
}

#[cfg(test)]
#[path = "../tests/folder_catalog_walk_tests.rs"]
mod tests;
