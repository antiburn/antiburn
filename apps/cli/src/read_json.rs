//! Format validated reads after access, identity and revision checks.

mod transcript;

use serde::Serialize;
use serde_json::{Value, json};

use crate::{document::encode_json, sessions::SearchResponse};

pub(crate) use transcript::document;
#[cfg(feature = "cloud")]
pub(crate) use transcript::evidence;

fn envelope(response: &impl Serialize) -> Result<Value, String> {
    serde_json::to_value(response).map_err(|_| "could not format the response as JSON".into())
}

#[cfg(feature = "cloud")]
pub(crate) fn render(value: &impl Serialize) -> Result<String, String> {
    String::from_utf8(encode_json(value)?).map_err(|_| "invalid JSON encoding".into())
}

fn omit_nulls(value: &mut Value) {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, field| !field.is_null());
    }
}

/// Keep both identities only when a search can return both sources.
pub(crate) fn search(response: &SearchResponse, sort: Option<&str>) -> Result<Vec<u8>, String> {
    let mut body = envelope(response)?;
    let source = response.source;
    let catalog = body.get("catalog_coverage").cloned();
    for row in body["sessions"].as_array_mut().into_iter().flatten() {
        if source == "all" {
            if let Some(cloud) = row.get_mut("cloud") {
                session(cloud, sort, true, catalog.as_ref());
            }
        } else {
            *row = row[source].take();
            if source == "cloud" {
                session(row, sort, false, catalog.as_ref());
            }
        }
    }
    if let Some(sort) = sort {
        body["sort"] = json!(sort);
    }
    encode_json(&body)
}

#[cfg(feature = "cloud")]
pub(crate) fn list(
    response: &impl Serialize,
    workspace: uuid::Uuid,
    sort: Option<&str>,
) -> Result<String, String> {
    let mut body = envelope(response)?;
    body["source"] = json!("cloud");
    body["workspace_id"] = json!(workspace);
    if let Some(sort) = sort {
        body["sort"] = json!(sort);
    }
    let catalog = body.get("catalog_coverage").cloned();
    for row in body["items"].as_array_mut().into_iter().flatten() {
        session(row, sort, false, catalog.as_ref());
    }
    render(&body)
}

/// Keep the reported counters for token sorts. Native and request counts can
/// overlap. Never add them or invent a missing sort key.
fn session(row: &mut Value, sort: Option<&str>, mixed: bool, catalog: Option<&Value>) {
    let Some(fields) = row.as_object_mut() else {
        return;
    };
    if !mixed {
        fields.remove("workspace_id");
    }
    if fields.get("catalog_coverage") == catalog {
        fields.remove("catalog_coverage");
    }
    let key = sort.unwrap_or_default().trim_start_matches('-');
    if key != "cost" {
        fields.remove("cost");
    }
    if key != "total_tokens" {
        fields.remove("usage");
    } else if let Some(usage) = fields.get_mut("usage").and_then(Value::as_object_mut) {
        usage.remove("coverage_reasons");
    }
    if let Some(relationships) = fields
        .get_mut("relationships")
        .and_then(Value::as_object_mut)
    {
        relationships.retain(|_, value| !value.is_null() && value != false);
    }
    if fields.contains_key("links") {
        for key in [
            "repositories",
            "pull_requests",
            "repositories_truncated",
            "pull_requests_truncated",
        ] {
            fields.remove(key);
        }
    }
    for key in ["author", "agent", "match", "matched_event"] {
        if let Some(value) = fields.get_mut(key) {
            omit_nulls(value);
        }
    }
    fields.retain(|_, value| !value.is_null() && !value.as_object().is_some_and(|v| v.is_empty()));
    let links = if row.get("links").is_some() {
        &mut row["links"]
    } else {
        row
    };
    for key in ["repositories", "pull_requests"] {
        for link in links
            .get_mut(key)
            .and_then(Value::as_array_mut)
            .into_iter()
            .flatten()
        {
            if let Some(fields) = link.as_object_mut() {
                fields.remove("url");
                fields.remove("title");
            }
            omit_nulls(link);
        }
    }
}
