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
use std::fs;

#[cfg(any(target_os = "linux", target_os = "macos"))]
use super::unix_paths;

use super::{Folder, FolderAccess, FolderId};

const MAX_PATH_BYTES: usize = 4096;
const MAX_PATH_COMPONENTS: usize = 128;

pub(in crate::cloud) struct AccessPolicy {
    pub(super) home: Option<PathBuf>,
    granted_dirs: HashSet<String>,
    pub(super) protected_roots: Vec<(&'static str, PathBuf)>,
    pub(super) selected: Option<PathBuf>,
}

#[derive(PartialEq, Eq, PartialOrd, Ord)]
pub(super) struct DirectoryIdentity {
    pub(super) volume: u64,
    pub(super) file: u128,
    pub(super) created: Duration,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::cloud) enum EntryKind {
    Directory,
    File,
    Link,
    Other,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Unknown,
}

impl EntryKind {
    pub(super) fn verified(self, policy: &AccessPolicy, path: &Path) -> Result<Self, FolderAccess> {
        policy.check(path)?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if self == Self::Unknown {
            return Ok(policy.kind(path)?.unwrap_or(Self::Other));
        }
        Ok(self)
    }
}

pub(super) struct DirectoryEntries {
    first: Option<(PathBuf, EntryKind)>,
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
        if let Some(entry) = self.first.take() {
            return Some(Ok(entry));
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            self.entries
                .next()
                .map(|entry| {
                    entry.map(|(name, kind)| (self.path.join(name), kind_from_dirent(kind)))
                })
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
fn kind_from_dirent(kind: u8) -> EntryKind {
    match kind {
        libc::DT_DIR => EntryKind::Directory,
        libc::DT_REG => EntryKind::File,
        libc::DT_LNK => EntryKind::Link,
        libc::DT_UNKNOWN => EntryKind::Unknown,
        _ => EntryKind::Other,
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
    /// Start with background access. On macOS, only an explicit selection
    /// can allow a protected location.
    pub(in crate::cloud) fn new(home: Option<PathBuf>, granted_dirs: HashSet<String>) -> Self {
        Self {
            home,
            granted_dirs: super::background_grants(granted_dirs),
            protected_roots: super::roots::protected_locations().to_vec(),
            selected: None,
        }
    }

    fn protected_root(&self, path: &Path) -> Option<&'static str> {
        self.protected_roots
            .iter()
            .find(|(_, root)| path_key(path, true).starts_with(path_key(root, true)))
            .map(|(name, _)| *name)
    }

    /// Check policy before inspecting path components. In particular, do not
    /// open protected paths to find out whether the OS would display a prompt.
    pub(super) fn check(&self, path: &Path) -> Result<(), FolderAccess> {
        self.lexical_check(path)?;
        #[cfg(windows)]
        check_windows_components(path)?;
        Ok(())
    }

    pub(in crate::cloud) fn lexical_check(&self, path: &Path) -> Result<(), FolderAccess> {
        if !bounded_path(path) {
            return Err(FolderAccess::Unsupported);
        }
        let home = self.home.as_deref();
        let selected = self
            .selected
            .as_ref()
            .filter(|root| path_key(path, false).starts_with(path_key(root, false)));
        if let Some(name) = self.protected_root(path)
            && !selected.is_some_and(|root| self.protected_root(root) == Some(name))
        {
            return Err(FolderAccess::RequiresGrant(name.to_owned()));
        }
        match project_access_decision_in(home, path, &self.granted_dirs) {
            ProjectAccessDecision::Allowed => {}
            ProjectAccessDecision::DeferredProtected(ref name)
                if selected.is_some_and(|root| {
                    project_access_decision_in(home, root, &self.granted_dirs)
                        == ProjectAccessDecision::DeferredProtected(name.clone())
                }) => {}
            ProjectAccessDecision::DeferredProtected(name) => {
                return Err(FolderAccess::RequiresGrant(name));
            }
            ProjectAccessDecision::DeferredUncertain => return Err(FolderAccess::Unsupported),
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
            first: None,
            path: path.to_owned(),
            entries: unix_paths::DirectoryStream::open(opened).map_err(access_error)?,
        });
        #[cfg(windows)]
        {
            let _opened = opened;
            self.check(path)?;
            Ok(DirectoryEntries {
                first: None,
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
        let (path, opened) = self.open_handle(path)?;
        let identity = directory_identity(&opened)?;
        let marker = path.join(".git");
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let has_git_marker = {
            let allowed = self.check(&marker).is_ok();
            #[cfg(target_os = "macos")]
            let allowed = allowed && unix_paths::check_mount_boundary(&marker).is_ok();
            allowed
                && unix_paths::entry_mode(&opened, OsStr::new(".git"))
                    .is_ok_and(|mode| matches!(mode, libc::S_IFDIR | libc::S_IFREG))
        };
        #[cfg(windows)]
        let has_git_marker = self
            .kind(&marker)
            .is_ok_and(|kind| matches!(kind, Some(EntryKind::Directory | EntryKind::File)));
        let mut entries = self.directory_entries(&path, opened)?;
        entries.first = entries.next().transpose().map_err(access_error)?;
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
            entries,
        ))
    }

    /// Check list access and identity, then release the directory iterator.
    pub(super) fn inspect_folder(&self, path: &Path) -> Result<Folder, FolderAccess> {
        self.inspect_directory(path).map(|(folder, _)| folder)
    }

    pub(super) fn directory_identity(
        &self,
        path: &Path,
    ) -> Result<DirectoryIdentity, FolderAccess> {
        let (_, directory) = self.open_handle(path)?;
        directory_identity(&directory)
    }

    pub(in crate::cloud) fn kind(&self, path: &Path) -> Result<Option<EntryKind>, FolderAccess> {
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
            #[cfg(target_os = "macos")]
            unix_paths::check_mount_boundary(path).map_err(access_error)?;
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
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
            if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(FolderAccess::Unsupported);
            }
        }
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

fn path_key(path: &Path, ignore_case: bool) -> PathBuf {
    if !cfg!(target_os = "macos") {
        return path.to_owned();
    }
    let text = path.to_string_lossy();
    let mut text = if ignore_case {
        text.to_lowercase()
    } else {
        text.into_owned()
    };
    if ["/var", "/tmp", "/etc"].iter().any(|alias| {
        text == *alias
            || text
                .strip_prefix(alias)
                .is_some_and(|rest| rest.starts_with('/'))
    }) {
        text.insert_str(0, "/private");
    }
    PathBuf::from(text)
}

/// Match the home hint against opened paths, including the Windows verbatim
/// drive prefix returned by canonicalization.
pub(super) fn same_directory_name(left: &Path, right: &Path) -> bool {
    if cfg!(windows) {
        let key = |path: &Path| {
            let name = path.to_string_lossy();
            name.strip_prefix(r"\\?\").unwrap_or(&name).to_lowercase()
        };
        return key(left) == key(right);
    }
    path_key(left, true) == path_key(right, true)
}

#[cfg(windows)]
fn check_windows_components(path: &Path) -> Result<(), FolderAccess> {
    use std::os::windows::fs::MetadataExt;
    use std::path::{Component, Prefix};
    use windows_sys::Win32::{
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetDriveTypeW},
        System::WindowsProgramming::DRIVE_FIXED,
    };

    let Some(Component::Prefix(prefix)) = path.components().next() else {
        return Err(FolderAccess::Unsupported);
    };
    let (Prefix::Disk(drive) | Prefix::VerbatimDisk(drive)) = prefix.kind() else {
        return Err(FolderAccess::Unsupported);
    };
    let root = [u16::from(drive), b':' as u16, b'\\' as u16, 0];
    // SAFETY: The drive root is a null-terminated UTF-16 string.
    if unsafe { GetDriveTypeW(root.as_ptr()) } != DRIVE_FIXED {
        return Err(FolderAccess::Unsupported);
    }
    let mut current = PathBuf::new();
    for part in path.components() {
        current.push(part.as_os_str());
        // A verbatim drive prefix can report a root before it has a separator.
        if matches!(part, Component::Prefix(_)) || !current.has_root() {
            continue;
        }
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 => {}
            Ok(_) => return Err(FolderAccess::Unsupported),
            Err(error) if error.kind() == io::ErrorKind::NotFound => break,
            Err(error) => return Err(access_error(error)),
        }
    }
    Ok(())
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
        io::ErrorKind::InvalidInput => FolderAccess::Unsupported,
        _ => FolderAccess::Unavailable,
    }
}
