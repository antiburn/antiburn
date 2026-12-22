use super::*;
use crate::cloud::{http_tests, upload};
use antiburn_cloud_capture::{CHUNK_BYTES, MAX_EXPANDED_BYTES, METADATA_BYTES, TransportError};
use serde_json::{Value, json};
use std::{net::TcpListener, path::Path};

const ACCOUNT: &str = "synthetic-user";
const PERSONAL: &str = "00000000-0000-0000-0000-000000000001";

fn connected(directory: &Path, origin: &str) -> Engine {
    connected_with_token(directory, origin, "synthetic-api-access")
}

/// Use the capture fixture's bearer with a separate loopback workspace listener.
pub(in crate::cloud) fn upload_engine(
    directory: &Path,
    origin: &str,
    listener: std::net::SocketAddr,
) -> Engine {
    assert!(listener.ip().is_loopback());
    let mut engine = connected_with_token(directory, origin, "synthetic-access");
    engine.config.as_mut().unwrap().workspaces =
        url::Url::parse(&format!("http://{listener}/v1/captures/destinations")).unwrap();
    engine
}

fn connected_with_token(directory: &Path, origin: &str, token: &str) -> Engine {
    let config = Config::parse(origin, origin).unwrap();
    let mut session = super::super::tests::session();
    session.resource = origin.into();
    session.iss = origin.into();
    session.workspace.id = PERSONAL.into();
    let mut engine = Engine::new(
        Some(config),
        Box::new(Arc::new(super::super::tests::MemoryVault::default())),
        Box::new(auth::HttpTransport),
        StateStore::new(directory),
    )
    .with_clock(|| 100);
    let record = engine.state.lock().unwrap().replace(Phase::Active).unwrap();
    engine.access = Some(Arc::new(Access {
        token: token.into(),
        expires_at: 900,
        epoch: record.epoch,
        session,
    }));
    engine.status = AuthStatus::SignedIn;
    engine
}

fn capability_body(maximum: u64, formats: &[&str]) -> Value {
    json!({
        "enabled": true,
        "max_expanded_bytes": maximum,
        "chunk_expanded_bytes": CHUNK_BYTES,
        "source_formats": formats,
        "future_capabilities": {"version": 2},
    })
}

#[test]
fn cloud_capabilities_reuses_the_workspace_bearer_inside_the_refresh_window() {
    let body = capability_body(256 * 1024 * 1024, &["ClaudeJsonl", "OpenCodeSqliteV2"]);
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let destinations = json!({"workspaces": [
            {"workspace_id": PERSONAL, "name": "Personal", "type": "personal", "membership_generation": null}
        ]});
        let workspace = http_tests::serve_one(&listener, Some((200, destinations.to_string())));
        assert_eq!(workspace.line, "GET /v1/captures/destinations HTTP/1.1");
        assert_eq!(
            workspace.header("authorization"),
            Some("Bearer synthetic-api-access")
        );
        http_tests::serve_one(&listener, Some((200, body.to_string())))
    });
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let (_, revision) = engine
        .eligible_workspaces_with_revision(
            &crate::cloud::DestinationBinding {
                account_id: ACCOUNT.into(),
                destination_id: PERSONAL.into(),
            },
            &|| true,
            &|| true,
        )
        .unwrap();
    engine = engine.with_clock(|| 880);
    assert_eq!(
        upload::capabilities(
            &mut engine,
            ACCOUNT,
            (PERSONAL, None),
            &|| true,
            &|| true,
            Some(revision + 1)
        ),
        Err(upload::Failure::Unauthorized)
    );
    upload::capabilities(
        &mut engine,
        ACCOUNT,
        (PERSONAL, None),
        &|| true,
        &|| true,
        Some(revision),
    )
    .unwrap();
    let request = worker.join().unwrap();
    assert_eq!(request.line, "GET /v1/captures/capabilities HTTP/1.1");
    assert_eq!(
        request.header("authorization"),
        Some("Bearer synthetic-api-access")
    );
    assert!(request.header("cookie").is_none());
    assert!(request.header("origin").is_none());
    assert!(request.header("content-type").is_none());
    assert!(request.body.is_empty());

    engine = engine.with_clock(|| 900);
    assert_eq!(
        upload::capabilities(
            &mut engine,
            ACCOUNT,
            (PERSONAL, None),
            &|| true,
            &|| true,
            Some(revision)
        ),
        Err(upload::Failure::Unauthorized)
    );
}

#[test]
fn cloud_capabilities_validate_exact_formats_and_protocol_bounds() {
    for format in [
        "ClaudeJsonl",
        "OpenCodeSqliteV2",
        "CodexJsonl",
        "PiJsonl",
        "CursorCliAgentJsonl",
        "CursorIdeComposer",
    ] {
        let body = capability_body(MAX_EXPANDED_BYTES, &[format, "future-format"]);
        serde_json::from_value::<upload::Capabilities>(body)
            .unwrap()
            .validate()
            .unwrap();
    }

    let valid = capability_body(MAX_EXPANDED_BYTES, &["ClaudeJsonl"]);
    for (field, invalid) in [
        ("enabled", json!(false)),
        ("max_expanded_bytes", json!(2 * METADATA_BYTES)),
        ("max_expanded_bytes", json!(MAX_EXPANDED_BYTES + 1)),
        ("chunk_expanded_bytes", json!(1)),
        ("source_formats", json!(["unknown"])),
        ("source_formats", json!(["ClaudeJsonl", "future", "future"])),
    ] {
        let mut body = valid.clone();
        body[field] = invalid;
        assert!(matches!(
            serde_json::from_value::<upload::Capabilities>(body)
                .unwrap()
                .validate(),
            Err(upload::Failure::Unavailable),
        ));
    }
    assert!(serde_json::from_value::<upload::Capabilities>(json!({})).is_err());
}

#[test]
fn cloud_capabilities_keep_denial_separate_from_account_loss() {
    for (status, expected) in [
        (401, upload::Failure::Unauthorized),
        (403, upload::Failure::RouteDenied),
        (404, upload::Failure::Unavailable),
        (429, upload::Failure::Backpressure),
        (503, upload::Failure::Offline),
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            http_tests::serve_one(&listener, Some((status, "untrusted response".into())))
        });
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let result = upload::capabilities(
            &mut engine,
            ACCOUNT,
            (PERSONAL, None),
            &|| true,
            &|| true,
            None,
        );
        assert_eq!(result, Err(expected));
        assert_eq!(engine.session().is_none(), status == 401);
        assert!(engine.state.lock().unwrap().read().unwrap().phase == Phase::Active);
        worker.join().unwrap();
    }
}

#[test]
fn cloud_capabilities_require_current_team_membership() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let team = "12345678-1234-1234-1234-123456789abc";
    let membership = "opaque-membership";
    let worker = std::thread::spawn(move || {
        let body = json!({"workspaces": [
            {"workspace_id": PERSONAL, "name": "Personal", "type": "personal", "membership_generation": null},
            {"workspace_id": team, "name": "Example Team", "type": "team", "membership_generation": membership}
        ]});
        for path in [
            "/v1/captures/destinations",
            "/v1/captures/destinations",
            "/v1/captures/capabilities",
        ] {
            let body = if path.ends_with("/capabilities") {
                capability_body(MAX_EXPANDED_BYTES, &["ClaudeJsonl"])
            } else {
                body.clone()
            };
            let request = http_tests::serve_one(&listener, Some((200, body.to_string())));
            assert_eq!(request.line, format!("GET {path} HTTP/1.1"));
        }
    });
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let stale = upload::capabilities(
        &mut engine,
        ACCOUNT,
        (team, Some("old-membership")),
        &|| true,
        &|| true,
        None,
    );
    assert_eq!(stale, Err(upload::Failure::Unauthorized));
    assert!(
        upload::capabilities(
            &mut engine,
            ACCOUNT,
            (team, Some(membership)),
            &|| true,
            &|| true,
            None,
        )
        .is_ok()
    );
    worker.join().unwrap();
}

#[test]
fn cloud_capabilities_reject_changed_authority_before_dispatch() {
    let directory = tempfile::tempdir().unwrap();
    let origin = "http://127.0.0.1:1";
    let mut engine = connected(directory.path(), origin);
    for (account, destination, bound_origin, account_current, current) in [
        (ACCOUNT, PERSONAL, origin, false, true),
        (ACCOUNT, PERSONAL, origin, true, false),
        ("another-account", PERSONAL, origin, true, true),
        (ACCOUNT, "another-workspace", origin, true, true),
        (ACCOUNT, PERSONAL, "http://127.0.0.1:2", true, true),
    ] {
        assert!(matches!(
            engine.capture_request(
                account,
                (destination, None),
                bound_origin,
                (&|| account_current, &|| current),
                None,
            ),
            Err(TransportError::Unauthorized)
        ));
    }
    assert!(engine.session().is_some());
    assert!(engine.state.lock().unwrap().read().unwrap().phase == Phase::Active);
}

#[test]
fn receipt_lookup_checks_new_credentials_after_same_account_sign_in() {
    use antiburn_cloud_sync::policy::{PolicyOwner, Workspace};
    use upload::lookup::{Failure, Item, Status, lookup};

    const TEAM: &str = "12345678-1234-1234-1234-123456789abc";
    const MEMBERSHIP: &str = "synthetic-membership";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let workspace = Workspace {
        owner: PolicyOwner {
            issuer: origin.clone(),
            resource: origin,
            account_id: ACCOUNT.into(),
        },
        id: TEAM.into(),
        membership_generation: Some(MEMBERSHIP.into()),
    };
    let items = [Item {
        source_id: "scope/session".into(),
        agent: "claude-code".into(),
        source_format: "ClaudeJsonl".into(),
        native_session_id: "session".into(),
        activity_sha256: "a".repeat(64),
        source_fingerprint: None,
    }];
    let server = std::thread::spawn(move || {
        let destinations = json!({"workspaces": [
            {"workspace_id": PERSONAL, "name":"Personal", "type":"personal", "membership_generation": null},
            {"workspace_id": TEAM, "name":"Team", "type":"team", "membership_generation": MEMBERSHIP}
        ]});
        let serve_destinations = |token: &str| {
            let request = http_tests::serve_one(&listener, Some((200, destinations.to_string())));
            assert_eq!(request.line, "GET /v1/captures/destinations HTTP/1.1");
            assert_eq!(request.header("authorization"), Some(token));
        };
        let response = json!({
            "version": 1, "account_id": ACCOUNT, "destination_id": TEAM,
            "membership_generation": MEMBERSHIP,
            "items": [{"source_id":"scope/session", "status":"accepted",
                "capture_id":"cap", "activity_sha256":"a".repeat(64),
                "source_fingerprint":"b".repeat(64)}]
        });
        for (token, capabilities) in [
            ("Bearer synthetic-api-access", true),
            ("Bearer synthetic-api-access", false),
            ("Bearer renewed", true),
            ("Bearer renewed", true),
        ] {
            if capabilities {
                serve_destinations(token);
                let caps = http_tests::serve_one(
                    &listener,
                    Some((200, json!({"lookup_version":1}).to_string())),
                );
                assert_eq!(caps.line, "GET /v1/captures/capabilities HTTP/1.1");
                assert_eq!(caps.header("authorization"), Some(token));
            }
            serve_destinations(token);
            let request = http_tests::serve_one(&listener, Some((200, response.to_string())));
            assert_eq!(request.line, "POST /v1/captures/lookup HTTP/1.1");
            assert_eq!(request.header("authorization"), Some(token));
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(
                body["items"][0]["activity_sha256"],
                response["items"][0]["activity_sha256"]
            );
            println!(
                "capabilities={capabilities} lookups=1 request_body_bytes={}",
                request.body.len()
            );
        }
    });
    let check = |engine: &mut Engine| {
        let matches = lookup(engine, &workspace, &items, &|| true, &|| true)
            .unwrap()
            .unwrap();
        assert_eq!(matches[0].status, Status::Accepted);
    };
    check(&mut engine);
    check(&mut engine);
    let access = Arc::get_mut(engine.access.as_mut().unwrap()).unwrap();
    access.session.grant_id = "renewed-grant".into();
    access.token = "renewed".into();
    check(&mut engine);
    engine.generation += 1;
    assert_eq!(
        lookup(&mut engine, &workspace, &items, &|| false, &|| true),
        Err(Failure::Unauthorized)
    );
    check(&mut engine);
    server.join().unwrap();
}

#[test]
fn receipt_lookup_detects_required_sign_in_before_dispatch_without_a_later_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let origin = "http://127.0.0.1:1";
    let engine = connected(directory.path(), origin);
    engine
        .state
        .lock()
        .unwrap()
        .replace(Phase::ReauthRequired)
        .unwrap();
    let generation = engine.generation;
    let engine = Mutex::new(engine);
    let mut worker = SharedEngine::new(&engine, generation).with_background_auth_notifications();
    let before = engine.lock().unwrap().status;

    assert!(matches!(
        worker.send_capture_request(
            ACCOUNT,
            (PERSONAL, None),
            origin,
            (&|| true, &|| true),
            upload::ApiRequest::LookupCapabilities(origin),
        ),
        Err(TransportError::Unauthorized)
    ));
    let engine = engine.lock().unwrap();
    assert!(engine.status == AuthStatus::ReauthRequired);
    assert!(background_auth_transition(before, engine.status));
    assert!(!engine.needs_refresh());
}

#[test]
fn background_auth_notifies_required_sign_in_and_recovered_access_once() {
    for (before, after, expected) in [
        (AuthStatus::SignedIn, AuthStatus::ReauthRequired, true),
        (AuthStatus::Offline, AuthStatus::ReauthRequired, true),
        (AuthStatus::ReauthRequired, AuthStatus::SignedIn, true),
        (AuthStatus::ReauthRequired, AuthStatus::SignedOut, true),
        (
            AuthStatus::ReauthRequired,
            AuthStatus::ReauthRequired,
            false,
        ),
        (AuthStatus::SignedIn, AuthStatus::Offline, false),
        (AuthStatus::SignedIn, AuthStatus::SignedOut, true),
        (AuthStatus::SignedIn, AuthStatus::CredentialFailed, true),
        (AuthStatus::SignedOut, AuthStatus::SignedOut, false),
        (
            AuthStatus::CredentialFailed,
            AuthStatus::CredentialFailed,
            false,
        ),
        (AuthStatus::Offline, AuthStatus::SignedIn, true),
        (AuthStatus::CredentialFailed, AuthStatus::SignedIn, true),
        (AuthStatus::SignedIn, AuthStatus::SignedIn, false),
        (AuthStatus::Offline, AuthStatus::Offline, false),
    ] {
        assert_eq!(background_auth_transition(before, after), expected);
    }
}
