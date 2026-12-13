use super::*;
use crate::store::{SessionKey, SessionRecord};

const REPOSITORY_ROOT: &str = "/home/avery/code/widgets";

fn repository_policy_fixture() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(dir.path()).unwrap();
    store
        .replace_repositories(&[RepositoryRecord {
            key: "widgets".into(),
            repo_name: "widgets".into(),
            full_name: "avery/widgets".into(),
            status: "accessible".into(),
            repo_root: Some(REPOSITORY_ROOT.into()),
            suspected_path: None,
            worktree_count: 1,
            session_count: 1,
            wsl_distro: None,
            enabled: true,
        }])
        .unwrap();
    store
        .upsert_sessions(
            &[SessionRecord {
                key: SessionKey::new("native", "claude-code", "widgets-session"),
                source_kind: "file".into(),
                source_label: "file:widgets-session".into(),
                wsl_distro: None,
                title: None,
                title_source: None,
                cwd: Some(format!("{REPOSITORY_ROOT}/src")),
                recorded_cwd: Some(String::new()),
                project_root: None,
                surface: "cli".into(),
                updated_at_epoch: Some(1),
                activity_cursor: String::new(),
                activity_source: "mtime".into(),
                subagent_count: 0,
                fork_parent_session_id: None,
                source_fingerprint: None,
            }],
            &[],
        )
        .unwrap();
    (dir, store)
}

#[tokio::test]
async fn repository_toggle_mirrors_ignored_paths_and_preserves_other_exclusions() {
    let (_dir, store) = repository_policy_fixture();
    ignored_paths::ignore_path(store.state_dir(), IGNORE_SCOPE, "/home/avery/code/private")
        .await
        .unwrap();
    ignored_paths::ignore_path(store.state_dir(), "another-scope", REPOSITORY_ROOT)
        .await
        .unwrap();

    assert!(set_enabled(&store, "widgets", false).await.unwrap());

    let ignored = ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE);
    assert!(ignored.contains(REPOSITORY_ROOT));
    assert!(ignored.contains("/home/avery/code/private"));
    assert!(store.recent_sessions(0, 10).unwrap().is_empty());

    assert!(set_enabled(&store, "widgets", true).await.unwrap());

    let ignored = ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE);
    assert!(!ignored.contains(REPOSITORY_ROOT));
    assert!(ignored.contains("/home/avery/code/private"));
    assert!(
        ignored_paths::load_ignored(store.state_dir(), "another-scope").contains(REPOSITORY_ROOT)
    );
    assert!(
        store
            .repository_policy_snapshot()
            .unwrap()
            .ignored_paths
            .is_empty()
    );
    assert!(store.repositories().unwrap()[0].enabled);
}

#[tokio::test]
async fn retrying_exclusion_repairs_an_unreadable_ignored_path_file() {
    let (_dir, store) = repository_policy_fixture();
    let file = ignored_paths::state_path(store.state_dir());
    std::fs::create_dir(&file).unwrap();
    let before = store.repository_policy_snapshot().unwrap().generation;

    let error = set_enabled(&store, "widgets", false).await.unwrap_err();

    assert!(error.to_string().contains("failed to read"));
    let policy = store.repository_policy_snapshot().unwrap();
    assert!(policy.generation > before);
    assert!(policy.ignored_paths.contains(REPOSITORY_ROOT));
    assert!(!store.repositories().unwrap()[0].enabled);
    assert_eq!(store.recent_sessions(0, 10).unwrap().len(), 1);
    assert!(file.is_dir());

    std::fs::remove_dir(&file).unwrap();
    assert!(set_enabled(&store, "widgets", false).await.unwrap());

    assert!(ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE).contains(REPOSITORY_ROOT));
    assert!(store.recent_sessions(0, 10).unwrap().is_empty());
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        policy.generation
    );
}

#[tokio::test]
async fn retrying_enable_repairs_a_malformed_ignored_path_file() {
    let (_dir, store) = repository_policy_fixture();
    assert!(set_enabled(&store, "widgets", false).await.unwrap());
    let file = ignored_paths::state_path(store.state_dir());
    let saved = std::fs::read(&file).unwrap();
    let malformed = serde_json::json!({
        "orgs": { (IGNORE_SCOPE): [{ "path": REPOSITORY_ROOT, "ignoredAt": 7 }] }
    })
    .to_string();
    std::fs::write(&file, &malformed).unwrap();
    let before = store.repository_policy_snapshot().unwrap().generation;

    let error = set_enabled(&store, "widgets", true).await.unwrap_err();

    assert!(error.to_string().contains("Scanning stays off."));
    assert!(error.to_string().contains("Restore a valid copy of"));
    assert!(error.is::<serde_json::Error>());
    assert_eq!(std::fs::read_to_string(&file).unwrap(), malformed);
    let policy = store.repository_policy_snapshot().unwrap();
    assert_eq!(policy.generation, before);
    assert!(policy.ignored_paths.contains(REPOSITORY_ROOT));
    assert!(!store.repositories().unwrap()[0].enabled);

    std::fs::write(&file, &saved).unwrap();
    assert!(set_enabled(&store, "widgets", true).await.unwrap());

    assert!(
        !ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE).contains(REPOSITORY_ROOT)
    );
    let restored = store.repository_policy_snapshot().unwrap();
    assert!(restored.generation > policy.generation);
    assert!(restored.ignored_paths.is_empty());
    assert!(store.repositories().unwrap()[0].enabled);
}

#[tokio::test]
async fn repository_policy_write_failure_leaves_file_and_sessions_unchanged() {
    let (_dir, store) = repository_policy_fixture();
    ignored_paths::ignore_path(store.state_dir(), IGNORE_SCOPE, "/home/avery/code/private")
        .await
        .unwrap();
    let file = ignored_paths::state_path(store.state_dir());
    let saved = std::fs::read(&file).unwrap();
    let before = store.repository_policy_snapshot().unwrap().generation;
    store
        .lock()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_repository_policy BEFORE UPDATE OF enabled ON repository
             BEGIN SELECT RAISE(ABORT, 'injected repository policy failure'); END;",
        )
        .unwrap();

    let error = set_enabled(&store, "widgets", false).await.unwrap_err();

    assert!(
        error
            .to_string()
            .contains("injected repository policy failure")
    );
    assert!(store.repositories().unwrap()[0].enabled);
    let policy = store.repository_policy_snapshot().unwrap();
    assert_eq!(policy.generation, before);
    assert!(policy.ignored_paths.is_empty());
    assert_eq!(std::fs::read(&file).unwrap(), saved);
    assert_eq!(store.recent_sessions(0, 10).unwrap().len(), 1);
    store
        .lock()
        .execute_batch("DROP TRIGGER fail_repository_policy")
        .unwrap();

    assert!(set_enabled(&store, "widgets", false).await.unwrap());

    assert!(ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE).contains(REPOSITORY_ROOT));
    assert!(store.recent_sessions(0, 10).unwrap().is_empty());
}

#[tokio::test]
async fn retrying_repository_toggle_repairs_a_failed_ignored_path_write() {
    use std::fs;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;
    #[cfg(windows)]
    use std::os::windows::fs::OpenOptionsExt;
    #[cfg(windows)]
    use windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ;

    #[cfg(unix)]
    // SAFETY: geteuid only reads the current process identity.
    if unsafe { libc::geteuid() } == 0 {
        // Root bypasses directory write permissions.
        return;
    }

    for enabled in [false, true] {
        let (_dir, store) = repository_policy_fixture();
        store.set_repository_enabled("widgets", !enabled).unwrap();
        let before = store.repository_policy_snapshot().unwrap().generation;
        let file = ignored_paths::state_path(store.state_dir());
        let entries = if enabled {
            vec![serde_json::json!({ "path": REPOSITORY_ROOT })]
        } else {
            Vec::new()
        };
        let saved = serde_json::to_vec(&serde_json::json!({
            "orgs": { (IGNORE_SCOPE): entries }
        }))
        .unwrap();
        fs::write(&file, &saved).unwrap();

        // Keep the existing file readable but prevent its atomic update.
        #[cfg(unix)]
        let original_permissions = fs::metadata(store.state_dir()).unwrap().permissions();
        #[cfg(unix)]
        fs::set_permissions(store.state_dir(), fs::Permissions::from_mode(0o500)).unwrap();
        #[cfg(windows)]
        let read_handle = fs::OpenOptions::new()
            .read(true)
            .share_mode(FILE_SHARE_READ)
            .open(&file)
            .unwrap();

        let result = set_enabled(&store, "widgets", enabled).await;

        #[cfg(unix)]
        fs::set_permissions(store.state_dir(), original_permissions).unwrap();
        #[cfg(windows)]
        drop(read_handle);

        let error = result.unwrap_err().to_string();
        #[cfg(unix)]
        assert!(error.contains("failed to create temporary file"), "{error}");
        #[cfg(windows)]
        assert!(error.contains("failed to atomically replace"), "{error}");
        let policy = store.repository_policy_snapshot().unwrap();
        assert_eq!(policy.generation > before, !enabled);
        assert!(policy.ignored_paths.contains(REPOSITORY_ROOT));
        assert!(!store.repositories().unwrap()[0].enabled);
        assert_eq!(store.recent_sessions(0, 10).unwrap().len(), 1);
        assert_eq!(fs::read(&file).unwrap(), saved);

        assert!(set_enabled(&store, "widgets", enabled).await.unwrap());

        assert_eq!(
            ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE).contains(REPOSITORY_ROOT),
            !enabled
        );
        let restored = store.repository_policy_snapshot().unwrap();
        assert_eq!(restored.generation > policy.generation, enabled);
        assert_eq!(restored.ignored_paths.contains(REPOSITORY_ROOT), !enabled);
        assert_eq!(store.repositories().unwrap()[0].enabled, enabled);
        assert_eq!(
            store.recent_sessions(0, 10).unwrap().len(),
            usize::from(enabled)
        );
    }
}

#[tokio::test]
async fn refresh_rejects_an_unreadable_ignored_path_file_without_publishing() {
    let (_dir, store) = repository_policy_fixture();
    std::fs::create_dir(ignored_paths::state_path(store.state_dir())).unwrap();
    let before = store.repository_policy_snapshot().unwrap().generation;

    let error = refresh_from_store(&store, None).await.unwrap_err();

    assert!(error.to_string().contains("failed to read"));
    assert_eq!(
        store.repository_policy_snapshot().unwrap().generation,
        before
    );
    let repositories = store.repositories().unwrap();
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0].key, "widgets");
    assert!(repositories[0].enabled);
    assert_eq!(store.recent_sessions(0, 10).unwrap().len(), 1);
}

#[tokio::test]
async fn a_suspected_repository_path_is_mirrored_and_retryable() {
    let (_dir, store) = repository_policy_fixture();
    let mut repository = store.repositories().unwrap().pop().unwrap();
    repository.suspected_path = repository.repo_root.take();
    store.replace_repositories(&[repository]).unwrap();

    assert!(set_enabled(&store, "widgets", false).await.unwrap());
    assert!(ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE).contains(REPOSITORY_ROOT));
    assert!(store.recent_sessions(0, 10).unwrap().is_empty());

    assert!(set_enabled(&store, "widgets", false).await.unwrap());
    assert!(set_enabled(&store, "widgets", true).await.unwrap());
    assert!(
        !ignored_paths::load_ignored(store.state_dir(), IGNORE_SCOPE).contains(REPOSITORY_ROOT)
    );
}
