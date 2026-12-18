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

fn checkout(id: &str, name: impl AsRef<Path>) -> Folder {
    Folder {
        has_git_marker: true,
        ..folder(id, name)
    }
}

fn grouped(primary: &Folder, other: &Folder) -> CheckoutRows {
    CheckoutRows::from([
        (
            primary.id.clone(),
            CheckoutDisplay {
                primary_id: None,
                same_origin_as_primary: false,
                verified_origin: true,
                count: Some(2),
            },
        ),
        (
            other.id.clone(),
            CheckoutDisplay {
                primary_id: Some(primary.id.clone()),
                same_origin_as_primary: true,
                verified_origin: true,
                count: Some(2),
            },
        ),
    ])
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

#[cfg(windows)]
#[test]
fn windows_folder_rows_display_verbatim_drives_without_changing_the_stored_path() {
    let path = PathBuf::from(r"\\?\c:\Users\Example\Mixed Case");
    let mut suggestions = Suggestions::default();
    suggestions.merge(page(
        vec![Folder {
            path: path.clone(),
            ..folder("project", "unused")
        }],
        &[],
        CatalogStatus::More,
    ));
    let mut catalog = Catalog::default();
    catalog.merge_suggestions(&suggestions);

    let rows = catalog.display_rows(Some(Path::new(r"C:\Users\Example")), None);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].display_path, r"c:\Users\Example\Mixed Case");
    assert_eq!(catalog.rows["project"].path.as_os_str(), path.as_os_str());
    assert_eq!(path_name(Path::new(r"\\?\c:\")), r"c:\");
}

#[cfg(windows)]
#[test]
fn windows_display_paths_leave_unc_and_device_paths_unchanged() {
    for path in [
        r"\\server\share\Example",
        r"\\?\UNC\server\share\Example",
        r"\\.\C:\Example",
        r"\\?\Volume{12345678-1234-1234-1234-123456789abc}\Example",
    ] {
        assert_eq!(display_path(Path::new(path), None), path);
    }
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
    picked.merge_suggestions(&Suggestions::default());
    assert!(
        picked
            .display_rows(Some(&home), None)
            .iter()
            .all(|row| !row.checkout_pending)
    );

    for (catalog, read) in [
        (preloaded, CheckoutRead::Complete),
        (picked, CheckoutRead::CrawlPending),
    ] {
        let candidates = catalog.checkout_candidates();
        let scan = checkout_display(Some(home.clone()), candidates.clone())
            .await
            .unwrap();
        assert_eq!(scan.checked, candidates.len());
        let snapshot = CheckoutSnapshot::new(candidates, scan.rows);
        let mut cache = catalog.checkouts.lock().unwrap();
        assert!(cache.finish(Some(snapshot), read, &catalog.picked));
        let rows = catalog.display_rows(Some(&home), cache.snapshot.as_deref());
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
    let repo = checkout("repo", "repo");
    let completed = || page(vec![repo.clone()], &["repo"], CatalogStatus::Complete);
    assert!(suggestions.merge(completed()));
    catalog.merge_suggestions(&suggestions);
    let previous = catalog.clone();
    let evidence = Arc::new(CheckoutSnapshot::new(
        catalog.checkout_candidates(),
        CheckoutRows::from([(
            repo.id.clone(),
            CheckoutDisplay {
                primary_id: None,
                same_origin_as_primary: false,
                verified_origin: true,
                count: Some(2),
            },
        )]),
    ));
    {
        let mut cache = catalog.checkouts.lock().unwrap();
        cache.snapshot = Some(Arc::clone(&evidence));
        cache.checked_at = Some(Instant::now());
    }

    catalog.merge_suggestions(&suggestions);
    assert!(catalog.checkouts.lock().unwrap().checked_at.is_some());
    assert!(suggestions.merge(completed()));
    catalog.merge_suggestions(&suggestions);
    assert!(Arc::ptr_eq(&previous.checkouts, &catalog.checkouts));
    {
        let cache = catalog.checkouts.lock().unwrap();
        assert!(Arc::ptr_eq(cache.snapshot.as_ref().unwrap(), &evidence));
        assert!(cache.checked_at.is_none());
    }

    let replacement = checkout("replacement", "other-repo");
    assert!(suggestions.merge(page(
        vec![replacement],
        &["replacement"],
        CatalogStatus::Complete
    )));
    catalog.merge_suggestions(&suggestions);
    assert!(!Arc::ptr_eq(&previous.checkouts, &catalog.checkouts));
    let snapshot = catalog.checkouts.lock().unwrap().snapshot.clone().unwrap();
    assert!(snapshot.candidates.is_empty());
    assert!(snapshot.rows.is_empty());
    let rows = catalog.display_rows(None, Some(&snapshot));
    let replacement = rows.iter().find(|row| row.id == "replacement").unwrap();
    assert!(replacement.checkout_pending);
    assert!(replacement.counts.worktrees.is_none());
}

#[test]
fn only_settled_checkout_groups_replace_the_visible_rows() {
    let primary = checkout("primary", "dev/repo");
    let clone = checkout("clone", "dev/clone");
    let survivor = checkout("survivor", "dev/survivor");
    let independent = checkout("local", "dev/local");
    let new_clone = checkout("new-clone", "dev/new-clone");
    let parent = folder("parent", "dev");
    let mut suggestions = Suggestions::default();
    let mut catalog = Catalog::default();
    suggestions.merge(page(
        vec![parent.clone(), clone.clone()],
        &["parent"],
        CatalogStatus::More,
    ));
    catalog.merge_suggestions(&suggestions);
    assert!(catalog.checkout_candidates().is_empty());
    let rows = catalog.display_rows(None, None);
    assert!(
        rows.iter()
            .find(|row| row.id == "clone")
            .unwrap()
            .checkout_pending
    );

    suggestions.merge(FolderPage {
        checked_parents: vec![parent.path.clone()],
        ..page(
            vec![primary.clone(), independent.clone(), survivor.clone()],
            &[],
            CatalogStatus::More,
        )
    });
    catalog.merge_suggestions(&suggestions);
    let candidates = catalog.checkout_candidates();
    let rows = catalog.display_rows(None, None);
    assert!(
        rows.iter()
            .filter(|row| row.kind == "repository")
            .all(|row| row.checkout_pending)
    );
    let mut groups = grouped(&primary, &clone);
    groups.insert(survivor.id.clone(), groups[&clone.id].clone());
    groups.insert(
        independent.id.clone(),
        CheckoutDisplay {
            primary_id: None,
            same_origin_as_primary: false,
            verified_origin: false,
            count: Some(0),
        },
    );
    {
        let mut cache = catalog.checkouts.lock().unwrap();
        assert!(cache.finish(
            Some(CheckoutSnapshot::new(candidates, groups.clone())),
            CheckoutRead::CrawlPending,
            &catalog.picked,
        ));
        let rows = catalog.display_rows(None, cache.snapshot.as_deref());
        let visible: Vec<_> = rows
            .iter()
            .filter(|row| row.kind == "repository" && !row.checkout_pending)
            .map(|row| row.id.as_str())
            .collect();
        assert_eq!(visible, ["local"]);
    }

    suggestions.merge(page(Vec::new(), &[], CatalogStatus::Complete));
    catalog.merge_suggestions(&suggestions);
    assert!(catalog.checkouts.lock().unwrap().finish(
        Some(CheckoutSnapshot::new(catalog.checkout_candidates(), groups)),
        CheckoutRead::Complete,
        &catalog.picked,
    ));

    let old_read = catalog.clone();
    suggestions.merge(page(
        vec![parent, clone, survivor, new_clone],
        &["parent"],
        CatalogStatus::More,
    ));
    catalog.merge_suggestions(&suggestions);
    let old_snapshot = old_read.checkouts.lock().unwrap().snapshot.clone().unwrap();
    let rows = catalog.display_rows(None, Some(&old_snapshot));
    let clone_row = rows.iter().find(|row| row.id == "clone").unwrap();
    assert_eq!(clone_row.primary_checkout_id.as_deref(), Some("primary"));
    assert!(
        rows.iter()
            .find(|row| row.id == "new-clone")
            .unwrap()
            .checkout_pending
    );

    let replacement = checkout("replacement", "dev/other-repo");
    suggestions.merge(page(vec![replacement], &[], CatalogStatus::Complete));
    catalog.merge_suggestions(&suggestions);
    assert!(!Arc::ptr_eq(&old_read.checkouts, &catalog.checkouts));
    // A late worker can only replace evidence in the catalog it read.
    assert!(old_read.checkouts.lock().unwrap().finish(
        Some(CheckoutSnapshot::new(
            old_read.checkout_candidates(),
            CheckoutRows::new(),
        )),
        CheckoutRead::Complete,
        &old_read.picked,
    ));
    let snapshot = catalog.checkouts.lock().unwrap().snapshot.clone().unwrap();
    assert!(
        !snapshot
            .candidates
            .contains_key(&FolderId::from_saved("primary"))
    );
    let rows = catalog.display_rows(None, Some(&snapshot));
    let clone_row = rows.iter().find(|row| row.id == "clone").unwrap();
    assert!(!clone_row.checkout_pending);
    assert!(clone_row.primary_checkout_id.is_none());
    assert!(clone_row.counts.worktrees.is_none());
    let survivor_row = rows.iter().find(|row| row.id == "survivor").unwrap();
    assert!(!survivor_row.checkout_pending);
    assert_eq!(survivor_row.primary_checkout_id.as_deref(), Some("clone"));
    assert_eq!(survivor_row.same_origin_as_primary, Some(true));
    assert!(survivor_row.counts.worktrees.is_none());

    let mut cache = catalog.checkouts.lock().unwrap();
    assert!(!cache.finish(None, CheckoutRead::BudgetReached, &catalog.picked));
    assert!(Arc::ptr_eq(cache.snapshot.as_ref().unwrap(), &snapshot));
    assert!(cache.finish(
        Some(CheckoutSnapshot::new(
            catalog.checkout_candidates(),
            CheckoutRows::new(),
        )),
        CheckoutRead::Complete,
        &catalog.picked,
    ));
    let rows = catalog.display_rows(None, cache.snapshot.as_deref());
    assert!(rows.iter().all(|row| !row.checkout_pending));
}

#[test]
fn a_budget_stop_publishes_checked_groups_without_exposing_unchecked_rows() {
    let primary = checkout("primary", "dev/repo");
    let clone = checkout("clone", "dev/clone");
    let unchecked = checkout("unchecked", "dev/unchecked");
    let mut suggestions = Suggestions::default();
    suggestions.merge(page(
        vec![
            folder("parent", "dev"),
            primary.clone(),
            clone.clone(),
            unchecked.clone(),
        ],
        &["parent"],
        CatalogStatus::Complete,
    ));
    let mut catalog = Catalog::default();
    catalog.merge_suggestions(&suggestions);
    let mut cache = catalog.checkouts.lock().unwrap();
    cache.pending = true;
    let candidates = catalog.checkout_candidates();
    assert!(cache.finish(
        Some(CheckoutSnapshot::new(
            candidates.iter().take(2).cloned().collect(),
            grouped(&primary, &clone),
        )),
        CheckoutRead::BudgetReached,
        &catalog.picked,
    ));
    assert!(!cache.pending);
    let settled = cache.snapshot.clone().unwrap();
    assert!(!cache.finish(
        Some(CheckoutSnapshot::new(
            candidates.into_iter().skip(1).collect(),
            grouped(&unchecked, &clone),
        )),
        CheckoutRead::BudgetReached,
        &catalog.picked,
    ));
    assert!(Arc::ptr_eq(cache.snapshot.as_ref().unwrap(), &settled));
    let rows = catalog.display_rows(None, cache.snapshot.as_deref());
    let clone = rows.iter().find(|row| row.id == "clone").unwrap();
    assert_eq!(clone.primary_checkout_id.as_deref(), Some("primary"));
    let unchecked = rows.iter().find(|row| row.id == "unchecked").unwrap();
    assert!(unchecked.checkout_pending);
    assert!(unchecked.primary_checkout_id.is_none());
}

#[test]
fn a_budget_stop_can_publish_a_clone_after_its_only_cached_peer_is_retired() {
    let parent = folder("parent", "dev");
    let primary = checkout("primary", "dev/repo");
    let clone = checkout("clone", "dev/clone");
    let mut suggestions = Suggestions::default();
    suggestions.merge(page(
        vec![parent.clone(), primary.clone(), clone.clone()],
        &["parent"],
        CatalogStatus::Complete,
    ));
    let mut catalog = Catalog::default();
    catalog.merge_suggestions(&suggestions);
    let mut group = grouped(&primary, &clone);
    group.remove(&clone.id);
    let checked_primary = catalog
        .checkout_candidates()
        .into_iter()
        .filter(|candidate| candidate.editor_id == primary.id)
        .collect();
    assert!(catalog.checkouts.lock().unwrap().finish(
        Some(CheckoutSnapshot::new(checked_primary, group)),
        CheckoutRead::BudgetReached,
        &catalog.picked,
    ));

    suggestions.merge(page(
        vec![parent, clone.clone()],
        &["parent"],
        CatalogStatus::Complete,
    ));
    catalog.merge_suggestions(&suggestions);
    let mut group = grouped(&clone, &primary);
    group.remove(&primary.id);
    let mut cache = catalog.checkouts.lock().unwrap();
    assert!(cache.finish(
        Some(CheckoutSnapshot::new(catalog.checkout_candidates(), group)),
        CheckoutRead::BudgetReached,
        &catalog.picked,
    ));
    let rows = catalog.display_rows(None, cache.snapshot.as_deref());
    let clone = rows.iter().find(|row| row.id == "clone").unwrap();
    assert!(!clone.checkout_pending);
    assert!(clone.primary_checkout_id.is_none());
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
    let child = checkout("child", "parent/repo");
    catalog
        .recover_pick(
            &id,
            FolderPick {
                folder: verified.clone(),
                children: vec![child],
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
    let rows = catalog.display_rows(None, None);
    let child = rows.iter().find(|row| row.id == "child").unwrap();
    assert_eq!(child.parent_id.as_deref(), Some(id.as_str()));
    assert!(!child.checkout_pending);
    let mut blocked = folder("display-key", "parent");
    blocked.access = FolderAccess::Denied;
    suggestions.merge(page(
        vec![blocked],
        &["display-key"],
        CatalogStatus::Complete,
    ));
    catalog.merge_suggestions(&suggestions);
    assert_eq!(catalog.suggestion_ids(), std::slice::from_ref(&id));
    assert_eq!(catalog.folders()[&id].access, FolderAccess::Ready);
}

#[tokio::test(start_paused = true)]
async fn saved_rows_recover_without_a_picker_and_merge_in_either_order() {
    let parent = folder("current", "dev");
    let child = folder("new-child", "dev/child");
    let roots = FolderRoots {
        home: parent.path.parent().map(Path::to_path_buf),
        ..FolderRoots::default()
    };
    let saved: BTreeMap<String, SavedFolder> = serde_json::from_value(serde_json::json!({
        "legacy": {"path": parent.path, "directory_id": "old-physical-key"},
        "child": {"path": child.path}
    }))
    .unwrap();
    assert!(
        serde_json::to_value(&saved).unwrap()["legacy"]
            .get("directory_id")
            .is_none()
    );
    let mut suggestions = Suggestions::default();
    suggestions.merge(page(
        vec![parent.clone(), child.clone()],
        &["current"],
        CatalogStatus::Complete,
    ));
    for preload in [false, true] {
        let mut catalog = Catalog::default();
        if preload {
            catalog.merge_suggestions(&suggestions);
        }
        catalog.restore(&saved, &roots);
        if !preload {
            assert_eq!(catalog.saved_checks().len(), 2);
            assert!(
                catalog
                    .display_rows(None, None)
                    .iter()
                    .all(|row| row.access_pending)
            );
            let mut missing = parent.clone();
            missing.access = FolderAccess::Missing;
            assert!(catalog.refresh_saved_access("legacy", missing));
            assert!(catalog.refresh_saved_access("child", child.clone()));
            assert!(catalog.saved_checks().is_empty());
            tokio::time::advance(CHECKOUT_RECHECK_TIME).await;
            assert_eq!(
                catalog.saved_checks(),
                [("legacy".to_owned(), parent.path.clone())]
            );
            assert!(catalog.refresh_saved_access("legacy", parent.clone()));
        }
        catalog.merge_suggestions(&suggestions);
        assert_eq!(catalog.suggestion_ids(), ["legacy"]);
        assert_eq!(catalog.folders().len(), 2);
        assert_eq!(
            catalog.folders()["child"]
                .parent_id
                .as_ref()
                .unwrap()
                .as_str(),
            "legacy"
        );
        assert!(
            catalog
                .display_rows(None, None)
                .iter()
                .all(|row| !row.access_pending && row.access == "ready")
        );
        assert_eq!(
            catalog
                .remember_pick(FolderPick {
                    folder: parent.clone(),
                    children: vec![child.clone()]
                })
                .unwrap(),
            "legacy"
        );
        assert_eq!(catalog.folders().len(), 2);
    }
}

#[test]
fn a_recreated_manual_folder_keeps_its_choice_only_at_the_same_path() {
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
    assert_eq!(catalog.folders()[&first].access, FolderAccess::Ready);
    assert!(!catalog.folders().contains_key("replacement"));
    catalog
        .recover_access(&first, folder("first", "Repo"))
        .unwrap();
    assert_eq!(catalog.folders()[&first].access, FolderAccess::Missing);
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
