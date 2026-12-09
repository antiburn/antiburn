use super::*;
use antiburn_cloud_capture::{
    CaptureIdentity, CaptureManifest, Chunk, ChunkKey, Transport as _, UploadPlan,
};
use std::{
    io::{Read, Write},
    net::TcpListener,
    path::Path,
    sync::Arc,
    thread::JoinHandle,
    time::{Duration, Instant},
};

struct Request {
    line: String,
    headers: std::collections::BTreeMap<String, String>,
    body: Vec<u8>,
}

fn read_request(stream: &mut std::net::TcpStream) -> Request {
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 32_768);
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
    }
    let text = String::from_utf8(bytes).unwrap();
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap().into();
    let headers = lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (name, value) = line.split_once(':').unwrap();
            (name.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect::<std::collections::BTreeMap<_, _>>();
    let length = headers
        .get("content-length")
        .map_or(0, |value| value.parse().unwrap());
    assert!(length < 32_768);
    let mut body = vec![0; length];
    stream.read_exact(&mut body).unwrap();
    Request {
        line,
        headers,
        body,
    }
}

fn server(status: u16, body: String, extra: &str) -> (String, JoinHandle<Request>) {
    let extra = extra.to_owned();
    serve(move |listener| reply(listener, status, &body, &extra))
}

fn serve<T: Send + 'static>(
    script: impl FnOnce(&TcpListener) -> T + Send + 'static,
) -> (String, JoinHandle<T>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || script(&listener));
    (origin, worker)
}

fn reply(listener: &TcpListener, status: u16, body: &str, extra: &str) -> Request {
    reply_with(listener, status, extra, |_| body.to_owned())
}

fn reply_with(
    listener: &TcpListener,
    status: u16,
    extra: &str,
    body: impl FnOnce(&Request) -> String,
) -> Request {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error)
                if error.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < deadline =>
            {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("synthetic accept failed: {:?}", error.kind()),
        }
    };
    let request = read_request(&mut stream);
    let body = body(&request);
    write!(stream, "HTTP/1.1 {status} Synthetic\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n{extra}\r\n{body}", body.len()).unwrap();
    request
}

fn connected(directory: &Path, origin: &str) -> Engine {
    let config = Config::parse(origin, origin).unwrap();
    let mut session = super::super::tests::session();
    session.resource = origin.into();
    session.iss = origin.into();
    let mut engine = Engine::new(
        Some(config),
        Box::new(Arc::new(super::super::tests::MemoryVault::default())),
        Box::new(auth::HttpTransport),
        StateStore::new(directory),
    )
    .with_clock(|| 100);
    let record = engine.state.lock().unwrap().replace(Phase::Active).unwrap();
    engine.access = Some(Arc::new(Access {
        token: "synthetic-api-access".into(),
        expires_at: 900,
        epoch: record.epoch,
        session,
    }));
    engine.status = AuthStatus::SignedIn;
    engine
}

#[test]
fn cloud_capture_only_account_bearer_reserves_only_the_exact_team_membership() {
    assert_team_reservation("capture:write");
}

#[test]
fn cloud_capture_and_session_account_bearer_reserves_only_the_exact_team_membership() {
    assert_team_reservation("capture:write sessions:list sessions:read");
    assert_team_reservation("capture:write sessions:list sessions:read workspaces:join");
}

fn assert_team_reservation(scope: &'static str) {
    use super::super::upload::{HttpTransport, Source};
    use crate::cloud::auth::Vault;
    use antiburn_cloud_capture::TransportError;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let service_origin = origin.clone();
    let team_id = "12345678-1234-1234-1234-123456789abc";
    let personal_id = "00000000-0000-0000-0000-000000000001";
    let generation = "opaque-membership";
    let worker = std::thread::spawn(move || {
        let personal = serde_json::json!({"workspace_id":personal_id,"name":"Personal","type":"personal","membership_generation":null});
        let workspaces = serde_json::json!({"workspaces":[
            personal.clone(),
            {"workspace_id":team_id,"name":"Example Team","type":"team","membership_generation":generation}
        ]});
        let responses = [
            (
                "POST",
                "/v1/devices/token",
                serde_json::json!({
                    "access_token":"account-bearer", "refresh_token":"account-refresh", "expires_in": 200,
                    "token_type":"Bearer", "grant_id":"account-grant", "user_id":"synthetic-user",
                    "grant_expires_at":"1970-01-01T02:46:40Z",
                    "scope":scope, "resource":service_origin, "iss":service_origin,
                }),
            ),
            (
                "GET",
                "/v1/devices/grants/current",
                serde_json::json!({
                    "user_id":"synthetic-user", "display_name":"Example",
                    "grant_id":"account-grant", "device_name":"Example",
                    "scope":scope, "resource":service_origin, "iss":service_origin,
                    "grant_expires_at":"1970-01-01T02:46:40Z", "access_expires_at":"1970-01-01T00:05:00Z",
                }),
            ),
            (
                "GET",
                "/v1/captures/destinations",
                serde_json::json!({"workspaces":[personal]}),
            ),
            ("GET", "/v1/captures/destinations", workspaces.clone()),
            ("GET", "/v1/captures/destinations", workspaces.clone()),
            ("GET", "/v1/captures/destinations", workspaces),
            (
                "POST",
                "/v1/captures",
                serde_json::json!({"reservation_id":"team-reservation"}),
            ),
        ];
        listener.set_nonblocking(true).unwrap();
        for (method, path, body) in responses {
            let deadline = Instant::now() + Duration::from_secs(4);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(3))
                    }
                    Err(error) => panic!("Mock team request was not sent: {}", error.kind()),
                }
            };
            let request = read_request(&mut stream);
            assert_eq!(request.line, format!("{method} {path} HTTP/1.1"));
            assert!(!request.headers.contains_key("cookie"));
            assert!(!request.headers.contains_key("origin"));
            assert_eq!(
                request.headers.get("authorization").map(String::as_str),
                (path != "/v1/devices/token").then_some("Bearer account-bearer")
            );
            if path == "/v1/captures" {
                let body = serde_json::from_slice::<serde_json::Value>(&request.body).unwrap();
                assert_eq!(body["identity"]["destination_id"], team_id);
                assert_eq!(body["membership_generation"], generation);
            }
            let body = body.to_string();
            write!(stream, "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
    });
    let directory = tempfile::tempdir().unwrap();
    let config = Config::parse(&origin, &origin).unwrap();
    let vault = Arc::new(super::super::tests::MemoryVault::default());
    let mut engine = Engine::new(
        Some(config),
        Box::new(vault.clone()),
        Box::new(auth::HttpTransport),
        StateStore::new(directory.path()),
    )
    .with_clock(|| 100);
    let (url, _listener, attempt) = engine.begin(100, 1).unwrap();
    let url = url::Url::parse(&url).unwrap();
    assert_eq!(url.path(), "/devices/authorize/account");
    assert_eq!(
        url.query_pairs().map(|(key, _)| key).collect::<Vec<_>>(),
        [
            "redirect_uri",
            "state",
            "code_challenge",
            "code_challenge_method",
            "device_name",
        ]
    );
    engine
        .callback(
            &attempt,
            auth::Callback::Code("account-code".into()),
            101,
            || true,
        )
        .unwrap();
    assert_eq!(engine.session().unwrap().workspace.id, personal_id);
    assert_eq!(
        vault.read().unwrap().unwrap().refresh_token,
        "account-refresh"
    );
    let binding = super::super::DestinationBinding {
        account_id: "synthetic-user".into(),
        destination_id: personal_id.into(),
    };
    let refreshed = engine.eligible_workspaces(&binding, &|| true).unwrap();
    assert!(refreshed.iter().any(|item| item.workspace.id == team_id));
    assert_eq!(engine.session().unwrap().workspace.id, personal_id);
    let target = CaptureIdentity {
        destination_id: team_id.into(),
        ..identity()
    };
    for (generation, expected) in [
        ("wrong-membership", Err(TransportError::Unauthorized)),
        (generation, Ok("team-reservation".into())),
    ] {
        let mut transport = HttpTransport::new(
            &mut engine,
            &|| true,
            &|| true,
            &origin,
            Some(Source {
                agent: "codex",
                source_format: "CodexJsonl",
                native_session_id: "synthetic".into(),
            }),
        )
        .with_membership_generation(Some(generation));
        assert_eq!(transport.reserve(&target, 1024), expected);
    }
    assert!(engine.session().is_some());
    worker.join().unwrap();
}

fn identity() -> CaptureIdentity {
    CaptureIdentity {
        capture_id: "capture-synthetic".into(),
        account_id: "synthetic-user".into(),
        destination_id: "synthetic-personal".into(),
        source_id: "scope/session".into(),
    }
}

#[test]
fn cloud_execution_http_reserve_uses_exact_device_route_and_api_bearer() {
    use super::super::upload::{HttpTransport, Source};
    let (origin, server) = server(
        200,
        r#"{"reservation_id":"reservation","future_reservation_data":{"version":2}}"#.into(),
        "",
    );
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let transport = HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        &origin,
        Some(Source {
            agent: "claude-code",
            source_format: "ClaudeJsonl",
            native_session_id: "session".into(),
        }),
    );
    let saved = transport
        .reservation_request(&identity(), 123_456)
        .unwrap()
        .unwrap();
    let mut changed = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None)
        .with_membership_generation(Some("other-generation"));
    assert_eq!(
        changed.reserve_saved(&saved),
        Err(antiburn_cloud_capture::TransportError::Unauthorized)
    );
    let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None)
        .with_codex_state(&|| panic!("Saved reservation consulted the live source"));
    assert_eq!(transport.reserve_saved(&saved).unwrap(), "reservation");
    assert!(transport.take_upload_attempt().is_none());
    let request = server.join().unwrap();
    assert_eq!(request.line, "POST /v1/captures HTTP/1.1");
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer synthetic-api-access")
    );
    assert!(!request.headers.contains_key("cookie"));
    assert!(!request.headers.contains_key("origin"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
        serde_json::json!({
            "identity": identity(), "maximum_expanded_bytes": 123_456,
            "agent": "claude-code", "source_format": "ClaudeJsonl", "native_session_id": "session",
            "membership_generation": null,
        })
    );
}

#[cfg(unix)]
#[test]
fn cloud_execution_http_replays_the_exact_dotted_opencode_id_without_its_database() {
    use super::super::upload::{HttpTransport, Source};
    use antiburn_cloud_capture::{
        CaptureState, Error, Limits, METADATA_BYTES, ProjectSelection, Spool, reopen_opencode,
    };

    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let database = base.join("opencode.db");
    let connection = rusqlite::Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT);
             CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                 type TEXT NOT NULL, seq INTEGER NOT NULL, data TEXT NOT NULL, UNIQUE(session_id,seq));",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session_v2 VALUES ('session.1', ?1)",
            [base.to_str().unwrap()],
        )
        .unwrap();
    drop(connection);
    // Desktop 0.13.0 reserved its source allowance for even a small SQLite session.
    let legacy = Limits {
        source_bytes: 128 * 1024 * 1024,
        ..Limits::default()
    };
    let candidate = reopen_opencode(&database, "session.1", &legacy)
        .unwrap()
        .in_source_scope("scope")
        .unwrap();
    let identity = CaptureIdentity {
        source_id: candidate.source_id().into(),
        ..identity()
    };
    let (origin, server) = serve(|listener| {
        let first = reply(listener, 500, "{}", "");
        let replay = reply(listener, 200, r#"{"reservation_id":"reservation"}"#, "");
        let retry = reply(listener, 200, r#"{"reservation_id":"reservation"}"#, "");
        (first.body, replay.body, retry.body)
    });
    let mut engine = connected(&base, &origin);
    let root = base.join("spool");
    let mut spool = Spool::open(&root, legacy).unwrap();
    let mut transport = HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        &origin,
        Some(Source::from_candidate(&candidate)),
    );
    assert!(matches!(
        spool.capture(
            identity.clone(),
            &candidate,
            Default::default(),
            &mut transport
        ),
        Err(Error::Transport(_))
    ));
    drop(spool);
    std::fs::rename(&database, base.join("moved.db")).unwrap();

    let smaller = Limits {
        spool_bytes: 2 * 1024 * 1024,
        ..advertised_limits(200_000, "OpenCodeSqliteV2")
    };
    let mut spool = Spool::open(&root, smaller.clone()).unwrap();
    let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
    let entry = spool.replay_reservation(&identity, &mut transport).unwrap();
    assert_eq!(entry.reservation_id.as_deref(), Some("reservation"));
    std::fs::rename(base.join("moved.db"), &database).unwrap();
    let mut admitted = ProjectSelection::new(vec![base.clone()])
        .unwrap()
        .admit_with_limits(&candidate, &smaller)
        .unwrap()
        .unwrap();
    admitted.measure_sqlite_export(&smaller, None).unwrap();
    let entry = spool
        .retry_reservation(identity, &admitted, Default::default(), &mut transport)
        .unwrap();
    assert_eq!(entry.state, CaptureState::Queued);
    let (first, replay, retry) = server.join().unwrap();
    assert_eq!(replay, first);
    assert_eq!(retry, first);
    let body: serde_json::Value = serde_json::from_slice(&first).unwrap();
    assert_eq!(body["native_session_id"], "session.1");
    assert_eq!(
        body["maximum_expanded_bytes"],
        128 * 1024 * 1024 + METADATA_BYTES
    );
}

#[test]
fn cloud_execution_http_reserve_capacity_requires_the_flat_typed_error() {
    use super::super::upload::{HttpTransport, Source};
    use antiburn_cloud_capture::TransportError;
    let valid = serde_json::json!({
        "code": "capture_limit", "message": "Any safe explanation.",
        "retryable": true, "request_id": "synthetic-request",
        "future_error_data": {"version": 2},
    });
    for (body, expected) in [
        (valid.clone(), TransportError::Backpressure),
        (
            serde_json::json!({"code":"capture_limit","message":"capacity","retryable":true,"requestId":"synthetic"}),
            TransportError::Offline,
        ),
        (serde_json::json!({"error": valid}), TransportError::Offline),
        (
            serde_json::json!({"message":"capture_limit", "retryable":true}),
            TransportError::Offline,
        ),
        (
            serde_json::json!({"code":"capture_limit","message":null,"retryable":true,"request_id":"synthetic"}),
            TransportError::Offline,
        ),
        (
            serde_json::json!({"code":"capture_limit","message":"capacity","retryable":false,"request_id":"synthetic"}),
            TransportError::Offline,
        ),
    ] {
        let (origin, worker) = server(429, body.to_string(), "Retry-After: 73\r\n");
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(
            &mut engine,
            &|| true,
            &|| true,
            &origin,
            Some(Source {
                agent: "claude-code",
                source_format: "ClaudeJsonl",
                native_session_id: "session".into(),
            }),
        );
        assert_eq!(transport.reserve(&identity(), 100), Err(expected));
        assert_eq!(transport.retry_after, Some(Duration::from_secs(73)));
        worker.join().unwrap();
    }
}

#[test]
fn cloud_execution_http_retry_after_accepts_dates_and_bounds_untrusted_waits() {
    use super::super::upload::Route;
    let future = (time::OffsetDateTime::now_utc() + time::Duration::seconds(120))
        .format(&time::format_description::well_known::Rfc2822)
        .unwrap();
    for (value, range) in [
        ("0".to_owned(), Some(1..=1)),
        ("999999".to_owned(), Some(300..=300)),
        (future, Some(110..=120)),
        ("Sun, 06 Nov 1994 08:49:37 GMT".to_owned(), Some(1..=1)),
        ("not a delay".to_owned(), None),
        ("-20".to_owned(), None),
    ] {
        let (origin, worker) = server(503, "{}".into(), &format!("Retry-After: {value}\r\n"));
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let response = engine
            .capture_request(
                &identity(),
                (&origin, None),
                Route::Capabilities,
                &(),
                (&|| true, &|| true),
                (|| Ok(()), || Ok(())),
            )
            .unwrap();
        match range {
            Some(range) => assert!(range.contains(&response.retry_after.unwrap().as_secs())),
            None => assert!(response.retry_after.is_none()),
        }
        worker.join().unwrap();
    }
}

#[test]
fn cloud_execution_http_status_queries_frozen_plan_without_json_body() {
    use super::super::upload::Route;
    let (origin, server) = server(200, "{}".into(), "");
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    engine
        .capture_request(
            &identity(),
            (&origin, None),
            Route::Status,
            &serde_json::json!({
                "plan_id": "plan-one", "manifest_sha256": "a".repeat(64),
            }),
            (&|| true, &|| true),
            (|| Ok(()), || Ok(())),
        )
        .unwrap();
    let request = server.join().unwrap();
    assert_eq!(
        request.line,
        format!(
            "GET /v1/captures/capture-synthetic?plan_id=plan-one&manifest_sha256={} HTTP/1.1",
            "a".repeat(64)
        )
    );
    assert!(request.body.is_empty());
}

fn frozen_upload() -> (CaptureManifest, UploadPlan) {
    let manifest = CaptureManifest {
        version: 1,
        identity: identity(),
        compression: "gzip-mtime0-os255-level6".into(),
        chunk_expanded_bytes: 8 * 1024 * 1024,
        metadata_fingerprint: "a".repeat(64),
        source_fingerprint: "b".repeat(64),
        streams: Vec::new(),
    };
    let plan = UploadPlan {
        identity: identity(),
        manifest_sha256: "a".repeat(64),
        plan_id: "plan-one".into(),
        chunks: Vec::new(),
        required_transfer_bytes: 0,
        reused_bytes: 0,
    };
    (manifest, plan)
}

#[test]
fn cloud_execution_http_preserves_finalization_replay_when_paused_before_send() {
    use super::super::upload::HttpTransport;
    use antiburn_cloud_capture::TransportError;
    use std::cell::Cell;

    let (origin, server) = server(429, "{}".into(), "");
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let (manifest, plan) = frozen_upload();
    let allowed = Cell::new(true);
    let pause_once = Cell::new(true);
    let remaining = Cell::new(1);
    let current = || allowed.get();
    let check_source = || {
        if pause_once.replace(false) {
            allowed.set(false);
        }
        Ok(())
    };
    let mut transport = HttpTransport::new(&mut engine, &|| true, &current, &origin, None)
        .with_codex_state(&check_source);
    transport.limit_finalization_replays(&remaining, false);

    assert_eq!(
        transport.replay_saved_finalization("reservation", &manifest, &plan),
        Err(TransportError::Unauthorized)
    );
    assert_eq!(remaining.get(), 1);

    allowed.set(true);
    assert_eq!(
        transport.replay_saved_finalization("reservation", &manifest, &plan),
        Err(TransportError::Backpressure)
    );
    assert_eq!(remaining.get(), 0);
    assert_eq!(
        server.join().unwrap().line,
        "POST /v1/captures/capture-synthetic/finalize HTTP/1.1"
    );
}

const ATTEMPT_ID: &str = "acec47ab-b654-48c5-a858-ceef38ee0001";
const ATTEMPT_HEADER: &str = "Antiburn-Upload-Attempt: acec47ab-b654-48c5-a858-ceef38ee0001\r\n";
const DEADLINE_HEADER: &str = "Antiburn-Upload-Expires-At: 2030-01-01T00:00:00Z\r\n";

fn expected_attempt() -> antiburn_cloud_capture::UploadAttempt {
    let deadline = std::time::UNIX_EPOCH + Duration::from_secs(1_893_456_000);
    antiburn_cloud_capture::UploadAttempt::new(ATTEMPT_ID, deadline).unwrap()
}

const REPLACEMENT_ID: &str = "acec47ab-b654-48c5-a858-ceef38ee0002";
const REPLACEMENT_HEADERS: &str = concat!(
    "Antiburn-Upload-Attempt: acec47ab-b654-48c5-a858-ceef38ee0002\r\n",
    "Antiburn-Upload-Expires-At: 2030-01-02T00:00:00Z\r\n",
);

fn replacement_attempt() -> antiburn_cloud_capture::UploadAttempt {
    let deadline = expected_attempt().expires_at + Duration::from_secs(86400);
    antiburn_cloud_capture::UploadAttempt::new(REPLACEMENT_ID, deadline).unwrap()
}

#[test]
fn cloud_execution_http_malformed_reserve_headers_allow_exact_request_replay() {
    use super::super::upload::{Failure, HttpTransport, Source};
    use antiburn_cloud_capture::TransportError;

    let (origin, worker) = serve(|listener| {
        let body = r#"{"reservation_id":"reservation"}"#;
        let first = reply(listener, 200, body, ATTEMPT_HEADER);
        let replay = reply(
            listener,
            200,
            body,
            &format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}"),
        );
        assert_eq!(first.line, "POST /v1/captures HTTP/1.1");
        assert_eq!(replay.line, first.line);
        assert_eq!(replay.body, first.body);
    });
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let mut transport = HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        &origin,
        Some(Source {
            agent: "claude-code",
            source_format: "ClaudeJsonl",
            native_session_id: "session".into(),
        }),
    );
    let saved = transport
        .reservation_request(&identity(), 123_456)
        .unwrap()
        .unwrap();
    assert_eq!(
        transport.reserve_saved(&saved),
        Err(TransportError::Offline)
    );
    assert_eq!(transport.failure, Some(Failure::Offline));
    assert!(transport.take_upload_attempt().is_none());

    let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
    assert_eq!(transport.reserve_saved(&saved).unwrap(), "reservation");
    assert_eq!(transport.take_upload_attempt(), Some(expected_attempt()));
    worker.join().unwrap();
}

#[test]
fn cloud_execution_http_requires_a_valid_pair_of_attempt_headers() {
    use super::super::upload::HttpTransport;
    use antiburn_cloud_capture::TransportError;

    let (manifest, plan) = frozen_upload();
    for (headers, valid) in [
        (format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}"), true),
        (ATTEMPT_HEADER.into(), false),
        (DEADLINE_HEADER.into(), false),
        (
            format!("{ATTEMPT_HEADER}{ATTEMPT_HEADER}{DEADLINE_HEADER}"),
            false,
        ),
        (
            format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}{DEADLINE_HEADER}"),
            false,
        ),
        (
            format!("Antiburn-Upload-Attempt: bad\r\n{DEADLINE_HEADER}"),
            false,
        ),
        (
            format!("{ATTEMPT_HEADER}Antiburn-Upload-Expires-At: invalid\r\n"),
            false,
        ),
        (
            format!("{ATTEMPT_HEADER}Antiburn-Upload-Expires-At: 2030-01-01T00:00:00+01:00\r\n"),
            false,
        ),
    ] {
        let (origin, worker) = server(204, String::new(), &headers);
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
        let result = transport.renew_transfer("reservation", &manifest, Some(&plan));
        assert_eq!(
            result,
            if valid {
                Ok(())
            } else {
                Err(TransportError::Rejected)
            }
        );
        assert_eq!(
            transport.take_upload_attempt(),
            valid.then(expected_attempt)
        );
        assert!(transport.take_upload_attempt().is_none());
        worker.join().unwrap();
    }
}

#[test]
fn cloud_execution_http_pending_finalization_polls_without_renewal() {
    use super::super::upload::HttpTransport;

    let (manifest, plan) = frozen_upload();
    let status = antiburn_cloud_capture::ServerStatus {
        identity: identity(),
        manifest_sha256: plan.manifest_sha256.clone(),
        plan_id: plan.plan_id.clone(),
        uploaded_parts: Vec::new(),
        integrity_accepted: false,
    };
    let (origin, worker) = server(
        200,
        serde_json::to_string(&status).unwrap(),
        &format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}"),
    );
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
    transport.set_recovery_context(Some(&expected_attempt()), true);
    assert_eq!(
        transport.status("reservation", &manifest, &plan).unwrap(),
        status
    );
    assert_eq!(transport.take_upload_attempt(), Some(expected_attempt()));
    assert!(
        worker
            .join()
            .unwrap()
            .line
            .starts_with("GET /v1/captures/capture-synthetic?")
    );
}

#[test]
fn cloud_execution_http_checks_spool_ownership_at_nested_renewal_dispatch() {
    use super::super::upload::{HttpTransport, Route};
    use antiburn_cloud_capture::Error;
    use std::cell::Cell;

    let (manifest, plan) = frozen_upload();
    let key = ChunkKey {
        stream_id: "transcript".into(),
        index: 0,
    };
    let chunk = Chunk {
        index: 0,
        expanded_bytes: 1,
        expanded_sha256: "a".repeat(64),
        compressed_bytes: 1,
        compressed_sha256: "b".repeat(64),
    };
    for (route, request_start) in [
        (Route::Status, "GET /v1/captures/capture-synthetic?"),
        (
            Route::Manifest,
            "POST /v1/captures/capture-synthetic/manifest ",
        ),
        (
            Route::Parts,
            "POST /v1/captures/capture-synthetic/part-urls ",
        ),
    ] {
        let (origin, service) = server(409, "{}".into(), "");
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
        // Allow both checks for the first request and the renewal preflight.
        let remaining = Cell::new(3_u8);
        let check_spool = || {
            remaining.set(remaining.get().checked_sub(1).ok_or(Error::Busy)?);
            Ok(())
        };
        let result = match route {
            Route::Status => transport
                .status_with_spool_check("reservation", &manifest, &plan, &check_spool, &mut |_| {
                    panic!("A refused renewal cannot supply an attempt.")
                })
                .map(|_| ()),
            Route::Manifest => transport
                .negotiate_with_spool_check("reservation", &manifest, &check_spool)
                .map(|_| ()),
            Route::Parts => transport.upload_part_with_spool_check(
                "reservation",
                &manifest,
                &plan,
                (&key, &chunk),
                &mut std::io::empty(),
                &check_spool,
            ),
            _ => unreachable!(),
        };
        assert!(matches!(result, Err(Error::Busy)));
        assert!(transport.take_upload_attempt().is_none());
        assert!(!transport.status_renewal_conflict);
        assert!(service.join().unwrap().line.starts_with(request_start));
    }
}

#[test]
fn cloud_execution_http_checks_the_saved_attempt_even_for_accepted_status() {
    use super::super::upload::HttpTransport;
    use antiburn_cloud_capture::{ServerStatus, TransportError};

    let (manifest, plan) = frozen_upload();
    let status = ServerStatus {
        identity: identity(),
        manifest_sha256: plan.manifest_sha256.clone(),
        plan_id: plan.plan_id.clone(),
        uploaded_parts: Vec::new(),
        integrity_accepted: true,
    };
    for (known, headers, valid) in [
        (None, String::new(), true),
        (Some(replacement_attempt()), String::new(), false),
        (
            Some(replacement_attempt()),
            format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}"),
            false,
        ),
        (
            Some(replacement_attempt()),
            REPLACEMENT_HEADERS.into(),
            true,
        ),
    ] {
        let (origin, worker) = server(200, serde_json::to_string(&status).unwrap(), &headers);
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
        transport.set_recovery_context(known.as_ref(), true);
        assert_eq!(
            transport.status("reservation", &manifest, &plan),
            if valid {
                Ok(status.clone())
            } else {
                Err(TransportError::Offline)
            }
        );
        assert_eq!(transport.take_upload_attempt(), known.filter(|_| valid));
        assert!(worker.join().unwrap().line.starts_with("GET /v1/captures/"));
    }
}

#[test]
fn cloud_execution_http_confirms_a_lost_renewal_under_the_exact_saved_reservation() {
    use super::super::upload::HttpTransport;
    use antiburn_cloud_capture::{Error, ServerStatus, TransportError};
    use std::sync::atomic::{AtomicBool, Ordering};

    let (manifest, plan) = frozen_upload();
    let status = ServerStatus {
        identity: identity(),
        manifest_sha256: plan.manifest_sha256.clone(),
        plan_id: plan.plan_id.clone(),
        uploaded_parts: Vec::new(),
        integrity_accepted: true,
    };
    let status_body = serde_json::to_string(&status).unwrap();
    let reservation_binding = serde_json::json!({
        "reservation_id": "reservation",
        "manifest_sha256": plan.manifest_sha256,
        "plan_id": plan.plan_id,
    });
    let manifest_binding =
        serde_json::json!({"reservation_id": "reservation", "manifest": manifest});
    for (matching_plan, readback_headers, error) in [
        (false, REPLACEMENT_HEADERS, Some(TransportError::Rejected)),
        (true, "", Some(TransportError::Offline)),
        (true, REPLACEMENT_HEADERS, None),
    ] {
        let checkpointed = Arc::new(AtomicBool::new(false));
        let checkpoint = checkpointed.clone();
        let status_body = status_body.clone();
        let reservation_binding = reservation_binding.clone();
        let manifest_binding = manifest_binding.clone();
        let mut returned_plan = plan.clone();
        if !matching_plan {
            returned_plan.plan_id = "foreign-plan".into();
        }
        let (origin, worker) = serve(move |listener| {
            let get = reply(listener, 409, "{}", "");
            let renew = reply(listener, 503, "{}", "");
            assert!(renew.line.contains("/renew-lease "));
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&renew.body).unwrap(),
                reservation_binding
            );
            let candidate = reply(listener, 200, &status_body, REPLACEMENT_HEADERS);
            assert_eq!(candidate.line, get.line);
            let readback = reply(
                listener,
                200,
                &serde_json::to_string(&returned_plan).unwrap(),
                readback_headers,
            );
            assert!(readback.line.contains("/manifest "));
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&readback.body).unwrap(),
                manifest_binding
            );
            if error.is_none() {
                reply_with(listener, 200, REPLACEMENT_HEADERS, |fresh| {
                    assert_eq!(fresh.line, get.line);
                    assert!(checkpointed.load(Ordering::Acquire));
                    status_body
                });
            }
        });

        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
        transport.set_recovery_context(Some(&expected_attempt()), false);
        assert_eq!(
            transport.status("reservation", &manifest, &plan),
            Err(TransportError::Offline)
        );
        transport.set_recovery_context(Some(&expected_attempt()), true);
        let result =
            transport.status_with_checkpoint("reservation", &manifest, &plan, &mut |attempt| {
                assert_eq!(attempt, replacement_attempt());
                checkpoint.store(true, Ordering::Release);
                Ok(())
            });
        if let Some(expected) = error {
            assert!(matches!(
                result,
                Err(Error::Transport(actual)) if actual == expected
            ));
        } else {
            assert_eq!(result.unwrap(), status);
        }
        assert_eq!(checkpoint.load(Ordering::Acquire), error.is_none());
        assert_eq!(
            transport.take_upload_attempt(),
            error.is_none().then(replacement_attempt)
        );
        worker.join().unwrap();
    }
}

#[cfg(unix)]
#[test]
fn cloud_execution_http_saves_renewal_before_a_mismatched_status_and_restart() {
    use super::super::upload::{HttpTransport, Source};
    use antiburn_cloud_capture::{
        CaptureState, Error, Limits, PartReceipt, QueueEntry, ServerStatus, Spool, discover_claude,
    };
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    fs::write(
        base.join("session.jsonl"),
        b"{\"type\":\"user\",\"sessionId\":\"session\",\"message\":{\"content\":\"synthetic\"}}\n",
    )
    .unwrap();
    let candidate = discover_claude(&base, &Limits::default())
        .unwrap()
        .remove(0);
    let id = CaptureIdentity {
        source_id: candidate.source_id().into(),
        ..identity()
    };
    let root = base.join("spool");
    let capture = root.join(&id.capture_id);
    let record = capture.join("record.json");
    let (origin, service) = serve(move |listener| {
        let saved = || serde_json::from_slice::<QueueEntry>(&fs::read(&record).unwrap()).unwrap();
        reply(listener, 200, r#"{"reservation_id":"reservation"}"#, "");
        reply_with(listener, 200, "", |_| {
            serde_json::to_string(&upload_plan(&saved().manifest.unwrap())).unwrap()
        });
        let manifest = saved().manifest.unwrap();
        let status = ServerStatus {
            identity: manifest.identity.clone(),
            manifest_sha256: manifest.sha256().unwrap(),
            plan_id: "plan".into(),
            uploaded_parts: manifest
                .chunks()
                .map(|(key, part)| PartReceipt {
                    key,
                    compressed_sha256: part.compressed_sha256.clone(),
                })
                .collect(),
            integrity_accepted: false,
        };
        let pending = serde_json::to_string(&status).unwrap();
        let get = reply(listener, 200, &pending, "");
        let target = get.line.split_whitespace().nth(1).unwrap();
        let ack = serde_json::json!({"operation_id": "operation", "status_url": target});
        reply(listener, 202, &ack.to_string(), "");
        reply(listener, 200, &pending, "");

        assert_eq!(reply(listener, 409, "{}", "").line, get.line);
        let renewed = reply(
            listener,
            204,
            "",
            &format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}"),
        );
        assert!(renewed.line.contains("/renew-lease "));
        let headers = format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}");
        reply_with(listener, 200, &headers, |retry| {
            assert_eq!(retry.line, get.line);
            // The retry has reached the service, but it has not replied yet.
            let checkpoint = saved();
            assert_eq!(checkpoint.upload_attempt, Some(expected_attempt()));
            assert!(checkpoint.server_status.is_none());
            assert!(checkpoint.completion_submitted);
            serde_json::to_string(&ServerStatus {
                manifest_sha256: "0".repeat(64),
                integrity_accepted: true,
                ..status
            })
            .unwrap()
        });
    });

    let mut engine = connected(&base, &origin);
    let mut transport = HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        &origin,
        Some(Source::from_candidate(&candidate)),
    );
    let mut spool = Spool::open(&root, Limits::default()).unwrap();
    let frozen = spool
        .capture(id.clone(), &candidate, Default::default(), &mut transport)
        .unwrap();
    let manifest = frozen.manifest.as_ref().unwrap();
    let chunks = || {
        manifest
            .chunks()
            .map(|(key, _)| {
                fs::read(capture.join(format!("chunk-{}-{:05}.gz", key.stream_id, key.index)))
                    .unwrap()
            })
            .collect::<Vec<_>>()
    };
    let bytes = chunks();
    let submitted = spool.resume_step(&id, &mut transport).unwrap();
    assert_eq!(submitted.entry.state, CaptureState::AwaitingIntegrity);
    assert!(submitted.entry.upload_attempt.is_none());
    assert!(submitted.progress.confirmed_upload_bytes > 0);
    assert!(matches!(
        spool.resume_step(&id, &mut transport),
        Err(Error::InvalidServerStatus)
    ));
    service.join().unwrap();
    drop(spool);

    let restarted = Spool::open(&root, Limits::default())
        .unwrap()
        .entries()
        .unwrap();
    assert_eq!(
        restarted,
        vec![QueueEntry {
            upload_attempt: Some(expected_attempt()),
            server_status: None,
            ..submitted.entry
        }]
    );
    assert_eq!(restarted[0].progress().unwrap().confirmed_upload_bytes, 0);
    assert_eq!(chunks(), bytes);
}

#[cfg(unix)]
#[test]
fn cloud_execution_http_renews_idle_finalization_for_the_same_attempt() {
    use super::super::upload::{HttpTransport, Source};
    use antiburn_cloud_capture::{
        CaptureState, Limits, PartReceipt, ServerStatus, Spool, discover_claude,
    };
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let source = base.join("session.jsonl");
    fs::write(&source, b"{\"type\":\"user\",\"sessionId\":\"session\"}\n").unwrap();
    let candidate = discover_claude(&base, &Limits::default())
        .unwrap()
        .remove(0);
    let id = CaptureIdentity {
        source_id: candidate.source_id().into(),
        ..identity()
    };
    let root = base.join("spool");
    let record = root.join(&id.capture_id).join("record.json");
    let (origin, service) = serve(move |listener| {
        let headers = format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}");
        reply(
            listener,
            200,
            r#"{"reservation_id":"reservation"}"#,
            &headers,
        );
        let register = reply_with(listener, 200, &headers, |_| {
            let saved: antiburn_cloud_capture::QueueEntry =
                serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
            serde_json::to_string(&upload_plan(&saved.manifest.unwrap())).unwrap()
        });
        assert!(register.line.contains("/manifest "));
        let saved: antiburn_cloud_capture::QueueEntry =
            serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        let manifest = saved.manifest.unwrap();
        let mut status = ServerStatus {
            identity: manifest.identity.clone(),
            manifest_sha256: manifest.sha256().unwrap(),
            plan_id: "plan".into(),
            uploaded_parts: manifest
                .chunks()
                .map(|(key, part)| PartReceipt {
                    key,
                    compressed_sha256: part.compressed_sha256.clone(),
                })
                .collect(),
            integrity_accepted: false,
        };
        let get = reply(
            listener,
            200,
            &serde_json::to_string(&status).unwrap(),
            &headers,
        );
        let target = get.line.split_whitespace().nth(1).unwrap();
        let finalize = reply(listener, 409, "{}", "");
        assert_eq!(
            finalize.line,
            "POST /v1/captures/capture-synthetic/finalize HTTP/1.1"
        );
        let renewal = reply(listener, 204, "", &headers);
        assert_eq!(
            renewal.line,
            "POST /v1/captures/capture-synthetic/renew-lease HTTP/1.1"
        );
        let binding = serde_json::json!({
            "reservation_id": "reservation",
            "manifest_sha256": status.manifest_sha256,
            "plan_id": status.plan_id,
        });
        for request in [&finalize, &renewal] {
            assert_eq!(
                serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
                binding
            );
        }
        let ack = serde_json::json!({"operation_id": "operation", "status_url": target});
        let replay = reply(listener, 202, &ack.to_string(), &headers);
        assert_eq!(replay.line, finalize.line);
        assert_eq!(replay.body, finalize.body);
        status.integrity_accepted = true;
        let accepted = reply(
            listener,
            200,
            &serde_json::to_string(&status).unwrap(),
            &headers,
        );
        assert_eq!(accepted.line, get.line);
    });

    let mut engine = connected(&base, &origin);
    let mut transport = HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        &origin,
        Some(Source::from_candidate(&candidate)),
    );
    let mut spool = Spool::open(&root, Limits::default()).unwrap();
    let frozen = spool
        .capture(id.clone(), &candidate, Default::default(), &mut transport)
        .unwrap();
    assert_eq!(frozen.upload_attempt, Some(expected_attempt()));
    fs::remove_file(source).unwrap();

    let step = spool.resume_step(&id, &mut transport).unwrap();
    assert_eq!(step.entry.state, CaptureState::Accepted);
    assert_eq!(step.entry.upload_attempt, frozen.upload_attempt);
    assert_eq!(step.entry.manifest, frozen.manifest);
    assert!(step.progress.confirmed_upload_bytes > 0);
    assert_eq!(spool.entries().unwrap(), vec![step.entry]);
    service.join().unwrap();
}

#[test]
fn cloud_execution_http_renews_the_frozen_binding_when_replays_stop() {
    use super::super::upload::{Failure, FinalizationRecovery, HttpTransport};
    use antiburn_cloud_capture::TransportError;

    let (manifest, plan) = frozen_upload();
    let status_target = format!(
        "/v1/captures/capture-synthetic?plan_id=plan-one&manifest_sha256={}",
        plan.manifest_sha256
    );
    let binding = serde_json::json!({
        "reservation_id": "reservation", "plan_id": "plan-one", "manifest_sha256": plan.manifest_sha256,
    });
    for (recovery, submitted, renewal_status, error) in [
        (
            FinalizationRecovery::Retry(0),
            false,
            None,
            TransportError::Backpressure,
        ),
        (
            FinalizationRecovery::Submitted,
            true,
            Some(204),
            TransportError::Backpressure,
        ),
        (
            FinalizationRecovery::Submitted,
            true,
            Some(409),
            TransportError::Backpressure,
        ),
        (
            FinalizationRecovery::Exhausted,
            false,
            Some(204),
            TransportError::Conflict,
        ),
        (
            FinalizationRecovery::Exhausted,
            false,
            Some(409),
            TransportError::Conflict,
        ),
        (
            FinalizationRecovery::Exhausted,
            true,
            Some(404),
            TransportError::Backpressure,
        ),
        (
            FinalizationRecovery::Exhausted,
            false,
            Some(404),
            TransportError::Rejected,
        ),
        (
            FinalizationRecovery::Submitted,
            true,
            Some(405),
            TransportError::Rejected,
        ),
        (
            FinalizationRecovery::Submitted,
            true,
            Some(403),
            TransportError::Rejected,
        ),
        (
            FinalizationRecovery::Submitted,
            true,
            Some(401),
            TransportError::Unauthorized,
        ),
    ] {
        let target = status_target.clone();
        let expected_binding = binding.clone();
        let (origin, worker) = serve(move |listener| {
            let get = format!("GET {target} HTTP/1.1");
            assert_eq!(reply(listener, 409, "{}", "").line, get);
            if let Some(status) = renewal_status {
                let renewed = reply(
                    listener,
                    status,
                    "",
                    &format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}"),
                );
                assert_eq!(
                    renewed.line,
                    "POST /v1/captures/capture-synthetic/renew-lease HTTP/1.1"
                );
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&renewed.body).unwrap(),
                    expected_binding
                );
            }
            if renewal_status == Some(204) {
                assert_eq!(reply(listener, 409, "{}", "").line, get);
            }
        });
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None)
            .with_finalization_recovery(recovery, submitted);
        transport.set_recovery_context(Some(&expected_attempt()), true);
        assert_eq!(
            transport.status("reservation", &manifest, &plan),
            Err(error)
        );
        if renewal_status == Some(403) {
            assert_eq!(transport.failure, Some(Failure::RouteDenied));
        }
        assert_eq!(
            transport.status_renewal_conflict,
            renewal_status == Some(409)
        );
        assert_eq!(
            transport.status_finalization_conflict,
            renewal_status.is_none()
        );
        assert_eq!(
            transport.take_upload_attempt(),
            (renewal_status == Some(204)).then(expected_attempt)
        );
        worker.join().unwrap();
    }
}

#[test]
fn cloud_execution_http_finalize_preserves_the_saved_attempt_binding() {
    use super::super::upload::HttpTransport;
    use antiburn_cloud_capture::TransportError;

    let (manifest, plan) = frozen_upload();
    let response = serde_json::json!({
        "operation_id": "synthetic-operation",
        "status_url": format!(
            "/v1/captures/capture-synthetic?plan_id=plan-one&manifest_sha256={}",
            plan.manifest_sha256
        ),
    });
    for (headers, expected) in [
        (String::new(), Ok(None)),
        (
            format!("{ATTEMPT_HEADER}{DEADLINE_HEADER}"),
            Ok(Some(expected_attempt())),
        ),
        (REPLACEMENT_HEADERS.into(), Ok(Some(replacement_attempt()))),
        (
            format!("Antiburn-Upload-Attempt: {REPLACEMENT_ID}\r\n{DEADLINE_HEADER}"),
            Err(TransportError::Rejected),
        ),
    ] {
        let (origin, worker) = server(202, response.to_string(), &headers);
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
        transport.set_recovery_context(Some(&expected_attempt()), true);
        assert_eq!(
            transport
                .complete("reservation", &manifest, &plan)
                .map(|()| transport.take_upload_attempt()),
            expected
        );
        assert!(worker.join().unwrap().line.contains("/finalize "));
    }
}

#[test]
fn cloud_execution_http_finalize_requires_exact_status_target() {
    use super::super::upload::{Failure, HttpTransport};
    use antiburn_cloud_capture::TransportError;

    let (manifest, plan) = frozen_upload();
    let target = format!(
        "/v1/captures/capture-synthetic?plan_id=plan-one&manifest_sha256={}",
        plan.manifest_sha256
    );
    for (status_url, expected) in [
        (target.clone(), Ok(())),
        (
            target.replace("capture-synthetic?", "capture-synthetic/status?"),
            Err(TransportError::Rejected),
        ),
        (
            target.replace("capture-synthetic", "capture-other"),
            Err(TransportError::Rejected),
        ),
        (
            target.replace("plan-one", "plan-other"),
            Err(TransportError::Rejected),
        ),
        (
            target.replace(&plan.manifest_sha256, &"b".repeat(64)),
            Err(TransportError::Rejected),
        ),
        (
            format!("https://other.example{target}"),
            Err(TransportError::Rejected),
        ),
    ] {
        let response = serde_json::json!({
            "operation_id": "synthetic-operation",
            "status_url": status_url,
        });
        let (origin, worker) = server(202, response.to_string(), "");
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
        assert_eq!(
            transport.complete("reservation", &manifest, &plan),
            expected
        );
        assert_eq!(transport.failure, expected.err().map(|_| Failure::Rejected));
        assert_eq!(
            worker.join().unwrap().line,
            "POST /v1/captures/capture-synthetic/finalize HTTP/1.1"
        );
    }
}

#[test]
fn cloud_execution_http_capabilities_bound_capture_and_reject_missing_or_changed_contracts() {
    use super::super::upload;
    use crate::store::cloud_capture::SourceKind;
    let valid = serde_json::json!({
        "enabled": true, "max_expanded_bytes": 256 * 1024 * 1024,
        "chunk_expanded_bytes": 8 * 1024 * 1024,
        "source_formats": ["ClaudeJsonl", "OpenCodeSqliteV2"],
        "future_capabilities": {"version": 2},
    });
    let (origin, worker) = server(200, valid.to_string(), "");
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let caps = upload::capabilities(
        &mut engine,
        "synthetic-user",
        ("synthetic-personal", None),
        &|| true,
        &|| true,
    )
    .unwrap();
    assert_eq!(caps.limits.source_bytes, 256 * 1024 * 1024);
    assert_eq!(caps.limits.capture_bytes, 256 * 1024 * 1024);
    assert!(!caps.supports(SourceKind::CodexJsonl));
    assert!(!caps.supports(SourceKind::PiJsonl));
    assert!(!caps.supports(SourceKind::CursorCliAgentJsonl));
    assert!(!caps.supports(SourceKind::CursorIdeComposer));
    let request = worker.join().unwrap();
    assert_eq!(request.line, "GET /v1/captures/capabilities HTTP/1.1");
    assert_eq!(
        request.headers.get("authorization").map(String::as_str),
        Some("Bearer synthetic-api-access")
    );
    assert!(request.body.is_empty());
    let mut extended = valid.clone();
    extended["source_formats"] = serde_json::json!([
        "CodexJsonl",
        "future-format",
        "PiJsonl",
        "CursorCliAgentJsonl",
        "CursorIdeComposer"
    ]);
    let caps = serde_json::from_value::<upload::Capabilities>(extended)
        .unwrap()
        .validate()
        .unwrap();
    assert_eq!(caps.limits.capture_bytes, 256 * 1024 * 1024);
    assert!(caps.supports(SourceKind::CodexJsonl));
    assert!(caps.supports(SourceKind::PiJsonl));
    assert!(caps.supports(SourceKind::CursorCliAgentJsonl));
    assert!(caps.supports(SourceKind::CursorIdeComposer));
    assert!(!caps.supports(SourceKind::ClaudeJsonl));

    let protocol_max = antiburn_cloud_capture::MAX_EXPANDED_BYTES;
    for maximum in [1_000_000_000, protocol_max, protocol_max + 1] {
        let caps = serde_json::from_value::<upload::Capabilities>(serde_json::json!({
            "enabled": true, "max_expanded_bytes": maximum,
            "chunk_expanded_bytes": antiburn_cloud_capture::CHUNK_BYTES,
            "source_formats": ["ClaudeJsonl"],
        }))
        .unwrap()
        .validate();
        if maximum > protocol_max {
            assert!(caps.is_err());
        } else {
            let limits = caps.unwrap().limits;
            assert_eq!(limits.capture_bytes, maximum.min(1_000_000_000));
            assert_eq!(limits.source_bytes, limits.capture_bytes);
        }
    }

    for body in [
        {
            let mut value = valid.clone();
            value["enabled"] = false.into();
            value
        },
        {
            let mut value = valid.clone();
            value["chunk_expanded_bytes"] = 1.into();
            value
        },
        {
            let mut value = valid.clone();
            value["source_formats"] = serde_json::json!(["unknown"]);
            value
        },
        {
            let mut value = valid.clone();
            value["source_formats"] =
                serde_json::json!(["ClaudeJsonl", "OpenCodeSqliteV2", "future", "future"]);
            value
        },
        serde_json::json!({}),
    ] {
        let value = serde_json::from_value::<upload::Capabilities>(body);
        assert!(value.map(|value| value.validate().is_err()).unwrap_or(true));
    }
    let (origin, worker) = server(404, "{}".into(), "");
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    assert!(
        upload::capabilities(
            &mut engine,
            "synthetic-user",
            ("synthetic-personal", None),
            &|| true,
            &|| { true }
        )
        .is_err()
    );
    worker.join().unwrap();
}

#[cfg(unix)]
fn advertised_limits(maximum: u64, format: &str) -> antiburn_cloud_capture::Limits {
    let response = serde_json::json!({
        "enabled": true,
        "max_expanded_bytes": maximum,
        "chunk_expanded_bytes": antiburn_cloud_capture::CHUNK_BYTES,
        "source_formats": [format],
    });
    serde_json::from_value::<super::super::upload::Capabilities>(response)
        .unwrap()
        .validate()
        .unwrap()
        .limits
}

#[cfg(unix)]
#[test]
fn cloud_sparse_pi_reserves_only_for_the_workspace_that_advertises_enough_space() {
    use crate::cloud::{capture::Host, file_sources::TreeScan, sync::metadata_limits, upload};
    use crate::store::cloud_capture::SourceKind;
    use antiburn_cloud_capture::{Error, ProjectSelection};

    const GB: u64 = 1_000_000_000;
    let id = "12345678-1234-1234-1234-123456789abc";
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let root = base.join("pi");
    std::fs::create_dir(&root).unwrap();
    let mut file =
        std::fs::File::create(root.join(format!("2026-01-01T00-00-00Z_{id}.jsonl"))).unwrap();
    writeln!(
        file,
        "{}",
        serde_json::json!({"type":"session", "id":id, "version":3, "cwd":base})
    )
    .unwrap();
    file.set_len(GB - 1024).unwrap();

    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    let turn = scan.turn(16, &metadata_limits()).unwrap();
    assert!(turn.complete && !turn.partial);
    assert_eq!(turn.preview.len(), 1);
    assert_eq!(
        scan.unique_page(None, 1, &metadata_limits())
            .unwrap()
            .candidates
            .len(),
        1
    );
    let candidate = scan
        .reopen(id, &metadata_limits())
        .unwrap()
        .in_source_scope("pi-scope")
        .unwrap();
    let folders = ProjectSelection::new(vec![base.clone()]).unwrap();
    let large = advertised_limits(GB, "PiJsonl");
    let (candidate, _) = folders
        .admit_for_routing(&candidate, &large)
        .unwrap()
        .unwrap();
    let identity = CaptureIdentity {
        source_id: candidate.source_id().into(),
        ..identity()
    };
    let mut host = Host::new(&base);
    host.configure_limits(large).unwrap();
    // Stop at the real reserve request. The sparse file needs no payload read or upload.
    let (origin, worker) = server(503, "{}".into(), "");
    let mut engine = connected(&base, &origin);
    let mut transport = upload::HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        &origin,
        Some(upload::Source::from_candidate(&candidate)),
    );
    assert!(matches!(
        host.spool().unwrap().capture(
            identity.clone(),
            &candidate,
            Default::default(),
            &mut transport
        ),
        Err(Error::Transport(_))
    ));
    let body: serde_json::Value = serde_json::from_slice(&worker.join().unwrap().body).unwrap();
    assert_eq!(body["maximum_expanded_bytes"], GB);

    // A second workspace has a smaller cap and uses the same on-disk spool.
    let small = advertised_limits(256 * 1024 * 1024, "PiJsonl");
    assert!(matches!(
        folders.admit_for_routing(&candidate, &small),
        Err(Error::Limit)
    ));
    host.configure_limits(small).unwrap();
    let other = CaptureIdentity {
        capture_id: "capture-other".into(),
        destination_id: "synthetic-team".into(),
        ..identity.clone()
    };
    assert!(matches!(
        host.spool()
            .unwrap()
            .capture(other, &candidate, Default::default(), &mut transport),
        Err(Error::Limit)
    ));
    host.configure_limits(advertised_limits(GB, "PiJsonl"))
        .unwrap();
    file.set_len(GB + 1).unwrap();
    let one_over = CaptureIdentity {
        capture_id: "one-over".into(),
        ..identity.clone()
    };
    assert!(matches!(
        host.spool()
            .unwrap()
            .capture(one_over, &candidate, Default::default(), &mut transport),
        Err(Error::Limit)
    ));
    let saved = host.spool().unwrap().entries().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].identity, identity);
    assert_eq!(
        saved[0]
            .reservation_request
            .as_ref()
            .unwrap()
            .maximum_expanded_bytes,
        GB
    );
}

#[cfg(unix)]
#[test]
fn cloud_claude_rejects_oversized_native_sources_before_deferring() {
    use crate::cloud::{projects::Cache, sync::metadata_limits, upload::MAX_DESKTOP_CAPTURE_BYTES};
    use crate::store::cloud_capture::{SourceKind, SourceSelection};
    use antiburn_cloud_capture::{METADATA_BYTES, reopen_claude};
    use std::fs;

    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let children = base.join("parent/subagents");
    fs::create_dir_all(&children).unwrap();
    for id in ["first", "next"] {
        fs::write(
            base.join(format!("{id}.jsonl")),
            format!(
                "{}\n",
                serde_json::json!({"sessionId": id, "type": "user", "cwd": base})
            ),
        )
        .unwrap();
    }
    let oversized = fs::File::create(base.join("oversized.jsonl")).unwrap();
    oversized.set_len(MAX_DESKTOP_CAPTURE_BYTES + 1).unwrap();
    let child = fs::File::create(children.join("agent-child.jsonl")).unwrap();
    child.set_len(MAX_DESKTOP_CAPTURE_BYTES - 1).unwrap();
    let companion_path = children.join("agent-child.meta.json");
    fs::write(&companion_path, "{}").unwrap();

    let root = SourceSelection {
        source_kind: SourceKind::ClaudeJsonl,
        path: base.to_str().unwrap().into(),
    };
    let limits = metadata_limits();
    let mut cache = Cache::default();
    let mut evidence = |session, agent| {
        let candidate = reopen_claude(&base, session, agent, &limits).unwrap();
        cache.evidence("account", "personal", &root, &candidate, &limits)
    };
    assert!(evidence("first", None).unwrap().unwrap().scan_complete());
    assert!(evidence("oversized", None).is_err());
    oversized.set_len(MAX_DESKTOP_CAPTURE_BYTES).unwrap();
    assert!(evidence("oversized", None).is_err());
    assert!(evidence("parent", Some("child")).is_err());
    child.set_len(MAX_DESKTOP_CAPTURE_BYTES - 2).unwrap();
    assert!(evidence("parent", Some("child")).is_err());
    child.set_len(MAX_DESKTOP_CAPTURE_BYTES - 3).unwrap();
    assert!(evidence("parent", Some("child")).unwrap().is_none());
    child.set_len(128).unwrap();
    fs::File::create(companion_path)
        .unwrap()
        .set_len(METADATA_BYTES + 1)
        .unwrap();
    assert!(evidence("parent", Some("child")).is_err());
    assert!(evidence("next", None).unwrap().unwrap().scan_complete());
}

#[test]
fn cloud_execution_http_rechecks_account_and_generation_before_sending_bearer() {
    use super::super::upload::Route;
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), "http://127.0.0.1:1");
    assert!(matches!(
        engine.capture_request(
            &identity(),
            ("http://127.0.0.1:1", None),
            Route::Reserve,
            &(),
            (&|| true, &|| false),
            (|| Ok(()), || Ok(())),
        ),
        Err(antiburn_cloud_capture::TransportError::Unauthorized)
    ));
    let mut changed = identity();
    changed.account_id = "another-account".into();
    assert!(matches!(
        engine.capture_request(
            &changed,
            ("http://127.0.0.1:1", None),
            Route::Reserve,
            &(),
            (&|| true, &|| true),
            (|| Ok(()), || Ok(())),
        ),
        Err(antiburn_cloud_capture::TransportError::Unauthorized)
    ));
}

#[test]
fn cloud_execution_http_checks_source_before_dispatch() {
    use super::super::upload::Route;
    use antiburn_cloud_capture::TransportError;

    let directory = tempfile::tempdir().unwrap();
    let origin = "http://127.0.0.1:1";
    let mut engine = connected(directory.path(), origin);
    assert!(matches!(
        engine.capture_request(
            &identity(),
            (origin, None),
            Route::Reserve,
            &(),
            (&|| true, &|| true),
            (|| Err(TransportError::Rejected), || Ok(())),
        ),
        Err(TransportError::Rejected)
    ));
}

#[test]
fn cloud_execution_http_changed_origin_rejects_saved_work_before_auth_or_upload() {
    use super::super::upload::{HttpTransport, Route, Source};
    let directory = tempfile::tempdir().unwrap();
    let original = "http://127.0.0.1:1";
    let mut engine = connected(directory.path(), original);
    engine.config = Config::parse("http://127.0.0.1:2", "http://127.0.0.1:2");
    assert!(engine.session().is_none());
    assert!(matches!(
        engine.capture_request(
            &identity(),
            (original, None),
            Route::Reserve,
            &(),
            (&|| true, &|| true),
            (|| Ok(()), || Ok(())),
        ),
        Err(antiburn_cloud_capture::TransportError::Unauthorized)
    ));
    assert!(engine.state.lock().unwrap().read().unwrap().phase == Phase::Active);
    let mut transport = HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        original,
        Some(Source {
            agent: "claude-code",
            source_format: "ClaudeJsonl",
            native_session_id: "session".into(),
        }),
    );
    assert_eq!(
        transport.reserve(&identity(), 100),
        Err(antiburn_cloud_capture::TransportError::Unauthorized)
    );
    assert!(engine.state.lock().unwrap().read().unwrap().phase == Phase::Active);
}

#[test]
fn cloud_upload_checks_source_authority_before_reading_and_before_put() {
    use super::super::upload::HttpTransport;
    use antiburn_cloud_capture::TransportError;
    use std::cell::Cell;
    use std::io::Cursor;

    struct ChunkReader<'a> {
        bytes: Cursor<&'static [u8]>,
        allowed: &'a Cell<bool>,
    }

    impl Read for ChunkReader<'_> {
        fn read(&mut self, bytes: &mut [u8]) -> std::io::Result<usize> {
            self.allowed.set(false);
            self.bytes.read(bytes)
        }
    }

    for allowed_at_start in [false, true] {
        let object_storage = TcpListener::bind("127.0.0.1:0").unwrap();
        object_storage.set_nonblocking(true).unwrap();
        let url = format!(
            "http://{}/object?partNumber=1&uploadId=synthetic",
            object_storage.local_addr().unwrap()
        );
        let (origin, worker) = server(
            200,
            serde_json::json!({
                "url": url,
                "headers": { "content-length": "3" },
                "part_number": 1,
            })
            .to_string(),
            "",
        );
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let allowed = Cell::new(allowed_at_start);
        let source_authority = || allowed.get();
        let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None)
            .with_source_authority(&source_authority);
        let manifest = CaptureManifest {
            version: 1,
            identity: identity(),
            compression: "gzip".into(),
            chunk_expanded_bytes: 3,
            metadata_fingerprint: "a".repeat(64),
            source_fingerprint: "b".repeat(64),
            streams: Vec::new(),
        };
        let plan = UploadPlan {
            identity: identity(),
            manifest_sha256: "c".repeat(64),
            plan_id: "plan".into(),
            chunks: Vec::new(),
            required_transfer_bytes: 3,
            reused_bytes: 0,
        };
        let key = ChunkKey {
            stream_id: "stream".into(),
            index: 0,
        };
        let chunk = Chunk {
            index: 0,
            expanded_bytes: 3,
            expanded_sha256: "d".repeat(64),
            compressed_bytes: 3,
            compressed_sha256: "e".repeat(64),
        };
        let mut reader = ChunkReader {
            bytes: Cursor::new(b"abc"),
            allowed: &allowed,
        };
        assert_eq!(
            transport.upload_part("reservation", &manifest, &plan, &key, &chunk, &mut reader),
            Err(TransportError::Rejected)
        );
        assert_eq!(
            reader.bytes.position(),
            if allowed_at_start { 3 } else { 0 }
        );
        assert_eq!(
            object_storage.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
        assert_eq!(
            worker.join().unwrap().line,
            "POST /v1/captures/capture-synthetic/part-urls HTTP/1.1"
        );
    }
}

#[test]
fn cloud_upload_separates_local_authority_loss_from_account_loss() {
    use super::super::upload::HttpTransport;
    use antiburn_cloud_capture::TransportError;
    use std::cell::Cell;

    let directory = tempfile::tempdir().unwrap();
    let origin = "http://127.0.0.1:1";
    let mut engine = connected(directory.path(), origin);
    let account_current = Cell::new(true);
    let content_current = Cell::new(true);
    let account = || account_current.get();
    let content = || content_current.get();
    let source_allowed = || {
        content_current.set(false);
        true
    };
    let transport = HttpTransport::new(&mut engine, &account, &content, origin, None)
        .with_source_authority(&source_allowed);
    assert_eq!(
        transport.check_source_authority(),
        Err(TransportError::Rejected)
    );
    account_current.set(false);
    assert_eq!(
        transport.check_source_authority(),
        Err(TransportError::Unauthorized)
    );
}

#[test]
fn cloud_upload_rejects_finalization_and_saved_replay_when_source_proof_is_lost() {
    use super::super::upload::{Failure, HttpTransport};
    use antiburn_cloud_capture::TransportError;

    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None)
        .with_source_authority(&|| false);
    let manifest = CaptureManifest {
        version: 1,
        identity: identity(),
        compression: "gzip".into(),
        chunk_expanded_bytes: 3,
        metadata_fingerprint: "a".repeat(64),
        source_fingerprint: "b".repeat(64),
        streams: Vec::new(),
    };
    let plan = UploadPlan {
        identity: identity(),
        manifest_sha256: "c".repeat(64),
        plan_id: "synthetic-plan".into(),
        chunks: Vec::new(),
        required_transfer_bytes: 0,
        reused_bytes: 0,
    };
    transport.failure = Some(Failure::Conflict);
    assert_eq!(
        transport.complete("reservation", &manifest, &plan),
        Err(TransportError::Rejected)
    );
    assert_eq!(transport.failure, Some(Failure::Rejected));
    assert_eq!(
        transport.replay_saved_finalization("reservation", &manifest, &plan),
        Err(TransportError::Rejected)
    );
    assert_eq!(
        listener.accept().unwrap_err().kind(),
        std::io::ErrorKind::WouldBlock
    );
}

#[test]
fn cloud_execution_http_only_exact_reserve_error_establishes_source_suppression() {
    use super::super::upload::{Failure, HttpTransport, Source};
    let valid = serde_json::json!({
        "code": "source_suppressed", "retryable": false,
        "message": "This session was deleted from Cloud. It will not upload again automatically.",
        "request_id": "synthetic-request",
    });
    for (body, expected) in [
        (valid.clone(), Failure::SourceSuppressed),
        (
            serde_json::json!({
                "code": "source_suppressed", "retryable": false,
                "message": "This session was deleted from Cloud.", "requestId": "synthetic-request",
            }),
            Failure::Conflict,
        ),
        (
            {
                let mut value = valid.clone();
                value["retryable"] = true.into();
                value
            },
            Failure::Conflict,
        ),
        (
            {
                let mut value = valid.clone();
                value["code"] = "capture_conflict".into();
                value
            },
            Failure::Conflict,
        ),
        (
            {
                let mut value = valid.clone();
                value["message"] = "A different safe explanation.".into();
                value
            },
            Failure::SourceSuppressed,
        ),
        (
            serde_json::json!({"code":"source_suppressed","retryable":false}),
            Failure::Conflict,
        ),
    ] {
        let (origin, worker) = server(409, body.to_string(), "");
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(
            &mut engine,
            &|| true,
            &|| true,
            &origin,
            Some(Source {
                agent: "claude-code",
                source_format: "ClaudeJsonl",
                native_session_id: "session".into(),
            }),
        );
        assert!(transport.reserve(&identity(), 100).is_err());
        assert_eq!(transport.failure, Some(expected));
        worker.join().unwrap();
    }
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let worker = std::thread::spawn(move || {
        let body = valid.to_string();
        let mut requests = Vec::new();
        for _ in 0..2 {
            let (mut stream, _) = listener.accept().unwrap();
            requests.push(read_request(&mut stream));
            write!(stream, "HTTP/1.1 409 Conflict\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
        }
        requests
    });
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
    let manifest = CaptureManifest {
        version: 1,
        identity: identity(),
        compression: "gzip-mtime0-os255-level6".into(),
        chunk_expanded_bytes: 8 * 1024 * 1024,
        metadata_fingerprint: "a".repeat(64),
        source_fingerprint: "b".repeat(64),
        streams: Vec::new(),
    };
    let plan = UploadPlan {
        identity: identity(),
        manifest_sha256: "a".repeat(64),
        plan_id: "synthetic-plan".into(),
        chunks: Vec::new(),
        required_transfer_bytes: 0,
        reused_bytes: 0,
    };
    assert!(transport.status("reservation", &manifest, &plan).is_err());
    assert_eq!(transport.failure, Some(Failure::Conflict));
    let requests = worker.join().unwrap();
    assert!(
        requests[0]
            .line
            .starts_with("GET /v1/captures/capture-synthetic?")
    );
    assert_eq!(
        requests[1].line,
        "POST /v1/captures/capture-synthetic/renew-lease HTTP/1.1"
    );
}

#[test]
fn cloud_execution_http_missing_endpoint_and_redirect_do_not_claim_reservation() {
    use super::super::upload::{Failure, HttpTransport, Source};
    for (status, expected) in [(404, Failure::Unavailable), (302, Failure::Rejected)] {
        let (origin, server) = server(status, "{}".into(), "Location: http://127.0.0.1:1/leak\r\n");
        let directory = tempfile::tempdir().unwrap();
        let mut engine = connected(directory.path(), &origin);
        let mut transport = HttpTransport::new(
            &mut engine,
            &|| true,
            &|| true,
            &origin,
            Some(Source {
                agent: "opencode",
                source_format: "OpenCodeSqliteV2",
                native_session_id: "session".into(),
            }),
        );
        assert!(transport.reserve(&identity(), 100).is_err());
        assert_eq!(transport.failure, Some(expected));
        assert_eq!(server.join().unwrap().line, "POST /v1/captures HTTP/1.1");
    }
}

#[test]
fn cloud_execution_http_saved_part_has_signed_checksum_length_and_no_api_bearer() {
    use super::super::upload::HttpTransport;
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let bytes = b"synthetic saved gzip body";
    let digest = Sha256::digest(bytes);
    let checksum = base64::engine::general_purpose::STANDARD.encode(digest);
    let hash = digest
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let (object_origin, object_server) = server(200, String::new(), "");
    let (origin, api_server) = server(200, serde_json::json!({
        "url": format!("{object_origin}/object?partNumber=1&uploadId=synthetic"),
        "part_number": 1,
        "headers": {"content-length": bytes.len().to_string(), "x-amz-checksum-sha256": checksum},
        "future_part_data": {"version": 2},
    }).to_string(), "");
    let directory = tempfile::tempdir().unwrap();
    let mut engine = connected(directory.path(), &origin);
    let mut transport = HttpTransport::new(&mut engine, &|| true, &|| true, &origin, None);
    let manifest = CaptureManifest {
        version: 1,
        identity: identity(),
        compression: "gzip-mtime0-os255-level6".into(),
        chunk_expanded_bytes: 8 * 1024 * 1024,
        metadata_fingerprint: "a".repeat(64),
        source_fingerprint: "b".repeat(64),
        streams: Vec::new(),
    };
    let plan = UploadPlan {
        identity: identity(),
        manifest_sha256: manifest.sha256().unwrap(),
        plan_id: "plan".into(),
        chunks: Vec::new(),
        required_transfer_bytes: bytes.len() as u64,
        reused_bytes: 0,
    };
    let chunk = Chunk {
        index: 0,
        expanded_bytes: 1,
        expanded_sha256: "a".repeat(64),
        compressed_bytes: bytes.len() as u64,
        compressed_sha256: hash,
    };
    let key = ChunkKey {
        stream_id: "transcript".into(),
        index: 0,
    };
    transport
        .upload_part(
            "reservation",
            &manifest,
            &plan,
            &key,
            &chunk,
            &mut bytes.as_slice(),
        )
        .unwrap();
    let api = api_server.join().unwrap();
    assert_eq!(
        api.line,
        "POST /v1/captures/capture-synthetic/part-urls HTTP/1.1"
    );
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&api.body).unwrap(),
        serde_json::json!({
            "reservation_id": "reservation", "manifest_sha256": plan.manifest_sha256, "plan_id": "plan", "key": key,
        })
    );
    let object = object_server.join().unwrap();
    assert_eq!(
        object.line,
        "PUT /object?partNumber=1&uploadId=synthetic HTTP/1.1"
    );
    assert_eq!(object.body, bytes);
    assert!(!object.headers.contains_key("authorization"));
    assert!(!object.headers.contains_key("cookie"));
    assert!(!object.headers.contains_key("origin"));
    assert_eq!(object.headers.get("x-amz-checksum-sha256"), Some(&checksum));
}

#[cfg(unix)]
fn upload_plan(manifest: &CaptureManifest) -> UploadPlan {
    use antiburn_cloud_capture::{ChunkDisposition, PlannedChunk};
    UploadPlan {
        identity: manifest.identity.clone(),
        manifest_sha256: manifest.sha256().unwrap(),
        plan_id: "plan".into(),
        chunks: manifest
            .chunks()
            .map(|(key, chunk)| PlannedChunk {
                key,
                compressed_sha256: chunk.compressed_sha256.clone(),
                disposition: ChunkDisposition::Upload,
            })
            .collect(),
        required_transfer_bytes: manifest
            .chunks()
            .map(|(_, chunk)| chunk.compressed_bytes)
            .sum(),
        reused_bytes: 0,
    }
}

/// Serve public capture types over loopback without using any provider account.
#[cfg(unix)]
fn capture_service() -> (String, JoinHandle<usize>) {
    use antiburn_cloud_capture::{PartReceipt, ServerStatus};
    use base64::Engine as _;
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    listener.set_nonblocking(true).unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let service_origin = origin.clone();
    let worker = std::thread::spawn(move || {
        let mut manifest: Option<CaptureManifest> = None;
        let mut plan: Option<UploadPlan> = None;
        let mut receipts = Vec::<PartReceipt>::new();
        let mut pending_part: Option<ChunkKey> = None;
        let mut finalized = false;
        for count in 0..64 {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error)
                        if error.kind() == std::io::ErrorKind::WouldBlock
                            && Instant::now() < deadline =>
                    {
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("synthetic service accept failed: {:?}", error.kind()),
                }
            };
            let request = read_request(&mut stream);
            let object = request.line.starts_with("PUT /object?");
            let (_, path) = request.line.split_once(' ').unwrap();
            assert!(object || path == "/v1/captures HTTP/1.1" || path.starts_with("/v1/captures/"));
            assert_eq!(request.headers.contains_key("authorization"), !object);
            assert!(!request.headers.contains_key("cookie"));
            assert!(!request.headers.contains_key("origin"));
            let input: serde_json::Value = if object || request.body.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::from_slice(&request.body).unwrap()
            };
            let (status, body) = if request.line == "POST /v1/captures HTTP/1.1" {
                assert_eq!(input["agent"], "claude-code");
                (200, serde_json::json!({"reservation_id":"reservation"}))
            } else if request.line.contains("/manifest ") {
                let incoming: CaptureManifest =
                    serde_json::from_value(input["manifest"].clone()).unwrap();
                if let Some(saved) = &manifest {
                    assert_eq!(saved, &incoming);
                }
                let value = upload_plan(&incoming);
                manifest = Some(incoming);
                plan = Some(value.clone());
                (200, serde_json::to_value(value).unwrap())
            } else if request.line.starts_with("GET ") {
                let saved = manifest.as_ref().unwrap();
                let digest = saved.sha256().unwrap();
                assert_eq!(
                    request.line,
                    format!(
                        "GET /v1/captures/{}?plan_id=plan&manifest_sha256={digest} HTTP/1.1",
                        saved.identity.capture_id
                    )
                );
                let value = ServerStatus {
                    identity: saved.identity.clone(),
                    manifest_sha256: digest,
                    plan_id: "plan".into(),
                    uploaded_parts: receipts.clone(),
                    integrity_accepted: finalized,
                };
                (200, serde_json::to_value(value).unwrap())
            } else if request.line.contains("/part-urls ") {
                let key: ChunkKey = serde_json::from_value(input["key"].clone()).unwrap();
                let chunk = manifest.as_ref().unwrap().chunk(&key).unwrap();
                let digest = (0..64)
                    .step_by(2)
                    .map(|index| {
                        u8::from_str_radix(&chunk.compressed_sha256[index..index + 2], 16).unwrap()
                    })
                    .collect::<Vec<_>>();
                pending_part = Some(key);
                (
                    200,
                    serde_json::json!({
                        "url": format!("{service_origin}/object?partNumber=1&uploadId=synthetic"),
                        "part_number": 1, "headers": {
                            "content-length": chunk.compressed_bytes.to_string(),
                            "x-amz-checksum-sha256": base64::engine::general_purpose::STANDARD.encode(digest),
                        },
                    }),
                )
            } else if object {
                use sha2::{Digest, Sha256};
                let key = pending_part.take().unwrap();
                let chunk = manifest.as_ref().unwrap().chunk(&key).unwrap();
                assert_eq!(request.body.len() as u64, chunk.compressed_bytes);
                let digest = Sha256::digest(&request.body)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect::<String>();
                assert_eq!(digest, chunk.compressed_sha256);
                receipts.push(PartReceipt {
                    key,
                    compressed_sha256: digest,
                });
                (200, serde_json::Value::Null)
            } else if request.line.contains("/finalize ") {
                let plan = plan.as_ref().unwrap();
                assert_eq!(receipts.len(), plan.chunks.len());
                finalized = true;
                (
                    202,
                    serde_json::json!({
                        "operation_id": "synthetic-operation",
                        "status_url": format!(
                            "/v1/captures/{}?plan_id={}&manifest_sha256={}",
                            plan.identity.capture_id, plan.plan_id, plan.manifest_sha256
                        ),
                    }),
                )
            } else {
                panic!("unexpected synthetic service route");
            };
            let accepted = body["integrity_accepted"] == true;
            let body = body.to_string();
            write!(stream, "HTTP/1.1 {status} Synthetic\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}", body.len()).unwrap();
            if accepted {
                return count + 1;
            }
        }
        panic!("synthetic service request bound exceeded");
    });
    (origin, worker)
}

#[cfg(unix)]
#[test]
fn cloud_execution_http_spool_resume_and_accepted_transaction_survive_restart() {
    use super::super::upload::{HttpTransport, Source};
    use crate::store::{
        Store,
        cloud_capture::{SourceKind, SourceSelection, sync::ProjectSelection},
    };
    use antiburn_cloud_capture::{CaptureState, Limits, MetadataSections, Spool, discover_claude};
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let root = base.join("desktop-sources");
    let project = base.join("project");
    std::fs::create_dir(&root).unwrap();
    std::fs::create_dir(&project).unwrap();
    let transcript = root.join("session.jsonl");
    let mut file = std::fs::File::create(&transcript).unwrap();
    let record = format!(
        "{}\n",
        serde_json::json!({
            "sessionId": "session", "cwd": project, "type": "user", "version": "2.1.55",
            "message": {"role":"user","content":"x".repeat(48 * 1024)},
        })
    );
    let mut size = 0;
    while size <= 2 * antiburn_cloud_capture::CHUNK_BYTES {
        file.write_all(record.as_bytes()).unwrap();
        size += record.len() as u64;
    }
    drop(file);
    let store = Store::open(&base).unwrap();
    store.initialize_cloud_setup().unwrap();
    let (origin, service) = capture_service();
    let policy = store
        .save_cloud_sync_policy(
            "synthetic-user",
            "synthetic-personal",
            &origin,
            &[SourceSelection {
                source_kind: SourceKind::ClaudeJsonl,
                path: root.to_str().unwrap().into(),
            }],
            &[ProjectSelection {
                source_kind: SourceKind::ClaudeJsonl,
                source_path: root.to_str().unwrap().into(),
                project_path: project.to_str().unwrap().into(),
            }],
            &std::collections::BTreeMap::new(),
        )
        .unwrap();
    let candidate = discover_claude(&root, &Limits::default())
        .unwrap()
        .remove(0);
    let candidate = antiburn_cloud_capture::ProjectSelection::new(vec![project.clone()])
        .unwrap()
        .admit(&candidate)
        .unwrap()
        .unwrap()
        .in_source_scope(&policy.roots[0].source_scope_id)
        .unwrap();
    let job = store
        .enqueue_cloud_sync(
            &policy,
            &policy.roots[0].source_scope_id,
            project.to_str().unwrap(),
            candidate.source_id(),
            "observation",
        )
        .unwrap()
        .unwrap();
    let mut engine = connected(&base, &origin);
    let mut spool = Spool::open(&base.join("spool"), Limits::default()).unwrap();
    let mut transport = HttpTransport::new(
        &mut engine,
        &|| true,
        &|| true,
        &origin,
        Some(Source::from_candidate(&candidate)),
    );
    let entry = spool
        .capture(
            job.identity.clone(),
            &candidate,
            MetadataSections::new(),
            &mut transport,
        )
        .unwrap();
    assert_eq!(entry.state, CaptureState::Queued);
    let native = &entry.manifest.as_ref().unwrap().streams[0];
    assert_eq!(native.expanded_bytes, size);
    assert_eq!(native.chunks.len(), 3);
    std::fs::remove_file(transcript).unwrap();
    drop(spool);
    let mut spool = Spool::open(&base.join("spool"), Limits::default()).unwrap();
    let accepted = (0..8)
        .find_map(|_| {
            let step = spool.resume_step(&job.identity, &mut transport).unwrap();
            (step.entry.state == CaptureState::Accepted).then_some(step.entry)
        })
        .expect("bounded capture must become accepted");
    assert_eq!(spool.entries().unwrap().len(), 1);
    store.accept_cloud_sync(&accepted).unwrap();
    spool.acknowledge_accepted(&job.identity).unwrap();
    assert!(spool.entries().unwrap().is_empty());
    assert!(service.join().unwrap() > 5);
    drop(store);
    let store = Store::open(&base).unwrap();
    store.initialize_cloud_setup().unwrap();
    assert_eq!(
        store
            .cloud_sync_source(
                &job.identity.account_id,
                &job.identity.destination_id,
                &origin,
                &job.identity.source_id
            )
            .unwrap()
            .unwrap()
            .fingerprint,
        accepted.accepted_source_fingerprint()
    );
}
