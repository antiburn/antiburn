use std::collections::HashSet;
use std::time::Duration;

use rusqlite::params;

use super::Store;

fn insert_fingerprint_work(store: &Store, id: &str, next_attempt: i64) {
    store
        .lock()
        .execute(
            "INSERT INTO session (
                environment_key, agent, session_id, source_kind, source_label,
                source_format, admission_revision, fingerprint_source_path,
                fingerprint_next_attempt_at_epoch, fingerprint_retry_count,
                first_seen_at, last_seen_at
             ) VALUES (
                'native', 'opencode', ?1, 'providerDb', 'opencode:synthetic',
                '\"open_code_v2_sqlite\"', 'synthetic-revision', '/synthetic/opencode.db',
                ?2, 2, '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z'
             )",
            params![id, next_attempt],
        )
        .unwrap();
}

#[test]
fn idle_v2_upgrade_blocks_evidence_until_rehash_and_survives_restart() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    insert_fingerprint_work(&store, "idle", 180_000);
    insert_fingerprint_work(&store, "legacy", 180_000);
    store.lock().execute_batch(
        "UPDATE session SET source_fingerprint='sv1:db:1:3',source_generation=5,
            strict_fingerprint_pending=0,updated_at_epoch=1,activity_cursor='preserved';
         UPDATE session SET source_format='\"open_code_sqlite_v2\"' WHERE session_id='legacy';
         INSERT INTO session_evidence(environment_key,agent,session_id) VALUES('native','opencode','idle');"
    ).unwrap();
    store
        .lock()
        .execute("DELETE FROM setting WHERE key=?1", [super::V2_HASH_UPGRADE])
        .unwrap();
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    let now = 100_000;
    assert!(
        store
            .claim_next_evidence(&["opencode"], now, 60)
            .unwrap()
            .is_none()
    );
    let work = store
        .claim_source_fingerprints(now, &HashSet::new(), 1, now, || false)
        .unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].key.session_id, "idle");
    assert!(
        !store
            .complete_source_fingerprint(&work[0], "stopped", now, || true)
            .unwrap()
    );
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    let retry = store
        .claim_source_fingerprints(now, &HashSet::new(), 1, now, || false)
        .unwrap();
    assert!(
        store
            .complete_source_fingerprint(&retry[0], "sv1:db:2:3", now, || false)
            .unwrap()
    );
    assert!(
        !store
            .complete_source_fingerprint(&work[0], "stale", now, || false)
            .unwrap()
    );
    assert!(
        store
            .claim_next_evidence(&["opencode"], now, 60)
            .unwrap()
            .is_some()
    );
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    assert!(
        store
            .claim_source_fingerprints(now + 1, &HashSet::new(), 2, now + 1, || false)
            .unwrap()
            .is_empty()
    );
    let state:(i64,String,String)=store.lock().query_row("SELECT source_generation,source_fingerprint,activity_cursor FROM session WHERE session_id='idle'",[],|row|Ok((row.get(0)?,row.get(1)?,row.get(2)?))).unwrap();
    assert_eq!(state, (6, "sv1:db:2:3".into(), "preserved".into()));
}

#[test]
fn hidden_aliases_take_no_queue_slots_or_fingerprint_wakeups() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    insert_fingerprint_work(&store, "old", 100);
    insert_fingerprint_work(&store, "current", 200);
    store
        .lock()
        .execute_batch(
            "INSERT INTO session_evidence (environment_key, agent, session_id)
                 SELECT environment_key, agent, session_id FROM session;
             INSERT INTO opencode_database_alias VALUES
                 ('old', 'stable', 'current'), ('current', 'stable', 'current');",
        )
        .unwrap();

    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(200));
    let work = store
        .claim_source_fingerprints(200, &HashSet::new(), 1, 200, || false)
        .unwrap();
    assert_eq!(work.len(), 1);
    assert_eq!(work[0].key.session_id, "current");
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), None);

    let claim = store
        .claim_next_evidence(&["opencode"], 200, 60)
        .unwrap()
        .unwrap();
    assert_eq!(claim.key, work[0].key);
    assert!(
        store
            .claim_next_evidence(&["opencode"], 200, 60)
            .unwrap()
            .is_none()
    );
    let ticket: Option<i64> = store
        .lock()
        .query_row(
            "SELECT service_ticket FROM session_evidence WHERE session_id = 'old'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(ticket, None);
}

#[test]
fn a_new_alias_invalidates_work_claimed_before_reconciliation() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    insert_fingerprint_work(&store, "old", 100);
    store
        .lock()
        .execute(
            "INSERT INTO session_evidence (environment_key, agent, session_id)
         VALUES ('native', 'opencode', 'old')",
            [],
        )
        .unwrap();
    let claim = store
        .claim_next_evidence(&["opencode"], 100, 60)
        .unwrap()
        .unwrap();
    let work = store
        .claim_source_fingerprints(100, &HashSet::new(), 1, 100, || false)
        .unwrap();
    store
        .lock()
        .execute_batch(
            "INSERT INTO opencode_database_alias VALUES
            ('old', 'stable', 'current'), ('current', 'stable', 'current');",
        )
        .unwrap();

    assert!(!store.renew_evidence_lease(&claim, || 110, 60).unwrap());
    assert!(
        !store
            .complete_source_fingerprint(&work[0], "late", 110, || false)
            .unwrap()
    );
    assert!(
        store
            .claim_next_evidence(&["opencode"], 161, 60)
            .unwrap()
            .is_none()
    );
}

#[test]
fn claim_batch_rolls_back_when_a_later_claim_fails() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    insert_fingerprint_work(&store, "first", 100);
    insert_fingerprint_work(&store, "second", 101);
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_second_fingerprint_claim
             BEFORE UPDATE OF fingerprint_in_flight ON session
             WHEN NEW.session_id = 'second' AND NEW.fingerprint_in_flight = 1
             BEGIN
                SELECT RAISE(FAIL, 'second claim failed');
             END",
        )
        .unwrap();

    let excluded = HashSet::new();
    assert!(
        store
            .claim_source_fingerprints(101, &excluded, 2, 101, || false)
            .is_err()
    );

    store
        .lock()
        .execute_batch("DROP TRIGGER reject_second_fingerprint_claim")
        .unwrap();
    let work = store
        .claim_source_fingerprints(101, &excluded, 2, 101, || false)
        .unwrap();
    let ids: Vec<_> = work
        .iter()
        .map(|pending| pending.key.session_id.as_str())
        .collect();
    assert_eq!(ids, ["first", "second"]);
}

#[test]
fn release_interrupted_claims_preserves_backoff_and_skips_empty_writes() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    insert_fingerprint_work(&store, "interrupted", 130);
    assert_eq!(
        store
            .claim_source_fingerprints(130, &HashSet::new(), 1, 130, || false)
            .unwrap()
            .len(),
        1
    );
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), None);

    store
        .release_interrupted_fingerprint_claims(|| true)
        .unwrap();

    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(130));
    let retries: i64 = store
        .lock()
        .query_row("SELECT fingerprint_retry_count FROM session", [], |row| {
            row.get(0)
        })
        .unwrap();
    assert_eq!(retries, 2);
    store
        .open_reader(Duration::ZERO)
        .unwrap()
        .release_interrupted_fingerprint_claims(|| true)
        .unwrap();
}

#[test]
fn a_stopped_scan_cannot_claim_after_the_next_owner_checks_for_interrupted_work() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    insert_fingerprint_work(&store, "available", 100);
    store
        .release_interrupted_fingerprint_claims(|| true)
        .unwrap();

    let work = store
        .claim_source_fingerprints(100, &HashSet::new(), 1, 100, || {
            assert!(store.connection.try_lock().is_err());
            true
        })
        .unwrap();

    assert!(work.is_empty());
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(100));
}

#[test]
fn a_previous_owner_cannot_release_or_publish_a_new_claim() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    insert_fingerprint_work(&store, "claimed", 100);
    let claims = store
        .claim_source_fingerprints(100, &HashSet::new(), 1, 100, || false)
        .unwrap();
    let pending = &claims[0];

    store
        .release_interrupted_fingerprint_claims(|| false)
        .unwrap();
    store
        .retry_source_fingerprint(pending, 100, true, || false)
        .unwrap();
    store
        .quarantine_missing_source_fingerprint(pending, || false)
        .unwrap();
    assert!(
        !store
            .complete_source_fingerprint(pending, "stale", 100, || true)
            .unwrap()
    );
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), None);

    store
        .release_interrupted_fingerprint_claims(|| true)
        .unwrap();
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(100));
}
