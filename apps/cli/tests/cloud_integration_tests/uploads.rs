use super::*;

const NATIVE: &str = "private-synthetic-body";
const ARGS: &[&str] = &["upload-bindings", NATIVE];

fn setup() -> (Fixture, JoinHandle<Vec<String>>, PathBuf) {
    let page = json!({
        "items": [
            {"workspace_id": WORKSPACE, "kind":"personal", "display_name":NATIVE},
            {"workspace_id": OTHER, "kind":"team", "display_name":NATIVE}
        ],
        "page":{"limit":100,"next_cursor":null,"previous_cursor":null}
    });
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let fixture = Fixture::new(&origin);
    let path = fixture
        .root
        .path()
        .join("ai.antiburn.desktop/antiburn.sqlite3");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE cloud_session_workspace_access (
            account_id TEXT, issuer_origin TEXT, resource_origin TEXT, personal_destination_id TEXT);
         CREATE TABLE cloud_session_observation_binding (
            issuer TEXT, resource TEXT, account_id TEXT, source_id TEXT, source_version TEXT,
            agent TEXT, session_id TEXT, source_revision TEXT);
         CREATE TABLE sync_deliveries (
            issuer TEXT, resource TEXT, account_id TEXT, destination_id TEXT,
            source_id TEXT, capture_id TEXT, state TEXT, selection BLOB);",
    ).unwrap();
    db.execute("INSERT INTO cloud_session_workspace_access VALUES ('private-account', 'private-issuer', ?1, ?2)",
               params![origin, WORKSPACE]).unwrap();
    (fixture, server, path)
}

fn populate(path: &Path, origin: &str) {
    let db = Connection::open(path).unwrap();
    for (index, (account, workspace, scope, version, state)) in [
        (
            "private-account",
            WORKSPACE,
            "source-v2-store-a",
            "v1",
            "accepted",
        ),
        (
            "private-account",
            WORKSPACE,
            "source-v2-store-a",
            "v2",
            "selected",
        ),
        (
            "private-account",
            OTHER,
            "source-v2-store-a",
            "v3",
            "blocked",
        ),
        (
            "private-account",
            WORKSPACE,
            "source-v3-store-b",
            "v4",
            "accepted",
        ),
        ("private-account", THIRD, "store-c", "v5", "accepted"),
        ("other-account", OTHER, "store-d", "v6", "accepted"),
        ("private-account", OTHER, "store-e", "unbound", "selected"),
        ("private-account", OTHER, "store-f", "mismatch", "accepted"),
        ("private-account", OTHER, "store-g", "v9", "private-state"),
    ]
    .into_iter()
    .enumerate()
    {
        let source = format!("{scope}/codex/{NATIVE}");
        let capture = format!("private-capture-{index}");
        let selection = json!({
            "service":{"issuer":"private-issuer","resource":origin},
            "identity":{"account_id":account,"destination_id":workspace,"source_id":source,
                        "capture_id":if version == "mismatch" { "wrong" } else { &capture }},
            "locator":{"format":"CodexJsonl","source_scope_id":scope,
                       "location":"/private/rollout.jsonl","native_session_id":NATIVE},
            "source_version":version, "approved_folders":["/private/checkout"]
        });
        db.execute(
            "INSERT INTO sync_deliveries VALUES ('private-issuer', ?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                origin,
                account,
                workspace,
                source,
                capture,
                state,
                serde_json::to_vec(&selection).unwrap()
            ],
        )
        .unwrap();
        if version != "unbound" {
            db.execute("INSERT INTO cloud_session_observation_binding VALUES
                ('private-issuer', ?1, ?2, ?3, ?4, 'codex', 'private-local-id', 'private-revision')",
                params![origin, account, source, version]).unwrap();
        }
    }
}

#[test]
fn compares_scoped_sources_without_disclosing_queue_fields_or_writing_the_database() {
    let (fixture, server, path) = setup();
    populate(&path, &fixture.origin);
    let original = std::fs::read(&path).unwrap();
    let body = read_success(fixture.run(ARGS));
    assert_cloud_request(server, "/v1/me/workspaces?limit=100");
    assert_eq!(std::fs::read(&path).unwrap(), original);
    for value in [
        "private",
        "store-a",
        "store-b",
        WORKSPACE,
        OTHER,
        KEY,
        &fixture.origin,
    ] {
        assert!(!body.to_string().contains(value));
    }
    assert_eq!(body["binding_count"], 3);
    assert_eq!(body["source_count"], 2);
    assert_eq!(body["delivery_count"], 4);
    let rows = body["bindings"].as_array().unwrap();
    let first = rows.iter().find(|r| r["version_count"] == 2).unwrap();
    assert_eq!(first["store_scope_version"], 2);
    assert!(rows.iter().any(|r| r["store_scope_version"] == 3));
    assert_eq!(first["deliveries"].as_array().unwrap().len(), 2);
    assert!(
        rows.iter()
            .any(|r| r["workspace_hash"] != first["workspace_hash"]
                && r["store_hash"] == first["store_hash"]
                && r["source_hash"] == first["source_hash"])
    );
    assert!(
        rows.iter()
            .any(|r| r["workspace_hash"] == first["workspace_hash"]
                && r["store_hash"] != first["store_hash"]
                && r["source_hash"] != first["source_hash"])
    );
}

#[test]
fn skips_malformed_selections_beside_valid_deliveries() {
    let (fixture, server, path) = setup();
    populate(&path, &fixture.origin);
    let db = Connection::open(path).unwrap();
    db.execute(
        "INSERT INTO sync_deliveries SELECT issuer, resource, account_id, destination_id,
            'other/codex/other-session', 'broken', 'selected', CAST('{broken' AS BLOB)
         FROM sync_deliveries WHERE capture_id = 'private-capture-0'",
        [],
    )
    .unwrap();
    db.execute(
        "INSERT INTO cloud_session_observation_binding SELECT issuer, resource, account_id,
            source_id, 'v1', 'codex', 'other-session', 'revision'
         FROM sync_deliveries WHERE capture_id = 'broken'",
        [],
    )
    .unwrap();
    db.execute_batch(
        "UPDATE sync_deliveries SET selection = CAST(
            json_remove(CAST(selection AS TEXT), '$.locator.location') AS BLOB)
         WHERE capture_id = 'private-capture-0';
         UPDATE sync_deliveries SET selection = CAST(
            json_set(CAST(selection AS TEXT), '$.locator.location', 'relative.jsonl') AS BLOB)
         WHERE capture_id = 'private-capture-1';",
    )
    .unwrap();
    let body = read_success(fixture.run(ARGS));
    assert_cloud_request(server, "/v1/me/workspaces?limit=100");
    assert_eq!(body["delivery_count"], 2);
    assert_eq!(body["source_count"], 2);
}

#[test]
fn counts_skipped_locators_toward_the_query_limit() {
    let (fixture, server, path) = setup();
    populate(&path, &fixture.origin);
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "WITH RECURSIVE copies(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM copies WHERE n < 997)
         INSERT INTO sync_deliveries
         SELECT issuer, resource, account_id, destination_id, source_id, 'bad-' || n, state,
                CAST(json_set(json_remove(CAST(selection AS TEXT), '$.locator.location'),
                              '$.identity.capture_id', 'bad-' || n) AS BLOB)
         FROM sync_deliveries CROSS JOIN copies WHERE capture_id = 'private-capture-0';",
    )
    .unwrap();
    assert_private_error(fixture.run(ARGS), "cannot report complete bindings");
    assert_cloud_request(server, "/v1/me/workspaces?limit=100");
}

fn check_workspace_pages(pages: Vec<Value>, error: &str) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let server = thread::spawn(move || {
        for (index, page) in pages.into_iter().enumerate() {
            let request = handle_request(&listener, |stream, _| {
                stream
                    .write_all(http("200 OK", &page.to_string()).as_bytes())
                    .unwrap();
            });
            let mut target = "/v1/me/workspaces?limit=100".to_owned();
            if index > 0 {
                target.push_str(&format!("&after=page{index}"));
            }
            assert_request_headers(&request, "GET", &target);
        }
    });
    let output = fixture.run(ARGS);
    server.join().unwrap();
    assert_private_error(output, error);
}

fn page(id: &str, kind: &str, next: Option<usize>) -> Value {
    json!({
        "items":[{"workspace_id":id, "kind":kind, "display_name":NATIVE}],
        "page":{"limit":100,"next_cursor":next.map(|n| format!("page{n}")),"previous_cursor":null}
    })
}

#[test]
fn rejects_missing_personal_access_and_duplicate_ids_across_pages() {
    check_workspace_pages(
        vec![page(OTHER, "team", Some(1)), page(THIRD, "team", None)],
        "access denied",
    );
    check_workspace_pages(
        vec![
            page(WORKSPACE, "personal", Some(1)),
            page(OTHER, "team", Some(2)),
            page(OTHER, "team", None),
        ],
        "invalid workspace page",
    );
}

#[test]
fn rejects_incomplete_workspace_access_at_the_page_limit() {
    let mut pages = vec![page(WORKSPACE, "personal", Some(1))];
    for n in 2..=10 {
        pages.push(page(
            &format!("00000000-0000-4000-8000-{n:012}"),
            "team",
            Some(n),
        ));
    }
    check_workspace_pages(pages, "too many workspace pages");
}

#[test]
fn refuses_ambiguous_local_owners_and_unverified_access() {
    let (fixture, server, path) = setup();
    Connection::open(path)
        .unwrap()
        .execute(
            "INSERT INTO cloud_session_workspace_access SELECT 'second', issuer_origin,
         resource_origin, personal_destination_id FROM cloud_session_workspace_access",
            [],
        )
        .unwrap();
    assert_private_error(fixture.run(ARGS), "could not verify local upload bindings");
    assert_cloud_request(server, "/v1/me/workspaces?limit=100");
    assert_private_error(
        fixture.command().args(ARGS).arg("--json").output().unwrap(),
        "not_connected",
    );
    let (origin, server) = serve(http("403 Forbidden", NATIVE));
    assert_private_error(Fixture::new(&origin).run(ARGS), "denied");
    assert_cloud_request(server, "/v1/me/workspaces?limit=100");
}
