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
    let schema = include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../fixtures/cloud/six-routes/opencode/opencode.sql"
    ));
    store.execute_batch("PRAGMA journal_mode=WAL;").unwrap();
    store.execute_batch(schema).unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.com".into(),
        resource: "https://example.com".into(),
    };
    let scope = scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap();
    let locator = SourceLocator {
        format: CaptureSourceKind::OpenCodeSqliteV2,
        location: path.clone(),
        native_session_id: "synthetic-opencode-session".into(),
        native_agent_id: None,
        source_scope_id: scope.clone(),
    };
    store
        .execute("UPDATE session_v2 SET title = 'Synthetic change'", [])
        .unwrap();
    assert_eq!(matching_store(&owner, &locator).as_ref(), Some(&path));
    drop(store);
    // Reopen from just the reviewed source locator, as a new app install does.
    let reinstalled = antiburn_cloud_capture::reopen_opencode(
        &path,
        &locator.native_session_id,
        &Limits::default(),
    )
    .unwrap();
    assert!(matches_open_store(&owner, &locator, &reinstalled));
    assert_eq!(
        scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap(),
        scope
    );
    let copy = root.join("copy.db");
    fs::copy(&path, &copy).unwrap();
    assert_ne!(
        scope_at(&owner, SourceKind::OpenCodeSqliteV2, &copy).unwrap(),
        scope
    );
    let mut legacy_locator = locator.clone();
    legacy_locator.source_scope_id = "synthetic-legacy-scope".into();
    assert!(matching_store(&owner, &legacy_locator).is_none());

    fs::rename(&path, root.join("old.db")).unwrap();
    let replacement = Connection::open(&path).unwrap();
    replacement.execute_batch(schema).unwrap();
    let wrong_candidate = antiburn_cloud_capture::reopen_opencode(
        &path,
        &locator.native_session_id,
        &Limits::default(),
    )
    .unwrap();
    assert!(matching_store(&owner, &locator).is_none());
    assert_ne!(
        scope_at(&owner, SourceKind::OpenCodeSqliteV2, &path).unwrap(),
        scope
    );
    drop(replacement);
    fs::rename(&path, root.join("replacement.db")).unwrap();
    fs::rename(root.join("old.db"), &path).unwrap();
    assert_eq!(matching_store(&owner, &locator).as_ref(), Some(&path));
    assert!(!matches_open_store(&owner, &locator, &wrong_candidate));
    let original = antiburn_cloud_capture::reopen_opencode(
        &path,
        &locator.native_session_id,
        &Limits::default(),
    )
    .unwrap();
    assert!(matches_open_store(&owner, &locator, &original));
}
