use super::*;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt};
use std::{fs, fs::OpenOptions, time::Duration};
use windows_sys::Win32::Storage::FileSystem::{
    DELETE, FILE_FLAG_BACKUP_SEMANTICS, FILE_SHARE_DELETE, FILE_SHARE_READ, FILE_SHARE_WRITE,
    FindClose, FindFirstFileW, WIN32_FIND_DATAW,
};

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
    let database = AdmittedDatabase::open(&path.with_file_name("STORE % #.DB")).unwrap();
    let snapshot = database
        .connect(Instant::now() + Duration::from_secs(5))
        .unwrap();
    assert_eq!(snapshot.filename, "store % #.db");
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
fn refuses_a_short_alias_for_the_database_filename() {
    let temp = tempfile::tempdir().unwrap();
    let name = "long database filename.db";
    let path = temp.path().join(name);
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE owned (value TEXT);")
        .unwrap();
    let file = File::open(&path).unwrap();
    assert_eq!(database_filename(&file, name).unwrap(), name);
    assert!(matches!(
        database_filename(&file, "LONGDA~1.DB"),
        Err(Error::InvalidSource)
    ));

    let wide_path: Vec<_> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut data = WIN32_FIND_DATAW::default();
    // SAFETY: the path is terminated and data is writable for the call.
    let search = unsafe { FindFirstFileW(wide_path.as_ptr(), &mut data) };
    assert_ne!(search, INVALID_HANDLE_VALUE);
    // SAFETY: FindFirstFileW returned a live search handle.
    assert_ne!(unsafe { FindClose(search) }, 0);
    let len = data
        .cAlternateFileName
        .iter()
        .position(|&unit| unit == 0)
        .unwrap();
    // Some volumes do not generate short names. The handle comparison above
    // still runs on those volumes.
    if len != 0 {
        let alias = String::from_utf16(&data.cAlternateFileName[..len]).unwrap();
        assert!(matches!(
            AdmittedDatabase::open(&path.with_file_name(alias)),
            Err(Error::InvalidSource)
        ));
    }
}

#[test]
fn retries_sharing_violations_on_ancestors_main_and_sidecars() {
    let temp = tempfile::tempdir().unwrap();
    let parent = temp.path().join("store");
    fs::create_dir(&parent).unwrap();
    let path = parent.join("store.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch("CREATE TABLE owned (value TEXT);")
        .unwrap();
    let database = AdmittedDatabase::open(&path).unwrap();
    let sidecar = parent.join("store.db-shm");
    fs::write(&sidecar, []).unwrap();

    for path in [&parent, &path, &sidecar] {
        let blocker = OpenOptions::new()
            .access_mode(DELETE)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .open(path)
            .unwrap();
        assert!(
            matches!(
                database.connect(Instant::now() + Duration::from_secs(5)),
                Err(Error::Busy)
            ),
            "{}",
            path.display()
        );
        drop(blocker);
    }

    fs::remove_file(sidecar).unwrap();
    assert!(
        database
            .connect(Instant::now() + Duration::from_secs(5))
            .is_ok()
    );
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
    assert!(OpenOptions::new().write(true).open(&path).is_err());
    for suffix in SQLITE_SIDECAR_SUFFIXES {
        assert!(!path.with_file_name(format!("store.db{suffix}")).exists());
    }
    drop(snapshot);
    assert!(OpenOptions::new().write(true).open(&path).is_ok());
}

#[test]
fn normal_nofollow_temporary_databases_can_spill_to_disk() {
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE
        | OpenFlags::SQLITE_OPEN_CREATE
        | OpenFlags::SQLITE_OPEN_NOFOLLOW;
    let database = Connection::open_with_flags("", flags).unwrap();
    database
        .execute_batch(
            "PRAGMA temp_store=FILE;
             PRAGMA main.cache_size=10;
             CREATE TABLE entries (value BLOB);
             WITH RECURSIVE rows(n) AS (
               VALUES(1) UNION ALL SELECT n + 1 FROM rows WHERE n < 100
             )
             INSERT INTO entries SELECT zeroblob(4096) FROM rows;",
        )
        .unwrap();
    assert_eq!(
        database
            .query_row("SELECT count(*) FROM entries", [], |row| row
                .get::<_, i64>(0))
            .unwrap(),
        100
    );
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
