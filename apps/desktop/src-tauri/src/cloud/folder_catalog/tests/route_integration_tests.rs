use super::*;
#[cfg(windows)]
use crate::cloud::folder_catalog::inspect_folder;
use antiburn_cloud_capture::{CaptureIdentity, CaptureSourceKind, SourceLocator};
use antiburn_cloud_sync::queue::Service;
use antiburn_cloud_sync::{policy::RepositoryId, queue::LiveOriginProof};
#[cfg(unix)]
use std::os::unix::fs::symlink;
use std::{fs, process::Command};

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
            pi_parent_ids: Vec::new(),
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
async fn saved_delivery_checks_location_and_checkout_boundaries() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let path = root.join("project");
    fs::create_dir(&path).unwrap();
    let mut delivery = delivery(&path);
    let grants = HashSet::new();
    assert!(!verify_delivery_folders(&delivery, &grants));

    delivery.folder_proofs = inspect_route_folders(path.clone(), None).await.unwrap();
    let original = delivery.folder_proofs.clone();
    delivery.folder_proofs[0].directory_id = "legacy-device-key".into();
    assert!(verify_delivery_folders(&delivery, &grants));
    fs::create_dir(path.join(".git")).unwrap();
    assert!(!verify_delivery_folders(&delivery, &grants));
    fs::remove_dir(path.join(".git")).unwrap();
    assert!(verify_delivery_folders(&delivery, &grants));

    fs::rename(&path, root.join("original")).unwrap();
    assert!(!verify_delivery_folders(&delivery, &grants));
    #[cfg(unix)]
    {
        symlink(root.join("original"), &path).unwrap();
        assert!(!verify_delivery_folders(&delivery, &grants));
        fs::remove_file(&path).unwrap();
    }
    fs::create_dir(&path).unwrap();
    assert!(verify_delivery_folders(&delivery, &grants));
    assert_eq!(inspect_route_folders(path, None).await.unwrap(), original);
}

#[cfg(unix)]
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
    delivery.live_origins[0].checkout.directory_id = "legacy-device-key".into();
    assert!(verify_delivery_live_origins(&delivery).await);
    git(&[
        "remote",
        "set-url",
        "origin",
        "https://github.com/example/other.git",
    ]);
    assert!(!verify_delivery_live_origins(&delivery).await);
}

#[cfg(windows)]
#[tokio::test]
async fn ordinary_cwd_routes_with_canonical_proofs_and_rechecks_the_directory() {
    use antiburn_cloud_sync::policy::{historical_path_is_under, route_path_is_under};
    use std::{
        ffi::OsString,
        os::windows::ffi::{OsStrExt, OsStringExt},
    };

    let temp = tempfile::tempdir().unwrap();
    let verbatim = temp.path().canonicalize().unwrap();
    let units: Vec<_> = verbatim.as_os_str().encode_wide().collect();
    let prefix: Vec<_> = r"\\?\".encode_utf16().collect();
    let mut ordinary = units.strip_prefix(prefix.as_slice()).unwrap().to_vec();
    ordinary[0] = u16::from(u8::try_from(ordinary[0]).unwrap().to_ascii_lowercase());
    let root = PathBuf::from(OsString::from_wide(&ordinary));
    let checkout = root.join("project");
    let cwd = checkout.join("src");
    let metadata = checkout.join(".git").join("objects");
    fs::create_dir_all(&cwd).unwrap();
    fs::create_dir_all(&metadata).unwrap();
    let canonical_checkout = checkout.canonicalize().unwrap();

    assert!(inspect_route_folders(cwd.clone(), None).await.is_none());
    let proofs = inspect_route_folders(cwd.clone(), Some(checkout.clone()))
        .await
        .unwrap();
    assert_eq!(proofs.len(), 2);
    assert_eq!(proofs[0].path, cwd.canonicalize().unwrap());
    assert_eq!(proofs[1].path, canonical_checkout);
    assert!(proofs[1].checkout_root);
    let case_variant = root.join("Project");
    assert!(!route_path_is_under(&proofs[0].path, &case_variant));
    assert!(historical_path_is_under(&proofs[0].path, &case_variant));
    let drive_exclusion = PathBuf::from(OsString::from_wide(&ordinary[..2]));
    assert!(historical_path_is_under(&proofs[0].path, &drive_exclusion));
    assert_eq!(
        inspect_route_folders(cwd.clone(), Some(canonical_checkout)).await,
        Some(proofs.clone())
    );

    assert!(
        inspect_route_folders(metadata.clone(), None)
            .await
            .is_none()
    );
    let metadata_with_case_alias = checkout.join(".GIT").join("objects");
    assert!(is_git_metadata_path(&metadata_with_case_alias));
    assert!(
        inspect_route_folders(metadata_with_case_alias, None)
            .await
            .is_none()
    );
    let opened = inspect_folder(&metadata, &HashSet::new()).await;
    assert_eq!(opened.access, FolderAccess::Ready);
    let mut saved_metadata = delivery(&metadata);
    saved_metadata.folder_proofs.push(FolderProof {
        path: opened.path,
        directory_id: opened.id.as_str().into(),
        checkout_root: false,
    });
    assert!(!verify_delivery_folders(&saved_metadata, &HashSet::new()));

    let mut delivery = delivery(&cwd);
    delivery.folder_proofs = proofs;
    assert!(verify_delivery_folders(&delivery, &HashSet::new()));
    delivery.folder_proofs[0].path = cwd.clone();
    assert!(verify_delivery_folders(&delivery, &HashSet::new()));

    fs::rename(&cwd, checkout.join("original")).unwrap();
    assert!(!verify_delivery_folders(&delivery, &HashSet::new()));
    fs::create_dir(&cwd).unwrap();
    assert!(verify_delivery_folders(&delivery, &HashSet::new()));
}
