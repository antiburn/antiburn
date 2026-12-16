//! Versioned session document shared by local reads and the Cloud client.

use crate::terminal::{safe_text, terminal_control};
use std::io::{self, Write};

#[cfg(feature = "cloud")]
use serde::Deserialize;
use serde::Serialize;
use serde_json::{Map, Value};

#[cfg(feature = "cloud")]
use crate::cli::MessageView;

mod local;
pub(crate) use local::{IndexedDatabase, LocalSource, read_local};

const SCHEMA_VERSION: u8 = 1;
pub(crate) const MAX_DOCUMENT_BYTES: usize = 20 * 1024 * 1024;
// DEL is one byte in the response but takes six bytes in either output format.
// Leave extra room for labels and framing.
const MAX_DOCUMENT_OUTPUT_BYTES: usize = 6 * MAX_DOCUMENT_BYTES + 1024;
const DOCUMENT_LIMIT_ERROR: &str = "could not encode the session document within the size limit";
#[cfg(feature = "cloud")]
const INVALID_CLOUD_RESPONSE: &str = "Cloud returned an invalid response";

/// One public document. No raw records or source locators enter this type.
#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
pub(crate) struct SessionDocument {
    schema_version: u8,
    source: Source,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_id: Option<String>,
    session_id: String,
    /// Local documents omit this field. Cloud documents require a string or explicit null.
    #[cfg_attr(feature = "cloud", serde(deserialize_with = "read_nullable"))]
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<Option<String>>,
    #[serde(skip_deserializing, skip_serializing_if = "Option::is_none")]
    environment_key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    revision: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stale: Option<bool>,
    #[cfg(feature = "cloud")]
    #[serde(
        default,
        deserialize_with = "MessageView::read_echo",
        skip_serializing_if = "Option::is_none"
    )]
    pub(crate) message_view: Option<MessageView>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    summary: Option<crate::cloud::CloudSession>,
    document: Document,
}

/// Preserve explicit null while letting callers that allow missing fields omit them.
#[cfg(feature = "cloud")]
pub(crate) fn read_nullable<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    decoder: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(decoder).map(Some)
}

#[derive(Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
#[serde(rename_all = "snake_case")]
enum Source {
    Local,
    #[cfg(feature = "cloud")]
    Cloud,
}

impl Source {
    fn label(&self) -> &'static str {
        match self {
            Self::Local => "local",
            #[cfg(feature = "cloud")]
            Self::Cloud => "cloud",
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct Document {
    version: u8,
    header: Header,
    messages: Vec<Message>,
    coverage: Coverage,
    #[serde(flatten)]
    sections: Sections,
}

/// Public sections already projected by the service. Other top-level keys are ignored.
#[derive(Default, Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct Sections {
    #[serde(skip_serializing_if = "Option::is_none")]
    requests: Option<Vec<Map<String, Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    response_cycles: Option<Vec<Map<String, Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    context: Option<Vec<Map<String, Value>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    billing: Option<Map<String, Value>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_only: Option<Vec<NativeOnly>>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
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
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct Agent {
    name: String,
    version: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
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
#[cfg_attr(feature = "cloud", derive(Deserialize))]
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

#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct NativeOnly {
    id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    native_type: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<String>,
}

/// A complete projection does not prove the source retained the entire session.
#[derive(Serialize, PartialEq, Eq)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
#[serde(rename_all = "snake_case")]
enum CoverageLevel {
    #[cfg(feature = "cloud")]
    Complete,
    Partial,
    Unknown,
}

impl CoverageLevel {
    fn label(&self) -> &'static str {
        match self {
            #[cfg(feature = "cloud")]
            Self::Complete => "complete",
            Self::Partial => "partial",
            Self::Unknown => "unknown",
        }
    }
}

#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct Message {
    id: String,
    role: Role,
    parts: Vec<Part>,
    #[serde(skip_serializing_if = "Option::is_none")]
    recorded_at: Option<String>,
    #[serde(flatten)]
    details: MessageDetails,
}

#[derive(Default, Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct MessageDetails {
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_id: Option<String>,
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
#[cfg_attr(feature = "cloud", derive(Deserialize))]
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
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct Part {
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
#[cfg_attr(feature = "cloud", derive(Deserialize))]
struct PartDetails {
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    semantics: Option<ToolSemantics>,
    #[serde(skip_serializing_if = "Option::is_none")]
    unavailable_reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    format: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    representation: Option<String>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    duration_ms: Option<String>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    category: Option<String>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    display_filename: Option<String>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    display_file_type: Option<String>,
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

#[cfg(feature = "cloud")]
#[derive(Deserialize, Serialize)]
struct ToolSemantics {
    #[serde(skip_serializing_if = "Option::is_none")]
    operation: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_path: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file_query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pattern: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    web_query: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    skill_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agent_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp_server: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    mcp_tool: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    targets: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    changes: Option<Vec<PatchTarget>>,
}

#[cfg(feature = "cloud")]
#[derive(Deserialize, Serialize)]
struct PatchTarget {
    operation: String,
    path: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    new_path: Option<String>,
}

#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
#[serde(tag = "format", rename_all = "snake_case")]
enum Payload {
    Text {
        value: String,
    },
    #[cfg(feature = "cloud")]
    Json {
        value: Value,
    },
    JsonText {
        value: String,
        validity: String,
    },
}

#[derive(Serialize)]
#[cfg_attr(feature = "cloud", derive(Deserialize))]
#[serde(rename_all = "snake_case")]
enum Role {
    User,
    Assistant,
    System,
    #[cfg(feature = "cloud")]
    Developer,
    Tool,
    #[cfg_attr(feature = "cloud", serde(other))]
    Unknown,
}

/// A sparse page can omit the speaker of a typed part. Never infer a role for it.
pub(crate) fn conversation_speaker(message: &serde_json::Value) -> bool {
    message.get("role").is_none() || matches!(message["role"].as_str(), Some("user" | "assistant"))
}

impl SessionDocument {
    /// Parse supported documents once. If decoding fails, check the envelope version first.
    #[cfg(feature = "cloud")]
    pub(crate) fn decode_cloud(bytes: &[u8]) -> Result<Self, String> {
        let unsupported = "Cloud returned an unsupported document version";
        if let Ok(document) = serde_json::from_slice::<Self>(bytes) {
            return if document.schema_version == SCHEMA_VERSION
                && document.document.version == SCHEMA_VERSION
            {
                Ok(document)
            } else {
                Err(unsupported.into())
            };
        }

        #[derive(Deserialize)]
        struct EnvelopeVersion {
            schema_version: u64,
        }

        #[derive(Deserialize)]
        struct DocumentEnvelope {
            document: DocumentVersion,
        }

        #[derive(Deserialize)]
        struct DocumentVersion {
            version: u64,
        }

        let envelope: EnvelopeVersion =
            serde_json::from_slice(bytes).map_err(|_| INVALID_CLOUD_RESPONSE)?;
        let supported = u64::from(SCHEMA_VERSION);
        if envelope.schema_version != supported {
            return Err(unsupported.into());
        }
        let envelope: DocumentEnvelope =
            serde_json::from_slice(bytes).map_err(|_| INVALID_CLOUD_RESPONSE)?;
        if envelope.document.version != supported {
            return Err(unsupported.into());
        }
        Err(INVALID_CLOUD_RESPONSE.into())
    }

    #[cfg(feature = "cloud")]
    pub(crate) fn validate_cloud(
        &self,
        workspace_id: uuid::Uuid,
        session_id: uuid::Uuid,
    ) -> Result<(), String> {
        if self.source != Source::Cloud
            || self
                .workspace_id
                .as_deref()
                .and_then(|value| uuid::Uuid::parse_str(value).ok())
                != Some(workspace_id)
            || uuid::Uuid::parse_str(&self.session_id).ok() != Some(session_id)
            || self
                .revision
                .as_deref()
                .and_then(|value| uuid::Uuid::parse_str(value).ok())
                .is_none_or(|value| value.is_nil())
            || self.stale.is_none()
            || self.summary.as_ref().is_some_and(|summary| {
                summary.workspace_id != workspace_id
                    || summary.session_id != session_id
                    || Some(summary.revision) != self.cloud_revision()
            })
        {
            return Err("Cloud document does not match the request".into());
        }
        Ok(())
    }

    #[cfg(feature = "cloud")]
    pub(crate) fn cloud_revision(&self) -> Option<uuid::Uuid> {
        self.revision.as_deref()?.parse().ok()
    }

    /// Call after view validation. A missing echo then means a legacy original read.
    #[cfg(feature = "cloud")]
    pub(crate) fn is_original(&self) -> bool {
        self.source == Source::Cloud && self.message_view != Some(MessageView::Conversation)
    }

    /// Escape captured text so it cannot control the terminal.
    pub(crate) fn to_text(&self, terminal: crate::terminal::Terminal) -> Result<Vec<u8>, String> {
        let mut output = DocumentBytes(Vec::new());
        self.write_text(&mut output, terminal)
            .map_err(|_| DOCUMENT_LIMIT_ERROR)?;
        Ok(output.0)
    }

    /// Cloud supplies a nullable display title. Only local reads use the recorded title.
    fn display_title(&self) -> &str {
        match &self.title {
            Some(title) => title.as_deref(),
            None => self.document.header.title.as_deref(),
        }
        .unwrap_or("Untitled session")
    }

    fn write_text(
        &self,
        output: &mut impl Write,
        terminal: crate::terminal::Terminal,
    ) -> io::Result<()> {
        let header = &self.document.header;
        writeln!(output, "{}", terminal.title(self.display_title()))?;
        write!(output, "{} ", terminal.label("Session"))?;
        write!(output, "{}", safe_text(&self.session_id))?;
        writeln!(output, " ({})", self.source.label())?;
        output.write_all(b"Agent: ")?;
        write!(output, "{}", safe_text(&header.agent.name))?;
        output.write_all(b"\n")?;
        if let Some(workspace) = &self.workspace_id {
            write!(output, "Workspace: ")?;
            write!(output, "{}", safe_text(workspace))?;
            writeln!(output)?;
        }
        if let Some(environment) = &self.environment_key {
            output.write_all(b"Environment: ")?;
            write!(output, "{}", safe_text(environment))?;
            output.write_all(b"\n")?;
        }
        if self.stale == Some(true) {
            output.write_all(b"Cloud returned an older publication.\n")?;
        }
        if let Some(revision) = &self.revision {
            writeln!(output, "Revision: {revision}")?;
        }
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
                #[cfg(feature = "cloud")]
                Role::Developer => "Developer",
                Role::Tool => "Tool",
                Role::Unknown => "Unknown",
            };
            for part in &message.parts {
                #[cfg(feature = "cloud")]
                if self.source == Source::Cloud && part.kind == "artifact" {
                    writeln!(
                        output,
                        "{} / {}",
                        safe_text(&message.id),
                        safe_text(&part.id)
                    )?;
                    writeln!(
                        output,
                        "{}",
                        crate::terminal::attachment_label(
                            part.details.display_filename.as_deref(),
                            part.details.display_file_type.as_deref(),
                        )
                    )?;
                    continue;
                }
                #[cfg(feature = "cloud")]
                if let Some(Payload::Json { value }) = &part.details.value
                    && let Some(event) =
                        codex_event(&part.kind, part.details.semantic_type.as_deref(), value)
                {
                    writeln!(
                        output,
                        "{} / {}\n{}",
                        safe_text(&message.id),
                        safe_text(&part.id),
                        event.label(part.details.status.as_deref())
                    )?;
                    omitted_parts = true;
                    continue;
                }
                if matches!(
                    part.kind.as_str(),
                    "tool_call" | "tool_result" | "skill_use"
                ) {
                    #[cfg(feature = "cloud")]
                    let operation = part
                        .details
                        .semantics
                        .as_ref()
                        .and_then(|s| s.operation.as_deref());
                    #[cfg(not(feature = "cloud"))]
                    let operation = None;
                    let outcome = part.details.outcome.as_ref();
                    let action = action_label(
                        &part.kind,
                        part.details.name.as_deref(),
                        operation,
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
                    #[cfg(feature = "cloud")]
                    if self.message_view == Some(MessageView::Conversation)
                        && !matches!(message.role, Role::User | Role::Assistant)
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
        if omitted_parts {
            #[cfg(feature = "cloud")]
            if self.is_original() {
                writeln!(output, "Use --json for recorded details.")?;
                return Ok(());
            }
            #[cfg(feature = "cloud")]
            if self.source == Source::Cloud {
                writeln!(
                    output,
                    "Use --message-view original --json for recorded details."
                )?;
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
