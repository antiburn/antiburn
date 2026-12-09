use super::*;
use antiburn_cloud_sync::policy::FolderRoutes;

#[tokio::test]
async fn editor_revision_and_folder_approval_commit_together() {
    let directory = tempfile::tempdir().unwrap();
    let folder = directory.path().join("empty");
    tokio::fs::create_dir(&folder).await.unwrap();
    let database = directory.path().join("sessions.sqlite");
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
    let review = |path| {
        let id = "folder".to_owned();
        let scope = "pi-store".to_owned();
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
            folders: [(
                id.clone(),
                SavedFolder {
                    path,
                    directory_id: Some(id.clone()),
                },
            )]
            .into(),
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
        }
    };
    let approved_at = 1_800_000_000_000;
    let mut invalid = review(folder.clone());
    invalid.folders.get_mut("folder").unwrap().directory_id = Some("x".repeat(512 * 1024));
    let account = owner.clone();
    assert!(
        queue
            .write(move |tx| invalid.commit(tx, &account, approved_at))
            .await
            .is_err()
    );
    let (policy, saved, _, _) = load(&queue, &owner).await.unwrap();
    assert_eq!(saved.revision, 0);
    assert!(policy.approvals.is_empty());

    let first = review(folder.clone());
    let account = owner.clone();
    let receipt = queue
        .write(move |tx| first.commit(tx, &account, approved_at))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(receipt.revision, 1);
    assert_eq!(receipt.selection.roots[0].folder_id, "folder");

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
    let (policy, saved, _, _) = load(&queue, &owner).await.unwrap();
    assert_eq!(saved.revision, receipt.revision);
    assert!(!policy.approvals.is_empty());
    assert!(
        policy
            .approvals
            .iter()
            .all(|entry| entry.approved_at_ms == approved_at)
    );
}
