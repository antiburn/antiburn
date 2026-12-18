//! Hold the queue owner independently of the spool directory name.

use super::{Queue, QueueError, Result};
use std::{
    fs::File,
    path::{Path, PathBuf},
    sync::Arc,
};
#[cfg(unix)]
use std::{
    fs::{Metadata, OpenOptions},
    io::ErrorKind,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
};

/// Verify both durable owners before a worker changes state or takes a claim.
#[derive(Clone)]
pub(crate) struct WorkerOwner {
    pub(crate) database: Arc<QueueOwner>,
    pub(crate) spool: Arc<antiburn_cloud_capture::ConcurrentSpool>,
}

impl WorkerOwner {
    pub(crate) fn check(&self) -> Result<()> {
        self.database.check()?;
        self.spool
            .physical_identity()
            .map_err(|_| QueueError::OwnerBusy)?;
        Ok(())
    }
}

pub(crate) struct QueueOwner {
    lock: File,
    lock_path: PathBuf,
    database_path: PathBuf,
    database_identity: (u64, u64),
}

impl Queue {
    /// Lock this database for one worker. Unix locks `<db>.owner`. Windows
    /// locks `queue.lock` inside the private `<db>.owner` directory.
    pub(crate) fn acquire_owner(&self) -> Result<QueueOwner> {
        let (lock_path, lock) = open_owner(&self.path)?;
        lock.try_lock().map_err(|_| QueueError::OwnerBusy)?;
        let owner = QueueOwner {
            lock,
            lock_path,
            database_path: (*self.path).clone(),
            database_identity: named_identity(&self.path, IdentityKind::File)?,
        };
        owner.check()?;
        Ok(owner)
    }
}

impl QueueOwner {
    pub(crate) fn check(&self) -> Result<()> {
        let actual = named_identity(&self.lock_path, IdentityKind::File)
            .map_err(|_| QueueError::OwnerBusy)?;
        let current_database = named_identity(&self.database_path, IdentityKind::File)
            .map_err(|_| QueueError::OwnerBusy)?;
        if actual != held_identity(&self.lock)? || self.database_identity != current_database {
            return Err(QueueError::OwnerBusy);
        }
        Ok(())
    }
}

#[cfg(any(unix, windows))]
fn owner_path(database_path: &Path) -> PathBuf {
    let mut name = database_path.as_os_str().to_owned();
    name.push(".owner");
    PathBuf::from(name)
}

#[cfg(unix)]
fn open_owner(database_path: &Path) -> Result<(PathBuf, File)> {
    let lock_path = owner_path(database_path);
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&lock_path)
    {
        Ok(lock) => lock,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            named_identity(&lock_path, IdentityKind::File)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&lock_path)
                .map_err(|_| QueueError::Unavailable)?
        }
        Err(_) => return Err(QueueError::Unavailable),
    };
    Ok((lock_path, lock))
}

#[cfg(windows)]
fn open_owner(database_path: &Path) -> Result<(PathBuf, File)> {
    const LOCK_NAME: &str = "queue.lock";
    let directory = owner_path(database_path);
    let private = antiburn_cloud_capture::windows::PrivateDirectory::open(&directory)
        .map_err(|_| QueueError::Unavailable)?;
    let lock = private
        .owner_file(LOCK_NAME)
        .map_err(|_| QueueError::Unavailable)?;
    Ok((directory.join(LOCK_NAME), lock))
}

#[cfg(not(any(unix, windows)))]
fn open_owner(_: &Path) -> Result<(PathBuf, File)> {
    Err(QueueError::Unavailable)
}

/// The expected filesystem object for a named identity check.
pub(super) enum IdentityKind {
    File,
    Directory,
}

/// macOS assigns device numbers at mount time. Retain the first number for
/// legacy source scopes, but check the spool inode and birth time on restart.
/// The open handle still has to match the current device and inode.
pub(super) fn spool_binding(
    path: &Path,
    saved: Option<&str>,
    opened: (u64, u64),
) -> Result<String> {
    let (device, inode) = named_identity(path, IdentityKind::Directory)?;
    if (device, inode) != opened {
        return Err(QueueError::InvalidState);
    }
    #[cfg(target_os = "macos")]
    {
        let metadata = path
            .symlink_metadata()
            .map_err(|_| QueueError::Unavailable)?;
        if !metadata.is_dir() || identity(&metadata) != opened {
            return Err(QueueError::InvalidState);
        }
        let birth = metadata
            .created()
            .map_err(|_| QueueError::Unavailable)?
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|_| QueueError::InvalidState)?;
        let original = match saved {
            Some(value) => value
                .split_once(':')
                .and_then(|(id, _)| id.parse::<u64>().ok())
                .ok_or(QueueError::InvalidState)?,
            None => device,
        };
        let legacy = format!("{original}:{inode}");
        if original != device {
            // A mounted replacement can have the same inode as the private
            // directory. Only accept renumbering on its parent volume.
            let parent = path.parent().ok_or(QueueError::InvalidState)?;
            if named_identity(parent, IdentityKind::Directory)?.0 != device {
                return Err(QueueError::InvalidState);
            }
        }
        let binding = format!("{legacy}:{}", birth.as_nanos());
        if saved.is_some_and(|id| id != legacy && id != binding) {
            return Err(QueueError::InvalidState);
        }
        Ok(binding)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let binding = format!("{device}:{inode}");
        if saved.is_some_and(|id| id != binding) {
            return Err(QueueError::InvalidState);
        }
        Ok(binding)
    }
}

#[cfg(unix)]
pub(super) fn named_identity(path: &Path, kind: IdentityKind) -> Result<(u64, u64)> {
    let metadata = path
        .symlink_metadata()
        .map_err(|_| QueueError::Unavailable)?;
    let matches_kind = match kind {
        IdentityKind::File => metadata.is_file(),
        IdentityKind::Directory => metadata.is_dir(),
    };
    if !matches_kind {
        return Err(QueueError::InvalidState);
    }
    Ok(identity(&metadata))
}

#[cfg(unix)]
fn identity(metadata: &Metadata) -> (u64, u64) {
    (metadata.dev(), metadata.ino())
}

#[cfg(unix)]
fn held_identity(file: &File) -> Result<(u64, u64)> {
    Ok(identity(
        &file.metadata().map_err(|_| QueueError::Unavailable)?,
    ))
}

#[cfg(windows)]
pub(super) fn named_identity(path: &Path, kind: IdentityKind) -> Result<(u64, u64)> {
    let file =
        antiburn_cloud_capture::windows::open_source(path, matches!(kind, IdentityKind::Directory))
            .map_err(|_| QueueError::Unavailable)?;
    held_identity(&file)
}

#[cfg(windows)]
fn held_identity(file: &File) -> Result<(u64, u64)> {
    antiburn_cloud_capture::windows::queue_file_identity(file).map_err(|_| QueueError::Unavailable)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn named_identity(_: &Path, _: IdentityKind) -> Result<(u64, u64)> {
    Err(QueueError::Unavailable)
}

#[cfg(not(any(unix, windows)))]
fn held_identity(_: &File) -> Result<(u64, u64)> {
    Err(QueueError::Unavailable)
}

#[cfg(all(test, windows))]
#[path = "tests/owner_integration_tests.rs"]
mod tests;
