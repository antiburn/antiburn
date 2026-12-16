//! Read one evidence page or join all pages at the same revision and view.

mod full;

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

use super::{
    CloudClient, Endpoint, REVISION_CHANGED, SIGNED_OUT, parse_session_id, query::SessionMetadata,
};

const MAX_EVIDENCE_BYTES: usize = 128 * 1024;

#[derive(Deserialize, Serialize)]
struct EvidencePage {
    #[serde(skip_serializing)]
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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    message_view: Option<MessageView>,
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<SessionMetadata>,
    document: Map<String, Value>,
    page: Page,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<Target>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    events: Option<Option<Events>>,
}

#[derive(Deserialize, Serialize)]
struct Target {
    kind: String,
    message_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    part_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Page {
    kind: PageKind,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
    #[serde(default)]
    ranges: Vec<Range>,
    #[serde(default)]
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

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum Encoding {
    Json,
    Utf8,
}

#[derive(Deserialize, Serialize)]
struct Events {
    #[serde(skip_serializing_if = "Option::is_none")]
    indexed: Option<bool>,
    truncated: bool,
    items: Vec<Event>,
}

impl Event {
    fn matches(&self, message: &str, part: Option<&str>) -> bool {
        let selected = |m: &str, p: &str| m == message && part.is_none_or(|id| id == p);
        selected(&self.message_id, &self.part_id)
            || self
                .result_message_id
                .as_deref()
                .zip(self.result_part_id.as_deref())
                .is_some_and(|(m, p)| selected(m, p))
    }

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
    event_id: String,
    pub(super) message_id: String,
    pub(super) part_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    result_part_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skill: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp_server: Option<String>,
    tool: Option<String>,
    operation: Option<String>,
    outcome: String,
    event_at: Option<String>,
}

/// Never write a partial result when a later page fails.
pub(crate) async fn get(args: GetArgs, config: &Config) -> Result<String, String> {
    if args.agent.is_some() || args.environment.is_some() {
        return Err("--agent and --environment select a local session only".into());
    }
    let session = parse_session_id(&args.session_id)?;
    let client = CloudClient::connect(config).await?.ok_or(SIGNED_OUT)?;
    let workspace = args.workspace.unwrap_or_else(|| client.workspace_id());
    let view = args.message_view.unwrap_or_default();
    let (first, bytes) = fetch(
        &client,
        workspace,
        session,
        view,
        args.revision,
        &args.evidence,
    )
    .await?;
    let mut page = if args.evidence.full {
        full::read(&client, first, bytes, view).await?
    } else {
        first
    };
    // A whole header can arrive as a JSON fragment during a full read.
    page.document.retain(|name, _| is_public_section(name));
    if let Some(Value::Object(header)) = page.document.get_mut("header") {
        header.remove("native_ids");
    }
    if args.json {
        return crate::read_json::evidence(&page, &args.evidence, view);
    }
    let text = page.to_text(&args.evidence);
    if text.len() > crate::document::MAX_DOCUMENT_OUTPUT_BYTES {
        return Err(full::LIMIT.into());
    }
    Ok(text)
}

/// Continuations carry the initial selectors. Verify the pinned revision and
/// view on every response, even though subsequent URLs omit those fields.
async fn fetch(
    client: &CloudClient,
    workspace: Uuid,
    session: Uuid,
    message_view: MessageView,
    revision: Option<Uuid>,
    args: &EvidenceArgs,
) -> Result<(EvidencePage, usize), String> {
    let mut url = client.document_url(workspace, session);
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("view", "evidence");
        if let Some(revision) = revision.filter(|_| args.continuation.is_none()) {
            query.append_pair("revision", &revision.to_string());
        }
        for (key, value) in [
            ("message_id", args.message_id.as_deref()),
            ("part_id", args.part_id.as_deref()),
            ("continuation", args.continuation.as_deref()),
        ] {
            if let Some(value) = value {
                query.append_pair(key, value);
            }
        }
        if args.continuation.is_none() {
            query.append_pair("message_view", message_view.as_str());
        }
    }
    let body = super::read_body(client.get(url), MAX_EVIDENCE_BYTES, Endpoint::Evidence).await?;
    let page: EvidencePage = serde_json::from_slice(&body).map_err(
        |_| "evidence_unavailable: Cloud returned an invalid response for the evidence page",
    )?;
    page.validate(args, workspace, session, revision)?;
    message_view.validate_echo(page.message_view)?;
    Ok((page, body.len()))
}

impl EvidencePage {
    fn validate(
        &self,
        args: &EvidenceArgs,
        workspace: Uuid,
        session: Uuid,
        expected_revision: Option<Uuid>,
    ) -> Result<(), String> {
        let wrong_response = "evidence_unavailable: Cloud evidence does not match the request";
        if self.schema_version != super::READ_VERSION
            || self.document.get("version").and_then(Value::as_u64) != Some(1)
        {
            return Err(
                "evidence_unavailable: Cloud returned an unsupported document version".into(),
            );
        }
        if self.source != "cloud"
            || self.workspace_id != workspace
            || self.session_id != session
            || self.revision.is_nil()
            || self
                .document
                .get("coverage")
                .is_some_and(|value| !value.is_object())
            || (matches!(self.page.kind, PageKind::Complete) && self.page.next_cursor.is_some())
        {
            return Err(wrong_response.into());
        }
        if expected_revision.is_some_and(|revision| self.revision != revision) {
            return Err(REVISION_CHANGED.into());
        }
        if args.continuation.is_some() && matches!(self.page.kind, PageKind::Complete) {
            return Err("evidence_unavailable: Cloud did not return a continuation page".into());
        }
        if let Some(cursor) = &self.page.next_cursor {
            if args.continuation.as_ref() == Some(cursor) {
                return Err("invalid_continuation: Cloud repeated the evidence continuation. Restart the read.".into());
            }
            validate_evidence_cursor(cursor)
                .map_err(|_| "Cloud returned an invalid evidence continuation")?;
        }
        if !self.page.has_valid_paths() {
            return Err("Cloud returned invalid evidence paths".into());
        }
        let mut message_id = args.message_id.as_deref();
        let mut part_id = args.part_id.as_deref();
        if let Some(target) = &self.target {
            if target.message_id.is_empty()
                || target.part_id.as_ref().is_some_and(String::is_empty)
                || target.kind
                    != if target.part_id.is_some() {
                        "part"
                    } else {
                        "message"
                    }
                || (args.continuation.is_none()
                    && (message_id != Some(&target.message_id)
                        || part_id != target.part_id.as_deref()))
            {
                return Err(wrong_response.into());
            }
            message_id = Some(&target.message_id);
            part_id = target.part_id.as_deref();
        }
        if let Some(Some(events)) = &self.events
            && events
                .items
                .iter()
                .any(|event| message_id.is_none_or(|message| !event.matches(message, part_id)))
        {
            return Err(wrong_response.into());
        }
        if let Some(message) = message_id
            && !self.page.matches_target(
                &self.document,
                message,
                part_id,
                args.continuation.is_some(),
            )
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
        if let Some(header) = self.document.get("header")
            && let Some(agent) = header["agent"]["name"].as_str()
        {
            let _ = writeln!(text, "Agent: {}", safe_text(agent));
        }
        if let Some(coverage) = self.document.get("coverage") {
            if let Some(source) = coverage["source"].as_str() {
                let _ = writeln!(text, "Source coverage: {}", safe_text(source));
            }
            if coverage["projection"] == "partial" {
                text.push_str("Document projection is partial.\n");
            }
        }
        if let Some(messages) = self.document.get("messages").and_then(Value::as_array) {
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
            if events.indexed == Some(false) || events.truncated {
                text.push_str("Recorded event coverage is incomplete.\n");
            }
        }
        if args.full {
            if self.message_view == Some(MessageView::Original) {
                text.push_str("Use --json for recorded details.\n");
            } else {
                text.push_str("Use --message-view original --json for recorded details.\n");
            }
        } else {
            text.push_str("Use --json for coverage and fragments.\n");
        }
        if let Some(continuation) = &self.page.next_cursor {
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
        message["message_id"]
            .as_str()
            .or(args.message_id.as_deref()),
        part["part_id"].as_str().or(args.part_id.as_deref()),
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

impl Page {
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
    fn matches_target(
        &self,
        document: &Map<String, Value>,
        message_id: &str,
        part_id: Option<&str>,
        continuing: bool,
    ) -> bool {
        let Ok(message) = selected_record(document.get("messages")) else {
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
        // A fragment-only continuation can omit both arrays and their ranges.
        // All fragments must still refer to one message and one part.
        let mut index = message_start.or((!continuing || message.is_some()).then_some(0));
        let mut part_index = None;
        for fragment in &self.fragments {
            let mut tokens = fragment.path.split('/').skip(1);
            if tokens.next() != Some("messages") {
                continue;
            }
            let Some(m) = tokens.next().and_then(array_index) else {
                continue;
            };
            if *index.get_or_insert(m) != m {
                return false;
            }
            if tokens.next() != Some("parts") {
                continue;
            }
            let Some(p) = tokens.next().and_then(array_index) else {
                continue;
            };
            let expected = part_index.get_or_insert_with(|| {
                let start = if continuing && parts.is_none() { p } else { 0 };
                self.range_start(&format!("/messages/{m}/parts"))
                    .unwrap_or(start)
            });
            if *expected != p {
                return false;
            }
        }
        let Ok(part) = selected_record(parts) else {
            return false;
        };
        if message_matches {
            return self.matches_record(part, part_id, message_start, true);
        }
        message.is_some_and(|message| !message.contains_key("message_id"))
            && part
                .and_then(|part| part.get("part_id"))
                .and_then(Value::as_str)
                == Some(part_id)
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
        match record
            .and_then(|record| record.get(if select_part { "part_id" } else { "message_id" }))
        {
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
        Some("header") => tokens.next() != Some("native_ids"),
        Some(section) => is_public_section(section),
        None => false,
    }
}

fn is_public_section(name: &str) -> bool {
    matches!(
        name,
        "version"
            | "header"
            | "messages"
            | "coverage"
            | "context"
            | "requests"
            | "response_cycles"
            | "usage_evidence"
            | "billing"
    )
}

fn array_index(token: &str) -> Option<u32> {
    if token.starts_with('+') || (token.starts_with('0') && token != "0") {
        return None;
    }
    token.parse().ok()
}
