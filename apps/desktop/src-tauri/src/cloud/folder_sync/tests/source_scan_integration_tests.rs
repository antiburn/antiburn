use super::*;
use antiburn_cloud_capture::CaptureSourceKind;
use rusqlite::Connection;
use std::fs;

#[tokio::test]
async fn inventory_bounds_blocked_reads_and_permit_waits_without_releasing_the_worker() {
    let reads = BlockingWork::default();
    let running = reads.clone();
    let (started, start) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let (finished, finish) = tokio::sync::oneshot::channel();
    let caller = tokio::spawn(async move {
        inventory_turn(&running, move |active| {
            started.send(()).unwrap();
            wait.recv_timeout(Duration::from_secs(5)).unwrap();
            finished.send(active()).unwrap();
            Ok(())
        })
        .await
    });
    start.await.unwrap();
    tokio::time::pause();
    tokio::time::advance(INVENTORY_WAIT + Duration::from_secs(1)).await;
    assert!(caller.await.unwrap().is_err());

    let queued = tokio::spawn(async move {
        let result = inventory_turn(&reads, |_| Ok(())).await;
        (reads, result)
    });
    tokio::task::yield_now().await;
    tokio::time::advance(INVENTORY_WAIT + Duration::from_secs(1)).await;
    let (reads, result) = queued.await.unwrap();
    assert!(result.is_err());
    tokio::time::resume();
    release.send(()).unwrap();
    assert!(!finish.await.unwrap());
    inventory_turn(&reads, |_| Ok(())).await.unwrap();
}

#[tokio::test]
async fn cancelled_inventory_rolls_back_project_identity_before_commit() {
    let temp = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&temp);
    let store = Store::open(&profile).unwrap();
    let _queue = super::super::open_queue(crate::store::database_path(&profile))
        .await
        .unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let path = profile.join("project");
    fs::create_dir(&path).unwrap();
    let page = super::super::sources::RootPage {
        roots: vec![RootScope {
            source_kind: SourceKind::ClaudeJsonl,
            path: path.to_str().unwrap().into(),
            source_scope_id: scope_at(&owner, SourceKind::ClaudeJsonl, &path).unwrap(),
        }],
        complete: true,
        partial: false,
    };
    let generation = store.repository_policy_snapshot().unwrap().generation;
    let mut inventory = Inventory::new(HashSet::new(), generation);
    let active = std::cell::Cell::new(true);
    let result = inventory.admit_page(&store, &owner, page, &|| {
        active.replace(false).then_some(())
    });
    assert!(result.is_err());
    assert!(inventory.roots.is_empty());
    let saved: i64 = store.lock().query_row(
        "SELECT (SELECT COUNT(*) FROM cloud_project_store) + (SELECT COUNT(*) FROM cloud_project_home)",
        [],
        |row| row.get(0),
    ).unwrap();
    assert_eq!(saved, 0);
}

#[tokio::test]
async fn slow_lookup_keeps_verified_stores_and_resumes_before_extending_approvals() {
    use antiburn_cloud_sync::policy::{FolderChoice, FolderRoutes, Workspace};
    use std::cell::Cell;
    use tokio::time::Instant;

    let temp = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&temp);
    let store = Store::open(&profile).unwrap();
    let _queue = super::super::open_queue(crate::store::database_path(&profile))
        .await
        .unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let mut roots = VecDeque::new();
    let mut scopes = Vec::new();
    for name in ["a-approved", "b-slow", "c-approved", "d-new"] {
        let path = profile.join(name);
        fs::create_dir(&path).unwrap();
        scopes.push(scope_at(&owner, SourceKind::ClaudeJsonl, &path).unwrap());
        roots.push_back(SourceSelection {
            source_kind: SourceKind::ClaudeJsonl,
            path: path.to_str().unwrap().into(),
        });
    }
    let approved = BTreeSet::from([scopes[0].clone(), scopes[2].clone()]);
    let choice = FolderChoice {
        id: "folder".into(),
        parent: None,
        decision: FolderDecision::Approved {
            workspace: Workspace {
                owner: owner.clone(),
                id: "personal".into(),
                membership_generation: None,
            },
            source_scopes: approved.clone(),
            inherited: false,
            routes: FolderRoutes::Full { origin: None },
        },
    };
    let policy = PolicySnapshot {
        revision: 1,
        choices: [(choice.id.clone(), choice)].into(),
        approvals: Vec::new(),
    };
    let generation = store.repository_policy_snapshot().unwrap().generation;
    for slow in [true, true, false] {
        let mut inventory = Inventory::new(HashSet::new(), generation);
        let mut discovery = RootDiscovery::synthetic(roots.clone());
        let mut visited = Vec::new();
        for _ in 0..2 {
            let budget = Cell::new(true);
            let page = discovery
                .next_page(&BTreeSet::new(), &|| true, &|| budget.get(), &mut |root| {
                    visited.push(root.clone());
                    let mut deadline = Instant::now() + INVENTORY_TIMEOUT;
                    if slow && root == &roots[1] {
                        budget.set(false);
                        deadline = Instant::now();
                    }
                    inventory.lookup_scope(&store, &owner, root, &|| Some(()), deadline)
                })
                .unwrap();
            inventory
                .admit_page(&store, &owner, page, &|| Some(()))
                .unwrap();
            if !inventory.coverage.discovering {
                break;
            }
            assert_eq!(inventory.roots.len(), 1);
            assert!(!inventory.can_save_scopes());
        }
        assert_eq!(visited, Vec::from(roots.clone()));
        assert!(!inventory.coverage.discovering);
        assert_eq!(
            inventory.coverage.gaps.contains(&CoverageGap::SourceAccess),
            slow
        );
        assert_eq!(inventory.roots.contains_key(&scopes[1]), !slow);
        assert!(
            approved
                .iter()
                .all(|scope| inventory.roots.contains_key(scope))
        );
        assert!(inventory.projects.contains(&scopes[3]));
        assert_eq!(inventory.can_save_scopes(), !slow);
        assert_eq!(inventory.approved_project_homes(&policy).is_ok(), !slow);
    }
}

#[tokio::test]
async fn project_directory_replacement_cannot_extend_an_approval() {
    let temp = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&temp);
    let db = crate::store::database_path(&profile);
    let _queue = super::super::open_queue(db.clone()).await.unwrap();
    let db = Connection::open(db).unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let project = profile.join("store");
    let identify = || RootScope {
        path: project.to_str().unwrap().into(),
        source_kind: SourceKind::ClaudeJsonl,
        source_scope_id: scope_at(&owner, SourceKind::ClaudeJsonl, &project).unwrap(),
    };
    fs::create_dir(&project).unwrap();
    let old = identify();
    assert!(project_store_matches(&db, &owner, &old).unwrap());
    fs::rename(&project, profile.join("old")).unwrap();
    fs::create_dir(&project).unwrap();
    let new = identify();
    assert_ne!(old.source_scope_id, new.source_scope_id);
    assert!(!project_store_matches(&db, &owner, &new).unwrap());
}

#[tokio::test]
async fn upgrade_requires_a_live_approved_sibling_for_each_folder_and_home() {
    use super::super::sources::RootPage;
    use antiburn_cloud_sync::policy::{FolderChoice, FolderRoutes, Workspace};

    let temp = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&temp);
    let store = Store::open(&profile).unwrap();
    let _queue = super::super::open_queue(crate::store::database_path(&profile))
        .await
        .unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let identify = |name: &str| {
        let path = profile.join(name);
        fs::create_dir_all(&path).unwrap();
        RootScope {
            path: path.to_str().unwrap().into(),
            source_kind: SourceKind::ClaudeJsonl,
            source_scope_id: scope_at(&owner, SourceKind::ClaudeJsonl, &path).unwrap(),
        }
    };
    let first = identify("one/first");
    let second = identify("two/second");
    let late = identify("one/late");
    let unknown = identify("three/unknown");
    let old = identify("one/replaced");
    fs::rename(&old.path, profile.join("retired")).unwrap();
    let replacement = identify("one/replaced");
    let choice = |id: &str, root: &RootScope| FolderChoice {
        id: id.into(),
        parent: None,
        decision: FolderDecision::Approved {
            workspace: Workspace {
                owner: owner.clone(),
                id: "personal".into(),
                membership_generation: None,
            },
            source_scopes: [root.source_scope_id.clone()].into(),
            inherited: false,
            routes: FolderRoutes::Full { origin: None },
        },
    };
    let mut policy = PolicySnapshot {
        revision: 1,
        choices: [
            ("a".into(), choice("a", &first)),
            ("b".into(), choice("b", &second)),
            ("c".into(), choice("c", &old)),
        ]
        .into(),
        approvals: Vec::new(),
    };
    let generation = store.repository_policy_snapshot().unwrap().generation;
    let mut inventory = Inventory::new(HashSet::new(), generation);
    // No location records exist yet. The unapproved projects arrive first.
    for page in [
        RootPage {
            roots: vec![late.clone(), unknown.clone(), replacement],
            complete: false,
            partial: false,
        },
        RootPage {
            roots: vec![first.clone(), second],
            complete: true,
            partial: false,
        },
    ] {
        inventory
            .admit_page(&store, &owner, page, &|| Some(()))
            .unwrap();
    }
    assert_eq!(
        inventory.approved_project_homes(&policy),
        Err(CoverageGap::SourceAccess)
    );
    policy.choices.remove("c");
    let homes = inventory.approved_project_homes(&policy).unwrap();
    let groups = inventory
        .projects_by_home(
            [
                late.source_scope_id.clone(),
                unknown.source_scope_id.clone(),
            ]
            .into(),
        )
        .unwrap();
    let home = &inventory.project_homes[&first.source_scope_id];
    assert_eq!(groups[home], vec![late.source_scope_id]);
    assert_eq!(homes[home], BTreeSet::from(["a".to_owned()]));
    assert!(!homes.contains_key(&inventory.project_homes[&unknown.source_scope_id]));

    // A surviving child cannot prove a replacement projects directory.
    fs::rename(profile.join("one"), profile.join("previous")).unwrap();
    fs::create_dir(profile.join("one")).unwrap();
    fs::rename(profile.join("previous/first"), &first.path).unwrap();
    let mut next = Inventory::new(HashSet::new(), generation);
    next.admit_page(
        &store,
        &owner,
        RootPage {
            roots: vec![identify("one/first"), identify("one/new")],
            complete: true,
            partial: false,
        },
        &|| Some(()),
    )
    .unwrap();
    assert!(next.coverage.gaps.contains(&CoverageGap::SourceAccess));
    assert!(!next.project_homes.contains_key(&first.source_scope_id));
}

#[tokio::test]
async fn restart_skips_finished_scopes_after_reordering_and_visits_new_stores() {
    let temp = tempfile::tempdir().unwrap();
    let db = crate::store::database_path(&crate::cloud::tests::desktop_profile(&temp));
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let queue = super::super::open_queue(db.clone()).await.unwrap();
    queue
        .set_inventory_coverage(&owner, 0, Coverage::default())
        .await
        .unwrap();
    for (scope, pending) in [("done", false), ("removed", false), ("partial", true)] {
        queue
            .submit_source_page(SourcePage {
                owner: owner.clone(),
                revision: 0,
                root: scope.into(),
                expected_sequence: 0,
                next_cursor: pending.then(|| "next".into()),
                coverage: Coverage {
                    discovering: pending,
                    gaps: BTreeSet::new(),
                },
                observations: Vec::new(),
            })
            .await
            .unwrap();
    }
    drop(queue);
    let queue = super::super::open_queue(db).await.unwrap();
    let mut complete = queue.finished_inventory_roots(&owner, 0).await.unwrap();
    assert_eq!(complete, BTreeSet::from(["done".into(), "removed".into()]));
    let mut inventory = Inventory::new(HashSet::new(), 0);
    for scope in ["partial", "new", "done"] {
        inventory.admit_root(
            &owner,
            RootScope {
                path: format!("/synthetic/{scope}"),
                source_kind: SourceKind::ClaudeJsonl,
                source_scope_id: scope.into(),
            },
        );
    }
    assert_eq!(
        inventory.pending_scopes(["partial", "done", "new"].into_iter(), &mut complete),
        BTreeSet::from(["partial", "new"])
    );
    assert!(!complete.contains("removed"));
    queue
        .set_inventory_coverage(
            &owner,
            0,
            Coverage {
                discovering: false,
                gaps: BTreeSet::from([CoverageGap::SourceAccess]),
            },
        )
        .await
        .unwrap();
    assert!(
        queue
            .finished_inventory_roots(&owner, 0)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn interrupted_store_resumes_the_committed_page_after_restart() {
    use super::super::open_queue;

    let temp = tempfile::tempdir().unwrap();
    let db = crate::store::database_path(&crate::cloud::tests::desktop_profile(&temp));
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let root = RootScope {
        path: crate::cloud::file_sources::provider_test_path(temp.path())
            .to_string_lossy()
            .into_owned(),
        source_scope_id: "store".into(),
        source_kind: SourceKind::CodexJsonl,
    };
    let queue = open_queue(db.clone()).await.unwrap();
    let committed = queue
        .submit_source_page(SourcePage {
            owner: owner.clone(),
            revision: 0,
            root: root.source_scope_id.clone(),
            expected_sequence: 0,
            next_cursor: Some("second-page".into()),
            coverage: Coverage {
                discovering: true,
                gaps: BTreeSet::from([CoverageGap::SourceAccess, CoverageGap::StorageUnavailable]),
            },
            observations: Vec::new(),
        })
        .await
        .unwrap();
    drop(queue);
    let queue = open_queue(db).await.unwrap();
    let resumed = RootScan::load(&queue, &owner, &root).await.unwrap();
    assert_eq!(resumed.checkpoint, committed.cursor);
    assert_eq!(resumed.checkpoint.cursor.as_deref(), Some("second-page"));
    assert!(resumed.checkpoint.coverage.discovering);

    let mut coverage = resumed.checkpoint.coverage;
    coverage.discovering = false;
    let last = queue
        .submit_source_page(SourcePage {
            owner: owner.clone(),
            revision: 0,
            root: root.source_scope_id.clone(),
            expected_sequence: resumed.checkpoint.sequence,
            next_cursor: None,
            coverage,
            observations: Vec::new(),
        })
        .await
        .unwrap();
    assert_eq!(
        finish_store(&last.cursor.coverage),
        Err(CoverageGap::StorageUnavailable)
    );
    let retry = RootScan::load(&queue, &owner, &root).await.unwrap();
    assert_eq!(retry.checkpoint.cursor, None);
    assert!(!retry.checkpoint.coverage.discovering);
}

#[test]
fn partial_listings_remain_visible_without_repeating_completed_stores() {
    let coverage = Coverage {
        discovering: false,
        gaps: BTreeSet::from([CoverageGap::IncompleteEvidence, CoverageGap::SourceAccess]),
    };
    assert_eq!(finish_store(&coverage), Ok(()));
    assert!(!coverage.is_complete());
}

#[test]
fn inventory_retries_only_missing_and_interrupted_stores() {
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let mut inventory = Inventory::new(HashSet::new(), 0);
    inventory.coverage.discovering = false;
    let root = |id: usize| RootScope {
        path: format!("/synthetic/{id}"),
        source_scope_id: format!("store-{id}"),
        source_kind: SourceKind::OpenCodeSqliteV2,
    };
    for id in 0..512 {
        inventory.admit_root(&owner, root(id));
    }
    inventory.admit_root(&owner, root(0));
    assert!(inventory.coverage.is_complete());
    inventory.admit_root(&owner, root(512));
    assert_eq!(inventory.roots.len(), 513);
    assert!(inventory.roots.contains_key("store-512"));

    let approved = ["store-0", "store-1", "store-2", "store-2"];
    let mut complete = BTreeSet::from(["store-0".to_owned(), "store-1".to_owned()]);
    inventory.roots.remove("store-1");
    assert_eq!(
        inventory.pending_scopes(approved.into_iter(), &mut complete),
        BTreeSet::from(["store-1", "store-2"])
    );
    complete.insert("store-2".to_owned());
    inventory.admit_root(&owner, root(1));
    assert_eq!(
        inventory.pending_scopes(approved.into_iter(), &mut complete),
        BTreeSet::from(["store-1"])
    );
    complete.insert("store-1".to_owned());
    assert!(
        inventory
            .pending_scopes(approved.into_iter(), &mut complete)
            .is_empty()
    );
    assert!(inventory.coverage.is_complete());
}

#[test]
fn spool_binding_recovers_the_original_scope_and_keeps_live_handle_ids() {
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let kind = SourceKind::CursorIdeComposer;
    let path = Path::new("/synthetic/workspace");
    let created = std::time::UNIX_EPOCH + Duration::from_secs(1234);
    let components = |dev| vec![(dev, 11, created), (dev, 22, created), (dev, 33, created)];
    let scope = |ids, binding| store_scope(&owner, kind, path, ids, binding).unwrap();
    let original = serde_json::to_vec(&(&owner, kind, path, components(7))).unwrap();
    let approved = format!(
        "source-v2-{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(original))
    );
    for current in [7, 8, 9] {
        let (recovered, handles) = scope(components(current), Some((7, current)));
        assert_eq!(recovered, approved);
        assert_eq!(handles, [(current, 11), (current, 22), (current, 33)]);
    }
    assert_ne!(scope(components(8), None).0, approved);
    assert_ne!(scope(components(8), Some((7, 9))).0, approved);
    assert_ne!(scope(components(7), Some((7, 9))).0, approved);
    let mut mixed = components(8);
    mixed[2].0 = 7;
    assert_ne!(scope(mixed, Some((7, 8))).0, approved);
    let mut replaced = components(8);
    replaced[1].2 += Duration::from_secs(1);
    assert_ne!(scope(replaced, Some((7, 8))).0, approved);
}

#[tokio::test(start_paused = true)]
async fn discovery_shares_a_time_budget_across_pages_and_caps_the_pause() {
    let mut started = tokio::time::Instant::now();
    let initial = started;
    tokio::time::advance(SCAN_SLICE / 2).await;
    pace_discovery(&mut started).await;
    assert_eq!(started, initial);
    tokio::time::advance(SCAN_SLICE / 2).await;
    pace_discovery(&mut started).await;
    assert!((SCAN_SLICE * 2..SCAN_SLICE * 3).contains(&(started - initial)));
    tokio::time::advance(Duration::from_secs(10)).await;
    let before = tokio::time::Instant::now();
    pace_discovery(&mut started).await;
    assert!((Duration::from_secs(1)..Duration::from_secs(2)).contains(&(started - before)));
}

#[cfg(windows)]
#[test]
fn linked_databases_cannot_gain_approval() {
    let temp = tempfile::tempdir().unwrap();
    let home = crate::cloud::file_sources::provider_test_path(temp.path());
    let path = home.join("opencode.db");
    fs::write(&path, b"synthetic store").unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let kind = SourceKind::OpenCodeSqliteV2;
    assert!(scope_at(&owner, kind, &path).is_ok());
    fs::hard_link(&path, home.join("alias.db")).unwrap();
    assert!(scope_at(&owner, kind, &path).is_err());
}

#[test]
fn codex_title_home_replacement_keeps_the_transcript_scope_but_loses_title_proof() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let home = root.join("codex");
    let sessions = home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-synthetic.jsonl");
    let id = "synthetic-session";
    fs::write(
        &rollout,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n"),
    )
    .unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let (scope, identities) =
        scope_with_identities(&owner, SourceKind::CodexJsonl, &sessions).unwrap();
    let proof = CodexTitleHome::admit(&sessions, identities[0]).unwrap();
    let index = home.join("session_index.jsonl");
    fs::write(&index, "{\"id\":\"synthetic-session\",\"thread_name\":\"Recorded title\",\"updated_at\":\"2026-01-01T00:00:00Z\"}\n").unwrap();
    let limits = Limits::default();
    let read = |proof: Option<&CodexTitleHome>| {
        antiburn_cloud_capture::reopen_codex(&rollout, id, &limits)
            .unwrap()
            .observe_title(
                &sessions,
                proof,
                &limits,
                &|_| true,
                "1.0.0",
                1_767_225_600_000,
            )
    };
    assert!(read(None).is_none());
    assert_eq!(read(Some(&proof)).unwrap().data["title"], "Recorded title");
    #[cfg(target_os = "macos")]
    let proof = {
        let current = identities[0].0;
        let saved = current + 1;
        let binding = Some((saved, current));
        let persisted = saved_title_home(proof.clone(), current, binding);
        assert!(read(Some(&persisted)).is_none());
        let recovered = live_title_home(&persisted, current, binding);
        assert_eq!(
            read(Some(&recovered)).unwrap().data["title"],
            "Recorded title"
        );
        assert_eq!(live_title_home(&persisted, current, None), persisted);
        assert_eq!(live_title_home(&persisted, current + 2, binding), persisted);
        recovered
    };

    let old_home = root.join("old-home");
    fs::rename(&home, &old_home).unwrap();
    fs::create_dir(&home).unwrap();
    fs::rename(old_home.join("sessions"), &sessions).unwrap();
    fs::copy(old_home.join("session_index.jsonl"), &index).unwrap();

    assert_eq!(
        scope_at(&owner, SourceKind::CodexJsonl, &sessions).unwrap(),
        scope
    );
    assert!(read(Some(&proof)).is_none());
}

#[test]
fn database_scope_survives_wal_updates_but_blocks_a_replacement_store() {
    let temporary = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temporary.path());
    let path = root.join("opencode.db");
    let store = Connection::open(&path).unwrap();
    let schema = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/cloud/six-routes/opencode/opencode.sql"
    ));
    store.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    store.execute_batch(schema).unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.com".into(),
        resource: "https://example.com".into(),
    };
    let scope = scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap();
    let locator = SourceLocator {
        pi_parent_ids: Vec::new(),
        format: CaptureSourceKind::OpenCodeSqliteV2,
        location: path.clone(),
        native_session_id: "synthetic-opencode-session".into(),
        native_agent_id: None,
        source_scope_id: scope.clone(),
    };
    store
        .execute("UPDATE session_v2 SET title = 'Synthetic change'", [])
        .unwrap();
    assert_eq!(matching_store(&owner, &locator).as_ref(), Some(&path));
    drop(store);
    // Reopen from just the reviewed source locator, as a new app install does.
    let reinstalled = antiburn_cloud_capture::reopen_opencode(
        &path,
        &locator.native_session_id,
        &Limits::default(),
    )
    .unwrap();
    assert!(matches_open_store(&owner, &locator, &reinstalled));
    assert_eq!(
        scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap(),
        scope
    );
    let copy = root.join("copy.db");
    fs::copy(&path, &copy).unwrap();
    assert_ne!(
        scope_at(&owner, SourceKind::OpenCodeSqliteV2, &copy).unwrap(),
        scope
    );
    let mut legacy_locator = locator.clone();
    legacy_locator.source_scope_id = "synthetic-legacy-scope".into();
    assert!(matching_store(&owner, &legacy_locator).is_none());

    fs::rename(&path, root.join("old.db")).unwrap();
    let replacement = Connection::open(&path).unwrap();
    replacement.execute_batch(schema).unwrap();
    let wrong_candidate = antiburn_cloud_capture::reopen_opencode(
        &path,
        &locator.native_session_id,
        &Limits::default(),
    )
    .unwrap();
    assert!(matching_store(&owner, &locator).is_none());
    assert_ne!(
        scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap(),
        scope
    );
    drop(replacement);
    fs::rename(&path, root.join("replacement.db")).unwrap();
    fs::rename(root.join("old.db"), &path).unwrap();
    assert_eq!(matching_store(&owner, &locator).as_ref(), Some(&path));
    assert!(!matches_open_store(&owner, &locator, &wrong_candidate));
    let original = antiburn_cloud_capture::reopen_opencode(
        &path,
        &locator.native_session_id,
        &Limits::default(),
    )
    .unwrap();
    assert!(matches_open_store(&owner, &locator, &original));
}
