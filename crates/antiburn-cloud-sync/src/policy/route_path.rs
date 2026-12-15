use std::path::Path;

/// Accept ordinary and verbatim local drive paths using the same spelling
/// rules as folder routing. The caller must still verify directory identity.
#[cfg(windows)]
pub fn valid_windows_route_path(path: &Path) -> bool {
    windows_drive_path(path.as_os_str().as_encoded_bytes()).is_some()
}

/// Compare route path names without opening either directory. On Windows, an
/// ordinary drive path can match its verbatim spelling. Only the drive letter
/// ignores case. This does not replace directory identity and reparse checks.
pub fn route_paths_equal(left: &Path, right: &Path) -> bool {
    #[cfg(not(windows))]
    {
        left == right
    }
    #[cfg(windows)]
    {
        let Some((left_drive, left_names)) =
            windows_drive_path(left.as_os_str().as_encoded_bytes())
        else {
            return false;
        };
        let Some((right_drive, right_names)) =
            windows_drive_path(right.as_os_str().as_encoded_bytes())
        else {
            return false;
        };
        left_drive == right_drive && left_names.eq(right_names)
    }
}

/// Check if a route path names the folder or a descendant. Compare path
/// components, with the same spelling rules as [`route_paths_equal`].
pub fn route_path_is_under(path: &Path, folder: &Path) -> bool {
    #[cfg(not(windows))]
    {
        path.starts_with(folder)
    }
    #[cfg(windows)]
    {
        let Some((drive, mut names)) = windows_drive_path(path.as_os_str().as_encoded_bytes())
        else {
            return false;
        };
        let Some((folder_drive, mut folder_names)) =
            windows_drive_path(folder.as_os_str().as_encoded_bytes())
        else {
            return false;
        };
        drive == folder_drive && folder_names.all(|name| names.next() == Some(name))
    }
}

/// Treat possible aliases as matches when checking a restriction. Use this
/// comparison only to deny a route. A path alone cannot prove that two
/// case variants differ on disk.
#[cfg(windows)]
pub(super) fn windows_path_may_be_under(path: &Path, folder: &Path) -> bool {
    let Some((drive, mut names)) = windows_drive_path(path.as_os_str().as_encoded_bytes()) else {
        return false;
    };
    let folder = folder.as_os_str().as_encoded_bytes();
    // Saved exclusions can omit the trailing separator of a drive root.
    if let [folder_drive, b':'] = folder {
        return drive == folder_drive.to_ascii_uppercase();
    }
    let Some((folder_drive, mut folder_names)) = windows_drive_path(folder) else {
        return false;
    };
    drive == folder_drive
        && folder_names.all(|name| {
            names.next().is_some_and(|part| {
                // ASCII comparison cannot rule out a Windows Unicode alias.
                part.eq_ignore_ascii_case(name) || !part.is_ascii() || !name.is_ascii()
            })
        })
}

/// Read a drive path at ASCII separators. This keeps the original encoded name
/// bytes and rejects DOS devices, Win32 trimming, and dot resolution.
#[cfg(any(windows, test))]
fn windows_drive_path(path: &[u8]) -> Option<(u8, impl Iterator<Item = &[u8]>)> {
    let verbatim = path.strip_prefix(br"\\?\");
    let [drive, b':', root, tail @ ..] = verbatim.unwrap_or(path) else {
        return None;
    };
    if !drive.is_ascii_alphabetic()
        || !matches!(root, b'\\' | b'/')
        || (verbatim.is_some() && (*root != b'\\' || tail.contains(&b'/')))
    {
        return None;
    }
    let names = tail
        .split(|byte| matches!(byte, b'\\' | b'/'))
        .filter(|_| !tail.is_empty());
    if !names.clone().all(|name| {
        !matches!(name.last(), None | Some(b'.' | b' '))
            && !name.iter().any(|&byte| {
                byte < 32 || matches!(byte, b'"' | b'*' | b':' | b'<' | b'>' | b'?' | b'|')
            })
            && !dos_device_name(name)
    }) {
        return None;
    }
    Some((drive.to_ascii_uppercase(), names))
}

/// DOS device aliases ignore case even when the directory does not.
#[cfg(any(windows, test))]
fn dos_device_name(name: &[u8]) -> bool {
    let base = name
        .split(|&byte| byte == b'.')
        .next()
        .unwrap_or(name)
        .trim_ascii_end();
    [
        b"CON".as_slice(),
        b"CONIN$",
        b"CONOUT$",
        b"PRN",
        b"AUX",
        b"NUL",
    ]
    .iter()
    .any(|device| base.eq_ignore_ascii_case(device))
        || base.split_at_checked(3).is_some_and(|(prefix, suffix)| {
            (prefix.eq_ignore_ascii_case(b"COM") || prefix.eq_ignore_ascii_case(b"LPT"))
                && matches!(
                    suffix,
                    [b'1'..=b'9'] | b"\xc2\xb9" | b"\xc2\xb2" | b"\xc2\xb3"
                )
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_drive_paths_preserve_the_exact_names() {
        let path = |bytes| {
            let (drive, names) = windows_drive_path(bytes).unwrap();
            (drive, names.collect::<Vec<_>>())
        };
        assert_eq!(path(br"C:\repo\src"), path(br"\\?\C:\repo\src"));
        assert_eq!(path(br"C:/repo/src"), path(br"\\?\C:\repo\src"));
        assert_ne!(path(br"C:\Repo\src"), path(br"\\?\C:\repo\src"));
        assert_eq!(path(br"c:\repo\src"), path(br"\\?\C:\repo\src"));
        for path in [
            &br"\\server\share"[..],
            br"\\?\UNC\server\share",
            br"\\.\C:\repo",
            br"C:repo",
            br"C:\repo\..\other",
            br"C:\repo\.\src",
            br"C:\repo.",
            br"C:\repo ",
            br"\\?\C:/repo",
            br"C:\repo:other",
            br"C:\nul.txt",
            br"\\?\C:\Con .txt",
            b"C:\\lpt\xc2\xb2",
        ] {
            assert!(windows_drive_path(path).is_none(), "{path:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn windows_route_ancestry_accepts_only_matching_components() {
        let path = Path::new(r"c:\repo\src");
        assert!(route_paths_equal(path, Path::new(r"\\?\C:\repo\src")));
        assert!(route_path_is_under(path, Path::new(r"\\?\C:\repo")));
        assert!(route_path_is_under(path, Path::new(r"\\?\C:\")));
        assert!(!route_path_is_under(path, Path::new(r"\\?\C:\Repo")));
        assert!(!route_path_is_under(path, Path::new(r"\\?\C:\rep")));
        assert!(!route_path_is_under(path, Path::new(r"\\?\D:\repo")));
        assert!(windows_path_may_be_under(path, Path::new(r"\\?\C:\Repo")));
        assert!(windows_path_may_be_under(path, Path::new(r"C:")));
        assert!(!windows_path_may_be_under(path, Path::new(r"\\?\C:\rep")));
        assert!(!windows_path_may_be_under(path, Path::new(r"D:")));
    }
}
