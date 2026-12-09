use std::{
    collections::HashSet,
    fs::{self, ReadDir},
    io::{self, Read},
    path::{Path, PathBuf},
};

use antiburn_local::paths::protected::{
    ProjectAccessDecision, project_access_decision_in, project_path_access_in,
};

use super::FolderAccess;

const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 128;

pub(super) struct AccessPolicy {
    pub(super) home: Option<PathBuf>,
    pub(super) granted_dirs: HashSet<String>,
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
        self.check(path)?;
        let canonical = fs::canonicalize(path).map_err(access_error)?;
        if canonical.as_os_str() != path.as_os_str() {
            self.check(&canonical)?;
        }
        let entries = fs::read_dir(&canonical).map_err(access_error)?;
        Ok((canonical, entries))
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

pub(super) fn access_error(error: io::Error) -> FolderAccess {
    match error.kind() {
        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory => FolderAccess::Missing,
        io::ErrorKind::PermissionDenied => FolderAccess::Denied,
        _ => FolderAccess::Unavailable,
    }
}
