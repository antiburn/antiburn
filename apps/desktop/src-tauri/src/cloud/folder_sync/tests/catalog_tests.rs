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
fn display_paths_are_home_relative_only_on_macos_and_linux() {
    let home = Path::new(if cfg!(windows) {
        r"C:\Users\example"
    } else {
        "/home/example"
    });
    let project = home.join("dev").join("example");
    let adjacent = home.with_file_name("example-other").join("dev");
    if cfg!(any(target_os = "macos", target_os = "linux")) {
        assert_eq!(display_path(home, Some(home)), "~");
        assert_eq!(display_path(&project, Some(home)), "~/dev/example");
    } else {
        assert_eq!(
            display_path(&project, Some(home)),
            project.to_str().unwrap()
        );
    }
    assert_eq!(display_path(&project, None), project.to_str().unwrap());
    assert_eq!(
        display_path(&adjacent, Some(home)),
        adjacent.to_str().unwrap()
    );
}

#[tokio::test]
async fn preloaded_and_picked_catalogs_group_a_clone_and_its_worktree_under_the_named_checkout() {
    use crate::cloud::folder_catalog::{FolderCatalog, inspect_folder_pick};
    use std::fs;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let parent = home.join("dev");
    let primary = parent.join("docs");
    let clone = parent.join("docs-stack-rebase");
    let secondary = parent.join("docs-stack-routing");
    let common = clone.join(".git");
    let registration = common.join("worktrees/docs-stack-routing");
    for git_dir in [primary.join(".git"), common.clone()] {
        fs::create_dir_all(git_dir.join("refs")).unwrap();
        fs::create_dir(git_dir.join("objects")).unwrap();
        fs::write(
            git_dir.join("config"),
            "[remote \"origin\"]\n\turl = https://github.com/example/docs.git\n",
        )
        .unwrap();
        fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }
    fs::create_dir_all(&registration).unwrap();
    fs::create_dir(&secondary).unwrap();
    fs::write(registration.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    fs::write(registration.join("commondir"), "../..\n").unwrap();
    fs::write(
        registration.join("gitdir"),
        format!("{}\n", secondary.join(".git").display()),
    )
    .unwrap();
    fs::write(
        secondary.join(".git"),
        format!("gitdir: {}\n", registration.display()),
    )
    .unwrap();

    let roots = FolderRoots {
        home: Some(home.clone()),
        ..Default::default()
    };
    let mut crawl = FolderCatalog::new(roots.clone(), []);
    let mut suggestions = Suggestions::default();
    loop {
        let page = crawl.next_page().await.unwrap();
        let done = page.status != CatalogStatus::More;
        suggestions.merge(page);
        if done {
            break;
        }
    }
    let mut preloaded = Catalog::default();
    preloaded.merge_suggestions(&suggestions);
    let mut picked = Catalog::default();
    picked
        .remember_pick(inspect_folder_pick(&parent, &roots).await)
        .unwrap();

    for catalog in [preloaded, picked] {
        let checkouts = checkout_display(Some(home.clone()), catalog.checkout_candidates())
            .await
            .unwrap();
        let rows = catalog.display_rows(Some(&home), &checkouts);
        let primary_row = rows.iter().find(|row| row.name == "docs").unwrap();
        assert_eq!(primary_row.counts.worktrees, Some(1));
        assert!(
            serde_json::to_value(primary_row)
                .unwrap()
                .get("sameOriginAsPrimary")
                .is_none()
        );
        for (name, path) in [
            ("docs-stack-rebase", &clone),
            ("docs-stack-routing", &secondary),
        ] {
            let row = rows.iter().find(|row| row.name == name).unwrap();
            let serialized = serde_json::to_value(row).unwrap();
            assert_eq!(serialized["primaryCheckoutId"], primary_row.id);
            assert_eq!(serialized["sameOriginAsPrimary"], true);
            assert_eq!(row.parent_id, primary_row.parent_id);
            assert_eq!(row.counts.worktrees, Some(1));
            assert_eq!(&catalog.saved_folder(&row.id).path, path);
            if cfg!(any(target_os = "macos", target_os = "linux")) {
                assert_eq!(row.display_path, format!("~/dev/{name}"));
            }
        }
        assert_eq!(catalog.folders().len(), 4);
    }
}

#[test]
fn an_unchanged_crawl_keeps_checkout_evidence_during_recheck() {
    let mut suggestions = Suggestions::default();
    let mut catalog = Catalog::default();
    let repo = folder("repo", "repo");
    let completed = || page(vec![repo.clone()], &["repo"], CatalogStatus::Complete);
    assert!(suggestions.merge(completed()));
    catalog.merge_suggestions(&suggestions);
    let previous = catalog.clone();
    let evidence = Arc::new(CheckoutRows::from([(
        repo.id.clone(),
        CheckoutDisplay {
            primary_id: None,
            same_origin_as_primary: false,
            count: Some(2),
        },
    )]));
    {
        let mut cache = catalog.checkouts.lock().unwrap();
        cache.rows = Some(Arc::clone(&evidence));
        cache.checked_at = Some(Instant::now());
    }

    catalog.merge_suggestions(&suggestions);
    assert!(catalog.checkouts.lock().unwrap().checked_at.is_some());
    assert!(suggestions.merge(completed()));
    catalog.merge_suggestions(&suggestions);
    assert!(Arc::ptr_eq(&previous.checkouts, &catalog.checkouts));
    {
        let cache = catalog.checkouts.lock().unwrap();
        assert!(Arc::ptr_eq(cache.rows.as_ref().unwrap(), &evidence));
        assert!(cache.checked_at.is_none());
    }

    let replacement = folder("replacement", "repo");
    assert!(suggestions.merge(page(
        vec![replacement],
        &["replacement"],
        CatalogStatus::Complete
    )));
    catalog.merge_suggestions(&suggestions);
    assert!(!Arc::ptr_eq(&previous.checkouts, &catalog.checkouts));
    assert!(catalog.checkouts.lock().unwrap().rows.is_none());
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
