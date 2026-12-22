use super::*;

fn idle() -> IdleDiscovery {
    IdleDiscovery {
        generation: 1,
        access_revision: 2,
        finished_at: Instant::now(),
        delay: RECONCILE_DELAY,
    }
}

#[tokio::test(start_paused = true)]
async fn continuous_edits_during_long_passes_start_discovery_at_the_first_turn() {
    let host = Host::new(std::path::Path::new("."));
    for seconds in [40, 55, 70] {
        let start = Instant::now();
        for _ in 0..seconds / 5 {
            tokio::time::advance(Duration::from_secs(5)).await;
            host.sources_changed.notify_one();
        }
        let last = idle();
        let proposed = (start.elapsed() * 4)
            .clamp(TURN_DELAY, RECONCILE_DELAY)
            .min(last.delay);
        assert!(wait_for_discovery(&host, Some(&last)).await);
        // A write to a store already scanned needs the next inventory.
        assert_eq!(last.finished_at.elapsed(), TURN_DELAY);
        assert!(proposed > last.finished_at.elapsed());

        // Once writes stop, the follow-up pass covers the whole burst.
        tokio::time::advance(Duration::from_secs(seconds)).await;
        let quiet = idle();
        while quiet.can_wait(1, 2, Instant::now()) {
            assert!(!wait_for_discovery(&host, Some(&quiet)).await);
        }
        assert_eq!(quiet.finished_at.elapsed(), RECONCILE_DELAY);
    }
}

#[tokio::test(start_paused = true)]
async fn changes_join_a_due_retry_and_never_postpone_reconciliation() {
    let host = Host::new(std::path::Path::new("."));
    let mut last = idle();
    last.delay = TURN_DELAY;
    host.sources_changed.notify_one();
    assert!(wait_for_discovery(&host, Some(&last)).await);
    assert_eq!(last.finished_at.elapsed(), TURN_DELAY);

    let mut last = idle();
    last.delay = Duration::from_secs(7);
    host.sources_changed.notify_one();
    assert!(!wait_for_discovery(&host, Some(&last)).await);
    assert_eq!(last.finished_at.elapsed(), last.delay);
}

#[test]
fn permanent_gaps_rest_but_interrupted_pages_and_storage_failures_retry() {
    let mut coverage = Coverage {
        discovering: false,
        gaps: BTreeSet::from([CoverageGap::IncompleteEvidence]),
    };
    for gap in [CoverageGap::SourceAccess, CoverageGap::UnsupportedSource] {
        coverage.gaps.insert(gap);
        assert!(enumeration_finished(&coverage));
        assert!(!coverage.is_complete());
    }
    coverage.discovering = true;
    assert!(!enumeration_finished(&coverage));
    coverage.discovering = false;
    coverage.gaps.insert(CoverageGap::StorageUnavailable);
    assert!(!enumeration_finished(&coverage));
}

#[tokio::test(start_paused = true)]
async fn retries_skip_healthy_stores_until_the_original_reconciliation_deadline() {
    let mut schedule = DiscoverySchedule::default();
    schedule.complete.insert("healthy".to_owned());
    let start = Instant::now();
    for seconds in [30, 60, 120, 90] {
        assert!(schedule.complete.contains("healthy"));
        let delay = schedule.after_pass(false, Instant::now());
        assert_eq!(delay, Duration::from_secs(seconds));
        tokio::time::advance(delay).await;
    }
    assert_eq!(start.elapsed(), RECONCILE_DELAY);
    assert!(schedule.complete.is_empty());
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
