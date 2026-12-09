use super::*;

fn folder(id: &str, name: impl AsRef<Path>) -> Folder {
    Folder {
        id: FolderId::from_saved(id),
        path: Path::new(if cfg!(windows) {
            r"C:\example"
        } else {
            "/example"
        })
        .join(name),
        parent_id: None,
        access: FolderAccess::Ready,
        has_git_marker: false,
    }
}

fn page(folders: Vec<Folder>, parents: &[&str], status: CatalogStatus) -> FolderPage {
    FolderPage {
        folders,
        suggestion_ids: parents.iter().map(|id| FolderId::from_saved(id)).collect(),
        checked_parents: Vec::new(),
        status,
    }
}

#[test]
fn catalog_appends_parents_and_only_withdraws_them_after_a_complete_recheck() {
    let mut suggestions = Suggestions::default();
    let mut catalog = Catalog::default();
    let b = folder("b", "b");
    let d = folder("d", "d");
    let a = folder("a", "a");
    suggestions.merge(page(
        vec![b.clone(), d.clone()],
        &["b", "d"],
        CatalogStatus::More,
    ));
    suggestions.merge(page(vec![a.clone()], &["a"], CatalogStatus::Complete));
    catalog.merge_suggestions(&suggestions);
    assert_eq!(catalog.suggestion_ids(), ["b", "d", "a"]);

    suggestions.merge(page(vec![d.clone()], &["d"], CatalogStatus::Incomplete));
    catalog.merge_suggestions(&suggestions);
    assert_eq!(catalog.suggestion_ids(), ["b", "d", "a"]);

    catalog
        .remember_pick(FolderPick {
            folder: b,
            children: Vec::new(),
        })
        .unwrap();
    suggestions.merge(page(vec![d, a], &["d", "a"], CatalogStatus::Complete));
    catalog.merge_suggestions(&suggestions);
    assert_eq!(catalog.suggestion_ids(), ["d", "a"]);
    assert_eq!(catalog.folders()["b"].access, FolderAccess::Ready);
}

#[test]
fn catalog_accepts_a_manual_choice_when_automatic_rows_fill_their_budget() {
    let mut suggestions = Suggestions::default();
    let mut catalog = Catalog::default();
    let folders = (0..MAX_AUTOMATIC_ROWS)
        .map(|index| {
            let name = format!("folder-{index}");
            folder(&name, &name)
        })
        .collect();
    suggestions.merge(page(folders, &[], CatalogStatus::Limited));
    catalog.merge_suggestions(&suggestions);
    let id = catalog
        .remember_pick(FolderPick {
            folder: folder("manual", "manual"),
            children: Vec::new(),
        })
        .unwrap();
    assert_eq!(catalog.folders()[&id].access, FolderAccess::Ready);
    assert!(!catalog.suggestion_ids().contains(&id));
}

#[test]
fn completed_parent_check_withdraws_only_that_suggestion_during_other_gaps() {
    let mut suggestions = Suggestions::default();
    let first = folder("a", "a");
    let second = folder("b", "b");
    suggestions.merge(page(
        vec![first.clone(), second],
        &["a", "b"],
        CatalogStatus::Complete,
    ));
    suggestions.merge(FolderPage {
        checked_parents: vec![first.path],
        ..page(Vec::new(), &[], CatalogStatus::Incomplete)
    });
    let mut catalog = Catalog::default();
    catalog.merge_suggestions(&suggestions);
    assert_eq!(catalog.suggestion_ids(), ["b"]);
}

#[tokio::test]
async fn unverifiable_git_config_does_not_retire_a_suggestion() {
    use crate::cloud::folder_catalog::FolderCatalog;
    use std::fs;

    async fn recheck(
        roots: &FolderRoots,
        parent: &Path,
        suggestions: &mut Suggestions,
    ) -> CatalogStatus {
        let mut walk = FolderCatalog::new(roots.clone(), []);
        walk.recheck_parents(vec![parent.to_owned()]);
        loop {
            let page = walk.next_page().await.unwrap();
            let status = page.status;
            suggestions.merge(page);
            if status != CatalogStatus::More {
                return status;
            }
        }
    }

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let parent = home.join("dev");
    let git = parent.join("repo/.git");
    fs::create_dir_all(git.join("refs")).unwrap();
    fs::create_dir(git.join("objects")).unwrap();
    let head = git.join("HEAD");
    fs::write(&head, "ref: refs/heads/main\n").unwrap();
    let roots = FolderRoots {
        home: Some(home),
        ..Default::default()
    };
    let mut suggestions = Suggestions::default();
    let mut catalog = Catalog::default();
    assert_eq!(
        recheck(&roots, &parent, &mut suggestions).await,
        CatalogStatus::Complete
    );
    catalog.merge_suggestions(&suggestions);
    let previous = catalog.suggestion_ids();
    assert_eq!(previous.len(), 1);

    // The config exceeds the read limit. This works without changing OS permissions.
    fs::write(git.join("config"), vec![b'x'; 70 * 1024]).unwrap();
    assert_eq!(
        recheck(&roots, &parent, &mut suggestions).await,
        CatalogStatus::Incomplete
    );
    catalog.merge_suggestions(&suggestions);
    assert_eq!(catalog.suggestion_ids(), previous);
    let child = catalog
        .folders()
        .values()
        .find(|row| row.path == parent.join("repo"))
        .unwrap();
    assert_eq!(child.access, FolderAccess::Ready);

    fs::remove_file(&head).unwrap();
    assert_eq!(
        recheck(&roots, &parent, &mut suggestions).await,
        CatalogStatus::Complete
    );
    catalog.merge_suggestions(&suggestions);
    assert!(catalog.suggestion_ids().is_empty());
}

#[test]
fn recovered_choice_and_suggestion_share_the_editor_id() {
    let mut catalog = Catalog::default();
    let mut picked = folder("picker-id", "parent");
    picked.access = FolderAccess::Denied;
    let id = catalog
        .remember_pick(FolderPick {
            folder: picked,
            children: Vec::new(),
        })
        .unwrap();
    let verified = folder("verified-id", "parent");
    catalog
        .recover_pick(
            &id,
            FolderPick {
                folder: verified.clone(),
                children: Vec::new(),
            },
        )
        .unwrap();
    let mut suggestions = Suggestions::default();
    suggestions.merge(page(
        vec![verified],
        &["verified-id"],
        CatalogStatus::Complete,
    ));
    catalog.merge_suggestions(&suggestions);
    assert_eq!(catalog.suggestion_ids(), std::slice::from_ref(&id));
    assert!(!catalog.folders().contains_key("verified-id"));
    assert_eq!(catalog.folders()[&id].access, FolderAccess::Ready);
}

#[test]
fn a_replaced_manual_folder_needs_a_new_choice() {
    let mut catalog = Catalog::default();
    let first = catalog
        .remember_pick(FolderPick {
            folder: folder("first", "repo"),
            children: Vec::new(),
        })
        .unwrap();
    catalog
        .recover_pick(
            &first,
            FolderPick {
                folder: folder("replacement", "repo"),
                children: Vec::new(),
            },
        )
        .unwrap();
    assert_eq!(catalog.folders()[&first].access, FolderAccess::Missing);
    assert!(!catalog.folders().contains_key("replacement"));
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn catalog_manual_pick_reads_only_the_explicit_protected_selection() {
    use crate::cloud::folder_catalog::inspect_folder_pick;
    use std::{fs, os::unix::fs::PermissionsExt};

    // SAFETY: geteuid reads the current process identity only.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let selected = home.join("Documents/work");
    let sibling = home.join("Documents/sibling");
    fs::create_dir_all(&selected).unwrap();
    fs::create_dir(&sibling).unwrap();
    let roots = FolderRoots {
        home: Some(home),
        ..Default::default()
    };

    let background = inspect_saved_folder(&selected, &roots).await;
    assert!(matches!(background.access, FolderAccess::RequiresGrant(_)));
    let picked = inspect_folder_pick(&selected, &roots).await;
    assert_eq!(picked.folder.access, FolderAccess::Ready);
    assert!(picked.children.is_empty());
    fs::set_permissions(&selected, fs::Permissions::from_mode(0o100)).unwrap();
    assert_eq!(
        inspect_folder_pick(&selected, &roots).await.folder.access,
        FolderAccess::Denied
    );
    fs::set_permissions(&selected, fs::Permissions::from_mode(0o700)).unwrap();
    fs::remove_dir(&selected).unwrap();
    assert_eq!(
        inspect_folder_pick(&selected, &roots).await.folder.access,
        FolderAccess::Missing
    );
}
