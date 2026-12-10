use super::*;
use crate::cloud::folder_catalog::FolderId;
use serde_json::{Value, json};

fn folder(id: &str, parent: Option<&str>, access: FolderAccess) -> Folder {
    Folder {
        id: FolderId::from_saved(id),
        parent_id: parent.map(FolderId::from_saved),
        path: format!("/work/{id}").into(),
        access,
        has_git_marker: false,
    }
}

fn choices() -> Value {
    json!({
        "expectedRevision": "0",
        "mode": "onboarding",
        "selection": {
            "roots": [{ "folderId": "parent", "workspaceId": "personal" }],
            "assignments": { "child": "team" },
            "reviewedIds": ["parent", "child"],
        },
        "assignments": [
            { "folderId": "parent", "workspaceId": "personal", "assignment": "explicit" },
            { "folderId": "child", "workspaceId": "team", "assignment": "explicit" },
        ],
        "approveFolderIds": ["parent", "child"],
    })
}

fn folders() -> BTreeMap<String, Folder> {
    BTreeMap::from([
        ("parent".into(), folder("parent", None, FolderAccess::Ready)),
        (
            "child".into(),
            folder("child", Some("parent"), FolderAccess::Ready),
        ),
        (
            "new".into(),
            folder("new", Some("parent"), FolderAccess::Ready),
        ),
    ])
}

#[test]
fn save_keeps_the_reviewed_child_assignment() {
    let request: Confirmation = serde_json::from_value(choices()).unwrap();
    let approvals = verify(&folders(), &request).unwrap();
    assert_eq!(approvals, BTreeSet::from(["child".into(), "parent".into()]));
}

#[test]
fn replacing_an_inherited_approval_requires_a_new_approval_for_the_same_origin() {
    let mut request = choices();
    request["replacedCheckoutApprovals"] = json!({ "new": "child" });
    let request: Confirmation = serde_json::from_value(request).unwrap();
    assert!(verify(&folders(), &request).is_ok());

    let origin = RepositoryId("github.com/example/project".into());
    let previous = PolicySnapshot {
        choices: BTreeMap::from([(
            "new".into(),
            FolderChoice {
                id: "new".into(),
                parent: Some("parent".into()),
                decision: FolderDecision::Approved {
                    workspace: Workspace {
                        owner: antiburn_cloud_sync::policy::PolicyOwner {
                            resource: "https://example.test".into(),
                            issuer: "https://example.test".into(),
                            account_id: "example".into(),
                        },
                        id: "personal".into(),
                        membership_generation: None,
                    },
                    source_scopes: BTreeSet::from(["source".into()]),
                    inherited: true,
                    routes: FolderRoutes::Full {
                        origin: Some(origin.clone()),
                    },
                },
            },
        )]),
        ..PolicySnapshot::default()
    };
    let mut origins = BTreeMap::from([("new".into(), origin.clone())]);
    assert!(!request.replacement_origins_match(&previous, &origins));
    let fork = RepositoryId("github.com/example/fork".into());
    origins.insert("child".into(), fork.clone());
    assert!(!request.replacement_origins_match(&previous, &origins));
    origins.insert("new".into(), fork);
    assert!(!request.replacement_origins_match(&previous, &origins));
    origins.insert("new".into(), origin.clone());
    origins.insert("child".into(), origin);
    assert!(request.replacement_origins_match(&previous, &origins));

    let mut request = request;
    request.approve_folder_ids.retain(|id| id != "child");
    assert!(verify(&folders(), &request).is_err());
}

#[test]
fn save_rejects_redirected_and_unreviewed_children() {
    let mut redirected = choices();
    redirected["assignments"][1]["workspaceId"] = json!("personal");
    assert!(verify(&folders(), &serde_json::from_value(redirected).unwrap()).is_err());

    let mut unreviewed = choices();
    unreviewed["approveFolderIds"][1] = json!("new");
    assert!(verify(&folders(), &serde_json::from_value(unreviewed).unwrap()).is_err());
}

#[test]
fn save_requires_current_access_for_a_new_approval() {
    let mut folders = folders();
    folders.get_mut("child").unwrap().access = FolderAccess::Denied;
    let mut blocked = choices();
    blocked["assignments"][1]["blockedBy"] = json!("child");
    let request = serde_json::from_value(blocked.clone()).unwrap();
    assert!(verify(&folders, &request).is_err());

    blocked["approveFolderIds"] = json!(["parent"]);
    let request = serde_json::from_value(blocked).unwrap();
    assert_eq!(
        verify(&folders, &request).unwrap(),
        BTreeSet::from(["parent".into()])
    );
}
