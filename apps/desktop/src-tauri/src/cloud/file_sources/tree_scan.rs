use super::{Page, open_listed, source_metadata};
use crate::store::cloud_capture::SourceKind;
use antiburn_cloud_capture::{
    Candidate, EntryKind, Error, Limits, SourceDirectoryEntries, SourceDirectoryGeneration,
};
use antiburn_local::discovery::{
    AgentExplorer,
    agents::{codex::CodexExplorer, pi::PiExplorer},
};
use rusqlite::{Connection, OptionalExtension, params};
use std::{
    path::{Path, PathBuf},
    time::Instant,
};

struct DirectoryFrame {
    path: PathBuf,
    entries: SourceDirectoryEntries,
    layout: Layout,
}

enum PendingHeader {
    Session(String, PathBuf),
    PiChild(PathBuf),
}

/// Each Pi launch adds three directories. Stop after eight nested launches.
const MAX_PI_LEVELS: usize = 2 + 3 * 8;

#[derive(Clone, Copy)]
enum Layout {
    Codex,
    PiRoot,
    PiProject,
    PiParent,
    PiRun,
    PiForks,
    PiFresh,
    PiFork,
}

impl Layout {
    /// Only follow provider directories. The capture reader verifies the
    /// relationship separately from the names used to find the transcript.
    fn descend(self, path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str();
        let run = || {
            name.is_some_and(|s| {
                s.len() <= 128
                    && s.bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
            })
        };
        let parent = || {
            name.and_then(|s| s.rsplit_once('_'))
                .is_some_and(|(prefix, id)| !prefix.is_empty() && !id.is_empty())
        };
        match self {
            Self::Codex => Some(Self::Codex),
            Self::PiRoot if parent() && has_journal(path) => Some(Self::PiParent),
            Self::PiRoot => Some(Self::PiProject),
            Self::PiProject | Self::PiFork if parent() && has_journal(path) => Some(Self::PiParent),
            Self::PiFresh if name == Some("session") && has_journal(path) => Some(Self::PiParent),
            Self::PiParent if name == Some("forks") => Some(Self::PiForks),
            Self::PiParent if run() => Some(Self::PiRun),
            Self::PiForks if run() => Some(Self::PiFork),
            Self::PiRun
                if name.and_then(|s| s.strip_prefix("run-")).is_some_and(|n| {
                    n.parse::<u32>().is_ok_and(|index| n == index.to_string())
                }) =>
            {
                Some(Self::PiFresh)
            }
            _ => None,
        }
    }
}

fn journal_path(stem: &Path) -> PathBuf {
    let mut name = stem.as_os_str().to_owned();
    name.push(".jsonl");
    name.into()
}

fn has_journal(stem: &Path) -> bool {
    source_metadata(&journal_path(stem)).is_ok_and(|metadata| metadata.is_file())
}

/// Check the layout before a child header can supply its ID. No path from
/// the transcript participates in this decision.
fn pi_chain_allowed(root: &Path, path: &Path, allowed: &dyn Fn(&Path) -> bool) -> bool {
    if !allowed(path) {
        return false;
    }
    let mut file = path.to_owned();
    while let Ok(relative) = file.strip_prefix(root) {
        if relative.components().count() <= 2 {
            return true;
        }
        let Some(stem) = file.ancestors().nth(3) else {
            return false;
        };
        file = journal_path(stem);
        if !file.starts_with(root) || !allowed(&file) {
            return false;
        }
    }
    false
}

#[cfg(test)]
#[path = "tests/tree_scan_integration_tests.rs"]
mod tests;

/// One scan generation for a single Pi or Codex root. A bounded blocking worker
/// owns the cursor. The directory stack follows the depth limit. Dropping or
/// restarting the scan discards its temporary SQLite inventory.
pub(in crate::cloud) struct TreeScan {
    kind: SourceKind,
    root: PathBuf,
    restarts: u8,
    max_levels: usize,
    directories: Vec<DirectoryFrame>,
    next_directory: Option<(PathBuf, Layout)>,
    remaining_entries: Option<usize>,
    next_header: Option<PendingHeader>,
    inventory: Option<Connection>,
    validation_cursor: i64,
    partial: bool,
    missing_names: bool,
}

/// Progress toward a settled inventory. Read candidates with `unique_page`
/// after `complete` is true.
pub(in crate::cloud) struct ScanTurn {
    /// Directory opens, entry reads, header checks, and directory validations.
    #[cfg(test)]
    pub(in crate::cloud) visited: usize,
    pub(in crate::cloud) complete: bool,
    pub(in crate::cloud) partial: bool,
}

impl TreeScan {
    pub(in crate::cloud) fn new(kind: SourceKind, root: &Path) -> Result<Self, Error> {
        let max_levels = match kind {
            SourceKind::PiJsonl => MAX_PI_LEVELS,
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
            next_directory: Some((root.into(), Self::root_layout(kind))),
            remaining_entries: None,
            next_header: None,
            inventory: Some(open_inventory(kind)?),
            validation_cursor: 0,
            partial: false,
            missing_names: false,
        })
    }

    fn root_layout(kind: SourceKind) -> Layout {
        if kind == SourceKind::PiJsonl {
            Layout::PiRoot
        } else {
            Layout::Codex
        }
    }

    /// The single-page caller has no resumable directory cursor. Apply its
    /// entry limit across the entire inventory, including generation retries.
    pub(super) fn scan_bounded(&mut self, limits: &Limits) -> Result<(), Error> {
        self.remaining_entries = Some(limits.discovery_entries);
        // Each entry can add a directory open, an end marker and a generation
        // check. Include the root for the initial pass and two possible retries.
        let visits = limits.discovery_entries.saturating_mul(4).saturating_add(9);
        if self.turn_until(visits, limits, None, &|| true)?.complete {
            Ok(())
        } else {
            Err(Error::Limit)
        }
    }

    fn complete(&self) -> bool {
        self.next_directory.is_none()
            && self.next_header.is_none()
            && self.directories.is_empty()
            && self.validation_cursor == 0
    }

    /// Spend at most `budget` units. Keep the next unread directory entry or
    /// pending header for the next turn when the deadline or budget expires.
    pub(in crate::cloud) fn turn_until(
        &mut self,
        budget: usize,
        limits: &Limits,
        deadline: Option<Instant>,
        current: &dyn Fn() -> bool,
    ) -> Result<ScanTurn, Error> {
        self.turn_with_access(budget, limits, deadline, current, &|path| {
            antiburn_local::discovery::source_path_access(path).is_allowed()
        })
    }

    /// Check access again when a later turn resumes a pending header.
    pub(in crate::cloud) fn turn_with_access(
        &mut self,
        budget: usize,
        limits: &Limits,
        deadline: Option<Instant>,
        current: &dyn Fn() -> bool,
        allowed: &dyn Fn(&Path) -> bool,
    ) -> Result<ScanTurn, Error> {
        // A SQLite error can leave a name unrecorded. Discard the inventory on
        // error so a later turn cannot settle IDs from an incomplete listing.
        let mut inventory = self.inventory.take().ok_or(Error::InvalidSource)?;
        let mut visited = 0;
        while visited < budget
            && !self.complete()
            && current()
            && deadline.is_none_or(|deadline| Instant::now() < deadline)
        {
            visited += 1;
            if let Some(header) = self.next_header.take() {
                match header {
                    PendingHeader::PiChild(path) => {
                        if !pi_chain_allowed(&self.root, &path, allowed) {
                            self.partial = true;
                            continue;
                        }
                        if let Some(child_id) = PiExplorer.subagent_id(&path) {
                            self.record_id(&inventory, &child_id, &path)?;
                        } else {
                            self.partial = true;
                        }
                    }
                    PendingHeader::Session(id, path) => {
                        if !allowed(&path) {
                            continue;
                        }
                        match open_listed(self.kind, &self.root, Some(&path), &id, limits) {
                            Ok(_) | Err(Error::SourceExcluded) => (),
                            Err(_) => self.partial = true,
                        }
                    }
                }
                continue;
            }
            if let Some((path, layout)) = self.next_directory.take() {
                if !allowed(&path) {
                    self.partial = true;
                    continue;
                }
                match SourceDirectoryEntries::open(&path)
                    .and_then(|entries| Ok((entries.generation()?, entries)))
                {
                    Ok((generation, entries)) => {
                        self.validation_cursor = inventory
                            .prepare_cached(
                                "INSERT INTO directories(path, generation) VALUES (?1, ?2)",
                            )
                            .and_then(|mut statement| {
                                statement.insert(params![
                                    path.as_os_str().as_encoded_bytes(),
                                    generation.to_bytes(),
                                ])
                            })
                            .map_err(inventory_error)?;
                        self.directories.push(DirectoryFrame {
                            path,
                            entries,
                            layout,
                        });
                    }
                    Err(_) => self.missing_names = true,
                }
                continue;
            }
            let levels = self.directories.len();
            let Some(directory) = self.directories.last_mut() else {
                // Directory row IDs are consecutive. Check one per visit in reverse order.
                let (path, generation) = inventory
                    .prepare_cached("SELECT path, generation FROM directories WHERE rowid = ?1")
                    .and_then(|mut statement| {
                        statement.query_row([self.validation_cursor], |row| {
                            Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, [u8; 48]>(1)?))
                        })
                    })
                    .map_err(inventory_error)?;
                self.validation_cursor -= 1;
                let path = decode_path(path)?;
                match SourceDirectoryGeneration::from_bytes(generation).matches_path(&path) {
                    Ok(true) => (),
                    Ok(false) if self.restarts < 2 => {
                        inventory = open_inventory(self.kind)?;
                        self.restarts += 1;
                        self.next_directory =
                            Some((self.root.clone(), Self::root_layout(self.kind)));
                        self.validation_cursor = 0;
                        self.partial = false;
                        self.missing_names = false;
                    }
                    _ => self.missing_names = true,
                }
                continue;
            };
            match directory.entries.next_entry() {
                Ok(Some(entry)) => {
                    if let Some(left) = &mut self.remaining_entries {
                        *left = left.checked_sub(1).ok_or(Error::Limit)?;
                    }
                    let Ok(kind) = entry.kind else {
                        self.missing_names = true;
                        continue;
                    };
                    let path = directory.path.join(entry.name);
                    let layout = directory.layout;
                    if kind == EntryKind::Directory
                        && let Some(child) = layout.descend(&path)
                    {
                        if levels < self.max_levels {
                            self.next_directory = Some((path, child));
                        } else if self.kind == SourceKind::PiJsonl {
                            self.partial = true;
                        }
                    } else if kind == EntryKind::File
                        && path.extension().is_some_and(|e| e == "jsonl")
                    {
                        self.record_file(&inventory, path, layout)?;
                    }
                }
                result => {
                    self.missing_names |= result.is_err();
                    self.directories.pop();
                }
            }
        }
        self.inventory = Some(inventory);
        Ok(ScanTurn {
            #[cfg(test)]
            visited,
            complete: self.complete(),
            partial: self.partial || self.missing_names,
        })
    }

    fn record_file(
        &mut self,
        inventory: &Connection,
        path: PathBuf,
        layout: Layout,
    ) -> Result<(), Error> {
        let id = match layout {
            Layout::PiRoot | Layout::PiProject => PiExplorer.recover_session_id_from_path(&path),
            Layout::Codex => CodexExplorer.recover_session_id_from_path(&path),
            Layout::PiFresh if path.ends_with("session.jsonl") => {
                self.next_header = Some(PendingHeader::PiChild(path));
                return Ok(());
            }
            Layout::PiFork if antiburn_local::discovery::agents::pi::is_worker_path(&path) => {
                self.next_header = Some(PendingHeader::PiChild(path));
                return Ok(());
            }
            _ => None,
        };
        if let Some(id) = id {
            self.record_id(inventory, &id, &path)?;
            self.next_header = Some(PendingHeader::Session(id, path));
        }
        Ok(())
    }

    fn record_id(&mut self, inventory: &Connection, id: &str, path: &Path) -> Result<(), Error> {
        let inserted = inventory
            .prepare_cached(
                "INSERT INTO sessions(id, path) VALUES (?1, ?2) ON CONFLICT(id) DO NOTHING",
            )
            .and_then(|mut statement| {
                statement.execute(params![id, path.as_os_str().as_encoded_bytes()])
            })
            .map_err(inventory_error)?;
        if inserted == 0 {
            // A conflicting ID stays ambiguous even if later validation fails.
            inventory
                .prepare_cached("UPDATE sessions SET path = NULL WHERE id = ?1")
                .and_then(|mut statement| statement.execute([id]))
                .map_err(inventory_error)?;
            self.partial = true;
        }
        Ok(())
    }

    /// Resolve each parent through the settled inventory. A missing or
    /// duplicated ancestor cannot prove ownership of a child.
    fn open_session(
        &self,
        inventory: &Connection,
        path: &Path,
        id: &str,
        limits: &Limits,
        allowed: &dyn Fn(&Path) -> bool,
    ) -> Result<Candidate, Error> {
        if !allowed(path) {
            return Err(Error::SourceExcluded);
        }
        if self.kind != SourceKind::PiJsonl
            || path
                .strip_prefix(&self.root)
                .map_err(|_| Error::InvalidSource)?
                .components()
                .count()
                <= 2
        {
            return open_listed(self.kind, &self.root, Some(path), id, limits);
        }
        let stem = path.ancestors().nth(3).ok_or(Error::InvalidSource)?;
        let parent = journal_path(stem);
        let parent_id: String = inventory
            .prepare_cached("SELECT id FROM sessions WHERE path = ?1")
            .and_then(|mut query| {
                query
                    .query_row([parent.as_os_str().as_encoded_bytes()], |row| row.get(0))
                    .optional()
            })
            .map_err(inventory_error)?
            .ok_or(Error::EligibilityUnverified)?;
        let candidate = self.open_session(inventory, &parent, &parent_id, limits, allowed)?;
        Candidate::reopen_pi_child(path, id, &candidate, limits)
    }

    fn check_inventory(&self) -> Result<&Connection, Error> {
        let inventory = self.inventory.as_ref().ok_or(Error::InvalidSource)?;
        if !self.complete() {
            return Err(Error::Busy);
        }
        if self.missing_names {
            return Err(Error::InvalidSource);
        }
        Ok(inventory)
    }

    /// Page in descending native ID order, as the upload cursor requires.
    /// A skipped ID still consumes a visit and advances this page's continuation.
    pub(in crate::cloud) fn unique_page(
        &self,
        after: Option<&str>,
        size: usize,
        limits: &Limits,
    ) -> Result<Page, Error> {
        self.page_with_access(after, size, limits, &|path| {
            antiburn_local::discovery::source_path_access(path).is_allowed()
        })
    }

    /// Apply the current path policy to each file in the settled parent chain.
    pub(in crate::cloud) fn page_with_access(
        &self,
        after: Option<&str>,
        size: usize,
        limits: &Limits,
        allowed: &dyn Fn(&Path) -> bool,
    ) -> Result<Page, Error> {
        let inventory = self.check_inventory()?;
        if size == 0 {
            return Err(Error::Limit);
        }
        let limit = i64::try_from(size.saturating_add(1)).unwrap_or(i64::MAX);
        let sql = if after.is_some() {
            "SELECT id, path FROM sessions WHERE id < ?1 ORDER BY id DESC LIMIT ?2"
        } else {
            "SELECT id, path FROM sessions ORDER BY id DESC LIMIT ?1"
        };
        let mut statement = inventory.prepare_cached(sql).map_err(inventory_error)?;
        let mut rows = match after {
            Some(after) => statement.query(params![after, limit]),
            None => statement.query([limit]),
        }
        .map_err(inventory_error)?;
        let mut page = Page {
            candidates: Vec::new(),
            next_cursor: None,
            partial: self.partial,
            visited: 0,
        };
        let mut last = None;
        while let Some(row) = rows.next().map_err(inventory_error)? {
            if page.visited == size {
                page.next_cursor = last;
                break;
            }
            let id: String = row.get(0).map_err(inventory_error)?;
            page.visited += 1;
            if let Some(path) = row.get(1).map_err(inventory_error)? {
                let path = decode_path(path)?;
                match self.open_session(inventory, &path, &id, limits, allowed) {
                    Ok(candidate) => page.candidates.push(candidate),
                    Err(Error::SourceExcluded) => (),
                    Err(_) => page.partial = true,
                }
            }
            last = Some(id);
        }
        Ok(page)
    }
}

fn open_inventory(kind: SourceKind) -> Result<Connection, Error> {
    // An empty filename gives SQLite a private temporary file that it removes.
    // Set the spill threshold so dirty pages can leave the bounded page cache.
    let connection = Connection::open("").map_err(inventory_error)?;
    connection
        .execute_batch(
            "PRAGMA main.cache_size = -1024;
             PRAGMA main.cache_spill = 1;
              CREATE TABLE sessions(id TEXT PRIMARY KEY COLLATE BINARY, path BLOB) WITHOUT ROWID;
              CREATE TABLE directories(path BLOB NOT NULL, generation BLOB NOT NULL);",
        )
        .map_err(inventory_error)?;
    if kind == SourceKind::PiJsonl {
        connection
            .execute_batch("CREATE UNIQUE INDEX session_paths ON sessions(path)")
            .map_err(inventory_error)?;
    }
    Ok(connection)
}

fn inventory_error(error: rusqlite::Error) -> Error {
    use rusqlite::ErrorCode;
    match error.sqlite_error_code() {
        Some(ErrorCode::DiskFull | ErrorCode::CannotOpen | ErrorCode::SystemIoFailure) => {
            Error::SpoolCapacity
        }
        _ => Error::InvalidSource,
    }
}

fn decode_path(bytes: Vec<u8>) -> Result<PathBuf, Error> {
    #[cfg(unix)]
    {
        use std::{ffi::OsString, os::unix::ffi::OsStringExt};
        Ok(OsString::from_vec(bytes).into())
    }
    #[cfg(windows)]
    {
        String::from_utf8(bytes)
            .map(PathBuf::from)
            .map_err(|_| Error::InvalidSource)
    }
}
