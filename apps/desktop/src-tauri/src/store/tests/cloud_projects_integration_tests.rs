use super::*;

#[test]
fn cloud_folder_queries_use_their_page_indexes() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let connection = store.lock();
    let recent_projects = format!("{RECENT_SESSIONS}{RECENT_PROJECTS}");
    let opencode_hints = opencode_hints_sql();
    for (query, keys, index) in [
        (SUGGESTION_PAGE, &["", "", "32"][..], "cloud_session_cwd"),
        (recent_projects.as_str(), &["32"][..], "cloud_session_cwd"),
        (
            opencode_hints.as_str(),
            &["/Example/project", "32"][..],
            "cloud_opencode_cwd",
        ),
        (CLAUDE_SOURCE_PAGE, &["", "32"][..], "cloud_claude_source"),
    ] {
        let mut statement = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {query}"))
            .unwrap();
        let steps = statement
            .query_map(rusqlite::params_from_iter(keys), |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            steps.iter().any(|step| step.contains(index)),
            "Expected {index}: {steps:?}"
        );
    }
}

#[test]
fn cloud_project_hint_returns_the_raw_id_for_a_scoped_opencode_session() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let key = crate::store::selected_source::OpenCodeDatabaseBinding {
        database_path: directory.path().join("opencode.db"),
        file_identity: "fixture".into(),
    }
    .session_key(&"x".repeat(128));
    let label = crate::store::selected_source::opencode_v2_source_label(&key.session_id);
    store
        .lock()
        .execute(
            "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
            source_format, cwd, first_seen_at, last_seen_at)
          VALUES ('native', 'opencode', ?1, 'providerDb', ?2,
            '\"open_code_v2_sqlite\"', '/Example/project', 'now', 'now')",
            params![key.session_id, label],
        )
        .unwrap();
    assert_eq!(
        store
            .cloud_opencode_session_ids(&["/Example/project".into()], 1)
            .unwrap(),
        ["x".repeat(128)],
    );
}

#[test]
fn cloud_folder_queries_do_not_wait_for_the_writer_connection() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let writer = store.lock();
    writer
        .execute_batch(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
              first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','pi','synthetic','file','synthetic','/Example/project','synthetic','synthetic',1);",
        )
        .unwrap();
    let reader = store
        .open_reader(std::time::Duration::from_millis(100))
        .unwrap();
    let rows = reader.cloud_project_suggestions_page(None, 32).unwrap();
    assert_eq!(rows[0].cwd, "/Example/project");
    drop(writer);
}

#[test]
fn recent_worktree_hints_seek_the_session_activity_index() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let connection = store.lock();
    let mut statement = connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {RECENT_SESSIONS} {RECENT_WORKTREE_CWDS}"
        ))
        .unwrap();
    let steps = statement
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        steps
            .iter()
            .any(|step| step.contains("SEARCH session USING INDEX session_recency_keyset")),
        "{steps:?}"
    );
}

#[test]
fn cloud_project_pages_stay_complete_when_session_activity_changes() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    for (index, environment, agent, cwd, activity) in [
        (1, "native", "claude-code", "/Example/project", 400),
        (2, "native", "codex", "/Example/project", 100),
        (3, "wsl:example", "claude-code", "/Example/project", 300),
        (4, "native", "pi", "/Example/older", 300),
    ] {
        store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,recorded_cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES(?1,?2,?3,'file','/Example/native/session.jsonl',?4,?4,'synthetic','synthetic',?5)",
                 params![environment, agent, format!("session-{index}"), cwd, activity],
            )
            .unwrap();
    }
    store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
            first_seen_at,last_seen_at,updated_at_epoch)
         VALUES('native','claude-code','inferred','file','/Example/native/session.jsonl',
             '/Example/inferred','synthetic','synthetic',NULL)",
            [],
        )
        .unwrap();
    let first = store.cloud_project_suggestions_page(None, 1).unwrap();
    assert_eq!(first[0].cwd, "/Example/inferred");
    let cursor = Cursor {
        environment: first[0].environment.clone(),
        cwd: first[0].cwd.clone(),
        scan_id: "synthetic".into(),
    };
    store
        .lock()
        .execute(
            "UPDATE session SET updated_at_epoch=500 WHERE agent='pi'",
            [],
        )
        .unwrap();
    let next = store
        .cloud_project_suggestions_page(Some(&cursor), 3)
        .unwrap();
    assert_eq!(next.len(), 3);
    assert_eq!(next[0].cwd, "/Example/older");
    assert_eq!(next[0].activity_epoch, Some(500));
    assert_eq!(next[1].cwd, "/Example/project");
    assert_eq!(next[1].agents.len(), 2);
    assert_eq!(next[1].session_count, 2);
    assert_eq!(next[1].activity_epoch, Some(400));
    assert_eq!(next[2].environment, "wsl:example");
    let recent = store.cloud_recent_project_suggestions(2).unwrap();
    assert_eq!(recent[0].cwd, "/Example/older");
    assert_eq!(recent[1].environment, "native");
    assert_eq!(recent[1].cwd, "/Example/project");
    assert_eq!(recent[1].session_count, 2);
    assert_eq!(
        store.cloud_recent_worktree_cwds().unwrap(),
        ["/Example/older", "/Example/project"]
    );
    assert_eq!(
        store.cloud_claude_source_paths_page("", 512).unwrap(),
        vec!["/Example/native/session.jsonl"]
    );
}

#[test]
fn cloud_project_native_id_hints_are_bounded_and_exclude_other_formats_and_environments() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store
        .lock()
        .execute_batch(
            "WITH RECURSIVE sessions(n) AS (
                VALUES(0) UNION ALL SELECT n+1 FROM sessions WHERE n < 512
             )
             INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,
                source_format,cwd,first_seen_at,last_seen_at,updated_at_epoch)
             SELECT 'native','opencode', printf('session-%04d',n),'providerDb',
                'opencode:' || printf('session-%04d',n) || ':open_code_v2_sqlite',
                '\"open_code_v2_sqlite\"','/Example/project','synthetic','synthetic',1
             FROM sessions;",
        )
        .unwrap();
    for (id, environment, kind, label, format) in [
        (
            "foreign",
            "wsl:synthetic",
            "providerDb",
            "open_code_v2_sqlite",
            "open_code_v2_sqlite",
        ),
        (
            "a-v1",
            "native",
            "providerDb",
            "open_code_v2_sqlite",
            "open_code_sqlite_v2",
        ),
        (
            "inline",
            "native",
            "inline",
            "open_code_v2_sqlite",
            "open_code_v2_sqlite",
        ),
        (
            "a-wrong-label",
            "native",
            "providerDb",
            "other",
            "open_code_v2_sqlite",
        ),
    ] {
        store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,
                    source_format,cwd,first_seen_at,last_seen_at,updated_at_epoch)
                 VALUES(?1,'opencode',?2,?3,?4,?5,'/Example/project','synthetic','synthetic',1)",
                params![
                    environment,
                    id,
                    kind,
                    format!("opencode:{id}:{label}"),
                    format!("\"{format}\"")
                ],
            )
            .unwrap();
    }
    let ids = store
        .cloud_opencode_session_ids(&["/Example/project".into()], 512)
        .unwrap();
    assert_eq!(ids.len(), 512);
    assert_eq!(ids[0], "session-0000");
    assert_eq!(ids[511], "session-0511");
    assert!(
        store
            .cloud_opencode_session_ids(&[], 512)
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .cloud_opencode_session_ids(&["/Example/other".into()], 512)
            .unwrap()
            .is_empty()
    );
    assert!(store.cloud_opencode_session_ids(&[], 513).is_err());
    store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,
            source_format,cwd,first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','opencode','z-last','providerDb',
                 'opencode:z-last:open_code_v2_sqlite','\"open_code_v2_sqlite\"',
                 '/Example/last','synthetic','synthetic',1),
                ('native','opencode','middle-1','providerDb',
                 'opencode:middle-1:open_code_v2_sqlite','\"open_code_v2_sqlite\"',
                 '/Example/middle','synthetic','synthetic',1),
                ('native','opencode','middle-2','providerDb',
                 'opencode:middle-2:open_code_v2_sqlite','\"open_code_v2_sqlite\"',
                 '/Example/middle','synthetic','synthetic',1)",
            [],
        )
        .unwrap();
    let shared = store
        .cloud_opencode_session_ids(&["/Example/project".into(), "/Example/last".into()], 512)
        .unwrap();
    assert!(shared.iter().any(|id| id == "z-last"));
    assert!(shared.len() <= 512);
    let shared = store
        .cloud_opencode_session_ids(
            &[
                "/Example/project".into(),
                "/Example/middle".into(),
                "/Example/last".into(),
            ],
            4,
        )
        .unwrap();
    assert_eq!(
        shared,
        ["session-0000", "session-0001", "middle-1", "z-last"]
    );
}
