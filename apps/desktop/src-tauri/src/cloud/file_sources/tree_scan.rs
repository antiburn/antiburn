use super::{Page, open_listed, read_codex_exclusions};
use crate::store::cloud_capture::SourceKind;
use antiburn_cloud_capture::{
    Candidate, EntryKind, Error, Limits, SourceDirectoryEntries, SourceDirectoryGeneration,
};
use antiburn_local::discovery::{
    AgentExplorer,
    agents::{codex::CodexExplorer, pi::PiExplorer},
};
use std::{
    collections::{BTreeMap, HashSet, btree_map::Entry},
    ops::Bound,
    path::{Path, PathBuf},
    time::Instant,
};

#[cfg(test)]
thread_local! {
    pub(in crate::cloud) static ENTRY_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(in crate::cloud) static HEADER_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

struct DirectoryFrame {
    path: PathBuf,
    entries: SourceDirectoryEntries,
}

#[cfg(all(test, unix))]
#[path = "tests/tree_scan_tests.rs"]
mod tests;

/// One scan generation for a single Pi or Codex root. A bounded blocking worker
/// owns the cursor. Dropping it closes the directory handles. A restart or a
/// new generation starts a new inventory; the job store owns upload receipts.
pub(in crate::cloud) struct TreeScan {
    kind: SourceKind,
    root: PathBuf,
    restarts: u8,
    max_levels: usize,
    directories: Vec<DirectoryFrame>,
    next_directory: Option<PathBuf>,
    next_header: Option<(String, PathBuf)>,
    validate: Vec<(PathBuf, SourceDirectoryGeneration)>,
    // A conflicting filename remains ambiguous even if one header is unreadable.
    paths: BTreeMap<String, Option<PathBuf>>,
    partial: bool,
    missing_names: bool,
}

/// Header-proved folder evidence only. Before completion a later file may
/// identify the same native session. Never authorize upload with a preview.
pub(in crate::cloud) struct ScanTurn {
    pub(in crate::cloud) preview: Vec<Candidate>,
    /// Directory opens, entry reads (including EOF), and header checks attempted.
    pub(in crate::cloud) visited: usize,
    pub(in crate::cloud) complete: bool,
    pub(in crate::cloud) partial: bool,
}

impl TreeScan {
    pub(in crate::cloud) fn new(kind: SourceKind, root: &Path) -> Result<Self, Error> {
        let max_levels = match kind {
            SourceKind::PiJsonl => 2,
            SourceKind::CodexJsonl => 4,
            _ => return Err(Error::InvalidSource),
        };
        if !root.is_absolute() {
            return Err(Error::InvalidSource);
        }
        Ok(Self {
            kind,
            root: root.into(),
            restarts: 0,
            max_levels,
            directories: Vec::new(),
            next_directory: Some(root.into()),
            next_header: None,
            validate: Vec::new(),
            paths: BTreeMap::new(),
            partial: false,
            missing_names: false,
        })
    }

    fn complete(&self) -> bool {
        self.next_directory.is_none()
            && self.next_header.is_none()
            && self.directories.is_empty()
            && self.validate.is_empty()
    }

    /// Spend at most `budget` units. Keep the next unread directory entry or
    /// pending header in memory, including when this turn proves no folder.
    pub(in crate::cloud) fn turn(
        &mut self,
        budget: usize,
        limits: &Limits,
    ) -> Result<ScanTurn, Error> {
        self.turn_until(budget, limits, None, &|| true)
    }

    pub(in crate::cloud) fn turn_until(
        &mut self,
        budget: usize,
        limits: &Limits,
        deadline: Option<Instant>,
        current: &dyn Fn() -> bool,
    ) -> Result<ScanTurn, Error> {
        let excluded = self.exclusions(deadline)?;
        let mut preview = Vec::new();
        let mut visited = 0;
        while visited < budget
            && !self.complete()
            && current()
            && deadline.is_none_or(|deadline| Instant::now() < deadline)
        {
            visited += 1;
            if let Some((id, path)) = self.next_header.take() {
                #[cfg(test)]
                HEADER_READS.set(HEADER_READS.get() + 1);
                match open_listed(self.kind, Some(&path), &id, limits, &excluded) {
                    Ok(candidate) => preview.push(candidate),
                    Err(Error::SourceExcluded) => (),
                    Err(_) => self.partial = true,
                }
                continue;
            }
            if let Some(path) = self.next_directory.take() {
                match SourceDirectoryEntries::open(&path)
                    .and_then(|entries| Ok((entries.generation()?, entries)))
                {
                    Ok((generation, entries)) => {
                        self.validate.push((path.clone(), generation));
                        self.directories.push(DirectoryFrame { path, entries });
                    }
                    Err(_) => self.missing_names = true,
                }
                continue;
            }
            let levels = self.directories.len();
            let Some(directory) = self.directories.last_mut() else {
                if let Some((path, generation)) = self.validate.pop() {
                    match generation.matches_path(&path) {
                        Ok(true) => (),
                        Ok(false) if self.restarts < 2 => {
                            self.restarts += 1;
                            self.next_directory = Some(self.root.clone());
                            self.validate.clear();
                            self.paths.clear();
                            self.partial = false;
                            self.missing_names = false;
                            preview.clear();
                        }
                        _ => self.missing_names = true,
                    }
                }
                continue;
            };
            #[cfg(test)]
            ENTRY_READS.set(ENTRY_READS.get() + 1);
            match directory.entries.next_entry() {
                Ok(Some(entry)) => {
                    let Ok(kind) = entry.kind else {
                        self.missing_names = true;
                        continue;
                    };
                    let path = directory.path.join(entry.name);
                    if kind == EntryKind::Directory && levels < self.max_levels {
                        self.next_directory = Some(path);
                    } else if kind == EntryKind::File
                        && path.extension().is_some_and(|e| e == "jsonl")
                    {
                        self.record_file(path);
                    }
                }
                result => {
                    self.missing_names |= result.is_err();
                    self.directories.pop();
                }
            }
        }
        Ok(ScanTurn {
            preview,
            visited,
            complete: self.complete(),
            partial: self.partial || self.missing_names,
        })
    }

    fn exclusions(&self, deadline: Option<Instant>) -> Result<HashSet<String>, Error> {
        if self.kind == SourceKind::CodexJsonl {
            read_codex_exclusions(&self.root, deadline)
        } else {
            Ok(HashSet::new())
        }
    }

    fn record_file(&mut self, path: PathBuf) {
        let id = match self.kind {
            SourceKind::PiJsonl => PiExplorer.recover_session_id_from_path(&path),
            SourceKind::CodexJsonl => CodexExplorer.recover_session_id_from_path(&path),
            _ => None,
        };
        if let Some(id) = id {
            match self.paths.entry(id.clone()) {
                Entry::Vacant(entry) => {
                    entry.insert(Some(path.clone()));
                }
                Entry::Occupied(mut entry) => {
                    entry.insert(None);
                    self.partial = true;
                }
            }
            // Each file can prove its own folder, including a conflicting file.
            self.next_header = Some((id, path));
        }
    }

    fn check_inventory(&self) -> Result<(), Error> {
        if !self.complete() {
            return Err(Error::Busy);
        }
        if self.missing_names {
            return Err(Error::InvalidSource);
        }
        Ok(())
    }

    /// Recheck the owned header at the only matching path in the settled inventory.
    pub(in crate::cloud) fn reopen(&self, id: &str, limits: &Limits) -> Result<Candidate, Error> {
        self.check_inventory()?;
        let excluded = self.exclusions(None)?;
        let path = self.paths.get(id).and_then(Option::as_deref);
        open_listed(self.kind, path, id, limits, &excluded)
    }

    /// Page in descending native ID order, as the upload cursor requires.
    /// A skipped ID still consumes a visit and advances this page's continuation.
    pub(in crate::cloud) fn unique_page(
        &self,
        after: Option<&str>,
        size: usize,
        limits: &Limits,
    ) -> Result<Page, Error> {
        self.check_inventory()?;
        if size == 0 {
            return Err(Error::Limit);
        }
        let excluded = self.exclusions(None)?;
        let upper = after.map_or(Bound::Unbounded, Bound::Excluded);
        let mut items = self
            .paths
            .range::<str, _>((Bound::Unbounded, upper))
            .rev()
            .peekable();
        let mut page = Page {
            candidates: Vec::new(),
            next_cursor: None,
            partial: self.partial,
            visited: 0,
        };
        let mut last = None;
        for (id, path) in items.by_ref().take(size) {
            page.visited += 1;
            last = Some(id);
            if let Some(path) = path {
                match open_listed(self.kind, Some(path), id, limits, &excluded) {
                    Ok(candidate) => page.candidates.push(candidate),
                    Err(Error::SourceExcluded) => (),
                    Err(_) => page.partial = true,
                }
            }
        }
        if items.peek().is_some() {
            page.next_cursor = last.cloned();
        }
        Ok(page)
    }
}
