use std::fs::{self, OpenOptions};
use std::io::{Read, Write};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::Path;

use anyhow::{Context, Result, ensure};

use crate::lifecycle::{safe_dir, validate_directory_ancestors, validate_owned_file};

const MAX_PROFILE_BYTES: u64 = 1024 * 1024;

/// Read only a regular, user-owned startup file. Reject unsafe directories and
/// links. A missing startup file contributes no shell settings.
pub fn read_shell_profile(path: &Path) -> Result<String> {
    let directory = path
        .parent()
        .context("Shell startup file has no directory")?;
    match fs::symlink_metadata(path) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(String::new()),
        Err(error) => return Err(error.into()),
    }
    check_profile_dir(directory, false)?;
    validate_owned_file(path)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let file = options.open(path)?;
    let opened = file.metadata()?;
    let current = fs::symlink_metadata(path)?;
    ensure!(
        opened.is_file()
            && opened.nlink() == 1
            && current.dev() == opened.dev()
            && current.ino() == opened.ino(),
        "Shell startup file changed while reading it"
    );
    let mut text = String::new();
    file.take(MAX_PROFILE_BYTES + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= MAX_PROFILE_BYTES,
        "Shell startup file exceeds its size limit"
    );
    Ok(text)
}

/// Check the directory that holds a startup file. This directory is usually the
/// home directory, and macOS gives each home directory a default
/// `everyone deny delete` ACL. Thus, apply the ancestor rules: they permit
/// deny-only ACLs and refuse write rights for other users. When `create` is
/// true, create a missing directory with owner-only permissions first.
fn check_profile_dir(directory: &Path, create: bool) -> Result<()> {
    if create && !directory.try_exists()? {
        safe_dir(directory, true)?;
    }
    validate_directory_ancestors(directory)
}

/// Append the fixed PATH block once. Keep the startup file's existing bytes and
/// permissions. Refuse redirected paths, changed files, and concurrent repairs.
pub fn append_path_config(path: &Path, block: &str) -> Result<()> {
    let directory = path
        .parent()
        .context("Shell startup file has no directory")?;
    ensure!(!block.is_empty(), "Shell PATH block is empty");
    ensure!(
        !path
            .components()
            .any(|part| part == std::path::Component::ParentDir),
        "Shell startup file path contains parent traversal"
    );
    check_profile_dir(directory, true)?;
    let mut options = OpenOptions::new();
    options
        .read(true)
        .append(true)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    let mut file = match fs::symlink_metadata(path) {
        Ok(_) => {
            validate_owned_file(path)?;
            options.open(path)?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            options.create_new(true).open(path)?
        }
        Err(error) => return Err(error.into()),
    };
    file.try_lock()
        .context("Shell startup file is busy; try CLI Repair again")?;
    check_profile_dir(directory, false)?;
    validate_owned_file(path)?;
    let current = fs::symlink_metadata(path)?;
    let opened = file.metadata()?;
    ensure!(
        current.dev() == opened.dev() && current.ino() == opened.ino() && opened.nlink() == 1,
        "Shell startup file changed during CLI Repair"
    );
    let mut bytes = Vec::new();
    (&mut file)
        .take(MAX_PROFILE_BYTES + 1)
        .read_to_end(&mut bytes)?;
    ensure!(
        bytes.len() as u64 <= MAX_PROFILE_BYTES,
        "Shell startup file exceeds its size limit"
    );
    if !bytes
        .windows(block.len())
        .any(|window| window == block.as_bytes())
    {
        file.write_all(block.as_bytes())?;
        file.sync_all()?;
    }
    Ok(())
}
