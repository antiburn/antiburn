use super::store;
use serde_json::{Value, json};

#[test]
fn migration_keeps_the_existing_installation_and_anonymous_queue() {
    let store = store();
    store.set_analytics_identity("install").unwrap();
    store.queue_analytics_event("track", "{}").unwrap();
    let identity = store.analytics_identity().unwrap().unwrap();
    let queued = store.pending_analytics_events(10).unwrap();
    store
        .lock()
        .execute_batch(
            "ALTER TABLE analytics_identity DROP COLUMN user_id;
         PRAGMA user_version = 107;",
        )
        .unwrap();
    store.migrate().unwrap();
    assert_eq!(store.analytics_identity().unwrap(), Some(identity));
    assert_eq!(store.analytics_user_id().unwrap(), None);
    assert_eq!(store.pending_analytics_events(10).unwrap(), queued);
}

#[test]
fn binding_preserves_track_metadata_and_only_updates_matching_anonymous_tracks() {
    let store = store();
    store.set_analytics_identity("install").unwrap();
    let mut track = json!({
        "anonymousId": "install", "messageId": "message", "sessionId": "old-session",
        "event": "track", "timestamp": "2025-01-01T00:00:00Z", "properties": {"count": 3}
    });
    store
        .queue_analytics_event("track", &track.to_string())
        .unwrap();
    let id = store.pending_analytics_events(1).unwrap()[0].0;
    store.fail_analytics_events(&[id], 3).unwrap();
    let metadata = || {
        store
            .lock()
            .query_row(
                "SELECT queued_at, attempts FROM analytics_event WHERE id = ?1",
                [id],
                |row| Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?)),
            )
            .unwrap()
    };
    let before = metadata();
    for (name, payload) in [
        ("track", r#"{"anonymousId":"other"}"#),
        ("track", r#"{"anonymousId":"install","userId":"other"}"#),
        ("identify", r#"{"anonymousId":"install"}"#),
        ("track", "invalid"),
    ] {
        store.queue_analytics_event(name, payload).unwrap();
    }
    let batch = store.pending_analytics_events(10).unwrap();
    store
        .bind_analytics_user("user", "install", "session")
        .unwrap();
    assert_eq!(store.analytics_user_id().unwrap().as_deref(), Some("user"));
    assert_eq!(metadata(), before);
    track["userId"] = json!("user");
    let payload = store.analytics_payload(id).unwrap().unwrap();
    assert_eq!(serde_json::from_str::<Value>(&payload).unwrap(), track);
    let updated = store.pending_analytics_events(10).unwrap();
    assert_eq!(updated.len(), batch.len() + 1);
    assert_eq!(updated[1..batch.len()], batch[1..]);
    let (identify_id, identify) = updated.last().unwrap();
    let name: String = store
        .lock()
        .query_row(
            "SELECT name FROM analytics_event WHERE id = ?1",
            [identify_id],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(name, "identify");
    assert_eq!(
        serde_json::from_str::<Value>(identify).unwrap(),
        json!({
            "platform": "desktop", "anonymousId": "install", "sessionId": "session", "userId": "user"
        })
    );
    store.drop_analytics_events(&[id]).unwrap();
    assert_eq!(store.analytics_payload(id).unwrap(), None);
}

#[test]
fn stale_installations_and_account_replacements_cannot_rebind_an_identity() {
    let store = store();
    assert!(
        store
            .bind_analytics_user("user", "install", "session")
            .is_err()
    );
    store.set_analytics_identity("install").unwrap();
    assert!(
        store
            .bind_analytics_user("user", "stale", "session")
            .is_err()
    );
    assert_eq!(store.analytics_user_id().unwrap(), None);
    assert_eq!(store.analytics_event_count().unwrap(), 0);
    store
        .bind_analytics_user("user", "install", "session")
        .unwrap();
    store
        .bind_analytics_user("user", "install", "again")
        .unwrap();
    let queued = store.pending_analytics_events(10).unwrap();
    assert!(
        store
            .bind_analytics_user("other", "install", "session")
            .is_err()
    );
    assert_eq!(store.analytics_user_id().unwrap().as_deref(), Some("user"));
    store.retire_analytics_identity().unwrap();
    assert_eq!(store.analytics_identity().unwrap(), None);
    assert_eq!(store.analytics_user_id().unwrap(), None);
    assert_eq!(store.pending_analytics_events(10).unwrap(), queued);
}

#[test]
fn failed_identify_insert_rolls_back_binding_and_backfill() {
    let store = store();
    store.set_analytics_identity("install").unwrap();
    store
        .queue_analytics_event("track", r#"{"anonymousId":"install"}"#)
        .unwrap();
    let queued = store.pending_analytics_events(10).unwrap();
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_identify BEFORE INSERT ON analytics_event
         WHEN NEW.name = 'identify' BEGIN SELECT RAISE(ABORT, 'test'); END;",
        )
        .unwrap();
    assert!(
        store
            .bind_analytics_user("user", "install", "session")
            .is_err()
    );
    assert_eq!(store.analytics_user_id().unwrap(), None);
    assert_eq!(store.pending_analytics_events(10).unwrap(), queued);
}

#[test]
fn withdrawal_only_retains_authenticated_tracks_and_identifies() {
    let store = store();
    store.set_analytics_identity("install").unwrap();
    store
        .queue_analytics_event("track", r#"{"anonymousId":"install"}"#)
        .unwrap();
    store
        .bind_analytics_user("user", "install", "session")
        .unwrap();
    let authenticated = store.pending_analytics_events(10).unwrap();
    for payload in [
        "invalid",
        "{}",
        r#"{"userId":""}"#,
        r#"{"userId":null}"#,
        r#"{"userId":1}"#,
    ] {
        store.queue_analytics_event("track", payload).unwrap();
    }
    store
        .queue_analytics_event("antiburn.analytics_opted_out", "{}")
        .unwrap();
    store.clear_analytics().unwrap();
    assert_eq!(store.pending_analytics_events(10).unwrap(), authenticated);
    assert_eq!(store.analytics_identity().unwrap(), None);
    assert!(!store.analytics_opt_out_pending().unwrap());
}
