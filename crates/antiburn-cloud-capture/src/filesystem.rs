//! Source admission and file-generation checks without payload reads.

use crate::{Error, Result};
use std::fs::File;
#[cfg(unix)]
use std::path::{Component, Path};

#[cfg(unix)]
/// Open each absolute path component without following symlinks.
pub(crate) fn open_source(path: &Path, directory: bool) -> Result<File> {
    use std::ffi::CString;
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::os::unix::ffi::OsStrExt;

    if !path.is_absolute() {
        return Err(Error::InvalidSource);
    }
    let mut current = File::open("/")?;
    let components: Vec<_> = path.components().collect();
    for (index, component) in components.iter().enumerate() {
        if matches!(component, Component::RootDir) {
            continue;
        }
        let Component::Normal(name) = component else {
            return Err(Error::InvalidSource);
        };
        let name = CString::new(name.as_bytes()).map_err(|_| Error::InvalidSource)?;
        let is_directory = index + 1 != components.len() || directory;
        let flags = libc::O_RDONLY
            | libc::O_CLOEXEC
            | libc::O_NOFOLLOW
            | libc::O_NONBLOCK
            | if is_directory { libc::O_DIRECTORY } else { 0 };
        // Each open stays relative to the admitted directory handle.
        let fd = unsafe { libc::openat(current.as_raw_fd(), name.as_ptr(), flags) };
        if fd < 0 {
            return Err(Error::Io(std::io::Error::last_os_error().kind()));
        }
        // openat returns a new descriptor with one owner.
        current = unsafe { File::from_raw_fd(fd) };
    }
    let metadata = current.metadata()?;
    if (directory && !metadata.is_dir()) || (!directory && !metadata.is_file()) {
        return Err(Error::InvalidSource);
    }
    Ok(current)
}

#[cfg(unix)]
use std::os::unix::fs::MetadataExt;

/// Pin a regular single-link file by its handle. The fields encode the local
/// file-generation key; none enter a capture manifest.
#[derive(PartialEq, Eq)]
pub(crate) struct FileGeneration {
    volume: u64,
    file_id: u128,
    size: u64,
    modified: (i64, i64),
    changed: (i64, i64),
}

impl FileGeneration {
    pub(crate) fn read(file: &File) -> Result<Self> {
        #[cfg(unix)]
        return Self::from_metadata(&file.metadata()?);

        #[cfg(windows)]
        {
            use std::os::windows::io::AsRawHandle;
            let handle = file.as_raw_handle();
            let (volume, file_id) = match crate::windows::file_identity(handle) {
                // A zero file ID cannot prove that this is an admitted file.
                Err(error)
                    if error.kind() == std::io::ErrorKind::InvalidInput
                        && error.raw_os_error().is_none() =>
                {
                    return Err(Error::InvalidSource);
                }
                result => result?,
            };
            let basic = crate::windows::basic_file_info(handle)?;
            let metadata = file.metadata()?;
            if !metadata.is_file() || crate::windows::file_links(handle)? != 1 {
                return Err(Error::InvalidSource);
            }
            Ok(Self {
                volume,
                file_id: u128::from_le_bytes(file_id),
                size: metadata.len(),
                modified: (basic.LastWriteTime, 0),
                changed: (basic.ChangeTime, 0),
            })
        }

        #[cfg(not(any(unix, windows)))]
        {
            let _ = file;
            Err(Error::UnsupportedPlatform)
        }
    }

    #[cfg(unix)]
    pub(crate) fn from_metadata(file: &std::fs::Metadata) -> Result<Self> {
        if !file.is_file() || file.nlink() != 1 {
            return Err(Error::InvalidSource);
        }
        Ok(Self {
            volume: file.dev(),
            file_id: u128::from(file.ino()),
            size: file.len(),
            modified: (file.mtime(), file.mtime_nsec()),
            changed: (file.ctime(), file.ctime_nsec()),
        })
    }

    pub(crate) fn len(&self) -> u64 {
        self.size
    }

    /// Compare file identity and metadata. On Windows, hold a
    /// `pin_source_read` handle during payload reads because timestamps can
    /// lag writes on an open writer.
    pub(crate) fn matches(&self, file: &File) -> Result<bool> {
        match Self::read(file) {
            Ok(current) => Ok(*self == current),
            Err(Error::InvalidSource) => Ok(false),
            Err(error) => Err(error),
        }
    }

    /// Preserve the original Unix byte order and width for existing saved jobs.
    pub(crate) fn key(files: &[Self]) -> Result<String> {
        use sha2::{Digest, Sha256};

        if files.is_empty() || files.len() > 2 {
            return Err(Error::InvalidSource);
        }
        let mut digest = Sha256::new();
        for file in files {
            digest.update(file.volume.to_le_bytes());
            #[cfg(unix)]
            digest.update((file.file_id as u64).to_le_bytes());
            #[cfg(not(unix))]
            digest.update(file.file_id.to_le_bytes());
            digest.update(file.size.to_le_bytes());
            digest.update(file.modified.0.to_le_bytes());
            digest.update(file.modified.1.to_le_bytes());
            digest.update(file.changed.0.to_le_bytes());
            digest.update(file.changed.1.to_le_bytes());
        }
        Ok(format!(
            "{}{}",
            crate::FILE_GENERATION_PREFIX,
            crate::contract::hex(&digest.finalize())
        ))
    }
}
