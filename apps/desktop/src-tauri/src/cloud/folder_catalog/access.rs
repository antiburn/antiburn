use std::{
    collections::HashSet,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use antiburn_local::paths::protected::{ProjectAccessDecision, project_access_decision_in};
#[cfg(any(target_os = "linux", target_os = "macos"))]
use std::ffi::OsStr;
#[cfg(windows)]
use {antiburn_local::paths::protected::project_path_access_in, std::fs};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::unix_paths;

use super::{Folder, FolderAccess, FolderId};

const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 128;

pub(super) struct AccessPolicy {
    pub(super) home: Option<PathBuf>,
    granted_dirs: HashSet<String>,
}

#[derive(PartialEq, Eq)]
pub(super) struct DirectoryIdentity {
    pub(super) volume: u64,
    pub(super) file: u128,
    pub(super) created: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum EntryKind {
    Directory,
    File,
    Link,
    Other,
}

pub(super) struct DirectoryEntries {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    path: PathBuf,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    entries: unix_paths::DirectoryStream,
    #[cfg(windows)]
    entries: fs::ReadDir,
}

impl Iterator for DirectoryEntries {
    type Item = io::Result<(PathBuf, EntryKind)>;

    fn next(&mut self) -> Option<Self::Item> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            self.entries
                .next()
                .map(|entry| entry.map(|(name, mode)| (self.path.join(name), kind_from_mode(mode))))
                .transpose()
        }
        #[cfg(windows)]
        {
            self.entries.next().map(|entry| {
                entry.and_then(|entry| Ok((entry.path(), kind_from_type(entry.file_type()?))))
            })
        }
    }
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
fn kind_from_mode(mode: libc::mode_t) -> EntryKind {
    match mode {
        libc::S_IFDIR => EntryKind::Directory,
        libc::S_IFREG => EntryKind::File,
        libc::S_IFLNK => EntryKind::Link,
        _ => EntryKind::Other,
    }
}

#[cfg(windows)]
fn kind_from_type(kind: fs::FileType) -> EntryKind {
    if kind.is_dir() {
        EntryKind::Directory
    } else if kind.is_file() {
        EntryKind::File
    } else if kind.is_symlink() {
        EntryKind::Link
    } else {
        EntryKind::Other
    }
}

pub(super) fn bounded_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .is_some_and(|name| name.len() <= MAX_PATH_BYTES && !name.contains('\0'))
        && path.components().count() <= MAX_PATH_COMPONENTS
}

impl AccessPolicy {
    /// Ignore stored grants on macOS because the OS can revoke access without
    /// notifying the app. Use this policy for all automatic filesystem work.
    pub(super) fn background(home: Option<PathBuf>, mut granted_dirs: HashSet<String>) -> Self {
        if cfg!(target_os = "macos") {
            granted_dirs.clear();
        }
        Self { home, granted_dirs }
    }

    /// Keep grants for a folder check that the user starts directly.
    pub(super) fn selected(home: Option<PathBuf>, granted_dirs: HashSet<String>) -> Self {
        Self { home, granted_dirs }
    }

    /// Check policy before inspecting path components. In particular, do not
    /// open protected paths to find out whether the OS would display a prompt.
    fn check(&self, path: &Path) -> Result<(), FolderAccess> {
        if !bounded_path(path) {
            return Err(FolderAccess::Unsupported);
        }
        let home = self.home.as_deref();
        match project_access_decision_in(home, path, &self.granted_dirs) {
            ProjectAccessDecision::Allowed => {}
            ProjectAccessDecision::DeferredProtected(name) => {
                return Err(FolderAccess::RequiresGrant(name));
            }
            ProjectAccessDecision::DeferredUncertain => return Err(FolderAccess::Unsupported),
        }
        #[cfg(windows)]
        if !project_path_access_in(home, path, &self.granted_dirs).is_allowed() {
            return Err(FolderAccess::Unavailable);
        }
        Ok(())
    }

    fn open_handle(&self, path: &Path) -> Result<(PathBuf, File), FolderAccess> {
        self.check(path)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let (canonical, opened) = {
            let opened = unix_paths::open_directory(path).map_err(access_error)?;
            let canonical = unix_paths::opened_path(&opened).map_err(access_error)?;
            (canonical, opened)
        };
        #[cfg(windows)]
        let (canonical, opened) = {
            let canonical = fs::canonicalize(path).map_err(access_error)?;
            self.check(&canonical)?;
            let opened = open_windows_directory_handle(&canonical)?;
            (canonical, opened)
        };
        self.check(&canonical)?;
        Ok((canonical, opened))
    }

    pub(super) fn open_directory(
        &self,
        path: &Path,
    ) -> Result<(PathBuf, DirectoryEntries), FolderAccess> {
        let (path, opened) = self.open_handle(path)?;
        let entries = self.directory_entries(&path, opened)?;
        Ok((path, entries))
    }

    fn directory_entries(
        &self,
        path: &Path,
        opened: File,
    ) -> Result<DirectoryEntries, FolderAccess> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        return Ok(DirectoryEntries {
            path: path.to_owned(),
            entries: unix_paths::DirectoryStream::open(opened).map_err(access_error)?,
        });
        #[cfg(windows)]
        {
            let _opened = opened;
            self.check(path)?;
            Ok(DirectoryEntries {
                entries: fs::read_dir(path).map_err(access_error)?,
            })
        }
    }

    /// Pin the opened directory while checking list access and recheck its
    /// name before reporting its identity.
    pub(super) fn inspect_directory(
        &self,
        path: &Path,
    ) -> Result<(Folder, DirectoryEntries), FolderAccess> {
        self.inspect_with_handle(path, |path, opened| self.directory_entries(path, opened))
    }

    /// Check folder access and identity without keeping a directory iterator.
    pub(super) fn inspect_folder(&self, path: &Path) -> Result<Folder, FolderAccess> {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let (folder, _) = self.inspect_with_handle(path, |_, opened| Ok(opened))?;
        #[cfg(windows)]
        let (folder, _) = self.inspect_directory(path)?;
        Ok(folder)
    }

    /// Prepare the handle or iterator before rechecking the directory name.
    fn inspect_with_handle<T>(
        &self,
        path: &Path,
        prepare: impl FnOnce(&Path, File) -> Result<T, FolderAccess>,
    ) -> Result<(Folder, T), FolderAccess> {
        let (path, opened) = self.open_handle(path)?;
        let identity = directory_identity(&opened)?;
        let marker = path.join(".git");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let has_git_marker = self.check(&marker).is_ok()
            && unix_paths::entry_mode(&opened, OsStr::new(".git"))
                .is_ok_and(|mode| matches!(mode, libc::S_IFDIR | libc::S_IFREG));
        #[cfg(windows)]
        let has_git_marker = self
            .kind(&marker)
            .is_ok_and(|kind| matches!(kind, Some(EntryKind::Directory | EntryKind::File)));
        let prepared = prepare(&path, opened)?;
        if self.directory_identity(&path)? != identity {
            return Err(FolderAccess::Unavailable);
        }
        Ok((
            Folder {
                id: FolderId::verified(&path, &identity),
                path,
                access: FolderAccess::Ready,
                parent_id: None,
                has_git_marker,
            },
            prepared,
        ))
    }

    pub(super) fn directory_identity(
        &self,
        path: &Path,
    ) -> Result<DirectoryIdentity, FolderAccess> {
        let (_, directory) = self.open_handle(path)?;
        directory_identity(&directory)
    }

    pub(super) fn kind(&self, path: &Path) -> Result<Option<EntryKind>, FolderAccess> {
        self.check(path)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let kind = {
            let parent = path.parent().ok_or(FolderAccess::Unsupported)?;
            let dir = match unix_paths::open_directory(parent) {
                Ok(dir) => dir,
                Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
                Err(error) => return Err(access_error(error)),
            };
            let name = path.file_name().ok_or(FolderAccess::Unsupported)?;
            unix_paths::entry_mode(&dir, name).map(kind_from_mode)
        };
        #[cfg(windows)]
        let kind = fs::symlink_metadata(path).map(|metadata| kind_from_type(metadata.file_type()));
        match kind {
            Ok(kind) => Ok(Some(kind)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(access_error(error)),
        }
    }

    /// Read a small local metadata file. Do not read from a symlink, junction,
    /// socket, or pipe. `None` means the file is absent.
    pub(super) fn read_regular(
        &self,
        path: &Path,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, FolderAccess> {
        match self.kind(path)? {
            Some(EntryKind::File) => {}
            None => return Ok(None),
            Some(_) => return Err(FolderAccess::Unavailable),
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let file = unix_paths::open_file(path).map_err(access_error)?;
        #[cfg(windows)]
        let file = {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            fs::OpenOptions::new()
                .read(true)
                .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
                .open(path)
                .map_err(access_error)?
        };
        let metadata = file.metadata().map_err(access_error)?;
        if !metadata.is_file() || metadata.len() > limit as u64 {
            return Err(FolderAccess::Unavailable);
        }
        let mut bytes = Vec::new();
        file.take(limit as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(access_error)?;
        if bytes.len() > limit {
            return Err(FolderAccess::Unavailable);
        }
        Ok(Some(bytes))
    }
}

#[cfg(windows)]
fn open_windows_directory_handle(path: &Path) -> Result<File, FolderAccess> {
    use std::os::windows::fs::{MetadataExt, OpenOptionsExt};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    };
    let directory = fs::OpenOptions::new()
        .read(true)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(access_error)?;
    let metadata = directory.metadata().map_err(access_error)?;
    if !metadata.is_dir() || metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(FolderAccess::Unavailable);
    }
    Ok(directory)
}

/// Bind a saved folder ID to its creation time and, on Windows, its full
/// 128-bit file ID. SourceStat uses change time and a 64-bit Windows file ID.
fn directory_identity(directory: &File) -> Result<DirectoryIdentity, FolderAccess> {
    let metadata = directory.metadata().map_err(access_error)?;
    if !metadata.is_dir() {
        return Err(FolderAccess::Unavailable);
    }
    // File systems can reuse a file ID after deletion. Require creation time
    // as well, and fail closed when the file system does not report it.
    let created = metadata
        .created()
        .map_err(access_error)?
        .duration_since(UNIX_EPOCH)
        .map_err(|_| FolderAccess::Unavailable)?;
    #[cfg(unix)]
    let (volume, file) = {
        use std::os::unix::fs::MetadataExt;
        (metadata.dev(), u128::from(metadata.ino()))
    };
    #[cfg(windows)]
    let (volume, file) = {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(FolderAccess::Unavailable);
        }
        windows_file_id(directory)?
    };
    if file == 0 {
        return Err(FolderAccess::Unavailable);
    }
    Ok(DirectoryIdentity {
        volume,
        file,
        created,
    })
}

#[cfg(windows)]
fn windows_file_id(directory: &File) -> Result<(u64, u128), FolderAccess> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_ID_INFO, FileIdInfo, GetFileInformationByHandleEx,
    };

    let mut id = FILE_ID_INFO::default();
    // SAFETY: The directory handle stays open. The buffer has the layout
    // and size of the FileIdInfo record that the call writes.
    let result = unsafe {
        GetFileInformationByHandleEx(
            directory.as_raw_handle(),
            FileIdInfo,
            (&mut id as *mut FILE_ID_INFO).cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    };
    if result == 0 {
        return Err(access_error(io::Error::last_os_error()));
    }
    Ok((
        id.VolumeSerialNumber,
        u128::from_le_bytes(id.FileId.Identifier),
    ))
}

pub(super) fn access_error(error: io::Error) -> FolderAccess {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => FolderAccess::Missing,
        io::ErrorKind::PermissionDenied => FolderAccess::Denied,
        _ => FolderAccess::Unavailable,
    }
}
