use super::Store;

#[test]
fn onboarding_draft_retries_before_reading_a_competing_completion() {
    use std::{cell::Cell, sync::mpsc, time::Duration};
    thread_local! {
        static BUSY: Cell<Option<mpsc::Sender<()>>> = const { Cell::new(None) };
    }
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let mut writer =
        rusqlite::Connection::open(crate::store::database_path(directory.path())).unwrap();
    let transaction = writer.transaction().unwrap();
    let complete = r#"{"screen":"complete"}"#;
    Store::write_cloud_draft_in(&transaction, "account", "personal", complete).unwrap();
    let (notify, waiting) = mpsc::channel();
    std::thread::scope(|scope| {
        let save = scope.spawn(|| {
            BUSY.set(Some(notify));
            store
                .lock()
                .busy_handler(Some(|_| {
                    if let Some(sender) = BUSY.take() {
                        let _ = sender.send(());
                    }
                    false
                }))
                .unwrap();
            store.update_cloud_draft("account", "personal", |previous| {
                assert_eq!(previous.as_deref(), Some(complete));
                Ok(None)
            })
        });
        waiting.recv_timeout(Duration::from_secs(3)).unwrap();
        transaction.commit().unwrap();
        save.join().unwrap().unwrap();
    });
    assert_eq!(
        store.cloud_draft("account", "personal").unwrap().as_deref(),
        Some(complete)
    );
}

#[test]
fn clear_local_session_data_allows_verified_cloud_version_to_bind_again() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let bind = |revision| {
        store
            .lock()
            .execute(
                "INSERT INTO cloud_session_observation_binding VALUES
                 ('issuer', 'resource', 'account', 'source', 'version', 'claude-code', 'session', ?1)
                 ON CONFLICT DO NOTHING",
                [revision],
            )
            .unwrap()
    };
    assert_eq!(bind("old-revision"), 1);

    store.clear_local_session_data().unwrap();

    let remaining: usize = store
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM cloud_session_observation_binding",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(remaining, 0);
    assert_eq!(bind("rediscovered-revision"), 1);
}

#[test]
fn cloud_draft_is_account_and_workspace_bound_and_survives_restart() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    store
        .update_cloud_draft("account-a", "personal-a", |_| {
            Ok(Some(r#"{"screen":"folders"}"#.into()))
        })
        .unwrap();
    assert_eq!(store.cloud_draft("account-b", "personal-a").unwrap(), None);
    assert_eq!(store.cloud_draft("account-a", "personal-b").unwrap(), None);
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    assert_eq!(
        store
            .cloud_draft("account-a", "personal-a")
            .unwrap()
            .as_deref(),
        Some(r#"{"screen":"folders"}"#)
    );
}

#[test]
fn cloud_draft_reports_storage_errors_and_keeps_the_last_preference() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    assert!(store.cloud_draft("account", "personal").is_err());
    store.initialize_cloud_setup().unwrap();
    store
        .update_cloud_draft("account", "personal", |_| {
            Ok(Some(r#"{"screen":"folders"}"#.into()))
        })
        .unwrap();
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_cloud_draft BEFORE UPDATE ON cloud_onboarding_draft
             BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
        )
        .unwrap();
    assert!(
        store
            .update_cloud_draft("account", "personal", |_| {
                Ok(Some(r#"{"screen":"handoff"}"#.into()))
            })
            .is_err()
    );
    assert_eq!(
        store.cloud_draft("account", "personal").unwrap().as_deref(),
        Some(r#"{"screen":"folders"}"#)
    );
}

#[test]
fn cloud_draft_does_not_read_or_change_legacy_setup() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let legacy_draft = r#"{"screen":"ready","folders":[{"path":"/Example/project"}]}"#;
    store
        .lock()
        .execute_batch(
            "CREATE TABLE cloud_setup (
                account_id TEXT NOT NULL,
                workspace_id TEXT NOT NULL,
                draft_json TEXT NOT NULL,
                PRIMARY KEY (account_id, workspace_id)
            );
            CREATE TABLE cloud_sync_policy (
                account_id TEXT NOT NULL,
                destination_id TEXT NOT NULL,
                record_json TEXT NOT NULL,
                PRIMARY KEY (account_id, destination_id)
            );
            INSERT INTO cloud_sync_policy VALUES ('account', 'personal', '{\"paused\":false}');",
        )
        .unwrap();
    store
        .lock()
        .execute(
            "INSERT INTO cloud_setup VALUES ('account', 'personal', ?1)",
            [legacy_draft],
        )
        .unwrap();

    store.initialize_cloud_setup().unwrap();
    assert_eq!(store.cloud_draft("account", "personal").unwrap(), None);
    store
        .update_cloud_draft("account", "personal", |_| {
            Ok(Some(r#"{"screen":"handoff"}"#.into()))
        })
        .unwrap();

    let connection = store.lock();
    let saved_draft: String = connection
        .query_row("SELECT draft_json FROM cloud_setup", [], |row| row.get(0))
        .unwrap();
    assert_eq!(saved_draft, legacy_draft);
    let saved_policy: String = connection
        .query_row("SELECT record_json FROM cloud_sync_policy", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(saved_policy, r#"{"paused":false}"#);
    let has_device_upload_table: bool = connection
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_schema WHERE name = 'cloud_device_upload')",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!(!has_device_upload_table);
}
