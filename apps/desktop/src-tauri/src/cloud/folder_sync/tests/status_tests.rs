use super::*;

#[test]
fn discovery_retries_incomplete_pages_open_gaps_and_pending_uploads() {
    let mut progress = SyncProgress {
        coverage: Default::default(),
        routing_pending: false,
        sessions_left: 0,
        uploads_left: 0,
        bytes_left: BytesLeft::Exact(0),
    };
    assert!(!discovery_idle(&progress));
    progress.coverage.discovering = false;
    assert!(discovery_idle(&progress));
    for gap in [
        CoverageGap::WorkspaceAccess,
        CoverageGap::UnknownActivity,
        CoverageGap::StorageUnavailable,
    ] {
        progress.coverage.gaps.insert(gap);
        assert!(!discovery_idle(&progress), "{gap:?} must retry each turn");
        progress.coverage.gaps.clear();
    }
    progress.routing_pending = true;
    assert!(!discovery_idle(&progress));
    progress.routing_pending = false;
    progress.uploads_left = 1;
    progress.sessions_left = 1;
    assert!(!discovery_idle(&progress));
}

#[test]
fn discovery_waits_on_gaps_that_another_pass_cannot_close() {
    let mut progress = SyncProgress {
        coverage: antiburn_cloud_sync::policy::Coverage {
            discovering: false,
            gaps: [
                CoverageGap::SourceAccess,
                CoverageGap::IncompleteEvidence,
                CoverageGap::UnsupportedSource,
            ]
            .into(),
        },
        routing_pending: false,
        sessions_left: 0,
        uploads_left: 0,
        bytes_left: BytesLeft::Exact(0),
    };
    assert!(discovery_idle(&progress));
    progress.coverage.discovering = true;
    assert!(!discovery_idle(&progress));
    progress.coverage.discovering = false;
    progress
        .coverage
        .gaps
        .insert(CoverageGap::StorageUnavailable);
    assert!(!discovery_idle(&progress));
}

fn scope() -> Scope {
    Scope {
        owner: PolicyOwner {
            resource: "https://cloud.example.test".into(),
            issuer: "https://cloud.example.test".into(),
            account_id: "account".into(),
        },
        grant: Binding {
            account_id: "account".into(),
            destination_id: "personal".into(),
            grant_id: "grant".into(),
            grant_expires_at: 1,
        },
        generation: 1,
        revision: 1,
    }
}

#[test]
fn a_manual_check_needs_idle_worker_and_keeps_its_own_result() {
    let scope = scope();
    let mut checks = Checks::default();
    let old_pass = checks.start(scope.clone(), false);
    assert!(checks.request(scope.clone(), false).is_none());
    checks.finish(scope.clone(), old_pass, true, None);

    let replacement = Scope {
        revision: 2,
        ..scope.clone()
    };
    assert!(checks.request(replacement.clone(), true).is_none());
    checks.claim(1, scope.delivery_scope(), false);
    assert!(checks.request(replacement.clone(), false).is_none());
    checks.deliveries.remove(&1);
    let id = checks.request(replacement.clone(), false).unwrap();
    assert!(checks.request(replacement.clone(), false).is_none());
    assert!(checks.check.as_ref().unwrap().1.phase == CheckPhase::Requested);
    let next = checks.start(replacement.clone(), false);
    assert_eq!(next, Some(id));
    assert!(checks.request(replacement.clone(), false).is_none());
    checks.finish(
        replacement.clone(),
        next,
        true,
        Some(CheckResult {
            coverage_pending: true,
            coverage_gaps: [CoverageGap::UnknownActivity].into(),
            sessions_left: 1,
        }),
    );
    checks.start(replacement.clone(), false);
    checks.finish(replacement, None, true, None);
    let check = checks.check.unwrap().1;
    assert!(check.phase == CheckPhase::Finished);
    let result = check.result.unwrap();
    assert!(result.coverage_pending);
    assert!(result.coverage_gaps.contains(&CoverageGap::UnknownActivity));
    assert_eq!(result.sessions_left, 1);
}

#[test]
fn pausing_cancels_the_queued_request_but_keeps_active_delivery() {
    let scope = scope();
    let mut checks = Checks::default();
    let id = checks.request(scope.clone(), false).unwrap();
    checks.claim(1, scope.delivery_scope(), true);
    checks.pause_changed(&scope);
    assert!(checks.syncing(&scope));
    let check = &checks.check.as_ref().unwrap().1;
    assert_eq!(check.id, id);
    assert!(check.phase == CheckPhase::Cancelled);
    checks.deliveries.remove(&1);
    assert!(!checks.syncing(&scope));
    assert!(checks.start(scope, false).is_none());
}

#[test]
fn an_empty_scan_keeps_the_previous_count_until_the_next_delivery() {
    let scope = scope();
    let delivery_scope = scope.delivery_scope();
    let mut checks = Checks {
        completions: Completions {
            scope: Some(delivery_scope.clone()),
            uploaded: ["one".to_owned()].into(),
            ..Completions::default()
        },
        ..Checks::default()
    };
    checks.start(scope.clone(), true);
    checks.finish(scope, None, true, None);
    assert_eq!(checks.completions.uploaded.len(), 1);
    checks.claim(1, delivery_scope, true);
    assert!(checks.completions.uploaded.is_empty());
}

#[test]
fn a_failed_or_interrupted_scan_replaces_the_previous_success() {
    let scope = scope();
    let mut checks = Checks::default();
    assert!(checks.last_scan_for(&scope).is_none());

    checks.start(scope.clone(), false);
    checks.finish(scope.clone(), None, true, None);
    assert!(checks.last_scan_for(&scope).unwrap().succeeded);

    let next_revision = Scope {
        revision: 2,
        ..scope.clone()
    };
    assert!(checks.last_scan_for(&next_revision).is_none());

    checks.start(scope.clone(), false);
    checks.finish(scope.clone(), None, false, None);
    assert!(!checks.last_scan_for(&scope).unwrap().succeeded);

    checks.start(scope.clone(), false);
    checks.finish(scope.clone(), None, true, None);
    assert!(checks.last_scan_for(&scope).unwrap().succeeded);

    checks.start(scope.clone(), false);
    checks.reset();
    assert!(!checks.last_scan_for(&scope).unwrap().succeeded);
    assert!(checks.scanning.is_none());
}
