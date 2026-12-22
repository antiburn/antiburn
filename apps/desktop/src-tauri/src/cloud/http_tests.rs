use super::auth::{Config, Failure, HttpTransport, TokenRequest, Transport};
use std::{
    io::{ErrorKind, Read, Write},
    net::TcpListener,
    thread::JoinHandle,
    time::{Duration, Instant},
};

pub(super) struct Request {
    pub(super) line: String,
    headers: Vec<(String, String)>,
    pub(super) body: Vec<u8>,
}

impl Request {
    pub(super) fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn native_only(&self) {
        assert!(self.header("cookie").is_none());
        assert!(self.header("origin").is_none());
    }
}

pub(super) fn server(status: u16, body: &str) -> (Config, JoinHandle<Request>) {
    server_with_reply(Some((status, body)))
}

pub(super) fn server_with_reply(reply: Option<(u16, &str)>) -> (Config, JoinHandle<Request>) {
    let (config, listener) = server_listener();
    let reply = reply.map(|(status, body)| (status, body.to_owned()));
    let worker = std::thread::spawn(move || serve_one(&listener, reply));
    (config, worker)
}

fn server_listener() -> (Config, TcpListener) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}/", listener.local_addr().unwrap());
    let origin = url::Url::parse(&origin).unwrap();
    let mut config = Config::parse("https://api.example", "https://api.example").unwrap();
    config.authorization = origin.join("devices/authorize/account").unwrap();
    config.token = origin.join("v1/devices/token").unwrap();
    config.session = origin.join("v1/devices/grants/current").unwrap();
    config.workspaces = origin.join("v1/captures/destinations").unwrap();
    config.revocation = origin.join("v1/devices/grants/current/revoke").unwrap();
    (config, listener)
}

pub(super) fn serve_one(listener: &TcpListener, reply: Option<(u16, String)>) -> Request {
    serve_with_headers(listener, reply, "")
}

fn serve_with_headers(
    listener: &TcpListener,
    reply: Option<(u16, String)>,
    extra: &str,
) -> Request {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == ErrorKind::WouldBlock && Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(error) => panic!("No synthetic HTTP request before deadline: {error}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(3)))
        .unwrap();
    let request = read_request(&mut stream);
    if let Some((status, body)) = reply {
        write!(
                stream,
                "HTTP/1.1 {status} Synthetic\r\n{extra}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
    }
    request
}

fn read_request(stream: &mut std::net::TcpStream) -> Request {
    let mut bytes = Vec::new();
    while !bytes.ends_with(b"\r\n\r\n") {
        assert!(bytes.len() < 16_384);
        let mut byte = [0];
        stream.read_exact(&mut byte).unwrap();
        bytes.push(byte[0]);
    }
    let text = String::from_utf8(bytes).unwrap();
    let mut lines = text.split("\r\n");
    let line = lines.next().unwrap().to_owned();
    let headers = lines
        .filter(|line| !line.is_empty())
        .map(|line| {
            let (key, value) = line.split_once(':').unwrap();
            (key.to_ascii_lowercase(), value.trim().to_owned())
        })
        .collect::<Vec<_>>();
    let length = headers
        .iter()
        .find(|(key, _)| key == "content-length")
        .map_or(0, |(_, value)| value.parse::<usize>().unwrap());
    assert!(length < 16_384);
    let mut request_body = vec![0; length];
    stream.read_exact(&mut request_body).unwrap();
    Request {
        line,
        headers,
        body: request_body,
    }
}

#[test]
fn workspace_checks_share_one_connection_and_replace_the_bearer() {
    let (config, listener) = server_listener();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        drop(listener);
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        for (token, status) in [("first", 200), ("second", 200), ("second", 401)] {
            let request = read_request(&mut stream);
            request.native_only();
            assert_eq!(request.line, "GET /v1/captures/destinations HTTP/1.1");
            assert!(request.header("authorization") == Some(format!("Bearer {token}").as_str()));
            let body = r#"{"workspaces":[]}"#;
            write!(
                stream,
                "HTTP/1.1 {status} Synthetic\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
        }
    });
    HttpTransport.workspaces(&config, "first").unwrap();
    HttpTransport.workspaces(&config.clone(), "second").unwrap();
    let mut invalid = config.clone();
    invalid.workspaces.set_username("invalid").unwrap();
    assert!(matches!(
        HttpTransport.workspaces(&invalid, "second"),
        Err(Failure::Unavailable)
    ));
    assert!(matches!(
        HttpTransport.workspaces(&config, "second"),
        Err(Failure::ReauthRequired)
    ));
    worker.join().unwrap();
}

#[test]
fn retry_after_does_not_turn_a_dispatched_exchange_into_a_pre_send_failure() {
    for status in [408, 429, 503] {
        let (config, listener) = server_listener();
        let worker = std::thread::spawn(move || {
            serve_with_headers(
                &listener,
                Some((status, "{}".to_owned())),
                if status == 429 {
                    "Date: Wed, 21 Oct 2015 07:28:00 GMT\r\nRetry-After: Wed, 21 Oct 2015 07:38:00 GMT\r\n"
                } else {
                    "Retry-After: 600\r\n"
                },
            )
        });
        let failure = HttpTransport
            .exchange(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic-refresh",
                    next_refresh_token: "synthetic-next",
                },
            )
            .err();
        assert_eq!(
            failure,
            Some(Failure::Temporary {
                status,
                retry_after: Some(600)
            })
        );
        assert_eq!(
            worker.join().unwrap().line,
            "POST /v1/devices/token HTTP/1.1"
        );
    }
}

#[test]
fn cloud_http_workspace_list_projects_only_one_verified_github_organization_per_team() {
    use serde_json::json;

    let identity = json!({
        "provider":"github", "authority":"https://github.com",
        "subject":"12345", "metadata": {"kind":"organization", "login":"Example-Org"},
    });
    let single = json!([identity]);
    let changed_field = |field: &str, value| {
        let mut changed = identity.clone();
        *changed.pointer_mut(field).unwrap() = value;
        changed
    };
    let other_provider = changed_field("/provider", json!("future-provider"));
    let other_kind = changed_field("/metadata/kind", json!("future-kind"));
    let invalid_login = changed_field("/metadata/login", json!("example-org/repo"));
    let entries = [
        ("team", single.clone(), true),
        ("personal", single, false),
        ("team", json!([identity, identity]), false),
        ("team", json!(null), false),
        ("team", identity.clone(), false),
        (
            "team",
            json!([changed_field("/authority", json!("https://other.example"))]),
            false,
        ),
        ("team", json!([other_provider]), false),
        ("team", json!([other_kind]), false),
        (
            "team",
            json!([changed_field("/subject", json!(12345))]),
            false,
        ),
        (
            "team",
            json!([changed_field("/subject", json!(" "))]),
            false,
        ),
        ("team", json!([invalid_login]), false),
        ("team", json!([identity, invalid_login]), false),
        (
            "team",
            json!([identity, changed_field("/subject", json!(12345))]),
            false,
        ),
        ("team", json!([other_provider, identity, other_kind]), true),
        (
            "team",
            json!([{
                "provider":"github", "authority":"https://github.com", "subject":"12345",
                "login":"Example-Org"
            }]),
            false,
        ),
        (
            "team",
            json!([changed_field("/metadata", json!({"kind": "organization"}))]),
            false,
        ),
        (
            "team",
            json!([changed_field(
                "/metadata",
                json!(["organization", "example-org"])
            )]),
            false,
        ),
        (
            "team",
            json!([[
                "github",
                {"kind": "organization", "login": "example-org"},
                "https://github.com",
                "12345"
            ]]),
            false,
        ),
        (
            "team",
            json!([{
                "provider":"github", "authority":"https://github.com", "subject":"12345",
                "metadata":{"kind":"organization","login":"Example-Org","future_metadata":true},
                "future_identity_data":{"version": 2}
            }]),
            true,
        ),
    ];
    let workspaces = entries
        .iter()
        .enumerate()
        .map(|(index, (kind, identities, _))| {
            json!({
                "workspace_id": format!("12345678-1234-1234-1234-{index:012x}"),
                "name": "Workspace",
                "type": kind,
                "membership_generation": (*kind == "team").then_some("opaque"),
                "identities": identities,
                "github_organization": "old-org",
                "future_workspace_data": {"version": 2}
            })
        })
        .collect::<Vec<_>>();
    let (config, worker) = server(
        200,
        &json!({ "workspaces": workspaces, "future_list_data": {} }).to_string(),
    );
    let workspaces = HttpTransport
        .workspaces(&config, "synthetic-access")
        .unwrap();
    assert_eq!(workspaces.len(), entries.len());
    let expected = json!({"subject": "12345", "login": "example-org"});
    for (index, (workspace, (_, _, verified))) in workspaces.into_iter().zip(entries).enumerate() {
        let dto = serde_json::to_value(workspace).unwrap();
        assert_eq!(
            dto.get("githubOrganization"),
            verified.then_some(&expected),
            "workspace {index}"
        );
        assert!(dto.get("identities").is_none());
        assert!(dto.get("membershipGeneration").is_none());
    }
    let request = worker.join().unwrap();
    assert_eq!(request.line, "GET /v1/captures/destinations HTTP/1.1");
    assert_eq!(
        request.header("authorization"),
        Some("Bearer synthetic-access")
    );
    assert!(request.header("antiburn-workspace-metadata").is_none());
}

#[test]
fn cloud_http_skips_deep_malformed_identity_metadata_without_losing_workspaces() {
    let nested = format!("{}null{}", "[".repeat(256), "]".repeat(256));
    let list = format!(
        r#"{{"workspaces":[
            {{"workspace_id":"12345678-1234-1234-1234-123456789abc","name":"Team","type":"team",
              "membership_generation":"opaque","identities":[{nested},
                {{"provider":"github","authority":"https://github.com","subject":"42",
                   "metadata":{{"kind":"organization","login":"example-org","future":{nested}}}}}
              ]}},
            {{"workspace_id":"12345678-1234-1234-1234-123456789abd","name":"Other","type":"team",
              "membership_generation":"opaque","identities":{nested}}}
        ]}}"#,
    );
    let (config, worker) = server(200, &list);
    let workspaces = HttpTransport
        .workspaces(&config, "synthetic-access")
        .unwrap();
    assert_eq!(workspaces.len(), 2);
    let team = serde_json::to_value(&workspaces[0]).unwrap();
    assert_eq!(
        team["githubOrganization"],
        serde_json::json!({"subject":"42", "login":"example-org"}),
    );
    assert!(workspaces[1].github_organization.is_none());
    worker.join().unwrap();
}

#[test]
fn cloud_http_workspace_list_uses_only_the_current_bearer() {
    let (config, worker) = server(
        200,
        r#"{"workspaces":[{"workspace_id":"12345678-1234-1234-1234-123456789abc","name":"Example","type":"team","membership_generation":"opaque-generation"}]}"#,
    );
    let workspaces = HttpTransport
        .workspaces(&config, "synthetic-access")
        .unwrap();
    assert_eq!(
        workspaces[0].workspace.id,
        "12345678-1234-1234-1234-123456789abc"
    );
    assert_eq!(
        workspaces[0].workspace.kind,
        super::auth::WorkspaceKind::Team
    );
    assert_eq!(
        workspaces[0].membership_generation.as_deref(),
        Some("opaque-generation")
    );
    assert!(workspaces[0].github_organization.is_none());
    let request = worker.join().unwrap();
    assert_eq!(request.line, "GET /v1/captures/destinations HTTP/1.1");
    assert_eq!(
        request.header("authorization"),
        Some("Bearer synthetic-access")
    );
    assert!(request.header("antiburn-workspace-metadata").is_none());
    assert!(request.body.is_empty());
    request.native_only();

    for (status, failure) in [
        (400, Failure::InvalidResponse),
        (401, Failure::ReauthRequired),
        (403, Failure::Rejected),
        (404, Failure::Unavailable),
        (
            503,
            Failure::Temporary {
                status: 503,
                retry_after: None,
            },
        ),
    ] {
        let (config, worker) = server(status, "{}");
        assert_eq!(
            HttpTransport.workspaces(&config, "synthetic-access"),
            Err(failure)
        );
        worker.join().unwrap();
    }

    let (config, worker) = server(
        200,
        r#"{"workspaces":[{"workspace_id":"12345678-1234-1234-1234-123456789abc","name":"A","type":"personal","membership_generation":null},{"workspace_id":"12345678-1234-1234-1234-123456789abc","name":"B","type":"team","membership_generation":"opaque-generation"}]}"#,
    );
    assert_eq!(
        HttpTransport.workspaces(&config, "synthetic-access"),
        Err(Failure::InvalidResponse)
    );
    worker.join().unwrap();
}

#[test]
fn cloud_http_code_exchange_sends_only_first_party_json_proof() {
    let (config, worker) = server(400, "{}");
    assert!(matches!(
        HttpTransport.exchange(
            &config,
            &TokenRequest::AuthorizationCode {
                code: "synthetic-code",
                code_verifier: "synthetic-verifier",
            },
        ),
        Err(Failure::Rejected)
    ));
    let request = worker.join().unwrap();
    assert_eq!(request.line, "POST /v1/devices/token HTTP/1.1");
    request.native_only();
    assert!(request.header("authorization").is_none());
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
        serde_json::json!({
            "grant_type": "authorization_code",
            "code": "synthetic-code",
            "code_verifier": "synthetic-verifier",
        })
    );
}

#[test]
fn cloud_http_refresh_sends_only_first_party_json_proof() {
    let (config, worker) = server(401, "{}");
    assert!(matches!(
        HttpTransport.exchange(
            &config,
            &TokenRequest::RefreshToken {
                refresh_token: "synthetic-refresh",
                next_refresh_token: "synthetic-next",
            },
        ),
        Err(Failure::Rejected)
    ));
    let request = worker.join().unwrap();
    assert_eq!(request.line, "POST /v1/devices/token HTTP/1.1");
    request.native_only();
    assert!(request.header("authorization").is_none());
    assert_eq!(request.header("content-type"), Some("application/json"));
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
        serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": "synthetic-refresh",
            "next_refresh_token": "synthetic-next"
        })
    );
}

#[test]
fn cloud_http_refresh_distinguishes_connection_failure_from_a_lost_reply() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut config = Config::parse("https://api.example", "https://api.example").unwrap();
    config.token = format!("http://{}/v1/devices/token", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    drop(listener);
    assert!(matches!(
        HttpTransport.exchange(
            &config,
            &TokenRequest::RefreshToken {
                refresh_token: "synthetic-refresh",
                next_refresh_token: "synthetic-next",
            },
        ),
        Err(Failure::OfflineBeforeSend)
    ));

    let (config, worker) = server_with_reply(None);
    assert!(matches!(
        HttpTransport.exchange(
            &config,
            &TokenRequest::RefreshToken {
                refresh_token: "synthetic-refresh",
                next_refresh_token: "synthetic-next",
            },
        ),
        Err(Failure::Offline)
    ));
    let request = worker.join().unwrap();
    assert_eq!(request.line, "POST /v1/devices/token HTTP/1.1");
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
        serde_json::json!({
            "grant_type": "refresh_token",
            "refresh_token": "synthetic-refresh",
            "next_refresh_token": "synthetic-next"
        })
    );
}

#[test]
fn cloud_http_session_sends_only_the_access_bearer() {
    for (status, failure) in [(401, Failure::ReauthRequired), (403, Failure::Rejected)] {
        let (config, worker) = server(status, "{}");
        assert_eq!(
            HttpTransport.session(&config, "synthetic-access").err(),
            Some(failure)
        );
        let request = worker.join().unwrap();
        assert_eq!(request.line, "GET /v1/devices/grants/current HTTP/1.1");
        request.native_only();
        assert!(request.header("antiburn-device-metadata").is_none());
        assert_eq!(
            request.header("authorization"),
            Some("Bearer synthetic-access")
        );
        assert!(request.body.is_empty());
    }
}

#[test]
fn cloud_http_logout_sends_only_refresh_proof_and_requires_synchronous_204() {
    for status in [204, 200, 202, 302, 401, 503] {
        let (config, worker) = server(status, "");
        assert_eq!(
            HttpTransport.revoke(&config, "synthetic-refresh").is_ok(),
            status == 204
        );
        let request = worker.join().unwrap();
        assert_eq!(
            request.line,
            "POST /v1/devices/grants/current/revoke HTTP/1.1"
        );
        request.native_only();
        assert!(request.header("authorization").is_none());
        assert_eq!(request.header("content-type"), Some("application/json"));
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&request.body).unwrap(),
            serde_json::json!({ "refresh_token": "synthetic-refresh" })
        );
    }
}

fn token_json() -> serde_json::Value {
    serde_json::json!({
        "access_token": "synthetic-desktop-access",
        "refresh_token": "synthetic-desktop-refresh",
        "token_type": "Bearer", "expires_in": 60,
        "grant_id": "grant-synthetic", "user_id": "account-synthetic",
        "grant_expires_at": "1970-01-01T02:46:40Z",
        "scope": "capture:write", "resource": "https://api.example",
        "iss": "https://api.example"
    })
}

fn session_json() -> serde_json::Value {
    serde_json::json!({
        "user_id": "account-synthetic", "display_name": null,
        "grant_id": "grant-synthetic", "device_name": "Example desktop",
        "scope": "capture:write", "resource": "https://api.example",
        "grant_expires_at": "1970-01-01T02:46:40Z",
        "access_expires_at": "1970-01-01T00:03:00Z",
        "iss": "https://api.example"
    })
}

#[cfg(feature = "analytics")]
#[test]
fn cloud_http_profile_is_optional_and_never_enters_saved_or_display_identity() {
    use crate::analytics::identify::Profile;
    let mut body = session_json();
    body["email"] = serde_json::json!("contact@example.test");
    body["email_verified"] = serde_json::json!(false);
    body["identities"] = serde_json::json!({"github":{"username":"private-handle"}});
    body["time_zone"] = serde_json::json!("Australia/Brisbane");
    body["time_zone_unset"] = serde_json::json!(false);
    body["desktop_approved"] = serde_json::json!(false);
    let (config, worker) = server(200, &body.to_string());
    let account = HttpTransport.session(&config, "synthetic-access").unwrap();
    assert_eq!(
        account
            .profile
            .traits(account.display_name.as_deref())
            .fields(),
        &serde_json::json!({
            "email": "contact@example.test",
            "email_verified": false,
            "email_verified_at": null,
            "identity_github": "private-handle",
            "timezone": "Australia/Brisbane",
            "desktop_approved": false,
        })
    );
    worker.join().unwrap();
    let session = account
        .with_personal(super::auth::Workspace {
            id: "personal".into(),
            name: "Personal".into(),
            kind: super::auth::WorkspaceKind::Personal,
        })
        .unwrap();
    let identity = super::auth::Identity::from(&session);
    for data in [
        serde_json::to_string(&session).unwrap(),
        format!("{session:?}"),
        serde_json::to_string(&identity).unwrap(),
    ] {
        for forbidden in [
            "contact@example.test",
            "private-handle",
            "Australia/Brisbane",
            "desktop_approved",
            "email_verified",
        ] {
            assert!(!data.contains(forbidden));
        }
    }
    let nested = format!("{}null{}", "[".repeat(256), "]".repeat(256));
    let body = format!(
        r#"{{"identities":{nested},{}"#,
        &session_json().to_string()[1..]
    );
    let (config, worker) = server(200, &body);
    let account = HttpTransport.session(&config, "synthetic-access").unwrap();
    assert!(account.profile.traits(None) == Profile::default().traits(None));
    worker.join().unwrap();
}

#[test]
fn cloud_http_session_accepts_only_csp_avatar_urls_without_changing_grant_binding() {
    let tokens: super::auth::Tokens = serde_json::from_value(token_json()).unwrap();
    let valid = "https://avatars.githubusercontent.com/u/42?v=4&s=128";
    for (avatar, expected) in [
        (None, None),
        (Some(serde_json::Value::Null), None),
        (Some(42.into()), None),
        (
            Some("https://avatars.githubusercontent.com/u/42?v=4".into()),
            Some(valid),
        ),
        (
            Some("https://avatars.githubusercontent.com/u/42?s=1024&v=4&%73=256".into()),
            Some(valid),
        ),
        (
            Some("http://avatars.githubusercontent.com/u/42".into()),
            None,
        ),
        (
            Some("https://avatars.githubusercontent.com.example/u/42".into()),
            None,
        ),
        (
            Some("https://user@avatars.githubusercontent.com/u/42".into()),
            None,
        ),
        (
            Some("https://avatars.githubusercontent.com:8443/u/42".into()),
            None,
        ),
        (
            Some("https://avatars.githubusercontent.com/u/../42".into()),
            None,
        ),
        (
            Some("https://avatars.githubusercontent.com/42".into()),
            None,
        ),
    ] {
        let mut body = session_json();
        if let Some(avatar) = avatar {
            body["avatar_url"] = avatar;
        }
        let (config, worker) = server(200, &body.to_string());
        let session = HttpTransport.session(&config, "synthetic-access").unwrap();
        assert!(tokens.matches_session(&session));
        let session = session
            .with_personal(super::auth::Workspace {
                id: "personal".into(),
                name: "Personal".into(),
                kind: super::auth::WorkspaceKind::Personal,
            })
            .unwrap();
        let identity = super::auth::Identity::from(&session);
        assert_eq!(
            serde_json::to_value(identity).unwrap()["avatarUrl"],
            serde_json::json!(expected),
            "{body}",
        );
        worker.join().unwrap();
    }
}

#[test]
fn cloud_http_ignores_deep_malformed_avatar_metadata_without_losing_the_grant() {
    let nested = format!("{}null{}", "[".repeat(256), "]".repeat(256));
    let session = session_json().to_string();
    let body = format!(r#"{{"avatar_url":{nested},{}"#, &session[1..]);
    let (config, worker) = server(200, &body);
    let tokens: super::auth::Tokens = serde_json::from_value(token_json()).unwrap();
    let session = HttpTransport.session(&config, "synthetic-access").unwrap();
    assert!(tokens.matches_session(&session));
    assert!(session.avatar_url.is_none());
    worker.join().unwrap();
}

#[test]
fn cloud_http_frozen_token_and_flat_session_responses_bind_exact_authority() {
    let (config, worker) = server(200, &token_json().to_string());
    let tokens = HttpTransport
        .exchange(
            &config,
            &TokenRequest::AuthorizationCode {
                code: "synthetic",
                code_verifier: "synthetic",
            },
        )
        .unwrap();
    worker.join().unwrap().native_only();
    tokens.validate(&config, 100).unwrap();
    let (config, worker) = server(200, &session_json().to_string());
    let session = HttpTransport
        .session(&config, &tokens.access_token)
        .unwrap();
    worker.join().unwrap().native_only();
    assert!(tokens.matches_session(&session));
    assert_eq!(session.display_name, None);
    assert_eq!(session.access_expires_at, "1970-01-01T00:03:00Z");
    for field in [
        "grant_id",
        "user_id",
        "scope",
        "resource",
        "iss",
        "grant_expires_at",
    ] {
        let mut changed = token_json();
        changed[field] = "different".into();
        let changed: super::auth::Tokens = serde_json::from_value(changed).unwrap();
        assert!(!changed.matches_session(&session), "{field}");
    }
}

#[test]
fn cloud_http_returns_decoded_logout_proof_before_authority_validation() {
    use super::auth::{Callback, Vault};
    use super::{engine::Engine, state::StateStore, tests::MemoryVault};
    use std::sync::Arc;

    for (field, invalid) in [
        ("expires_in", serde_json::json!(0)),
        ("expires_in", serde_json::json!(901)),
        ("workspace_id", serde_json::json!("legacy")),
        ("workspace", serde_json::json!({"id":"legacy"})),
    ] {
        let mut body = token_json();
        body[field] = invalid;
        let proof = body["refresh_token"].clone();
        let (config, listener) = server_listener();
        let worker = std::thread::spawn(move || {
            let exchange = serve_one(&listener, Some((200, body.to_string())));
            let revoke = serve_one(&listener, Some((204, String::new())));
            (exchange, revoke)
        });
        let directory = tempfile::tempdir().unwrap();
        let vault = Arc::new(MemoryVault::default());
        let mut engine = Engine::new(
            Some(config),
            Box::new(vault.clone()),
            Box::new(HttpTransport),
            StateStore::new(directory.path()),
        );
        let (_, _listener, attempt) = engine.begin(100, 0).unwrap();
        assert_eq!(
            engine.callback(&attempt, Callback::Code("synthetic".into()), 101, || true),
            Err(Failure::ReauthRequired)
        );
        let (exchange, revoke) = worker.join().unwrap();
        exchange.native_only();
        revoke.native_only();
        assert_eq!(
            revoke.line,
            "POST /v1/devices/grants/current/revoke HTTP/1.1"
        );
        assert_eq!(
            serde_json::from_slice::<serde_json::Value>(&revoke.body).unwrap(),
            serde_json::json!({ "refresh_token": proof })
        );
        assert!(engine.session().is_none());
        assert!(vault.read().unwrap().is_none());
    }
}

#[test]
fn cloud_http_rejects_unusable_proof_and_old_or_malformed_session_shapes() {
    for body in [
        {
            let mut body = token_json();
            body["expires_in"] = (-1).into();
            body
        },
        {
            let mut body = token_json();
            body["refresh_token"] = "".into();
            body
        },
    ] {
        let (config, worker) = server(200, &body.to_string());
        assert!(matches!(
            HttpTransport.exchange(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic",
                    next_refresh_token: "synthetic-next",
                }
            ),
            Err(Failure::InvalidResponse)
        ));
        worker.join().unwrap();
    }
    for body in [
        serde_json::json!({"user":{"id":"old"},"device_id":"old"}),
        {
            let mut value = session_json();
            value["grant_expires_at"] = "not-a-deadline".into();
            value
        },
        {
            let mut value = session_json();
            value["access_expires_at"] = 100.into();
            value
        },
    ] {
        let (config, worker) = server(200, &body.to_string());
        assert!(matches!(
            HttpTransport.session(&config, "synthetic"),
            Err(Failure::InvalidResponse)
        ));
        worker.join().unwrap();
    }
}

#[test]
fn refresh_diagnostics_classify_http_and_body_failures_without_sensitive_data() {
    use super::auth::ExchangeCause;
    let mut invalid_proof = token_json();
    invalid_proof["refresh_token"] = "".into();
    for (status, body, cause, failure) in [
        (
            401,
            "private server details".into(),
            ExchangeCause::HttpStatus,
            Failure::Rejected,
        ),
        (
            503,
            "private server details".into(),
            ExchangeCause::HttpStatus,
            Failure::Temporary {
                status: 503,
                retry_after: None,
            },
        ),
        (
            200,
            "secret invalid json".into(),
            ExchangeCause::ResponseDecode,
            Failure::InvalidResponse,
        ),
        (
            200,
            "x".repeat(65_537),
            ExchangeCause::ResponseTooLarge,
            Failure::InvalidResponse,
        ),
        (
            200,
            invalid_proof.to_string(),
            ExchangeCause::InvalidRefreshProof,
            Failure::InvalidResponse,
        ),
    ] {
        let (config, worker) = server(status, &body);
        let mut diagnostic = None;
        let result = HttpTransport.exchange_diagnosed(
            &config,
            &TokenRequest::RefreshToken {
                refresh_token: "synthetic-private-refresh",
                next_refresh_token: "synthetic-next",
            },
            &mut diagnostic,
        );
        assert_eq!(result.err(), Some(failure));
        let diagnostic = diagnostic.unwrap();
        assert_eq!(diagnostic.cause, cause);
        assert_eq!(diagnostic.status, Some(status));
        let rendered = format!("{diagnostic:?}");
        for sensitive in [
            "private",
            "secret",
            "127.0.0.1",
            "synthetic-private-refresh",
        ] {
            assert!(!rendered.contains(sensitive));
        }
        assert!(!cause.label().is_empty());
        worker.join().unwrap().native_only();
    }
}

#[test]
fn refresh_diagnostics_keep_connect_failures_safe_to_retry() {
    use super::auth::ExchangeCause;
    let (config, listener) = server_listener();
    drop(listener);
    let mut diagnostic = None;
    assert_eq!(
        HttpTransport
            .exchange_diagnosed(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic-private-refresh",
                    next_refresh_token: "synthetic-next",
                },
                &mut diagnostic
            )
            .err(),
        Some(Failure::OfflineBeforeSend)
    );
    assert_eq!(diagnostic.unwrap().cause, ExchangeCause::Connect);
    assert_eq!(diagnostic.unwrap().status, None);
}

#[test]
fn refresh_diagnostics_keep_lost_responses_uncertain() {
    use super::auth::ExchangeCause;
    let (config, worker) = server_with_reply(None);
    let mut diagnostic = None;
    assert_eq!(
        HttpTransport
            .exchange_diagnosed(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic-private-refresh",
                    next_refresh_token: "synthetic-next",
                },
                &mut diagnostic
            )
            .err(),
        Some(Failure::Offline)
    );
    assert_eq!(diagnostic.unwrap().cause, ExchangeCause::Transport);
    assert_eq!(diagnostic.unwrap().status, None);
    worker.join().unwrap().native_only();
}

#[test]
fn refresh_diagnostics_distinguish_response_reads_from_dispatch() {
    use super::auth::ExchangeCause;
    use std::io::BufRead;
    let (config, listener) = server_listener();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut reader = std::io::BufReader::new(&mut stream);
        let mut length = 0;
        loop {
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            if line == "\r\n" {
                break;
            }
            if let Some(value) = line.to_ascii_lowercase().strip_prefix("content-length:") {
                length = value.trim().parse::<usize>().unwrap();
            }
        }
        let mut body = vec![0; length];
        reader.read_exact(&mut body).unwrap();
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\nConnection: close\r\n\r\n{")
            .unwrap();
    });
    let mut diagnostic = None;
    assert_eq!(
        HttpTransport
            .exchange_diagnosed(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic-private-refresh",
                    next_refresh_token: "synthetic-next",
                },
                &mut diagnostic
            )
            .err(),
        Some(Failure::Offline)
    );
    assert_eq!(diagnostic.unwrap().cause, ExchangeCause::ResponseRead);
    assert_eq!(diagnostic.unwrap().status, Some(200));
    worker.join().unwrap();
}

#[test]
fn refresh_diagnostics_classify_client_setup_without_sending_proof() {
    use super::auth::ExchangeCause;
    let mut config = Config::parse("https://api.example", "https://api.example").unwrap();
    config.token = url::Url::parse("http://invalid.example/token").unwrap();
    let mut diagnostic = None;
    assert_eq!(
        HttpTransport
            .exchange_diagnosed(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic-private-refresh",
                    next_refresh_token: "synthetic-next",
                },
                &mut diagnostic
            )
            .err(),
        Some(Failure::Unavailable)
    );
    assert_eq!(diagnostic.unwrap().cause, ExchangeCause::ClientSetup);
    assert_eq!(diagnostic.unwrap().status, None);
}
