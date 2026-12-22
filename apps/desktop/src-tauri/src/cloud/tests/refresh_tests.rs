use super::*;
use std::sync::Barrier;

#[test]
fn refresh_saves_the_successor_before_retrying_verification() {
    for (session_failure, workspace_failure) in [
        (Some(Failure::Offline), None),
        (None, Some(Failure::OfflineBeforeSend)),
        (Some(Failure::InvalidResponse), None),
        (None, Some(Failure::Rejected)),
        (None, Some(Failure::Unavailable)),
        (
            None,
            Some(Failure::Temporary {
                status: 503,
                retry_after: None,
            }),
        ),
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
fn unsent_refresh_backoff_reaches_five_minutes_and_keeps_its_count_on_restart() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    fixture
        .transport
        .fail_before_send
        .store(true, Ordering::Release);
    let mut now = 200;
    for ceiling in [1, 2, 4, 8, 16, 30, 60, 120, 240, 300, 300] {
        assert_eq!(fixture.engine.refresh(now, || true), Err(Failure::Offline));
        let schedule: serde_json::Value = serde_json::from_slice(
            &std::fs::read(fixture.directory.path().join("cloud/auth/retry.json")).unwrap(),
        )
        .unwrap();
        let deadline = schedule["at"].as_i64().unwrap();
        assert!((ceiling / 2 + 1..=ceiling).contains(&(deadline - now)));
        fixture.restart();
        fixture
            .transport
            .fail_before_send
            .store(false, Ordering::Release);
        assert_eq!(
            fixture.engine.refresh(deadline - 1, || true),
            Err(Failure::Offline)
        );
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 1);
        fixture
            .transport
            .fail_before_send
            .store(true, Ordering::Release);
        now = deadline;
    }
}

#[test]
fn explicit_retry_cannot_repeat_until_verification_succeeds() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    *fixture.transport.session_failure.lock().unwrap() = Some(Failure::Offline);
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
    assert_eq!(
        fixture.engine.retry_refresh(200, || true),
        Err(Failure::Offline)
    );
    *fixture.transport.session_failure.lock().unwrap() = None;
    assert_eq!(
        fixture.engine.retry_refresh(200, || true),
        Err(Failure::Offline)
    );
    fixture.engine.refresh(202, || true).unwrap();
    assert_eq!(fixture.transport.session_bearers.lock().unwrap().len(), 4);
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
}

#[test]
fn server_delay_starts_at_completion_and_survives_manual_checks_and_restart() {
    for restart in [false, true] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let clock = Arc::new(std::sync::atomic::AtomicI64::new(200));
        let completion = clock.clone();
        fixture.transport = Arc::new(FakeTransport {
            calls: AtomicU64::new(1),
            on_session: Some(Arc::new(move || {
                completion.store(210, Ordering::Release);
            })),
            session_failure: Mutex::new(Some(Failure::Temporary {
                status: 429,
                retry_after: Some(600),
            })),
            ..FakeTransport::default()
        });
        fixture.engine.transport = Arc::new(fixture.transport.clone());
        fixture.engine = fixture
            .engine
            .with_clock(move || clock.load(Ordering::Acquire));
        assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
        let stored =
            std::fs::read_to_string(fixture.directory.path().join("cloud/auth/retry.json"))
                .unwrap();
        assert!(!stored.contains("synthetic"));
        *fixture.transport.session_failure.lock().unwrap() = None;
        if restart {
            fixture.restart();
        }
        for now in [199, 211, 510, 809] {
            assert_eq!(
                fixture.engine.retry_refresh(now, || true),
                Err(Failure::Offline)
            );
            assert!(fixture.engine.session().is_none());
        }
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
        fixture.engine.refresh(810, || true).unwrap();
        assert_eq!(
            *fixture.transport.seen.lock().unwrap(),
            ["synthetic-refresh-0", "synthetic-refresh-1"]
        );
        assert!(fixture.engine.session().is_some());
    }
}

#[test]
fn workspace_read_retries_one_current_401_then_waits_on_a_second_rejection() {
    for repeated in [false, true] {
        let mut fixture = Fixture::new();
        fixture.transport = Arc::new(FakeTransport {
            workspace_401_calls: if repeated { vec![2, 4] } else { vec![2] },
            ..FakeTransport::default()
        });
        fixture.restart();
        fixture.sign_in();
        let binding = DestinationBinding {
            account_id: session().user.id,
            destination_id: session().workspace.id,
        };
        let result = fixture
            .engine
            .eligible_workspaces(&binding, &|| true, &|| true);
        if repeated {
            assert_eq!(result, Err(Failure::Offline));
            assert_eq!(fixture.engine.refresh(100, || true), Err(Failure::Offline));
            assert!(fixture.engine.session().is_none());
        } else {
            assert_eq!(result.unwrap()[0].workspace.id, binding.destination_id);
            assert!(fixture.engine.session().is_some());
        }
        assert_eq!(fixture.transport.workspace_bearers.lock().unwrap().len(), 4);
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
        assert!(fixture.transport.revoked.lock().unwrap().is_empty());
    }
}

#[test]
fn concurrent_rejections_of_one_bearer_rotate_once() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let engine = Mutex::new(fixture.engine);
    let start = Barrier::new(4);
    std::thread::scope(|scope| {
        for _ in 0..4 {
            scope.spawn(|| {
                start.wait();
                let mut engine = engine.lock().unwrap();
                engine.reject_bearer(0, "synthetic-access-0");
                engine.refresh(102, || true).unwrap();
                assert!(engine.session().is_some());
            });
        }
    });
    assert_eq!(
        *fixture.transport.seen.lock().unwrap(),
        ["code", "synthetic-refresh-0"]
    );
}

#[test]
fn successful_team_lookup_does_not_reset_capture_rejection_backoff() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let mut team = session().workspace;
    team.id = "synthetic-team".into();
    team.kind = WorkspaceKind::Team;
    *fixture.transport.returned_workspaces.lock().unwrap() = Some(vec![session().workspace, team]);
    let binding = DestinationBinding {
        account_id: session().user.id,
        destination_id: session().workspace.id,
    };
    fixture.engine.reject_bearer(0, "synthetic-access-0");
    let workspaces = fixture
        .engine
        .eligible_workspaces(&binding, &|| true, &|| true)
        .unwrap();
    assert_eq!(workspaces[1].workspace.kind, WorkspaceKind::Team);
    fixture.engine.reject_bearer(0, "synthetic-access-1");
    assert_eq!(fixture.engine.refresh(100, || true), Err(Failure::Offline));
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
    fixture.engine.refresh(102, || true).unwrap();
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 3);
}

#[test]
fn concurrent_workspace_throttles_keep_the_longer_deadline_in_either_order() {
    for (first, late) in [(60, 600), (600, 60)] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let (started, waiting) = std::sync::mpsc::channel();
        let (release, resume) = std::sync::mpsc::channel();
        let pause = Mutex::new(Some(resume));
        fixture.transport = Arc::new(FakeTransport {
            calls: AtomicU64::new(1),
            on_workspaces: Some(Arc::new(move || {
                let receiver = pause.lock().unwrap().take();
                if let Some(receiver) = receiver {
                    started.send(()).unwrap();
                    receiver
                        .recv_timeout(std::time::Duration::from_secs(5))
                        .unwrap();
                }
            })),
            workspace_failure: Mutex::new(Some(Failure::Temporary {
                status: 429,
                retry_after: Some(late),
            })),
            ..FakeTransport::default()
        });
        fixture.engine.transport = Arc::new(fixture.transport.clone());
        let engine = Mutex::new(fixture.engine);
        let binding = DestinationBinding {
            account_id: session().user.id,
            destination_id: session().workspace.id,
        };
        std::thread::scope(|scope| {
            let read =
                || SharedEngine::new(&engine, 0).eligible_workspaces(&binding, &|| true, &|| true);
            let slow = scope.spawn(read);
            waiting
                .recv_timeout(std::time::Duration::from_secs(5))
                .unwrap();
            *fixture.transport.workspace_failure.lock().unwrap() = Some(Failure::Temporary {
                status: 503,
                retry_after: Some(first),
            });
            assert_eq!(read(), Err(Failure::Offline));
            release.send(()).unwrap();
            assert_eq!(slow.join().unwrap(), Err(Failure::Offline));
        });
        *fixture.transport.workspace_failure.lock().unwrap() = None;
        let mut engine = engine.into_inner().unwrap();
        assert_eq!(engine.retry_refresh(699, || true), Err(Failure::Offline));
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 1);
        engine.refresh(700, || true).unwrap();
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 2);
    }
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

#[cfg(debug_assertions)]
#[test]
fn auth_warnings_contain_only_bounded_diagnostics() {
    #[derive(Clone, Default)]
    struct Capture(Arc<Mutex<Vec<String>>>);
    impl tracing::Subscriber for Capture {
        fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
            true
        }
        fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
            tracing::span::Id::from_u64(1)
        }
        fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
        fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
        fn event(&self, event: &tracing::Event<'_>) {
            struct Fields(String);
            impl tracing::field::Visit for Fields {
                fn record_debug(
                    &mut self,
                    field: &tracing::field::Field,
                    value: &dyn std::fmt::Debug,
                ) {
                    use std::fmt::Write;
                    write!(&mut self.0, " {}={value:?}", field.name()).unwrap();
                }
            }
            let mut fields = Fields(String::new());
            event.record(&mut fields);
            self.0.lock().unwrap().push(fields.0);
        }
        fn enter(&self, _: &tracing::span::Id) {}
        fn exit(&self, _: &tracing::span::Id) {}
    }
    let captured = Capture::default();
    let single = |message: &str| {
        let events = captured.0.lock().unwrap();
        let found: Vec<_> = events
            .iter()
            .filter(|event| event.contains(message))
            .cloned()
            .collect();
        assert_eq!(found.len(), 1, "{message}: {events:?}");
        found[0].clone()
    };
    for (reply, message, detail) in [
        (
            None,
            "Cloud refresh result is unknown",
            "cause=\"transport\"",
        ),
        (
            Some((503, "private-response-sentinel")),
            "Cloud refresh result is unknown",
            "http_status=503",
        ),
        (
            Some((404, "private-response-sentinel")),
            "Cloud refresh result is unknown",
            "http_status=404",
        ),
        (
            Some((429, "private-response-sentinel")),
            "Cloud refresh result is unknown",
            "http_status=429",
        ),
        (
            Some((400, "private-response-sentinel")),
            "Cloud refresh requires sign-in",
            "http_status=400",
        ),
        (
            Some((401, "private-response-sentinel")),
            "Cloud refresh requires sign-in",
            "http_status=401",
        ),
        (
            Some((200, "private-response-sentinel")),
            "Cloud refresh requires sign-in",
            "failure=InvalidResponse",
        ),
    ] {
        captured.0.lock().unwrap().clear();
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let saved = fixture.engine.config.clone();
        let (config, worker) = super::super::http_tests::server_with_reply(reply);
        fixture.engine.config.as_mut().unwrap().token = config.token;
        fixture.engine.transport = Arc::new(auth::HttpTransport);
        let rejected = message == "Cloud refresh requires sign-in";
        let expected = if rejected {
            Failure::ReauthRequired
        } else {
            Failure::Offline
        };
        tracing::subscriber::with_default(captured.clone(), || {
            assert_eq!(fixture.engine.refresh(200, || true), Err(expected));
        });
        let request = worker.join().unwrap();
        assert!(String::from_utf8_lossy(&request.body).contains("synthetic-refresh-0"));
        let warning = single(message);
        for field in [detail, "elapsed_ms=", "stage=\"token_exchange\""] {
            assert!(warning.contains(field), "{warning}");
        }

        // A lost reply or an outage recovers with the same proof.
        fixture.engine.config = saved;
        fixture.engine.transport = Arc::new(fixture.transport.clone());
        fixture.engine.refresh(201, || true).unwrap();
        if rejected {
            assert!(fixture.engine.status == AuthStatus::ReauthRequired);
            assert_eq!(*fixture.transport.seen.lock().unwrap(), ["code"]);
        } else {
            assert!(fixture.engine.status == AuthStatus::SignedIn);
            assert_eq!(
                *fixture.transport.seen.lock().unwrap(),
                ["code", "synthetic-refresh-0"]
            );
        }
        assert_no_private_data(&captured.0.lock().unwrap());
    }

    captured.0.lock().unwrap().clear();
    let mut fixture = Fixture::new();
    fixture.sign_in();
    fixture.vault.fail_read.store(true, Ordering::Release);
    tracing::subscriber::with_default(captured.clone(), || {
        assert!(matches!(
            fixture.engine.begin_access_update(200, 0, || true),
            Err(Failure::Offline)
        ));
    });
    let warning = single("Cloud sign-in could not start");
    assert!(warning.contains("stage=\"restore_grant\""), "{warning}");
    assert_no_private_data(&captured.0.lock().unwrap());

    captured.0.lock().unwrap().clear();
    let mut fixture = Fixture::new();
    fixture.vault.fail_read.store(true, Ordering::Release);
    tracing::subscriber::with_default(captured.clone(), || {
        assert!(matches!(
            fixture.engine.begin(100, 0),
            Err(Failure::CredentialFailed)
        ));
    });
    let warning = single("Cloud sign-in could not start");
    assert!(warning.contains("stage=\"read_credential\""), "{warning}");
    assert!(warning.contains("failure=CredentialFailed"), "{warning}");
    assert_no_private_data(&captured.0.lock().unwrap());
}

#[cfg(debug_assertions)]
fn assert_no_private_data(events: &[String]) {
    for forbidden in [
        "private-response-sentinel",
        "synthetic-refresh",
        "synthetic-access",
        "api.example",
        "127.0.0.1",
        "grant-synthetic",
        "account-synthetic",
    ] {
        assert!(!events.iter().any(|event| event.contains(forbidden)));
    }
}

#[test]
fn processed_refresh_recovers_from_a_lost_reply_without_sign_in() {
    // The first retry is one second later. The second is hours later, because a
    // computer can sleep for that time. Desktop must send the saved pair in both.
    for retry_at in [201, 9_000] {
        for restart in [false, true] {
            let mut fixture = Fixture::new();
            fixture.sign_in();
            let mut authority = session();
            authority.access_expires_at = authority.expires_at;
            *fixture.transport.returned_session.lock().unwrap() = Some(authority);
            fixture.engine = fixture.engine.with_refresh_tokens(auth::random);
            fixture.transport.lose_reply.store(true, Ordering::Release);
            assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
            let pending = fixture.vault.read().unwrap().unwrap();
            let next = pending.next_refresh_token.unwrap();
            assert_eq!(pending.refresh_token, "synthetic-refresh-0");
            assert_eq!(
                fixture.transport.spent.lock().unwrap()["synthetic-refresh-0"],
                next
            );

            if restart {
                fixture.restart();
            }
            // A new successor would fail, because the fake accepts only the same pair.
            fixture.engine = fixture.engine.with_refresh_tokens(auth::random);
            fixture.engine.refresh(retry_at, || true).unwrap();
            assert!(fixture.engine.status == AuthStatus::SignedIn);
            let saved = fixture.vault.read().unwrap().unwrap();
            assert_eq!(saved.refresh_token, next);
            assert!(saved.next_refresh_token.is_none());
            assert_eq!(saved.epoch, pending.epoch);
            assert!(fixture.transport.revoked.lock().unwrap().is_empty());

            fixture.engine.refresh(retry_at + 60, || true).unwrap();
            assert_eq!(
                *fixture.transport.seen.lock().unwrap(),
                ["code", "synthetic-refresh-0", "synthetic-refresh-0", &next]
            );
        }
    }
}

#[test]
fn refresh_sends_nothing_until_the_successor_is_saved() {
    for restart in [false, true] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        fixture.vault.fail_write.store(true, Ordering::Release);
        assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
        assert!(fixture.engine.status == AuthStatus::Offline);
        assert!(fixture.engine.reconnecting());
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 1);

        fixture.vault.fail_write.store(false, Ordering::Release);
        if restart {
            fixture.restart();
        }
        fixture.engine.refresh(201, || true).unwrap();
        assert!(fixture.engine.status == AuthStatus::SignedIn);
        assert_eq!(
            *fixture.transport.seen.lock().unwrap(),
            ["code", "synthetic-refresh-0"]
        );
    }
}

#[test]
fn refresh_repeats_the_pair_when_the_rotated_credential_cannot_be_saved() {
    for restart in [false, true] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let vault = fixture.vault.clone();
        fixture.transport = Arc::new(FakeTransport {
            calls: AtomicU64::new(1),
            on_exchange: Some(Arc::new(move || {
                vault.fail_write.store(true, Ordering::Release);
            })),
            ..FakeTransport::default()
        });
        fixture.engine.transport = Arc::new(fixture.transport.clone());
        assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
        assert!(fixture.engine.session().is_none());
        assert!(fixture.engine.reconnecting());
        assert!(fixture.transport.session_bearers.lock().unwrap().is_empty());
        fixture.engine.wait_remote_logout();
        assert!(fixture.transport.revoked.lock().unwrap().is_empty());

        fixture.vault.fail_write.store(false, Ordering::Release);
        let working = Arc::new(FakeTransport {
            calls: AtomicU64::new(2),
            spent: Mutex::new(fixture.transport.spent.lock().unwrap().clone()),
            ..FakeTransport::default()
        });
        fixture.transport = working;
        if restart {
            fixture.restart();
        } else {
            fixture.engine.transport = Arc::new(fixture.transport.clone());
        }
        fixture.engine.refresh(201, || true).unwrap();
        assert!(fixture.engine.status == AuthStatus::SignedIn);
        assert_eq!(
            *fixture.transport.seen.lock().unwrap(),
            ["synthetic-refresh-0"]
        );
        let saved = fixture.vault.read().unwrap().unwrap();
        assert_eq!(saved.refresh_token, "synthetic-refresh-1");
        assert!(saved.next_refresh_token.is_none());
    }
}

#[test]
fn refresh_closes_the_grant_when_the_reply_has_a_different_successor() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    *fixture.transport.other_successor.lock().unwrap() = Some("synthetic-other".into());
    assert_eq!(
        fixture.engine.refresh(200, || true),
        Err(Failure::ReauthRequired)
    );
    fixture.engine.wait_remote_logout();
    assert!(fixture.vault.read().unwrap().is_none());
    assert_eq!(
        *fixture.transport.revoked.lock().unwrap(),
        ["synthetic-refresh-0", "synthetic-other"]
    );
}

#[test]
fn cancelled_refresh_cannot_resume_when_the_successor_is_not_saved() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let current = Arc::new(AtomicBool::new(true));
    let cancel = current.clone();
    fixture.engine = fixture.engine.with_refresh_tokens(move || {
        cancel.store(false, Ordering::Release);
        Err(Failure::Unavailable)
    });
    assert_eq!(
        fixture
            .engine
            .refresh(200, || current.load(Ordering::Acquire)),
        Err(Failure::Cancelled)
    );
    fixture.restart();
    fixture.engine.refresh(1_000, || true).unwrap();
    assert!(fixture.engine.status == AuthStatus::ReauthRequired);
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 1);
}

#[test]
fn sign_out_during_a_pending_refresh_revokes_with_the_saved_proof() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    fixture.transport.lose_reply.store(true, Ordering::Release);
    assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
    let pending = fixture.vault.read().unwrap().unwrap();
    assert!(pending.next_refresh_token.is_some());
    let logout = fixture.engine.sign_out().unwrap().unwrap();
    assert!(fixture.vault.read().unwrap().is_none());
    fixture.engine.revoke_in_background(logout);
    fixture.engine.wait_remote_logout();
    // The service accepts spent proof to revoke its own grant.
    assert_eq!(
        *fixture.transport.revoked.lock().unwrap(),
        ["synthetic-refresh-0"]
    );
}

#[test]
fn pending_successor_stays_with_its_own_grant_and_out_of_settled_records() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let mut saved = fixture.vault.read().unwrap().unwrap();
    // An older app version can read a settled record because the field is absent.
    let settled = serde_json::to_value(&saved).unwrap();
    assert!(settled.get("next_refresh_token").is_none());

    saved.next_refresh_token = Some("synthetic-next".into());
    let other = auth::ReplacementCredential {
        epoch: "synthetic-other-epoch".into(),
        refresh_token: "synthetic-other-proof".into(),
        session: saved.session.clone(),
    };
    saved.replacement = Some(other);
    let same = saved.clone().for_epoch(&saved.epoch).unwrap();
    assert_eq!(same.next_refresh_token.as_deref(), Some("synthetic-next"));
    let swapped = saved.for_epoch("synthetic-other-epoch").unwrap();
    assert_eq!(swapped.refresh_token, "synthetic-other-proof");
    assert!(swapped.next_refresh_token.is_none());
}

#[test]
fn refresh_recovers_when_a_completed_credential_write_reports_a_failure() {
    // Write 1 saves the pair. Write 2 saves the rotated proof.
    for (write, sent) in [
        (1, &["code", "synthetic-refresh-0"][..]),
        (
            2,
            &["code", "synthetic-refresh-0", "synthetic-refresh-1"][..],
        ),
    ] {
        for restart in [false, true] {
            let mut fixture = Fixture::new();
            fixture.sign_in();
            fixture
                .vault
                .fail_after_write
                .store(write, Ordering::Release);
            assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
            assert!(fixture.engine.reconnecting());
            assert!(fixture.engine.session().is_none());

            if restart {
                fixture.restart();
            }
            fixture.engine.refresh(201, || true).unwrap();
            assert!(fixture.engine.status == AuthStatus::SignedIn);
            assert_eq!(*fixture.transport.seen.lock().unwrap(), sent);
            let saved = fixture.vault.read().unwrap().unwrap();
            assert_eq!(saved.refresh_token, format!("synthetic-refresh-{write}"));
            assert!(saved.next_refresh_token.is_none());
            fixture.engine.wait_remote_logout();
            assert!(fixture.transport.revoked.lock().unwrap().is_empty());
        }
    }
}

#[test]
fn cancellation_while_saving_the_rotated_proof_closes_the_grant() {
    for write_fails in [false, true] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let current = Arc::new(AtomicBool::new(true));
        let cancel = current.clone();
        let writes = AtomicU64::new(0);
        let saved = fixture.vault.value.lock().unwrap().clone();
        fixture.vault = Arc::new(MemoryVault {
            value: Mutex::new(saved),
            fail_after_write: AtomicU64::new(if write_fails { 2 } else { 0 }),
            on_credential_write: Some(Arc::new(move || {
                if writes.fetch_add(1, Ordering::AcqRel) == 1 {
                    cancel.store(false, Ordering::Release);
                }
            })),
            ..MemoryVault::default()
        });
        fixture.restart();
        assert_eq!(
            fixture
                .engine
                .refresh(200, || current.load(Ordering::Acquire)),
            Err(Failure::Cancelled)
        );
        fixture.engine.wait_remote_logout();
        assert!(fixture.vault.read().unwrap().is_none());
        assert!(fixture.engine.session().is_none());
        assert_eq!(
            *fixture.transport.revoked.lock().unwrap(),
            ["synthetic-refresh-0", "synthetic-refresh-1"]
        );
        let calls = fixture.transport.calls.load(Ordering::Acquire);
        fixture.restart();
        let _ = fixture.engine.refresh(1_000, || true);
        assert!(fixture.engine.session().is_none());
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), calls);
    }
}

#[test]
fn access_update_during_a_pending_refresh_keeps_each_successor_with_its_grant() {
    for accepted in [false, true] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        fixture.engine = fixture.engine.with_refresh_tokens(auth::random);
        let attempt = begin_session_access_update(&mut fixture);
        fixture.transport.lose_reply.store(true, Ordering::Release);
        assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
        let pending = fixture.vault.read().unwrap().unwrap();
        assert!(pending.next_refresh_token.is_some());

        let account = if accepted {
            "synthetic-user"
        } else {
            "other-account"
        };
        offer_session_access_update(&fixture, account);
        let updated = fixture.engine.callback(
            &attempt,
            auth::Callback::Code("synthetic-replacement".into()),
            201,
            || true,
        );
        assert_eq!(updated.is_ok(), accepted);
        if !accepted {
            *fixture.transport.token_grant.lock().unwrap() = None;
            *fixture.transport.token_scope.lock().unwrap() = None;
            *fixture.transport.returned_session.lock().unwrap() = None;
        }
        // An older app version can read the record after the update commits.
        let committed = fixture.vault.read().unwrap().unwrap();
        assert_eq!(committed.next_refresh_token.is_none(), accepted);
        fixture.engine.wait_remote_logout();
        let revoked = fixture.transport.revoked.lock().unwrap().clone();
        let old_proof = pending.refresh_token.clone();
        assert_eq!(revoked.contains(&old_proof), accepted);

        // The fake rejects a spent proof with any other successor.
        fixture.restart();
        fixture.engine = fixture.engine.with_refresh_tokens(auth::random);
        fixture.engine.refresh(300, || true).unwrap();
        assert!(fixture.engine.status == AuthStatus::SignedIn);
        let grant = &fixture.engine.session().unwrap().grant_id;
        let saved = fixture.vault.read().unwrap().unwrap();
        assert_eq!(&saved.session.grant_id, grant);
        assert!(saved.next_refresh_token.is_none());
        if accepted {
            assert_eq!(grant, "replacement-grant");
            assert_ne!(Some(saved.refresh_token), pending.next_refresh_token);
        } else {
            assert_eq!(grant, "synthetic-grant");
            assert_eq!(Some(saved.refresh_token), pending.next_refresh_token);
        }
    }
}

#[test]
fn rejected_refresh_removes_the_pending_successor_and_keeps_the_grant_closed() {
    for clear_fails in [false, true] {
        let mut fixture = Fixture::new();
        fixture.sign_in();
        let vault = fixture.vault.clone();
        fixture.transport = Arc::new(FakeTransport {
            calls: AtomicU64::new(1),
            exchange_failure: Mutex::new(Some(Failure::Rejected)),
            // The pair is saved. Only the removal of the successor can fail.
            on_exchange: Some(Arc::new(move || {
                vault.fail_write.store(clear_fails, Ordering::Release);
            })),
            ..FakeTransport::default()
        });
        fixture.engine.transport = Arc::new(fixture.transport.clone());
        assert_eq!(
            fixture.engine.refresh(200, || true),
            Err(Failure::ReauthRequired)
        );
        // An older app version can read the record only without the field.
        let saved = fixture.vault.read().unwrap().unwrap();
        assert_eq!(saved.next_refresh_token.is_some(), clear_fails);
        assert_eq!(saved.refresh_token, "synthetic-refresh-0");

        let calls = fixture.transport.calls.load(Ordering::Acquire);
        fixture.restart();
        fixture.engine.refresh(1_000, || true).unwrap();
        assert!(fixture.engine.status == AuthStatus::ReauthRequired);
        assert_eq!(fixture.transport.calls.load(Ordering::Acquire), calls);
    }
}

#[test]
fn sign_out_rewrites_a_record_that_waits_for_revocation_only_to_remove_a_successor() {
    for refresh_pending in [false, true] {
        let mut fixture = Fixture::new();
        let writes = Arc::new(AtomicU64::new(0));
        let count = writes.clone();
        fixture.vault = Arc::new(MemoryVault {
            on_credential_write: Some(Arc::new(move || {
                count.fetch_add(1, Ordering::AcqRel);
            })),
            ..MemoryVault::default()
        });
        fixture.restart();
        fixture.sign_in();
        let attempt = begin_session_access_update(&mut fixture);
        offer_session_access_update(&fixture, "synthetic-user");
        fixture.transport.fail_revoke.store(true, Ordering::Release);
        return_session_access_update(&mut fixture, &attempt).unwrap();
        fixture.engine.wait_remote_logout();
        if refresh_pending {
            fixture.transport.lose_reply.store(true, Ordering::Release);
            assert_eq!(fixture.engine.refresh(200, || true), Err(Failure::Offline));
        }
        let before = fixture.vault.read().unwrap().unwrap();
        assert_eq!(before.next_refresh_token.is_some(), refresh_pending);

        // Hold the logout worker, so the record stays in the vault.
        fixture.engine.wait_remote_logout();
        let permit = fixture.engine.pause_remote_logout();
        let written = writes.load(Ordering::Acquire);
        fixture.engine.sign_out().unwrap();
        let kept = fixture.vault.read().unwrap().unwrap();
        assert!(kept.replacement.is_some());
        assert!(kept.next_refresh_token.is_none());
        assert_eq!(
            writes.load(Ordering::Acquire) - written,
            u64::from(refresh_pending)
        );
        drop(permit);
    }
}

#[test]
fn cancellation_while_saving_the_successor_removes_it() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let current = Arc::new(AtomicBool::new(true));
    let cancel = current.clone();
    let writes = AtomicU64::new(0);
    let saved = fixture.vault.value.lock().unwrap().clone();
    // The first write takes effect, reports a failure and overlaps cancellation.
    fixture.vault = Arc::new(MemoryVault {
        value: Mutex::new(saved),
        fail_after_write: AtomicU64::new(1),
        on_credential_write: Some(Arc::new(move || {
            if writes.fetch_add(1, Ordering::AcqRel) == 0 {
                cancel.store(false, Ordering::Release);
            }
        })),
        ..MemoryVault::default()
    });
    fixture.restart();
    assert_eq!(
        fixture
            .engine
            .refresh(200, || current.load(Ordering::Acquire)),
        Err(Failure::Cancelled)
    );
    let saved = fixture.vault.read().unwrap().unwrap();
    assert!(saved.next_refresh_token.is_none());
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 1);
}
