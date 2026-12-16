//! Project validated public responses after access, identity and revision checks.
//! Keep the wire types and the default JSON serializers independent of this format.

mod transcript;

use serde::Serialize;
use serde_json::{Value, json};

use crate::{document::encode_json, sessions::SearchResponse};

pub(crate) use transcript::document;
#[cfg(feature = "cloud")]
pub(crate) use transcript::evidence;

fn envelope(response: &impl Serialize) -> Result<Value, String> {
    let mut value = serde_json::to_value(response).map_err(|_| "could not format compact JSON")?;
    value["compact_version"] = json!(1);
    Ok(value)
}

#[cfg(feature = "cloud")]
fn render(value: &Value) -> Result<String, String> {
    String::from_utf8(encode_json(value)?).map_err(|_| "invalid compact encoding".into())
}

fn omit_nulls(value: &mut Value) {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|_, field| !field.is_null());
    }
}

/// Keep one navigation object, including for older Cloud responses without `page`.
pub(crate) fn search(response: &SearchResponse, sort: Option<&str>) -> Result<Vec<u8>, String> {
    let mut body = envelope(response)?;
    let fields = body.as_object_mut().ok_or("invalid search result")?;
    fields.remove("rank_version");
    let mut page = fields.remove("page").unwrap_or_else(|| json!({}));
    for key in ["next_cursor", "previous_cursor", "truncated"] {
        if let Some(value) = fields.remove(key) {
            page[key] = value;
        }
    }
    omit_nulls(&mut page);
    let source = response.source;
    if source != "all" {
        fields.remove("sources");
    }
    body["page"] = page;
    let catalog = body.get("catalog_coverage").cloned();
    for row in body["sessions"].as_array_mut().into_iter().flatten() {
        if source == "all" {
            if let Some(cloud) = row.get_mut("cloud") {
                session(cloud, sort, true, catalog.as_ref());
            }
            if let Some(local) = row.get_mut("local") {
                omit_nulls(local);
            }
        } else {
            *row = row[source].take();
            if source == "cloud" {
                session(row, sort, false, catalog.as_ref());
            } else {
                omit_nulls(row);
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
    if let Some(fields) = body.as_object_mut() {
        fields.remove("rank_version");
    }
    omit_nulls(&mut body["page"]);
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

#[cfg(feature = "cloud")]
pub(crate) fn directory(
    response: &impl Serialize,
    workspace: Option<uuid::Uuid>,
) -> Result<String, String> {
    let mut body = envelope(response)?;
    if let Some(workspace) = workspace {
        body["workspace_id"] = json!(workspace);
    }
    omit_nulls(&mut body["page"]);
    for item in body["items"].as_array_mut().into_iter().flatten() {
        omit_nulls(item);
    }
    render(&body)
}

#[cfg(feature = "cloud")]
pub(crate) fn costs(response: &impl Serialize) -> Result<String, String> {
    let mut body = envelope(response)?;
    body["date_basis"] = json!("session_start");
    for bucket in body["buckets"].as_array_mut().into_iter().flatten() {
        if let Some(fields) = bucket.as_object_mut() {
            fields.retain(|key, value| key == "known_usd" || !value.is_null());
        }
    }
    render(&body)
}
