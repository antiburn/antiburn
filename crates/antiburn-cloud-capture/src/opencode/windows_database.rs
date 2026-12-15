//! Pin the main SQLite file and the exact Windows journal and shared-memory files.

use super::{MAX_ID_BYTES, begin_snapshot, check_deadline, sql_error};
use crate::windows::{
    SQLITE_SIDECAR_SUFFIXES, database_file, database_filename, file_identity, file_links,
    normalized_drive_path, pin_source_read, same_file, source_directories, source_open_error,
};
use crate::{Error, Result};
use rusqlite::{Connection, OpenFlags, config::DbConfig, ffi};
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::ops::Deref;
use std::os::windows::io::AsRawHandle;
use std::path::{Path, PathBuf};
use std::ptr::null_mut;
use std::time::Instant;
use windows_sys::Win32::Foundation::{HANDLE, INVALID_HANDLE_VALUE};

// Private file-control operation in the bundled Windows SQLite VFS.
const WIN32_GET_SHM_HANDLE: i32 = 0x414e5401;

#[cfg(test)]
#[path = "tests/windows_database_integration_tests.rs"]
mod tests;

/// Record the original database identity without keeping it open between scans.
#[derive(Debug)]
pub(crate) struct AdmittedDatabase {
    pub(super) path: PathBuf,
    pub(super) filename: String,
    identity: (u64, [u8; 16]),
    ancestors: Vec<(PathBuf, File)>,
}

/// Close SQLite before dropping the pins that prevent name replacement.
pub(crate) struct Snapshot {
    connection: Connection,
    ancestors: Vec<(PathBuf, File)>,
    main: File,
    filename: String,
    sidecars: [Option<File>; 3],
    main_read_pin: Option<File>,
}

impl Deref for Snapshot {
    type Target = Connection;

    fn deref(&self) -> &Self::Target {
        &self.connection
    }
}

impl AdmittedDatabase {
    /// Return the admitted file ID even if the path now names a replacement.
    pub(crate) fn physical_identity(&self) -> (u64, u64) {
        crate::windows::store_file_identity(self.identity)
    }

    /// Admit a local fixed-drive filename and reject links in its path or sidecars.
    pub(crate) fn open(path: &Path) -> Result<Self> {
        let normalized = normalized_drive_path(path)?;
        let directory = normalized.parent().ok_or(Error::InvalidSource)?;
        let filename = normalized
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Error::InvalidSource)?;
        if filename.len() > MAX_ID_BYTES {
            return Err(Error::InvalidSource);
        }
        let ancestors = source_directories(directory, false).map_err(source_open_error)?;
        let parent = &ancestors.last().ok_or(Error::InvalidSource)?.1;
        let file = database_file(parent, filename, false).map_err(source_open_error)?;
        let actual_filename = database_filename(&file, filename)?;
        sidecars(parent, &actual_filename, false)?;
        Ok(Self {
            path: path.to_owned(),
            filename: filename.to_owned(),
            identity: file_identity(file.as_raw_handle())?,
            ancestors,
        })
    }

    /// Return a directory handle for the Cursor workspace and store binding.
    pub(crate) fn ancestor_handle(&self, path: &Path) -> Result<&File> {
        let path = normalized_drive_path(path)?;
        self.ancestors
            .iter()
            .find(|(ancestor, _)| *ancestor == path)
            .map(|(_, handle)| handle)
            .ok_or(Error::InvalidSource)
    }

    /// Require both Cursor databases to come from the same admitted directory.
    pub(crate) fn verify_shared_ancestor(&self, other: &Self, path: &Path) -> Result<()> {
        if !same_file(self.ancestor_handle(path)?, other.ancestor_handle(path)?)? {
            return Err(Error::SourceChanged);
        }
        Ok(())
    }

    /// Take a read-only snapshot under stable, no-delete-sharing paths.
    /// Open the pager before reading any provider-owned rows.
    pub(crate) fn connect(&self, deadline: Instant) -> Result<Snapshot> {
        check_deadline(deadline)?;
        let path = normalized_drive_path(&self.path)?;
        let parent_path = path.parent().ok_or(Error::InvalidSource)?;
        let ancestors = source_directories(parent_path, true).map_err(|error| {
            match source_open_error(error) {
                Error::Io(
                    ErrorKind::NotFound | ErrorKind::NotADirectory | ErrorKind::InvalidInput,
                ) => Error::SourceChanged,
                error => error,
            }
        })?;
        for ((_, old), (_, current)) in self.ancestors.iter().zip(&ancestors) {
            if !same_file(old, current)? {
                return Err(Error::SourceChanged);
            }
        }
        let parent = &ancestors.last().ok_or(Error::InvalidSource)?.1;
        let main = database_file(parent, &self.filename, true).map_err(source_open_error)?;
        if file_identity(main.as_raw_handle())? != self.identity {
            return Err(Error::SourceChanged);
        }
        let filename = database_filename(&main, &self.filename)?;
        let pinned_sidecars = sidecars(parent, &filename, true)?;
        let main_read_pin = if pinned_sidecars.iter().all(Option::is_none) && has_wal_header(&main)?
        {
            // Without a WAL, SQLite cannot coordinate through its shared-memory
            // locks. Only read the main file if Windows grants a no-writer pin.
            let pin = pin_source_read(&main)?;
            if sidecars(parent, &filename, true)?
                .iter()
                .any(Option::is_some)
            {
                return Err(Error::SourceChanged);
            }
            Some(pin)
        } else {
            None
        };
        let flags = OpenFlags::SQLITE_OPEN_READ_ONLY
            | OpenFlags::SQLITE_OPEN_NO_MUTEX
            | OpenFlags::SQLITE_OPEN_PRIVATE_CACHE
            | OpenFlags::SQLITE_OPEN_URI;
        let uri = capture_uri(&path.with_file_name(&filename), main_read_pin.is_some())?;
        let connection = Connection::open_with_flags(uri, flags).map_err(sql_error)?;
        connection
            .set_db_config(DbConfig::SQLITE_DBCONFIG_NO_CKPT_ON_CLOSE, true)
            .map_err(sql_error)?;
        let snapshot = Snapshot {
            connection,
            ancestors,
            main,
            filename,
            sidecars: pinned_sidecars,
            main_read_pin,
        };
        self.verify(Some(&snapshot))?;
        begin_snapshot(&snapshot, deadline)?;
        snapshot
            .query_row("SELECT count(*) FROM sqlite_schema", [], |row| {
                row.get::<_, i64>(0)
            })
            .map_err(sql_error)?;
        self.verify(Some(&snapshot))?;
        Ok(snapshot)
    }

    /// Compare the handles SQLite actually uses. A dormant sidecar need not
    /// be open. Any opened sidecar must match a pin from before the open.
    pub(crate) fn verify(&self, snapshot: Option<&Snapshot>) -> Result<()> {
        let snapshot = snapshot.ok_or(Error::InvalidSource)?;
        let main = file_control(snapshot, ffi::SQLITE_FCNTL_WIN32_GET_HANDLE)?
            .ok_or(Error::SourceChanged)?;
        if !matches_pin(main, &snapshot.main)? || file_identity(main)? != self.identity {
            return Err(Error::SourceChanged);
        }
        if let Some(shm) = file_control(snapshot, WIN32_GET_SHM_HANDLE)? {
            verify_sidecar(shm, [&snapshot.sidecars[1]])?;
        }
        if let Some(journal) = journal_handle(snapshot)? {
            verify_sidecar(journal, [&snapshot.sidecars[0], &snapshot.sidecars[2]])?;
        }
        if snapshot.main_read_pin.is_some() {
            let (_, parent) = snapshot.ancestors.last().ok_or(Error::InvalidSource)?;
            if sidecars(parent, &snapshot.filename, true)?
                .iter()
                .any(Option::is_some)
            {
                return Err(Error::SourceChanged);
            }
        }
        Ok(())
    }
}

/// A clean WAL-mode database retains read version 2 after its sidecars close.
fn has_wal_header(mut file: &File) -> Result<bool> {
    let mut header = [0; 20];
    match file.read_exact(&mut header) {
        Ok(()) => Ok(header.starts_with(b"SQLite format 3\0") && header[19] == 2),
        Err(error) if error.kind() == ErrorKind::UnexpectedEof => Ok(false),
        Err(error) => Err(error.into()),
    }
}

fn sidecars(parent: &File, filename: &str, pin: bool) -> Result<[Option<File>; 3]> {
    let mut files = [None, None, None];
    for (file, suffix) in files.iter_mut().zip(SQLITE_SIDECAR_SUFFIXES) {
        match database_file(parent, &format!("{filename}{suffix}"), pin).map_err(source_open_error)
        {
            Ok(opened) => *file = Some(opened),
            Err(Error::Io(ErrorKind::NotFound)) => {}
            Err(Error::Io(ErrorKind::InvalidInput)) => return Err(Error::InvalidSource),
            Err(error) => return Err(error),
        }
    }
    Ok(files)
}

fn matches_pin(handle: HANDLE, file: &File) -> Result<bool> {
    Ok(file_links(handle)? == 1 && file_identity(handle)? == file_identity(file.as_raw_handle())?)
}

fn verify_sidecar<const N: usize>(handle: HANDLE, files: [&Option<File>; N]) -> Result<()> {
    for file in files.into_iter().filter_map(Option::as_ref) {
        if matches_pin(handle, file)? {
            return Ok(());
        }
    }
    Err(Error::SourceChanged)
}

fn file_control(connection: &Connection, op: i32) -> Result<Option<HANDLE>> {
    let mut handle: HANDLE = null_mut();
    // SAFETY: the connection owns its VFS files. Both Windows operations write
    // one borrowed handle into the provided buffer, without taking ownership.
    let result = unsafe {
        ffi::sqlite3_file_control(
            connection.handle(),
            c"main".as_ptr(),
            op,
            (&raw mut handle).cast(),
        )
    };
    if result != ffi::SQLITE_OK {
        return Err(Error::UnsupportedSource);
    }
    Ok((!handle.is_null() && handle != INVALID_HANDLE_VALUE).then_some(handle))
}

fn journal_handle(connection: &Connection) -> Result<Option<HANDLE>> {
    let mut journal: *mut ffi::sqlite3_file = null_mut();
    // SAFETY: SQLITE_FCNTL_JOURNAL_POINTER returns the pager's borrowed WAL
    // or rollback journal file. The connection stays open and has one owner.
    let result = unsafe {
        ffi::sqlite3_file_control(
            connection.handle(),
            c"main".as_ptr(),
            ffi::SQLITE_FCNTL_JOURNAL_POINTER,
            (&raw mut journal).cast(),
        )
    };
    if result != ffi::SQLITE_OK {
        return Err(Error::UnsupportedSource);
    }
    let Some(methods) =
        (unsafe { journal.as_ref() }).and_then(|file| unsafe { file.pMethods.as_ref() })
    else {
        return Ok(None);
    };
    let control = methods.xFileControl.ok_or(Error::UnsupportedSource)?;
    let mut handle: HANDLE = null_mut();
    // SAFETY: the journal pointer belongs to this live Windows VFS connection.
    let result = unsafe {
        control(
            journal,
            ffi::SQLITE_FCNTL_WIN32_GET_HANDLE,
            (&raw mut handle).cast(),
        )
    };
    if result != ffi::SQLITE_OK || handle.is_null() || handle == INVALID_HANDLE_VALUE {
        return Err(Error::SourceChanged);
    }
    Ok(Some(handle))
}

/// Quote the Windows path as SQLite filename data, never URI parameters.
fn capture_uri(path: &Path, checkpointed_wal: bool) -> Result<String> {
    let path = path.to_str().ok_or(Error::InvalidSource)?;
    let mut uri = String::from("file:///");
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    for byte in path.bytes() {
        match byte {
            b'\\' => uri.push('/'),
            b':' | b'-' | b'_' | b'.' | b'~' => uri.push(char::from(byte)),
            byte if byte.is_ascii_alphanumeric() => uri.push(char::from(byte)),
            byte => {
                uri.push('%');
                uri.push(char::from(HEX[usize::from(byte >> 4)]));
                uri.push(char::from(HEX[usize::from(byte & 15)]));
            }
        }
    }
    uri.push_str("?antiburn_capture=1&readonly_shm=1");
    if checkpointed_wal {
        uri.push_str("&antiburn_capture_no_wal=1");
    }
    Ok(uri)
}
