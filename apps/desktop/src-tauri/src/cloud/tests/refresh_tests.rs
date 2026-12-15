use super::*;
use std::sync::Barrier;

#[test]
fn refresh_saves_the_successor_before_retrying_verification() {
    for (session_failure, workspace_failure) in [
        (Some(Failure::Offline), None),
        (None, Some(Failure::OfflineBeforeSend)),
    ] {
        let mut fixture = Fixture::new();
        let vault = fixture.vault.clone();
        let proof_at_session = Arc::new(Mutex::new(None));
        let observed_proof = proof_at_session.clone();
        fixture.transport = Arc::new(FakeTransport {
            on_session: Some(Arc::new(move || {
                *observed_proof.lock().unwrap() = vault
                    .read()
                    .unwrap()
                    .map(|credential| credential.refresh_token);
            })),
            ..FakeTransport::default()
        });
        fixture.restart();
        fixture.sign_in();
        *fixture.transport.session_failure.lock().unwrap() = session_failure;
        *fixture.transport.workspace_failure.lock().unwrap() = workspace_failure;

        assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
        assert_eq!(
            proof_at_session.lock().unwrap().as_deref(),
            Some("synthetic-refresh-1")
        );
        let record = fixture.engine.state.lock().unwrap().read().unwrap();
        let saved = fixture.vault.read().unwrap().unwrap();
        assert!(record.phase == state::Phase::Active && record.epoch == saved.epoch);
        assert_eq!(saved.refresh_token, "synthetic-refresh-1");
        assert!(fixture.engine.status == AuthStatus::Offline);
        assert!(fixture.engine.session().is_none());
        assert!(fixture.engine.reconnecting());

        *fixture.transport.session_failure.lock().unwrap() = None;
        *fixture.transport.workspace_failure.lock().unwrap() = None;
        fixture.engine.refresh(201, || true).unwrap();
        assert!(fixture.engine.status == AuthStatus::SignedIn);
        assert!(fixture.engine.session().unwrap().same_grant(&saved.session));
        assert!(!fixture.engine.reconnecting());
        assert_eq!(
            *fixture.transport.seen.lock().unwrap(),
            ["code", "synthetic-refresh-0"]
        );
        assert_eq!(
            *fixture.transport.session_bearers.lock().unwrap(),
            [
                "synthetic-access-0",
                "synthetic-access-1",
                "synthetic-access-1"
            ]
        );
        let workspaces = fixture.transport.workspace_bearers.lock().unwrap();
        assert_eq!(
            workspaces.len(),
            2 + usize::from(workspace_failure.is_some())
        );
        assert!(
            workspaces[1..]
                .iter()
                .all(|bearer| bearer == "synthetic-access-1")
        );
        assert!(fixture.transport.revoked.lock().unwrap().is_empty());
    }
}

#[test]
fn concurrent_refreshes_respect_verification_backoff() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    *fixture.transport.workspace_failure.lock().unwrap() = Some(Failure::Offline);
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
    assert_eq!(fixture.transport.workspace_bearers.lock().unwrap().len(), 2);

    let engine = Mutex::new(fixture.engine);
    let start = Barrier::new(4);
    std::thread::scope(|scope| {
        let calls: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    start.wait();
                    engine.lock().unwrap().refresh(201, || true)
                })
            })
            .collect();
        for call in calls {
            assert_eq!(call.join().unwrap(), Err(Failure::Offline));
        }
    });
    assert_eq!(fixture.transport.workspace_bearers.lock().unwrap().len(), 3);

    *fixture.transport.workspace_failure.lock().unwrap() = None;
    let mut engine = engine.into_inner().unwrap();
    assert_eq!(engine.refresh(202, || true), Err(Failure::Offline));
    assert_eq!(fixture.transport.workspace_bearers.lock().unwrap().len(), 3);
    engine.refresh(203, || true).unwrap();
    assert!(engine.session().is_some());
    assert_eq!(fixture.transport.workspace_bearers.lock().unwrap().len(), 4);
    assert_eq!(
        *fixture.transport.seen.lock().unwrap(),
        ["code", "synthetic-refresh-0"]
    );
}

#[test]
fn explicit_retry_can_check_before_the_automatic_retry() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    *fixture.transport.workspace_failure.lock().unwrap() = Some(Failure::Offline);
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));

    *fixture.transport.workspace_failure.lock().unwrap() = None;
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
    fixture.engine.retry_refresh(200, || true).unwrap();
    assert!(fixture.engine.session().is_some());
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
}

#[test]
fn rejected_bearer_recovers_without_clearing_newer_access() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    fixture.engine.reject_bearer(1, "synthetic-access-0");
    assert!(fixture.engine.session().is_some());

    fixture.engine.reject_bearer(0, "synthetic-access-0");
    assert!(fixture.engine.session().is_none());
    assert!(fixture.engine.reconnecting());
    assert!(fixture.engine.needs_refresh());
    fixture.engine.refresh(102, || true).unwrap();

    fixture.engine.reject_bearer(0, "synthetic-access-0");
    assert!(fixture.engine.session().is_some());
    assert!(!fixture.engine.reconnecting());
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
}

#[test]
fn background_recovery_leaves_browser_failure_and_cancellation_visible() {
    let mut fixture = Fixture::new();
    assert!(fixture.engine.needs_refresh());
    for status in [
        AuthStatus::BrowserFailed,
        AuthStatus::Expired,
        AuthStatus::Cancelled,
    ] {
        fixture.engine.status = status;
        assert!(!fixture.engine.needs_refresh());
    }
}

#[test]
fn upload_policy_gates_refresh_without_cancelling_a_rotation_in_flight() {
    use antiburn_cloud_capture::TransportError;

    for allowed_before_refresh in [false, true] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let allowed = Arc::new(AtomicBool::new(allowed_before_refresh));
        let deny = allowed.clone();
        fixture.transport = Arc::new(FakeTransport {
            calls: AtomicU64::new(1),
            on_exchange: Some(Arc::new(move || deny.store(false, Ordering::Release))),
            ..FakeTransport::default()
        });
        fixture.engine.transport = Arc::new(fixture.transport.clone());
        fixture.engine = fixture.engine.with_clock(|| 200);
        let session = session();
        let result = fixture.engine.capture_request(
            &session.user.id,
            (&session.workspace.id, None),
            &session.resource,
            (&|| true, &|| allowed.load(Ordering::Acquire)),
            None,
        );
        assert!(matches!(result, Err(TransportError::Unauthorized)));
        assert_eq!(
            fixture.transport.calls.load(Ordering::Acquire),
            1 + u64::from(allowed_before_refresh)
        );
        assert_eq!(fixture.engine.session().is_some(), allowed_before_refresh);
        assert!(fixture.transport.revoked.lock().unwrap().is_empty());
    }
}

#[test]
fn refresh_rotates_the_saved_successor_after_restart_or_expiry() {
    for (restart, retry_at) in [(true, 201), (false, 260)] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        *fixture.transport.session_failure.lock().unwrap() = Some(Failure::Offline);
        assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
        assert!(fixture.engine.session().is_none());

        *fixture.transport.session_failure.lock().unwrap() = None;
        if restart {
            fixture.restart();
        }
        fixture.engine.refresh(retry_at, || true).unwrap();
        assert!(fixture.engine.session().is_some());
        assert_eq!(
            *fixture.transport.seen.lock().unwrap(),
            ["code", "synthetic-refresh-0", "synthetic-refresh-1"]
        );
        assert_eq!(
            *fixture.transport.session_bearers.lock().unwrap(),
            [
                "synthetic-access-0",
                "synthetic-access-1",
                "synthetic-access-2"
            ]
        );
        assert_eq!(
            fixture.vault.read().unwrap().unwrap().refresh_token,
            "synthetic-refresh-2"
        );
    }
}

#[test]
fn refresh_respects_the_shorter_session_deadline_after_a_failed_workspace_check() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let mut account = session();
    account.access_expires_at = 202;
    *fixture.transport.returned_session.lock().unwrap() = Some(account);
    *fixture.transport.workspace_failure.lock().unwrap() = Some(Failure::Offline);
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));

    *fixture.transport.returned_session.lock().unwrap() = None;
    *fixture.transport.workspace_failure.lock().unwrap() = None;
    fixture.engine.refresh(203, || true).unwrap();
    assert!(fixture.engine.session().is_some());
    assert_eq!(
        *fixture.transport.seen.lock().unwrap(),
        ["code", "synthetic-refresh-0", "synthetic-refresh-1"]
    );
    assert!(fixture.transport.revoked.lock().unwrap().is_empty());
}

#[test]
fn unauthorized_verification_closes_the_saved_successor() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    *fixture.transport.workspace_failure.lock().unwrap() = Some(Failure::Offline);
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));

    *fixture.transport.workspace_failure.lock().unwrap() = Some(Failure::ReauthRequired);
    assert_eq!(
        fixture.engine.refresh(201, || true),
        Err(Failure::ReauthRequired)
    );
    assert!(fixture.engine.status == AuthStatus::ReauthRequired);
    assert!(fixture.engine.session().is_none());
    assert!(fixture.vault.read().unwrap().is_none());
    fixture.engine.wait_remote_logout();
    assert_eq!(
        *fixture.transport.revoked.lock().unwrap(),
        ["synthetic-refresh-1"]
    );
    fixture.restart();
    fixture.engine.refresh(202, || true).unwrap();
    assert!(fixture.engine.session().is_none());
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
}

#[test]
fn expired_bearer_can_recover_from_401_but_not_403() {
    use std::sync::atomic::AtomicI64;

    for (failure, expected) in [
        (Failure::ReauthRequired, Failure::Offline),
        (Failure::Rejected, Failure::ReauthRequired),
    ] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let clock = Arc::new(AtomicI64::new(200));
        let expire = clock.clone();
        fixture.transport = Arc::new(FakeTransport {
            calls: AtomicU64::new(1),
            on_session: Some(Arc::new(move || expire.store(260, Ordering::Release))),
            session_failure: Mutex::new(Some(failure)),
            ..FakeTransport::default()
        });
        fixture.engine.transport = Arc::new(fixture.transport.clone());
        fixture.engine = fixture
            .engine
            .with_clock(move || clock.load(Ordering::Acquire));
        assert_eq!(fixture.engine.refresh(200, || true), Err(expected));
        assert!(fixture.engine.session().is_none());
        assert_eq!(
            fixture.vault.read().unwrap().is_some(),
            expected == Failure::Offline
        );
        assert_eq!(
            fixture.engine.session_receipt_principal().is_some(),
            expected == Failure::Offline
        );
    }
}

#[test]
fn offline_sign_out_uses_the_saved_successor_for_revocation() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    *fixture.transport.workspace_failure.lock().unwrap() = Some(Failure::Offline);
    fixture.transport.fail_revoke.store(true, Ordering::Release);
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));

    let proof = fixture.engine.sign_out().unwrap().unwrap();
    assert!(fixture.vault.read().unwrap().is_none());
    fixture.engine.revoke_in_background(proof);
    fixture.engine.wait_remote_logout();
    assert_eq!(
        *fixture.transport.revoked.lock().unwrap(),
        ["synthetic-refresh-1"]
    );

    *fixture.transport.workspace_failure.lock().unwrap() = None;
    fixture.engine.refresh(201, || true).unwrap();
    assert!(fixture.engine.status == AuthStatus::SignedOut);
    assert!(fixture.engine.session().is_none());
    fixture.restart();
    fixture.engine.refresh(202, || true).unwrap();
    assert!(fixture.engine.status == AuthStatus::SignedOut);
    assert!(fixture.engine.session().is_none());
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
}
