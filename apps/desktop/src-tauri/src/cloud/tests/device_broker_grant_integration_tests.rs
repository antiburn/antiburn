use super::{AUTHOR_SCOPE, CLI_SCOPE, Engine, token_response};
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
            session: access.session.clone(),
            replacement: None,
            logout_only: false,
        };
        engine.vault.write(Some(&saved)).unwrap();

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
                json!({"grant_type":"refresh_token","refresh_token":"synthetic-refresh"}),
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
#[ignore = "Set ANTIBURN_TEST_CLI to the Cloud-enabled debug executable"]
async fn cli_search_uses_only_the_requested_child_and_fails_closed_on_bad_echo() {
    let binary = std::env::var_os("ANTIBURN_TEST_CLI").expect("set ANTIBURN_TEST_CLI");
    const PERSONAL: &str = "81000000-0000-4000-8000-000000000001";
    const TEAM: &str = "81000000-0000-4000-8000-000000000002";
    const AUTHOR: &str = "81000000-0000-4000-8000-000000000003";
    for (parent, directory_allowed, bad_echo) in [
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, true, false),
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, false, false),
        (CAPTURE_AND_SESSION_SCOPE, true, false),
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, true, true),
    ] {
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
        assert_eq!(response["sessions"][0]["identity"]["session_id"], "needle");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let mut engine = Engine::with_test_cli_grant(root.path(), parent);
        let access = Arc::get_mut(engine.access.as_mut().unwrap()).unwrap();
        access.session.resource = origin.clone();
        access.session.iss = origin.clone();
        access.session.workspace.id = PERSONAL.into();
        engine.config = Config::parse(&origin, &origin);
        let broker = serve_test_engine(&data, engine);
        let has_members = parent == CAPTURE_SESSION_AND_MEMBERS_SCOPE;
        let applied = directory_allowed && has_members;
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
            if bad_echo {
                return;
            }
            if applied {
                mint("members:read", "synthetic-members");
                let page = json!({"items":[{"user_id":AUTHOR,"display_name":"Alex"}],
                    "page":{"size":100,"next_cursor":null,"previous_cursor":null,"total_count":null}});
                let members = serve_one(&listener, Some((200, page.to_string())));
                assert_eq!(
                    members.line,
                    format!("POST /v1/workspaces/{TEAM}/members/search HTTP/1.1")
                );
                assert_eq!(
                    members.header("authorization"),
                    Some("Bearer synthetic-members")
                );
            }

            // Only the older search API needs a new token for its author filter.
            let route = format!("POST /v1/workspaces/{TEAM}/sessions/search HTTP/1.1");
            let flat = serve_one(
                &listener,
                Some((400, json!({"code":"invalid_query"}).to_string())),
            );
            assert_eq!(flat.line, route);
            assert_eq!(
                flat.header("authorization"),
                Some("Bearer synthetic-sessions")
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&flat.body).unwrap()["author_id"],
                AUTHOR
            );
            mint(
                if has_members { AUTHOR_SCOPE } else { CLI_SCOPE },
                "synthetic-child",
            );
            let page = json!({"items":[],"page":{"size":20,"next_cursor":null,"previous_cursor":null,"total_count":null},"author_filter_applied":applied,"rank_version":1});
            let search = serve_one(&listener, Some((200, page.to_string())));
            assert_eq!(search.line, route);
            assert_eq!(
                search.header("authorization"),
                Some("Bearer synthetic-child")
            );
            let search_body: Value = serde_json::from_slice(&search.body).unwrap();
            assert_eq!(search_body["page"]["size"], 20);
            assert_eq!(search_body["filter"]["author"], json!({"id":AUTHOR}));
        });
        if bad_echo {
            let result = command(&["search", "needle", "--json"]);
            assert!(!result.status.success());
            assert!(result.stdout.is_empty());
            assert!(
                String::from_utf8(result.stderr)
                    .unwrap()
                    .contains("temporarily_unavailable")
            );
        } else if applied {
            let result = command(&[
                "search",
                "--workspace",
                TEAM,
                "--author-name",
                "Alex",
                "--json",
            ]);
            assert!(
                result.status.success(),
                "{}",
                String::from_utf8_lossy(&result.stderr)
            );
            assert_eq!(
                serde_json::from_slice::<Value>(&result.stdout).unwrap()["author_filter_applied"],
                true
            );
        } else {
            let result = command(&[
                "search",
                "--workspace",
                TEAM,
                "--author-id",
                AUTHOR,
                "--json",
            ]);
            assert!(!result.status.success());
            assert!(result.stdout.is_empty());
            assert!(String::from_utf8_lossy(&result.stderr).contains("author_filter_unavailable"));
        }
        http.join().unwrap();
        broker.abort();
    }
}
