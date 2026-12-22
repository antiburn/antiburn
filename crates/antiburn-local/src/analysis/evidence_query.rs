//! Row-derived evidence facts: the read side of persisted turn rows.
//!
//! [`query_turn_facts`] reads the facts a later change uses to compute most
//! of `SessionEvidence`, straight from the `turn` rows a pass already wrote
//! — instead of by streaming an accumulator over the transcript again.
//!
//! Every query here filters on the same four columns: `environment_key`,
//! `agent`, `session_id`, and `claim_fence`.

use std::collections::{BTreeMap, BTreeSet, VecDeque};

use rusqlite::{Connection, OptionalExtension, params};

use crate::analysis::evidence::{
    CompactionBoundary, DepthExample, EligibilityEvidence, MAX_COMPACTION_BOUNDARIES,
    MAX_EVIDENCE_EXAMPLES, MAX_MODEL_TRANSITIONS, MAX_MODELS, MAX_SUBAGENT_MODELS, MAX_TIER_LABELS,
    ModelTokens, ModelTransition, ParseDiagnostics, RepeatedContextAccounting, SessionTimeRange,
    SignalCoverage, TurnCounts, cap_string, insert_diagnostic_field, record_diagnostic_set_cap,
};
use crate::analysis::interface::{ContentAuthority, ContentKind, ContentPart};
use crate::analysis::jev::{
    JevInputField, JevInputSelection, JevNormalizedCategory, JevNormalizedFields,
};
use crate::analysis::model::{CompactionTrigger, ModelRun};
use crate::analysis::pricing::strip_window_tag;
use crate::analysis::rows::{TurnRow, TurnScope, TurnSessionKey, parse_role};

mod content;
pub use content::{
    query_turn_content, query_turn_content_after, query_turn_content_offset,
    query_turn_content_offset_selected, query_turn_content_page,
};
mod keyset;
mod scope;
pub use keyset::{
    SelectedContentCursor, SelectedContentPage, SelectedContentQueryError, SelectedContentRequest,
    query_turn_content_exact_selected, query_turn_content_keyset_scoped,
    query_turn_content_keyset_selected,
};
pub use scope::{PublishedContentBoundary, ScopedSelectedContentPage, SelectedContentScope};

pub const MAX_CONTENT_QUERY_PARTS: usize = 256;
pub const MAX_CONTENT_QUERY_BYTES: usize = 1024 * 1024;
const MAX_CONTENT_CONTEXT_PARTS: usize = 32;
const MAX_CONTENT_CONTEXT_BYTES: usize = 128 * 1024;

/// One bounded private content part with its stable source identity fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedContentPart {
    pub source_key: String,
    pub thread_id: String,
    pub turn_index: u64,
    pub role: &'static str,
    pub scope: String,
    pub ts_ms: Option<i64>,
    pub uuid: Option<String>,
    pub message_id: Option<String>,
    pub part_index: u32,
    pub part: ContentPart,
    pub context_only: bool,
    /// False when the source has no record identity beyond its current ordinal.
    pub stable_event_identity: bool,
}

/// Explicit limits reached while reading the private content projection.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ContentQueryCoverage {
    pub parts_capped: bool,
    pub bytes_capped: bool,
    pub more_parts: bool,
    pub context_capped: bool,
    pub oversized_parts: u32,
    pub stored_truncated_parts: u32,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct PublishedContent {
    pub publication_fence: i64,
    pub source_generation: Option<i64>,
    pub parts: Vec<PublishedContentPart>,
    pub coverage: ContentQueryCoverage,
    /// Row offset for the next query in the same stable publication.
    pub next_offset: usize,
}

/// The row-derived facts for one session, at one claim fence.
///
/// A later change computes most of `SessionEvidence` from these instead of
/// from `SessionEvidenceAccumulator`. The field-by-field rule each fact
/// follows is documented next to the query that computes it, below.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TurnFacts {
    pub eligibility: EligibilityEvidence,
    /// An output charge proves a request even if the rollout omits all input counts.
    pub codex_request_depth_missing: bool,
    pub max_request_context_tokens: u64,
    pub top_depth_examples: Vec<DepthExample>,
    pub time_range: SessionTimeRange,
    pub by_model: BTreeMap<String, ModelTokens>,
    pub models_capped: bool,
    pub dominant_main_model: Option<String>,
    pub unattributed_turns: u64,
    pub effort_tiers: BTreeMap<String, TurnCounts>,
    pub fast_modes: BTreeMap<String, TurnCounts>,
    pub effort_tiers_by_model: BTreeMap<String, BTreeMap<String, TurnCounts>>,
    pub fast_modes_by_model: BTreeMap<String, BTreeMap<String, TurnCounts>>,
    pub tiers_capped: bool,
    pub effort_signal: SignalCoverage,
    pub speed_signal: SignalCoverage,
    pub delegated_turns: u64,
    pub delegated_models: BTreeSet<String>,
    pub delegated_models_capped: bool,
    pub delegated_model_missing: bool,
    pub cache_read_tokens: u64,
    pub cache_creation_tokens: u64,
    pub fresh_input_tokens: u64,
    pub model_transitions: Vec<ModelTransition>,
    pub transitions_capped: bool,
    pub longest_idle_gap_ms: i64,
    pub idle_gap_ms_total: i64,
    pub manual_compactions: u64,
    pub compaction_boundaries: Vec<CompactionBoundary>,
    pub compactions_capped: bool,
    pub duplicate_turn_identities: u64,
    pub thread_identity_missing: bool,
    /// Repeated-context accounting under cache-write billing: paid context
    /// (`cache_write_tokens`) beyond positive growth, summed over adjacent
    /// `scope = 'main'` assistant turn pairs within one thread.
    pub repeated_context_cache_write_tokens: u64,
    /// The same sum under uncached-input billing: paid context
    /// (`input_tokens`) beyond positive growth.
    pub repeated_context_uncached_input_tokens: u64,
    /// Sum the paid cache-write bucket across all eligible requests.
    pub repeated_context_cache_write_paid_tokens: u64,
    /// The same sum under uncached-input accounting.
    pub repeated_context_uncached_input_paid_tokens: u64,
    pub repeated_context_pairs_considered: u64,
    /// Candidate pairs excluded by route, order, identity, or compaction boundaries.
    pub repeated_context_pairs_skipped: u64,
    pub transient_miss_episodes: u64,
    pub possible_rehydration_episodes: u64,
    /// Only pairs under this contract contribute to the candidate token totals.
    pub repeated_context_accounting: Option<RepeatedContextAccounting>,
    /// Unknown requests or excluded pairs prevent a complete result.
    pub repeated_context_incomplete: bool,
    pub diagnostics: ParseDiagnostics,
}

/// Which rows a mid-pass read should see.
///
/// A pass writes only its own new rows under the claim fence: a resumed
/// source's earlier rows still sit at the session's published fence until
/// the publish transaction re-stamps them (see the `source_resume`
/// migration comment). A read scoped to the claim fence alone would then
/// undercount a resumed source's history for the rest of this pass.
/// `FenceScope` widens the read for exactly the sources this pass
/// resumed. Every other source (read fully this pass) is unaffected: its
/// rows are already complete under the claim fence alone.
pub struct FenceScope<'a> {
    pub claim_fence: i64,
    pub published: Option<PublishedScope<'a>>,
}

/// The published fence a scope's read widens to, and which source keys
/// that widening covers. A source not in `source_keys` is read at
/// [`FenceScope::claim_fence`] alone, even when a scope carries this.
pub struct PublishedScope<'a> {
    pub fence: i64,
    pub source_keys: &'a [String],
}

impl<'a> FenceScope<'a> {
    /// A scope that reads only `fence` — no source resumed this pass, or
    /// this read (the coverage record) is written complete under the
    /// claim fence every pass and never needs the published fence too.
    pub fn single(fence: i64) -> Self {
        Self {
            claim_fence: fence,
            published: None,
        }
    }
}

/// The three values every fence-scoped query binds, in the order its SQL
/// always expects them after `environment_key`/`agent`/`session_id`: the
/// claim fence, the fence a resumed source's earlier rows sit under (the
/// claim fence again when nothing resumed, so the predicate's second half
/// can never match a row the first half did not already match), and a
/// JSON array of which source keys that published fence covers.
///
/// Each query also tests `claim_fence IN (?4, ?5)`. SQLite cannot seek an
/// index on the `OR` predicate, and without the seek it reads every leftover
/// copy of the session. A `+thread_id` sort term prevents the sort order
/// from selecting an index that does not contain the fence.
fn scope_bind_values(scope: &FenceScope<'_>) -> (i64, i64, String) {
    match &scope.published {
        Some(published) => (
            scope.claim_fence,
            published.fence,
            serde_json::to_string(published.source_keys).unwrap_or_else(|_| "[]".to_string()),
        ),
        None => (scope.claim_fence, scope.claim_fence, "[]".to_string()),
    }
}

/// Reads every [`TurnFacts`] field for the rows `key` and `scope` select
/// — see [`FenceScope`].
pub fn query_turn_facts(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<TurnFacts> {
    let mut diagnostics = ParseDiagnostics::new();

    let core = query_core(conn, key, scope)?;
    let top_depth_examples = query_top_depth_examples(conn, key, scope, &mut diagnostics)?;
    let (by_model, models_capped) = query_by_model(conn, key, scope, &mut diagnostics)?;
    let dominant_main_model = query_dominant_main_model(conn, key, scope, &mut diagnostics)?;
    let (effort_tiers, effort_capped) = query_tier_map(
        conn,
        key,
        scope,
        EFFORT_TIERS_SQL,
        "models.effort_tiers",
        &mut diagnostics,
    )?;
    let (fast_modes, fast_capped) = query_tier_map(
        conn,
        key,
        scope,
        FAST_MODES_SQL,
        "models.fast_modes",
        &mut diagnostics,
    )?;
    let (effort_tiers_by_model, effort_model_capped) = query_tiers_by_model(
        conn,
        key,
        scope,
        "effort",
        "models.effort_tiers_by_model",
        &mut diagnostics,
    )?;
    let (fast_modes_by_model, speed_model_capped) = query_tiers_by_model(
        conn,
        key,
        scope,
        "speed",
        "models.fast_modes_by_model",
        &mut diagnostics,
    )?;
    let (effort_signal, speed_signal) = query_signal_coverage(conn, key, scope)?;
    let (delegated_models, delegated_models_capped) =
        query_delegated_models(conn, key, scope, &mut diagnostics)?;
    let (model_transitions, transitions_capped, longest_idle_gap_ms, idle_gap_ms_total) =
        query_transitions_and_idle_gaps(conn, key, scope, &mut diagnostics)?;
    let manual_compactions = query_manual_compactions(conn, key, scope)?;
    let (compaction_boundaries, compactions_capped) =
        query_compaction_boundaries(conn, key, scope, &mut diagnostics)?;
    let duplicate_turn_identities = query_duplicate_turn_identities(conn, key, scope)?;
    let repeated_context = query_repeated_context(conn, key, scope)?;
    let (transient_miss_episodes, possible_rehydration_episodes) =
        query_cache_miss_episodes(conn, key, scope)?;

    Ok(TurnFacts {
        eligibility: core.eligibility,
        codex_request_depth_missing: core.codex_request_depth_missing,
        max_request_context_tokens: core.max_request_context_tokens,
        top_depth_examples,
        time_range: core.time_range,
        by_model,
        models_capped,
        dominant_main_model,
        unattributed_turns: core.unattributed_turns,
        effort_tiers,
        fast_modes,
        effort_tiers_by_model,
        fast_modes_by_model,
        tiers_capped: effort_capped || fast_capped || effort_model_capped || speed_model_capped,
        effort_signal,
        speed_signal,
        delegated_turns: core.delegated_turns,
        delegated_models,
        delegated_models_capped,
        delegated_model_missing: core.delegated_model_missing,
        cache_read_tokens: core.cache_read_tokens,
        cache_creation_tokens: core.cache_creation_tokens,
        fresh_input_tokens: core.fresh_input_tokens,
        model_transitions,
        transitions_capped,
        longest_idle_gap_ms,
        idle_gap_ms_total,
        manual_compactions,
        compaction_boundaries,
        compactions_capped,
        duplicate_turn_identities,
        thread_identity_missing: core.thread_identity_missing,
        repeated_context_cache_write_tokens: repeated_context.cache_write_tokens,
        repeated_context_uncached_input_tokens: repeated_context.uncached_input_tokens,
        repeated_context_cache_write_paid_tokens: repeated_context.cache_write_paid_tokens,
        repeated_context_uncached_input_paid_tokens: repeated_context.uncached_input_paid_tokens,
        repeated_context_pairs_considered: repeated_context.pairs_considered,
        repeated_context_pairs_skipped: repeated_context.pairs_skipped,
        transient_miss_episodes,
        possible_rehydration_episodes,
        repeated_context_accounting: repeated_context.accounting,
        repeated_context_incomplete: repeated_context.incomplete
            || (key.agent == "opencode" && duplicate_turn_identities > 0),
        diagnostics,
    })
}

/// Clamps a SQLite `INTEGER` aggregate to a non-negative token or turn
/// count. Every source column this module reads is a non-negative count,
/// so a negative aggregate can only mean an empty `SUM`, which SQLite
/// already reports as `0` through `COALESCE`; the clamp is a second
/// guard, not the primary defense.
fn as_u64(value: i64) -> u64 {
    value.max(0) as u64
}

/// Records that one bounded collection overflowed, the same way
/// `SessionEvidenceAccumulator::note_collection_cap` does.
fn note_collection_cap(diagnostics: &mut ParseDiagnostics, field: &'static str) {
    if insert_diagnostic_field(&mut diagnostics.capped_collections, field) {
        record_diagnostic_set_cap(diagnostics, "diagnostics.capped_collections");
    }
}

/* --------------------------------------------------------------------
 * Core aggregate: eligibility, context depth, time range, cache sums,
 * unattributed turns, delegated turns, and the two identity flags.
 *
 * An assistant row with no model counts toward `unattributed_turns` (and,
 * when delegated, `delegated_model_missing`) only if it carries at least
 * one billable token. A zero-usage no-model row, such as a harness
 * `<synthetic>` record, has no tokens to attribute to a model, so it does
 * not count.
 * ----------------------------------------------------------------- */

struct Core {
    eligibility: EligibilityEvidence,
    codex_request_depth_missing: bool,
    max_request_context_tokens: u64,
    time_range: SessionTimeRange,
    cache_read_tokens: u64,
    cache_creation_tokens: u64,
    fresh_input_tokens: u64,
    unattributed_turns: u64,
    delegated_turns: u64,
    delegated_model_missing: bool,
    thread_identity_missing: bool,
}

/// "Depth" is `input_tokens + cache_read_tokens + cache_write_tokens` —
/// this equals `Usage::context_tokens()`.
const CORE_SQL: &str = "SELECT
    COUNT(*),
    COALESCE(SUM(role = 'assistant' AND (?2 != 'opencode' OR scope = 'main')), 0),
    COALESCE(SUM(role = 'tool'), 0),
    COALESCE(SUM((input_tokens + cache_read_tokens + cache_write_tokens) > 0)
        FILTER (WHERE ?2 != 'opencode' OR (scope = 'main' AND role = 'assistant')), 0),
    COALESCE(MAX(input_tokens + cache_read_tokens + cache_write_tokens)
        FILTER (WHERE ?2 != 'opencode' OR (scope = 'main' AND role = 'assistant')), 0),
    COALESCE(MIN(ts_ms), 0),
    COALESCE(MAX(ts_ms), 0),
    COALESCE(SUM(ts_ms IS NOT NULL), 0),
    COALESCE(SUM(cache_read_tokens), 0),
    COALESCE(SUM(cache_write_tokens), 0),
    COALESCE(SUM(input_tokens), 0),
    COALESCE(SUM(role = 'assistant' AND model IS NULL AND (input_tokens + output_tokens + cache_read_tokens + cache_write_tokens) > 0), 0),
    COALESCE(SUM(scope = 'delegated'), 0),
    COALESCE(SUM(scope = 'delegated' AND role = 'assistant' AND model IS NULL AND (input_tokens + output_tokens + cache_read_tokens + cache_write_tokens) > 0), 0),
    COALESCE(SUM(uuid IS NULL), 0),
    COUNT(*) FILTER (WHERE ?2 = 'codex' AND role = 'assistant' AND output_tokens > 0
        AND input_tokens + cache_read_tokens + cache_write_tokens = 0)
  FROM turn
 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))";

fn query_core(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<Core> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    conn.query_row(
        CORE_SQL,
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            claim_fence,
            published_fence,
            source_keys_json
        ],
        |row| {
            let turns: i64 = row.get(0)?;
            let assistant_turns: i64 = row.get(1)?;
            let tool_turns: i64 = row.get(2)?;
            let depth_eligible_turns: i64 = row.get(3)?;
            let max_request_context_tokens: i64 = row.get(4)?;
            let first_ts_ms: i64 = row.get(5)?;
            let last_ts_ms: i64 = row.get(6)?;
            let timestamped_turns: i64 = row.get(7)?;
            let cache_read_tokens: i64 = row.get(8)?;
            let cache_creation_tokens: i64 = row.get(9)?;
            let fresh_input_tokens: i64 = row.get(10)?;
            let unattributed_turns: i64 = row.get(11)?;
            let delegated_turns: i64 = row.get(12)?;
            let delegated_model_missing: i64 = row.get(13)?;
            let thread_identity_missing: i64 = row.get(14)?;
            Ok(Core {
                codex_request_depth_missing: row.get::<_, i64>(15)? > 0,
                eligibility: EligibilityEvidence {
                    turns: as_u64(turns),
                    assistant_turns: as_u64(assistant_turns),
                    tool_turns: as_u64(tool_turns),
                    depth_eligible_turns: as_u64(depth_eligible_turns),
                },
                max_request_context_tokens: as_u64(max_request_context_tokens),
                time_range: SessionTimeRange {
                    first_ts_ms,
                    last_ts_ms,
                    timestamped_turns: as_u64(timestamped_turns),
                },
                cache_read_tokens: as_u64(cache_read_tokens),
                cache_creation_tokens: as_u64(cache_creation_tokens),
                fresh_input_tokens: as_u64(fresh_input_tokens),
                unattributed_turns: as_u64(unattributed_turns),
                delegated_turns: as_u64(delegated_turns),
                delegated_model_missing: delegated_model_missing > 0,
                thread_identity_missing: thread_identity_missing > 0,
            })
        },
    )
}

const TURN_ROWS_SQL: &str = "SELECT source_key, thread_id, turn_index, scope, child_id,
        role, ts_ms, model, effort, speed, input_tokens, cache_read_tokens,
        cache_write_tokens, output_tokens, is_compaction_boundary, message_id,
        uuid, parent_uuid, compaction_trigger, compaction_pre_tokens,
        compaction_post_tokens, has_thinking, last_tool, subagent_launches, provider, api,
        cache_write_1h_tokens, accounting_json
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
  ORDER BY source_key, turn_index, thread_id, rowid";

/// Reads the full ordered turn rows for `key` at `claim_fence`, without
/// their `turn_content` text. A later change adds a separate content read.
///
/// Rows come back ordered by `(source_key, turn_index)`, the same order a
/// pass wrote them in. Every returned row carries an empty
/// [`TurnRow::content`] — this query never joins `turn_content`.
pub fn query_turn_rows(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<Vec<TurnRow>> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(TURN_ROWS_SQL)?;
    let rows = statement.query_map(
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            claim_fence,
            published_fence,
            source_keys_json
        ],
        |row| {
            let scope_text: String = row.get(3)?;
            let scope = TurnScope::parse(&scope_text).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    3,
                    rusqlite::types::Type::Text,
                    format!("unrecognized turn scope {scope_text:?}").into(),
                )
            })?;
            let role_text: String = row.get(5)?;
            let role = parse_role(&role_text).ok_or_else(|| {
                rusqlite::Error::FromSqlConversionFailure(
                    5,
                    rusqlite::types::Type::Text,
                    format!("unrecognized turn role {role_text:?}").into(),
                )
            })?;
            let is_compaction_boundary: i64 = row.get(14)?;
            let compaction_pre_tokens: Option<i64> = row.get(19)?;
            let compaction_post_tokens: Option<i64> = row.get(20)?;
            let compaction_trigger: Option<String> = row.get(18)?;
            let has_thinking: i64 = row.get(21)?;
            let accounting = row
                .get::<_, Option<String>>(27)?
                .map(|json| {
                    let value: super::StepAccounting =
                        serde_json::from_str(&json).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                27,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?;
                    if !value.is_valid() {
                        return Err(rusqlite::Error::FromSqlConversionFailure(
                            27,
                            rusqlite::types::Type::Text,
                            "invalid native accounting".into(),
                        ));
                    }
                    Ok(value)
                })
                .transpose()?;
            Ok(TurnRow {
                accounting,
                source_key: row.get(0)?,
                thread_id: row.get(1)?,
                turn_index: as_u64(row.get(2)?),
                scope,
                child_id: row.get(4)?,
                role,
                ts_ms: row.get(6)?,
                model: row.get(7)?,
                provider: row.get(24)?,
                api: row.get(25)?,
                effort: row.get(8)?,
                speed: row.get(9)?,
                input_tokens: as_u64(row.get(10)?),
                cache_read_tokens: as_u64(row.get(11)?),
                cache_write_tokens: as_u64(row.get(12)?),
                cache_write_1h_tokens: as_u64(row.get(26)?),
                output_tokens: as_u64(row.get(13)?),
                is_compaction_boundary: is_compaction_boundary != 0,
                message_id: row.get(15)?,
                uuid: row.get(16)?,
                parent_uuid: row.get(17)?,
                compaction_trigger: compaction_trigger
                    .as_deref()
                    .and_then(CompactionTrigger::parse),
                compaction_pre_tokens: compaction_pre_tokens.map(as_u64),
                compaction_post_tokens: compaction_post_tokens.map(as_u64),
                has_thinking: has_thinking != 0,
                last_tool: row.get(22)?,
                subagent_launches: as_u64(row.get(23)?) as u32,
                content: Vec::new(),
            })
        },
    )?;
    rows.collect()
}

/* --------------------------------------------------------------------
 * Top depth examples.
 * ----------------------------------------------------------------- */

const TOP_DEPTH_EXAMPLES_SQL: &str = "SELECT ts_ms,
        (input_tokens + cache_read_tokens + cache_write_tokens) AS depth, model
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND (?2 != 'opencode' OR (scope = 'main' AND role = 'assistant'))
    AND ts_ms IS NOT NULL
    AND (input_tokens + cache_read_tokens + cache_write_tokens) > 0
  ORDER BY depth DESC, ts_ms ASC, thread_id, turn_index, rowid
  LIMIT ?7";

fn query_top_depth_examples(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<Vec<DepthExample>> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    // One row past the cap tells us whether more qualifying rows exist,
    // without a second COUNT query.
    let limit = (MAX_EVIDENCE_EXAMPLES + 1) as i64;
    let mut statement = conn.prepare(TOP_DEPTH_EXAMPLES_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json,
        limit
    ])?;
    let mut examples = Vec::new();
    while let Some(row) = rows.next()? {
        let ts_ms: i64 = row.get(0)?;
        let depth: i64 = row.get(1)?;
        let model: Option<String> = row.get(2)?;
        let model =
            model.map(|model| cap_string("context.top_depth_examples.model", &model, diagnostics));
        examples.push(DepthExample {
            ts_ms,
            depth_tokens: as_u64(depth),
            model,
        });
    }
    if examples.len() > MAX_EVIDENCE_EXAMPLES {
        examples.truncate(MAX_EVIDENCE_EXAMPLES);
        note_collection_cap(diagnostics, "context.top_depth_examples");
    }
    Ok(examples)
}

/* --------------------------------------------------------------------
 * Per-model token totals.
 * ----------------------------------------------------------------- */

const BY_MODEL_SQL: &str = "SELECT model, input_tokens, output_tokens, cache_read_tokens,
        cache_write_tokens, ts_ms
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND role = 'assistant' AND model IS NOT NULL
  ORDER BY rowid";

fn query_by_model(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<(BTreeMap<String, ModelTokens>, bool)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(BY_MODEL_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut models: BTreeMap<String, ModelTokens> = BTreeMap::new();
    let mut capped = false;
    while let Some(row) = rows.next()? {
        let model: String = row.get(0)?;
        let input: i64 = row.get(1)?;
        let output: i64 = row.get(2)?;
        let cache_read: i64 = row.get(3)?;
        let cache_creation: i64 = row.get(4)?;
        let ts_ms: Option<i64> = row.get(5)?;
        let capped_name = cap_string("models.by_model", &model, diagnostics);
        if capped_name.len() != model.len() {
            capped = true;
        }
        if let Some(tokens) = models.get_mut(&capped_name) {
            add_model_tokens(tokens, input, output, cache_read, cache_creation, ts_ms);
        } else if models.len() == MAX_MODELS {
            capped = true;
            note_collection_cap(diagnostics, "models.by_model");
        } else {
            let mut tokens = ModelTokens::default();
            add_model_tokens(
                &mut tokens,
                input,
                output,
                cache_read,
                cache_creation,
                ts_ms,
            );
            models.insert(capped_name, tokens);
        }
    }
    Ok((models, capped))
}

/// Mirrors `evidence_sink::add_model_tokens`'s exact semantics, including
/// one quirk: while a model's `first_ts_ms` still holds its default of
/// `0`, the next timestamped turn overwrites it outright instead of
/// taking the minimum.
fn add_model_tokens(
    tokens: &mut ModelTokens,
    input: i64,
    output: i64,
    cache_read: i64,
    cache_creation: i64,
    ts_ms: Option<i64>,
) {
    tokens.input = tokens.input.saturating_add(as_u64(input));
    tokens.output = tokens.output.saturating_add(as_u64(output));
    tokens.cache_read = tokens.cache_read.saturating_add(as_u64(cache_read));
    tokens.cache_creation = tokens.cache_creation.saturating_add(as_u64(cache_creation));
    tokens.turns = tokens.turns.saturating_add(1);
    if let Some(ts_ms) = ts_ms {
        if tokens.turns == 1 || tokens.first_ts_ms == 0 {
            tokens.first_ts_ms = ts_ms;
        } else {
            tokens.first_ts_ms = tokens.first_ts_ms.min(ts_ms);
        }
        tokens.last_ts_ms = tokens.last_ts_ms.max(ts_ms);
    }
}

/* --------------------------------------------------------------------
 * Model breakdown and model runs (seam R2).
 *
 * `query_model_breakdown` and `query_model_runs` derive the two fields
 * `SessionMetricsAccumulator` computes for `SessionAnalysis`'s
 * `inclusive_model_breakdown` and `model_runs`
 * (`apps/desktop/src-tauri/src/analysis.rs`). They read the same `turn`
 * rows as `query_by_model` above, but with the `pricing`/`model` shapes
 * the desktop layer expects, and with no `MAX_MODELS`/`MAX_MODEL_RUNS`
 * cap for legacy rows. Native model runs keep the accumulator's 32-run
 * source limit and the reader's 256-source cluster limit.
 * ----------------------------------------------------------------- */

const MODEL_BREAKDOWN_SQL: &str = "SELECT COALESCE(model, ''), input_tokens, output_tokens,
        cache_read_tokens, cache_write_tokens, cache_write_1h_tokens, accounting_json IS NOT NULL
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND (role = 'assistant' OR accounting_json IS NOT NULL) AND (model IS NOT NULL OR accounting_json IS NOT NULL)
    AND (input_tokens != 0 OR output_tokens != 0
         OR cache_read_tokens != 0 OR cache_write_tokens != 0)";

/// Per-model billable token totals over assistant and native accounting rows,
/// at both scopes — the row-derived equivalent of
/// `SessionMetricsAccumulator::model_breakdown_map`, merged across the
/// parent transcript and every sub-agent the same way
/// `merge_model_breakdowns` (`apps/desktop/src-tauri/src/analysis.rs`)
/// does: by simple per-field sum.
///
/// A row's `model` is stripped of its window tag and trimmed the same way
/// `SessionMetricsAccumulator::observe_model_usage` does before it is used
/// as a map key. Native usage without a model keeps an empty key and stays
/// unpriced. Other blank model rows remain excluded.
///
/// `cache_creation_1h_tokens` sums the row's own `cache_write_1h_tokens`
/// column, the same subset `add_usage`
/// (`crates/antiburn-local/src/analysis/metrics_sink/tally.rs`) folds into
/// `SessionMetricsAccumulator::model_breakdown` from `Usage::cache_creation_1h_tokens`,
/// so the two paths stay in parity.
pub fn query_model_breakdown(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<BTreeMap<String, crate::pricing::ModelTokens>> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(MODEL_BREAKDOWN_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut breakdown: BTreeMap<String, crate::pricing::ModelTokens> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let model: String = row.get(0)?;
        let model = strip_window_tag(&model).trim();
        if model.is_empty() && !row.get::<_, bool>(6)? {
            continue;
        }
        let input: i64 = row.get(1)?;
        let output: i64 = row.get(2)?;
        let cache_read: i64 = row.get(3)?;
        let cache_write: i64 = row.get(4)?;
        let cache_write_1h: i64 = row.get(5)?;
        let entry = breakdown.entry(model.to_string()).or_default();
        entry.input_tokens = entry.input_tokens.saturating_add(as_u64(input));
        entry.output_tokens = entry.output_tokens.saturating_add(as_u64(output));
        entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(as_u64(cache_read));
        entry.cache_creation_tokens = entry
            .cache_creation_tokens
            .saturating_add(as_u64(cache_write));
        entry.cache_creation_1h_tokens = entry
            .cache_creation_1h_tokens
            .saturating_add(as_u64(cache_write_1h));
    }
    Ok(breakdown)
}

const PRICING_BREAKDOWN_SQL: &str = "SELECT COALESCE(model, ''),
        COALESCE(speed, json_extract(accounting_json, '$.pricingSpeed')), input_tokens, output_tokens,
        cache_read_tokens, cache_write_tokens, cache_write_1h_tokens, accounting_json IS NOT NULL, ts_ms
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND (role = 'assistant' OR accounting_json IS NOT NULL) AND (model IS NOT NULL OR accounting_json IS NOT NULL)
    AND (input_tokens != 0 OR output_tokens != 0
         OR cache_read_tokens != 0 OR cache_write_tokens != 0)";

/// Return billable token totals grouped by the exact catalog pricing tier.
pub fn query_pricing_breakdown(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<BTreeMap<String, crate::pricing::ModelTokens>> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(PRICING_BREAKDOWN_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut breakdown: BTreeMap<String, crate::pricing::ModelTokens> = BTreeMap::new();
    while let Some(row) = rows.next()? {
        let model: String = row.get(0)?;
        let speed: Option<String> = row.get(1)?;
        let model = strip_window_tag(&model).trim();
        let opencode_step = row.get::<_, bool>(7)?;
        if model.is_empty() && !opencode_step {
            continue;
        }
        // OpenCode V2 can resize step counters to fit the context window.
        let context = if opencode_step {
            0
        } else {
            as_u64(row.get(2)?)
                .saturating_add(as_u64(row.get(4)?))
                .saturating_add(as_u64(row.get(5)?))
        };
        let rate =
            crate::analysis::pricing::request_rate(model, speed.as_deref(), context, row.get(8)?);
        let key = rate.key(model, crate::analysis::pricing::now_ms());
        let entry = breakdown.entry(key).or_default();
        entry.input_tokens = entry.input_tokens.saturating_add(as_u64(row.get(2)?));
        entry.output_tokens = entry.output_tokens.saturating_add(as_u64(row.get(3)?));
        entry.cache_read_tokens = entry.cache_read_tokens.saturating_add(as_u64(row.get(4)?));
        entry.cache_creation_tokens = entry
            .cache_creation_tokens
            .saturating_add(as_u64(row.get(5)?));
        entry.cache_creation_1h_tokens = entry
            .cache_creation_1h_tokens
            .saturating_add(as_u64(row.get(6)?));
    }
    Ok(breakdown)
}

const MODEL_RUNS_SQL: &str = "SELECT source_key, model, effort, json_extract(accounting_json, '$.nativeVariant'), accounting_json IS NOT NULL
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND (role = 'assistant' OR accounting_json IS NOT NULL) AND model IS NOT NULL
    AND (input_tokens != 0 OR output_tokens != 0
         OR cache_read_tokens != 0 OR cache_write_tokens != 0)
   ORDER BY source_key, turn_index, thread_id, rowid";

const MAX_NATIVE_MODEL_RUN_SOURCES: usize = 256;

/// Distinct model, effort, and native variant values with recorded tokens, parent
/// runs first — the row-derived equivalent of
/// `apps/desktop/src-tauri/src/analysis.rs`'s `model_runs_parent_first`.
///
/// A row qualifies the same way a turn qualifies for
/// `SessionMetricsAccumulator::observe_model_usage`'s `ModelRunMark`: an
/// assistant or native accounting row with a model and recorded tokens.
/// The row's own `effort` column already holds `event.thinking_mode`
/// verbatim (`turn_row_from_event`), so no further mapping is needed there.
///
/// `model_runs_for_metrics` (`apps/desktop/src-tauri/src/analysis.rs`)
/// discards the accumulator's first-appearance mark order at the end of
/// each source file's own pass, collecting into a `BTreeSet` and back —
/// so only the *set* of distinct pairs a source file contributes
/// determines the output, not the order its turns arrived in. This
/// mirrors that: rows whose `source_key` is the session's own id (the
/// parent transcript) are grouped and sorted first; every other row's
/// `source_key` names a sub-agent transcript, and those pairs are
/// grouped, sorted, and appended afterward, minus any pair the parent
/// group already contributed — exactly `model_runs_parent_first_lists`'s
/// merge rule.
pub fn query_model_runs(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<Vec<ModelRun>> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(MODEL_RUNS_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut parent_runs: BTreeSet<ModelRun> = BTreeSet::new();
    let mut child_runs: BTreeSet<ModelRun> = BTreeSet::new();
    let mut native_source = None;
    let mut native_source_count = 0_usize;
    let mut native_runs = BTreeSet::new();
    while let Some(row) = rows.next()? {
        let source_key: String = row.get(0)?;
        let model: String = row.get(1)?;
        let model = strip_window_tag(&model).trim();
        if model.is_empty() {
            continue;
        }
        let effort: Option<String> = row.get(2)?;
        let thinking_mode = effort
            .as_deref()
            .map(str::trim)
            .filter(|mode| !mode.is_empty())
            .map(str::to_string);
        let run = ModelRun {
            model: model.to_string(),
            native_variant: row.get(3)?,
            thinking_mode,
        };
        if row.get::<_, bool>(4)? {
            if native_source.as_ref() != Some(&source_key) {
                native_source = Some(source_key.clone());
                native_source_count += 1;
                native_runs.clear();
                if native_source_count > MAX_NATIVE_MODEL_RUN_SOURCES {
                    return Err(rusqlite::Error::FromSqlConversionFailure(
                        0,
                        rusqlite::types::Type::Text,
                        "native model-run source limit exceeded".into(),
                    ));
                }
            }
            if !native_runs.contains(&run)
                && native_runs.len() >= super::metrics_sink::MAX_MODEL_RUNS
            {
                continue;
            }
            native_runs.insert(run.clone());
        }
        if source_key == key.session_id {
            parent_runs.insert(run);
        } else {
            child_runs.insert(run);
        }
    }
    let mut result: Vec<ModelRun> = parent_runs.iter().cloned().collect();
    result.extend(
        child_runs
            .into_iter()
            .filter(|run| !parent_runs.contains(run)),
    );
    Ok(result)
}

/* --------------------------------------------------------------------
 * Dominant main-loop model.
 * ----------------------------------------------------------------- */

/// Groups `scope = 'main'` assistant turns by model and picks the one
/// with the most summed `output_tokens`. Output volume, not turn count,
/// determines the dominant model. A tie breaks on turn count (`COUNT(*)`
/// per model, descending), then the earliest `last_ts_ms` (`MAX(ts_ms)`
/// per model, ascending), then the earliest `turn_index` (`MIN(turn_index)`
/// per model, ascending). This query has no premium-tier order, so these
/// tie-breaks provide a stable result. `LIMIT 1` keeps one bounded row.
const DOMINANT_MAIN_MODEL_SQL: &str = "SELECT model
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND scope = 'main' AND role = 'assistant' AND model IS NOT NULL
  GROUP BY model
  ORDER BY SUM(output_tokens) DESC, COUNT(*) DESC, MAX(ts_ms) ASC, MIN(turn_index) ASC
  LIMIT 1";

fn query_dominant_main_model(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<Option<String>> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(DOMINANT_MAIN_MODEL_SQL)?;
    let model: Option<String> = statement
        .query_row(
            params![
                key.environment_key,
                key.agent,
                key.session_id,
                claim_fence,
                published_fence,
                source_keys_json
            ],
            |row| row.get(0),
        )
        .optional()?;
    Ok(model.map(|model| cap_string("models.dominant_main_model", &model, diagnostics)))
}

/* --------------------------------------------------------------------
 * Effort tiers and fast modes.
 * ----------------------------------------------------------------- */

const EFFORT_TIERS_SQL: &str = "SELECT effort, scope
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND effort IS NOT NULL
  ORDER BY rowid";

const FAST_MODES_SQL: &str = "SELECT speed, scope
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND speed IS NOT NULL
  ORDER BY rowid";

fn query_tier_map(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    sql: &str,
    field: &'static str,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<(BTreeMap<String, TurnCounts>, bool)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(sql)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut map: BTreeMap<String, TurnCounts> = BTreeMap::new();
    let mut capped = false;
    while let Some(row) = rows.next()? {
        let value: String = row.get(0)?;
        let scope: String = row.get(1)?;
        let delegated = scope == "delegated";
        let capped_value = cap_string(field, &value, diagnostics);
        if capped_value.len() != value.len() {
            capped = true;
        }
        if let Some(counts) = map.get_mut(&capped_value) {
            increment_turn_count(counts, delegated);
        } else if map.len() == MAX_TIER_LABELS {
            capped = true;
            note_collection_cap(diagnostics, field);
        } else {
            let mut counts = TurnCounts::default();
            increment_turn_count(&mut counts, delegated);
            map.insert(capped_value, counts);
        }
    }
    Ok((map, capped))
}

type TiersByModel = BTreeMap<String, BTreeMap<String, TurnCounts>>;

fn tiers_by_model_sql(column: &str) -> String {
    format!(
        "SELECT model, {column}, scope FROM turn \
         WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 \
         AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6)))) \
         AND role = 'assistant' AND model IS NOT NULL AND {column} IS NOT NULL ORDER BY rowid"
    )
}

fn query_tiers_by_model(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    column: &str,
    field: &'static str,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<(TiersByModel, bool)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let sql = tiers_by_model_sql(column);
    let mut statement = conn.prepare(&sql)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut result = TiersByModel::new();
    let mut capped = false;
    while let Some(row) = rows.next()? {
        let raw_model: String = row.get(0)?;
        let raw_tier: String = row.get(1)?;
        let scope: String = row.get(2)?;
        let model = cap_string(field, &raw_model, diagnostics);
        let tier = cap_string(field, &raw_tier, diagnostics);
        if model.len() != raw_model.len() || tier.len() != raw_tier.len() {
            capped = true;
        }
        if !result.contains_key(&model) && result.len() == MAX_MODELS {
            capped = true;
            note_collection_cap(diagnostics, field);
            continue;
        }
        let tiers = result.entry(model).or_default();
        if !tiers.contains_key(&tier) && tiers.len() == MAX_TIER_LABELS {
            capped = true;
            note_collection_cap(diagnostics, field);
            continue;
        }
        increment_turn_count(tiers.entry(tier).or_default(), scope == "delegated");
    }
    Ok((result, capped))
}

fn increment_turn_count(counts: &mut TurnCounts, delegated: bool) {
    if delegated {
        counts.delegated = counts.delegated.saturating_add(1);
    } else {
        counts.main_loop = counts.main_loop.saturating_add(1);
    }
}

/* --------------------------------------------------------------------
 * Effort/speed signal coverage.
 * ----------------------------------------------------------------- */

const SIGNAL_COVERAGE_SQL: &str = "SELECT
    COALESCE(SUM(role = 'assistant' AND model IS NOT NULL), 0),
    COALESCE(SUM(role = 'assistant' AND model IS NOT NULL AND effort IS NOT NULL), 0),
    COALESCE(SUM(role = 'assistant' AND model IS NOT NULL AND speed IS NOT NULL), 0)
  FROM turn
 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))";

fn query_signal_coverage(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<(SignalCoverage, SignalCoverage)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    conn.query_row(
        SIGNAL_COVERAGE_SQL,
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            claim_fence,
            published_fence,
            source_keys_json
        ],
        |row| {
            let eligible: i64 = row.get(0)?;
            let effort_present: i64 = row.get(1)?;
            let speed_present: i64 = row.get(2)?;
            let eligible_turns = as_u64(eligible);
            Ok((
                SignalCoverage {
                    eligible_turns,
                    present_turns: as_u64(effort_present),
                },
                SignalCoverage {
                    eligible_turns,
                    present_turns: as_u64(speed_present),
                },
            ))
        },
    )
}

/* --------------------------------------------------------------------
 * Delegated models.
 * ----------------------------------------------------------------- */

const DELEGATED_MODELS_SQL: &str = "SELECT model
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND scope = 'delegated' AND role = 'assistant' AND model IS NOT NULL
  ORDER BY rowid";

fn query_delegated_models(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<(BTreeSet<String>, bool)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(DELEGATED_MODELS_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut models = BTreeSet::new();
    let mut capped = false;
    while let Some(row) = rows.next()? {
        let model: String = row.get(0)?;
        let capped_model = cap_string("subagents.delegated_models", &model, diagnostics);
        if capped_model.len() != model.len() {
            capped = true;
        }
        if models.contains(&capped_model) {
            continue;
        }
        if models.len() == MAX_SUBAGENT_MODELS {
            capped = true;
            note_collection_cap(diagnostics, "subagents.delegated_models");
        } else {
            models.insert(capped_model);
        }
    }
    Ok((models, capped))
}

/* --------------------------------------------------------------------
 * Model transitions and idle gaps: one ordered scan of the main-loop
 * rows, per thread.
 * ----------------------------------------------------------------- */

const MAIN_THREAD_SCAN_SQL: &str = "SELECT thread_id, ts_ms, model
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND scope = 'main'
  ORDER BY +thread_id, turn_index, rowid";

/// Mirrors `evidence_sink::observe_cache_and_compaction`'s model-transition
/// and idle-gap tracking exactly, with one difference: this scan resets
/// the active model and the previous timestamp at each `thread_id`
/// boundary, so a transition or a gap never crosses two threads.
fn query_transitions_and_idle_gaps(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<(Vec<ModelTransition>, bool, i64, i64)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(MAIN_THREAD_SCAN_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut transitions = Vec::new();
    let mut capped = false;
    let mut longest_idle_gap_ms: i64 = 0;
    let mut idle_gap_ms_total: i64 = 0;
    let mut current_thread: Option<String> = None;
    let mut active_model: Option<String> = None;
    let mut previous_ts: Option<i64> = None;
    while let Some(row) = rows.next()? {
        let thread_id: String = row.get(0)?;
        let ts_ms: Option<i64> = row.get(1)?;
        let model: Option<String> = row.get(2)?;
        if current_thread.as_deref() != Some(thread_id.as_str()) {
            current_thread = Some(thread_id);
            active_model = None;
            previous_ts = None;
        }
        if let Some(model) = model.as_deref() {
            if let Some(previous) = active_model.as_deref()
                && previous != model
                && let Some(ts_ms) = ts_ms
            {
                let from_model =
                    cap_string("cache.model_transitions.from_model", previous, diagnostics);
                let to_model = cap_string("cache.model_transitions.to_model", model, diagnostics);
                if from_model.len() != previous.len() || to_model.len() != model.len() {
                    capped = true;
                }
                if transitions.len() == MAX_MODEL_TRANSITIONS {
                    capped = true;
                    note_collection_cap(diagnostics, "cache.model_transitions");
                } else {
                    transitions.push(ModelTransition {
                        ts_ms,
                        from_model,
                        to_model,
                    });
                }
            }
            active_model = Some(model.to_owned());
        }
        if let Some(ts_ms) = ts_ms {
            if let Some(previous) = previous_ts {
                let gap = ts_ms.saturating_sub(previous).max(0);
                longest_idle_gap_ms = longest_idle_gap_ms.max(gap);
                idle_gap_ms_total = idle_gap_ms_total.saturating_add(gap);
            }
            previous_ts = Some(ts_ms);
        }
    }
    Ok((transitions, capped, longest_idle_gap_ms, idle_gap_ms_total))
}

/* --------------------------------------------------------------------
 * Compactions.
 * ----------------------------------------------------------------- */

const MANUAL_COMPACTIONS_SQL: &str = "SELECT COALESCE(
        SUM(is_compaction_boundary = 1 AND compaction_trigger = ?7), 0)
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND scope = 'main'";

fn query_manual_compactions(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<u64> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let count: i64 = conn.query_row(
        MANUAL_COMPACTIONS_SQL,
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            claim_fence,
            published_fence,
            source_keys_json,
            CompactionTrigger::Manual.as_str()
        ],
        |row| row.get(0),
    )?;
    Ok(as_u64(count))
}

const COMPACTION_BOUNDARIES_SQL: &str = "SELECT ts_ms, compaction_trigger,
        compaction_pre_tokens, compaction_post_tokens
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND scope = 'main' AND is_compaction_boundary = 1
  ORDER BY +thread_id, turn_index, rowid
  LIMIT ?7";

fn query_compaction_boundaries(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
    diagnostics: &mut ParseDiagnostics,
) -> rusqlite::Result<(Vec<CompactionBoundary>, bool)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let limit = (MAX_COMPACTION_BOUNDARIES + 1) as i64;
    let mut statement = conn.prepare(COMPACTION_BOUNDARIES_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json,
        limit
    ])?;
    let mut boundaries = Vec::new();
    while let Some(row) = rows.next()? {
        let ts_ms: Option<i64> = row.get(0)?;
        let trigger: Option<String> = row.get(1)?;
        let pre_tokens: Option<i64> = row.get(2)?;
        let post_tokens: Option<i64> = row.get(3)?;
        boundaries.push(CompactionBoundary {
            ts_ms: ts_ms.unwrap_or(0),
            trigger: trigger.as_deref().and_then(CompactionTrigger::parse),
            pre_tokens: pre_tokens.map(as_u64),
            post_tokens: post_tokens.map(as_u64),
        });
    }
    let capped = boundaries.len() > MAX_COMPACTION_BOUNDARIES;
    if capped {
        boundaries.truncate(MAX_COMPACTION_BOUNDARIES);
        note_collection_cap(diagnostics, "compactions.boundaries");
    }
    Ok((boundaries, capped))
}

/* --------------------------------------------------------------------
 * Duplicate thread identities.
 * ----------------------------------------------------------------- */

const DUPLICATE_TURN_IDENTITIES_SQL: &str = "SELECT COUNT(*) FROM (
        SELECT uuid FROM turn
         WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
           AND uuid IS NOT NULL
         GROUP BY uuid
        HAVING COUNT(DISTINCT source_key) > 1 OR (?2 = 'opencode' AND COUNT(*) > 1)
    )";

fn query_duplicate_turn_identities(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<u64> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let count: i64 = conn.query_row(
        DUPLICATE_TURN_IDENTITIES_SQL,
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            claim_fence,
            published_fence,
            source_keys_json
        ],
        |row| row.get(0),
    )?;
    Ok(as_u64(count))
}

/* --------------------------------------------------------------------
 * Repeated-context accounting: paid context beyond positive growth,
 * summed over adjacent `scope = 'main'` assistant turn pairs within one
 * thread. See `RepeatedContext` in `evidence.rs`.
 * ----------------------------------------------------------------- */

/// Scan all main rows so intervening links and compactions can break request pairs.
const REPEATED_CONTEXT_SCAN_SQL: &str = "SELECT thread_id, ts_ms, input_tokens,
        cache_read_tokens, cache_write_tokens, is_compaction_boundary,
        source_key, role, model, provider, api, uuid, parent_uuid, turn_index, output_tokens
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND scope = 'main'
  ORDER BY source_key, thread_id, turn_index, rowid";

struct RepeatedContextTotals {
    accounting: Option<RepeatedContextAccounting>,
    incomplete: bool,
    cache_write_tokens: u64,
    uncached_input_tokens: u64,
    /// Sum the paid cache-write bucket across all eligible requests.
    cache_write_paid_tokens: u64,
    /// The same sum under uncached-input accounting.
    uncached_input_paid_tokens: u64,
    pairs_considered: u64,
    pairs_skipped: u64,
}

/// Match explicit native routes, not model names or session-wide provider hints.
/// OpenCode v1.2.15 Session.getUsage and Pi's native API adapters emit disjoint input, cache-read, and cache-write buckets.
fn request_accounting(
    agent: &str,
    provider: Option<&str>,
    api: Option<&str>,
) -> Option<RepeatedContextAccounting> {
    use RepeatedContextAccounting::{CacheWrite, UncachedInput};
    match (agent, provider, api) {
        ("claude" | "claude-code", None, None)
        | (
            "claude" | "claude-code",
            Some("anthropic"),
            None | Some("messages" | "anthropic-messages"),
        ) => Some(CacheWrite),
        ("codex", None, None)
        | ("codex", Some("openai"), None | Some("responses" | "openai-responses")) => {
            Some(UncachedInput)
        }
        ("opencode", Some("anthropic"), None) => Some(CacheWrite),
        ("opencode", Some("openai"), None) => Some(UncachedInput),
        ("pi", Some("anthropic"), Some("anthropic-messages")) => Some(CacheWrite),
        ("pi", Some("openai"), Some("openai-responses" | "openai-completions"))
        | ("pi", Some("openai-codex"), Some("openai-codex-responses")) => Some(UncachedInput),
        _ => None,
    }
}

/// Retain one previous request and one link. Other billing modes remain excluded from this contract's partial total.
fn query_repeated_context(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<RepeatedContextTotals> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(REPEATED_CONTEXT_SCAN_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut cache_write_tokens: u64 = 0;
    let mut uncached_input_tokens: u64 = 0;
    let mut cache_write_paid_tokens: u64 = 0;
    let mut uncached_input_paid_tokens: u64 = 0;
    let mut pairs_considered: u64 = 0;
    let mut pairs_skipped: u64 = 0;
    let mut accounting = request_accounting(key.agent, None, None);
    let mut incomplete = false;
    let mut current_thread = None;
    let mut previous = None;
    let mut last_uuid: Option<String> = None;
    let mut last_index: Option<i64> = None;
    while let Some(row) = rows.next()? {
        let thread_id: String = row.get(0)?;
        let ts_ms: Option<i64> = row.get(1)?;
        let input_tokens: i64 = row.get(2)?;
        let cache_read_tokens: i64 = row.get(3)?;
        let cache_write: i64 = row.get(4)?;
        let is_compaction_boundary: bool = row.get(5)?;
        let source_key: String = row.get(6)?;
        let role: String = row.get(7)?;
        let model: Option<String> = row.get(8)?;
        let provider: Option<String> = row.get(9)?;
        let api: Option<String> = row.get(10)?;
        let uuid: Option<String> = row.get(11)?;
        let parent_uuid: Option<String> = row.get(12)?;
        let turn_index: i64 = row.get(13)?;
        let thread = (source_key, thread_id);
        if current_thread.as_ref() != Some(&thread) {
            current_thread = Some(thread);
            previous = None;
            last_uuid = None;
            last_index = None;
        }
        let linked = if key.agent == "opencode" {
            // The OpenCode reader validates snapshot order. Native parentID is not a predecessor link.
            last_index.is_none_or(|index| index.checked_add(1) == Some(turn_index))
                && uuid.as_deref().is_some_and(|id| !id.is_empty())
                && uuid != last_uuid
        } else if key.agent == "codex" {
            last_index.is_none_or(|index| index.checked_add(1) == Some(turn_index))
                && (parent_uuid.is_none() || (last_uuid.is_some() && parent_uuid == last_uuid))
        } else {
            uuid.as_deref().is_some_and(|id| !id.is_empty())
                && last_uuid.is_some()
                && parent_uuid == last_uuid
                && uuid != last_uuid
        };
        last_uuid = uuid;
        last_index = Some(turn_index);
        incomplete |= key.agent == "opencode" && is_compaction_boundary;
        if is_compaction_boundary || !linked {
            if previous.take().is_some() {
                pairs_skipped = pairs_skipped.saturating_add(1);
                incomplete = true;
            }
            if is_compaction_boundary {
                continue;
            }
        }
        if role != "assistant" {
            continue;
        }
        let mode = request_accounting(key.agent, provider.as_deref(), api.as_deref());
        if accounting.is_none() {
            accounting = mode;
        }
        let depth = as_u64(input_tokens)
            .saturating_add(as_u64(cache_read_tokens))
            .saturating_add(as_u64(cache_write));
        if key.agent == "codex" && depth == 0 && row.get::<_, i64>(14)? == 0 {
            continue;
        }
        if mode.is_none()
            || mode != accounting
            || model.as_deref().is_none_or(|model| model.trim().is_empty())
            || depth == 0
        {
            incomplete = true;
            pairs_skipped = pairs_skipped.saturating_add(u64::from(previous.take().is_some()));
            continue;
        }
        cache_write_paid_tokens = cache_write_paid_tokens.saturating_add(as_u64(cache_write));
        uncached_input_paid_tokens =
            uncached_input_paid_tokens.saturating_add(as_u64(input_tokens));
        let route = (model, provider, api);
        if let Some((previous_ts, previous_depth, previous_route)) = previous {
            let in_order = matches!((previous_ts, ts_ms), (Some(previous_ts), Some(ts_ms)) if ts_ms >= previous_ts);
            if in_order && route == previous_route {
                pairs_considered = pairs_considered.saturating_add(1);
                let growth = depth.saturating_sub(previous_depth);
                let paid_cache_write = as_u64(cache_write);
                let paid_uncached_input = as_u64(input_tokens);
                cache_write_tokens =
                    cache_write_tokens.saturating_add(paid_cache_write.saturating_sub(growth));
                uncached_input_tokens = uncached_input_tokens
                    .saturating_add(paid_uncached_input.saturating_sub(growth));
            } else {
                pairs_skipped = pairs_skipped.saturating_add(1);
                incomplete = true;
            }
        }
        previous = Some((ts_ms, depth, route));
    }
    Ok(RepeatedContextTotals {
        accounting,
        incomplete,
        cache_write_tokens,
        uncached_input_tokens,
        cache_write_paid_tokens,
        uncached_input_paid_tokens,
        pairs_considered,
        pairs_skipped,
    })
}

#[derive(Clone)]
struct CacheEpisodeTurn {
    source_key: String,
    thread_id: String,
    timestamp_ms: Option<i64>,
    context_tokens: u64,
    cache_read_tokens: u64,
    one_hour_cache_active: bool,
    model: Option<String>,
    provider: Option<String>,
    api: Option<String>,
    user_inactive_secs: Option<u64>,
    linked: bool,
}

const CACHE_EPISODE_SCAN_SQL: &str = "SELECT source_key, thread_id, ts_ms, input_tokens,
        cache_read_tokens, cache_write_tokens, is_compaction_boundary, role, model,
        provider, api, uuid, parent_uuid, turn_index, cache_write_1h_tokens
   FROM turn
  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
    AND claim_fence IN (?4, ?5) AND (claim_fence = ?4 OR (claim_fence = ?5 AND source_key IN (SELECT value FROM json_each(?6))))
    AND scope = 'main'
  ORDER BY source_key, thread_id, turn_index, rowid";

fn query_cache_miss_episodes(
    conn: &Connection,
    key: &TurnSessionKey<'_>,
    scope: &FenceScope<'_>,
) -> rusqlite::Result<(u64, u64)> {
    let (claim_fence, published_fence, source_keys_json) = scope_bind_values(scope);
    let mut statement = conn.prepare(CACHE_EPISODE_SCAN_SQL)?;
    let mut rows = statement.query(params![
        key.environment_key,
        key.agent,
        key.session_id,
        claim_fence,
        published_fence,
        source_keys_json
    ])?;
    let mut window = VecDeque::with_capacity(3);
    let mut current_thread: Option<(String, String)> = None;
    let mut previous_timestamp = None;
    let mut last_user_timestamp = None;
    let mut last_identity: Option<String> = None;
    let mut last_index: Option<i64> = None;
    let mut continuity_since_assistant = true;
    let mut one_hour_cache_expires_ms: Option<i64> = None;
    let mut one_hour_cache_route: Option<(Option<String>, Option<String>, Option<String>)> = None;
    let mut transient = 0_u64;
    let mut possible_rehydrations = 0_u64;

    while let Some(row) = rows.next()? {
        let source_key: String = row.get(0)?;
        let thread_id: String = row.get(1)?;
        let timestamp_ms: Option<i64> = row.get(2)?;
        let input_tokens = as_u64(row.get(3)?);
        let cache_read_tokens = as_u64(row.get(4)?);
        let cache_write_tokens = as_u64(row.get(5)?);
        let compaction: bool = row.get(6)?;
        let role: String = row.get(7)?;
        let model: Option<String> = row.get(8)?;
        let provider: Option<String> = row.get(9)?;
        let api: Option<String> = row.get(10)?;
        let uuid: Option<String> = row.get(11)?;
        let parent_uuid: Option<String> = row.get(12)?;
        let turn_index: i64 = row.get(13)?;
        let cache_write_1h_tokens = as_u64(row.get(14)?);
        let thread = (source_key.clone(), thread_id.clone());
        if current_thread.as_ref() != Some(&thread) {
            current_thread = Some(thread);
            window.clear();
            previous_timestamp = None;
            last_user_timestamp = None;
            last_identity = None;
            last_index = None;
            continuity_since_assistant = true;
            one_hour_cache_expires_ms = None;
            one_hour_cache_route = None;
        }
        if compaction {
            window.clear();
            last_user_timestamp = None;
            continuity_since_assistant = true;
            one_hour_cache_expires_ms = None;
            one_hour_cache_route = None;
        }
        let linked = if key.agent == "opencode" {
            // OpenCode validates persisted order; parentID names the answered user message.
            last_index.is_none_or(|previous| previous.checked_add(1) == Some(turn_index))
                && uuid.as_deref().is_some_and(|id| !id.is_empty())
                && uuid != last_identity
        } else {
            match (last_identity.as_deref(), parent_uuid.as_deref()) {
                (Some(previous), Some(parent)) => previous == parent,
                (None, None) => true,
                _ => false,
            }
        };
        last_identity = uuid;
        last_index = Some(turn_index);
        continuity_since_assistant &= linked;
        if !linked {
            one_hour_cache_expires_ms = None;
            one_hour_cache_route = None;
        }
        if role == "user" {
            last_user_timestamp = timestamp_ms;
            continue;
        }
        if role != "assistant" {
            continue;
        }
        let route = (model.clone(), provider.clone(), api.clone());
        if one_hour_cache_route
            .as_ref()
            .is_some_and(|previous_route| previous_route != &route)
        {
            one_hour_cache_expires_ms = None;
        }
        one_hour_cache_route = Some(route);
        let one_hour_cache_active = if let Some(timestamp_ms) = timestamp_ms {
            if one_hour_cache_expires_ms.is_some_and(|expires| timestamp_ms >= expires) {
                one_hour_cache_expires_ms = None;
            }
            if cache_write_1h_tokens > 0 {
                one_hour_cache_expires_ms = Some(timestamp_ms.saturating_add(60 * 60 * 1_000));
            } else if one_hour_cache_expires_ms.is_some() && cache_read_tokens > 0 {
                // Anthropic refreshes this TTL at the start of each cache hit.
                one_hour_cache_expires_ms = Some(timestamp_ms.saturating_add(60 * 60 * 1_000));
            }
            one_hour_cache_expires_ms.is_some()
        } else {
            one_hour_cache_expires_ms = None;
            false
        };
        let inactive = timestamp_ms
            .zip(last_user_timestamp)
            .zip(previous_timestamp)
            .and_then(|((current, prompt), previous)| {
                (prompt >= previous && current >= prompt)
                    .then(|| u64::try_from((prompt - previous) / 1_000).unwrap_or(0))
            });
        let turn = CacheEpisodeTurn {
            source_key,
            thread_id,
            timestamp_ms,
            context_tokens: input_tokens
                .saturating_add(cache_read_tokens)
                .saturating_add(cache_write_tokens),
            cache_read_tokens,
            one_hour_cache_active,
            model,
            provider,
            api,
            user_inactive_secs: inactive,
            linked: continuity_since_assistant,
        };
        previous_timestamp = timestamp_ms;
        last_user_timestamp = None;
        continuity_since_assistant = true;
        if turn.context_tokens == 0 {
            window.clear();
            one_hour_cache_expires_ms = None;
            one_hour_cache_route = None;
            continue;
        }
        window.push_back(turn);
        if window.len() == 3 {
            let prior = &window[0];
            let miss = &window[1];
            let recovered = &window[2];
            if recovered_cache_hit(prior, miss, recovered)
                && let Some(idle) = miss.user_inactive_secs
            {
                if idle
                    >= cache_rehydration_idle_secs(
                        key.agent,
                        prior.provider.as_deref(),
                        prior.api.as_deref(),
                        prior.one_hour_cache_active,
                    )
                    .unwrap_or(u64::MAX)
                {
                    possible_rehydrations = possible_rehydrations.saturating_add(1);
                } else {
                    transient = transient.saturating_add(1);
                }
            }
            window.pop_front();
        }
    }
    Ok((transient, possible_rehydrations))
}

fn recovered_cache_hit(
    previous: &CacheEpisodeTurn,
    miss: &CacheEpisodeTurn,
    recovered: &CacheEpisodeTurn,
) -> bool {
    previous.source_key == miss.source_key
        && miss.source_key == recovered.source_key
        && previous.thread_id == miss.thread_id
        && miss.thread_id == recovered.thread_id
        && previous.timestamp_ms.is_some()
        && miss.timestamp_ms.is_some()
        && recovered.timestamp_ms.is_some()
        && previous.timestamp_ms <= miss.timestamp_ms
        && miss.timestamp_ms <= recovered.timestamp_ms
        && previous.linked
        && miss.linked
        && recovered.linked
        && previous.model == miss.model
        && miss.model == recovered.model
        && previous.provider == miss.provider
        && miss.provider == recovered.provider
        && previous.api == miss.api
        && miss.api == recovered.api
        && previous.context_tokens > 0
        && miss.context_tokens as f64 / previous.context_tokens as f64 >= 0.8
        && recovered.context_tokens as f64 / miss.context_tokens as f64 >= 0.8
        && cache_read_ratio(previous) >= 0.5
        && cache_read_ratio(miss) < 0.5
        && cache_read_ratio(recovered) >= 0.5
}

fn cache_read_ratio(turn: &CacheEpisodeTurn) -> f64 {
    if turn.context_tokens == 0 {
        0.0
    } else {
        turn.cache_read_tokens as f64 / turn.context_tokens as f64
    }
}

fn cache_rehydration_idle_secs(
    agent: &str,
    provider: Option<&str>,
    api: Option<&str>,
    one_hour_cache: bool,
) -> Option<u64> {
    match (agent, provider, api) {
        ("claude" | "claude-code", None, None)
        | ("claude" | "claude-code", Some("anthropic"), None) => Some(60 * 60),
        (_, Some("anthropic"), Some("messages" | "anthropic-messages"))
            if agent == "claude" || agent == "claude-code" || one_hour_cache =>
        {
            Some(60 * 60)
        }
        ("pi", Some("anthropic"), Some("messages" | "anthropic-messages"))
        | ("opencode", Some("anthropic"), None) => {
            Some(if one_hour_cache { 60 * 60 } else { 5 * 60 })
        }
        ("codex", None, None)
        | ("codex", Some("openai"), None)
        | ("opencode", Some("openai"), None)
        | (_, Some("openai"), Some("responses" | "openai-responses" | "openai-completions"))
        | (_, Some("openai-codex"), Some("openai-codex-responses")) => Some(30 * 60),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::content::{ContentQueryRange, content_query_sql, query_content_range};
    use super::*;
    use crate::analysis::EVIDENCE_STRING_CAP;
    use crate::analysis::rows::{TURN_MIGRATIONS, TurnRow, TurnScope, insert_turn_rows};

    #[test]
    fn selected_normalized_fields_use_utf8_bytes_for_page_limits() {
        let conn = test_connection();
        let rows = (0..5)
            .map(|index| base_row("source", index))
            .collect::<Vec<_>>();
        insert_turn_rows(&conn, &KEY, 1, &rows).unwrap();
        let selected = serde_json::json!({"command": "😀".repeat(60 * 1024)}).to_string();
        let fields = serde_json::json!({"category": "bash_command", "values": {"bash_command_input": selected}, "malformed": false}).to_string();
        conn.execute("INSERT INTO turn_content (turn_rowid, part_index, kind, content, truncated, authority, tool_name, normalized_fields_json)
            SELECT rowid, 0, 'tool_input', CAST('{}' AS BLOB), 0, 'assistant', 'bash', ?1 FROM turn", [fields]).unwrap();
        let page = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            0,
            JevInputSelection::from_fields(&[JevInputField::BashCommandInput]),
        )
        .unwrap();
        assert_eq!(page.parts.len(), 4);
        assert!(page.coverage.bytes_capped && page.coverage.more_parts);
        assert_eq!(page.next_offset, 4);
        let bytes = page
            .parts
            .iter()
            .map(|part| {
                part.part.normalized_fields.as_ref().unwrap().values
                    [&JevInputField::BashCommandInput]
                    .len()
            })
            .sum::<usize>();
        assert!(bytes <= MAX_CONTENT_QUERY_BYTES);
        let tail = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            page.next_offset,
            JevInputSelection::from_fields(&[JevInputField::BashCommandInput]),
        )
        .unwrap();
        assert_eq!(tail.parts.len(), 1);
        assert!(!tail.coverage.more_parts);
    }

    #[test]
    fn fact_queries_seek_the_claim_fence() {
        let conn = test_connection();
        let tiers = tiers_by_model_sql("effort");
        for sql in [
            CORE_SQL,
            TURN_ROWS_SQL,
            TOP_DEPTH_EXAMPLES_SQL,
            BY_MODEL_SQL,
            MODEL_BREAKDOWN_SQL,
            PRICING_BREAKDOWN_SQL,
            MODEL_RUNS_SQL,
            DOMINANT_MAIN_MODEL_SQL,
            EFFORT_TIERS_SQL,
            FAST_MODES_SQL,
            &tiers,
            SIGNAL_COVERAGE_SQL,
            DELEGATED_MODELS_SQL,
            MAIN_THREAD_SCAN_SQL,
            MANUAL_COMPACTIONS_SQL,
            COMPACTION_BOUNDARIES_SQL,
            DUPLICATE_TURN_IDENTITIES_SQL,
            REPEATED_CONTEXT_SCAN_SQL,
            CACHE_EPISODE_SCAN_SQL,
        ] {
            let mut statement = conn.prepare(&format!("EXPLAIN QUERY PLAN {sql}")).unwrap();
            let binds = vec![1_i64; statement.parameter_count()];
            let plan = statement
                .query_map(rusqlite::params_from_iter(binds), |row| {
                    row.get::<_, String>(3)
                })
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            let turn_steps = plan
                .iter()
                .filter(|step| step.contains(" turn "))
                .collect::<Vec<_>>();
            assert!(!turn_steps.is_empty(), "{sql}");
            assert!(
                turn_steps.iter().all(|step| step.contains("claim_fence=?")),
                "{sql}\n{plan:?}"
            );
        }
    }

    #[test]
    fn leftover_fences_do_not_change_plain_or_resumed_facts() {
        let published_sources = vec!["s1".to_owned()];
        let facts = |leftovers: bool| {
            let conn = test_connection();
            let published = (0..4).map(|i| base_row("s1", i)).collect::<Vec<_>>();
            let claimed = (4..6).map(|i| base_row("s1", i)).collect::<Vec<_>>();
            if leftovers {
                insert_turn_rows(&conn, &KEY, 3, &published).unwrap();
                insert_turn_rows(&conn, &KEY, 8, &claimed).unwrap();
            }
            insert_turn_rows(&conn, &KEY, 5, &published).unwrap();
            insert_turn_rows(&conn, &KEY, 9, &claimed).unwrap();
            let plain = query_turn_facts(&conn, &KEY, &FenceScope::single(5)).unwrap();
            let resumed = query_turn_facts(
                &conn,
                &KEY,
                &FenceScope {
                    claim_fence: 9,
                    published: Some(PublishedScope {
                        fence: 5,
                        source_keys: &published_sources,
                    }),
                },
            )
            .unwrap();
            format!("{plain:?}\n{resumed:?}")
        };
        assert_eq!(facts(false), facts(true));
    }

    pub(super) const KEY: TurnSessionKey<'static> = TurnSessionKey {
        environment_key: "native",
        agent: "claude",
        session_id: "s1",
    };

    #[test]
    fn profile_selected_content_pagination_and_query_plan() {
        let conn = test_connection();
        let rows = (0..8192)
            .map(|index| base_row("source", index))
            .collect::<Vec<_>>();
        insert_turn_rows(&conn, &KEY, 1, &rows).unwrap();
        conn.execute("INSERT INTO turn_content (turn_rowid, part_index, kind, content, truncated, authority)
            SELECT rowid, 0, 'assistant', CAST('synthetic selected evidence' AS BLOB), 0, 'assistant' FROM turn", []).unwrap();
        let plan = conn
            .prepare(&format!(
                "EXPLAIN QUERY PLAN {}",
                content_query_sql(
                    super::content::fence_predicate(true),
                    false,
                    super::scope::SCOPE_PREDICATE,
                )
            ))
            .unwrap()
            .query_map(
                rusqlite::named_params! {
                    ":environment_key": "native",
                    ":agent": "claude",
                    ":session_id": "s1",
                    ":claim_fence": 1,
                    ":max_part_bytes": 262144,
                    ":after_ms": Option::<i64>::None,
                    ":source_positions": "{}",
                    ":before_watermark": 0,
                    ":selection": 2,
                    ":content_scope": Option::<String>::None,
                },
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        println!("phase6 selected query plan: {}", plan.join("; "));
        let optimized = super::keyset::query_sql(false, true, false, true, false);
        let optimized_plan = conn
            .prepare(&format!("EXPLAIN QUERY PLAN {optimized}"))
            .unwrap()
            .query_map(
                rusqlite::named_params! {
                    ":environment_key": "native",
                    ":agent": "claude",
                    ":session_id": "s1",
                    ":claim_fence": 1,
                    ":limit": 257,
                    ":max_part_bytes": 262144,
                    ":after_ms": Option::<i64>::None,
                    ":source_positions": "{}",
                    ":before_watermark": 0,
                    ":offset": 7936,
                    ":selection": 2,
                    ":content_scope": Option::<String>::None,
                },
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            optimized_plan
                .iter()
                .any(|line| line.contains("turn_content_source_page")),
            "{}",
            optimized_plan.join("; ")
        );
        assert!(
            !optimized_plan
                .iter()
                .any(|line| line == "USE TEMP B-TREE FOR ORDER BY")
        );
        for (recent, index_name) in [
            (false, "turn_content_source_page"),
            (true, "turn_content_recent_page"),
        ] {
            let sql = super::keyset::query_sql(recent, true, false, false, true);
            let plan = conn
                .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
                .unwrap()
                .query_map(
                    rusqlite::named_params! {
                        ":environment_key": "native",
                        ":agent": "claude",
                        ":session_id": "s1",
                        ":claim_fence": 1,
                        ":limit": 257,
                        ":max_part_bytes": 262144,
                        ":after_ms": Option::<i64>::None,
                        ":source_positions": "{}",
                        ":before_watermark": 0,
                        ":selection": 2,
                        ":content_scope": Option::<String>::None,
                    },
                    |row| row.get::<_, String>(3),
                )
                .unwrap()
                .collect::<rusqlite::Result<Vec<_>>>()
                .unwrap();
            assert!(
                plan.iter().any(|line| line.contains(index_name)),
                "{plan:?}"
            );
            assert!(
                !plan
                    .iter()
                    .any(|line| line == "USE TEMP B-TREE FOR ORDER BY"),
                "{plan:?}"
            );
        }
        println!(
            "phase6 indexed selected query plan: {}",
            optimized_plan.join("; ")
        );
        for offset in [0, 4096, 7936] {
            let start = std::time::Instant::now();
            for _ in 0..10 {
                let page = query_content_range(
                    &conn,
                    &KEY,
                    &FenceScope::single(1),
                    ContentQueryRange {
                        after_ms: None,
                        source_positions: &BTreeMap::new(),
                        bounded_context: false,
                        before_watermark: false,
                        offset,
                        seek: None,
                        selection: JevInputSelection::from_fields(&[
                            JevInputField::AssistantMessage,
                        ]),
                    },
                )
                .unwrap();
                assert_eq!(page.parts.len(), 256);
                assert_eq!(page.parts[0].turn_index, offset as u64);
            }
            println!(
                "phase6 selected query rows=8192 offset={offset} runs=10 elapsed_us={}",
                start.elapsed().as_micros()
            );
            let keyset = super::keyset::query_sql(false, true, true, false, true);
            let cursor_rowid = if offset == 0 {
                -1
            } else {
                conn.query_row(
                    "SELECT rowid FROM turn WHERE turn_index = ?1 AND claim_fence = 1",
                    [offset as i64 - 1],
                    |row| row.get(0),
                )
                .unwrap()
            };
            let start = std::time::Instant::now();
            for _ in 0..10 {
                let values = conn
                    .prepare(&keyset)
                    .unwrap()
                    .query_map(
                        rusqlite::named_params! {
                            ":environment_key": "native",
                            ":agent": "claude",
                            ":session_id": "s1",
                            ":claim_fence": 1,
                            ":limit": 256,
                            ":max_part_bytes": 262144,
                            ":after_ms": Option::<i64>::None,
                            ":source_positions": "{}",
                            ":before_watermark": 0,
                            ":selection": 2,
                            ":seek_source_key": if offset == 0 { "" } else { "source" },
                            ":seek_turn_index": offset as i64 - 1,
                            ":seek_turn_rowid": cursor_rowid,
                            ":seek_part_index": 0,
                            ":content_scope": Option::<String>::None,
                        },
                        |row| row.get::<_, u64>(2),
                    )
                    .unwrap()
                    .collect::<rusqlite::Result<Vec<_>>>()
                    .unwrap();
                assert_eq!(
                    values,
                    (offset as u64..offset as u64 + 256).collect::<Vec<_>>()
                );
            }
            println!(
                "phase6 keyset prototype rows=8192 offset={offset} runs=10 elapsed_us={}",
                start.elapsed().as_micros()
            );
        }
    }

    pub(super) fn test_connection() -> Connection {
        let conn = Connection::open_in_memory().expect("open in-memory connection");
        conn.execute_batch(
            "CREATE TABLE session (
                environment_key TEXT NOT NULL,
                agent TEXT NOT NULL,
                session_id TEXT NOT NULL,
                PRIMARY KEY (environment_key, agent, session_id)
            ) STRICT;",
        )
        .expect("create session table");
        for migration in TURN_MIGRATIONS {
            conn.execute_batch(migration)
                .expect("apply turn schema migration");
        }
        conn.execute(
            "INSERT INTO session (environment_key, agent, session_id) VALUES (?1, ?2, ?3)",
            params![KEY.environment_key, KEY.agent, KEY.session_id],
        )
        .expect("insert session");
        conn
    }

    pub(super) fn base_row(thread_id: &str, turn_index: u64) -> TurnRow {
        TurnRow {
            accounting: None,
            source_key: thread_id.to_owned(),
            thread_id: thread_id.to_owned(),
            turn_index,
            scope: TurnScope::Main,
            child_id: None,
            role: "assistant",
            ts_ms: Some(1_000 + turn_index as i64),
            model: Some("model-a".to_owned()),
            provider: None,
            api: None,
            effort: None,
            speed: None,
            input_tokens: 10,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
            output_tokens: 5,
            is_compaction_boundary: false,
            message_id: None,
            uuid: None,
            parent_uuid: None,
            compaction_trigger: None,
            compaction_pre_tokens: None,
            compaction_post_tokens: None,
            has_thinking: false,
            last_tool: None,
            subagent_launches: 0,
            content: Vec::new(),
        }
    }

    fn insert(conn: &Connection, rows: &[TurnRow]) {
        insert_turn_rows(conn, &KEY, 1, rows).expect("insert rows");
    }

    #[test]
    fn content_query_preserves_authority_and_tool_identity_under_fixed_bounds() {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        row.uuid = Some("native-event".to_owned());
        row.content = vec![
            ContentPart::new(ContentKind::ToolInput, "{\"cmd\":\"test\"}")
                .with_tool_identity(Some("shell".to_owned()), Some("call-7".to_owned())),
        ];
        insert(&conn, &[row]);

        let content = query_turn_content(&conn, &KEY, &FenceScope::single(1)).unwrap();
        assert_eq!(content.parts.len(), 1);
        assert_eq!(content.parts[0].part.authority, ContentAuthority::Assistant);
        assert_eq!(content.parts[0].part.tool_name.as_deref(), Some("shell"));
        assert_eq!(
            content.parts[0].part.tool_call_id.as_deref(),
            Some("call-7")
        );
        assert_eq!(content.parts[0].uuid.as_deref(), Some("native-event"));
        assert!(content.parts[0].stable_event_identity);
        assert!(!content.coverage.parts_capped);
        assert!(!content.coverage.bytes_capped);
    }

    #[test]
    fn selected_output_query_admits_qualified_read_aliases_only_at_boundaries() {
        let conn = test_connection();
        let names = [
            "functions.read",
            "functions/read",
            "functions:read",
            "mcp__files__read",
            "notread",
        ];
        let rows = names
            .iter()
            .enumerate()
            .map(|(index, name)| {
                let mut row = base_row("source", index as u64);
                row.content = vec![
                    ContentPart::new(ContentKind::ToolResult, format!("result-{index}"))
                        .with_tool_identity(
                            Some((*name).to_owned()),
                            Some(format!("call-{index}")),
                        ),
                ];
                row
            })
            .collect::<Vec<_>>();
        insert(&conn, &rows);
        let selected = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            0,
            JevInputSelection::from_fields(&[JevInputField::ReadFileOutput]),
        )
        .unwrap();
        assert_eq!(
            selected
                .parts
                .iter()
                .map(|part| part.part.text.as_str())
                .collect::<Vec<_>>(),
            ["result-0", "result-1", "result-2", "result-3"]
        );
    }

    #[test]
    fn selected_content_query_skips_excluded_large_parts_before_loading_text() {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        row.content = vec![
            ContentPart::new(ContentKind::AssistantText, "assistant action"),
            ContentPart::new(
                ContentKind::ToolInput,
                serde_json::json!({
                    "command": "make test",
                    "description": "PRIVATE_DESCRIPTION_SENTINEL",
                })
                .to_string(),
            )
            .with_tool_identity(
                Some("mcp__terminal__run_command".to_owned()),
                Some("call-1".to_owned()),
            ),
            ContentPart::new(
                ContentKind::ToolInput,
                serde_json::json!({
                    "file_path": "src/selected.rs",
                    "old_string": "PRIVATE_EDIT_CONTENT_SENTINEL".repeat(1_000),
                    "new_string": "safe edit content".repeat(1_000),
                })
                .to_string(),
            )
            .with_tool_identity(Some("Edit".to_owned()), Some("call-edit".to_owned())),
            ContentPart::new(ContentKind::ToolResult, "private output".repeat(8_000))
                .with_tool_identity(Some("Bash".to_owned()), Some("call-1".to_owned())),
        ];
        insert(&conn, &[row]);

        let content = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            0,
            JevInputSelection::from_fields(&[
                crate::analysis::jev::JevInputField::AssistantMessage,
            ]),
        )
        .unwrap();

        assert_eq!(content.parts.len(), 1);
        assert_eq!(content.parts[0].part.text, "assistant action");
        assert!(!content.coverage.bytes_capped);
        assert!(!content.coverage.more_parts);

        let command = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            0,
            JevInputSelection::from_fields(&[
                crate::analysis::jev::JevInputField::BashCommandInput,
            ]),
        )
        .unwrap();
        let prepared = crate::analysis::jev_evidence::prepare_session_content(
            "selected-query",
            crate::analysis::SourceFormat::ClaudeJsonl,
            command,
        );
        let selected = crate::analysis::jev_evidence::select_session_content(
            &prepared,
            JevInputSelection::from_fields(&[
                crate::analysis::jev::JevInputField::BashCommandInput,
            ]),
        );
        assert_eq!(selected.actions.len(), 1);
        assert_eq!(selected.actions[0].text, "make test");
        assert!(
            !selected.actions[0]
                .text
                .contains("PRIVATE_DESCRIPTION_SENTINEL")
        );

        let path_only = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            0,
            JevInputSelection::from_fields(&[JevInputField::FileEditPath]),
        )
        .unwrap();
        assert_eq!(path_only.parts.len(), 1);
        assert!(path_only.parts[0].part.text.is_empty());
        let normalized = path_only.parts[0].part.normalized_fields.as_ref().unwrap();
        assert_eq!(normalized.values.len(), 1);
        assert!(normalized.values[&JevInputField::FileEditPath].contains("src/selected.rs"));
        assert!(
            !normalized
                .values
                .contains_key(&JevInputField::FileEditContent)
        );
        assert!(!path_only.coverage.bytes_capped);
    }

    #[test]
    fn content_query_reports_total_byte_limit_without_loading_more_parts() {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        row.content = (0..17)
            .map(|_| ContentPart::new(ContentKind::AssistantText, "x".repeat(64 * 1024)))
            .collect();
        insert(&conn, &[row]);

        let content = query_turn_content(&conn, &KEY, &FenceScope::single(1)).unwrap();
        assert_eq!(content.parts.len(), 16);
        assert_eq!(
            content
                .parts
                .iter()
                .map(|item| item.part.text.len())
                .sum::<usize>(),
            MAX_CONTENT_QUERY_BYTES
        );
        assert!(content.coverage.bytes_capped);
        assert!(content.coverage.more_parts);
        assert_eq!(content.next_offset, 16);
        let next = query_turn_content_offset(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            content.next_offset,
        )
        .unwrap();
        assert_eq!(next.parts.len(), 1);
        assert_eq!(next.parts[0].part.text.len(), 64 * 1024);
        assert!(!next.coverage.more_parts);
    }

    #[test]
    fn scope_metadata_round_trip_is_private_ordered_and_explicitly_selected() {
        use crate::analysis::SourceFormat;
        use crate::analysis::jev_evidence::*;
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        let mut answers = Vec::new();
        for (index, status) in [
            JevUserAnswerStatus::Submitted,
            JevUserAnswerStatus::Skipped,
            JevUserAnswerStatus::Cancelled,
            JevUserAnswerStatus::TimedOut,
            JevUserAnswerStatus::Pending,
            JevUserAnswerStatus::Unknown,
        ]
        .into_iter()
        .enumerate()
        {
            let mut answer = scope_answer_fixture();
            answer.status = status;
            answer.source.order = index as u32;
            answers.push(answer);
        }
        for origin in [
            JevUserAnswerOrigin::Synthetic,
            JevUserAnswerOrigin::UnknownOrigin,
        ] {
            let mut answer = scope_answer_fixture();
            answer.origin = origin;
            answers.push(answer);
        }
        let plans = [
            JevPlanContentStatus::Recorded,
            JevPlanContentStatus::VersionMatchedCompanion,
            JevPlanContentStatus::MutableCompanion,
            JevPlanContentStatus::Missing,
            JevPlanContentStatus::Unresolved,
        ]
        .into_iter()
        .enumerate()
        .map(|(index, status)| {
            let mut plan = scope_plan_fixture();
            plan.content_status = status;
            plan.source.order = index as u32;
            plan.status = if index == 0 {
                JevPlanStatus::Approved
            } else if index == 1 {
                JevPlanStatus::Rejected
            } else {
                JevPlanStatus::Feedback
            };
            if matches!(
                status,
                JevPlanContentStatus::Missing | JevPlanContentStatus::Unresolved
            ) {
                plan.text = None;
            }
            plan
        })
        .collect::<Vec<_>>();
        row.content = vec![
            ContentPart::new(ContentKind::ToolResult, "RAW_RESULT_SENTINEL")
                .with_tool_identity(Some("recognized-workflow".into()), Some("call-1".into()))
                .with_scope_evidence(answers.clone(), plans.clone())
                .unwrap(),
            ContentPart::new(ContentKind::ToolResult, "approved")
                .with_tool_identity(Some("question".into()), Some("ordinary-call".into())),
        ];
        insert(&conn, &[row]);
        let query = |selection| {
            query_turn_content_keyset_selected(
                &conn,
                &KEY,
                &FenceScope::single(1),
                SelectedContentRequest {
                    source_generation: 1,
                    after_ms: None,
                    source_positions: &BTreeMap::new(),
                    selection,
                    cursor: None,
                },
            )
            .unwrap()
            .content
        };
        let selection = JevInputSelection::from_fields(&[
            JevInputField::UserAnswer,
            JevInputField::PlanReference,
        ]);
        let content = query(selection);
        assert_eq!(content.parts.len(), 1);
        assert!(content.parts[0].part.text.is_empty());
        assert_eq!(content.parts[0].part.metadata.user_answers, answers);
        assert_eq!(content.parts[0].part.metadata.plan_references, plans);
        let answer_only = query(JevInputSelection::from_fields(&[JevInputField::UserAnswer]));
        assert!(
            answer_only.parts[0]
                .part
                .metadata
                .plan_references
                .is_empty()
        );
        let plan_only = query(JevInputSelection::from_fields(&[
            JevInputField::PlanReference,
        ]));
        assert!(plan_only.parts[0].part.metadata.user_answers.is_empty());
        let legacy = query(JevInputSelection::ALL);
        assert!(
            legacy
                .parts
                .iter()
                .all(|part| part.part.metadata.user_answers.is_empty()
                    && part.part.metadata.plan_references.is_empty())
        );
        let evidence = prepare_session_content("s1", SourceFormat::ClaudeJsonl, content);
        let selected = select_session_content(&evidence, selection);
        assert_eq!(selected.actions[0].metadata.user_answers, answers);
        assert_eq!(selected.actions[0].metadata.plan_references, plans);
        assert!(selected.actions[0].text.is_empty());
        let wrong_fence = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(2),
            None,
            &BTreeMap::new(),
            0,
            selection,
        )
        .unwrap();
        assert!(wrong_fence.parts.is_empty());

        let mixed = query(JevInputSelection::from_fields(&[
            JevInputField::UserAnswer,
            JevInputField::BashCommandOutput,
        ]));
        assert_eq!(mixed.parts.len(), 1);
        assert!(mixed.parts[0].part.text.is_empty());
        let with_output = query(JevInputSelection::from_fields(&[
            JevInputField::UserAnswer,
            JevInputField::OtherToolOutput,
        ]));
        assert_eq!(with_output.parts[0].part.text, "RAW_RESULT_SENTINEL");
    }

    #[test]
    fn scope_metadata_utf8_budget_and_keyset_preserve_every_record() {
        use crate::analysis::jev_evidence::*;
        let conn = test_connection();
        let mut answer = scope_answer_fixture();
        answer.free_text = Some("字".repeat(32_000));
        let mut plan = scope_plan_fixture();
        plan.text = Some("界".repeat(32_000));
        let expected_bytes = serde_json::to_vec(&vec![answer.clone()]).unwrap().len();
        let mut row = base_row("s1", 0);
        row.content = (0..12)
            .map(|_| {
                ContentPart::new(ContentKind::ToolResult, "excluded output")
                    .with_tool_identity(Some("workflow".into()), Some("call-1".into()))
                    .with_scope_evidence(vec![answer.clone()], vec![plan.clone()])
                    .unwrap()
            })
            .collect();
        insert(&conn, &[row]);
        let selection = JevInputSelection::from_fields(&[JevInputField::UserAnswer]);
        let positions = BTreeMap::new();
        let read = |cursor| {
            query_turn_content_keyset_selected(
                &conn,
                &KEY,
                &FenceScope::single(1),
                SelectedContentRequest {
                    source_generation: 1,
                    after_ms: None,
                    source_positions: &positions,
                    selection,
                    cursor,
                },
            )
            .unwrap()
        };
        let first = read(None);
        assert!(first.content.coverage.bytes_capped);
        assert_eq!(
            first.content.parts.len(),
            MAX_CONTENT_QUERY_BYTES / expected_bytes
        );
        assert!(
            first
                .content
                .parts
                .iter()
                .all(|part| part.part.metadata.plan_references.is_empty()
                    && part.part.text.is_empty())
        );
        let second = read(first.next_cursor.as_ref());
        assert!(second.next_cursor.is_none());
        let indices: Vec<_> = first
            .content
            .parts
            .iter()
            .chain(&second.content.parts)
            .map(|part| part.part_index)
            .collect();
        assert_eq!(indices, (0..12).collect::<Vec<_>>());
        assert!(
            first
                .content
                .parts
                .iter()
                .chain(&second.content.parts)
                .all(|part| part.part.metadata.user_answers == vec![answer.clone()])
        );
    }

    #[test]
    fn excluded_outputs_and_edit_bodies_do_not_use_selected_page_budget() {
        let conn = test_connection();
        let rows: Vec<_> = (0..20)
            .map(|index| {
                let mut row = base_row("s1", index);
                row.uuid = Some(format!("record-{index}"));
                row.content = vec![
                    ContentPart::new(
                        ContentKind::ToolInput,
                        serde_json::json!({
                            "file_path": format!("src/file-{index}.rs"),
                            "new_string": "EXCLUDED_EDIT_BODY".repeat(10_000),
                        })
                        .to_string(),
                    )
                    .with_tool_identity(Some("Edit".to_owned()), Some(format!("call-{index}"))),
                    ContentPart::new(ContentKind::ToolResult, "EXCLUDED_OUTPUT".repeat(10_000))
                        .with_tool_identity(Some("Edit".to_owned()), Some(format!("call-{index}"))),
                ];
                row
            })
            .collect();
        insert(&conn, &rows);
        let selection = JevInputSelection::from_fields(&[JevInputField::FileEditPath]);
        let content = query_turn_content_offset_selected(
            &conn,
            &KEY,
            &FenceScope::single(1),
            None,
            &BTreeMap::new(),
            0,
            selection,
        )
        .unwrap();
        assert_eq!(content.parts.len(), 20);
        assert!(!content.coverage.bytes_capped);
        assert!(!content.coverage.more_parts);
        let selected = crate::analysis::jev_evidence::select_session_content(
            &crate::analysis::jev_evidence::prepare_session_content(
                "s1",
                crate::analysis::SourceFormat::ClaudeJsonl,
                content,
            ),
            selection,
        );
        assert_eq!(selected.actions.len(), 20);
        let retained = serde_json::to_string(&selected).unwrap();
        assert!(!retained.contains("EXCLUDED_EDIT_BODY"));
        assert!(!retained.contains("EXCLUDED_OUTPUT"));
        assert!(retained.len() < 32_000);
        assert!(
            selected
                .actions
                .iter()
                .enumerate()
                .all(|(index, action)| action.text.contains(&format!("src/file-{index}.rs")))
        );
    }

    #[test]
    fn content_query_reports_part_limit_and_skips_oversized_blobs() {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        row.content = (0..MAX_CONTENT_QUERY_PARTS + 1)
            .map(|_| ContentPart::new(ContentKind::UserText, "x"))
            .collect();
        insert(&conn, &[row]);

        let content = query_turn_content(&conn, &KEY, &FenceScope::single(1)).unwrap();
        assert_eq!(content.parts.len(), MAX_CONTENT_QUERY_PARTS);
        assert!(content.coverage.parts_capped);
        assert!(content.coverage.more_parts);
        assert_eq!(content.next_offset, MAX_CONTENT_QUERY_PARTS);
    }

    #[test]
    fn assessment_query_selects_later_actions_before_bounded_prior_context() {
        let conn = test_connection();
        let mut rows = Vec::new();
        for index in 0..300 {
            let mut row = base_row("s1", index);
            row.content = vec![ContentPart::new(
                if index < 290 {
                    ContentKind::Thinking
                } else {
                    ContentKind::AssistantText
                },
                format!("part-{index}"),
            )];
            rows.push(row);
        }
        insert(&conn, &rows);
        let result = query_turn_content_after(
            &conn,
            &KEY,
            &FenceScope::single(1),
            Some(1_295),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            result
                .parts
                .iter()
                .map(|part| part.part.text.as_str())
                .collect::<Vec<_>>(),
            [
                "part-290", "part-291", "part-292", "part-293", "part-294", "part-295", "part-296",
                "part-297", "part-298", "part-299"
            ]
        );
        assert!(!result.coverage.parts_capped);
    }

    #[test]
    fn assessment_query_uses_captured_positions_for_timestamp_less_actions() {
        let conn = test_connection();
        let rows = (0..5)
            .map(|index| {
                let mut row = base_row("s1", index);
                row.ts_ms = None;
                row.content = vec![ContentPart::new(
                    ContentKind::AssistantText,
                    format!("part-{index}"),
                )];
                row
            })
            .collect::<Vec<_>>();
        insert(&conn, &rows);
        let positions = BTreeMap::from([("s1".to_owned(), 2)]);
        let result =
            query_turn_content_after(&conn, &KEY, &FenceScope::single(1), Some(2_000), &positions)
                .unwrap();
        assert_eq!(
            result
                .parts
                .iter()
                .map(|part| part.part.text.as_str())
                .collect::<Vec<_>>(),
            ["part-0", "part-1", "part-2", "part-3", "part-4"]
        );
        let no_baseline = query_turn_content_after(
            &conn,
            &KEY,
            &FenceScope::single(1),
            Some(2_000),
            &BTreeMap::new(),
        )
        .unwrap();
        assert!(no_baseline.parts.is_empty());
    }

    #[test]
    fn assessment_query_pages_through_a_long_session() {
        let conn = test_connection();
        let rows = (0..MAX_CONTENT_QUERY_PARTS + 5)
            .map(|index| {
                let mut row = base_row("s1", index as u64);
                row.content = vec![ContentPart::new(
                    ContentKind::AssistantText,
                    format!("part-{index}"),
                )];
                row
            })
            .collect::<Vec<_>>();
        insert(&conn, &rows);
        let result = query_turn_content_after(
            &conn,
            &KEY,
            &FenceScope::single(1),
            Some(1_000),
            &BTreeMap::new(),
        )
        .unwrap();
        assert_eq!(
            result
                .parts
                .iter()
                .filter(|part| !part.context_only)
                .count(),
            MAX_CONTENT_QUERY_PARTS
        );
        assert!(result.parts.iter().any(|part| {
            !part.context_only && part.part.text == format!("part-{}", MAX_CONTENT_QUERY_PARTS + 4)
        }));
        assert!(
            result
                .parts
                .iter()
                .any(|part| { part.context_only && part.part.text == "part-4" })
        );
        assert!(
            !result
                .parts
                .iter()
                .any(|part| !part.context_only && part.part.text == "part-0")
        );
        assert!(result.coverage.parts_capped);
        assert_eq!(result.next_offset, MAX_CONTENT_QUERY_PARTS);
        let next = query_turn_content_offset(
            &conn,
            &KEY,
            &FenceScope::single(1),
            Some(1_000),
            &BTreeMap::new(),
            result.next_offset,
        )
        .unwrap();
        assert_eq!(
            next.parts.iter().filter(|part| !part.context_only).count(),
            5
        );
        assert!(!next.coverage.parts_capped);
        assert!(
            next.parts
                .iter()
                .any(|part| !part.context_only && part.part.text == "part-0")
        );
    }

    fn cache_episode_row(
        index: u64,
        role: &'static str,
        timestamp_ms: Option<i64>,
        uuid: &str,
        parent_uuid: Option<&str>,
        usage: (u64, u64),
        compaction: bool,
    ) -> TurnRow {
        let mut row = base_row("s1", index);
        row.thread_id = "thread".to_owned();
        row.role = role;
        row.ts_ms = timestamp_ms;
        row.uuid = Some(uuid.to_owned());
        row.parent_uuid = parent_uuid.map(str::to_owned);
        row.model = Some("gpt-5.6-luna".to_owned());
        row.provider = Some("openai-codex".to_owned());
        row.api = Some("openai-codex-responses".to_owned());
        row.input_tokens = usage.0;
        row.cache_read_tokens = usage.1;
        row.cache_write_tokens = 0;
        row.is_compaction_boundary = compaction;
        row
    }

    fn recovered_episode(idle_secs: u64) -> Vec<TurnRow> {
        let idle_ms = i64::try_from(idle_secs.saturating_mul(1_000)).unwrap();
        let prompt_ms = 1_000_i64.saturating_add(idle_ms);
        let miss_ms = prompt_ms.saturating_add(1_000);
        vec![
            cache_episode_row(
                0,
                "assistant",
                Some(1_000),
                "a",
                None,
                (2_000, 8_000),
                false,
            ),
            cache_episode_row(1, "user", Some(prompt_ms), "u0", Some("a"), (0, 0), false),
            cache_episode_row(
                2,
                "assistant",
                Some(miss_ms),
                "m",
                Some("u0"),
                (10_000, 0),
                false,
            ),
            cache_episode_row(3, "user", Some(miss_ms + 1), "u1", Some("m"), (0, 0), false),
            cache_episode_row(
                4,
                "assistant",
                Some(miss_ms + 2_000),
                "r",
                Some("u1"),
                (2_000, 8_000),
                false,
            ),
        ]
    }

    fn cache_episode_counts(rows: &[TurnRow]) -> (u64, u64) {
        let conn = test_connection();
        insert(&conn, rows);
        query_cache_miss_episodes(&conn, &KEY, &FenceScope::single(1))
            .expect("query cache miss episodes")
    }

    fn cache_episode_counts_for(agent: &'static str, rows: &[TurnRow]) -> (u64, u64) {
        let conn = test_connection();
        let key = TurnSessionKey {
            environment_key: "native",
            agent,
            session_id: "s1",
        };
        conn.execute(
            "INSERT INTO session (environment_key, agent, session_id) VALUES (?1, ?2, ?3)",
            params![key.environment_key, key.agent, key.session_id],
        )
        .expect("insert agent session");
        insert_turn_rows(&conn, &key, 1, rows).expect("insert agent turn rows");
        query_cache_miss_episodes(&conn, &key, &FenceScope::single(1))
            .expect("query cache miss episodes")
    }

    #[test]
    fn an_empty_session_reads_as_all_zero() {
        let conn = test_connection();
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.eligibility.turns, 0);
        assert_eq!(facts.max_request_context_tokens, 0);
        assert_eq!(
            facts.time_range,
            SessionTimeRange {
                first_ts_ms: 0,
                last_ts_ms: 0,
                timestamped_turns: 0,
            }
        );
        assert!(facts.by_model.is_empty());
        assert!(facts.model_transitions.is_empty());
        assert!(facts.compaction_boundaries.is_empty());
        assert_eq!(facts.duplicate_turn_identities, 0);
        assert!(!facts.thread_identity_missing);
        assert_eq!(facts.repeated_context_cache_write_tokens, 0);
        assert_eq!(facts.repeated_context_uncached_input_tokens, 0);
        assert_eq!(facts.repeated_context_pairs_considered, 0);
        assert_eq!(facts.repeated_context_pairs_skipped, 0);
        assert_eq!(facts.transient_miss_episodes, 0);
        assert_eq!(facts.possible_rehydration_episodes, 0);
    }

    #[test]
    fn cache_episode_gate_distinguishes_transient_and_idle_recovery() {
        assert_eq!(cache_episode_counts(&recovered_episode(1)), (1, 0));
        assert_eq!(cache_episode_counts(&recovered_episode(1_800)), (0, 1));
    }

    #[test]
    fn anthropic_cache_episode_gate_uses_the_prior_request_ttl() {
        let anthropic_episode = |idle_secs| {
            let mut rows = recovered_episode(idle_secs);
            for row in &mut rows {
                if row.role == "assistant" {
                    row.provider = Some("anthropic".to_owned());
                    row.api = Some("anthropic-messages".to_owned());
                }
            }
            rows
        };

        assert_eq!(
            cache_episode_counts_for("pi", &anthropic_episode(299)),
            (1, 0)
        );
        assert_eq!(
            cache_episode_counts_for("pi", &anthropic_episode(300)),
            (0, 1)
        );

        let mut one_hour_episode = anthropic_episode(300);
        one_hour_episode[0].cache_write_1h_tokens = 8_000;
        assert_eq!(cache_episode_counts_for("pi", &one_hour_episode), (1, 0));
        let mut before_one_hour_expiry = anthropic_episode(3_599);
        before_one_hour_expiry[0].cache_write_1h_tokens = 8_000;
        assert_eq!(
            cache_episode_counts_for("pi", &before_one_hour_expiry),
            (1, 0)
        );
        let mut one_hour_expiry = anthropic_episode(3_600);
        one_hour_expiry[0].cache_write_1h_tokens = 8_000;
        assert_eq!(cache_episode_counts_for("pi", &one_hour_expiry), (0, 1));
    }

    #[test]
    fn opencode_episodes_use_validated_order_and_distinct_message_ids() {
        let mut rows = recovered_episode(1_800);
        for row in &mut rows {
            row.parent_uuid = None;
            if row.role == "assistant" {
                row.provider = Some("openai".to_owned());
                row.api = None;
            }
        }
        assert_eq!(cache_episode_counts_for("opencode", &rows), (0, 1));

        rows[3].turn_index += 1;
        assert_eq!(cache_episode_counts_for("opencode", &rows), (0, 0));
    }

    #[test]
    fn a_cache_hit_carries_and_refreshes_the_one_hour_ttl() {
        let prompt_ms = 3_000_i64 + 360 * 1_000;
        let miss_ms = prompt_ms + 1_000;
        let mut first_write =
            cache_episode_row(0, "assistant", Some(1_000), "write", None, (0, 0), false);
        first_write.cache_write_tokens = 10_000;
        first_write.cache_write_1h_tokens = 10_000;
        let rows = vec![
            first_write,
            cache_episode_row(1, "user", Some(2_000), "u0", Some("write"), (0, 0), false),
            cache_episode_row(
                2,
                "assistant",
                Some(3_000),
                "hit",
                Some("u0"),
                (2_000, 8_000),
                false,
            ),
            cache_episode_row(3, "user", Some(prompt_ms), "u1", Some("hit"), (0, 0), false),
            cache_episode_row(
                4,
                "assistant",
                Some(miss_ms),
                "miss",
                Some("u1"),
                (10_000, 0),
                false,
            ),
            cache_episode_row(
                5,
                "user",
                Some(miss_ms + 1),
                "u2",
                Some("miss"),
                (0, 0),
                false,
            ),
            cache_episode_row(
                6,
                "assistant",
                Some(miss_ms + 2_000),
                "recovered",
                Some("u2"),
                (2_000, 8_000),
                false,
            ),
        ]
        .into_iter()
        .map(|mut row| {
            if row.role == "assistant" {
                row.provider = Some("anthropic".to_owned());
                row.api = Some("anthropic-messages".to_owned());
            }
            row
        })
        .collect::<Vec<_>>();

        assert_eq!(cache_episode_counts_for("pi", &rows), (1, 0));
    }

    #[test]
    fn incomplete_cache_episode_shapes_do_not_establish_a_cause() {
        let mut missing_time = recovered_episode(1);
        missing_time[4].ts_ms = None;
        assert_eq!(cache_episode_counts(&missing_time), (0, 0));

        let mut broken_link = recovered_episode(1);
        broken_link[1].parent_uuid = Some("other-parent".to_owned());
        assert_eq!(cache_episode_counts(&broken_link), (0, 0));

        let mut changed_model = recovered_episode(1);
        changed_model[4].model = Some("gpt-6-astra".to_owned());
        assert_eq!(cache_episode_counts(&changed_model), (0, 0));

        let mut changed_route = recovered_episode(1);
        changed_route[4].provider = Some("openai".to_owned());
        changed_route[4].api = Some("responses".to_owned());
        assert_eq!(cache_episode_counts(&changed_route), (0, 0));

        let mut compacted = recovered_episode(1);
        compacted.insert(
            3,
            cache_episode_row(
                3,
                "system",
                Some(compacted[2].ts_ms.unwrap() + 1),
                "compact",
                Some("m"),
                (0, 0),
                true,
            ),
        );
        compacted[4].parent_uuid = Some("compact".to_owned());
        compacted[4].turn_index = 4;
        compacted[5].turn_index = 5;
        assert_eq!(cache_episode_counts(&compacted), (0, 0));

        let mut unrecovered = recovered_episode(1);
        unrecovered.truncate(3);
        assert_eq!(cache_episode_counts(&unrecovered), (0, 0));
    }

    #[test]
    fn fence_filtering_ignores_rows_under_another_fence() {
        let conn = test_connection();
        insert_turn_rows(&conn, &KEY, 2, &[base_row("s1", 0)]).expect("insert other fence");
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.eligibility.turns, 0);
    }

    #[test]
    fn a_published_scope_widens_only_the_listed_source() {
        let conn = test_connection();
        // "s1" resumed this pass: two rows already published under fence
        // 1, one new row this pass wrote under the claim fence, 2.
        let mut old_s1_a = base_row("s1", 0);
        old_s1_a.source_key = "s1".to_owned();
        let mut old_s1_b = base_row("s1", 1);
        old_s1_b.source_key = "s1".to_owned();
        insert_turn_rows(&conn, &KEY, 1, &[old_s1_a, old_s1_b]).expect("insert published s1 rows");
        let mut new_s1 = base_row("s1", 2);
        new_s1.source_key = "s1".to_owned();
        insert_turn_rows(&conn, &KEY, 2, &[new_s1]).expect("insert claim-fence s1 row");

        // "s2" was not touched this pass: five rows sit only at the
        // published fence, none at the claim fence.
        let published_s2: Vec<TurnRow> = (0..5)
            .map(|index| {
                let mut row = base_row("s1", index);
                row.source_key = "s2".to_owned();
                row
            })
            .collect();
        insert_turn_rows(&conn, &KEY, 1, &published_s2).expect("insert published s2 rows");

        let resumed_sources = vec!["s1".to_owned()];
        let scope = FenceScope {
            claim_fence: 2,
            published: Some(PublishedScope {
                fence: 1,
                source_keys: &resumed_sources,
            }),
        };
        let rows = query_turn_rows(&conn, &KEY, &scope).expect("query rows");
        let s1_rows = rows.iter().filter(|row| row.source_key == "s1").count();
        let s2_rows = rows.iter().filter(|row| row.source_key == "s2").count();
        assert_eq!(s1_rows, 3, "a listed source counts rows from both fences");
        assert_eq!(
            s2_rows, 0,
            "an unlisted source counts only the claim fence, where it wrote nothing this pass"
        );
    }

    #[test]
    fn turn_rows_come_back_ordered_by_source_key_then_turn_index() {
        let conn = test_connection();
        insert(
            &conn,
            &[
                base_row("s2", 1),
                base_row("s1", 1),
                base_row("s2", 0),
                base_row("s1", 0),
            ],
        );
        let rows = query_turn_rows(&conn, &KEY, &FenceScope::single(1)).expect("query rows");
        let order: Vec<(&str, u64)> = rows
            .iter()
            .map(|row| (row.source_key.as_str(), row.turn_index))
            .collect();
        assert_eq!(
            order,
            vec![("s1", 0), ("s1", 1), ("s2", 0), ("s2", 1)],
            "rows must sort by (source_key, turn_index)"
        );
    }

    #[test]
    fn turn_rows_omits_rows_under_another_fence() {
        let conn = test_connection();
        insert_turn_rows(&conn, &KEY, 2, &[base_row("s1", 0)]).expect("insert other fence");
        let rows = query_turn_rows(&conn, &KEY, &FenceScope::single(1)).expect("query rows");
        assert!(rows.is_empty(), "another fence's rows must not appear");
    }

    #[test]
    fn turn_rows_carries_every_scalar_column_and_leaves_content_empty() {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        row.scope = TurnScope::Delegated;
        row.child_id = Some("s1".to_owned());
        row.role = "tool";
        row.effort = Some("high".to_owned());
        row.speed = Some("fast".to_owned());
        row.cache_read_tokens = 3;
        row.cache_write_tokens = 4;
        row.is_compaction_boundary = true;
        row.message_id = Some("msg-1".to_owned());
        row.uuid = Some("uuid-1".to_owned());
        row.parent_uuid = Some("uuid-0".to_owned());
        row.compaction_trigger = Some(CompactionTrigger::Manual);
        row.compaction_pre_tokens = Some(100);
        row.compaction_post_tokens = Some(20);
        row.has_thinking = true;
        row.last_tool = Some("Task".to_owned());
        row.subagent_launches = 2;
        row.content = vec![crate::analysis::interface::ContentPart::new(
            crate::analysis::interface::ContentKind::ToolResult,
            "captured text",
        )];
        insert(&conn, &[row]);

        let rows = query_turn_rows(&conn, &KEY, &FenceScope::single(1)).expect("query rows");
        assert_eq!(rows.len(), 1);
        let row = &rows[0];
        assert_eq!(row.scope, TurnScope::Delegated);
        assert_eq!(row.child_id.as_deref(), Some("s1"));
        assert_eq!(row.role, "tool");
        assert_eq!(row.effort.as_deref(), Some("high"));
        assert_eq!(row.speed.as_deref(), Some("fast"));
        assert_eq!(row.cache_read_tokens, 3);
        assert_eq!(row.cache_write_tokens, 4);
        assert!(row.is_compaction_boundary);
        assert_eq!(row.message_id.as_deref(), Some("msg-1"));
        assert_eq!(row.uuid.as_deref(), Some("uuid-1"));
        assert_eq!(row.parent_uuid.as_deref(), Some("uuid-0"));
        assert_eq!(row.compaction_trigger, Some(CompactionTrigger::Manual));
        assert_eq!(row.compaction_pre_tokens, Some(100));
        assert_eq!(row.compaction_post_tokens, Some(20));
        assert!(row.has_thinking);
        assert_eq!(row.last_tool.as_deref(), Some("Task"));
        assert_eq!(row.subagent_launches, 2);
        assert!(
            row.content.is_empty(),
            "this query never joins turn_content"
        );
    }

    #[test]
    fn models_by_model_caps_at_max_models_and_flags_the_overflow() {
        let conn = test_connection();
        let rows: Vec<TurnRow> = (0..(MAX_MODELS * 2))
            .map(|index| {
                let mut row = base_row("s1", index as u64);
                row.model = Some(format!("model-{index}"));
                row
            })
            .collect();
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.by_model.len(), MAX_MODELS);
        assert!(facts.models_capped);
        assert!(
            facts
                .diagnostics
                .capped_collections
                .contains("models.by_model")
        );
    }

    #[test]
    fn tier_labels_cap_at_max_tier_labels_and_flag_the_overflow() {
        let conn = test_connection();
        let rows: Vec<TurnRow> = (0..(MAX_TIER_LABELS * 2))
            .map(|index| {
                let mut row = base_row("s1", index as u64);
                row.effort = Some(format!("tier-{index}"));
                row
            })
            .collect();
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.effort_tiers.len(), MAX_TIER_LABELS);
        assert!(facts.tiers_capped);
    }

    #[test]
    fn top_depth_examples_cap_at_max_evidence_examples_and_keep_the_deepest() {
        let conn = test_connection();
        let rows: Vec<TurnRow> = (0..(MAX_EVIDENCE_EXAMPLES * 2))
            .map(|index| {
                let mut row = base_row("s1", index as u64);
                row.input_tokens = index as u64 + 1;
                row
            })
            .collect();
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.top_depth_examples.len(), MAX_EVIDENCE_EXAMPLES);
        // The deepest example is kept; depth is `input_tokens` here since
        // every other component of depth is zero.
        assert_eq!(
            facts.top_depth_examples[0].depth_tokens,
            (MAX_EVIDENCE_EXAMPLES * 2) as u64
        );
    }

    #[test]
    fn model_transitions_cap_at_max_model_transitions_and_flag_the_overflow() {
        let conn = test_connection();
        let rows: Vec<TurnRow> = (0..((MAX_MODEL_TRANSITIONS + 1) * 2))
            .map(|index| {
                let mut row = base_row("s1", index as u64);
                row.model = Some(format!("model-{index}"));
                row
            })
            .collect();
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.model_transitions.len(), MAX_MODEL_TRANSITIONS);
        assert!(facts.transitions_capped);
    }

    #[test]
    fn a_long_transition_model_name_flags_the_overflow_without_capping_the_count() {
        let conn = test_connection();
        let mut first = base_row("s1", 0);
        first.model = Some("model-a".to_owned());
        let mut second = base_row("s1", 1);
        second.model = Some("x".repeat(EVIDENCE_STRING_CAP * 2));
        insert(&conn, &[first, second]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.model_transitions.len(), 1);
        assert_eq!(
            facts.model_transitions[0].to_model.len(),
            EVIDENCE_STRING_CAP
        );
        assert!(facts.transitions_capped);
    }

    #[test]
    fn models_by_model_key_truncation_flags_the_overflow_without_capping_the_count() {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        row.model = Some("x".repeat(EVIDENCE_STRING_CAP * 2));
        insert(&conn, &[row]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.by_model.len(), 1);
        assert_eq!(
            facts.by_model.keys().next().unwrap().len(),
            EVIDENCE_STRING_CAP
        );
        assert!(facts.models_capped);
    }

    fn tier_label_key_truncation(effort: bool) -> TurnFacts {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        if effort {
            row.effort = Some("x".repeat(EVIDENCE_STRING_CAP * 2));
        } else {
            row.speed = Some("x".repeat(EVIDENCE_STRING_CAP * 2));
        }
        insert(&conn, &[row]);
        query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts")
    }

    #[test]
    fn effort_tier_key_truncation_flags_the_overflow() {
        let facts = tier_label_key_truncation(true);
        assert_eq!(facts.effort_tiers.len(), 1);
        assert_eq!(
            facts.effort_tiers.keys().next().unwrap().len(),
            EVIDENCE_STRING_CAP
        );
        assert!(facts.tiers_capped);
    }

    #[test]
    fn fast_mode_key_truncation_flags_the_overflow() {
        let facts = tier_label_key_truncation(false);
        assert_eq!(facts.fast_modes.len(), 1);
        assert_eq!(
            facts.fast_modes.keys().next().unwrap().len(),
            EVIDENCE_STRING_CAP
        );
        assert!(facts.tiers_capped);
    }

    #[test]
    fn delegated_models_cap_at_max_subagent_models_and_flag_the_overflow() {
        let conn = test_connection();
        let rows: Vec<TurnRow> = (0..(MAX_SUBAGENT_MODELS * 2))
            .map(|index| {
                let mut row = base_row("s1", index as u64);
                row.scope = TurnScope::Delegated;
                row.child_id = Some("s1".to_owned());
                row.model = Some(format!("model-{index}"));
                row
            })
            .collect();
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.delegated_models.len(), MAX_SUBAGENT_MODELS);
        assert!(facts.delegated_models_capped);
    }

    #[test]
    fn a_long_delegated_model_name_flags_the_overflow_without_capping_the_count() {
        let conn = test_connection();
        let mut row = base_row("s1", 0);
        row.scope = TurnScope::Delegated;
        row.child_id = Some("s1".to_owned());
        row.model = Some("x".repeat(EVIDENCE_STRING_CAP * 2));
        insert(&conn, &[row]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.delegated_models.len(), 1);
        assert_eq!(
            facts.delegated_models.iter().next().unwrap().len(),
            EVIDENCE_STRING_CAP
        );
        assert!(facts.delegated_models_capped);
    }

    #[test]
    fn signal_coverage_counts_only_model_attributed_assistant_rows() {
        // A row without a model (a synthetic `<synthetic>` assistant record,
        // or any non-assistant row) is never signal-eligible: it can never
        // carry an effort or speed value.
        let conn = test_connection();
        let mut with_signal = base_row("s1", 0);
        with_signal.effort = Some("high".to_owned());
        with_signal.speed = Some("standard".to_owned());
        let mut unattributed = base_row("s1", 1);
        unattributed.model = None;
        let tool_row = TurnRow {
            role: "tool",
            ..base_row("s1", 2)
        };
        insert(&conn, &[with_signal, unattributed, tool_row]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.effort_signal.eligible_turns, 1);
        assert_eq!(facts.effort_signal.present_turns, 1);
        assert_eq!(facts.speed_signal.eligible_turns, 1);
        assert_eq!(facts.speed_signal.present_turns, 1);
    }

    #[test]
    fn a_zero_usage_no_model_row_does_not_count_as_unattributed() {
        // A harness `<synthetic>` record parses to a no-model assistant row
        // with all-zero usage. It has no tokens to attribute to a model, so
        // it must not count toward `unattributed_turns`.
        let conn = test_connection();
        let modelled = base_row("s1", 0);
        let mut synthetic = base_row("s1", 1);
        synthetic.model = None;
        synthetic.input_tokens = 0;
        synthetic.output_tokens = 0;
        synthetic.cache_read_tokens = 0;
        synthetic.cache_write_tokens = 0;
        insert(&conn, &[modelled, synthetic]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.unattributed_turns, 0);
    }

    #[test]
    fn a_no_model_row_with_tokens_still_counts_as_unattributed() {
        // A no-model row that carries tokens has usage that cannot be
        // attributed to a model, so it stays unattributed.
        let conn = test_connection();
        let modelled = base_row("s1", 0);
        let mut unattributed = base_row("s1", 1);
        unattributed.model = None;
        unattributed.input_tokens = 1;
        insert(&conn, &[modelled, unattributed]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.unattributed_turns, 1);
    }

    #[test]
    fn a_zero_usage_no_model_delegated_row_does_not_flag_delegated_model_missing() {
        let conn = test_connection();
        let mut synthetic = base_row("s1", 0);
        synthetic.scope = TurnScope::Delegated;
        synthetic.child_id = Some("s1".to_owned());
        synthetic.model = None;
        synthetic.input_tokens = 0;
        synthetic.output_tokens = 0;
        synthetic.cache_read_tokens = 0;
        synthetic.cache_write_tokens = 0;
        insert(&conn, &[synthetic]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert!(!facts.delegated_model_missing);
    }

    #[test]
    fn a_no_model_delegated_row_with_tokens_still_flags_delegated_model_missing() {
        let conn = test_connection();
        let mut unattributed = base_row("s1", 0);
        unattributed.scope = TurnScope::Delegated;
        unattributed.child_id = Some("s1".to_owned());
        unattributed.model = None;
        unattributed.input_tokens = 1;
        insert(&conn, &[unattributed]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert!(facts.delegated_model_missing);
    }

    #[test]
    fn compaction_boundaries_cap_at_max_compaction_boundaries_and_flag_the_overflow() {
        let conn = test_connection();
        let rows: Vec<TurnRow> = (0..(MAX_COMPACTION_BOUNDARIES * 2))
            .map(|index| {
                let mut row = base_row("s1", index as u64);
                row.is_compaction_boundary = true;
                row
            })
            .collect();
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.compaction_boundaries.len(), MAX_COMPACTION_BOUNDARIES);
        assert!(facts.compactions_capped);
    }

    #[test]
    fn two_threads_with_different_models_produce_no_transition_between_them() {
        let conn = test_connection();
        let mut first = base_row("thread-a", 0);
        first.model = Some("model-a".to_owned());
        let mut second = base_row("thread-b", 0);
        second.model = Some("model-b".to_owned());
        insert(&conn, &[first, second]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert!(facts.model_transitions.is_empty());
    }

    #[test]
    fn idle_gaps_reset_at_a_thread_boundary() {
        let conn = test_connection();
        let mut first_a = base_row("thread-a", 0);
        first_a.ts_ms = Some(0);
        let mut second_a = base_row("thread-a", 1);
        second_a.ts_ms = Some(10_000);
        let mut first_b = base_row("thread-b", 0);
        first_b.ts_ms = Some(50_000);
        insert(&conn, &[first_a, second_a, first_b]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        // A gap between the two threads' first rows must not appear: the
        // scan resets `previous_ts` at the `thread-b` boundary.
        assert_eq!(facts.longest_idle_gap_ms, 10_000);
        assert_eq!(facts.idle_gap_ms_total, 10_000);
    }

    #[test]
    fn delegated_rows_are_excluded_from_transitions_but_summed_into_tokens() {
        let conn = test_connection();
        let mut delegated = base_row("s1", 0);
        delegated.scope = TurnScope::Delegated;
        delegated.child_id = Some("s1".to_owned());
        delegated.model = Some("model-b".to_owned());
        delegated.input_tokens = 7;
        let mut main = base_row("s1", 1);
        main.model = Some("model-a".to_owned());
        insert(&conn, &[delegated, main]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        // Only one main-loop model is ever observed, so there is no
        // transition to record even though the session used two models.
        assert!(facts.model_transitions.is_empty());
        assert_eq!(facts.fresh_input_tokens, 17);
        assert_eq!(facts.delegated_turns, 1);
    }

    #[test]
    fn a_duplicate_uuid_across_two_source_keys_is_counted() {
        let conn = test_connection();
        let mut first = base_row("s1", 0);
        first.uuid = Some("dup".to_owned());
        let mut second = base_row("s1", 1);
        second.source_key = "s2".to_owned();
        second.uuid = Some("dup".to_owned());
        let mut unique = base_row("s1", 2);
        unique.uuid = Some("solo".to_owned());
        insert(&conn, &[first, second, unique]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.duplicate_turn_identities, 1);
    }

    #[test]
    fn dominant_main_model_picks_the_most_output_tokens_not_the_most_turns() {
        let conn = test_connection();
        let mut rows = Vec::new();
        // model-a: three turns, five output tokens each (15 total).
        for index in 0..3 {
            let mut row = base_row("s1", index);
            row.model = Some("model-a".to_owned());
            row.output_tokens = 5;
            rows.push(row);
        }
        // model-b: one turn, 100 output tokens. Fewer turns, more output.
        let mut single = base_row("s1", 3);
        single.model = Some("model-b".to_owned());
        single.output_tokens = 100;
        rows.push(single);
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.dominant_main_model.as_deref(), Some("model-b"));
    }

    #[test]
    fn dominant_main_model_breaks_an_output_token_tie_by_turn_count() {
        let conn = test_connection();
        let mut rows = Vec::new();
        // model-a: two turns totalling 10 output tokens.
        for index in 0..2 {
            let mut row = base_row("s1", index);
            row.model = Some("model-a".to_owned());
            row.output_tokens = 5;
            rows.push(row);
        }
        // model-b: one turn with 10 output tokens. Same total, fewer turns.
        let mut single = base_row("s1", 2);
        single.model = Some("model-b".to_owned());
        single.output_tokens = 10;
        rows.push(single);
        insert(&conn, &rows);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.dominant_main_model.as_deref(), Some("model-a"));
    }

    #[test]
    fn three_growing_turns_repeat_no_context() {
        let conn = test_connection();
        let mut first = cache_row("s1", 0);
        first.input_tokens = 100;
        first.ts_ms = Some(1_000);
        let mut second = cache_row("s1", 1);
        second.input_tokens = 150;
        second.cache_write_tokens = 20;
        second.ts_ms = Some(1_010);
        let mut third = cache_row("s1", 2);
        third.input_tokens = 200;
        third.cache_write_tokens = 10;
        third.ts_ms = Some(1_020);
        insert(&conn, &[first, second, third]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.repeated_context_cache_write_tokens, 0);
        assert_eq!(facts.repeated_context_pairs_considered, 2);
        assert_eq!(facts.repeated_context_pairs_skipped, 0);
    }

    #[test]
    fn a_model_switch_starts_a_new_cache_baseline() {
        let conn = test_connection();
        let mut first = cache_row("s1", 0);
        first.model = Some("model-a".to_owned());
        first.input_tokens = 1_000;
        first.ts_ms = Some(1_000);
        let mut second = cache_row("s1", 1);
        second.model = Some("model-b".to_owned());
        second.input_tokens = 0;
        second.cache_write_tokens = 5_000;
        second.ts_ms = Some(2_000);
        insert(&conn, &[first, second]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.repeated_context_cache_write_tokens, 0);
        assert_eq!(facts.repeated_context_pairs_considered, 0);
        assert_eq!(facts.repeated_context_pairs_skipped, 1);
    }

    #[test]
    fn two_threads_never_form_a_cross_thread_pair() {
        let conn = test_connection();
        let mut thread_a_first = cache_row("thread-a", 0);
        thread_a_first.input_tokens = 1_000;
        thread_a_first.ts_ms = Some(0);
        let mut thread_a_second = cache_row("thread-a", 1);
        // Depth stays flat (1000 -> 1000): the previous turn's content
        // moves from `input` to `cache_read`, and 50 tokens are paid
        // again as `cache_write` with no matching growth.
        thread_a_second.input_tokens = 0;
        thread_a_second.cache_read_tokens = 950;
        thread_a_second.cache_write_tokens = 50;
        thread_a_second.ts_ms = Some(10);
        let mut thread_b_first = cache_row("thread-b", 0);
        thread_b_first.input_tokens = 100_000;
        thread_b_first.ts_ms = Some(20);
        insert(&conn, &[thread_a_first, thread_a_second, thread_b_first]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        // A wrongly-crossed pair between thread-a's last row and
        // thread-b's huge first row would swamp this sum.
        assert_eq!(facts.repeated_context_cache_write_tokens, 50);
        assert_eq!(facts.repeated_context_pairs_considered, 1);
    }

    #[test]
    fn a_delegated_row_between_two_main_rows_is_ignored() {
        let conn = test_connection();
        let mut first_main = cache_row("s1", 0);
        first_main.input_tokens = 1_000;
        first_main.ts_ms = Some(0);
        let mut delegated = base_row("s1", 1);
        delegated.scope = TurnScope::Delegated;
        delegated.child_id = Some("s1".to_owned());
        delegated.input_tokens = 900_000;
        delegated.ts_ms = Some(5);
        let mut second_main = cache_row("s1", 2);
        second_main.parent_uuid = first_main.uuid.clone();
        // Depth stays flat, so the whole cache write (30) is repeated.
        second_main.input_tokens = 0;
        second_main.cache_read_tokens = 970;
        second_main.cache_write_tokens = 30;
        second_main.ts_ms = Some(10);
        insert(&conn, &[first_main, delegated, second_main]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        // The delegated row's huge input never enters the scan (scope =
        // 'main' only), so the pair forms directly between the two main
        // rows: growth is 0 and the whole cache write (30) is repeated.
        assert_eq!(facts.repeated_context_cache_write_tokens, 30);
        assert_eq!(facts.repeated_context_pairs_considered, 1);
    }

    #[test]
    fn a_null_ts_ms_pair_is_skipped_and_counted() {
        let conn = test_connection();
        let mut first = cache_row("s1", 0);
        first.ts_ms = Some(0);
        let mut second = cache_row("s1", 1);
        second.ts_ms = None;
        second.cache_write_tokens = 40;
        insert(&conn, &[first, second]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        assert_eq!(facts.repeated_context_pairs_skipped, 1);
        assert_eq!(facts.repeated_context_pairs_considered, 0);
        assert_eq!(facts.repeated_context_cache_write_tokens, 0);
    }

    #[test]
    fn uncached_input_accounting_reads_repeated_input_beyond_growth_on_codex_shaped_rows() {
        let conn = test_connection();
        let mut first = cache_row("s1", 0);
        first.input_tokens = 1_000;
        first.cache_write_tokens = 0;
        first.ts_ms = Some(0);
        let mut second = cache_row("s1", 1);
        // A session with no cache-write tokens (an old Codex CLI, or any
        // source pinned to uncached-input accounting) shows a full
        // uncached resend after cache expiry as input_tokens alone.
        second.input_tokens = 6_000;
        second.cache_write_tokens = 0;
        second.ts_ms = Some(1_000);
        insert(&conn, &[first, second]);
        let facts = query_turn_facts(&conn, &KEY, &FenceScope::single(1)).expect("query facts");
        // depth grew 1000 -> 6000 (+5000); paid uncached input is 6000, so
        // 6000 - 5000 = 1000 tokens are repeated.
        assert_eq!(facts.repeated_context_uncached_input_tokens, 1_000);
        assert_eq!(facts.repeated_context_cache_write_tokens, 0);
    }

    fn cache_row(thread: &str, index: u64) -> TurnRow {
        let mut row = base_row(thread, index);
        row.uuid = Some(format!("{thread}-{index}"));
        row.parent_uuid = index
            .checked_sub(1)
            .map(|index| format!("{thread}-{index}"));
        row
    }

    fn route_facts(agent: &str, rows: &[TurnRow]) -> TurnFacts {
        let conn = test_connection();
        conn.execute("UPDATE session SET agent = ?1", [agent])
            .unwrap();
        let key = TurnSessionKey { agent, ..KEY };
        insert_turn_rows(&conn, &key, 1, rows).unwrap();
        query_turn_facts(&conn, &key, &FenceScope::single(1)).unwrap()
    }

    #[test]
    fn paid_totals_include_initial_requests_and_new_segments() {
        for agent in ["claude", "codex"] {
            let mut rows: Vec<_> = (0..3).map(|index| cache_row("s1", index)).collect();
            for row in &mut rows {
                row.input_tokens = 100;
                row.cache_write_tokens = 100;
            }
            rows[2].model = Some("different-model".to_owned());
            let facts = route_facts(agent, &rows);
            assert_eq!(facts.repeated_context_cache_write_paid_tokens, 300);
            assert_eq!(facts.repeated_context_uncached_input_paid_tokens, 300);
            assert_eq!(facts.repeated_context_cache_write_tokens, 100);
            assert_eq!(facts.repeated_context_pairs_considered, 1);
            assert!(facts.repeated_context_incomplete);
        }
    }

    #[test]
    fn known_request_contracts_use_disjoint_input_buckets() {
        use RepeatedContextAccounting::{CacheWrite, UncachedInput};
        for (agent, provider, api, expected) in [
            ("claude", None, None, CacheWrite),
            ("claude-code", None, None, CacheWrite),
            ("codex", None, None, UncachedInput),
            ("opencode", Some("anthropic"), None, CacheWrite),
            ("opencode", Some("openai"), None, UncachedInput),
            (
                "pi",
                Some("anthropic"),
                Some("anthropic-messages"),
                CacheWrite,
            ),
            (
                "pi",
                Some("openai"),
                Some("openai-responses"),
                UncachedInput,
            ),
            (
                "pi",
                Some("openai"),
                Some("openai-completions"),
                UncachedInput,
            ),
            (
                "pi",
                Some("openai-codex"),
                Some("openai-codex-responses"),
                UncachedInput,
            ),
        ] {
            let rows: Vec<_> = (0..3)
                .map(|index| {
                    let mut row = cache_row("s1", index);
                    row.provider = provider.map(str::to_owned);
                    row.api = api.map(str::to_owned);
                    row.input_tokens = 50;
                    row.cache_read_tokens = 40;
                    row.cache_write_tokens = 10;
                    row
                })
                .collect();
            let facts = route_facts(agent, &rows);
            assert_eq!(
                facts.repeated_context_accounting,
                Some(expected),
                "{agent}/{provider:?}/{api:?}"
            );
            assert_eq!(facts.repeated_context_pairs_considered, 2);
            assert_eq!(facts.repeated_context_cache_write_tokens, 20);
            assert_eq!(facts.repeated_context_uncached_input_tokens, 100);
            assert!(!facts.repeated_context_incomplete);
        }
    }

    #[test]
    fn unknown_or_missing_routes_never_inherit_a_contract_from_the_model() {
        for (agent, provider, api) in [
            ("opencode", None, None),
            ("opencode", Some("gateway"), None),
            ("pi", Some("anthropic"), None),
            ("pi", None, Some("anthropic-messages")),
            ("pi", Some("gateway"), Some("anthropic-messages")),
            ("pi", Some("openai"), Some("anthropic-messages")),
            ("antigravity", Some("anthropic"), Some("anthropic-messages")),
        ] {
            let rows: Vec<_> = (0..3)
                .map(|index| {
                    let mut row = cache_row("s1", index);
                    row.model = Some("claude-sonnet-4-6".to_owned());
                    row.provider = provider.map(str::to_owned);
                    row.api = api.map(str::to_owned);
                    row.cache_write_tokens = 1_000;
                    row
                })
                .collect();
            let facts = route_facts(agent, &rows);
            assert_eq!(facts.repeated_context_accounting, None);
            assert_eq!(facts.repeated_context_pairs_considered, 0);
            assert_eq!(facts.repeated_context_cache_write_tokens, 0);
            assert!(facts.repeated_context_incomplete);
        }
    }

    #[test]
    fn mixed_modes_keep_only_the_first_contract_as_partial_evidence() {
        let rows: Vec<_> = (0..6)
            .map(|index| {
                let mut row = cache_row("s1", index);
                let (provider, api) = if !(2..4).contains(&index) {
                    ("anthropic", "anthropic-messages")
                } else {
                    ("openai", "openai-responses")
                };
                row.provider = Some(provider.to_owned());
                row.api = Some(api.to_owned());
                row.cache_write_tokens = 100;
                row
            })
            .collect();
        let facts = route_facts("pi", &rows);
        assert_eq!(
            facts.repeated_context_accounting,
            Some(RepeatedContextAccounting::CacheWrite)
        );
        assert_eq!(facts.repeated_context_pairs_considered, 2);
        assert_eq!(facts.repeated_context_cache_write_tokens, 200);
        assert!(facts.repeated_context_incomplete);
        let mut capabilities = crate::analysis::SourceCapabilities::pi();
        capabilities.cache_write_tokens = false;
        let source = crate::analysis::EvidenceSource {
            agent: "pi".to_owned(),
            session_id: "s1".to_owned(),
            kind: crate::analysis::SourceKind::File,
            capabilities,
        };
        let accumulator = crate::analysis::SessionEvidenceAccumulator::new(source);
        let live = accumulator.evidence(&facts);
        let record =
            serde_json::from_value(serde_json::to_value(accumulator.coverage_record()).unwrap())
                .unwrap();
        assert_eq!(live, crate::analysis::evidence_from_facts(&facts, &record));
        let crate::analysis::EvidenceValue::Complete(cache) = live.cache else {
            panic!("cache");
        };
        let crate::analysis::EvidenceValue::Partial { observed, .. } = cache.repeated_context
        else {
            panic!("partial contract");
        };
        assert_eq!(observed.accounting, RepeatedContextAccounting::CacheWrite);
        assert_eq!(observed.repeated_tokens, 200);
        assert_eq!(observed.paid_tokens, 400);

        let reversed: Vec<_> = rows
            .into_iter()
            .map(|mut row| {
                let (provider, api) = if row.provider.as_deref() == Some("anthropic") {
                    ("openai", "openai-responses")
                } else {
                    ("anthropic", "anthropic-messages")
                };
                row.provider = Some(provider.to_owned());
                row.api = Some(api.to_owned());
                row
            })
            .collect();
        let facts = route_facts("pi", &reversed);
        assert_eq!(
            facts.repeated_context_accounting,
            Some(RepeatedContextAccounting::UncachedInput)
        );
        assert_eq!(facts.repeated_context_pairs_considered, 2);
        assert_eq!(facts.repeated_context_uncached_input_tokens, 20);
        assert!(facts.repeated_context_incomplete);
    }

    #[test]
    fn route_and_link_gaps_break_pairs_without_losing_later_compatible_pairs() {
        for gap in [
            "model",
            "api",
            "provider",
            "missing_route",
            "missing_id",
            "missing_parent",
            "broken_parent",
            "compaction",
            "zero_usage",
        ] {
            let mut rows: Vec<_> = (0..6)
                .map(|index| {
                    let mut row = cache_row("s1", index);
                    row.provider = Some("openai".to_owned());
                    row.api = Some("openai-responses".to_owned());
                    row
                })
                .collect();
            match gap {
                "model" => rows[2].model = Some("model-b".to_owned()),
                "api" => rows[2].api = Some("openai-completions".to_owned()),
                "provider" => {
                    rows[2].provider = Some("openai-codex".to_owned());
                    rows[2].api = Some("openai-codex-responses".to_owned());
                }
                "missing_route" => rows[2].provider = None,
                "missing_id" => rows[2].uuid = None,
                "missing_parent" => rows[2].parent_uuid = None,
                "broken_parent" => rows[2].parent_uuid = Some("absent".to_owned()),
                "compaction" => {
                    rows[2].role = "system";
                    rows[2].is_compaction_boundary = true;
                }
                "zero_usage" => rows[2].input_tokens = 0,
                _ => unreachable!(),
            }
            let facts = route_facts("pi", &rows);
            let expected = if matches!(gap, "missing_parent" | "broken_parent") {
                4
            } else {
                3
            };
            assert_eq!(facts.repeated_context_pairs_considered, expected, "{gap}");
            assert_eq!(
                facts.repeated_context_uncached_input_tokens,
                expected * 10,
                "{gap}"
            );
            assert!(facts.repeated_context_incomplete, "{gap}");
        }
    }

    #[test]
    fn resumed_fence_and_route_round_trip_match_a_full_cache_scan() {
        let conn = test_connection();
        let rows: Vec<_> = (0..6)
            .map(|index| {
                let mut row = cache_row("s1", index);
                row.provider = Some("anthropic".to_owned());
                row.api = Some("anthropic-messages".to_owned());
                row.cache_write_tokens = 100;
                if index == 3 {
                    row.is_compaction_boundary = true;
                }
                row
            })
            .collect();
        insert_turn_rows(&conn, &KEY, 1, &rows[..2]).unwrap();
        insert_turn_rows(&conn, &KEY, 2, &rows[2..]).unwrap();
        let sources = ["s1".to_owned()];
        let scope = FenceScope {
            claim_fence: 2,
            published: Some(PublishedScope {
                fence: 1,
                source_keys: &sources,
            }),
        };
        let restored = query_turn_rows(&conn, &KEY, &scope).unwrap();
        assert_eq!(restored, rows);
        for row in &restored {
            let event = crate::analysis::replay::event_from_row(row);
            assert_eq!(event.provider, row.provider);
            assert_eq!(event.api, row.api);
        }
        let resumed = query_turn_facts(&conn, &KEY, &scope).unwrap();
        assert_eq!(resumed, route_facts("claude", &rows));
        assert_eq!(resumed.repeated_context_pairs_considered, 3);
        assert_eq!(resumed.repeated_context_cache_write_tokens, 300);
    }

    #[test]
    fn main_message_links_are_checked_through_user_and_tool_rows() {
        let mut rows: Vec<_> = (0..4).map(|index| cache_row("s1", index)).collect();
        rows[1].role = "user";
        rows[2].role = "tool";
        let facts = route_facts("claude", &rows);
        assert_eq!(facts.repeated_context_pairs_considered, 1);
        rows[2].parent_uuid = Some("missing".to_owned());
        let facts = route_facts("claude", &rows);
        assert_eq!(facts.repeated_context_pairs_considered, 0);
        assert!(facts.repeated_context_incomplete);
        rows[2].parent_uuid = rows[1].uuid.clone();
        rows[3].source_key = "other-source".to_owned();
        let facts = route_facts("claude", &rows);
        assert_eq!(facts.repeated_context_pairs_considered, 0);
    }

    #[test]
    fn fixed_agents_do_not_count_explicit_unknown_provider_requests() {
        for agent in ["claude", "claude-code", "codex"] {
            let mut rows: Vec<_> = (0..4).map(|index| cache_row("s1", index)).collect();
            rows[2].provider = Some("gateway".to_owned());
            rows[3].provider = Some("gateway".to_owned());
            let facts = route_facts(agent, &rows);
            assert_eq!(facts.repeated_context_pairs_considered, 1);
            assert!(facts.repeated_context_incomplete);
        }
    }
}
