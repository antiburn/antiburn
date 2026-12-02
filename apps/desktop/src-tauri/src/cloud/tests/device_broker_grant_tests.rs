use super::*;
use crate::cloud::{
    auth::{
        AccountSession, CAPTURE_AND_SESSION_SCOPE, CAPTURE_SCOPE,
        CAPTURE_SESSION_AND_MEMBERS_SCOPE, CAPTURE_SESSION_AND_TEAM_JOIN_SCOPE, Config,
        EligibleWorkspace, TokenRequest, Tokens,
    },
    engine::Access,
    state::{Cleanup, Phase, StateStore},
    tests::{MemoryVault, session},
};
use std::sync::Arc;

/// The exact explicit CLI scope requested from the token endpoint.
const CLI_SCOPE: &str = "sessions:list sessions:read";

struct NoRequests;

impl crate::cloud::auth::Transport for NoRequests {
    fn exchange(&self, _: &Config, _: &TokenRequest<'_>) -> Result<Tokens, Failure> {
        panic!("a cached, unexpired token does not need to rotate")
    }

    fn session(&self, _: &Config, _: &str) -> Result<AccountSession, Failure> {
        panic!("a cached, unexpired token does not need to rotate")
    }

    fn workspaces(&self, _: &Config, _: &str) -> Result<Vec<EligibleWorkspace>, Failure> {
        panic!("the broker uses the verified Personal workspace without another request")
    }

    fn revoke(&self, _: &Config, _: &str) -> Result<(), Failure> {
        panic!("a broker request does not revoke a grant")
    }
}

fn engine(directory: &std::path::Path, scope: &str) -> Engine {
    let mut session = session();
    session.scope = scope.into();
    let config = Config::parse(&session.iss, &session.resource).unwrap();
    let state = StateStore::new(directory);
    let record = state
        .lock()
        .unwrap()
        .replace(Phase::Active, Cleanup::None)
        .unwrap();
    let mut engine = Engine::new(
        Some(config),
        Box::new(Arc::new(MemoryVault::default())),
        Box::new(NoRequests),
        state,
    )
    .with_clock(|| 1);
    engine.access = Some(Arc::new(Access {
        token: "synthetic-access".into(),
        expires_at: session.access_expires_at,
        epoch: record.epoch,
        session,
    }));
    engine
}

fn token_response(scope: &str, token: &str) -> String {
    serde_json::json!({ "access_token": token, "scope": scope }).to_string()
}

#[test]
#[cfg(debug_assertions)]
fn returns_only_the_derived_token_for_old_and_expanded_grants() {
    use crate::cloud::http_tests::server;
    // Old grant has no `members:read`; expanded grant adds it. The CLI request
    // and response are identical: no extra scope is forwarded and no upgrade.
    for scope in [
        CAPTURE_AND_SESSION_SCOPE,
        CAPTURE_SESSION_AND_TEAM_JOIN_SCOPE,
        CAPTURE_SESSION_AND_MEMBERS_SCOPE,
    ] {
        let token = "x".repeat(180);
        let response = token_response(CLI_SCOPE, &token);
        let (config, worker) = server(200, &response);
        let directory = tempfile::tempdir().unwrap();
        let mut engine = engine(directory.path(), scope);
        engine.config = Some(config);
        let (origin, bearer, personal) = engine
            .cli_device_session(ReadScope::Sessions, &|| true)
            .unwrap();
        assert_eq!(origin, "https://api.example");
        assert_eq!(bearer, token);
        assert_eq!(personal, "synthetic-personal");
        let request = worker.join().unwrap();
        assert_eq!(
            request.line,
            "POST /v1/devices/grants/current/token HTTP/1.1"
        );
        // Full device proof stays in Desktop; scope is explicit; no body secrets.
        assert_eq!(
            request.header("authorization"),
            Some("Bearer synthetic-access")
        );
        assert_eq!(request.header("cookie"), None);
        assert_eq!(request.header("origin"), None);
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
            serde_json::json!({ "scope": CLI_SCOPE })
        );
    }
}

#[test]
#[cfg(debug_assertions)]
fn echo_order_does_not_matter() {
    use crate::cloud::http_tests::server;
    // Response echo order is immaterial.
    let response = token_response("sessions:read sessions:list", "x".repeat(180).as_str());
    let (config, worker) = server(200, &response);
    let directory = tempfile::tempdir().unwrap();
    let mut engine = engine(directory.path(), CAPTURE_AND_SESSION_SCOPE);
    engine.config = Some(config);
    assert!(
        engine
            .cli_device_session(ReadScope::Sessions, &|| true)
            .is_ok()
    );
    let _ = worker.join().unwrap();
}

#[test]
#[cfg(debug_assertions)]
fn never_falls_back_to_device_proof_when_token_is_unavailable() {
    use crate::cloud::http_tests::server;
    for (status, reply, expected) in [
        (404, "{}", Failure::Unavailable),
        (401, "{}", Failure::ReauthRequired),
        // Legacy server: no `scope` echo -> failure.
        (200, r#"{"access_token":"x"}"#, Failure::InvalidResponse),
        // Extra echoed scope -> failure.
        (
            200,
            r#"{"access_token":"x","scope":"sessions:list sessions:read members:read"}"#,
            Failure::InvalidResponse,
        ),
        // Mismatched echo -> failure.
        (
            200,
            r#"{"access_token":"x","scope":"sessions:read"}"#,
            Failure::InvalidResponse,
        ),
        // Extra unknown echoed scope -> failure.
        (
            200,
            r#"{"access_token":"x","scope":"sessions:list sessions:read future:read"}"#,
            Failure::InvalidResponse,
        ),
        // Full device proof is never returned.
        (
            200,
            r#"{"access_token":"synthetic-access","scope":"sessions:list sessions:read"}"#,
            Failure::InvalidResponse,
        ),
        (
            200,
            r#"{"access_token":"","scope":"sessions:list sessions:read"}"#,
            Failure::InvalidResponse,
        ),
    ] {
        let (config, worker) = server(status, reply);
        let directory = tempfile::tempdir().unwrap();
        let mut engine = engine(directory.path(), CAPTURE_SESSION_AND_TEAM_JOIN_SCOPE);
        engine.config = Some(config);
        assert!(matches!(
            engine.cli_device_session(ReadScope::Sessions, &|| true),
            Err(error) if error == expected
        ));
        let request = worker.join().unwrap();
        assert_eq!(
            request.line,
            "POST /v1/devices/grants/current/token HTTP/1.1"
        );
        assert_eq!(
            request.header("authorization"),
            Some("Bearer synthetic-access")
        );
    }
}

#[test]
fn rejects_capture_only_grants_and_cancelled_reads() {
    for (scope, current, expected) in [
        (CAPTURE_SCOPE, true, Failure::Unavailable),
        (CAPTURE_AND_SESSION_SCOPE, false, Failure::Cancelled),
        (
            CAPTURE_SESSION_AND_TEAM_JOIN_SCOPE,
            false,
            Failure::Cancelled,
        ),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let mut engine = engine(directory.path(), scope);
        assert!(matches!(
            engine.cli_device_session(ReadScope::Sessions, &|| current),
            Err(error) if error == expected
        ));
    }
}

#[test]
#[cfg(debug_assertions)]
fn member_lookup_requires_the_parent_action_and_mints_only_member_read() {
    let dir = tempfile::tempdir().unwrap();
    let mut sessions = engine(dir.path(), CAPTURE_AND_SESSION_SCOPE);
    assert!(matches!(
        sessions.cli_device_session(ReadScope::Members, &|| true),
        Err(Failure::Unavailable)
    ));
    let response = token_response("members:read", "synthetic-member-child");
    let (config, worker) = crate::cloud::http_tests::server(200, &response);
    let member_dir = tempfile::tempdir().unwrap();
    let mut member = engine(member_dir.path(), CAPTURE_SESSION_AND_MEMBERS_SCOPE);
    member.config = Some(config);
    assert_eq!(
        member
            .cli_device_session(ReadScope::Members, &|| true)
            .unwrap()
            .1,
        "synthetic-member-child"
    );
    let req = worker.join().unwrap();
    assert_eq!(req.line, "POST /v1/devices/grants/current/token HTTP/1.1");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&req.body).unwrap(),
        serde_json::json!({"scope":"members:read"})
    );
}
