use super::*;

fn binding(identity: &str) -> OpenCodeDatabaseBinding {
    OpenCodeDatabaseBinding {
        database_path: std::env::temp_dir().join("opencode.db"),
        file_identity: identity.to_owned(),
    }
}

fn session(source: &OpenCodeDatabaseBinding, time: i64) -> SessionRecord {
    let key = source.session_key("ses_test");
    let mut record = super::super::tests::record(&key.session_id, SourceFormat::OpenCodeSqliteV2);
    record.activity_cursor = format!(
        "{OPENCODE_DATABASE_CURSOR_PREFIX}{}",
        serde_json::json!([
            source.database_path,
            "ses_test",
            source.file_identity,
            "revision"
        ])
    );
    record.updated_at_epoch = Some(time);
    record
}

fn parent(source: &OpenCodeDatabaseBinding) -> SessionRecord {
    let key = source.session_key("parent");
    let mut record = super::super::tests::record(&key.session_id, SourceFormat::OpenCodeSqliteV2);
    record.activity_cursor = format!(
        "{OPENCODE_DATABASE_CURSOR_PREFIX}{}",
        serde_json::json!([
            source.database_path,
            "parent",
            source.file_identity,
            "revision"
        ])
    );
    record
}

fn reconcile_test(store: &Store, source: &OpenCodeDatabaseBinding, startup: bool, created: u64) {
    let mut connection = store.lock();
    let transaction = connection.transaction().unwrap();
    bind_history(
        &transaction,
        source,
        "ses_test",
        LegacyFile {
            device: 3,
            inode: 42,
            created,
            startup,
        },
    )
    .unwrap();
    transaction.commit().unwrap();
}

#[test]
fn reboot_keeps_the_latest_key_and_preserves_both_histories() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let first = session(&binding("1:42"), 100);
    let last = session(&binding("2:42"), 200);
    let replaced = session(&binding("2:43"), 300);
    let other_volume = session(&binding("mac-volume:other:42"), 400);
    let mut other_path = binding("1:42");
    other_path.database_path.set_file_name("other.db");
    store
        .upsert_sessions(
            &[
                first.clone(),
                last.clone(),
                replaced,
                other_volume,
                session(&other_path, 500),
            ],
            &[],
        )
        .unwrap();
    let current = binding("mac-volume:current:42");
    store
        .start_activity_tracking(&DisabledAgents::default(), false)
        .unwrap();
    reconcile_test(&store, &current, true, 1);
    reconcile_test(&store, &current, true, 1);
    assert!(store.activity_range_changed(100).unwrap());
    let key = opencode_database_session_key_in(&store.lock(), &current, "ses_test").unwrap();
    assert_eq!(key, last.key);
    assert!(store.session(&first.key).unwrap().is_some());
    let mut next = session(&current, 600);
    next.key = key;
    next.source_label = last.source_label;
    store.upsert_sessions(&[next], &[]).unwrap();
    let previous = store
        .lock()
        .query_row(
            "SELECT p.file_identity FROM opencode_previous_locator p
             JOIN session s USING(session_id, incarnation) WHERE p.session_id = ?1",
            [&last.key.session_id],
            |row| row.get::<_, String>(0),
        )
        .unwrap();
    assert_eq!(previous, "2:42");
    assert_eq!(
        store.session(&last.key).unwrap().unwrap().updated_at_epoch,
        Some(600)
    );
    assert_eq!(store.session_count().unwrap(), 4);
    assert_eq!(store.recent_sessions(0, 10).unwrap().len(), 4);
    store.clear_local_session_data().unwrap();
    assert!(
        !store
            .lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM opencode_previous_locator)",
                [],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
    );
    assert_eq!(
        canonical_key(&store.lock(), &current, "ses_test").unwrap(),
        None
    );
}

#[test]
fn raw_alias_redirects_only_matching_parents_and_keeps_one_edge() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let current = binding("mac-volume:current:42");
    let same = parent(&current);
    let other = parent(&binding("mac-volume:other:42"));
    let mut raw = session(&binding("2:42"), 200);
    raw.key = SessionKey::new("native", "opencode", "ses_test");
    raw.source_label = opencode_v2_source_label("ses_test");
    store
        .upsert_sessions(&[same.clone(), other.clone(), raw], &[])
        .unwrap();
    let stable = current.session_key("ses_test");
    let add = |owner: &SessionRecord, child: &str| {
        store.lock().execute(
            "INSERT INTO session_relation VALUES ('native', 'opencode', ?1, 'subagent', ?2, NULL)",
            params![owner.key.session_id, child],
        ).unwrap();
    };
    add(&same, &stable.session_id);
    add(&same, "ses_test");
    add(&other, &stable.session_id);
    reconcile_test(&store, &current, true, 1);
    let children = |owner: &SessionRecord| {
        store
            .lock()
            .prepare("SELECT related_id FROM session_relation WHERE session_id = ?1")
            .unwrap()
            .query_map([&owner.key.session_id], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(children(&same), ["ses_test"]);
    assert_eq!(children(&other), [stable.session_id]);
}

#[test]
fn retention_before_upgrade_scan_preserves_v2_after_a_reboot() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let old = session(&binding("1:42"), 100);
    store
        .upsert_sessions(std::slice::from_ref(&old), &[])
        .unwrap();
    assert_eq!(store.apply_session_retention(40 * 86_400).unwrap().0, 1);
    let current = binding("mac-volume:current:42");
    reconcile_test(&store, &current, true, 1);
    let key = opencode_database_session_key_in(&store.lock(), &current, "ses_test").unwrap();
    assert_eq!(key, old.key);
    assert!(
        !store
            .lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM opencode_previous_locator)",
                [],
                |row| row.get::<_, bool>(0)
            )
            .unwrap()
    );
    assert!(
        !store
            .session_source_is_allowed(&key, SourceFormat::OpenCodeSqliteV1)
            .unwrap()
    );
    let other = binding("mac-volume:other:42");
    reconcile_test(&store, &other, true, 1);
    assert_eq!(
        canonical_key(&store.lock(), &other, "ses_test").unwrap(),
        None
    );
}

#[test]
fn stable_keys_seek_by_native_id_without_scanning_the_agent() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let db = store.lock();
    let mut query = db
        .prepare(&format!("EXPLAIN QUERY PLAN {HAS_HISTORY}"))
        .unwrap();
    let plan = query
        .query_map(["ses_test", "stable"], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        plan.iter().any(|step| step.contains("SEARCH session USING")
            && step.contains("opencode_session_native_id")),
        "{plan:?}"
    );
}

#[test]
fn no_legacy_match_after_a_volume_swap_or_inode_reuse() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let old = session(&binding("1:42"), 100);
    store.upsert_sessions(&[old], &[]).unwrap();
    let current = binding("mac-volume:current:42");
    reconcile_test(&store, &current, false, 1);
    reconcile_test(&store, &current, true, i64::MAX as u64);
    assert_eq!(
        canonical_key(&store.lock(), &current, "ses_test").unwrap(),
        None
    );
}

#[cfg(target_os = "macos")]
#[test]
fn macos_admission_upgrades_the_raw_key_without_losing_v2_selection() {
    use std::os::unix::fs::MetadataExt;

    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let path = directory.path().join("opencode.db");
    let file = std::fs::File::create(&path).unwrap();
    let metadata = file.metadata().unwrap();
    let old = OpenCodeDatabaseBinding {
        database_path: path.clone(),
        file_identity: format!("{}:{}", metadata.dev(), metadata.ino()),
    };
    let mut raw = session(&old, 100);
    raw.key = SessionKey::new("native", "opencode", "ses_test");
    raw.source_label = opencode_v2_source_label("ses_test");
    store.upsert_sessions(&[raw.clone()], &[]).unwrap();
    store
        .lock()
        .execute(
            "INSERT INTO opencode_legacy_database_key VALUES ('ses_test', ?1, ?2)",
            params![path.to_str(), old.file_identity],
        )
        .unwrap();
    let current = OpenCodeDatabaseBinding {
        database_path: path,
        file_identity: SourceStat::opencode_database_identity(&file).unwrap(),
    };
    assert!(current.matches_file());
    assert_eq!(
        store
            .opencode_database_session_key(&current, "ses_test")
            .unwrap(),
        raw.key
    );
    raw.activity_cursor = session(&current, 200).activity_cursor;
    store
        .upsert_sessions(std::slice::from_ref(&raw), &[])
        .unwrap();
    store.delete_session(&raw.key).unwrap();
    let key = store
        .opencode_database_session_key(&current, "ses_test")
        .unwrap();
    assert_eq!(key, raw.key);
    assert!(
        !store
            .session_source_is_allowed(&key, SourceFormat::OpenCodeSqliteV1)
            .unwrap()
    );
}
