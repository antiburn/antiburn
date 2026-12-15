use super::*;
use crate::cloud::folder_sync::catalog::SavedFolder;
use antiburn_cloud_sync::policy::{
    Approval, ApprovalRule, FolderChoice, FolderDecision, FolderRoutes, PolicyOwner, Workspace,
};
use std::{fs, process::Command};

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
    saved.folders.insert(
        id.into(),
        SavedFolder {
            path: folder.path,
            directory_id: Some(folder.id.as_str().into()),
        },
    );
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
    assert!(cwd_route(&cwd, &saved, &policy).await.is_err());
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
