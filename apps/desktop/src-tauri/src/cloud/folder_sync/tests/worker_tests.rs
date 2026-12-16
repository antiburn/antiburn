use super::*;

fn idle() -> IdleDiscovery {
    IdleDiscovery {
        generation: 1,
        access_revision: 2,
        finished_at: Instant::now(),
    }
}

#[tokio::test(start_paused = true)]
async fn auth_ticks_do_not_extend_reconciliation_or_reuse_another_grant() {
    let host = Host::new(std::path::Path::new("."));
    let last = idle();
    assert!(!last.can_wait(2, 2, Instant::now()));
    assert!(!last.can_wait(1, 3, Instant::now()));
    while last.can_wait(1, 2, Instant::now()) {
        let before = Instant::now();
        assert!(!wait_for_discovery(&host, Some(&last)).await);
        assert_eq!(before.elapsed(), TURN_DELAY);
    }
    assert_eq!(last.finished_at.elapsed(), RECONCILE_DELAY);
}

#[tokio::test(start_paused = true)]
async fn local_changes_coalesce_but_approval_and_account_events_wake_immediately() {
    let host = Host::new(std::path::Path::new("."));
    let last = idle();
    host.sources_changed.notify_one();
    host.sources_changed.notify_one();
    host.wake.notify_one();
    assert!(wait_for_discovery(&host, Some(&last)).await);
    host.access_changed.notify_one();
    assert!(!wait_for_discovery(&host, Some(&last)).await);
    assert_eq!(last.finished_at.elapsed(), Duration::ZERO);
    tokio::time::advance(TURN_DELAY).await;
    assert!(wait_for_discovery(&host, Some(&last)).await);
    assert_eq!(last.finished_at.elapsed(), TURN_DELAY);
    assert!(!wait_for_discovery(&host, Some(&last)).await);
}

#[test]
fn unchanged_local_scans_do_not_wake_discovery() {
    use super::super::scan_affects_hints;
    assert!(!scan_affects_hints(
        r#"{"listChanged":false,"reDescribed":0}"#
    ));
    assert!(scan_affects_hints(
        r#"{"listChanged":true,"reDescribed":0}"#
    ));
    assert!(scan_affects_hints(
        r#"{"listChanged":false,"reDescribed":1}"#
    ));
}
