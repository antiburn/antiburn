//! Stable local volume evidence for provider stores.

use std::path::Path;

/// Run on a blocking worker. Missing evidence cannot prove a volume match.
pub(super) fn volume_key(path: &Path) -> Option<String> {
    // A sandbox can hide the device links on a later launch. Prefer the ID
    // from the mount itself so link visibility cannot change a saved scope.
    #[cfg(target_os = "linux")]
    if let Some(id) = filesystem_id(path) {
        return Some(id);
    }
    volume_id(path).and_then(|id| normalize_id(&id))
}

/// Containers can expose a filesystem ID without a block device link.
#[cfg(target_os = "linux")]
fn filesystem_id(path: &Path) -> Option<String> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut stats = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: statfs initializes the structure on success. Linux fsid_t
    // contains two 32-bit integers. libc keeps those fields private.
    let id = unsafe {
        if libc::statfs(path.as_ptr(), stats.as_mut_ptr()) != 0 {
            return None;
        }
        std::mem::transmute::<libc::fsid_t, [u8; 8]>(stats.assume_init().f_fsid)
    };
    (id != [0; 8]).then(|| format!("fsid-{:016x}", u64::from_le_bytes(id)))
}

fn normalize_id(id: &str) -> Option<String> {
    // Linux also exposes FAT, exFAT and NTFS serial numbers as filesystem UUIDs.
    let groups: &[usize] = match id.len() {
        36 => &[8, 4, 4, 4, 12],
        #[cfg(target_os = "linux")]
        9 => &[4, 4],
        #[cfg(target_os = "linux")]
        16 => &[16],
        _ => return None,
    };
    if !id.split('-').map(str::len).eq(groups.iter().copied())
        || !id.bytes().all(|b| b == b'-' || b.is_ascii_hexdigit())
        || !id.bytes().any(|b| b != b'-' && b != b'0')
    {
        return None;
    }
    Some(id.to_ascii_lowercase())
}

#[cfg(target_os = "macos")]
fn volume_id(path: &Path) -> Option<String> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};

    let path = CString::new(path.as_os_str().as_bytes()).ok()?;
    let mut mount = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: The path is terminated. Only a successful call initializes mount.
    if unsafe { libc::statfs(path.as_ptr(), mount.as_mut_ptr()) } != 0
        || unsafe { mount.assume_init() }.f_flags & libc::MNT_LOCAL as u32 == 0
    {
        return None;
    }

    #[repr(C)]
    struct VolumeAttributes {
        length: u32,
        uuid: [u8; 16],
    }
    let mut request = libc::attrlist {
        bitmapcount: libc::ATTR_BIT_MAP_COUNT,
        reserved: 0,
        commonattr: 0,
        volattr: libc::ATTR_VOL_INFO | libc::ATTR_VOL_UUID,
        dirattr: 0,
        fileattr: 0,
        forkattr: 0,
    };
    let mut result = VolumeAttributes {
        length: 0,
        uuid: [0; 16],
    };
    let size = size_of::<VolumeAttributes>();
    // SAFETY: Both buffers live through the call. ATTR_VOL_INFO adds no bytes.
    let status = unsafe {
        libc::getattrlist(
            path.as_ptr(),
            (&raw mut request).cast(),
            (&raw mut result).cast(),
            size,
            0,
        )
    };
    if status != 0 || result.length as usize != size {
        return None;
    }
    let hex = format!("{:032x}", u128::from_be_bytes(result.uuid));
    Some(format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    ))
}

#[cfg(windows)]
fn volume_id(path: &Path) -> Option<String> {
    use std::os::windows::{fs::OpenOptionsExt, io::AsRawHandle};
    use windows_sys::Win32::Storage::FileSystem::{
        FILE_FLAG_BACKUP_SEMANTICS, GetFinalPathNameByHandleW, VOLUME_NAME_GUID,
    };

    // Resolve junctions and mounted folders through the open file or directory.
    let file = std::fs::OpenOptions::new()
        .access_mode(0)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
        .open(path)
        .ok()?;
    let mut name = vec![0u16; 32768];
    // SAFETY: The handle stays open and the buffer length counts UTF-16 units.
    let len = unsafe {
        GetFinalPathNameByHandleW(
            file.as_raw_handle(),
            name.as_mut_ptr(),
            name.len() as u32,
            VOLUME_NAME_GUID,
        )
    } as usize;
    // The rest of the path can contain unpaired surrogates.
    const ROOT_LEN: usize = r"\\?\Volume{00000000-0000-0000-0000-000000000000}\".len();
    let prefix = String::from_utf16(name.get(..len)?.get(..ROOT_LEN)?).ok()?;
    Some(
        prefix
            .strip_prefix(r"\\?\Volume{")?
            .strip_suffix(r"}\")?
            .to_owned(),
    )
}

#[cfg(target_os = "linux")]
fn volume_id(path: &Path) -> Option<String> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};

    // Use the live device number only to locate the matching block device.
    let device = path.metadata().ok()?.dev();
    for entry in std::fs::read_dir("/dev/disk/by-uuid").ok()? {
        let entry = entry.ok()?;
        let Ok(target) = entry.path().metadata() else {
            continue;
        };
        if target.file_type().is_block_device() && target.rdev() == device {
            return entry.file_name().into_string().ok();
        }
    }
    None
}

#[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
fn volume_id(_: &Path) -> Option<String> {
    None
}

#[cfg(test)]
#[path = "tests/store_identity_tests.rs"]
mod tests;
