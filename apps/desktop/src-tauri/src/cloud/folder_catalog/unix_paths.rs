use std::{
    ffi::{CStr, CString, OsStr},
    fs::{self, File},
    io,
    os::{
        fd::{AsRawFd, FromRawFd, IntoRawFd},
        unix::ffi::OsStrExt,
    },
    path::{Component, Path, PathBuf},
    ptr::NonNull,
};

const OPEN_FLAGS: libc::c_int = libc::O_CLOEXEC | libc::O_NOFOLLOW | libc::O_NONBLOCK;
#[cfg(target_os = "linux")]
const DIR_SEARCH: libc::c_int = libc::O_PATH | libc::O_DIRECTORY;
#[cfg(target_os = "macos")]
const DIR_SEARCH: libc::c_int = libc::O_SEARCH;

pub(super) fn open_directory(path: &Path) -> io::Result<File> {
    open_path(path, libc::O_RDONLY | libc::O_DIRECTORY)
}

pub(super) fn open_file(path: &Path) -> io::Result<File> {
    open_path(path, libc::O_RDONLY)
}

fn open_path(path: &Path, flags: libc::c_int) -> io::Result<File> {
    let path = expand_system_alias(path)?;
    let mut parts = path.components();
    if parts.next() != Some(Component::RootDir) {
        return Err(io::ErrorKind::InvalidInput.into());
    }
    let mut parts = parts.peekable();
    let mut directory = File::open("/")?;
    while let Some(part) = parts.next() {
        let Component::Normal(name) = part else {
            return Err(io::ErrorKind::InvalidInput.into());
        };
        let flags = if parts.peek().is_none() {
            flags
        } else {
            DIR_SEARCH
        };
        let name = c_name(name)?;
        // SAFETY: The parent stays open and name is a NUL-terminated component.
        let fd = unsafe { libc::openat(directory.as_raw_fd(), name.as_ptr(), flags | OPEN_FLAGS) };
        if fd < 0 {
            let error = io::Error::last_os_error();
            // Linux can report a symlink as ENOTDIR when O_DIRECTORY is set.
            if error.kind() == io::ErrorKind::NotADirectory
                && matches!(stat_entry(directory.as_raw_fd(), &name), Ok(libc::S_IFLNK))
            {
                return Err(io::Error::from_raw_os_error(libc::ELOOP));
            }
            return Err(error);
        }
        // SAFETY: A successful open returns a new descriptor that File owns.
        directory = unsafe { File::from_raw_fd(fd) };
        if parts.peek().is_some() && !directory.metadata()?.is_dir() {
            return Err(io::ErrorKind::NotADirectory.into());
        }
    }
    Ok(directory)
}

fn expand_system_alias(path: &Path) -> io::Result<PathBuf> {
    if cfg!(target_os = "macos") {
        for alias in ["/var", "/tmp", "/etc"] {
            if let Ok(suffix) = path.strip_prefix(alias) {
                let expected = Path::new("/private").join(alias.trim_start_matches('/'));
                if Path::new("/").join(fs::read_link(alias)?) != expected {
                    return Err(io::ErrorKind::InvalidInput.into());
                }
                return Ok(expected.join(suffix));
            }
        }
    }
    Ok(path.to_owned())
}

fn c_name(name: &OsStr) -> io::Result<CString> {
    CString::new(name.as_bytes()).map_err(|_| io::ErrorKind::InvalidInput.into())
}

#[cfg(target_os = "linux")]
pub(super) fn opened_path(file: &File) -> io::Result<PathBuf> {
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(target_os = "macos")]
pub(super) fn opened_path(file: &File) -> io::Result<PathBuf> {
    let mut path = [0; libc::MAXPATHLEN as usize];
    // SAFETY: F_GETPATH writes at most MAXPATHLEN bytes to this buffer.
    if unsafe { libc::fcntl(file.as_raw_fd(), libc::F_GETPATH, path.as_mut_ptr()) } != 0 {
        return Err(io::Error::last_os_error());
    }
    let path = CStr::from_bytes_until_nul(&path).map_err(|_| io::ErrorKind::InvalidData)?;
    Ok(Path::new(OsStr::from_bytes(path.to_bytes())).to_owned())
}

pub(super) fn entry_mode(directory: &File, name: &OsStr) -> io::Result<libc::mode_t> {
    stat_entry(directory.as_raw_fd(), &c_name(name)?)
}

fn stat_entry(fd: libc::c_int, name: &CStr) -> io::Result<libc::mode_t> {
    let mut stat = std::mem::MaybeUninit::<libc::stat>::uninit();
    // SAFETY: The descriptor and name stay valid. On success, stat is initialized.
    if unsafe {
        libc::fstatat(
            fd,
            name.as_ptr(),
            stat.as_mut_ptr(),
            libc::AT_SYMLINK_NOFOLLOW,
        )
    } != 0
    {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: fstatat succeeded and initialized the result.
    Ok(unsafe { stat.assume_init() }.st_mode & libc::S_IFMT)
}

/// Own the directory stream on one worker at a time, across catalog turns.
pub(super) struct DirectoryStream(NonNull<libc::DIR>);

// SAFETY: The stream has one owner, and iteration requires exclusive access.
unsafe impl Send for DirectoryStream {}

impl DirectoryStream {
    pub(super) fn open(file: File) -> io::Result<Self> {
        // SAFETY: The descriptor stays open until fdopendir transfers its ownership.
        let stream = unsafe { libc::fdopendir(file.as_raw_fd()) };
        let stream = NonNull::new(stream).ok_or_else(io::Error::last_os_error)?;
        let _ = file.into_raw_fd();
        Ok(Self(stream))
    }

    pub(super) fn next(&mut self) -> io::Result<Option<(PathBuf, libc::mode_t)>> {
        loop {
            // SAFETY: The thread owns errno and this directory stream.
            unsafe { *errno() = 0 };
            // SAFETY: The stream is open and exclusively borrowed.
            let entry = unsafe { libc::readdir(self.0.as_ptr()) };
            let Some(entry) = NonNull::new(entry) else {
                // SAFETY: This is the current thread's errno.
                let last = unsafe { *errno() };
                return if last == 0 {
                    Ok(None)
                } else {
                    Err(io::Error::from_raw_os_error(last))
                };
            };
            // SAFETY: readdir keeps the entry valid until its next call.
            let entry = unsafe { entry.as_ref() };
            // SAFETY: readdir returns a NUL-terminated name.
            let name = unsafe { CStr::from_ptr(entry.d_name.as_ptr()) };
            if matches!(name.to_bytes(), b"." | b"..") {
                continue;
            }
            let kind = match entry.d_type {
                libc::DT_DIR => libc::S_IFDIR,
                libc::DT_REG => libc::S_IFREG,
                libc::DT_LNK => libc::S_IFLNK,
                libc::DT_UNKNOWN => {
                    // SAFETY: The stream owns an open directory descriptor.
                    let fd = unsafe { libc::dirfd(self.0.as_ptr()) };
                    match stat_entry(fd, name) {
                        Ok(mode) => mode,
                        // Count this visit, but ignore an entry that disappeared.
                        Err(error) if error.kind() == io::ErrorKind::NotFound => 0,
                        Err(error) => return Err(error),
                    }
                }
                _ => 0,
            };
            return Ok(Some((
                PathBuf::from(OsStr::from_bytes(name.to_bytes())),
                kind,
            )));
        }
    }
}

impl Drop for DirectoryStream {
    fn drop(&mut self) {
        // SAFETY: This stream owns the descriptor and closes it once.
        unsafe { libc::closedir(self.0.as_ptr()) };
    }
}

#[cfg(target_os = "linux")]
use libc::__errno_location as errno;
#[cfg(target_os = "macos")]
use libc::__error as errno;
