//! Revision-pinned evidence pages. A full-document response cannot satisfy this read.

use std::fmt::Write;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{
    cli::{EvidenceArgs, GetArgs, MessageView, validate_evidence_cursor},
    config::Config,
    document::read_nullable,
    terminal::{Terminal, attachment_label, safe_text},
};

use super::{CloudClient, CloudSession, Endpoint, REVISION_CHANGED, SIGNED_OUT, parse_session_id};

const MAX_EVIDENCE_BYTES: usize = 128 * 1024;

#[derive(Deserialize, Serialize)]
struct EvidencePage {
    schema_version: u32,
    source: String,
    workspace_id: Uuid,
    session_id: Uuid,
    revision: Uuid,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    title: Option<Option<String>>,
    stale: bool,
    #[serde(
        default,
        deserialize_with = "MessageView::read_echo",
        skip_serializing_if = "Option::is_none"
    )]
    message_view: Option<MessageView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<CloudSession>,
    content: Content,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    events: Option<Option<Events>>,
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

impl Event {
    pub(super) fn write_text(&self, text: &mut String) {
        let _ = writeln!(
            text,
            "{} / {}: {} ({})",
            safe_text(&self.message_id),
            safe_text(&self.part_id),
            safe_text(&self.outcome),
            safe_text(self.tool.as_deref().unwrap_or("unknown tool")),
        );
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Event {
    pub(super) message_id: String,
    pub(super) part_id: String,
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
    let message_view = args.message_view.unwrap_or_default();
    let continuing = args.evidence.continuation.is_some();
    let body = client
        .read_document_body(
            url,
            (!continuing).then_some(message_view),
            MAX_EVIDENCE_BYTES,
            Endpoint::Evidence,
        )
        .await?;
    let page: EvidencePage = serde_json::from_slice(&body)
        .map_err(|_| "evidence_unavailable: Cloud did not return a selected evidence page")?;
    page.validate(&args.evidence, workspace, session, args.matched_revision)?;
    message_view.validate_echo(page.message_view)?;
    // A legacy evidence envelope always includes both nullable fields.
    if page.message_view.is_none() && (page.title.is_none() || page.events.is_none()) {
        return Err("message_view_unavailable: Cloud did not confirm the original view".into());
    }
    if args.json {
        return crate::read_json::evidence(&page, &args.evidence, message_view);
    }
    Ok(page.to_text(&args.evidence))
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
            if args.continuation.as_ref() == Some(cursor) {
                return Err("Cloud repeated the evidence continuation. Restart the read.".into());
            }
            validate_evidence_cursor(cursor)
                .map_err(|_| "Cloud returned an invalid evidence continuation")?;
        }
        if !self.content.has_valid_paths() {
            return Err("Cloud returned invalid evidence paths".into());
        }
        if let Some(Some(events)) = &self.events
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

    fn to_text(&self, args: &EvidenceArgs) -> String {
        let continuing = args.continuation.is_some();
        let mut text = String::new();
        if let Some(title) = self
            .title
            .as_ref()
            .and_then(Option::as_deref)
            .or((!continuing).then_some("Untitled session"))
        {
            let _ = writeln!(text, "{}", Terminal::stdout().title(title));
        }
        let _ = writeln!(
            text,
            "Session: {} · workspace {} · revision {}",
            self.session_id, self.workspace_id, self.revision,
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
                    write_evidence_part(&mut text, message, part, args, self.message_view);
                }
            }
        }
        if let Some(Some(events)) = &self.events {
            for event in &events.items {
                event.write_text(&mut text);
            }
            if !events.indexed || events.truncated {
                text.push_str("Recorded event coverage is incomplete.\n");
            }
        }
        text.push_str("Use --json for coverage and fragments.\n");
        if let Some(continuation) = &self.continuation {
            let _ = writeln!(text, "Continuation: {}", safe_text(continuation));
        }
        text
    }
}

fn write_evidence_part(
    text: &mut String,
    message: &Value,
    part: &Value,
    args: &EvidenceArgs,
    view: Option<MessageView>,
) {
    let kind = part["type"].as_str().unwrap_or_default();
    let body = (matches!(kind, "text" | "refusal")
        && (view != Some(MessageView::Conversation)
            || crate::document::conversation_speaker(message)))
    .then(|| part["text"].as_str())
    .flatten();
    let event = crate::document::codex_event(
        kind,
        part["semantic_type"].as_str(),
        &part["value"]["value"],
    );
    let action = matches!(kind, "tool_call" | "tool_result" | "skill_use");
    let attachment = part["type"] == "artifact";
    let untyped_text = kind.is_empty() && part["text"].is_string();
    if body.is_none() && !attachment && !action && event.is_none() && !untyped_text {
        return;
    }
    match (
        message["id"].as_str().or(args.message_id.as_deref()),
        part["id"].as_str().or(args.part_id.as_deref()),
    ) {
        (Some(message), Some(part)) => {
            let _ = writeln!(text, "{} / {}", safe_text(message), safe_text(part));
        }
        (Some(message), None) => {
            let _ = writeln!(text, "Message: {}", safe_text(message));
        }
        (None, Some(part)) => {
            let _ = writeln!(text, "Part: {}", safe_text(part));
        }
        (None, None) => {}
    }
    if untyped_text {
        text.push_str(
            "Text omitted because the page lacks a part type. Restart with --message-view original --json to inspect it.\n",
        );
    } else if let Some(event) = event {
        let _ = writeln!(text, "{}", event.label(part["status"].as_str()));
    } else if action {
        let label = crate::document::action_label(
            kind,
            part["name"].as_str(),
            part["semantics"]["operation"].as_str(),
            part["outcome"]["status"]
                .as_str()
                .or(part["status"].as_str()),
            part["outcome"]["exit_code"].as_str(),
            part["tool_call_part_id"].as_str(),
        );
        let _ = writeln!(text, "{label}");
    } else if attachment {
        let label = attachment_label(
            part["display_filename"].as_str(),
            part["display_file_type"].as_str(),
        );
        let _ = writeln!(text, "{label}");
    } else if let Some(body) = body {
        if let Some(role) = message["role"].as_str() {
            let _ = write!(text, "{}: ", safe_text(role));
        }
        let _ = writeln!(text, "{}", safe_text(body));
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
