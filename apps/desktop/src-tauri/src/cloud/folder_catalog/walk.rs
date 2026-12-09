use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    fs::{self, ReadDir},
    io,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

use super::{
    CatalogStatus, Folder, FolderAccess, FolderId, FolderPage, FolderRoots,
    access::{AccessPolicy, bounded_path},
};

const MAX_SEEDS: usize = 512;
const MAX_FOLDERS: usize = 1024;
const MAX_VISITS: usize = 16_384;
// Depth-first traversal holds at most this many directory handles.
const MAX_DEPTH: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
enum SeedKind {
    Selected,
    Recorded,
    Container,
    Ghq,
}

struct Seed {
    path: PathBuf,
    kind: SeedKind,
}

struct Directory {
    entries: ReadDir,
    remaining_depth: usize,
    suggest_children: bool,
}

/// Own open directory iterators across turns. Do not collect or sort a
/// directory's entries to make a continuation.
pub(super) struct Walk {
    seeds: VecDeque<Seed>,
    roots: VecDeque<(PathBuf, bool)>,
    directories: Vec<Directory>,
    visited: BTreeMap<PathBuf, usize>,
    folders: BTreeMap<PathBuf, Folder>,
    visits: usize,
    limited: bool,
    gaps: bool,
}

impl Walk {
    pub(super) fn new(
        roots: FolderRoots,
        selected: impl IntoIterator<Item = PathBuf>,
        recorded: impl IntoIterator<Item = PathBuf>,
    ) -> Self {
        let hints = roots
            .documents
            .map(|documents| documents.join("GitHub"))
            .into_iter()
            .chain(roots.home.as_ref().into_iter().flat_map(|home| {
                ["source/repos", "dev", "code"]
                    .into_iter()
                    .filter(|name| cfg!(windows) || *name != "source/repos")
                    .map(|name| home.join(name))
            }));
        let mut seeds = selected
            .into_iter()
            .map(|path| (path, SeedKind::Selected))
            .chain(hints.map(|path| (path, SeedKind::Container)))
            .chain(
                roots
                    .ghq_roots
                    .into_iter()
                    .map(|path| (path, SeedKind::Ghq)),
            )
            .chain(recorded.into_iter().map(|path| (path, SeedKind::Recorded)));
        let mut walk = Self::empty();
        for (path, kind) in seeds.by_ref().take(MAX_SEEDS) {
            if bounded_path(&path) {
                walk.seeds.push_back(Seed { path, kind });
            } else if kind == SeedKind::Selected {
                walk.gaps = true;
            }
        }
        walk.limited = seeds.next().is_some();
        walk
    }

    pub(super) fn failed() -> Self {
        let mut walk = Self::empty();
        walk.gaps = true;
        walk
    }

    fn empty() -> Self {
        Self {
            seeds: VecDeque::new(),
            roots: VecDeque::new(),
            directories: Vec::new(),
            visited: BTreeMap::new(),
            folders: BTreeMap::new(),
            visits: 0,
            limited: false,
            gaps: false,
        }
    }

    pub(super) fn advance(
        &mut self,
        policy: &AccessPolicy,
        page_visits: usize,
        page_time: Duration,
    ) -> FolderPage {
        let deadline = Instant::now() + page_time;
        let mut changed = BTreeSet::new();
        for _ in 0..page_visits {
            if !self.has_work() || Instant::now() >= deadline {
                break;
            }
            if self.visits == MAX_VISITS || self.folders.len() == MAX_FOLDERS {
                self.limited = true;
                self.seeds.clear();
                self.roots.clear();
                self.directories.clear();
                break;
            }
            self.visits += 1;
            self.visit(policy, &mut changed);
        }
        let status = if self.has_work() {
            CatalogStatus::More
        } else if self.limited {
            CatalogStatus::Limited
        } else if self.gaps {
            CatalogStatus::Incomplete
        } else {
            CatalogStatus::Complete
        };
        FolderPage {
            folders: self.parent_updates(changed),
            status,
        }
    }

    fn has_work(&self) -> bool {
        !self.seeds.is_empty() || !self.roots.is_empty() || !self.directories.is_empty()
    }

    fn visit(&mut self, policy: &AccessPolicy, changed: &mut BTreeSet<PathBuf>) {
        if let Some(seed) = self.seeds.pop_front() {
            self.visit_seed(policy, seed, changed);
        } else if let Some(directory) = self.directories.last_mut() {
            let remaining_depth = directory.remaining_depth - 1;
            let suggest = directory.suggest_children;
            let Some(entry) = directory.entries.next() else {
                self.directories.pop();
                return;
            };
            let entry = entry.and_then(|entry| Ok((entry.file_type()?, entry)));
            match entry {
                Ok((kind, entry)) if kind.is_dir() => {
                    let candidate = entry.path();
                    if skip_child(&candidate, policy.home.as_deref()) {
                        return;
                    }
                    match policy.open_directory(&candidate) {
                        Ok((path, entries)) => {
                            let has_git_marker = self.has_git_marker(&path);
                            if suggest || has_git_marker {
                                self.add(
                                    path.clone(),
                                    FolderAccess::Ready,
                                    has_git_marker,
                                    changed,
                                );
                            }
                            self.descend(path, entries, remaining_depth, false);
                        }
                        Err(FolderAccess::Missing) => {}
                        Err(access) => {
                            self.gaps = true;
                            if suggest {
                                self.add(candidate, access, false, changed);
                            }
                        }
                    }
                }
                Err(_) => self.gaps = true,
                Ok(_) => {}
            }
        } else if let Some((path, suggest_children)) = self.roots.pop_front() {
            match policy.open_directory(&path) {
                Ok((path, entries)) => self.descend(path, entries, MAX_DEPTH, suggest_children),
                Err(_) => self.gaps = true,
            }
        }
    }

    fn visit_seed(&mut self, policy: &AccessPolicy, seed: Seed, changed: &mut BTreeSet<PathBuf>) {
        match policy.open_directory(&seed.path) {
            Ok((path, _)) => {
                let has_git_marker = self.has_git_marker(&path);
                if seed.kind != SeedKind::Ghq || has_git_marker {
                    self.add(path.clone(), FolderAccess::Ready, has_git_marker, changed);
                }
                self.roots
                    .push_back((path, seed.kind == SeedKind::Container));
            }
            Err(FolderAccess::Missing) if seed.kind != SeedKind::Selected => {}
            Err(access) => {
                self.gaps = true;
                self.add(seed.path, access, false, changed);
            }
        }
    }

    fn descend(
        &mut self,
        path: PathBuf,
        entries: ReadDir,
        remaining_depth: usize,
        suggest_children: bool,
    ) {
        if remaining_depth == 0 {
            return;
        }
        let visited = self.visited.entry(path.clone()).or_default();
        if *visited > remaining_depth || (*visited == remaining_depth && !suggest_children) {
            return;
        }
        *visited = remaining_depth;
        self.directories.push(Directory {
            entries,
            remaining_depth,
            suggest_children,
        });
    }

    fn has_git_marker(&mut self, path: &Path) -> bool {
        match fs::symlink_metadata(path.join(".git")) {
            Ok(metadata) => metadata.is_file() || metadata.is_dir(),
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(_) => {
                self.gaps = true;
                false
            }
        }
    }

    fn add(
        &mut self,
        path: PathBuf,
        access: FolderAccess,
        has_git_marker: bool,
        changed: &mut BTreeSet<PathBuf>,
    ) {
        if let Some(folder) = self.folders.get_mut(&path) {
            if folder.access == access && folder.has_git_marker == has_git_marker {
                return;
            }
            folder.access = access;
            folder.has_git_marker = has_git_marker;
        } else {
            self.folders.insert(
                path.clone(),
                Folder {
                    id: FolderId::for_path(&path),
                    path: path.clone(),
                    access,
                    has_git_marker,
                    parent_id: None,
                },
            );
        }
        changed.insert(path);
    }

    /// Component order puts each parent before its descendants. Report a
    /// changed child if a later page adds its nearest known parent.
    fn parent_updates(&mut self, changed: BTreeSet<PathBuf>) -> Vec<Folder> {
        let mut ancestors: Vec<(&Path, &FolderId)> = Vec::new();
        let mut updates = Vec::new();
        for row in self.folders.values_mut() {
            while ancestors
                .last()
                .is_some_and(|(path, _)| !row.path.starts_with(path))
            {
                ancestors.pop();
            }
            let parent = if row.access == FolderAccess::Ready {
                ancestors.last().map(|(_, id)| (*id).clone())
            } else {
                None
            };
            if row.parent_id != parent || changed.contains(&row.path) {
                row.parent_id = parent;
                updates.push(row.clone());
            }
            if row.access == FolderAccess::Ready {
                ancestors.push((&row.path, &row.id));
            }
        }
        updates
    }
}

fn skip_child(path: &Path, home: Option<&Path>) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return true;
    };
    name.starts_with('.')
        || (cfg!(target_os = "macos")
            && path.parent() == home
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
