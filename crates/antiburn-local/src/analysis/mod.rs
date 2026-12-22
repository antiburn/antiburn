//! Vendor-agnostic analysis of AI coding-agent session transcripts.
//!
//! The caller decides *which* sessions to analyze and hands them in as
//! [`SessionInput`]s; this module owns everything after that: per-vendor
//! normalization (the [`interface`] layer) and the vendor-neutral [`engine`]
//! that turns the normalized stream into an [`ActiveSessionsSummary`].
//!
//! A second, independent pass ([`initial_context`]) attributes each session's
//! *initial* context window (tokens loaded before the first response) by source
//! — skills, MCP servers, agent instruction files, system instructions, and an
//! unattributed remainder. It reads the raw transcript directly because the
//! normalized stream drops the per-source text it needs.
//!
//! Everything here is local and read-only: transcripts are parsed from bytes the
//! caller supplies (or from a path/SQLite file on this machine), and no result
//! ever leaves the process.
//!
//! ```no_run
//! use antiburn_local::analysis::{analyze_sources, RawSource, SessionInput, SourceFormat};
//!
//! let inputs = vec![SessionInput {
//!     agent: "claude".into(),
//!     session_id: "abc".into(),
//!     source: RawSource::File("/path/to/abc.jsonl".into()),
//!     source_format: SourceFormat::ClaudeJsonl,
//!     fork_parent_session_id: None,
//! }];
//! let summary = analyze_sources(inputs);
//! println!("{} live sessions", summary.session_count);
//! ```

mod efficiency;
mod engine;
mod evidence;
mod evidence_query;
mod evidence_replay;
mod evidence_sink;
pub mod file_live;
mod framing;
mod initial_context;
mod interface;
pub mod jev;
pub mod jev_evidence;
mod merge;
mod metrics_sink;
mod model;
mod modes;
mod native_accounting;
mod native_tool_facts;
mod native_tool_outcome;
pub mod opencode_v2_capture;
pub mod opencode_v2_events;
pub(crate) mod opencode_v2_schema;
mod pricing;
mod public_events;
pub(crate) mod records;
mod replay;
mod resume;
mod rows;
mod source_validity;
pub(crate) mod threads;
pub mod tool_catalog;
mod tool_identity;
mod vendors;

pub use native_accounting::{
    CalculatedCost, CostProvenance, SourceAccounting, StepAccounting, TokenClasses,
    UsageReconciliation,
};
pub use native_tool_facts::{
    CheckToolCategory, NativeOperationPaths, NativeRequestAttribution, NativeToolFacts,
};
pub use native_tool_outcome::{NativeToolOutcome, ShellState, WorkState};
pub use opencode_v2_schema::OpenCodeV2SnapshotError;

pub use efficiency::{EfficiencyTotals, thread_efficiency};
pub use engine::{
    ActiveSessionsSummary, BUCKETS, Bucket, CONTEXT_WINDOW, SessionCost, SessionMetrics, SkillUse,
    aggregate_metrics, analyze_session,
};
pub use evidence::{
    CacheEvidence, ChurnCounts, CompactionBoundary, CompactionEvidence, ContextEvidence,
    ContextSourceEvidence, CoverageReason, DepthExample, EVIDENCE_STRING_CAP, EligibilityEvidence,
    EvidenceCoverage, EvidenceSource, EvidenceValue, FAST_SPEED_KEY, LoadedSource,
    ModelControlObservation, ModelEvidence, ModelTokens, ModelTransition, OrderingObservation,
    ParseDiagnostics, ProviderIncident, ProviderIncidentKind, QuotaConfidence, QuotaHitSeverity,
    QuotaIncident, QuotaLimitKind, QuotaResetClock, RelationConfidence, RepeatedContext,
    RepeatedContextAccounting, SessionCoverageRecord, SessionEvidence, SessionEvidenceIdentity,
    SessionProvenance, SessionProviderEvidence, SessionQuotaEvidence, SessionTimeRange,
    SignalCoverage, SourceAcceptance, SourceCapabilities, SourceFormat, SourceKind, SubagentChild,
    SubagentConfigBinding, SubagentEvidence, SubagentExample, ToolClass, ToolDefinition,
    ToolEvidence, ToolUse, TurnCounts,
};
pub use evidence_query::{
    ContentQueryCoverage, FenceScope, MAX_CONTENT_QUERY_BYTES, MAX_CONTENT_QUERY_PARTS,
    PublishedContent, PublishedContentPart, PublishedScope, SelectedContentCursor,
    SelectedContentPage, SelectedContentQueryError, SelectedContentRequest, TurnFacts,
    query_model_breakdown, query_model_runs, query_pricing_breakdown, query_turn_content,
    query_turn_content_after, query_turn_content_exact_selected, query_turn_content_keyset_scoped,
    query_turn_content_keyset_selected, query_turn_content_offset,
    query_turn_content_offset_selected, query_turn_content_page, query_turn_facts, query_turn_rows,
};
pub use evidence_query::{
    PublishedContentBoundary, ScopedSelectedContentPage, SelectedContentScope,
};
pub use evidence_replay::evidence_from_facts;
pub use evidence_sink::{
    CompositeSink, EvidenceResumeState, MAX_NATIVE_EVIDENCE_BYTES,
    MAX_NATIVE_EVIDENCE_OBSERVATIONS, MAX_TOOL_RESULT_BYTES, MAX_TOOL_RESULT_OBSERVATIONS,
    MAX_USER_MESSAGE_COLLECTION_BYTES, MAX_USER_MESSAGE_OBSERVATIONS,
    RETAINED_EVIDENCE_BYTES_BOUND, SessionEvidenceAccumulator,
};
pub use framing::{
    BoundedJsonlReader, FramedRecord, MAX_RECORD_BYTES, PartialReason, RecordSkip,
    SCAN_QUANTUM_BYTES,
};
pub use initial_context::{
    InitialContextBreakdown, InitialContextSourceCount, SourceOrigin, estimate_proportional_tokens,
};
pub use interface::{
    ContentAuthority, ContentKind, ContentPart, ContextSourceKind, ContextWindowSource,
    EvidenceObservation, MAX_CONTENT_PART_BYTES, MAX_PROVIDER_HINTS, MAX_USER_MESSAGE_BYTES,
    MAX_USER_MESSAGE_PARTS, NormalizedRecord, ProviderHint, RawSource, RecordCoverage, RecordSink,
    RelationProvenance, ResumedVisit, SessionCollector, SessionInput, SessionReader,
    SessionSummary, SourceChangedReason, ToolResultAdmission, ToolResultChange,
    ToolResultCompleteness, ToolResultContext, ToolResultObservation, ToolResultPosition,
    ToolResultStatus, TurnContent, UserMessage, UserMessageChange, UserMessageCompleteness,
    UserMessageOrigin, UserMessagePart, UserMessagePosition, UserMessageScope, UserTextOrigin,
    VisitOutcome,
};
pub use jev::capabilities::{
    CapabilityLimit, CapabilitySource, ModelCapabilities, ModelLimitOverride, TokenizerIdentity,
};
pub use jev::{
    JevAnswer, JevError, JevFieldAvailability, JevFieldAvailabilityState, JevFieldCapability,
    JevInputField, JevInputSelection, JevNormalizedCategory, JevNormalizedFields, JevQuestion,
    JevRequest, JevResponse, JevUsage, MAX_QUESTIONS_PER_REQUEST, MAX_REQUEST_BYTES,
    MAX_REQUEST_TOKENS, MAX_RESPONSE_BYTES, MAX_STATE_AND_LONGEST_QUESTION_BYTES, PINNED_MODEL,
    validate_jev_request, validate_jev_request_with_capabilities, validate_jev_response,
    validate_jev_response_with_capabilities,
};
pub use merge::merge_subagent_events;
pub use metrics_sink::{RETAINED_METRICS_BYTES_BOUND, SessionMetricsAccumulator, merge_metrics};
pub use model::{
    EventSource, ModelRun, NormalizedEvent, NormalizedSession, Role, ToolCall, ToolCategory, Usage,
};
pub use modes::{ModeSample, WorkMode, mode_samples};
pub(crate) use pricing::comparison_rates;
pub use pricing::{
    install_runtime_pricing, lookup_pricing, lookup_turn_pricing, price_breakdown,
    pricing_generation, strip_window_tag, turn_pricing_key,
};
pub use public_events::{
    NativeActivityObservation, NativeAdmissionFailure, NativeCycleKey, NativeEventContext,
    NativeEvidenceBatch, NativeEvidenceEvent, NativeEvidenceFact, NativeEvidencePosition,
    NativeMessageObservation, NativeMessageRemoval, NativeSessionSelectionObservation,
    NativeToolInput, PublicMessageObservation, PublicMessagePayload, PublicTextPart,
    ResponseCycleObservation, ResponseCycleStatus, UserMessageObservation,
};
pub use replay::{
    MissingParentRows, metrics_by_source, metrics_by_source_with_summaries, metrics_from_rows,
    metrics_from_rows_with_summaries,
};
pub use resume::{AdapterResume, AdapterSnapshot, EvidenceSnapshot, StreamSnapshot};
pub use rows::{
    MemoryTurnRowStore, ResumeRevisions, SESSION_COVERAGE_SCHEMA_SQL, SOURCE_RESUME_SCHEMA_SQL,
    StoredResume, TURN_MIGRATIONS, TURN_ROW_BATCH_SIZE, TURN_SCHEMA_SQL, TURN_SCHEMA_V2_SQL,
    TURN_SCHEMA_V3_SQL, TURN_SCHEMA_V4_SQL, TURN_SCHEMA_V5_SQL, TURN_SCHEMA_V6_SQL,
    TURN_SCHEMA_V7_SQL, TURN_SCHEMA_V8_SQL, TURN_SCHEMA_V9_SQL, TURN_SCHEMA_V10_SQL,
    TURN_SCHEMA_V11_SQL, TURN_SCHEMA_V12_SQL, TurnExecution, TurnRow, TurnRowError, TurnRowSink,
    TurnRowStore, TurnScope, TurnSessionKey, count_turn_content_rows, count_turn_rows,
    delete_source_resume, delete_source_rows_at_fence, delete_stale_source_resume,
    delete_turn_rows, delete_turn_rows_except_fence, delete_turn_rows_for_fence,
    insert_coverage_record, insert_source_resume, insert_turn_rows, latest_turn_execution,
    query_coverage_record, query_source_resume, restamp_source_rows, turn_row_from_event,
};
pub use source_validity::{
    AppendOnlyGuarantee, PinnedOpen, PinnedReader, PinnedSource, RESUME_TAIL_BYTES, ResumePoint,
    SourceClaim, append_only_guarantee,
};
pub use vendors::claude::ClaudeSessionReader;
pub use vendors::opencode::journal::{
    OpenCodeJournalCursor, OpenCodeJournalReadError, OpenCodeMessageRemoval,
    OpenCodeToolResultPage, opencode_journal_has_new_events, read_opencode_live_tool_result_page,
    read_opencode_tool_result_page,
};
pub use vendors::opencode_v2_reader::{OpenCodeV2Observation, observe_opencode_v2};
pub use vendors::opencode_v2_snapshot::{CaptureBaseline, read_capture_baseline_for_scope};
pub(crate) use vendors::opencode_v2_tool_category;
pub use vendors::pi::PiSessionReader;
pub use vendors::{has_dedicated_reader, reader_for, reader_for_input};

// +1 for Pi V3 source admission. The adapter now requires the leading valid
// `session` header and rejects duplicate record IDs, so stored Pi sessions
// must re-ingest before they can retain V3 evidence.
// +1 for native Antigravity token classes and paired transcript roles. Stored
// database sessions must re-ingest for model and cache checks.
// +1 for Codex collab-family recognition: `collab_agent_spawn_begin`,
// `collab_agent_spawn_end`, `collab_agent_interaction_begin`,
// `collab_agent_interaction_end`, `collab_waiting_begin`,
// `collab_waiting_end`, `collab_close_begin`, `collab_close_end`,
// `collab_resume_begin`, and `collab_resume_end` are now recognized as
// eventless (`vendors::codex::is_recognized_eventless`), so a stored Codex
// collab session must re-ingest to clear its degraded `Partial` coverage.
// +1 for Claude housekeeping recognition: `history-suppression` and
// `artifact-autoreact-ledger` are now recognized as eventless
// (`analysis::records::is_recognized_eventless`), so a stored Claude session
// must re-ingest to clear the two names from `unrecognized_types`.
// +1 for Claude Code's `Task` → `Agent` tool rename: `is_subagent_launch_tool`
// (`analysis::model`) now also matches `Agent`, so every Claude session
// must reparse to count `Agent` launches in `subagent_launches`.
// +1 for the skill description cap fix: a truncated skill description no
// longer sets `context_sources_cap_exceeded`
// (`evidence_sink::SessionEvidenceAccumulator::observe_context_source`), so
// a stored session must re-ingest to clear the degraded `context_sources`
// group.
// +1 for the compaction boundary link fix: `ThreadLink.parent_uuid` now
// comes from `parentUuid` only, with no fallback to `logicalParentUuid`
// (`records::evidence_observations`), so a stored session must re-ingest to
// clear a stale `thread_parent_unresolved` flag and its degraded `cache`
// group.
// +1 for built-in tool definitions: the Claude adapter now emits a
// `HarnessVersion` observation from the top-level `version` field and a
// `DeferredTool` observation from `deferred_tools_delta` attachments
// (`records::evidence_observations`), so a stored Claude session must
// re-ingest to populate `context_sources.tool_definitions` and
// `provenance.harness_version`.
// +1 for excluding a Claude fork's inherited records from its own work:
// once the shell links a "resume as fork" session to its parent
// (`fork_parent_session_id`), the adapter also skips the parent's records
// copied into the fork's own file or subagent transcript
// (`vendors::claude::fork_parent_session_skip_uuids`), so a linked fork
// must re-ingest to drop the parent's turns, tokens, and tool calls from
// its own coverage.
// +1 for skipping in-file resume replays: a Claude record whose `uuid` was
// already seen earlier in the same stream is a replay of a resumed
// session's post-compaction segment, so the parser now skips it entirely
// instead of double-counting it (`vendors::claude::visit_reader`).
// Codex `token_usage_record` support requires a parser revision bump.
// Stored sessions must re-ingest to restore complete coverage and deduplicate paired usage rows.
// +1 for bounded mismatched-total pairing and preserving distinct response identities.
// +1 for the Claude context-window rule: the catalogue now covers `opus-5`
// and `mythos-5`, splits `opus-4` so 4.0 and 4.1 resolve to 200k while 4.6
// to 4.9 stay 1M, and an explicit `[1m]`/`[200k]` tag beats the catalogue
// (`vendors::claude::model_context_window`). The summary now also carries
// `context_window_source`, so a stored Claude session must reparse.
// +1 for source-format contracts and bounded Cursor and generic file visits.
// +1 for Pi provider/API retention and Cursor native record identities.
// Reparse existing rows to retain request provider and API fields.
// This batch also reparses nested resources and paired subagent observations.
// +1 for Pi assistant request-start timestamps: token and context buckets now
// use `message.timestamp` while event ordering keeps the outer row timestamp.
// Deduplicate delayed exact Codex usage copies.
// +1 for the one-hour cache-write premium: `parse_usage` now reads the
// nested `cache_creation` breakdown (`ephemeral_1h_input_tokens`,
// `ephemeral_5m_input_tokens`) into `Usage::cache_creation_1h_tokens`, so a
// stored Claude session must reparse to price one-hour cache writes at the
// correct rate (`records::parse_usage`).
// +1 for Codex's `spawn_agent` launch tool: `is_subagent_launch_tool`
// (`analysis::model`) now also matches `spawn_agent`, so every stored
// Codex session must reparse to count launches in `subagent_launches`.
// +1 for Codex quota incidents: a `task_complete` event with a non-null
// `error` object now maps to a `QuotaIncident` for the three reviewed
// `codex_error_info` codes, so a stored Codex session must reparse to
// collect them (`vendors::codex::task_complete_incident`).
// +1 for provider incident parity: Codex's remaining transport/server
// `codex_error_info` codes now map to `ServerError`/`Connection`
// (`vendors::codex::task_complete_observation`), and a Claude
// `isApiErrorMessage` assistant record now maps to a quota or provider
// incident (`vendors::claude::api_error_observation`), so a stored Claude
// or Codex session must reparse to collect them.
// +1 for thread rollback boundaries, Antigravity response identities, and the
// Devin Local migration-17 reader. Existing sessions must reparse these inputs.
// +1 for request envelopes and patch renames; +1 for exact Claude result joins
// and empty/non-text content handling. Refresh stored normalized fields.
// +1 for OpenCode question answers and plan workflow provenance in private content.
// +1 for wrapped plan results and fail-closed provider and synthetic provenance.
// +1 for source-bound Claude, Codex, and Pi question and plan metadata, including
// display context, retained acceptance order, and skipped batch questions.
// +1 for recorded read ranges in private normalized read_file_request fields.
// Reparse stored requests; legacy path-only rows cannot recover a requested range.
// +1 for retained root user-text proof and bounded native OpenCode skill results.
// Reparse native retained roots, selected skills, and observed result bindings.
// +1 for OMP housekeeping and `custom` rows, `session_init` startup skills, and
// `skill://` reads. Reparse completed OMP sessions to collect them.
// Reparse bounded native call joins and chained OpenCode journal prefixes.
// Refresh native delivery bindings and exclude generated OpenCode request text.
// Reparse V2 child source groups, usage, native tool facts, and proven launches.
// Saved sessions must re-ingest for corrected V2 result limits and attribution.
// Public messages, complete cycles, and native activity change accepted evidence.
// Reparse corrected read extents, native skill links, and V2 user-text authority.
// Reparse the combined public-event and parser safety contracts.
// Reparse corrected native compaction, generated text, and lifecycle records.
// Reparse Claude and Pi sessions after native delivery lineage changes.
// Reparse Codex cycles and request history after inert-record handling changes.
// Refresh stored OpenCode V2 checks with native response tiers.
// Reparse saved Codex and Claude sessions to refresh their evidence.
// Reparse Codex sessions with inert config_update records and Antigravity tool results.
pub const PARSER_REVISION: i64 = 70;

// +1 for turn row chart signals: `has_thinking`, `last_tool`, and
// `subagent_launches` are now ingest-derived row columns
// (`rows::turn_row_from_event`), so every session must reparse to
// populate them.
// +1 for Codex cache-write tokens: `codex_usage` now splits
// `cache_write_input_tokens` into `cache_creation_tokens` instead of
// folding it into `input_tokens`, so a stored Codex session must re-ingest
// to pick up the new split (`vendors::codex::codex_usage`).
// +1 for the fork sub-agent replay fix: the Claude adapter skips a fork
// transcript's replayed parent records at the ingest boundary, so a stored
// fork session must re-ingest to drop its duplicate turn rows and usage.
// +1 for the Codex `token_count` fix: a heartbeat with zero-component usage
// beside a nonzero derived `total_tokens` is now inert, and
// `cache_write_input_tokens` is now a known usage key
// (`vendors::codex::is_usage_free_record`).
// +1 for parts A-E of the model-tier-policy updates: dropped `ultrathink`,
// canonical model-key namespacing, the replacement registry and premium-policy
// rewrites, and dominant-main-model-by-output-tokens
// (`insights::detectors`), on top of the pre-existing +1 for per-thread
// repeated-context accounting (`RepeatedContext`, below).
// +1 more for part F: Cache Churn now scores `RepeatedContext` by overpay
// multiple instead of an absolute token threshold (`insights::detectors::
// cache_churn`), so an old assessed outcome no longer matches this rule.
// +1 for the partial signal coverage fix: Overuse of Fast Mode and Model
// Overthinking now assess only the turns that report a speed or effort
// value, instead of demanding every eligible turn carry one. A session
// with subagent work is no longer always `SignalMissing`.
// +1 for `linear_record_order`: `previous_turn` now also attests complete
// from line order alone, for a source with no per-record id
// (`evidence_sink::SessionEvidenceAccumulator::evidence`), so a Codex
// session already assessed as `CapabilityMissing` may now assess clean.
// +1 for the zero-usage synthetic turn fix: a no-model assistant row with
// no billable tokens, such as a Claude Code `<synthetic>` record, no
// longer counts toward `unattributed_turns` or `delegated_model_missing`
// (`evidence_query::CORE_SQL`), so a session with such a record may now
// assess `models` and `subagents` clean.
// This revision adds speed-aware Fast tier cost accounting.
// +1 for exact resource attribution, model-associated signal coverage, and
// source-format-specific repeated-context accounting.
// +1 for reviewed route resolution in effort and speed assessment.
// Recompute repeated context within compatible request segments.
// This batch also reassesses nested resource use and paired subagent models.
// Reassess sessions with the larger thread identity limit.
// Compare actual requests and include every eligible payment in cache ratios.
// +1 for durable cache-miss episode evidence and causal finding gates.
// Recompute tier-specific efficiency and unresolved OpenCode delegation.
pub const ANALYZER_REVISION: i64 = 26;
// +1 for seam R2: the worker path now derives `inclusive_model_breakdown`
// and `model_runs` from published turn rows instead of the accumulator
// (`query_model_breakdown`, `query_model_runs`), so every session in the
// durable evidence queue must requeue into the new shape
// (`reconcile_evidence_revisions`).
// +1 for per-bucket rewrite tokens. The Context chart uses them to show
// derived rewrite markers. Stored analyses must rerun to populate this field.
// +1 for persisted provider hints. Stored analyses must rerun to populate
// `session_analysis.provider_hints_json` from the bounded session summary.
// +1 for exact cache-rehydration composition and zero-only cache-write
// inference. Stored analyses must rerun for the corrected event data.
// +1 for provider-specific rehydration thresholds and exact user inactivity.
// Stored analyses must rerun for the corrected cache-event classification.
// This revision adds the separate speed-aware pricing breakdown.
// +1 for `context_window_source`: `context_available` is now always true,
// and the new field says whether the window is reported, tagged,
// catalogued, or inferred. Stored analyses must rerun to populate it.
// +1 for per-bucket estimated cost (Bucket::cost). Stored analyses must rerun to populate it.
// Native accounting keeps producer-calculated cost separate from catalog pricing.
// Pricing keys retain the request's context band and dated premium.
pub const METRICS_SCHEMA_REVISION: i64 = 11;
// +1 for `RepeatedContext` (`evidence::CacheEvidence::repeated_context`).
// +1 more for `RepeatedContext::paid_tokens` (part F).
// +1 more for `SourceCapabilities::linear_record_order`.
// +1 for cache-miss episode evidence used to gate causal cache findings.
// +1 for built-in tool definitions: `ContextSourceEvidence::tool_definitions`
// carries a named `ToolDefinition` map instead of a bare marker, and
// `SourceCapabilities::claude().tool_definitions` is now `true`.
// +1 for `ParseDiagnostics::records_replayed`, a diagnostic-only counter of
// records skipped as in-file resume replays.
// +1 for split skill and MCP inventories, source format, resource state,
// harness version, and model-associated speed and effort evidence.
// +1 for source-surface formats and fail-closed skill alias attribution.
// +1 for nested resource evidence and paired parent-call and child-model observations.
// +1 for the provider_incidents evidence group.
// +1 for the DevinLocalSqlite source-format wire value in persisted evidence.
// +1 for bounded cache-miss episode counts in repeated-context evidence.
// +1 for `QuotaIncident::reset_clock`, the local reset time a Claude limit
// error states. A stored analysis from revision 20 has no clock, so it must
// rerun before the overage figures can report a wait.
pub const EVIDENCE_SCHEMA_REVISION: i64 = 22;
/// Versions [`evidence::SessionCoverageRecord`]'s own shape, separately
/// from [`EVIDENCE_SCHEMA_REVISION`]: the record is an internal input to
/// evidence replay, not the published `SessionEvidence` shape itself.
/// A persisted record from an older revision cannot be trusted to replay
/// correctly, so a reader must reparse instead of reusing it.
// +1 for source format and repeated-context accounting capabilities.
// +1 for dedicated source-surface capability contracts.
// +1 for nested resources, paired subagent models, and incomplete linkage state.
// +1 for Codex quota and provider incidents and their bounded-collection cap flags.
// +1 for source-specific clean-result and applicability gates.
// Record Codex spawn results and owned child identities for replay.
pub const COVERAGE_SCHEMA_REVISION: i64 = 7;
/// Versions [`resume::StreamSnapshot`]'s own shape. [`resume::StreamSnapshot::is_current`]
/// rejects a persisted snapshot stamped with an older revision.
///
/// A bump to [`PARSER_REVISION`], [`ANALYZER_REVISION`], [`METRICS_SCHEMA_REVISION`],
/// [`EVIDENCE_SCHEMA_REVISION`], or [`COVERAGE_SCHEMA_REVISION`] also
/// invalidates every persisted snapshot: a snapshot's adapter and sink
/// state was built under the old rules, and resuming it would keep
/// producing rows, metrics, or evidence the new rules never agreed to.
/// The persistence layer checks every revision before it restores a
/// snapshot. Bump this value when a change touches resumable state.
// +1 because PiStreamState gained its source-admission state.
// +1 because `ClaudeStreamState` gained a `context_window_source` field.
// +1 because parent evidence now includes delegated model control observations.
// This batch also changes retained nested resource and paired subagent state.
// +1 for the bounded Codex cross-format usage matcher in adapter snapshots.
// Reject snapshots that can retain duplicate usage totals.
// +1 because the evidence sink now carries Codex quota and provider incidents.
// +1 because SlotAggregate gained priced tokens for per-bucket cost.
// +1 because a merged slot keeps one priced entry per pricing key.
// +1 for bounded Claude, Codex, and Pi scope state and cross-record native bindings.
// +1 because the Pi-family stream state now keeps OMP startup context.
// +1 because snapshots now retain bounded native tool-result observations.
// +1 because snapshots now retain bounded native human-request observations.
// Pi snapshots retain typed native results; Claude and Codex bound call joins.
// Pi snapshots exclude results that the parser has already emitted.
// Native accounting and tool outcomes change retained postcard state.
// Requester and operation facts change retained adapter state.
// Public evidence and Codex task intervals add JSON-backed retained state.
// Request rates, character weights and Codex counter baselines change the snapshot.
// Each snapshot now binds the full consumed prefix to a record boundary.
// Reject snapshots that could omit the unallocated usage flag in binary data.
// The efficiency reducer keeps separate fast and ultrafast prices and usage.
// Keyed turns now store deferred pricing in place of the rate array.
pub const RESUME_SNAPSHOT_REVISION: i64 = 30;

/// Normalize and analyze a batch of live sessions into one averaged summary.
///
/// Sources that fail to read (missing file, unopenable DB) are skipped so one
/// bad session never sinks the whole view. Returns an empty summary when no
/// session yields any analyzable events.
pub fn analyze_sources(inputs: Vec<SessionInput>) -> ActiveSessionsSummary {
    analyze_sources_with(inputs, true)
}

/// Like [`analyze_sources`], but lets the caller skip the initial-context pass.
///
/// The aggregate (multi-session) view never renders `initialContext` — only the
/// single-session view does — so the polled aggregate command passes `false` to
/// avoid an extra raw read + JSON parse per live session on every 8s tick.
pub fn analyze_sources_with(
    inputs: Vec<SessionInput>,
    want_initial_context: bool,
) -> ActiveSessionsSummary {
    use std::panic::{AssertUnwindSafe, catch_unwind};

    // Normalize each source in isolation. A panic in one vendor adapter (an
    // arithmetic overflow on a malformed transcript, an unexpected shape) must
    // drop only that session — not fail the whole command for every live session.
    let sessions: Vec<SessionMetrics> = inputs
        .iter()
        .filter_map(|input| {
            match catch_unwind(AssertUnwindSafe(|| {
                let reader = vendors::reader_for_input(input);
                if input.agent == "codex" {
                    // Codex emits response text and counters separately. The
                    // normalized session discards the text needed for gaps.
                    let mut sink = SessionMetricsAccumulator::new(&input.agent, &input.session_id);
                    reader.visit(input, &mut sink)?;
                    let mut metrics = sink.metrics();
                    if !want_initial_context {
                        metrics.initial_context = None;
                    }
                    Ok(metrics)
                } else {
                    reader
                        .normalize(input)
                        .map(|session| engine::analyze_session(&session))
                }
            })) {
                Ok(Ok(session)) => Some(session),
                // An unreadable source affects one session only.
                Ok(Err(error)) => {
                    ::tracing::debug!(
                        event = "analysis_source_unreadable",
                        agent = %input.agent,
                        session_id = %input.session_id,
                        error = %error
                    );
                    None
                }
                Err(_) => {
                    ::tracing::error!(
                        event = "analysis_adapter_panicked",
                        agent = %input.agent,
                        session_id = %input.session_id
                    );
                    None
                }
            }
        })
        .collect();
    let mut summary = engine::aggregate(sessions);

    if !want_initial_context {
        return summary;
    }

    // The initial-context breakdown is a separate pass over the *raw* payload:
    // the normalized stream drops the per-source text (skill listings, MCP
    // deltas, base/developer prompts) it needs. Compute it per input and graft
    // it onto the matching session metrics. Sources we can't read as text here
    // (SQLite-backed agents) simply leave the field `None` ("unavailable").
    for input in &inputs {
        let payload = match vendors::read_source(&input.source) {
            Ok(payload) => payload,
            Err(error) => {
                ::tracing::trace!(
                    event = "initial_context_source_unreadable",
                    agent = %input.agent,
                    session_id = %input.session_id,
                    error = %error
                );
                continue;
            }
        };

        // Skill one-liners grafted onto each `SkillUse::description` by name. This
        // rides the same raw-payload read as the initial-context pass (so the
        // aggregate tick, which skips this whole block, pays nothing). A session
        // with skills but no initial-context breakdown still gets its
        // descriptions. One call reads both values, so a Claude or Oh My Pi
        // transcript is parsed once. `catch_unwind` isolates the parse: a
        // malformed transcript must not sink the command.
        let (breakdown, descriptions) = match catch_unwind(AssertUnwindSafe(|| {
            initial_context::parse_initial_context_and_skill_descriptions(&input.agent, &payload)
        })) {
            Ok(parsed) => parsed,
            Err(_) => {
                ::tracing::error!(
                    event = "initial_context_parse_panicked",
                    agent = %input.agent,
                    session_id = %input.session_id
                );
                (None, std::collections::HashMap::new())
            }
        };

        if let Some(metrics) = summary
            .sessions
            .iter_mut()
            .find(|m| m.agent == input.agent && m.session_id == input.session_id)
        {
            if let Some(mut breakdown) = breakdown {
                initial_context::fill_use_counts(
                    &mut breakdown,
                    &metrics.skill_uses,
                    &metrics.mcp_tool_calls,
                    &metrics.tool_calls_by_name,
                );
                metrics.initial_context = Some(breakdown);
            }
            for skill_use in &mut metrics.skill_uses {
                if skill_use.description.is_none()
                    && let Some(description) = descriptions.get(&skill_use.name)
                {
                    skill_use.description = Some(description.clone());
                }
            }
        }
    }

    summary
}

/// Normalize a single source without aggregation (handy for tests/tools).
pub fn normalize_source(input: &SessionInput) -> anyhow::Result<NormalizedSession> {
    vendors::reader_for_input(input).normalize(input)
}

#[cfg(test)]
mod tests;
