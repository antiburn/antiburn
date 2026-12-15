//! Handle-relative source and private-spool filesystem operations.
//!
//! Source access follows host authorization. Spool access also checks ownership,
//! private modes, and hard links. Callers own native-content reservation and
//! schedule these blocking operations off UI and async runtime threads.

use crate::{Error, RECORD_BYTES, Result};
use std::ffi::OsString;
#[cfg(not(windows))]
use std::fs::File;
use std::io::{Read, Write};
use std::path::Path;

#[cfg(windows)]
pub(crate) use crate::windows::directory::Directory;
#[cfg(windows)]
use crate::windows::directory::Entries;

#[cfg(unix)]
use std::ffi::{CStr, CString};
#[cfg(unix)]
use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};
#[cfg(unix)]
use std::os::unix::ffi::OsStringExt;
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, PermissionsExt};

#[cfg(unix)]
#[derive(Debug)]
/// Retain an admitted directory so ancestor renames cannot redirect relative I/O.
pub(crate) struct Directory {
    file: File,
}

#[cfg(unix)]
impl Directory {
    /// Admit an authorized source root without imposing private-spool modes.
    pub fn source(path: &Path) -> Result<Self> {
        Ok(Self {
            file: crate::filesystem::open_source(path, true)?,
        })
    }

    /// Compare this source directory with another retained directory handle.
    pub(crate) fn verify_identity(&self, other: &File) -> Result<()> {
        let expected = self.file.metadata()?;
        let actual = other.metadata()?;
        if !actual.is_dir() || (expected.dev(), expected.ino()) != (actual.dev(), actual.ino()) {
            return Err(Error::SourceChanged);
        }
        Ok(())
    }

    /// Refuse dispatch if the current path names a different spool directory.
    pub(crate) fn verify_path(&self, path: &Path) -> Result<()> {
        let current = crate::filesystem::open_source(path, true)?;
        self.verify_identity(&current)
    }

    pub(crate) fn physical_identity(&self) -> Result<(u64, u64)> {
        let metadata = self.file.metadata()?;
        Ok((metadata.dev(), metadata.ino()))
    }
}

#[cfg(any(unix, windows))]
impl Directory {
    /// Prove an admitted directory still belongs to this exact provider root.
    /// Walk down from one open root without following links.
    pub(crate) fn source_root_identity(
        &self,
        root: &Path,
        directory_path: &Path,
    ) -> Result<(u64, u64)> {
        let relative = directory_path
            .strip_prefix(root)
            .map_err(|_| Error::InvalidSource)?;
        let mut directory = Self::source(root)?;
        let root_identity = directory.physical_identity()?;
        for part in relative.components() {
            let std::path::Component::Normal(name) = part else {
                return Err(Error::InvalidSource);
            };
            directory = directory.source_dir(name.to_str().ok_or(Error::InvalidSource)?)?;
        }
        if directory.physical_identity()? != self.physical_identity()? {
            return Err(Error::SourceChanged);
        }
        Ok(root_identity)
    }
}

#[cfg(unix)]
impl Directory {
    /// Open a source child directory without following a symlink.
    pub fn source_dir(&self, name: &str) -> Result<Self> {
        Ok(Self {
            file: self.open_at(name, libc::O_RDONLY | libc::O_DIRECTORY)?,
        })
    }

    /// Open a regular native file; its provider still owns pin and hard-link checks.
    ///
    /// Do not use raw file opens as probes for an active SQLite database. Closing
    /// such a handle can release that process's SQLite POSIX locks.
    pub fn source_file(&self, name: &str) -> Result<File> {
        let file = self.open_at(name, libc::O_RDONLY)?;
        if !file.metadata()?.is_file() {
            return Err(Error::InvalidSource);
        }
        Ok(file)
    }

    /// Inspect entry metadata without reading payload or following a symlink.
    pub fn kind(&self, name: &str) -> Result<EntryKind> {
        let name = component(name)?;
        self.entry_kind(&name)
    }

    fn entry_kind(&self, name: &CStr) -> Result<EntryKind> {
        let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
        let result = unsafe {
            libc::fstatat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                stat.as_mut_ptr(),
                libc::AT_SYMLINK_NOFOLLOW,
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let stat = unsafe { stat.assume_init() };
        Ok(match stat.st_mode & libc::S_IFMT {
            libc::S_IFREG => EntryKind::File,
            libc::S_IFDIR => EntryKind::Directory,
            _ => EntryKind::Other,
        })
    }

    /// Create or reopen the private spool root beneath an admitted existing parent.
    pub fn open(path: &Path) -> Result<Self> {
        let parent = path.parent().ok_or(Error::InvalidSource)?;
        let name = path.file_name().ok_or(Error::InvalidSource)?;
        if parent.join(name) != path {
            return Err(Error::InvalidSource);
        }
        let parent = Self {
            file: crate::filesystem::open_source(parent, true)?,
        };
        let name = name.to_str().ok_or(Error::InvalidSource)?;
        parent.create_dir(name)
    }

    /// Create a private directory or verify an existing one without changing its mode.
    pub fn create_dir(&self, name: &str) -> Result<Self> {
        let name_c = component(name)?;
        let result = unsafe { libc::mkdirat(self.file.as_raw_fd(), name_c.as_ptr(), 0o700) };
        if result != 0 {
            let error = std::io::Error::last_os_error();
            if error.kind() != std::io::ErrorKind::AlreadyExists {
                return Err(error.into());
            }
        } else {
            self.sync()?;
        }
        self.open_dir(name)
    }

    /// Require the effective owner and exact `0700` mode for a spool directory.
    pub fn open_dir(&self, name: &str) -> Result<Self> {
        let file = self.open_at(name, libc::O_RDONLY | libc::O_DIRECTORY)?;
        let metadata = file.metadata()?;
        let owner = unsafe { libc::geteuid() };
        if !metadata.is_dir()
            || metadata.permissions().mode() & 0o777 != 0o700
            || metadata.uid() != owner
        {
            return Err(Error::InvalidSource);
        }
        Ok(Self { file })
    }

    /// Open a private single-link spool file; creation never overwrites a name.
    pub fn file(&self, name: &str, create: bool) -> Result<File> {
        let flags = if create {
            libc::O_RDWR | libc::O_CREAT | libc::O_EXCL
        } else {
            libc::O_RDONLY
        };
        self.private_file(name, flags)
    }

    fn private_file(&self, name: &str, flags: i32) -> Result<File> {
        let file = self.open_at(name, flags)?;
        let metadata = file.metadata()?;
        let owner = unsafe { libc::geteuid() };
        if !metadata.is_file()
            || metadata.permissions().mode() & 0o777 != 0o600
            || metadata.uid() != owner
            || metadata.nlink() != 1
        {
            return Err(Error::CorruptSpool);
        }
        Ok(file)
    }

    /// Finish writing a known record without truncating its verified prefix.
    /// The caller holds the spool lock and sets the prefix length that proves
    /// the identity of the write.
    /// Leave the file intact if it cannot prove that it belongs to this write.
    pub fn finish_record_write(&self, expected: &[u8], prefix_bytes: usize) -> Result<bool> {
        let mut file = self.private_file("record.next", libc::O_RDWR | libc::O_APPEND)?;
        let mut written = Vec::new();
        (&mut file)
            .take(expected.len() as u64 + 1)
            .read_to_end(&mut written)?;
        if written.len() < prefix_bytes || !expected.starts_with(&written) {
            return Ok(false);
        }
        file.write_all(&expected[written.len()..])?;
        file.sync_all()?;
        self.rename("record.next", "record.json")?;
        Ok(true)
    }

    /// Keep opens relative and nonblocking so a replaced FIFO cannot stall capture.
    fn open_at(&self, name: &str, flags: i32) -> Result<File> {
        let name = component(name)?;
        let flags = flags | libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
        let fd = unsafe { libc::openat(self.file.as_raw_fd(), name.as_ptr(), flags, 0o600) };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        // openat returns a new descriptor with one owner.
        Ok(unsafe { File::from_raw_fd(fd) })
    }

    /// Give each directory cursor its own file description and read position.
    fn entries(&self) -> Result<Entries> {
        // A new open file description keeps iteration offsets independent.
        let dot = CString::new(".").map_err(|_| Error::InvalidSource)?;
        let fd = unsafe {
            libc::openat(
                self.file.as_raw_fd(),
                dot.as_ptr(),
                libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW,
            )
        };
        if fd < 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        let file = unsafe { File::from_raw_fd(fd) };
        let raw = unsafe { libc::fdopendir(file.as_raw_fd()) };
        if raw.is_null() {
            return Err(std::io::Error::last_os_error().into());
        }
        // fdopendir owns this descriptor until closedir runs.
        let _ = file.into_raw_fd();
        Ok(Entries(raw))
    }

    fn source_names_bounded(&self, maximum: usize, allow_truncated: bool) -> Result<Vec<OsString>> {
        let mut entries = self.entries()?;
        let mut names = Vec::new();
        while !allow_truncated || names.len() < maximum {
            let Some(name) = entries.next_name()? else {
                break;
            };
            if names.len() >= maximum {
                return Err(Error::Limit);
            }
            names.push(OsString::from_vec(name.to_bytes().to_owned()));
        }
        Ok(names)
    }

    /// Atomically replace an entry and sync this directory before returning.
    pub fn rename(&self, from: &str, to: &str) -> Result<()> {
        let from = component(from)?;
        let to = component(to)?;
        let result = unsafe {
            libc::renameat(
                self.file.as_raw_fd(),
                from.as_ptr(),
                self.file.as_raw_fd(),
                to.as_ptr(),
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        self.sync()
    }

    /// Unlink one relative entry; the caller must sync after its deletion batch.
    pub fn remove(&self, name: &str, directory: bool) -> Result<()> {
        let name = component(name)?;
        let result = unsafe {
            libc::unlinkat(
                self.file.as_raw_fd(),
                name.as_ptr(),
                if directory { libc::AT_REMOVEDIR } else { 0 },
            )
        };
        if result != 0 {
            return Err(std::io::Error::last_os_error().into());
        }
        Ok(())
    }

    /// Commit directory changes before publishing records or completing deletion.
    pub fn sync(&self) -> Result<()> {
        Ok(self.file.sync_all()?)
    }
}

#[cfg(unix)]
fn component(value: &str) -> Result<CString> {
    if value.is_empty() || value == "." || value == ".." || value.contains('/') {
        return Err(Error::InvalidSource);
    }
    CString::new(value.as_bytes()).map_err(|_| Error::InvalidSource)
}

#[cfg(unix)]
struct Entries(*mut libc::DIR);

// SAFETY: Entries owns its DIR. Reading requires exclusive access and copies
// the name before the next call. No other cursor shares the file description.
#[cfg(unix)]
unsafe impl Send for Entries {}

#[cfg(unix)]
impl Entries {
    fn next_name(&mut self) -> Result<Option<&CStr>> {
        loop {
            errno::set_errno(errno::Errno(0));
            // SAFETY: The directory stream is open and only this call reads it.
            let entry = unsafe { libc::readdir(self.0) };
            if entry.is_null() {
                let code = errno::errno().0;
                return if code == 0 {
                    Ok(None)
                } else {
                    Err(std::io::Error::from_raw_os_error(code).into())
                };
            }
            // SAFETY: readdir returns a NUL-terminated name valid until the next read.
            let name = unsafe { CStr::from_ptr((*entry).d_name.as_ptr()) };
            if name.to_bytes() != b"." && name.to_bytes() != b".." {
                return Ok(Some(name));
            }
        }
    }
}

/// A cursor over one authorized source directory. Opening and reading block.
/// Keep the cursor between scan turns. It follows no symlink in the source path.
/// An entry is a name and type hint, never permission to capture a file.
pub struct SourceDirectoryEntries {
    #[cfg(any(unix, windows))]
    directory: Directory,
    #[cfg(any(unix, windows))]
    entries: Entries,
}

/// A directory name remains available when inspecting that entry fails.
pub struct SourceDirectoryEntry {
    /// Native name, relative to the pinned directory.
    pub name: OsString,
    /// Failure here affects this entry. Continue the cursor to inspect its siblings.
    pub kind: Result<EntryKind>,
}

impl SourceDirectoryEntries {
    /// Pin an authorized directory without reading its entries.
    pub fn open(path: &Path) -> Result<Self> {
        #[cfg(any(unix, windows))]
        {
            let directory = Directory::source(path)?;
            let entries = directory.entries()?;
            Ok(Self { directory, entries })
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(Error::UnsupportedPlatform)
        }
    }

    /// Record the pinned directory's identity and change times before listing.
    pub fn generation(&self) -> Result<SourceDirectoryGeneration> {
        #[cfg(any(unix, windows))]
        {
            SourceDirectoryGeneration::read(&self.directory)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(Error::UnsupportedPlatform)
        }
    }

    /// Read one name and inspect its type relative to the pinned directory.
    /// At end of directory return `None`. On error the caller must treat the
    /// inventory as incomplete.
    pub fn next_entry(&mut self) -> Result<Option<SourceDirectoryEntry>> {
        #[cfg(unix)]
        {
            let Some(name) = self.entries.next_name()? else {
                return Ok(None);
            };
            Ok(Some(SourceDirectoryEntry {
                name: OsString::from_vec(name.to_bytes().to_owned()),
                kind: self.directory.entry_kind(name),
            }))
        }
        #[cfg(windows)]
        {
            self.entries.next_entry().map_err(Into::into)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(Error::UnsupportedPlatform)
        }
    }
}

/// Local evidence for detecting directory replacement or a changed listing.
/// File content still needs a fresh check at capture time.
#[derive(PartialEq, Eq)]
pub struct SourceDirectoryGeneration {
    device: u64,
    inode: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl SourceDirectoryGeneration {
    #[cfg(unix)]
    fn read(directory: &Directory) -> Result<Self> {
        let meta = directory.file.metadata()?;
        Ok(Self {
            device: meta.dev(),
            inode: meta.ino(),
            modified: (meta.mtime(), meta.mtime_nsec()),
            changed: (meta.ctime(), meta.ctime_nsec()),
        })
    }

    #[cfg(windows)]
    fn read(directory: &Directory) -> Result<Self> {
        let (device, file_id, modified, changed) = directory.generation()?;
        let (low, high) = file_id.split_at(8);
        // The opaque inventory key uses both halves of the Windows file ID.
        // Store the high half in a slot that Unix uses for subsecond precision.
        Ok(Self {
            device,
            inode: u64::from_le_bytes(low.try_into().map_err(|_| Error::InvalidSource)?),
            modified: (modified, 0),
            changed: (
                changed,
                i64::from_le_bytes(high.try_into().map_err(|_| Error::InvalidSource)?),
            ),
        })
    }

    /// Encode the generation for a temporary inventory in this process.
    pub fn to_bytes(&self) -> [u8; 48] {
        let mut bytes = [0; 48];
        bytes.as_chunks_mut::<8>().0.copy_from_slice(&[
            self.device.to_le_bytes(),
            self.inode.to_le_bytes(),
            self.modified.0.to_le_bytes(),
            self.modified.1.to_le_bytes(),
            self.changed.0.to_le_bytes(),
            self.changed.1.to_le_bytes(),
        ]);
        bytes
    }

    /// Decode bytes from [`Self::to_bytes`] in the same process.
    pub fn from_bytes(bytes: [u8; 48]) -> Self {
        let fields = bytes.as_chunks::<8>().0;
        Self {
            device: u64::from_le_bytes(fields[0]),
            inode: u64::from_le_bytes(fields[1]),
            modified: (i64::from_le_bytes(fields[2]), i64::from_le_bytes(fields[3])),
            changed: (i64::from_le_bytes(fields[4]), i64::from_le_bytes(fields[5])),
        }
    }

    /// Reopen without following links. An inaccessible or changed directory
    /// cannot settle a native ID for this scan.
    pub fn matches_path(&self, path: &Path) -> Result<bool> {
        #[cfg(any(unix, windows))]
        {
            Ok(*self == Self::read(&Directory::source(path)?)?)
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(Error::UnsupportedPlatform)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::SourceDirectoryGeneration;

    #[test]
    fn directory_generation_bytes_preserve_identity_and_times() {
        let generation = SourceDirectoryGeneration {
            device: u64::MAX,
            inode: u64::MAX - 1,
            modified: (-100, 20),
            changed: (300, 40),
        };
        assert!(SourceDirectoryGeneration::from_bytes(generation.to_bytes()) == generation);
    }
}

#[cfg(unix)]
impl Drop for Entries {
    fn drop(&mut self) {
        unsafe { libc::closedir(self.0) };
    }
}

#[cfg(not(any(unix, windows)))]
#[derive(Debug)]
/// Reject native filesystem operations on unsupported platforms.
pub(crate) struct Directory;

#[cfg(not(any(unix, windows)))]
impl Directory {
    pub fn source(_: &Path) -> Result<Self> {
        Err(Error::UnsupportedPlatform)
    }
    pub(crate) fn verify_path(&self, _: &Path) -> Result<()> {
        Err(Error::UnsupportedPlatform)
    }
    pub(crate) fn physical_identity(&self) -> Result<(u64, u64)> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn source_dir(&self, _: &str) -> Result<Self> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn source_file(&self, _: &str) -> Result<File> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn kind(&self, _: &str) -> Result<EntryKind> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn open(_: &Path) -> Result<Self> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn create_dir(&self, _: &str) -> Result<Self> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn open_dir(&self, _: &str) -> Result<Self> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn file(&self, _: &str, _: bool) -> Result<File> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn finish_record_write(&self, _: &[u8], _: usize) -> Result<bool> {
        Err(Error::UnsupportedPlatform)
    }
    fn source_names_bounded(&self, _: usize, _: bool) -> Result<Vec<OsString>> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn rename(&self, _: &str, _: &str) -> Result<()> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn remove(&self, _: &str, _: bool) -> Result<()> {
        Err(Error::UnsupportedPlatform)
    }
    pub fn sync(&self) -> Result<()> {
        Err(Error::UnsupportedPlatform)
    }
}

impl Directory {
    pub fn source_names(&self, maximum: usize) -> Result<Vec<OsString>> {
        self.source_names_bounded(maximum, false)
    }

    pub fn source_names_for_preview(&self, maximum: usize) -> Result<Vec<OsString>> {
        self.source_names_bounded(maximum, true)
    }
}

#[derive(PartialEq, Eq)]
/// Metadata classification only; a file must still be safely reopened and pinned.
pub enum EntryKind {
    /// Regular file. Ownership and contents still need verification.
    File,
    /// Directory, without following a symbolic link.
    Directory,
    #[cfg(any(unix, windows))]
    /// Symbolic link or a special file.
    Other,
}

impl Directory {
    /// Spool names must be valid UTF-8 even when source enumeration permits more.
    pub fn names(&self, maximum: usize) -> Result<Vec<String>> {
        self.source_names(maximum)?
            .into_iter()
            .map(|name| name.into_string().map_err(|_| Error::CorruptSpool))
            .collect()
    }

    /// Read a private record and reject oversized or concurrently grown input.
    pub fn read_bounded(&self, name: &str, maximum: u64) -> Result<Vec<u8>> {
        let file = self.file(name, false)?;
        if file.metadata()?.len() > maximum {
            return Err(Error::CorruptSpool);
        }
        let mut bytes = Vec::new();
        file.take(maximum + 1).read_to_end(&mut bytes)?;
        if bytes.len() as u64 > maximum {
            return Err(Error::CorruptSpool);
        }
        Ok(bytes)
    }

    /// Replace the record only after syncing its bounded temporary file.
    pub fn save_record(&self, bytes: &[u8]) -> Result<()> {
        if bytes.len() as u64 > RECORD_BYTES {
            return Err(Error::Limit);
        }
        match self.remove("record.next", false) {
            Ok(()) => {}
            Err(Error::Io(std::io::ErrorKind::NotFound)) => {}
            Err(error) => return Err(error),
        }
        let mut file = self.file("record.next", true)?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        self.rename("record.next", "record.json")
    }
}
