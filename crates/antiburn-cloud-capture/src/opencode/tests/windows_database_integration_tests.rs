use super::*;
use std::{fs, time::Duration};

#[test]
fn reads_committed_wal_rows_without_switching_snapshots() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("store % #.db");
    let writer = Connection::open(&path).unwrap();
    writer
        .execute_batch(
            "CREATE TABLE owned (value TEXT);
         PRAGMA journal_mode=WAL;
         PRAGMA wal_autocheckpoint=0;
         INSERT INTO owned VALUES ('before');",
        )
        .unwrap();
    assert!(
        path.with_file_name("store % #.db-wal")
            .metadata()
            .unwrap()
            .len()
            > 32
    );
    let database = AdmittedDatabase::open(&path).unwrap();
    let snapshot = database
        .connect(Instant::now() + Duration::from_secs(5))
        .unwrap();
    let wal = journal_handle(&snapshot)
        .unwrap()
        .expect("SQLite holds the WAL");
    assert!(matches_pin(wal, snapshot.sidecars[0].as_ref().unwrap()).unwrap());
    let shm = file_control(&snapshot, WIN32_GET_SHM_HANDLE)
        .unwrap()
        .expect("SQLite holds the SHM");
    assert!(matches_pin(shm, snapshot.sidecars[1].as_ref().unwrap()).unwrap());

    writer
        .execute("INSERT INTO owned VALUES ('after')", [])
        .unwrap();
    let values: String = snapshot
        .query_row("SELECT group_concat(value) FROM owned", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(values, "before");
    database.verify(Some(&snapshot)).unwrap();
}

#[test]
fn refuses_each_linked_sidecar_before_sqlite_opens() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("store.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE owned (value TEXT);")
        .unwrap();
    let original = temp.path().join("unrelated");
    fs::write(&original, b"unrelated bytes").unwrap();
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        let linked = temp.path().join(format!("store.db{suffix}"));
        fs::hard_link(&original, &linked).unwrap();
        assert!(matches!(
            AdmittedDatabase::open(&path),
            Err(Error::InvalidSource)
        ));
        fs::remove_file(linked).unwrap();
    }
}

#[test]
fn admits_a_checkpointed_database_without_creating_sidecars() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("store.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch(
            "PRAGMA journal_mode=WAL;
         CREATE TABLE owned (value TEXT);
         INSERT INTO owned VALUES ('checkpointed');",
        )
        .unwrap();
    let database = AdmittedDatabase::open(&path).unwrap();
    let snapshot = database
        .connect(Instant::now() + Duration::from_secs(5))
        .unwrap();
    let value: String = snapshot
        .query_row("SELECT value FROM owned", [], |row| row.get(0))
        .unwrap();
    assert_eq!(value, "checkpointed");
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        assert!(!path.with_file_name(format!("store.db{suffix}")).exists());
    }
}

#[test]
fn empty_databases_do_not_trigger_sidecar_cleanup() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("empty.db");
    fs::write(&path, []).unwrap();
    for suffix in ["-wal", "-journal"] {
        let sidecar = path.with_file_name(format!("empty.db{suffix}"));
        fs::write(&sidecar, b"keep this sidecar").unwrap();
        let database = AdmittedDatabase::open(&path).unwrap();
        assert!(
            database
                .connect(Instant::now() + Duration::from_secs(5))
                .is_err()
        );
        assert_eq!(fs::read(&sidecar).unwrap(), b"keep this sidecar");
        fs::remove_file(sidecar).unwrap();
    }
}
