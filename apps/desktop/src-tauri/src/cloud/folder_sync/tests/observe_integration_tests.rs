use super::*;
use crate::cloud::folder_catalog::inspect_folder;
use crate::cloud::folder_sync::catalog::SavedFolder;
use antiburn_cloud_sync::policy::{
    Approval, ApprovalRule, FolderChoice, FolderDecision, FolderRoutes, PolicyOwner, Workspace,
    route_paths_equal,
};
use std::{collections::HashSet, fs, process::Command};

const SOURCE_SCOPE: &str = "source";

fn workspace(id: &str) -> Workspace {
    Workspace {
        owner: PolicyOwner {
            account_id: "account".into(),
            resource: "https://cloud.example".into(),
            issuer: "https://cloud.example".into(),
        },
        id: id.into(),
        membership_generation: (id == "team").then(|| "membership".into()),
    }
}

fn approved(workspace: Workspace) -> FolderDecision {
    FolderDecision::Approved {
        workspace,
        source_scopes: [SOURCE_SCOPE.into()].into(),
        inherited: false,
        routes: FolderRoutes::Full { origin: None },
    }
}

async fn save_choice(
    saved: &mut SavedEditor,
    policy: &mut PolicySnapshot,
    path: &Path,
    id: &str,
    decision: FolderDecision,
) {
    let folder = inspect_folder(path, &HashSet::new()).await;
    assert_eq!(folder.access, FolderAccess::Ready);
    saved
        .folders
        .insert(id.into(), SavedFolder { path: folder.path });
    policy.choices.insert(
        id.into(),
        FolderChoice {
            id: id.into(),
            parent: None,
            decision,
        },
    );
}

fn resolve_routes(policy: &PolicySnapshot, routes: Vec<RouteEvidence>) -> Vec<Workspace> {
    let Routing::Matched(destinations) = resolve(
        policy,
        &SourceEvidence {
            source_scope: SOURCE_SCOPE.into(),
            read_at_ms: 10,
            activity: Some(Activity {
                id: "activity".into(),
                unix_millis: 10,
                first_read_at_ms: 10,
            }),
            routes,
            routes_complete: true,
        },
    ) else {
        panic!("expected resolved routes");
    };
    destinations.into_keys().collect()
}

#[tokio::test]
async fn discovery_rechecks_an_opencode_receipt_when_only_the_parent_changes() {
    use crate::cloud::folder_sync::sources::ProviderScan;
    use crate::store::cloud_capture::{RootScope, SourceKind};
    use antiburn_cloud_sync::policy::{Coverage, SaveAuthority};
    use antiburn_cloud_sync::queue::{LookupAcceptance, SourcePage};
    const SESSION: &str = "synthetic-opencode-session";
    const READ_AT: i64 = 1_767_225_609_000;
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let database = root.join("opencode.db");
    let sql = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/cloud/six-routes/opencode/opencode.sql"
    ));
    let db = rusqlite::Connection::open(&database).unwrap();
    db.execute_batch(&sql.replace(
        "__SYNTHETIC_PROJECT__",
        &project.to_str().unwrap().replace('\'', "''"),
    ))
    .unwrap();
    let scan = ProviderScan::new(RootScope {
        path: database.to_str().unwrap().into(),
        source_kind: SourceKind::OpenCodeSqliteV2,
        source_scope_id: SOURCE_SCOPE.into(),
    })
    .unwrap();
    let profile = crate::cloud::tests::desktop_profile(&temp);
    let queue = super::super::open_queue(crate::store::database_path(&profile))
        .await
        .unwrap();
    let destination = workspace("personal");
    let owner = &destination.owner;
    let mut saved = SavedEditor::default();
    let mut draft = PolicySnapshot::default();
    save_choice(
        &mut saved,
        &mut draft,
        &project,
        "project",
        approved(destination.clone()),
    )
    .await;
    let policy = queue
        .save_policy(
            owner,
            0,
            draft.choices,
            SaveAuthority {
                workspaces: [destination.clone()].into(),
                folder_scopes: [("project".into(), SOURCE_SCOPE.into())].into(),
                ..Default::default()
            },
            READ_AT,
        )
        .await
        .unwrap();
    let mut original = None;
    let mut linked = None;
    for sequence in 0..3 {
        let parent = (sequence > 0).then_some("synthetic-opencode-parent");
        db.execute(
            "UPDATE session_v2 SET parent_id = ?1, fork_session_id = NULL WHERE id = ?2",
            (parent, SESSION),
        )
        .unwrap();
        let limits = Limits::default();
        let mut page = scan
            .read_opencode_page(&[SESSION.into()], None, &limits, &|| true, &|_, _| false)
            .unwrap();
        let source = page.sources.pop().unwrap();
        let fence = queue
            .begin_observation(owner, source.source_id())
            .await
            .unwrap()
            .unwrap();
        let read = read_source(source, &limits, &|| true).unwrap();
        let mut pending = prepare(
            (read, READ_AT + sequence, None),
            &saved,
            &policy,
            fence,
            &queue,
        )
        .await
        .unwrap();
        let observation = &mut pending.observation;
        let digest = observation.lookup_digest().unwrap();
        let facts = (
            observation.source_id.clone(),
            observation.evidence.activity.clone(),
        );
        if sequence == 0 {
            original = Some((facts, digest.clone()));
            queue
                .restore_acceptances(
                    policy.revision,
                    vec![LookupAcceptance {
                        workspace: destination.clone(),
                        source_id: observation.source_id.clone(),
                        activity_sha256: digest,
                        capture_id: "prior".into(),
                        source_fingerprint: "a".repeat(64),
                    }],
                )
                .await
                .unwrap();
            assert!(queue.apply_lookup(&policy, observation).await.unwrap());
        } else {
            let (prior, old_digest) = original.as_ref().unwrap();
            assert_eq!(&facts, prior);
            assert_ne!(&digest, old_digest);
            assert_eq!(&digest, linked.get_or_insert(digest.clone()));
            assert!(!observation.verified_no_work);
            assert!(!queue.apply_lookup(&policy, observation).await.unwrap());
        }
        let observation = measure(pending, limits, &BlockingWork::default()).await;
        let result = queue
            .submit_source_page(SourcePage {
                owner: owner.clone(),
                revision: policy.revision,
                root: SOURCE_SCOPE.into(),
                expected_sequence: sequence,
                next_cursor: None,
                coverage: Coverage {
                    discovering: false,
                    gaps: Default::default(),
                },
                observations: vec![observation],
            })
            .await
            .unwrap();
        assert_eq!(result.new_deliveries, usize::from(sequence == 1));
    }
}

#[tokio::test]
async fn nested_cwd_routes_to_the_nearest_reviewed_folder_without_crossing_a_checkout() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let child = root.join("private");
    let cwd = child.join("src");
    fs::create_dir_all(&cwd).unwrap();
    let mut saved = SavedEditor::default();
    let mut policy = PolicySnapshot::default();
    for (index, (path, id, workspace)) in [
        (&root, "root", workspace("personal")),
        (&child, "private", workspace("team")),
    ]
    .into_iter()
    .enumerate()
    {
        save_choice(
            &mut saved,
            &mut policy,
            path,
            id,
            approved(workspace.clone()),
        )
        .await;
        policy.approvals.push(Approval {
            id: index as i64 + 1,
            workspace,
            source_scope: SOURCE_SCOPE.into(),
            rule: ApprovalRule::OwnedCwd(id.into()),
            approved_at_ms: 10,
            folders: [id.into()].into(),
        });
    }

    let CwdRoute { routes, proofs } = cwd_route(&cwd, &saved, &policy).await.unwrap().unwrap();
    let RouteEvidence::OwnedCwd(evidence) = &routes[0] else {
        panic!("expected CWD evidence");
    };
    assert_eq!(&evidence.folders[1..3], ["private", "root"]);
    assert!(route_paths_equal(&proofs[1].path, &child));
    assert_eq!(resolve_routes(&policy, routes.clone()), [workspace("team")]);
    policy.choices.get_mut("private").unwrap().decision = FolderDecision::Excluded;
    assert!(resolve_routes(&policy, routes).is_empty());

    assert!(
        Command::new("git")
            .args(["init", "--quiet"])
            .arg(&cwd)
            .status()
            .unwrap()
            .success()
    );
    let CwdRoute { routes, proofs } = cwd_route(&cwd, &saved, &policy).await.unwrap().unwrap();
    assert_eq!(proofs.len(), 1);
    assert!(proofs[0].checkout_root);
    assert!(resolve_routes(&policy, routes).is_empty());
}

#[tokio::test]
async fn legacy_editor_reopens_twice_without_changing_approvals_or_child_routes() {
    use crate::cloud::folder_sync::selection::{Root, restore};
    let temp = tempfile::tempdir().unwrap();
    let home = crate::cloud::file_sources::provider_test_path(temp.path());
    let parent = home.join("dev");
    let mut policy = PolicySnapshot {
        revision: 3,
        ..Default::default()
    };
    let mut saved = SavedEditor {
        revision: 7,
        ..Default::default()
    };
    saved.selection.roots.push(Root {
        folder_id: "dev".into(),
        workspace_id: "personal".into(),
    });
    for index in 0..=10 {
        let id = if index == 0 {
            "dev".to_owned()
        } else {
            format!("child-{index}")
        };
        let path = if index == 0 {
            parent.clone()
        } else {
            parent.join(&id)
        };
        fs::create_dir_all(&path).unwrap();
        saved.selection.reviewed_ids.insert(id.clone());
        let decision = if index == 10 {
            saved.selection.excluded_ids.insert(id.clone());
            FolderDecision::Excluded
        } else {
            let destination = if index == 1 {
                saved
                    .selection
                    .assignments
                    .insert(id.clone(), "team".into());
                workspace("team")
            } else {
                workspace("personal")
            };
            policy.approvals.push(Approval {
                id: index + 1,
                workspace: destination.clone(),
                source_scope: SOURCE_SCOPE.into(),
                rule: ApprovalRule::OwnedCwd(id.clone()),
                approved_at_ms: 10,
                folders: [id.clone()].into(),
            });
            approved(destination)
        };
        save_choice(&mut saved, &mut policy, &path, &id, decision).await;
    }
    let mut legacy = serde_json::to_value(&saved).unwrap();
    legacy["folders"]["dev"]["directory_id"] = "old-device-key".into();
    let original = policy.clone();
    fs::rename(&parent, home.join("moved")).unwrap();
    assert!(cwd_route(&parent, &saved, &policy).await.unwrap().is_none());
    let moved = cwd_route(&home.join("moved"), &saved, &policy)
        .await
        .unwrap()
        .unwrap();
    assert!(resolve_routes(&policy, moved.routes).is_empty());
    for entry in saved.folders.values() {
        fs::create_dir_all(&entry.path).unwrap();
    }
    for _ in 0..2 {
        let mut reopened: SavedEditor = serde_json::from_value(legacy.clone()).unwrap();
        restore(&mut policy, &mut reopened);
        assert_eq!(policy, original);
        assert_eq!(
            serde_json::to_value(&reopened).unwrap(),
            serde_json::to_value(&saved).unwrap()
        );
        for (id, entry) in &reopened.folders {
            let route = cwd_route(&entry.path, &reopened, &policy)
                .await
                .unwrap()
                .unwrap();
            let expected = match id.as_str() {
                "child-10" => vec![],
                "child-1" => vec![workspace("team")],
                _ => vec![workspace("personal")],
            };
            assert_eq!(resolve_routes(&policy, route.routes), expected);
        }
    }
}

#[tokio::test]
async fn equivalent_rows_collapse_but_a_conflict_needs_review_and_an_exclusion_wins() {
    use crate::cloud::folder_sync::selection::{Root, restore};
    let temp = tempfile::tempdir().unwrap();
    let path = crate::cloud::file_sources::provider_test_path(temp.path());
    let mut saved = SavedEditor::default();
    let mut policy = PolicySnapshot::default();
    for id in ["original", "duplicate"] {
        save_choice(
            &mut saved,
            &mut policy,
            &path,
            id,
            approved(workspace("personal")),
        )
        .await;
        saved.selection.roots.push(Root {
            folder_id: id.into(),
            workspace_id: "personal".into(),
        });
        saved.selection.reviewed_ids.insert(id.into());
        policy.approvals.push(Approval {
            id: if id == "original" { 1 } else { 2 },
            workspace: workspace("personal"),
            source_scope: SOURCE_SCOPE.into(),
            rule: ApprovalRule::OwnedCwd(id.into()),
            approved_at_ms: if id == "original" { 5 } else { 10 },
            folders: [id.into()].into(),
        });
    }
    let route = cwd_route(&path, &saved, &policy).await.unwrap().unwrap();
    assert_eq!(
        resolve_routes(&policy, route.routes),
        [workspace("personal")]
    );
    let mut editor = saved.clone();
    let mut snapshot = policy.clone();
    restore(&mut snapshot, &mut editor);
    assert_eq!(editor.selection.roots.len(), 1);
    assert_eq!(editor.selection.roots[0].folder_id, "original");
    assert_eq!(snapshot.approvals, policy.approvals);
    policy.choices.get_mut("duplicate").unwrap().decision = approved(workspace("team"));
    assert!(cwd_route(&path, &saved, &policy).await.is_err());
    let mut editor = saved.clone();
    let mut snapshot = policy.clone();
    restore(&mut snapshot, &mut editor);
    assert!(matches!(
        snapshot.choices["original"].decision,
        FolderDecision::Blocked { .. }
    ));
    assert_eq!(editor.folders.len(), 1);
    policy.choices.get_mut("duplicate").unwrap().decision = FolderDecision::Excluded;
    let route = cwd_route(&path, &saved, &policy).await.unwrap().unwrap();
    assert!(resolve_routes(&policy, route.routes).is_empty());
    restore(&mut policy, &mut saved);
    assert!(saved.selection.excluded_ids.contains("duplicate"));
    assert_eq!(saved.folders.len(), 1);
}

#[tokio::test]
async fn live_origin_matches_an_alternate_checkout_until_a_saved_child_controls_it() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let checkout = root.join("alternate");
    let child = checkout.join("private");
    let cwd = child.join("src");
    fs::create_dir_all(&cwd).unwrap();
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args(["init", "--quiet"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(&checkout)
            .args([
                "remote",
                "add",
                "origin",
                "https://github.com/example/project.git"
            ])
            .status()
            .unwrap()
            .success()
    );
    let mut saved = SavedEditor::default();
    let mut policy = PolicySnapshot {
        approvals: vec![Approval {
            id: 1,
            workspace: workspace("personal"),
            source_scope: SOURCE_SCOPE.into(),
            rule: ApprovalRule::Origin(RepositoryId("github.com/example/project".into())),
            approved_at_ms: 10,
            folders: ["checkout".into()].into(),
        }],
        ..Default::default()
    };

    let initial = cwd_route(&cwd, &saved, &policy).await.unwrap().unwrap();
    assert_eq!(
        resolve_routes(&policy, initial.routes),
        [workspace("personal")]
    );
    save_choice(
        &mut saved,
        &mut policy,
        &child,
        "private",
        approved(workspace("team")),
    )
    .await;
    let reviewed = cwd_route(&cwd, &saved, &policy).await.unwrap().unwrap();
    assert!(resolve_routes(&policy, reviewed.routes).is_empty());
}

#[tokio::test]
async fn replacement_ancestor_does_not_fall_back_to_an_enclosing_approval() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let child = root.join("private");
    let cwd = child.join("src");
    fs::create_dir_all(&cwd).unwrap();
    let mut saved = SavedEditor::default();
    let mut policy = PolicySnapshot::default();
    save_choice(
        &mut saved,
        &mut policy,
        &child,
        "private",
        FolderDecision::Excluded,
    )
    .await;
    fs::rename(&child, root.join("original")).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    let route = cwd_route(&cwd, &saved, &policy).await.unwrap().unwrap();
    let RouteEvidence::OwnedCwd(evidence) = &route.routes[0] else {
        panic!("expected CWD")
    };
    assert_eq!(evidence.folders[1], "private");
    assert!(resolve_routes(&policy, route.routes).is_empty());
}

#[tokio::test]
async fn historical_pi_origin_cannot_bypass_a_saved_ancestor_choice() {
    use antiburn_cloud_capture::routing::{RecordedGitOrigin, ToolRecordBinding};

    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let child = root.join("private");
    let cwd = child.join("gone/src");
    fs::create_dir(&child).unwrap();
    let origin = RepositoryId("github.com/example/project".into());
    let proof = RecordedGitOrigin {
        fetch_url: "https://github.com/example/project".into(),
        recorded_cwd: Some(cwd.clone()),
        tool: ToolRecordBinding {
            call_entry_id: "entry".into(),
            call_id: "call".into(),
            result_entry_id: "result".into(),
        },
    };
    let mut saved = SavedEditor::default();
    let mut policy = PolicySnapshot {
        approvals: vec![Approval {
            id: 1,
            workspace: workspace("personal"),
            source_scope: SOURCE_SCOPE.into(),
            rule: ApprovalRule::Origin(origin.clone()),
            approved_at_ms: 10,
            folders: ["checkout".into()].into(),
        }],
        ..Default::default()
    };
    let destinations = |saved: &SavedEditor, policy: &PolicySnapshot| {
        resolve_routes(
            policy,
            vec![RouteEvidence::PiOrigin(
                historical_origin_route(&cwd, saved, policy, origin.clone()),
                proof.clone(),
            )],
        )
    };
    assert_eq!(destinations(&saved, &policy), [workspace("personal")]);
    save_choice(
        &mut saved,
        &mut policy,
        &child,
        "private",
        approved(workspace("team")),
    )
    .await;
    assert!(destinations(&saved, &policy).is_empty());
    policy.choices.get_mut("private").unwrap().decision = FolderDecision::Excluded;
    assert!(destinations(&saved, &policy).is_empty());
}
