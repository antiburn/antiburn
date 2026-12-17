use super::{
    ErrorKind, Fixture, REVISION, ROUTE_PREFIX, SESSION, TcpListener, WORKSPACE,
    assert_cloud_request, assert_private_error, document, evidence_page, http, json, read_success,
    serve, serve_on,
};

#[test]
fn default_and_explicit_evidence_stop_after_one_page_with_summary() {
    let mut page = evidence_page();
    page["summary"] = json!({
        "project_label":"Synthetic project","token_usage":null,
        "cost_estimate":{"estimated_api_cost_usd":null,"coverage":"unknown",
            "rate_coverage":"unknown","cost_by_usage_source_usd":{}}
    });
    page["page"]["next_cursor"] = json!("next+/=");
    let target = format!(
        "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view=conversation"
    );
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let response = http("200 OK", &page.to_string());
    for explicit in [false, true] {
        let mut args = vec!["get", SESSION, "--source", "cloud"];
        if explicit {
            args.push("--evidence");
        }
        let server = serve_on(listener.try_clone().unwrap(), response.clone());
        let result = read_success(fixture.run(&args));
        assert_eq!(result["summary"], page["summary"]);
        assert_eq!(result["page"], page["page"]);
        assert_eq!(result["document"]["version"], 1);
        assert!(result.get("schema_version").is_none());
        assert_cloud_request(server, &target);

        let server = serve_on(listener.try_clone().unwrap(), response.clone());
        assert!(fixture.render(&args).contains("Continuation: next+/="));
        assert_cloud_request(server, &target);
    }
}

#[test]
fn every_cloud_get_requires_a_page_and_document_version() {
    let mut missing_version = evidence_page();
    missing_version["document"]
        .as_object_mut()
        .unwrap()
        .remove("version");
    let mut missing_page = evidence_page();
    missing_page.as_object_mut().unwrap().remove("page");
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    for options in [
        vec![],
        vec!["--evidence"],
        vec!["--full"],
        vec!["--continuation", "next"],
    ] {
        let mut args = vec!["get", SESSION, "--source", "cloud"];
        args.extend(options);
        for page in [&missing_version, &missing_page] {
            let server = serve_on(
                listener.try_clone().unwrap(),
                http("200 OK", &page.to_string()),
            );
            let output = fixture.run(&args);
            assert_private_error(output, "evidence_unavailable");
            server.join().unwrap();
        }
    }
}

#[test]
fn cloud_reads_require_the_selected_message_view() {
    for (options, body) in [
        (vec![], document(SESSION, "private-synthetic-body")),
        (vec!["--evidence"], evidence_page()),
    ] {
        for (selected, echoed, error) in [
            ("conversation", None, Some("message_view_unavailable")),
            (
                "conversation",
                Some(json!("original")),
                Some("different message view"),
            ),
            (
                "original",
                Some(json!("conversation")),
                Some("different message view"),
            ),
            ("original", Some(json!(null)), Some("Cloud")),
            ("original", Some(json!("unknown")), Some("Cloud")),
            ("original", None, Some("message_view_unavailable")),
        ] {
            let mut body = body.clone();
            if let Some(echo) = echoed {
                body["message_view"] = echo;
            } else {
                body.as_object_mut().unwrap().remove("message_view");
            }
            let (origin, server) = serve(http("200 OK", &body.to_string()));
            let fixture = Fixture::new(&origin);
            let mut args = vec![
                "get",
                SESSION,
                "--source",
                "cloud",
                "--message-view",
                selected,
            ];
            args.extend(&options);
            let output = fixture.run(&args);
            assert_private_error(output, error.unwrap());
            assert_cloud_request(
                server,
                &format!(
                    "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&message_view={selected}"
                ),
            );
        }
    }
}

#[test]
fn original_view_never_retries_without_the_selected_view() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    fixture.set_cloud_option("request_timeout_secs", json!(1));
    let server = serve_on(
        listener.try_clone().unwrap(),
        http("400 Bad Request", r#"{"code":"invalid_query"}"#),
    );
    assert_private_error(
        fixture.run(&[
            "get",
            SESSION,
            "--source",
            "cloud",
            "--message-view",
            "original",
            "--revision",
            REVISION,
        ]),
        "invalid_query",
    );
    assert_cloud_request(
        server,
        &format!(
            "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&revision={REVISION}&message_view=original"
        ),
    );
    assert!(
        matches!(listener.accept(), Err(error) if error.kind() == ErrorKind::WouldBlock),
        "the CLI retried after invalid_query"
    );
}

#[test]
fn evidence_keeps_attachment_markers_and_sparse_anchors_without_headers() {
    let mut page = evidence_page();
    let envelope = page.as_object_mut().unwrap();
    envelope.remove("title");
    envelope.remove("events");
    page["document"] = json!({
        "version": 1,
        "messages": [
            {"parts": [{
                "part_id": "part:15",
                "type": "artifact",
                "content_state": "unavailable",
                "display_filename": "sample\u{2060}.png",
                "display_file_type": "image/png",
                "tool_call_part_id": "part:3"
            }]}
        ]
    });
    page["page"]["ranges"] = json!([
        {"path":"/messages","start":9},
        {"path":"/messages/9/parts","start":15}
    ]);
    let query = format!(
        "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?view=evidence&continuation=next"
    );
    let args = [
        "get",
        SESSION,
        "--source",
        "cloud",
        "--continuation",
        "next",
    ];
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let result = read_success(Fixture::new(&origin).run(&args));
    assert_eq!(result["page"]["ranges"], page["page"]["ranges"]);
    assert_eq!(result["document"]["messages"], page["document"]["messages"]);
    assert_cloud_request(server, &query);

    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let fixture = Fixture::new(&origin);
    let output = fixture.run_connected(fixture.command().args(args));
    assert!(output.status.success(), "{:?}", output.stderr);
    let text = String::from_utf8(output.stdout).unwrap();
    assert!(text.contains(r"Attachment: sample\u{2060}.png (image/png) [bytes unavailable]"));
    assert!(text.contains("Part: part:15"));
    assert!(!text.contains("Untitled session"));
    assert_cloud_request(server, &query);

    page.as_object_mut().unwrap().remove("message_view");
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let mut original = args.to_vec();
    original.extend(["--message-view", "original"]);
    assert_private_error(
        Fixture::new(&origin).run(&original),
        "message_view_unavailable",
    );
    assert_cloud_request(server, &query);
}

#[test]
fn original_read_keeps_request_costs_separate_from_session_totals() {
    let mut body = document(SESSION, "Synthetic model use.");
    body["message_view"] = json!("original");
    body["summary"] = json!({
        "token_usage":{"source":"session","coverage":"complete","total_tokens":"60"},
        "request_token_usage":{"coverage":"partial","request_count":"1","total_tokens":"50"},
        "pricing":{"kind":"single","source":"example","version":"test-edition","effective_on":"2026-01-01","calculation_id":"test"},
        "cost_estimate":{"estimated_api_cost_usd":"0.006000","coverage":"partial","rate_coverage":"complete",
            "cost_by_usage_source_usd":{"measured_requests":"0.005000","session_remainder":"0.001000"}},
        "model_usage":{"coverage":"partial","truncated":false,"items":[
            {"provider":"example","model":"alpha","request_count":"1","token_usage":{"total_tokens":"50"},
             "cost_estimate":{"estimated_api_cost_usd":"0.005000","coverage":"partial","rate_coverage":"complete",
                "cost_by_usage_source_usd":{"measured_requests":"0.005000"}}}
        ],"unattributed":{"request_count":null,"token_usage":{"total_tokens":"10"},
            "cost_estimate":{"estimated_api_cost_usd":"0.001000","coverage":"partial","rate_coverage":"complete",
                "cost_by_usage_source_usd":{"session_remainder":"0.001000"}}}}
    });
    body["document"]["requests"] = json!([{
        "request_id":"request:1","provider":"example","resolved_model":"alpha",
        "token_usage":{"source":"requests","coverage":"complete","total_tokens":"50"},
        "cost_estimate":{"estimated_api_cost_usd":"0.005000","coverage":"partial","usage_source":"measured_requests","rate_source":"exact","pricing_model":"alpha"}
    }]);
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--message-view",
        "original",
    ]));
    server.join().unwrap();
    body.as_object_mut().unwrap().remove("schema_version");
    assert_eq!(result, body);
}

#[test]
fn full_original_preserves_public_reasoning_time_and_attachment_fields() {
    let mut body = document(SESSION, "Synthetic original reply.");
    body["message_view"] = json!("original");
    body["document"]["messages"][0]["parts"] = json!([
        {"part_id":"part:3","type":"thinking","content_state":"complete",
         "representation":"source_text","duration_ms":"915","text":"Check the order."},
        {"part_id":"part:6","type":"artifact","content_state":"unavailable",
         "display_filename":"sample.png","display_file_type":"image/png","tool_call_part_id":"part:2"}
    ]);
    let (origin, server) = serve(http("200 OK", &body.to_string()));
    let result = read_success(Fixture::new(&origin).run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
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
