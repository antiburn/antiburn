use super::*;
use crate::{discover_opencode, discover_opencode_page, reopen_opencode};
use std::fs;

const OPENCODE_2_4_5: &str =
    include_str!("../../../../fixtures/cloud/six-routes/opencode/opencode.sql");

fn migrated_fixture() -> (tempfile::TempDir, PathBuf, Connection) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("opencode.db");
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch(OPENCODE_2_4_5).unwrap();
    (directory, path, connection)
}

#[test]
fn inbox_restart_column_requires_the_native_false_default() {
    let (_directory, path, connection) = migrated_fixture();
    let id = "synthetic-opencode-session";
    let limits = Limits::default();
    let admitted = reopen(&path, id, &limits).unwrap();
    connection
        .execute_batch(
            "DELETE FROM session_inbox; ALTER TABLE session_inbox DROP COLUMN wake_on_restart",
        )
        .unwrap();
    assert_eq!(
        discover_opencode_page(&path, None, &limits)
            .unwrap()
            .candidates
            .len(),
        2
    );
    for (declaration, supported) in [
        ("INTEGER DEFAULT 0 NOT NULL", true),
        ("INTEGER DEFAULT 1 NOT NULL", false),
        ("INTEGER DEFAULT false", false),
        ("TEXT DEFAULT false NOT NULL", false),
        ("INTEGER NOT NULL", false),
    ] {
        connection
            .execute_batch(&format!(
                "ALTER TABLE session_inbox ADD COLUMN wake_on_restart {declaration}"
            ))
            .unwrap();
        if supported {
            assert!(discover_opencode_page(&path, None, &limits).is_ok());
            assert!(reopen_opencode(&path, id, &limits).is_ok());
        } else {
            assert!(matches!(
                discover_opencode_page(&path, None, &limits),
                Err(Error::UnsupportedSource)
            ));
            assert!(matches!(
                reopen_opencode(&path, id, &limits),
                Err(Error::UnsupportedSource)
            ));
            assert!(matches!(
                export(&admitted, &limits, |_| panic!(
                    "emitted bytes with an unsupported inbox default"
                )),
                Err(Error::UnsupportedSource)
            ));
        }
        connection
            .execute_batch("ALTER TABLE session_inbox DROP COLUMN wake_on_restart")
            .unwrap();
    }
}

#[test]
fn changed_blob_catalog_schema_fails_discovery_reopen_and_export() {
    let id = "synthetic-opencode-session";
    let limits = Limits::default();
    for change in [
        "ALTER TABLE blob_v2 ADD COLUMN payload BLOB",
        "ALTER TABLE blob_v2 DROP COLUMN metadata",
        "DROP TABLE blob_v2; CREATE VIEW blob_v2 AS SELECT * FROM session_message",
        "DROP INDEX blob_v2_session_idx;
         ALTER TABLE blob_v2 RENAME TO old_catalog;
         CREATE TABLE blob_v2 (
             id TEXT PRIMARY KEY, session_id TEXT REFERENCES session_v2(id),
             hash TEXT NOT NULL, mime TEXT NOT NULL, bytes INTEGER NOT NULL,
             name TEXT, width INTEGER, height INTEGER, duration_ms INTEGER,
             metadata TEXT, time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL
         );
         DROP TABLE old_catalog",
    ] {
        let (_directory, path, connection) = migrated_fixture();
        let admitted = reopen(&path, id, &limits).unwrap();
        connection.execute_batch(change).unwrap();
        assert!(matches!(
            discover_opencode_page(&path, None, &limits),
            Err(Error::UnsupportedSource)
        ));
        assert!(matches!(
            reopen_opencode(&path, id, &limits),
            Err(Error::UnsupportedSource)
        ));
        assert!(matches!(
            export(&admitted, &limits, |_| panic!(
                "emitted bytes for an unsupported schema"
            )),
            Err(Error::UnsupportedSource)
        ));
    }
}

fn fixture() -> (tempfile::TempDir, PathBuf, Connection) {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("opencode.db");
    let connection = Connection::open(&path).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT);
             CREATE TABLE session_message(
                id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL,
                seq INTEGER NOT NULL, data TEXT NOT NULL, UNIQUE(session_id,seq));
             WITH RECURSIVE sessions(n) AS (
                VALUES(0) UNION ALL SELECT n+1 FROM sessions WHERE n < 1024
             )
             INSERT INTO session_v2
             SELECT printf('session-%04d',n), '/Example/project' FROM sessions;",
        )
        .unwrap();
    (directory, path, connection)
}

#[test]
fn inventory_rejects_invalid_ids_even_before_the_first_page_key() {
    let (_directory, path, connection) = fixture();
    let limits = Limits::default();
    for invalid in [
        "NULL",
        "''",
        "x'41'",
        "CAST(x'ff' AS TEXT)",
        "'session' || char(0) || 'tail'",
        "printf('%0129d', 1)",
    ] {
        connection
            .execute_batch(&format!("INSERT INTO session_v2(id) VALUES ({invalid})"))
            .unwrap();
        assert!(
            matches!(
                opencode_inventory(&path, &limits, &|| true),
                Err(Error::InvalidSource)
            ),
            "{invalid}"
        );
        connection
            .execute("DELETE FROM session_v2 WHERE directory IS NULL", [])
            .unwrap();
    }
    connection
        .execute_batch(
            "DROP TABLE session_v2;
         CREATE TABLE session_v2(id TEXT);
         INSERT INTO session_v2 VALUES ('duplicate'), ('duplicate');",
        )
        .unwrap();
    assert!(matches!(
        opencode_inventory(&path, &limits, &|| true),
        Err(Error::UnsupportedSource)
    ));
}

#[test]
fn inventory_fails_instead_of_publishing_a_prefix() {
    let (_directory, path, connection) = fixture();
    let limits = Limits::default();
    let checks = std::cell::Cell::new(0);
    assert!(matches!(
        opencode_inventory(&path, &limits, &|| {
            checks.set(checks.get() + 1);
            checks.get() < 100
        }),
        Err(Error::Busy)
    ));
    connection
        .execute(
            "WITH RECURSIVE sessions(n) AS (
             VALUES(1025) UNION ALL SELECT n+1 FROM sessions WHERE n+1 < ?1
         )
         INSERT INTO session_v2(id) SELECT printf('session-%04d',n) FROM sessions",
            [MAX_OPENCODE_INVENTORY_IDS],
        )
        .unwrap();
    assert_eq!(
        opencode_inventory(&path, &limits, &|| true).unwrap().len(),
        MAX_OPENCODE_INVENTORY_IDS
    );
    connection
        .execute("INSERT INTO session_v2(id) VALUES ('extra')", [])
        .unwrap();
    assert!(matches!(
        opencode_inventory(&path, &limits, &|| true),
        Err(Error::Limit)
    ));
}

#[test]
fn inventory_uses_one_wal_snapshot_and_releases_it_before_return() {
    let (_directory, path, writer) = fixture();
    writer.execute_batch("PRAGMA journal_mode=WAL").unwrap();
    let calls = std::cell::Cell::new(0);
    let ids = opencode_inventory(&path, &Limits::default(), &|| {
        calls.set(calls.get() + 1);
        if calls.get() == 500 {
            writer
                .execute_batch(
                    "UPDATE session_v2 SET id = 'session-0800-new' WHERE id = 'session-0800'",
                )
                .unwrap();
        }
        true
    })
    .unwrap();
    assert_eq!(ids[800], "session-0800");
    let busy: i64 = writer
        .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |row| row.get(0))
        .unwrap();
    assert_eq!(busy, 0);
    let next = opencode_inventory(&path, &Limits::default(), &|| true).unwrap();
    assert_eq!(next[800], "session-0800-new");
}

#[test]
fn opencode_read_snapshots_allow_temporary_sorts_to_spill_to_disk() {
    let (_directory, path, _connection) = fixture();
    let database = AdmittedDatabase::open(&path).unwrap();
    let snapshot = database.connect(Instant::now() + EXPORT_TIME).unwrap();
    let temp_store: i64 = snapshot
        .pragma_query_value(None, "temp_store", |row| row.get(0))
        .unwrap();
    assert_eq!(temp_store, 1); // SQLite's FILE setting.
}

#[test]
fn opencode_discovery_pages_cover_large_sources_without_changing_the_complete_listing_contract() {
    let (_directory, path, _connection) = fixture();
    let limits = Limits::default();
    assert!(matches!(
        discover_opencode(&path, &limits),
        Err(Error::Limit)
    ));
    let mut cursor = None;
    let mut ids = Vec::new();
    let mut sizes = Vec::new();
    loop {
        let page = discover_opencode_page(&path, cursor.as_deref(), &limits).unwrap();
        assert!(page.candidates.len() <= 512);
        sizes.push(page.candidates.len());
        ids.extend(
            page.candidates
                .iter()
                .map(|candidate| candidate.native_session_id().to_owned()),
        );
        cursor = page.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(sizes, [512, 512, 1]);
    assert_eq!(
        ids,
        (0..1025)
            .map(|n| format!("session-{n:04}"))
            .collect::<Vec<_>>()
    );
}

#[test]
fn opencode_discovery_pages_use_binary_order_fresh_snapshots_and_current_cwd_evidence() {
    let (_directory, path, connection) = fixture();
    connection
        .execute_batch(
            "DELETE FROM session_v2;
             INSERT INTO session_v2 VALUES ('A','/Example/old'),('a','/Example/later');",
        )
        .unwrap();
    let limits = Limits {
        discovery_sessions: 1,
        ..Limits::default()
    };
    let first = discover_opencode_page(&path, None, &limits).unwrap();
    assert_eq!(first.candidates[0].native_session_id(), "A");
    assert_eq!(first.next_cursor.as_deref(), Some("A"));
    connection
        .execute_batch(
            "UPDATE session_v2 SET directory='/Example/current' WHERE id='A';
             INSERT INTO session_v2 VALUES ('B','/Example/new');",
        )
        .unwrap();
    let second = discover_opencode_page(&path, first.next_cursor.as_deref(), &limits).unwrap();
    assert_eq!(second.candidates[0].native_session_id(), "B");
    assert_eq!(
        first.candidates[0]
            .project_evidence()
            .unwrap()
            .project_path(),
        Some(Path::new("/Example/current"))
    );
    let reopened = reopen_opencode(&path, "a", &limits).unwrap();
    assert_eq!(reopened.native_session_id(), "a");
    connection
        .execute_batch("CREATE TABLE session_unknown(session_id TEXT);")
        .unwrap();
    let third = discover_opencode_page(&path, second.next_cursor.as_deref(), &limits).unwrap();
    assert_eq!(third.candidates[0].native_session_id(), "a");
}

#[test]
fn opencode_discovery_pages_keep_source_identity_and_input_bounds() {
    let (_directory, path, connection) = fixture();
    let page = discover_opencode_page(&path, None, &Limits::default()).unwrap();
    assert!(matches!(
        discover_opencode_page(&path, Some(&"x".repeat(129)), &Limits::default()),
        Err(Error::InvalidSource)
    ));
    assert!(matches!(
        discover_opencode_page(
            &path,
            None,
            &Limits {
                discovery_sessions: 513,
                ..Limits::default()
            }
        ),
        Err(Error::Limit)
    ));
    drop(connection);
    let replacement = path.with_file_name("replacement.db");
    fs::copy(&path, &replacement).unwrap();
    fs::rename(&replacement, &path).unwrap();
    assert!(page.candidates[0].project_evidence().is_err());
    assert!(discover_opencode_page(&path, page.next_cursor.as_deref(), &Limits::default()).is_ok());
}
