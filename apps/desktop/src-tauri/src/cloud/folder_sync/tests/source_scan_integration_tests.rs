use super::*;
use antiburn_cloud_capture::CaptureSourceKind;
use rusqlite::Connection;
use std::fs;

#[test]
fn database_scope_survives_wal_updates_but_blocks_a_replacement_store() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let path = root.join("opencode.db");
    let store = Connection::open(&path).unwrap();
    store
        .execute_batch("PRAGMA journal_mode=WAL; CREATE TABLE session_v2 (id TEXT PRIMARY KEY);")
        .unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.com".into(),
        resource: "https://example.com".into(),
    };
    let scope = scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap();
    let locator = SourceLocator {
        format: CaptureSourceKind::OpenCodeSqliteV2,
        location: path.clone(),
        native_session_id: "synthetic-session".into(),
        native_agent_id: None,
        source_scope_id: scope.clone(),
    };
    store
        .execute("INSERT INTO session_v2 VALUES ('synthetic-session')", [])
        .unwrap();
    assert_eq!(matching_store(&owner, &locator).as_ref(), Some(&path));
    drop(store);
    fs::rename(&path, root.join("old.db")).unwrap();
    let replacement = Connection::open(&path).unwrap();
    replacement
        .execute_batch(
            "CREATE TABLE session_v2 (id TEXT PRIMARY KEY);
             INSERT INTO session_v2 VALUES ('synthetic-session');",
        )
        .unwrap();
    assert!(matching_store(&owner, &locator).is_none());
    assert_ne!(
        scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap(),
        scope
    );
}
