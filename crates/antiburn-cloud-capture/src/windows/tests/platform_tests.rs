use super::*;
use crate::{EntryKind, Error, Limits, SourceDirectoryEntries, Spool, directory::Directory};
use std::{fs, io::Write, process::Command};

#[test]
fn accepts_drive_and_unc_paths_only_in_supported_namespaces() {
    for path in [
        r"C:\work\repo",
        r"\\?\C:\work\repo",
        r"\\server\share\work",
        r"\\?\UNC\server\share\work",
    ] {
        assert!(split_path(Path::new(path), false).is_ok(), "{path}");
    }
    for path in [
        r"C:work",
        r"C:\work\..\repo",
        r"C:\work\.\repo",
        r"C:\work\repo.",
        r"C:\work\file:alternate",
        r"C:\work\Lpt².config",
        r"\\.\C:\work\repo",
        r"\\?\GLOBALROOT\Device\HarddiskVolume1\work",
    ] {
        assert!(split_path(Path::new(path), false).is_err(), "{path}");
    }
    assert!(split_path(Path::new(r"\\server\share\work"), true).is_err());
}

#[test]
fn drive_aliases_open_the_same_object_and_replacement_changes_identity() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("transcript.jsonl");
    fs::write(&path, "{}\n").unwrap();
    let pinned = open_source(&path, false).unwrap();
    let verbatim = path.canonicalize().unwrap();
    assert!(same_file(&pinned, &open_source(&verbatim, false).unwrap()).unwrap());

    fs::rename(&path, temp.path().join("previous.jsonl")).unwrap();
    fs::write(&path, "{}\n").unwrap();
    assert!(!same_file(&pinned, &open_source(&path, false).unwrap()).unwrap());
}

#[test]
fn source_open_reports_acl_denial_and_recovers_after_access_returns() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("blocked.jsonl");
    fs::write(&file, "{}\n").unwrap();
    assert!(
        Command::new("icacls")
            .arg(&file)
            .args(["/deny", "*S-1-1-0:(RD)"])
            .output()
            .unwrap()
            .status
            .success()
    );
    let blocked = open_source(&file, false);
    assert!(
        Command::new("icacls")
            .arg(&file)
            .args(["/remove:d", "*S-1-1-0"])
            .output()
            .unwrap()
            .status
            .success()
    );
    assert_eq!(blocked.unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    assert!(open_source(&file, false).is_ok());
}

#[test]
fn junction_is_listed_as_other_and_cannot_redirect_admission() {
    use std::os::windows::process::CommandExt;

    let temp = tempfile::tempdir().unwrap();
    let target = temp.path().join("target");
    fs::create_dir(&target).unwrap();
    fs::write(target.join("transcript.jsonl"), "{}\n").unwrap();
    let junction = temp.path().join("junction");
    let output = Command::new("cmd.exe")
        .args(["/d", "/c"])
        .raw_arg(format!(
            "mklink /J \"{}\" \"{}\"",
            junction.display(),
            target.display()
        ))
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    assert!(open_source(&junction, true).is_err());
    assert!(open_source(&junction.join("transcript.jsonl"), false).is_err());
    assert!(PrivateDirectory::open(&junction.join("spool")).is_err());

    let mut entries = SourceDirectoryEntries::open(temp.path()).unwrap();
    let mut saw_junction = false;
    while let Some(entry) = entries.next_entry().unwrap() {
        if entry.name == "junction" {
            assert!(matches!(entry.kind, Ok(EntryKind::Other)));
            saw_junction = true;
        }
    }
    assert!(saw_junction);
}

#[test]
fn spool_rejects_inherited_acl_and_linked_content() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().join("spool");
    fs::create_dir(&root).unwrap();
    assert_eq!(
        PrivateDirectory::open(&root).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    fs::remove_dir(&root).unwrap();
    let private = PrivateDirectory::open(&root).unwrap();
    let mut file = private.file("record", true).unwrap();
    file.write_all(b"private bytes").unwrap();
    drop(file);
    fs::hard_link(root.join("record"), root.join("alias")).unwrap();
    assert_eq!(
        private.file("record", false).unwrap_err().kind(),
        io::ErrorKind::PermissionDenied
    );
    assert!(private.remove_file("record").is_err());
    assert_eq!(fs::read(root.join("alias")).unwrap(), b"private bytes");
}

#[test]
fn spool_excludes_a_second_executor_and_recovers_an_unpublished_marker() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("spool");
    let spool = Spool::open(&path, Limits::default()).unwrap();
    assert!(matches!(
        Spool::open(&path, Limits::default()),
        Err(Error::Busy)
    ));
    drop(spool);

    let root = Directory::open(&path).unwrap();
    root.create_dir(".new-interrupted").unwrap();
    let spool = Spool::open(&path, Limits::default()).unwrap();
    assert!(spool.entries().unwrap().is_empty());
    assert!(!path.join(".new-interrupted").exists());
}

#[test]
fn directory_publishes_and_reopens_flushed_records() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("spool");
    let root = Directory::open(&path).unwrap();
    let pending = root.create_dir(".new-id").unwrap();
    pending.save_record(b"first").unwrap();
    root.rename(".new-id", "id").unwrap();
    pending.save_record(b"replacement").unwrap();
    drop(pending);
    drop(root);
    let root = Directory::open(&path).unwrap();
    let published = root.open_dir("id").unwrap();
    assert_eq!(
        published.read_bounded("record.json", 128).unwrap(),
        b"replacement"
    );
}
