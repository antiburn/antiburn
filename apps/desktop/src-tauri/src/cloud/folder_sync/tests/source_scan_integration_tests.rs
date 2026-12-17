use super::*;
use antiburn_cloud_capture::CaptureSourceKind;
use rusqlite::Connection;
use std::fs;

#[tokio::test(start_paused = true)]
async fn discovery_shares_a_time_budget_across_pages_and_caps_the_pause() {
    let mut started = tokio::time::Instant::now();
    let initial = started;
    tokio::time::advance(SCAN_SLICE / 2).await;
    pace_discovery(&mut started).await;
    assert_eq!(started, initial);
    tokio::time::advance(SCAN_SLICE / 2).await;
    pace_discovery(&mut started).await;
    assert!((SCAN_SLICE * 2..SCAN_SLICE * 3).contains(&(started - initial)));
    tokio::time::advance(Duration::from_secs(10)).await;
    let before = tokio::time::Instant::now();
    pace_discovery(&mut started).await;
    assert!((Duration::from_secs(1)..Duration::from_secs(2)).contains(&(started - before)));
}

#[cfg(windows)]
#[test]
fn linked_databases_cannot_gain_approval() {
    let temp = tempfile::tempdir().unwrap();
    let home = crate::cloud::file_sources::provider_test_path(temp.path());
    let path = home.join("opencode.db");
    fs::write(&path, b"synthetic store").unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let kind = SourceKind::OpenCodeSqliteV2;
    assert!(scope_at(&owner, kind, &path).is_ok());
    fs::hard_link(&path, home.join("alias.db")).unwrap();
    assert!(scope_at(&owner, kind, &path).is_err());
}

#[test]
fn codex_title_home_replacement_keeps_the_transcript_scope_but_loses_title_proof() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let home = root.join("codex");
    let sessions = home.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-synthetic.jsonl");
    let id = "synthetic-session";
    fs::write(
        &rollout,
        format!("{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{id}\"}}}}\n"),
    )
    .unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let (scope, identities) =
        scope_with_identities(&owner, SourceKind::CodexJsonl, &sessions).unwrap();
    let proof = CodexTitleHome::admit(&sessions, identities[0]).unwrap();
    let index = home.join("session_index.jsonl");
    fs::write(&index, "{\"id\":\"synthetic-session\",\"thread_name\":\"Recorded title\",\"updated_at\":\"2026-01-01T00:00:00Z\"}\n").unwrap();
    let limits = Limits::default();
    let read = |proof| {
        antiburn_cloud_capture::reopen_codex(&rollout, id, &limits)
            .unwrap()
            .observe_title(
                &sessions,
                proof,
                &limits,
                &|_| true,
                "1.0.0",
                1_767_225_600_000,
            )
    };
    assert!(read(None).is_none());
    assert_eq!(read(Some(&proof)).unwrap().data["title"], "Recorded title");

    let old_home = root.join("old-home");
    fs::rename(&home, &old_home).unwrap();
    fs::create_dir(&home).unwrap();
    fs::rename(old_home.join("sessions"), &sessions).unwrap();
    fs::copy(old_home.join("session_index.jsonl"), &index).unwrap();

    assert_eq!(
        scope_at(&owner, SourceKind::CodexJsonl, &sessions).unwrap(),
        scope
    );
    assert!(read(Some(&proof)).is_none());
}

#[test]
fn database_scope_survives_wal_updates_but_blocks_a_replacement_store() {
    let temporary = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temporary.path());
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
