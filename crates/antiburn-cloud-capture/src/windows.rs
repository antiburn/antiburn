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
use std::mem::{MaybeUninit, size_of};
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, RawHandle},
};
use std::path::{Component, Path, PathBuf, Prefix};
use std::ptr::{null, null_mut};
use windows_sys::Wdk::{
    Foundation::OBJECT_ATTRIBUTES,
    Storage::FileSystem::{
        FILE_CREATE, FILE_DIRECTORY_FILE, FILE_NON_DIRECTORY_FILE, FILE_OPEN, FILE_OPEN_IF,
        FILE_OPEN_REPARSE_POINT, FILE_SYNCHRONOUS_IO_NONALERT, NtCreateFile,
    },
};
use windows_sys::Win32::{
    Foundation::{
        GENERIC_READ, GENERIC_WRITE, HANDLE, OBJ_CASE_INSENSITIVE, RtlNtStatusToDosError,
        UNICODE_STRING,
    },
    Storage::FileSystem::{
        DELETE, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, FILE_DISPOSITION_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_ID_INFO,
        FILE_READ_ATTRIBUTES, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_TYPE_DISK,
        FileDispositionInfo, FileIdInfo, GetDriveTypeW, GetFileInformationByHandleEx, GetFileType,
        GetFinalPathNameByHandleW, MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
        READ_CONTROL, SYNCHRONIZE, SetFileInformationByHandle, VOLUME_NAME_GUID,
    },
    System::WindowsProgramming::{DRIVE_FIXED, DRIVE_UNKNOWN},
};

const MAX_PATH_UNITS: usize = 32_767;
const MAX_COMPONENTS: usize = 128;
const SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;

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

fn split_path(path: &Path, local_only: bool) -> io::Result<(PathBuf, Vec<Vec<u16>>)> {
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
            PathBuf::from(format!(r"{}:\", char::from(drive)))
        }
        Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) if !local_only => {
            component(server)?;
            component(share)?;
            let mut root = OsString::from(r"\\?\UNC\");
            root.push(server);
            root.push(r"\");
            root.push(share);
            root.push(r"\");
            PathBuf::from(root)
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

fn open_root(root: &Path, local_only: bool) -> io::Result<File> {
    // SAFETY: the root is a terminated drive or UNC share.
    let drive_type = unsafe { GetDriveTypeW(wide(root).as_ptr()) };
    if (local_only && drive_type != DRIVE_FIXED) || drive_type == DRIVE_UNKNOWN {
        return Err(invalid_path());
    }
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .share_mode(SHARE_ALL)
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
    let byte_len = size_of_val(name) as u16;
    let name = UNICODE_STRING {
        Length: byte_len,
        MaximumLength: byte_len,
        Buffer: name.as_ptr().cast_mut(),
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
            SHARE_ALL,
            disposition,
            FILE_OPEN_REPARSE_POINT | FILE_SYNCHRONOUS_IO_NONALERT | kind,
            null(),
            0,
        )
    };
    if result < 0 {
        // SAFETY: converts the NT status returned by NtCreateFile.
        return Err(io::Error::from_raw_os_error(
            unsafe { RtlNtStatusToDosError(result) } as i32,
        ));
    }
    let file = unsafe { File::from_raw_handle(handle) };
    if let Some(directory) = directory {
        check_disk(&file, directory)?;
    }
    Ok(file)
}

fn walk_path(path: &Path, directory: bool, access: u32, local_only: bool) -> io::Result<File> {
    let (root, names) = split_path(path, local_only)?;
    let mut file = open_root(&root, local_only)?;
    if let Some((last, parents)) = names.split_last() {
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
        let file = OpenOptions::new()
            .access_mode(access)
            .share_mode(SHARE_ALL)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
            .open(root)?;
        check_disk(&file, true)?;
        Ok(file)
    } else {
        Err(invalid_path())
    }
}

/// Open an approved drive or UNC path for actual read access. Reject reparses
/// at every component. Reopening a path after this call requires fresh checks.
pub fn open_source(path: &Path, directory: bool) -> io::Result<File> {
    walk_path(path, directory, GENERIC_READ, false)
}

/// Compare volume and 128-bit file IDs from two open filesystem handles.
pub fn same_file(first: &File, second: &File) -> io::Result<bool> {
    Ok(file_identity(first.as_raw_handle())? == file_identity(second.as_raw_handle())?)
}

fn file_identity(handle: RawHandle) -> io::Result<(u64, [u8; 16])> {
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

/// Keep a private directory open for spool records or encrypted credentials.
/// Only fixed local drives are supported. Existing permissions are checked and
/// never rewritten. The caller owns the lock that serializes writers.
#[derive(Debug)]
pub struct PrivateDirectory(File);

impl PrivateDirectory {
    /// Create or admit a private child under an existing parent, without
    /// following reparses in the path. Create missing parents separately.
    pub fn open(path: &Path) -> io::Result<Self> {
        let parent = path.parent().ok_or_else(invalid_path)?;
        let name = path.file_name().ok_or_else(invalid_path)?;
        split_path(path, true)?;
        let parent = walk_path(parent, true, FILE_READ_ATTRIBUTES, true)?;
        Self::open_relative(&parent, name, true)
    }

    fn open_relative(parent: &File, name: &OsStr, create: bool) -> io::Result<Self> {
        let file = private_open(parent, name, true, 0, create)?;
        Ok(Self(file))
    }

    /// Open a private single-link file or create one without replacing a name.
    pub fn file(&self, name: &str, create: bool) -> io::Result<File> {
        let access = if create { GENERIC_WRITE } else { 0 };
        private_open(&self.0, OsStr::new(name), false, access, create)
    }

    /// Atomically publish a flushed file with a write-through rename. The
    /// caller closes the writer first and holds the shared directory lock.
    pub fn replace(&self, from: &str, to: &str) -> io::Result<()> {
        self.file(from, false)?;
        match self.file(to, false) {
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        self.rename(from, to, true)
    }

    fn rename(&self, from: &str, to: &str, replace: bool) -> io::Result<()> {
        component(OsStr::new(from))?;
        component(OsStr::new(to))?;
        let directory = final_path(self.0.as_raw_handle())?;
        let from = directory.join(from);
        let to = directory.join(to);
        let flags = MOVEFILE_WRITE_THROUGH
            | if replace {
                MOVEFILE_REPLACE_EXISTING
            } else {
                0
            };
        // SAFETY: both names are terminated and remain live for the call.
        if unsafe { MoveFileExW(wide(&from).as_ptr(), wide(&to).as_ptr(), flags) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }

    /// Remove a private file without touching the contents of any linked file.
    pub fn remove_file(&self, name: &str) -> io::Result<()> {
        self.remove(name, false)
    }

    fn remove(&self, name: &str, directory: bool) -> io::Result<()> {
        let file = private_open(&self.0, OsStr::new(name), directory, DELETE, false)?;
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

fn final_path(handle: HANDLE) -> io::Result<PathBuf> {
    let mut buffer = vec![0; MAX_PATH_UNITS];
    // SAFETY: the buffer is valid for the given number of UTF-16 units.
    let count = unsafe {
        GetFinalPathNameByHandleW(
            handle,
            buffer.as_mut_ptr(),
            buffer.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    if count == 0 {
        return Err(io::Error::last_os_error());
    }
    if count >= buffer.len() {
        return Err(invalid_path());
    }
    Ok(PathBuf::from(OsString::from_wide(&buffer[..count])))
}

fn private_open(
    parent: &File,
    name: &OsStr,
    directory: bool,
    extra_access: u32,
    create: bool,
) -> io::Result<File> {
    let name = component(name)?;
    let policy = security::PrivatePolicy::new(directory)?;
    let disposition = match (create, directory) {
        (true, true) => FILE_OPEN_IF,
        (true, false) => FILE_CREATE,
        _ => FILE_OPEN,
    };
    let access = GENERIC_READ | READ_CONTROL | extra_access;
    let file = open_relative(
        parent,
        &name,
        Some(directory),
        access,
        disposition,
        policy.descriptor(),
    )?;
    policy.verify(&file)?;
    Ok(file)
}
