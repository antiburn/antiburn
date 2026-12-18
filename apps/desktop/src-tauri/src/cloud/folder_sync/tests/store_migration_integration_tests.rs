use super::*;

#[test]
fn pending_legacy_requests_require_volume_proof_after_adoption() {
    let legacy = "source-v2-before-inventory";
    let stable = "source-v3-verified";
    assert!(matches(None, legacy, legacy));
    assert!(matches(Some(stable), legacy, legacy));
    ALIASES
        .write()
        .unwrap()
        .insert(stable.into(), legacy.into());
    assert!(matches(Some(stable), "renumbered", legacy));
    assert!(!matches(None, legacy, legacy));
    assert!(!matches(Some("other-volume"), legacy, legacy));
}

#[test]
fn migration_requires_approval_and_survives_interruption_and_remount() {
    let mut db = rusqlite::Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE cloud_store_alias(stable TEXT PRIMARY KEY, original TEXT UNIQUE);
        CREATE TABLE cloud_policy_approval(owner TEXT, scope TEXT);
        INSERT INTO cloud_policy_approval VALUES ('account','old');",
    )
    .unwrap();
    let tx = db.transaction().unwrap();
    assert_eq!(adopt_in(&tx, "other", "new", "old").unwrap(), None);
    assert_eq!(
        adopt_in(&tx, "account", "new", "old").unwrap().as_deref(),
        Some("old")
    );
    tx.rollback().unwrap();
    let tx = db.transaction().unwrap();
    assert_eq!(adopt_in(&tx, "account", "new", "renumbered").unwrap(), None);
    assert_eq!(
        adopt_in(&tx, "account", "new", "old").unwrap().as_deref(),
        Some("old")
    );
    tx.commit().unwrap();
    let tx = db.transaction().unwrap();
    assert_eq!(
        adopt_in(&tx, "account", "new", "renumbered")
            .unwrap()
            .as_deref(),
        Some("old")
    );
    assert!(adopt_in(&tx, "account", "other-volume", "old").is_err());
}
