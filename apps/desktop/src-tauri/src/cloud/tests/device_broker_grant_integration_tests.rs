use super::{AUTHOR_SCOPE, CLI_SCOPE, Engine, token_response};
use crate::cloud::{
    auth::{CAPTURE_AND_SESSION_SCOPE, CAPTURE_SESSION_AND_MEMBERS_SCOPE, Config},
    device_broker::serve_test_engine,
    http_tests::serve_one,
};
use serde_json::{Value, json};
use std::{net::TcpListener, process::Command, sync::Arc};

/// Exercise the CLI process, local socket, grant engine and HTTP requests together.
/// The HTTP peer simulates workspace permission.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Set ANTIBURN_TEST_CLI to the Cloud-enabled debug executable"]
async fn cli_search_uses_only_the_requested_child_and_fails_closed_on_bad_echo() {
    let binary = std::env::var_os("ANTIBURN_TEST_CLI").expect("set ANTIBURN_TEST_CLI");
    const PERSONAL: &str = "81000000-0000-4000-8000-000000000001";
    const TEAM: &str = "81000000-0000-4000-8000-000000000002";
    for (parent, directory_allowed, bad_echo) in [
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, true, false),
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, false, false),
        (CAPTURE_AND_SESSION_SCOPE, true, false),
        (CAPTURE_SESSION_AND_MEMBERS_SCOPE, true, true),
    ] {
        let root = tempfile::tempdir_in(std::fs::canonicalize("/tmp").unwrap()).unwrap();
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
        assert_eq!(
            serde_json::from_slice::<Value>(&local.stdout).unwrap()["sessions"][0]["local"]["identity"]
                ["session_id"],
            "needle"
        );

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
            let child = if !bad_echo && parent == CAPTURE_SESSION_AND_MEMBERS_SCOPE {
                AUTHOR_SCOPE
            } else {
                CLI_SCOPE
            };
            let echo = if bad_echo { "capture:write" } else { child };
            let mint = serve_one(
                &listener,
                Some((200, token_response(echo, "synthetic-child"))),
            );
            assert_eq!(mint.line, "POST /v1/devices/grants/current/token HTTP/1.1");
            assert_eq!(
                mint.header("authorization"),
                Some("Bearer synthetic-access")
            );
            let requested: Value = serde_json::from_slice(&mint.body).unwrap();
            assert_eq!(requested, json!({"scope":child}));
            if !bad_echo {
                let applied = directory_allowed && requested["scope"] == AUTHOR_SCOPE;
                let page = json!({"items":[],"page":{"size":20,"next_cursor":null,"previous_cursor":null,"total_count":null},"author_filter_applied":applied,"rank_version":1});
                let search = serve_one(&listener, Some((200, page.to_string())));
                assert_eq!(
                    search.line,
                    format!("POST /v1/workspaces/{TEAM}/sessions/search HTTP/1.1")
                );
                assert_eq!(
                    search.header("authorization"),
                    Some("Bearer synthetic-child")
                );
                let search_body: Value = serde_json::from_slice(&search.body).unwrap();
                assert_eq!(search_body["page"]["size"], 20);
                assert_eq!(search_body["filter"]["author"], json!({"name":"Alex"}));
            }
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
        } else {
            let result = command(&[
                "search",
                "--workspace",
                TEAM,
                "--author-name",
                "Alex",
                "--json",
            ]);
            assert!(result.status.success(), "{:?}", result.stderr);
            assert_eq!(
                serde_json::from_slice::<Value>(&result.stdout).unwrap()["author_filter_applied"],
                directory_allowed && parent == CAPTURE_SESSION_AND_MEMBERS_SCOPE
            );
        }
        http.join().unwrap();
        broker.abort();
    }
}
