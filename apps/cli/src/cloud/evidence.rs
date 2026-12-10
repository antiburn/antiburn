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
    /// A fragment page can omit IDs. Verify any message and part IDs that it carries.
    fn matches_target(&self, message_id: &str, part_id: Option<&str>) -> bool {
        let Some(messages) = self.document.get("messages").and_then(Value::as_array) else {
            return true;
        };
        if messages.len() > 1 {
            return false;
        }
        let Some(message) = messages.first() else {
            return true;
        };
        if message["id"].as_str().is_some_and(|id| id != message_id) {
            return false;
        }
        let (Some(expected), Some(parts)) = (part_id, message["parts"].as_array()) else {
            return true;
        };
        parts.len() <= 1
            && parts
                .iter()
                .all(|part| part["id"].as_str().is_none_or(|id| id == expected))
    }
}
