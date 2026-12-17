use super::{
    Fixture, REVISION, SESSION, WORKSPACE, assert_private_error, document, evidence_page,
    expect_search, http, item, json, read_success, search_page, serve,
};
use std::net::TcpListener;

#[test]
fn only_adjacent_successful_results_with_call_ids_share_a_summary() {
    let mut page = evidence_page();
    let result = |id: u8, status: &str| {
        json!({
            "part_id":format!("p{id}"),"name":"read","type":"tool_result",
            "tool_call_part_id":format!("call{id}"),"outcome":{"status":status},
            "output":[{"format":"text","value":format!("result {id}")}]
        })
    };
    let mut unpaired = result(5, "succeeded");
    unpaired
        .as_object_mut()
        .unwrap()
        .remove("tool_call_part_id");
    page["document"]["messages"][0]["parts"] = json!([
        result(1, "succeeded"),
        result(2, "succeeded"),
        result(3, "failed"),
        result(4, "succeeded"),
        unpaired
    ]);
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let body = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--evidence",
    ]));
    server.join().unwrap();
    let parts = &body["document"]["messages"][0]["parts"];
    assert_eq!(parts[0]["count"], 2);
    assert!(parts[0].get("output").is_none());
    assert_eq!(
        parts[0]["additional_results"][0],
        json!({"part_id":"p2","tool_call_part_id":"call2"})
    );
    assert_eq!(parts[1]["outcome"]["status"], "failed");
    assert_eq!(parts[2]["part_id"], "p4");
    assert_eq!(parts[3]["part_id"], "p5");
}

#[test]
fn repeated_continuation_stops_the_read() {
    let mut page = evidence_page();
    page["page"]["next_cursor"] = json!("same");
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    assert_private_error(
        Fixture::new(&origin).run(&[
            "get",
            SESSION,
            "--source",
            "cloud",
            "--continuation",
            "same",
        ]),
        "repeated",
    );
    server.join().unwrap();
}

#[test]
fn search_keeps_separate_text_and_event_targets_and_one_cursor() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let mut hit = item(SESSION, "Timeout", Some("example/one"));
    hit["execution_origin"] = json!("hosted");
    hit["match"] =
        json!({"field":"text","target":{"kind":"part","message_id":"m1","part_id":"p1"}});
    hit["matched_event"] = json!({"event_id":"example-event","message_id":"m2","part_id":"p2","tool":"bash","outcome":"failed"});
    let mut reply = search_page(vec![hit], 20, Some("next"));
    reply["event_coverage"] = json!({"missing_index":false,"outdated_index":false,"missing_event_time":true,"unknown_outcome":false});
    let result = expect_search(
        &listener,
        &fixture,
        &[
            "search",
            "timeout",
            "--source",
            "cloud",
            "--outcome",
            "failed",
        ],
        json!({"view":"flat","query":"timeout","outcome":"failed","limit":20}),
        reply,
    );
    assert_eq!(result["workspace_id"], WORKSPACE);
    assert_eq!(result["page"]["next_cursor"], "next");
    assert!(result.get("next_cursor").is_none());
    assert_eq!(result["event_coverage"]["missing_event_time"], true);
    let row = &result["items"][0];
    assert_eq!(row["execution_origin"], "hosted");
    assert_eq!(row["match"]["target"]["part_id"], "p1");
    assert_eq!(row["matched_event"]["part_id"], "p2");
    assert_eq!(row["revision"], REVISION);
    assert!(row.get("source_key").is_none());
}

#[test]
fn mixed_search_keeps_both_identities_and_source_coverage() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let fixture = Fixture::new(&origin);
    fixture.local_database(&origin);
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
    let pair = &result["items"][0];
    assert_eq!(pair["cloud"]["workspace_id"], WORKSPACE);
    assert_eq!(pair["local"]["identity"]["session_id"], "sample-one");
    assert_eq!(result["sources"]["cloud"]["truncated"], false);
    assert_eq!(result["sources"]["local"]["truncated"], false);
}

#[test]
fn only_an_exact_part_read_includes_tool_output_in_the_conversation() {
    let mut page = evidence_page();
    let part = json!({
        "part_id":"part:1","type":"tool_result","name":"bash",
        "outcome":{"status":"failed","exit_code":"1"},
        "output":[{"format":"text","value":"synthetic failure details"}]
    });
    page["document"]["messages"][0]["parts"] = json!([part]);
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
    for exact in [false, true] {
        if exact {
            args.extend(["--part-id", "part:1"]);
        }
        let (origin, server) = serve(http("200 OK", &page.to_string()));
        let result = read_success(Fixture::new(&origin).run(&args));
        server.join().unwrap();
        let action = &result["document"]["messages"][0]["parts"][0];
        assert_eq!(action["outcome"], part["outcome"]);
        if exact {
            assert_eq!(action["output"], part["output"]);
        } else {
            assert!(!result.to_string().contains("synthetic failure details"));
        }
    }
}

#[test]
fn sparse_part_restores_only_the_validated_citation() {
    let mut page = evidence_page();
    page["document"]["messages"] = json!([
        {"parts":[{"part_id":"part:1","type":"text","text":"Evidence"}]}
    ]);
    page["page"]["ranges"] =
        json!([{"path":"/messages","start":4},{"path":"/messages/4/parts","start":8}]);
    let args = [
        "get",
        SESSION,
        "--source",
        "cloud",
        "--revision",
        REVISION,
        "--message-id",
        "message:1",
        "--part-id",
        "part:1",
    ];
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let result = read_success(Fixture::new(&origin).run(&args));
    server.join().unwrap();
    assert_eq!(result["target"]["message_id"], "message:1");
    assert_eq!(result["page"]["ranges"], page["page"]["ranges"]);
    let message = &result["document"]["messages"][0];
    assert_eq!(message["message_id"], "message:1");
    assert!(message.get("role").is_none());
    assert_eq!(message["parts"][0]["text"], "Evidence");
    page["document"]["messages"][0]["message_id"] = json!("other");
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    assert_private_error(Fixture::new(&origin).run(&args), "does not match");
    server.join().unwrap();
}

#[test]
fn browsing_keeps_utf8_offsets_without_dumping_tool_fragments() {
    let mut page = evidence_page();
    page["document"]["messages"] = json!([{
        "message_id":"m1","role":"assistant","recorded_at":"2026-01-01T00:00:00Z",
        "parts":[{"part_id":"p1","type":"text"}]
    }]);
    page["page"]["ranges"] = json!([{"path":"/messages/0/parts","start":1}]);
    page["page"]["fragments"] = json!([
        {"path":"/messages/0/parts/1/text","encoding":"utf8","offset_bytes":4,"data":"café","complete":false},
        {"path":"/messages/0/parts/2/output","encoding":"json","offset_bytes":0,"data":"payload","complete":false}
    ]);
    page["page"]["next_cursor"] = json!("next");
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--evidence",
    ]));
    server.join().unwrap();
    assert_eq!(result["page"]["next_cursor"], "next");
    assert_eq!(result["document"]["messages"], page["document"]["messages"]);
    assert!(result["document"].get("notice").is_none());
    assert_eq!(result["page"]["fragments"][0], page["page"]["fragments"][0]);
    assert_eq!(result["page"]["fragments"][1]["data_omitted"], true);
    assert!(!result.to_string().contains("payload"));
}

#[test]
fn exact_tool_output_uses_the_echoed_target_without_message_metadata() {
    let mut page = evidence_page();
    page["document"]["messages"][0]["parts"] =
        json!([{"part_id":"part:1","type":"tool_result","name":"read"}]);
    page["page"]["next_cursor"] = json!("first");
    let read = |page: &serde_json::Value, args: &[&str]| {
        let (origin, server) = serve(http("200 OK", &page.to_string()));
        let result = read_success(Fixture::new(&origin).run(args));
        server.join().unwrap();
        result
    };
    let mut result = read(
        &page,
        &[
            "get",
            SESSION,
            "--source",
            "cloud",
            "--revision",
            REVISION,
            "--message-id",
            "message:1",
            "--part-id",
            "part:1",
        ],
    );
    assert_eq!(result["target"]["part_id"], "part:1");
    page["target"] = result["target"].clone();
    page["document"] = json!({"version":1});
    page["page"]["ranges"] = json!([]);
    let mut joined = String::new();
    for (chunk, next) in [
        (r#"[{"format":"text","value":"café"#, Some("last")),
        (r#" done"}]"#, None),
    ] {
        page["page"]["fragments"] = json!([{
            "path":"/messages/4/parts/9/output", "encoding":"json",
            "offset_bytes":joined.len(), "data":chunk, "complete":next.is_none()
        }]);
        page["page"]["next_cursor"] = json!(next);
        result = read(
            &page,
            &[
                "get",
                SESSION,
                "--source",
                "cloud",
                "--continuation",
                result["page"]["next_cursor"].as_str().unwrap(),
            ],
        );
        assert_eq!(result["target"], page["target"]);
        assert_eq!(result["page"]["fragments"], page["page"]["fragments"]);
        joined.push_str(result["page"]["fragments"][0]["data"].as_str().unwrap());
    }
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&joined).unwrap()[0]["value"],
        "café done"
    );
}

#[test]
fn fragments_require_a_speaker_and_a_typed_part_on_this_page() {
    let mut page = evidence_page();
    page["document"]["messages"] = json!([
        {"parts":[{"type":"text"}]},
        {"role":"user","parts":[{},{"type":"refusal"}]}
    ]);
    page["page"]["fragments"] = [(0, 0), (1, 0), (1, 2), (2, 0), (1, 1)]
        .into_iter()
        .map(|(m, p)| {
            json!({
                "path":format!("/messages/{m}/parts/{p}/text"),
                "encoding":"utf8","offset_bytes":3,"data":"fragment","complete":true
            })
        })
        .collect();
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--evidence",
    ]));
    server.join().unwrap();
    let fragments = result["page"]["fragments"].as_array().unwrap();
    for fragment in &fragments[..4] {
        assert_eq!(fragment["data_omitted"], true);
        assert!(fragment.get("data").is_none());
        assert_eq!(fragment["offset_bytes"], 3);
    }
    assert_eq!(fragments[4]["data"], "fragment");
}

#[test]
fn explicit_null_role_is_not_a_sparse_speaker() {
    let mut page = evidence_page();
    page["document"]["messages"] = json!([
        {"role":null,"parts":[{"type":"text","text":"Unclassified text"}]},
        {"role":"assistant","parts":[{"type":"text","text":"Visible answer"}]}
    ]);
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--evidence",
    ]));
    server.join().unwrap();
    assert!(!result.to_string().contains("Unclassified text"));
    assert!(result.to_string().contains("Visible answer"));
}

#[test]
fn text_reads_filter_setup_by_view_and_suggest_only_missing_options() {
    let mut full = document(SESSION, "Visible answer");
    full["document"]["messages"]
        .as_array_mut()
        .unwrap()
        .push(json!({
            "message_id":"setup","role":"developer","parts":[
                {"part_id":"p1","type":"text","content_state":"complete","text":"Setup instructions"},
                {"part_id":"p2","type":"thinking","content_state":"complete","text":"Hidden reasoning"}
            ]
        }));
    let mut page = evidence_page();
    page["document"] = full["document"].clone();
    for (flag, mut reply) in [("--full", full), ("--evidence", page)] {
        for view in ["conversation", "original"] {
            reply["message_view"] = json!(view);
            let (origin, server) = serve(http("200 OK", &reply.to_string()));
            let fixture = Fixture::new(&origin);
            let output = fixture.run_connected(fixture.command().args([
                "get",
                SESSION,
                "--source",
                "cloud",
                flag,
                "--message-view",
                view,
            ]));
            server.join().unwrap();
            assert!(output.status.success());
            let text = String::from_utf8(output.stdout).unwrap();
            assert!(text.contains("Visible answer"));
            assert_eq!(text.contains("Setup instructions"), view == "original");
            assert!(!text.contains("Hidden reasoning"));
            if flag == "--full" {
                assert_eq!(
                    text.contains("--message-view original"),
                    view == "conversation"
                );
                assert!(text.contains("--json for recorded details."));
            }
        }
    }
}

#[test]
fn text_read_explains_why_an_untyped_part_is_missing() {
    let mut page = evidence_page();
    page["document"]["messages"][0]["parts"] =
        json!([{"part_id":"part:1","text":"unclassified content"}]);
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let fixture = Fixture::new(&origin);
    let output = fixture.run_connected(fixture.command().args([
        "get",
        SESSION,
        "--source",
        "cloud",
        "--evidence",
    ]));
    server.join().unwrap();
    assert!(output.status.success());
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains("message:1 / part:1\nText omitted"));
    assert!(text.contains("part type. Restart with --message-view original --json"));
    assert!(!text.contains("unclassified content"));
}

#[test]
fn sparse_fragments_follow_the_speaker_and_part_at_the_original_offsets() {
    let mut page = evidence_page();
    let content = &mut page;
    content["page"]["ranges"] = json!([
        {"path":"/messages","start":4},
        {"path":"/messages/4/parts","start":8}
    ]);
    content["document"]["messages"] = json!([
        {"role":"assistant","parts":[{"type":"thinking"},{"type":"text"}]},
        {"role":"system","parts":[{"type":"text"}]}
    ]);
    let fragment = |path: &str, data: &str| json!({"path":path,"encoding":"utf8","offset_bytes":0,"data":data,"complete":true});
    content["page"]["fragments"] = json!([
        fragment("/messages/4/parts/8/text", "hidden reasoning"),
        fragment("/messages/4/parts/9/text", "visible answer"),
        fragment("/messages/5/parts/0/text", "hidden setup")
    ]);
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--evidence",
    ]));
    server.join().unwrap();
    assert_eq!(result["page"]["fragments"][0]["data_omitted"], true);
    assert_eq!(result["page"]["fragments"][1]["data"], "visible answer");
    assert_eq!(result["page"]["fragments"][2]["data_omitted"], true);
    assert!(!result.to_string().contains("hidden"));
}

#[test]
fn empty_page_explains_the_message_gap_and_how_to_continue() {
    let mut page = evidence_page();
    page["document"] = json!({
        "version":1,"messages":[],
        "coverage":{"limitations":[
            {"area":"billing","reason":"unknown_rate"},
            {"area":"messages","reason":"missing_history"}
        ]}
    });
    page["page"]["next_cursor"] = json!("next");
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--evidence",
    ]));
    server.join().unwrap();
    let notice = result["document"]["notice"].as_str().unwrap();
    assert!(notice.contains("missing_history"));
    assert!(!notice.contains("unknown_rate"));
    assert!(notice.contains("--continuation"));
}

#[test]
fn full_and_paged_reads_keep_failed_actions_and_group_gaps() {
    let mut full = document(SESSION, "Decision");
    let doc = &mut full["document"];
    doc["header"]["execution_origin"] = json!("mixed");
    doc["coverage"]["limitations"] = json!([{"area":"messages","reason":"missing","count":12},{"area":"messages","reason":"missing"},
            {"area":"messages","reason":"missing","note":"gap","start":"a","end":"b","count":3},
            {"area":"messages","reason":"missing","note":"gap","start":"c","end":"d"},
            {"area":"messages","reason":"missing","note":"other","start":"c","end":"d"}]);
    doc["messages"][0]["parts"].as_array_mut().unwrap().extend([
        json!({"type":"thinking","part_id":"hidden","content_state":"complete","text":"omit"}),
        json!({"type":"tool_result","content_state":"complete","part_id":"p3","name":"bash","tool_call_part_id":"p2",
            "outcome":{"status":"failed","exit_code":"1"},"output":[{"format":"text","value":"omit"}]}),
        json!({"type":"skill_use","part_id":"p4","content_state":"complete","name":"review","status":"loaded","text":"omit"}),
        json!({"type":"structured","part_id":"p5","content_state":"complete","semantic_type":"antiburn.codex_event",
            "value":{"format":"json","value":{"code":"rate_limit","status":"failed","detail":"omit"}}})
    ]);
    let mut page = evidence_page();
    page["document"] = doc.clone();
    for (flag, reply) in [("--full", full), ("--evidence", page)] {
        let args = ["get", SESSION, "--source", "cloud", flag];
        let (origin, server) = serve(http("200 OK", &reply.to_string()));
        let fixture = Fixture::new(&origin);
        let result = read_success(fixture.run(&args));
        server.join().unwrap();
        assert_eq!(result["stale"], reply["stale"]);
        let doc = &result["document"];
        assert_eq!(doc["header"]["execution_origin"], "mixed");
        let limitations = doc["coverage"]["limitations"].as_array().unwrap();
        assert_eq!(limitations.len(), 4);
        assert_eq!(limitations[0]["count"], 13);
        assert_eq!(limitations[1]["count"], 3);
        assert_eq!(limitations[1]["start"], "a");
        let parts = &doc["messages"][0]["parts"];
        assert_eq!(parts[0]["text"], "Decision");
        assert_eq!(parts[1]["tool_call_part_id"], "p2");
        assert_eq!(parts[1]["outcome"]["exit_code"], "1");
        assert_eq!(parts[2]["part_id"], "p4");
        assert_eq!(parts[2]["status"], "loaded");
        assert_eq!(parts[3]["part_id"], "p5");
        assert_eq!(parts[3]["code"], "rate_limit");
        assert_eq!(parts[3]["status"], "failed");
        assert!(!doc.to_string().contains("omit"));
        let (origin, server) = serve(http("200 OK", &reply.to_string()));
        let fixture = Fixture::new(&origin);
        let text = fixture.run_connected(fixture.command().args(args));
        server.join().unwrap();
        let text = String::from_utf8(text.stdout).unwrap();
        assert!(text.contains("message:1 / p3"));
        assert!(text.contains("bash · failed · exit 1 · call p2"));
        assert!(text.contains("message:1 / p4\nskill_use: review · loaded"));
        assert!(text.contains("message:1 / p5\nantiburn.codex_event: rate_limit · failed"));
        assert!(!text.contains("omit"));
    }
}
