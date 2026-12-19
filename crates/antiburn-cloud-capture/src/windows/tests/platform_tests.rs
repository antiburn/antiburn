use super::*;
use crate::{EntryKind, Error, Limits, SourceDirectoryEntries, Spool, directory::Directory};
use std::{fs, io::Write, process::Command};

#[test]
fn accepts_fixed_drive_syntax_and_refuses_unc_namespaces() {
    for path in [r"C:\work\repo", r"\\?\C:\work\repo"] {
        assert!(split_path(Path::new(path)).is_ok(), "{path}");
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
        r"\\server\share\work",
        r"\\?\UNC\server\share\work",
    ] {
        assert!(split_path(Path::new(path)).is_err(), "{path}");
    }
}

#[test]
fn rejects_a_real_subst_drive_before_admitting_its_files() {
    use windows_sys::Win32::Storage::FileSystem::GetLogicalDrives;

    struct SubstDrive(String);
    impl Drop for SubstDrive {
        fn drop(&mut self) {
            let _ = Command::new("subst.exe").args([&self.0, "/D"]).output();
        }
    }

    let temp = tempfile::tempdir().unwrap();
    fs::write(temp.path().join("session.jsonl"), "{}\n").unwrap();
    let mask = unsafe { GetLogicalDrives() };
    assert_ne!(mask, 0);
    let letter = (b'D'..=b'Z')
        .rev()
        .find(|letter| mask & (1 << (*letter - b'A')) == 0)
        .unwrap();
    let name = format!("{}:", char::from(letter));
    let output = Command::new("subst.exe")
        .arg(&name)
        .arg(temp.path())
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
    let drive = SubstDrive(name);
    let alias = PathBuf::from(format!("{}\\session.jsonl", drive.0));
    assert!(alias.is_file());
    assert_eq!(
        open_source(&alias, false).unwrap_err().kind(),
        io::ErrorKind::InvalidInput
    );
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
fn named_root_verification_rejects_a_replacement_directory() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("spool");
    fs::create_dir(&path).unwrap();
    let pinned = Directory::source(&path).unwrap();
    let identity = pinned.physical_identity().unwrap();
    pinned.verify_path(&path).unwrap();
    assert_eq!(
        identity,
        Directory::source(&path)
            .unwrap()
            .physical_identity()
            .unwrap()
    );

    fs::rename(&path, temp.path().join("original")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(matches!(
        pinned.verify_path(&path),
        Err(Error::SourceChanged)
    ));
    assert_ne!(
        identity,
        Directory::source(&path)
            .unwrap()
            .physical_identity()
            .unwrap()
    );
    assert_eq!(identity, pinned.physical_identity().unwrap());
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
fn private_directory_enumeration_uses_independent_pinned_cursors() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("spool");
    let root = Directory::open(&path).unwrap();
    // Force more than one batch so two cursors cannot share a scan position.
    let suffix = "x".repeat(160);
    let expected: Vec<_> = (0..64)
        .map(|index| format!("record-{index:03}-{suffix}"))
        .collect();
    for name in &expected {
        root.file(name, true).unwrap();
    }
    fs::rename(&path, temp.path().join("original")).unwrap();
    fs::create_dir(&path).unwrap();
    fs::write(path.join("replacement"), "").unwrap();

    let mut first = root.entries().unwrap();
    let mut second = root.entries().unwrap();
    let mut names = Vec::new();
    for _ in &expected {
        let name = first.next_entry().unwrap().unwrap().name;
        assert_eq!(name, second.next_entry().unwrap().unwrap().name);
        names.push(name);
    }
    names.sort();
    assert_eq!(
        names,
        expected.into_iter().map(OsString::from).collect::<Vec<_>>()
    );
    assert!(first.next_entry().unwrap().is_none());
    assert!(second.next_entry().unwrap().is_none());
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

#[test]
fn private_rename_stays_in_the_open_directory_after_path_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("spool");
    let original = temp.path().join("original");
    let directory = PrivateDirectory::open(&path).unwrap();
    let mut file = directory.file("record.next", true).unwrap();
    file.write_all(b"first directory").unwrap();
    file.sync_all().unwrap();
    drop(file);
    fs::rename(&path, &original).unwrap();
    fs::create_dir(&path).unwrap();
    directory.replace("record.next", "record.json").unwrap();
    assert_eq!(
        fs::read(original.join("record.json")).unwrap(),
        b"first directory"
    );
    assert!(!path.join("record.json").exists());
}

#[test]
fn auth_owner_and_parents_cannot_be_renamed_and_linked_state_is_rejected() {
    let temp = tempfile::tempdir().unwrap();
    let directory = PrivateDirectory::open_auth(temp.path()).unwrap();
    let owner = directory.owner_file("owner.lock").unwrap();
    let auth = temp.path().join("cloud/auth");
    assert!(fs::rename(auth.join("owner.lock"), auth.join("old.lock")).is_err());
    assert!(fs::rename(&auth, temp.path().join("moved")).is_err());
    assert!(fs::rename(temp.path().join("cloud"), temp.path().join("moved")).is_err());
    directory.file("state.json", true).unwrap();
    fs::hard_link(auth.join("state.json"), auth.join("alias")).unwrap();
    assert!(directory.file("state.json", false).is_err());
    drop(owner);
}

#[test]
fn desktop_queue_rejects_shared_profiles_databases_and_sidecars() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("private");
    PrivateDirectory::open(&parent).unwrap();
    for target in [
        "",
        "antiburn.sqlite3",
        "antiburn.sqlite3-wal",
        "antiburn.sqlite3-shm",
        "antiburn.sqlite3-journal",
    ] {
        let profile = tempfile::tempdir_in(&parent).unwrap();
        let database = profile.path().join("antiburn.sqlite3");
        fs::write(&database, []).unwrap();
        let shared = if target.is_empty() {
            profile.path().to_owned()
        } else {
            let path = profile.path().join(target);
            fs::write(&path, []).unwrap();
            path
        };
        QueueDatabaseAccess::pin_desktop(&database).unwrap();
        assert!(
            Command::new("icacls")
                .arg(&shared)
                .args(["/grant", "*S-1-1-0:(R)"])
                .output()
                .unwrap()
                .status
                .success()
        );
        let result = QueueDatabaseAccess::pin_desktop(&database);
        assert!(
            matches!(result, Err(error) if error.kind() == io::ErrorKind::PermissionDenied),
            "{target}"
        );
    }
}

#[test]
fn queue_sidecar_open_retries_pending_deletion() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("queue");
    let directory = PrivateDirectory::open(&path).unwrap();
    let name = "cloud.sqlite-wal";
    directory.file(name, true).unwrap();
    let sidecar = private_open(
        &directory.file,
        OsStr::new(name),
        false,
        DELETE,
        FILE_OPEN,
        true,
        SHARE_ALL,
    )
    .unwrap();
    let disposition = FILE_DISPOSITION_INFO {
        DeleteFile: u8::from(true),
    };
    // SAFETY: the sidecar handle and disposition buffer stay live for the call.
    assert_ne!(
        unsafe {
            SetFileInformationByHandle(
                sidecar.as_raw_handle(),
                FileDispositionInfo,
                (&raw const disposition).cast(),
                size_of::<FILE_DISPOSITION_INFO>() as u32,
            )
        },
        0,
        "{}",
        io::Error::last_os_error()
    );
    let mut sidecar = Some(sidecar);
    retry_queue_sidecar_open(|| {
        let opened = private_open(
            &directory.file,
            OsStr::new(name),
            false,
            0,
            FILE_OPEN,
            true,
            SHARE_ALL,
        );
        if let Some(sidecar) = sidecar.take() {
            assert_eq!(
                opened.as_ref().unwrap_err().raw_os_error(),
                Some(ERROR_DELETE_PENDING as i32)
            );
            drop(sidecar);
        }
        opened
    })
    .unwrap();
    assert!(!path.join(name).exists());
}
