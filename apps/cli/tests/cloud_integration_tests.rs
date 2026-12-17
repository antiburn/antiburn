#![cfg(all(feature = "cloud", debug_assertions, unix))]

use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::mpsc,
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::TempDir;

#[path = "cloud_integration_tests/document_views.rs"]
mod document_views;
#[path = "cloud_integration_tests/full.rs"]
mod full;
#[path = "cloud_integration_tests/read_json.rs"]
mod read_json;
#[path = "cloud_integration_tests/session_fields.rs"]
mod session_fields;

const WORKSPACE: &str = "18bb7532-8c59-45bc-b4b7-fc11ad27c5c1";
const SESSION: &str = "be5fdb34-fd2d-4aad-a1ac-9369a4ca5a15";
const OTHER: &str = "2f22d7cc-0b57-4080-a61a-0bd01e6a56bd";
const THIRD: &str = "ba31b6f6-6541-4767-91ab-b22b68c760dd";
const REVISION: &str = "e352e672-d152-4e97-a063-428bdeefb26a";
const KEY: &str = "synthetic-device-read-token";
const ROUTE_PREFIX: &str = "/v1/workspaces";
const EVIDENCE_BYTES: usize = 128 * 1024;

struct Fixture {
    root: TempDir,
    config: PathBuf,
    origin: String,
}

impl Fixture {
    fn new(origin: &str) -> Self {
        let root = tempfile::tempdir_in(std::fs::canonicalize("/tmp").unwrap()).unwrap();
        std::fs::create_dir(root.path().join("ai.antiburn.desktop")).unwrap();
        let config = root.path().join("cli.json");
        std::fs::write(
            &config,
            json!({
                "data_root": root.path(),
                "cloud": {"workspace_id": WORKSPACE}
            })
            .to_string(),
        )
        .unwrap();
        Self {
            root,
            config,
            origin: origin.into(),
        }
    }

    fn command(&self) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_antiburn-cli"));
        command.arg("--config").arg(&self.config);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_connected(self.command().args(args).arg("--json"))
    }

    fn run_connected(&self, command: &mut Command) -> Output {
        self.run_with_broker_reply(command, self.connected_reply())
    }

    fn connected_reply(&self) -> Value {
        json!({
            "origin": self.origin,
            "read_token": KEY,
            "personal_workspace_id": WORKSPACE
        })
    }

    fn run_with_broker_reply(&self, command: &mut Command, body: Value) -> Output {
        let data = self.root.path().join("ai.antiburn.desktop");
        Self::run_with_broker(command, &data, body)
    }

    fn run_with_broker(command: &mut Command, data: &Path, body: Value) -> Output {
        Self::run_with_scope(command, data, body, "device-read-session-v1\n")
    }

    fn run_with_scope(
        command: &mut Command,
        data: &Path,
        body: Value,
        request_line: &str,
    ) -> Output {
        Self::run_with_scopes(command, data, &[(request_line, body)])
    }

    fn run_with_scopes(command: &mut Command, data: &Path, replies: &[(&str, Value)]) -> Output {
        Self::with_broker(data, replies, || command.output()).unwrap()
    }

    fn render(&self, args: &[&str]) -> String {
        use clap::Parser;
        let cli = antiburn_cli::cli::Cli::try_parse_from(
            ["antiburn", "--config", self.config.to_str().unwrap()]
                .into_iter()
                .chain(args.iter().copied()),
        )
        .unwrap();
        let data = self.root.path().join("ai.antiburn.desktop");
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let response = Self::with_broker(
            &data,
            &[("device-read-session-v1\n", self.connected_reply())],
            || runtime.block_on(antiburn_cli::run(cli)),
        )
        .unwrap();
        let mut output = Vec::new();
        runtime.block_on(response.write(&mut output)).unwrap();
        String::from_utf8(output).unwrap()
    }

    fn with_broker<T>(data: &Path, replies: &[(&str, Value)], run: impl FnOnce() -> T) -> T {
        let path = data.join("cloud-device.sock");
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let output = thread::scope(|scope| {
            let (running, finished) = mpsc::channel::<()>();
            scope.spawn(move || {
                let mut replies = replies.iter();
                let mut next = replies.next();
                while let Some((request_line, body)) = next {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            let mut request = String::new();
                            BufReader::new(&stream).read_line(&mut request).unwrap();
                            assert_eq!(&request, request_line);
                            writeln!(stream, "{body}").unwrap();
                            next = replies.next();
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            if matches!(
                                finished.recv_timeout(Duration::from_millis(1)),
                                Err(mpsc::RecvTimeoutError::Disconnected)
                            ) {
                                break;
                            }
                        }
                        Err(error) => panic!("{error}"),
                    }
                }
            });
            let output = run();
            drop(running);
            output
        });
        std::fs::remove_file(path).unwrap();
        output
    }

    fn set_cloud_option(&self, field: &str, value: Value) {
        let mut config: Value =
            serde_json::from_slice(&std::fs::read(&self.config).unwrap()).unwrap();
        config["cloud"][field] = value;
        std::fs::write(&self.config, config.to_string()).unwrap();
    }

    fn local_database(&self, origin: &str) -> PathBuf {
        let directory = self.root.path().join("ai.antiburn.desktop");
        let database = directory.join("antiburn.sqlite3");
        let db = Connection::open(&database).unwrap();
        db.execute_batch(
            "CREATE TABLE session (
                 environment_key TEXT NOT NULL, agent TEXT NOT NULL, session_id TEXT NOT NULL,
                 title TEXT, title_source TEXT, updated_at_epoch INTEGER,
                 source_kind TEXT, source_label TEXT, source_format TEXT,
                 PRIMARY KEY(environment_key, agent, session_id)
             ) STRICT;
               CREATE TABLE cloud_sync_service_scope (
                 account_id TEXT NOT NULL,
                 destination_id TEXT NOT NULL,
                 resource_origin TEXT NOT NULL,
                 source_kind TEXT NOT NULL,
                 root_path TEXT NOT NULL,
                 source_scope_id TEXT NOT NULL UNIQUE,
                 PRIMARY KEY(account_id, destination_id, resource_origin, source_kind, root_path)
              ) STRICT;
              CREATE TABLE cloud_sync_source (
                 account_id TEXT NOT NULL,
                 destination_id TEXT NOT NULL,
                 source_id TEXT NOT NULL,
                 record_json TEXT NOT NULL CHECK(length(record_json) <= 16384),
                 PRIMARY KEY(account_id, destination_id, source_id)
             ) STRICT;",
        )
        .unwrap();
        let project = self.root.path().join("project");
        for (environment, id, title, time) in [
            ("native", "sample-one", "Proven local", Some(30)),
            ("wsl:synthetic", "sample-one", "Different source", Some(20)),
            ("native", "sample-two", "Unproven local", Some(15)),
            ("native", "sample-three", "Old receipt", None),
            ("native", SESSION, "Local only", None),
        ] {
            let source = project.join(format!("{id}.jsonl"));
            db.execute(
                "INSERT INTO session VALUES (?1, 'claude-code', ?2, ?3, 'explicit', ?4, 'file', ?5, '\"claude_jsonl\"')",
                params![environment, id, title, time, source.to_str().unwrap()],
            )
            .unwrap();
        }
        db.execute(
            r#"INSERT INTO cloud_sync_service_scope VALUES
                 ('synthetic-owner', ?1, ?2, '"claude_jsonl"', ?3, 'scope')"#,
            params![WORKSPACE, origin, project.to_str().unwrap()],
        )
        .unwrap();
        for (id, receipt_origin, observed) in [
            ("scope/sample-one", origin, true),
            ("scope/sample-two", "https://192.0.2.1", true),
            ("scope/sample-three", origin, false),
        ] {
            insert_receipt(&db, id, receipt_origin, observed);
        }
        database
    }
}

#[test]
fn rejects_a_legacy_broker_reply_with_full_device_proof() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    let output = fixture.run_with_broker_reply(
        fixture
            .command()
            .args(["search", "test", "--source", "cloud"]),
        json!({
            "origin": fixture.origin,
            "access_token": "synthetic-full-device-bearer",
            "personal_workspace_id": WORKSPACE
        }),
    );
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    assert_eq!(
        String::from_utf8_lossy(&output.stderr).trim(),
        "antiburn: could not read the local device connection"
    );
}

fn insert_receipt(db: &Connection, id: &str, origin: &str, observed: bool) {
    let mut record = json!({
        "resource_origin": origin,
        "fingerprint": {
            "account_id": "synthetic-owner",
            "destination_id": WORKSPACE,
            "source_id": id,
            "source_fingerprint": "b".repeat(64),
        },
        "suppressed": false,
    });
    if observed {
        record["observation_key"] = json!("synthetic-observation");
    }
    db.execute(
        "INSERT INTO cloud_sync_source VALUES ('synthetic-owner', ?1, ?2, ?3)",
        params![WORKSPACE, id, record.to_string()],
    )
    .unwrap();
}

fn serve(response: String) -> (String, JoinHandle<Vec<String>>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    (origin, serve_on(listener, response))
}

fn serve_on(listener: TcpListener, response: String) -> JoinHandle<Vec<String>> {
    serve_with(listener, move |stream| {
        stream.write_all(response.as_bytes()).unwrap();
    })
}

fn serve_with(
    listener: TcpListener,
    respond: impl FnOnce(&mut TcpStream) + Send + 'static,
) -> JoinHandle<Vec<String>> {
    serve_request(listener, move |stream, _| respond(stream))
}

fn serve_request(
    listener: TcpListener,
    respond: impl FnOnce(&mut TcpStream, Vec<u8>) + Send + 'static,
) -> JoinHandle<Vec<String>> {
    thread::spawn(move || handle_request(&listener, respond))
}

fn handle_request(
    listener: &TcpListener,
    respond: impl FnOnce(&mut TcpStream, Vec<u8>),
) -> Vec<String> {
    listener.set_nonblocking(true).unwrap();
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut stream = loop {
        match listener.accept() {
            Ok((stream, _)) => break stream,
            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                assert!(Instant::now() < deadline, "Cloud request did not arrive");
                thread::park_timeout(Duration::from_millis(1));
            }
            Err(error) => panic!("{error}"),
        }
    };
    stream.set_nonblocking(false).unwrap();
    stream
        .set_read_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    stream
        .set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let mut reader = BufReader::new(&mut stream);
    let lines: Vec<_> = reader
        .by_ref()
        .lines()
        .map(Result::unwrap)
        .take_while(|line| !line.is_empty())
        .collect();
    let size = lines
        .iter()
        .find_map(|line| line.strip_prefix("content-length: "))
        .map_or(0, |v| v.parse().unwrap());
    let mut body = vec![0; size];
    reader.read_exact(&mut body).unwrap();
    respond(&mut stream, body);
    lines
}

fn http(status: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    )
}

fn assert_cloud_request(server: JoinHandle<Vec<String>>, target: &str) {
    assert_request(server, "GET", target);
}

fn assert_cloud_post(server: JoinHandle<Vec<String>>, target: &str) {
    assert_request(server, "POST", target);
}

fn assert_request(server: JoinHandle<Vec<String>>, method: &str, target: &str) {
    assert_request_headers(&server.join().unwrap(), method, target);
}

fn assert_request_headers(lines: &[String], method: &str, target: &str) {
    assert_eq!(lines[0], format!("{method} {target} HTTP/1.1"), "{lines:?}");
    assert!(lines.contains(&format!("authorization: Bearer {KEY}")));
    assert!(!lines.iter().any(|line| line.starts_with("cookie:")));
    assert!(!lines.iter().any(|line| line.starts_with("origin:")));
}

fn read_success(output: Output) -> Value {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.stderr.is_empty());
    serde_json::from_slice(&output.stdout).unwrap()
}

fn assert_private_error(output: Output, expected: &str) {
    assert!(!output.status.success());
    assert!(output.stdout.is_empty());
    let error = String::from_utf8(output.stderr).unwrap();
    let diagnostic = if let Ok(body) = serde_json::from_str::<Value>(&error) {
        let error = &body["error"];
        assert!(error["retryable"].is_boolean());
        format!(
            "{}: {}",
            error["code"].as_str().unwrap(),
            error["message"].as_str().unwrap()
        )
    } else {
        error.clone()
    };
    assert!(diagnostic.contains(expected), "{error}");
    assert!(!error.contains(KEY), "{error}");
    assert!(!error.contains("private-synthetic-body"), "{error}");
}

fn item(id: &str, title: &str, source: Option<&str>) -> Value {
    use sha2::{Digest, Sha256};
    let key = source.map(|value| {
        Sha256::digest(value.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    });
    let mut row = json!({
        "workspace_id":WORKSPACE,"session_id":id,"revision":REVISION,"title":title,
        "author":{"user_id":THIRD,"display_name":"Robin Vale"},"agent":{"name":null,"version":null},
        "started_at":null,"ended_at":null,"activity_started_at":"1970-01-01T00:00:15Z",
        "activity_ended_at":"1970-01-02T02:00:00Z","match":null,
        "execution_origin":null,"project_label":null,"relationships":null,"observed_models":null,
        "catalog_coverage":"current","links":{"repositories":[],"pull_requests":[],
            "repositories_truncated":false,"pull_requests_truncated":false},
        "request_token_usage":null,"session_token_usage":null,"token_usage":null,
        "cost_estimate":null,"pricing":null
    });
    if let Some(key) = key {
        row["source_key"] = json!(key);
    }
    row
}
fn search_page(items: Vec<Value>, size: u16, next: Option<&str>) -> Value {
    let workspace = items
        .first()
        .map_or(WORKSPACE, |row| row["workspace_id"].as_str().unwrap());
    json!({"schema_version":2,"workspace_id":workspace,"index_coverage":"complete","catalog_coverage":null,
        "items":items,"page":{"limit":size,"next_cursor":next,"previous_cursor":null}})
}
fn list(workspace: &str, mut items: Vec<Value>) -> String {
    for item in &mut items {
        item["workspace_id"] = json!(workspace);
    }
    http("200 OK", &search_page(items, 20, None).to_string())
}

#[test]
fn rejects_unsafe_origin_before_requesting_with_the_key() {
    for origin in [
        "http://192.0.2.1",
        "https://private-synthetic-body@192.0.2.1",
        "https://192.0.2.1/private-synthetic-body",
        "https://192.0.2.1?private-synthetic-body",
        "https://192.0.2.1#private-synthetic-body",
    ] {
        let fixture = Fixture::new(origin);
        assert_private_error(
            fixture.run(&["search", "sample", "--source", "cloud"]),
            "canonical HTTPS origin",
        );
    }
}

#[test]
fn a_cloud_access_denial_never_returns_local_content() {
    let (origin, server) = serve(http("403 Forbidden", "private-synthetic-body"));
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
    let project = fixture.root.path().join("project");
    std::fs::create_dir(&project).unwrap();
    std::fs::write(
        project.join(format!("{SESSION}.jsonl")),
        format!(
            "{{\"type\":\"user\",\"sessionId\":\"{SESSION}\",\"uuid\":\"first\",\"parentUuid\":null,\
            \"message\":{{\"role\":\"user\",\"content\":\"Synthetic local content.\"}}}}\n"
        ),
    )
    .unwrap();
    let local = read_success(
        fixture
            .command()
            .args(["get", SESSION, "--source", "local", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(local["source"], "local");
    assert_eq!(
        local["document"]["messages"][0]["parts"][0]["text"],
        "Synthetic local content."
    );
    let output = fixture.run(&["get", SESSION, "--source", "cloud"]);
    assert_private_error(output, "Cloud access denied");
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
        ),
    );
}

#[test]
fn a_redirect_is_not_followed_or_included_in_the_error() {
    let redirect = "HTTP/1.1 307 Temporary Redirect\r\n\
                    Location: /private-synthetic-body\r\n\
                    Content-Length: 0\r\nConnection: close\r\n\r\n";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = serve_on(listener.try_clone().unwrap(), redirect.into());
    let fixture = Fixture::new(&origin);
    fixture.set_cloud_option("request_timeout_secs", json!(1));
    let output = fixture.run(&["search", "sample", "--source", "cloud", "--limit", "2"]);
    assert_private_error(output, "Cloud request failed");
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock),
        "the CLI connected to the redirect target"
    );
}

#[test]
fn rejects_out_of_range_cloud_timeouts_before_network_io() {
    for field in ["connect_timeout_secs", "request_timeout_secs"] {
        let fixture = Fixture::new("http://127.0.0.1:1");
        for value in [0, 301] {
            fixture.set_cloud_option(field, json!(value));
            assert_private_error(
                fixture.run(&["search", "sample", "--source", "cloud"]),
                &format!("cloud.{field} must be between 1 and 300"),
            );
        }
    }
}

#[test]
fn reports_cloud_timeout_without_returning_response_data() {
    for prefix in [
        "",
        "HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\nprivate-synthetic-body",
    ] {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
        fixture.set_cloud_option("request_timeout_secs", json!(1));
        let (finished, wait) = mpsc::channel::<()>();
        let server = serve_with(listener, move |stream| {
            stream.write_all(prefix.as_bytes()).unwrap();
            assert_eq!(
                wait.recv_timeout(Duration::from_secs(5)),
                Err(mpsc::RecvTimeoutError::Disconnected)
            );
        });
        let output = fixture.run(&["get", SESSION, "--source", "cloud"]);
        drop(finished);
        assert_private_error(
            output,
            "Cloud request timed out; check cloud.request_timeout_secs",
        );
        assert_cloud_request(
            server,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
            ),
        );
    }
}

#[test]
fn searches_cloud_without_opening_the_local_database() {
    let (origin, server) = serve(http(
        "200 OK",
        &search_page(
            vec![item(SESSION, "Cloud match", None)],
            20,
            Some("another-page"),
        )
        .to_string(),
    ));
    let fixture = Fixture::new(&origin);
    let result = read_success(fixture.run(&["search", "A + B", "--source", "cloud"]));
    assert_eq!(result["source"], "cloud");
    assert_eq!(result["workspace_id"], WORKSPACE);
    assert_eq!(result["items"][0]["session_id"], SESSION);
    assert!(result.get("sources").is_none());
    assert_eq!(result["page"]["next_cursor"], "another-page");
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn debug_command_uses_its_installed_cloud_broker_without_a_config() {
    let (origin, server) = serve(http(
        "200 OK",
        &search_page(vec![item(SESSION, "Debug Cloud match", None)], 20, None).to_string(),
    ));
    let fixture = Fixture::new(&origin);
    let data = fixture.root.path().join("custom-debug");
    let version = data.join("cli/versions").join("0".repeat(64));
    std::fs::create_dir_all(&version).unwrap();
    let runtime = version.join("antiburn-cli");
    std::fs::copy(env!("CARGO_BIN_EXE_antiburn-cli"), &runtime).unwrap();
    let debug = fixture.root.path().join("antiburn-dev");
    std::os::unix::fs::symlink(&runtime, &debug).unwrap();
    let release = fixture.root.path().join("ai.antiburn.desktop");
    std::fs::write(release.join("cloud-device.sock"), b"not the debug broker").unwrap();

    let result = read_success(Fixture::run_with_broker(
        Command::new(debug)
            .env("HOME", fixture.root.path())
            .env("XDG_DATA_HOME", fixture.root.path())
            .args(["search", "debug", "--source", "cloud", "--json"]),
        &data,
        json!({"origin": origin, "read_token": KEY, "personal_workspace_id": WORKSPACE}),
    ));
    assert_eq!(result["source"], "cloud");
    assert_eq!(result["items"][0]["session_id"], SESSION);
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn default_search_stays_local_without_a_device_connection() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    fixture.local_database("http://127.0.0.1:1");
    let result = read_success(
        fixture
            .command()
            .args(["search", "sample", "--json"])
            .output()
            .unwrap(),
    );
    assert_eq!(result["source"], "local");
    assert!(result.get("sources").is_none());
    assert!(result["items"][0].get("identity").is_some());
}

#[test]
fn rejects_an_unprotected_device_socket_but_local_search_ignores_it() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    fixture.local_database("http://127.0.0.1:1");
    let path = fixture
        .root
        .path()
        .join("ai.antiburn.desktop/cloud-device.sock");
    let _listener = UnixListener::bind(&path).unwrap();
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o666)).unwrap();
    let run = |args: &[&str]| fixture.command().args(args).output().unwrap();
    assert_private_error(
        run(&["search", "sample", "--source", "cloud", "--json"]),
        "could not read the local device connection",
    );
    let local = read_success(run(&["search", "sample", "--source", "local", "--json"]));
    assert_eq!(local["source"], "local");
}

#[test]
fn pairs_only_the_accepted_local_binding_from_the_same_resource() {
    let mut older = item(OTHER, "Cloud two", Some("scope/sample-two"));
    older["activity_started_at"] = json!("1970-01-01T00:00:15.100Z");
    let mut newer = item(THIRD, "Cloud three", Some("scope/sample-three"));
    newer["activity_started_at"] = json!("1970-01-01T00:00:15.900Z");
    let (origin, server) = serve(http(
        "200 OK",
        &search_page(
            vec![
                item(SESSION, "Cloud one", Some("scope/sample-one")),
                older,
                newer,
            ],
            7,
            None,
        )
        .to_string(),
    ));
    let fixture = Fixture::new(&origin);
    let database = fixture.local_database(&origin);
    let before = std::fs::read(&database).unwrap();
    let result = read_success(fixture.run(&["search", "sample", "--limit", "7"]));
    assert_eq!(result["source"], "all");
    assert_eq!(result["sources"]["cloud"]["truncated"], false);
    assert_eq!(result["sources"]["local"]["truncated"], false);
    let matches = result["items"].as_array().unwrap();
    assert_eq!(matches.len(), 6);
    assert_eq!(matches[0]["local"]["identity"]["environment_key"], "native");
    assert_eq!(matches[0]["local"]["identity"]["session_id"], "sample-one");
    assert_eq!(
        matches[3]["local"]["identity"]["environment_key"],
        "wsl:synthetic"
    );
    assert_eq!(matches[0]["cloud"]["session_id"], SESSION);
    assert_eq!(matches[1]["cloud"]["session_id"], OTHER);
    assert_eq!(matches[2]["cloud"]["session_id"], THIRD);
    assert!(matches[3..].iter().all(|row| row.get("cloud").is_none()));
    assert_eq!(matches[3]["local"]["identity"]["session_id"], "sample-one");
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
    assert_eq!(std::fs::read(database).unwrap(), before);
}

#[test]
fn opencode_binding_requires_the_exact_database_path_even_for_the_same_basename() {
    const SOURCE: &str = "scope-opencode/opencode/b3BlbmNvZGUuZGI/c2FtcGxl";
    let mut remote = item(SESSION, "Cloud OpenCode", Some(SOURCE));
    remote["agent"]["name"] = json!("opencode");
    let (origin, server) = serve(list(WORKSPACE, vec![remote.clone()]));
    let mut fixture = Fixture::new(&origin);
    let source_path = fixture.root.path().join("opencode.db");
    let other_path = fixture.root.path().join("another").join("opencode.db");
    let db = Connection::open(fixture.local_database(&origin)).unwrap();
    db.execute_batch("ALTER TABLE session ADD COLUMN fingerprint_source_path TEXT;")
        .unwrap();
    db.execute(
        r#"INSERT INTO session VALUES ('native', 'opencode', 'sample', 'Select this', 'explicit', 30,
                'providerDb', 'opencode:sample:open_code_v2_sqlite',
                 '"open_code_v2_sqlite"', ?1);"#,
        [source_path.to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        r#"INSERT INTO cloud_sync_service_scope VALUES
              ('synthetic-owner', ?1, ?2, '"opencode_sqlite_v2"', ?3, 'scope-opencode')"#,
        params![WORKSPACE, origin, source_path.to_str().unwrap()],
    )
    .unwrap();
    insert_receipt(&db, SOURCE, &origin, true);
    let args = ["search", "Select this", "--source", "all"];
    let result = read_success(fixture.run(&args));
    assert_eq!(result["items"].as_array().unwrap().len(), 1);
    assert_eq!(
        result["items"][0]["local"]["identity"]["session_id"],
        "sample"
    );
    assert_eq!(result["items"][0]["cloud"]["session_id"], SESSION);
    let route = format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search");
    assert_cloud_post(server, &route);

    let (new_origin, server) = serve(list(WORKSPACE, vec![remote]));
    fixture.origin.clone_from(&new_origin);
    db.execute(
        "UPDATE cloud_sync_service_scope SET resource_origin=?1 WHERE source_scope_id='scope-opencode'",
        [&new_origin],
    ).unwrap();
    db.execute("DELETE FROM cloud_sync_source WHERE source_id=?1", [SOURCE])
        .unwrap();
    insert_receipt(&db, SOURCE, &new_origin, true);
    db.execute(
        "UPDATE session SET fingerprint_source_path=?1 WHERE agent='opencode'",
        [other_path.to_str().unwrap()],
    )
    .unwrap();
    let result = read_success(fixture.run(&args));
    assert_eq!(result["items"].as_array().unwrap().len(), 2);
    assert_cloud_post(server, &route);
}

#[test]
fn explicit_combined_search_cannot_hide_cloud_access_denial() {
    for (status, expected) in [
        (
            "401 Unauthorized",
            "unauthenticated: sign in to Antiburn Desktop and try again",
        ),
        ("403 Forbidden", "Cloud access denied"),
    ] {
        let (origin, server) = serve(http(status, "private-synthetic-body"));
        let fixture = Fixture::new(&origin);
        fixture.local_database(&origin);
        assert_private_error(
            fixture.run(&["search", "sample", "--source", "all"]),
            expected,
        );
        assert_cloud_post(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
        );
    }
}

#[test]
fn rejects_the_wrong_workspace_and_duplicate_cloud_ids() {
    for response in [
        list(OTHER, vec![item(SESSION, "other", None)]),
        list(
            WORKSPACE,
            vec![item(SESSION, "a", None), item(SESSION, "b", None)],
        ),
    ] {
        let (origin, server) = serve(response);
        let fixture = Fixture::new(&origin);
        assert_private_error(
            fixture.run(&["search", "sample", "--source", "cloud"]),
            "does not match the request",
        );
        assert_cloud_post(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
        );
    }
}

fn document(session: &str, text: &str) -> Value {
    json!({
        "schema_version":2,
        "source": "cloud",
        "title": null,
        "workspace_id": WORKSPACE,
        "session_id": session,
        "revision": REVISION,
        "stale": true,
        "message_view": "conversation",
        "page":{"kind":"complete","next_cursor":null},
        "document": {
            "version": 1,
            "header": {"agent": {"name": "claude-code", "version": null}},
            "coverage": {"source": "unknown", "projection": "partial", "ordering": "presentation"},
            "messages": [
                {"message_id": "message:1", "role": "assistant",
                 "parts": [{"part_id": "part:1", "type":"text", "content_state":"complete", "text":text}]}
            ]
        }
    })
}

fn large_document_body(size: usize) -> (String, String) {
    let mut content = String::from("private-synthetic-body \"quoted\"\n");
    content.push_str(&"x".repeat(size - document(SESSION, &content).to_string().len()));
    let body = document(SESSION, &content).to_string();
    assert_eq!(body.len(), size);
    (body, content)
}

#[test]
fn reads_one_document_and_drops_unknown_fields() {
    let message = "Synthetic\u{2060} reply\u{e0061}.";
    let mut body = document(SESSION, message);
    body["environment_key"] = json!("synthetic-cloud-environment");
    body["future_envelope_field"] = json!("synthetic");
    body["document"]["messages"][0]["future_message_field"] = json!({"sample": 1});
    body["document"]["messages"][0]["parts"][0]["future_part_field"] = json!("synthetic");
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let fixture = Fixture::new(&origin);
    let output = fixture.run(&["get", SESSION, "--source", "cloud"]);
    let text = std::str::from_utf8(&output.stdout).unwrap();
    assert!(text.contains(r"Synthetic\u2060 reply\udb40\udc61."));
    let result = read_success(output);
    assert_eq!(
        result["document"]["messages"],
        document(SESSION, message)["document"]["messages"]
    );
    assert!(!result.to_string().contains("synthetic"));
    assert!(result.get("title").is_none());
    assert_eq!(
        result["document"]["header"]["agent"],
        json!({"name":"claude-code","version":null})
    );
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
        ),
    );
}

#[test]
fn preserves_projected_sections_and_semantic_numbers() {
    let mut body = document(SESSION, "Synthetic reply.");
    body["message_view"] = json!("original");
    let number = "90071992547409931234567890";
    body["document"]["messages"][0]["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "part_id": "part:2",
            "type": "tool_call",
            "name": "synthetic-tool",
            "content_state": "complete",
            "input": {"format": "json", "value": {"count": serde_json::from_str::<Value>(number).unwrap()}},
        }));
    body["document"]["messages"][0]["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "part_id": "part:3",
            "type": "tool_result",
            "content_state": "complete",
            "tool_call_part_id": "part:2",
            "output": [{"format": "text", "value": "Synthetic result."}],
        }));
    body["document"]["usage_evidence"] = json!({"summaries": [{"id": "usage:1", "scope": {"kind": "session"}, "tokens": {"total": "42"}}]});
    body["document"]["coverage"]["limitations"] =
        json!([{"area": "messages", "reason": "synthetic_gap"}]);
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let fixture = Fixture::new(&origin);
    let result = read_success(fixture.run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--full",
        "--message-view",
        "original",
    ]));
    body.as_object_mut().unwrap().remove("schema_version");
    assert_eq!(result, body);
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=original"
        ),
    );
}

#[test]
fn reads_an_evidence_page_at_the_wire_size_limit() {
    let mut content = "\u{7f}".repeat(96 * 1024);
    content.push_str("\u{2028}\u{e0061}");
    let padding = EVIDENCE_BYTES - document(SESSION, "").to_string().len() - content.len();
    content.push_str(&"x".repeat(padding));
    let body = document(SESSION, &content).to_string();
    assert_eq!(body.len(), EVIDENCE_BYTES);
    let args = ["get", SESSION, "--source", "cloud"];
    for (json, escaped_del, escaped_separator, escaped_tag) in [
        (true, r"\u007f", r"\u2028", r"\udb40\udc61"),
        (false, r"\u{7f}", r"\u{2028}", r"\u{e0061}"),
    ] {
        let (origin, server) = serve(http("200 OK", &body));
        let fixture = Fixture::new(&origin);
        let mut command = fixture.command();
        command.args(args);
        if json {
            command.arg("--json");
        }
        let output = fixture.run_connected(&mut command);
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(output.stdout.len() > 4 * EVIDENCE_BYTES);
        let stdout = std::str::from_utf8(&output.stdout).unwrap();
        assert!(stdout.contains(escaped_del));
        assert!(stdout.contains(escaped_separator));
        assert!(stdout.contains(escaped_tag));
        assert!(!stdout.contains(['\u{7f}', '\u{2028}', '\u{e0061}']));
        if json {
            let decoded = read_success(output);
            assert_eq!(
                decoded["document"]["messages"][0]["parts"][0]["text"],
                content
            );
        }
        assert_cloud_request(
            server,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
            ),
        );
    }
}

#[test]
fn displays_document_status_and_escapes_text() {
    let title = "Cafe\u{301} ❤️ 👩‍💻 'reply' \"quoted\" \\n\nnext\u{00ad}\u{2064}\u{e0061}";
    let escaped = r#"Café ❤️ 👩‍💻 'reply' \"quoted\" \\n\nnext\u{ad}\u{2064}\u{e0061}"#;
    let mut body = document(SESSION, &format!("{title}\x1b[2J"));
    body["environment_key"] = json!("synthetic-cloud-environment");
    body["title"] = json!(title);
    body["document"]["header"]["title"] = json!("Recorded title");
    body["document"]["coverage"]["source"] = json!("partial");
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let fixture = Fixture::new(&origin);
    let output = fixture.run_connected(
        fixture
            .command()
            .args(["get", SESSION, "--source", "cloud"]),
    );
    assert!(output.status.success(), "{:?}", output.stderr);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with(&format!("{escaped}\n")));
    assert!(text.contains(&format!(
        "Session: {SESSION} · workspace {WORKSPACE} · revision {REVISION}"
    )));
    assert!(text.contains("Agent: claude-code"));
    assert!(!text.contains("Environment:"));
    assert!(text.contains("Cloud returned an older publication."));
    assert!(text.contains("Source coverage: partial"));
    assert!(text.contains("Document projection is partial."));
    assert!(text.contains(&format!("assistant: {escaped}\\u{{1b}}[2J")));
    assert!(!text.contains('\x1b'));
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
        ),
    );
}

#[test]
fn an_unknown_cloud_display_title_does_not_fall_back_to_the_recorded_header() {
    let mut body = document(SESSION, "Synthetic reply.");
    body["document"]["header"]["title"] = json!("Recorded title");
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let fixture = Fixture::new(&origin);
    let output = fixture.run_connected(
        fixture
            .command()
            .args(["get", SESSION, "--source", "cloud"]),
    );
    assert!(output.status.success(), "{:?}", output.stderr);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.starts_with("Untitled session\n"));
    assert!(!text.contains("Recorded title"));
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
        ),
    );
}

#[test]
fn rejects_wrong_document_identity_and_version() {
    for (field, value, expected) in [
        ("session_id", json!(OTHER), "does not match the request"),
        ("workspace_id", json!(OTHER), "does not match the request"),
        ("schema_version", json!(1), "unsupported document version"),
        ("source", json!("local"), "does not match the request"),
    ] {
        let mut body = document(SESSION, "Synthetic message.");
        body[field] = value;
        let (origin, server) = serve(http("200 OK", &body.to_string()));
        let fixture = Fixture::new(&origin);
        assert_private_error(
            fixture.run(&["get", SESSION, "--source", "cloud"]),
            expected,
        );
        assert_cloud_request(
            server,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
            ),
        );
    }
}

#[test]
fn rejects_invalid_versions_and_malformed_pages() {
    let mut wrong_coverage_shape = document(SESSION, "private-synthetic-body");
    wrong_coverage_shape["document"]["coverage"] = json!(["partial"]);
    let mut unknown_envelope = wrong_coverage_shape.clone();
    unknown_envelope["schema_version"] = json!(256);
    unknown_envelope["document"] = json!(["changed document shape"]);
    let mut unknown_document = wrong_coverage_shape.clone();
    unknown_document["document"]["version"] = json!(u64::MAX);
    let mut compatible_shape = document(SESSION, "private-synthetic-body");
    compatible_shape["document"]["version"] = json!(2);
    let mut invalid_envelope = unknown_document.clone();
    invalid_envelope["schema_version"] = json!("invalid");
    for (body, expected) in [
        (unknown_envelope, "returned an invalid response"),
        (unknown_document, "unsupported document version"),
        (compatible_shape, "unsupported document version"),
        (invalid_envelope, "returned an invalid response"),
        (wrong_coverage_shape, "does not match the request"),
    ] {
        let (origin, server) = serve(http("200 OK", &body.to_string()));
        let fixture = Fixture::new(&origin);
        assert_private_error(
            fixture.run(&["get", SESSION, "--source", "cloud"]),
            expected,
        );
        assert_cloud_request(
            server,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
            ),
        );
    }
}

#[test]
fn rejects_overlong_cloud_requests_before_network_io() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    for args in [
        ["search", &"a".repeat(1025), "--source", "cloud"],
        ["search", &"©".repeat(513), "--source", "cloud"],
    ] {
        assert_private_error(
            fixture.run(&args),
            "search query must contain 1 to 1024 bytes after trimming",
        );
    }
}

#[test]
fn cloud_feature_preserves_the_local_query_limit() {
    let query = "a".repeat(513);
    let fixture = Fixture::new("http://127.0.0.1:1");
    assert_private_error(
        fixture.run(&["search", &query, "--source", "local"]),
        "local search accepts at most 512 UTF-8 bytes",
    );
}

#[test]
fn accepts_a_cloud_query_of_1024_utf8_bytes() {
    let query = "©".repeat(512);
    let (origin, server) = serve(list(WORKSPACE, Vec::new()));
    let fixture = Fixture::new(&origin);
    let result = read_success(fixture.run(&["search", &query, "--source", "cloud"]));
    assert_eq!(result["items"], json!([]));
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn rejects_an_oversized_declared_document_body_before_reading_it() {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        EVIDENCE_BYTES + 1
    );
    let (origin, server) = serve(response);
    let fixture = Fixture::new(&origin);
    assert_private_error(
        fixture.run(&["get", SESSION, "--source", "cloud"]),
        "response exceeds the size limit",
    );
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
        ),
    );
}

#[test]
fn rejects_an_oversized_chunked_document_body_without_showing_it() {
    let (body, _) = large_document_body(EVIDENCE_BYTES + 1);
    let response = format!(
        "HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
        body.len()
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let server = serve_with(listener, move |stream| {
        if let Err(error) = stream.write_all(response.as_bytes()) {
            assert!(matches!(
                error.kind(),
                ErrorKind::BrokenPipe | ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted
            ));
        }
    });
    assert_private_error(
        fixture.run(&["get", SESSION, "--source", "cloud"]),
        "response exceeds the size limit",
    );
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
        ),
    );
}

#[test]
fn rejects_a_malformed_success_body_without_showing_it() {
    let (origin, server) = serve(http("200 OK", "{\"messages\":\"private-synthetic-body\"}"));
    let fixture = Fixture::new(&origin);
    assert_private_error(
        fixture.run(&["get", SESSION, "--source", "cloud"]),
        "returned an invalid response",
    );
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
        ),
    );
}

fn workspace_request(args: &[&str], body: &Value, target: &str) -> Value {
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let output = Fixture::new(&origin).run(args);
    assert_cloud_request(server, target);
    read_success(output)
}

#[test]
fn readable_workspaces_uses_the_broker_and_preserves_paging_metadata() {
    let example: Value =
        serde_json::from_str(include_str!("fixtures/readable-workspaces.json")).unwrap();
    assert_eq!(
        workspace_request(
            &["workspaces", "--limit", "1"],
            &example,
            "/v1/me/workspaces?limit=1"
        ),
        json!({"source":"cloud","items":example["items"],"page":{"limit":1,"next_cursor":null,"previous_cursor":null}})
    );
    let mut default = example;
    default["page"]["limit"] = json!(10);
    let path = "/v1/me/workspaces?limit=10";
    let result = workspace_request(&["workspaces"], &default, path);
    assert_eq!(result["items"], default["items"]);
    assert_eq!(
        result["page"],
        json!({"limit":10,"next_cursor":null,"previous_cursor":null})
    );
    let mut first = default.clone();
    first["page"] = json!({"limit":1,"next_cursor":"a+/=","previous_cursor":null});
    let options = ["workspaces", "--limit", "1", "--sort", "-workspace_id"];
    let result = workspace_request(
        &options,
        &first,
        "/v1/me/workspaces?limit=1&sort=-workspace_id",
    );
    let mut next = default;
    next["items"][0] = json!({"workspace_id":"81000000-0000-4000-8000-000000000001","display_name":"Synthetic personal","kind":"personal"});
    next["page"] = json!({"limit":1,"next_cursor":null,"previous_cursor":"b&c"});
    let mut args = options.to_vec();
    args.extend(["--after", result["page"]["next_cursor"].as_str().unwrap()]);
    assert_eq!(
        workspace_request(
            &args,
            &next,
            "/v1/me/workspaces?limit=1&after=a%2B%2F%3D&sort=-workspace_id"
        ),
        json!({"source":"cloud","items":next["items"],"page":next["page"]})
    );
    let mut args = options.to_vec();
    args.extend([
        "--before",
        next["page"]["previous_cursor"].as_str().unwrap(),
    ]);
    assert_eq!(
        workspace_request(
            &args,
            &first,
            "/v1/me/workspaces?limit=1&before=b%26c&sort=-workspace_id"
        ),
        result
    );
}

#[test]
fn empty_workspace_summary_distinguishes_an_empty_page_from_an_empty_list() {
    for (previous, after, expected) in [
        (None, false, "No readable workspaces."),
        (Some("prev"), true, "No workspaces on this page."),
        (None, true, "No workspaces on this page."),
    ] {
        let page = json!({"items": [], "page": {"limit":10,"next_cursor":null,"previous_cursor":previous}});
        let (origin, server) = serve(http("200 OK", &page.to_string()));
        let fixture = Fixture::new(&origin);
        let mut command = fixture.command();
        command.arg("workspaces");
        let target = if after {
            command.args(["--after", "last"]);
            "/v1/me/workspaces?limit=10&after=last"
        } else {
            "/v1/me/workspaces?limit=10"
        };
        let output = fixture.run_connected(&mut command);
        assert!(output.status.success(), "{:?}", output.stderr);
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.lines().next(), Some(expected));
        if let Some(cursor) = previous {
            assert!(text.contains(&format!("Previous cursor: {cursor}")));
        }
        assert_cloud_request(server, target);
    }
}

#[test]
fn readable_workspaces_reports_each_error_without_printing_a_partial_page() {
    for (status, code) in [
        ("400 Bad Request", "invalid_query"),
        ("401 Unauthorized", "unauthenticated"),
        ("403 Forbidden", "forbidden"),
        ("404 Not Found", "not_found"),
        ("503 Service Unavailable", "service_unavailable"),
    ] {
        let (origin, server) = serve(http(status, "private-synthetic-body"));
        assert_private_error(Fixture::new(&origin).run(&["workspaces"]), code);
        assert_cloud_request(server, "/v1/me/workspaces?limit=10");
    }
}

#[test]
fn readable_workspaces_rejects_invalid_options_before_connecting() {
    let fixture = Fixture::new("http://127.0.0.1");
    for flags in [
        &["--after", "a", "--before", "b"][..],
        &["--limit", "0"],
        &["--limit", "101"],
        &["--author", "someone"],
        &["--sort", "display_name"],
        &["--include-total"],
        &["--api-key", "synthetic"],
    ] {
        assert_eq!(
            fixture
                .command()
                .arg("workspaces")
                .args(flags)
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
}

fn expect_search(
    listener: &TcpListener,
    fixture: &Fixture,
    args: &[&str],
    body: Value,
    reply: Value,
) -> Value {
    let server = serve_search_page(listener, body, reply);
    let output = fixture.run(args);
    let lines = server.join().unwrap();
    assert_eq!(
        lines[0],
        format!("POST /v1/workspaces/{WORKSPACE}/sessions/search HTTP/1.1")
    );
    assert!(lines.contains(&format!("authorization: Bearer {KEY}")));
    assert!(lines.contains(&"content-type: application/json".to_string()));
    read_success(output)
}

#[test]
fn personal_search_omits_the_unknown_author_for_an_exact_filter() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let args = [
        "search",
        "sample",
        "--source",
        "cloud",
        "--author-id",
        THIRD,
    ];
    let mut row = item(SESSION, "Sample session", None);
    row["author"] = Value::Null;
    let page = search_page(vec![row.clone()], 20, None);
    let result = expect_search(
        &listener,
        &fixture,
        &args,
        json!({"view":"flat","query":"sample","author_id":THIRD,"limit":20}),
        page,
    );
    assert_eq!(result["items"][0]["session_id"], SESSION);
    assert!(result["items"][0].get("author").is_none());
}

#[test]
fn team_search_keeps_the_author_id_when_the_display_name_is_null() {
    let mut row = item(SESSION, "Team session", None);
    row["workspace_id"] = json!(OTHER);
    row["author"] = json!({"user_id": THIRD, "display_name": null});
    let page = search_page(vec![row.clone()], 20, None);
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let fixture = Fixture::new(&origin);
    let result = read_success(fixture.run(&["search", "team", "--workspace", OTHER]));
    assert_cloud_post(server, &format!("{ROUTE_PREFIX}/{OTHER}/sessions/search"));
    assert_eq!(result["workspace_id"], OTHER);
    assert_eq!(result["items"][0]["author"], json!({"user_id":THIRD}));
}

#[test]
fn cloud_text_hint_keeps_the_page_size_after_the_config_changes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    std::fs::write(
        &fixture.config,
        json!({"data_root": fixture.root.path(), "search_limit": 7}).to_string(),
    )
    .unwrap();
    let reply = search_page(vec![], 7, Some("-next"));
    let server = serve_request(listener.try_clone().unwrap(), move |stream, bytes| {
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"view":"flat", "query":"sample", "limit":7})
        );
        stream
            .write_all(http("200 OK", &reply.to_string()).as_bytes())
            .unwrap();
    });
    let output = fixture.run_connected(
        fixture
            .command()
            .args(["search", "sample", "--source", "cloud"]),
    );
    server.join().unwrap();
    std::fs::write(
        &fixture.config,
        json!({"data_root": fixture.root.path(), "search_limit": 13}).to_string(),
    )
    .unwrap();
    let server = serve_search_page(
        &listener,
        json!({"view":"flat", "query":"sample", "limit":7, "after":"-next"}),
        search_page(vec![], 7, None),
    );
    let next = follow_search_hint(
        &fixture,
        &output,
        "Continue with ",
        "device-read-session-v1\n",
    );
    assert!(next.status.success(), "{:?}", next.stderr);
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

fn follow_search_hint(fixture: &Fixture, output: &Output, label: &str, request: &str) -> Output {
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    let text = std::str::from_utf8(&output.stdout).unwrap();
    let hint = text
        .lines()
        .find_map(|line| line.strip_prefix(label))
        .expect(text);
    let bin = tempfile::tempdir_in(fixture.root.path()).unwrap();
    std::os::unix::fs::symlink(
        env!("CARGO_BIN_EXE_antiburn-cli"),
        bin.path().join("antiburn"),
    )
    .unwrap();
    Fixture::run_with_scope(
        Command::new("/bin/sh")
            .args(["-c", hint])
            .env("PATH", bin.path()),
        &fixture.root.path().join("ai.antiburn.desktop"),
        fixture.connected_reply(),
        request,
    )
}

fn serve_search_page(
    listener: &TcpListener,
    query: Value,
    reply: Value,
) -> JoinHandle<Vec<String>> {
    serve_request(listener.try_clone().unwrap(), move |stream, bytes| {
        assert_eq!(serde_json::from_slice::<Value>(&bytes).unwrap(), query);
        stream
            .write_all(http("200 OK", &reply.to_string()).as_bytes())
            .unwrap();
    })
}

#[test]
fn scoped_search_hints_keep_the_query_and_filters_as_literal_shell_arguments() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mut fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    fixture.config = fixture.root.path().join("cli's $config.json");
    std::fs::write(
        &fixture.config,
        json!({"data_root": fixture.root.path()}).to_string(),
    )
    .unwrap();
    let query = r#"--notes "literal" ' \ $(printf expanded) `printf expanded` ; & * !"#;
    let repository = "example/synthetic";
    let after = "-next ' $(printf expanded)";
    let before = "--";
    let request = json!({
        "view":"flat",
        "query":query,
        "repository":repository,
        "active_from":"2026-11-20T00:00:00Z",
        "active_before":"2026-11-21T00:00:00Z",
        "limit":3
    });
    let mut reply = search_page(vec![], 3, Some(after));
    reply["workspace_id"] = json!(OTHER);
    reply["catalog_coverage"] = json!("current");
    reply["page"]["previous_cursor"] = json!(before);
    let server = serve_search_page(&listener, request.clone(), reply);
    let first = fixture.run_connected(fixture.command().args([
        "search",
        "--workspace",
        OTHER,
        "--limit",
        "3",
        "--active-from",
        "2026-11-20T00:00:00Z",
        "--active-before",
        "2026-11-21T00:00:00Z",
        "--repo",
        repository,
        "--",
        query,
    ]));
    let target = format!("{ROUTE_PREFIX}/{OTHER}/sessions/search");
    assert_cloud_post(server, &target);
    for (label, direction, cursor) in [
        ("Continue with ", "after", after),
        ("Previous page: ", "before", before),
    ] {
        let mut request = request.clone();
        request[direction] = json!(cursor);
        let mut reply = search_page(vec![], 3, None);
        reply["workspace_id"] = json!(OTHER);
        reply["catalog_coverage"] = json!("current");
        let server = serve_search_page(&listener, request, reply);
        let output = follow_search_hint(&fixture, &first, label, "device-read-session-v1\n");
        assert!(output.status.success(), "{:?}", output.stderr);
        assert_cloud_post(server, &target);
    }
}

#[test]
fn local_continuation_rechecks_access_with_one_cloud_row() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
    let mut args = vec!["search", "sample", "--source", "all", "--limit", "3"];
    let first = expect_search(
        &listener,
        &fixture,
        &args,
        json!({"view":"flat","query":"sample","limit":3}),
        search_page(vec![item(SESSION, "Cloud match", None)], 3, None),
    );
    args.extend(["--after", first["page"]["next_cursor"].as_str().unwrap()]);
    let page = expect_search(
        &listener,
        &fixture,
        &args,
        json!({"view":"flat","query":"sample","limit":1}),
        search_page(vec![item(SESSION, "Cloud match", None)], 1, None),
    );
    let rows = page["items"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.get("local").is_some()));
}

#[test]
fn scoped_author_activity_and_reverse_page_use_the_search_wire_contract() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let mut row = item(SESSION, "Supply list", None);
    row["match"] = json!({"field":"title","target":null});
    let reply = search_page(vec![row.clone()], 100, None);
    let response = expect_search(
        &listener,
        &fixture,
        &[
            "search",
            "suply",
            "--workspace",
            WORKSPACE,
            "--active-from",
            "2026-11-20T00:00:00Z",
            "--active-before",
            "2026-11-21T00:00:00Z",
            "--author-id",
            THIRD,
            "--before",
            "-x+/=",
            "--limit",
            "100",
        ],
        json!({"view":"flat","query":"suply","active_from":"2026-11-20T00:00:00Z","active_before":"2026-11-21T00:00:00Z","author_id":THIRD,"before":"-x+/=","limit":100}),
        reply,
    );
    assert_eq!(response["items"][0]["match"], json!({"field":"title"}));
    expect_search(
        &listener,
        &fixture,
        &["search", "--source", "cloud", "--after", "-next"],
        json!({"view":"flat","after":"-next","limit":20}),
        search_page(vec![], 20, None),
    );
    let reply = search_page(vec![], 20, None);
    let result = expect_search(
        &listener,
        &fixture,
        &["search", "--author-id", OTHER],
        json!({"view":"flat","author_id":OTHER,"limit":20}),
        reply,
    );
    assert_eq!(result["items"], json!([]));
}

#[test]
fn exact_author_rejects_a_conflicting_user_id() {
    let (origin, server) = serve(http(
        "200 OK",
        &search_page(vec![item(SESSION, "Synthetic", None)], 20, None).to_string(),
    ));
    assert_private_error(
        Fixture::new(&origin).run(&["search", "sample", "--author-id", OTHER]),
        "author does not match",
    );
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn combined_one_row_pages_exhaust_cloud_before_each_distinct_local_identity() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
    let args = ["search", "sample", "--source", "all", "--limit", "1"];
    let mut cursor = None::<String>;
    let mut local = Vec::new();
    for index in 0..6 {
        let mut cmd = args.to_vec();
        if let Some(cursor) = &cursor {
            cmd.extend(["--after", cursor]);
        }
        let mut query = json!({"view":"flat","query":"sample","limit":1});
        if index == 1 {
            query["after"] = json!("server-cursor");
        }
        let id = if index == 1 { OTHER } else { SESSION };
        let reply = search_page(
            vec![item(id, "sample-one", None)],
            1,
            (index != 1).then_some("server-cursor"),
        );
        let page = expect_search(&listener, &fixture, &cmd, query, reply);
        if index == 0 {
            assert_eq!(page["sources"]["local"]["truncated"], false);
        }
        if index < 2 {
            assert_eq!(page["items"][0]["cloud"]["session_id"], id);
        } else {
            local.push(page["items"][0]["local"]["identity"].to_string());
        }
        cursor = page["page"]["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(cursor.is_some(), index < 5);
    }
    local.sort();
    local.dedup();
    assert_eq!(local.len(), 4);
}

#[test]
fn combined_limit_one_skips_only_a_local_identity_on_a_previously_emitted_pair() {
    use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
    let args = ["search", "sample", "--source", "all", "--limit", "1"];
    let mut cursor = None::<String>;
    let row = item(SESSION, "Cloud label", Some("scope/sample-one"));
    let key = "6f37d93f074dfca7574a2884f47facc5561a0a1e7d48b2a459a4b21b049e683a";
    assert_eq!(row["source_key"], key);
    for (index, (environment, id)) in [
        ("native", "sample-one"),
        ("wsl:synthetic", "sample-one"),
        ("native", "sample-two"),
        ("native", "sample-three"),
    ]
    .into_iter()
    .enumerate()
    {
        let mut cmd = args.to_vec();
        if let Some(cursor) = cursor.as_deref() {
            cmd.extend(["--after", cursor]);
        }
        let result = expect_search(
            &listener,
            &fixture,
            &cmd,
            json!({"view":"flat","query":"sample","limit":1}),
            search_page(vec![row.clone()], 1, None),
        );
        assert_eq!(result["items"].as_array().unwrap().len(), 1);
        let hit = &result["items"][0];
        assert_eq!(hit.get("cloud").is_some(), index == 0);
        assert_eq!(hit["local"]["identity"]["environment_key"], environment);
        assert_eq!(hit["local"]["identity"]["session_id"], id);
        assert!(!result.to_string().contains(key));
        cursor = result["page"]["next_cursor"].as_str().map(str::to_owned);
        if let Some(token) = &cursor {
            let decoded = String::from_utf8(URL_SAFE_NO_PAD.decode(token).unwrap()).unwrap();
            assert!(!decoded.contains(key));
            assert!(!decoded.contains(fixture.root.path().to_str().unwrap()));
        }
    }
    assert!(cursor.is_none());
}

#[test]
fn duplicate_cloud_keys_on_different_pages_never_hide_an_eligible_row() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    let db = Connection::open(fixture.local_database(&origin)).unwrap();
    db.execute("UPDATE session SET session_id='/synthetic/path/demo' WHERE agent='claude-code' AND session_id='sample-two'", []).unwrap();
    let mut cursor = None::<String>;
    let mut local_ids = Vec::new();
    for index in 0..40 {
        let mut args = vec!["search", "--source", "all", "--limit", "1"];
        if let Some(cursor) = cursor.as_deref() {
            args.extend(["--after", cursor]);
        }
        let mut body = json!({"view":"flat","limit":1});
        if (1..35).contains(&index) {
            body["after"] = json!(index.to_string());
        }
        let next = (index < 34).then(|| (index + 1).to_string());
        let id = format!("81000000-0000-4000-8000-{index:012}");
        let page = expect_search(
            &listener,
            &fixture,
            &args,
            body,
            search_page(
                vec![item(&id, "Cloud", Some("scope/sample-one"))],
                1,
                next.as_deref(),
            ),
        );
        let row = &page["items"][0];
        if index < 35 {
            assert_eq!(row["cloud"]["session_id"], id);
            assert!(row.get("local").is_none());
        } else {
            assert!(row.get("cloud").is_none());
            local_ids.push(row["local"]["identity"].clone());
        }
        cursor = page["page"]["next_cursor"].as_str().map(str::to_owned);
        if let Some(value) = &cursor {
            use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
            assert!(
                !String::from_utf8(URL_SAFE_NO_PAD.decode(value).unwrap())
                    .unwrap()
                    .contains("/synthetic/path/demo")
            );
        }
    }
    assert!(cursor.is_none());
    assert_eq!(
        local_ids,
        [
            ("native", "sample-one"),
            ("wsl:synthetic", "sample-one"),
            ("native", "/synthetic/path/demo"),
            ("native", SESSION),
            ("native", "sample-three"),
        ]
        .map(|(environment_key, session_id)| json!({
            "environment_key": environment_key, "agent": "claude-code", "session_id": session_id
        }))
    );
}

#[test]
fn combined_search_checks_receipts_only_for_a_requested_source_key() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    let db = Connection::open(fixture.local_database(&origin)).unwrap();
    db.execute(
        "UPDATE cloud_sync_source SET record_json = 'invalid json' WHERE source_id = 'scope/sample-two'",
        [],
    )
    .unwrap();
    let result = expect_search(
        &listener,
        &fixture,
        &["search", "sample", "--source", "all"],
        json!({"view":"flat","query":"sample","limit":20}),
        search_page(
            vec![item(SESSION, "Cloud match", Some("scope/sample-one"))],
            20,
            None,
        ),
    );
    assert_eq!(result["items"][0]["cloud"]["session_id"], SESSION);
    assert_eq!(
        result["items"][0]["local"]["identity"]["session_id"],
        "sample-one"
    );
    assert!(result["items"].as_array().unwrap().iter().any(|row| {
        row["local"]["identity"]["session_id"] == "sample-two" && row.get("cloud").is_none()
    }));
}

#[test]
fn flat_search_accepts_an_absent_pairing_key_but_rejects_a_malformed_key() {
    for key in [None, Some("ABC"), Some("not-a-digest")] {
        let mut hit = item(SESSION, "Synthetic", None);
        hit.as_object_mut().unwrap().remove("source_key");
        if let Some(key) = key {
            hit["source_key"] = json!(key);
        }
        let (origin, server) = serve(list(WORKSPACE, vec![hit]));
        let output = Fixture::new(&origin).run(&["search", "Synthetic", "--source", "cloud"]);
        if let Some(key) = key {
            assert!(!String::from_utf8_lossy(&output.stderr).contains(key));
            assert_private_error(output, "does not match the request");
        } else {
            assert!(read_success(output)["items"][0].get("source_key").is_none());
        }
        assert_cloud_post(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
        );
    }
}

#[test]
fn a_local_continuation_does_not_pair_a_new_hit_from_its_access_check() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
    let args = ["search", "sample", "--source", "all", "--limit", "1"];
    let body = json!({"view":"flat","query":"sample","limit":1});
    let first = expect_search(
        &listener,
        &fixture,
        &args,
        body.clone(),
        search_page(vec![item(OTHER, "Other", None)], 1, None),
    );
    let mut next = args.to_vec();
    next.extend(["--after", first["page"]["next_cursor"].as_str().unwrap()]);
    let second = expect_search(
        &listener,
        &fixture,
        &next,
        body,
        search_page(
            vec![item(SESSION, "New hit", Some("scope/sample-one"))],
            1,
            None,
        ),
    );
    assert!(second["items"][0].get("cloud").is_none());
    assert_eq!(
        second["items"][0]["local"]["identity"]["environment_key"],
        "native"
    );
    assert_eq!(
        second["items"][0]["local"]["identity"]["session_id"],
        "sample-one"
    );
}

#[test]
fn a_pair_cannot_hide_a_local_hit_after_the_publication_changes() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
    let row = item(SESSION, "Cloud", Some("scope/sample-one"));
    let args = ["search", "sample", "--source", "all", "--limit", "2"];
    let first = expect_search(
        &listener,
        &fixture,
        &args,
        json!({"view":"flat","query":"sample","limit":2}),
        search_page(vec![row.clone()], 2, None),
    );
    let mut next = args.to_vec();
    next.extend(["--after", first["page"]["next_cursor"].as_str().unwrap()]);
    let continued = expect_search(
        &listener,
        &fixture,
        &next,
        json!({"view":"flat","query":"sample","limit":2}),
        search_page(vec![row.clone()], 2, None),
    );
    assert_eq!(continued["items"].as_array().unwrap().len(), 2);
    let mut changed = row;
    changed["revision"] = json!(THIRD);
    for items in [vec![changed], vec![]] {
        let server = serve_on(
            listener.try_clone().unwrap(),
            http("200 OK", &search_page(items, 2, None).to_string()),
        );
        assert_private_error(fixture.run(&next), "combined search changed");
        assert_cloud_post(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
        );
    }
}

#[test]
fn proof_requires_the_requested_destination_and_agreement_on_upload_account() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    let db = Connection::open(fixture.local_database(&origin)).unwrap();
    db.execute("INSERT INTO cloud_sync_service_scope SELECT account_id,?1,resource_origin,source_kind,root_path,'second-scope' FROM cloud_sync_service_scope WHERE destination_id=?2",params![OTHER,WORKSPACE]).unwrap();
    db.execute("INSERT INTO cloud_sync_source SELECT account_id,?1,'second-scope/sample-one',json_set(record_json,'$.fingerprint.destination_id',?1,'$.fingerprint.source_id','second-scope/sample-one') FROM cloud_sync_source WHERE source_id='scope/sample-one'",[OTHER]).unwrap();
    fixture.set_cloud_option("workspace_id", json!(OTHER));
    let run = |source: &str| {
        let server = serve_on(
            listener.try_clone().unwrap(),
            list(OTHER, vec![item(SESSION, "Cloud", Some(source))]),
        );
        let result = read_success(fixture.run(&["search", "sample-one", "--source", "all"]));
        assert_cloud_post(server, &format!("{ROUTE_PREFIX}/{OTHER}/sessions/search"));
        result["items"][0].get("local").is_some()
    };
    assert!(!run("scope/sample-one"));
    assert!(run("second-scope/sample-one"));
    db.execute("UPDATE cloud_sync_source SET record_json=json_set(record_json,'$.fingerprint.account_id','different-uploader') WHERE destination_id=?1",[OTHER]).unwrap();
    assert!(!run("second-scope/sample-one"));
}

#[test]
fn changing_readers_invalidates_the_cursor_but_does_not_change_the_upload_binding() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
    let args = ["search", "sample-one", "--source", "all", "--limit", "1"];
    let page = search_page(
        vec![item(SESSION, "Cloud", Some("scope/sample-one"))],
        1,
        None,
    );
    let first = expect_search(
        &listener,
        &fixture,
        &args,
        json!({"view":"flat","query":"sample-one","limit":1}),
        page.clone(),
    );
    let cursor = first["page"]["next_cursor"].as_str().unwrap();
    let mut resized = args;
    resized[5] = "2";
    assert_private_error(
        fixture.run(&[&resized[..], &["--after", cursor]].concat()),
        "another search or account",
    );
    let changed_reader = |extra: &[&str]| {
        fixture.run_with_broker_reply(
            fixture.command().args(args).args(extra).arg("--json"),
            json!({"origin":origin,"read_token":KEY,"personal_workspace_id":OTHER}),
        )
    };
    assert_private_error(
        changed_reader(&["--after", cursor]),
        "another search or account",
    );
    let server = serve_on(listener, http("200 OK", &page.to_string()));
    let fresh = read_success(changed_reader(&[]));
    assert_eq!(fresh["items"][0]["cloud"]["session_id"], SESSION);
    assert_eq!(
        fresh["items"][0]["local"]["identity"]["session_id"],
        "sample-one"
    );
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn multiple_accepted_upload_accounts_for_the_same_local_path_stay_separate() {
    let (origin, server) = serve(list(
        WORKSPACE,
        vec![item(SESSION, "Cloud", Some("scope/sample-one"))],
    ));
    let fixture = Fixture::new(&origin);
    let db = Connection::open(fixture.local_database(&origin)).unwrap();
    db.execute("INSERT INTO cloud_sync_service_scope SELECT ?1,destination_id,resource_origin,source_kind,root_path,'other-scope' FROM cloud_sync_service_scope",[OTHER]).unwrap();
    db.execute("INSERT INTO cloud_sync_source SELECT ?1,destination_id,'other-scope/sample-one',json_set(record_json,'$.fingerprint.account_id',?1,'$.fingerprint.source_id','other-scope/sample-one') FROM cloud_sync_source WHERE source_id='scope/sample-one'",[OTHER]).unwrap();
    let result = read_success(fixture.run(&["search", "sample-one", "--source", "all"]));
    let rows = result["items"].as_array().unwrap();
    assert_eq!(rows.len(), 3);
    assert!(
        rows.iter()
            .all(|row| row.get("local").is_none() || row.get("cloud").is_none())
    );
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn search_reports_pinned_errors_without_disclosing_local_results() {
    for (status, code) in [
        (
            "401 Unauthorized",
            "unauthenticated: sign in to Antiburn Desktop and try again",
        ),
        ("403 Forbidden", "forbidden"),
        ("404 Not Found", "not_found"),
        ("409 Conflict", "author_ambiguous"),
        ("503 Service Unavailable", "service_unavailable"),
    ] {
        let (origin, server) = serve(http(status, "private-synthetic-body"));
        let fixture = Fixture::new(&origin);
        fixture.local_database(&origin);
        assert_private_error(fixture.run(&["search", "sample", "--source", "all"]), code);
        assert_cloud_post(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
        );
    }
}

#[test]
fn flat_reads_keep_public_metadata_and_omit_unknown_nested_fields() {
    let repository = json!({
        "repository_id":"9007199254740999",
        "slug":"example/synthetic",
        "url":"https://github.com/example/synthetic"
    });
    let pull_request = json!({
        "repository_id":"9007199254740999","number":42,"title":null,
        "url":"https://github.com/example/synthetic/pull/42","state":"merged",
        "merged_at":"2026-01-01T00:00:00Z"
    });
    let mut expected = item(SESSION, "Synthetic checkout", None);
    expected.as_object_mut().unwrap().remove("source_key");
    expected["repositories"] = json!([repository]);
    expected["pull_requests"] = json!([pull_request]);
    expected["links"] = json!({
        "repositories":[repository],"repositories_truncated":false,
        "pull_requests":[pull_request],"pull_requests_truncated":true
    });
    expected["catalog_coverage"] = json!("current");
    expected["token_usage"] = json!({"source":"session","coverage":"partial","input_tokens":"0","output_tokens":"9007199254740999","total_tokens":"9007199254740999","reasoning_tokens":null});
    expected["cost_estimate"] = json!({"estimated_api_cost_usd":"0.000001","coverage":"partial","rate_coverage":"complete"});
    expected["pricing"] = json!({"kind":"single","source":"example","version":"v1","effective_on":"2026-01-01","calculation_id":"synthetic"});
    expected["observed_models"] =
        json!({"items":[{"provider":null,"model":"synthetic"}],"truncated":true});
    expected["relationships"] = json!({
        "is_delegated":true,"is_fork":false,"is_side_chat":null,
        "parent_session_id":OTHER,"forked_from_session_id":null,"side_chat_host_session_id":null
    });
    let mut row = expected.clone();
    row["source_key"] =
        item(SESSION, "Synthetic checkout", Some("scope/sample"))["source_key"].clone();
    row["project_path"] = json!("/synthetic/private/path");
    row["coverage"] = json!({"private":"omit"});
    row["models"] = json!([{"private":"omit"}]);
    for path in [
        "/repositories/0",
        "/pull_requests/0",
        "/links",
        "/links/repositories/0",
        "/links/pull_requests/0",
        "/token_usage",
        "/cost_estimate",
        "/pricing",
        "/observed_models/items/0",
        "/relationships",
    ] {
        row.pointer_mut(path).unwrap()["private"] = json!({"nested":"omit"});
    }
    let mut reply = search_page(vec![row], 2, Some("next+/="));
    reply["catalog_coverage"] = json!("current");
    reply["page"]["previous_cursor"] = json!("prior");
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "list",
        "--workspace",
        WORKSPACE,
        "--limit",
        "2",
        "--repo",
        "example/synthetic",
        "--agent",
        "opencode",
        "--before=-prior",
    ]));
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions?view=flat&limit=2&agent=opencode&repository=example%2Fsynthetic&before=-prior"
        ),
    );
    assert!(result.get("schema_version").is_none());
    assert_eq!(result["page"], reply["page"]);
    assert_eq!(result["workspace_id"], WORKSPACE);
    let short = &result["items"][0];
    assert_eq!(result["catalog_coverage"], "current");
    assert!(short.get("catalog_coverage").is_none());
    assert_eq!(short["links"]["pull_requests"][0]["number"], 42);
    assert_eq!(short["links"]["pull_requests_truncated"], true);
    assert_eq!(short["relationships"]["parent_session_id"], OTHER);
    assert_eq!(short["relationships"]["is_fork"], false);
    assert!(short["relationships"].get("is_side_chat").is_none());
    assert!(short.get("token_usage").is_none());
    assert!(short.get("cost_estimate").is_none());
    assert!(!short.to_string().contains("private"));
    assert!(short.get("pricing").is_none());
    for (sort, field) in [("-cost", "cost_estimate"), ("-total_tokens", "token_usage")] {
        let (origin, server) = serve(http("200 OK", &reply.to_string()));
        let sorted = read_success(Fixture::new(&origin).run(&[
            "search", "--source", "cloud", "--sort", sort, "--limit", "2",
        ]));
        assert_cloud_post(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
        );
        assert_eq!(sorted["sort"], sort);
        let counters = expected[field].clone();
        assert_eq!(sorted["items"][0][field], counters);
    }

    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let search =
        read_success(Fixture::new(&origin).run(&["search", "--source", "cloud", "--limit", "2"]));
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
    assert_eq!(&search["items"][0], short);
    assert_eq!(search["catalog_coverage"], "current");
}

#[test]
fn repository_filter_requires_current_catalog_proof() {
    let (origin, server) = serve(http(
        "200 OK",
        &search_page(vec![item(SESSION, "Synthetic", None)], 20, None).to_string(),
    ));
    let output = Fixture::new(&origin).run(&["search", "sample", "--repo", "example/synthetic"]);
    let body: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(body["error"]["code"], "catalog_unavailable");
    assert_eq!(body["error"]["retryable"], true);
    assert_private_error(output, "catalog_unavailable");
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn search_resolves_email_before_posting_author_id_and_event_selectors() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let mut row = item(SESSION, "Review", None);
    row["matched_event"] = json!({
        "event_id":"review-event","message_id":"m1","part_id":"p1","tool":"review",
        "operation":null,"outcome":"succeeded","event_at":null,"mcp_server":"example","skill":"review"
    });
    let mut page = search_page(vec![row], 20, None);
    page["event_coverage"] = json!({"missing_index":false,"outdated_index":false,"missing_event_time":false,"unknown_outcome":false});
    page["summary"] = json!({
        "status":"limit_exceeded","limit":10000,
        "events":{"status":"available","matched_events":"10001","events_by_outcome":{"succeeded":"10001"},
            "events_by_mcp_server":[{"mcp_server":"example","matched_events":"10001"}]}
    });
    let directory = serve_search_page(
        &listener,
        json!({"email":"person@example.test","limit":100}),
        json!({"items":[{"user_id":THIRD,"display_name":"Rin"}],
            "page":{"limit":100,"next_cursor":null,"previous_cursor":null}}),
    );
    let output = thread::scope(|scope| {
        let run = scope.spawn(|| {
            Fixture::run_with_scopes(
                fixture.command().args([
                    "search",
                    "retry",
                    "--workspace",
                    WORKSPACE,
                    "--author-email",
                    "person@example.test",
                    "--agent-version",
                    "1.0.0",
                    "--model",
                    "alpha",
                    "--mcp-server",
                    "example",
                    "--skill",
                    "review",
                    "--summary",
                    "--json",
                ]),
                &fixture.root.path().join("ai.antiburn.desktop"),
                &[
                    ("device-read-session-v1\n", fixture.connected_reply()),
                    ("device-read-members-v1\n", fixture.connected_reply()),
                ],
            )
        });
        assert_cloud_post(
            directory,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/members/search"),
        );
        let search = serve_search_page(
            &listener,
            json!({"view":"flat","query":"retry","limit":20,"author_id":THIRD,"agent_version":"1.0.0","model":"alpha","mcp_server":"example","skill":"review","summary":true}),
            page.clone(),
        );
        assert_cloud_post(
            search,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
        );
        run.join().unwrap()
    });
    let result = read_success(output);
    assert_eq!(result["summary"], page["summary"]);
    assert_eq!(result["items"][0]["matched_event"]["skill"], "review");
    assert_eq!(result["items"][0]["matched_event"]["mcp_server"], "example");
    assert!(result.get("schema_version").is_none());
    assert_eq!(
        result["page"],
        json!({"limit":20,"next_cursor":null,"previous_cursor":null})
    );
}

#[test]
fn rejects_obsolete_session_envelopes_and_page_names() {
    let mut page = search_page(vec![], 20, None);
    page["schema_version"] = json!(1);
    let mut wrong_limit = search_page(vec![], 20, None);
    wrong_limit["page"] = json!({"size":20,"next_cursor":null,"previous_cursor":null});
    let mut evidence = evidence_page();
    evidence["schema_version"] = json!(1);
    for (reply, args) in [
        (page, vec!["search", "--source", "cloud"]),
        (wrong_limit, vec!["list", "--workspace", WORKSPACE]),
        (
            evidence,
            vec!["get", SESSION, "--source", "cloud", "--evidence"],
        ),
    ] {
        let (origin, server) = serve(http("200 OK", &reply.to_string()));
        assert_private_error(Fixture::new(&origin).run(&args), "Cloud");
        server.join().unwrap();
    }
}

#[test]
fn rejected_search_does_not_retry_a_different_request() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let target = format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search");
    let old_error = http(
        "400 Bad Request",
        r#"{"code":"invalid_query","message":"private-synthetic-body"}"#,
    );
    let rejected = serve_on(listener, old_error);
    assert_private_error(
        fixture.run(&["search", "sample", "--author-id", THIRD]),
        "invalid_query",
    );
    assert_cloud_post(rejected, &target);
}

#[test]
fn list_resolves_an_exact_display_name_without_using_prefix_matches() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let directory_reply = json!({
        "items":[{"user_id":OTHER,"display_name":"Robin Sample Jr"},{"user_id":THIRD,"display_name":"Robin Sample"}],
        "page":{"limit":100,"next_cursor":null,"previous_cursor":null,"total_count":null}
    });
    let first = serve_request(listener.try_clone().unwrap(), move |stream, bytes| {
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"name_prefix":"Robin Sample","limit":100})
        );
        stream
            .write_all(http("200 OK", &directory_reply.to_string()).as_bytes())
            .unwrap();
    });
    let output = thread::scope(|scope| {
        let run = scope.spawn(|| {
            Fixture::run_with_scopes(
                fixture.command().args([
                    "list",
                    "--workspace",
                    WORKSPACE,
                    "--author-name",
                    "Robin Sample",
                    "--json",
                ]),
                &fixture.root.path().join("ai.antiburn.desktop"),
                &[
                    ("device-read-session-v1\n", fixture.connected_reply()),
                    ("device-read-members-v1\n", fixture.connected_reply()),
                ],
            )
        });
        assert_cloud_post(first, &format!("{ROUTE_PREFIX}/{WORKSPACE}/members/search"));
        let reply = search_page(vec![item(SESSION, "Synthetic", None)], 20, None);
        let server = serve_on(listener, http("200 OK", &reply.to_string()));
        assert_cloud_request(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions?view=flat&limit=20&author_id={THIRD}"),
        );
        run.join().unwrap()
    });
    assert_eq!(read_success(output)["items"][0]["author"]["user_id"], THIRD);
}

#[test]
fn list_and_search_keep_exact_requested_totals_before_paging() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let mut reply = search_page(vec![item(SESSION, "Synthetic", None)], 1, Some("next"));
    reply["index_coverage"] = json!("partial");
    reply["summary"] = json!({
        "status":"available", "matched_sessions":"5", "distinct_authors":"4", "sessions_missing_index":"1",
        "token_usage":{"total_tokens":"9007199254741016","uncached_input_tokens":"9007199254740999", "output_tokens":"0", "cache_read_tokens":null,"cache_write_tokens":"17", "sessions_by_coverage":{"complete":"1","partial":"1","unknown":"3"},"tokens_by_source":{"session":"9007199254741016"}}
    });
    let search = expect_search(
        &listener,
        &fixture,
        &[
            "search",
            "--workspace",
            WORKSPACE,
            "--limit",
            "1",
            "--summary",
        ],
        json!({"view":"flat","limit":1,"summary":true}),
        reply.clone(),
    );
    assert_eq!(search["summary"], reply["summary"]);
    assert_eq!(search["index_coverage"], "partial");
    let server = serve_on(listener, http("200 OK", &reply.to_string()));
    let browse = read_success(fixture.run(&[
        "list",
        "--workspace",
        WORKSPACE,
        "--limit",
        "1",
        "--summary",
    ]));
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions?view=flat&limit=1&summary=true"),
    );
    assert_eq!(browse["summary"], reply["summary"]);
    assert_eq!(browse["items"].as_array().unwrap().len(), 1);
}

#[test]
fn summary_text_keeps_exact_counts_and_distinguishes_unknown_from_zero() {
    let mut reply = search_page(vec![], 20, None);
    reply["summary"] = json!({
        "status":"available", "matched_sessions":"5", "distinct_authors":"4", "sessions_missing_index":"1",
        "token_usage":{"total_tokens":"9007199254741016","uncached_input_tokens":"9007199254740999", "output_tokens":"0", "cache_read_tokens":null,"cache_write_tokens":"17", "sessions_by_coverage":{"complete":"1","partial":"1","unknown":"3"},"tokens_by_source":{"session":"9007199254741016"}}
    });
    for command in ["list", "search"] {
        let (origin, server) = serve(http("200 OK", &reply.to_string()));
        let fixture = Fixture::new(&origin);
        let output = fixture.run_connected(fixture.command().args([
            command,
            "--workspace",
            WORKSPACE,
            "--summary",
        ]));
        server.join().unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        assert!(text.contains("Matched sessions: 5."));
        assert!(text.contains("Sessions with complete usage: 1."));
        assert!(text.contains(
            "Token counts: uncached input 9007199254740999, output 0, cache read unknown, cache write 17."
        ));
    }
}

#[test]
fn costs_keeps_exact_amounts_and_distinguishes_unknown_from_zero() {
    let coverage = json!({"complete":"0","partial":"1","unknown":"1"});
    let mut reply = json!({
        "schema_version":2,"workspace_id":WORKSPACE,"group_by":"author",
        "period":{"from":"2026-01-01","until":"2026-02-01","time_zone":"America/Chicago","in_progress":false,"date_basis":"session_started_at"},
        "summary":{"matched_sessions":"2","priced_sessions":"1","sessions_missing_summary":"1",
            "cost_estimate":{"estimated_api_cost_usd":"0","coverage":"partial","rate_coverage":"partial"},
            "token_usage":{"total_tokens":"0","sessions_by_coverage":coverage,"tokens_by_source":{"session":"0"}},
            "sessions_by_estimate_coverage":coverage,"sessions_by_rate_coverage":coverage},
        "excluded":{"pending_or_unpublished_sessions":"0","undated_sessions":"1"},
        "items":[{"kind":"author","author":{"user_id":THIRD,"display_name":"Synthetic author"},"session_count":"1","token_usage":{"total_tokens":null},"cost_estimate":{"estimated_api_cost_usd":null,"coverage":"unknown"}}],
        "pricing":{"kind":"single","version":"example-v1","source":"example","effective_on":"2026-01-01","calculation_id":"example-v1"}
    });
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let args = [
        "costs",
        "--workspace",
        WORKSPACE,
        "--group-by",
        "author",
        "--from",
        "2026-01-01",
        "--until",
        "2026-02-01",
        "--repo",
        "example/widgets",
        "--author-id",
        THIRD,
    ];
    let result = read_success(Fixture::new(&origin).run(&args));
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/costs?group_by=author&from=2026-01-01&until=2026-02-01&author_id={THIRD}&repository=example%2Fwidgets"
        ),
    );
    assert_eq!(result["period"]["date_basis"], "session_started_at");
    assert_eq!(result["source"], "cloud");
    assert!(result.get("schema_version").is_none());
    assert_eq!(
        result["summary"]["cost_estimate"]["estimated_api_cost_usd"],
        reply["summary"]["cost_estimate"]["estimated_api_cost_usd"]
    );
    assert_eq!(result["excluded"], reply["excluded"]);
    reply["summary"]["cost_estimate"]["estimated_api_cost_usd"] = json!("1.000000000000000000001");
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let result = read_success(Fixture::new(&origin).run(&args));
    server.join().unwrap();
    assert_eq!(
        result["summary"]["cost_estimate"]["estimated_api_cost_usd"],
        reply["summary"]["cost_estimate"]["estimated_api_cost_usd"]
    );
    assert_eq!(result["pricing"], reply["pricing"]);
    assert_eq!(result["summary"], reply["summary"]);
    assert_eq!(
        result["items"][0]["cost_estimate"].get("estimated_api_cost_usd"),
        Some(&Value::Null)
    );
    assert!(result["items"][0].get("url").is_none());
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let fixture = Fixture::new(&origin);
    let output = fixture.run_connected(fixture.command().args(args));
    server.join().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("1.000000000000000000001 USD"));
    assert!(text.contains("Synthetic author: unknown"));
    reply["group_by"] = json!("model");
    reply["items"] = json!([
        {"kind":"model","provider":"example","model":"alpha","request_count":"1","session_count":"1","token_usage":{"total_tokens":"0"},"cost_estimate":{"estimated_api_cost_usd":"0","coverage":"partial"}},
        {"kind":"unattributed","session_count":"1","token_usage":{"total_tokens":null},"cost_estimate":{"estimated_api_cost_usd":null,"coverage":"unknown"}}
    ]);
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "costs",
        "--workspace",
        WORKSPACE,
        "--group-by",
        "model",
    ]));
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/costs?group_by=model"),
    );
    assert_eq!(result["items"], reply["items"]);
    reply["schema_version"] = json!(1);
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    assert_private_error(
        Fixture::new(&origin).run(&["costs", "--workspace", WORKSPACE, "--group-by", "model"]),
        "does not match",
    );
    server.join().unwrap();
}

#[test]
fn costs_denial_never_falls_back_and_recommends_a_non_cost_query() {
    let (origin, server) = serve(http(
        "403 Forbidden",
        r#"{"code":"costs_unavailable","message":"private-synthetic-body"}"#,
    ));
    let output = Fixture::new(&origin).run(&["costs", "--workspace", WORKSPACE]);
    let body: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(body["error"]["code"], "costs_unavailable");
    assert_eq!(body["error"]["retryable"], false);
    assert_private_error(
        output,
        "costs_unavailable: you cannot read Costs for this workspace; use list or search with --summary",
    );
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/costs?group_by=day"),
    );
}

#[test]
fn cloud_get_options_are_rejected_before_loading_the_local_profile() {
    let fixture = Fixture::new("http://127.0.0.1");
    std::fs::write(&fixture.config, "invalid config").unwrap();
    for source in [vec![], vec!["--source", "local"]] {
        for (option, value) in [("--workspace", WORKSPACE), ("--revision", REVISION)] {
            let output = fixture
                .command()
                .args(["get", SESSION, option, value])
                .args(&source)
                .output()
                .unwrap();
            assert_eq!(output.status.code(), Some(2));
            assert_private_error(output, &format!("{option} requires --source cloud"));
        }
    }
}

#[test]
fn a_list_hit_selects_the_document_and_revision_used_for_a_citation() {
    let list_path = format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions");
    for title in [Some("Display title"), None] {
        let list = json!({"items":[{"session_id":SESSION,"title":title,"revision":REVISION}]});
        let hit = &list["items"][0];
        let mut body = document(SESSION, "Quoted synthetic evidence.");
        body["title"] = json!(title);
        body["document"]["header"]["title"] = json!("Recorded title");
        let (origin, server) = serve(http("200 OK", &body.to_string()));
        let result = read_success(Fixture::new(&origin).run(&[
            "get",
            hit["session_id"].as_str().unwrap(),
            "--source",
            "cloud",
            "--workspace",
            WORKSPACE,
            "--revision",
            hit["revision"].as_str().unwrap(),
        ]));
        assert_cloud_request(
            server,
            &format!(
                "{list_path}/{SESSION}/document?view=evidence&revision={REVISION}&message_view=conversation"
            ),
        );
        assert_eq!(result["revision"], REVISION);
        assert_eq!(result["session_id"], SESSION);
        assert_eq!(result["title"], json!(title));
        assert_eq!(result["document"]["header"]["title"], "Recorded title");
        let message = &result["document"]["messages"][0];
        assert_eq!(message["message_id"], "message:1");
        assert_eq!(message["parts"][0]["part_id"], "part:1");
        assert_eq!(message["parts"][0]["text"], "Quoted synthetic evidence.");
    }
}

#[test]
fn a_page_without_title_ignores_legacy_display_title() {
    let mut body = document(SESSION, "Unusable evidence.");
    body.as_object_mut().unwrap().remove("title");
    body["display_title"] = json!("Legacy title");
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--revision",
        REVISION,
    ]));
    assert!(result.get("title").is_none());
    assert!(result.get("display_title").is_none());
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&revision={REVISION}&message_view=conversation"
        ),
    );
}

#[test]
fn changed_revision_requires_reading_the_current_document_before_citation() {
    for expected in [OTHER, REVISION] {
        let (origin, server) = serve(http(
            "200 OK",
            &document(SESSION, "updated synthetic evidence").to_string(),
        ));
        let output = Fixture::new(&origin).run(&[
            "get",
            SESSION,
            "--workspace",
            WORKSPACE,
            "--source",
            "cloud",
            "--revision",
            expected,
        ]);
        if expected == REVISION {
            assert_eq!(read_success(output)["revision"], REVISION);
        } else {
            let body: Value = serde_json::from_slice(&output.stderr).unwrap();
            assert_eq!(body["error"]["code"], "revision_changed");
            assert_eq!(body["error"]["retryable"], false);
            assert_private_error(output, "revision_changed");
        }
        assert_cloud_request(
            server,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&revision={expected}&message_view=conversation"
            ),
        );
    }
}

#[test]
fn tool_search_returns_a_target_for_a_revision_pinned_evidence_read() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let mut row = item(SESSION, "Synthetic tool error", None);
    let target = json!({"kind":"part","message_id":"message:1","part_id":"part:1"});
    let event = json!({
        "event_id":"example-event","message_id":"message:1","part_id":"part:1","tool":"example",
        "operation":"command","outcome":"failed","event_at":"2026-01-02T12:00:00Z"
    });
    row["matched_event"] = event.clone();
    let mut search_reply = search_page(vec![row], 20, None);
    search_reply["event_coverage"] = json!({
        "missing_index":true,"outdated_index":false,"missing_event_time":false,"unknown_outcome":true
    });
    search_reply["summary"] = json!({
        "status":"available","matched_sessions":"1","sessions_missing_index":"0",
        "token_usage":{"total_tokens":null,"sessions_by_coverage":{"complete":"0","partial":"0","unknown":"1"},"tokens_by_source":{}},
        "events":{"status":"available","matched_events":"2","events_by_outcome":{"failed":"2","unknown":"0"},
            "events_by_mcp_server":[{"mcp_server":null,"matched_events":"2"}]}
    });
    let result = expect_search(
        &listener,
        &fixture,
        &[
            "search",
            "--source",
            "cloud",
            "--tool",
            "example",
            "--outcome",
            "failed",
            "--summary",
            "--event-from",
            "2026-01-01T00:00:00Z",
        ],
        json!({"view":"flat","limit":20,"tool":"example","outcome":"failed","event_from":"2026-01-01T00:00:00Z","summary":true}),
        search_reply.clone(),
    );
    assert_eq!(result["event_coverage"], search_reply["event_coverage"]);
    assert_eq!(result["summary"], search_reply["summary"]);
    let hit = &result["items"][0];
    assert_eq!(hit["matched_event"], event);
    let mut reply = evidence_page();
    reply["page"]["next_cursor"] = Value::Null;
    reply["summary"] = json!({
        "token_usage":{"source":"session","total_tokens":"0","coverage":"complete",
            "input_tokens":"0","output_tokens":"0","uncached_input_tokens":"0",
            "cache_read_tokens":"0","cache_write_tokens":"0","reasoning_tokens":"0"},
        "cost_estimate":{"estimated_api_cost_usd":"0","coverage":"complete",
            "rate_coverage":"complete","cost_by_usage_source_usd":{"session_remainder":"0"}},
        "source_key":"private-synthetic-body"
    });
    reply["document"]["messages"][0]["turn_id"] = json!("turn:1");
    reply["document"]["messages"][0]["parts"][0]["input"] =
        json!({"format":"json_text","value":"{\"arg\":1,\"arg\":2}","validity":"valid"});
    reply["events"] = json!({"indexed":true,"truncated":false,"items":[event]});
    let server = serve_on(listener, http("200 OK", &reply.to_string()));
    let evidence = read_success(fixture.run(&[
        "get",
        hit["session_id"].as_str().unwrap(),
        "--source",
        "cloud",
        "--revision",
        hit["revision"].as_str().unwrap(),
        "--message-id",
        target["message_id"].as_str().unwrap(),
        "--part-id",
        target["part_id"].as_str().unwrap(),
    ]));
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&revision={REVISION}&message_id=message%3A1&part_id=part%3A1&message_view=conversation"
        ),
    );
    assert_eq!(evidence["page"]["next_cursor"], Value::Null);
    assert_eq!(evidence["document"]["messages"][0]["turn_id"], "turn:1");
    assert_eq!(evidence["events"], reply["events"]);
    assert_eq!(evidence["document"], reply["document"]);
    assert_eq!(evidence["page"]["ranges"], reply["page"]["ranges"]);
    assert!(evidence.get("content").is_none());
    assert!(evidence["summary"].get("source_key").is_none());
    assert_eq!(
        evidence["summary"]["token_usage"],
        reply["summary"]["token_usage"]
    );
    assert_eq!(
        evidence["summary"]["cost_estimate"],
        reply["summary"]["cost_estimate"]
    );
}

#[test]
fn evidence_never_returns_an_older_full_response_or_discloses_a_failed_read() {
    let mut whole = document(SESSION, "private-synthetic-body");
    whole.as_object_mut().unwrap().remove("page");
    let full = whole.to_string();
    for (status, body, error) in [
        ("200 OK", full.as_str(), "evidence_unavailable"),
        ("409 Conflict", "private-synthetic-body", "revision_changed"),
        ("404 Not Found", "private-synthetic-body", "not found"),
        (
            "400 Bad Request",
            r#"{"code":"invalid_continuation","message":"private-synthetic-body"}"#,
            "invalid_continuation",
        ),
    ] {
        let (origin, server) = serve(http(status, body));
        assert_private_error(
            Fixture::new(&origin).run(&[
                "get",
                SESSION,
                "--source",
                "cloud",
                "--continuation=-next+/=",
            ]),
            error,
        );
        assert_cloud_request(
            server,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&continuation=-next%2B%2F%3D"
            ),
        );
    }
}

fn evidence_page() -> Value {
    json!({
        "schema_version":2, "source":"cloud","workspace_id":WORKSPACE,"session_id":SESSION,
        "revision":REVISION,"title":"Synthetic tool error","stale":false,"message_view":"conversation",
        "document":{
            "version":1,
            "messages":[{"message_id":"message:1","role":"assistant","parts":[{"part_id":"part:1","type":"tool_call"}]}]
        },"page":{"kind":"segment","next_cursor":null,"ranges":[{"path":"/messages","start":0}],"fragments":[]},
        "events":null
    })
}

#[test]
fn evidence_rejects_invalid_range_and_fragment_paths() {
    for path in [
        "",
        "messages/0/parts/0/text",
        "/unrecognized_section/0",
        "/native_only/0",
        "/header/native_ids/0",
        "/artifacts/0",
        "/usage/summaries",
        "/messages/first/parts/0/text",
        "/messages/0/parts/01/text",
        "/messages/0/parts/0/input/value/bad~2key",
    ] {
        for key in ["ranges", "fragments"] {
            let mut reply = evidence_page();
            reply["page"][key] = if key == "ranges" {
                json!([{"path":path,"start":0}])
            } else {
                json!([{"path":path,"encoding":"utf8","offset_bytes":0,
                        "data":"private-synthetic-body","complete":false}])
            };
            let (origin, server) = serve(http("200 OK", &reply.to_string()));
            assert_private_error(
                Fixture::new(&origin).run(&["get", SESSION, "--source", "cloud", "--evidence"]),
                "invalid evidence paths",
            );
            assert_cloud_request(
                server,
                &format!(
                    "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
                ),
            );
        }
    }
}

#[test]
fn evidence_rejects_malformed_or_unproved_selected_records() {
    for (document, fragment_path, select_part) in [
        (json!({}), None, false),
        (json!({"messages":[]}), Some("/header/title"), false),
        (json!({"messages":null}), Some("/messages/0"), false),
        (json!({"messages":{}}), None, true),
        (json!({"messages":[false]}), None, false),
        (
            json!({"messages":[{"message_id":true}]}),
            Some("/messages/0"),
            false,
        ),
        (
            json!({"messages":[{"message_id":"other"}]}),
            Some("/messages/0"),
            false,
        ),
        (
            json!({"messages":[{"message_id":"message:1"}]}),
            Some("/messages/0/role"),
            true,
        ),
        (
            json!({"messages":[{"message_id":"message:1","parts":{}}]}),
            None,
            true,
        ),
        (
            json!({"messages":[{"message_id":"message:1","parts":[false]}]}),
            None,
            true,
        ),
        (
            json!({"messages":[{"message_id":"message:1","parts":[{"part_id":"other"}]}]}),
            Some("/messages/0/parts/0"),
            true,
        ),
    ] {
        let mut reply = evidence_page();
        reply["document"] = document;
        reply["document"]["version"] = json!(1);
        if let Some(path) = fragment_path {
            reply["page"]["fragments"] = json!([
                {"path":path,"encoding":"json","offset_bytes":0,
                 "data":"private-synthetic-body","complete":false}
            ]);
        }
        assert_private_error(
            read_targeted_evidence(&reply, select_part),
            "evidence does not match the request",
        );
    }
}

#[test]
fn evidence_accepts_a_selected_part_without_its_container_id() {
    let mut reply = evidence_page();
    reply["document"]["messages"] = json!([
        {"parts":[{"part_id":"part:1","type":"text","content_state":"complete","text":"Sample note"}]}
    ]);
    reply["page"]["ranges"] = json!([
        {"path":"/messages","start":6},
        {"path":"/messages/6/parts","start":2}
    ]);
    reply["events"] = json!({"indexed":true,"truncated":false,"items":[]});
    let result = read_success(read_targeted_evidence(&reply, true));
    assert_eq!(result["document"]["messages"][0]["message_id"], "message:1");
    assert_eq!(
        result["document"]["messages"][0]["parts"],
        reply["document"]["messages"][0]["parts"]
    );

    assert_private_error(
        read_targeted_evidence(&reply, false),
        "evidence does not match the request",
    );
    for (path, value) in [
        ("/document/messages/0/parts/0/part_id", json!("other-part")),
        ("/document/messages/0/parts/0/part_id", Value::Null),
        ("/page/ranges/1/path", json!("/messages/5/parts")),
    ] {
        let mut wrong = reply.clone();
        *wrong.pointer_mut(path).unwrap() = value;
        assert_private_error(
            read_targeted_evidence(&wrong, true),
            "evidence does not match the request",
        );
    }
    reply["document"]["messages"][0]["message_id"] = json!("other-message");
    assert_private_error(
        read_targeted_evidence(&reply, true),
        "evidence does not match the request",
    );
}

#[test]
fn evidence_accepts_partial_targets_with_fragments_at_the_selected_indices() {
    let mut reply = evidence_page();
    reply["document"] = json!({
        "version":1,
        "messages":[{"message_id":"message:1","turn_id":"turn:1","parts":[]}],
        "coverage":{"source":"partial","projection":"partial","ordering":"presentation"}
    });
    reply["page"]["ranges"] = json!([
        {"path":"/messages","start":4},
        {"path":"/messages/4/parts","start":9}
    ]);
    reply["page"]["fragments"] = json!([
        {"path":"/messages/4/parts/9/input/value/example~1key~0",
         "encoding":"json","offset_bytes":0,"data":"{\"example\":","complete":false}
    ]);
    reply["page"]["next_cursor"] = json!("next+/=");
    let result = read_success(read_targeted_evidence(&reply, true));
    assert_eq!(result["page"]["fragments"], reply["page"]["fragments"]);
    assert_eq!(result["page"]["next_cursor"], "next+/=");

    for path in [
        "/messages/5/parts/9/input/value",
        "/messages/4/parts/8/input/value",
    ] {
        reply["page"]["fragments"][0]["path"] = json!(path);
        assert_private_error(
            read_targeted_evidence(&reply, true),
            "evidence does not match the request",
        );
    }

    reply["document"]
        .as_object_mut()
        .unwrap()
        .remove("messages");
    reply["page"]["fragments"][0]["path"] = json!("/messages/4/parts/9");
    reply["page"]["fragments"][0]["encoding"] = json!("utf8");
    assert_private_error(
        read_targeted_evidence(&reply, true),
        "evidence does not match the request",
    );

    reply["page"]["fragments"][0]["path"] = json!("/messages/4");
    reply["page"]["fragments"][0]["encoding"] = json!("json");
    let result = read_success(read_targeted_evidence(&reply, true));
    assert_eq!(result["page"]["fragments"][0]["data_omitted"], true);
}

fn read_targeted_evidence(reply: &Value, select_part: bool) -> Output {
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let mut args = vec![
        "get",
        SESSION,
        "--source",
        "cloud",
        "--revision",
        REVISION,
        "--message-id",
        "message:1",
    ];
    let part = if select_part {
        args.extend(["--part-id", "part:1"]);
        "&part_id=part%3A1"
    } else {
        ""
    };
    let output = Fixture::new(&origin).run(&args);
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&revision={REVISION}&message_id=message%3A1{part}&message_view=conversation"
        ),
    );
    output
}

#[test]
fn evidence_preserves_fragment_offsets_and_opaque_continuation() {
    let mut reply = evidence_page();
    reply["message_view"] = json!("original");
    reply["document"] = json!({"version":1});
    reply["page"]["ranges"] = json!([]);
    reply["page"]["fragments"] = json!([
        {"path":"/messages/0/parts/0/text","encoding":"utf8","offset_bytes":7,"data":"café","complete":false},
        {"path":"/messages/0/parts/1/output/0/value","encoding":"json","offset_bytes":15,"data":"\"end\"}","complete":true}
    ]);
    reply["page"]["next_cursor"] = json!("next+/=");
    let (origin, server) = serve(http("200 OK", &reply.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--message-view",
        "original",
        "--continuation=opaque+/=",
    ]));
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&continuation=opaque%2B%2F%3D"
        ),
    );
    assert_eq!(result["page"]["fragments"], reply["page"]["fragments"]);
    assert_eq!(result["page"]["next_cursor"], reply["page"]["next_cursor"]);
}

fn member_exchange(args: &[&str], query: Value, status: &str, response: &str) -> Output {
    const TOKEN: &str = "synthetic-directory-only-child";
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let reply = http(status, response);
    let server = serve_request(listener, move |stream, body| {
        assert_eq!(serde_json::from_slice::<Value>(&body).unwrap(), query);
        stream.write_all(reply.as_bytes()).unwrap();
    });
    let output = Fixture::run_with_scope(
        fixture
            .command()
            .args(["members", "--workspace", OTHER, "--json"])
            .args(args),
        &fixture.root.path().join("ai.antiburn.desktop"),
        json!({"origin":fixture.origin,"personal_workspace_id":WORKSPACE,"read_token":TOKEN}),
        "device-read-members-v1\n",
    );
    let lines = server.join().unwrap();
    assert_eq!(
        lines[0],
        format!("POST /v1/workspaces/{OTHER}/members/search HTTP/1.1")
    );
    assert!(lines.contains(&format!("authorization: Bearer {TOKEN}")));
    assert!(lines.contains(&"content-type: application/json".to_string()));
    assert!(!lines.iter().any(|h| h.starts_with("cookie:")
        || h.starts_with("origin:")
        || h.starts_with("x-csrf-token:")));
    output
}

#[test]
fn member_directory_sends_only_the_selected_filter_and_opaque_page() {
    let page = json!({"items":[{"user_id":"74000000-0000-4000-8000-000000000004","display_name":"Robin Sample"}],"page":{"limit":10,"next_cursor":null,"previous_cursor":null,"total_count":null}});
    for (args, query) in [
        (vec![], json!({})),
        (
            vec!["--email", " ROBIN@example.test "],
            json!({"email":" ROBIN@example.test "}),
        ),
        (vec!["--name-prefix", "Ro%_"], json!({"name_prefix":"Ro%_"})),
    ] {
        assert_eq!(
            read_success(member_exchange(&args, query, "200 OK", &page.to_string())),
            json!({"source":"cloud","workspace_id":OTHER,"items":page["items"],"page":{"limit":10,"next_cursor":null,"previous_cursor":null}})
        );
    }
    let mut first = page.clone();
    first["page"]["limit"] = json!(1);
    first["page"]["next_cursor"] = json!("s+/=1");
    let result = read_success(member_exchange(
        &["--limit", "1"],
        json!({"limit":1}),
        "200 OK",
        &first.to_string(),
    ));
    let mut next = page;
    next["items"][0] =
        json!({"user_id":"74000000-0000-4000-8000-000000000005","display_name":null});
    next["page"] = json!({"limit":1,"next_cursor":null,"previous_cursor":"b&?","total_count":null});
    assert_eq!(
        read_success(member_exchange(
            &[
                "--limit",
                "1",
                "--after",
                result["page"]["next_cursor"].as_str().unwrap()
            ],
            json!({"limit":1,"after":"s+/=1"}),
            "200 OK",
            &next.to_string()
        )),
        json!({"source":"cloud","workspace_id":OTHER,"items":next["items"],"page":{"limit":1,"next_cursor":null,"previous_cursor":"b&?"}})
    );
    assert_eq!(
        read_success(member_exchange(
            &[
                "--limit",
                "1",
                "--before",
                next["page"]["previous_cursor"].as_str().unwrap()
            ],
            json!({"limit":1,"before":"b&?"}),
            "200 OK",
            &first.to_string()
        )),
        result
    );
}

#[test]
fn member_directory_reports_denial_without_an_empty_success_or_retry() {
    for (status, code) in [
        ("400 Bad Request", "invalid_query"),
        (
            "401 Unauthorized",
            "unauthenticated: sign in to Antiburn Desktop and try again",
        ),
        ("403 Forbidden", "forbidden"),
        ("404 Not Found", "not_found"),
        ("503 Service Unavailable", "service_unavailable"),
    ] {
        assert_private_error(
            member_exchange(&[], json!({}), status, "private-synthetic-body"),
            code,
        );
    }
}

#[test]
fn member_directory_rejects_conflicting_or_unsupported_options_before_connecting() {
    let fixture = Fixture::new("http://127.0.0.1");
    for args in [
        &["--after", "x", "--before", "y"][..],
        &["--email", "r@example.test", "--name-prefix", "r"],
        &["--limit", "101"],
        &["--limit", "0"],
        &["--include-total"],
        &["--api-key", "example"],
    ] {
        assert_eq!(
            fixture
                .command()
                .args(["members", "--workspace", OTHER])
                .args(args)
                .output()
                .unwrap()
                .status
                .code(),
            Some(2)
        );
    }
    let output = fixture
        .command()
        .args([
            "members",
            "--workspace",
            "00000000-0000-0000-0000-000000000000",
        ])
        .output()
        .unwrap();
    assert_eq!(output.status.code(), Some(2));
    assert!(String::from_utf8_lossy(&output.stderr).contains("workspace must not be a nil UUID"));
}

#[test]
fn default_search_falls_back_only_when_the_broker_reports_disconnection() {
    let fixture = Fixture::new("http://127.0.0.1");
    fixture.local_database(&fixture.origin);
    let output = fixture.run_with_broker_reply(
        fixture.command().args(["search", "sample", "--json"]),
        json!({"status":"not_connected"}),
    );
    assert_eq!(read_success(output)["source"], "local");
    for (status, expected) in [
        (
            "reauth_required",
            "reauth_required: sign in to Antiburn Desktop and try again",
        ),
        (
            "unavailable",
            "temporarily_unavailable: Desktop could not verify Cloud access; try again",
        ),
    ] {
        let output = fixture.run_with_broker_reply(
            fixture.command().args(["search", "sample", "--json"]),
            json!({"status":status,"read_token":KEY,"detail":"private-synthetic-body"}),
        );
        assert_eq!(output.status.code(), Some(1));
        assert!(output.stdout.is_empty());
        let error = String::from_utf8(output.stderr).unwrap();
        assert!(!error.contains(KEY), "{error}");
        assert!(!error.contains("private-synthetic-body"), "{error}");
        let body: Value = serde_json::from_str(&error).unwrap();
        let (code, message) = expected.split_once(": ").unwrap();
        assert_eq!(
            body,
            json!({"error":{"code":code,"message":message,"retryable":status=="unavailable"}})
        );
    }
}

#[test]
fn member_broker_reports_denial_disconnection_and_transient_failure_separately() {
    let fixture = Fixture::new("http://127.0.0.1");
    for (status, expected) in [
        ("not_connected", "not_connected:"),
        ("reauth_required", "reauth_required:"),
        ("unavailable", "temporarily_unavailable:"),
        ("access_denied", "access_denied:"),
    ] {
        let output = Fixture::run_with_scope(
            fixture
                .command()
                .args(["members", "--workspace", WORKSPACE, "--json"]),
            &fixture.root.path().join("ai.antiburn.desktop"),
            json!({"status":status}),
            "device-read-members-v1\n",
        );
        assert_private_error(output, expected);
    }
}

#[test]
fn missing_device_actions_use_one_settings_recovery_instruction() {
    let fixture = Fixture::new("http://127.0.0.1");
    for (args, wire) in [
        (vec!["workspaces"], "device-read-session-v1\n"),
        (
            vec!["search", "invoice", "--source", "cloud"],
            "device-read-session-v1\n",
        ),
        (
            vec!["members", "--workspace", WORKSPACE],
            "device-read-members-v1\n",
        ),
    ] {
        let output = Fixture::run_with_scope(
            fixture.command().args(args),
            &fixture.root.path().join("ai.antiburn.desktop"),
            json!({"status":"update_required"}),
            wire,
        );
        assert_private_error(
            output,
            "Open Antiburn Desktop Settings, choose Update device access, then retry.",
        );
    }
}
