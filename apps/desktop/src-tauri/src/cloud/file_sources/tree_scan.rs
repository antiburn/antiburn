use super::{Page, open_listed, read_codex_exclusions};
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
    collections::HashSet,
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
    next_directory: Option<PathBuf>,
    next_header: Option<(String, PathBuf)>,
    inventory: Option<Connection>,
    validation_cursor: i64,
    partial: bool,
    missing_names: bool,
}

/// Header-proved folder evidence only. Before completion a later file may
/// identify the same native session. Never authorize upload with a preview.
pub(in crate::cloud) struct ScanTurn {
    pub(in crate::cloud) preview: Vec<Candidate>,
    /// Directory opens, entry reads, header checks, and directory validations.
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
            inventory: Some(open_inventory()?),
            validation_cursor: 0,
            partial: false,
            missing_names: false,
        })
    }

    fn complete(&self) -> bool {
        self.next_directory.is_none()
            && self.next_header.is_none()
            && self.directories.is_empty()
            && self.validation_cursor == 0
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
        // A SQLite error can leave a name unrecorded. Discard the inventory on
        // error so a later turn cannot settle IDs from an incomplete listing.
        let mut inventory = self.inventory.take().ok_or(Error::InvalidSource)?;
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
                        self.directories.push(DirectoryFrame { path, entries });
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
                        inventory = open_inventory()?;
                        self.restarts += 1;
                        self.next_directory = Some(self.root.clone());
                        self.validation_cursor = 0;
                        self.partial = false;
                        self.missing_names = false;
                        preview.clear();
                    }
                    _ => self.missing_names = true,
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
                        self.record_file(&inventory, path)?;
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

    fn record_file(&mut self, inventory: &Connection, path: PathBuf) -> Result<(), Error> {
        let id = match self.kind {
            SourceKind::PiJsonl => PiExplorer.recover_session_id_from_path(&path),
            SourceKind::CodexJsonl => CodexExplorer.recover_session_id_from_path(&path),
            _ => None,
        };
        if let Some(id) = id {
            let inserted = inventory
                .prepare_cached(
                    "INSERT INTO sessions(id, path) VALUES (?1, ?2) ON CONFLICT(id) DO NOTHING",
                )
                .and_then(|mut statement| {
                    statement.execute(params![id, path.as_os_str().as_encoded_bytes()])
                })
                .map_err(inventory_error)?;
            if inserted == 0 {
                // A conflicting filename stays ambiguous even if its header fails.
                inventory
                    .prepare_cached("UPDATE sessions SET path = NULL WHERE id = ?1")
                    .and_then(|mut statement| statement.execute([&id]))
                    .map_err(inventory_error)?;
                self.partial = true;
            }
            // Each file can prove its own folder, including a conflicting file.
            self.next_header = Some((id, path));
        }
        Ok(())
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

    /// Recheck the owned header at the only matching path in the settled inventory.
    pub(in crate::cloud) fn reopen(&self, id: &str, limits: &Limits) -> Result<Candidate, Error> {
        let inventory = self.check_inventory()?;
        let excluded = self.exclusions(None)?;
        let path = inventory
            .query_row(
                "SELECT path FROM sessions WHERE id = ?1 AND path IS NOT NULL",
                [id],
                |row| row.get(0),
            )
            .optional()
            .map_err(inventory_error)?
            .map(decode_path)
            .transpose()?;
        open_listed(self.kind, path.as_deref(), id, limits, &excluded)
    }

    /// Page in descending native ID order, as the upload cursor requires.
    /// A skipped ID still consumes a visit and advances this page's continuation.
    pub(in crate::cloud) fn unique_page(
        &self,
        after: Option<&str>,
        size: usize,
        limits: &Limits,
    ) -> Result<Page, Error> {
        let inventory = self.check_inventory()?;
        if size == 0 {
            return Err(Error::Limit);
        }
        let excluded = self.exclusions(None)?;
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
                match open_listed(self.kind, Some(&path), &id, limits, &excluded) {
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

fn open_inventory() -> Result<Connection, Error> {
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
    #[cfg(not(unix))]
    {
        let _ = bytes;
        Err(Error::UnsupportedPlatform)
    }
}
