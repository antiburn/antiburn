//! Hold the queue owner independently of the spool directory name.

use super::{Queue, QueueError, Result};
use std::{
    fs::{File, Metadata, OpenOptions},
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::Arc,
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
        let lock_path = PathBuf::from(name);
        let mut create = OpenOptions::new();
        create.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            create.mode(0o600);
        }
        let lock = match create.open(&lock_path) {
            Ok(lock) => lock,
            Err(error) if error.kind() == ErrorKind::AlreadyExists => {
                named_identity(&lock_path)?;
                OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(&lock_path)
                    .map_err(|_| QueueError::Unavailable)?
            }
            Err(_) => return Err(QueueError::Unavailable),
        };
        lock.try_lock().map_err(|_| QueueError::OwnerBusy)?;
        let owner = QueueOwner {
            lock,
            lock_path,
            database_path: (*self.path).clone(),
            database_identity: named_identity(&self.path)?,
        };
        owner.check()?;
        Ok(owner)
    }
}

impl QueueOwner {
    pub(crate) fn check(&self) -> Result<()> {
        let actual = named_identity(&self.lock_path).map_err(|_| QueueError::OwnerBusy)?;
        let held = self.lock.metadata().map_err(|_| QueueError::Unavailable)?;
        let current_database =
            named_identity(&self.database_path).map_err(|_| QueueError::OwnerBusy)?;
        if actual != identity(&held)? || self.database_identity != current_database {
            return Err(QueueError::OwnerBusy);
        }
        Ok(())
    }
}

pub(super) fn named_identity(path: &Path) -> Result<(u64, u64)> {
    let metadata = path
        .symlink_metadata()
        .map_err(|_| QueueError::Unavailable)?;
    if metadata.is_symlink() {
        return Err(QueueError::InvalidState);
    }
    identity(&metadata)
}

#[cfg(unix)]
fn identity(metadata: &Metadata) -> Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    if !metadata.is_file() && !metadata.is_dir() {
        return Err(QueueError::InvalidState);
    }
    Ok((metadata.dev(), metadata.ino()))
}

#[cfg(not(unix))]
fn identity(_: &Metadata) -> Result<(u64, u64)> {
    Err(QueueError::Unavailable)
}
