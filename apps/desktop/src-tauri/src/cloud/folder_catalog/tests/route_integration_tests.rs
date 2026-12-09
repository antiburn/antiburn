use super::*;
use antiburn_cloud_capture::{CaptureIdentity, CaptureSourceKind, SourceLocator};
use antiburn_cloud_sync::{
    policy::RepositoryId,
    queue::{LiveOriginProof, Service},
};
use std::{fs, os::unix::fs::symlink, process::Command};

fn delivery(path: &Path) -> Delivery {
    Delivery {
        identity: CaptureIdentity {
            capture_id: "capture".into(),
            account_id: "account".into(),
            destination_id: "workspace".into(),
            source_id: "source".into(),
        },
        service: Service {
            resource: "https://cloud.example".into(),
            issuer: "https://cloud.example".into(),
        },
        membership_generation: None,
        locator: SourceLocator {
            format: CaptureSourceKind::PiJsonl,
            location: path.join("session.jsonl"),
            native_session_id: "session".into(),
            native_agent_id: None,
            source_scope_id: "scope".into(),
        },
        source_version: "version".into(),
        activity_key: "activity".into(),
        activity_at_ms: 10,
        approval_ids: [1].into(),
        approved_folders: vec![path.to_owned()],
        folder_proofs: Vec::new(),
        live_origins: Vec::new(),
        pi_origin_cwd: None,
        recorded_cwds: None,
        pi_origin_revision: None,
    }
}

#[tokio::test]
async fn saved_delivery_checks_identity_and_checkout_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("project");
    fs::create_dir(&path).unwrap();
    let mut delivery = delivery(&path);
    let grants = HashSet::new();
    assert!(!verify_delivery_folders(&delivery, &grants));

    delivery.folder_proofs = inspect_route_folders(path.clone(), None).await.unwrap();
    assert!(verify_delivery_folders(&delivery, &grants));
    fs::create_dir(path.join(".git")).unwrap();
    assert!(!verify_delivery_folders(&delivery, &grants));
    fs::remove_dir(path.join(".git")).unwrap();
    assert!(verify_delivery_folders(&delivery, &grants));

    fs::rename(&path, root.join("original")).unwrap();
    fs::create_dir(&path).unwrap();
    assert!(!verify_delivery_folders(&delivery, &grants));
}

#[tokio::test]
async fn historical_cwd_must_be_missing_instead_of_a_link_or_a_replacement() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("gone");
    let cwd = path.join("project");
    let mut delivery = delivery(&cwd);
    delivery.approved_folders.clear();
    delivery.pi_origin_cwd = Some(cwd.clone());
    delivery.pi_origin_revision = Some(1);
    let grants = HashSet::new();

    assert!(missing_route_folder(cwd.clone()).await);
    assert!(verify_delivery_folders(&delivery, &grants));
    symlink(root.join("missing-target"), &path).unwrap();
    assert!(!missing_route_folder(cwd.clone()).await);
    assert!(!verify_delivery_folders(&delivery, &grants));
    fs::remove_file(path).unwrap();
    fs::create_dir_all(&cwd).unwrap();
    assert!(!verify_delivery_folders(&delivery, &grants));

    // The pinned repository action has no local checkout dependency.
    delivery.pi_origin_cwd = None;
    delivery.pi_origin_revision = None;
    assert!(verify_delivery_folders(&delivery, &grants));
}

#[tokio::test]
async fn live_origin_verifier_rejects_a_changed_fetch_url() {
    let temp = tempfile::tempdir().unwrap();
    let checkout = temp.path().canonicalize().unwrap();
    let cwd = checkout.join("src");
    fs::create_dir(&cwd).unwrap();
    let git = |args: &[&str]| {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(&checkout)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    };
    git(&["init", "--quiet"]);
    git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/example/project.git",
    ]);
    let mut delivery = delivery(&cwd);
    delivery.folder_proofs = inspect_route_folders(cwd.clone(), Some(checkout.clone()))
        .await
        .unwrap();
    delivery.live_origins.push(LiveOriginProof {
        cwd,
        checkout: delivery.folder_proofs.last().unwrap().clone(),
        repository: RepositoryId("github.com/example/project".into()),
    });
    assert!(verify_delivery_live_origins(&delivery).await);
    git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/example/other.git",
    ]);
    assert!(!verify_delivery_live_origins(&delivery).await);
}
