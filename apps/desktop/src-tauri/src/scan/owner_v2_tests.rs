use super::*;
use antiburn_local::analysis::SourceFormat;
use std::sync::atomic::AtomicI64;

fn source(path: &std::path::Path, id: &str, format: SourceFormat) -> SessionLog {
    SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: path.to_path_buf(),
            session_id: id.into(),
            source_format: Some(format),
        },
        updated_at: Some(1),
        environment: DiscoveryEnvironment::Native,
    }
}

fn fixture(path: &std::path::Path, cwd: &std::path::Path) -> rusqlite::Connection {
    let connection = rusqlite::Connection::open(path).unwrap();
    connection.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    connection.execute_batch(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../crates/antiburn-local/src/discovery/agents/tests/fixtures/opencode_pinned_mixed.sql"
    ))).unwrap();
    connection.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
         VALUES ('ses_selected', 'project', 'selected', ?1, 'V1 title', '1', 1000, 1000),
                ('ses_v1_only', 'project', 'v1-only', ?1, 'V1 only', '1', 1000, 1000)",
        [cwd.to_str().unwrap()],
    ).unwrap();
    connection
}

fn migrate(connection: &rusqlite::Connection, cwd: &std::path::Path) {
    connection.execute(
        "INSERT INTO session_v2 (id, project_id, slug, directory, title, version, time_created, time_updated)
         VALUES ('ses_selected', 'project', 'selected', ?1, 'V2 title', '2', 1000, 1000)",
        [cwd.to_str().unwrap()],
    ).unwrap();
    connection.execute_batch(
        "INSERT INTO session_message VALUES ('message', 'ses_selected', 'user', 1, 1000, 1000, '{\"text\":\"before\"}')"
    ).unwrap();
}

async fn scan_at(store: &Store, home: &std::path::Path, logs: Vec<SessionLog>, epoch: i64) {
    let mut writer = IncrementalAdmission {
        io: AdmissionIo::Test {
            cancel: Arc::new(AtomicBool::new(false)),
            reports: Arc::new(Mutex::new(Vec::new())),
            now: Arc::new(AtomicI64::new(epoch)),
            cancel_after_report: false,
            storage_app: None,
        },
        store,
        previous_records: HashMap::new(),
        evidence_agents: vec!["opencode"],
        write_fence: store.capture_destructive_write_epoch(),
        error: None,
        outcomes: HashMap::new(),
        list_changed: false,
        #[cfg(feature = "cloud")]
        folder_counts_dirty: false,
    };
    let policy = OwnerPolicy {
        home: home.to_path_buf(),
        repository_policy: store.repository_policy_snapshot().unwrap(),
        cutoff: None,
        progress: false,
        refresh_repositories: false,
        preparation_profile: PreparationProfile::Standard,
        source_refresh: None,
        hooks: None,
    };
    let (sender, finite) = mpsc::channel(1);
    if !logs.is_empty() {
        sender
            .send(DiscoveryBatch {
                agent: AgentKind::OpenCode,
                candidates: logs,
                complete: true,
            })
            .await
            .unwrap();
    }
    drop(sender);
    let (_sender, live) = mpsc::channel(1);
    tokio::time::timeout(
        Duration::from_secs(10),
        run(finite, live, None, &policy, &mut writer),
    )
    .await
    .unwrap();
    writer.finish().unwrap();
}

fn key(id: &str) -> SessionKey {
    SessionKey::new("native", "opencode", id)
}

#[tokio::test]
async fn backed_up_opencode_probe_does_not_block_another_agent() {
    let mut inbox = ProbeInbox::new();
    let mut queue = ScanQueue::new();
    let path = std::path::Path::new("opencode.db");
    let opencode = inbox.sender(AgentKind::OpenCode);
    let page = |start: usize| DiscoveryBatch {
        agent: AgentKind::OpenCode,
        candidates: (start..start + BATCH_SIZE)
            .map(|index| {
                source(
                    path,
                    &format!("ses_{index}"),
                    SourceFormat::OpenCodeSqliteV2,
                )
            })
            .collect(),
        complete: false,
    };
    for start in (0..OPENCODE_PENDING_LIMIT).step_by(BATCH_SIZE) {
        opencode.try_send(page(start)).unwrap();
        for log in inbox.recv(&queue).await.unwrap().candidates {
            enqueue(&mut queue, log, WorkOrigin::Live);
        }
    }
    while queue.dispatch().is_some() {}
    assert_eq!(queue.running_len(), 3);
    opencode.try_send(page(OPENCODE_PENDING_LIMIT)).unwrap();
    opencode
        .try_send(page(OPENCODE_PENDING_LIMIT + BATCH_SIZE))
        .unwrap();
    assert!(
        opencode
            .try_send(page(OPENCODE_PENDING_LIMIT + 2 * BATCH_SIZE))
            .is_err()
    );

    let agent = AgentKind::Claude;
    inbox
        .sender(agent)
        .try_send(DiscoveryBatch {
            agent,
            candidates: vec![SessionLog {
                agent_type: agent,
                source: SessionSource::File("active.jsonl".into()),
                updated_at: Some(1),
                environment: DiscoveryEnvironment::Native,
            }],
            complete: false,
        })
        .unwrap();
    let batch = tokio::time::timeout(Duration::from_secs(1), inbox.recv(&queue))
        .await
        .expect("the other agent has capacity")
        .unwrap();
    assert_eq!(batch.agent, agent);
    for log in batch.candidates {
        enqueue(&mut queue, log, WorkOrigin::Live);
    }
    assert_eq!(queue.dispatch().unwrap().work.payload.agent_type, agent);
    assert_eq!(opencode.capacity(), 0);
}

#[tokio::test]
async fn repeated_opencode_pages_leave_unchanged_metadata_and_hash_schedule_intact() {
    use antiburn_local::discovery::agents::opencode::read_database_page;

    const ACTIVITY: i64 = 1_800_000_000;
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    migrate(&native, home.path());
    native
        .execute(
            "UPDATE session_v2 SET time_created = ?1, time_updated = ?1",
            [ACTIVITY * 1000],
        )
        .unwrap();
    native
        .execute(
            "UPDATE session_message SET time_created = ?1, time_updated = ?1",
            [(ACTIVITY + 10) * 1000],
        )
        .unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let key = opencode_database_test_key(&path, "ses_selected");

    let mut checkpoint = None;
    let mut pages = Vec::new();
    loop {
        let page = read_database_page(path.clone(), ACTIVITY - 1, 1, checkpoint)
            .await
            .unwrap();
        if !page.logs.is_empty() {
            pages.push(page.logs);
        }
        checkpoint = page.next;
        if checkpoint.is_none() {
            break;
        }
    }
    assert_eq!(pages.len(), 2);
    assert_eq!(pages[0][0].updated_at, Some(ACTIVITY));
    assert_eq!(pages[1][0].updated_at, Some(ACTIVITY + 10));
    for logs in &pages {
        scan_at(&store, home.path(), logs.clone(), ACTIVITY + 10).await;
    }
    let saved = store.session(&key).unwrap().unwrap();
    assert_eq!(saved.updated_at_epoch, Some(ACTIVITY + 10));
    assert!(saved.source_fingerprint.is_some());
    let revision = store.revision();
    let next_hash = store.next_source_fingerprint_attempt().unwrap();

    for logs in &pages {
        scan_at(&store, home.path(), logs.clone(), ACTIVITY + 11).await;
        assert_eq!(store.session(&key).unwrap(), Some(saved.clone()));
        assert_eq!(
            store.revision(),
            revision,
            "an unchanged page wrote metadata"
        );
        assert_eq!(store.next_source_fingerprint_attempt().unwrap(), next_hash);
    }

    native
        .execute("UPDATE session_v2 SET title = 'Renamed session'", [])
        .unwrap();
    scan_at(&store, home.path(), pages[1].clone(), ACTIVITY + 12).await;
    let updated = store.session(&key).unwrap().unwrap();
    assert_eq!(updated.updated_at_epoch, saved.updated_at_epoch);
    assert_eq!(updated.title.as_deref(), Some("Renamed session"));
    assert_ne!(updated.activity_cursor, saved.activity_cursor);
    assert_ne!(updated.source_fingerprint, saved.source_fingerprint);
}

#[test]
fn admitted_pages_skip_only_older_activity_from_the_same_database_and_format() {
    let path = std::path::Path::new("opencode.db");
    let mut log = source(path, "ses_selected", SourceFormat::OpenCodeSqliteV2);
    let mut pages = AdmittedPages::default();
    assert!(!pages.covers(&log));
    pages.remember(&identity(&log), 2);
    assert!(pages.covers(&log));
    log.updated_at = Some(2);
    assert!(pages.covers(&log));
    log.updated_at = Some(3);
    assert!(!pages.covers(&log));
    assert!(!pages.covers(&source(
        path,
        "ses_selected",
        SourceFormat::OpenCodeSqliteV1
    )));
    assert!(!pages.covers(&source(
        std::path::Path::new("opencode-beta.db"),
        "ses_selected",
        SourceFormat::OpenCodeSqliteV2,
    )));
}

#[tokio::test]
async fn opencode_revision_waits_for_a_readable_header_and_repairs_older_rows() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    let log = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV1);
    let key = opencode_database_test_key(&path, "ses_selected");
    let store = Store::open_in_memory(home.path()).unwrap();
    scan_at(&store, home.path(), vec![log.clone()], 1000).await;
    let original = store.session(&key).unwrap().unwrap();
    let original_store_revision = store.revision();

    native
        .execute_batch(
            "UPDATE session SET title = 'Renamed session' WHERE id = 'ses_selected';
             ALTER TABLE session RENAME COLUMN directory TO unavailable_directory;",
        )
        .unwrap();
    let unread_revision = fingerprint::admission_revision(&log).await.unwrap();
    assert_ne!(unread_revision, original.activity_cursor);
    assert!(session_log_read(&log).await.is_none());
    scan_at(&store, home.path(), vec![log.clone()], 1001).await;
    assert_eq!(store.session(&key).unwrap().unwrap(), original);
    assert_eq!(store.revision(), original_store_revision);

    let new_cwd = home.path().join("new-cwd");
    std::fs::create_dir(&new_cwd).unwrap();
    native
        .execute_batch("ALTER TABLE session RENAME COLUMN unavailable_directory TO directory;")
        .unwrap();
    native
        .execute(
            "UPDATE session SET directory = ?1 WHERE id = 'ses_selected'",
            [new_cwd.to_str().unwrap()],
        )
        .unwrap();
    scan_at(&store, home.path(), vec![log.clone()], 1002).await;
    let repaired = store.session(&key).unwrap().unwrap();
    assert_eq!(repaired.title.as_deref(), Some("Renamed session"));
    assert_eq!(repaired.recorded_cwd.as_deref(), new_cwd.to_str());
    assert_eq!(
        repaired.activity_cursor,
        fingerprint::admission_revision(&log).await.unwrap()
    );

    for (title, cwd) in [
        (&original.title, &repaired.cwd),
        (&repaired.title, &original.cwd),
    ] {
        // Older builds could store current revision state beside stale header fields.
        store
            .lock()
            .execute(
                "UPDATE session SET title = ?1, cwd = ?2, recorded_cwd = ?2 WHERE session_id = ?3",
                rusqlite::params![title, cwd, key.session_id],
            )
            .unwrap();
        scan_at(&store, home.path(), vec![log.clone()], 1003).await;
        assert_eq!(store.session(&key).unwrap().unwrap(), repaired);
    }
    let revision = store.revision();
    scan_at(&store, home.path(), vec![log], 1004).await;
    assert_eq!(store.revision(), revision);
}

#[tokio::test]
async fn opencode_absent_cwd_is_checked_once_and_repairs_older_metadata() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    migrate(&native, home.path());
    native
        .execute_batch(
            "ALTER TABLE session_v2 DROP COLUMN directory;
             ALTER TABLE session_v2 ADD COLUMN directory TEXT;",
        )
        .unwrap();
    let log = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV2);
    let key = opencode_database_test_key(&path, "ses_selected");
    let store = Store::open_in_memory(home.path()).unwrap();
    scan_at(&store, home.path(), vec![log.clone()], 1000).await;
    let saved = store.session(&key).unwrap().unwrap();
    assert_eq!(saved.recorded_cwd.as_deref(), Some(""));
    assert!(saved.cwd.is_none());
    let folder_version = format!("database-history-v1:{}", saved.activity_cursor);
    assert_eq!(
        store
            .folder_session_activity_for_version(&key, &folder_version)
            .unwrap(),
        Some((Some(1), true))
    );
    let revision = store.revision();
    scan_at(&store, home.path(), vec![log.clone()], 1001).await;
    assert_eq!(store.revision(), revision);

    store
        .lock()
        .execute(
            "UPDATE session SET recorded_cwd = NULL, cwd = '/old-index-folder'
              WHERE session_id = ?1",
            [&key.session_id],
        )
        .unwrap();
    scan_at(&store, home.path(), vec![log.clone()], 1002).await;
    assert_eq!(store.session(&key).unwrap().unwrap(), saved);
    let revision = store.revision();
    scan_at(&store, home.path(), vec![log], 1003).await;
    assert_eq!(store.revision(), revision);
}

#[tokio::test]
async fn oversized_hash_waits_for_a_new_revision_and_then_resumes_evidence() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    migrate(&native, home.path());
    native
        .execute_batch("UPDATE session_message SET data = zeroblob(8388609)")
        .unwrap();
    let log = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV2);
    let key = opencode_database_test_key(&path, "ses_selected");
    let store = Store::open_in_memory(home.path()).unwrap();
    for epoch in [1000, 2000] {
        scan_at(&store, home.path(), vec![log.clone()], epoch).await;
        assert_eq!(
            store.next_source_fingerprint_attempt().unwrap(),
            Some(87_400)
        );
        assert_eq!(
            store.evidence(&key).unwrap().unwrap().last_error.as_deref(),
            Some("source-unreadable:fingerprint-size-limit")
        );
        assert!(
            store
                .claim_next_evidence(&["opencode"], epoch, 60)
                .unwrap()
                .is_none()
        );
    }
    native
        .execute_batch(
            "UPDATE session_message SET data = '{}', time_updated = 3000;
        UPDATE session_v2 SET time_updated = 3000",
        )
        .unwrap();
    scan_at(&store, home.path(), vec![log], 3000).await;
    assert!(
        store
            .session(&key)
            .unwrap()
            .unwrap()
            .source_fingerprint
            .is_some()
    );
    assert_eq!(
        store
            .claim_next_evidence(&["opencode"], 3000, 60)
            .unwrap()
            .unwrap()
            .key,
        key
    );
}

#[tokio::test]
async fn a_payload_only_repair_recovers_at_the_daily_size_check() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    migrate(&native, home.path());
    native
        .execute_batch("UPDATE session_message SET data = zeroblob(8388609)")
        .unwrap();
    let log = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV2);
    let key = opencode_database_test_key(&path, "ses_selected");
    let store = Store::open_in_memory(home.path()).unwrap();
    scan_at(&store, home.path(), vec![log], 1000).await;
    native
        .execute_batch("UPDATE session_message SET data = '{}'")
        .unwrap();
    scan_at(&store, home.path(), vec![], 87_400).await;
    assert!(
        store
            .session(&key)
            .unwrap()
            .unwrap()
            .source_fingerprint
            .is_some()
    );
    assert_eq!(
        store
            .claim_next_evidence(&["opencode"], 87_400, 60)
            .unwrap()
            .unwrap()
            .key,
        key
    );
}

#[tokio::test]
async fn unchanged_opencode_revision_restores_a_quarantined_fingerprint_path() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    migrate(&native, home.path());
    let log = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV2);
    let key = opencode_database_test_key(&path, "ses_selected");
    let store = Store::open_in_memory(home.path()).unwrap();
    scan_at(&store, home.path(), vec![log.clone()], 1000).await;
    let saved = store.session(&key).unwrap().unwrap();
    assert!(saved.source_fingerprint.is_some());
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(1300));

    drop(native);
    let backup = home.path().join("saved.db");
    std::fs::rename(&path, &backup).unwrap();
    scan_at(&store, home.path(), Vec::new(), 1300).await;
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), None);
    assert!(
        store
            .session(&key)
            .unwrap()
            .unwrap()
            .source_fingerprint
            .is_none()
    );

    std::fs::rename(&backup, &path).unwrap();
    scan_at(&store, home.path(), vec![log], 1301).await;
    assert_eq!(store.session(&key).unwrap().unwrap(), saved);
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(1601));
}

#[tokio::test]
async fn unchanged_opencode_v1_revision_can_learn_a_fork_parent() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    native.execute_batch(
        r#"UPDATE session SET title = 'Work (fork #1)' WHERE id = 'ses_selected';
           INSERT INTO message VALUES
               ('child-a', 'ses_selected', 1000, 1000, '{"role":"user"}'),
               ('child-b', 'ses_selected', 2000, 2000, '{"role":"assistant"}'),
               ('child-c', 'ses_selected', 3000, 3000, '{"role":"user"}');
           INSERT INTO part VALUES
               ('part-child-a', 'child-a', 'ses_selected', 1000, 1000, '{"type":"text","text":"A"}'),
               ('part-child-b', 'child-b', 'ses_selected', 2000, 2000, '{"type":"text","text":"B"}'),
               ('part-child-c', 'child-c', 'ses_selected', 3000, 3000, '{"type":"text","text":"C"}');"#,
    ).unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let child = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV1);
    let child_key = opencode_database_test_key(&path, "ses_selected");
    scan_at(&store, home.path(), vec![child.clone()], 1000).await;
    let saved = store.session(&child_key).unwrap().unwrap();
    assert!(saved.fork_parent_session_id.is_none());

    native.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
             VALUES ('ses_parent', 'project', 'parent', ?1, 'Work', '1', 1000, 1000)",
        [home.path().to_str().unwrap()],
    ).unwrap();
    native.execute_batch(
        r#"INSERT INTO message VALUES
               ('parent-a', 'ses_parent', 1000, 1000, '{"role":"user"}'),
               ('parent-b', 'ses_parent', 2000, 2000, '{"role":"assistant"}');
           INSERT INTO part VALUES
               ('part-parent-a', 'parent-a', 'ses_parent', 1000, 1000, '{"type":"text","text":"A"}'),
               ('part-parent-b', 'parent-b', 'ses_parent', 2000, 2000, '{"type":"text","text":"B"}');"#,
    ).unwrap();
    scan_at(&store, home.path(), vec![child.clone()], 1001).await;
    let linked = store.session(&child_key).unwrap().unwrap();
    assert_eq!(linked.activity_cursor, saved.activity_cursor);
    let parent_key = opencode_database_test_key(&path, "ses_parent");
    assert_eq!(linked.fork_parent_session_id, Some(parent_key.session_id));
    let revision = store.revision();
    scan_at(&store, home.path(), vec![child], 1002).await;
    assert_eq!(store.revision(), revision);
}

#[tokio::test]
async fn production_scan_switches_to_v2_and_reconstructs_its_strict_fingerprint_after_restart() {
    let state = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    let v1 = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV1);
    let v2 = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV2);
    let key = opencode_database_test_key(&path, "ses_selected");
    let store = Store::open(state.path()).unwrap();
    scan_at(&store, home.path(), vec![v1], 1000).await;
    let first = store.session(&key).unwrap().unwrap();
    assert_eq!(first.source_label, format!("opencode:{}", key.session_id));
    assert!(first.source_fingerprint.is_some());
    migrate(&native, home.path());
    scan_at(&store, home.path(), vec![v2.clone()], 1001).await;
    let selected = store.session(&key).unwrap().unwrap();
    assert_eq!(selected.source_label, indexed_source_label(&v2, &key));
    let revision = fingerprint::admission_revision(&v2).await.unwrap();
    let strict = fingerprint::strict_fingerprint(&v2, &revision)
        .await
        .unwrap();
    assert_eq!(
        selected.source_fingerprint.as_deref(),
        Some(strict.as_str())
    );
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(1301));
    drop(store);

    native
        .execute(
            "UPDATE session_message SET data = '{\"text\":\"edited\"}'",
            [],
        )
        .unwrap();
    let store = Store::open(state.path()).unwrap();
    scan_at(&store, home.path(), Vec::new(), 1301).await;
    let current = store.session(&key).unwrap().unwrap();
    assert_eq!(current.source_label, indexed_source_label(&v2, &key));
    assert_ne!(current.source_fingerprint.as_ref(), Some(&strict));
    assert_eq!(
        current.source_fingerprint,
        fingerprint::strict_fingerprint(&v2, &revision).await
    );
}

#[tokio::test]
async fn production_scan_hides_retained_v1_after_v2_deletion_app_delete_and_restart_until_clear() {
    let state = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("opencode.db");
    let native = fixture(&path, home.path());
    migrate(&native, home.path());
    let v1 = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV1);
    let v2 = source(&path, "ses_selected", SourceFormat::OpenCodeSqliteV2);
    let v1_only = source(&path, "ses_v1_only", SourceFormat::OpenCodeSqliteV1);
    let selected_key = opencode_database_test_key(&path, "ses_selected");
    let v1_only_key = opencode_database_test_key(&path, "ses_v1_only");
    let new_v1_key = opencode_database_test_key(&path, "ses_new_v1");
    let store = Store::open(state.path()).unwrap();
    scan_at(&store, home.path(), vec![v2.clone(), v1_only.clone()], 1000).await;
    native
        .execute("DELETE FROM session_v2 WHERE id = 'ses_selected'", [])
        .unwrap();
    native.execute(
        "INSERT INTO session (id, project_id, slug, directory, title, version, time_created, time_updated)
         VALUES ('ses_new_v1', 'project', 'new-v1', ?1, 'New V1 only', '1', 2000, 2000)",
        [home.path().to_str().unwrap()],
    ).unwrap();
    let new_v1 = source(&path, "ses_new_v1", SourceFormat::OpenCodeSqliteV1);
    assert!(fingerprint::source_is_deleted(&v2));
    assert!(fingerprint::admission_revision(&v1).await.is_some());
    scan_at(&store, home.path(), vec![v1.clone()], 1300).await;
    assert_eq!(
        store.session(&selected_key).unwrap().unwrap().source_label,
        indexed_source_label(&v2, &selected_key)
    );
    assert!(
        store
            .pending_source_fingerprint(&selected_key)
            .unwrap()
            .unwrap()
            .source_path
            .is_none()
    );
    store.delete_session(&selected_key).unwrap().unwrap();
    drop(store);

    let store = Store::open(state.path()).unwrap();
    scan_at(
        &store,
        home.path(),
        vec![v1.clone(), v1_only.clone(), new_v1.clone()],
        1600,
    )
    .await;
    assert!(store.session(&selected_key).unwrap().is_none());
    assert_eq!(
        store.session(&new_v1_key).unwrap().unwrap().source_label,
        indexed_source_label(&new_v1, &new_v1_key)
    );
    assert_eq!(
        store.session(&v1_only_key).unwrap().unwrap().source_label,
        indexed_source_label(&v1_only, &v1_only_key)
    );
    store.clear_local_session_data().unwrap();
    drop(store);

    let store = Store::open(state.path()).unwrap();
    scan_at(&store, home.path(), vec![v1.clone()], 1900).await;
    assert_eq!(
        store.session(&selected_key).unwrap().unwrap().source_label,
        indexed_source_label(&v1, &selected_key)
    );
    assert!(
        store
            .session(&selected_key)
            .unwrap()
            .unwrap()
            .source_fingerprint
            .is_some()
    );
}

#[tokio::test]
async fn production_scan_preserves_duplicate_ids_and_v2_selection_is_store_scoped() {
    const ROOT_ENV: &str = "ANTIBURN_TEST_OPENCODE_SCOPED_ROOT";
    let Some(root) = std::env::var_os(ROOT_ENV) else {
        let directory = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scan::owner::v2_tests::production_scan_preserves_duplicate_ids_and_v2_selection_is_store_scoped",
                "--nocapture",
            ])
            .env(ROOT_ENV, directory.path())
            .env("OPENCODE_DATA_DIR", directory.path())
            .env_remove("OPENCODE_DB")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated discovery regression failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let home = PathBuf::from(root);
    let state = tempfile::tempdir().unwrap();
    let legacy_path = home.join("opencode.db");
    let current_path = home.join("opencode-preview.db");
    let legacy = fixture(&legacy_path, &home);
    let current = fixture(&current_path, &home);
    migrate(&current, &home);
    let v1 = source(&legacy_path, "ses_selected", SourceFormat::OpenCodeSqliteV1);
    let v2 = source(
        &current_path,
        "ses_selected",
        SourceFormat::OpenCodeSqliteV2,
    );
    let store = Store::open(state.path()).unwrap();
    let v1_key = opencode_database_test_key(&legacy_path, "ses_selected");
    let v2_key = opencode_database_test_key(&current_path, "ses_selected");
    assert_ne!(v1_key, v2_key);
    let explorer = Explorers::DISK.get(&AgentKind::OpenCode);
    scan_at(
        &store,
        &home,
        explorer.discover_recent(1000, 1000).await,
        1000,
    )
    .await;
    for (key, source, path) in [(&v1_key, &v1, &legacy_path), (&v2_key, &v2, &current_path)] {
        let record = store.session(key).unwrap().unwrap();
        assert_eq!(record.source_label, indexed_source_label(source, key));
        assert!(record.source_fingerprint.is_some());
        let activity = SessionActivityKey::new("native", "opencode", &record.source_label);
        assert_eq!(
            store
                .session_records_for_activity_keys(std::slice::from_ref(&activity))
                .unwrap()[&activity]
                .key,
            *key,
        );
        assert!(matches!(
            crate::analysis::locate_indexed_session_source(AgentKind::OpenCode, &record).await,
            Some(SessionSource::ProviderDb { db_path, session_id, .. })
                if db_path == *path && session_id == "ses_selected"
        ));
    }

    store.delete_session(&v2_key).unwrap().unwrap();
    current
        .execute("DELETE FROM session_v2 WHERE id = 'ses_selected'", [])
        .unwrap();
    drop(store);
    let store = Store::open(state.path()).unwrap();
    scan_at(
        &store,
        &home,
        explorer.discover_recent(1301, 1301).await,
        1301,
    )
    .await;
    assert!(store.session(&v2_key).unwrap().is_none());
    assert!(store.session(&v1_key).unwrap().is_some());

    legacy
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(legacy);
    std::fs::rename(&legacy_path, home.join("old-database.saved")).unwrap();
    let _replacement = fixture(&legacy_path, &home);
    let replacement_key = opencode_database_test_key(&legacy_path, "ses_selected");
    assert_ne!(replacement_key, v1_key);
    scan_at(
        &store,
        &home,
        explorer.discover_recent(1302, 1302).await,
        1302,
    )
    .await;
    let old = store.session(&v1_key).unwrap().unwrap();
    assert!(store.session(&replacement_key).unwrap().is_some());
    assert!(
        crate::analysis::locate_indexed_session_source(AgentKind::OpenCode, &old)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn production_missing_database_keeps_retained_v1_fragments_hidden_until_clear() {
    const ROOT_ENV: &str = "ANTIBURN_TEST_OPENCODE_SELECTION_ROOT";
    let Some(root) = std::env::var_os(ROOT_ENV) else {
        // Isolate discovery overrides from other tests in this process.
        let directory = tempfile::tempdir().unwrap();
        let output = std::process::Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scan::owner::v2_tests::production_missing_database_keeps_retained_v1_fragments_hidden_until_clear",
                "--nocapture",
            ])
            .env(ROOT_ENV, directory.path())
            .env("OPENCODE_DATA_DIR", directory.path())
            .env("OPENCODE_DB", "opencode.db")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "isolated discovery regression failed:\n{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        return;
    };
    let home = PathBuf::from(root);
    let state = tempfile::tempdir().unwrap();
    let path = home.join("opencode.db");
    let native = fixture(&path, &home);
    migrate(&native, &home);
    let selected_key = opencode_database_test_key(&path, "ses_selected");
    let fragments = home.join("storage/session/global");
    std::fs::create_dir_all(&fragments).unwrap();
    for id in ["ses_selected", "ses_fragment_only"] {
        std::fs::write(
            fragments.join(format!("{id}.json")),
            serde_json::json!({
                "id": id, "directory": home, "title": "Retained V1 fragment",
                "time": {"created": 1000, "updated": 1000},
            })
            .to_string(),
        )
        .unwrap();
    }
    let explorer = Explorers::DISK.get(&AgentKind::OpenCode);
    let store = Store::open(state.path()).unwrap();
    scan_at(
        &store,
        &home,
        explorer.discover_recent(1000, 1000).await,
        1000,
    )
    .await;
    let v2_label =
        crate::store::selected_source::opencode_v2_source_label(&selected_key.session_id);
    assert_eq!(
        store.session(&selected_key).unwrap().unwrap().source_label,
        v2_label
    );
    native
        .execute_batch("PRAGMA wal_checkpoint(TRUNCATE)")
        .unwrap();
    drop(native);
    std::fs::rename(&path, home.join("removed-database.saved")).unwrap();
    assert!(!path.exists());

    let logs = explorer.discover_recent(1000, 1000).await;
    let retained = logs
        .iter()
        .find(|log| log.source_label() == "opencode:ses_selected")
        .unwrap();
    let SessionSource::Inline { content, .. } = &retained.source else {
        panic!("missing database must reach legacy fragment discovery");
    };
    assert_eq!(
        crate::analysis::source_format(retained.agent_type, &retained.source),
        SourceFormat::OpenCodeJsonl
    );
    let export_path = home.join("retained-selected.jsonl");
    std::fs::write(&export_path, content).unwrap();
    let file = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::File(export_path),
        updated_at: Some(1),
        environment: DiscoveryEnvironment::Native,
    };
    let mut candidates = logs.clone();
    candidates.push(file.clone());
    scan_at(&store, &home, candidates, 1300).await;
    assert_eq!(
        store.session(&selected_key).unwrap().unwrap().source_label,
        v2_label
    );
    assert!(store.session(&key("ses_fragment_only")).unwrap().is_some());
    store.delete_session(&selected_key).unwrap().unwrap();
    drop(store);

    let store = Store::open(state.path()).unwrap();
    let mut candidates = explorer.discover_recent(1000, 1000).await;
    candidates.push(file.clone());
    scan_at(&store, &home, candidates, 1600).await;
    assert!(store.session(&selected_key).unwrap().is_none());
    assert!(store.session(&key("ses_selected")).unwrap().is_none());
    assert!(store.session(&key("ses_fragment_only")).unwrap().is_some());
    store.clear_local_session_data().unwrap();
    drop(store);

    let store = Store::open(state.path()).unwrap();
    scan_at(
        &store,
        &home,
        explorer.discover_recent(1000, 1000).await,
        1900,
    )
    .await;
    let restored = store.session(&key("ses_selected")).unwrap().unwrap();
    assert_eq!(restored.source_kind, "inline");
    assert_eq!(restored.source_label, "opencode:ses_selected");
    store.delete_session(&key("ses_selected")).unwrap().unwrap();
    scan_at(&store, &home, vec![file.clone()], 1901).await;
    assert_eq!(
        store
            .session(&key("ses_selected"))
            .unwrap()
            .unwrap()
            .source_label,
        file.source_label()
    );
}
