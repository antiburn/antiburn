use super::{
    Fixture, OTHER, SESSION, WORKSPACE, assert_private_error, http, item, read_success,
    search_page, serve,
};
use serde_json::{Value, json};
use std::process::Output;

fn read(args: &[&str], page: &Value) -> Output {
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let output = Fixture::new(&origin).run(args);
    server.join().unwrap();
    output
}

fn query_text(command: &str, args: &[&str], page: &Value) -> String {
    let (origin, server) = serve(http("200 OK", &page.to_string()));
    let fixture = Fixture::new(&origin);
    let output = fixture.run_connected(
        fixture
            .command()
            .args([command, "--workspace", WORKSPACE])
            .args(args),
    );
    server.join().unwrap();
    assert!(output.status.success());
    String::from_utf8(output.stdout).unwrap()
}

#[test]
fn empty_results_report_event_gaps_without_a_summary() {
    let mut page = search_page(vec![], 20, None);
    let args = [
        "--tool",
        "example",
        "--outcome",
        "failed",
        "--event-from",
        "2026-01-01T00:00:00Z",
    ];
    for missing_time in [true, false] {
        page["event_coverage"] = json!({
            "missing_index":false, "outdated_index":false,
            "missing_event_time":missing_time, "unknown_outcome":!missing_time
        });
        for command in ["list", "search"] {
            let text = query_text(command, &args, &page);
            assert_eq!(text.contains("missing event times"), missing_time);
            assert_eq!(text.contains("unknown outcomes"), !missing_time);
        }
    }
}

#[test]
fn session_usage_coverage_survives_a_server_group_limit() {
    let mut page = search_page(vec![item(SESSION, "Example", None)], 20, None);
    page["event_coverage"] = json!({
        "missing_index":false, "outdated_index":false,
        "missing_event_time":false, "unknown_outcome":false
    });
    page["summary"] = json!({
        "status":"available", "matched_sessions":"6", "distinct_authors":"1",
        "sessions_missing_index":"0",
        "token_usage":{
            "total_tokens":"12", "tokens_by_source":{"session":"12"},
            "sessions_by_coverage":{"complete":"1","partial":"2","unknown":"3"}
        },
        "events":{"status":"limit_exceeded","limit":100}
    });
    for command in ["list", "search"] {
        let text = query_text(command, &["--tool", "example", "--summary"], &page);
        assert!(text.contains("Sessions with partial usage: 2."));
        assert!(text.contains("Sessions with unknown usage: 3."));
        assert!(text.contains("Event totals unavailable"));
        assert!(!text.contains("100 events"));
    }
}

#[test]
fn only_the_selected_measurement_keeps_an_explicit_unknown() {
    for (sort, selected, omitted) in [
        ("total_tokens", "token_usage", "cost_estimate"),
        ("-cost", "cost_estimate", "token_usage"),
    ] {
        let mut page = search_page(vec![item(SESSION, "Unknown", None)], 20, None);
        page["sort"] = json!(sort);
        for command in ["list", "search"] {
            let result = read_success(read(
                &[command, "--workspace", WORKSPACE, "--sort", sort],
                &page,
            ));
            let row = &result["items"][0];
            assert_eq!(row.get(selected), Some(&Value::Null));
            assert!(row.get(omitted).is_none());
            assert!(row.get("session_token_usage").is_none());
            assert!(row.get("request_token_usage").is_none());
        }
    }
}

#[test]
fn missing_measurements_are_not_reported_as_unknown() {
    for (sort, field) in [("-total_tokens", "token_usage"), ("cost", "cost_estimate")] {
        let mut row = item(SESSION, "private-synthetic-body", None);
        row.as_object_mut().unwrap().remove(field);
        let mut page = search_page(vec![row], 20, None);
        page["sort"] = json!(sort);
        assert_private_error(
            read(&["search", "--source", "cloud", "--sort", sort], &page),
            "invalid response",
        );
    }
}

#[test]
fn even_an_empty_page_requires_workspace_and_coverage() {
    let args = ["list", "--workspace", WORKSPACE];
    let page = search_page(vec![], 20, None);
    for field in ["workspace_id", "index_coverage", "catalog_coverage"] {
        let mut missing = page.clone();
        missing.as_object_mut().unwrap().remove(field);
        assert_private_error(read(&args, &missing), "invalid response");
    }
    let mut invalid = page;
    invalid["index_coverage"] = Value::Null;
    assert_private_error(read(&args, &invalid), "invalid response");
    invalid["index_coverage"] = json!("complete");
    invalid["workspace_id"] = json!(OTHER);
    assert_private_error(read(&args, &invalid), "does not match");
}
