//! Turning a located transcript into the analysis the views render.
//!
//! Every number here is produced by the engine. This module's job is the
//! plumbing around it: find the transcript, render a vendor database into the
//! shape the analysis layer expects, run the orchestrator and its sub-agents in
//! one pass, and map the result onto the wire types.
//!
//! Analysis is CPU-bound and synchronous, so it runs on the blocking pool —
//! never on a runtime worker, where a multi-megabyte transcript would stall
//! every other command.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::io::Read;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicU64, Ordering},
};

use antiburn_local::analysis::{
    ANALYZER_REVISION, ActiveSessionsSummary, AdapterResume, AppendOnlyGuarantee,
    COVERAGE_SCHEMA_REVISION, CompositeSink, EVIDENCE_SCHEMA_REVISION, EfficiencyTotals,
    EvidenceResumeState, EvidenceSnapshot, EvidenceSource, InitialContextBreakdown,
    MAX_PROVIDER_HINTS, METRICS_SCHEMA_REVISION, ModelRun, NormalizedRecord, OpenCodeJournalCursor,
    OpenCodeJournalReadError, OpenCodeToolResultPage, PARSER_REVISION, ProviderHint,
    RESUME_SNAPSHOT_REVISION, RawSource, RecordSink, ResumePoint, ResumeRevisions, ResumedVisit,
    SessionCost, SessionEvidence, SessionEvidenceAccumulator, SessionInput, SessionMetrics,
    SessionMetricsAccumulator, SessionReader, SessionSummary, SourceCapabilities,
    SourceChangedReason, SourceClaim, SourceFormat, SourceKind, StoredResume, StreamSnapshot,
    ToolResultObservation, TurnRow, TurnRowSink, TurnRowStore, TurnScope, VisitOutcome,
    aggregate_metrics, append_only_guarantee, evidence_from_facts, merge_metrics,
    metrics_by_source_with_summaries, metrics_from_rows_with_summaries, price_breakdown,
    pricing_generation, reader_for_input,
};
use antiburn_local::discovery::source_version::claude_sidecar_fingerprint;
use antiburn_local::discovery::{
    ACTIVE_SESSION_WINDOW_SECS, Explorers, FORK_OBSERVATION_KEY, FingerprintInputs,
    ForkObservation, SessionSource, SourceStat, session_source_content,
};
use antiburn_local::model::AgentKind;
use antiburn_local::pricing::ModelTokens;

#[cfg(test)]
use antiburn_local::analysis::{
    ClaudeSessionReader, CoverageReason, EvidenceValue, FAST_SPEED_KEY, MemoryTurnRowStore,
    SourceAcceptance, analyze_sources_with,
};
#[cfg(test)]
use antiburn_local::insights::{DetectorId, clean_facts_complete, eligible};

use crate::agents::{supports_analysis, vendor_label};
use crate::dto::{BillableTokens, OrchestrationStatus, SubagentMember};
#[cfg(test)]
use crate::store::selected_source::OPENCODE_DATABASE_CURSOR_PREFIX;
use crate::store::selected_source::OpenCodeDatabaseBinding;
use crate::store::{
    AnalysisRecord, ProjectionRevisions, RelationKind, SessionKey, SourcePublishMode,
    SourcePublishOutcome, Store,
};

mod grouped_source;

/// Pi stores worker IDs in the files. Keep the parent and every worker at
/// the same generation through launch verification and parsing.
#[derive(Default)]
pub(crate) struct PiRoster {
    files: Vec<(std::path::PathBuf, SourceStat)>,
}

impl PiRoster {
    fn generation(path: &std::path::Path) -> Option<SourceStat> {
        if !antiburn_local::discovery::source_path_access(path).is_allowed()
            || !std::fs::symlink_metadata(path).ok()?.is_file()
        {
            return None;
        }
        let file = std::fs::File::open(path).ok()?;
        SourceStat::from_open_std_file(&file).filter(|stat| stat.identity.is_some())
    }

    pub(crate) async fn unchanged(&self) -> bool {
        if self.files.is_empty() {
            return true;
        }
        let files = self.files.clone();
        tokio::task::spawn_blocking(move || {
            files
                .iter()
                .rev()
                .all(|(path, stat)| Self::generation(path).as_ref() == Some(stat))
        })
        .await
        .unwrap_or(false)
    }
}

/// Resolve sorted paths for local analysis and the HUD. Pi discovery returns
/// paths alone, so repeat the full launch and branch checks after reading IDs.
pub(crate) async fn identify_subagents(
    agent: AgentKind,
    source: &SessionSource,
    mut paths: Vec<std::path::PathBuf>,
) -> Option<(Vec<(String, std::path::PathBuf)>, PiRoster)> {
    paths.sort();
    if agent != AgentKind::Pi || paths.is_empty() {
        let children = paths
            .into_iter()
            .filter_map(|path| Some((Explorers::DISK.subagent_id(&agent, &path)?, path)))
            .collect();
        return Some((children, PiRoster::default()));
    }
    let SessionSource::File(parent) = source else {
        return None;
    };
    let root = parent.clone();
    let (children, roster) = tokio::task::spawn_blocking(move || {
        let mut roster = PiRoster::default();
        roster
            .files
            .push((root.clone(), PiRoster::generation(&root)?));
        let mut children = Vec::with_capacity(paths.len());
        for path in paths {
            roster
                .files
                .push((path.clone(), PiRoster::generation(&path)?));
            children.push((Explorers::DISK.subagent_id(&agent, &path)?, path));
        }
        Some((children, roster))
    })
    .await
    .ok()??;
    let mut verified = Explorers::DISK
        .list_subagents_for_transcript(&agent, parent)
        .await;
    verified.sort();
    if verified.iter().ne(children.iter().map(|(_, path)| path)) || !roster.unchanged().await {
        return None;
    }
    Some((children, roster))
}

/// Minimum sub-agents before a session reads as an orchestrator. One delegated
/// task is ordinary; two or more is genuine fan-out. Mirrors the webview's
/// `MIN_ORCHESTRATED_SUBAGENTS`.
pub const MIN_ORCHESTRATED_SUBAGENTS: u32 = 2;

pub struct ClaimedSource {
    /// The scan-selected file remains authoritative when session IDs repeat.
    pub path: Option<std::path::PathBuf>,
    pub fingerprint: Option<String>,
    pub generation: i64,
    /// Discovery found this Claude session only as a Claude Desktop metadata
    /// file. For a claim on this computer, the worker then checks only for
    /// the transcript file. A full discovery cannot find a better source, and
    /// it reads every Claude transcript for each claim. A WSL claim still uses
    /// a full discovery in its distribution (see `evidence_lookup`).
    pub inline_claude_desktop: bool,
}

// `CancelFlag` has no production caller left: `analyze_for_evidence` takes a
// `PassSignal` instead, and the worker builds that signal directly with
// `PassSignal::new()`. Every remaining caller is test scaffolding for
// `stream_vendor_with_claim_hook` — see its own comment for the same
// treatment.
#[cfg(test)]
#[derive(Clone)]
pub struct CancelFlag(Arc<AtomicBool>);

#[cfg(test)]
impl CancelFlag {
    pub fn never() -> Self {
        Self(Arc::new(AtomicBool::new(false)))
    }

    pub fn cancelled(&self) -> bool {
        self.0.load(Ordering::SeqCst)
    }
}

/// This signal keeps cancellation and progress within one evidence claim.
#[derive(Clone)]
pub struct PassSignal {
    cancel: Arc<AtomicBool>,
    progress: Arc<AtomicU64>,
    journal_delivery: bool,
    pub(crate) snapshot: Option<Arc<V2Snapshot>>,
    parsers: Arc<Mutex<Vec<tokio::sync::oneshot::Receiver<()>>>>,
}

/// Only the evidence worker can request an observation independent of the
/// last strict hash. The worker must validate the result before publication.
pub(crate) struct V2Snapshot {
    pub binding: OpenCodeDatabaseBinding,
    pub observation: std::sync::OnceLock<antiburn_local::analysis::OpenCodeV2Observation>,
    pub limited: AtomicBool,
}

impl PassSignal {
    pub fn new() -> Self {
        Self {
            cancel: Arc::new(AtomicBool::new(false)),
            progress: Arc::new(AtomicU64::new(0)),
            journal_delivery: false,
            snapshot: None,
            parsers: Arc::new(Mutex::new(Vec::new())),
        }
    }

    pub fn cancel(&self) {
        self.cancel.store(true, Ordering::SeqCst);
    }

    pub(crate) fn spawn_parser<T: Send + 'static>(
        &self,
        parse: impl FnOnce() -> T + Send + 'static,
    ) -> tokio::task::JoinHandle<T> {
        let (finished, completion) = tokio::sync::oneshot::channel();
        self.parsers
            .lock()
            .expect("parser tasks lock")
            .push(completion);
        tokio::task::spawn_blocking(move || {
            let _completion = finished;
            parse()
        })
    }

    pub(crate) async fn join_parsers(&self) {
        let parsers = std::mem::take(&mut *self.parsers.lock().expect("parser tasks lock"));
        for parser in parsers {
            let _ = parser.await;
        }
    }

    pub fn cancelled(&self) -> bool {
        self.cancel.load(Ordering::SeqCst)
    }

    pub(crate) fn with_journal_delivery(mut self) -> Self {
        self.journal_delivery = true;
        self
    }

    pub fn progress(&self) -> u64 {
        self.progress.load(Ordering::SeqCst)
    }

    /// This observation advances progress and reports the current cancellation state.
    pub fn observe(&self) -> bool {
        self.progress.fetch_add(1, Ordering::SeqCst);
        self.cancel.load(Ordering::SeqCst)
    }
}

impl Default for PassSignal {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PassOutcome {
    Published,
    SourceChanged,
    SourceMissing,
    Unsupported,
    Unreadable(UnreadableReason),
}

pub struct EvidencePass {
    pub analysis: SessionAnalysis,
    /// Verified fingerprint of the parent source, separate from the combined
    /// fingerprint used by the analysis projection.
    pub source_fingerprint: Option<String>,
    pub evidence: Option<SessionEvidence>,
    pub outcome: PassOutcome,
    /// Each source this pass read, and how — see [`StreamedSession::
    /// source_outcomes`]. Empty for every outcome but `Published`.
    pub source_outcomes: Vec<SourcePublishOutcome>,
    /// Source-native result observations gathered in the parent parse pass.
    pub tool_result_observations: Vec<ToolResultObservation>,
    /// False when the parser could not retain a complete source-result set.
    pub tool_result_observations_complete: bool,
    /// Source format selected by discovery for the parent session.
    pub native_tool_result_source_format: Option<SourceFormat>,
}

pub struct StreamedSession {
    pub parent: SessionMetrics,
    pub merged: SessionMetrics,
    /// Each sub-agent's own metrics, paired with the unix-second timestamp of
    /// its earliest transcript event. `None` when that child's accumulator
    /// retained no timestamped turn.
    pub subagents: Vec<(SessionMetrics, Option<i64>)>,
    pub source_roster: Vec<(String, String)>,
    pub started_at_epoch: Option<i64>,
    pub evidence: Option<SessionEvidence>,
    /// `inclusive_model_breakdown` and `model_runs`, read back from turn
    /// rows instead of the accumulator. `Some` only when this pass had a
    /// `turn_row_store` — see [`RowProjections`].
    pub row_projections: Option<RowProjections>,
    /// Each source's own `SessionSummary`, keyed by `source_key`. `Some`
    /// only when this pass had a `turn_row_store` — see
    /// [`stream_vendor_with_hooks`].
    pub source_summaries: Option<BTreeMap<String, SessionSummary>>,
    /// Each source this pass read, whether it resumed or read fully, and
    /// the resume snapshot to persist for it (if any) — the worker passes
    /// this straight through to `Store::publish_projections`. Empty for a
    /// pass with no `turn_row_store`: only the durable worker resumes a
    /// source or persists its snapshot.
    pub source_outcomes: Vec<SourcePublishOutcome>,
    /// Source-native result observations from the main session only.
    pub tool_result_observations: Vec<ToolResultObservation>,
    /// False when the parent parser could not retain the complete result set.
    pub tool_result_observations_complete: bool,
}

/// `inclusive_model_breakdown` and `model_runs`, derived from published
/// turn rows instead of `SessionMetricsAccumulator`.
///
/// A pass with a `turn_row_store` (the durable evidence worker) computes
/// these from `query_model_breakdown`/`query_model_runs` instead of the
/// accumulator's own tally, proving the two agree over every
/// characterization fixture — see the engine crate's
/// `tests/turn_facts_parity.rs`, the `*_model_projections_match_the_
/// accumulator_for_every_fixture` tests. A pass with no row store (an
/// on-demand view, or a non-evidence-cohort agent) keeps the accumulator's
/// values — see `analyze_for_evidence`.
pub struct RowProjections {
    pub model_breakdown: std::collections::BTreeMap<String, ModelTokens>,
    pub pricing_breakdown: std::collections::BTreeMap<String, ModelTokens>,
    pub model_runs: Vec<ModelRun>,
}

struct JournalProjectionSink<'a>(&'a mut CompositeSink);

impl RecordSink for JournalProjectionSink<'_> {
    fn tool_results_requested(&self) -> bool {
        false
    }

    fn record(&mut self, record: NormalizedRecord) {
        if !matches!(record, NormalizedRecord::ToolResult(_)) {
            self.0.record(record);
        }
    }

    fn finish(&mut self, summary: SessionSummary) {
        self.0.tool_result_gap();
        self.0.finish(summary);
    }
}

pub(crate) async fn read_opencode_journal_page(
    source: SessionSource,
    session: String,
    binding: Option<OpenCodeDatabaseBinding>,
    cursor: Option<OpenCodeJournalCursor>,
    baseline: Option<u64>,
    requires_full_read: bool,
    signal: PassSignal,
) -> anyhow::Result<Option<OpenCodeToolResultPage>> {
    let SessionSource::ProviderDb {
        agent: AgentKind::OpenCode,
        source_format: Some(SourceFormat::OpenCodeSqliteV1),
        db_path,
        session_id,
    } = source
    else {
        return Err(OpenCodeJournalReadError::Unavailable.into());
    };
    anyhow::ensure!(
        session_id == session,
        OpenCodeJournalReadError::SourceChanged
    );
    tokio::task::spawn_blocking(move || {
        let source_matches = || {
            binding
                .as_ref()
                .is_none_or(|binding| binding.database_path == db_path && binding.matches_file())
        };
        anyhow::ensure!(source_matches(), OpenCodeJournalReadError::SourceChanged);
        let page = if !requires_full_read
            && let Some(cursor) = &cursor
            && !antiburn_local::analysis::opencode_journal_has_new_events(
                &db_path, &session, cursor,
            )? {
            None
        } else {
            // Discovery changes require source validation before the next page.
            Some(
                antiburn_local::analysis::read_opencode_live_tool_result_page(
                    &db_path,
                    &session,
                    cursor.as_ref(),
                    baseline,
                    &|| signal.observe(),
                )?,
            )
        };
        anyhow::ensure!(source_matches(), OpenCodeJournalReadError::SourceChanged);
        Ok(page)
    })
    .await?
}

/// Why a pass could not read its parent source through to a publishable
/// result. Threaded from [`StreamOutcome::ParentUnreadable`] through
/// [`ComputedAnalysis::Unavailable`] to [`PassOutcome::Unreadable`], so the
/// worker can record a specific cause instead of one opaque failure and
/// decide whether the failure consumed a retry attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnreadableReason {
    /// The pass was cancelled before or during the read. The source was
    /// never actually tried, so this must not consume a retry attempt.
    Cancelled,
    /// Deleting this source's already-flushed rows, ahead of a full retry
    /// read, failed.
    RowsDeleteFailed,
    /// Opening or fingerprinting the parent file failed for a reason other
    /// than "not found" (that maps to `ParentMissing` instead).
    ClaimFailed,
    /// Writing this pass's rows or coverage record failed.
    RowsWriteFailed,
    /// Reading this pass's own rows, coverage record, or model projections
    /// back — after writing them — failed.
    RowsReadbackFailed,
    /// The parent source produced no events this pass could publish.
    NoEvents,
    /// The vendor adapter returned an error reading the parent.
    AdapterFailed,
    /// No parent input was given to stream at all.
    NoParent,
}

impl UnreadableReason {
    /// The `lastError` suffix persisted after `source-unreadable:` — see
    /// `insights_worker::EVIDENCE_ERROR_UNREADABLE`.
    pub fn as_error_suffix(self) -> &'static str {
        match self {
            Self::Cancelled => "cancelled",
            Self::RowsDeleteFailed => "rows-delete-failed",
            Self::ClaimFailed => "claim-failed",
            Self::RowsWriteFailed => "rows-write-failed",
            Self::RowsReadbackFailed => "rows-readback-failed",
            Self::NoEvents => "no-events",
            Self::AdapterFailed => "adapter-failed",
            Self::NoParent => "no-parent",
        }
    }
}

enum StreamOutcome {
    Published {
        session: Box<StreamedSession>,
        parent_fingerprint: Option<String>,
    },
    SourceChanged,
    ParentMissing,
    ParentUnsupported,
    ParentUnreadable(UnreadableReason),
}

fn source_changed_reason_label(reason: SourceChangedReason) -> &'static str {
    match reason {
        SourceChangedReason::IdentityMismatch => "identity-mismatch",
        SourceChangedReason::ShortAtOpen { .. } => "short-at-open",
        SourceChangedReason::HeadRegionMismatch => "head-region-mismatch",
        SourceChangedReason::ShortRead { .. } => "short-read",
        SourceChangedReason::TruncatedAfterRead { .. } => "truncated-after-read",
        SourceChangedReason::FingerprintMismatch => "fingerprint-mismatch",
        SourceChangedReason::ResumeTailMismatch => "resume-tail-mismatch",
    }
}

fn log_source_changed(stage: &'static str, reason: &'static str) {
    ::tracing::debug!(event = "analysis_source_changed", stage, reason);
}

enum ComputedAnalysis {
    Published {
        parent: Box<SessionMetrics>,
        merged: Box<SessionMetrics>,
        subagents: Vec<(SessionMetrics, Option<i64>)>,
        source_roster: Vec<(String, String)>,
        started_at_epoch: Option<i64>,
        parent_fingerprint: Option<String>,
        evidence: Box<Option<SessionEvidence>>,
        row_projections: Option<Box<RowProjections>>,
        source_summaries: Option<BTreeMap<String, SessionSummary>>,
        source_outcomes: Vec<SourcePublishOutcome>,
        tool_result_observations: Vec<ToolResultObservation>,
        tool_result_observations_complete: bool,
    },
    SourceChanged,
    Missing,
    Unsupported,
    Unavailable(UnreadableReason),
}

/// One session's analysis, before it is split between the wire payload and
/// the store.
#[derive(Clone)]
pub struct SessionAnalysis {
    /// The parent session's own metrics.
    pub metrics: Option<SessionMetrics>,
    /// The same metrics shaped as the one-session summary the views render.
    pub summary: Option<ActiveSessionsSummary>,
    /// Cost of the parent transcript plus every sub-agent it launched.
    ///
    /// This is the session's total cost. The activity list and the export
    /// document show this figure.
    ///
    /// The value is `None` when a model in the combined breakdown has no
    /// price. A partial total hides real cost.
    pub cost: Option<SessionCost>,
    /// Cost of the parent transcript, without any sub-agent.
    pub top_level_cost: Option<SessionCost>,
    /// Cost of every sub-agent this session launched, combined.
    ///
    /// The value is `None` when the session has no sub-agent, or when no
    /// sub-agent could be priced.
    pub subagents_cost: Option<SessionCost>,
    /// Billable token counts that back [`Self::cost`]. The count sums the
    /// parent transcript and every sub-agent.
    pub inclusive_tokens: Option<BillableTokens>,
    /// Billable token counts that back [`Self::subagents_cost`]. The count
    /// sums every sub-agent. The value is `None` when the session has no
    /// sub-agent.
    pub subagents_tokens: Option<BillableTokens>,
    /// Where the spend went, summed over the parent thread and every
    /// sub-agent thread. `None` when the transcript could not be read.
    pub efficiency: Option<EfficiencyTotals>,
    /// Every model that contributed billable tokens.
    pub models: Vec<String>,
    /// Parent model runs followed by runs used only by sub-agents.
    pub model_runs: Vec<ModelRun>,
    /// Billable tokens per model. The map merges the parent transcript and
    /// every sub-agent. The cache stores this map, so a later pass can
    /// re-price the session without reading any transcript again.
    pub inclusive_model_breakdown: HashMap<String, ModelTokens>,
    /// This map groups billable tokens by the catalog key for the observed speed tier.
    pub inclusive_pricing_breakdown: HashMap<String, ModelTokens>,
    pub orchestration: Option<OrchestrationStatus>,
    /// The transcript this analysis was read from, when it is a file.
    pub source_path: Option<String>,
    /// `mtime:size` of that file, so a rescan can tell whether to redo the work.
    pub fingerprint: String,
    pub analyzed_generation: i64,
    pub started_at_epoch: Option<i64>,
    pub source_changed: bool,
    /// The published rows trail the indexed source or a refresh is in progress.
    pub replay_stale: bool,
    /// The worker stopped before it could replace these stale rows.
    pub refresh_failed: bool,
    /// Each source's own `SessionSummary`, keyed by `source_key`. `Some`
    /// only for a worker pass (one with a `turn_row_store`) over an
    /// evidence-cohort agent — see [`stream_vendor_with_hooks`]. The
    /// drilldown's rows-replay path reads this back (persisted as
    /// `source_summaries_json`) to rebuild per-source metrics without a
    /// transcript.
    source_summaries: Option<BTreeMap<String, PublishedSource>>,
}

/// Keep the original summary fields readable by older Desktop builds.
/// Turn rows omit the text weights and request context used to allocate prices.
#[derive(Clone, serde::Serialize)]
struct PublishedSource {
    #[serde(flatten)]
    summary: SessionSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<BTreeMap<String, ModelTokens>>,
}

impl SessionAnalysis {
    /// The empty result for a session whose transcript could not be located or
    /// read. Deliberately not an error: a transcript the user deleted is an
    /// ordinary state, and the view has an empty state for it.
    pub fn unavailable() -> SessionAnalysis {
        SessionAnalysis {
            metrics: None,
            summary: None,
            cost: None,
            top_level_cost: None,
            subagents_cost: None,
            inclusive_tokens: None,
            subagents_tokens: None,
            efficiency: None,
            models: Vec::new(),
            model_runs: Vec::new(),
            inclusive_model_breakdown: HashMap::new(),
            inclusive_pricing_breakdown: HashMap::new(),
            orchestration: None,
            source_path: None,
            fingerprint: MISSING_FINGERPRINT.to_string(),
            analyzed_generation: 0,
            started_at_epoch: None,
            source_changed: false,
            replay_stale: false,
            refresh_failed: false,
            source_summaries: None,
        }
    }

    /// The cache record for this analysis, when there is anything to cache.
    pub fn record(&self, key: &SessionKey) -> Option<AnalysisRecord> {
        self.metrics.as_ref()?;
        if self.source_changed {
            return None;
        }
        let revisions = projection_revisions();
        // `initial_context` sits on `metrics` (see `analyze_for_evidence`,
        // which grafts the parent's own breakdown onto the merged pass), so
        // this reads the same value on both the worker and legacy paths.
        let initial_context_json = self
            .metrics
            .as_ref()
            .and_then(|metrics| metrics.initial_context.as_ref())
            .and_then(|breakdown| serde_json::to_string(breakdown).ok());
        // `None` on every path except a worker pass over an evidence-cohort
        // agent — see `Self::source_summaries`'s doc comment.
        let source_summaries_json = self
            .source_summaries
            .as_ref()
            .and_then(|summaries| serde_json::to_string(summaries).ok());
        let provider_hints_json = self.source_summaries.as_ref().and_then(|summaries| {
            let mut hints: Vec<ProviderHint> = Vec::new();
            for hint in summaries
                .values()
                .flat_map(|source| &source.summary.provider_hints)
            {
                if hints.len() == MAX_PROVIDER_HINTS {
                    break;
                }
                if !hints.contains(hint) {
                    hints.push(hint.clone());
                }
            }
            serde_json::to_string(&hints).ok()
        });
        Some(AnalysisRecord {
            key: key.clone(),
            model_breakdown_json: serde_json::to_string(&self.inclusive_model_breakdown)
                .unwrap_or_else(|_| "{}".to_string()),
            // Full reads and resumed reads must publish identical JSON.
            pricing_breakdown_json: serde_json::to_string(
                &self
                    .inclusive_pricing_breakdown
                    .iter()
                    .collect::<BTreeMap<_, _>>(),
            )
            .unwrap_or_else(|_| "{}".to_string()),
            inclusive_models_json: serde_json::to_string(&self.model_runs)
                .unwrap_or_else(|_| "[]".to_string()),
            initial_context_json,
            source_summaries_json,
            provider_hints_json,
            source_fingerprint: self.fingerprint.clone(),
            pricing_generation: pricing_generation() as i64,
            analyzed_generation: self.analyzed_generation,
            parser_revision: revisions.parser_revision,
            analyzer_revision: revisions.analyzer_revision,
            metrics_schema_revision: revisions.metrics_schema_revision,
        })
    }
}

/// Merge per-model token breakdowns. Sum each model's counts across every
/// breakdown. A model that both the parent and a sub-agent use adds its
/// counts. No sub-agent spend is lost.
fn merge_model_breakdowns<'a>(
    breakdowns: impl IntoIterator<Item = &'a HashMap<String, ModelTokens>>,
) -> HashMap<String, ModelTokens> {
    let mut merged: HashMap<String, ModelTokens> = HashMap::new();
    for breakdown in breakdowns {
        for (model, tokens) in breakdown {
            let entry = merged.entry(model.clone()).or_default();
            entry.input_tokens += tokens.input_tokens;
            entry.output_tokens += tokens.output_tokens;
            entry.cache_read_tokens += tokens.cache_read_tokens;
            entry.cache_creation_tokens += tokens.cache_creation_tokens;
            entry.cache_creation_1h_tokens += tokens.cache_creation_1h_tokens;
        }
    }
    merged
}

/// Sum billable tokens across every model in one breakdown.
///
/// The sum matches the `billable_*` fields the engine computes on
/// `SessionMetrics` for a single transcript. Use this function for a
/// breakdown that spans more than one transcript, such as a merged
/// sub-agent breakdown.
fn sum_billable_tokens(breakdown: &HashMap<String, ModelTokens>) -> BillableTokens {
    let mut sum = BillableTokens::default();
    for tokens in breakdown.values() {
        sum.input_tokens += tokens.input_tokens;
        sum.output_tokens += tokens.output_tokens;
        sum.cache_read_tokens += tokens.cache_read_tokens;
        sum.cache_creation_tokens += tokens.cache_creation_tokens;
    }
    sum
}

/// Fingerprint stood in for a source with no file behind it (a vendor database,
/// an inline label). Such a source is never cache-skipped: it re-analyzes every
/// pass, because there is no cheap way to tell whether it changed.
pub const MISSING_FINGERPRINT: &str = "-";

/// This version invalidates cached values when the analysis cache contract changes.
const ANALYSIS_FINGERPRINT_VERSION: u8 = 3;

/// `mtime:size` of a transcript file, or [`MISSING_FINGERPRINT`].
pub fn fingerprint_of(source: &SessionSource) -> String {
    let SessionSource::File(path) = source else {
        return MISSING_FINGERPRINT.to_string();
    };
    if let Some(fingerprint) = bundle_fingerprint(path) {
        return fingerprint;
    }
    fingerprint_of_path(path)
}

fn fingerprint_of_path(path: &std::path::Path) -> String {
    let Ok(metadata) = std::fs::metadata(path) else {
        return MISSING_FINGERPRINT.to_string();
    };
    let mtime = metadata
        .modified()
        .ok()
        .and_then(system_time_nanos)
        .unwrap_or(0);
    format!("{mtime}:{}", metadata.len())
}

/// Fingerprint the parent transcript and all current sub-agent transcripts.
pub(crate) async fn fingerprint_with_subagents(
    agent: AgentKind,
    session_id: &str,
    wsl_distro: Option<&str>,
    source: &SessionSource,
) -> String {
    let mut subagent_paths = Explorers::DISK
        .list_subagents_in_environment(&agent, session_id, wsl_distro)
        .await;
    subagent_paths.sort();
    combined_fingerprint(agent, source, &subagent_paths)
}

fn system_time_nanos(time: std::time::SystemTime) -> Option<i128> {
    match time.duration_since(std::time::UNIX_EPOCH) {
        Ok(duration) => i128::try_from(duration.as_nanos()).ok(),
        Err(error) => i128::try_from(error.duration().as_nanos())
            .ok()
            .map(|nanos| -nanos),
    }
}

fn bundle_fingerprint(path: &std::path::Path) -> Option<String> {
    let file_name = path.file_name()?.to_str()?;
    let mut paths = if path
        .ancestors()
        .any(|ancestor| ancestor.file_name().is_some_and(|name| name == ".cline"))
    {
        let root = path
            .ancestors()
            .find(|ancestor| ancestor.file_name().is_some_and(|name| name == ".cline"))?;
        let directory = path.parent()?;
        let database = root.join("data/db/sessions.db");
        let mut paths = vec![path.to_path_buf()];
        paths.extend(
            antiburn_local::discovery::native_companion_database_paths(&database)
                .ok()
                .into_iter()
                .flatten(),
        );
        let session_id = file_name.strip_suffix(".json").unwrap_or(file_name);
        paths.push(directory.join(format!("{session_id}.messages.json")));
        if let Ok(connection) = antiburn_local::discovery::open_native_companion_database(&database)
            && let Ok(mut statement) = connection.prepare(
            "SELECT agent_id, parent_session_id, messages_path FROM sessions WHERE is_subagent = 1",
        ) && let Ok(rows) = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, String>(2)?,
            ))
        }) {
            for row in rows.flatten() {
                let (_agent_id, parent_session_id, messages_path) = row;
                let referenced = std::path::Path::new(&messages_path);
                if parent_session_id.as_deref() == Some(session_id)
                    || referenced.parent() == Some(directory)
                {
                    paths.push(std::path::PathBuf::from(messages_path));
                }
            }
        }
        if let Some(state) = database_state(&database, &format!("cline:{session_id}")) {
            paths.push(state);
        }
        paths
    } else if file_name == "session.json" {
        vec![path.to_path_buf(), path.parent()?.join("messages.jsonl")]
    } else if file_name == "events.jsonl"
        && path
            .parent()?
            .parent()?
            .file_name()
            .and_then(|name| name.to_str())
            == Some("session-state")
    {
        let database = path.parent()?.parent()?.join("session-store.db");
        let mut paths = vec![path.to_path_buf()];
        paths.extend(
            antiburn_local::discovery::native_companion_database_paths(&database)
                .ok()
                .into_iter()
                .flatten(),
        );
        let session_id = path.parent()?.file_name()?.to_string_lossy();
        if let Some(state) = database_state(&database, &format!("copilot:{session_id}")) {
            paths.push(state);
        }
        paths
    } else if path.extension().and_then(|extension| extension.to_str()) == Some("json")
        && path.parent()?.file_name().and_then(|name| name.to_str()) == Some("cli")
    {
        vec![path.to_path_buf(), path.with_extension("jsonl")]
    } else {
        return None;
    };
    paths.sort();
    paths.dedup();
    let parts: Vec<_> = paths
        .iter()
        .map(
            |path| match path.to_string_lossy().strip_prefix("sqlite-state:") {
                Some(state) => (path.to_string_lossy().into_owned(), state.to_owned()),
                None => (
                    path.to_string_lossy().into_owned(),
                    fingerprint_of_path(path),
                ),
            },
        )
        .collect();
    serde_json::to_string(&parts)
        .ok()
        .map(|value| format!("bundle-v1:{value}"))
}

fn database_state(database: &std::path::Path, scope: &str) -> Option<std::path::PathBuf> {
    let connection = antiburn_local::discovery::open_native_companion_database(database).ok()?;
    let (query, parameter) = scope.split_once(':')?;
    let state = match query {
        "cline" => connection
            .prepare(
                "SELECT session_id, status, model, agent_id, parent_session_id,
                        is_subagent, messages_path
                   FROM sessions
                  WHERE session_id = ?1 OR parent_session_id = ?1
                     OR messages_path LIKE ?2
                  ORDER BY session_id",
            )
            .ok()?
            .query_map(
                rusqlite::params![parameter, format!("%/{parameter}/%")],
                |row| {
                    Ok(vec![
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, Option<String>>(4)?.unwrap_or_default(),
                        row.get::<_, i64>(5)?.to_string(),
                        row.get::<_, String>(6)?,
                    ])
                },
            )
            .ok()?
            .collect::<rusqlite::Result<Vec<_>>>()
            .ok()?,
        "copilot" => {
            let mut state = Vec::new();
            let identity = connection
                .query_row(
                    "SELECT session_id, shutdown_model FROM sessions WHERE session_id = ?1",
                    [parameter],
                    |row| Ok(vec![row.get::<_, String>(0)?, row.get::<_, String>(1)?]),
                )
                .ok()?;
            state.push(identity);
            let mut statement = connection
                .prepare(
                    "SELECT request_id, agent_id, parent_tool_call_id, model,
                            input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
                       FROM request_usage WHERE session_id = ?1 ORDER BY request_id",
                )
                .ok()?;
            let rows = statement
                .query_map([parameter], |row| {
                    Ok(vec![
                        row.get::<_, String>(0)?,
                        row.get::<_, Option<String>>(1)?.unwrap_or_default(),
                        row.get::<_, Option<String>>(2)?.unwrap_or_default(),
                        row.get::<_, String>(3)?,
                        row.get::<_, u64>(4)?.to_string(),
                        row.get::<_, u64>(5)?.to_string(),
                        row.get::<_, u64>(6)?.to_string(),
                        row.get::<_, u64>(7)?.to_string(),
                    ])
                })
                .ok()?
                .collect::<rusqlite::Result<Vec<_>>>()
                .ok()?;
            state.extend(rows);
            state
        }
        _ => return None,
    };
    Some(std::path::PathBuf::from(format!(
        "sqlite-state:{}{}",
        query,
        serde_json::to_string(&state).ok()?
    )))
}

/// Build one stable fingerprint from a parent and its sorted child paths.
fn combined_fingerprint(
    agent: AgentKind,
    source: &SessionSource,
    subagent_paths: &[std::path::PathBuf],
) -> String {
    combined_fingerprint_from_parent(agent, fingerprint_of(source), subagent_paths)
}

fn combined_fingerprint_from_parent(
    agent: AgentKind,
    parent_fingerprint: String,
    subagent_paths: &[std::path::PathBuf],
) -> String {
    if parent_fingerprint == MISSING_FINGERPRINT {
        return parent_fingerprint;
    }

    let parts = std::iter::once(("parent".to_string(), parent_fingerprint)).chain(
        subagent_paths.iter().map(|path| {
            (
                path.to_string_lossy().into_owned(),
                fingerprint_of(&SessionSource::File(path.clone())),
            )
        }),
    );
    let mut parts = parts.collect::<Vec<_>>();
    if agent == AgentKind::Claude {
        for path in subagent_paths {
            let Ok(fingerprint) = claude_sidecar_fingerprint(path) else {
                return MISSING_FINGERPRINT.to_string();
            };
            parts.push((
                path.with_extension("meta.json")
                    .to_string_lossy()
                    .into_owned(),
                fingerprint,
            ));
        }
    }
    serde_json::to_string(&parts)
        .map(|fingerprint| format!("v{ANALYSIS_FINGERPRINT_VERSION}:{fingerprint}"))
        .unwrap_or_else(|_| MISSING_FINGERPRINT.to_string())
}

/// The path of a file-backed source.
pub fn source_path(source: &SessionSource) -> Option<String> {
    match source {
        SessionSource::File(path) => Some(path.to_string_lossy().to_string()),
        _ => None,
    }
}

/// Locate one session's transcript, honoring the environment it ran in.
pub async fn locate(
    agent: AgentKind,
    session_id: &str,
    wsl_distro: Option<&str>,
) -> Option<SessionSource> {
    Explorers::DISK
        .locate_session_source_in_environment(&agent, session_id, wsl_distro)
        .await
}

/// Resolve the source of an indexed session. Native OpenCode rows keep their
/// database binding when the provider ID also exists in another store.
pub(crate) async fn locate_indexed_session_source(
    agent: AgentKind,
    record: &crate::store::SessionRecord,
) -> Option<SessionSource> {
    if record.wsl_distro.is_none()
        && let Some(format) = crate::store::native_opencode_sqlite_format(
            &record.key,
            &record.source_kind,
            &record.source_label,
        )
    {
        return locate_opencode_database(
            record.key.provider_session_id(),
            format,
            &record.activity_cursor,
        )
        .await;
    }
    locate(agent, &record.key.session_id, record.wsl_distro.as_deref()).await
}

/// Reopen the selected local Cursor source. The access checks use SQLite,
/// so run them on a blocking worker, including checks during path decoding.
pub(crate) async fn locate_cursor_claim(
    store: crate::store::Store,
    label: String,
    session_id: String,
    parent: Option<String>,
) -> Result<SessionSource, antiburn_local::discovery::agents::cursor::ClaimError> {
    use antiburn_local::discovery::agents::cursor::{ClaimError, try_claimed_source};
    let runtime = tokio::runtime::Handle::current();
    tokio::task::spawn_blocking(move || {
        let policy = store
            .repository_policy_snapshot()
            .map_err(|_| ClaimError::Missing)?;
        let access = crate::scan::project_access_snapshot(&store, &policy);
        runtime.block_on(try_claimed_source(
            &label,
            &session_id,
            &access,
            parent.as_deref(),
        ))
    })
    .await
    .map_err(|_| ClaimError::Missing)?
}

/// Resolve a native OpenCode session in the admitted database. A missing or
/// replaced database must not redirect a read to another profile with the same ID.
/// An older row without a database binding can still show its cached history.
pub(crate) async fn locate_opencode_database(
    session_id: &str,
    format: SourceFormat,
    activity_cursor: &str,
) -> Option<SessionSource> {
    let binding = OpenCodeDatabaseBinding::from_activity_cursor(activity_cursor, session_id)?;
    let session_id = session_id.to_owned();
    tokio::task::spawn_blocking(move || {
        use antiburn_local::discovery::agents::opencode::db_session_source_format_connection;
        use antiburn_local::discovery::open_native_companion_database;

        if !binding.matches_file() {
            return None;
        }
        let connection = open_native_companion_database(&binding.database_path).ok()?;
        let snapshot = connection.unchecked_transaction().ok()?;
        if db_session_source_format_connection(&snapshot, &session_id) != Some(format)
            || !binding.matches_file()
        {
            return None;
        }
        Some(SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: binding.database_path,
            session_id,
            source_format: Some(format),
        })
    })
    .await
    .ok()
    .flatten()
}

/// Shape a located source into the raw payload the analysis layer reads.
pub(crate) async fn raw_source(agent: AgentKind, source: &SessionSource) -> Option<RawSource> {
    raw_source_with_format(agent, source, source_format(agent, source)).await
}

async fn raw_source_with_format(
    agent: AgentKind,
    source: &SessionSource,
    format: SourceFormat,
) -> Option<RawSource> {
    if agent == AgentKind::Cline && format == SourceFormat::ClineMessagesContractV1 {
        let SessionSource::File(manifest_path) = source else {
            return None;
        };
        let session_id = manifest_path.file_stem()?.to_str()?;
        let directory = manifest_path.parent()?;
        return Some(RawSource::ClineBundle {
            db_path: cline_database_path(manifest_path)?,
            manifest_path: manifest_path.clone(),
            messages_path: directory.join(format!("{session_id}.messages.json")),
        });
    }
    if agent == AgentKind::Kiro && format == SourceFormat::KiroCliV2Bundle {
        let SessionSource::File(metadata_path) = source else {
            return None;
        };
        return Some(RawSource::KiroCliV2Bundle {
            metadata_path: metadata_path.clone(),
            messages_path: metadata_path.with_extension("jsonl"),
        });
    }
    if agent == AgentKind::Kiro && format == SourceFormat::KiroCliV3Bundle {
        let SessionSource::File(metadata_path) = source else {
            return None;
        };
        return Some(RawSource::KiroCliV3Bundle {
            metadata_path: metadata_path.clone(),
            messages_path: metadata_path.parent()?.join("messages.jsonl"),
        });
    }
    if agent == AgentKind::Copilot && format == SourceFormat::CopilotCliJsonl {
        let SessionSource::File(events_path) = source else {
            return None;
        };
        let state_root = events_path.parent()?.parent()?;
        return Some(RawSource::CopilotCliBundle {
            events_path: events_path.clone(),
            db_path: state_root.join("session-store.db"),
        });
    }
    match source {
        SessionSource::File(path) => Some(RawSource::File(path.clone())),
        SessionSource::Inline { content, .. } => Some(RawSource::Jsonl(content.clone())),
        SessionSource::ProviderDb {
            agent: AgentKind::OpenCode | AgentKind::Antigravity,
            db_path,
            ..
        } => Some(RawSource::Sqlite(db_path.clone())),
        SessionSource::ProviderDb {
            agent: AgentKind::Windsurf,
            db_path,
            ..
        } if path_has_component(db_path, "devin") => Some(RawSource::Sqlite(db_path.clone())),
        SessionSource::ProviderDb { .. } => {
            session_source_content(source).await.map(RawSource::Jsonl)
        }
    }
}

/// Select the source contract while discovery still identifies its route.
/// Readers use this value and use `RawSource` only for I/O.
pub(crate) fn source_format(agent: AgentKind, source: &SessionSource) -> SourceFormat {
    match (agent, source) {
        (AgentKind::Claude, _) => SourceFormat::ClaudeJsonl,
        (AgentKind::Codex, _) => SourceFormat::CodexRolloutJsonl,
        (AgentKind::Pi, _) => SourceFormat::PiV3Jsonl,
        (AgentKind::Omp, _) => SourceFormat::OmpV3Jsonl,
        (
            AgentKind::OpenCode,
            SessionSource::ProviderDb {
                source_format: Some(format),
                ..
            },
        ) => *format,
        (
            AgentKind::OpenCode,
            SessionSource::Inline {
                source_format: Some(format),
                ..
            },
        ) => *format,
        (AgentKind::OpenCode, SessionSource::ProviderDb { .. }) => SourceFormat::Uncharacterized,
        (AgentKind::OpenCode, _) => SourceFormat::OpenCodeJsonl,
        (AgentKind::Cursor, SessionSource::ProviderDb { db_path, .. })
            if db_path
                .components()
                .any(|component| component.as_os_str() == "chats") =>
        {
            SourceFormat::CursorChatStoreDb
        }
        (AgentKind::Cursor, SessionSource::ProviderDb { .. }) => SourceFormat::CursorCliStoreDb,
        (AgentKind::Cursor, SessionSource::File(path))
            if path.extension().and_then(|value| value.to_str()) == Some("json")
                && path
                    .components()
                    .any(|component| component.as_os_str() == "chatSessions") =>
        {
            SourceFormat::CursorLegacyChatJson
        }
        (AgentKind::Cursor, SessionSource::File(_)) => SourceFormat::CursorCliAgentJsonl,
        (AgentKind::Cursor, SessionSource::Inline { label, .. })
            if label.starts_with("cursor-desktop:") =>
        {
            SourceFormat::CursorIdeComposer
        }
        (AgentKind::Cursor, SessionSource::Inline { label, .. })
            if label.starts_with("cursor-store:")
                && std::path::Path::new(label.trim_start_matches("cursor-store:"))
                    .components()
                    .any(|component| component.as_os_str() == "chats") =>
        {
            SourceFormat::CursorChatStoreDb
        }
        (AgentKind::Cursor, SessionSource::Inline { label, .. })
            if label.starts_with("cursor-store:") =>
        {
            SourceFormat::CursorCliStoreDb
        }
        (AgentKind::Cursor, SessionSource::Inline { .. }) => SourceFormat::CursorCliAgentJsonl,
        (AgentKind::Antigravity, SessionSource::ProviderDb { .. }) => {
            SourceFormat::AntigravitySqlite
        }
        (AgentKind::Antigravity, SessionSource::File(path))
            if path.extension().and_then(|value| value.to_str()) == Some("jsonl") =>
        {
            SourceFormat::AntigravityBrainJsonl
        }
        (AgentKind::Antigravity, SessionSource::File(path))
            if path.to_string_lossy().contains("chatSessions") =>
        {
            SourceFormat::AntigravityWorkspaceChatJson
        }
        (AgentKind::Antigravity, _) => SourceFormat::AntigravityCascadeJson,
        (AgentKind::Copilot, SessionSource::File(path))
            if path.file_name().and_then(|name| name.to_str()) == Some("events.jsonl")
                && path
                    .parent()
                    .and_then(|parent| parent.parent())
                    .is_some_and(|root| {
                        root.file_name().and_then(|name| name.to_str()) == Some("session-state")
                    }) =>
        {
            SourceFormat::CopilotCliJsonl
        }
        (AgentKind::Copilot, _) => SourceFormat::CopilotIdeChatJson,
        (AgentKind::AmpCode, SessionSource::File(path)) if is_amp_file_changes_path(path) => {
            SourceFormat::AmpFileChanges
        }
        (AgentKind::AmpCode, SessionSource::File(path)) if is_amp_thread_path(path) => {
            SourceFormat::AmpThreadJson
        }
        (AgentKind::Windsurf, SessionSource::File(path)) => {
            let path = path.to_string_lossy().to_ascii_lowercase();
            if path.ends_with(".pb") && path.contains("/.codeium/windsurf/cascade/") {
                SourceFormat::WindsurfCascadeProtobuf
            } else if path.contains("/workspacestorage/") && path.contains("/chatsessions/") {
                SourceFormat::WindsurfWorkspaceJson
            } else {
                // Mirror roots are configured by the embedding application,
                // so their path is not a stable part of the contract.
                SourceFormat::WindsurfMirrorJson
            }
        }
        (AgentKind::Windsurf, SessionSource::ProviderDb { db_path, .. })
            if path_has_component(db_path, "devin") =>
        {
            SourceFormat::DevinLocalSqlite
        }
        (AgentKind::Windsurf, SessionSource::Inline { label, .. })
            if label.starts_with("windsurf-mirror:") =>
        {
            SourceFormat::WindsurfMirrorJson
        }
        (AgentKind::Cline, SessionSource::File(path))
            if path
                .parent()
                .and_then(|parent| parent.parent())
                .is_some_and(|sessions| {
                    matches!(
                        sessions.file_name().and_then(|name| name.to_str()),
                        Some("sessions") | Some("tasks")
                    )
                })
                && path
                    .ancestors()
                    .any(|ancestor| ancestor.file_name().is_some_and(|name| name == ".cline"))
                && path
                    .file_stem()
                    .and_then(|name| name.to_str())
                    .is_some_and(|id| {
                        path.file_name().and_then(|name| name.to_str())
                            == Some(&format!("{id}.json"))
                    }) =>
        {
            SourceFormat::ClineMessagesContractV1
        }
        (AgentKind::Cline, _) => SourceFormat::ClineSessionJson,
        (AgentKind::Kiro, SessionSource::File(path)) if is_kiro_crew_session_path(path) => {
            SourceFormat::KiroCrewJsonl
        }
        (AgentKind::Kiro, SessionSource::File(path)) => {
            if let Some((format, messages)) = kiro_cli_bundle(path)
                && messages.is_file()
            {
                format
            } else if path.extension().and_then(|extension| extension.to_str()) == Some("chat") {
                SourceFormat::KiroChat
            } else {
                SourceFormat::KiroSessionJson
            }
        }
        (AgentKind::Kiro, _) => SourceFormat::KiroSessionJson,
        _ => SourceFormat::Uncharacterized,
    }
}

pub(crate) fn kiro_cli_bundle(
    path: &std::path::Path,
) -> Option<(SourceFormat, std::path::PathBuf)> {
    let parent = path.parent()?;
    if parent.file_name()?.to_str()? == "cli"
        && path.extension().and_then(|extension| extension.to_str()) == Some("json")
        && is_uuid(path.file_stem()?.to_str()?)
    {
        return Some((SourceFormat::KiroCliV2Bundle, path.with_extension("jsonl")));
    }
    if path.file_name()?.to_str()? == "session.json"
        && parent
            .file_name()?
            .to_str()?
            .strip_prefix("sess_")
            .is_some_and(is_uuid)
    {
        return Some((SourceFormat::KiroCliV3Bundle, parent.join("messages.jsonl")));
    }
    None
}

fn cline_database_path(manifest_path: &std::path::Path) -> Option<std::path::PathBuf> {
    manifest_path
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == ".cline"))
        .map(|root| root.join("data").join("db").join("sessions.db"))
}

fn is_amp_thread_path(path: &std::path::Path) -> bool {
    let path = normalized_path(path);
    path.contains("/.local/share/amp/threads/")
        || path.contains("/appdata/roaming/amp/threads/")
        || path.contains("/.amp/threads/")
}

fn is_amp_file_changes_path(path: &std::path::Path) -> bool {
    normalized_path(path).contains("/.amp/file-changes/")
}

fn normalized_path(path: &std::path::Path) -> String {
    format!("/{}/", path.to_string_lossy().replace('\\', "/")).to_ascii_lowercase()
}

fn path_has_component(path: &std::path::Path, expected: &str) -> bool {
    normalized_path(path)
        .split('/')
        .any(|component| component == expected)
}

/// A Kiro Crew session log: a `.jsonl` directly under `~/.kiro/crew/sessions/`,
/// excluding cron worker logs (`cron_*`), lock files, and the `.index/` subtree.
fn is_kiro_crew_session_path(path: &std::path::Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    if !name.ends_with(".jsonl") || name.starts_with("cron_") || name.starts_with('.') {
        return false;
    }
    path.parent()
        .is_some_and(|parent| normalized_path(parent).ends_with("/.kiro/crew/sessions/"))
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

fn claim_file(path: &std::path::Path) -> anyhow::Result<SourceClaim> {
    let mut file = std::fs::File::open(path)?;
    let stat = SourceStat::from_open_std_file(&file)
        .ok_or_else(|| anyhow::anyhow!("cannot read source metadata"))?;
    let mut head = Vec::new();
    file.by_ref()
        .take(antiburn_local::discovery::source_version::FINGERPRINT_HEAD_BYTES as u64)
        .read_to_end(&mut head)?;
    Ok(SourceClaim::from_fingerprint_inputs(&FingerprintInputs {
        stat,
        head_hash: Some(antiburn_local::discovery::source_version::head_hash_of(
            &head,
        )),
    }))
}

fn inline_fingerprint(content: &str) -> String {
    antiburn_local::discovery::source_version::inline_source_fingerprint(content)
}

/// No-op `after_claim` hook for [`stream_vendor_with_delivery`]. Production
/// callers (`analyze_for_evidence`) have no reason to observe a source's
/// claim as it streams; a test that does inject its own hook directly
/// instead, through [`stream_vendor_with_claim_hook`].
fn no_after_claim(_: usize, _: &std::path::Path) {}

// `stream_vendor` and `stream_vendor_with_claim_hook` have no production
// caller left: the drilldown's live-parse fallback (`analyze_subagent`) is
// gone, and every remaining caller is test scaffolding for
// `stream_vendor_with_hooks`'s streaming contract — see the `save_analysis`
// precedent for the same treatment. `stream_vendor_with_hooks` itself stays
// outside `#[cfg(test)]`: `analyze_for_evidence` still calls it directly in
// production.
#[cfg(test)]
fn stream_vendor(inputs: &[SessionInput], cancel: &CancelFlag) -> StreamOutcome {
    stream_vendor_with_claim_hook(inputs, cancel, &no_after_claim)
}

#[cfg(test)]
fn stream_vendor_with_claim_hook(
    inputs: &[SessionInput],
    cancel: &CancelFlag,
    after_claim: &dyn Fn(usize, &std::path::Path),
) -> StreamOutcome {
    stream_vendor_with_hooks(inputs, &|| cancel.cancelled(), after_claim, None, None)
}

/// Every source's evidence-streaming contract. Total: an
/// uncharacterized vendor (Cursor, Antigravity, or any generic-JSONL agent)
/// still gets a real `SourceCapabilities` profile — an honest, mostly- or
/// fully-unset one — so it takes the same streaming path as every other
/// vendor instead of a separate, uncharacterized fallback. `published_status`
/// (insights_worker.rs) is what turns an unset profile into the terminal
/// `Unsupported` state; this function's job is only to describe the source,
/// never to decide whether it is good enough.
fn adapter_supports_provider_db(agent: &str, source_format: SourceFormat) -> bool {
    (agent == "opencode"
        && matches!(
            source_format,
            SourceFormat::OpenCodeSqliteV1 | SourceFormat::OpenCodeSqliteV2
        ))
        || agent == "antigravity"
        || (agent == "windsurf" && source_format == SourceFormat::DevinLocalSqlite)
}

/// One child input's contribution to the parent's folded coverage, kept
/// apart from the parent's own residual until the fold at the end of
/// [`stream_vendor_with_hooks`]. `Unreadable` marks a discovered child this
/// pass could not read; `Coverage` carries that child's own residual.
enum ChildFold {
    Coverage(
        Box<SessionEvidenceAccumulator>,
        Option<antiburn_local::discovery::SubagentMeta>,
    ),
    Unreadable,
}

/// The bootstrap [`StreamSnapshot`] for a file source with no valid stored
/// resume yet: offset zero (so the adapter reads the whole source from the
/// start, like `visit_claimed`), fresh adapter state, and fresh metrics and
/// evidence. `None` when the adapter has no bootstrap state at all — it
/// does not support resume — so the caller reads fully through
/// `visit_claimed` instead.
///
/// Still worth attempting on a full read forced by something other than a
/// missing snapshot (a tail rewrite, or a resumed visit that failed
/// partway): passing a fresh, offset-zero snapshot to
/// `visit_claimed_resumed` gives the same read as `visit_claimed` while
/// still producing a real `AdapterResume` for the next pass — see
/// `SessionReader::visit_claimed_resumed`'s doc comment.
fn bootstrap_snapshot(
    adapter: &dyn SessionReader,
    agent: &str,
    session_id: &str,
    kind: SourceKind,
    capabilities: SourceCapabilities,
) -> Option<StreamSnapshot> {
    let adapter_state = adapter.empty_resume_state()?;
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: agent.to_owned(),
        session_id: session_id.to_owned(),
        kind,
        capabilities,
    });
    Some(StreamSnapshot {
        revision: RESUME_SNAPSHOT_REVISION,
        resume: ResumePoint::default(),
        adapter: adapter_state,
        metrics: SessionMetricsAccumulator::new(agent, session_id),
        evidence: EvidenceSnapshot {
            record: evidence.coverage_record(),
            resume: EvidenceResumeState::default(),
        },
        next_turn_index: 0,
        tool_result_observations_json: Vec::new(),
        native_tool_result_conflicts: Vec::new(),
        tool_result_observations_complete: true,
        user_messages_json: Vec::new(),
        user_message_conflicts: Vec::new(),
        user_messages_complete: true,
        native_evidence_json: Vec::new(),
        native_evidence_complete: true,
        native_admission_failure_json: None,
    })
}

/// The [`StreamSnapshot`] to attempt `visit_claimed_resumed` with for one
/// file source, and whether it came from a genuine stored resume (`true`)
/// or [`bootstrap_snapshot`] (`false`). `None` when `bootstrap_snapshot`
/// itself would return `None` — the adapter does not support resume at
/// all — so the caller reads fully through `visit_claimed` instead,
/// exactly as before this change.
fn stream_snapshot_to_attempt(
    store: &dyn TurnRowStore,
    adapter: &dyn SessionReader,
    agent: &str,
    session_id: &str,
    kind: SourceKind,
    capabilities: SourceCapabilities,
    current_revisions: &ResumeRevisions,
) -> Option<(StreamSnapshot, bool)> {
    let stored_snapshot = store
        .read_resume(session_id)
        .ok()
        .flatten()
        .filter(|stored| current_revisions.matches(stored))
        .and_then(|stored| StreamSnapshot::decode(&stored.snapshot).ok())
        .filter(StreamSnapshot::is_current);
    if let Some(snapshot) = stored_snapshot {
        return Some((snapshot, true));
    }
    Some((
        bootstrap_snapshot(adapter, agent, session_id, kind, capabilities)?,
        false,
    ))
}

/// A [`StoredResume`] for `adapter_resume`, built from `sink`'s own
/// metrics, evidence, and row-index state — see [`CompositeSink::snapshot`].
/// `None` when `sink` cannot publish yet (the same rule
/// [`CompositeSink::snapshot`] itself uses).
fn stored_resume(
    sink: &CompositeSink,
    adapter_resume: AdapterResume,
    current_revisions: &ResumeRevisions,
    source_fingerprint: String,
) -> Option<StoredResume> {
    let snapshot = sink.snapshot(adapter_resume)?;
    Some(StoredResume {
        snapshot: snapshot.encode(),
        snapshot_revision: current_revisions.snapshot_revision,
        parser_revision: current_revisions.parser_revision,
        analyzer_revision: current_revisions.analyzer_revision,
        metrics_schema_revision: current_revisions.metrics_schema_revision,
        evidence_schema_revision: current_revisions.evidence_schema_revision,
        coverage_schema_revision: current_revisions.coverage_schema_revision,
        source_fingerprint,
    })
}

/// The result of [`delete_then_full_read`]'s retry: the read outcome, the
/// resume it produced (if any), and — only when the bootstrap path won —
/// the sink that now holds this pass's rows and metrics for the source,
/// which the caller must swap in for its own accumulator.
struct FullReadRetry {
    outcome: anyhow::Result<VisitOutcome>,
    resume: Option<AdapterResume>,
    sink: Option<CompositeSink>,
}

/// The per-source values [`delete_then_full_read`] needs to build both a
/// bootstrap [`StreamSnapshot`] and a fresh [`TurnRowSink`] for it,
/// grouped so the retry helper stays under the argument-count lint.
#[derive(Clone, Copy)]
struct SourceContext {
    kind: SourceKind,
    capabilities: SourceCapabilities,
    scope: Option<TurnScope>,
}

/// Drops a source's rows already flushed this pass under the claim fence,
/// then reads it again in full from the start. Used whenever a resumed
/// visit's own rows can no longer be trusted for the rest of this pass:
/// its own tail check caught a mid-stream rewrite, or the adapter failed
/// partway through and left an unknown amount flushed. Either way the
/// retried full read must start a fresh row sequence, not join whatever
/// the resumed attempt already wrote. A delete failure fails the whole
/// pass, the same as any other unreadable parent.
///
/// The retry itself first tries [`bootstrap_snapshot`] through
/// `visit_claimed_resumed`, the same fresh-offset-zero approach the very
/// first pass over a source uses, so a source forced back to a full read
/// still comes out of this pass resumable next time instead of costing
/// another full read on top. Only when that bootstrap attempt itself
/// fails (or the adapter has no bootstrap state at all) does this fall
/// back to the plain `visit_claimed` that never produces a resume.
fn delete_then_full_read(
    store: &Arc<dyn TurnRowStore>,
    adapter: &dyn SessionReader,
    input: &SessionInput,
    claim: &SourceClaim,
    context: SourceContext,
    cancelled: &dyn Fn() -> bool,
    accumulator: &mut CompositeSink,
) -> Result<FullReadRetry, StreamOutcome> {
    if store.delete_rows_for_source(&input.session_id).is_err() {
        return Err(StreamOutcome::ParentUnreadable(
            UnreadableReason::RowsDeleteFailed,
        ));
    }
    if let Some(snapshot) = bootstrap_snapshot(
        adapter,
        &input.agent,
        &input.session_id,
        context.kind,
        context.capabilities,
    ) {
        let mut bootstrap_sink = CompositeSink::with_turn_rows(
            SessionMetricsAccumulator::restore(snapshot.metrics.clone()),
            SessionEvidenceAccumulator::from_coverage_record_with_resume(
                snapshot.evidence.record.clone(),
                snapshot.evidence.resume.clone(),
            ),
            TurnRowSink::new(Arc::clone(store), input.session_id.clone(), context.scope)
                .with_start_index(snapshot.next_turn_index),
        );
        bootstrap_sink.restore_tool_result_observations(&snapshot);
        bootstrap_sink.restore_user_messages(&snapshot);
        match adapter.visit_claimed_resumed(input, claim, &snapshot, cancelled, &mut bootstrap_sink)
        {
            Ok(visit) => {
                return Ok(FullReadRetry {
                    outcome: Ok(visit.outcome),
                    resume: visit.resume,
                    sink: Some(bootstrap_sink),
                });
            }
            Err(_) => {
                // The bootstrap attempt may itself have flushed some rows
                // before failing partway through. The plain fallback below
                // must not join them.
                if store.delete_rows_for_source(&input.session_id).is_err() {
                    return Err(StreamOutcome::ParentUnreadable(
                        UnreadableReason::RowsDeleteFailed,
                    ));
                }
            }
        }
    }
    let outcome = adapter.visit_claimed(
        input,
        claim,
        append_only_guarantee(adapter.agent()),
        cancelled,
        accumulator,
    );
    Ok(FullReadRetry {
        outcome,
        resume: None,
        sink: None,
    })
}

#[cfg(test)]
fn stream_vendor_with_hooks(
    inputs: &[SessionInput],
    cancelled: &dyn Fn() -> bool,
    after_claim: &dyn Fn(usize, &std::path::Path),
    database_claim: Option<&str>,
    turn_row_store: Option<Arc<dyn TurnRowStore>>,
) -> StreamOutcome {
    stream_vendor_with_delivery(
        inputs,
        cancelled,
        after_claim,
        database_claim,
        None,
        turn_row_store,
        None,
    )
}

fn new_source_sink(
    agent: &str,
    session_id: &str,
    kind: SourceKind,
    capabilities: SourceCapabilities,
    store: Option<&Arc<dyn TurnRowStore>>,
    scope: Option<TurnScope>,
) -> CompositeSink {
    let metrics = SessionMetricsAccumulator::new(agent, session_id);
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: agent.to_owned(),
        session_id: session_id.to_owned(),
        kind,
        capabilities,
    });
    match store {
        Some(store) => CompositeSink::with_turn_rows(
            metrics,
            evidence,
            TurnRowSink::new(Arc::clone(store), session_id, scope),
        ),
        None => CompositeSink::new(metrics, evidence),
    }
}

fn finish_source_sink(
    sink: &mut CompositeSink,
    outcome: VisitOutcome,
    session_id: &str,
    retain_summary: bool,
    summaries: &mut BTreeMap<String, SessionSummary>,
) -> Result<(), UnreadableReason> {
    sink.observe_source_outcome(outcome);
    if sink.turn_row_write_failed() {
        return Err(UnreadableReason::RowsWriteFailed);
    }
    if retain_summary && let Some(summary) = sink.summary() {
        summaries.insert(session_id.to_owned(), summary.clone());
    }
    Ok(())
}

fn stream_vendor_with_delivery(
    inputs: &[SessionInput],
    cancelled: &dyn Fn() -> bool,
    after_claim: &dyn Fn(usize, &std::path::Path),
    database_claim: Option<&str>,
    indexed_parent_fingerprint: Option<&str>,
    turn_row_store: Option<Arc<dyn TurnRowStore>>,
    signal: Option<&PassSignal>,
) -> StreamOutcome {
    let journal_delivery = signal.is_some_and(|signal| signal.journal_delivery);
    let sidecars = inputs
        .iter()
        .skip(1)
        .filter_map(|input| match (&*input.agent, &input.source) {
            ("claude", RawSource::File(path)) => Some(path),
            _ => None,
        })
        .map(|path| claude_sidecar_fingerprint(path).map(|fingerprint| (path, fingerprint)))
        .collect::<std::io::Result<Vec<_>>>();
    let Ok(sidecars) = sidecars else {
        return StreamOutcome::ParentUnreadable(if cancelled() {
            UnreadableReason::Cancelled
        } else {
            UnreadableReason::ClaimFailed
        });
    };
    let mut metrics_accumulators = Vec::with_capacity(inputs.len());
    // The parent's own residual evidence accumulator, set once index 0
    // streams successfully. Unlike `child_folds`, this never has a later
    // child folded into it in place: the fold that produces the coverage
    // record runs once, at the end, over a clone of this value — see
    // `ChildFold` and the fold below the loop.
    let mut parent_residual: Option<SessionEvidenceAccumulator> = None;
    // Each child's own contribution, kept apart from the parent's residual
    // until the fold at the end, in input order.
    let mut child_folds: Vec<ChildFold> = Vec::new();
    let mut parent_fingerprint = None;
    // Captured only for a worker pass (a `turn_row_store` is given): the
    // point of persisting these is to replay rows later, so a pass with no
    // rows to replay skips the clone. See `SessionAnalysis::source_summaries`.
    let mut source_summaries: BTreeMap<String, SessionSummary> = BTreeMap::new();
    // Every source this pass read through the resume-aware path, and how —
    // see `stream_snapshot_to_attempt`. Threaded to `Store::publish_projections`
    // through `StreamedSession::source_outcomes`.
    let mut source_outcomes: Vec<SourcePublishOutcome> = Vec::new();
    let mut database_children = Vec::new();
    let mut source_roster = Vec::new();
    let mut database_outcome = VisitOutcome::Unvalidated;
    let mut tool_result_observations = Vec::new();
    let mut tool_result_observations_complete = true;
    let current_revisions = resume_revisions();
    for (index, input) in inputs.iter().enumerate() {
        if cancelled() {
            return StreamOutcome::ParentUnreadable(UnreadableReason::Cancelled);
        }
        // Every vendor label now resolves to a real (possibly all-unset)
        // capability profile, so this can never fall through to
        // `StreamOutcome::ParentUnsupported` the way an unrecognized vendor
        // used to; a SQLite source from an adapter without database support is the one
        // remaining path that outcome still covers, further down.
        let kind = SourceKind::from(&input.source);
        let adapter = reader_for_input(input);
        let capabilities = adapter.capabilities(input);
        // Every input after the parent is a discovered child transcript, so
        // its rows get `Delegated` scope from position. The adapter's own
        // `EventSource` flag is not the only source of scope.
        let scope = (index > 0).then_some(TurnScope::Delegated);
        // The turn-row source key is the input's own session id: the parent
        // transcript's id for index 0, a child's own id for every other
        // input. `thread_id` equals `source_key` in this change.
        let mut accumulator = new_source_sink(
            &input.agent,
            &input.session_id,
            kind,
            capabilities,
            turn_row_store.as_ref(),
            scope,
        );
        // Each source's own resume mode and adapter-side resume state,
        // carried from the `RawSource::File` arm below to the point past
        // `accumulator.observe_source_outcome` where `CompositeSink::snapshot`
        // becomes callable. `None` for a source this pass never tried to
        // resume or bootstrap — every non-`File` source, and a `File`
        // source whose adapter does not support resume at all.
        let mut pending_resume: Option<(SourcePublishMode, Option<AdapterResume>, String)> = None;
        let result = match &input.source {
            RawSource::File(path) => {
                let claim = match claim_file(path) {
                    Ok(claim) => claim,
                    Err(_) if cancelled() => {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::Cancelled);
                    }
                    Err(error)
                        if index == 0
                            && error.downcast_ref::<std::io::Error>().is_some_and(|error| {
                                error.kind() == std::io::ErrorKind::NotFound
                            }) =>
                    {
                        return StreamOutcome::ParentMissing;
                    }
                    Err(_) if index == 0 => {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::ClaimFailed);
                    }
                    Err(_) => {
                        child_folds.push(ChildFold::Unreadable);
                        continue;
                    }
                };
                let fingerprint = claim.fingerprint.clone();
                if index == 0
                    && indexed_parent_fingerprint.is_some_and(|expected| expected != fingerprint)
                {
                    log_source_changed("claimed_source_preflight", "fingerprint-mismatch");
                    return StreamOutcome::SourceChanged;
                }
                after_claim(index, path);

                let attempt = turn_row_store.as_ref().and_then(|store| {
                    stream_snapshot_to_attempt(
                        store.as_ref(),
                        adapter,
                        &input.agent,
                        &input.session_id,
                        kind,
                        capabilities,
                        &current_revisions,
                    )
                });
                let outcome = if let (Some(store), Some((snapshot, is_real_resume))) =
                    (turn_row_store.as_ref(), attempt)
                {
                    let mut resumed = CompositeSink::with_turn_rows(
                        SessionMetricsAccumulator::restore(snapshot.metrics.clone()),
                        SessionEvidenceAccumulator::from_coverage_record_with_resume(
                            snapshot.evidence.record.clone(),
                            snapshot.evidence.resume.clone(),
                        ),
                        TurnRowSink::new(Arc::clone(store), input.session_id.clone(), scope)
                            .with_start_index(snapshot.next_turn_index),
                    );
                    resumed.restore_tool_result_observations(&snapshot);
                    resumed.restore_user_messages(&snapshot);
                    match adapter.visit_claimed_resumed(
                        input,
                        &claim,
                        &snapshot,
                        cancelled,
                        &mut resumed,
                    ) {
                        Ok(ResumedVisit {
                            outcome: VisitOutcome::SourceChanged(_),
                            ..
                        }) => {
                            // The resumed visit's own tail check caught a
                            // rewrite. Whatever it already flushed under
                            // this pass's claim fence must not survive
                            // alongside the full read's own rows.
                            match delete_then_full_read(
                                store,
                                adapter,
                                input,
                                &claim,
                                SourceContext {
                                    kind,
                                    capabilities,
                                    scope,
                                },
                                cancelled,
                                &mut accumulator,
                            ) {
                                Ok(retry) => {
                                    pending_resume = Some((
                                        SourcePublishMode::Full,
                                        retry.resume,
                                        fingerprint.clone(),
                                    ));
                                    if let Some(sink) = retry.sink {
                                        accumulator = sink;
                                    }
                                    retry.outcome
                                }
                                Err(early_return) => return early_return,
                            }
                        }
                        Ok(visit) => {
                            if is_real_resume {
                                // Only this source's new rows have moved to
                                // this pass's claim fence; its old rows stay
                                // at the published fence until publish
                                // re-stamps them. Tell the store so a
                                // mid-pass fact read still sees both.
                                store.note_resumed_source(&input.session_id);
                            }
                            pending_resume = Some((
                                if is_real_resume {
                                    SourcePublishMode::Resumed
                                } else {
                                    SourcePublishMode::Full
                                },
                                visit.resume,
                                fingerprint.clone(),
                            ));
                            accumulator = resumed;
                            Ok(visit.outcome)
                        }
                        Err(_) => {
                            // The resumed visit failed partway through, so
                            // it may have already flushed some rows under
                            // this pass's claim fence before it did. The
                            // fallback full read must not join those.
                            match delete_then_full_read(
                                store,
                                adapter,
                                input,
                                &claim,
                                SourceContext {
                                    kind,
                                    capabilities,
                                    scope,
                                },
                                cancelled,
                                &mut accumulator,
                            ) {
                                Ok(retry) => {
                                    pending_resume = Some((
                                        SourcePublishMode::Full,
                                        retry.resume,
                                        fingerprint.clone(),
                                    ));
                                    if let Some(sink) = retry.sink {
                                        accumulator = sink;
                                    }
                                    retry.outcome
                                }
                                Err(early_return) => return early_return,
                            }
                        }
                    }
                } else {
                    adapter.visit_claimed(
                        input,
                        &claim,
                        append_only_guarantee(adapter.agent()),
                        cancelled,
                        &mut accumulator,
                    )
                };
                if index == 0 {
                    parent_fingerprint = Some(fingerprint);
                }
                outcome
            }
            RawSource::Jsonl(content) => {
                if index == 0 {
                    let fingerprint = inline_fingerprint(content);
                    if indexed_parent_fingerprint.is_some_and(|expected| expected != fingerprint) {
                        log_source_changed("claimed_source_preflight", "fingerprint-mismatch");
                        return StreamOutcome::SourceChanged;
                    }
                    parent_fingerprint = Some(fingerprint);
                }
                adapter.visit(input, &mut accumulator)
            }
            RawSource::Sqlite(_)
                if !adapter_supports_provider_db(adapter.agent(), input.source_format)
                    && index == 0 =>
            {
                return StreamOutcome::ParentUnsupported;
            }
            RawSource::Sqlite(_)
                if !adapter_supports_provider_db(adapter.agent(), input.source_format) =>
            {
                continue;
            }
            RawSource::Sqlite(_) if index == 0 => {
                let outcome = if !(input.source_format == SourceFormat::OpenCodeSqliteV1
                    && journal_delivery)
                {
                    let mut grouped = grouped_source::SourceSink::new(
                        &input.session_id,
                        accumulator,
                        capabilities,
                        &input.agent,
                        kind,
                        turn_row_store.clone(),
                    );
                    let outcome = if let Some(snapshot) =
                        signal.and_then(|signal| signal.snapshot.as_ref())
                    {
                        antiburn_local::analysis::observe_opencode_v2(
                            input,
                            &snapshot.binding.file_identity,
                            cancelled,
                            &mut grouped,
                        )
                        .inspect_err(|error| {
                            if error
                                .downcast_ref::<antiburn_local::analysis::OpenCodeV2SnapshotError>()
                                == Some(
                                    &antiburn_local::analysis::OpenCodeV2SnapshotError::SourceLimit,
                                )
                            {
                                snapshot.limited.store(true, Ordering::Release);
                            }
                        })
                        .map(|observation| {
                            parent_fingerprint = Some(observation.fingerprint.clone());
                            let _ = snapshot.observation.set(observation);
                            VisitOutcome::AcceptedFull
                        })
                    } else if let Some(fingerprint) = database_claim {
                        adapter.visit_db_claimed(input, fingerprint, cancelled, &mut grouped)
                    } else {
                        adapter.visit(input, &mut grouped)
                    };
                    let grouped = grouped.into_parts();
                    accumulator = grouped.parent;
                    database_children = grouped.children;
                    source_roster = grouped.roster;
                    outcome
                } else {
                    match (input.source_format, database_claim, journal_delivery) {
                        (SourceFormat::OpenCodeSqliteV1, Some(fingerprint), true) => adapter
                            .visit_db_claimed(
                                input,
                                fingerprint,
                                cancelled,
                                &mut JournalProjectionSink(&mut accumulator),
                            ),
                        (SourceFormat::OpenCodeSqliteV1, None, true) => {
                            adapter.visit(input, &mut JournalProjectionSink(&mut accumulator))
                        }
                        (_, Some(fingerprint), _) => adapter.visit_db_claimed(
                            input,
                            fingerprint,
                            cancelled,
                            &mut accumulator,
                        ),
                        (_, None, _) => adapter.visit(input, &mut accumulator),
                    }
                };
                if parent_fingerprint.is_none() {
                    parent_fingerprint = database_claim.map(str::to_owned);
                }
                outcome
            }
            RawSource::Sqlite(_) => continue,
            RawSource::CopilotCliBundle { events_path, .. } if index == 0 => {
                let bundle_source = SessionSource::File(events_path.clone());
                let bundle_claim = fingerprint_of(&bundle_source);
                parent_fingerprint = Some(bundle_claim.clone());
                after_claim(index, events_path);
                let outcome = match adapter.visit(input, &mut accumulator) {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::AdapterFailed);
                    }
                };
                if fingerprint_of(&bundle_source) != bundle_claim {
                    Ok(VisitOutcome::SourceChanged(
                        antiburn_local::analysis::SourceChangedReason::FingerprintMismatch,
                    ))
                } else {
                    Ok(outcome)
                }
            }
            RawSource::CopilotCliBundle { .. } => continue,
            RawSource::ClineBundle { manifest_path, .. } if index == 0 => {
                let claim = match claim_file(manifest_path) {
                    Ok(claim) => claim,
                    Err(_) => {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::ClaimFailed);
                    }
                };
                let bundle_source = SessionSource::File(manifest_path.clone());
                let bundle_claim = fingerprint_of(&bundle_source);
                parent_fingerprint = Some(bundle_claim.clone());
                let outcome = match adapter.visit_claimed(
                    input,
                    &claim,
                    AppendOnlyGuarantee::Absent,
                    cancelled,
                    &mut accumulator,
                ) {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::AdapterFailed);
                    }
                };
                if fingerprint_of(&bundle_source) != bundle_claim {
                    Ok(VisitOutcome::SourceChanged(
                        antiburn_local::analysis::SourceChangedReason::FingerprintMismatch,
                    ))
                } else {
                    Ok(outcome)
                }
            }
            RawSource::ClineBundle { .. } => continue,
            RawSource::KiroCliV2Bundle { metadata_path, .. } if index == 0 => {
                let bundle_source = SessionSource::File(metadata_path.clone());
                let bundle_claim = fingerprint_of(&bundle_source);
                parent_fingerprint = Some(bundle_claim.clone());
                let outcome = match adapter.visit(input, &mut accumulator) {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::AdapterFailed);
                    }
                };
                if fingerprint_of(&bundle_source) != bundle_claim {
                    Ok(VisitOutcome::SourceChanged(
                        antiburn_local::analysis::SourceChangedReason::FingerprintMismatch,
                    ))
                } else {
                    Ok(outcome)
                }
            }
            RawSource::KiroCliV2Bundle { .. } => continue,
            RawSource::KiroCliV3Bundle { metadata_path, .. } if index == 0 => {
                let bundle_source = SessionSource::File(metadata_path.clone());
                let bundle_claim = fingerprint_of(&bundle_source);
                parent_fingerprint = Some(bundle_claim.clone());
                let outcome = match adapter.visit(input, &mut accumulator) {
                    Ok(outcome) => outcome,
                    Err(_) => {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::AdapterFailed);
                    }
                };
                if fingerprint_of(&bundle_source) != bundle_claim {
                    Ok(VisitOutcome::SourceChanged(
                        antiburn_local::analysis::SourceChangedReason::FingerprintMismatch,
                    ))
                } else {
                    Ok(outcome)
                }
            }
            RawSource::KiroCliV3Bundle { .. } => continue,
        };
        match result {
            Ok(outcome @ VisitOutcome::SourceChanged(reason)) => {
                log_source_changed("adapter_validity", source_changed_reason_label(reason));
                accumulator.observe_source_outcome(outcome);
                return StreamOutcome::SourceChanged;
            }
            Ok(outcome) => {
                if index == 0 {
                    database_outcome = outcome;
                }
                if cancelled() {
                    return StreamOutcome::ParentUnreadable(UnreadableReason::Cancelled);
                }
                // A turn-row write failure must fail the whole pass rather
                // than publish metrics and evidence the rows disagree with.
                // Retried like any other unreadable source.
                if let Err(reason) = finish_source_sink(
                    &mut accumulator,
                    outcome,
                    &input.session_id,
                    turn_row_store.is_some(),
                    &mut source_summaries,
                ) {
                    return StreamOutcome::ParentUnreadable(reason);
                }
                if index == 0 {
                    tool_result_observations.extend(
                        accumulator
                            .tool_result_observations()
                            .iter()
                            .filter(|result| result.session_id == input.session_id)
                            .cloned(),
                    );
                    tool_result_observations_complete &=
                        accumulator.tool_result_observations_complete();
                }
                // `CompositeSink::snapshot` needs `&accumulator`, so this
                // must run before `into_parts` consumes it below. Both
                // share the same "can this residual publish yet" gate, so
                // a source `into_parts` is about to reject here (unusable)
                // resolves to `None` here too and is discarded with it.
                let resolved_resume =
                    pending_resume
                        .take()
                        .map(|(mode, adapter_resume, source_fingerprint)| {
                            let resume = adapter_resume.and_then(|adapter_resume| {
                                stored_resume(
                                    &accumulator,
                                    adapter_resume,
                                    &current_revisions,
                                    source_fingerprint,
                                )
                            });
                            (mode, resume)
                        });
                let Some((metrics, residual)) = accumulator.into_parts() else {
                    if index == 0 {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::NoEvents);
                    }
                    child_folds.push(ChildFold::Unreadable);
                    continue;
                };
                if index == 0 {
                    parent_residual = Some(residual);
                } else {
                    let meta = match &input.source {
                        RawSource::File(path) if input.agent == "claude" => {
                            antiburn_local::discovery::SubagentMeta::read_from_transcript(path)
                        }
                        _ => None,
                    };
                    child_folds.push(ChildFold::Coverage(Box::new(residual), meta));
                }
                metrics_accumulators.push(metrics);
                if let Some((mode, resume)) = resolved_resume {
                    source_outcomes.push(SourcePublishOutcome {
                        source_key: input.session_id.clone(),
                        mode,
                        resume,
                    });
                }
            }
            Err(_) if cancelled() => {
                return StreamOutcome::ParentUnreadable(UnreadableReason::Cancelled);
            }
            Err(_) if index == 0 => {
                return StreamOutcome::ParentUnreadable(UnreadableReason::AdapterFailed);
            }
            Err(_) => {
                child_folds.push(ChildFold::Unreadable);
                continue;
            }
        }
    }
    let grouped_children = !database_children.is_empty();
    for (session_id, mut child) in database_children {
        if cancelled() {
            return StreamOutcome::ParentUnreadable(UnreadableReason::Cancelled);
        }
        if let Err(reason) = finish_source_sink(
            &mut child,
            database_outcome,
            &session_id,
            turn_row_store.is_some(),
            &mut source_summaries,
        ) {
            return StreamOutcome::ParentUnreadable(reason);
        }
        match child.into_parts() {
            Some((metrics, residual)) => {
                metrics_accumulators.push(metrics);
                child_folds.push(ChildFold::Coverage(Box::new(residual), None));
            }
            None => child_folds.push(ChildFold::Unreadable),
        }
    }
    if cancelled() {
        return StreamOutcome::ParentUnreadable(UnreadableReason::Cancelled);
    }
    let Some((parent, children)) = metrics_accumulators.split_first() else {
        return StreamOutcome::ParentUnreadable(UnreadableReason::NoParent);
    };
    let started_at_epoch = if grouped_children {
        parent.started_at_ms()
    } else {
        metrics_accumulators
            .iter()
            .filter_map(SessionMetricsAccumulator::started_at_ms)
            .min()
    }
    .map(|timestamp| timestamp / 1000);
    let parent_metrics = parent.metrics();
    let subagents: Vec<_> = children
        .iter()
        .map(|child| (child.metrics(), child.started_at_ms().map(|ts| ts / 1000)))
        .collect();
    let merged = merge_metrics(parent, children);
    // The coverage record folds a clone of the parent's own residual with
    // every child's residual (or unreadable marker), in input order. This
    // never mutates `parent_residual` itself, so a future caller can still
    // read each source's own, unfolded residual — see `ChildFold`.
    let folded_residual = parent_residual.clone().map(|mut folded| {
        let mut call_claims = HashMap::new();
        for child in &child_folds {
            if let ChildFold::Coverage(_, Some(meta)) = child
                && let Some(id) = meta.tool_use_id.as_deref()
            {
                *call_claims.entry(id).or_insert(0usize) += 1;
            }
        }
        let mut child_metrics = subagents.iter();
        for child in &child_folds {
            match child {
                ChildFold::Coverage(residual, meta) => {
                    folded.observe_child_coverage(residual);
                    let (metrics, _) = child_metrics
                        .next()
                        .expect("one metrics entry per readable child");
                    if inputs[0].agent == "claude" {
                        let call_id = meta
                            .as_ref()
                            .filter(|meta| meta.parent_agent_id.is_none())
                            .and_then(|meta| meta.tool_use_id.as_deref());
                        // Duplicate sidecar claims cannot prove which transcript belongs to the call.
                        let unique_call_id = call_id.filter(|id| call_claims.get(id) == Some(&1));
                        folded.observe_child_models(
                            unique_call_id,
                            metrics.model_breakdown.keys().map(String::as_str),
                        );
                    }
                }
                ChildFold::Unreadable => folded.observe_child_unreadable(),
            }
        }
        folded
    });
    // A pass without a row store publishes no evidence. Rows and a coverage
    // record are both required. Neither exists without a store. A query or
    // write failure fails the whole pass. This matches the turn-row write
    // failure above: published metrics must never disagree with rows this
    // pass could not read back. The same fail-the-pass rule covers
    // `row_projections`: `inclusive_model_breakdown` and `model_runs` must
    // never publish out of step with the rows this pass itself wrote.
    let (evidence, row_projections) = match turn_row_store {
        Some(store) => {
            // The worker never builds `SessionEvidence` from its own
            // in-memory fold. It writes the fold's `SessionCoverageRecord`
            // under this pass's claim fence. Then it reads the facts back
            // through the store's own SQL query and reads the record back
            // too. It replays both with `evidence_from_facts`. A resumed
            // pass with no live fold needs the same rebuild, so the worker
            // exercises it on every publish.
            let aggregation_started = std::time::Instant::now();
            let evidence = match folded_residual {
                Some(residual) => {
                    let record = residual.coverage_record();
                    if store.write_coverage_record(&record).is_err() {
                        return StreamOutcome::ParentUnreadable(UnreadableReason::RowsWriteFailed);
                    }
                    let facts = match store.query_turn_facts() {
                        Ok(facts) => facts,
                        Err(_) => {
                            return StreamOutcome::ParentUnreadable(
                                UnreadableReason::RowsReadbackFailed,
                            );
                        }
                    };
                    let record = match store.query_coverage_record() {
                        Ok(Some(record)) => record,
                        Ok(None) | Err(_) => {
                            return StreamOutcome::ParentUnreadable(
                                UnreadableReason::RowsReadbackFailed,
                            );
                        }
                    };
                    Some(evidence_from_facts(&facts, &record))
                }
                None => None,
            };
            let model_breakdown = match store.query_model_breakdown() {
                Ok(model_breakdown) => model_breakdown,
                Err(_) => {
                    return StreamOutcome::ParentUnreadable(UnreadableReason::RowsReadbackFailed);
                }
            };
            let pricing_breakdown = match store.query_pricing_breakdown() {
                Ok(pricing_breakdown) => pricing_breakdown,
                Err(_) => {
                    return StreamOutcome::ParentUnreadable(UnreadableReason::RowsReadbackFailed);
                }
            };
            let model_runs = match store.query_model_runs() {
                Ok(model_runs) => model_runs,
                Err(_) => {
                    return StreamOutcome::ParentUnreadable(UnreadableReason::RowsReadbackFailed);
                }
            };
            ::tracing::debug!(
                event = "evidence_aggregation",
                elapsed_us = aggregation_started.elapsed().as_micros()
            );
            (
                evidence,
                Some(RowProjections {
                    model_breakdown,
                    pricing_breakdown,
                    model_runs,
                }),
            )
        }
        None => (None, None),
    };
    // `row_projections` is `Some` exactly when this pass had a
    // `turn_row_store` — the same condition that gates the capture loop
    // above — so it doubles as the flag for whether to keep the captured
    // summaries rather than discard them.
    let source_summaries = row_projections.is_some().then_some(source_summaries);
    if sidecars.iter().any(|(path, fingerprint)| {
        claude_sidecar_fingerprint(path).as_ref().ok() != Some(fingerprint)
    }) {
        log_source_changed("claude_sidecar_fingerprint", "fingerprint-mismatch");
        return StreamOutcome::SourceChanged;
    }
    StreamOutcome::Published {
        session: Box::new(StreamedSession {
            parent: parent_metrics,
            merged,
            subagents,
            source_roster,
            started_at_epoch,
            evidence,
            row_projections,
            source_summaries,
            source_outcomes,
            tool_result_observations,
            tool_result_observations_complete,
        }),
        parent_fingerprint,
    }
}

fn attributed_generation(claimed: &ClaimedSource, actual_fingerprint: Option<&str>) -> i64 {
    match (claimed.fingerprint.as_deref(), actual_fingerprint) {
        (Some(expected), Some(actual)) if expected == actual => claimed.generation,
        _ => 0,
    }
}

/// Order the sub-agent roster earliest-first.
///
/// A member with no known start time sorts after every timed member. Ties —
/// including every `None`, which tie with each other — keep `members`' own
/// incoming order, because `sort_by_key` is stable and the roster already
/// arrives sorted by transcript path.
fn sort_members(members: &mut [SubagentMember]) {
    members.sort_by_key(|member| (member.started_at_epoch.is_none(), member.started_at_epoch));
}

/// `turn_row_store` is `Some` only for a pass the durable worker runs under
/// a claimed evidence fence — see `insights_worker::run_record_pass`. Every
/// other caller (an on-demand session view, a scan-triggered pass with no
/// claim) passes `None`: without a claim fence, rows would have nothing to
/// be stamped with and nothing to be cleaned up under.
///
/// `fork_parent_session_id` is `Store::fork_parent(&key)` for this session,
/// when the caller has a store to look it up in — only the durable worker
/// does (`insights_worker::run_record_pass_with`). It is set on the parent
/// input and on every sub-agent input alike: a Claude "resume as fork"
/// session's sub-agent transcripts can themselves be byte-identical copies
/// of the parent's, with no sidecar of their own (see
/// `vendors::claude::fork_parent_session_skip_uuids`).
pub async fn analyze_for_evidence(
    agent: AgentKind,
    session_id: &str,
    wsl_distro: Option<&str>,
    claimed: ClaimedSource,
    signal: PassSignal,
    turn_row_store: Option<Arc<dyn TurnRowStore>>,
    fork_parent_session_id: Option<String>,
) -> EvidencePass {
    let source = match &claimed.path {
        Some(path)
            if agent == AgentKind::Codex
                && !antiburn_local::discovery::agents::codex::is_top_level_rollout(
                    path, session_id,
                )
                .await =>
        {
            return unavailable_evidence_pass(PassOutcome::SourceMissing, None, None);
        }
        Some(path) => SessionSource::File(path.clone()),
        None => {
            let located = match evidence_lookup(agent, &claimed, wsl_distro) {
                EvidenceLookup::PointQuery => {
                    Explorers::DISK
                        .locate_session_source_directly(&agent, session_id)
                        .await
                }
                EvidenceLookup::FullDiscovery => locate(agent, session_id, wsl_distro).await,
            };
            let Some(source) = located else {
                return unavailable_evidence_pass(PassOutcome::SourceMissing, None, None);
            };
            source
        }
    };
    let paths = match &claimed.path {
        Some(path) => {
            Explorers::DISK
                .list_subagents_for_transcript(&agent, path)
                .await
        }
        None => {
            Explorers::DISK
                .list_subagents_in_environment(&agent, session_id, wsl_distro)
                .await
        }
    };
    let Some((identified, roster)) = identify_subagents(agent, &source, paths).await else {
        return unavailable_evidence_pass(PassOutcome::SourceChanged, source_path(&source), None);
    };
    let mut children = Vec::new();
    for (id, path) in identified {
        let label = Explorers::DISK.subagent_label(&agent, &path).await;
        children.push((id, label, path));
    }
    let pass = analyze_located_for_evidence(
        agent,
        session_id,
        claimed,
        signal,
        turn_row_store,
        fork_parent_session_id,
        LocatedTranscripts { source, children },
    )
    .await;
    if pass.outcome == PassOutcome::Published && !roster.unchanged().await {
        return unavailable_evidence_pass(
            PassOutcome::SourceChanged,
            pass.analysis.source_path,
            None,
        );
    }
    pass
}

/// The lookup that finds the source for a claim that has no file path.
#[derive(Debug, PartialEq, Eq)]
enum EvidenceLookup {
    /// Check only the agent's point query.
    PointQuery,
    /// Run a full discovery for the agent.
    FullDiscovery,
}

/// Select the lookup for a claim that has no file path. A Claude Desktop
/// manifest-only session uses the point query. Discovery stores the session
/// under the CLI session id, and the manifest label does not contain that id,
/// so a full discovery cannot match the manifest. It also reads every Claude
/// transcript. A full discovery can find an interactive fork job with the same
/// CLI id and no transcript, but that source has a different fingerprint, so
/// the pass would stop with `SourceChanged` and publish no evidence. The point
/// query reads only this computer's home, so a WSL claim always uses the full
/// discovery in its distribution. Only Claude has this point query, so a claim
/// for another agent always uses the full discovery.
fn evidence_lookup(
    agent: AgentKind,
    claimed: &ClaimedSource,
    wsl_distro: Option<&str>,
) -> EvidenceLookup {
    let in_wsl = wsl_distro.is_some_and(|distro| !distro.is_empty());
    if agent == AgentKind::Claude && claimed.inline_claude_desktop && !in_wsl {
        EvidenceLookup::PointQuery
    } else {
        EvidenceLookup::FullDiscovery
    }
}

/// Evidence paths already admitted by an origin-specific adapter.
pub struct LocatedTranscripts {
    pub source: SessionSource,
    pub children: Vec<(String, String, std::path::PathBuf)>,
}

/// Analyzes only the supplied evidence. This entry point never discovers a
/// local source, so a remote cache cannot inherit facts from this computer.
pub async fn analyze_located_for_evidence(
    agent: AgentKind,
    session_id: &str,
    claimed: ClaimedSource,
    signal: PassSignal,
    turn_row_store: Option<Arc<dyn TurnRowStore>>,
    fork_parent_session_id: Option<String>,
    transcripts: LocatedTranscripts,
) -> EvidencePass {
    let LocatedTranscripts { source, children } = transcripts;
    let admitted_format = source_format(agent, &source);
    let Some(raw) = raw_source_with_format(agent, &source, admitted_format).await else {
        // Only a provider-database source reaches here: `raw_source` reads
        // its content directly, so a `None` means that read failed. Treated
        // the same as a file claim failure — the source could not be opened.
        return unavailable_evidence_pass(
            PassOutcome::Unreadable(UnreadableReason::ClaimFailed),
            source_path(&source),
            Some(fingerprint_of(&source)),
        );
    };

    let label = vendor_label(agent);
    let parent_input = SessionInput {
        agent: label.to_string(),
        session_id: session_id.to_string(),
        source: raw,
        source_format: admitted_format,
        fork_parent_session_id: fork_parent_session_id.clone(),
    };

    let subagent_paths: Vec<_> = children.iter().map(|(_, _, path)| path.clone()).collect();
    let database_claim = matches!(&source, SessionSource::ProviderDb { .. })
        .then(|| claimed.fingerprint.clone())
        .flatten();
    let fingerprint = if matches!(&source, SessionSource::ProviderDb { .. }) {
        let parent_fingerprint = claimed
            .fingerprint
            .clone()
            .unwrap_or_else(|| MISSING_FINGERPRINT.to_string());
        if subagent_paths.is_empty() {
            parent_fingerprint
        } else {
            combined_fingerprint_from_parent(agent, parent_fingerprint, &subagent_paths)
        }
    } else {
        combined_fingerprint(agent, &source, &subagent_paths)
    };
    let mut subagents: Vec<(String, String, SessionInput)> = Vec::new();
    for (subagent_id, label_text, path) in children {
        let source = SessionSource::File(path);
        let admitted_format = source_format(agent, &source);
        let Some(raw) = raw_source_with_format(agent, &source, admitted_format).await else {
            continue;
        };
        subagents.push((
            subagent_id.clone(),
            label_text,
            SessionInput {
                agent: label.to_string(),
                session_id: subagent_id,
                source: raw,
                source_format: admitted_format,
                fork_parent_session_id: fork_parent_session_id.clone(),
            },
        ));
    }

    let source_path = source_path(&source);
    let parent_session_id = session_id.to_string();
    let agent_slug = agent.slug().to_string();

    let mut inputs = Vec::with_capacity(subagents.len() + 1);
    inputs.push(parent_input.clone());
    inputs.extend(subagents.iter().map(|(_, _, input)| input.clone()));

    let roster: Vec<(String, String)> = subagents
        .into_iter()
        .map(|(id, label, _)| (id, label))
        .collect();

    // The engine's analysis is synchronous and CPU-bound; keep it off the
    // runtime's worker threads. Every vendor now has a real (possibly
    // all-unset) `SourceCapabilities` profile, so every session streams
    // through the same adapter entry point.
    let signal_for_pass = signal.clone();
    let indexed_source = source.clone();
    let indexed_parent_fingerprint = claimed
        .fingerprint
        .clone()
        .filter(|_| !matches!(&source, SessionSource::ProviderDb { .. }));
    let task = signal.spawn_parser(move || {
        let cancelled = || signal_for_pass.observe();
        if cancelled() {
            return ComputedAnalysis::Unavailable(UnreadableReason::Cancelled);
        }
        let indexed_bundle = indexed_parent_fingerprint
            .as_deref()
            .filter(|expected| expected.starts_with("bundle-v1:"))
            .and_then(|expected| {
                let version = antiburn_local::discovery::source_version::bundle_fingerprint(
                    &indexed_source,
                    admitted_format,
                )?;
                Some((expected, version))
            });
        if let Some((expected, ref version)) = indexed_bundle
            && expected != version
            && expected != fingerprint_of(&indexed_source)
        {
            log_source_changed("claimed_bundle_preflight", "fingerprint-mismatch");
            return ComputedAnalysis::SourceChanged;
        }
        let streamed = stream_vendor_with_delivery(
            &inputs,
            &cancelled,
            &no_after_claim,
            database_claim.as_deref(),
            indexed_parent_fingerprint.as_deref(),
            turn_row_store,
            Some(&signal_for_pass),
        );
        let verified_bundle = indexed_bundle.filter(|(expected, version)| *expected == version);
        if matches!(&streamed, StreamOutcome::Published { .. })
            && let Some((_, ref version)) = verified_bundle
            && antiburn_local::discovery::source_version::bundle_fingerprint(
                &indexed_source,
                admitted_format,
            )
            .as_ref()
                != Some(version)
        {
            log_source_changed("claimed_bundle_fingerprint", "fingerprint-mismatch");
            return ComputedAnalysis::SourceChanged;
        }
        match streamed {
            StreamOutcome::Published {
                session,
                parent_fingerprint,
            } => ComputedAnalysis::Published {
                parent: Box::new(session.parent),
                merged: Box::new(session.merged),
                subagents: session.subagents,
                source_roster: session.source_roster,
                started_at_epoch: session.started_at_epoch,
                parent_fingerprint: verified_bundle
                    .map(|(_, version)| version)
                    .or(parent_fingerprint),
                evidence: Box::new(session.evidence),
                row_projections: session.row_projections.map(Box::new),
                source_summaries: session.source_summaries,
                source_outcomes: session.source_outcomes,
                tool_result_observations: session.tool_result_observations,
                tool_result_observations_complete: session.tool_result_observations_complete,
            },
            StreamOutcome::SourceChanged => ComputedAnalysis::SourceChanged,
            StreamOutcome::ParentMissing => ComputedAnalysis::Missing,
            StreamOutcome::ParentUnsupported => ComputedAnalysis::Unsupported,
            StreamOutcome::ParentUnreadable(reason) => ComputedAnalysis::Unavailable(reason),
        }
    });
    let mut computed = match await_computed_analysis(task, &signal).await {
        Ok(computed) => computed,
        Err(reason) => {
            return unavailable_evidence_pass(
                PassOutcome::Unreadable(reason),
                source_path,
                Some(fingerprint),
            );
        }
    };
    if agent == AgentKind::Claude
        && !subagent_paths.is_empty()
        && combined_fingerprint(agent, &source, &subagent_paths) != fingerprint
    {
        log_source_changed("combined_source_fingerprint", "fingerprint-mismatch");
        computed = ComputedAnalysis::SourceChanged;
    }
    let (
        parent_metrics,
        merged,
        subagents,
        source_roster,
        started_at_epoch,
        parent_fingerprint,
        evidence,
        row_projections,
        source_summaries,
        source_outcomes,
        tool_result_observations,
        tool_result_observations_complete,
    ) = match computed {
        ComputedAnalysis::Published {
            parent,
            merged,
            subagents,
            source_roster,
            started_at_epoch,
            parent_fingerprint,
            evidence,
            row_projections,
            source_summaries,
            source_outcomes,
            tool_result_observations,
            tool_result_observations_complete,
        } => (
            *parent,
            *merged,
            subagents,
            source_roster,
            started_at_epoch,
            parent_fingerprint,
            *evidence,
            row_projections.map(|projections| *projections),
            source_summaries,
            source_outcomes,
            tool_result_observations,
            tool_result_observations_complete,
        ),
        ComputedAnalysis::SourceChanged => {
            return EvidencePass {
                analysis: SessionAnalysis {
                    source_path,
                    fingerprint,
                    source_changed: true,
                    ..SessionAnalysis::unavailable()
                },
                source_fingerprint: None,
                evidence: None,
                outcome: PassOutcome::SourceChanged,
                source_outcomes: Vec::new(),
                tool_result_observations: Vec::new(),
                tool_result_observations_complete: false,
                native_tool_result_source_format: None,
            };
        }
        ComputedAnalysis::Missing => {
            return unavailable_evidence_pass(
                PassOutcome::SourceMissing,
                source_path,
                Some(fingerprint),
            );
        }
        ComputedAnalysis::Unsupported => {
            return unavailable_evidence_pass(
                PassOutcome::Unsupported,
                source_path,
                Some(fingerprint),
            );
        }
        ComputedAnalysis::Unavailable(reason) => {
            return unavailable_evidence_pass(
                PassOutcome::Unreadable(reason),
                source_path,
                Some(fingerprint),
            );
        }
    };
    let observed = signal
        .snapshot
        .as_ref()
        .and_then(|snapshot| snapshot.observation.get());
    if observed.is_none()
        && claimed
            .fingerprint
            .as_deref()
            .is_some_and(|expected| parent_fingerprint.as_deref() != Some(expected))
    {
        log_source_changed("claimed_source_fingerprint", "fingerprint-mismatch");
        return EvidencePass {
            analysis: SessionAnalysis {
                source_path,
                fingerprint,
                source_changed: true,
                ..SessionAnalysis::unavailable()
            },
            source_fingerprint: None,
            evidence: None,
            outcome: PassOutcome::SourceChanged,
            source_outcomes: Vec::new(),
            tool_result_observations: Vec::new(),
            tool_result_observations_complete: false,
            native_tool_result_source_format: None,
        };
    }
    let analyzed_generation = attributed_generation(&claimed, parent_fingerprint.as_deref());
    let fingerprint = observed
        .map(|snapshot| snapshot.fingerprint.clone())
        .unwrap_or(fingerprint);
    let by_id: HashMap<String, (SessionMetrics, Option<i64>)> = subagents
        .into_iter()
        .map(|(metrics, started_at_epoch)| {
            (metrics.session_id.clone(), (metrics, started_at_epoch))
        })
        .collect();
    let mut roster = roster;
    roster.extend(source_roster);
    let analysis = assemble_session_analysis(AssembledMetrics {
        parent_metrics,
        merged,
        by_id,
        roster,
        row_projections,
        agent_slug,
        parent_session_id,
        source_path,
        fingerprint,
        analyzed_generation,
        started_at_epoch,
        source_summaries,
    });
    EvidencePass {
        analysis,
        source_fingerprint: parent_fingerprint,
        evidence,
        outcome: PassOutcome::Published,
        source_outcomes,
        tool_result_observations,
        tool_result_observations_complete,
        native_tool_result_source_format: Some(admitted_format),
    }
}

async fn await_computed_analysis(
    task: tokio::task::JoinHandle<ComputedAnalysis>,
    signal: &PassSignal,
) -> Result<ComputedAnalysis, UnreadableReason> {
    let computed = task.await.map_err(|_| UnreadableReason::AdapterFailed)?;
    debug_assert!(signal.progress() > 0);
    Ok(computed)
}

/// Everything [`assemble_session_analysis`] needs to build one
/// [`SessionAnalysis`] from a parent's and every sub-agent's own metrics —
/// whether they came from a live streaming pass ([`analyze_for_evidence`])
/// or the drilldown's rows-replay path ([`analysis_from_rows`]).
struct AssembledMetrics {
    parent_metrics: SessionMetrics,
    /// The parent's and every sub-agent's events, merged and time-aligned —
    /// see `merge_metrics`/`metrics_from_rows`.
    merged: SessionMetrics,
    /// Each sub-agent's own metrics, paired with the unix-second timestamp
    /// of its earliest transcript event, keyed by its own session id.
    by_id: HashMap<String, (SessionMetrics, Option<i64>)>,
    /// `(subagent_id, label)` for every sub-agent this session's roster
    /// names, in no particular order — `sort_members` orders the result.
    roster: Vec<(String, String)>,
    row_projections: Option<RowProjections>,
    agent_slug: String,
    parent_session_id: String,
    source_path: Option<String>,
    fingerprint: String,
    analyzed_generation: i64,
    started_at_epoch: Option<i64>,
    source_summaries: Option<BTreeMap<String, SessionSummary>>,
}

/// Builds the session-detail [`SessionAnalysis`] from a parent's and every
/// sub-agent's own metrics. Shared by the live streaming pass
/// ([`analyze_for_evidence`]) and the drilldown's rows-replay path
/// ([`analysis_from_rows`]), so the two build the identical DTO shape from
/// whichever source supplied the metrics.
fn assemble_session_analysis(input: AssembledMetrics) -> SessionAnalysis {
    let AssembledMetrics {
        parent_metrics,
        merged,
        by_id,
        roster,
        row_projections,
        agent_slug,
        parent_session_id,
        source_path,
        fingerprint,
        analyzed_generation,
        started_at_epoch,
        source_summaries,
    } = input;

    // `metrics` is the session's headline view: buckets, token totals, and
    // tool mix summed across the parent and every sub-agent, time-aligned.
    // `initial_context` and `skill_uses` stay off the merged pass — they are
    // grafted onto `parent_metrics` from the parent's own raw transcript, and
    // a sub-agent's initial context describes a different, disposable
    // context window, not this session's. `merged` can only be `None` if the
    // parent transcript stopped normalizing between the two analysis passes
    // above, which does not happen in practice; falling back to
    // `parent_metrics` keeps that theoretical case merely parent-only
    // instead of unavailable.
    let mut metrics = merged;
    metrics.initial_context = parent_metrics.initial_context.clone();
    metrics.skill_uses = parent_metrics.skill_uses.clone();
    // Each sub-agent runs its own context window, so its spend split comes
    // from its own thread and is added to the parent's, not read off the
    // merged stream.
    let mut efficiency = parent_metrics.efficiency;
    for (child, _) in by_id.values() {
        efficiency.add(child.efficiency);
    }
    metrics.efficiency = efficiency;

    // The views key icons and copy off the discovery slug, so the vendor label
    // the adapter registry dispatches on never leaves this module.
    metrics.agent = agent_slug.clone();

    let mut members: Vec<SubagentMember> = roster
        .into_iter()
        .map(|(subagent_id, label)| {
            // The roster and `by_id` both key on the sub-agent's own session
            // id. A roster entry with no matching metrics means the child
            // transcript could not be analyzed this pass, so its cost and
            // tokens are `None` rather than a zeroed figure.
            let child_metrics = by_id.get(&subagent_id);
            let cost =
                child_metrics.and_then(|(child, _)| price_breakdown(&child.pricing_breakdown));
            let tokens =
                child_metrics.map(|(child, _)| sum_billable_tokens(&child.model_breakdown));
            let model_runs = child_metrics
                .map(|(child, _)| model_runs_for_metrics(child))
                .unwrap_or_default();
            let started_at_epoch =
                child_metrics.and_then(|(_, started_at_epoch)| *started_at_epoch);
            SubagentMember {
                agent: agent_slug.clone(),
                subagent_id,
                label,
                cost,
                tokens,
                model_runs,
                started_at_epoch,
            }
        })
        .collect();
    sort_members(&mut members);

    let orchestration = (!members.is_empty()).then_some(OrchestrationStatus {
        orchestrating: members.len() as u32 >= MIN_ORCHESTRATED_SUBAGENTS,
        orchestrator_agent: agent_slug,
        orchestrator_session_id: parent_session_id,
        subagent_count: members.len() as u32,
        members,
    });

    // `top_level_cost` prices the parent transcript alone; `subagents_cost`
    // merges every sub-agent's own breakdown. `metrics.model_breakdown` is
    // already inclusive — it comes from the merged event stream above, so it
    // sums to the same totals `top_level_cost` and `subagents_cost` would
    // combine to. `cost`/`inclusive_model_breakdown` read it directly instead
    // of re-merging the per-source breakdowns a second way.
    let subagent_breakdowns: Vec<&HashMap<String, ModelTokens>> = by_id
        .values()
        .map(|(child, _)| &child.model_breakdown)
        .collect();
    let has_subagents = !subagent_breakdowns.is_empty();
    let subagents_model_breakdown = merge_model_breakdowns(subagent_breakdowns.iter().copied());
    let subagent_pricing_breakdowns: Vec<&HashMap<String, ModelTokens>> = by_id
        .values()
        .map(|(child, _)| &child.pricing_breakdown)
        .collect();
    let subagents_pricing_breakdown =
        merge_model_breakdowns(subagent_pricing_breakdowns.iter().copied());
    let accumulator_model_breakdown = metrics.model_breakdown.clone();
    let accumulator_pricing_breakdown = metrics.pricing_breakdown.clone();
    let accumulator_model_runs =
        model_runs_parent_first(&parent_metrics, by_id.values().map(|(child, _)| child));
    // The worker path (`row_projections` is `Some`) reads
    // `inclusive_model_breakdown` and `model_runs` back from published turn
    // rows instead of the accumulator — see `RowProjections`. Every other
    // caller keeps the accumulator's own values.
    let (inclusive_model_breakdown, inclusive_pricing_breakdown, model_runs) = match row_projections
    {
        Some(RowProjections {
            model_breakdown,
            pricing_breakdown,
            model_runs,
        }) => (
            model_breakdown.into_iter().collect(),
            // Rows only carry measured counters and response timestamps. The
            // accumulator also has request times and estimates for gaps.
            if accumulator_pricing_breakdown.is_empty() {
                pricing_breakdown.into_iter().collect()
            } else {
                accumulator_pricing_breakdown
            },
            model_runs,
        ),
        None => (
            accumulator_model_breakdown,
            accumulator_pricing_breakdown,
            accumulator_model_runs,
        ),
    };

    let top_level_cost = price_breakdown(&parent_metrics.pricing_breakdown);
    let subagents_cost = price_breakdown(&subagents_pricing_breakdown);
    let cost = price_breakdown(&inclusive_pricing_breakdown);
    metrics.pricing_breakdown = inclusive_pricing_breakdown.clone();
    metrics.cost = cost;
    let models = sorted_models(&inclusive_model_breakdown);
    let inclusive_tokens = Some(sum_billable_tokens(&inclusive_model_breakdown));
    let subagents_tokens = has_subagents.then(|| sum_billable_tokens(&subagents_model_breakdown));
    let summary = aggregate_metrics(vec![metrics.clone()]);
    let source_summaries = source_summaries
        .map(|summaries| published_sources(summaries, parent_metrics, by_id.into_values()));

    SessionAnalysis {
        efficiency: Some(metrics.efficiency),
        metrics: Some(metrics),
        summary: Some(summary),
        cost,
        top_level_cost,
        subagents_cost,
        inclusive_tokens,
        subagents_tokens,
        models,
        model_runs,
        inclusive_model_breakdown,
        inclusive_pricing_breakdown,
        orchestration,
        source_path,
        fingerprint,
        analyzed_generation,
        started_at_epoch,
        source_changed: false,
        replay_stale: false,
        refresh_failed: false,
        source_summaries,
    }
}

/// Only a multi-source publication needs separate allocations. The inclusive
/// breakdown already covers a single source.
fn published_sources(
    summaries: BTreeMap<String, SessionSummary>,
    parent: SessionMetrics,
    children: impl ExactSizeIterator<Item = (SessionMetrics, Option<i64>)>,
) -> BTreeMap<String, PublishedSource> {
    let mut prices = HashMap::new();
    if children.len() > 0 {
        for metrics in std::iter::once(parent).chain(children.map(|(child, _)| child)) {
            prices.insert(metrics.session_id, metrics.pricing_breakdown);
        }
    }
    summaries
        .into_iter()
        .map(|(id, summary)| {
            let pricing = prices.remove(&id).map(|rates| rates.into_iter().collect());
            (id, PublishedSource { summary, pricing })
        })
        .collect()
}

/// Keep one published analysis per store. Do not retain turn rows or hold the
/// cache lock during database reads, copies, or metrics reconstruction.
#[derive(Default)]
pub(crate) struct ReplayCache(Mutex<Option<Arc<CachedReplay>>>);

impl ReplayCache {
    /// Release the retained summary when the user removes session data.
    pub(crate) fn clear(&self) {
        let removed = self.0.lock().unwrap_or_else(|e| e.into_inner()).take();
        drop(removed);
    }
}

struct CachedReplay {
    version: crate::store::ReplayVersion,
    record: AnalysisRecord,
    relations: Vec<crate::store::RelationRecord>,
    agent: AgentKind,
    analysis: SessionAnalysis,
}

/// Restore allocations before computing the parent, roster and child costs.
/// Older multi-source publications have only the inclusive allocation.
fn replay_sources(
    record: &AnalysisRecord,
    agent: &str,
    session_id: &str,
    rows: &[TurnRow],
) -> Option<(
    BTreeMap<String, SessionSummary>,
    BTreeMap<String, SessionMetrics>,
)> {
    // Workspace capture enables serde_json's arbitrary_precision. Serde's
    // flatten buffer cannot decode decimal costs in that mode. Read each
    // projection directly from the same JSON so old publications still work.
    #[derive(serde::Deserialize)]
    struct SourcePrices {
        pricing: Option<BTreeMap<String, ModelTokens>>,
    }
    let json = record.source_summaries_json.as_deref()?;
    let summaries: BTreeMap<String, SessionSummary> = serde_json::from_str(json).ok()?;
    let prices: BTreeMap<String, SourcePrices> = serde_json::from_str(json).ok()?;
    let mut metrics = metrics_by_source_with_summaries(agent, session_id, rows, &summaries);
    for (id, source_prices) in prices {
        let Some(pricing) = source_prices.pricing else {
            continue;
        };
        let source = metrics.get_mut(&id)?;
        source.pricing_breakdown = pricing.into_iter().collect();
        source.cost = price_breakdown(&source.pricing_breakdown);
    }
    Some((summaries, metrics))
}

/// Rebuilds one session's `SessionAnalysis` from its last-published turn
/// rows and the per-source summaries a worker pass persisted alongside
/// them — seam R3c. Touches no transcript: every input comes from `store`.
///
/// The store and the roster use desktop IDs. The worker writes summaries and
/// turn rows with provider IDs. A missing or unreadable publication returns
/// `None` so the command can request another pass.
pub fn analysis_from_rows(
    store: &Store,
    key: &SessionKey,
    desktop_session_id: &str,
    agent: AgentKind,
) -> Option<SessionAnalysis> {
    if desktop_session_id != key.session_id {
        return None;
    }
    let session_id = key.provider_session_id();
    let metrics_agent = vendor_label(agent);
    let previous = store
        .replay_cache
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone();
    let mut hit = None;
    let published = store
        .read_replay(key, |current| {
            hit = previous.as_ref().filter(|entry| {
                entry.agent == agent
                    && entry.version == current.version
                    && entry.record == current.record
                    && entry.relations == current.relations
            });
            hit.is_some()
        })
        .ok()
        .flatten()?;
    if let Some(entry) = hit {
        let mut analysis = entry.analysis.clone();
        analysis.replay_stale = published.stale;
        analysis.refresh_failed = published.refresh_failed;
        return Some(analysis);
    }
    let rows = published.rows;
    let record = published.record;
    let (source_summaries, mut by_source) =
        replay_sources(&record, metrics_agent, session_id, &rows)?;
    let initial_context: Option<InitialContextBreakdown> = record
        .initial_context_json
        .as_deref()
        .and_then(|json| serde_json::from_str(json).ok());

    source_summaries.get(session_id)?;
    let mut parent_metrics = by_source.remove(session_id)?;
    // Replay derives each source's tool-call history from
    // its rows' last-tool-only summary (`replay.rs`'s module doc comment),
    // so the `initial_context` it projects is not the live pass's own — the
    // R3b parity harness excludes it from comparison for the same reason.
    // The persisted `initial_context_json` (seam R3) is the live pass's own
    // value; grafting it here is exactly what the live path's own
    // `assemble_session_analysis` graft step already does downstream, from
    // whichever `parent_metrics.initial_context` this function hands it.
    if let Some(initial_context) = initial_context {
        parent_metrics.initial_context = Some(initial_context);
    }
    let mut merged =
        metrics_from_rows_with_summaries(metrics_agent, session_id, &rows, &source_summaries)
            .ok()?;
    merged.pricing_breakdown = serde_json::from_str(&record.pricing_breakdown_json).ok()?;
    if by_source.is_empty() {
        parent_metrics
            .pricing_breakdown
            .clone_from(&merged.pricing_breakdown);
    }

    let mut by_id: HashMap<String, (SessionMetrics, Option<i64>)> = by_source
        .into_iter()
        .map(|(source_key, metrics)| {
            let started_at_epoch = source_started_at_epoch(&source_summaries, &rows, &source_key);
            (source_key, (metrics, started_at_epoch))
        })
        .collect();

    // The roster's labels come from the last worker pass's own discovery,
    // not from rows (a row carries no label) — `publish_projections`
    // persists them as `session_relation` rows in the same transaction
    // that publishes these turn rows, so the two are never out of step.
    let roster = published
        .relations
        .iter()
        .filter(|relation| relation.kind == RelationKind::Subagent)
        .map(|relation| {
            let source = key.provider_id_for(&relation.related_id);
            if source != relation.related_id
                && let Some(metrics) = by_id.remove(source)
            {
                by_id.insert(relation.related_id.clone(), metrics);
            }
            let label = relation
                .label
                .clone()
                .unwrap_or_else(|| "Sub-agent".to_string());
            (relation.related_id.clone(), label)
        })
        .collect();

    let started_at_epoch = source_started_at_epoch(&source_summaries, &rows, session_id);

    let mut replay = assemble_session_analysis(AssembledMetrics {
        parent_metrics,
        merged,
        by_id,
        roster,
        // Replay derives model breakdowns and runs from the accumulators.
        // The worker pass uses separate row-store queries for `RowProjections`.
        row_projections: None,
        agent_slug: agent.slug().to_string(),
        parent_session_id: desktop_session_id.to_string(),
        // Rows carry no file path. `get_session_analysis` (commands.rs)
        // derives the reveal path straight from the stored session record
        // instead of reading this field for a replayed view.
        source_path: None,
        fingerprint: record.source_fingerprint.clone(),
        analyzed_generation: record.analyzed_generation,
        started_at_epoch,
        // Nothing new to persist: this call replays the worker's own
        // published rows, it does not write anything.
        source_summaries: None,
    });
    replay.replay_stale = published.stale;
    replay.refresh_failed = published.refresh_failed;
    let cached = Arc::new(CachedReplay {
        version: published.version,
        record,
        relations: published.relations,
        agent,
        analysis: replay.clone(),
    });
    let replaced = store
        .replay_cache
        .0
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .replace(cached);
    drop(replaced);
    Some(replay)
}

/// One source's started-at time, unix seconds: the persisted summary's own
/// `started_at_ms` when it has one, else the earliest `ts_ms` among that
/// source's own rows — the same two-step fallback
/// `SessionMetricsAccumulator::started_at_ms` uses live.
fn source_started_at_epoch(
    source_summaries: &BTreeMap<String, SessionSummary>,
    rows: &[TurnRow],
    source_key: &str,
) -> Option<i64> {
    source_summaries
        .get(source_key)
        .and_then(|summary| summary.started_at_ms)
        .or_else(|| {
            rows.iter()
                .filter(|row| row.source_key == source_key)
                .filter_map(|row| row.ts_ms)
                .min()
        })
        .map(|ms| ms / 1000)
}

pub(crate) fn unsupported_evidence_pass() -> EvidencePass {
    unavailable_evidence_pass(PassOutcome::Unsupported, None, None)
}

pub(crate) fn unavailable_evidence_pass(
    outcome: PassOutcome,
    source_path: Option<String>,
    fingerprint: Option<String>,
) -> EvidencePass {
    EvidencePass {
        analysis: SessionAnalysis {
            source_path,
            fingerprint: fingerprint.unwrap_or_else(|| MISSING_FINGERPRINT.to_string()),
            ..SessionAnalysis::unavailable()
        },
        source_fingerprint: None,
        evidence: None,
        outcome,
        source_outcomes: Vec::new(),
        tool_result_observations: Vec::new(),
        tool_result_observations_complete: false,
        native_tool_result_source_format: None,
    }
}

#[cfg(test)]
pub(crate) fn evidence_pass(inputs: &[SessionInput], cancelled: &dyn Fn() -> bool) -> EvidencePass {
    evidence_pass_with_hook(inputs, cancelled, &no_after_claim, None)
}

/// Like [`evidence_pass`], with a [`TurnRowStore`] fanned out through the
/// same real `stream_vendor_with_hooks` path the worker uses. Lets a test
/// outside this module (`insights_worker`'s) assert on turn rows a published
/// pass wrote, without a fake analyzer that skips the row sink entirely.
#[cfg(test)]
pub(crate) fn evidence_pass_with_turn_rows(
    inputs: &[SessionInput],
    cancelled: &dyn Fn() -> bool,
    turn_row_store: Option<Arc<dyn TurnRowStore>>,
) -> EvidencePass {
    evidence_pass_with_hook(inputs, cancelled, &no_after_claim, turn_row_store)
}

#[cfg(test)]
fn evidence_pass_with_hook(
    inputs: &[SessionInput],
    cancelled: &dyn Fn() -> bool,
    after_claim: &dyn Fn(usize, &std::path::Path),
    turn_row_store: Option<Arc<dyn TurnRowStore>>,
) -> EvidencePass {
    match stream_vendor_with_hooks(inputs, cancelled, after_claim, None, turn_row_store) {
        StreamOutcome::Published {
            session,
            parent_fingerprint,
        } => {
            let StreamedSession {
                parent,
                subagents,
                merged,
                evidence,
                started_at_epoch,
                source_summaries,
                source_outcomes,
                tool_result_observations,
                tool_result_observations_complete,
                ..
            } = *session;
            EvidencePass {
                analysis: SessionAnalysis {
                    inclusive_pricing_breakdown: merged.pricing_breakdown.clone(),
                    metrics: Some(merged),
                    started_at_epoch,
                    source_summaries: source_summaries.map(|summaries| {
                        published_sources(summaries, parent, subagents.into_iter())
                    }),
                    ..SessionAnalysis::unavailable()
                },
                source_fingerprint: parent_fingerprint,
                evidence,
                outcome: PassOutcome::Published,
                source_outcomes,
                tool_result_observations,
                tool_result_observations_complete,
                native_tool_result_source_format: inputs.first().map(|input| input.source_format),
            }
        }
        StreamOutcome::SourceChanged => {
            unavailable_evidence_pass(PassOutcome::SourceChanged, None, None)
        }
        StreamOutcome::ParentMissing => {
            unavailable_evidence_pass(PassOutcome::SourceMissing, None, None)
        }
        StreamOutcome::ParentUnsupported => {
            unavailable_evidence_pass(PassOutcome::Unsupported, None, None)
        }
        StreamOutcome::ParentUnreadable(reason) => {
            unavailable_evidence_pass(PassOutcome::Unreadable(reason), None, None)
        }
    }
}

pub fn projection_revisions() -> ProjectionRevisions {
    ProjectionRevisions {
        parser_revision: PARSER_REVISION,
        analyzer_revision: ANALYZER_REVISION,
        metrics_schema_revision: METRICS_SCHEMA_REVISION,
        evidence_schema_revision: EVIDENCE_SCHEMA_REVISION,
    }
}

/// The revisions a stored `source_resume` snapshot must match to be
/// trusted. Passed to `Store::purge_stale_source_resume` on startup,
/// alongside `projection_revisions` feeding `reconcile_evidence_revisions`.
pub fn resume_revisions() -> ResumeRevisions {
    ResumeRevisions {
        snapshot_revision: RESUME_SNAPSHOT_REVISION,
        parser_revision: PARSER_REVISION,
        analyzer_revision: ANALYZER_REVISION,
        metrics_schema_revision: METRICS_SCHEMA_REVISION,
        evidence_schema_revision: EVIDENCE_SCHEMA_REVISION,
        coverage_schema_revision: COVERAGE_SCHEMA_REVISION,
    }
}

/// Builds the session-detail [`SessionAnalysis`] for a transcript with no
/// sub-agent split of its own — a sub-agent viewed on its own, from the
/// drilldown's rows-replay path ([`subagent_analysis_from_rows`]). `cost` and
/// `top_level_cost` name the same figure: a sub-agent launches no sub-agent
/// of its own, so its own transcript is the whole story.
fn standalone_session_analysis(
    mut metrics: SessionMetrics,
    agent_slug: String,
    record: AnalysisRecord,
    replay_stale: bool,
    refresh_failed: bool,
    started_at_epoch: Option<i64>,
) -> SessionAnalysis {
    metrics.agent = agent_slug;

    let cost = price_breakdown(&metrics.pricing_breakdown);
    let models = sorted_models(&metrics.model_breakdown);
    let model_runs = model_runs_for_metrics(&metrics);
    let inclusive_model_breakdown = metrics.model_breakdown.clone();
    let inclusive_pricing_breakdown = metrics.pricing_breakdown.clone();
    let inclusive_tokens = Some(sum_billable_tokens(&inclusive_model_breakdown));
    let summary = aggregate_metrics(vec![metrics.clone()]);

    SessionAnalysis {
        efficiency: Some(metrics.efficiency),
        metrics: Some(metrics),
        summary: Some(summary),
        cost,
        top_level_cost: cost,
        subagents_cost: None,
        inclusive_tokens,
        subagents_tokens: None,
        models,
        model_runs,
        inclusive_model_breakdown,
        inclusive_pricing_breakdown,
        orchestration: None,
        source_path: None,
        fingerprint: record.source_fingerprint,
        analyzed_generation: record.analyzed_generation,
        started_at_epoch,
        source_changed: false,
        replay_stale,
        refresh_failed,
        source_summaries: None,
    }
}

/// Rebuilds one sub-agent's `SessionAnalysis` from the parent session's
/// last-published turn rows and persisted per-source summaries. Uses the same
/// data [`analysis_from_rows`] reads, assembled as a standalone view of
/// just that sub-agent's rows and summary. Both input IDs are desktop IDs.
///
/// Returns `None` under the same conditions [`analysis_from_rows`] does,
/// plus one more: neither a row group nor a summary identifies `subagent_id`.
pub fn subagent_analysis_from_rows(
    store: &Store,
    parent_key: &SessionKey,
    parent_session_id: &str,
    subagent_id: &str,
    agent: AgentKind,
) -> Option<SessionAnalysis> {
    if parent_session_id != parent_key.session_id {
        return None;
    }
    let metrics_agent = vendor_label(agent);
    let published = store.published_replay(parent_key).ok().flatten()?;
    if !published.relations.iter().any(|relation| {
        relation.kind == RelationKind::Subagent && relation.related_id == subagent_id
    }) {
        return None;
    }
    let parent_session_id = parent_key.provider_session_id();
    let subagent_id = parent_key.provider_id_for(subagent_id);
    let rows = published.rows;
    let record = published.record;
    let (source_summaries, mut by_source) =
        replay_sources(&record, metrics_agent, parent_session_id, &rows)?;
    let metrics = by_source.remove(subagent_id)?;
    let started_at_epoch = source_started_at_epoch(&source_summaries, &rows, subagent_id);

    Some(standalone_session_analysis(
        metrics,
        agent.slug().to_string(),
        record,
        published.stale,
        published.refresh_failed,
        started_at_epoch,
    ))
}

/// Whether analysis of this agent's transcripts is more than a generic parse.
pub fn analysis_supported(agent: AgentKind) -> bool {
    supports_analysis(agent)
}

/// How many leading transcript lines are searched for fork evidence.
/// The evidence is in a metadata header near the start of the transcript.
const FORK_OBSERVATION_LINES: usize = 5;

/// How deep the search descends into a header record. The observation sits at
/// the top level or one nesting down (`metadata`, `raw`); four is slack.
const FORK_OBSERVATION_DEPTH: usize = 4;

/// Read a declared fork parent from a bounded transcript preview.
pub fn fork_parent_from_content(content: &str) -> Option<String> {
    content
        .lines()
        .take(FORK_OBSERVATION_LINES)
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|value| find_fork_parent(&value, FORK_OBSERVATION_DEPTH))
}

/// Read a fork parent from vendor metadata or a normalized observation.
fn find_fork_parent(value: &serde_json::Value, depth: usize) -> Option<String> {
    if depth == 0 {
        return None;
    }
    let object = value.as_object()?;
    if object.get("type").and_then(serde_json::Value::as_str) == Some("session_meta")
        && let Some(parent_id) = object
            .get("payload")
            .and_then(|payload| payload.get("forked_from_id"))
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|parent_id| !parent_id.is_empty())
    {
        return Some(parent_id.to_string());
    }
    if let Some(observation) = object.get(FORK_OBSERVATION_KEY)
        && let Ok(observation) = serde_json::from_value::<ForkObservation>(observation.clone())
        && !observation.parent_agent_session_id.is_empty()
    {
        return Some(observation.parent_agent_session_id);
    }
    object
        .values()
        .find_map(|nested| find_fork_parent(nested, depth - 1))
}

/// Every model that contributed billable tokens, in a stable order.
pub fn sorted_models(breakdown: &HashMap<String, ModelTokens>) -> Vec<String> {
    let mut models: Vec<String> = breakdown
        .keys()
        .map(|model| model.trim().to_string())
        .filter(|model| !model.is_empty())
        .collect();
    models.sort();
    models
}

/// Return sorted parent model runs, followed by sorted child-only model runs.
fn model_runs_parent_first<'a>(
    parent: &SessionMetrics,
    children: impl Iterator<Item = &'a SessionMetrics>,
) -> Vec<ModelRun> {
    model_runs_parent_first_lists(
        model_runs_for_metrics(parent),
        children.map(model_runs_for_metrics),
    )
}

fn model_runs_parent_first_lists(
    mut runs: Vec<ModelRun>,
    child_runs: impl Iterator<Item = Vec<ModelRun>>,
) -> Vec<ModelRun> {
    let mut seen: HashSet<ModelRun> = runs.iter().cloned().collect();
    let child_runs = child_runs.flatten().collect::<BTreeSet<_>>().into_iter();
    runs.extend(child_runs.filter(|run| seen.insert(run.clone())));
    runs
}

/// Return the distinct model runs for one session.
fn model_runs_for_metrics(metrics: &SessionMetrics) -> Vec<ModelRun> {
    if metrics.model_runs.is_empty() {
        return sorted_models(&metrics.model_breakdown)
            .into_iter()
            .map(|model| ModelRun {
                native_variant: None,
                model,
                thinking_mode: None,
            })
            .collect();
    }
    metrics
        .model_runs
        .iter()
        .filter_map(normalize_model_run)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn normalize_model_run(run: &ModelRun) -> Option<ModelRun> {
    let model = run.model.trim();
    if model.is_empty() {
        return None;
    }
    let mode = run
        .thinking_mode
        .as_deref()
        .map(str::trim)
        .filter(|mode| !mode.is_empty());
    Some(ModelRun {
        model: model.to_string(),
        native_variant: run.native_variant.clone(),
        thinking_mode: mode.map(str::to_string),
    })
}

/// Read the inclusive model runs from a cached analysis.
pub fn cached_inclusive_model_runs(inclusive_models_json: &str) -> Vec<ModelRun> {
    let mut seen = HashSet::new();
    serde_json::from_str::<Vec<ModelRun>>(inclusive_models_json)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|run| normalize_model_run(&run))
        .filter(|run| seen.insert(run.clone()))
        .collect()
}

/// Whether meaningful session activity fell inside the active window. The
/// timestamp is semantic when the transcript provides one, rather than a
/// filesystem-touch heartbeat.
pub fn is_active(updated_at_epoch: Option<i64>, now: i64) -> bool {
    updated_at_epoch.is_some_and(|updated| now.saturating_sub(updated) < ACTIVE_SESSION_WINDOW_SECS)
}

/// Decode the display breakdown once. Invalid pricing still permits token totals.
pub(crate) fn cached_activity_metrics(
    model_breakdown_json: &str,
    pricing_breakdown_json: &str,
) -> (Option<SessionCost>, Vec<String>, u64) {
    let Ok(models) = serde_json::from_str::<HashMap<String, ModelTokens>>(model_breakdown_json)
    else {
        return (None, Vec::new(), 0);
    };
    let cost = if pricing_breakdown_json == model_breakdown_json {
        price_breakdown(&models)
    } else {
        serde_json::from_str::<HashMap<String, ModelTokens>>(pricing_breakdown_json)
            .ok()
            .and_then(|pricing| price_breakdown(&pricing))
    };
    let tokens = models.values().fold(0u64, |total, tokens| {
        total
            .saturating_add(tokens.input_tokens)
            .saturating_add(tokens.cache_creation_tokens)
            .saturating_add(tokens.output_tokens)
            .saturating_add(tokens.cache_read_tokens)
    });
    (cost, sorted_models(&models), tokens)
}

#[cfg(test)]
mod tests;

#[cfg(test)]
#[path = "analysis/opencode_v2_tests.rs"]
mod opencode_v2_tests;
