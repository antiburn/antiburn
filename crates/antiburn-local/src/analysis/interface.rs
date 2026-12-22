//! The vendor interface layer.
//!
//! This is the seam that lets *every* agent vendor be analyzed through one
//! pipeline. Each source format implements [`SessionReader`] to turn its raw
//! transcript (JSONL text, a SQLite database, …) into a
//! [`NormalizedSession`]. The engine never knows which vendor it is looking at.

use std::collections::{BTreeSet, HashMap};
use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::analysis::evidence::{
    ProviderIncident, QuotaIncident, SourceCapabilities, SourceFormat,
};
use crate::analysis::framing::PartialReason;
use crate::analysis::initial_context::InitialContextBreakdown;
use crate::analysis::model::{NormalizedEvent, NormalizedSession, ToolCall};
use crate::analysis::resume::{AdapterResume, AdapterSnapshot, StreamSnapshot};
use crate::analysis::source_validity::{AppendOnlyGuarantee, SourceClaim};

/// Where a session's raw bytes come from. Adapters choose how to read it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RawSource {
    /// Transcript content already in memory (line-delimited JSON for most agents).
    Jsonl(String),
    /// A transcript file on disk the adapter should read itself.
    File(PathBuf),
    /// A SQLite database file (Codex, OpenCode, …).
    Sqlite(PathBuf),
    /// The Cline v1 session database and the root session artifacts.
    ClineBundle {
        db_path: PathBuf,
        manifest_path: PathBuf,
        messages_path: PathBuf,
    },
    /// Kiro CLI V2 metadata and its matching append-only journal.
    KiroCliV2Bundle {
        metadata_path: PathBuf,
        messages_path: PathBuf,
    },
    /// Kiro CLI V3 session metadata and its matching messages journal.
    KiroCliV3Bundle {
        metadata_path: PathBuf,
        messages_path: PathBuf,
    },
    /// Copilot CLI events and the matching request-usage database snapshot.
    CopilotCliBundle {
        events_path: PathBuf,
        db_path: PathBuf,
    },
}

/// One unit of work handed to the analysis pipeline: a single live session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionInput {
    /// Vendor label, e.g. `"claude"`, `"codex"`, `"opencode"`. Used to pick an
    /// adapter; unrecognized labels fall back to the generic JSONL adapter.
    pub agent: String,
    pub session_id: String,
    pub source: RawSource,
    /// The bounded source contract selected by discovery. Readers must not
    /// infer this value from a path, content, or database name.
    pub source_format: SourceFormat,
    /// The session this one was forked from, when the shell knows it. An
    /// adapter that cannot use this ignores it.
    pub fork_parent_session_id: Option<String>,
}

impl SessionInput {
    /// Returns discovery's format, or the reader's single legacy default for
    /// inputs created before source admission became explicit.
    pub fn source_format_or(&self, fallback: SourceFormat) -> SourceFormat {
        if self.source_format == SourceFormat::Uncharacterized {
            fallback
        } else {
            self.source_format
        }
    }
}

/// One framed record's outcome, in transcript order.
pub enum NormalizedRecord {
    MetricsEvent(Box<NormalizedEvent>),
    Observation(Box<EvidenceObservation>),
    ToolResult(Box<ToolResultObservation>),
    PublicMessage(Box<crate::analysis::PublicMessageObservation>),
    ResponseCycle(Box<crate::analysis::ResponseCycleObservation>),
    /// One turn's captured message content. An adapter emits this
    /// immediately after the `MetricsEvent` it belongs to, and only when it
    /// has at least one part. The metrics and evidence sinks ignore it; only
    /// [`crate::analysis::rows::TurnRowSink`] reads it.
    TurnContent(Box<TurnContent>),
    Unusable(PartialReason),
}

/// One source-native observation of a tool result or a change to that result.
///
/// This value preserves producer identity and ordering for check-facing
/// consumers. Vendor readers emit it from the same parse pass as metrics and
/// private content. A result can be incomplete; consumers must not treat
/// absent content as an empty successful result.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResultObservation {
    /// Exact source contract selected by discovery.
    pub source_format: crate::analysis::SourceFormat,
    /// Native session identity that owns the record.
    pub session_id: String,
    /// Native record or message identity.
    pub record_id: Option<String>,
    /// Native tool-call identity, when the source records it.
    pub call_id: Option<String>,
    /// Native result or part identity, when distinct from the record identity.
    pub result_id: Option<String>,
    /// Position in source order. This is not a timestamp or database row ID.
    pub position: ToolResultPosition,
    /// Mutation number for this logical result. Corrections retain result identity.
    pub revision: u64,
    /// Whether this observation updates or removes the logical result.
    pub change: ToolResultChange,
    /// Native tool name, when the source binds one to the result.
    pub tool_name: Option<String>,
    /// Normalized tool category, when the source contract can identify it.
    pub tool_category: Option<crate::analysis::model::ToolCategory>,
    /// Linked native JSON arguments. `None` means the join or payload is unknown.
    pub arguments: Option<serde_json::Value>,
    /// Recorded result text. `None` means no complete textual result is proven.
    pub content: Option<String>,
    /// Producer-reported result status, separate from content and command meaning.
    pub status: ToolResultStatus,
    /// True only when the source marks this result terminal.
    pub finality: bool,
    /// Whether required identity, join, and content facts are complete.
    pub completeness: ToolResultCompleteness,
    /// Immutable request prefix and source admission. Old payloads stay unavailable.
    #[serde(default)]
    pub context: Option<ToolResultContext>,
    #[serde(default)]
    pub outcome: Option<crate::analysis::NativeToolOutcome>,
    #[serde(default)]
    pub provider_executed: Option<bool>,
    /// Check-facing facts from the exact native call binding.
    #[serde(default)]
    pub facts: Option<crate::analysis::NativeToolFacts>,
}

/// Source-proven context at one logical result's first terminal position.
///
/// JSONL producers supply admission with an incomplete prefix. `CompositeSink`
/// fills the prefix from the same parse pass before publication. Journal readers
/// can supply an already frozen prefix. Resume retains this value unchanged.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolResultContext {
    /// Stable first-terminal order, separate from the current mutation position.
    pub result_position: ToolResultPosition,
    /// The producer proves that this result belongs to the admitted root session.
    pub main_session: bool,
    /// All accepted requests through `result_position` are retained without gaps.
    pub complete_through_event: bool,
    /// User-slot messages with their source pattern, position, and parser revision.
    pub user_messages: Vec<UserMessage>,
}

impl ToolResultContext {
    pub(crate) fn pending(result_position: ToolResultPosition, main_session: bool) -> Self {
        Self {
            result_position,
            main_session,
            complete_through_event: false,
            user_messages: Vec::new(),
        }
    }
}

/// Maximum UTF-8 text bytes retained for one user-slot message.
pub const MAX_USER_MESSAGE_BYTES: usize = MAX_CONTENT_PART_BYTES;

/// Maximum text blocks retained for one user-slot message.
pub const MAX_USER_MESSAGE_PARTS: usize = 1024;

/// One bounded user-slot message from a native source, including API and extension input.
///
/// This is a source observation. It does not prove that a desktop store has
/// published an immutable history or that the source retained deleted rows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMessage {
    /// Exact source contract selected by discovery.
    pub source_format: SourceFormat,
    /// Native session identity that owns the message.
    pub session_id: String,
    /// Stable native message or record identity.
    pub message_id: String,
    /// Position from native record order, not a timestamp-derived estimate.
    pub position: UserMessagePosition,
    /// Source field pattern that identifies the user slot, not its sender.
    pub origin: UserMessageOrigin,
    /// Source proof that the message belongs to the main session.
    pub scope: UserMessageScope,
    /// Current presence, source removal, or conflicting identity observation.
    pub change: UserMessageChange,
    /// Whether this message's native content and identity are complete.
    pub completeness: UserMessageCompleteness,
    /// Complete user-text blocks in native order. Agent task text, tool input,
    /// and tool output are not request content.
    pub parts: Vec<UserMessagePart>,
    /// Revision of the parser's accepted request-proof contract.
    pub proof_revision: u32,
}

impl UserMessage {
    /// Returns false when this fact exceeds its retained identity or content bounds.
    pub fn is_bounded(&self) -> bool {
        use crate::analysis::SourceFormat;
        use crate::analysis::evidence::EVIDENCE_STRING_CAP;

        let contract_matches = matches!(
            (self.source_format, self.position, self.origin),
            (
                SourceFormat::ClaudeJsonl,
                UserMessagePosition::Jsonl { .. },
                UserMessageOrigin::ClaudeUserContent
            ) | (
                SourceFormat::CodexRolloutJsonl,
                UserMessagePosition::Jsonl { .. },
                UserMessageOrigin::CodexRetainedUserText
            ) | (
                SourceFormat::OpenCodeSqliteV1,
                UserMessagePosition::OpenCodeSqlite { .. },
                UserMessageOrigin::OpenCodeUserText
            ) | (
                SourceFormat::OpenCodeSqliteV1,
                UserMessagePosition::OpenCodeEvent { .. },
                UserMessageOrigin::OpenCodeUserText
            ) | (
                SourceFormat::OpenCodeSqliteV2,
                UserMessagePosition::OpenCodeV2Event { .. },
                UserMessageOrigin::OpenCodeUserText
            ) | (
                SourceFormat::PiV3Jsonl,
                UserMessagePosition::Jsonl { .. },
                UserMessageOrigin::PiUserContent
            ) | (
                SourceFormat::CursorIdeComposer,
                UserMessagePosition::Jsonl { .. },
                UserMessageOrigin::CursorDesktopUserContent
            )
        );
        let byte_contract_matches = matches!(self.position,
            UserMessagePosition::FileBytes { record_start, record_end } if record_start < record_end)
            && matches!(
                (self.source_format, self.origin),
                (
                    SourceFormat::ClaudeJsonl,
                    UserMessageOrigin::ClaudeUserContent
                ) | (
                    SourceFormat::CodexRolloutJsonl,
                    UserMessageOrigin::CodexRetainedUserText
                ) | (SourceFormat::PiV3Jsonl, UserMessageOrigin::PiUserContent)
            );
        if !(contract_matches || byte_contract_matches)
            || self.session_id.is_empty()
            || self.session_id.len() > EVIDENCE_STRING_CAP
            || self.message_id.is_empty()
            || self.message_id.len() > EVIDENCE_STRING_CAP
            || self.parts.len() > MAX_USER_MESSAGE_PARTS
            || self.proof_revision == 0
        {
            return false;
        }
        if matches!(
            self.change,
            UserMessageChange::Removal | UserMessageChange::Conflict
        ) && !self.parts.is_empty()
        {
            return false;
        }
        if self.change == UserMessageChange::Present
            && self.completeness == UserMessageCompleteness::Complete
            && self.parts.is_empty()
        {
            return false;
        }
        let mut bytes = 0_usize;
        self.parts.iter().enumerate().all(|(index, part)| {
            part.item_index as usize == index
                && !part.text.is_empty()
                && part.text.len() <= MAX_USER_MESSAGE_BYTES
                && part
                    .native_part_id
                    .as_ref()
                    .is_none_or(|id| !id.is_empty() && id.len() <= EVIDENCE_STRING_CAP)
                && {
                    bytes = bytes.saturating_add(part.text.len());
                    bytes <= MAX_USER_MESSAGE_BYTES
                }
        })
    }
}

/// Change for one stable user-message identity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserMessageChange {
    /// The source currently contains this request.
    Present,
    /// A source lifecycle event removed this request.
    Removal,
    /// The same native identity has conflicting request content.
    Conflict,
}

/// Whether one user-message observation has complete native content.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserMessageCompleteness {
    Complete,
    Incomplete,
}

/// Position of one user-slot message.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserMessagePosition {
    /// Physical JSONL record index.
    Jsonl { record_index: u64 },
    /// Exact source record byte range for bounded native file delivery.
    FileBytes { record_start: u64, record_end: u64 },
    /// OpenCode's native message creation time. The stable message ID breaks ties.
    OpenCodeSqlite { created_at_ms: i64 },
    /// Durable journal position at which the complete native request is visible.
    OpenCodeEvent { sequence: u64 },
    /// Durable V2 event position at which the delivered request is visible.
    OpenCodeV2Event { sequence: u64 },
}

/// Native field pattern that identifies user-slot content without sender attribution.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserMessageOrigin {
    /// Claude's user message content outside tool envelopes.
    ClaudeUserContent,
    /// Codex's complete retained `user.text` message.
    CodexRetainedUserText,
    /// OpenCode's non-synthetic text parts on a native `user` message.
    OpenCodeUserText,
    /// Pi's user-role message content, including extension and API messages.
    PiUserContent,
    /// Cursor Desktop user text from the ordered native bubble list.
    CursorDesktopUserContent,
}

/// Native proof that the request belongs to the main session.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserMessageScope {
    MainSession,
}

/// One native text block in a user-slot message.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UserMessagePart {
    /// Index in the native message content sequence.
    pub item_index: u32,
    /// Native part identity when the source stores one.
    pub native_part_id: Option<String>,
    /// Exact recorded UTF-8 text.
    pub text: String,
}

/// Source-native ordering for a tool-result observation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolResultPosition {
    /// Physical JSONL record index and item order within that parsed record.
    Jsonl { record_index: u64, item_index: u32 },
    /// Exact source record byte range and native item order.
    FileBytes {
        record_start: u64,
        record_end: u64,
        item_index: u32,
    },
    /// Durable per-session OpenCode journal sequence and item order within it.
    OpenCodeEvent { sequence: u64, item_index: u32 },
    /// Durable per-session OpenCode V2 event sequence and item order.
    OpenCodeV2Event { sequence: u64, item_index: u32 },
}

/// The mutation applied to one logical result.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolResultChange {
    Update,
    Removal,
}

/// Tool-result status as recorded by the source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolResultStatus {
    Success,
    Error,
    Interrupted,
    Unknown,
}

/// Whether a native result observation has all required evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ToolResultCompleteness {
    Complete,
    Incomplete,
    /// Native identities conflict. Partial content cannot repair this binding.
    UnsafeIdentity,
    /// The source does not prove the result's order or branch membership.
    UnsafeOrder,
    /// The source does not prove ownership by the admitted main session.
    UnsafeOwnership,
}

/// Admission for a result, independent of available result content.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolResultAdmission {
    Admitted,
    Unavailable,
    UnsafeIdentity,
    UnsafeOrder,
    UnsafeOwnership,
}

impl ToolResultObservation {
    /// Consumers must check admission before using complete or partial content.
    pub fn admission(&self) -> ToolResultAdmission {
        match self.completeness {
            ToolResultCompleteness::UnsafeIdentity => ToolResultAdmission::UnsafeIdentity,
            ToolResultCompleteness::UnsafeOrder => ToolResultAdmission::UnsafeOrder,
            ToolResultCompleteness::UnsafeOwnership => ToolResultAdmission::UnsafeOwnership,
            ToolResultCompleteness::Complete | ToolResultCompleteness::Incomplete => {
                match &self.context {
                    Some(context) if context.main_session => ToolResultAdmission::Admitted,
                    Some(_) => ToolResultAdmission::UnsafeOwnership,
                    None => ToolResultAdmission::Unavailable,
                }
            }
        }
    }
}

/// Cap on one [`ContentPart`]'s byte length. [`ContentPart::new`] truncates
/// longer text on a char boundary. This bounds the row sink's per-batch
/// memory no matter how long a single message part is.
pub const MAX_CONTENT_PART_BYTES: usize = 256 * 1024;

/// One turn's captured message content, ready to become `turn_content` rows.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TurnContent {
    pub parts: Vec<ContentPart>,
}

/// One piece of a turn's captured text: one text block, one thinking block,
/// one tool call's input, or one tool call's result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ContentPart {
    pub kind: ContentKind,
    /// The source role for this part when the adapter can prove it.
    pub authority: ContentAuthority,
    pub text: String,
    /// Native tool identity, when the source records it.
    pub tool_name: Option<String>,
    /// Native call/result join identity, when the source records it.
    pub tool_call_id: Option<String>,
    /// Check-neutral semantic tool fields, normalized once before storage.
    pub normalized_fields: Option<crate::analysis::jev::JevNormalizedFields>,
    pub metadata: crate::analysis::jev_evidence::JevOperationMetadata,
    /// True when `text` was cut short at [`MAX_CONTENT_PART_BYTES`].
    pub truncated: bool,
}

impl ContentPart {
    /// Builds a part, capping `text` at [`MAX_CONTENT_PART_BYTES`] bytes on a
    /// char boundary.
    pub fn new(kind: ContentKind, text: impl Into<String>) -> Self {
        let mut text = text.into();
        let mut truncated = false;
        if text.len() > MAX_CONTENT_PART_BYTES {
            let mut boundary = MAX_CONTENT_PART_BYTES;
            while boundary > 0 && !text.is_char_boundary(boundary) {
                boundary -= 1;
            }
            text.truncate(boundary);
            truncated = true;
        }
        Self {
            kind,
            authority: ContentAuthority::for_kind(kind),
            text,
            tool_name: None,
            tool_call_id: None,
            normalized_fields: None,
            metadata: Default::default(),
            truncated,
        }
    }

    pub fn with_authority(mut self, authority: ContentAuthority) -> Self {
        self.authority = authority;
        self
    }

    /// Attach evidence only after the adapter validates its native producer contract.
    /// Reject oversized metadata instead of deleting words from an answer or plan.
    pub fn with_scope_evidence(
        mut self,
        user_answers: Vec<crate::analysis::jev_evidence::JevUserAnswer>,
        plan_references: Vec<crate::analysis::jev_evidence::JevPlanReference>,
    ) -> Result<Self, crate::analysis::jev::JevError> {
        if self.kind == ContentKind::Thinking {
            return Err(crate::analysis::jev::JevError::InvalidCheckContext);
        }
        self.metadata.user_answers = user_answers;
        self.metadata.plan_references = plan_references;
        let bytes = serde_json::to_vec(&self.metadata)
            .map_err(|_| crate::analysis::jev::JevError::InvalidCheckContext)?;
        if bytes.len() > MAX_CONTENT_PART_BYTES {
            return Err(crate::analysis::jev::JevError::InvalidCheckContext);
        }
        Ok(self)
    }

    pub(crate) fn with_native_input_fields(
        mut self,
        input: &serde_json::Value,
        pointer: &str,
        container: crate::analysis::jev_evidence::JevNativeFieldContainer,
    ) -> Self {
        if !self.truncated
            && let Some(fields) = &self.normalized_fields
        {
            self.metadata.bindings = crate::analysis::jev_evidence::native_input_bindings(
                input, pointer, fields, container,
            );
        }
        self
    }

    pub fn with_tool_identity(
        mut self,
        tool_name: Option<String>,
        tool_call_id: Option<String>,
    ) -> Self {
        self.tool_name = tool_name;
        self.tool_call_id = tool_call_id;
        if self.kind == ContentKind::ToolInput
            && let Some(tool_name) = self.tool_name.as_deref()
        {
            self.normalized_fields = Some(crate::analysis::jev_evidence::normalize_tool_input(
                tool_name, &self.text,
            ));
            if self.truncated
                && let Some(fields) = &mut self.normalized_fields
                && fields.category != Some(crate::analysis::jev::JevNormalizedCategory::OtherTool)
            {
                fields.values.clear();
                fields.malformed = true;
            }
        }
        self
    }
}

/// Source authority for one private content part. `Unknown` means the source
/// did not establish who supplied the text; consumers must not infer it.
/// A user role does not prove that a human supplied or approved the text.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentAuthority {
    User,
    Assistant,
    System,
    Developer,
    Tool,
    Unknown,
}

/// The producer identifies an accepted request slot, not its human sender.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UserTextOrigin {
    AcceptedUserSlot,
}

impl ContentAuthority {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Assistant => "assistant",
            Self::System => "system",
            Self::Developer => "developer",
            Self::Tool => "tool",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::User),
            "assistant" => Some(Self::Assistant),
            "system" => Some(Self::System),
            "developer" => Some(Self::Developer),
            "tool" => Some(Self::Tool),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }

    const fn for_kind(kind: ContentKind) -> Self {
        match kind {
            ContentKind::UserText => Self::User,
            ContentKind::AssistantText | ContentKind::Thinking | ContentKind::ToolInput => {
                Self::Assistant
            }
            ContentKind::ToolResult => Self::Tool,
        }
    }
}

/// The kind of text one [`ContentPart`] carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContentKind {
    UserText,
    AssistantText,
    Thinking,
    ToolInput,
    ToolResult,
}

impl ContentKind {
    pub fn as_str(self) -> &'static str {
        match self {
            ContentKind::UserText => "user",
            ContentKind::AssistantText => "assistant",
            ContentKind::Thinking => "thinking",
            ContentKind::ToolInput => "tool_input",
            ContentKind::ToolResult => "tool_result",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "user" => Some(Self::UserText),
            "assistant" => Some(Self::AssistantText),
            "thinking" => Some(Self::Thinking),
            "tool_input" => Some(Self::ToolInput),
            "tool_result" => Some(Self::ToolResult),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceObservation {
    ContextSource {
        kind: ContextSourceKind,
        name: String,
        description: Option<String>,
    },
    /// The transcript contains the full skill document, not only its listing.
    SkillInjection {
        name: String,
        invoked: bool,
    },
    SubagentSpawn {
        ts_ms: Option<i64>,
        parent_model: Option<String>,
        parent_call_id: Option<String>,
        child_model: Option<String>,
        provenance: RelationProvenance,
        config_binding: Option<crate::analysis::SubagentConfigBinding>,
    },
    /// A native call result identifies a model used by its child.
    SubagentModel {
        parent_call_id: String,
        model: String,
    },
    /// A Codex launch result links a call to a thread. It cannot prove a model.
    CodexSpawnEnd {
        call_id: String,
        thread_id: String,
    },
    /// The first rollout record names this exact input.
    CodexThreadIdentity,
    /// An addressed message ends the replay in this child rollout.
    CodexOwnedChild,
    /// Conflicting identity or incomplete launch metadata prevents a safe join.
    CodexJoinUnavailable,
    DelegatedTurn {
        is_sidechain: bool,
        is_assistant: bool,
        model: Option<String>,
    },
    /// One record's thread identity (Claude `uuid` / `parentUuid`), emitted
    /// for every record that carries either field — including eventless
    /// records — so the evidence sink can resolve parent links against every
    /// identity the source declares, not only the counted turns.
    ThreadLink {
        uuid: Option<String>,
        parent_uuid: Option<String>,
    },
    /// One non-turn record's provider timestamp.
    RecordTimestamp {
        ts_ms: i64,
    },
    /// One inherited record does not contribute to the child session.
    InheritedRecord,
    /// One record's `uuid` already appeared earlier in the same stream. A
    /// resumed Claude Code session replays this record with its original
    /// `uuid` and timestamp. The record contributes nothing to the session.
    ReplayedRecord,
    UnrecognizedType {
        discriminator: String,
        inert: bool,
    },
    /// The harness's own version, from a source's top-level version
    /// field. The sink keeps only the first-seen value.
    HarnessVersion {
        version: String,
    },
    /// One tool name the harness deferred at least once this session
    /// (Claude's `deferred_tools_delta` attachment).
    DeferredTool {
        name: String,
    },
    /// One transcript-observed quota incident.
    QuotaIncident(QuotaIncident),
    /// One transcript-observed provider-side failure.
    ProviderIncident(ProviderIncident),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ContextSourceKind {
    Skill,
    McpServer,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationProvenance {
    TaskToolUse,
    /// A Codex `spawn_agent` function call.
    SpawnAgentCall,
    /// An OpenCode descendant session's `parent_id` row.
    SessionParentLink,
}

/// One provider name observed with the model it billed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderHint {
    pub provider: String,
    pub model: Option<String>,
}

pub const MAX_PROVIDER_HINTS: usize = crate::analysis::evidence::MAX_MODELS;

pub(crate) fn push_provider_hint(
    hints: &mut Vec<ProviderHint>,
    provider: &str,
    model: Option<&str>,
) {
    let Some(provider) = bounded_provider_hint_value(provider) else {
        return;
    };
    let model = model.and_then(bounded_provider_hint_value);
    let hint = ProviderHint { provider, model };
    if hints.contains(&hint) || hints.len() >= MAX_PROVIDER_HINTS {
        return;
    }
    hints.push(hint);
}

pub(crate) fn bounded_provider_hint_value(value: &str) -> Option<String> {
    use crate::analysis::evidence::EVIDENCE_STRING_CAP;

    let value = value.trim();
    if value.is_empty() {
        return None;
    }
    let mut end = value.len().min(EVIDENCE_STRING_CAP);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    Some(value[..end].to_owned())
}

/// How a session's context-window figure was found.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextWindowSource {
    /// The transcript states the window (Codex `model_context_window`).
    Reported,
    /// The model id carries an explicit window tag such as `[1m]`.
    Tagged,
    /// The model id matched the built-in Claude window catalogue.
    Catalogued,
    /// No source gave a window. The metrics use the 200k tier bumped
    /// by the observed peak.
    #[default]
    Inferred,
}

/// Session facts that an adapter can state only after the last record.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SessionSummary {
    /// True when this adapter can observe cache-write tokens.
    pub cache_write_tokens_available: bool,
    pub context_window: Option<u64>,
    /// How `context_window` was found. Defaults to `Inferred` for an adapter
    /// that never sets it.
    pub context_window_source: ContextWindowSource,
    pub model: Option<String>,
    /// Unique, bounded raw provider and model observations.
    pub provider_hints: Vec<ProviderHint>,
    /// The provider-declared session start, in Unix milliseconds.
    pub started_at_ms: Option<i64>,
    /// Source gaps that become known only when the stream ends.
    pub coverage_gaps: Vec<PartialReason>,
    /// Tool calls resolved at the end of the stream, keyed by event ordinal.
    pub late_tools: Vec<(usize, ToolCall)>,
    pub initial_context: Option<InitialContextBreakdown>,
    pub skill_descriptions: HashMap<String, String>,
    pub accounting: Option<crate::analysis::SourceAccounting>,
}

pub trait RecordSink {
    /// The reader proves that this source is a child of the requested parent.
    fn source_member(&mut self, _session_id: &str, _label: &str) {}

    /// A database reader starts one native session within its shared snapshot.
    fn begin_source(&mut self, _session_id: &str) {}

    /// The reader finishes that native session before starting another one.
    /// The final `finish` call still supplies the inclusive summary.
    fn source_summary(&mut self, _session_id: &str, _summary: SessionSummary) {}

    /// Projection-only consumers can leave journal delivery to its durable reader.
    fn tool_results_requested(&self) -> bool {
        true
    }

    /// The adapter calls this once per framed record, in transcript order.
    fn record(&mut self, record: NormalizedRecord);

    /// The adapter calls this for each user-slot message it observes.
    /// Implementations that publish these facts must also use the enclosing
    /// source outcome and coverage to reject incomplete or conflicting batches.
    fn user_message(&mut self, _message: UserMessage) {}

    /// Freeze source positions and request context before a cycle retains a member.
    fn finalize_native_message(
        &mut self,
        message: crate::analysis::NativeMessageObservation,
    ) -> crate::analysis::NativeMessageObservation {
        message
    }

    fn native_activity(&mut self, _activity: crate::analysis::NativeActivityObservation) {}

    /// Return the source binding and request prefix at one native boundary.
    fn native_context(
        &mut self,
        _source_format: SourceFormat,
        _session_id: &str,
        position: ToolResultPosition,
        main_session: bool,
    ) -> crate::analysis::NativeEventContext {
        crate::analysis::NativeEventContext::pending(position, main_session)
    }

    /// Explicit selection updates do not reset source activity.
    fn session_selection(
        &mut self,
        _selection: crate::analysis::NativeSessionSelectionObservation,
    ) {
    }

    /// Report unfinished content at EOF without retaining a permanent source gap.
    fn pending_native_content(&mut self, reason: PartialReason) {
        self.record(NormalizedRecord::Unusable(reason));
    }

    /// The adapter cannot prove complete tool-result publication history.
    /// This does not change legacy metrics or snapshot attribution.
    fn tool_result_gap(&mut self) {}

    /// Preserve legacy result admission, including results restored from a snapshot.
    /// Use `native_admission_failure` for a proven defect in all public evidence.
    fn tool_result_admission_gap(&mut self, _admission: ToolResultAdmission) {
        self.tool_result_gap();
    }

    /// Report an observed unsafe source boundary, not missing retained history.
    fn native_admission_failure(&mut self, failure: crate::analysis::NativeAdmissionFailure) {
        self.tool_result_admission_gap(failure.admission());
    }

    /// The adapter calls this once after the last record.
    fn finish(&mut self, summary: SessionSummary);
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordCoverage {
    Complete,
    Partial,
}

/// A sink that rebuilds a `NormalizedSession` from a record stream.
pub struct SessionCollector {
    agent: String,
    session_id: String,
    events: Vec<NormalizedEvent>,
    partial_reasons: BTreeSet<PartialReason>,
    summary: Option<SessionSummary>,
}

impl SessionCollector {
    pub fn new(agent: impl Into<String>, session_id: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            session_id: session_id.into(),
            events: Vec::new(),
            partial_reasons: BTreeSet::new(),
            summary: None,
        }
    }

    /// Returns `Partial` when one or more records were unusable.
    pub fn coverage(&self) -> RecordCoverage {
        if self.partial_reasons.is_empty() {
            RecordCoverage::Complete
        } else {
            RecordCoverage::Partial
        }
    }

    pub fn partial_reasons(&self) -> &BTreeSet<PartialReason> {
        &self.partial_reasons
    }

    /// Returns an error when the adapter did not finish the record stream.
    pub fn into_session(mut self) -> anyhow::Result<NormalizedSession> {
        let summary = self
            .summary
            .take()
            .ok_or_else(|| anyhow::anyhow!("record stream ended without a session summary"))?;
        for (ordinal, tool) in summary.late_tools {
            if let Some(event) = self.events.get_mut(ordinal) {
                event.tools.push(tool);
            }
        }
        Ok(NormalizedSession {
            accounting: summary.accounting,
            agent: self.agent,
            session_id: self.session_id,
            events: self.events,
            cache_write_tokens_available: summary.cache_write_tokens_available,
            context_window: summary.context_window,
            context_window_source: summary.context_window_source,
            model: summary.model,
        })
    }
}

impl RecordSink for SessionCollector {
    fn record(&mut self, record: NormalizedRecord) {
        match record {
            NormalizedRecord::MetricsEvent(event) => self.events.push(*event),
            NormalizedRecord::Observation(_) => {}
            NormalizedRecord::ToolResult(_)
            | NormalizedRecord::PublicMessage(_)
            | NormalizedRecord::ResponseCycle(_) => {}
            NormalizedRecord::TurnContent(_) => {}
            NormalizedRecord::Unusable(reason) => {
                self.partial_reasons.insert(reason);
            }
        }
    }

    fn finish(&mut self, summary: SessionSummary) {
        self.partial_reasons
            .extend(summary.coverage_gaps.iter().copied());
        self.summary = Some(summary);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VisitOutcome {
    /// The adapter reads the source to its end without a source-validity check.
    /// This outcome states only that the stream completed.
    Unvalidated,
    /// The post-read recheck confirms the same source version for the whole source.
    AcceptedFull,
    AcceptedPrefix {
        boundary: u64,
    },
    SourceChanged(SourceChangedReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceChangedReason {
    IdentityMismatch,
    ShortAtOpen {
        size: u64,
        boundary: u64,
    },
    HeadRegionMismatch,
    ShortRead {
        consumed: u64,
        boundary: u64,
    },
    TruncatedAfterRead {
        size: u64,
        boundary: u64,
    },
    FingerprintMismatch,
    /// The saved prefix is missing, changed, or ends inside a record.
    ResumeTailMismatch,
}

/// The result of a resumed streaming pass
/// ([`SessionReader::visit_claimed_resumed`]).
pub struct ResumedVisit {
    pub outcome: VisitOutcome,
    /// `None` when the adapter's end-of-stream state is not a safe resume
    /// point (see the "unsettled" rule on
    /// [`SessionReader::visit_claimed_resumed`]), or when `outcome` is
    /// [`VisitOutcome::SourceChanged`].
    ///
    /// `Some` carries only the adapter's own half of a resume: the new
    /// [`crate::analysis::source_validity::ResumePoint`] and the adapter's
    /// own opaque state. The adapter streams new records into `sink`
    /// through the same `RecordSink` interface every adapter uses, so it
    /// never sees the sink's own accumulator types behind
    /// `&mut dyn RecordSink` and cannot build a full [`StreamSnapshot`] on
    /// its own. The caller combines this with its own sink's state via
    /// [`crate::analysis::evidence_sink::CompositeSink::snapshot`].
    pub resume: Option<AdapterResume>,
}

/// Implemented once per source format. Readers are stateless and safe to share.
pub trait SessionReader: Send + Sync {
    /// Stable label this adapter handles (for diagnostics/tests).
    fn agent(&self) -> &'static str;

    /// Returns the evidence contract for this exact source kind.
    fn capabilities(&self, _input: &SessionInput) -> SourceCapabilities {
        SourceCapabilities::generic()
    }

    /// Parse one raw session into the normalized model. Implementations should
    /// be resilient: skip malformed records rather than failing the whole
    /// session, and only return `Err` for unreadable sources (missing file,
    /// unopenable DB).
    fn normalize(&self, input: &SessionInput) -> anyhow::Result<NormalizedSession>;

    /// Streams one raw session into `sink`, one record at a time.
    fn visit(
        &self,
        input: &SessionInput,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        let session = self.normalize(input)?;
        let NormalizedSession {
            events,
            accounting,
            cache_write_tokens_available,
            context_window,
            context_window_source,
            model,
            ..
        } = session;
        for event in events {
            sink.record(NormalizedRecord::MetricsEvent(Box::new(event)));
        }
        sink.finish(SessionSummary {
            accounting,
            cache_write_tokens_available,
            context_window,
            context_window_source,
            model,
            provider_hints: Vec::new(),
            started_at_ms: None,
            coverage_gaps: Vec::new(),
            late_tools: Vec::new(),
            initial_context: None,
            skill_descriptions: HashMap::new(),
        });
        Ok(VisitOutcome::Unvalidated)
    }

    /// Streams a file after the caller captures its source claim.
    fn visit_claimed(
        &self,
        _input: &SessionInput,
        _claim: &SourceClaim,
        _guarantee: AppendOnlyGuarantee,
        _cancel: &dyn Fn() -> bool,
        _sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        anyhow::bail!("claimed streaming is unsupported for this adapter")
    }

    /// Streams a provider database from one stable read snapshot.
    fn visit_db_claimed(
        &self,
        _input: &SessionInput,
        _claimed_fingerprint: &str,
        _cancel: &dyn Fn() -> bool,
        _sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        anyhow::bail!("claimed database streaming is unsupported for this adapter")
    }

    /// Streams a file from a verified [`StreamSnapshot`] instead of from the
    /// start, then reports a new snapshot for the next resume.
    ///
    /// `resume.resume` (a [`crate::analysis::source_validity::ResumePoint`])
    /// names the byte offset to read from; the adapter restores its own
    /// whole-stream state from `resume.adapter` before it starts. Passing a
    /// snapshot with `resume.resume.offset == 0` and a fresh adapter's
    /// default state runs a full first pass that still produces a snapshot
    /// for the next resume — the same [`PinnedSource::open_resumed`] path
    /// handles an empty tail (see its offset-zero test) — so this one method
    /// covers both the first snapshot-producing pass and every later
    /// resumed pass, and `visit_claimed` needs no change to support resume.
    ///
    /// "Unsettled" rule: an adapter returns `resume: None` inside
    /// [`ResumedVisit`] when its end-of-stream state is not a safe resume
    /// point (a case a specific adapter's own doc comment must name — for
    /// example, a fork whose ownership is still undetermined at EOF). The
    /// default implementation here returns `Err`, so every adapter that
    /// does not override this method is simply unsupported for resume.
    ///
    /// [`PinnedSource::open_resumed`]: crate::analysis::source_validity::PinnedSource::open_resumed
    fn visit_claimed_resumed(
        &self,
        _input: &SessionInput,
        _claim: &SourceClaim,
        _resume: &StreamSnapshot,
        _cancel: &dyn Fn() -> bool,
        _sink: &mut dyn RecordSink,
    ) -> anyhow::Result<ResumedVisit> {
        anyhow::bail!("resume is unsupported for this adapter")
    }

    /// This adapter's own encoded, empty resume state: the form
    /// [`Self::visit_claimed_resumed`]'s `resume.adapter` field takes to
    /// start the very first resumable pass over a source with no stored
    /// snapshot yet. A caller pairs this with a [`StreamSnapshot`] whose
    /// [`crate::analysis::source_validity::ResumePoint::offset`] is zero
    /// and calls [`Self::visit_claimed_resumed`], which then reads the
    /// whole source from the start — the same result [`Self::visit_claimed`]
    /// would give — while still producing a real [`AdapterResume`] for the
    /// next pass to resume from.
    ///
    /// `None` when this adapter does not support resume, matching
    /// [`Self::visit_claimed_resumed`]'s own "unsupported" default.
    fn empty_resume_state(&self) -> Option<AdapterSnapshot> {
        None
    }
}
