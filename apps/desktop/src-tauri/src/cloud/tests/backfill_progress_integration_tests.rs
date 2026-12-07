use super::*;
use crate::store::cloud_capture::sync::ONGOING_CONSENT_VERSION;

#[test]
fn finish_refresh_updates_published_progress() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let policy = Policy {
        account_id: "account".into(),
        destination_id: "personal".into(),
        resource_origin: Some("https://cloud.example".into()),
        issuer_origin: Some("https://cloud.example".into()),
        team_grant_id: None,
        membership_generation: None,
        workspace_name: None,
        consent_version: ONGOING_CONSENT_VERSION.into(),
        revision: "revision".into(),
        roots: Vec::new(),
        projects: Vec::new(),
        repository_rules: Vec::new(),
        project_choices: BTreeMap::new(),
        paused: false,
    };
    let mut scan = Scan::start(&store, &policy, "grant", false, &[]).unwrap();
    let source_id = "scope/session";
    scan.observe(
        &store,
        &policy,
        std::iter::once(Observation {
            source_id,
            version: "v1",
            folder_id: Some("project"),
        }),
        false,
    )
    .unwrap();
    store
        .lock()
        .execute(
            "UPDATE cloud_upload_scan_source SET accepted=1 WHERE source_id=?1",
            [source_id],
        )
        .unwrap();
    scan.finish(&store).unwrap();
    scan.restart_discovery(&store).unwrap();
    let mut progress = BackfillProgress::load(&store, &policy, "grant", scan).unwrap();
    let status = Status {
        status: State::Ready,
        storage_known: true,
        account_id: Some(policy.account_id),
        destination_id: Some(policy.destination_id),
        policy_revision: Some(policy.revision),
        ..Status::default()
    };
    assert_eq!(progress.status(&status).unwrap().uploaded, 1);

    progress.begin_refresh().unwrap();
    progress.finish_refresh().unwrap();

    let published = progress.status(&status).unwrap();
    assert_eq!((published.uploaded, published.blocked), (0, 1));
    assert!(published.scan_incomplete);
    assert_eq!(published.total, None);
}
