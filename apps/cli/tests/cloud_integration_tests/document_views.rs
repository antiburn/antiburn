use super::{
    Fixture, REVISION, ROUTE_PREFIX, SESSION, TcpListener, WORKSPACE, assert_cloud_request,
    assert_private_error, document, evidence_page, http, json, read_success, serve, serve_on,
};

#[test]
fn cloud_reads_require_the_selected_message_view() {
    for (options, query, body) in [
        (vec![], "", document(SESSION, "private-synthetic-body")),
        (vec!["--evidence"], "view=evidence&", evidence_page()),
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
            ("original", None, None),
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
            if let Some(error) = error {
                assert_private_error(output, error);
            } else {
                let result = read_success(output);
                if options.is_empty() {
                    assert_eq!(result, body);
                } else {
                    assert_eq!(result["document"], body["content"]["document"]);
                    assert_eq!(result["ranges"], body["content"]["ranges"]);
                }
            }
            assert_cloud_request(
                server,
                &format!(
                    "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?{query}message_view={selected}"
                ),
            );
        }
    }
}

#[test]
fn an_old_server_can_read_original_after_rejecting_the_new_query_field() {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let fixture = Fixture::new(&format!("http://{}", listener.local_addr().unwrap()));
    let mut body = document(SESSION, "Synthetic original reply.");
    body.as_object_mut().unwrap().remove("message_view");
    let first = serve_on(
        listener.try_clone().unwrap(),
        http("400 Bad Request", r#"{"code":"invalid_query"}"#),
    );
    let legacy_reply = http("200 OK", &body.to_string());
    let requests = std::thread::spawn(move || {
        assert_cloud_request(
            first,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?expected_revision={REVISION}&message_view=original"
            ),
        );
        let second = serve_on(listener, legacy_reply);
        assert_cloud_request(
            second,
            &format!(
                "{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?expected_revision={REVISION}"
            ),
        );
    });
    let result = read_success(fixture.run(&[
        "get",
        SESSION,
        "--source",
        "cloud",
        "--message-view",
        "original",
        "--matched-revision",
        REVISION,
    ]));
    requests.join().unwrap();
    assert_eq!(result, body);
}

#[test]
fn evidence_keeps_attachment_markers_and_sparse_anchors_without_headers() {
    let mut page = evidence_page();
    let envelope = page.as_object_mut().unwrap();
    envelope.remove("title");
    envelope.remove("events");
    page["content"]["document"] = json!({
        "version": 1,
        "messages": [
            {"parts": [{
                "id": "part:15",
                "type": "artifact",
                "content_state": "unavailable",
                "display_filename": "sample\u{2060}.png",
                "display_file_type": "image/png",
                "tool_call_part_id": "part:3"
            }]}
        ]
    });
    page["content"]["ranges"] = json!([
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
    assert_eq!(result["ranges"], page["content"]["ranges"]);
    assert_eq!(
        result["document"]["messages"],
        page["content"]["document"]["messages"]
    );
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
fn full_original_preserves_public_reasoning_time_and_attachment_fields() {
    let mut body = document(SESSION, "Synthetic original reply.");
    body["message_view"] = json!("original");
    body["document"]["messages"][0]["parts"] = json!([
        {"id":"part:3","type":"thinking","content_state":"complete",
         "representation":"source_text","duration_ms":"915","text":"Check the order."},
        {"id":"part:6","type":"artifact","content_state":"unavailable",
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
    assert_eq!(result, body);
    assert_cloud_request(
        server,
        &format!("{ROUTE_PREFIX}/{WORKSPACE}/sessions/{SESSION}/document?message_view=original"),
    );
}
