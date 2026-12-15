//! Copilot CLI v1 `events.jsonl` adapter.
//!
//! The accepted source is one persisted event chain under
//! `session-state/<uuid>/events.jsonl`. The reader intentionally does not read
//! message content, reasoning, tool arguments, or tool results.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor};
use std::path::Path;

use rusqlite::Connection;
use serde_json::Value;

use super::generic_jsonl::GenericJsonlSessionReader;
use crate::analysis::framing::{BoundedJsonlReader, FramedRecord, PartialReason};
use crate::analysis::interface::{
    EvidenceObservation, NormalizedRecord, RawSource, RecordSink, RelationProvenance,
    SessionCollector, SessionInput, SessionReader, SessionSummary, VisitOutcome,
};
use crate::analysis::model::{NormalizedEvent, NormalizedSession, Role, Usage};
use crate::analysis::records::parse_ts;
use crate::analysis::source_validity::{AppendOnlyGuarantee, PinnedSource, SourceClaim};
use crate::analysis::{SourceCapabilities, SourceFormat};

const MAX_DATABASE_ROWS: u64 = 100_000;
const MAX_EVENT_IDENTITIES: usize = 100_000;

/// Parses the public Copilot SDK v1 event envelope persisted by Copilot CLI.
pub struct CopilotSessionReader;

impl SessionReader for CopilotSessionReader {
    fn agent(&self) -> &'static str {
        "copilot"
    }

    fn capabilities(&self, input: &SessionInput) -> SourceCapabilities {
        if input.source_format_or(SourceFormat::CopilotCliJsonl) != SourceFormat::CopilotCliJsonl {
            return SourceCapabilities::uncharacterized(input.source_format);
        }
        SourceCapabilities {
            source_format: SourceFormat::CopilotCliJsonl,
            timestamps_and_order: true,
            model_identity: true,
            token_classes: true,
            subagent_relationships: true,
            subagent_models: true,
            ..SourceCapabilities::generic()
        }
    }

    fn normalize(&self, input: &SessionInput) -> anyhow::Result<NormalizedSession> {
        let mut collector = SessionCollector::new(input.agent.clone(), input.session_id.clone());
        self.visit(input, &mut collector)?;
        collector.into_session()
    }

    fn visit(
        &self,
        input: &SessionInput,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        if input.source_format_or(SourceFormat::CopilotCliJsonl) != SourceFormat::CopilotCliJsonl {
            return GenericJsonlSessionReader.visit(input, sink);
        }
        if let RawSource::CopilotCliBundle {
            events_path,
            db_path,
        } = &input.source
        {
            self.visit_bundle(events_path, db_path, input, sink)?;
            return Ok(VisitOutcome::Unvalidated);
        }
        let state = match &input.source {
            RawSource::File(path) => self.visit_reader(
                BufReader::new(File::open(path)?),
                input,
                &|| false,
                sink,
                true,
            )?,
            RawSource::Jsonl(content) => self.visit_reader(
                BufReader::new(Cursor::new(content)),
                input,
                &|| false,
                sink,
                true,
            )?,
            RawSource::Sqlite(_) => anyhow::bail!("Copilot CLI source must be JSONL"),
            RawSource::ClineBundle { .. } => anyhow::bail!("Copilot CLI source must be JSONL"),
            RawSource::KiroCliV2Bundle { .. } => anyhow::bail!("Copilot CLI source must be JSONL"),
            RawSource::KiroCliV3Bundle { .. } => anyhow::bail!("Copilot CLI source must be JSONL"),
            RawSource::CopilotCliBundle { .. } => unreachable!(),
        };
        sink.finish(state.finish());
        Ok(VisitOutcome::Unvalidated)
    }

    fn visit_claimed(
        &self,
        input: &SessionInput,
        claim: &SourceClaim,
        guarantee: AppendOnlyGuarantee,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        if input.source_format_or(SourceFormat::CopilotCliJsonl) != SourceFormat::CopilotCliJsonl {
            return GenericJsonlSessionReader.visit_claimed(input, claim, guarantee, cancel, sink);
        }
        let RawSource::File(path) = &input.source else {
            anyhow::bail!("a claimed Copilot source must be a file");
        };
        let mut pinned = match PinnedSource::open(path, claim.clone())? {
            Ok(pinned) => pinned,
            Err(reason) => return Ok(VisitOutcome::SourceChanged(reason)),
        };
        let limit = match guarantee {
            AppendOnlyGuarantee::Evidenced => claim.boundary,
            AppendOnlyGuarantee::Absent => u64::MAX,
        };
        let state = self.visit_reader(
            BufReader::new(pinned.reader(limit)),
            input,
            cancel,
            sink,
            true,
        )?;
        let outcome = match guarantee {
            AppendOnlyGuarantee::Evidenced => pinned.recheck_prefix()?.map_or(
                VisitOutcome::AcceptedPrefix {
                    boundary: claim.boundary,
                },
                VisitOutcome::SourceChanged,
            ),
            AppendOnlyGuarantee::Absent => pinned
                .recheck_full()?
                .map_or(VisitOutcome::AcceptedFull, VisitOutcome::SourceChanged),
        };
        if !matches!(outcome, VisitOutcome::SourceChanged(_)) {
            sink.finish(state.finish());
        }
        Ok(outcome)
    }
}

impl CopilotSessionReader {
    fn visit_reader<R: BufRead>(
        &self,
        reader: R,
        input: &SessionInput,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
        emit_shutdown_usage: bool,
    ) -> anyhow::Result<CopilotState> {
        if input.source_format_or(SourceFormat::CopilotCliJsonl) != SourceFormat::CopilotCliJsonl {
            anyhow::bail!("Copilot CLI reader requires CopilotCliJsonl admission");
        }
        let directory_id = match &input.source {
            RawSource::File(path) => cli_directory_id(path).map(str::to_owned),
            RawSource::Jsonl(_) => Some(input.session_id.clone()),
            RawSource::Sqlite(_) => None,
            RawSource::ClineBundle { .. } => None,
            RawSource::KiroCliV2Bundle { .. } => None,
            RawSource::KiroCliV3Bundle { .. } => None,
            RawSource::CopilotCliBundle { .. } => None,
        };
        let mut state = CopilotState {
            emit_shutdown_usage,
            directory_id,
            expected_session_id: input.session_id.clone(),
            ..CopilotState::default()
        };
        let mut framed = BoundedJsonlReader::new(reader);
        while let Some(record) = framed.next_record(cancel) {
            match record {
                FramedRecord::Skipped(skip) => {
                    sink.record(NormalizedRecord::Unusable(skip.partial_reason()))
                }
                FramedRecord::Complete { bytes, .. } => {
                    match serde_json::from_slice::<Value>(bytes) {
                        Ok(value) => state.observe(value, sink),
                        Err(_) => {
                            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord))
                        }
                    }
                }
            }
        }
        Ok(state)
    }

    fn visit_bundle(
        &self,
        events_path: &Path,
        db_path: &Path,
        input: &SessionInput,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<SessionSummary> {
        let mut state = self.visit_reader(
            BufReader::new(File::open(events_path)?),
            input,
            &|| false,
            sink,
            false,
        )?;
        let Ok(connection) = crate::discovery::open_native_companion_database(db_path) else {
            sink.record(NormalizedRecord::Unusable(PartialReason::ReadFailed));
            let mut summary = state.finish();
            summary.coverage_gaps.push(PartialReason::ReadFailed);
            sink.finish(summary.clone());
            return Ok(summary);
        };
        let transaction = connection.unchecked_transaction()?;
        let session_rows: u64 = transaction.query_row(
            "SELECT COUNT(*) FROM sessions WHERE session_id = ?1",
            [input.session_id.as_str()],
            |row| row.get(0),
        )?;
        if session_rows != 1 {
            state.invalid = true;
            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
        }
        validate_store_schema(&transaction)?;
        let database_identity: (String, String) = transaction.query_row(
            "SELECT session_id, shutdown_model FROM sessions WHERE session_id = ?1",
            [input.session_id.as_str()],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        if database_identity.0 != input.session_id
            || state.current_model.as_deref() != Some(database_identity.1.as_str())
        {
            state.invalid = true;
            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
        }
        let mut rows = transaction.prepare(
            "SELECT request_id, agent_id, parent_tool_call_id, model,
                    input_tokens, output_tokens, cache_read_tokens, cache_write_tokens
             FROM request_usage WHERE session_id = ?1 ORDER BY request_id LIMIT ?2",
        )?;
        let mut count = 0_u64;
        let mut database_rows = 0_u64;
        let mut totals = UsageTotals::default();
        let mut child_keys = HashSet::new();
        let mut query = rows.query(rusqlite::params![
            input.session_id.as_str(),
            MAX_DATABASE_ROWS + 1
        ])?;
        while let Some(row) = query.next()? {
            database_rows += 1;
            if database_rows > MAX_DATABASE_ROWS {
                state.invalid = true;
                sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
                break;
            }
            let request_id: String = row.get(0)?;
            let agent_id: Option<String> = row.get(1)?;
            let parent_tool_call_id: Option<String> = row.get(2)?;
            let model: String = row.get(3)?;
            let usage = UsageTotals {
                input_tokens: row.get(4)?,
                output_tokens: row.get(5)?,
                cache_read_tokens: row.get(6)?,
                cache_write_tokens: row.get(7)?,
            };
            let delegated = agent_id.is_some() && parent_tool_call_id.is_some();
            if agent_id.is_some() != parent_tool_call_id.is_some() || model.is_empty() {
                state.invalid = true;
                sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
                continue;
            }
            if delegated {
                let key = (
                    agent_id.clone().unwrap(),
                    parent_tool_call_id.clone().unwrap(),
                );
                let parent_call = parent_tool_call_id.as_deref().unwrap();
                if !state.completed_calls.contains(parent_call) || !child_keys.insert(key) {
                    state.invalid = true;
                    sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
                    continue;
                }
            }
            if !delegated {
                let Some(next_count) = count.checked_add(1) else {
                    state.invalid = true;
                    sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
                    continue;
                };
                let Some(next_totals) = totals.checked_add(usage) else {
                    state.invalid = true;
                    sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
                    continue;
                };
                count = next_count;
                totals = next_totals;
            }
            sink.record(NormalizedRecord::MetricsEvent(Box::new(NormalizedEvent {
                accounting: None,
                ts_ms: None,
                usage_ts_ms: None,
                role: Role::Assistant,
                source: if delegated {
                    crate::analysis::model::EventSource::Subagent
                } else {
                    crate::analysis::model::EventSource::Parent
                },
                usage: Usage {
                    input_tokens: usage.input_tokens,
                    output_tokens: usage.output_tokens,
                    cache_read_tokens: usage.cache_read_tokens,
                    cache_creation_tokens: usage.cache_write_tokens,
                    cache_creation_1h_tokens: 0,
                },
                tools: Vec::new(),
                model: Some(model),
                provider: None,
                api: None,
                thinking_mode: None,
                speed: None,
                has_thinking: false,
                message_id: Some(request_id),
                is_compaction_boundary: false,
                compaction_trigger: None,
                compaction_pre_tokens: None,
                compaction_post_tokens: None,
                wrapper_tool: None,
                may_resolve_late_tool: false,
                late_tool_candidate_is_builtin: false,
                uuid: None,
                parent_uuid: None,
                logical_parent_uuid: None,
                thread_id: agent_id,
                proven_subagent_launches: None,
                missing_usage: [false; 4],
                cumulative_delta: false,
            })));
        }
        if state.shutdown
            && (state.shutdown_request_count != count || state.shutdown_totals != totals)
        {
            state.invalid = true;
            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
        }
        let summary = state.finish();
        sink.finish(summary.clone());
        Ok(summary)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct UsageTotals {
    input_tokens: u64,
    output_tokens: u64,
    cache_read_tokens: u64,
    cache_write_tokens: u64,
}

impl UsageTotals {
    fn checked_add(self, rhs: Self) -> Option<Self> {
        Some(Self {
            input_tokens: self.input_tokens.checked_add(rhs.input_tokens)?,
            output_tokens: self.output_tokens.checked_add(rhs.output_tokens)?,
            cache_read_tokens: self.cache_read_tokens.checked_add(rhs.cache_read_tokens)?,
            cache_write_tokens: self
                .cache_write_tokens
                .checked_add(rhs.cache_write_tokens)?,
        })
    }
}

fn validate_store_schema(connection: &Connection) -> anyhow::Result<()> {
    let version: i64 = connection.query_row("PRAGMA user_version", [], |row| row.get(0))?;
    if version != 7 {
        anyhow::bail!("unsupported Copilot session store schema version {version}");
    }
    for (table, columns) in [
        ("sessions", &["session_id", "shutdown_model"][..]),
        (
            "request_usage",
            &[
                "session_id",
                "request_id",
                "agent_id",
                "parent_tool_call_id",
                "model",
                "input_tokens",
                "output_tokens",
                "cache_read_tokens",
                "cache_write_tokens",
            ][..],
        ),
    ] {
        let mut found = HashSet::new();
        let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
        for column in statement.query_map([], |row| row.get::<_, String>(1))? {
            found.insert(column?);
        }
        if columns.iter().any(|column| !found.contains(*column)) {
            anyhow::bail!("Copilot session store is missing required columns in {table}");
        }
    }
    Ok(())
}

#[derive(Default)]
struct CopilotState {
    expected_session_id: String,
    directory_id: Option<String>,
    started: bool,
    shutdown: bool,
    invalid: bool,
    current_model: Option<String>,
    subagents: HashMap<String, Option<String>>,
    completed_calls: HashSet<String>,
    started_at_ms: Option<i64>,
    emit_shutdown_usage: bool,
    shutdown_request_count: u64,
    shutdown_totals: UsageTotals,
    event_ids: HashSet<String>,
}

impl CopilotState {
    fn observe(&mut self, value: Value, sink: &mut dyn RecordSink) {
        let Some(kind) = value.get("type").and_then(Value::as_str) else {
            return self.invalid(sink);
        };
        let Some(id) = value
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| is_uuid(id))
        else {
            return self.invalid(sink);
        };
        let Some(timestamp) = value.get("timestamp").and_then(parse_ts) else {
            return self.invalid(sink);
        };
        let parent = value.get("parentId");
        let valid_parent = if !self.started {
            kind == "session.start" && parent == Some(&Value::Null)
        } else {
            parent
                .and_then(Value::as_str)
                .is_some_and(|parent| self.event_ids.contains(parent))
        };
        if !valid_parent || self.shutdown || (kind == "session.start" && self.started) {
            return self.invalid(sink);
        }
        if self.event_ids.len() >= MAX_EVENT_IDENTITIES {
            return self.cap_exceeded(sink);
        }
        if !self.event_ids.insert(id.to_owned()) {
            return self.invalid(sink);
        }
        match kind {
            "session.start" => {
                let data = value.get("data");
                let Some(session_id) = data
                    .and_then(|data| data.get("sessionId"))
                    .and_then(Value::as_str)
                    .filter(|id| is_uuid(id))
                else {
                    return self.invalid(sink);
                };
                if data
                    .and_then(|data| data.get("version"))
                    .and_then(Value::as_u64)
                    != Some(1)
                    || self
                        .directory_id
                        .as_deref()
                        .is_some_and(|directory_id| directory_id != session_id)
                    || self.expected_session_id != session_id
                {
                    return self.invalid(sink);
                }
                self.current_model = data
                    .and_then(|data| data.get("selectedModel"))
                    .and_then(Value::as_str)
                    .map(str::to_owned);
                self.started_at_ms = Some(timestamp);
                self.started = true;
            }
            "session.model_change" => {
                let Some(model) = value
                    .pointer("/data/newModel")
                    .and_then(Value::as_str)
                    .filter(|model| !model.is_empty())
                else {
                    return self.invalid(sink);
                };
                self.current_model = Some(model.to_owned());
            }
            "subagent.started" => {
                if self.subagents.len() >= MAX_EVENT_IDENTITIES {
                    return self.cap_exceeded(sink);
                }
                let Some(call_id) = value
                    .pointer("/data/toolCallId")
                    .and_then(Value::as_str)
                    .filter(|id| !id.is_empty())
                else {
                    return self.invalid(sink);
                };
                if self
                    .subagents
                    .insert(
                        call_id.to_owned(),
                        value
                            .pointer("/data/model")
                            .and_then(Value::as_str)
                            .map(str::to_owned),
                    )
                    .is_some()
                {
                    return self.invalid(sink);
                }
                sink.record(NormalizedRecord::Observation(Box::new(
                    EvidenceObservation::SubagentSpawn {
                        ts_ms: Some(timestamp),
                        parent_model: self.current_model.clone(),
                        parent_call_id: Some(call_id.to_owned()),
                        child_model: None,
                        provenance: RelationProvenance::SpawnAgentCall,
                        config_binding: None,
                    },
                )));
            }
            "subagent.completed" | "subagent.failed" => {
                let Some(call_id) = value.pointer("/data/toolCallId").and_then(Value::as_str)
                else {
                    return self.invalid(sink);
                };
                let Some(start_model) = self.subagents.remove(call_id) else {
                    return self.invalid(sink);
                };
                let model = value
                    .pointer("/data/model")
                    .and_then(Value::as_str)
                    .or(start_model.as_deref());
                let Some(model) = model.filter(|model| !model.is_empty()) else {
                    return self.invalid(sink);
                };
                self.completed_calls.insert(call_id.to_owned());
                sink.record(NormalizedRecord::Observation(Box::new(
                    EvidenceObservation::SubagentModel {
                        parent_call_id: call_id.to_owned(),
                        model: model.to_owned(),
                    },
                )));
            }
            "session.shutdown" => self.shutdown(value.get("data"), timestamp, sink),
            "telemetry" | "telemetry.event" | "telemetry.record" => {}
            _ => self.invalid(sink),
        }
    }

    fn shutdown(&mut self, data: Option<&Value>, timestamp: i64, sink: &mut dyn RecordSink) {
        let Some(data) = data else {
            return self.invalid(sink);
        };
        if !matches!(
            data.get("shutdownType").and_then(Value::as_str),
            Some("routine") | Some("error")
        ) || data
            .get("sessionStartTime")
            .and_then(Value::as_i64)
            .is_none()
            || !data.get("modelMetrics").is_some_and(Value::is_object)
            || !self.subagents.is_empty()
        {
            return self.invalid(sink);
        }
        for (model, metric) in data["modelMetrics"].as_object().into_iter().flatten() {
            let usage = &metric["usage"];
            let Some(input_tokens) = usage.get("inputTokens").and_then(Value::as_u64) else {
                return self.invalid(sink);
            };
            let Some(output_tokens) = usage.get("outputTokens").and_then(Value::as_u64) else {
                return self.invalid(sink);
            };
            let Some(cache_read_tokens) = usage.get("cacheReadTokens").and_then(Value::as_u64)
            else {
                return self.invalid(sink);
            };
            let Some(cache_creation_tokens) = usage.get("cacheWriteTokens").and_then(Value::as_u64)
            else {
                return self.invalid(sink);
            };
            let totals = UsageTotals {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_write_tokens: cache_creation_tokens,
            };
            self.shutdown_request_count += metric
                .pointer("/requests/count")
                .and_then(Value::as_u64)
                .unwrap_or(0);
            let Some(next_totals) = self.shutdown_totals.checked_add(totals) else {
                return self.invalid(sink);
            };
            self.shutdown_totals = next_totals;
            if !self.emit_shutdown_usage {
                continue;
            }
            sink.record(NormalizedRecord::MetricsEvent(Box::new(NormalizedEvent {
                accounting: None,
                ts_ms: Some(timestamp),
                usage_ts_ms: None,
                role: Role::Assistant,
                source: Default::default(),
                usage: Usage {
                    input_tokens,
                    output_tokens,
                    cache_read_tokens,
                    cache_creation_tokens,
                    cache_creation_1h_tokens: 0,
                },
                tools: Vec::new(),
                model: Some(model.to_owned()),
                provider: None,
                api: None,
                thinking_mode: None,
                speed: None,
                has_thinking: false,
                message_id: None,
                is_compaction_boundary: false,
                compaction_trigger: None,
                compaction_pre_tokens: None,
                compaction_post_tokens: None,
                wrapper_tool: None,
                may_resolve_late_tool: false,
                late_tool_candidate_is_builtin: false,
                uuid: None,
                parent_uuid: None,
                logical_parent_uuid: None,
                thread_id: None,
                proven_subagent_launches: None,
                missing_usage: [false; 4],
                cumulative_delta: false,
            })));
        }
        self.shutdown = true;
    }

    fn invalid(&mut self, sink: &mut dyn RecordSink) {
        self.invalid = true;
        sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
    }

    fn cap_exceeded(&mut self, sink: &mut dyn RecordSink) {
        self.invalid = true;
        sink.record(NormalizedRecord::Unusable(PartialReason::Oversized));
    }

    fn finish(self) -> SessionSummary {
        let mut summary = SessionSummary {
            started_at_ms: self.started_at_ms,
            model: self.current_model,
            ..SessionSummary::default()
        };
        if !self.started || !self.shutdown || self.invalid || !self.subagents.is_empty() {
            summary.coverage_gaps.push(PartialReason::MalformedRecord);
        }
        summary
    }
}

fn cli_directory_id(path: &Path) -> Option<&str> {
    (path.file_name()?.to_str()? == "events.jsonl").then_some(())?;
    let id = path.parent()?.file_name()?.to_str()?;
    (path.parent()?.parent()?.file_name()?.to_str()? == "session-state").then_some(id)
}

fn is_uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => byte.is_ascii_hexdigit(),
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analysis::interface::SessionCollector;
    use crate::analysis::source_validity::SourceClaim;
    use crate::discovery::source_version::head_hash_of;
    use crate::discovery::{FingerprintInputs, SourceStat};
    use tempfile::TempDir;

    const LIFECYCLE: &str =
        include_str!("../../../tests/fixtures/copilot_characterization/subagent_lifecycle.jsonl");
    const MALFORMED: &str =
        include_str!("../../../tests/fixtures/copilot_characterization/malformed_partial.jsonl");

    fn input(content: &str) -> SessionInput {
        SessionInput {
            agent: "copilot".to_owned(),
            session_id: "11111111-1111-4111-8111-111111111111".to_owned(),
            source: RawSource::Jsonl(content.to_owned()),
            source_format: SourceFormat::CopilotCliJsonl,
            fork_parent_session_id: None,
        }
    }

    #[test]
    fn v1_lifecycle_retains_only_model_usage_and_subagent_relation() {
        let reader = CopilotSessionReader;
        let mut sink = SessionCollector::new("copilot", "session");
        reader.visit(&input(LIFECYCLE), &mut sink).unwrap();
        let session = sink.into_session().unwrap();
        assert_eq!(session.events.len(), 1);
        assert_eq!(session.events[0].model.as_deref(), Some("gpt-5"));
        assert_eq!(session.events[0].usage.input_tokens, 10);
        assert!(session.events[0].tools.is_empty());
    }

    #[test]
    fn interleaved_known_lanes_use_typed_parent_links() {
        let content =
            include_str!("../../../tests/fixtures/source_contracts/copilot_interleaved.jsonl");
        let reader = CopilotSessionReader;
        let mut sink = SessionCollector::new("copilot", "session");
        reader.visit(&input(content), &mut sink).unwrap();
        assert!(sink.coverage() == crate::analysis::interface::RecordCoverage::Complete);
    }

    #[test]
    fn unknown_lanes_degrade_coverage_without_dropping_known_records() {
        let content =
            include_str!("../../../tests/fixtures/source_contracts/copilot_interleaved.jsonl")
                .replace("telemetry.event", "future.lane");
        let reader = CopilotSessionReader;
        let mut sink = SessionCollector::new("copilot", "session");
        reader.visit(&input(&content), &mut sink).unwrap();
        assert_eq!(
            sink.coverage(),
            crate::analysis::interface::RecordCoverage::Partial
        );
    }

    #[test]
    fn malformed_or_unfinished_source_stays_partial() {
        let reader = CopilotSessionReader;
        let mut sink = SessionCollector::new("copilot", "session");
        reader.visit(&input(MALFORMED), &mut sink).unwrap();
        assert_eq!(
            sink.coverage(),
            crate::analysis::interface::RecordCoverage::Partial
        );
    }

    #[test]
    fn unsupported_event_envelope_version_stays_partial() {
        let content = LIFECYCLE.replacen("\"version\":1", "\"version\":2", 1);
        let mut sink = SessionCollector::new("copilot", "session");
        CopilotSessionReader
            .visit(&input(&content), &mut sink)
            .unwrap();
        assert_eq!(
            sink.coverage(),
            crate::analysis::interface::RecordCoverage::Partial
        );
    }

    #[test]
    fn unavailable_companion_keeps_transcript_model_without_database_usage() {
        let directory = TempDir::new().unwrap();
        let events_path = directory.path().join("events.jsonl");
        std::fs::write(&events_path, LIFECYCLE).unwrap();
        let mut input = input(LIFECYCLE);
        input.source = RawSource::CopilotCliBundle {
            events_path,
            db_path: directory.path().join("missing.db"),
        };
        let mut sink = SessionCollector::new("copilot", input.session_id.clone());
        CopilotSessionReader.visit(&input, &mut sink).unwrap();
        assert_eq!(
            sink.coverage(),
            crate::analysis::interface::RecordCoverage::Partial
        );
        let session = sink.into_session().unwrap();
        assert_eq!(session.model.as_deref(), Some("gpt-5"));
        assert!(session.events.is_empty());
    }

    #[test]
    fn schema_seven_bundle_reconciles_usage_without_mixing_child_scope() {
        let directory = TempDir::new().unwrap();
        let events_path = directory.path().join("events.jsonl");
        let db_path = directory.path().join("session-store.db");
        std::fs::write(
            &events_path,
            include_str!("../../../tests/fixtures/source_contracts/copilot_multi_lane.jsonl"),
        )
        .unwrap();
        let connection = Connection::open(&db_path).unwrap();
        connection
            .execute_batch(
                "PRAGMA user_version = 7;
                 CREATE TABLE sessions (session_id TEXT, shutdown_model TEXT);
                 CREATE TABLE request_usage (
                     session_id TEXT, request_id TEXT, agent_id TEXT,
                     parent_tool_call_id TEXT, model TEXT,
                     input_tokens INTEGER, output_tokens INTEGER,
                     cache_read_tokens INTEGER, cache_write_tokens INTEGER
                 );",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO sessions VALUES (?1, ?2)",
                ["11111111-1111-4111-8111-111111111111", "synthetic-main"],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO request_usage VALUES (?1, ?2, NULL, NULL, ?3, 10, 5, 2, 1)",
                [
                    "11111111-1111-4111-8111-111111111111",
                    "request-1",
                    "synthetic-main",
                ],
            )
            .unwrap();
        drop(connection);

        let input = SessionInput {
            agent: "copilot".to_owned(),
            session_id: "11111111-1111-4111-8111-111111111111".to_owned(),
            source: RawSource::CopilotCliBundle {
                events_path,
                db_path,
            },
            source_format: SourceFormat::CopilotCliJsonl,
            fork_parent_session_id: None,
        };
        let mut sink = SessionCollector::new("copilot", input.session_id.clone());
        CopilotSessionReader.visit(&input, &mut sink).unwrap();
        let session = sink.into_session().unwrap();
        assert_eq!(session.events.len(), 1);
        assert_eq!(session.events[0].usage.input_tokens, 10);
        assert!(session.events[0].source == crate::analysis::model::EventSource::Parent);
    }

    #[test]
    fn bundle_reconciliation_rejects_missing_extra_mismatched_and_orphan_rows() {
        for mode in ["missing", "extra", "mismatch", "orphan", "duplicate"] {
            let directory = TempDir::new().unwrap();
            let events_path = directory.path().join("events.jsonl");
            let db_path = directory.path().join("session-store.db");
            std::fs::write(
                &events_path,
                include_str!("../../../tests/fixtures/source_contracts/copilot_multi_lane.jsonl"),
            )
            .unwrap();
            let connection = Connection::open(&db_path).unwrap();
            connection
                .execute_batch(
                    "PRAGMA user_version = 7;
                     CREATE TABLE sessions (session_id TEXT, shutdown_model TEXT);
                     CREATE TABLE request_usage (
                         session_id TEXT, request_id TEXT, agent_id TEXT,
                         parent_tool_call_id TEXT, model TEXT,
                         input_tokens INTEGER, output_tokens INTEGER,
                         cache_read_tokens INTEGER, cache_write_tokens INTEGER
                     );",
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO sessions VALUES (?1, ?2)",
                    ["11111111-1111-4111-8111-111111111111", "synthetic-main"],
                )
                .unwrap();
            if mode != "missing" {
                let input_tokens = if mode == "mismatch" { 11 } else { 10 };
                connection
                    .execute(
                        "INSERT INTO request_usage VALUES (?1, 'request-1', NULL, NULL, 'synthetic-main', ?2, 5, 2, 1)",
                        rusqlite::params!["11111111-1111-4111-8111-111111111111", input_tokens],
                    )
                    .unwrap();
            }
            if mode == "extra" {
                connection
                    .execute(
                        "INSERT INTO request_usage VALUES (?1, 'request-2', NULL, NULL, 'synthetic-main', 10, 5, 2, 1)",
                        ["11111111-1111-4111-8111-111111111111"],
                    )
                    .unwrap();
            }
            if mode == "orphan" || mode == "duplicate" {
                for request_id in if mode == "duplicate" {
                    ["request-child-1", "request-child-2"]
                } else {
                    ["request-child-1", ""]
                } {
                    if request_id.is_empty() {
                        continue;
                    }
                    connection
                        .execute(
                            "INSERT INTO request_usage VALUES (?1, ?2, 'synthetic-agent', 'call-missing', 'synthetic-child', 1, 1, 0, 0)",
                            rusqlite::params!["11111111-1111-4111-8111-111111111111", request_id],
                        )
                        .unwrap();
                }
            }
            drop(connection);
            let input = SessionInput {
                agent: "copilot".to_owned(),
                session_id: "11111111-1111-4111-8111-111111111111".to_owned(),
                source: RawSource::CopilotCliBundle {
                    events_path,
                    db_path,
                },
                source_format: SourceFormat::CopilotCliJsonl,
                fork_parent_session_id: None,
            };
            let mut sink = SessionCollector::new("copilot", input.session_id.clone());
            CopilotSessionReader.visit(&input, &mut sink).unwrap();
            assert_eq!(
                sink.coverage(),
                crate::analysis::interface::RecordCoverage::Partial,
                "{mode}"
            );
        }
    }

    #[test]
    fn file_path_requires_the_session_uuid_directory_to_match_start() {
        let dir = TempDir::new().unwrap();
        let path = dir
            .path()
            .join("session-state")
            .join("22222222-2222-4222-8222-222222222222")
            .join("events.jsonl");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, LIFECYCLE).unwrap();
        let input = SessionInput {
            source: RawSource::File(path),
            ..input("")
        };
        let mut sink = SessionCollector::new("copilot", "session");
        CopilotSessionReader.visit(&input, &mut sink).unwrap();
        assert_eq!(
            sink.coverage(),
            crate::analysis::interface::RecordCoverage::Partial
        );
    }

    #[test]
    fn source_change_rejects_the_claimed_read() {
        let dir = TempDir::new().unwrap();
        let path = dir.path().join("events.jsonl");
        std::fs::write(&path, LIFECYCLE).unwrap();
        let file = File::open(&path).unwrap();
        let stat = SourceStat::from_open_std_file(&file).unwrap();
        let claim = SourceClaim::from_fingerprint_inputs(&FingerprintInputs {
            stat,
            head_hash: Some(head_hash_of(LIFECYCLE.as_bytes())),
        });
        std::fs::write(&path, format!("{LIFECYCLE}\n")).unwrap();
        let input = SessionInput {
            source: RawSource::File(path),
            ..input("")
        };
        let mut sink = SessionCollector::new("copilot", "session");
        assert!(matches!(
            CopilotSessionReader
                .visit_claimed(
                    &input,
                    &claim,
                    AppendOnlyGuarantee::Absent,
                    &|| false,
                    &mut sink
                )
                .unwrap(),
            VisitOutcome::SourceChanged(_)
        ));
    }
}
