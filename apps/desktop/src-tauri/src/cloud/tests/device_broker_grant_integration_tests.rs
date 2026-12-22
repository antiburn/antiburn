use super::{CLI_SCOPE, Engine, token_response};
use crate::cloud::{
    auth::{
        CAPTURE_AND_SESSION_SCOPE, CAPTURE_SESSION_AND_MEMBERS_SCOPE, Config, Credential,
        HttpTransport,
    },
    device_broker::serve_test_engine,
    http_tests::serve_one,
};
use serde_json::{Value, json};
use std::{net::TcpListener, process::Command, sync::Arc};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

fn profile() -> tempfile::TempDir {
    #[cfg(unix)]
    let root = std::fs::canonicalize("/tmp").unwrap();
    #[cfg(windows)]
    let root = std::env::temp_dir();
    tempfile::tempdir_in(root).unwrap()
}

#[tokio::test]
async fn broker_distinguishes_a_rejected_grant_from_a_recoverable_mint_401() {
    const PERSONAL: &str = "81000000-0000-4000-8000-000000000001";
    for refresh_status in [401, 200] {
        let root = profile();
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut engine = Engine::with_test_cli_grant(root.path(), CAPTURE_AND_SESSION_SCOPE);
        engine.config = Config::parse(&origin, &origin);
        engine.transport = Arc::new(HttpTransport);
        let access = Arc::get_mut(engine.access.as_mut().unwrap()).unwrap();
        access.session.resource = origin.clone();
        access.session.iss = origin.clone();
        access.session.workspace.id = PERSONAL.into();
        let saved = Credential {
            version: 1,
            epoch: access.epoch.clone(),
            issuer: origin.clone(),
            resource: origin.clone(),
            refresh_token: "synthetic-refresh".into(),
            next_refresh_token: None,
            session: access.session.clone(),
            replacement: None,
            logout_only: false,
        };
        engine.vault.write(Some(&saved)).unwrap();
        let engine = engine.with_refresh_tokens(|| Ok("synthetic-fresh-refresh".into()));

        let http = std::thread::spawn(move || {
            let rejection = "private-synthetic-body".to_owned();
            let mint = serve_one(&listener, Some((401, rejection.clone())));
            assert_eq!(mint.line, "POST /v1/devices/grants/current/token HTTP/1.1");
            assert_eq!(
                mint.header("authorization"),
                Some("Bearer synthetic-access")
            );

            let account = saved.session;
            let mut session = json!({
                "user_id": account.user.id, "grant_id": account.grant_id,
                "scope": account.scope, "resource": account.resource, "iss": account.iss,
                "grant_expires_at": "1970-01-01T02:46:40Z",
            });
            let token = if refresh_status == 200 {
                let mut token = session.clone();
                token["access_token"] = json!("synthetic-fresh-bearer");
                token["refresh_token"] = json!("synthetic-fresh-refresh");
                token["token_type"] = json!("Bearer");
                token["expires_in"] = json!(60);
                token.to_string()
            } else {
                rejection
            };
            let refresh = serve_one(&listener, Some((refresh_status, token)));
            assert_eq!(refresh.line, "POST /v1/devices/token HTTP/1.1");
            assert_eq!(refresh.header("authorization"), None);
            assert_eq!(
                serde_json::from_slice::<Value>(&refresh.body).unwrap(),
                json!({
                    "grant_type":"refresh_token",
                    "refresh_token":"synthetic-refresh",
                    "next_refresh_token":"synthetic-fresh-refresh",
                }),
            );
            if refresh_status == 200 {
                session["device_name"] = json!(account.device_name);
                session["access_expires_at"] = json!("1970-01-01T00:01:01Z");
                let workspaces = json!({"workspaces":[{
                    "workspace_id": PERSONAL, "name":"Personal", "type":"personal",
                    "membership_generation":null, "identities":[],
                }]});
                for (line, body) in [
                    (
                        "GET /v1/devices/grants/current HTTP/1.1",
                        session.to_string(),
                    ),
                    (
                        "GET /v1/captures/destinations HTTP/1.1",
                        workspaces.to_string(),
                    ),
                    (
                        "POST /v1/devices/grants/current/token HTTP/1.1",
                        token_response(CLI_SCOPE, "synthetic-child"),
                    ),
                ] {
                    let request = serve_one(&listener, Some((200, body)));
                    assert_eq!(request.line, line);
                    assert_eq!(
                        request.header("authorization"),
                        Some("Bearer synthetic-fresh-bearer")
                    );
                }
            }
        });
        let broker = serve_test_engine(root.path(), engine);
        let read = || async {
            #[cfg(unix)]
            let mut stream = tokio::net::UnixStream::connect(root.path().join("cloud-device.sock"))
                .await
                .unwrap();
            #[cfg(windows)]
            let mut stream = crate::cloud::device_broker::test_client(root.path());
            stream.write_all(b"device-read-session-v1\n").await.unwrap();
            let mut bytes = Vec::new();
            stream.read_to_end(&mut bytes).await.unwrap();
            serde_json::from_slice::<Value>(&bytes).unwrap()
        };
        assert_eq!(read().await, json!({"status":"unavailable"}));
        let expected = if refresh_status == 401 {
            json!({"status":"reauth_required"})
        } else {
            json!({"origin":origin,"read_token":"synthetic-child","personal_workspace_id":PERSONAL})
        };
        assert_eq!(read().await, expected);
        http.join().unwrap();
        broker.abort();
    }
}

/// Exercise the CLI process, local broker, grant engine and HTTP requests together.
/// The HTTP peer simulates workspace permission.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn cli_search_uses_only_the_requested_child_and_fails_closed_on_bad_echo() {
    let Some(binary) = std::env::var_os("ANTIBURN_TEST_CLI") else {
        assert!(
            !cfg!(windows) || std::env::var_os("GITHUB_ACTIONS").is_none(),
            "Windows validation requires the Cloud CLI in ANTIBURN_TEST_CLI"
        );
        return;
    };
    const PERSONAL: &str = "81000000-0000-4000-8000-000000000001";
    const TEAM: &str = "81000000-0000-4000-8000-000000000002";
    const AUTHOR: &str = "81000000-0000-4000-8000-000000000003";
    for (parent, by_name, bad_echo) in [
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, true, false),
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, false, false),
        (CAPTURE_AND_SESSION_SCOPE, true, false),
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, true, true),
    ] {
        let missing_members = by_name && parent == CAPTURE_AND_SESSION_SCOPE;
        let root = profile();
        let data = root.path().join("ai.antiburn.desktop");
        std::fs::create_dir(&data).unwrap();
        let store = crate::store::Store::open(&data).unwrap();
        store.lock().execute("INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,first_seen_at,last_seen_at,updated_at_epoch) VALUES ('native','claude-code','needle','file','/synthetic/needle','synthetic','synthetic',1)", []).unwrap();
        let config = root.path().join("cli.json");
        std::fs::write(&config, json!({"data_root":root.path(), "database_filename":crate::store::database_path(&data).file_name().unwrap().to_str().unwrap()}).to_string()).unwrap();
        let command = |args: &[&str]| {
            Command::new(&binary)
                .arg("--config")
                .arg(&config)
                .args(args)
                .output()
                .unwrap()
        };
        let local = command(&["search", "needle", "--source", "local", "--json"]);
        assert!(
            local.status.success(),
            "{}",
            String::from_utf8_lossy(&local.stderr)
        );
        let response: Value = serde_json::from_slice(&local.stdout).unwrap();
        assert_eq!(response["source"], "local");
        assert_eq!(response["items"][0]["identity"]["session_id"], "needle");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut engine = Engine::with_test_cli_grant(root.path(), parent);
        let access = Arc::get_mut(engine.access.as_mut().unwrap()).unwrap();
        access.session.resource = origin.clone();
        access.session.iss = origin.clone();
        access.session.workspace.id = PERSONAL.into();
        engine.config = Config::parse(&origin, &origin);
        let broker = serve_test_engine(&data, engine);
        let http = std::thread::spawn(move || {
            let mint = |scope: &str, token: &str| {
                let echo = if bad_echo { "capture:write" } else { scope };
                let request = serve_one(&listener, Some((200, token_response(echo, token))));
                assert_eq!(
                    request.line,
                    "POST /v1/devices/grants/current/token HTTP/1.1"
                );
                assert_eq!(
                    request.header("authorization"),
                    Some("Bearer synthetic-access")
                );
                assert_eq!(
                    serde_json::from_slice::<Value>(&request.body).unwrap(),
                    json!({"scope":scope})
                );
            };
            mint(CLI_SCOPE, "synthetic-sessions");
            if bad_echo || missing_members {
                return;
            }
            if by_name {
                mint("members:read", "synthetic-members");
                let directory = json!({
                    "items": [{"user_id": AUTHOR, "display_name": "Alex"}],
                    "page": {"limit": 100, "next_cursor": null, "previous_cursor": null}
                });
                let members = serve_one(&listener, Some((200, directory.to_string())));
                assert_eq!(
                    members.line,
                    format!("POST /v1/workspaces/{TEAM}/members/search HTTP/1.1")
                );
                assert_eq!(
                    members.header("authorization"),
                    Some("Bearer synthetic-members")
                );
                assert_eq!(
                    serde_json::from_slice::<Value>(&members.body).unwrap(),
                    json!({"name_prefix": "Alex", "limit": 100})
                );
            }
            let page = json!({
                "schema_version": 2, "workspace_id": TEAM,
                "index_coverage": "complete", "catalog_coverage": null,
                "items": [], "page": {"limit": 20, "next_cursor": null, "previous_cursor": null}
            });
            let search = serve_one(&listener, Some((200, page.to_string())));
            assert_eq!(
                search.line,
                format!("POST /v1/workspaces/{TEAM}/sessions/search HTTP/1.1")
            );
            assert_eq!(
                search.header("authorization"),
                Some("Bearer synthetic-sessions")
            );
            let search_body: Value = serde_json::from_slice(&search.body).unwrap();
            assert_eq!(search_body["limit"], 20);
            assert_eq!(search_body["author_id"], AUTHOR);
            assert!(search_body.get("author_name").is_none());
        });
        let result = if bad_echo {
            command(&["search", "needle", "--json"])
        } else {
            let (flag, value) = if by_name {
                ("--author-name", "Alex")
            } else {
                ("--author-id", AUTHOR)
            };
            command(&["search", "--workspace", TEAM, flag, value, "--json"])
        };
        if bad_echo || missing_members {
            let expected = if bad_echo {
                "temporarily_unavailable"
            } else {
                "approval_required"
            };
            assert!(!result.status.success());
            assert!(result.stdout.is_empty());
            assert!(String::from_utf8_lossy(&result.stderr).contains(expected));
        } else {
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&result.stdout).unwrap()["items"],
                json!([])
            );
        }
        http.join().unwrap();
        broker.abort();
    }
}
