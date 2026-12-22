use super::*;

const NOW: i64 = 1_800_000_000;

fn global_store(home: &Path) -> (PathBuf, Connection) {
    let folder = app_config_dir_in("Cursor", home).join("User/globalStorage");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join("state.vscdb");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE cursorDiskKV (key TEXT UNIQUE ON CONFLICT REPLACE, value BLOB);
         CREATE TABLE composerHeaders (
             composerId TEXT PRIMARY KEY, workspaceId TEXT, createdAt INTEGER,
             lastUpdatedAt INTEGER, isArchived INTEGER, isSubagent INTEGER, recency INTEGER);
         CREATE INDEX idx_composerHeaders_0
             ON composerHeaders (workspaceId, isSubagent, isArchived, recency);
         CREATE INDEX idx_composerHeaders_1 ON composerHeaders (recency, composerId);",
    )
    .unwrap();
    (path, db)
}

fn synthetic_cwd(name: &str) -> PathBuf {
    let root = if cfg!(windows) {
        r"C:\synthetic"
    } else {
        "/synthetic"
    };
    Path::new(root).join(name)
}

fn set_workspace(home: &Path, id: &str, cwd: &Path, focused: &[&str]) {
    let folder = app_config_dir_in("Cursor", home)
        .join("User/workspaceStorage")
        .join(id);
    std::fs::create_dir_all(&folder).unwrap();
    let uri = url::Url::from_file_path(cwd).unwrap();
    std::fs::write(
        folder.join("workspace.json"),
        json!({"folder": uri.as_str()}).to_string(),
    )
    .unwrap();
    let db = Connection::open(folder.join("state.vscdb")).unwrap();
    db.execute_batch("CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB)")
        .unwrap();
    db.execute(
        "INSERT INTO ItemTable VALUES ('composer.composerData', ?1)",
        [json!({"hasMigratedComposerData": true, "selectedComposerIds": focused}).to_string()],
    )
    .unwrap();
}

fn composer_index_row(db: &Connection, composer: &str, workspace: &str) {
    db.execute(
        "INSERT INTO composerHeaders (composerId, workspaceId, createdAt, lastUpdatedAt, isSubagent)
         VALUES (?1, ?2, ?3, ?3, 0)",
        params![composer, workspace, NOW * 1000],
    )
    .unwrap();
}

fn kv(db: &Connection, key: &str, value: Value) {
    db.execute(
        "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
        params![key, value.to_string()],
    )
    .unwrap();
}

fn bubbles(db: &Connection, composer: &str) {
    kv(
        db,
        &format!("bubbleId:{composer}:z-user"),
        json!({
            "bubbleId": "z-user", "type": 1, "text": "Synthetic user prompt"
        }),
    );
    kv(
        db,
        &format!("bubbleId:{composer}:a-assistant"),
        json!({
            "bubbleId": "a-assistant", "type": 2, "text": "Synthetic assistant reply"
        }),
    );
}

#[tokio::test]
async fn ide_inline_and_desktop_chunked_composers_use_the_shared_local_store() {
    let home = tempfile::tempdir().unwrap();
    let (_, db) = global_store(home.path());
    set_workspace(home.path(), "ide", &synthetic_cwd("ide"), &[]);
    set_workspace(
        home.path(),
        "desktop",
        &synthetic_cwd("desktop"),
        &["desktop-composer"],
    );
    set_workspace(
        home.path(),
        "focused",
        &synthetic_cwd("unrelated"),
        &["desktop-composer"],
    );
    composer_index_row(&db, "ide-composer", "ide");
    composer_index_row(&db, "desktop-composer", "desktop");
    db.execute(
        "UPDATE composerHeaders SET isSubagent = 1 WHERE composerId = 'desktop-composer'",
        [],
    )
    .unwrap();
    kv(
        &db,
        "composerData:ide-composer",
        json!({
            "composerId": "ide-composer",
            "workspaceId": "ide",
            "fullConversationHeadersOnly": [{"bubbleId":"z-user"},{"bubbleId":"a-assistant"}]
        }),
    );
    kv(
        &db,
        "composerData:desktop-composer",
        json!({
            "_v": 18,
            "composerId": "desktop-composer",
            "workspaceIdentifier": {"id": "desktop"},
            "lastUpdatedAt":NOW * 1000,
            "fullConversationHeadersOnly": [],
            "headerLog": {"count": 2, "chunkSize": 256, "chunkCount": 2, "generation": "synthetic"}
        }),
    );
    kv(
        &db,
        "composerConvHeaders:desktop-composer:000000",
        json!([{"bubbleId":"z-user","type":1}]),
    );
    kv(
        &db,
        "composerConvHeaders:desktop-composer:000001",
        json!([{"bubbleId":"a-assistant","type":2}]),
    );
    bubbles(&db, "ide-composer");
    bubbles(&db, "desktop-composer");

    let logs = discover_recent_in(home.path(), NOW, 60, None).await;
    assert_eq!(logs.len(), 2);
    let access = ProjectAccessSnapshot::new(HashSet::new(), || true);
    assert!(
        claimed::claimed_source_in(
            home.path(),
            "cursor-desktop:focused:desktop-composer",
            "desktop-composer",
            &access
        )
        .await
        .is_err_and(|error| error == ClaimError::Missing)
    );
    for surface in ["desktop", "ide"] {
        let expected = format!("cursor-desktop:{surface}:{surface}-composer");
        let log = logs
            .iter()
            .find(|log| log.source_label() == expected)
            .unwrap();
        let SessionSource::Inline { content, .. } = &log.source else {
            panic!("expected an inline composer")
        };
        let id = format!("{surface}-composer");
        let Ok(SessionSource::Inline {
            content: reopened, ..
        }) = claimed::claimed_source_in(home.path(), &expected, &id, &access).await
        else {
            panic!("failed to reopen {expected}")
        };
        assert_eq!(&reopened, content);
        assert!(
            claimed::claimed_source_in(home.path(), &expected, "wrong", &access)
                .await
                .is_err_and(|error| error == ClaimError::Missing)
        );
        let records = content
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        let cwd = Path::new(records[0]["cwd"].as_str().unwrap());
        assert!(cwd.is_absolute());
        assert_eq!(cwd, synthetic_cwd(surface));
        assert_eq!(records[0]["cursor_scope_ordering"], "recorded_headers");
        assert_eq!(records[0]["isSubagent"], surface == "desktop");
        assert_eq!(records[1]["bubbleId"], "z-user");
        assert_eq!(records[2]["bubbleId"], "a-assistant");
    }

    // With a missing chunk the remaining bubble rows cannot prove the message order.
    db.execute(
        "DELETE FROM cursorDiskKV WHERE key = 'composerConvHeaders:desktop-composer:000001'",
        [],
    )
    .unwrap();
    let logs = discover_recent_in(home.path(), NOW, 60, None).await;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].source_label(), "cursor-desktop:ide:ide-composer");
    assert!(
        claimed::claimed_source_in(
            home.path(),
            "cursor-desktop:desktop:desktop-composer",
            "desktop-composer",
            &access
        )
        .await
        .is_err_and(|error| error == ClaimError::Missing)
    );

    kv(
        &db,
        "composerConvHeaders:desktop-composer:000001",
        json!([{"bubbleId":"a-assistant","type":2}]),
    );
    db.execute(
        "DELETE FROM composerHeaders WHERE composerId = 'desktop-composer'",
        [],
    )
    .unwrap();
    let logs = discover_recent_in(home.path(), NOW, 60, None).await;
    assert_eq!(logs.len(), 1);
    assert_eq!(logs[0].source_label(), "cursor-desktop:ide:ide-composer");
    assert!(
        claimed::claimed_source_in(
            home.path(),
            "cursor-desktop:desktop:desktop-composer",
            "desktop-composer",
            &access
        )
        .await
        .is_err_and(|error| error == ClaimError::Missing)
    );
}

#[test]
fn claim_rejects_commits_to_either_store_during_a_read() {
    let home = tempfile::tempdir().unwrap();
    let (path, writer) = global_store(home.path());
    set_workspace(home.path(), "owner", &synthetic_cwd("owner"), &[]);
    let workspace_path =
        app_config_dir_in("Cursor", home.path()).join("User/workspaceStorage/owner/state.vscdb");
    let workspace_writer = Connection::open(&workspace_path).unwrap();
    let global = open_sqlite_readonly(&path).unwrap();
    let workspace = open_sqlite_readonly(&workspace_path).unwrap();
    for db in [&writer, &workspace_writer] {
        let source = claimed::consistent_source(&global, &workspace, || {
            db.execute_batch("CREATE TABLE changed (id INTEGER)")
                .unwrap();
            Some(SessionSource::File(path.clone()))
        });
        assert!(matches!(source, Err(ClaimError::Changed)));
        let missing_during_commit = claimed::consistent_source(&global, &workspace, || {
            db.execute_batch("INSERT INTO changed VALUES (1)").unwrap();
            None
        });
        assert!(matches!(missing_during_commit, Err(ClaimError::Changed)));
        assert!(matches!(
            claimed::consistent_source(&global, &workspace, || None),
            Err(ClaimError::Missing)
        ));
    }
}

#[tokio::test]
async fn transcript_claim_keeps_a_child_without_its_parent_and_rejects_stale_paths() {
    let home = tempfile::tempdir().unwrap();
    let path = home
        .path()
        .join(".cursor/projects/demo/agent-transcripts/missing/subagents/child.jsonl");
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    let partial = "{\"role\":\"assistant\",\"usage\":{\"input_tokens\":5";
    tokio::fs::write(&path, partial).await.unwrap();
    let access = ProjectAccessSnapshot::new(HashSet::new(), || true);
    let label = path.to_str().unwrap();
    let Ok(SessionSource::Inline { content, .. }) =
        claimed::claimed_source_in(home.path(), label, "child", &access).await
    else {
        panic!("missing transcript")
    };
    let (metadata, body) = content.split_once('\n').unwrap();
    assert_eq!(body, partial);
    assert!(metadata.contains("missing"));
    assert!(
        claimed::claimed_source_in(home.path(), label, "other", &access)
            .await
            .is_err_and(|error| error == ClaimError::Missing)
    );
    tokio::fs::remove_file(&path).await.unwrap();
    assert!(
        claimed::claimed_source_in(home.path(), label, "child", &access)
            .await
            .is_err_and(|error| error == ClaimError::Missing)
    );
}

#[tokio::test]
async fn composer_index_checkpoint_resumes_and_a_new_sweep_skips_bad_keys() {
    let home = tempfile::tempdir().unwrap();
    let (path, db) = global_store(home.path());
    composer_index_row(&db, "c-first", "test");
    composer_index_row(&db, &"z".repeat(512), "test");
    composer_index_row(&db, "d-last", "test");
    let first = read_composer_index_page(path.clone(), NOW * 1000, 1, None)
        .await
        .unwrap();
    assert_eq!(first.locators[0].composer_id, "c-first");
    let saved = serde_json::to_string(&first.next.unwrap()).unwrap();
    composer_index_row(&db, "a-late", "test");
    let skipped = read_composer_index_page(
        path.clone(),
        NOW * 1000,
        1,
        Some(serde_json::from_str(&saved).unwrap()),
    )
    .await
    .unwrap();
    assert!(skipped.locators.is_empty());
    let resumed = read_composer_index_page(path.clone(), NOW * 1000, 1, skipped.next)
        .await
        .unwrap();
    assert_eq!(resumed.locators[0].composer_id, "d-last");
    assert!(resumed.next.is_none());
    let fresh = read_composer_index_page(path.clone(), NOW * 1000, 64, None)
        .await
        .unwrap();
    assert_eq!(fresh.locators[2].composer_id, "a-late");
    db.execute("CREATE TABLE new_schema (id INTEGER)", [])
        .unwrap();
    assert_eq!(
        read_composer_index_page(
            path,
            NOW * 1000,
            1,
            Some(serde_json::from_str(&saved).unwrap())
        )
        .await
        .err(),
        Some("database_checkpoint_changed"),
    );
}

fn named_composer_with_older_companions() -> (tempfile::TempDir, PathBuf) {
    let home = tempfile::tempdir().unwrap();
    let (_, db) = global_store(home.path());
    let cwd = synthetic_cwd("demo");
    set_workspace(home.path(), "ide", &cwd, &[]);
    composer_index_row(&db, "child", "ide");
    kv(
        &db,
        "composerData:child",
        json!({
            "composerId": "child",
            "workspaceId": "ide",
            "name": "Composer title",
            "fullConversationHeadersOnly": [{"bubbleId":"z-user"},{"bubbleId":"a-assistant"}]
        }),
    );
    bubbles(&db, "child");
    let root = home
        .path()
        .join(".cursor/projects")
        .join(encode_cursor_project_workspace_key(&cwd))
        .join("agent-transcripts");
    let prefix = "{\"role\":\"user\",\"message\":{\"content\":[{\"text\":\"prompt\"}]}}\n{\"role\":\"assistant\",\"message\":{\"content\":[{\"text\":\"reply\"}]}}\n";
    for (id, title, body) in [
        ("parent", "Task", prefix.to_owned()),
        ("child", "Task (forked)", format!("{prefix}{prefix}")),
    ] {
        let chat = home.path().join(".cursor/chats/workspace").join(id);
        std::fs::create_dir_all(&chat).unwrap();
        std::fs::write(
            chat.join("meta.json"),
            json!({"title":title,"createdAtMs":1234,"updatedAtMs":5678}).to_string(),
        )
        .unwrap();
        let dir = root.join(id);
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join(format!("{id}.jsonl"));
        std::fs::write(&file, body).unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(file)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs((NOW - 3600) as u64))
            .unwrap();
    }
    let path = home.path().join(".cursor/chats/workspace/child/store.db");
    let store = Connection::open(&path).unwrap();
    store.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
         CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
         INSERT INTO meta VALUES ('session', '{\"agentId\":\"child\",\"lastUsedModel\":\"store-model\"}');
         INSERT INTO blobs VALUES ('prompt','{\"role\":\"user\",\"content\":\"Store prompt\"}');"
    ).unwrap();
    drop(store);
    std::fs::OpenOptions::new()
        .write(true)
        .open(path)
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs((NOW - 3600) as u64))
        .unwrap();

    (home, root)
}

#[tokio::test]
async fn named_composer_keeps_older_transcript_and_store_metadata_on_claim() {
    let (home, root) = tokio::task::spawn_blocking(named_composer_with_older_companions)
        .await
        .unwrap();
    let access = ProjectAccessSnapshot::new(HashSet::new(), || true);
    let logs = discover_recent_in(home.path(), NOW, 60, None).await;
    assert_eq!(logs.len(), 1);
    let SessionSource::Inline { label, content, .. } = &logs[0].source else {
        panic!("missing composer")
    };
    assert_eq!(label, "cursor-desktop:ide:child");
    let header: Value = serde_json::from_str(content.lines().next().unwrap()).unwrap();
    assert_eq!(header["title"], "Composer title");
    assert_eq!(header["model"], "store-model");
    assert_eq!(header["createdAt"], 1234);
    assert_eq!(header["lastUpdatedAt"], 5678);
    let fork: ForkObservation =
        serde_json::from_value(header[FORK_OBSERVATION_KEY].clone()).unwrap();
    assert_eq!(fork.parent_agent_session_id, "parent");
    assert!(content.contains("Synthetic user prompt"));
    let Ok(SessionSource::Inline {
        content: reopened, ..
    }) = claimed::claimed_source_in(home.path(), label, "child", &access).await
    else {
        panic!("missing claim")
    };
    assert_eq!(&reopened, content);

    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    let discovery = discover_cursor_batches(
        home.path(),
        NOW,
        60,
        access,
        None,
        (AgentKind::Cursor, 64, sender),
    );
    let read = async {
        let batch = receiver.recv().await.unwrap();
        let SessionSource::Inline {
            content: batched, ..
        } = &batch.candidates[0].source
        else {
            panic!("missing batch composer")
        };
        assert_eq!(batched, content);
        assert!(receiver.recv().await.unwrap().complete);
    };
    tokio::join!(discovery, read);

    tokio::fs::remove_dir_all(home.path().join(".cursor/chats"))
        .await
        .unwrap();
    let nested = root.join("parent/subagents");
    tokio::fs::create_dir_all(&nested).await.unwrap();
    tokio::fs::remove_file(root.join("child/child.jsonl"))
        .await
        .unwrap();
    tokio::task::spawn_blocking(move || {
        let path = nested.join("child.jsonl");
        std::fs::write(&path, "{\"role\":\"user\"}\n").unwrap();
        std::fs::OpenOptions::new()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(UNIX_EPOCH + Duration::from_secs(NOW as u64))
            .unwrap();
    })
    .await
    .unwrap();
    let logs = discover_recent_in(home.path(), NOW, 60, None).await;
    let SessionSource::Inline { label, content, .. } = &logs[0].source else {
        panic!("missing nested composer")
    };
    assert_eq!(label, "cursor-desktop:ide:child");
    assert!(content.contains("subagent_path"));
    let access = ProjectAccessSnapshot::new(HashSet::new(), || true);
    let Ok(SessionSource::Inline {
        content: reopened, ..
    }) = claimed::reopen(home.path(), label, "child", &access, Some("parent")).await
    else {
        panic!("missing nested claim")
    };
    assert_eq!(&reopened, content);
}

#[tokio::test]
async fn composer_batches_bound_payload_and_write_the_default_model_once() {
    let home = tempfile::tempdir().unwrap();
    let (_, db) = global_store(home.path());
    set_workspace(home.path(), "ide", &synthetic_cwd("ide"), &[]);
    composer_index_row(&db, "ide-composer", "ide");
    let ids = (0..20)
        .map(|index| format!("bubble-{index}"))
        .collect::<Vec<_>>();
    kv(
        &db,
        "composerData:ide-composer",
        json!({
            "modelConfig": {"modelName":"synthetic-default-model"},
            "fullConversationHeadersOnly": ids.iter().map(|id| json!({"bubbleId":id})).collect::<Vec<_>>(),
        }),
    );
    let text = "x".repeat(1024 * 1024);
    for id in ids {
        kv(
            &db,
            &format!("bubbleId:ide-composer:{id}"),
            json!({"bubbleId":id,"type":1,"text":text}),
        );
    }
    let (sender, mut receiver) = tokio::sync::mpsc::channel(1);
    let discovery = discover_cursor_batches(
        home.path(),
        NOW,
        60,
        ProjectAccessSnapshot::new(HashSet::new(), || true),
        None,
        (AgentKind::Cursor, 64, sender),
    );
    let read = async {
        let batch = receiver.recv().await.unwrap();
        assert_eq!(batch.candidates.len(), 1);
        let SessionSource::Inline { content, .. } = &batch.candidates[0].source else {
            panic!("expected composer transcript");
        };
        assert!(content.len() <= MAX_CURSOR_STORE_BYTES);
        assert_eq!(content.matches("synthetic-default-model").count(), 1);
        assert!(content.contains("__composer_byte_limit__"));
        assert!(receiver.recv().await.unwrap().complete);
    };
    tokio::join!(discovery, read);
}

#[tokio::test]
async fn cli_store_keeps_readable_records_and_marks_an_oversized_blob() {
    let home = tempfile::tempdir().unwrap();
    let folder = home.path().join(".cursor/chats/workspace/cli-session");
    std::fs::create_dir_all(&folder).unwrap();
    let db = Connection::open(folder.join("store.db")).unwrap();
    db.execute_batch(
        "CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT);
         CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);
         INSERT INTO meta VALUES ('session', '{\"agentId\":\"cli-session\",\"cwd\":\"/synthetic/cli\"}');
         INSERT INTO blobs VALUES ('prompt','{\"role\":\"user\",\"content\":\"Synthetic prompt\"}');
         INSERT INTO blobs VALUES ('large', zeroblob(2097153));",
    ).unwrap();
    let logs = discover_recent_in(home.path(), NOW, i64::MAX, None).await;
    assert_eq!(logs.len(), 1);
    let SessionSource::Inline { label, content, .. } = &logs[0].source else {
        panic!("expected a CLI store transcript")
    };
    assert!(label.starts_with("cursor-store:"));
    assert!(content.contains("Synthetic prompt"));
    assert!(content.contains("__unreadable_blob__"));
}
