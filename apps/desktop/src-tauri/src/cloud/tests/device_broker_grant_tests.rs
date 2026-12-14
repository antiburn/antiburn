use super::*;
#[cfg(debug_assertions)]
use crate::cloud::AuthStatus;
use crate::cloud::{
    auth::{
        AccountSession, CAPTURE_AND_SESSION_SCOPE, CAPTURE_SCOPE,
        CAPTURE_SESSION_AND_MEMBERS_SCOPE, CAPTURE_SESSION_AND_TEAM_JOIN_SCOPE, Config,
        EligibleWorkspace, TokenRequest, Tokens,
    },
    engine::Access,
    state::{Phase, StateStore},
    tests::{MemoryVault, session},
};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[cfg(debug_assertions)]
#[path = "device_broker_grant_integration_tests.rs"]
mod integration_tests;

#[cfg(debug_assertions)]
const CLI_SCOPE: &str = "sessions:list sessions:read";
#[cfg(debug_assertions)]
const AUTHOR_SCOPE: &str = "members:read sessions:list sessions:read";

#[derive(Default)]
struct NoRequests {
    revocation_attempted: AtomicBool,
}

impl crate::cloud::auth::Transport for Arc<NoRequests> {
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
        self.revocation_attempted.store(true, Ordering::Release);
        panic!("a broker request does not revoke a grant")
    }
}

impl Engine {
    /// Supply a cached synthetic grant to broker tests without sign-in or a keyring.
    pub(in crate::cloud) fn with_test_cli_grant(directory: &Path, scope: &str) -> Self {
        let mut session = session();
        session.scope = scope.into();
        let config = Config::parse(&session.iss, &session.resource).unwrap();
        let state = StateStore::new(directory);
        let record = state.lock().unwrap().replace(Phase::Active).unwrap();
        let mut engine = Self::new(
            Some(config),
            Box::new(Arc::new(MemoryVault::default())),
            Box::new(Arc::new(NoRequests::default())),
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
}

#[cfg(debug_assertions)]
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
        let mut engine = Engine::with_test_cli_grant(directory.path(), scope);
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
    let mut engine = Engine::with_test_cli_grant(directory.path(), CAPTURE_AND_SESSION_SCOPE);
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
        (403, "{}", Failure::Rejected),
        (401, "{}", Failure::Offline),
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
        let mut engine =
            Engine::with_test_cli_grant(directory.path(), CAPTURE_SESSION_AND_TEAM_JOIN_SCOPE);
        let transport = Arc::new(NoRequests::default());
        engine.transport = Arc::new(transport.clone());
        engine.config = Some(config);
        assert!(matches!(
            engine.cli_device_session(ReadScope::Sessions, &|| true),
            Err(error) if error == expected
        ));
        assert_eq!(engine.session().is_none(), status == 401);
        assert!(engine.status == AuthStatus::SignedIn);
        engine.wait_remote_logout();
        assert!(!transport.revocation_attempted.load(Ordering::Acquire));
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
fn sign_out_rejects_new_mints_and_tokens_that_return_after_sign_out() {
    let directory = tempfile::tempdir().unwrap();
    let mut engine = Engine::with_test_cli_grant(directory.path(), CAPTURE_AND_SESSION_SCOPE);
    let old_request = engine.cli_access(ReadScope::Sessions, &|| true).unwrap();
    engine.sign_out().unwrap();
    assert_eq!(
        engine.cli_device_session(ReadScope::Sessions, &|| true),
        Err(Failure::ReauthRequired)
    );
    assert_eq!(
        engine.finish_cli_device_session(&old_request, &|| true, Ok("synthetic-late-child".into())),
        Err(Failure::Cancelled)
    );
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
        let mut engine = Engine::with_test_cli_grant(directory.path(), scope);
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
    let mut sessions = Engine::with_test_cli_grant(dir.path(), CAPTURE_AND_SESSION_SCOPE);
    assert!(matches!(
        sessions.cli_device_session(ReadScope::Members, &|| true),
        Err(Failure::Unavailable)
    ));
    let response = token_response("members:read", "synthetic-member-child");
    let (config, worker) = crate::cloud::http_tests::server(200, &response);
    let member_dir = tempfile::tempdir().unwrap();
    let mut member =
        Engine::with_test_cli_grant(member_dir.path(), CAPTURE_SESSION_AND_MEMBERS_SCOPE);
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

#[test]
#[cfg(debug_assertions)]
fn author_search_delegates_member_read_only_when_the_parent_allows_it() {
    use crate::cloud::http_tests::server;

    let token = "synthetic-author-search-child";
    for (parent, requested, echoed, expected) in [
        (
            CAPTURE_SESSION_AND_MEMBERS_SCOPE,
            AUTHOR_SCOPE,
            AUTHOR_SCOPE,
            Ok(token.to_owned()),
        ),
        (CLI_SCOPE, CLI_SCOPE, CLI_SCOPE, Ok(token.to_owned())),
        (
            CLI_SCOPE,
            CLI_SCOPE,
            AUTHOR_SCOPE,
            Err(Failure::InvalidResponse),
        ),
    ] {
        let response = token_response(echoed, token);
        let (config, worker) = server(200, &response);
        let directory = tempfile::tempdir().unwrap();
        let mut engine = Engine::with_test_cli_grant(directory.path(), parent);
        engine.config = Some(config);

        assert_eq!(
            engine
                .cli_device_session(ReadScope::AuthorSearch, &|| true)
                .map(|(_, token, _)| token),
            expected
        );
        let request = worker.join().unwrap();
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
            serde_json::json!({ "scope": requested })
        );
    }
}
