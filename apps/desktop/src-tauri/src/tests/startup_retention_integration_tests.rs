use super::*;
use crate::store::{
    PROVIDER_USAGE_RETENTION_KEY, SessionKey, SessionRecord,
    model::{RETAIN_SESSION_DATA_FOREVER, SESSION_DATA_RETENTION_DAYS_30},
};
use std::path::Path;

#[tokio::test]
async fn startup_resumes_onboarding_when_the_previous_writer_exits() {
    use crate::store::{OnboardingState, database_path};
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.set_onboarding_state(OnboardingState::Cloud).unwrap();
    drop(store);
    let writer = rusqlite::Connection::open(database_path(directory.path())).unwrap();
    writer.execute_batch("BEGIN IMMEDIATE").unwrap();
    let mut launch = std::pin::pin!(open_store(directory.path().to_owned()));
    // Hold past the connection's five-second busy timeout to force a fresh open.
    assert!(
        tokio::time::timeout(Duration::from_secs(6), &mut launch)
            .await
            .is_err()
    );
    writer.execute_batch("COMMIT").unwrap();
    let reopened = tokio::time::timeout(Duration::from_secs(10), launch)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(reopened.onboarding_state().unwrap(), OnboardingState::Cloud);
}

fn session(transcript: &Path, id: &str, last_activity: i64) -> SessionRecord {
    SessionRecord {
        key: SessionKey::new("native", "claude-code", id),
        source_kind: "file".into(),
        source_label: transcript.to_string_lossy().into_owned(),
        wsl_distro: None,
        title: None,
        title_source: None,
        cwd: None,
        recorded_cwd: None,
        project_root: None,
        surface: "cli".into(),
        updated_at_epoch: Some(last_activity),
        activity_cursor: String::new(),
        activity_source: "mtime".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: None,
    }
}

#[tokio::test]
async fn startup_imports_legacy_exclusions_for_missing_checkouts_before_indexing() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("app");
    let missing = directory.path().join("missing-project");
    let linked = directory.path().join("missing-worktree");
    let sibling = directory.path().join("missing-project-other");
    let transcript = directory.path().join("session.jsonl");
    std::fs::write(&transcript, "source still belongs to the provider").unwrap();
    let store = Store::open(&data_dir).unwrap();
    let now = unix_now();
    let mut excluded = session(&transcript, "excluded-cwd", now);
    excluded.cwd = Some(missing.join("src").to_string_lossy().into_owned());
    let mut grouped = session(&transcript, "excluded-group", now);
    grouped.cwd = Some(linked.to_string_lossy().into_owned());
    grouped.project_root = Some(missing.to_string_lossy().into_owned());
    let mut kept = session(&transcript, "sibling", now);
    kept.cwd = Some(sibling.to_string_lossy().into_owned());
    store
        .upsert_sessions(
            &[excluded.clone(), grouped.clone(), kept.clone()],
            &["claude-code"],
        )
        .unwrap();
    assert!(store.evidence(&grouped.key).unwrap().is_some());
    antiburn_local::paths::ignored_paths::ignore_path(
        store.state_dir(),
        crate::scan::IGNORE_SCOPE,
        missing.to_str().unwrap(),
    )
    .await
    .unwrap();
    antiburn_local::paths::ignored_paths::ignore_path(
        store.state_dir(),
        "other-scope",
        sibling.to_str().unwrap(),
    )
    .await
    .unwrap();
    assert!(!missing.exists());
    drop(store);

    let store = open_store(data_dir.clone()).await.unwrap();
    assert!(store.session(&excluded.key).unwrap().is_none());
    assert!(store.session(&grouped.key).unwrap().is_none());
    assert!(store.evidence(&grouped.key).unwrap().is_none());
    assert!(store.session(&kept.key).unwrap().is_some());
    assert_eq!(
        std::fs::read_to_string(&transcript).unwrap(),
        "source still belongs to the provider"
    );
    let legacy = antiburn_local::paths::ignored_paths::state_path(store.state_dir());
    std::fs::remove_file(legacy).unwrap();
    let policy = store.repository_policy_snapshot().unwrap();
    assert!(policy.ignored_paths.contains(missing.to_str().unwrap()));
    drop(store);
    let reopened = open_store(data_dir).await.unwrap();
    assert!(
        reopened
            .repository_policy_snapshot()
            .unwrap()
            .ignored_paths
            .contains(missing.to_str().unwrap())
    );
}

#[tokio::test]
async fn malformed_legacy_exclusions_do_not_block_startup_or_discard_saved_exclusions() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("app");
    let excluded_path = directory.path().join("excluded");
    let store = Store::open(&data_dir).unwrap();
    let paths = [excluded_path.to_string_lossy().into_owned()]
        .into_iter()
        .collect();
    store.reconcile_ignored_sessions(&paths).unwrap();
    let legacy = antiburn_local::paths::ignored_paths::state_path(store.state_dir());
    std::fs::create_dir_all(legacy.parent().unwrap()).unwrap();
    std::fs::write(&legacy, r#"{"orgs":"#).unwrap();
    drop(store);

    let store = open_store(data_dir).await.unwrap();
    assert!(
        store
            .repository_policy_snapshot()
            .unwrap()
            .ignored_paths
            .is_superset(&paths)
    );
    assert_eq!(std::fs::read_to_string(&legacy).unwrap(), r#"{"orgs":"#);
}

#[tokio::test]
async fn restore_removes_an_imported_exclusion_from_the_index_and_legacy_file() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("app");
    let path = directory.path().join("excluded");
    let path = path.to_str().unwrap();
    let store = Store::open(&data_dir).unwrap();
    antiburn_local::paths::ignored_paths::ignore_path(
        store.state_dir(),
        crate::scan::IGNORE_SCOPE,
        path,
    )
    .await
    .unwrap();
    drop(store);

    let store = open_store(data_dir.clone()).await.unwrap();
    assert!(
        crate::repositories::set_enabled(&store, &format!("session-folder:{path}"), true)
            .await
            .unwrap()
    );
    drop(store);
    let reopened = open_store(data_dir).await.unwrap();
    assert!(
        !reopened
            .repository_policy_snapshot()
            .unwrap()
            .ignored_paths
            .contains(path)
    );
}

#[tokio::test]
async fn startup_expires_legacy_forever_sessions_and_leaves_transcripts_on_disk() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("app");
    let transcript = directory.path().join("session.jsonl");
    std::fs::write(&transcript, "original transcript").unwrap();
    let now = unix_now();
    let expired = session(&transcript, "expired", now - 31 * 86_400);
    let recent = session(&transcript, "recent", now - 29 * 86_400);
    let store = Store::open(&data_dir).unwrap();
    {
        let connection = store.lock();
        connection
            .execute(
                "INSERT OR REPLACE INTO setting (key, value) VALUES ('sessionDataRetentionDays', ?1)",
                [RETAIN_SESSION_DATA_FOREVER.to_string()],
            )
            .unwrap();
    }
    store
        .upsert_sessions(&[expired.clone(), recent.clone()], &["claude-code"])
        .unwrap();
    assert!(store.evidence(&expired.key).unwrap().is_some());
    store
        .lock()
        .execute_batch(
            "DROP TRIGGER IF EXISTS temp.activity_session_update;
             DROP TRIGGER pending_pi_checkout_source_changed;
             DROP TRIGGER session_checkout_source_changed;
             DROP TRIGGER folder_session_source_changed;
             DROP TABLE pending_pi_checkout;
             DROP TABLE session_checkout_observation;
             DROP TABLE folder_session_evidence;
             DROP TABLE folder_session_revision;
             DROP TABLE opencode_legacy_database_key;
             DROP INDEX opencode_v2_selection_native_id;
             DROP TABLE excluded_session_group;
             ALTER TABLE analytics_identity DROP COLUMN user_id;
             ALTER TABLE session DROP COLUMN project_root;
             PRAGMA user_version = 97;",
        )
        .unwrap();
    drop(store);

    let store = open_store(data_dir).await.unwrap();

    assert_eq!(
        store.settings_snapshot().session_data_retention_days,
        SESSION_DATA_RETENTION_DAYS_30
    );
    assert_eq!(
        store
            .internal_value(PROVIDER_USAGE_RETENTION_KEY)
            .as_deref(),
        Some("-1")
    );
    assert_eq!(
        store.provider_usage_retention_cutoff_epoch(now).unwrap(),
        None
    );
    assert!(store.session(&expired.key).unwrap().is_none());
    assert!(store.evidence(&expired.key).unwrap().is_none());
    assert!(store.session(&recent.key).unwrap().is_some());
    assert_eq!(
        std::fs::read_to_string(transcript).unwrap(),
        "original transcript"
    );
}

#[tokio::test]
async fn failed_startup_retention_preserves_a_readable_store_and_can_retry() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("app");
    let old = session(
        &directory.path().join("session.jsonl"),
        "expired",
        unix_now() - 31 * 86_400,
    );
    let store = Store::open(&data_dir).unwrap();
    store
        .upsert_sessions(std::slice::from_ref(&old), &["claude-code"])
        .unwrap();
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER fail_retention BEFORE DELETE ON session
             BEGIN SELECT RAISE(ABORT, 'synthetic retention failure'); END;",
        )
        .unwrap();
    drop(store);

    let store = open_store(data_dir).await.unwrap();
    assert!(store.session(&old.key).unwrap().is_some());
    assert!(store.evidence(&old.key).unwrap().is_some());

    store
        .lock()
        .execute_batch("DROP TRIGGER fail_retention")
        .unwrap();
    assert_eq!(store.apply_session_retention(unix_now()).unwrap().0, 1);
    assert!(store.session(&old.key).unwrap().is_none());
}
