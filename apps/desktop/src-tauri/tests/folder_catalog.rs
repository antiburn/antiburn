#![cfg(feature = "cloud")]

use std::{
    collections::{BTreeMap, HashSet},
    fs,
    path::{Path, PathBuf},
};

use antiburn_desktop::folder_catalog::{
    CatalogStatus, Folder, FolderAccess, FolderCatalog, FolderId, FolderRoots, WorktreeCount,
};

fn temporary_home() -> (tempfile::TempDir, PathBuf) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    (temp, home)
}

fn roots(home: &Path) -> FolderRoots {
    FolderRoots {
        home: Some(home.to_path_buf()),
        ..FolderRoots::default()
    }
}

async fn finish(catalog: &mut FolderCatalog) -> (BTreeMap<FolderId, Folder>, CatalogStatus) {
    let mut folders = BTreeMap::new();
    for _ in 0..2048 {
        let page = catalog.next_page().await.unwrap();
        folders.extend(page.folders.into_iter().map(|row| (row.id.clone(), row)));
        if page.status != CatalogStatus::More {
            return (folders, page.status);
        }
    }
    panic!("folder catalog did not finish")
}

#[tokio::test]
async fn empty_selection_has_stable_identity_and_nearest_folder_parent() {
    let (_temp, home) = temporary_home();
    let selected = home.join("work");
    let nested = selected.join("projects/empty");
    let sibling = home.join("work-other");
    for path in [&nested, &sibling] {
        fs::create_dir_all(path).unwrap();
    }
    let mut catalog = FolderCatalog::new(
        roots(&home),
        [nested.clone(), selected.clone(), sibling.clone()],
        [nested.clone()],
        HashSet::new(),
    );
    let (folders, status) = finish(&mut catalog).await;
    assert_eq!(status, CatalogStatus::Complete);
    assert_eq!(folders.len(), 3);
    let folder = |path: &Path| folders.values().find(|folder| folder.path == path).unwrap();
    assert_eq!(folder(&nested).access, FolderAccess::Ready);
    assert_eq!(
        folder(&nested).parent_id,
        Some(folder(&selected).id.clone())
    );
    assert_eq!(folder(&sibling).parent_id, None);
    assert_eq!(
        catalog.linked_worktree_count(folder(&nested)).await,
        WorktreeCount::NotRepository
    );

    let mut rescan = FolderCatalog::new(roots(&home), [nested.clone()], [], HashSet::new());
    let (again, _) = finish(&mut rescan).await;
    assert_eq!(again.len(), 1);
    assert_eq!(again[&folder(&nested).id].path, nested);
}

#[tokio::test]
async fn discovers_known_roots_without_session_paths() {
    let (_temp, home) = temporary_home();
    let documents = home.join("Localized Documents");
    let desktop_checkout = documents.join("GitHub/project");
    let ghq = home.join("checkout-store");
    let ghq_checkout = ghq.join("example.test/org/project");
    let hint = home.join("code/plain-folder");
    let build = home.join("code/target/cached-checkout");
    let too_deep = ghq.join("example.test/org/a/b/c");
    for path in [&desktop_checkout, &ghq_checkout, &build, &too_deep] {
        fs::create_dir_all(path.join(".git")).unwrap();
    }
    fs::create_dir_all(&hint).unwrap();
    #[cfg(unix)]
    std::os::unix::fs::symlink(&ghq, ghq.join("loop")).unwrap();
    let mut catalog = FolderCatalog::new(
        FolderRoots {
            home: Some(home),
            documents: Some(documents),
            ghq_roots: vec![ghq.clone()],
        },
        [],
        [],
        HashSet::new(),
    );
    let (folders, status) = finish(&mut catalog).await;
    assert_eq!(status, CatalogStatus::Complete);
    let has = |path: &Path| folders.values().any(|folder| folder.path == path);
    assert!(has(&desktop_checkout));
    assert!(has(&ghq_checkout));
    assert!(has(&hint));
    assert!(!has(&ghq));
    assert!(!has(&build));
    assert!(!has(&too_deep));
}

#[tokio::test]
async fn selected_missing_folder_can_recover_without_changing_its_id() {
    let (_temp, home) = temporary_home();
    let selected = home.join("later");
    let mut catalog = FolderCatalog::new(roots(&home), [selected.clone()], [], HashSet::new());
    let (blocked, status) = finish(&mut catalog).await;
    assert_eq!(status, CatalogStatus::Incomplete);
    let row = blocked.values().next().unwrap();
    assert_eq!(row.access, FolderAccess::Missing);
    assert_eq!(
        catalog.linked_worktree_count(row).await,
        WorktreeCount::Unavailable
    );

    fs::create_dir(&selected).unwrap();
    let mut rescan = FolderCatalog::new(roots(&home), [selected], [], HashSet::new());
    let (ready, status) = finish(&mut rescan).await;
    assert_eq!(status, CatalogStatus::Complete);
    assert_eq!(ready[&row.id].access, FolderAccess::Ready);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_system_aliases_resolve_to_the_same_folder_id() {
    let (_temp, home) = temporary_home();
    let Ok(relative) = home.strip_prefix("/private/var") else {
        // TMPDIR can point outside the system alias on development machines.
        return;
    };
    let alias = Path::new("/var").join(relative);
    let real = home.join("project");
    fs::create_dir(&real).unwrap();
    let mut catalog = FolderCatalog::new(
        roots(&home),
        [real.clone(), alias.join("project")],
        [],
        HashSet::new(),
    );
    let (folders, status) = finish(&mut catalog).await;
    assert_eq!(status, CatalogStatus::Complete);
    assert_eq!(folders.len(), 1);
    assert_eq!(folders.values().next().unwrap().path, real);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn protected_root_waits_for_a_recorded_grant() {
    let (_temp, home) = temporary_home();
    let documents = home.join("Documents");
    let checkout = documents.join("GitHub/project");
    fs::create_dir_all(checkout.join(".git")).unwrap();
    let roots = || FolderRoots {
        home: Some(home.clone()),
        documents: Some(documents.clone()),
        ghq_roots: vec![],
    };
    let mut initial = FolderCatalog::new(roots(), [], [], HashSet::new());
    let (folders, status) = finish(&mut initial).await;
    assert_eq!(status, CatalogStatus::Incomplete);
    assert_eq!(folders.len(), 1);
    let blocked = folders.values().next().unwrap();
    assert_eq!(blocked.path, documents.join("GitHub"));
    assert_eq!(
        blocked.access,
        FolderAccess::RequiresGrant("Documents".into())
    );
    let mut granted = FolderCatalog::new(roots(), [], [], HashSet::from(["Documents".to_owned()]));
    let (folders, status) = finish(&mut granted).await;
    assert_eq!(status, CatalogStatus::Complete);
    assert_eq!(folders[&blocked.id].access, FolderAccess::Ready);
    let child = folders.values().find(|row| row.path == checkout).unwrap();
    assert_eq!(child.parent_id, Some(blocked.id.clone()));
}

#[cfg(unix)]
#[tokio::test]
async fn read_dir_distinguishes_denied_access_from_an_empty_directory() {
    use std::os::unix::fs::PermissionsExt;

    // A privileged runner can read the directory even with these mode bits.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let (_temp, home) = temporary_home();
    let selected = home.join("unreadable");
    fs::create_dir(&selected).unwrap();
    fs::set_permissions(&selected, fs::Permissions::from_mode(0o100)).unwrap();

    let mut blocked = FolderCatalog::new(roots(&home), [selected.clone()], [], HashSet::new());
    let (folders, status) = finish(&mut blocked).await;
    assert_eq!(status, CatalogStatus::Incomplete);
    let row = folders.values().next().unwrap();
    assert_eq!(row.access, FolderAccess::Denied);

    fs::set_permissions(&selected, fs::Permissions::from_mode(0o700)).unwrap();
    let mut recovered = FolderCatalog::new(roots(&home), [selected], [], HashSet::new());
    let (folders, status) = finish(&mut recovered).await;
    assert_eq!(status, CatalogStatus::Complete);
    assert_eq!(folders[&row.id].access, FolderAccess::Ready);
}
