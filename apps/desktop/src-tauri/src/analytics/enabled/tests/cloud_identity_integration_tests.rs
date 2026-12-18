use super::*;

#[test]
fn locked_vault_defers_disabled_startup_cleanup_until_the_account_is_known() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let (store, _directory) = opt_out_transition_store();
    let legacy = store.analytics_identity().unwrap().unwrap();
    cloud_identity_uncertain();
    let _transition = lock_settings_transition();
    assert!(reconcile_after_resolution(&store, Some("restored"), false, true).unwrap());
    assert_eq!(store.analytics_identity().unwrap().unwrap(), legacy);
    assert_eq!(
        store.analytics_user_id().unwrap().as_deref(),
        Some("restored")
    );
    assert!(IDENTITY_UNCERTAIN.load(Ordering::Acquire));
    assert!(!retirement_pending());
    assert!(
        account_bound(&store),
        "a paused account still requires analytics"
    );
    reconcile_after_resolution(&store, None, false, true).unwrap();
    assert!(!account_bound(&store));
    let (signed_out, _directory) = opt_out_transition_store();
    reconcile_after_resolution(&signed_out, None, false, true).unwrap();
    assert!(signed_out.analytics_identity().unwrap().is_none());
    assert_eq!(signed_out.analytics_event_count().unwrap(), 0);
    IDENTITY_UNCERTAIN.store(false, Ordering::Release);
}

#[test]
fn unreadable_binding_locks_settings_and_failed_retirement_retries_without_a_grant() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let _transition = lock_settings_transition();
    let (store, _directory) = opt_out_transition_store();
    apply_resolution(&store, Some("alice"), true, false).unwrap();
    store
        .lock()
        .execute_batch("ALTER TABLE analytics_identity RENAME TO unavailable")
        .unwrap();
    assert!(account_bound(&store));
    assert!(apply_resolution(&store, None, false, false).is_err());
    assert!(retirement_pending());
    store
        .lock()
        .execute_batch("ALTER TABLE unavailable RENAME TO analytics_identity")
        .unwrap();
    apply_resolution(&store, None, false, false).unwrap();
    assert!(!account_bound(&store));
    assert!(!retirement_pending());
    assert!(!IDENTITY_UNCERTAIN.load(Ordering::Acquire));
}

#[test]
fn cloud_binding_survives_restart_and_separates_replacement_and_logout() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.set_analytics_identity("legacy").unwrap();
    assert!(!capture_permitted(&store, true).unwrap());
    assert!(reconcile_identity(&store, Some("alice"), true).unwrap());
    let first = current_identity_pair(&store, false).unwrap();
    assert_eq!(first.0, "legacy");
    assert!(capture_permitted(&store, true).unwrap());
    drop(store);
    reset_session();
    let store = Store::open(directory.path()).unwrap();
    assert!(!reconcile_identity(&store, Some("alice"), false).unwrap());
    assert_eq!(store.analytics_event_count().unwrap(), 1);
    assert!(reconcile_identity(&store, Some("alice"), true).unwrap());
    let second = current_identity_pair(&store, false).unwrap();
    assert_eq!(second.0, first.0);
    assert_ne!(second.1, first.1);
    assert!(reconcile_identity(&store, Some("bob"), true).unwrap());
    let third = current_identity_pair(&store, false).unwrap();
    assert_ne!(third.0, second.0);
    assert_ne!(third.1, second.1);
    reconcile_identity(&store, None, false).unwrap();
    assert!(!capture_permitted(&store, true).unwrap());
    clear_pending_withdrawal(&store, true).unwrap();
    assert_eq!(store.analytics_identity().unwrap(), None);
    let queued = store.pending_analytics_events(10).unwrap();
    let ids: Vec<_> = queued
        .iter()
        .map(|(_, body)| {
            let event: serde_json::Value = serde_json::from_str(body).unwrap();
            (
                event["anonymousId"].as_str().unwrap().to_owned(),
                event["userId"].as_str().unwrap().to_owned(),
            )
        })
        .collect();
    assert_eq!(
        ids,
        [
            (first.0, "alice".into()),
            (second.0, "alice".into()),
            (third.0, "bob".into())
        ]
    );
}
