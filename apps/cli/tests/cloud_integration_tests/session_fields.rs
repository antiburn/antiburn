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
