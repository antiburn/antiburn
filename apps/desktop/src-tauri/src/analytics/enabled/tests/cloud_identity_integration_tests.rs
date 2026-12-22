use super::*;
use crate::analytics::identify::{Profile, Traits};
use serde_json::{Value, json};

fn profile(wire: Value) -> Traits {
    let fields: Profile = serde_json::from_value(wire.clone()).unwrap();
    fields.traits(wire["display_name"].as_str())
}

fn resolve(store: &Store, user: Option<&str>, interactive: bool, wire: Option<Value>) -> bool {
    let _transition = lock_settings_transition();
    apply_resolution(store, user, interactive, false, wire.map(profile)).unwrap()
        != Resolution::Unchanged
}

fn collect(store: &Store, count: usize) -> Vec<CollectedRequest> {
    let (base, received, worker) = collector(count, Duration::ZERO, |_| {});
    assert_eq!(
        tauri::async_runtime::block_on(flush_pending_events(store, &base, || false)),
        FlushOutcome::Empty
    );
    worker.join().unwrap();
    received.try_iter().collect()
}

#[test]
fn verified_profiles_only_enrich_current_identify_at_dispatch() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store.set_analytics_identity("legacy").unwrap();
    let pending = json!({
        "display_name":" Example ", "email":"pending@example.test", "email_verified":false,
        "email_verified_at":"2026-01-01T00:00:00Z", "identities":{"github":{"username":"example-user"}},
        "time_zone":"Europe/Paris", "time_zone_unset":false, "desktop_approved":false, "ignored":"not a trait"
    });
    assert!(resolve(&store, Some("alice"), true, Some(pending.clone())));
    assert!(!resolve(
        &store,
        Some("alice"),
        false,
        Some(pending.clone())
    ));
    assert_eq!(store.analytics_user_id().unwrap().as_deref(), Some("alice"));
    let queued = store.pending_analytics_events(1).unwrap();
    let ids: Value = serde_json::from_str(&queued[0].1).unwrap();
    assert_eq!(ids.as_object().unwrap().len(), 4);
    assert_eq!(ids["anonymousId"], "legacy");
    let mut track = ids.clone();
    track["event"] = json!("antiburn.app_launched");
    store
        .queue_analytics_event("antiburn.app_launched", &track.to_string())
        .unwrap();
    let requests = collect(&store, 2);
    assert_eq!(requests[0].line, "POST /v1/identify HTTP/1.1");
    assert_eq!(
        requests[0].body["traits"],
        json!({
            "name":"Example", "email":"pending@example.test", "email_verified":false,
            "email_verified_at":null, "identity_github":"example-user", "timezone":"Europe/Paris", "desktop_approved":false
        })
    );
    assert_eq!(requests[1].line, "POST /v1/track HTTP/1.1");
    let mut sent = requests[1].body.clone();
    sent.as_object_mut().unwrap().remove("sentAt");
    assert_eq!(sent, track);
    for (wire, expected) in [
        (
            json!({"email":"new@example.test", "email_verified":true, "email_verified_at":"2026-01-01T00:00:00Z", "identities":{}, "time_zone":"UTC", "time_zone_unset":true}),
            json!({"email":"new@example.test", "email_verified":true, "email_verified_at":"2026-01-01T00:00:00Z"}),
        ),
        (json!({"display_name":"Example"}), json!({"name":"Example"})),
        (
            json!({"display_name":" ", "email":null, "email_verified":true, "identities":{"github":{"username":" "}}}),
            json!({"email":null, "email_verified":false, "email_verified_at":null}),
        ),
    ] {
        assert!(resolve(&store, Some("alice"), false, Some(wire)));
        assert_eq!(collect(&store, 1)[0].body["traits"], expected);
    }
    assert!(!resolve(
        &store,
        Some("alice"),
        false,
        Some(json!({"email":" ", "display_name":null, "email_verified":false}))
    ));
    assert_eq!(store.analytics_event_count().unwrap(), 0);
    cloud_identity_uncertain();
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    assert!(!resolve(&store, Some("alice"), false, None));
    assert!(resolve(&store, Some("alice"), false, Some(pending)));
    let restored = collect(&store, 1);
    assert_eq!(restored[0].body["anonymousId"], "legacy");
    assert_eq!(restored[0].body["traits"]["email"], "pending@example.test");
    resolve(&store, None, false, None);
}

#[test]
fn partial_refresh_retains_pending_clears_but_not_stale_verification_or_unset_zone() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let user = Some("alice");
    resolve(&store, user, true, Some(json!({"email":null})));
    assert!(!resolve(&store, user, false, Some(json!({}))));
    assert!(resolve(
        &store,
        user,
        false,
        Some(json!({"display_name":"Alice"}))
    ));
    let requests = collect(&store, 2);
    assert!(requests[0].body.get("traits").is_none());
    assert_eq!(
        requests[1].body["traits"],
        json!({"name":"Alice", "email":null,"email_verified":false,"email_verified_at":null})
    );
    resolve(
        &store,
        user,
        false,
        Some(
            json!({"email":"old@example.test", "email_verified":true, "email_verified_at":"2026-01-01T00:00:00Z", "time_zone":"Europe/Paris", "time_zone_unset":false}),
        ),
    );
    resolve(
        &store,
        user,
        false,
        Some(json!({"email":"new@example.test", "time_zone_unset":true})),
    );
    let requests = collect(&store, 2);
    assert!(requests[0].body.get("traits").is_none());
    assert_eq!(
        requests[1].body["traits"],
        json!({"email":"new@example.test"})
    );
    for wire in [
        json!({"time_zone":"UTC"}),
        json!({"time_zone":"UTC", "time_zone_unset":null}),
    ] {
        assert!(!resolve(&store, user, false, Some(wire)));
    }
    assert!(!resolve(
        &store,
        user,
        false,
        Some(json!({"email":"new@example.test"}))
    ));
    assert_eq!(store.analytics_event_count().unwrap(), 0);
    resolve(&store, None, false, None);
}

#[test]
fn omitted_verification_preserves_pending_details_only_for_the_same_address() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let user = Some("alice");
    let email = json!({"email":"one@example.test", "email_verified":true, "email_verified_at":"2026-01-01T00:00:00Z"});
    resolve(&store, user, true, Some(email.clone()));
    assert!(!resolve(
        &store,
        user,
        false,
        Some(json!({"email":"one@example.test"}))
    ));
    assert_eq!(collect(&store, 1)[0].body["traits"], email);
    resolve(&store, None, false, None);
}

#[test]
fn only_explicit_unset_discards_a_pending_verified_timezone() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let user = Some("alice");
    let verified = json!({"time_zone":"Europe/Paris", "time_zone_unset":false});
    resolve(&store, user, true, Some(verified.clone()));
    for partial in [
        json!({"time_zone":"Europe/Paris"}),
        json!({"time_zone":"UTC"}),
        json!({"time_zone":"UTC", "time_zone_unset":null}),
    ] {
        assert!(!resolve(&store, user, false, Some(partial)));
    }
    assert_eq!(
        collect(&store, 1)[0].body["traits"],
        json!({"timezone":"Europe/Paris"})
    );

    resolve(&store, user, true, Some(verified));
    assert!(!resolve(
        &store,
        user,
        false,
        Some(json!({"time_zone_unset":true}))
    ));
    assert!(collect(&store, 1)[0].body.get("traits").is_none());
    resolve(&store, None, false, None);
}

#[test]
fn failed_refresh_preserves_capture_and_retries_only_when_verified() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let user = Some("alice");
    resolve(
        &store,
        user,
        true,
        Some(json!({"email":"old@example.test"})),
    );
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER fail_profile BEFORE INSERT ON analytics_event
         BEGIN SELECT RAISE(FAIL, 'synthetic failure'); END;",
        )
        .unwrap();
    let change = json!({"email":null});
    assert!(!resolve(&store, user, false, Some(change.clone())));
    assert!(!IDENTITY_UNCERTAIN.load(Ordering::Acquire));
    assert!(capture_permitted(&store, true).unwrap());
    store
        .lock()
        .execute_batch("DROP TRIGGER fail_profile")
        .unwrap();
    assert!(collect(&store, 1)[0].body.get("traits").is_none());
    assert!(!resolve(&store, user, false, None));
    {
        let _transition = lock_settings_transition();
        assert_eq!(
            apply_resolution(&store, user, false, false, Some(profile(change.clone()))).unwrap(),
            Resolution::ProfileQueued
        );
    }
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let offline = http_endpoint("127.0.0.1", listener.local_addr().unwrap().port());
    drop(listener);
    for _ in 0..MAX_ATTEMPTS {
        assert!(!resolve(&store, user, false, Some(change.clone())));
        tauri::async_runtime::block_on(flush_pending_events(&store, &offline, || false));
    }
    assert_eq!(store.analytics_event_count().unwrap(), 0);
    assert!(resolve(&store, user, false, Some(change.clone())));
    assert_eq!(
        collect(&store, 1)[0].body["traits"],
        json!({"email":null,"email_verified":false,"email_verified_at":null})
    );
    assert!(!resolve(&store, user, false, Some(change)));
    resolve(&store, None, false, None);
}

#[test]
fn retry_rechecks_the_verified_row_after_logout_replacement_and_same_user_sign_in() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let first = json!({"email":"first@example.test"});
    let second = json!({"email":"second@example.test"});
    resolve(&store, Some("alice"), true, Some(first.clone()));
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let offline = http_endpoint("127.0.0.1", listener.local_addr().unwrap().port());
    drop(listener);
    let fail = || tauri::async_runtime::block_on(flush_pending_events(&store, &offline, || false));
    assert_eq!(fail(), FlushOutcome::Failed { remaining: 1 });
    assert_eq!(collect(&store, 1)[0].body["traits"], first);
    resolve(&store, Some("alice"), false, Some(second.clone()));
    assert_eq!(fail(), FlushOutcome::Failed { remaining: 1 });
    assert!(
        !store.pending_analytics_events(1).unwrap()[0]
            .1
            .contains("email")
    );
    resolve(&store, Some("alice"), true, Some(first.clone()));
    let same = collect(&store, 2);
    assert!(same[0].body.get("traits").is_none());
    assert_eq!(same[1].body["traits"], first);
    resolve(&store, Some("alice"), false, Some(second.clone()));
    assert_eq!(fail(), FlushOutcome::Failed { remaining: 1 });
    resolve(&store, Some("bob"), true, Some(first.clone()));
    let switched = collect(&store, 2);
    assert_eq!(switched[0].body["userId"], "alice");
    assert!(switched[0].body.get("traits").is_none());
    assert_eq!(switched[1].body["userId"], "bob");
    assert_eq!(switched[1].body["traits"], first);
    resolve(&store, Some("bob"), false, Some(second));
    assert_eq!(fail(), FlushOutcome::Failed { remaining: 1 });
    resolve(&store, None, false, None);
    assert!(collect(&store, 1)[0].body.get("traits").is_none());
}

#[test]
fn logout_fence_rejects_an_observer_that_was_waiting_for_the_lifecycle_lock() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    resolve(
        &store,
        Some("alice"),
        true,
        Some(json!({"email":"first@example.test"})),
    );
    let delayed = profile(json!({"email":"stale@example.test"}));
    crate::analytics::identify::end_session();
    assert!(collect(&store, 1)[0].body.get("traits").is_none());
    {
        let _transition = lock_settings_transition();
        assert_eq!(
            apply_resolution(&store, Some("alice"), false, false, Some(delayed)).unwrap(),
            Resolution::Unchanged
        );
    }
    assert_eq!(store.analytics_event_count().unwrap(), 0);
    resolve(&store, None, false, None);
}

#[test]
fn logout_cannot_retire_selected_traits_before_request_admission() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    resolve(
        &store,
        Some("alice"),
        true,
        Some(json!({"email":"first@example.test"})),
    );
    let (row, payload) = store.pending_analytics_events(1).unwrap().pop().unwrap();
    let (started, starting) = std::sync::mpsc::channel();
    let (finished, retired) = std::sync::mpsc::channel();
    let logout = tauri::async_runtime::block_on(admit_delivery(async {
        let body = crate::analytics::identify::body(row, serde_json::from_str(&payload).unwrap());
        assert!(body.contains("first@example.test"));
        let logout = std::thread::spawn(move || {
            started.send(()).unwrap();
            crate::analytics::identify::end_session();
            finished.send(()).unwrap();
        });
        starting.recv().unwrap();
        assert_eq!(
            retired.recv_timeout(Duration::from_millis(100)),
            Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        );
        logout
    }));
    logout.join().unwrap();
    assert!(collect(&store, 1)[0].body.get("traits").is_none());
    resolve(&store, None, false, None);
}

#[test]
fn logout_while_a_loaded_batch_is_in_flight_strips_the_next_identify() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    resolve(
        &store,
        Some("alice"),
        true,
        Some(json!({"email":"first@example.test"})),
    );
    resolve(
        &store,
        Some("alice"),
        false,
        Some(json!({"email":"second@example.test"})),
    );
    let logging_out = store.clone();
    let (base, received, worker) = collector(2, Duration::ZERO, move |index| {
        if index == 0 {
            resolve(&logging_out, None, false, None);
        }
    });
    assert_eq!(
        tauri::async_runtime::block_on(flush_pending_events(&store, &base, || false)),
        FlushOutcome::Empty
    );
    worker.join().unwrap();
    for _ in 0..2 {
        let request = received.recv().unwrap();
        assert_eq!(request.line, "POST /v1/identify HTTP/1.1");
        assert!(request.body.get("traits").is_none());
    }
}

#[test]
fn locked_vault_defers_disabled_startup_cleanup_until_the_account_is_known() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let (store, _directory) = opt_out_transition_store();
    let legacy = store.analytics_identity().unwrap().unwrap();
    cloud_identity_uncertain();
    let _transition = lock_settings_transition();
    assert_eq!(
        reconcile_after_resolution(&store, Some("restored"), false, true, None).unwrap(),
        Resolution::Binding
    );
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
    reconcile_after_resolution(&store, None, false, true, None).unwrap();
    assert!(!account_bound(&store));
    let (signed_out, _directory) = opt_out_transition_store();
    reconcile_after_resolution(&signed_out, None, false, true, None).unwrap();
    assert!(signed_out.analytics_identity().unwrap().is_none());
    assert_eq!(signed_out.analytics_event_count().unwrap(), 0);
    IDENTITY_UNCERTAIN.store(false, Ordering::Release);
}

#[test]
fn unreadable_binding_locks_settings_and_failed_retirement_retries_without_a_grant() {
    let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
    let _transition = lock_settings_transition();
    let (store, _directory) = opt_out_transition_store();
    apply_resolution(&store, Some("alice"), true, false, None).unwrap();
    store
        .lock()
        .execute_batch("ALTER TABLE analytics_identity RENAME TO unavailable")
        .unwrap();
    assert!(account_bound(&store));
    assert!(apply_resolution(&store, None, false, false, None).is_err());
    assert!(retirement_pending());
    store
        .lock()
        .execute_batch("ALTER TABLE unavailable RENAME TO analytics_identity")
        .unwrap();
    apply_resolution(&store, None, false, false, None).unwrap();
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
    assert_eq!(
        reconcile_identity(&store, Some("alice"), true, None).unwrap(),
        Resolution::Binding
    );
    let first = current_identity_pair(&store, false).unwrap();
    assert_eq!(first.0, "legacy");
    assert!(capture_permitted(&store, true).unwrap());
    drop(store);
    reset_session();
    let store = Store::open(directory.path()).unwrap();
    assert_eq!(
        reconcile_identity(&store, Some("alice"), false, None).unwrap(),
        Resolution::Unchanged
    );
    assert_eq!(store.analytics_event_count().unwrap(), 1);
    assert_eq!(
        reconcile_identity(&store, Some("alice"), true, None).unwrap(),
        Resolution::Binding
    );
    let second = current_identity_pair(&store, false).unwrap();
    assert_eq!(second.0, first.0);
    assert_ne!(second.1, first.1);
    assert_eq!(
        reconcile_identity(&store, Some("bob"), true, None).unwrap(),
        Resolution::Binding
    );
    let third = current_identity_pair(&store, false).unwrap();
    assert_ne!(third.0, second.0);
    assert_ne!(third.1, second.1);
    reconcile_identity(&store, None, false, None).unwrap();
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
