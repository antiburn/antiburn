use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::analysis::initial_context::SourceOrigin;
use crate::analysis::interface::RelationProvenance;
use crate::analysis::{PartialReason, RawSource, VisitOutcome};

pub const EVIDENCE_STRING_CAP: usize = 256;
pub const MAX_EVIDENCE_EXAMPLES: usize = 8;
pub const MAX_TOOL_NAMES: usize = 128;
pub const MAX_CONTEXT_SOURCES: usize = 64;
pub const MAX_UNRECOGNIZED_TYPES: usize = 16;
pub const MAX_DIAGNOSTIC_FIELDS: usize = 16;
pub const MAX_MODELS: usize = 32;
pub const MAX_TIER_LABELS: usize = 16;
pub const MAX_SUBAGENT_CHILDREN: usize = 64;
pub const MAX_SUBAGENT_MODELS: usize = 32;
pub const MAX_MODEL_TRANSITIONS: usize = 64;
pub const MAX_COMPACTION_BOUNDARIES: usize = 64;
pub const MAX_QUOTA_INCIDENTS: usize = 64;
pub const MAX_PROVIDER_INCIDENTS: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum EvidenceValue<T> {
    Unsupported,
    Partial { observed: T, reason: CoverageReason },
    Complete(T),
}

/// The default state for evidence a source has not computed. Old
/// persisted evidence deserializes a missing `EvidenceValue` field into
/// this state through `#[serde(default)]`, without requiring `T: Default`.
impl<T> Default for EvidenceValue<T> {
    fn default() -> Self {
        Self::Unsupported
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CoverageReason {
    Oversized,
    MalformedRecord,
    IncompleteTail,
    Cancelled,
    ReadFailed,
    UnrecognizedRecordType,
    PinnedPrefix,
    CapExceeded,
    AttributionIncomplete,
    /// The source reports extra usage outside the retained request rows.
    UnallocatedUsage,
}

impl From<PartialReason> for CoverageReason {
    fn from(reason: PartialReason) -> Self {
        match reason {
            PartialReason::Oversized => Self::Oversized,
            PartialReason::MalformedRecord => Self::MalformedRecord,
            PartialReason::IncompleteTail => Self::IncompleteTail,
            PartialReason::Cancelled => Self::Cancelled,
            PartialReason::ReadFailed => Self::ReadFailed,
            PartialReason::UnrecognizedRecordType => Self::UnrecognizedRecordType,
            PartialReason::CapacityExceeded => Self::CapExceeded,
            PartialReason::AttributionIncomplete => Self::AttributionIncomplete,
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionTimeRange {
    pub first_ts_ms: i64,
    pub last_ts_ms: i64,
    pub timestamped_turns: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EligibilityEvidence {
    pub turns: u64,
    pub assistant_turns: u64,
    pub tool_turns: u64,
    pub depth_eligible_turns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextEvidence {
    pub max_request_context_tokens: u64,
    pub top_depth_examples: Vec<DepthExample>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DepthExample {
    pub ts_ms: i64,
    pub depth_tokens: u64,
    pub model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolClass {
    Mcp,
    Skill,
    Unclassified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolUse {
    pub calls: u64,
    pub class: ToolClass,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolEvidence {
    pub by_name: BTreeMap<String, ToolUse>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LoadedSource {
    pub description: Option<String>,
    #[serde(default)]
    pub configured: bool,
    #[serde(default)]
    pub available: bool,
    #[serde(default)]
    pub injected: bool,
    pub invoked: bool,
    #[serde(default)]
    pub token_count: Option<u64>,
    pub origin: EvidenceValue<SourceOrigin>,
}

/// One built-in tool definition's context cost, resolved for the session's
/// harness version and model.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolDefinition {
    pub tokens: u32,
    pub invoked: bool,
    pub deferred: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ContextSourceEvidence {
    pub skills: BTreeMap<String, LoadedSource>,
    pub mcp_servers: BTreeMap<String, LoadedSource>,
    #[serde(default)]
    pub skill_coverage: EvidenceValue<()>,
    #[serde(default)]
    pub mcp_coverage: EvidenceValue<()>,
    /// Keyed by each tool's display name (see
    /// `tool_catalog::CatalogTool::display_name`). `Complete` only when
    /// the session's harness version and model both resolve against the
    /// built-in tool catalogue.
    pub tool_definitions: EvidenceValue<BTreeMap<String, ToolDefinition>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTokens {
    pub input: u64,
    pub output: u64,
    pub cache_read: u64,
    pub cache_creation: u64,
    pub turns: u64,
    pub first_ts_ms: i64,
    pub last_ts_ms: i64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TurnCounts {
    pub main_loop: u64,
    pub delegated: u64,
}

/// The `speed` label Claude's transcript uses for its fast-mode
/// signal. `overuse_of_fast_mode` reads only this key from
/// `ModelEvidence::fast_modes`; every other observed label (for
/// example `"standard"`) never counts toward the finding.
pub const FAST_SPEED_KEY: &str = "fast";

/// Counts how many eligible turns carried one signal, and how many
/// of those turns observed a value for it. `present_turns <
/// eligible_turns` (including `0/0`) means the signal is missing,
/// not that the session used it zero times.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SignalCoverage {
    pub eligible_turns: u64,
    pub present_turns: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelControlObservation {
    pub provider: Option<String>,
    pub api: Option<String>,
    pub model: String,
    pub effort: Option<String>,
    pub speed: Option<String>,
    #[serde(default)]
    pub last_ts_ms: i64,
    pub turns: TurnCounts,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelEvidence {
    pub by_model: BTreeMap<String, ModelTokens>,
    pub unattributed_turns: u64,
    pub effort_tiers: BTreeMap<String, TurnCounts>,
    pub fast_modes: BTreeMap<String, TurnCounts>,
    #[serde(default)]
    pub effort_tiers_by_model: BTreeMap<String, BTreeMap<String, TurnCounts>>,
    #[serde(default)]
    pub fast_modes_by_model: BTreeMap<String, BTreeMap<String, TurnCounts>>,
    #[serde(default)]
    pub control_observations: Vec<ModelControlObservation>,
    pub service_tiers: EvidenceValue<()>,
    /// Reasoning-effort-tier coverage. Old persisted evidence has no
    /// field here, so it deserializes as `0/0`, which reads as missing.
    #[serde(default)]
    pub effort_signal: SignalCoverage,
    /// Fast-tier coverage. Old persisted evidence has no field here,
    /// so it deserializes as `0/0`, which reads as missing.
    #[serde(default)]
    pub speed_signal: SignalCoverage,
    /// The main-loop model with the most output tokens. Break ties by turn count, timestamp, then turn index.
    /// Older persisted evidence leaves this field unset.
    #[serde(default)]
    pub dominant_main_model: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RelationConfidence {
    Observed,
}

/// One exact configured agent and the route its child used.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentConfigBinding {
    pub agent_id: String,
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentChild {
    pub ordinal: u32,
    pub parent_model: Option<String>,
    /// The native call key includes a worker index for Pi parallel results.
    #[serde(default)]
    pub parent_call_id: Option<String>,
    /// These models belong to this native call, not merely to the session directory.
    #[serde(default)]
    pub observed_child_models: BTreeSet<String>,
    pub child_model: EvidenceValue<()>,
    pub confidence: RelationConfidence,
    pub provenance: RelationProvenance,
    #[serde(default)]
    pub config_binding: Option<SubagentConfigBinding>,
}

impl Serialize for SubagentChild {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        // Binary snapshots keep the optional slot. JSON keeps other agents unchanged.
        let include_binding = !serializer.is_human_readable() || self.config_binding.is_some();
        let mut state =
            serializer.serialize_struct("SubagentChild", 7 + usize::from(include_binding))?;
        state.serialize_field("ordinal", &self.ordinal)?;
        state.serialize_field("parentModel", &self.parent_model)?;
        state.serialize_field("parentCallId", &self.parent_call_id)?;
        state.serialize_field("observedChildModels", &self.observed_child_models)?;
        state.serialize_field("childModel", &self.child_model)?;
        state.serialize_field("confidence", &self.confidence)?;
        state.serialize_field("provenance", &self.provenance)?;
        if include_binding {
            state.serialize_field("configBinding", &self.config_binding)?;
        }
        state.end()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentExample {
    pub ts_ms: i64,
    pub parent_model: Option<String>,
}

// Postcard needs enum tags instead of the adjacently tagged JSON representation.
mod evidence_value_serde {
    use super::{CoverageReason, EvidenceValue};
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    #[serde(
        remote = "EvidenceValue",
        tag = "state",
        content = "value",
        rename_all = "snake_case"
    )]
    enum HumanReadable<T> {
        Unsupported,
        Partial { observed: T, reason: CoverageReason },
        Complete(T),
    }

    #[derive(Serialize, Deserialize)]
    #[serde(remote = "EvidenceValue")]
    enum Binary<T> {
        Unsupported,
        Partial { observed: T, reason: CoverageReason },
        Complete(T),
    }

    impl<T: Serialize> Serialize for EvidenceValue<T> {
        fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
            if serializer.is_human_readable() {
                HumanReadable::serialize(self, serializer)
            } else {
                Binary::serialize(self, serializer)
            }
        }
    }

    impl<'de, T: Deserialize<'de>> Deserialize<'de> for EvidenceValue<T> {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            if deserializer.is_human_readable() {
                HumanReadable::deserialize(deserializer)
            } else {
                Binary::deserialize(deserializer)
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SubagentEvidence {
    pub spawn_count: u64,
    pub delegated_turns: u64,
    #[serde(default)]
    pub delegated_models: BTreeSet<String>,
    pub children: Vec<SubagentChild>,
    pub examples: Vec<SubagentExample>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ModelTransition {
    pub ts_ms: i64,
    pub from_model: String,
    pub to_model: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChurnCounts {
    pub manual_compactions: u64,
}

/// Which vendor billing contract backs [`RepeatedContext::repeated_tokens`].
/// Anthropic (Claude, and Claude models run through OpenCode or Pi) bills
/// cache creation separately, so `cache_write_tokens` measures paid
/// repeated context. OpenAI (Codex) bills repeated input at full price
/// unless it lands in the automatic prompt cache, so uncached
/// `input_tokens` measures it instead.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RepeatedContextAccounting {
    CacheWrite,
    UncachedInput,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceFormat {
    ClaudeJsonl,
    CodexRolloutJsonl,
    OpenCodeJsonl,
    /// OpenCode's V1 `session` / `message` / `part` SQLite contract.
    /// The serialized name stays `open_code_sqlite_v2` for saved-state compatibility.
    #[serde(rename = "open_code_sqlite_v2")]
    OpenCodeSqliteV1,
    PiV3Jsonl,
    OmpV3Jsonl,
    CursorJsonl,
    CursorCliAgentJsonl,
    CursorCliStoreDb,
    CursorChatStoreDb,
    CursorIdeComposer,
    CursorLegacyChatJson,
    AntigravityJson,
    AntigravityBrainJsonl,
    AntigravityCascadeJson,
    AntigravityWorkspaceChatJson,
    AntigravitySqlite,
    CopilotCliJsonl,
    CopilotIdeChatJson,
    ClineSessionJson,
    ClineMessagesContractV1,
    KiroSessionJson,
    KiroChat,
    KiroCliV2Bundle,
    KiroCliV3Bundle,
    KiroChatSaveExport,
    AmpThreadJson,
    AmpFileChanges,
    WindsurfWorkspaceJson,
    WindsurfMirrorJson,
    WindsurfCascadeProtobuf,
    DevinLocalSqlite,
    #[default]
    Uncharacterized,
    /// OpenCode's V2 `session_v2` / `session_message` SQLite contract.
    #[serde(rename = "open_code_v2_sqlite")]
    OpenCodeSqliteV2,
    /// Bounded OpenCode V2 `SessionTransfer.Data` exported from an already-running service.
    #[serde(rename = "open_code_v2_session_export")]
    OpenCodeV2SessionExport,
    /// Kiro Crew writes one session `.jsonl` under `~/.kiro/crew/sessions/`.
    /// It starts with a `{"_type":"metadata",…}` header and then writes
    /// `{"role":…,"content":…}` message records. The source provides model
    /// identity but no typed tool identity or per-turn token usage.
    ///
    /// Keep this variant last so existing variants retain their index-based
    /// (postcard) encoding for persisted evidence.
    KiroCrewJsonl,
}

impl SourceFormat {
    /// Identify a supported JSONL format for an indexed native file. Callers
    /// must check the source kind and validate the file before reading it.
    pub fn indexed_jsonl(agent: &str, path: &std::path::Path) -> Option<Self> {
        if !path.is_absolute()
            || !path
                .extension()
                .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonl"))
        {
            return None;
        }
        match agent {
            "claude-code" => Some(Self::ClaudeJsonl),
            "codex" => Some(Self::CodexRolloutJsonl),
            "pi" => Some(Self::PiV3Jsonl),
            "cursor" => Some(Self::CursorCliAgentJsonl),
            _ => None,
        }
    }
}

/// Paid context beyond positive growth across compatible main-thread requests.
/// A partial result can exclude requests under other billing contracts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RepeatedContext {
    pub accounting: RepeatedContextAccounting,
    pub repeated_tokens: u64,
    pub pairs_considered: u64,
    pub pairs_skipped: u64,
    /// Sum the accounting's paid bucket across all eligible requests, including each segment's first request.
    /// Old persisted evidence uses zero until analysis refreshes it.
    #[serde(default)]
    pub paid_tokens: u64,
    /// Cache misses followed by recovered hits during continuous activity.
    #[serde(default)]
    pub transient_miss_episodes: u64,
    /// Recovered misses after a supported route-specific user idle interval.
    #[serde(default)]
    pub possible_rehydration_episodes: u64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CacheEvidence {
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub fresh_input_tokens: u64,
    pub model_transitions: Vec<ModelTransition>,
    pub longest_idle_gap_ms: i64,
    pub idle_gap_ms_total: i64,
    pub user_controlled_churn: ChurnCounts,
    pub previous_turn: EvidenceValue<()>,
    pub provider_eviction: EvidenceValue<()>,
    /// Old persisted evidence has no field here, so it deserializes as
    /// `Unsupported`.
    #[serde(default)]
    pub repeated_context: EvidenceValue<RepeatedContext>,
}

/// Names the limit family that a transcript-observed quota incident reports.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaLimitKind {
    RollingWindow,
    Weekly,
    ModelSpecific,
    WeightedUsage,
    RateLimit,
    /// A plan usage limit. The source does not name the limit's window.
    UsageLimit,
}

/// Distinguishes a hard limit hit from an advance warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaHitSeverity {
    Warning,
    HardHit,
}

/// Records how the parser knows about an incident.
/// Only direct transcript observation is a valid source.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QuotaConfidence {
    Observed,
}

/// A local wall-clock reset time that a source states in free text.
///
/// The engine records the stated time and its named zone. It does not
/// resolve them to an instant: a zone database is a large dependency and
/// this crate stays free of one. The application resolves the clock.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaResetClock {
    /// The hour of the day, 0 through 23.
    pub hour: u8,
    /// The minute of the hour, 0 through 59.
    pub minute: u8,
    /// The IANA zone name the text states, for example `Australia/Sydney`.
    pub zone: String,
}

/// One transcript-observed quota or rate-limit incident.
/// The session identity carries the provider attribution.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaIncident {
    pub ts_ms: i64,
    pub limit_kind: QuotaLimitKind,
    pub severity: QuotaHitSeverity,
    pub model: Option<String>,
    pub reset_ts_ms: Option<i64>,
    /// The local reset time the source states in free text, when it states
    /// one and gives no instant. Old persisted evidence has no field here,
    /// so it deserializes as `None`.
    #[serde(default)]
    pub reset_clock: Option<QuotaResetClock>,
    pub utilization_pct: Option<u8>,
    pub confidence: QuotaConfidence,
}

/// Transcript-attributable quota incidents for one session.
/// The parser bounds the collection and overflows to `Partial`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionQuotaEvidence {
    pub incidents: Vec<QuotaIncident>,
}

/// Names the provider-side failure class of a transcript-observed incident.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProviderIncidentKind {
    /// The provider refused the request because the model or server was at capacity.
    Capacity,
    /// The provider returned a server-side failure (HTTP 5xx or an equivalent code).
    ServerError,
    /// The client could not reach the provider or the response stream broke off.
    Connection,
}

/// One transcript-observed provider-side failure. The user's usage did not cause it.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProviderIncident {
    pub ts_ms: i64,
    pub kind: ProviderIncidentKind,
    pub model: Option<String>,
}

/// Transcript-attributable provider incidents for one session.
/// The parser bounds the collection and overflows to `Partial`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionProviderEvidence {
    pub incidents: Vec<ProviderIncident>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionBoundary {
    pub ts_ms: i64,
    pub trigger: Option<crate::analysis::model::CompactionTrigger>,
    pub pre_tokens: Option<u64>,
    pub post_tokens: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CompactionEvidence {
    pub boundaries: Vec<CompactionBoundary>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
#[serde(rename_all = "camelCase")]
pub struct SourceCapabilities {
    pub source_format: SourceFormat,
    pub request_context_tokens: bool,
    pub cache_write_tokens: bool,
    pub timestamps_and_order: bool,
    pub tool_invocations: bool,
    pub skill_inventory: bool,
    pub mcp_inventory: bool,
    pub tool_definitions: bool,
    pub model_identity: bool,
    pub token_classes: bool,
    pub reasoning_effort_tier: bool,
    pub fast_tier: bool,
    pub service_tier: bool,
    pub subagent_relationships: bool,
    pub subagent_models: bool,
    pub compaction_boundaries: bool,
    /// Every row's `thread_id` names the logical thread it belongs to.
    pub thread_identity: bool,
    /// Every counted row carries its own record id (`uuid`) and its parent
    /// link (`parent_uuid`) resolves to an id this source declared earlier.
    pub record_identity: bool,
    /// The reader proves record order within each thread through an append-only stream or a validated native snapshot.
    /// The previous counted record is the predecessor; no parent ID is required.
    #[serde(default)]
    pub linear_record_order: bool,
    pub quota_incidents: bool,
    #[serde(default)]
    pub provider_incidents: bool,
    pub harness_version: bool,
    pub repeated_context_accounting: Option<RepeatedContextAccounting>,
}

impl SourceCapabilities {
    /// `record_identity` is set: every record carries a `uuid`, and a
    /// non-root record's `parentUuid` (or its `logicalParentUuid` fallback
    /// at a compaction boundary) resolves to an id declared earlier in the
    /// same source.
    ///
    /// `tool_definitions` is set: the sink resolves the session's harness
    /// version and model against the embedded built-in tool catalogue.
    /// `context_sources.tool_definitions` still reports `Unsupported` when
    /// the catalogue cannot resolve either — this flag only says Claude
    /// carries the version and model signal the catalogue lookup needs.
    ///
    /// `quota_incidents` and `provider_incidents` are set: the reader maps
    /// an `isApiErrorMessage` assistant record's `apiErrorStatus` and
    /// `error` fields to a quota incident (`429` or `error: "rate_limit"`)
    /// or a provider incident (`529`, another `5xx` status, or
    /// `error: "server_error"` with no status). `ProviderIncidentKind::Connection`
    /// stays unset for Claude: its `error: "unknown"` label is too broad to
    /// claim a connection failure without reading the message text.
    ///
    /// A quota incident also reads the record's message text for the limit
    /// family and the stated reset clock. The reader keeps the two parsed
    /// values and drops the text. An unreadable text still yields the
    /// incident, because the status code alone proves the refusal.
    pub fn claude() -> Self {
        Self {
            source_format: SourceFormat::ClaudeJsonl,
            request_context_tokens: true,
            cache_write_tokens: true,
            timestamps_and_order: true,
            tool_invocations: true,
            skill_inventory: true,
            mcp_inventory: true,
            tool_definitions: true,
            model_identity: true,
            token_classes: true,
            reasoning_effort_tier: true,
            fast_tier: true,
            service_tier: false,
            subagent_relationships: true,
            subagent_models: true,
            compaction_boundaries: true,
            thread_identity: true,
            record_identity: true,
            linear_record_order: false,
            quota_incidents: true,
            provider_incidents: true,
            harness_version: false,
            repeated_context_accounting: Some(RepeatedContextAccounting::CacheWrite),
        }
    }

    /// `fast_tier` is set: the reader normalizes each thread's
    /// `thread_settings_applied.service_tier` into the same `fast`/`standard`
    /// speed vocabulary Claude reports, so the fast-mode detector and the
    /// report's `FAST_OR_SERVICE_TIER` clause read it the same way. The
    /// separate `service_tier` flag stays `false` and `models.service_tiers`
    /// stays `EvidenceValue::Unsupported` — this source never populates that
    /// distinct, unread field.
    ///
    /// `subagent_relationships` and `subagent_models` are set. The reader
    /// emits `SubagentSpawn` for each owned `spawn_agent` call. Discovery
    /// relates the spawned child rollout to its parent, the same way it
    /// relates a Claude sidechain. The child's `turn_context.model` reaches
    /// `subagents.delegated_models` through the child's `Delegated`-scope
    /// rows. This adds `OverpoweredSubagents` and `OveruseOfFastMode` to
    /// the assessed detector set for this source.
    ///
    /// `thread_identity` is set: one rollout is one thread, and a
    /// discovered child rollout streams with `Delegated` scope, so a
    /// child thread never merges into the parent's main-scope facts.
    /// `record_identity` stays unset: Codex records carry no per-record
    /// id, so the id-based `previous_turn` route never applies.
    ///
    /// `linear_record_order` is set: a Codex rollout is one append-only
    /// file that holds exactly one thread, so a counted turn's predecessor
    /// is always the counted record immediately before it in the file.
    /// This lets `previous_turn` attest linkage structurally, from order
    /// alone, in place of the id-based route.
    ///
    /// `cache_write_tokens` is set: the reader reads a session's
    /// `cache_write_input_tokens` alias key when present. This flag
    /// trusts only the reported token count. `evidence_sink` still pins
    /// Codex to uncached-input accounting for repeated context, as its
    /// source capability contract documents.
    ///
    /// `quota_incidents` is set: the reader maps a `task_complete` event's
    /// non-null `error` object to a quota incident for the two reviewed
    /// user-allocation `codex_error_info` codes, `rate_limit_exceeded` and
    /// `usage_limit_exceeded`. `provider_incidents` is set: the same event
    /// maps its `server_overloaded` code to a provider incident instead,
    /// since a provider outage is not caused by the user's own usage.
    pub fn codex() -> Self {
        Self {
            source_format: SourceFormat::CodexRolloutJsonl,
            request_context_tokens: true,
            cache_write_tokens: true,
            timestamps_and_order: true,
            tool_invocations: true,
            skill_inventory: false,
            mcp_inventory: false,
            tool_definitions: true,
            model_identity: true,
            token_classes: true,
            reasoning_effort_tier: true,
            fast_tier: true,
            service_tier: false,
            subagent_relationships: true,
            subagent_models: true,
            compaction_boundaries: true,
            thread_identity: true,
            record_identity: false,
            linear_record_order: true,
            quota_incidents: true,
            provider_incidents: true,
            harness_version: true,
            repeated_context_accounting: Some(RepeatedContextAccounting::UncachedInput),
        }
    }

    /// OpenCode messages report prompt, output, reasoning, and both cache classes.
    /// Message and part timestamps provide deterministic order within one database snapshot.
    /// Tool and patch parts identify invocations but do not provide a tool catalog.
    /// `modelID` identifies the model. The raw `variant` has no reviewed effort mapping.
    /// Compaction parts identify boundaries, but OpenCode provides no quota contract.
    ///
    /// `subagent_relationships`, `subagent_models`, and `thread_identity` are
    /// set. A descendant session's `parent_id` row is the relationship; the
    /// adapter emits `SubagentSpawn` the first time a descendant session's
    /// messages stream. The descendant's own `modelID` reaches
    /// `subagents.delegated_models` through its `Delegated`-scope rows. The
    /// session id is the thread: every row's `thread_id` is its own session,
    /// so a child model switch or idle gap never reads as parent
    /// reprocessing. A fork (null `parent_id`) is a separate root and never
    /// enters this relationship.
    ///
    /// The reader validates snapshot order by creation time and message ID within each session.
    /// `parentID` identifies the user being answered, not the previous message.
    pub fn opencode() -> Self {
        Self {
            source_format: SourceFormat::OpenCodeJsonl,
            request_context_tokens: true,
            cache_write_tokens: true,
            timestamps_and_order: true,
            tool_invocations: true,
            skill_inventory: false,
            mcp_inventory: false,
            tool_definitions: false,
            model_identity: true,
            token_classes: true,
            reasoning_effort_tier: false,
            fast_tier: false,
            service_tier: false,
            subagent_relationships: true,
            subagent_models: true,
            compaction_boundaries: true,
            thread_identity: true,
            record_identity: false,
            linear_record_order: true,
            quota_incidents: false,
            provider_incidents: false,
            harness_version: false,
            repeated_context_accounting: None,
        }
    }

    /// The pinned V2 snapshot validates native sequence order per session.
    /// Selected skill documents prove use, not a complete historical inventory.
    /// A recorded response tier can prove speed. Variants do not prove effort.
    pub fn opencode_v2() -> Self {
        Self {
            source_format: SourceFormat::OpenCodeSqliteV2,
            fast_tier: true,
            ..Self::opencode()
        }
    }

    /// Pi reports request occupancy from its three disjoint input classes.
    /// Cache-write support states that the format can carry that bucket.
    /// Top-level timestamps provide ordering for every semantic row.
    /// Content blocks provide tool invocations but no tool catalog or MCP source.
    /// Assistant rows provide model identity and four token classes.
    /// Thinking-level rows provide reasoning effort but no speed or service tier.
    /// Pi files provide no safe subagent relationship or child-model contract.
    /// Compaction rows provide boundaries and pre-compaction token counts.
    /// The reader ingests no quota incident or harness-version record.
    ///
    /// `thread_identity` is set. Every entry after the session header carries
    /// its own `id`, and names the entry it continues from in `parentId`
    /// (`null` for the one root). The chain covers message and non-message
    /// rows alike, so a Pi file — one root, no in-file branching — is one
    /// thread. A fork file copies its parent's entries verbatim, with the
    /// same ids, then continues with its own; the reader still resolves the
    /// copied rows into the chain (so the first owned row's `parentId`
    /// finds a seen id) even though it keeps dropping their events.
    ///
    /// `record_identity` is set for the same chain: every counted row
    /// carries its own `id`, and its `parentId` resolves to an id declared
    /// earlier in the same source.
    pub fn pi() -> Self {
        Self {
            source_format: SourceFormat::PiV3Jsonl,
            request_context_tokens: true,
            cache_write_tokens: true,
            timestamps_and_order: true,
            tool_invocations: true,
            skill_inventory: false,
            mcp_inventory: false,
            tool_definitions: false,
            model_identity: true,
            token_classes: true,
            reasoning_effort_tier: true,
            fast_tier: false,
            service_tier: false,
            subagent_relationships: false,
            subagent_models: false,
            compaction_boundaries: true,
            thread_identity: true,
            record_identity: true,
            linear_record_order: false,
            quota_incidents: false,
            provider_incidents: false,
            harness_version: false,
            repeated_context_accounting: None,
        }
    }

    /// Oh My Pi v3 JSONL after the title slot. Model, thinking, usage, and
    /// compaction facts match the Pi core. OMP subagents run in sibling
    /// files this reader does not open, so no subagent fact is observed.
    pub fn omp() -> Self {
        Self {
            source_format: SourceFormat::OmpV3Jsonl,
            request_context_tokens: true,
            cache_write_tokens: true,
            timestamps_and_order: true,
            tool_invocations: true,
            skill_inventory: false,
            mcp_inventory: false,
            tool_definitions: false,
            model_identity: true,
            token_classes: true,
            reasoning_effort_tier: true,
            fast_tier: false,
            service_tier: false,
            subagent_relationships: false,
            subagent_models: false,
            compaction_boundaries: true,
            thread_identity: true,
            record_identity: true,
            linear_record_order: false,
            quota_incidents: false,
            provider_incidents: false,
            harness_version: false,
            repeated_context_accounting: None,
        }
    }

    /// Copilot CLI v1 events preserve request order, model identity, token
    /// classes, and validated child-session relationships. They do not carry
    /// historical resource inventories or effort/speed controls.
    pub fn copilot() -> Self {
        Self {
            source_format: SourceFormat::CopilotCliJsonl,
            timestamps_and_order: true,
            tool_invocations: true,
            model_identity: true,
            token_classes: true,
            subagent_relationships: true,
            subagent_models: true,
            thread_identity: true,
            ..Self::default()
        }
    }

    /// Cursor's shared JSON record shape (`RecordShape::Cursor`) never reads
    /// `message.usage`, an effort field, or a top-level thread-identity pair
    /// (`uuid`/`parentUuid`), so this profile carries no token-class, cache,
    /// reasoning-tier, or thread/record identity claim.
    ///
    /// `timestamps_and_order` is set: every record shape reads a top-level
    /// `timestamp`. `model_identity` is set: the model comes from
    /// `message.model` or a top-level `model` key, tried in that order.
    ///
    /// `tool_invocations` is set: `message.content`/top-level content blocks
    /// and a top-level `tool_calls[]` array both feed the shared content and
    /// tool-call parsing. `tool_definitions` stays unset — neither shape
    /// carries a tool catalog.
    ///
    /// The reader emits no `SubagentSpawn`, `ThreadLink`, or `ContextSource`
    /// observation (those come from `evidence_observations`, which only the
    /// Claude reader calls), so `subagent_relationships`, `subagent_models`,
    /// and resource inventory support stay unset. Cursor writes no compaction,
    /// quota, or harness-version record either.
    pub fn cursor() -> Self {
        Self {
            source_format: SourceFormat::CursorJsonl,
            request_context_tokens: false,
            cache_write_tokens: false,
            timestamps_and_order: true,
            tool_invocations: true,
            skill_inventory: false,
            mcp_inventory: false,
            tool_definitions: false,
            model_identity: true,
            token_classes: false,
            reasoning_effort_tier: false,
            fast_tier: false,
            service_tier: false,
            subagent_relationships: false,
            subagent_models: false,
            compaction_boundaries: false,
            thread_identity: false,
            record_identity: false,
            linear_record_order: false,
            quota_incidents: false,
            provider_incidents: false,
            harness_version: false,
            repeated_context_accounting: None,
        }
    }

    /// Antigravity steps can carry a direct `usage` object and direct `model`
    /// field. This supports request-context depth and model identity. No
    /// characterized file fixture proves cache-write buckets, so cache
    /// capabilities stay unset. Database callers can enable that capability.
    ///
    /// `timestamps_and_order` is set: the step timestamp locations
    /// (`created_at`/`timestamp`/`createdAt`, plus the API-cascade
    /// `metadata.createdAt`/`metadata.startedAt` fallback) are confirmed
    /// against real captures, not guessed.
    ///
    /// `tool_invocations` is set: the reader reads a step's `tool_calls[]`
    /// array by name, a documented, load-bearing shape (`PLANNER_RESPONSE`
    /// steps carry it), plus a same-step fallback for a tool-role step that
    /// names its tool inline. `tool_definitions` stays unset — neither path
    /// carries a tool catalog.
    ///
    /// Every other field stays unset. The reader emits no thread identity,
    /// subagent, compaction, quota, or harness-version signal.
    pub fn antigravity() -> Self {
        Self {
            source_format: SourceFormat::AntigravityJson,
            request_context_tokens: true,
            cache_write_tokens: false,
            timestamps_and_order: true,
            tool_invocations: true,
            skill_inventory: false,
            mcp_inventory: false,
            tool_definitions: false,
            model_identity: true,
            token_classes: false,
            reasoning_effort_tier: false,
            fast_tier: false,
            service_tier: false,
            subagent_relationships: false,
            subagent_models: false,
            compaction_boundaries: false,
            thread_identity: false,
            record_identity: false,
            linear_record_order: false,
            quota_incidents: false,
            provider_incidents: false,
            harness_version: false,
            repeated_context_accounting: None,
        }
    }

    /// Cline v1 bundles retain terminal assistant usage, model identity, tool
    /// names, and direct database child rows. They do not prove request depth,
    /// inventories, effort, speed, or cache accounting.
    pub fn cline_messages_contract_v1() -> Self {
        Self {
            source_format: SourceFormat::ClineMessagesContractV1,
            timestamps_and_order: true,
            tool_invocations: true,
            model_identity: true,
            token_classes: true,
            subagent_relationships: true,
            subagent_models: true,
            ..Self::generic()
        }
    }

    /// The generic JSONL fallback's profile: every field unset.
    ///
    /// An unknown vendor's transcript proves no vendor-specific contract —
    /// the same reasoning `GenericJsonlSessionReader::normalize` already applies to
    /// `cache_write_tokens_available` (see `vendors/generic_jsonl.rs`). This
    /// reader cannot vouch for any evidence contract, so every detector that
    /// needs one reads this source as unsupported rather than guessing.
    pub fn generic() -> Self {
        Self {
            source_format: SourceFormat::Uncharacterized,
            request_context_tokens: false,
            cache_write_tokens: false,
            timestamps_and_order: false,
            tool_invocations: false,
            skill_inventory: false,
            mcp_inventory: false,
            tool_definitions: false,
            model_identity: false,
            token_classes: false,
            reasoning_effort_tier: false,
            fast_tier: false,
            service_tier: false,
            subagent_relationships: false,
            subagent_models: false,
            compaction_boundaries: false,
            thread_identity: false,
            record_identity: false,
            linear_record_order: false,
            quota_incidents: false,
            provider_incidents: false,
            harness_version: false,
            repeated_context_accounting: None,
        }
    }

    pub fn uncharacterized(source_format: SourceFormat) -> Self {
        Self {
            source_format,
            ..Self::generic()
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EvidenceCoverage {
    Complete,
    Partial(CoverageReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Jsonl,
    File,
    Sqlite,
}

impl From<&RawSource> for SourceKind {
    fn from(source: &RawSource) -> Self {
        match source {
            RawSource::Jsonl(_) => Self::Jsonl,
            RawSource::File(_) => Self::File,
            RawSource::Sqlite(_) => Self::Sqlite,
            RawSource::ClineBundle { .. } => Self::Sqlite,
            RawSource::KiroCliV2Bundle { .. } => Self::Jsonl,
            RawSource::KiroCliV3Bundle { .. } => Self::Jsonl,
            RawSource::CopilotCliBundle { .. } => Self::Sqlite,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OrderingObservation {
    Monotonic,
    OutOfOrder,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceAcceptance {
    NotObserved,
    Unvalidated,
    AcceptedFull,
    AcceptedPrefix { boundary: u64 },
    SourceChanged,
}

impl From<VisitOutcome> for SourceAcceptance {
    fn from(outcome: VisitOutcome) -> Self {
        match outcome {
            VisitOutcome::Unvalidated => Self::Unvalidated,
            VisitOutcome::AcceptedFull => Self::AcceptedFull,
            VisitOutcome::AcceptedPrefix { boundary } => Self::AcceptedPrefix { boundary },
            VisitOutcome::SourceChanged(_) => Self::SourceChanged,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionProvenance {
    pub parser_revision: i64,
    pub analyzer_revision: i64,
    pub evidence_schema_revision: i64,
    pub source_kind: SourceKind,
    pub source_acceptance: SourceAcceptance,
    pub ordering: OrderingObservation,
    pub harness_version: EvidenceValue<()>,
}

/// Bounded diagnostics for observed records, including inert unknown records that keep coverage complete.
///
/// `records_observed` counts metrics events, unusable records, and observed inert unknowns.
/// It excludes known eventless records when their parser-readable shapes are inert.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ParseDiagnostics {
    pub records_observed: u64,
    pub records_unusable: u64,
    pub records_unrecognized_inert: u64,
    pub unusable_reasons: BTreeMap<CoverageReason, u64>,
    pub unrecognized_types: BTreeSet<String>,
    pub truncated_strings: BTreeSet<String>,
    pub capped_collections: BTreeSet<String>,
    /// Discovered child transcripts, whether or not they streamed. Set by
    /// [`super::evidence_sink::SessionEvidenceAccumulator::observe_child_unreadable`]
    /// and
    /// [`super::evidence_sink::SessionEvidenceAccumulator::observe_child_coverage`].
    #[serde(default)]
    pub children_discovered: u64,
    /// Discovered child transcripts that could not be read.
    #[serde(default)]
    pub children_unreadable: u64,
    /// Turn identities (`uuid`) the row store observed under more than one
    /// `source_key` in this session. Copied from [`super::evidence_query::TurnFacts`].
    #[serde(default)]
    pub duplicate_turn_identities: u64,
    /// Records skipped because their `uuid` already appeared earlier in
    /// the same stream (an in-file resume replay). Diagnostic only: it
    /// does not degrade any evidence group or change eligibility.
    #[serde(default)]
    pub records_replayed: u64,
    /// The aggregate includes input or output with no retained request.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unallocated_usage: bool,
}

impl Serialize for ParseDiagnostics {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;

        // Postcard reads fields by position. Only JSON can omit a false flag.
        let include_usage = !serializer.is_human_readable() || self.unallocated_usage;
        let mut state =
            serializer.serialize_struct("ParseDiagnostics", 11 + usize::from(include_usage))?;
        state.serialize_field("recordsObserved", &self.records_observed)?;
        state.serialize_field("recordsUnusable", &self.records_unusable)?;
        state.serialize_field("recordsUnrecognizedInert", &self.records_unrecognized_inert)?;
        state.serialize_field("unusableReasons", &self.unusable_reasons)?;
        state.serialize_field("unrecognizedTypes", &self.unrecognized_types)?;
        state.serialize_field("truncatedStrings", &self.truncated_strings)?;
        state.serialize_field("cappedCollections", &self.capped_collections)?;
        state.serialize_field("childrenDiscovered", &self.children_discovered)?;
        state.serialize_field("childrenUnreadable", &self.children_unreadable)?;
        state.serialize_field("duplicateTurnIdentities", &self.duplicate_turn_identities)?;
        state.serialize_field("recordsReplayed", &self.records_replayed)?;
        if include_usage {
            state.serialize_field("unallocatedUsage", &self.unallocated_usage)?;
        }
        state.end()
    }
}

impl ParseDiagnostics {
    pub(crate) fn new() -> Self {
        Self::default()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEvidenceIdentity {
    pub agent: String,
    pub session_id: String,
}

impl SessionEvidenceIdentity {
    pub(crate) fn new(agent: &str, session_id: &str, diagnostics: &mut ParseDiagnostics) -> Self {
        Self {
            agent: cap_string("identity.agent", agent, diagnostics),
            session_id: cap_string("identity.session_id", session_id, diagnostics),
        }
    }
}

pub(crate) fn cap_string(
    field: &'static str,
    value: &str,
    diagnostics: &mut ParseDiagnostics,
) -> String {
    let mut end = value.len().min(EVIDENCE_STRING_CAP);
    while !value.is_char_boundary(end) {
        end -= 1;
    }
    if end < value.len() && insert_diagnostic_field(&mut diagnostics.truncated_strings, field) {
        record_diagnostic_set_cap(diagnostics, "diagnostics.truncated_strings");
    }
    value[..end].to_owned()
}

/// `field` need not be `'static`: a caller that merges an already-owned
/// field name (for example one read back out of another session's
/// diagnostics) can pass a borrowed `&str` too.
pub(crate) fn insert_diagnostic_field(set: &mut BTreeSet<String>, field: &str) -> bool {
    if set.contains(field) {
        return false;
    }
    if set.len() == MAX_DIAGNOSTIC_FIELDS {
        return true;
    }
    set.insert(field.to_owned());
    false
}

pub(crate) fn record_diagnostic_set_cap(diagnostics: &mut ParseDiagnostics, field: &'static str) {
    if diagnostics.capped_collections.contains(field) {
        return;
    }
    if diagnostics.capped_collections.len() == MAX_DIAGNOSTIC_FIELDS {
        diagnostics.capped_collections.pop_last();
        diagnostics
            .capped_collections
            .insert("diagnostics.capped_collections".to_owned());
        if field == "diagnostics.capped_collections" {
            return;
        }
        if diagnostics.capped_collections.len() == MAX_DIAGNOSTIC_FIELDS {
            diagnostics.capped_collections.pop_last();
        }
    }
    diagnostics.capped_collections.insert(field.to_owned());
}

/// Contains the source facts that an accumulator needs at construction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceSource {
    pub agent: String,
    pub session_id: String,
    pub kind: SourceKind,
    pub capabilities: SourceCapabilities,
}

/// The bounded, per-session residual [`super::evidence_sink::
/// SessionEvidenceAccumulator`] observed directly from records that never
/// become [`super::rows::TurnRow`]s — an `Observation`, an `Unusable`
/// record, or the end-of-stream [`super::interface::SessionSummary`].
///
/// [`super::evidence_replay::evidence_from_facts`] combines this with the
/// row-derived [`super::evidence_query::TurnFacts`] to rebuild
/// [`SessionEvidence`] without opening the transcript again. Every field
/// here mirrors an accumulator field one for one; `coverage_record` on the
/// accumulator builds this, and building [`SessionEvidence`] needs nothing
/// else the accumulator held — the two transient fields the accumulator
/// keeps only to compute `ordering` and `thread_parent_unresolved` live
/// (`last_ts_ms`, `seen_thread_uuids`) are not carried, since only their
/// already-folded results are.
///
/// Bounded the same way [`super::evidence_sink::SessionEvidenceAccumulator::
/// retained_bytes`] bounds the accumulator: every collection here is one
/// the accumulator already caps (`tools`, `skills`, `mcp_servers`,
/// `subagent_children`, `subagent_examples`, and `diagnostics`'s own
/// capped sets), so this record's serialized size is bounded the same way.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionCoverageRecord {
    pub coverage_schema_revision: i64,
    pub identity: SessionEvidenceIdentity,
    pub capabilities: SourceCapabilities,
    pub source_kind: SourceKind,
    pub source_acceptance: SourceAcceptance,
    pub ordering: OrderingObservation,
    pub diagnostics: ParseDiagnostics,
    pub record_loss_reason: Option<CoverageReason>,
    pub session_cap_exceeded: bool,
    pub tools: BTreeMap<String, ToolUse>,
    pub invoked_skills: BTreeSet<String>,
    pub tools_cap_exceeded: bool,
    pub skills: BTreeMap<String, LoadedSource>,
    pub mcp_servers: BTreeMap<String, LoadedSource>,
    pub context_sources_cap_exceeded: bool,
    #[serde(default)]
    pub model_control_observations: Vec<ModelControlObservation>,
    pub subagent_spawn_count: u64,
    pub subagent_children: Vec<SubagentChild>,
    /// Owned Codex spawn results as call and thread IDs, bounded by `MAX_SUBAGENT_CHILDREN`.
    #[serde(default)]
    pub(crate) codex_spawn_ends: Vec<(String, String)>,
    #[serde(default)]
    pub(crate) codex_thread_identity: bool,
    #[serde(default)]
    pub(crate) codex_owned_child: bool,
    #[serde(default)]
    pub(crate) codex_join_unavailable: bool,
    pub subagent_examples: Vec<SubagentExample>,
    pub subagents_cap_exceeded: bool,
    #[serde(default)]
    pub subagent_linkage_incomplete: bool,
    /// A `ThreadLink` observation's `parent_uuid` named an identity this
    /// source never declared. Distinct from [`super::evidence_query::
    /// TurnFacts::thread_identity_missing`]: that flags a counted turn with
    /// no `uuid` at all; this flags a `uuid` that does not resolve.
    pub thread_parent_unresolved: bool,
    /// The harness's own version, first-seen. Old persisted evidence has
    /// no field here, so it deserializes as `None`.
    #[serde(default)]
    pub harness_version: Option<String>,
    /// Tool names the harness has deferred at least once this session.
    /// Old persisted evidence has no field here, so it deserializes as
    /// empty.
    #[serde(default)]
    pub deferred_tools: BTreeSet<String>,
    pub summary_observed: bool,
    pub child_loss_reason: Option<CoverageReason>,
    /// Transcript-observed quota incidents. Old persisted evidence has no
    /// field here, so it deserializes as empty.
    #[serde(default)]
    pub quota_incidents: Vec<QuotaIncident>,
    /// True when a bounded pass dropped an incident past
    /// [`MAX_QUOTA_INCIDENTS`]. Old persisted evidence has no field here,
    /// so it deserializes as `false`.
    #[serde(default)]
    pub quota_incidents_capped: bool,
    /// Transcript-observed provider incidents. Old persisted evidence has
    /// no field here, so it deserializes as empty.
    #[serde(default)]
    pub provider_incidents: Vec<ProviderIncident>,
    /// True when a bounded pass dropped an incident past
    /// [`MAX_PROVIDER_INCIDENTS`]. Old persisted evidence has no field
    /// here, so it deserializes as `false`.
    #[serde(default)]
    pub provider_incidents_capped: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionEvidence {
    pub schema_revision: i64,
    pub identity: SessionEvidenceIdentity,
    pub context: EvidenceValue<ContextEvidence>,
    pub capabilities: SourceCapabilities,
    pub coverage: EvidenceCoverage,
    pub provenance: SessionProvenance,
    pub diagnostics: ParseDiagnostics,
    pub time_range: EvidenceValue<SessionTimeRange>,
    pub eligibility: EvidenceValue<EligibilityEvidence>,
    pub tools: EvidenceValue<ToolEvidence>,
    pub context_sources: EvidenceValue<ContextSourceEvidence>,
    pub models: EvidenceValue<ModelEvidence>,
    pub subagents: EvidenceValue<SubagentEvidence>,
    pub cache: EvidenceValue<CacheEvidence>,
    pub compactions: EvidenceValue<CompactionEvidence>,
    pub quota_incidents: EvidenceValue<SessionQuotaEvidence>,
    pub provider_incidents: EvidenceValue<SessionProviderEvidence>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::SourceFormat;
    use serde_json::json;

    #[test]
    fn opencode_sqlite_source_names_preserve_v1_storage_and_binary_identity() {
        assert_eq!(
            serde_json::to_value(SourceFormat::OpenCodeSqliteV1).unwrap(),
            json!("open_code_sqlite_v2")
        );
        assert_eq!(
            serde_json::from_value::<SourceFormat>(json!("open_code_sqlite_v2")).unwrap(),
            SourceFormat::OpenCodeSqliteV1
        );
        assert_eq!(
            serde_json::to_value(SourceFormat::OpenCodeSqliteV2).unwrap(),
            json!("open_code_v2_sqlite")
        );
        assert_eq!(
            serde_json::from_value::<SourceFormat>(json!("open_code_v2_sqlite")).unwrap(),
            SourceFormat::OpenCodeSqliteV2
        );
        assert_eq!(
            serde_json::to_value(SourceFormat::OpenCodeV2SessionExport).unwrap(),
            json!("open_code_v2_session_export")
        );

        assert_eq!(
            postcard::to_allocvec(&SourceFormat::OpenCodeSqliteV1).unwrap(),
            [3]
        );
        assert_eq!(
            postcard::to_allocvec(&SourceFormat::Uncharacterized).unwrap(),
            [32]
        );
        assert_eq!(
            postcard::to_allocvec(&SourceFormat::OpenCodeSqliteV2).unwrap(),
            [33]
        );
        assert_eq!(
            postcard::to_allocvec(&SourceFormat::OpenCodeV2SessionExport).unwrap(),
            [34]
        );
    }

    use crate::analysis::SessionEvidenceAccumulator;
    use crate::analysis::evidence_query::TurnFacts;
    use crate::analysis::{EVIDENCE_SCHEMA_REVISION, PARSER_REVISION};

    fn empty_evidence(session_id: &str) -> SessionEvidence {
        SessionEvidenceAccumulator::new(EvidenceSource {
            agent: "claude".to_owned(),
            session_id: session_id.to_owned(),
            kind: SourceKind::File,
            capabilities: SourceCapabilities::claude(),
        })
        .evidence(&TurnFacts::default())
    }

    fn expected_empty_evidence(
        session_id: String,
        coverage: serde_json::Value,
        truncated_strings: serde_json::Value,
    ) -> serde_json::Value {
        json!({
            "schemaRevision": EVIDENCE_SCHEMA_REVISION,
            "identity": {"agent": "claude", "sessionId": session_id},
            "context": {"state": "complete", "value": {"maxRequestContextTokens": 0, "topDepthExamples": []}},
            "capabilities": {
                "sourceFormat": "claude_jsonl",
                "requestContextTokens": true,
                "cacheWriteTokens": true,
                "timestampsAndOrder": true,
                "toolInvocations": true,
                "skillInventory": true,
                "mcpInventory": true,
                "toolDefinitions": true,
                "modelIdentity": true,
                "tokenClasses": true,
                "reasoningEffortTier": true,
                "fastTier": true,
                "serviceTier": false,
                "subagentRelationships": true,
                "subagentModels": true,
                "compactionBoundaries": true,
                "threadIdentity": true,
                "recordIdentity": true,
                "linearRecordOrder": false,
                "quotaIncidents": true,
                "providerIncidents": true,
                "harnessVersion": false,
                "repeatedContextAccounting": "cache_write"
            },
            "coverage": coverage,
            "provenance": {
                "parserRevision": PARSER_REVISION,
                "analyzerRevision": 26,
                "evidenceSchemaRevision": EVIDENCE_SCHEMA_REVISION,
                "sourceKind": "file",
                "sourceAcceptance": "not_observed",
                "ordering": "monotonic",
                "harnessVersion": {"state": "unsupported"}
            },
            "diagnostics": {
                "recordsObserved": 0,
                "recordsUnusable": 0,
                "recordsUnrecognizedInert": 0,
                "unusableReasons": {},
                "unrecognizedTypes": [],
                "truncatedStrings": truncated_strings,
                "cappedCollections": [],
                "childrenDiscovered": 0,
                "childrenUnreadable": 0,
                "duplicateTurnIdentities": 0,
                "recordsReplayed": 0
            },
            "timeRange": {"state": "complete", "value": {"firstTsMs": 0, "lastTsMs": 0, "timestampedTurns": 0}},
            "eligibility": {"state": "complete", "value": {"turns": 0, "assistantTurns": 0, "toolTurns": 0, "depthEligibleTurns": 0}},
            "tools": {"state": "complete", "value": {"byName": {}}},
            "contextSources": {"state": "complete", "value": {"skills": {}, "mcpServers": {}, "skillCoverage": {"state": "unsupported"}, "mcpCoverage": {"state": "unsupported"}, "toolDefinitions": {"state": "unsupported"}}},
            "models": {"state": "complete", "value": {"byModel": {}, "controlObservations": [], "unattributedTurns": 0, "effortTiers": {}, "fastModes": {}, "effortTiersByModel": {}, "fastModesByModel": {}, "serviceTiers": {"state": "unsupported"}, "effortSignal": {"eligibleTurns": 0, "presentTurns": 0}, "speedSignal": {"eligibleTurns": 0, "presentTurns": 0}, "dominantMainModel": null}},
            "subagents": {"state": "complete", "value": {"spawnCount": 0, "delegatedTurns": 0, "delegatedModels": [], "children": [], "examples": []}},
            "cache": {"state": "complete", "value": {"cacheReadTokens": 0, "cacheCreationTokens": 0, "freshInputTokens": 0, "modelTransitions": [], "longestIdleGapMs": 0, "idleGapMsTotal": 0, "userControlledChurn": {"manualCompactions": 0}, "previousTurn": {"state": "complete", "value": null}, "providerEviction": {"state": "unsupported"}, "repeatedContext": {"state": "complete", "value": {"accounting": "cache_write", "repeatedTokens": 0, "pairsConsidered": 0, "pairsSkipped": 0, "paidTokens": 0, "transientMissEpisodes": 0, "possibleRehydrationEpisodes": 0}}}},
            "compactions": {"state": "complete", "value": {"boundaries": []}},
            "quotaIncidents": {"state": "complete", "value": {"incidents": []}},
            "providerIncidents": {"state": "complete", "value": {"incidents": []}}
        })
    }

    #[test]
    fn complete_session_evidence_serializes_to_the_exact_object() {
        assert_eq!(
            serde_json::to_value(empty_evidence("s1")).unwrap(),
            expected_empty_evidence("s1".to_owned(), json!("complete"), json!([]))
        );
    }

    #[test]
    fn partial_session_evidence_serializes_to_the_exact_object() {
        let long_id = "s".repeat(EVIDENCE_STRING_CAP + 1);
        assert_eq!(
            serde_json::to_value(empty_evidence(&long_id)).unwrap(),
            expected_empty_evidence(
                "s".repeat(EVIDENCE_STRING_CAP),
                json!({"partial": "cap_exceeded"}),
                json!(["identity.session_id"]),
            )
        );
    }

    #[test]
    fn subagent_evidence_defaults_delegated_models_for_older_rows() {
        let evidence: SubagentEvidence = serde_json::from_value(json!({
            "spawnCount": 0,
            "delegatedTurns": 0,
            "children": [],
            "examples": []
        }))
        .unwrap();

        assert!(evidence.delegated_models.is_empty());
    }

    #[test]
    fn evidence_value_serde_shape_is_adjacently_tagged() {
        let complete = EvidenceValue::Complete(ContextEvidence {
            max_request_context_tokens: 7,
            top_depth_examples: Vec::new(),
        });
        let partial = EvidenceValue::Partial {
            observed: ContextEvidence {
                max_request_context_tokens: 7,
                top_depth_examples: Vec::new(),
            },
            reason: CoverageReason::MalformedRecord,
        };
        let unsupported: EvidenceValue<ContextEvidence> = EvidenceValue::Unsupported;

        assert_eq!(
            serde_json::to_value(complete).unwrap(),
            json!({"state": "complete", "value": {"maxRequestContextTokens": 7, "topDepthExamples": []}})
        );
        assert_eq!(
            serde_json::to_value(partial).unwrap(),
            json!({"state": "partial", "value": {"observed": {"maxRequestContextTokens": 7, "topDepthExamples": []}, "reason": "malformed_record"}})
        );
        assert_eq!(
            serde_json::to_value(unsupported).unwrap(),
            json!({"state": "unsupported"})
        );
    }

    #[test]
    fn evidence_value_binary_tags_preserve_payloads_and_reasons() {
        let cases = [
            (
                EvidenceValue::Unsupported,
                vec![0],
                json!({"state": "unsupported"}),
            ),
            (
                EvidenceValue::Partial {
                    observed: vec![7_u8, 9],
                    reason: CoverageReason::MalformedRecord,
                },
                vec![1, 2, 7, 9, 1],
                json!({"state": "partial", "value": {"observed": [7, 9], "reason": "malformed_record"}}),
            ),
            (
                EvidenceValue::Complete(vec![7, 9]),
                vec![2, 2, 7, 9],
                json!({"state": "complete", "value": [7, 9]}),
            ),
        ];
        for (value, bytes, json) in cases {
            assert_eq!(postcard::to_allocvec(&value).unwrap(), bytes);
            assert_eq!(
                postcard::from_bytes::<EvidenceValue<Vec<u8>>>(&bytes).unwrap(),
                value
            );
            assert_eq!(serde_json::to_value(&value).unwrap(), json);
            assert_eq!(
                serde_json::from_value::<EvidenceValue<Vec<u8>>>(json).unwrap(),
                value
            );
        }
        for bytes in [&[3][..], &[1, 2, 7, 9], &[2, 2, 7]] {
            assert!(postcard::from_bytes::<EvidenceValue<Vec<u8>>>(bytes).is_err());
        }
    }

    #[test]
    fn evidence_value_unit_markers_round_trip_in_both_formats() {
        for value in [
            EvidenceValue::Unsupported,
            EvidenceValue::Partial {
                observed: (),
                reason: CoverageReason::AttributionIncomplete,
            },
            EvidenceValue::Complete(()),
        ] {
            let bytes = postcard::to_allocvec(&value).unwrap();
            assert_eq!(
                postcard::from_bytes::<EvidenceValue<()>>(&bytes).unwrap(),
                value
            );
            let json = serde_json::to_string(&value).unwrap();
            assert_eq!(
                serde_json::from_str::<EvidenceValue<()>>(&json).unwrap(),
                value
            );
        }
    }

    #[test]
    fn identity_strings_are_capped_and_diagnosed() {
        let prefix = "a".repeat(EVIDENCE_STRING_CAP - 1);
        let over_cap = format!("{prefix}ésuffix");
        let mut diagnostics = ParseDiagnostics::new();
        let identity = SessionEvidenceIdentity::new(&over_cap, &over_cap, &mut diagnostics);

        assert_eq!(identity.agent, prefix);
        assert_eq!(identity.session_id, prefix);
        assert_eq!(
            diagnostics.truncated_strings,
            BTreeSet::from([
                "identity.agent".to_owned(),
                "identity.session_id".to_owned()
            ])
        );
    }

    /// Pins `SourceCapabilities::cursor()` against what the Cursor reader
    /// actually emits: every claimed-true signal (timestamps, model, tool
    /// invocations) appears, and every claimed-false one (usage-derived
    /// token classes, thread identity) never does.
    #[test]
    fn cursor_capabilities_match_what_the_reader_actually_emits() {
        use crate::analysis::interface::SessionInput;
        use crate::analysis::model::Usage;
        use crate::analysis::vendors::reader_for;

        let input = SessionInput { agent: "cursor".to_owned(),
        session_id: "cursor-probe".to_owned(),
        source: RawSource::Jsonl(
            r#"{"role":"user","content":"hi","timestamp":"2026-01-01T00:00:00.000Z"}
        {"role":"assistant","model":"gpt-5","content":"working on it","tool_calls":[{"name":"read_file","arguments":"{}"}],"timestamp":"2026-01-01T00:00:05.000Z"}
        "#
            .to_owned(),
        ),
        fork_parent_session_id: None, source_format: Default::default() };
        let session = reader_for("cursor")
            .normalize(&input)
            .expect("a synthetic Cursor session normalizes");
        let caps = SourceCapabilities::cursor();

        assert!(caps.timestamps_and_order);
        assert!(session.events.iter().all(|event| event.ts_ms.is_some()));

        assert!(caps.model_identity);
        assert!(session.events.iter().any(|event| event.model.is_some()));

        assert!(caps.tool_invocations);
        assert!(session.events.iter().any(|event| !event.tools.is_empty()));

        assert!(!caps.token_classes);
        assert!(
            session
                .events
                .iter()
                .all(|event| event.usage == Usage::default())
        );

        assert!(!caps.thread_identity);
        assert!(session.events.iter().all(|event| event.uuid.is_none()));
    }

    /// Pins `SourceCapabilities::antigravity()` against the reader: the
    /// step timestamp and `tool_calls[]` locations it claims are confirmed
    /// really do populate events, including direct model and usage fields.
    #[test]
    fn antigravity_capabilities_match_what_the_reader_actually_emits() {
        use crate::analysis::interface::SessionInput;
        use crate::analysis::vendors::reader_for;

        let input = SessionInput { agent: "antigravity".to_owned(),
        session_id: "antigravity-probe".to_owned(),
        source: RawSource::Jsonl(
            r#"{"type":"USER_INPUT","created_at":"2026-01-01T00:00:00.000Z","content":"hi"}
        {"type":"PLANNER_RESPONSE","created_at":"2026-01-01T00:00:05.000Z","content":"working on it","model":"MODEL_PLACEHOLDER_M35","usage":{"input_tokens":10,"output_tokens":2},"tool_calls":[{"name":"read_file"}]}
        "#
            .to_owned(),
        ),
        fork_parent_session_id: None, source_format: SourceFormat::AntigravityBrainJsonl };
        let session = reader_for("antigravity")
            .normalize(&input)
            .expect("a synthetic Antigravity session normalizes");
        let caps = SourceCapabilities::antigravity();

        assert!(caps.timestamps_and_order);
        assert!(session.events.iter().all(|event| event.ts_ms.is_some()));

        assert!(caps.tool_invocations);
        assert!(session.events.iter().any(|event| !event.tools.is_empty()));

        assert!(caps.request_context_tokens);
        assert!(!caps.cache_write_tokens);
        assert_eq!(session.events[1].usage.input_tokens, 10);
        assert!(caps.model_identity);
        assert_eq!(
            session.events[1].model.as_deref(),
            Some("MODEL_PLACEHOLDER_M35")
        );
        assert_eq!(session.model.as_deref(), Some("MODEL_PLACEHOLDER_M35"));
    }

    /// The generic fallback vouches for nothing: every capability is unset.
    #[test]
    fn generic_capabilities_are_all_unset() {
        let caps = SourceCapabilities::generic();
        assert_eq!(
            caps,
            SourceCapabilities {
                source_format: SourceFormat::Uncharacterized,
                request_context_tokens: false,
                cache_write_tokens: false,
                timestamps_and_order: false,
                tool_invocations: false,
                skill_inventory: false,
                mcp_inventory: false,
                tool_definitions: false,
                model_identity: false,
                token_classes: false,
                reasoning_effort_tier: false,
                fast_tier: false,
                service_tier: false,
                subagent_relationships: false,
                subagent_models: false,
                compaction_boundaries: false,
                thread_identity: false,
                record_identity: false,
                linear_record_order: false,
                quota_incidents: false,
                provider_incidents: false,
                harness_version: false,
                repeated_context_accounting: None,
            }
        );
    }
}
