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
    pub(crate) fn acquire_owner(&self) -> Result<QueueOwner> {
        let mut name = self.path.as_os_str().to_owned();
        name.push(".owner");
        let (lock_path, lock) = open_owner(PathBuf::from(name))?;
        lock.try_lock().map_err(|_| QueueError::OwnerBusy)?;
        let owner = QueueOwner {
            lock,
            lock_path,
            database_path: (*self.path).clone(),
            database_identity: named_identity(&self.path, false)?,
        };
        owner.check()?;
        Ok(owner)
    }
}

impl QueueOwner {
    pub(crate) fn check(&self) -> Result<()> {
        let actual = named_identity(&self.lock_path, false).map_err(|_| QueueError::OwnerBusy)?;
        let current_database =
            named_identity(&self.database_path, false).map_err(|_| QueueError::OwnerBusy)?;
        if actual != held_identity(&self.lock)? || self.database_identity != current_database {
            return Err(QueueError::OwnerBusy);
        }
        Ok(())
    }
}

#[cfg(unix)]
fn open_owner(path: PathBuf) -> Result<(PathBuf, File)> {
    let lock = match OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&path)
    {
        Ok(lock) => lock,
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {
            named_identity(&path, false)?;
            OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path)
                .map_err(|_| QueueError::Unavailable)?
        }
        Err(_) => return Err(QueueError::Unavailable),
    };
    Ok((path, lock))
}

#[cfg(windows)]
fn open_owner(directory: PathBuf) -> Result<(PathBuf, File)> {
    let private = antiburn_cloud_capture::windows::PrivateDirectory::open(&directory)
        .map_err(|_| QueueError::Unavailable)?;
    let lock = private
        .owner_file("queue.lock")
        .map_err(|_| QueueError::Unavailable)?;
    Ok((directory.join("queue.lock"), lock))
}

#[cfg(not(any(unix, windows)))]
fn open_owner(_: PathBuf) -> Result<(PathBuf, File)> {
    Err(QueueError::Unavailable)
}

#[cfg(unix)]
pub(super) fn named_identity(path: &Path, directory: bool) -> Result<(u64, u64)> {
    let metadata = path
        .symlink_metadata()
        .map_err(|_| QueueError::Unavailable)?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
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
pub(super) fn named_identity(path: &Path, directory: bool) -> Result<(u64, u64)> {
    let file = antiburn_cloud_capture::windows::open_source(path, directory)
        .map_err(|_| QueueError::Unavailable)?;
    held_identity(&file)
}

#[cfg(windows)]
fn held_identity(file: &File) -> Result<(u64, u64)> {
    antiburn_cloud_capture::windows::queue_file_identity(file).map_err(|_| QueueError::Unavailable)
}

#[cfg(not(any(unix, windows)))]
pub(super) fn named_identity(_: &Path, _: bool) -> Result<(u64, u64)> {
    Err(QueueError::Unavailable)
}

#[cfg(not(any(unix, windows)))]
fn held_identity(_: &File) -> Result<(u64, u64)> {
    Err(QueueError::Unavailable)
}
