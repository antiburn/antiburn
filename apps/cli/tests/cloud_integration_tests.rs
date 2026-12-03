#![cfg(all(feature = "cloud", debug_assertions, unix))]

use std::{
    io::{BufRead, BufReader, ErrorKind, Read, Write},
    net::{TcpListener, TcpStream},
    os::unix::{fs::PermissionsExt, net::UnixListener},
    path::{Path, PathBuf},
    process::{Command, Output},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

use rusqlite::{Connection, params};
use serde_json::{Value, json};
use tempfile::TempDir;

const WORKSPACE: &str = "18bb7532-8c59-45bc-b4b7-fc11ad27c5c1";
const SESSION: &str = "be5fdb34-fd2d-4aad-a1ac-9369a4ca5a15";
const OTHER: &str = "2f22d7cc-0b57-4080-a61a-0bd01e6a56bd";
const THIRD: &str = "ba31b6f6-6541-4767-91ab-b22b68c760dd";
const REVISION: &str = "e352e672-d152-4e97-a063-428bdeefb26a";
const KEY: &str = "synthetic-device-read-token";
const ROUTE_PREFIX: &str = "/v1/workspaces";
const DOCUMENT_BYTES: usize = 20 * 1024 * 1024;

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
        let mut command = Command::new(env!("CARGO_BIN_EXE_antiburn"));
        command.arg("--config").arg(&self.config);
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.run_connected(self.command().args(args).arg("--json"))
    }

    fn run_connected(&self, command: &mut Command) -> Output {
        self.run_with_broker_reply(
            command,
            json!({
                "origin": self.origin,
                "read_token": KEY,
                "personal_workspace_id": WORKSPACE
            }),
        )
    }

    fn run_with_broker_reply(&self, command: &mut Command, body: Value) -> Output {
        let data = self.root.path().join("ai.antiburn.desktop");
        Self::run_with_broker(command, &data, body)
    }

    fn run_with_broker(command: &mut Command, data: &Path, body: Value) -> Output {
        let path = data.join("cloud-device.sock");
        let listener = UnixListener::bind(&path).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let finished = AtomicBool::new(false);
        let output = thread::scope(|scope| {
            scope.spawn(|| {
                while !finished.load(Ordering::Acquire) {
                    match listener.accept() {
                        Ok((mut stream, _)) => {
                            stream.set_nonblocking(false).unwrap();
                            stream
                                .set_read_timeout(Some(Duration::from_secs(2)))
                                .unwrap();
                            let mut request = String::new();
                            BufReader::new(&stream).read_line(&mut request).unwrap();
                            assert_eq!(request, "device-read-session-v1\n");
                            writeln!(stream, "{body}").unwrap();
                            break;
                        }
                        Err(error) if error.kind() == ErrorKind::WouldBlock => {
                            thread::park_timeout(Duration::from_millis(5));
                        }
                        Err(error) => panic!("{error}"),
                    }
                }
            });
            let output = command.output();
            finished.store(true, Ordering::Release);
            output.unwrap()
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
    listener.set_nonblocking(true).unwrap();
    thread::spawn(move || {
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut stream = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "Cloud request did not arrive");
                    thread::park_timeout(Duration::from_millis(10));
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
    })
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
    let lines = server.join().unwrap();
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
    assert!(error.contains(expected), "{error}");
    assert!(!error.contains(KEY), "{error}");
    assert!(!error.contains("private-synthetic-body"), "{error}");
}

fn item(id: &str, title: &str, _: Option<&str>) -> Value {
    json!({"workspace_id":WORKSPACE,"session_id":id,"revision":REVISION,"title":title,"author":{"user_id":THIRD,"display_name":"Robin Vale"},"agent":{"name":null,"version":null},"activity_started_at":"1970-01-01T00:00:15Z","activity_ended_at":"1970-01-02T02:00:00Z","match":null})
}
fn search_page(items: Vec<Value>, size: u16, next: Option<&str>) -> Value {
    json!({"items":items,"page":{"size":size,"next_cursor":next,"previous_cursor":null,"total_count":null},"author_filter_applied":false,"rank_version":1})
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
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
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
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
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
    assert_eq!(result["sessions"][0]["cloud"]["session_id"], SESSION);
    assert!(result["sources"].get("local").is_none());
    assert_eq!(result["sources"]["cloud"]["truncated"], true);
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
    std::fs::copy(env!("CARGO_BIN_EXE_antiburn"), &runtime).unwrap();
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
    assert_eq!(result["sessions"][0]["cloud"]["session_id"], SESSION);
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
    assert!(result["sources"].get("cloud").is_none());
    assert!(result["sessions"][0].get("local").is_some());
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
fn keeps_local_and_cloud_matches_separate_with_an_unbound_receipt() {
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
    let matches = result["sessions"].as_array().unwrap();
    assert_eq!(matches.len(), 7);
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
fn a_matching_opencode_path_does_not_prove_the_connected_account() {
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
    assert_eq!(result["sessions"].as_array().unwrap().len(), 2);
    assert_eq!(
        result["sessions"][1]["local"]["identity"]["session_id"],
        "sample"
    );
    assert_eq!(result["sessions"][0]["cloud"]["session_id"], SESSION);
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
    assert_eq!(result["sessions"].as_array().unwrap().len(), 2);
    assert_cloud_post(server, &route);
}

#[test]
fn explicit_combined_search_cannot_hide_cloud_access_denial() {
    for (status, expected) in [
        (
            "401 Unauthorized",
            "unauthenticated: not signed in to Cloud; open Antiburn Desktop, sign in, approve session reads, and try again",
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
        "schema_version": 1,
        "source": "cloud",
        "title": null,
        "workspace_id": WORKSPACE,
        "session_id": session,
        "revision": REVISION,
        "stale": true,
        "document": {
            "version": 1,
            "header": {"agent": {"name": "claude-code", "version": null}},
            "coverage": {"source": "unknown", "projection": "partial", "ordering": "presentation"},
            "messages": [
                {"id": "message:1", "role": "assistant",
                 "parts": [{"id": "part:1", "type":"text", "content_state":"complete", "text":text}]}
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
    assert_eq!(read_success(output), document(SESSION, message));
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
    );
}

#[test]
fn preserves_projected_sections_and_semantic_numbers() {
    let mut body = document(SESSION, "Synthetic reply.");
    let number = "90071992547409931234567890";
    body["document"]["messages"][0]["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "part:2",
            "type": "tool_call",
            "name": "synthetic-tool",
            "content_state": "complete",
            "input": {"format": "json", "value": {"count": serde_json::from_str::<Value>(number).unwrap()}},
        }));
    body["document"]["messages"][0]["parts"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "id": "part:3",
            "type": "tool_result",
            "content_state": "complete",
            "tool_call_part_id": "part:2",
            "output": [{"format": "text", "value": "Synthetic result."}],
        }));
    body["document"]["native_only"] =
        json!([{"id": "native:1", "native_type": "synthetic", "reason": "unsupported"}]);
    body["document"]["usage"] = json!({"summaries": [{"id": "usage:1", "scope": {"kind": "session"}, "tokens": {"total": "42"}}]});
    body["document"]["coverage"]["limitations"] =
        json!([{"area": "messages", "reason": "synthetic_gap"}]);
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let fixture = Fixture::new(&origin);
    let result = read_success(fixture.run(&["get", SESSION, "--source", "cloud"]));
    assert_eq!(result, body);
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
    );
}

#[test]
fn reads_a_document_at_the_wire_size_limit() {
    let mut content = "\u{7f}".repeat(14 * 1024 * 1024);
    content.push_str("\u{2028}\u{e0061}");
    let padding = DOCUMENT_BYTES - document(SESSION, "").to_string().len() - content.len();
    content.push_str(&"x".repeat(padding));
    let body = document(SESSION, &content).to_string();
    assert_eq!(body.len(), DOCUMENT_BYTES);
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
        assert!(output.stdout.len() > 4 * DOCUMENT_BYTES);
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
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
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
    assert!(text.contains(&format!("Session {SESSION} (cloud)")));
    assert!(text.contains("Agent: claude-code"));
    assert!(!text.contains("Environment:"));
    assert!(text.contains(&format!("Revision: {REVISION}")));
    assert!(text.contains("Cloud returned an older publication."));
    assert!(text.contains("Source coverage: partial"));
    assert!(text.contains("Document projection is partial."));
    assert!(text.contains(&format!("Assistant: \"{escaped}\\u{{1b}}[2J\"")));
    assert!(!text.contains('\x1b'));
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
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
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
    );
}

#[test]
fn rejects_wrong_document_identity_and_version() {
    for (field, value, expected) in [
        ("session_id", json!(OTHER), "does not match the request"),
        ("workspace_id", json!(OTHER), "does not match the request"),
        ("schema_version", json!(2), "unsupported document version"),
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
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
        );
    }
}

#[test]
fn reports_cloud_version_errors_even_if_v1_fields_are_invalid() {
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
        (unknown_envelope, "unsupported document version"),
        (unknown_document, "unsupported document version"),
        (compatible_shape, "unsupported document version"),
        (invalid_envelope, "returned an invalid response"),
        (wrong_coverage_shape, "returned an invalid response"),
    ] {
        let (origin, server) = serve(http("200 OK", &body.to_string()));
        let fixture = Fixture::new(&origin);
        assert_private_error(
            fixture.run(&["get", SESSION, "--source", "cloud"]),
            expected,
        );
        assert_cloud_request(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
        );
    }
}

#[test]
fn rejects_overlong_cloud_requests_before_network_io() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    for args in [
        ["search", &"a".repeat(201), "--source", "cloud"],
        ["search", &"©".repeat(101), "--source", "cloud"],
    ] {
        assert_private_error(
            fixture.run(&args),
            "Cloud search allows queries up to 200 bytes; use --source local",
        );
    }
}

#[test]
fn overlong_default_search_requires_explicit_local_source() {
    let fixture = Fixture::new("http://127.0.0.1:1");
    let query = "a".repeat(201);
    let database = fixture.local_database(&fixture.origin);
    Connection::open(database)
        .unwrap()
        .execute(
            "UPDATE session SET title=?1 WHERE session_id=?2",
            params![query, SESSION],
        )
        .unwrap();

    assert_private_error(
        fixture.run(&["search", &query]),
        "Cloud search allows queries up to 200 bytes; use --source local",
    );
    let local = read_success(fixture.run(&["search", &query, "--source", "local"]));
    assert_eq!(local["source"], "local");
    assert_eq!(local["sessions"].as_array().unwrap().len(), 1);
    assert_eq!(
        local["sessions"][0]["local"]["identity"]["session_id"],
        SESSION
    );
}

#[test]
fn accepts_a_cloud_query_of_200_utf8_bytes() {
    let query = "©".repeat(100);
    let (origin, server) = serve(list(WORKSPACE, Vec::new()));
    let fixture = Fixture::new(&origin);
    let result = read_success(fixture.run(&["search", &query, "--source", "cloud"]));
    assert_eq!(result["sessions"], json!([]));
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

#[test]
fn rejects_an_oversized_declared_document_body_before_reading_it() {
    let response = format!(
        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        DOCUMENT_BYTES + 1
    );
    let (origin, server) = serve(response);
    let fixture = Fixture::new(&origin);
    assert_private_error(
        fixture.run(&["get", SESSION, "--source", "cloud"]),
        "response exceeds the size limit",
    );
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
    );
}

#[test]
fn rejects_an_oversized_chunked_document_body_without_showing_it() {
    let (body, _) = large_document_body(DOCUMENT_BYTES + 1);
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
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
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
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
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
            "/v1/me/workspaces?page%5Bsize%5D=1"
        ),
        example
    );
    let mut default = example;
    default["page"]["size"] = json!(10);
    let path = "/v1/me/workspaces?page%5Bsize%5D=10";
    assert_eq!(workspace_request(&["workspaces"], &default, path), default);
    let mut first = default.clone();
    first["page"] = json!({"size":1,"next_cursor":"a+/=","previous_cursor":null,"total_count":"2"});
    let options = [
        "workspaces",
        "--limit",
        "1",
        "--include-total",
        "--sort",
        "-workspace_id",
    ];
    let first = workspace_request(
        &options,
        &first,
        "/v1/me/workspaces?page%5Bsize%5D=1&sort=-workspace_id&include_total=true",
    );
    let mut next = default;
    next["items"][0] = json!({"workspace_id":"81000000-0000-4000-8000-000000000001","display_label":"Synthetic personal","kind":"personal"});
    next["page"] = json!({"size":1,"next_cursor":null,"previous_cursor":"b&c","total_count":"2"});
    let mut args = options.to_vec();
    args.extend(["--after", first["page"]["next_cursor"].as_str().unwrap()]);
    assert_eq!(
        workspace_request(
            &args,
            &next,
            "/v1/me/workspaces?page%5Bsize%5D=1&page%5Bafter%5D=a%2B%2F%3D&sort=-workspace_id&include_total=true"
        ),
        next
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
            "/v1/me/workspaces?page%5Bsize%5D=1&page%5Bbefore%5D=b%26c&sort=-workspace_id&include_total=true"
        ),
        first
    );
}

#[test]
fn empty_workspace_summary_distinguishes_an_empty_page_from_an_empty_list() {
    for (previous, total, after, expected) in [
        (
            None,
            "0000000000000000000000000000000000",
            false,
            "No readable workspaces.",
        ),
        (Some("prev"), "7", true, "No workspaces on this page."),
        (
            None,
            "7000000000000000000000000000000000",
            false,
            "No workspaces on this page.",
        ),
        (None, "0", true, "No workspaces on this page."),
    ] {
        let page = json!({"items": [], "page": {"size":10,"next_cursor":null,"previous_cursor":previous,"total_count":total}});
        let (origin, server) = serve(http("200 OK", &page.to_string()));
        let fixture = Fixture::new(&origin);
        let mut command = fixture.command();
        command.args(["workspaces", "--include-total"]);
        let target = if after {
            command.args(["--after", "last"]);
            "/v1/me/workspaces?page%5Bsize%5D=10&page%5Bafter%5D=last&include_total=true"
        } else {
            "/v1/me/workspaces?page%5Bsize%5D=10&include_total=true"
        };
        let output = fixture.run_connected(&mut command);
        assert!(output.status.success(), "{:?}", output.stderr);
        let text = String::from_utf8(output.stdout).unwrap();
        assert_eq!(text.lines().next(), Some(expected));
        assert!(text.contains(&format!("Total: {total}")));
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
        assert_cloud_request(server, "/v1/me/workspaces?page%5Bsize%5D=10");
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
        &["--sort", "display_label"],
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
fn personal_search_keeps_the_null_author_and_reports_the_ignored_filter() {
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
        json!({"q":"sample","filter":{"author":{"id":THIRD}},"page":{"size":20}}),
        page.clone(),
    );
    assert_eq!(result["sessions"][0]["cloud"], row);
    assert_eq!(result["author_filter_applied"], false);

    let server = serve_on(listener, http("200 OK", &page.to_string()));
    let output = fixture.run_connected(fixture.command().args(args));
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
    assert!(output.status.success());
    assert!(output.stderr.is_empty());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("Sample session"));
    assert!(text.contains("results are not attributed to that author"));
    assert!(!text.contains(THIRD));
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
    assert_eq!(result["sessions"][0]["cloud"], row);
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
    let mut reply = search_page(vec![], 7, Some("-next"));
    reply["page"]["total_count"] = json!(12);
    let server = serve_request(listener.try_clone().unwrap(), move |stream, bytes| {
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes).unwrap(),
            json!({"q":"sample", "page":{"size":7}})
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
        json!({"q":"sample", "page":{"size":7,"after":"-next"}}),
        search_page(vec![], 7, None),
    );
    let next = follow_search_hint(&fixture, &output, "Continue with ");
    assert!(next.status.success(), "{:?}", next.stderr);
    assert_cloud_post(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/search"),
    );
}

fn follow_search_hint(fixture: &Fixture, output: &Output, label: &str) -> Output {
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
    std::os::unix::fs::symlink(env!("CARGO_BIN_EXE_antiburn"), bin.path().join("antiburn"))
        .unwrap();
    fixture.run_connected(
        Command::new("/bin/sh")
            .args(["-c", hint])
            .env("PATH", bin.path()),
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
    let author = "Robin's $name";
    let after = "-next ' $(printf expanded)";
    let before = "--";
    let mut request = json!({
        "q":query,
        "filter":{
            "author":{"name":author},
            "active_from":"2026-11-20T00:00:00Z",
            "active_before":"2026-11-21T00:00:00Z"
        },
        "page":{"size":3}
    });
    let mut reply = search_page(vec![], 3, Some(after));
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
        "--author-name",
        author,
        "--",
        query,
    ]));
    let target = format!("{ROUTE_PREFIX}/{OTHER}/sessions/search");
    assert_cloud_post(server, &target);
    for (label, direction, cursor) in [
        ("Continue with ", "after", after),
        ("Previous page: ", "before", before),
    ] {
        request["page"] = json!({"size":3, direction:cursor});
        let server = serve_search_page(&listener, request.clone(), search_page(vec![], 3, None));
        let output = follow_search_hint(&fixture, &first, label);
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
        json!({"q":"sample","page":{"size":3}}),
        search_page(vec![item(SESSION, "Cloud match", None)], 3, None),
    );
    args.extend(["--after", first["next_cursor"].as_str().unwrap()]);
    let page = expect_search(
        &listener,
        &fixture,
        &args,
        json!({"q":"sample","page":{"size":1}}),
        search_page(vec![item(SESSION, "Cloud match", None)], 1, None),
    );
    let rows = page["sessions"].as_array().unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|row| row.get("local").is_some()));
}

#[test]
fn scoped_author_activity_and_reverse_page_use_the_search_wire_contract() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let mut row = item(SESSION, "Supply list", None);
    row["match"] = json!({"field":"title","turn_ref":null});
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
            "--author-name",
            "Robin Vale",
            "--before",
            "-x+/=",
            "--limit",
            "100",
        ],
        json!({"q":"suply","filter":{"active_from":"2026-11-20T00:00:00Z","active_before":"2026-11-21T00:00:00Z","author":{"name":"Robin Vale"}},"page":{"before":"-x+/=","size":100}}),
        search_page(vec![row.clone()], 100, None),
    );
    assert_eq!(response["author_filter_applied"], false);
    assert_eq!(response["sessions"][0]["cloud"], row);
    expect_search(
        &listener,
        &fixture,
        &["search", "--source", "cloud", "--after", "-next"],
        json!({"page":{"after":"-next","size":20}}),
        search_page(vec![], 20, None),
    );
    for (flag, key, value) in [
        ("--author-id", "id", OTHER),
        ("--author-email", "email", "robin@example.test"),
    ] {
        let mut reply = search_page(vec![], 20, None);
        reply["author_filter_applied"] = json!(true);
        let result = expect_search(
            &listener,
            &fixture,
            &["search", flag, value],
            json!({"filter":{"author":{key:value}},"page":{"size":20}}),
            reply,
        );
        assert_eq!(result["author_filter_applied"], true);
        assert_eq!(result["sessions"], json!([]));
    }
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
        let mut query = json!({"q":"sample","page":{"size":1}});
        if index == 1 {
            query["page"]["after"] = json!("server-cursor");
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
            assert_eq!(page["sessions"][0]["cloud"]["session_id"], id);
        } else {
            local.push(page["sessions"][0]["local"]["identity"].to_string());
        }
        cursor = page["next_cursor"].as_str().map(str::to_owned);
        assert_eq!(cursor.is_some(), index < 5);
    }
    local.sort();
    local.dedup();
    assert_eq!(local.len(), 4);
}

#[test]
fn search_reports_pinned_errors_without_disclosing_local_results() {
    for (status, code) in [
        ("400 Bad Request", "invalid_query"),
        ("401 Unauthorized", "unauthenticated"),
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
fn cloud_get_options_are_rejected_before_loading_the_local_profile() {
    let fixture = Fixture::new("http://127.0.0.1");
    std::fs::write(&fixture.config, "invalid config").unwrap();
    for source in [vec![], vec!["--source", "local"]] {
        for (option, value) in [("--workspace", WORKSPACE), ("--matched-revision", REVISION)] {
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
    // Metadata listing is a separate client. The CLI accepts the returned identifiers.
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
            "--matched-revision",
            hit["revision"].as_str().unwrap(),
        ]));
        assert_cloud_request(server, &format!("{list_path}/{SESSION}/document"));
        assert_eq!(result["revision"], REVISION);
        assert_eq!(result["session_id"], SESSION);
        assert_eq!(result.get("title"), Some(&json!(title)));
        assert_eq!(result["document"]["header"]["title"], "Recorded title");
        let message = &result["document"]["messages"][0];
        assert_eq!(message["id"], "message:1");
        assert_eq!(message["parts"][0]["id"], "part:1");
        assert_eq!(message["parts"][0]["text"], "Quoted synthetic evidence.");
    }
}

#[test]
fn a_document_with_only_the_legacy_display_title_cannot_supply_a_citation() {
    let mut body = document(SESSION, "Unusable evidence.");
    body.as_object_mut().unwrap().remove("title");
    body["display_title"] = json!("Legacy title");
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    assert_private_error(
        Fixture::new(&origin).run(&[
            "get",
            SESSION,
            "--source",
            "cloud",
            "--matched-revision",
            REVISION,
        ]),
        "invalid response",
    );
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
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
            "--matched-revision",
            expected,
        ]);
        if expected == REVISION {
            assert_eq!(read_success(output)["revision"], REVISION);
        } else {
            assert_private_error(output, "matched revision changed");
        }
        assert_cloud_request(
            server,
            &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document"),
        );
    }
}
