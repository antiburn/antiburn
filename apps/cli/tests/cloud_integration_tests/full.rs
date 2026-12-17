use super::{
    Fixture, OTHER, Output, REVISION, ROUTE_PREFIX, SESSION, TcpListener, Value, WORKSPACE,
    assert_private_error, assert_request_headers, evidence_page, handle_request, http, json,
    read_success, read_targeted_evidence, serve, thread,
};

fn respond(listener: &TcpListener, target: &str, response: String) {
    use std::io::Write;
    let lines = handle_request(listener, |stream, _| {
        stream.write_all(response.as_bytes()).unwrap()
    });
    assert_request_headers(&lines, "GET", target);
}

fn pages() -> (Value, Value) {
    let mut first = evidence_page();
    first["document"]["messages"][0]["parts"] = json!([
        {"part_id":"p1","type":"text","text":"Start"},
        {"part_id":"p2","type":"text"}
    ]);
    first["page"]["next_cursor"] = json!("more+/=");
    first["page"]["fragments"] = json!([
        {"path":"/messages/0/parts/1/text","encoding":"utf8","offset_bytes":0,"data":"café","complete":false}
    ]);
    let mut last = evidence_page();
    last["document"]["messages"] = json!([
        {"message_id":"message:1","parts":[{"part_id":"p2","type":"text"}]},
        {"message_id":"message:2","role":"user","parts":[{"part_id":"p3","type":"text","text":"End"}]}
    ]);
    last["page"]["ranges"] = json!([
        {"path":"/messages","start":0},{"path":"/messages/0/parts","start":1}
    ]);
    last["page"]["fragments"] = json!([
        {"path":"/messages/0/parts/1/text","encoding":"utf8","offset_bytes":5,"data":" ☕","complete":true}
    ]);
    (first, last)
}

fn run(first: Value, last: String) -> Output {
    run_view(first, last, "conversation")
}

fn run_view(first: Value, last: String, view: &'static str) -> Output {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let server = thread::spawn(move || {
        let route = format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence");
        respond(
            &listener,
            &format!("{route}&revision={REVISION}&message_view={view}"),
            http("200 OK", &first.to_string()),
        );
        respond(
            &listener,
            &format!("{route}&continuation=more%2B%2F%3D"),
            last,
        );
    });
    let output = fixture.run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--revision",
        REVISION,
        "--message-view",
        view,
        "--full",
    ]);
    server.join().unwrap();
    output
}

#[test]
fn full_joins_overlapping_slices_and_counts_utf8_bytes() {
    let (first, last) = pages();
    let result = read_success(run(first, http("200 OK", &last.to_string())));
    assert_eq!(
        result["page"],
        json!({"kind":"complete","next_cursor":null})
    );
    assert_eq!(
        result["document"]["messages"],
        json!([
            {"message_id":"message:1","role":"assistant","parts":[
                {"part_id":"p1","type":"text","text":"Start"},
                {"part_id":"p2","type":"text","text":"café ☕"}
            ]},
            {"message_id":"message:2","role":"user","parts":[{"part_id":"p3","type":"text","text":"End"}]}
        ])
    );
}

#[test]
fn full_original_rejects_conflicting_nulls_in_either_order() {
    for (before, after) in [(Value::Null, json!("1.0")), (json!("1.0"), Value::Null)] {
        let (mut first, mut last) = pages();
        for (page, version) in [(&mut first, before), (&mut last, after)] {
            page["message_view"] = json!("original");
            page["document"]["header"] = json!({"agent":{"version":version}});
        }
        failed(
            run_view(first, http("200 OK", &last.to_string()), "original"),
            "evidence_unavailable",
        );
    }
}

#[test]
fn full_original_keeps_matching_nulls_and_fills_omitted_fields() {
    let (mut first, mut last) = pages();
    for page in [&mut first, &mut last] {
        page["message_view"] = json!("original");
        page["document"]["header"] = json!({"agent":{"version":null}});
    }
    last["document"]["header"]["agent"]["name"] = json!("Example");
    let result = read_success(run_view(
        first,
        http("200 OK", &last.to_string()),
        "original",
    ));
    assert_eq!(
        result["document"]["header"]["agent"],
        json!({"version":null,"name":"Example"})
    );
}

#[test]
fn full_rejects_a_fragment_that_overwrites_null() {
    let (mut first, last) = pages();
    first["document"]["messages"][0]["parts"][1]["text"] = Value::Null;
    failed(
        run(first, http("200 OK", &last.to_string())),
        "evidence_unavailable",
    );
}

#[test]
fn full_original_joins_usage_evidence_fragments() {
    let (mut first, mut last) = pages();
    let prefix = r#"{"id":"usage:1","scope":{"kind":"session"},"tokens":{"total":"4"#;
    for (page, offset, data, complete) in [
        (&mut first, 0, prefix, false),
        (&mut last, prefix.len(), r#"2"}}"#, true),
    ] {
        page["message_view"] = json!("original");
        page["page"]["fragments"]
            .as_array_mut()
            .unwrap()
            .push(json!({
                "path":"/usage_evidence/summaries/0","encoding":"json",
                "offset_bytes":offset,"data":data,"complete":complete
            }));
    }
    let result = read_success(run_view(
        first,
        http("200 OK", &last.to_string()),
        "original",
    ));
    assert_eq!(
        result["document"]["usage_evidence"],
        json!({"summaries":[
            {"id":"usage:1","scope":{"kind":"session"},"tokens":{"total":"42"}}
        ]})
    );
}

#[test]
fn full_parses_json_only_after_the_final_fragment() {
    let (mut first, mut last) = pages();
    let prefix =
        r#"{"message_id":"m3","role":"user","parts":[{"part_id":"p4","type":"text","text":"é"#;
    for (page, offset, data, complete) in [
        (&mut first, 0, prefix, false),
        (&mut last, prefix.len(), r#"cho"}]}"#, true),
    ] {
        page["page"]["fragments"].as_array_mut().unwrap().push(json!({
            "path":"/messages/2","encoding":"json","offset_bytes":offset,"data":data,"complete":complete
        }));
    }
    let result = read_success(run(first, http("200 OK", &last.to_string())));
    assert_eq!(
        result["document"]["messages"][2]["parts"][0]["text"],
        "écho"
    );
}

#[test]
fn full_limits_encoded_output_across_pages() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let server = thread::spawn(move || {
        // Each DEL takes six bytes in terminal-safe JSON. Every HTTP page
        // fits, but the encoded transcript exceeds the document output limit.
        let chunk = "\x7f".repeat(120 * 1024);
        let mut page = evidence_page();
        page["document"]["messages"][0]["parts"] = json!([{"part_id":"p","type":"text"}]);
        let last = (20 * 1024 * 1024) / chunk.len();
        let route = format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence");
        let mut target = format!("{route}&message_view=conversation");
        for index in 0..=last {
            page["page"]["next_cursor"] = json!((index < last).then(|| format!("cursor-{index}")));
            page["page"]["fragments"] = json!([{
                "path":"/messages/0/parts/0/text","encoding":"utf8",
                "offset_bytes":index * chunk.len(),"data":chunk,"complete":index == last
            }]);
            respond(&listener, &target, http("200 OK", &page.to_string()));
            target = format!("{route}&continuation=cursor-{index}");
        }
    });
    let output = fixture.run(&["get", SESSION, "--source", "cloud", "--full"]);
    server.join().unwrap();
    failed(output, "output_limit");
}

fn failed(output: Output, code: &str) {
    let body: Value = serde_json::from_slice(&output.stderr).unwrap();
    assert_eq!(body["error"]["code"], code, "{body}");
    assert_eq!(body["error"]["retryable"], false);
    assert_private_error(output, code);
}

#[test]
fn full_discards_earlier_pages_on_error() {
    for (path, value, code) in [
        ("/revision", json!(OTHER), "revision_changed"),
        ("/document/version", json!(2), "evidence_unavailable"),
        ("/workspace_id", json!(OTHER), "evidence_unavailable"),
        ("/session_id", json!(OTHER), "evidence_unavailable"),
        ("/message_view", json!("original"), "read_failed"),
        (
            "/page/next_cursor",
            json!("more+/="),
            "invalid_continuation",
        ),
        (
            "/page/fragments/0/offset_bytes",
            json!(4),
            "evidence_unavailable",
        ),
        (
            "/page/fragments/0/complete",
            json!(false),
            "evidence_unavailable",
        ),
        (
            "/page/ranges/0/start",
            json!(u32::MAX),
            "evidence_unavailable",
        ),
        (
            "/document/messages/1/message_id",
            json!("message:1"),
            "evidence_unavailable",
        ),
    ] {
        let (first, mut last) = pages();
        *last.pointer_mut(path).unwrap() = value;
        failed(run(first, http("200 OK", &last.to_string())), code);
    }
    failed(
        run(pages().0, http("403 Forbidden", "private-synthetic-body")),
        "forbidden",
    );
    failed(
        run(
            pages().0,
            "HTTP/1.1 200 OK\r\nContent-Length: 131073\r\n\r\n".into(),
        ),
        "output_limit",
    );
}

#[test]
fn event_matches_the_linked_result_as_a_pair() {
    let mut page = evidence_page();
    page["events"] = json!({"indexed":true,"truncated":false,"items":[{
        "event_id":"event:1","message_id":"call","part_id":"input","result_message_id":"message:1",
        "result_part_id":"part:1","skill":"review","mcp_server":"example","tool":"read",
        "operation":"read","outcome":"success","event_at":null
    }]});
    let result = read_success(read_targeted_evidence(&page, true));
    assert_eq!(result["events"], page["events"]);
    page["events"]["items"][0]["part_id"] = json!("part:1");
    page["events"]["items"][0]["result_part_id"] = json!("other");
    failed(read_targeted_evidence(&page, true), "evidence_unavailable");
}

#[test]
fn continuation_requires_a_matching_part_to_show_tool_data() {
    let mut page = evidence_page();
    page["page"]["fragments"] = json!([{
        "path":"/messages/0/parts/1/input","encoding":"json","offset_bytes":0,
        "data":"private-synthetic-body","complete":false
    }]);
    let read = |page: &Value| {
        let (origin, server) = serve(http("200 OK", &page.to_string()));
        let output = Fixture::new(&origin).run(&[
            "get",
            SESSION,
            "--source",
            "cloud",
            "--continuation",
            "more",
        ]);
        server.join().unwrap();
        output
    };
    let result = read_success(read(&page));
    assert_eq!(result["page"]["fragments"][0]["data_omitted"], true);
    assert!(!result.to_string().contains("private-synthetic-body"));
    page["target"] = json!({"kind":"part","message_id":"message:1","part_id":"part:1"});
    failed(read(&page), "evidence_unavailable");
    page["document"] = json!({"version":1});
    page["page"]["ranges"] = json!([]);
    let mut other = page["page"]["fragments"][0].clone();
    other["path"] = json!("/messages/0/parts/2/input");
    page["page"]["fragments"]
        .as_array_mut()
        .unwrap()
        .push(other);
    failed(read(&page), "evidence_unavailable");
}
