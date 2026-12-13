use super::tests::repo_record;
use super::*;

fn crowded_remote_repository_fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(dir.path()).unwrap();
    let mut native_repo = repo_record("native", true);
    native_repo.repo_root = Some(dir.path().join("native").to_string_lossy().into_owned());
    std::fs::create_dir(native_repo.repo_root.as_ref().unwrap()).unwrap();
    native_repo.session_count = 99;
    let mut wsl_repo = repo_record("wsl", true);
    wsl_repo.repo_root = Some(dir.path().join("wsl").to_string_lossy().into_owned());
    std::fs::create_dir(wsl_repo.repo_root.as_ref().unwrap()).unwrap();
    wsl_repo.wsl_distro = Some("Ubuntu".into());
    wsl_repo.session_count = 99;
    store
        .replace_repositories(&[native_repo.clone(), wsl_repo.clone()])
        .unwrap();
    let session = |environment: &str, id: &str, cwd: &str, epoch| crate::store::SessionRecord {
        key: crate::store::SessionKey::new(environment, "claude-code", id),
        source_kind: "file".into(),
        source_label: format!("file:{environment}:{id}"),
        wsl_distro: (environment == "wsl:ubuntu").then(|| "Ubuntu".into()),
        title: None,
        title_source: None,
        cwd: Some(cwd.into()),
        recorded_cwd: Some(String::new()),
        project_root: None,
        surface: "cli".into(),
        updated_at_epoch: Some(epoch),
        activity_cursor: String::new(),
        activity_source: "mtime".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: None,
    };
    let native_root = native_repo.repo_root.as_deref().unwrap();
    let wsl_root = wsl_repo.repo_root.as_deref().unwrap();
    let mut rows = (0..=MAX_SESSIONS_CONSIDERED)
        .map(|index| {
            session(
                "ssh:host",
                &format!("remote-{index}"),
                native_root,
                2000 + index as i64,
            )
        })
        .collect::<Vec<_>>();
    rows.extend([
        session("native", "same-id", native_root, 1000),
        session("wsl:ubuntu", "same-id", wsl_root, 1001),
    ]);
    store.upsert_sessions(&rows, &[]).unwrap();
    assert!(
        store
            .recent_sessions(0, MAX_SESSIONS_CONSIDERED)
            .unwrap()
            .iter()
            .all(|row| row.key.remote_host_id().is_some())
    );

    (dir, store)
}

#[test]
fn newer_remote_sessions_do_not_displace_local_repository_counts() {
    let (_dir, store) = crowded_remote_repository_fixture();
    refresh_session_counts(&store).unwrap();

    let counts: HashMap<_, _> = store
        .repositories()
        .unwrap()
        .into_iter()
        .map(|repo| (repo.key, repo.session_count))
        .collect();
    assert_eq!(counts.get("native"), Some(&1));
    assert_eq!(counts.get("wsl"), Some(&1));
    assert_eq!(
        store
            .recent_sessions(0, MAX_SESSIONS_CONSIDERED)
            .unwrap()
            .len(),
        MAX_SESSIONS_CONSIDERED
    );
}

#[tokio::test]
async fn newer_remote_sessions_do_not_displace_local_repository_discovery() {
    let (_dir, store) = crowded_remote_repository_fixture();
    refresh_from_store(&store, None).await.unwrap();
    let counts: HashMap<_, _> = store
        .repositories()
        .unwrap()
        .into_iter()
        .map(|repo| (repo.repo_name, repo.session_count))
        .collect();
    assert_eq!(counts.len(), 2);
    assert_eq!(counts.get("native"), Some(&1));
    assert_eq!(counts.get("wsl"), Some(&1));
}
