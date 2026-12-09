#![cfg(target_os = "macos")]

use std::fs;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::Path;

use antiburn_cli_runtime::{append_path_config, read_shell_profile};

const BLOCK: &str = "\nexport PATH=\"$HOME/.local/bin:$PATH\"\n";

fn acl(path: &Path, operation: &str, entry: &str) {
    let status = std::process::Command::new("/bin/chmod")
        .arg(operation)
        .arg(entry)
        .arg(path)
        .status()
        .unwrap();
    assert!(
        status.success(),
        "Could not prepare a synthetic ACL fixture"
    );
}

/// Make a private directory that acts as a home directory, with a startup file.
fn home_with_profile() -> (tempfile::TempDir, std::path::PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap().join("home");
    fs::DirBuilder::new().mode(0o700).create(&home).unwrap();
    let profile = home.join(".zshenv");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&profile)
        .unwrap();
    fs::write(&profile, "export EDITOR=vi\n").unwrap();
    (temp, profile)
}

#[test]
fn reads_and_repairs_a_startup_file_in_a_home_with_the_default_deny_delete_acl() {
    let (_temp, profile) = home_with_profile();
    let home = profile.parent().unwrap();
    let entry = "everyone deny delete";
    acl(home, "+a", entry);

    let read = read_shell_profile(&profile);
    let repaired = append_path_config(&profile, BLOCK);
    acl(home, "-a", entry);

    assert_eq!(read.unwrap(), "export EDITOR=vi\n");
    repaired.unwrap();
    assert!(fs::read_to_string(&profile).unwrap().ends_with(BLOCK));
}

#[test]
fn refuses_a_startup_file_in_a_home_that_grants_writes_to_other_users() {
    let (_temp, profile) = home_with_profile();
    let home = profile.parent().unwrap();
    let entry = "everyone allow add_file,delete_child";
    acl(home, "+a", entry);

    let read = read_shell_profile(&profile);
    let repaired = append_path_config(&profile, BLOCK);
    acl(home, "-a", entry);

    assert!(read.is_err());
    assert!(repaired.is_err());
    assert_eq!(fs::read_to_string(&profile).unwrap(), "export EDITOR=vi\n");
}
