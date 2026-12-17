//! Local session documents and shared transcript formatting.

use crate::terminal::{safe_text, terminal_control};
use std::io::{self, Write};

#[cfg(feature = "cloud")]
use serde::Deserialize;
use serde::Serialize;
#[cfg(feature = "cloud")]
use serde_json::Value;

use crate::cli::MessageView;

mod local;
pub(crate) use local::{IndexedDatabase, LocalSource, read_local};

const SCHEMA_VERSION: u8 = 1;
pub(crate) const MAX_DOCUMENT_BYTES: usize = 20 * 1024 * 1024;
// DEL is one byte in the response but takes six bytes in either output format.
// Leave extra room for labels and framing.
pub(crate) const MAX_DOCUMENT_OUTPUT_BYTES: usize = 6 * MAX_DOCUMENT_BYTES + 1024;
const DOCUMENT_LIMIT_ERROR: &str =
    "output_limit: could not encode the session document within the size limit";
/// One local document. No raw records or source locators enter this type.
#[derive(Serialize)]
pub(crate) struct SessionDocument {
    source: &'static str,
    session_id: String,
    environment_key: String,
    pub(crate) message_view: Option<MessageView>,
    page: Option<local::LocalPage>,
    document: Document,
}

/// Preserve explicit null while letting callers that allow missing fields omit them.
#[cfg(feature = "cloud")]
pub(crate) fn read_nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    decoder: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(decoder).map(Some)
}

#[derive(Serialize)]
struct Document {
    version: u8,
    header: Header,
    messages: Vec<Message>,
    coverage: Coverage,
}

#[derive(Serialize)]
struct Header {
    agent: Agent,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    collection_route: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    started_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    ended_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
}

#[derive(Serialize)]
struct Agent {
    name: String,
    version: Option<String>,
}

#[derive(Serialize)]
struct Coverage {
    source: CoverageLevel,
    projection: CoverageLevel,
    ordering: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    scope_description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    limitations: Option<Vec<Limitation>>,
}

#[derive(Serialize)]
struct Limitation {
    area: String,
    reason: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    count: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    start: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    end: Option<String>,
}

#[derive(Serialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
enum CoverageLevel {
    Partial,
    Unknown,
}

impl CoverageLevel {
    fn label(&self) -> &'static str {
        match self {
            Self::Partial => "partial",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Serialize)]
struct Message {
    #[serde(rename = "message_id")]
    id: String,
    role: Role,
    parts: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_at: Option<String>,
    #[serde(flatten)]
    details: MessageDetails,
}

#[derive(Default, Serialize)]
struct MessageDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    history_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    phase: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
}

#[derive(Serialize)]
struct Outcome {
    status: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    terminal: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exit_code: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    signal: Option<String>,
}

#[derive(Serialize)]
struct Part {
    #[serde(rename = "part_id")]
    id: String,
    #[serde(rename = "type")]
    kind: String,
    content_state: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    text: Option<String>,
    #[serde(flatten)]
    details: PartDetails,
}

#[derive(Default, Serialize)]
struct PartDetails {
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    representation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    namespace: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_definition_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    parent_call_part_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    retry_of_part_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    input: Option<Payload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outcome: Option<Outcome>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tool_call_part_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<Vec<Payload>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    status: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    body_state: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    content_part_ids: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skill_definition_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    semantic_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<Payload>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_type: Option<String>,
}

#[derive(Serialize)]
#[serde(tag = "format", rename_all = "snake_case")]
enum Payload {
    Text { value: String },
    JsonText { value: String, validity: String },
}

#[derive(Serialize)]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
    Assistant,
    System,
    Tool,
    Unknown,
}

/// A sparse page can omit the speaker of a typed part. Never infer a role for it.
pub(crate) fn conversation_speaker(message: &serde_json::Value) -> bool {
    message.get("role").is_none() || matches!(message["role"].as_str(), Some("user" | "assistant"))
}

impl SessionDocument {
    pub(crate) fn is_original(&self) -> bool {
        self.message_view == Some(MessageView::Original)
    }

    /// Escape captured text so it cannot control the terminal.
    pub(crate) fn to_text(&self, terminal: crate::terminal::Terminal) -> Result<Vec<u8>, String> {
        let mut output = DocumentBytes(Vec::new());
        self.write_text(&mut output, terminal)
            .map_err(|_| DOCUMENT_LIMIT_ERROR)?;
        Ok(output.0)
    }

    fn write_text(
        &self,
        output: &mut impl Write,
        terminal: crate::terminal::Terminal,
    ) -> io::Result<()> {
        let header = &self.document.header;
        writeln!(
            output,
            "{}",
            terminal.title(header.title.as_deref().unwrap_or("Untitled session"))
        )?;
        write!(output, "{} ", terminal.label("Session"))?;
        write!(output, "{}", safe_text(&self.session_id))?;
        writeln!(output, " ({})", self.source)?;
        output.write_all(b"Agent: ")?;
        write!(output, "{}", safe_text(&header.agent.name))?;
        output.write_all(b"\n")?;
        writeln!(output, "Environment: {}", safe_text(&self.environment_key))?;
        writeln!(
            output,
            "Source coverage: {}",
            self.document.coverage.source.label()
        )?;
        if self.document.coverage.projection == CoverageLevel::Partial {
            output.write_all(b"Document projection is partial.\n")?;
        }
        writeln!(output, "Messages: {}", self.document.messages.len())?;
        let mut omitted_parts = false;
        for message in &self.document.messages {
            let role = match message.role {
                Role::User => "User",
                Role::Assistant => "Assistant",
                Role::System => "System",
                Role::Tool => "Tool",
                Role::Unknown => "Unknown",
            };
            for part in &message.parts {
                if matches!(
                    part.kind.as_str(),
                    "tool_call" | "tool_result" | "skill_use"
                ) {
                    let outcome = part.details.outcome.as_ref();
                    let action = action_label(
                        &part.kind,
                        part.details.name.as_deref(),
                        None,
                        outcome
                            .map(|o| o.status.as_str())
                            .or(part.details.status.as_deref()),
                        outcome.and_then(|o| o.exit_code.as_deref()),
                        part.details.tool_call_part_id.as_deref(),
                    );
                    writeln!(
                        output,
                        "{} / {}\n{action}",
                        safe_text(&message.id),
                        safe_text(&part.id)
                    )?;
                    omitted_parts |= part.details.input.is_some() || part.details.output.is_some();
                } else if matches!(part.kind.as_str(), "text" | "refusal")
                    && let Some(text) = &part.text
                {
                    if self.message_view == Some(MessageView::Conversation)
                        && !matches!(message.role, Role::User | Role::Assistant | Role::Unknown)
                    {
                        omitted_parts = true;
                        continue;
                    }
                    write!(output, "{}", safe_text(&message.id))?;
                    output.write_all(b" / ")?;
                    write!(output, "{}", safe_text(&part.id))?;
                    writeln!(output)?;
                    write!(output, "{role}: \"")?;
                    write!(output, "{}", safe_text(text))?;
                    output.write_all(b"\"\n")?;
                } else {
                    omitted_parts = true;
                }
            }
        }
        if let Some(cursor) = self.page.as_ref().and_then(|p| p.next_cursor.as_deref()) {
            writeln!(output, "Continuation: {}", safe_text(cursor))?;
        }
        if omitted_parts {
            if self.is_original() {
                writeln!(output, "Use --json for recorded details.")?;
                return Ok(());
            }
            writeln!(
                output,
                "Some parts are omitted. Check the source in the recording app."
            )?;
        }
        Ok(())
    }
}

/// Only display the public event identifiers. The payload can contain captured text.
#[cfg(feature = "cloud")]
pub(crate) struct CodexEvent<'a> {
    pub(crate) code: &'a str,
    pub(crate) status: Option<&'a str>,
}

#[cfg(feature = "cloud")]
impl CodexEvent<'_> {
    pub(crate) fn label(&self, status: Option<&str>) -> String {
        action_label(
            "antiburn.codex_event",
            Some(self.code),
            None,
            status.or(self.status),
            None,
            None,
        )
    }
}

#[cfg(feature = "cloud")]
pub(crate) fn codex_event<'a>(
    kind: &str,
    semantic_type: Option<&str>,
    value: &'a Value,
) -> Option<CodexEvent<'a>> {
    if kind != "structured" || semantic_type != Some("antiburn.codex_event") {
        return None;
    }
    Some(CodexEvent {
        code: value["code"].as_str()?,
        status: value["status"].as_str(),
    })
}

/// Do not infer success or pair a result by its position in the transcript.
pub(crate) fn action_label(
    kind: &str,
    name: Option<&str>,
    operation: Option<&str>,
    outcome: Option<&str>,
    exit_code: Option<&str>,
    call_id: Option<&str>,
) -> String {
    let mut label = safe_text(kind).to_string();
    for (prefix, value) in [
        (": ", name),
        (" · ", operation),
        (" · ", outcome),
        (" · exit ", exit_code),
        (" · call ", call_id),
    ] {
        if let Some(value) = value {
            label.push_str(prefix);
            label.push_str(&safe_text(value).to_string());
        }
    }
    label
}

/// Encode public document fields without raw terminal control or format characters.
pub(crate) fn encode_json(value: &impl Serialize) -> Result<Vec<u8>, String> {
    let mut output = DocumentBytes(Vec::new());
    let mut serializer = serde_json::Serializer::with_formatter(&mut output, SafeJson);
    value
        .serialize(&mut serializer)
        .map_err(|_| DOCUMENT_LIMIT_ERROR)?;
    output.write_all(b"\n").map_err(|_| DOCUMENT_LIMIT_ERROR)?;
    Ok(output.0)
}

struct DocumentBytes(Vec<u8>);

impl Write for DocumentBytes {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_DOCUMENT_OUTPUT_BYTES - self.0.len() {
            return Err(io::Error::other("session document exceeds the size limit"));
        }
        self.0.extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

struct SafeJson;

impl serde_json::ser::Formatter for SafeJson {
    fn write_string_fragment<W: Write + ?Sized>(
        &mut self,
        writer: &mut W,
        fragment: &str,
    ) -> io::Result<()> {
        let mut start = 0;
        for (index, character) in fragment.char_indices() {
            if terminal_control(character) {
                writer.write_all(&fragment.as_bytes()[start..index])?;
                for code_unit in character.encode_utf16(&mut [0; 2]) {
                    write!(writer, "\\u{code_unit:04x}")?;
                }
                start = index + character.len_utf8();
            }
        }
        writer.write_all(&fragment.as_bytes()[start..])
    }
}
