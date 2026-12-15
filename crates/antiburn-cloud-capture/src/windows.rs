//! Windows path admission and private files for capture and Desktop credentials.
//! Run these synchronous operations on a bounded blocking worker.

pub(crate) mod directory;
mod security;
#[cfg(test)]
#[path = "windows/tests/platform_tests.rs"]
mod tests;

use std::ffi::{OsStr, OsString};
use std::fs::{File, OpenOptions};
use std::io;
use std::mem::{MaybeUninit, offset_of, size_of};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, RawHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use std::time::Duration;
use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
        FILE_OPEN_REPARSE_POINT, FILE_RENAME_INFORMATION, FILE_RENAME_INFORMATION_0,
        FILE_SYNCHRONOUS_IO_NONALERT, FILE_WRITE_THROUGH, FileRenameInformation, NtCreateFile,
        NtSetInformationFile,
    },
};
use windows_sys::Win32::{
    Foundation::{
        ERROR_DELETE_PENDING, ERROR_SHARING_VIOLATION, GENERIC_READ, GENERIC_WRITE, HANDLE,
        OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError, STATUS_DELETE_PENDING, UNICODE_STRING,
    },
    Globalization::{CSTR_EQUAL, CompareStringOrdinal},
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT,
        FILE_BASIC_INFO, FILE_DISPOSITION_INFO, FILE_FLAG_BACKUP_SEMANTICS,
        FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO, FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES,
        FILE_READ_DATA, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TRAVERSE,
        FILE_TYPE_DISK, FileBasicInfo, FileDispositionInfo, FileIdInfo, GetDriveTypeW,
        GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileType,
        GetFinalPathNameByHandleW, QueryDosDeviceW, READ_CONTROL, SYNCHRONIZE,
        SetFileInformationByHandle, VOLUME_NAME_NONE,
    },
    System::WindowsProgramming::DRIVE_FIXED,
};

const MAX_PATH_UNITS: usize = 32_767;
const MAX_COMPONENTS: usize = 128;
const SHARE_READ_WRITE: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE;
const SHARE_ALL: u32 = SHARE_READ_WRITE | FILE_SHARE_DELETE;
/// SQLite sidecars in snapshot pin order: WAL, shared memory, rollback journal.
pub(crate) const SQLITE_SIDECAR_SUFFIXES: [&str; 3] = ["-wal", "-shm", "-journal"];

fn invalid_path() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, "unsupported Windows path")
}

fn component(name: &OsStr) -> io::Result<Vec<u16>> {
    let units: Vec<_> = name.encode_wide().collect();
    if units.is_empty()
        || units.len() > 255
        || units
            .iter()
            .any(|&unit| unit < 32 || matches!(unit, 34 | 42 | 47 | 58 | 60 | 62 | 63 | 92 | 124))
        || matches!(units.last(), Some(32 | 46))
    {
        return Err(invalid_path());
    }
    let upper = name.to_string_lossy().to_ascii_uppercase();
    let basename = upper.split('.').next().unwrap_or("").trim_end_matches(' ');
    if matches!(
        basename,
        "CON" | "CONIN$" | "CONOUT$" | "PRN" | "AUX" | "NUL"
    ) || basename
        .strip_prefix("COM")
        .or_else(|| basename.strip_prefix("LPT"))
        .is_some_and(|suffix| {
            matches!(
                suffix,
                "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"
            )
        })
    {
        return Err(invalid_path());
    }
    Ok(units)
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain(Some(0)).collect()
}

fn split_path(path: &Path) -> io::Result<(PathBuf, Vec<Vec<u16>>)> {
    if !path.is_absolute() || path.as_os_str().encode_wide().count() >= MAX_PATH_UNITS {
        return Err(invalid_path());
    }
    // Path::components removes interior "." segments. Reject them before parsing.
    let text = path.as_os_str().to_string_lossy();
    if text
        .split(['/', '\\'])
        .any(|name| matches!(name, "." | ".."))
    {
        return Err(invalid_path());
    }
    let mut parts = path.components();
    let Some(Component::Prefix(prefix)) = parts.next() else {
        return Err(invalid_path());
    };
    let root = match prefix.kind() {
        Prefix::Disk(drive) | Prefix::VerbatimDisk(drive) => {
            PathBuf::from(format!(r"{}:\", char::from(drive.to_ascii_uppercase())))
        }
        _ => return Err(invalid_path()),
    };
    if parts.next() != Some(Component::RootDir) {
        return Err(invalid_path());
    }
    let names = parts
        .map(|part| match part {
            Component::Normal(name) => component(name),
            _ => Err(invalid_path()),
        })
        .collect::<io::Result<Vec<_>>>()?;
    if names.len() > MAX_COMPONENTS {
        return Err(invalid_path());
    }
    Ok((root, names))
}

/// Normalize drive syntax for routing comparisons without touching the disk.
pub(crate) fn normalized_drive_path(path: &Path) -> io::Result<PathBuf> {
    let (mut root, names) = split_path(path)?;
    for name in names {
        root.push(OsString::from_wide(&name));
    }
    Ok(root)
}

/// Recheck the approved directory and recorded path, then match their file IDs.
/// A case-insensitive name comparison only limits which paths we open.
pub(crate) fn project_directory_matches(path: &Path, folder: &Path) -> io::Result<bool> {
    let folder = normalized_drive_path(folder)?;
    let depth = folder.ancestors().count() - 1;
    let Some(relative_depth) = path.ancestors().count().checked_sub(depth + 1) else {
        return Ok(false);
    };
    let ancestor = path
        .ancestors()
        .nth(relative_depth)
        .ok_or_else(invalid_path)?;
    let candidate = wide(ancestor);
    let approved = wide(&folder);
    // SAFETY: both buffers contain a terminating zero and stay live for the call.
    if unsafe { CompareStringOrdinal(candidate.as_ptr(), -1, approved.as_ptr(), -1, 1) }
        != CSTR_EQUAL
    {
        return Ok(false);
    }
    let approved = open_source(&folder, true)?;
    let directories = match source_directories(path, true) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        result => result?,
    };
    open_source(path, true)?;
    same_file(&directories[depth].1, &approved)
}

/// Open each directory on a fixed drive. Snapshot pins deny delete sharing
/// while SQLite uses the ordinary filename to find its journals.
pub(crate) fn source_directories(path: &Path, pin: bool) -> io::Result<Vec<(PathBuf, File)>> {
    let (mut root, names) = split_path(path)?;
    // Attribute access alone does not take part in Windows sharing checks.
    let (access, share) = if pin {
        (FILE_READ_ATTRIBUTES | FILE_TRAVERSE, SHARE_READ_WRITE)
    } else {
        (FILE_READ_ATTRIBUTES, SHARE_ALL)
    };
    let file = open_root(&root, access, share)?;
    let mut directories = vec![(root.clone(), file)];
    for name in names {
        let (_, parent) = directories.last().ok_or_else(invalid_path)?;
        let file = open_relative_with_sharing(
            parent,
            &name,
            Some(true),
            access,
            FILE_OPEN,
            null_mut(),
            share,
        )?;
        root.push(OsString::from_wide(&name));
        directories.push((root.clone(), file));
    }
    Ok(directories)
}

/// Keep the exact named database file in place without reading its payload.
pub(crate) fn database_file(parent: &File, name: &str, pin: bool) -> io::Result<File> {
    let (access, share) = if pin {
        (FILE_READ_ATTRIBUTES | FILE_READ_DATA, SHARE_READ_WRITE)
    } else {
        (FILE_READ_ATTRIBUTES, SHARE_ALL)
    };
    let name = component(OsStr::new(name))?;
    let file = open_relative_with_sharing(
        parent,
        &name,
        Some(false),
        access,
        FILE_OPEN,
        null_mut(),
        share,
    )?;
    if file_links(file.as_raw_handle())? != 1 {
        return Err(invalid_path());
    }
    Ok(file)
}

/// Use the actual file name to derive SQLite sidecars. Accept case differences,
/// but reject short-name aliases that can refer to a different set of sidecars.
pub(crate) fn database_filename(file: &File, supplied: &str) -> crate::Result<String> {
    use crate::Error;

    let mut path = vec![0; MAX_PATH_UNITS];
    // SAFETY: file owns the live handle and path is writable for the call.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            path.as_mut_ptr(),
            path.len() as u32,
            FILE_NAME_NORMALIZED | VOLUME_NAME_NONE,
        )
    } as usize;
    if len == 0 {
        return Err(source_open_error(io::Error::last_os_error()));
    }
    if len >= path.len() {
        return Err(Error::InvalidSource);
    }
    let name = path[..len]
        .rsplit(|&unit| unit == u16::from(b'\\'))
        .next()
        .filter(|name| !name.is_empty())
        .ok_or(Error::InvalidSource)?;
    let supplied: Vec<_> = supplied.encode_utf16().collect();
    // SAFETY: both buffers stay live, and the lengths count their UTF-16 units.
    let comparison = unsafe {
        CompareStringOrdinal(
            name.as_ptr(),
            name.len() as i32,
            supplied.as_ptr(),
            supplied.len() as i32,
            1,
        )
    };
    if comparison != CSTR_EQUAL {
        return Err(Error::InvalidSource);
    }
    String::from_utf16(name).map_err(|_| Error::InvalidSource)
}

/// Treat a conflicting Windows open as a retryable source read.
pub(crate) fn source_open_error(error: io::Error) -> crate::Error {
    if error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32) {
        crate::Error::Busy
    } else {
        error.into()
    }
}

/// Deny data-write sharing on the exact open file until the returned handle
/// closes. An open writer or writable mapping can prevent this pin.
pub(crate) fn pin_source_read(file: &File) -> crate::Result<File> {
    // An empty relative name opens the exact object held by file.
    open_relative_with_sharing(
        file,
        &[],
        Some(false),
        FILE_READ_DATA | FILE_READ_ATTRIBUTES,
        FILE_OPEN,
        null_mut(),
        FILE_SHARE_READ | FILE_SHARE_DELETE,
    )
    .map_err(source_open_error)
}

fn check_disk(file: &File, directory: bool) -> io::Result<()> {
    // SAFETY: file owns this handle.
    if unsafe { GetFileType(file.as_raw_handle()) } != FILE_TYPE_DISK {
        return Err(invalid_path());
    }
    let metadata = file.metadata()?;
    if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || if directory {
            !metadata.is_dir()
        } else {
            !metadata.is_file()
        }
    {
        return Err(invalid_path());
    }
    Ok(())
}

fn open_root(root: &Path, access: u32, sharing: u32) -> io::Result<File> {
    let root_name = wide(root);
    let [letter, colon, _, 0] = root_name.as_slice() else {
        return Err(invalid_path());
    };
    let drive = [*letter, *colon, 0];
    let mut mapping = [0u16; 512];
    // SAFETY: both drive names are terminated and the mapping buffer is writable.
    let count =
        unsafe { QueryDosDeviceW(drive.as_ptr(), mapping.as_mut_ptr(), mapping.len() as u32) };
    if count == 0 {
        return Err(io::Error::last_os_error());
    }
    let device = String::from_utf16_lossy(mapping.split(|unit| *unit == 0).next().unwrap_or(&[]));
    // A SUBST drive maps to another DOS name or a subdirectory, not a volume device.
    if !device
        .strip_prefix(r"\Device\HarddiskVolume")
        .is_some_and(|volume| {
            !volume.is_empty() && volume.bytes().all(|byte| byte.is_ascii_digit())
        })
        || unsafe { GetDriveTypeW(root_name.as_ptr()) } != DRIVE_FIXED
    {
        return Err(invalid_path());
    }
    let file = OpenOptions::new()
        .access_mode(access)
        .share_mode(sharing)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(root)?;
    check_disk(&file, true)?;
    Ok(file)
}

fn open_relative(
    parent: &File,
    name: &[u16],
    directory: Option<bool>,
    access: u32,
    disposition: u32,
    descriptor: *mut std::ffi::c_void,
) -> io::Result<File> {
    open_relative_with_sharing(
        parent,
        name,
        directory,
        access,
        disposition,
        descriptor,
        SHARE_ALL,
    )
}

fn open_relative_with_sharing(
    parent: &File,
    name: &[u16],
    directory: Option<bool>,
    access: u32,
    disposition: u32,
    descriptor: *mut std::ffi::c_void,
    sharing: u32,
) -> io::Result<File> {
    let byte_len = size_of_val(name) as u16;
    let name = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: if name.is_empty() {
            null_mut()
        } else {
            name.as_ptr().cast_mut()
        },
    };
    let attributes = OBJECT_ATTRIBUTES {
        Length: size_of::<OBJECT_ATTRIBUTES>() as u32,
        RootDirectory: parent.as_raw_handle(),
        ObjectName: &name,
        Attributes: OBJ_CASE_INSENSITIVE,
        SecurityDescriptor: descriptor.cast(),
        SecurityQualityOfService: null(),
    };
    let mut handle = null_mut();
    let mut status = MaybeUninit::uninit();
    let kind = match directory {
        Some(true) => FILE_DIRECTORY_FILE,
        Some(false) => FILE_NON_DIRECTORY_FILE,
        None => 0,
    };
    let durable_write = if access & GENERIC_WRITE != 0 {
        FILE_WRITE_THROUGH
    } else {
        0
    };
    // SAFETY: the name and optional security descriptor stay live for this
    // synchronous call. A successful call gives ownership of one handle.
    let result = unsafe {
        NtCreateFile(
            &mut handle,
            access | SYNCHRONIZE,
            &attributes,
            status.as_mut_ptr(),
            null(),
            FILE_ATTRIBUTE_NORMAL,
            sharing,
            disposition,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | kind | durable_write,
            null(),
            0,
        )
    };
    if result < 0 {
        // Windows maps delete-pending to access denied. Keep it distinct so
        // queue callers can retry deletion without retrying permission errors.
        let code = if result == STATUS_DELETE_PENDING {
            ERROR_DELETE_PENDING
        } else {
            // SAFETY: NtCreateFile returned this NT status.
            unsafe { RtlNtStatusToDosError(result) }
        };
        return Err(io::Error::from_raw_os_error(code as i32));
    }
    let file = unsafe { File::from_raw_handle(handle) };
    if let Some(directory) = directory {
        check_disk(&file, directory)?;
    }
    Ok(file)
}

fn walk_path(path: &Path, directory: bool, access: u32) -> io::Result<File> {
    let (root, names) = split_path(path)?;
    if let Some((last, parents)) = names.split_last() {
        let mut file = open_root(&root, FILE_READ_ATTRIBUTES, SHARE_ALL)?;
        for name in parents {
            file = open_relative(
                &file,
                name,
                Some(true),
                FILE_READ_ATTRIBUTES,
                FILE_OPEN,
                null_mut(),
            )?;
        }
        open_relative(&file, last, Some(directory), access, FILE_OPEN, null_mut())
    } else if directory {
        open_root(&root, access, SHARE_ALL)
    } else {
        Err(invalid_path())
    }
}

/// Open an approved local drive path for actual read access. Reject reparses
/// at every component. Reopening a path after this call requires fresh checks.
pub fn open_source(path: &Path, directory: bool) -> io::Result<File> {
    walk_path(path, directory, GENERIC_READ)
}

/// Compare volume and 128-bit file IDs from two open filesystem handles.
pub fn same_file(first: &File, second: &File) -> io::Result<bool> {
    Ok(file_identity(first.as_raw_handle())? == file_identity(second.as_raw_handle())?)
}

/// Encode the volume and full file ID in the queue's two-word identity format.
/// Callers must open the file or directory through the checked path APIs.
pub fn queue_file_identity(file: &File) -> io::Result<(u64, u64)> {
    if file.metadata()?.is_file() && file_links(file.as_raw_handle())? != 1 {
        return Err(invalid_path());
    }
    Ok(store_file_identity(file_identity(file.as_raw_handle())?))
}

/// Use the same binding for an admitted SQLite file and a live store handle.
pub(crate) fn store_file_identity((volume, id): (u64, [u8; 16])) -> (u64, u64) {
    use sha2::{Digest, Sha256};

    let mut digest = Sha256::new();
    digest.update(volume.to_le_bytes());
    digest.update(id);
    let digest = digest.finalize();
    let first = u64::from_le_bytes(digest[..8].try_into().expect("SHA-256 has 32 bytes"));
    let second = u64::from_le_bytes(digest[8..16].try_into().expect("SHA-256 has 32 bytes"));
    (first, second)
}

/// Keep a queue database and its parent names stable while SQLite uses them.
/// SQLite creates and removes its own sidecars under the verified parent ACL.
pub struct QueueDatabaseAccess {
    _parents: Vec<(PathBuf, File)>,
    _database: File,
}

impl QueueDatabaseAccess {
    /// Open or create a standalone queue under a protected current-user ACL.
    /// The caller must close SQLite before releasing these pins.
    pub fn pin(path: &Path) -> io::Result<Self> {
        Self::pin_database(path, false)
    }

    /// Pin the existing Desktop store. The profile, database and sidecars
    /// must belong to the user and pass the same ACL checks as Desktop auth.
    /// Close SQLite before releasing these pins.
    pub fn pin_desktop(path: &Path) -> io::Result<Self> {
        Self::pin_database(path, true)
    }

    fn pin_database(path: &Path, desktop: bool) -> io::Result<Self> {
        let parent = path.parent().ok_or_else(invalid_path)?;
        let name = path
            .file_name()
            .and_then(OsStr::to_str)
            .ok_or_else(invalid_path)?;
        let parents = source_directories(parent, true)?;
        let directory = walk_path(parent, true, GENERIC_READ | READ_CONTROL)?;
        if !same_file(&directory, &parents.last().ok_or_else(invalid_path)?.1)? {
            return Err(invalid_path());
        }
        security::PrivatePolicy::new(true)?.verify(&directory, desktop)?;
        for suffix in SQLITE_SIDECAR_SUFFIXES {
            let sidecar = format!("{name}{suffix}");
            retry_queue_sidecar_open(|| {
                private_open(
                    &directory,
                    OsStr::new(&sidecar),
                    false,
                    0,
                    FILE_OPEN,
                    true,
                    SHARE_ALL,
                )
            })
            .inspect_err(|_error| {
                #[cfg(debug_assertions)]
                eprintln!("Cloud queue sidecar check failed: {suffix}");
            })?;
        }
        let database = private_open(
            &directory,
            OsStr::new(name),
            false,
            0,
            if desktop { FILE_OPEN } else { FILE_OPEN_IF },
            true,
            SHARE_READ_WRITE,
        )?;
        Ok(Self {
            _parents: parents,
            _database: database,
        })
    }
}

/// SQLite can close and delete a sidecar while another connection opens.
/// The open must allow delete sharing so it does not block that cleanup.
fn retry_queue_sidecar_open(mut open: impl FnMut() -> io::Result<File>) -> io::Result<()> {
    let mut retries_left = 10;
    loop {
        match open() {
            Ok(_) => return Ok(()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(error)
                if retries_left > 0
                    && error.raw_os_error().is_some_and(|code| {
                        code == ERROR_SHARING_VIOLATION as i32
                            || code == ERROR_DELETE_PENDING as i32
                    }) =>
            {
                retries_left -= 1;
                std::thread::sleep(Duration::from_millis(10));
            }
            Err(error) => return Err(error),
        }
    }
}

pub(crate) fn file_identity(handle: RawHandle) -> io::Result<(u64, [u8; 16])> {
    let mut info = MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: the file owns the handle and the buffer matches FileIdInfo.
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileIdInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_ID_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let info = unsafe { info.assume_init() };
    if info.FileId.Identifier == [0; 16] {
        return Err(invalid_path());
    }
    Ok((info.VolumeSerialNumber, info.FileId.Identifier))
}

pub(crate) fn basic_file_info(handle: RawHandle) -> io::Result<FILE_BASIC_INFO> {
    let mut info = MaybeUninit::<FILE_BASIC_INFO>::uninit();
    // SAFETY: the caller keeps the handle open. The buffer matches FileBasicInfo.
    if unsafe {
        GetFileInformationByHandleEx(
            handle,
            FileBasicInfo,
            info.as_mut_ptr().cast(),
            size_of::<FILE_BASIC_INFO>() as u32,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(unsafe { info.assume_init() })
}

pub(crate) fn file_links(handle: RawHandle) -> io::Result<u32> {
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the caller keeps the handle open. Windows writes to info.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info.nNumberOfLinks)
}

/// Keep a private directory open for spool records or encrypted credentials.
/// Only fixed local drives are supported. Existing permissions are checked and
/// never rewritten. The caller owns the lock that serializes writers.
#[derive(Debug)]
pub struct PrivateDirectory {
    file: File,
    profile_acl: bool,
    _ancestors: Vec<File>,
}

impl PrivateDirectory {
    /// Create or admit a private child under an existing parent, without
    /// following reparses in the path. Create missing parents separately.
    pub fn open(path: &Path) -> io::Result<Self> {
        let parent = path.parent().ok_or_else(invalid_path)?;
        let name = path.file_name().ok_or_else(invalid_path)?;
        split_path(path)?;
        let parent = walk_path(parent, true, FILE_READ_ATTRIBUTES)?;
        Self::open_relative(&parent, name, true)
    }

    fn open_relative(parent: &File, name: &OsStr, create: bool) -> io::Result<Self> {
        let disposition = if create { FILE_OPEN_IF } else { FILE_OPEN };
        let file = private_open(parent, name, true, 0, disposition, false, SHARE_ALL)?;
        Ok(Self {
            file,
            profile_acl: false,
            _ancestors: Vec::new(),
        })
    }

    /// Pin the existing Desktop profile and its auth namespace without delete
    /// sharing. Accept legacy ACLs that grant access only to trusted accounts.
    pub fn open_auth(profile: &Path) -> io::Result<Self> {
        let (root, names) = split_path(profile)?;
        let mut ancestors = vec![open_root(&root, FILE_READ_ATTRIBUTES, SHARE_READ_WRITE)?];
        for name in names {
            let parent = ancestors.last().ok_or_else(invalid_path)?;
            ancestors.push(open_relative_with_sharing(
                parent,
                &name,
                Some(true),
                FILE_READ_ATTRIBUTES,
                FILE_OPEN,
                null_mut(),
                SHARE_READ_WRITE,
            )?);
        }
        for name in ["cloud", "auth"] {
            let parent = ancestors.last().ok_or_else(invalid_path)?;
            ancestors.push(private_open(
                parent,
                OsStr::new(name),
                true,
                0,
                FILE_OPEN_IF,
                true,
                SHARE_READ_WRITE,
            )?);
        }
        let file = ancestors.pop().ok_or_else(invalid_path)?;
        Ok(Self {
            file,
            profile_acl: true,
            _ancestors: ancestors,
        })
    }

    /// Open a private child relative to this directory rather than a display path.
    pub fn private_child(&self, name: &str) -> io::Result<Self> {
        let file = private_open(
            &self.file,
            OsStr::new(name),
            true,
            0,
            FILE_OPEN_IF,
            false,
            SHARE_READ_WRITE,
        )?;
        Ok(Self {
            file,
            profile_acl: false,
            _ancestors: Vec::new(),
        })
    }

    /// Open or create the stable owner file without allowing its name to be
    /// deleted while the lock owner holds the returned handle.
    pub fn owner_file(&self, name: &str) -> io::Result<File> {
        private_open(
            &self.file,
            OsStr::new(name),
            false,
            GENERIC_WRITE,
            FILE_OPEN_IF,
            self.profile_acl,
            SHARE_READ_WRITE,
        )
    }

    /// Open a private single-link file or create one without replacing a name.
    pub fn file(&self, name: &str, create: bool) -> io::Result<File> {
        let access = if create { GENERIC_WRITE } else { 0 };
        let disposition = if create { FILE_CREATE } else { FILE_OPEN };
        private_open(
            &self.file,
            OsStr::new(name),
            false,
            access,
            disposition,
            self.profile_acl,
            SHARE_ALL,
        )
    }

    /// Atomically publish a flushed file under this directory handle. The
    /// caller closes the writer first and holds the shared directory lock.
    /// Windows does not guarantee the new name survives power loss.
    pub fn replace(&self, from: &str, to: &str) -> io::Result<()> {
        match self.file(to, false) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.rename(from, to, false, true)
    }

    fn rename(&self, from: &str, to: &str, directory: bool, replace: bool) -> io::Result<()> {
        #[repr(C)]
        struct Rename {
            flags: FILE_RENAME_INFORMATION_0,
            parent: HANDLE,
            name_bytes: u32,
            name: [u16; 256],
        }
        const {
            assert!(offset_of!(Rename, name) == offset_of!(FILE_RENAME_INFORMATION, FileName));
        }

        let name = component(OsStr::new(to))?;
        let mut rename = Rename {
            flags: FILE_RENAME_INFORMATION_0 {
                Flags: u32::from(replace),
            },
            parent: self.file.as_raw_handle(),
            name_bytes: size_of_val(name.as_slice()) as u32,
            name: [0; 256],
        };
        rename.name[..name.len()].copy_from_slice(&name);
        let source = private_open(
            &self.file,
            OsStr::new(from),
            directory,
            DELETE,
            FILE_OPEN,
            self.profile_acl,
            SHARE_ALL,
        )?;
        let mut status = MaybeUninit::uninit();
        // The Win32 wrapper expands the relative name even when a directory
        // handle is present. Pass the name and pinned handle directly to NT.
        // SAFETY: Rename matches FILE_RENAME_INFORMATION. The buffer and both
        // handles stay live for the synchronous call.
        let result = unsafe {
            NtSetInformationFile(
                source.as_raw_handle(),
                status.as_mut_ptr(),
                (&raw const rename).cast(),
                size_of::<Rename>() as u32,
                FileRenameInformation,
            )
        };
        if result < 0 {
            return Err(io::Error::from_raw_os_error(
                unsafe { RtlNtStatusToDosError(result) } as i32,
            ));
        }
        Ok(())
    }

    /// Remove a private file without touching the contents of any linked file.
    pub fn remove_file(&self, name: &str) -> io::Result<()> {
        self.remove(name, false)
    }

    fn remove(&self, name: &str, directory: bool) -> io::Result<()> {
        let file = private_open(
            &self.file,
            OsStr::new(name),
            directory,
            DELETE,
            FILE_OPEN,
            self.profile_acl,
            SHARE_ALL,
        )?;
        let disposition = FILE_DISPOSITION_INFO { DeleteFile: true };
        // SAFETY: file owns the handle. The operation uses the checked object,
        // and the buffer matches FileDispositionInfo.
        if unsafe {
            SetFileInformationByHandle(
                file.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

fn private_open(
    parent: &File,
    name: &OsStr,
    directory: bool,
    extra_access: u32,
    disposition: u32,
    profile_acl: bool,
    sharing: u32,
) -> io::Result<File> {
    let name = component(name)?;
    let policy = security::PrivatePolicy::new(directory)?;
    let traverse = if directory { FILE_TRAVERSE } else { 0 };
    let access = GENERIC_READ | READ_CONTROL | extra_access | traverse;
    let file = open_relative_with_sharing(
        parent,
        &name,
        Some(directory),
        access,
        disposition,
        policy.descriptor(),
        sharing,
    )?;
    policy.verify(&file, profile_acl)?;
    Ok(file)
}
