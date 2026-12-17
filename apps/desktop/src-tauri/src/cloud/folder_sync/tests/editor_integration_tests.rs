use super::*;
use antiburn_cloud_sync::policy::FolderRoutes;

#[test]
fn hint_queries_skip_unchanged_scan_events() {
    let mut status = crate::dto::ScanStatus::default();
    assert!(!scan_affects_hints(
        &serde_json::to_string(&status).unwrap()
    ));
    status.re_described = 1;
    assert!(scan_affects_hints(&serde_json::to_string(&status).unwrap()));
    status.re_described = 0;
    status.list_changed = true;
    assert!(scan_affects_hints(&serde_json::to_string(&status).unwrap()));
}

#[tokio::test(start_paused = true)]
async fn hint_notifications_coalesce_without_delaying_the_folder_recheck() {
    let changed = Notify::new();
    let start = Instant::now();
    let deadline = start + Duration::from_secs(7);
    changed.notify_one();
    changed.notify_one();
    assert!(!wait_for_hints(&changed, deadline).await);
    assert!((Duration::from_secs(5)..Duration::from_secs(6)).contains(&start.elapsed()));
    changed.notify_one();
    assert!(wait_for_hints(&changed, deadline).await);
    assert!(Instant::now() >= deadline);
}

#[test]
fn editor_availability_preserves_access_reasons_without_capture() {
    for worker_ready in [false, true] {
        for (access, expected) in [
            (Availability::DeviceAccess, "device-access"),
            (Availability::WorkspaceAccess, "workspace-access"),
        ] {
            let availability = access.with_capture_worker(worker_ready);
            assert_eq!(serde_json::to_value(availability).unwrap(), expected);
        }
    }
    let ready = Availability::Ready;
    assert_eq!(
        serde_json::to_value(ready.with_capture_worker(false)).unwrap(),
        "capture-unavailable"
    );
    assert_eq!(
        serde_json::to_value(ready.with_capture_worker(true)).unwrap(),
        "ready"
    );
}

#[tokio::test]
async fn codex_title_home_needs_a_scope_without_previous_approvals() {
    let directory = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .unwrap()
        .unwrap();
    let root = crate::cloud::tests::desktop_profile(&directory);
    let database = crate::store::database_path(&root);
    let queue = open_queue(database).await.unwrap();
    let owner = PolicyOwner {
        issuer: "https://auth.example.test".into(),
        resource: "https://api.example.test".into(),
        account_id: "account".into(),
    };
    let workspace = Workspace {
        owner: owner.clone(),
        id: "personal".into(),
        membership_generation: None,
    };
    let scope = "codex-store".to_owned();
    let save = |revision, folder_ids: &[&str], codex_title_homes| {
        let mut review = FolderReview {
            expected_revision: revision,
            policy_revision: revision,
            selection: Selection::default(),
            folders: BTreeMap::new(),
            choices: BTreeMap::new(),
            authority: SaveAuthority {
                workspaces: [workspace.clone()].into(),
                ..SaveAuthority::default()
            },
            codex_title_homes,
            onboarding: None,
        };
        for &folder_id in folder_ids {
            let id = folder_id.to_owned();
            review.selection.roots.push(selection::Root {
                folder_id: id.clone(),
                workspace_id: workspace.id.clone(),
            });
            review.selection.reviewed_ids.insert(id.clone());
            review.folders.insert(
                id.clone(),
                SavedFolder {
                    path: root.join(folder_id),
                },
            );
            review.choices.insert(
                id.clone(),
                FolderChoice {
                    id: id.clone(),
                    parent: None,
                    decision: FolderDecision::Approved {
                        workspace: workspace.clone(),
                        source_scopes: [scope.clone()].into(),
                        inherited: false,
                        routes: FolderRoutes::Full { origin: None },
                    },
                },
            );
            review.authority.folder_scopes.insert((id, scope.clone()));
        }
        let account = owner.clone();
        queue.write(move |tx| review.commit(tx, &account, 1_800_000_000_000 + revision))
    };

    save(0, &["first"], BTreeMap::new()).await.unwrap().unwrap();
    let (first_policy, _) = load(&queue, &owner).await.unwrap();
    let home = create_codex_title_home(root.to_owned()).await;
    let title_homes = BTreeMap::from([(scope.clone(), home)]);

    save(1, &["first", "second"], title_homes.clone())
        .await
        .unwrap()
        .unwrap();
    let (policy, saved) = load(&queue, &owner).await.unwrap();
    assert!(policy.approvals.iter().any(|entry| {
        entry.id == first_policy.approvals[0].id && entry.folders.contains("first")
    }));
    assert!(
        policy
            .approvals
            .iter()
            .any(|entry| entry.folders.contains("second"))
    );
    assert!(saved.codex_title_homes.is_empty());

    let ids = (0..9).map(|id| format!("ses_{id}")).collect::<Vec<_>>();
    let batch = opencode_inventory::publish(&queue, &owner, scope.clone(), 2, 0, ids.clone())
        .await
        .unwrap();
    save(2, &[], BTreeMap::new()).await.unwrap().unwrap();
    assert!(
        opencode_inventory::resume(&queue, scope.clone(), 2, 1, &batch.next.unwrap())
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        opencode_inventory::publish(&queue, &owner, scope.clone(), 2, 0, ids)
            .await
            .is_err()
    );
    let (policy, _) = load(&queue, &owner).await.unwrap();
    assert!(policy.approvals.is_empty());
    save(3, &["second"], title_homes.clone())
        .await
        .unwrap()
        .unwrap();
    let (policy, saved) = load(&queue, &owner).await.unwrap();
    assert_eq!(saved.codex_title_homes, title_homes);

    let scan_revision = policy.revision;
    let scan_can_read_title = || {
        let account = owner.clone();
        queue.read(move |tx| {
            Ok::<_, anyhow::Error>(observe::codex_title_policy_is_current(
                tx,
                &account,
                scan_revision,
            ))
        })
    };
    assert!(scan_can_read_title().await.unwrap());
    save(4, &[], BTreeMap::new()).await.unwrap().unwrap();
    assert!(!scan_can_read_title().await.unwrap());
}

async fn create_codex_title_home(
    directory: PathBuf,
) -> antiburn_cloud_capture::title::CodexTitleHome {
    use antiburn_cloud_capture::title::CodexTitleHome;
    tokio::task::spawn_blocking(move || {
        let sessions =
            crate::cloud::file_sources::provider_test_path(&directory).join("codex/sessions");
        std::fs::create_dir_all(&sessions).unwrap();
        #[cfg(unix)]
        let identity = {
            use std::os::unix::fs::MetadataExt;
            let metadata = sessions.metadata().unwrap();
            (metadata.dev(), metadata.ino())
        };
        #[cfg(windows)]
        let identity = {
            use antiburn_cloud_capture::windows::{open_source, queue_file_identity};
            queue_file_identity(&open_source(&sessions, true).unwrap()).unwrap()
        };
        CodexTitleHome::admit(&sessions, identity).unwrap()
    })
    .await
    .unwrap()
}

#[test]
fn workspace_checks_keep_the_latest_verified_membership() {
    let owner = PolicyOwner {
        issuer: "https://auth.example.test".into(),
        resource: "https://api.example.test".into(),
        account_id: "account".into(),
    };
    let team = Workspace {
        owner: owner.clone(),
        id: "team".into(),
        membership_generation: Some("old-membership".into()),
    };
    let mut account = Access {
        owner,
        generation: 1,
        access_revision: 1,
        grant: Binding {
            account_id: "account".into(),
            destination_id: "personal".into(),
            grant_id: "grant".into(),
            grant_expires_at: 100,
        },
        availability: Availability::Ready,
        workspaces: vec![
            EligibleWorkspace {
                workspace: crate::cloud::auth::Workspace {
                    id: "personal".into(),
                    name: "Personal".into(),
                    kind: WorkspaceKind::Personal,
                },
                membership_generation: None,
                github_organization: None,
            },
            EligibleWorkspace {
                workspace: crate::cloud::auth::Workspace {
                    id: team.id.clone(),
                    name: "Team".into(),
                    kind: WorkspaceKind::Team,
                },
                membership_generation: team.membership_generation.clone(),
                github_organization: None,
            },
        ],
    };

    let now = Instant::now();
    let mut editor = EditorAccess::default();
    let older = editor.start();
    let newer = editor.start();
    let previous_membership = account.clone();
    assert!(!previous_membership.has_destination_gap([&team]));
    account.workspaces[1].membership_generation = Some("new-membership".into());
    assert!(editor.finish(newer, &account, false, now));
    assert!(!editor.finish(older, &previous_membership, false, now));
    assert!(
        editor
            .cached(&account)
            .unwrap()
            .has_destination_gap([&team])
    );

    let failed = editor.start();
    account.availability = Availability::WorkspaceAccess;
    account.workspaces.clear();
    assert!(!account.has_destination_gap([&team]));
    let retry_at = now + INITIAL_EDITOR_RETRY_DELAY;
    assert!(!editor.finish(failed, &account, true, now));
    assert!(editor.end(failed));
    assert!(
        editor
            .cached_for_read(&account, now)
            .unwrap()
            .has_destination_gap([&team])
    );
    assert!(editor.cached_for_read(&account, retry_at).is_none());
    let refreshing = editor.start();
    assert!(
        editor
            .cached_for_read(&account, retry_at)
            .unwrap()
            .has_destination_gap([&team])
    );
    let mut replacement = account.clone();
    replacement.grant.grant_id = "replacement".into();
    assert!(editor.cached_for_read(&replacement, retry_at).is_none());
    let mut signed_in_again = account.clone();
    signed_in_again.generation += 1;
    assert!(editor.cached_for_read(&signed_in_again, retry_at).is_none());

    // The same grant can resume with only Personal access.
    let resumed = Access {
        access_revision: account.access_revision + 1,
        availability: Availability::Ready,
        workspaces: vec![previous_membership.workspaces[0].clone()],
        ..account
    };
    assert!(editor.cached_for_read(&resumed, retry_at).is_none());
    assert!(editor.end(refreshing));
    let refreshed = editor.start();
    assert!(editor.finish(refreshed, &resumed, false, now));
    assert!(!editor.finish(older, &previous_membership, false, now));
    let cached = editor.cached(&resumed).unwrap();
    assert!(cached.has_destination_gap([&team]));
    assert_eq!(cached.workspaces.len(), 1);
    assert_eq!(cached.workspaces[0].workspace.id, "personal");
    assert!(editor.cached(&previous_membership).is_none());
}

fn ready_access() -> Access {
    Access {
        owner: PolicyOwner {
            issuer: "https://auth.example.test".into(),
            resource: "https://api.example.test".into(),
            account_id: "account".into(),
        },
        generation: 1,
        access_revision: 1,
        grant: Binding {
            account_id: "account".into(),
            destination_id: "personal".into(),
            grant_id: "grant".into(),
            grant_expires_at: 100,
        },
        availability: Availability::Ready,
        workspaces: Vec::new(),
    }
}

#[tokio::test]
async fn dropped_editor_check_wakes_reads_without_a_result() {
    let host = Host::new(Path::new(""));
    let check = EditorCheck {
        host: &host,
        id: host.editor_access().start(),
    };
    let done = host.editor_check_done.notified();

    drop(check);

    tokio::time::timeout(Duration::from_secs(1), done)
        .await
        .unwrap();
    let editor = host.editor_access();
    assert!(!editor.checking);
    assert!(editor.cached(&ready_access()).is_none());
}

#[test]
fn editor_backs_off_after_transient_failures_and_resets_after_recovery() {
    let ready = ready_access();
    for availability in [
        Availability::WorkspaceAccess,
        Availability::CaptureUnavailable,
    ] {
        let mut now = Instant::now();
        let mut editor = EditorAccess::default();
        let failed = Access {
            availability,
            ..ready.clone()
        };
        for seconds in [5, 10, 20, 30, 30] {
            let check = editor.start();
            editor.finish(check, &failed, true, now);
            assert!(editor.end(check));
            let retry_at = now + Duration::from_secs(seconds);
            assert_eq!(editor.retry.unwrap().at, retry_at);
            assert!(editor.cached_for_read(&ready, now).is_some());
            assert!(editor.cached_for_read(&ready, retry_at).is_none());
            now = retry_at;
        }

        let retry = editor.start();
        assert!(editor.finish(retry, &ready, false, now));
        assert!(!editor.finish(retry - 1, &failed, true, now));
        assert!(editor.retry.is_none());
        let cached = editor
            .cached_for_read(&ready, now + MAX_EDITOR_RETRY_DELAY)
            .unwrap();
        assert!(cached.availability == Availability::Ready);

        let next_failure = editor.start();
        editor.finish(next_failure, &failed, true, now);
        assert_eq!(editor.retry.unwrap().at, now + INITIAL_EDITOR_RETRY_DELAY);

        let mut replacement = failed.clone();
        replacement.grant.grant_id = "replacement".into();
        let replacement_failure = editor.start();
        editor.finish(replacement_failure, &replacement, true, now);
        assert_eq!(editor.retry.unwrap().at, now + INITIAL_EDITOR_RETRY_DELAY);
        assert!(editor.cached(&ready).is_none());
    }
}

#[test]
fn editor_notifies_account_when_a_check_loses_its_session() {
    use crate::cloud::{auth::HttpTransport, state::StateStore, tests::MemoryVault};

    let directory = tempfile::tempdir().unwrap();
    let mut engine = Engine::new(
        None,
        Box::new(std::sync::Arc::new(MemoryVault::default())),
        Box::new(HttpTransport),
        StateStore::new(directory.path()),
    );
    let access = ready_access();
    for (status, expected) in [
        (AuthStatus::SignedIn, "Cloud is reconnecting."),
        (AuthStatus::Offline, "Cloud access changed."),
        (
            AuthStatus::ReauthRequired,
            "Cloud workspace sign-in required.",
        ),
    ] {
        engine.status = status;
        let mut notified = false;
        assert_eq!(
            access
                .verify_check(&engine, || notified = true)
                .unwrap_err(),
            expected
        );
        assert!(notified);
    }
}

#[tokio::test]
async fn editor_revision_and_folder_approval_commit_together() {
    let directory = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&directory);
    let folder = profile.join("empty");
    tokio::fs::create_dir(&folder).await.unwrap();
    let database = crate::store::database_path(&profile);
    let store = crate::store::Store::open(&profile).unwrap();
    store.initialize_cloud_setup().unwrap();
    store
        .update_cloud_draft("account", "personal", |_| {
            Ok(Some(r#"{"screen":"folders"}"#.into()))
        })
        .unwrap();
    let queue = open_queue(database.clone()).await.unwrap();
    let owner = PolicyOwner {
        issuer: "https://auth.example.test".into(),
        resource: "https://api.example.test".into(),
        account_id: "account".into(),
    };
    let workspace = Workspace {
        owner: owner.clone(),
        id: "personal".into(),
        membership_generation: None,
    };
    let binding = Binding {
        account_id: owner.account_id.clone(),
        destination_id: workspace.id.clone(),
        grant_id: "grant-1".into(),
        grant_expires_at: 1_800_000_100,
    };
    let title_homes = BTreeMap::from([(
        "codex-store".to_owned(),
        create_codex_title_home(profile).await,
    )]);
    let review = |path| {
        let id = "folder".to_owned();
        let scope = "codex-store".to_owned();
        FolderReview {
            expected_revision: 0,
            policy_revision: 0,
            selection: Selection {
                roots: vec![selection::Root {
                    folder_id: id.clone(),
                    workspace_id: workspace.id.clone(),
                }],
                reviewed_ids: [id.clone()].into(),
                ..Selection::default()
            },
            folders: [(id.clone(), SavedFolder { path })].into(),
            choices: [(
                id.clone(),
                FolderChoice {
                    id: id.clone(),
                    parent: None,
                    decision: FolderDecision::Approved {
                        workspace: workspace.clone(),
                        source_scopes: [scope.clone()].into(),
                        inherited: false,
                        routes: FolderRoutes::Full { origin: None },
                    },
                },
            )]
            .into(),
            authority: SaveAuthority {
                workspaces: [workspace.clone()].into(),
                folder_scopes: [(id, scope)].into(),
                ..SaveAuthority::default()
            },
            codex_title_homes: title_homes.clone(),
            onboarding: Some(binding.clone()),
        }
    };
    let approved_at = 1_800_000_000_000;
    let expired = review(folder.clone());
    let account = owner.clone();
    assert!(
        queue
            .write(move |tx| expired.commit(tx, &account, 1_800_000_100_000))
            .await
            .unwrap()
            .is_none()
    );
    assert!(load(&queue, &owner).await.unwrap().0.approvals.is_empty());
    let mut invalid = review(folder.clone());
    invalid
        .folders
        .get_mut("folder")
        .unwrap()
        .path
        .push("x".repeat(512 * 1024));
    let account = owner.clone();
    assert!(
        queue
            .write(move |tx| invalid.commit(tx, &account, approved_at))
            .await
            .is_err()
    );
    let (policy, saved) = load(&queue, &owner).await.unwrap();
    assert_eq!(saved.revision, 0);
    assert!(policy.approvals.is_empty());
    assert_eq!(
        store.cloud_draft("account", "personal").unwrap().as_deref(),
        Some(r#"{"screen":"folders"}"#)
    );

    // A failed completion write rolls back the earlier selection and approval.
    let account = owner.clone();
    let first = review(folder.clone());
    queue
        .write(move |tx| {
            tx.execute_batch(
                "CREATE TRIGGER reject_completion BEFORE UPDATE ON cloud_onboarding_draft
             BEGIN SELECT RAISE(ABORT, 'synthetic completion failure'); END;",
            )?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
    assert!(
        queue
            .write(move |tx| first.commit(tx, &account, approved_at))
            .await
            .is_err()
    );
    let (policy, saved) = load(&queue, &owner).await.unwrap();
    assert_eq!(saved.revision, 0);
    assert!(policy.approvals.is_empty());
    queue
        .write(move |tx| {
            tx.execute_batch("DROP TRIGGER reject_completion")?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();

    let first = review(folder.clone());
    let account = owner.clone();
    // Start syncing while a scan owns the writer. A pending save must not
    // publish completion or require another click when the writer releases.
    let mut writer = rusqlite::Connection::open(&database).unwrap();
    let transaction = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    let mut save = std::pin::pin!(queue.write(move |tx| first.commit(tx, &account, approved_at)));
    assert!(
        tokio::time::timeout(std::time::Duration::from_millis(100), &mut save)
            .await
            .is_err()
    );
    assert_eq!(
        store.cloud_draft("account", "personal").unwrap().as_deref(),
        Some(r#"{"screen":"folders"}"#)
    );
    transaction.commit().unwrap();
    let receipt = save.await.unwrap().unwrap();
    assert_eq!(receipt.revision, 1);
    assert_eq!(receipt.selection.roots[0].folder_id, "folder");
    let complete = SavedDraft::decode(store.cloud_draft("account", "personal").unwrap()).unwrap();
    assert!(complete.screen_for(&binding.draft_grant()) == Screen::Complete);
    let replacement = DraftGrantBinding {
        grant_id: "grant-2".into(),
        grant_expires_at: binding.grant_expires_at,
    };
    assert!(complete.screen_for(&replacement) == Screen::Identity);

    let queue = open_queue(database).await.unwrap();
    let stale = review(folder);
    let account = owner.clone();
    assert!(
        queue
            .write(move |tx| stale.commit(tx, &account, approved_at + 1000))
            .await
            .unwrap()
            .is_none()
    );
    let (policy, saved) = load(&queue, &owner).await.unwrap();
    assert_eq!(saved.revision, receipt.revision);
    assert_eq!(saved.codex_title_homes, title_homes);
    assert!(!policy.approvals.is_empty());
    assert!(
        policy
            .approvals
            .iter()
            .all(|entry| entry.approved_at_ms == approved_at)
    );
}
