//! Revision-pinned evidence pages. A full-document response cannot satisfy this read.

use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{
    cli::{EvidenceArgs, GetArgs, validate_evidence_cursor},
    config::Config,
    document::encode_json,
    terminal::{Terminal, safe_text},
};

use super::{
    CloudClient, CloudSession, Endpoint, REVISION_CHANGED, SIGNED_OUT, parse_session_id, read_body,
};

const MAX_EVIDENCE_BYTES: usize = 128 * 1024;

#[derive(Deserialize, Serialize)]
struct EvidencePage {
    schema_version: u32,
    source: String,
    workspace_id: Uuid,
    session_id: Uuid,
    revision: Uuid,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    title: Option<String>,
    stale: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<CloudSession>,
    content: Content,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    events: Option<Events>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    continuation: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Content {
    kind: PageKind,
    document: Map<String, Value>,
    ranges: Vec<Range>,
    fragments: Vec<Fragment>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum PageKind {
    Complete,
    Segment,
}

#[derive(Deserialize, Serialize)]
struct Range {
    path: String,
    start: u32,
}

#[derive(Deserialize, Serialize)]
struct Fragment {
    path: String,
    encoding: Encoding,
    offset_bytes: usize,
    data: String,
    complete: bool,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum Encoding {
    Json,
    Utf8,
}

#[derive(Deserialize, Serialize)]
struct Events {
    indexed: bool,
    truncated: bool,
    items: Vec<Event>,
}

#[derive(Deserialize, Serialize)]
struct Event {
    message_id: String,
    part_id: String,
    tool: Option<String>,
    operation: Option<String>,
    outcome: String,
    event_at: Option<String>,
}

/// Read one page. Keep the service's opaque continuation and byte offsets unchanged.
pub(crate) async fn get(args: GetArgs, config: &Config) -> Result<String, String> {
    if args.agent.is_some() || args.environment.is_some() {
        return Err("--agent and --environment select a local session only".into());
    }
    let session = parse_session_id(&args.session_id)?;
    let client = CloudClient::connect(config).await?.ok_or(SIGNED_OUT)?;
    let workspace = args.workspace.unwrap_or_else(|| client.workspace_id());
    let mut url = client.document_url(workspace, session);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("view", "evidence");
        if let Some(revision) = args.matched_revision {
            query.append_pair("expected_revision", &revision.to_string());
        }
        for (key, value) in [
            ("message_id", args.evidence.message_id.as_deref()),
            ("part_id", args.evidence.part_id.as_deref()),
            ("continuation", args.evidence.continuation.as_deref()),
        ] {
            if let Some(value) = value {
                query.append_pair(key, value);
            }
        }
    }
    let body = read_body(client.get(url), MAX_EVIDENCE_BYTES, Endpoint::Evidence).await?;
    let page: EvidencePage = serde_json::from_slice(&body)
        .map_err(|_| "evidence_unavailable: Cloud did not return a selected evidence page")?;
    page.validate(&args.evidence, workspace, session, args.matched_revision)?;
    if args.json {
        return String::from_utf8(encode_json(&page)?)
            .map_err(|_| "invalid evidence encoding".into());
    }
    Ok(page.to_text())
}

impl EvidencePage {
    fn validate(
        &self,
        args: &EvidenceArgs,
        workspace: Uuid,
        session: Uuid,
        expected_revision: Option<Uuid>,
    ) -> Result<(), String> {
        let wrong_response = "Cloud evidence does not match the request";
        if self.schema_version != 1
            || self.source != "cloud"
            || self.workspace_id != workspace
            || self.session_id != session
            || self.revision.is_nil()
            || self.summary.as_ref().is_some_and(|summary| {
                summary.workspace_id != workspace
                    || summary.session_id != session
                    || summary.revision != self.revision
            })
        {
            return Err(wrong_response.into());
        }
        if expected_revision.is_some_and(|revision| self.revision != revision) {
            return Err(REVISION_CHANGED.into());
        }
        if let Some(cursor) = &self.continuation {
            validate_evidence_cursor(cursor)
                .map_err(|_| "Cloud returned an invalid evidence continuation")?;
        }
        if !self.content.has_valid_paths() {
            return Err("Cloud returned invalid evidence paths".into());
        }
        if let Some(events) = &self.events
            && events.items.iter().any(|event| {
                args.message_id.as_deref() != Some(event.message_id.as_str())
                    || args.part_id.as_ref().is_some_and(|id| id != &event.part_id)
            })
        {
            return Err(wrong_response.into());
        }
        if let Some(message) = args.message_id.as_deref()
            && !self
                .content
                .matches_target(message, args.part_id.as_deref())
        {
            return Err(wrong_response.into());
        }
        Ok(())
    }

    fn to_text(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(
            text,
            "{}\nSession: {} · workspace {} · revision {}",
            Terminal::stdout().title(self.title.as_deref().unwrap_or("Untitled session")),
            self.session_id,
            self.workspace_id,
            self.revision,
        );
        if self.stale {
            text.push_str("Cloud returned an older publication.\n");
        }
        if let Some(messages) = self
            .content
            .document
            .get("messages")
            .and_then(Value::as_array)
        {
            for message in messages {
                for part in message["parts"].as_array().into_iter().flatten() {
                    if let Some(body) = part["text"].as_str() {
                        let _ = writeln!(text, "{}", safe_text(body));
                    }
                }
            }
        }
        if let Some(events) = &self.events {
            for event in &events.items {
                let _ = writeln!(
                    text,
                    "{} / {}: {} ({})",
                    safe_text(&event.message_id),
                    safe_text(&event.part_id),
                    safe_text(&event.outcome),
                    safe_text(event.tool.as_deref().unwrap_or("unknown tool")),
                );
            }
            if !events.indexed || events.truncated {
                text.push_str("Recorded event coverage is incomplete.\n");
            }
        }
        text.push_str("Use --json for public document values, coverage, and any fragments.\n");
        if let Some(continuation) = &self.continuation {
            let _ = writeln!(text, "Continuation: {}", safe_text(continuation));
        }
        text
    }
}

impl Content {
    fn has_valid_paths(&self) -> bool {
        self.ranges
            .iter()
            .map(|range| range.path.as_str())
            .chain(self.fragments.iter().map(|fragment| fragment.path.as_str()))
            .all(is_public_pointer)
    }

    /// Fragments can cover an omitted ID. They never override a supplied ID.
    /// A part-only slice can omit the message ID if it gives the part ID and
    /// locates the parts array under the selected message slice.
    fn matches_target(&self, message_id: &str, part_id: Option<&str>) -> bool {
        let Ok(message) = selected_record(self.document.get("messages")) else {
            return false;
        };
        let message_start = self.range_start("/messages");
        let message_matches = self.matches_record(message, message_id, message_start, false);
        let parts = message.and_then(|message| message.get("parts"));
        let Some(part_id) = part_id else {
            return message_matches
                && parts.is_none_or(|parts| {
                    parts
                        .as_array()
                        .is_some_and(|parts| parts.iter().all(Value::is_object))
                });
        };
        let Ok(part) = selected_record(parts) else {
            return false;
        };
        if message_matches {
            return self.matches_record(part, part_id, message_start, true);
        }
        message.is_some_and(|message| !message.contains_key("id"))
            && part.and_then(|part| part.get("id")).and_then(Value::as_str) == Some(part_id)
            && message_start.is_some_and(|start| {
                self.range_start(&format!("/messages/{start}/parts"))
                    .is_some()
            })
    }

    fn matches_record(
        &self,
        record: Option<&Map<String, Value>>,
        id: &str,
        message_start: Option<u32>,
        select_part: bool,
    ) -> bool {
        match record.and_then(|record| record.get("id")) {
            Some(value) => value.as_str() == Some(id),
            None => self.fragments.iter().any(|fragment| {
                let Some(path) = fragment.path.strip_prefix("/messages/") else {
                    return false;
                };
                let mut tokens = path.split('/');
                let Some(message) = tokens.next().and_then(array_index) else {
                    return false;
                };
                if message_start.is_some_and(|start| start != message) {
                    return false;
                }
                match tokens.next() {
                    None => matches!(fragment.encoding, Encoding::Json),
                    Some("parts") => match tokens.next() {
                        None => matches!(fragment.encoding, Encoding::Json),
                        Some(part) => {
                            (matches!(fragment.encoding, Encoding::Json) || tokens.next().is_some())
                                && (!select_part
                                    || self
                                        .range_start(&format!("/messages/{message}/parts"))
                                        .is_none_or(|start| array_index(part) == Some(start)))
                        }
                    },
                    Some(_) => !select_part,
                }
            }),
        }
    }

    fn range_start(&self, path: &str) -> Option<u32> {
        self.ranges
            .iter()
            .find(|range| range.path == path)
            .map(|range| range.start)
    }
}

fn selected_record(slice: Option<&Value>) -> Result<Option<&Map<String, Value>>, ()> {
    match slice {
        None => Ok(None),
        Some(Value::Array(records)) => match records.as_slice() {
            [] => Ok(None),
            [Value::Object(record)] => Ok(Some(record)),
            _ => Err(()),
        },
        _ => Err(()),
    }
}

/// Check the pointer syntax and public section. Keep keys inside public values
/// open, since captured JSON can contain arbitrary keys.
fn is_public_pointer(path: &str) -> bool {
    let Some(path) = path.strip_prefix('/') else {
        return false;
    };
    if !path
        .split('~')
        .skip(1)
        .all(|tail| tail.starts_with(['0', '1']))
    {
        return false;
    }
    let mut tokens = path.split('/');
    match tokens.next() {
        Some("messages") => {
            tokens
                .next()
                .is_none_or(|index| array_index(index).is_some())
                && (tokens.next() != Some("parts")
                    || tokens
                        .next()
                        .is_none_or(|index| array_index(index).is_some()))
        }
        Some(
            "version" | "header" | "coverage" | "context" | "requests" | "response_cycles"
            | "usage" | "billing" | "artifacts",
        ) => true,
        _ => false,
    }
}

fn array_index(token: &str) -> Option<u32> {
    if token.starts_with('+') || (token.starts_with('0') && token != "0") {
        return None;
    }
    token.parse().ok()
}
