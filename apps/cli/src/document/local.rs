//! Project one indexed local session. Never follow attachments or links.

use std::{
    fs::{File, Metadata, OpenOptions},
    io::Read,
    path::Path,
    time::{Duration, Instant},
};

use antiburn_local::analysis::{
    ContentAuthority, ContentKind, NormalizedRecord, OpenCodeV2SnapshotError, PartialReason,
    RawSource, RecordSink, Role as LocalRole, SessionInput, SessionSummary, SourceFormat,
    TurnContent, VisitOutcome, reader_for_input,
};
use antiburn_local::discovery::agents::claude::is_claude_desktop_manifest_label;

use crate::checks::SessionIdentity;
use crate::cli::MessageView;

mod pages;
pub(crate) use pages::LocalPage;

use super::{
    Agent, Coverage, CoverageLevel, Document, Header, Limitation, MAX_DOCUMENT_BYTES, Message,
    MessageDetails, Part, PartDetails, Payload, Role, SCHEMA_VERSION, SessionDocument,
};

const MAX_SOURCE_BYTES: u64 = 16 * 1024 * 1024;

/// Source bindings come from the exact identity row in the read-only index.
pub(crate) struct LocalSource {
    pub identity: SessionIdentity,
    pub kind: String,
    pub label: String,
    pub format: Option<String>,
    pub title: Option<String>,
    pub database: Option<IndexedDatabase>,
}

/// Desktop's stored path and fingerprint of an admitted provider database session.
pub(crate) struct IndexedDatabase {
    pub path: String,
    pub fingerprint: String,
}

impl LocalSource {
    pub(crate) fn is_opencode_v2(&self) -> bool {
        self.identity.environment_key == "native"
            && self.identity.agent == "opencode"
            && self.kind == "providerDb"
            && self.source_format() == Some(SourceFormat::OpenCodeSqliteV2)
    }

    fn source_format(&self) -> Option<SourceFormat> {
        self.format
            .as_deref()
            .and_then(|value| serde_json::from_str(value).ok())
    }
}

/// Match Desktop's provider_session_id rules. Leave legacy IDs and malformed keys intact.
fn provider_session_id(identity: &SessionIdentity) -> &str {
    let key = identity.session_id.as_str();
    let prefix = match (identity.environment_key.as_str(), identity.agent.as_str()) {
        ("native", "opencode") => "opencode-db:",
        ("native", "pi" | "codex") => "file-store:",
        _ => return key,
    };
    if let Some((scope, id)) = key
        .strip_prefix(prefix)
        .and_then(|rest| rest.split_once(':'))
        && scope.len() == 64
        && scope.bytes().all(|byte| byte.is_ascii_hexdigit())
        && !id.is_empty()
    {
        return id;
    }
    key
}

/// Check the same first line that Desktop uses to admit a scoped file.
fn verified_header(content: &str, format: SourceFormat, native_id: &str) -> bool {
    let Some(line) = content
        .lines()
        .next()
        .filter(|line| line.len() <= 256 * 1024)
    else {
        return false;
    };
    let Ok(header) = serde_json::from_str::<serde_json::Value>(line) else {
        return false;
    };
    match format {
        SourceFormat::PiV3Jsonl => header["type"] == "session" && header["id"] == native_id,
        SourceFormat::CodexRolloutJsonl => {
            header["type"] == "session_meta" && header["payload"]["id"] == native_id
        }
        _ => false,
    }
}

/// Read a bounded snapshot and project it with the local engine's reader.
pub(crate) fn read_local(
    source: LocalSource,
    view: MessageView,
    continuation: Option<&str>,
    full: bool,
) -> Result<SessionDocument, String> {
    if continuation.is_some()
        && supported_file_format(&source).ok() != Some(SourceFormat::ClaudeJsonl)
    {
        return Err(pages::RESTART.into());
    }
    if source.identity.agent == "claude-code" {
        supported_file_format(&source)?;
        return pages::read_claude(source, view, continuation, full);
    }
    let native_id = provider_session_id(&source.identity);
    let (format, raw, tail_incomplete, fingerprint) = if source.is_opencode_v2() {
        let binding = source.database.ok_or("the indexed OpenCode V2 database is not ready; refresh the session in Antiburn Desktop")?;
        let path = Path::new(&binding.path);
        if !path.is_absolute()
            || !path
                .symlink_metadata()
                .is_ok_and(|metadata| metadata.is_file())
        {
            return Err("the indexed OpenCode V2 database is missing or unreadable".into());
        }
        (
            SourceFormat::OpenCodeSqliteV2,
            RawSource::Sqlite(path.to_path_buf()),
            false,
            Some(binding.fingerprint),
        )
    } else {
        let format = supported_file_format(&source)?;
        let (content, tail_incomplete) = read_snapshot(Path::new(&source.label))?;
        if native_id != source.identity.session_id && !verified_header(&content, format, native_id)
        {
            return Err("the local session file does not match the indexed session; refresh the session in Antiburn Desktop".into());
        }
        (format, RawSource::Jsonl(content), tail_incomplete, None)
    };
    let input = SessionInput {
        agent: source.identity.agent.clone(),
        session_id: native_id.to_owned(),
        source: raw,
        source_format: format,
        fork_parent_session_id: None,
    };
    let mut sink = Projection {
        partial: tail_incomplete,
        database_session_id: fingerprint.as_ref().map(|_| input.session_id.clone()),
        ..Projection::default()
    };
    if let Some(fingerprint) = fingerprint {
        let deadline = Instant::now() + Duration::from_secs(5);
        visit_database(&input, &fingerprint, deadline, &mut sink)?;
    } else {
        visit_file(&input, &mut sink)?;
    }
    if sink.capacity_exceeded {
        return Err("local session document exceeds the size limit".into());
    }
    if sink.messages.is_empty() {
        if tail_incomplete {
            return Err("the local session file has an incomplete record; try again".into());
        }
        if !sink.record_oversized {
            return Err("the local session source has no supported message content".into());
        }
    }
    Ok(local_document(
        source.identity,
        source.title,
        sink,
        view,
        LocalPage::new(0, false, None),
    ))
}

fn visit_database(
    input: &SessionInput,
    fingerprint: &str,
    deadline: Instant,
    sink: &mut Projection,
) -> Result<(), String> {
    let cancel = || Instant::now() >= deadline;
    match reader_for_input(input).visit_db_claimed(input, fingerprint, &cancel, sink) {
        Ok(VisitOutcome::AcceptedFull) => Ok(()),
        Ok(_) => Err(
            "the indexed OpenCode V2 source changed; refresh the session in Antiburn Desktop"
                .into(),
        ),
        Err(_) if cancel() => Err("the local OpenCode V2 read exceeded the time limit".into()),
        Err(error)
            if error.downcast_ref::<OpenCodeV2SnapshotError>()
                == Some(&OpenCodeV2SnapshotError::SourceLimit) =>
        {
            Err("the local OpenCode V2 source exceeds the size limit".into())
        }
        Err(_) => Err(
            "the indexed OpenCode V2 database could not be read or has an unsupported schema"
                .into(),
        ),
    }
}

fn visit_file(input: &SessionInput, sink: &mut Projection) -> Result<(), String> {
    reader_for_input(input)
        .visit(input, sink)
        .map_err(|_| "the local session source could not be parsed")?;
    Ok(())
}

fn local_document(
    identity: SessionIdentity,
    title: Option<String>,
    sink: Projection,
    view: MessageView,
    page: LocalPage,
) -> SessionDocument {
    SessionDocument {
        source: "local",
        session_id: identity.session_id,
        environment_key: identity.environment_key,
        message_view: Some(view),
        page: Some(page),
        document: Document {
            version: SCHEMA_VERSION,
            header: Header {
                agent: Agent {
                    name: identity.agent,
                    version: None,
                },
                title,
                execution_origin: None,
                collection_route: None,
                started_at: None,
                ended_at: None,
                outcome: None,
            },
            coverage: Coverage {
                source: if sink.partial {
                    CoverageLevel::Partial
                } else {
                    CoverageLevel::Unknown
                },
                projection: CoverageLevel::Partial,
                ordering: "presentation".into(),
                scope_description: Some(
                    "Indexed local session. Excludes child sessions and attachments.".into(),
                ),
                limitations: Some(
                    [
                        "header",
                        "messages",
                        "requests",
                        "context",
                        "usage",
                        "billing",
                        "artifacts",
                    ]
                    .into_iter()
                    .map(|area| Limitation {
                        area: area.into(),
                        reason: if area == "messages" && sink.record_oversized {
                            "oversized_record"
                        } else {
                            "local_projection_limited"
                        }
                        .into(),
                        count: None,
                        note: None,
                        start: None,
                        end: None,
                    })
                    .collect(),
                ),
            },
            messages: sink.messages,
        },
    }
}

fn supported_file_format(source: &LocalSource) -> Result<SourceFormat, String> {
    let unsupported = "this local session source format is not supported by get";
    if source.identity.environment_key != "native" {
        return Err("get cannot read this local session environment".into());
    }
    let agent = source.identity.agent.as_str();
    // Claude discovery uses a path label for a fork job when it finds a transcript.
    if source.kind == "inline"
        && agent == "claude-code"
        && (is_claude_desktop_manifest_label(&source.label)
            || source.label.strip_prefix("claude-fork-job:")
                == Some(source.identity.session_id.as_str()))
    {
        return Err("the Claude transcript is unavailable for this indexed session".into());
    }
    if source.kind != "file" {
        return Err(unsupported.into());
    }
    if source.format.is_none() {
        return SourceFormat::indexed_jsonl(agent, Path::new(&source.label))
            .ok_or_else(|| unsupported.into());
    }
    match (agent, source.source_format()) {
        ("claude-code", Some(format @ SourceFormat::ClaudeJsonl))
        | ("codex", Some(format @ SourceFormat::CodexRolloutJsonl))
        | ("pi", Some(format @ SourceFormat::PiV3Jsonl))
        | ("cursor", Some(format @ SourceFormat::CursorCliAgentJsonl)) => Ok(format),
        _ => Err(unsupported.into()),
    }
}

fn open_file(path: &Path) -> Result<(File, Metadata), String> {
    let unavailable = "the indexed local session file is missing or unreadable";
    if !path.is_absolute() {
        return Err(unavailable.into());
    }
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;

        // Open the final component itself so the handle can identify a reparse point.
        const FILE_FLAG_OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
    }
    let file = options.open(path).map_err(|_| unavailable)?;
    let before = file.metadata().map_err(|_| unavailable)?;
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;

        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if before.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return Err(unavailable.into());
        }
    }
    if !before.is_file() {
        return Err(unavailable.into());
    }
    Ok((file, before))
}

/// Copy at most one observed length. Reject changes instead of mixing file versions.
fn read_snapshot(path: &Path) -> Result<(String, bool), String> {
    let unavailable = "the indexed local session file is missing or unreadable";
    let (mut file, before) = open_file(path)?;
    if before.len() > MAX_SOURCE_BYTES {
        return Err("local session source exceeds the size limit".into());
    }
    let mut bytes = Vec::new();
    (&mut file)
        .take(before.len())
        .read_to_end(&mut bytes)
        .map_err(|_| unavailable)?;
    let after = file.metadata().map_err(|_| unavailable)?;
    if after.len() != bytes.len() as u64
        || before.len() != after.len()
        || before.modified().map_err(|_| unavailable)?
            != after.modified().map_err(|_| unavailable)?
    {
        return Err("the local session file changed during the read; try again".into());
    }
    let mut tail_incomplete = false;
    if bytes.last().is_some_and(|byte| *byte != b'\n') {
        let tail_start = bytes
            .iter()
            .rposition(|byte| *byte == b'\n')
            .map_or(0, |index| index + 1);
        let tail = &bytes[tail_start..];
        let is_object = tail.iter().find(|byte| !byte.is_ascii_whitespace()) == Some(&b'{');
        if is_object
            && std::str::from_utf8(tail)
                .is_ok_and(|tail| serde_json::from_str::<serde::de::IgnoredAny>(tail).is_ok())
        {
            // Some readers require a line separator even at the end of the snapshot.
            bytes.push(b'\n');
        } else {
            tail_incomplete = true;
            bytes.truncate(tail_start);
        }
    }
    let content = String::from_utf8(bytes).map_err(|_| "the local session source is not UTF-8")?;
    Ok((content, tail_incomplete))
}

#[derive(Default)]
struct Projection {
    messages: Vec<Message>,
    first_message: u64,
    role: Option<LocalRole>,
    bytes: usize,
    partial: bool,
    record_oversized: bool,
    capacity_exceeded: bool,
    database_session_id: Option<String>,
    ignore_source: bool,
}

impl Projection {
    fn message(&mut self, turn: TurnContent) {
        let Some(role) = self.role.take() else {
            self.partial = true;
            return;
        };
        let mut parts = Vec::new();
        let mut unknown = false;
        for part in turn.parts {
            self.partial |= part.truncated;
            self.bytes += std::mem::size_of::<Part>()
                + part.text.len()
                + part.tool_name.as_ref().map_or(0, String::len);
            if self.bytes > MAX_DOCUMENT_BYTES {
                self.capacity_exceeded = true;
                return;
            }
            // A user event can contain text that the source does not attribute to the user.
            let part_unknown = role == LocalRole::User
                && part.kind == ContentKind::UserText
                && part.authority != ContentAuthority::User;
            if part_unknown != unknown && !parts.is_empty() {
                self.push_message(role, unknown, std::mem::take(&mut parts));
            }
            unknown = part_unknown;
            let mut details = PartDetails::default();
            let (kind, text) = match part.kind {
                ContentKind::UserText | ContentKind::AssistantText => ("text", Some(part.text)),
                ContentKind::Thinking => {
                    details.representation = Some("source_text".into());
                    ("thinking", Some(part.text))
                }
                ContentKind::ToolInput => {
                    details.name = part.tool_name;
                    details.input = Some(Payload::JsonText {
                        value: part.text,
                        validity: "unknown".into(),
                    });
                    ("tool_call", None)
                }
                ContentKind::ToolResult => {
                    details.name = part.tool_name;
                    details.output = Some(vec![Payload::Text { value: part.text }]);
                    ("tool_result", None)
                }
            };
            parts.push(Part {
                id: format!(
                    "message:{}:{}",
                    self.first_message + self.messages.len() as u64,
                    parts.len()
                ),
                kind: kind.into(),
                content_state: if part.truncated {
                    "partial"
                } else {
                    "complete"
                }
                .into(),
                text,
                details,
            });
        }
        if !parts.is_empty() {
            self.push_message(role, unknown, parts);
        }
    }

    fn push_message(&mut self, role: LocalRole, unknown: bool, parts: Vec<Part>) {
        let role = match role {
            LocalRole::User if unknown => Role::Unknown,
            LocalRole::User => Role::User,
            LocalRole::Assistant => Role::Assistant,
            LocalRole::Tool => Role::Tool,
            LocalRole::System => Role::System,
        };
        self.messages.push(Message {
            id: format!(
                "message:{}",
                self.first_message + self.messages.len() as u64
            ),
            role,
            parts,
            recorded_at: None,
            details: MessageDetails::default(),
        });
    }
}

impl RecordSink for Projection {
    fn begin_source(&mut self, session_id: &str) {
        self.ignore_source = self
            .database_session_id
            .as_deref()
            .is_some_and(|id| id != session_id);
        self.role = None;
    }

    fn source_summary(&mut self, session_id: &str, summary: SessionSummary) {
        if self.database_session_id.as_deref() == Some(session_id) {
            self.partial |= !summary.coverage_gaps.is_empty();
        }
    }

    fn tool_results_requested(&self) -> bool {
        false
    }

    fn record(&mut self, record: NormalizedRecord) {
        if self.capacity_exceeded || self.ignore_source {
            return;
        }
        match record {
            NormalizedRecord::MetricsEvent(event) => self.role = Some(event.role),
            NormalizedRecord::TurnContent(turn) => self.message(*turn),
            NormalizedRecord::Unusable(reason) => {
                self.record_oversized |= reason == PartialReason::Oversized;
                self.capacity_exceeded =
                    self.database_session_id.is_some() && reason == PartialReason::CapacityExceeded;
                self.partial = true;
            }
            _ => {}
        }
    }

    fn finish(&mut self, summary: SessionSummary) {
        if self.database_session_id.is_none() {
            self.partial |= !summary.coverage_gaps.is_empty();
        }
    }
}

#[cfg(test)]
#[path = "tests/local_tests.rs"]
mod tests;
