use std::{
    collections::HashSet,
    fs::{self, File, ReadDir},
    io::{self, Read},
    path::{Path, PathBuf},
    time::{Duration, UNIX_EPOCH},
};

use antiburn_local::paths::protected::{
    ProjectAccessDecision, project_access_decision_in, project_path_access_in,
};

use super::{Folder, FolderAccess, FolderId};

const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 128;

pub(super) struct AccessPolicy {
    pub(super) home: Option<PathBuf>,
    pub(super) granted_dirs: HashSet<String>,
}

#[derive(PartialEq, Eq)]
pub(super) struct DirectoryIdentity {
    pub(super) volume: u64,
    pub(super) file: u128,
    pub(super) created: Duration,
}

pub(super) fn bounded_path(path: &Path) -> bool {
    path.is_absolute()
        && path
            .to_str()
            .is_some_and(|name| name.len() <= MAX_PATH_BYTES && !name.contains('\0'))
        && path.components().count() <= MAX_PATH_COMPONENTS
}

impl AccessPolicy {
    /// Check policy before inspecting path components. In particular, do not
    /// open protected paths to find out whether the OS would display a prompt.
    pub(super) fn check(&self, path: &Path) -> Result<(), FolderAccess> {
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
        match project_path_access_in(home, path, &self.granted_dirs) {
            ProjectAccessDecision::Allowed => Ok(()),
            ProjectAccessDecision::DeferredProtected(name) => {
                Err(FolderAccess::RequiresGrant(name))
            }
            ProjectAccessDecision::DeferredUncertain => Err(FolderAccess::Unavailable),
        }
    }

    /// `read_dir` tests access that filesystem metadata alone does not prove.
    pub(super) fn open_directory(&self, path: &Path) -> Result<(PathBuf, ReadDir), FolderAccess> {
        let canonical = self.canonical_directory_path(path)?;
        let entries = fs::read_dir(&canonical).map_err(access_error)?;
        Ok((canonical, entries))
    }

    fn canonical_directory_path(&self, path: &Path) -> Result<PathBuf, FolderAccess> {
        self.check(path)?;
        let canonical = fs::canonicalize(path).map_err(access_error)?;
        if canonical.as_os_str() != path.as_os_str() {
            self.check(&canonical)?;
        }
        Ok(canonical)
    }

    /// Pin the opened directory while checking list access and rechecking
    /// its name. A replacement during the check cannot supply a ready ID.
    pub(super) fn inspect_directory(&self, path: &Path) -> Result<(Folder, ReadDir), FolderAccess> {
        let path = self.canonical_directory_path(path)?;
        let opened = open_directory_handle(&path)?;
        let identity = directory_identity(&opened)?;
        let entries = fs::read_dir(&path).map_err(access_error)?;
        let has_git_marker = fs::symlink_metadata(path.join(".git"))
            .is_ok_and(|metadata| metadata.is_file() || metadata.is_dir());
        self.check(&path)?;
        let current = open_directory_handle(&path)?;
        if identity != directory_identity(&current)? {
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
            entries,
        ))
    }

    /// Read a small local metadata file. Do not read from a symlink, junction,
    /// socket, or pipe. `None` means the file is absent.
    pub(super) fn read_regular(
        &self,
        path: &Path,
        limit: usize,
    ) -> Result<Option<Vec<u8>>, FolderAccess> {
        self.check(path)?;
        let metadata = match fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(access_error(error)),
        };
        if !metadata.is_file() || metadata.len() > limit as u64 {
            return Err(FolderAccess::Unavailable);
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
            options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        }
        let file = options.open(path).map_err(access_error)?;
        if !file.metadata().map_err(access_error)?.is_file() {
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

fn open_directory_handle(path: &Path) -> Result<File, FolderAccess> {
    let mut options = fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    options.open(path).map_err(access_error)
}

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
