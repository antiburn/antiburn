use crate::store::{Store, schema::MIGRATIONS};
use rusqlite::Connection;

#[test]
fn early_local_history_schemas_keep_saved_session_groups() {
    for old_version in [99, 100] {
        let directory = tempfile::tempdir().unwrap();
        let connection = Connection::open_in_memory().unwrap();
        for migration in &MIGRATIONS[..98] {
            connection.execute_batch(migration).unwrap();
        }
        connection.execute_batch(MIGRATIONS[99]).unwrap();
        connection
            .execute_batch(
                "INSERT INTO session (
                     environment_key, agent, session_id, source_kind, source_label,
                     cwd, recorded_cwd, project_root, first_seen_at, last_seen_at
                 ) VALUES (
                     'native', 'pi', 'session', 'file', '/transcript',
                     '/worktree', '/worktree', '/main', 'now', 'now'
                 );",
            )
            .unwrap();
        if old_version == 100 {
            connection.execute_batch(MIGRATIONS[100]).unwrap();
            connection
                .execute_batch(
                    "INSERT INTO excluded_session_group VALUES (
                         'native', 'pi', 'session', 'file', '/transcript', '/worktree', '/main', 1
                     );",
                )
                .unwrap();
        }
        connection
            .pragma_update(None, "user_version", old_version)
            .unwrap();

        let store = Store::from_connection(connection, directory.path().into()).unwrap();
        assert_eq!(store.schema_version().unwrap(), MIGRATIONS.len() as i64);
        let connection = store.lock();
        let root: String = connection
            .query_row("SELECT project_root FROM session", [], |row| row.get(0))
            .unwrap();
        assert_eq!(root, "/main");
        let exclusions: i64 = connection
            .query_row("SELECT count(*) FROM excluded_session_group", [], |row| {
                row.get(0)
            })
            .unwrap();
        assert_eq!(exclusions, i64::from(old_version == 100));
        let scoped_keys: i64 = connection
            .query_row(
                "SELECT count(*) FROM opencode_legacy_database_key",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(scoped_keys, 0);
        let checkout_observations: u64 = connection
            .query_row(
                "SELECT count(*) FROM session_checkout_observation",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(checkout_observations, 0);
    }
}
