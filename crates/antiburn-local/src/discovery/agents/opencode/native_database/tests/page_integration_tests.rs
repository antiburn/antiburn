use super::*;

const OLD: i64 = 1_700_000_000_000;
const RECENT: i64 = 1_800_000_000_000;
const CUTOFF: i64 = RECENT / 1000 - 60;

fn store(path: &Path) -> Connection {
    let connection = Connection::open(path).unwrap();
    connection
        .execute_batch(include_str!(
            "../../../tests/fixtures/opencode_pinned_mixed.sql"
        ))
        .unwrap();
    connection
}

fn session(connection: &Connection, id: &str, parent: Option<&str>, updated: i64) {
    connection
        .execute(
            "INSERT INTO session_v2 (
                 id, parent_id, project_id, slug, directory, version, time_created, time_updated
             ) VALUES (?1, ?2, 'global', 'test', '/synthetic', '2', ?3, ?3)",
            params![id, parent, updated],
        )
        .unwrap();
}

fn logs(
    path: &Path,
    limit: usize,
    mut next: Option<Checkpoint>,
) -> Vec<(PathBuf, String, SourceFormat, i64)> {
    let mut result = Vec::new();
    loop {
        let page = read(path, CUTOFF, limit, next, Arc::new(AtomicBool::new(false))).unwrap();
        assert!(page.logs.len() <= limit);
        result.extend(page.logs.into_iter().map(locator));
        next = page.next;
        if next.is_none() {
            return result;
        }
    }
}

fn locator(log: SessionLog) -> (PathBuf, String, SourceFormat, i64) {
    let SessionSource::ProviderDb {
        db_path,
        session_id,
        source_format: Some(format),
        ..
    } = log.source
    else {
        panic!("expected a bound database locator")
    };
    (db_path, session_id, format, log.updated_at.unwrap())
}

#[tokio::test]
async fn live_probe_visits_each_table_head_and_leaves_deep_edits_for_the_sweep() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("opencode.db");
    let connection = store(&path);
    session(&connection, "ses_deep", None, RECENT);
    session(&connection, "ses_active", None, OLD);
    connection.execute_batch(
        "INSERT INTO session_message VALUES ('msg_deep','ses_deep','user',1,1700000000000,1800000000000,'{}');
         WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x < 1000)
         INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
         SELECT 'ses_old_'||x,'global','old','/test','2',1700000000000,1700000000000 FROM n;
         WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x < 1000)
         INSERT INTO session_message SELECT 'msg_old_'||x,'ses_old_'||x,'user',1,1700000000000,1700000000000,'{}' FROM n;
         INSERT INTO session_message VALUES ('msg_new','ses_active','user',1,1800000001000,1800000001000,'{}');",
    ).unwrap();
    session(&connection, "ses_new", None, RECENT);
    let live = probe_database(&path, CUTOFF).await.unwrap();
    let ids = live
        .into_iter()
        .map(|log| locator(log).1)
        .collect::<Vec<_>>();
    assert_eq!(ids, ["ses_active", "ses_new"]);
    assert!(
        logs(&path, 64, None)
            .iter()
            .any(|entry| entry.1 == "ses_deep")
    );
}

#[tokio::test]
async fn serialized_checkpoint_resumes_after_last_row_and_defers_late_inserts_to_next_sweep() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("opencode.db");
    let connection = store(&path);
    session(&connection, "ses_first", None, RECENT);
    session(&connection, "ses_second", None, RECENT);
    let page = read_database_page(path.clone(), CUTOFF, 1, None)
        .await
        .unwrap();
    assert_eq!(
        locator(page.logs.into_iter().next().unwrap()).1,
        "ses_second"
    );
    let saved = serde_json::to_string(&page.next.unwrap()).unwrap();

    session(&connection, "ses_late", None, RECENT);
    let recovered = serde_json::from_str(&saved).unwrap();
    let resumed = logs(&path, 1, Some(recovered));
    assert_eq!(resumed.len(), 1);
    assert_eq!(resumed[0].1, "ses_first");
    let restarted = logs(&path, 2, None);
    assert_eq!(restarted.len(), 3);
    assert!(restarted.iter().any(|entry| entry.1 == "ses_late"));
}

#[test]
fn page_keeps_latest_activity_across_messages_and_siblings() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("opencode.db");
    let connection = store(&path);
    session(&connection, "ses_root", None, OLD);
    session(&connection, "ses_a", Some("ses_root"), OLD);
    session(&connection, "ses_b", Some("ses_root"), OLD);
    connection
        .execute_batch(
            "INSERT INTO session_message VALUES
            ('msg_first','ses_a','user',1,1700000000000,1800000000000,'{}'),
            ('msg_latest','ses_a','user',2,1700000000000,1800000009000,'{}'),
            ('msg_last','ses_a','user',3,1700000000000,1800000001000,'{}'),
            ('msg_sibling','ses_b','user',1,1700000000000,1800000002000,'{}');",
        )
        .unwrap();
    assert_eq!(
        logs(&path, 64, None),
        [(
            path,
            "ses_root".into(),
            SourceFormat::OpenCodeSqliteV2,
            RECENT / 1000 + 9
        )]
    );
}

#[test]
fn distinct_profiles_keep_the_same_id_and_do_not_resolve_each_others_parents() {
    let directory = tempfile::tempdir().unwrap();
    let first = directory.path().join("opencode.db");
    let second = directory.path().join("opencode-beta.db");
    let db_a = store(&first);
    let db_b = store(&second);
    session(&db_a, "ses_duplicate", None, RECENT);
    session(&db_a, "ses_only_a", None, RECENT);
    session(&db_b, "ses_duplicate", None, RECENT + 1000);
    session(&db_b, "ses_child", Some("ses_only_a"), RECENT);
    let checkpoint = read(&first, CUTOFF, 1, None, Arc::new(AtomicBool::new(false)))
        .unwrap()
        .next;
    assert_eq!(
        read(
            &second,
            CUTOFF,
            1,
            checkpoint,
            Arc::new(AtomicBool::new(false))
        )
        .err(),
        Some("database_checkpoint_changed"),
    );
    let found_a = logs(&first, 2, None);
    let found_b = logs(&second, 2, None);
    assert_eq!(found_a.len(), 2);
    assert!(found_a.contains(&(
        first,
        "ses_duplicate".to_owned(),
        SourceFormat::OpenCodeSqliteV2,
        RECENT / 1000,
    )));
    assert_eq!(
        found_b,
        [(
            second,
            "ses_duplicate".to_owned(),
            SourceFormat::OpenCodeSqliteV2,
            RECENT / 1000 + 1,
        )],
    );
}

#[test]
fn scope_validates_v1_part_ownership_and_promotes_v2_child_activity_in_its_store() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("opencode.db");
    let connection = store(&path);
    session(&connection, "ses_root", None, OLD);
    session(&connection, "ses_child", Some("ses_root"), OLD);
    connection
        .execute_batch(
            "INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
                 VALUES ('ses_migrated','global','legacy','/synthetic','2',1700000000000,1700000000000);
             INSERT INTO session
                 (id,project_id,slug,directory,title,version,time_created,time_updated)
                 VALUES ('ses_v1','global','test','/synthetic','Old','1',1700000000000,1700000000000),
                        ('ses_migrated','global','test','/synthetic','Migrated','1',1800000000000,1800000000000);
             INSERT INTO session_message
                 VALUES ('msg_child','ses_child','user',1,1700000000000,1800000000000,'{}');
             INSERT INTO message
                 VALUES ('msg_v1','ses_v1',1700000000000,1700000000000,'{}'),
                        ('msg_wrong','ses_other',1700000000000,1700000000000,'{}');
             INSERT INTO part
                 VALUES ('part_invalid','msg_wrong','ses_v1',1700000000000,1800000009000,'{}'),
                        ('part_good','msg_v1','ses_v1',1700000000000,1800000004000,'{}');",
        )
        .unwrap();

    let found = logs(&path, 1, None);
    assert_eq!(
        found,
        [
            (
                path.clone(),
                "ses_root".to_owned(),
                SourceFormat::OpenCodeSqliteV2,
                RECENT / 1000
            ),
            (
                path,
                "ses_v1".to_owned(),
                SourceFormat::OpenCodeSqliteV1,
                RECENT / 1000 + 4
            ),
        ],
    );
}

#[test]
fn a_deep_page_does_not_revisit_newer_messages() {
    let connection = Connection::open_in_memory().unwrap();
    connection
        .execute_batch(
            "CREATE TABLE session_message(session_id TEXT, time_created INTEGER);
         WITH RECURSIVE rows(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM rows WHERE n<10000)
         INSERT INTO session_message SELECT 'root', n FROM rows;",
        )
        .unwrap();
    let table = TABLES
        .iter()
        .find(|table| table.name == "session_message")
        .unwrap();
    let mut query = connection
        .prepare(&page_sql(&connection, *table, true))
        .unwrap();
    let ids = query
        .query_map(params![5, 3], |row| row.get::<_, i64>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(ids, [4, 3, 2]);
    assert!(query.get_status(rusqlite::StatementStatus::VmStep) < 1000);
}

#[test]
fn resumed_scan_uses_the_rowid_index_without_a_sort() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("opencode.db");
    let connection = store(&path);
    for table in TABLES {
        let sql = format!("EXPLAIN QUERY PLAN {}", page_sql(&connection, table, true));
        let plan = connection
            .prepare(&sql)
            .unwrap()
            .query_map(params![90, 4], |row| row.get::<_, String>(3))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            plan.iter()
                .any(|step| step.contains("USING INTEGER PRIMARY KEY")),
            "{plan:?}"
        );
        assert!(
            plan.iter()
                .all(|step| !step.contains("TEMP B-TREE") && !step.starts_with("SCAN")),
            "{plan:?}"
        );
    }
}

#[test]
fn replacement_database_cannot_reuse_a_saved_checkpoint() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("opencode.db");
    let staged = directory.path().join("replacement.db");
    let connection = store(&path);
    session(&connection, "ses_first", None, RECENT);
    session(&connection, "ses_second", None, RECENT);
    let checkpoint = read(&path, CUTOFF, 1, None, Arc::new(AtomicBool::new(false)))
        .unwrap()
        .next;
    drop(connection);
    drop(store(&staged));
    std::fs::rename(staged, &path).unwrap();
    assert_eq!(
        read(
            &path,
            CUTOFF,
            1,
            checkpoint,
            Arc::new(AtomicBool::new(false))
        )
        .err(),
        Some("database_checkpoint_changed"),
    );
}
