use super::*;
use crate::store::{
    PROVIDER_USAGE_RETENTION_KEY, SessionKey, SessionRecord,
    model::{RETAIN_SESSION_DATA_FOREVER, SESSION_DATA_RETENTION_DAYS_30},
};
use std::path::Path;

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
             DROP TABLE opencode_legacy_database_key;
             DROP INDEX opencode_v2_selection_native_id;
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
