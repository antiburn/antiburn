//! Use the same selection for full documents and sparse evidence. Only the
//! validated initial request can supply a missing citation on a targeted page.

use std::collections::BTreeMap;

use serde_json::{Value, json};

use super::{encode_json, envelope, omit_nulls, session};
use crate::document::SessionDocument;

pub(crate) fn document(response: &SessionDocument) -> Result<Vec<u8>, String> {
    #[cfg(feature = "cloud")]
    if response.is_original() {
        return encode_json(response);
    }
    let mut body = envelope(response)?;
    transcript(&mut body, None, None);
    encode_json(&body)
}

#[cfg(feature = "cloud")]
pub(crate) fn evidence(
    response: &impl serde::Serialize,
    args: &crate::cli::EvidenceArgs,
    view: crate::cli::MessageView,
) -> Result<String, String> {
    let mut body = envelope(response)?;
    let message_id = args.message_id.as_deref();
    let part_id = args.part_id.as_deref();
    if let Some(id) = message_id {
        body["target"] = json!({"message_id":id, "part_id":part_id});
        omit_nulls(&mut body["target"]);
    }
    let mut content = body["content"].take();
    body["page_kind"] = content["kind"].take();
    // A fragment can split an arbitrary JSON payload. Keep its original byte
    // coordinates, but never print an unclassified payload as speaker text.
    let mut fragments = content["fragments"].take();
    // Cloud pins the selected part in the continuation. The CLI cannot
    // repeat --part-id, and only exact reads receive tool payload fields.
    let allow_payload = part_id.is_some() || args.continuation.is_some();
    for fragment in fragments.as_array_mut().into_iter().flatten() {
        let path = fragment["path"].as_str().unwrap_or_default();
        if view == crate::cli::MessageView::Conversation
            && !(fragment["encoding"] == "utf8" && conversation_text(&content, path))
            && !(allow_payload && tool_payload(path))
            && let Some(fields) = fragment.as_object_mut()
        {
            fields.remove("data");
            fields.insert("data_omitted".into(), json!(true));
        }
    }
    if fragments.as_array().is_some_and(|a| !a.is_empty()) {
        body["fragments"] = fragments;
    }
    if content["ranges"].as_array().is_some_and(|a| !a.is_empty()) {
        body["ranges"] = content["ranges"].take();
    }
    body["document"] = content["document"].take();
    if view == crate::cli::MessageView::Conversation {
        transcript(&mut body, message_id, part_id);
    }
    super::render(&body)
}

#[cfg(feature = "cloud")]
fn tool_payload(path: &str) -> bool {
    matches!(
        path.split('/').collect::<Vec<_>>().as_slice(),
        ["", "messages", _, "parts", _, "input" | "output", ..]
    )
}

/// Paths use original indices. A fragment needs both the speaker and the
/// part type on this page because its path alone cannot identify hidden text.
#[cfg(feature = "cloud")]
fn conversation_text(content: &Value, path: &str) -> bool {
    let tokens = path.split('/').collect::<Vec<_>>();
    let ["", "messages", message, "parts", part, "text"] = tokens.as_slice() else {
        return false;
    };
    let index = |array: &str, position: &str| {
        let start = content["ranges"]
            .as_array()?
            .iter()
            .find(|range| range["path"] == array)
            .and_then(|range| range["start"].as_u64())
            .unwrap_or(0);
        usize::try_from(position.parse::<u64>().ok()?.checked_sub(start)?).ok()
    };
    let Some(m) = index("/messages", message) else {
        return false;
    };
    let Some(p) = index(&format!("/messages/{message}/parts"), part) else {
        return false;
    };
    let message = &content["document"]["messages"][m];
    matches!(message["role"].as_str(), Some("user" | "assistant"))
        && matches!(
            message["parts"][p]["type"].as_str(),
            Some("text" | "refusal")
        )
}

fn transcript(body: &mut Value, message_id: Option<&str>, part_id: Option<&str>) {
    omit_nulls(body);
    if let Some(summary) = body.get_mut("summary") {
        session(summary, None, false, None);
        if let Some(fields) = summary.as_object_mut() {
            for key in ["session_id", "revision", "title"] {
                fields.remove(key);
            }
        }
    }
    let has_fragments = body.get("fragments").is_some();
    let has_more = body.get("continuation").is_some();
    let local = body["source"] == "local";
    let document = &mut body["document"];
    keep(document, &["header", "messages", "coverage"]);
    if let Some(header) = document.get_mut("header") {
        keep(
            header,
            &[
                "agent",
                "title",
                "execution_origin",
                "started_at",
                "ended_at",
                "outcome",
            ],
        );
        if let Some(agent) = header.get_mut("agent") {
            omit_nulls(agent);
        }
    }
    if let Some(coverage) = document.get_mut("coverage") {
        summarize_coverage(coverage);
    }
    if let Some(messages) = document.get_mut("messages").and_then(Value::as_array_mut) {
        messages.retain_mut(|message| {
            keep(
                message,
                &[
                    "id",
                    "role",
                    "turn_id",
                    "recorded_at",
                    "history_origin",
                    "outcome",
                    "parts",
                ],
            );
            if let Some(id) = message_id
                && message["id"].is_null()
                && message.is_object()
            {
                message["id"] = json!(id);
            }
            let speaker = matches!(message["role"].as_str(), Some("user" | "assistant") | None)
                || (local && message["role"] == "unknown");
            if let Some(parts) = message.get_mut("parts").and_then(Value::as_array_mut) {
                select_parts(parts, speaker, part_id);
                if !parts.is_empty() {
                    return true;
                }
            }
            message["outcome"].is_object() || message_id.is_some() || has_fragments
        });
        if messages.is_empty() && !has_fragments {
            let reason = document["coverage"]["limitations"]
                .as_array()
                .and_then(|items| items.iter().find(|item| item["area"] == "messages"))
                .and_then(|item| item["reason"].as_str());
            let next = if has_more {
                "Use --continuation to read the next page."
            } else if local {
                "Check the source in the recording app."
            } else {
                "Use --message-view original to inspect the recorded details."
            };
            let reason = reason
                .map(|r| format!(" Recorded message gap: {r}."))
                .unwrap_or_default();
            document["notice"] = json!(format!(
                "No readable messages in this selection.{reason} {next}"
            ));
        }
    }
}

/// Combine only adjacent, identical successful results with explicit call IDs.
/// Compare before removing hidden parts so an omitted part still ends a run.
fn select_parts(parts: &mut Vec<Value>, speaker: bool, part_id: Option<&str>) {
    let mut previous = None;
    let mut selected: Vec<Value> = Vec::new();
    for mut part in parts.drain(..) {
        if !select_part(&mut part, speaker, part_id) {
            previous = None;
            continue;
        }
        let success = part["type"] == "tool_result"
            && part["name"].is_string()
            && part["outcome"]["status"] == "succeeded"
            && (part["outcome"]["exit_code"].is_null() || part["outcome"]["exit_code"] == "0")
            && part["id"].is_string()
            && part["tool_call_part_id"].is_string();
        if success {
            let mut signature = part.clone();
            let locator = json!({"id":signature["id"].take(),"tool_call_part_id":signature["tool_call_part_id"].take()});
            if previous.as_ref() == Some(&signature)
                && let Some(first) = selected.last_mut()
            {
                if first.get("additional_results").is_none() {
                    first["additional_results"] = json!([]);
                }
                if let Some(results) = first["additional_results"].as_array_mut() {
                    results.push(locator);
                    first["count"] = json!(results.len() + 1);
                    continue;
                }
            }
            previous = Some(signature);
        } else {
            previous = None;
        }
        selected.push(part);
    }
    *parts = selected;
}

fn select_part(part: &mut Value, speaker: bool, part_id: Option<&str>) -> bool {
    if !part.is_object() {
        return false;
    }
    if let Some(id) = part_id
        && part["id"].is_null()
    {
        part["id"] = json!(id);
    }
    let mut keys = vec!["id", "type", "content_state", "unavailable_reason"];
    match part["type"].as_str() {
        Some("text" | "refusal") if speaker => keys.push("text"),
        #[cfg(feature = "cloud")]
        Some("structured") if part["semantic_type"] == "antiburn.codex_event" => {
            keys.extend(["semantic_type", "code", "status", "outcome"]);
            if let Some(event) = crate::document::codex_event(
                "structured",
                part["semantic_type"].as_str(),
                &part["value"]["value"],
            ) {
                let code = json!(event.code);
                let status = event.status.map(|status| json!(status));
                part["code"] = code;
                if part["status"].is_null()
                    && let Some(status) = status
                {
                    part["status"] = status;
                }
            }
        }
        Some("tool_call" | "tool_result" | "skill_use") => {
            if part_id.is_some() {
                keys.extend(["input", "output"]);
            }
            keys.extend([
                "name",
                "namespace",
                "semantics",
                "outcome",
                "status",
                "tool_call_part_id",
                "retry_of_part_id",
                "duration_ms",
                "skill_definition_id",
                "body_state",
            ]);
            if let Some(semantics) = part.get_mut("semantics") {
                keep(
                    semantics,
                    &["operation", "skill_name", "mcp_server", "mcp_tool"],
                );
            }
        }
        Some("artifact") => {
            keys.extend(["display_filename", "display_file_type", "tool_call_part_id"])
        }
        _ if part_id.is_some() => part["body_omitted"] = json!(true),
        _ => return false,
    }
    keys.push("body_omitted");
    keep(part, &keys);
    true
}

fn keep(value: &mut Value, keys: &[&str]) {
    if let Some(fields) = value.as_object_mut() {
        fields.retain(|key, value| keys.contains(&key.as_str()) && !value.is_null());
    }
}

fn summarize_coverage(coverage: &mut Value) {
    keep(
        coverage,
        &[
            "source",
            "projection",
            "ordering",
            "scope_description",
            "limitations",
        ],
    );
    let Some(items) = coverage
        .get_mut("limitations")
        .and_then(Value::as_array_mut)
    else {
        return;
    };
    let mut counts = BTreeMap::new();
    for item in items.iter() {
        let area = item["area"].as_str().unwrap_or("unknown");
        let reason = item["reason"].as_str().unwrap_or("unknown");
        let note = item["note"].as_str();
        let start = item["start"].as_str();
        let end = item["end"].as_str();
        *counts
            .entry((area, reason, note, start, end))
            .or_insert(0u128) += u128::from(item["count"].as_u64().unwrap_or(1));
    }
    *items = counts
        .into_iter()
        .map(|((area, reason,note,start,end), count)| {
            let mut entry = json!({"area":area,"reason":reason,"note":note,"start":start,"end":end,"count":count});
            omit_nulls(&mut entry);
            entry
        })
        .collect();
}
