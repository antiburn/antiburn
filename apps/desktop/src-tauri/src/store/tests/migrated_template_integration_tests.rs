use rusqlite::Connection;
use rusqlite::types::Value;

use crate::store::Store;
use crate::store::schema::PROVIDER_ACCOUNT_ROLLOUT_KEY;
use crate::store::test_support::migrated_template;

fn assert_created_now(connection: &Connection) {
    let created_at: i64 = connection
        .query_row(
            "SELECT CAST(value AS INTEGER) FROM setting WHERE key = ?1",
            [PROVIDER_ACCOUNT_ROLLOUT_KEY],
            |row| row.get(0),
        )
        .unwrap();
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    assert!((now - 60..=now).contains(&created_at), "{created_at}");
}

/// The schema and every row, without the creation time.
fn contents(store: &Store) -> Vec<(String, Vec<Vec<Value>>)> {
    let connection = store.lock();
    let rows = |sql: &str| -> Vec<Vec<Value>> {
        let mut statement = connection.prepare(sql).unwrap();
        let columns = statement.column_count();
        statement
            .query_map([], |row| (0..columns).map(|index| row.get(index)).collect())
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap()
    };
    assert_created_now(&connection);

    let mut contents = vec![
        (
            "version".to_owned(),
            rows("SELECT user_version FROM pragma_user_version"),
        ),
        (
            "schema".to_owned(),
            rows("SELECT type, name, tbl_name, sql FROM sqlite_master ORDER BY type, name"),
        ),
    ];
    for table in rows("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name") {
        let [Value::Text(table)] = table.as_slice() else {
            panic!("a table name is text");
        };
        let filter = if table == "setting" {
            format!("WHERE key <> '{PROVIDER_ACCOUNT_ROLLOUT_KEY}'")
        } else {
            String::new()
        };
        contents.push((
            table.clone(),
            rows(&format!("SELECT * FROM \"{table}\" {filter} ORDER BY 1")),
        ));
    }
    contents
}

#[test]
fn a_store_from_the_template_matches_a_store_from_the_migrations() {
    let directory = tempfile::tempdir().unwrap();
    // This path does not use the template. It applies each migration.
    let migrated = Store::from_connection(
        Connection::open_in_memory().unwrap(),
        directory.path().to_path_buf(),
    )
    .unwrap();
    let expected = contents(&migrated);

    let in_memory = Store::open_in_memory(directory.path()).unwrap();
    assert_eq!(contents(&in_memory), expected);
    let on_disk = Store::open(directory.path()).unwrap();
    assert_eq!(contents(&on_disk), expected);
}

#[test]
fn a_copy_of_an_old_template_gets_the_current_creation_time() {
    let directory = tempfile::tempdir().unwrap();
    let template = directory.path().join("old-template.sqlite3");
    let old = migrated_template::load_if_new(Connection::open(&template).unwrap()).unwrap();
    old.execute(
        "UPDATE setting SET value = '1' WHERE key = ?1",
        [PROVIDER_ACCOUNT_ROLLOUT_KEY],
    )
    .unwrap();
    drop(old);

    let copy = migrated_template::load(&template, Connection::open_in_memory().unwrap()).unwrap();

    assert_created_now(&copy);
}

#[test]
fn the_template_does_not_replace_an_existing_database() {
    for setup in [
        "CREATE TABLE existing (id INTEGER)",
        "PRAGMA user_version = 1",
    ] {
        let connection = Connection::open_in_memory().unwrap();
        connection.execute_batch(setup).unwrap();
        let connection = migrated_template::load_if_new(connection).unwrap();
        let has_product_schema: bool = connection
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE name = 'setting')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert!(!has_product_schema, "{setup}");
    }
}
