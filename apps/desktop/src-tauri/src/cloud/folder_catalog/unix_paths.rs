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

pub(in crate::cloud) fn open_directory(path: &Path) -> io::Result<File> {
    open_path(path, libc::O_RDONLY | libc::O_DIRECTORY)
}

pub(in crate::cloud) fn open_file(path: &Path) -> io::Result<File> {
    open_path(path, libc::O_RDONLY)
}

fn open_path(path: &Path, flags: libc::c_int) -> io::Result<File> {
    #[cfg(target_os = "macos")]
    check_mount_boundary(path)?;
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

/// Use the kernel mount table before any path probe. `MNT_NOWAIT` does not
/// ask mounted file systems for current data. A custom mount can sit under
/// any local folder, not only under `/Volumes`.
#[cfg(target_os = "macos")]
pub(super) fn check_mount_boundary(path: &Path) -> io::Result<()> {
    use std::{cell::RefCell, mem::MaybeUninit};

    const MAX_MOUNTS: usize = 256;
    thread_local! {
        static MOUNTS: RefCell<Vec<MaybeUninit<libc::statfs>>> =
            RefCell::new(vec![MaybeUninit::uninit(); MAX_MOUNTS]);
    }
    MOUNTS.with_borrow_mut(|mounts| {
        let byte_len = (MAX_MOUNTS * size_of::<libc::statfs>()) as libc::c_int;
        // SAFETY: The buffer holds MAX_MOUNTS statfs records and the call
        // gets its exact size. The kernel writes only to this buffer.
        let count =
            unsafe { libc::getfsstat(mounts.as_mut_ptr().cast(), byte_len, libc::MNT_NOWAIT) };
        if count < 0 {
            return Err(io::Error::last_os_error());
        }
        if count as usize >= MAX_MOUNTS {
            return Err(io::Error::other(
                "Mount table exceeded the folder access limit",
            ));
        }
        let path = local_spelling(path);
        for mount in &mounts[..count as usize] {
            // SAFETY: getfsstat initialized every record in this slice.
            let mount = unsafe { mount.assume_init_ref() };
            let name = &mount.f_mntonname;
            // SAFETY: c_char and u8 both hold one byte. The slice covers the
            // same initialized array and lives no longer than that array.
            let name = unsafe { std::slice::from_raw_parts(name.as_ptr().cast(), name.len()) };
            let name = CStr::from_bytes_until_nul(name).map_err(io::Error::other)?;
            let name = Path::new(OsStr::from_bytes(name.to_bytes()));
            if crosses_mount(&path, name) {
                return Err(io::ErrorKind::InvalidInput.into());
            }
        }
        Ok(())
    })
}

#[cfg(target_os = "macos")]
fn local_spelling(path: &Path) -> PathBuf {
    let mut path = PathBuf::from(path.to_string_lossy().to_lowercase());
    if let Ok(suffix) = path.strip_prefix("/system/volumes/data") {
        // Finder uses the root spelling for locations on the Data volume.
        path = Path::new("/").join(suffix);
    }
    for alias in ["/var", "/tmp", "/etc"] {
        if let Ok(suffix) = path.strip_prefix(alias) {
            return Path::new("/private").join(&alias[1..]).join(suffix);
        }
    }
    path
}

#[cfg(target_os = "macos")]
fn crosses_mount(path: &Path, mount: &Path) -> bool {
    let mount = local_spelling(mount);
    if mount == Path::new("/") {
        return false;
    }
    if path.components().count() < mount.components().count() {
        return false;
    }
    path.components()
        .zip(mount.components())
        .all(|(part, root)| {
            let part = part.as_os_str().as_bytes();
            let root = root.as_os_str().as_bytes();
            // Treat a possible Unicode spelling of the mount as uncertain.
            part == root || !part.is_ascii() || !root.is_ascii()
        })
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
pub(in crate::cloud) fn opened_path(file: &File) -> io::Result<PathBuf> {
    fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd()))
}

#[cfg(target_os = "macos")]
pub(in crate::cloud) fn opened_path(file: &File) -> io::Result<PathBuf> {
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

    pub(super) fn next(&mut self) -> io::Result<Option<(PathBuf, u8)>> {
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
            return Ok(Some((
                PathBuf::from(OsStr::from_bytes(name.to_bytes())),
                entry.d_type,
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

#[cfg(all(test, target_os = "macos"))]
mod tests {
    use super::*;

    #[test]
    fn blocks_custom_mounts_before_probing_their_paths() {
        let crosses_mount = |path: &Path, mount| super::crosses_mount(&local_spelling(path), mount);
        let mount = Path::new("/System/Volumes/Data/Users/example/dev/shared");
        for path in [
            "/Users/example/dev/shared",
            "/users/EXAMPLE/dev/SHARED/repo",
            "/System/Volumes/Data/Users/example/dev/shared/repo/.git",
        ] {
            assert!(crosses_mount(Path::new(path), mount));
        }
        assert!(!crosses_mount(
            Path::new("/Users/example/dev/shared-other"),
            mount
        ));
        assert!(!crosses_mount(Path::new("/Users/example/dev"), mount));
        assert!(!crosses_mount(
            Path::new("/Users/example"),
            Path::new("/System/Volumes/Data")
        ));
        assert!(crosses_mount(
            Path::new("/var/synthetic/repo"),
            Path::new("/private/var/synthetic")
        ));
    }
}
