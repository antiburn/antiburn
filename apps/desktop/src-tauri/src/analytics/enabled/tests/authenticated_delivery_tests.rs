use super::*;
use serde_json::json;

const INSTALL: &str = "11111111-1111-4111-8111-111111111111";

#[tokio::test]
async fn admission_protects_selection_until_the_first_network_poll_only() {
    let mut admitted = false;
    admit_delivery(std::future::poll_fn(|cx| {
        if admitted {
            let _transition = lock_settings_transition();
            return std::task::Poll::Ready(());
        }
        assert!(OPT_OUT_LIFECYCLE_LOCK.try_lock().is_err());
        admitted = true;
        cx.waker().wake_by_ref();
        std::task::Poll::Pending
    }))
    .await;
}

#[tokio::test]
async fn loaded_track_uses_backfill_and_identify_survives_logout_and_environment_cleanup() {
    let (store, _directory) = opt_out_transition_store();
    let mut track = json!({
        "event": "antiburn.app_launched",
        "platform": "desktop",
        "anonymousId": INSTALL,
        "sessionId": "original-session",
        "messageId": "original-message",
        "originalTimestamp": "2026-08-18T00:00:00Z"
    });
    let old = store.pending_analytics_events(1).unwrap()[0].0;
    store.drop_analytics_events(&[old]).unwrap();
    let mut in_flight = track.clone();
    in_flight["messageId"] = json!("in-flight");
    for event in [&in_flight, &track] {
        store
            .queue_analytics_event("antiburn.app_launched", &event.to_string())
            .unwrap();
    }
    let signing_in = store.clone();
    let (endpoint, received, worker) = collector(4, Duration::ZERO, move |index| {
        if index == 0 {
            // The flusher has already loaded both tracks. Commit the bind
            // before it can receive the first response and send the second.
            let _guard = lock_settings_transition();
            signing_in
                .bind_analytics_user("user-a", INSTALL, "signin-session")
                .unwrap();
        }
    });
    assert_eq!(
        flush_pending_events(&store, &endpoint, || store
            .analytics_user_id()
            .unwrap()
            .is_none())
        .await,
        FlushOutcome::Delivered { remaining: 2 }
    );
    let first = received.recv().unwrap();
    assert_eq!(first.line, "POST /v1/track HTTP/1.1");
    assert!(first.body.get("userId").is_none());
    let mut second = received.recv().unwrap();
    assert_eq!(second.line, "POST /v1/track HTTP/1.1");
    assert!(second.body["sentAt"].is_string());
    second.body.as_object_mut().unwrap().remove("sentAt");
    track["userId"] = json!("user-a");
    assert_eq!(second.body, track);

    {
        let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
        clear_pending_withdrawal(&store, true).unwrap();
        assert_eq!(
            store.analytics_user_id().unwrap().as_deref(),
            Some("user-a")
        );
        store.retire_analytics_identity().unwrap();
        clear_pending_withdrawal(&store, true).unwrap();
    }
    assert_eq!(
        flush_pending_events(&store, &endpoint, || false).await,
        FlushOutcome::Empty
    );
    let revised = received.recv().unwrap();
    assert_eq!(revised.line, "POST /v1/track HTTP/1.1");
    assert_eq!(revised.body["messageId"], "in-flight");
    assert_eq!(revised.body["userId"], "user-a");
    let identify = received.recv().unwrap();
    assert_eq!(identify.line, "POST /v1/identify HTTP/1.1");
    assert_eq!(
        identify.body,
        json!({
            "platform": "desktop",
            "anonymousId": INSTALL,
            "sessionId": "signin-session",
            "userId": "user-a"
        })
    );
    worker.join().unwrap();
}

#[tokio::test]
async fn blocked_anonymous_rows_do_not_starve_authenticated_retries() {
    let (store, _directory) = opt_out_transition_store();
    for _ in 1..delivery::REQUEST_BUDGET {
        store
            .queue_analytics_event(
                "anonymous",
                r#"{"event":"anonymous","userId":" ","properties":{"userId":"nested"}}"#,
            )
            .unwrap();
    }
    store
        .queue_analytics_event("track", r#"{"event":"track","userId":"previous-user"}"#)
        .unwrap();
    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let offline = http_endpoint("127.0.0.1", listener.local_addr().unwrap().port());
    drop(listener);
    assert_eq!(
        flush_pending_events(&store, &offline, || false).await,
        FlushOutcome::Failed {
            remaining: delivery::REQUEST_BUDGET + 1
        }
    );
    let (endpoint, received, worker) = collector(1, Duration::ZERO, |_| {});
    assert_eq!(
        flush_pending_events(&store, &endpoint, || false).await,
        FlushOutcome::Delivered {
            remaining: delivery::REQUEST_BUDGET
        }
    );
    let track = received.recv().unwrap();
    assert_eq!(track.line, "POST /v1/track HTTP/1.1");
    assert_eq!(track.body["userId"], "previous-user");
    worker.join().unwrap();
}
