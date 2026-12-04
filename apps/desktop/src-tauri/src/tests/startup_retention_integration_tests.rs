use super::*;
use crate::store::{SessionKey, SessionRecord};

#[tokio::test]
async fn startup_expires_legacy_forever_sessions_and_leaves_transcripts_on_disk() {
    let directory = tempfile::tempdir().unwrap();
    let data_dir = directory.path().join("app");
    let transcript = directory.path().join("session.jsonl");
    std::fs::write(&transcript, "original transcript").unwrap();
    let now = unix_now();
    let expired = SessionRecord {
        key: SessionKey::new("native", "claude-code", "expired"),
        source_kind: "file".into(),
        source_label: transcript.to_string_lossy().into_owned(),
        wsl_distro: None,
        title: None,
        title_source: None,
        cwd: None,
        recorded_cwd: None,
        surface: "cli".into(),
        updated_at_epoch: Some(now - 31 * 86_400),
        activity_cursor: String::new(),
        activity_source: "mtime".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: None,
    };
    let recent = SessionRecord {
        key: SessionKey::new("native", "claude-code", "recent"),
        updated_at_epoch: Some(now - 29 * 86_400),
        ..expired.clone()
    };
    let store = Store::open(&data_dir).unwrap();
    {
        let connection = store.lock();
        connection.pragma_update(None, "user_version", 97).unwrap();
        connection
            .execute(
                "INSERT OR REPLACE INTO setting (key, value) VALUES ('sessionDataRetentionDays', '-1')",
                [],
            )
            .unwrap();
    }
    store
        .upsert_sessions(&[expired.clone(), recent.clone()], &["claude-code"])
        .unwrap();
    assert!(store.evidence(&expired.key).unwrap().is_some());
    drop(store);

    let store = open_store(data_dir).await.unwrap();

    assert_eq!(store.settings_snapshot().session_data_retention_days, 30);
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
