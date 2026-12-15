//! Bind checkout paths to local disk handles without following reparse points.

use super::verify::invalid_checkout;
use antiburn_cloud_capture::windows::{open_source, queue_file_identity};
use antiburn_cloud_sync::policy::route_paths_equal;
use std::{fs::File, io, os::windows::io::AsRawHandle, path::Path};
use windows_sys::Win32::Storage::FileSystem::GetFinalPathNameByHandleW;

/// Reject short names and other aliases before reading any bytes. The folder
/// policy and exclusions apply to the name that we checked.
fn open_checked(path: &Path, directory: bool) -> io::Result<File> {
    let file = open_source(path, directory)?;
    let mut name = [0u16; 4096 + 5];
    // SAFETY: The handle stays open and the buffer length counts UTF-16 units.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            name.as_mut_ptr(),
            name.len() as u32,
            0,
        )
    } as usize;
    if len == 0 || len >= name.len() {
        return Err(invalid_checkout());
    }
    let opened = String::from_utf16(&name[..len]).map_err(|_| invalid_checkout())?;
    if !route_paths_equal(path, Path::new(&opened)) {
        return Err(invalid_checkout());
    }
    Ok(file)
}

pub(super) fn directory_identity(path: &Path) -> io::Result<(u64, u64)> {
    queue_file_identity(&open_checked(path, true)?)
}

pub(super) fn open_file(path: &Path) -> io::Result<File> {
    open_checked(path, false)
}
