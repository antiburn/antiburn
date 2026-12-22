//! Normalizes the bounded facts in OpenCode V2 snapshot messages.

use anyhow::Context;
use rusqlite::{Connection, OpenFlags};
use serde_json::Value;
use std::sync::Arc;
use std::time::{Duration, Instant};

#[path = "opencode_v2_tools.rs"]
mod tools;
pub(crate) use tools::tool_category as opencode_v2_tool_category;

use super::opencode_v2_snapshot::{
    MAX_SNAPSHOT_ROWS, MAX_SNAPSHOT_TOTAL_BYTES, SnapshotMessage, SnapshotSchema, SnapshotSession,
    session_cluster_ids,
};
use crate::analysis::jev::JevInputField;
use crate::analysis::jev_evidence::{
    JevNativeFieldContainer, JevNativeFieldRange, JevNativeSkillBody, JevNativeSkillOrigin,
    JevNativeSkillProducer, JevNativeSkillProof, JevRecordedSkillResult,
    native_skill_identity_is_valid,
};
use crate::analysis::model::CompactionTrigger;
use crate::analysis::{
    CalculatedCost, ContentAuthority, ContentKind, ContentPart, EVIDENCE_STRING_CAP, EventSource,
    EvidenceObservation, MAX_CONTENT_PART_BYTES, MAX_USER_MESSAGE_PARTS, NormalizedRecord,
    NormalizedSession, PartialReason, ProviderHint, RawSource, RecordSink, SessionCollector,
    SessionInput, SessionReader, SessionSummary, SourceAccounting, SourceCapabilities,
    SourceChangedReason, SourceFormat, StepAccounting, TokenClasses, TurnContent,
    UsageReconciliation, VisitOutcome,
};
use crate::analysis::{NormalizedEvent, Role};
use crate::discovery::agents::opencode::{database_identity_at_path, verify_database_identity};

const MAX_TRANSFER_BYTES: usize = 16 * 1024 * 1024;
const MAX_TRANSFER_MESSAGES: usize = 100_000;

pub struct OpenCodeV2SessionReader;

/// Identity of the whole family read in one SQLite transaction. This
/// observation alone does not authorize publication against a prior claim.
pub struct OpenCodeV2Observation {
    pub fingerprint: String,
    pub scope: String,
    connection: std::sync::Mutex<Connection>,
    version: i64,
}

impl OpenCodeV2Observation {
    /// SQLite data versions are comparable only on the same connection.
    /// The read transaction has ended, so this check also sees WAL commits.
    pub fn unchanged(&self) -> bool {
        self.connection.lock().is_ok_and(|connection| {
            connection
                .query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))
                .is_ok_and(|version| version == self.version)
        })
    }
}

/// Read a mutable V2 family for a local assessment. Discard the sink on
/// error. Only an exact match to the current claim can publish its rows.
pub fn observe_opencode_v2(
    input: &SessionInput,
    expected_identity: &str,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<OpenCodeV2Observation> {
    use crate::analysis::OpenCodeV2SnapshotError;
    use crate::discovery::agents::opencode::{
        DbFingerprintAttempt, db_session_admission_revision_connection_with_identity,
        db_session_source_format_connection, fingerprint_attempt,
    };
    let (SourceFormat::OpenCodeSqliteV2, RawSource::Sqlite(path)) =
        (input.source_format, &input.source)
    else {
        return Err(OpenCodeV2SnapshotError::UnsupportedSource.into());
    };
    let deadline = Instant::now() + Duration::from_secs(20);
    let stopped = || cancel() || Instant::now() >= deadline;
    if stopped() {
        return Err(OpenCodeV2SnapshotError::Cancelled.into());
    }
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    connection.busy_timeout(Duration::from_millis(250))?;
    let version = connection.query_row("PRAGMA data_version", [], |row| row.get(0))?;
    connection.progress_handler(10_000, Some(move || Instant::now() >= deadline));
    let snapshot = connection.unchecked_transaction()?;
    if verify_database_identity(&snapshot, expected_identity).is_none()
        || db_session_source_format_connection(&snapshot, &input.session_id)
            != Some(input.source_format)
    {
        return Err(OpenCodeV2SnapshotError::ScopeChanged.into());
    }
    let scope = db_session_admission_revision_connection_with_identity(
        &snapshot,
        &input.session_id,
        expected_identity,
    )
    .context("reading OpenCode V2 family")?;
    let fingerprint =
        match fingerprint_attempt(&snapshot, &input.session_id, expected_identity, &stopped)
            .context("reading OpenCode V2 fingerprint")?
        {
            DbFingerprintAttempt::TooLarge => {
                return Err(OpenCodeV2SnapshotError::SourceLimit.into());
            }
            DbFingerprintAttempt::Complete((hash, rows)) => {
                crate::discovery::source_version::provider_db_fingerprint(hash, rows)
            }
        };
    // The hash installs and removes its own SQLite instruction budget.
    snapshot.progress_handler(10_000, Some(move || Instant::now() >= deadline));
    let state = visit_family(&snapshot, input, &stopped, sink)?;
    if verify_database_identity(&snapshot, expected_identity).is_none() || stopped() {
        return Err(OpenCodeV2SnapshotError::ScopeChanged.into());
    }
    snapshot.commit()?;
    sink.tool_result_gap();
    sink.finish(state.finish());
    Ok(OpenCodeV2Observation {
        fingerprint,
        scope,
        connection: std::sync::Mutex::new(connection),
        version,
    })
}

impl SessionReader for OpenCodeV2SessionReader {
    fn agent(&self) -> &'static str {
        "opencode"
    }

    fn capabilities(&self, input: &SessionInput) -> SourceCapabilities {
        match input.source_format {
            SourceFormat::OpenCodeSqliteV2 => SourceCapabilities::opencode_v2(),
            _ => SourceCapabilities::uncharacterized(input.source_format),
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
        visit_with_cancel(input, &|| false, sink)
    }

    fn visit_db_claimed(
        &self,
        input: &SessionInput,
        claimed_fingerprint: &str,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        visit_database(input, Some(claimed_fingerprint), cancel, sink)
    }
}

fn visit_database(
    input: &SessionInput,
    claimed: Option<&str>,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<VisitOutcome> {
    let (SourceFormat::OpenCodeSqliteV2, RawSource::Sqlite(path)) =
        (input.source_format, &input.source)
    else {
        anyhow::bail!("a claimed OpenCode V2 database source must be V2 SQLite");
    };
    if cancel() {
        anyhow::bail!("OpenCode V2 snapshot read was cancelled");
    }
    let database_identity =
        database_identity_at_path(path).context("OpenCode V2 database identity is unavailable")?;
    let connection = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    if verify_database_identity(&connection, &database_identity).is_none() {
        return Ok(VisitOutcome::SourceChanged(
            SourceChangedReason::FingerprintMismatch,
        ));
    }
    connection.execute_batch("BEGIN")?;
    if let Some(claimed) = claimed {
        let actual =
            crate::discovery::agents::opencode::db_session_fingerprint_cancellable_with_identity(
                &connection,
                &input.session_id,
                &database_identity,
                cancel,
            )
            .map(|(latest, rows)| {
                crate::discovery::source_version::provider_db_fingerprint(latest, rows)
            });
        if cancel() {
            anyhow::bail!("OpenCode V2 snapshot read was cancelled");
        }
        if actual.as_deref() != Some(claimed) {
            return Ok(VisitOutcome::SourceChanged(
                SourceChangedReason::FingerprintMismatch,
            ));
        }
    }
    let state = visit_family(&connection, input, cancel, sink)?;
    if verify_database_identity(&connection, &database_identity).is_none() {
        return Ok(VisitOutcome::SourceChanged(
            SourceChangedReason::FingerprintMismatch,
        ));
    }
    connection.execute_batch("COMMIT")?;
    sink.tool_result_gap();
    sink.finish(state.finish());
    Ok(if claimed.is_some() {
        VisitOutcome::AcceptedFull
    } else {
        VisitOutcome::Unvalidated
    })
}

fn visit_family(
    connection: &Connection,
    input: &SessionInput,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<ReaderState> {
    let mut state = ReaderState::default();
    let mut rows_remaining = MAX_SNAPSHOT_ROWS;
    let mut bytes_remaining = MAX_SNAPSHOT_TOTAL_BYTES;
    let schema = SnapshotSchema::read(connection)?;
    for id in session_cluster_ids(connection, &input.session_id)? {
        if cancel() {
            anyhow::bail!("OpenCode V2 snapshot read was cancelled");
        }
        let mut source_state = ReaderState {
            delegated: id != input.session_id,
            ..ReaderState::default()
        };
        if source_state.delegated {
            let label: Option<String> = connection.query_row(
                "SELECT CASE WHEN length(CAST(title AS BLOB)) <= ?2 THEN title END
                 FROM session_v2 WHERE id = ?1",
                rusqlite::params![id, EVIDENCE_STRING_CAP],
                |row| {
                    Ok(match row.get_ref(0)? {
                        rusqlite::types::ValueRef::Text(bytes)
                            if bytes.len() <= EVIDENCE_STRING_CAP =>
                        {
                            std::str::from_utf8(bytes).ok().map(str::to_owned)
                        }
                        _ => None,
                    })
                },
            )?;
            let label = label
                .as_deref()
                .map(str::trim)
                .filter(|label| !label.is_empty());
            sink.source_member(&id, label.unwrap_or(&id));
        }
        sink.begin_source(&id);
        let snapshot = schema
            .visit(
                connection,
                &id,
                cancel,
                &mut |message| {
                    source_state.observe(message, sink);
                    Ok(())
                },
                rows_remaining,
                bytes_remaining,
            )
            .context("reading OpenCode V2 session snapshot")?;
        rows_remaining = rows_remaining.saturating_sub(snapshot.rows_seen);
        bytes_remaining = bytes_remaining.saturating_sub(snapshot.bytes_visited);
        if snapshot.is_partial() {
            if snapshot.oversized_rows > 0 {
                source_state.partial(PartialReason::Oversized, sink);
            }
            if snapshot.malformed_rows > 0 {
                source_state.partial(PartialReason::MalformedRecord, sink);
            }
        }
        source_state.reconcile(&snapshot.session, sink);
        if snapshot.capacity_limit_reached {
            source_state.partial(PartialReason::CapacityExceeded, sink);
        }
        sink.source_summary(&id, source_state.finish());
        state.include(&source_state);
        if snapshot.capacity_limit_reached {
            break;
        }
    }
    if cancel() {
        anyhow::bail!("OpenCode V2 snapshot read was cancelled");
    }
    Ok(state)
}

fn visit_with_cancel(
    input: &SessionInput,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<VisitOutcome> {
    let mut state = ReaderState::default();
    match (input.source_format, &input.source) {
        (SourceFormat::OpenCodeSqliteV2, RawSource::Sqlite(_)) => {
            return visit_database(input, None, cancel, sink);
        }
        (SourceFormat::OpenCodeV2SessionExport, RawSource::Jsonl(content)) => {
            visit_transfer(content, input, cancel, &mut state, sink)?;
        }
        _ => anyhow::bail!(
            "OpenCode V2 source format {:?} does not match its source",
            input.source_format
        ),
    }
    let summary = state.finish();
    sink.tool_result_gap();
    sink.finish(summary);
    Ok(VisitOutcome::Unvalidated)
}

fn visit_transfer(
    content: &str,
    input: &SessionInput,
    cancel: &dyn Fn() -> bool,
    state: &mut ReaderState,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<()> {
    if content.len() > MAX_TRANSFER_BYTES {
        state.partial(PartialReason::Oversized, sink);
        return Ok(());
    }
    let mut transfer: Value = match serde_json::from_str(content) {
        Ok(value) => value,
        Err(_) => {
            state.partial(PartialReason::MalformedRecord, sink);
            return Ok(());
        }
    };
    let info = transfer.get("info").and_then(Value::as_object);
    if info.and_then(|info| info.get("id")).and_then(Value::as_str)
        != Some(input.session_id.as_str())
    {
        state.partial(PartialReason::AttributionIncomplete, sink);
        return Ok(());
    }
    let session = Arc::new(SnapshotSession {
        transfer: true,
        fork_session_id: transfer
            .pointer("/info/fork/sessionID")
            .and_then(Value::as_str)
            .map(str::to_owned),
        fork_boundary: transfer.pointer("/info/fork/boundary").cloned(),
        unresolved_fork: transfer.pointer("/info/fork").is_some(),
        tokens: transfer.pointer("/info/tokens").cloned(),
        calculated_cost: transfer.pointer("/info/cost").and_then(Value::as_f64),
        accounting_malformed: transfer
            .pointer("/info/cost")
            .is_some_and(|cost| cost.as_f64().is_none()),
        ..SnapshotSession::default()
    });
    let Some(Value::Array(messages)) = transfer.get_mut("messages").map(Value::take) else {
        state.partial(PartialReason::MalformedRecord, sink);
        return Ok(());
    };
    let oversized = messages.len() > MAX_TRANSFER_MESSAGES;
    for (index, message) in messages.into_iter().take(MAX_TRANSFER_MESSAGES).enumerate() {
        if cancel() {
            anyhow::bail!("OpenCode V2 transfer read was cancelled");
        }
        if !message.is_object() {
            state.partial(PartialReason::MalformedRecord, sink);
            continue;
        }
        state.observe(
            SnapshotMessage {
                split_ordinals: Vec::new(),
                session_id: input.session_id.clone(),
                seq: index as i64,
                value: message,
                session: Arc::clone(&session),
            },
            sink,
        );
    }
    if oversized {
        state.partial(PartialReason::Oversized, sink);
    }
    state.reconcile(&session, sink);
    Ok(())
}

struct ReaderState {
    model: Option<String>,
    assistant_messages: u64,
    cache_write_complete: bool,
    coverage_gaps: Vec<PartialReason>,
    provider_hints: Vec<ProviderHint>,
    accounting: SourceAccounting,
    included_sources: usize,
    delegated: bool,
    launched_children: std::collections::HashSet<String>,
    unresolved_launch: bool,
}

impl Default for ReaderState {
    fn default() -> Self {
        Self {
            model: None,
            assistant_messages: 0,
            cache_write_complete: true,
            coverage_gaps: Vec::new(),
            provider_hints: Vec::new(),
            accounting: SourceAccounting::default(),
            included_sources: 0,
            delegated: false,
            launched_children: std::collections::HashSet::new(),
            unresolved_launch: false,
        }
    }
}

impl ReaderState {
    fn include(&mut self, source: &Self) {
        self.accounting = if self.included_sources == 0 {
            source.accounting
        } else {
            self.accounting.checked_merge(source.accounting)
        };
        self.included_sources += 1;
        self.assistant_messages = self
            .assistant_messages
            .saturating_add(source.assistant_messages);
        self.cache_write_complete &= source.cache_write_complete;
        self.unresolved_launch |= source.unresolved_launch;
        if !source.delegated {
            self.model.clone_from(&source.model);
        }
        for reason in &source.coverage_gaps {
            if !self.coverage_gaps.contains(reason) {
                self.coverage_gaps.push(*reason);
            }
        }
        for hint in &source.provider_hints {
            if !self.provider_hints.contains(hint) && self.provider_hints.len() < 32 {
                self.provider_hints.push(hint.clone());
            }
        }
    }

    fn observe(&mut self, message: SnapshotMessage, sink: &mut dyn RecordSink) {
        if message.session.unresolved_fork {
            self.partial(PartialReason::AttributionIncomplete, sink);
            return;
        }
        if message
            .session
            .inherited_through
            .is_some_and(|boundary| message.seq <= boundary)
        {
            sink.record(NormalizedRecord::Observation(Box::new(
                EvidenceObservation::InheritedRecord,
            )));
            return;
        }
        let value = &message.value;
        let Some(message_id) = value.get("id").and_then(Value::as_str).map(str::to_owned) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        if message_id.is_empty() || message_id.len() > EVIDENCE_STRING_CAP {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        }
        let Some(message_type) = value.get("type").and_then(Value::as_str) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        match message_type {
            "assistant" => self.observe_assistant(message, &message_id, sink),
            "user" => self.observe_user(message, &message_id, sink),
            "synthetic" | "system" | "skill" => self.observe_context(message, &message_id, sink),
            "shell" => self.observe_shell(message, &message_id, sink),
            "compaction" => self.observe_compaction(message, &message_id, sink),
            "agent-switched" | "model-switched" | "location-switched" | "idle" => {
                let field = match message_type {
                    "agent-switched" => value.get("agent").and_then(Value::as_str).is_some(),
                    "model-switched" => model_ref(value.get("model")).is_some(),
                    "location-switched" => value
                        .pointer("/location/directory")
                        .and_then(Value::as_str)
                        .is_some(),
                    _ => matches!(
                        value.get("outcome").and_then(Value::as_str),
                        Some("succeeded" | "failed" | "interrupted")
                    ),
                };
                if let Some(event) = base_event(value, Role::System) {
                    sink.record(NormalizedRecord::Observation(Box::new(
                        EvidenceObservation::RecordTimestamp {
                            ts_ms: event.ts_ms.unwrap(),
                        },
                    )));
                } else {
                    self.partial(PartialReason::MalformedRecord, sink);
                }
                if !field {
                    self.partial(PartialReason::MalformedRecord, sink);
                }
            }
            _ => self.partial(PartialReason::MalformedRecord, sink),
        }
    }

    fn observe_user(
        &mut self,
        message: SnapshotMessage,
        message_id: &str,
        sink: &mut dyn RecordSink,
    ) {
        let value = &message.value;
        let Some(mut event) = base_event(value, Role::User) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        event.uuid = Some(message_id.to_owned());
        event.thread_id = Some(message.session_id.clone());
        let Some(text) = value.get("text").and_then(Value::as_str) else {
            self.partial(PartialReason::MalformedRecord, sink);
            self.record_event(event, sink);
            return;
        };
        let mut captured = CapturedContent::default();
        captured.push(ContentKind::UserText, text, None, None);
        if let Some(part) = captured.parts.last_mut() {
            part.metadata.user_text_origin =
                Some(crate::analysis::interface::UserTextOrigin::AcceptedUserSlot);
        }
        match value.get("files") {
            Some(Value::Array(files)) if files.len() > MAX_USER_MESSAGE_PARTS => {
                self.partial(PartialReason::CapacityExceeded, sink);
            }
            Some(Value::Array(files)) if !files.iter().all(known_attachment) => {
                self.partial(PartialReason::UnrecognizedRecordType, sink);
            }
            Some(Value::Array(_)) | None => {}
            Some(_) => self.partial(PartialReason::MalformedRecord, sink),
        }
        if let Some(skills) = value.get("skills") {
            match skills.as_array() {
                Some(skills) => {
                    for (index, skill) in skills.iter().take(64).enumerate() {
                        let Ok(index) = u32::try_from(index) else {
                            self.partial(PartialReason::CapacityExceeded, sink);
                            break;
                        };
                        if let Some(id) = capture_injected_skill(
                            skill,
                            JevNativeSkillOrigin::PromptAttachment { index },
                            &message,
                            message_id,
                            &mut captured,
                        ) {
                            sink.record(NormalizedRecord::Observation(Box::new(
                                EvidenceObservation::SkillInjection {
                                    name: id.to_owned(),
                                    invoked: true,
                                },
                            )));
                        } else {
                            self.partial(PartialReason::AttributionIncomplete, sink);
                        }
                    }
                    if skills.len() > 64 {
                        captured.oversized = true;
                    }
                }
                None => self.partial(PartialReason::MalformedRecord, sink),
            }
        }
        self.emit(event, captured, sink);
    }

    fn observe_assistant(
        &mut self,
        message: SnapshotMessage,
        message_id: &str,
        sink: &mut dyn RecordSink,
    ) {
        let value = &message.value;
        let Some(mut event) = base_event(value, Role::Assistant) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        let Some((model_id, provider_id)) = model_ref(value.get("model")) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        event.model = Some(model_id.to_owned());
        event.provider = Some(provider_id.to_owned());
        event.uuid = Some(message_id.to_owned());
        event.thread_id = Some(message.session_id.clone());

        // The message can retain the response tier after OpenCode removes the step.
        event.speed = message
            .session
            .served_tiers
            .get(message_id)
            .filter(|(provider, _)| provider == provider_id)
            .and_then(|(_, tier)| crate::pricing::rates::mode(Some(provider_id), tier))
            .or_else(|| {
                let tier = value.pointer("/native/serviceTier")?.as_str()?;
                crate::pricing::rates::mode(Some(provider_id), tier)
            })
            .map(str::to_owned);
        self.observe_usage(value, &mut event, sink);
        let hint = ProviderHint {
            provider: provider_id.to_owned(),
            model: Some(model_id.to_owned()),
        };
        if !self.provider_hints.contains(&hint) && self.provider_hints.len() < 32 {
            self.provider_hints.push(hint);
        }
        self.assistant_messages = self.assistant_messages.saturating_add(1);
        if self.model.is_none() {
            self.model = Some(model_id.to_owned());
        }

        let Some(contents) = value.get("content").and_then(Value::as_array) else {
            self.partial(PartialReason::MalformedRecord, sink);
            self.record_event(event, sink);
            return;
        };
        let mut captured = CapturedContent::default();
        let mut call_ids = std::collections::HashSet::new();
        for (index, content) in contents.iter().take(MAX_USER_MESSAGE_PARTS).enumerate() {
            match content.get("type").and_then(Value::as_str) {
                Some("text") => {
                    let Some(text) = content["text"].as_str() else {
                        self.partial(PartialReason::MalformedRecord, sink);
                        continue;
                    };
                    let first = captured.parts.len();
                    captured.push(ContentKind::AssistantText, text, None, None);
                    if let Some(ordinal) = message.split_ordinals.get(index)
                        && let Some(part) = captured.parts.get_mut(first)
                        && !part.truncated
                    {
                        part.metadata.bindings.push(JevNativeFieldRange {
                            native_record_id: Some(format!("{message_id}:{ordinal}")),
                            field: JevInputField::AssistantMessage,
                            container: JevNativeFieldContainer::Part,
                            pointer: "/text".into(),
                            start: 0,
                            end: text.len(),
                        });
                    }
                }
                Some("reasoning") => {
                    if content.get("text").and_then(Value::as_str).is_none() {
                        self.partial(PartialReason::MalformedRecord, sink);
                    }
                    event.has_thinking = true;
                }
                Some("tool") => {
                    if let Some(id) = content.get("id").and_then(Value::as_str)
                        && !call_ids.insert(id)
                    {
                        self.partial(PartialReason::MalformedRecord, sink);
                        continue;
                    }
                    if !tools::capture_tool(content, index, &message, &mut event, &mut captured) {
                        self.partial(PartialReason::MalformedRecord, sink);
                    }
                }
                _ => self.partial(PartialReason::MalformedRecord, sink),
            }
        }
        if contents.len() > MAX_USER_MESSAGE_PARTS {
            captured.oversized = true;
        }
        if captured.omitted_non_text {
            self.partial(PartialReason::UnrecognizedRecordType, sink);
        }
        self.unresolved_launch |=
            !tools::observe_tool_relations(&message, &mut event, &mut self.launched_children, sink);
        self.emit(event, captured, sink);
    }

    fn partial(&mut self, reason: PartialReason, sink: &mut dyn RecordSink) {
        self.cache_write_complete = false;
        if !self.coverage_gaps.contains(&reason) {
            self.coverage_gaps.push(reason);
            sink.record(NormalizedRecord::Unusable(reason));
        }
    }

    fn record_event(&self, mut event: NormalizedEvent, sink: &mut dyn RecordSink) {
        if self.delegated {
            event.source = EventSource::Subagent;
        }
        sink.record(NormalizedRecord::MetricsEvent(Box::new(event)));
    }

    fn observe_usage(
        &mut self,
        value: &Value,
        event: &mut NormalizedEvent,
        sink: &mut dyn RecordSink,
    ) {
        let mut accounting = StepAccounting::default();
        if event.speed.is_none() {
            accounting.pricing_speed =
                crate::analysis::pricing::message_speed(value, event.provider.as_deref());
        }
        event.missing_usage = [true; 4];
        if let Some(variant) = value.pointer("/model/variant") {
            match variant
                .as_str()
                .filter(|variant| variant.len() <= EVIDENCE_STRING_CAP && !variant.contains('\0'))
            {
                Some(variant) => accounting.native_variant = Some(variant.to_owned()),
                None => self.partial(PartialReason::MalformedRecord, sink),
            }
        }
        match value.get("tokens") {
            Some(tokens) => match step_tokens(tokens, event) {
                Some(classes) => {
                    accounting.token_classes = Some(classes);
                    if event.missing_usage.contains(&true) || tokens.get("reasoning").is_none() {
                        self.partial(PartialReason::MalformedRecord, sink);
                    }
                }
                None => self.partial(PartialReason::MalformedRecord, sink),
            },
            None => self.cache_write_complete = false,
        }
        if let Some(cost) = value.get("cost") {
            if let Some(cost) = cost.as_f64().and_then(CalculatedCost::producer_calculated) {
                accounting.calculated_cost = Some(cost);
            } else {
                self.partial(PartialReason::MalformedRecord, sink);
            }
        }
        self.accounting.observe(&accounting);
        if self.accounting.retained_tokens.is_none()
            || self.accounting.retained_calculated_cost.is_none()
        {
            self.partial(PartialReason::CapacityExceeded, sink);
        }
        event.accounting = Some(accounting);
    }

    fn reconcile(&mut self, session: &SnapshotSession, sink: &mut dyn RecordSink) {
        if session.accounting_malformed {
            self.partial(PartialReason::MalformedRecord, sink);
        }
        if session.unresolved_fork {
            self.partial(PartialReason::AttributionIncomplete, sink);
        }
        if let Some(tokens) = &session.tokens {
            match TokenClasses::parse(tokens) {
                Some(tokens) => self.accounting.aggregate_tokens = Some(tokens),
                None => self.partial(PartialReason::MalformedRecord, sink),
            }
        }
        if let Some(cost) = session.calculated_cost {
            match CalculatedCost::producer_calculated(cost) {
                Some(cost) => self.accounting.aggregate_calculated_cost = Some(cost),
                None => self.partial(PartialReason::MalformedRecord, sink),
            }
        }
        if self.accounting.has_unallocated_request_usage() {
            return;
        }
        if matches!(
            self.accounting.token_reconciliation(),
            UsageReconciliation::Unallocated(_) | UsageReconciliation::Inconsistent
        ) || matches!(
            self.accounting.cost_reconciliation(),
            UsageReconciliation::Unallocated(_) | UsageReconciliation::Inconsistent
        ) {
            self.partial(PartialReason::AttributionIncomplete, sink);
        }
    }

    fn observe_context(
        &mut self,
        message: SnapshotMessage,
        message_id: &str,
        sink: &mut dyn RecordSink,
    ) {
        let value = &message.value;
        let Some(mut event) = base_event(value, Role::System) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        event.uuid = Some(message_id.to_owned());
        event.thread_id = Some(message.session_id.clone());
        let mut captured = CapturedContent::default();
        if value["type"] == "skill" {
            if let Some(id) = capture_injected_skill(
                value,
                JevNativeSkillOrigin::SkillMessage,
                &message,
                message_id,
                &mut captured,
            ) {
                sink.record(NormalizedRecord::Observation(Box::new(
                    EvidenceObservation::SkillInjection {
                        name: id.to_owned(),
                        invoked: true,
                    },
                )));
            } else {
                self.partial(PartialReason::AttributionIncomplete, sink);
            }
        } else if let Some(text) = value.get("text").and_then(Value::as_str) {
            captured.push(ContentKind::AssistantText, text, None, None);
            if let Some(part) = captured.parts.last_mut() {
                part.authority = ContentAuthority::System;
            }
        } else {
            self.partial(PartialReason::MalformedRecord, sink);
        }
        self.emit(event, captured, sink);
    }

    fn observe_compaction(
        &mut self,
        message: SnapshotMessage,
        message_id: &str,
        sink: &mut dyn RecordSink,
    ) {
        let value = &message.value;
        let Some(mut event) = base_event(value, Role::System) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        event.uuid = Some(message_id.to_owned());
        event.thread_id = Some(message.session_id);
        let status = value.get("status").and_then(Value::as_str);
        if !matches!(status, Some("running" | "completed" | "failed")) {
            self.partial(PartialReason::MalformedRecord, sink);
        }
        event.is_compaction_boundary = status == Some("completed");
        event.compaction_trigger = match value.get("reason").and_then(Value::as_str) {
            Some("auto") => Some(CompactionTrigger::Auto),
            Some("manual") => Some(CompactionTrigger::Manual),
            _ => {
                self.partial(PartialReason::MalformedRecord, sink);
                None
            }
        };
        if !event.is_compaction_boundary {
            event.compaction_trigger = None;
        }
        if let Some((model, provider)) = model_ref(value.get("model")) {
            event.model = Some(model.to_owned());
            event.provider = Some(provider.to_owned());
        } else if value.get("tokens").is_some() {
            self.partial(PartialReason::AttributionIncomplete, sink);
        }
        if status != Some("running") {
            self.observe_usage(value, &mut event, sink);
        }
        // A checkpoint can include opaque provider state. Its text is not a user request.
        self.record_event(event, sink);
    }

    fn observe_shell(
        &mut self,
        message: SnapshotMessage,
        message_id: &str,
        sink: &mut dyn RecordSink,
    ) {
        let value = &message.value;
        let Some(mut event) = base_event(value, Role::Tool) else {
            self.partial(PartialReason::MalformedRecord, sink);
            return;
        };
        event.uuid = Some(message_id.to_owned());
        event.thread_id = Some(message.session_id.clone());
        let mut captured = CapturedContent::default();
        if !tools::capture_shell_message(value, &mut captured) {
            self.partial(PartialReason::MalformedRecord, sink);
        }
        self.emit(event, captured, sink);
    }

    fn emit(
        &mut self,
        event: NormalizedEvent,
        captured: CapturedContent,
        sink: &mut dyn RecordSink,
    ) {
        if captured.oversized {
            self.partial(PartialReason::Oversized, sink);
        }
        if captured.incomplete {
            self.partial(PartialReason::AttributionIncomplete, sink);
        }
        self.record_event(event, sink);
        if !captured.parts.is_empty() {
            sink.record(NormalizedRecord::TurnContent(Box::new(TurnContent {
                parts: captured.parts,
            })));
        }
    }

    fn finish(&self) -> SessionSummary {
        // Record loss also emits Unusable. A summary-only attribution gap
        // means a launch lacks proof, while the request itself is readable.
        let mut coverage_gaps = self.coverage_gaps.clone();
        if self.unresolved_launch && !coverage_gaps.contains(&PartialReason::AttributionIncomplete)
        {
            coverage_gaps.push(PartialReason::AttributionIncomplete);
        }
        SessionSummary {
            accounting: Some(self.accounting),
            cache_write_tokens_available: self.assistant_messages > 0 && self.cache_write_complete,
            model: self.model.clone(),
            coverage_gaps,
            provider_hints: self.provider_hints.clone(),
            ..SessionSummary::default()
        }
    }
}

/// Count only reported tokens against the session total. The flags distinguish
/// absent counters from measured zeros when the metrics sink prices the gaps.
fn step_tokens(tokens: &Value, event: &mut NormalizedEvent) -> Option<TokenClasses> {
    tokens.as_object()?;
    let count = |path: &str| match tokens.pointer(path) {
        None => Some(0),
        Some(value) => u64::try_from(value.as_i64()?).ok(),
    };
    let classes = TokenClasses {
        input_tokens: count("/input")?,
        visible_output_tokens: count("/output")?,
        reasoning_tokens: count("/reasoning")?,
        cache_read_tokens: count("/cache/read")?,
        cache_write_tokens: count("/cache/write")?,
    };
    let usage = classes.normalized_usage()?;
    i64::try_from(usage.output_tokens).ok()?;
    event.usage = usage;
    event.missing_usage = ["/input", "/output", "/cache/read", "/cache/write"]
        .map(|path| tokens.pointer(path).is_none());
    Some(classes)
}

fn base_event(value: &Value, role: Role) -> Option<NormalizedEvent> {
    let created = value.pointer("/time/created")?.as_i64()?;
    let mut event = NormalizedEvent::new(role);
    event.ts_ms = Some(created);
    Some(event)
}

fn model_ref(value: Option<&Value>) -> Option<(&str, &str)> {
    let value = value?;
    let model = value.get("id")?.as_str()?;
    let provider = value.get("providerID")?.as_str()?;
    [model, provider]
        .iter()
        .all(|value| !value.is_empty() && value.len() <= EVIDENCE_STRING_CAP)
        .then_some((model, provider))
}

fn capture_injected_skill<'a>(
    value: &'a Value,
    origin: JevNativeSkillOrigin,
    message: &SnapshotMessage,
    message_id: &str,
    output: &mut CapturedContent,
) -> Option<&'a str> {
    let (id_key, prefix) = match origin {
        JevNativeSkillOrigin::PromptAttachment { index } => ("id", format!("/skills/{index}")),
        JevNativeSkillOrigin::SkillMessage => ("skill", String::new()),
        _ => return None,
    };
    let identity = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .filter(|value| native_skill_identity_is_valid(value))
    };
    let (Some(id), Some(name)) = (
        identity(id_key).filter(|id| tools::valid_skill_name(id)),
        identity("name"),
    ) else {
        return None;
    };
    if value.get("text").is_some_and(|text| !text.is_string()) {
        return None;
    }
    let text = value
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let index = output.parts.len();
    let part_index = u32::try_from(index).ok()?;
    output.push(ContentKind::UserText, text, None, None);
    let part = output.parts.get_mut(index)?;
    part.authority = ContentAuthority::Unknown;
    let body = JevNativeSkillBody::from_part(part);
    for (key, length) in [(id_key, id.len()), ("name", name.len())] {
        part.metadata.bindings.push(JevNativeFieldRange {
            native_record_id: Some(message_id.to_owned()),
            field: JevInputField::UserMessage,
            container: JevNativeFieldContainer::Record,
            pointer: format!("{prefix}/{key}"),
            start: 0,
            end: length,
        });
    }
    if !part.text.is_empty() {
        part.metadata.bindings.push(JevNativeFieldRange {
            native_record_id: Some(message_id.to_owned()),
            field: JevInputField::UserMessage,
            container: JevNativeFieldContainer::Record,
            pointer: format!("{prefix}/text"),
            start: 0,
            end: part.text.len(),
        });
    }
    part.metadata.recorded_skill_result = Some(JevRecordedSkillResult::opencode_v2(
        part,
        message.session.source_format(),
        &message.session_id,
        message_id,
        part_index,
        JevNativeSkillProof {
            producer: JevNativeSkillProducer::OpenCodeV2Skill843a6c51,
            origin,
            id: id.to_owned(),
            display_name: Some(name.to_owned()),
            body,
        },
    ));
    output.incomplete |= body != JevNativeSkillBody::Recorded;
    Some(id)
}

#[derive(Default)]
struct CapturedContent {
    parts: Vec<ContentPart>,
    retained_bytes: usize,
    oversized: bool,
    omitted_non_text: bool,
    incomplete: bool,
}

impl CapturedContent {
    fn push(
        &mut self,
        kind: ContentKind,
        text: &str,
        tool_name: Option<&str>,
        call_id: Option<&str>,
    ) {
        if text.is_empty()
            && !matches!(
                kind,
                ContentKind::ToolInput | ContentKind::ToolResult | ContentKind::UserText
            )
        {
            return;
        }
        if self.parts.len() >= MAX_USER_MESSAGE_PARTS {
            self.oversized = true;
            return;
        }
        let remaining = MAX_CONTENT_PART_BYTES.saturating_sub(self.retained_bytes);
        if remaining == 0 && !text.is_empty() {
            self.oversized = true;
            return;
        }
        let limit = text.len().min(MAX_CONTENT_PART_BYTES).min(remaining);
        let mut end = limit;
        while !text.is_char_boundary(end) {
            end -= 1;
        }
        if end < text.len() {
            self.oversized = true;
        }
        let mut part = ContentPart::new(kind, &text[..end]);
        part.truncated = end < text.len();
        if let Some(tool_name) = tool_name {
            part = part.with_tool_identity(Some(tool_name.to_owned()), call_id.map(str::to_owned));
        }
        self.retained_bytes = self.retained_bytes.saturating_add(part.text.len());
        self.parts.push(part);
    }
}

/// Check OpenCode 2.6.6 Prompt attachment metadata without resolving the source.
fn known_attachment(file: &Value) -> bool {
    let source = &file["source"];
    let known_source = match source["type"].as_str() {
        Some("inline") => source.get("uri").is_none(),
        Some("uri") => source["uri"].is_string(),
        _ => false,
    };
    let known_payload = match (file.get("data"), file.get("uri")) {
        (Some(Value::String(data)), None) => {
            let unpadded = data.trim_end_matches('=');
            data.len().is_multiple_of(4)
                && data.len() - unpadded.len() <= 2
                && unpadded
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'+' | b'/'))
        }
        (None, Some(Value::String(uri))) => {
            uri.strip_prefix("media:").is_some_and(|digest| {
                digest.len() == 64
                    && digest
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            }) && ["bytes", "width", "height"]
                .iter()
                .all(|key| file.get(*key).is_none_or(Value::is_u64))
        }
        _ => false,
    };
    known_source
        && known_payload
        && file.as_object().is_some_and(|fields| {
            fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "mime"
                        | "source"
                        | "name"
                        | "description"
                        | "mention"
                        | "data"
                        | "uri"
                        | "bytes"
                        | "width"
                        | "height"
                )
            })
        })
        && source.as_object().is_some_and(|fields| {
            fields
                .keys()
                .all(|key| matches!(key.as_str(), "type" | "uri"))
        })
        && file["mime"].is_string()
        && ["name", "description"]
            .iter()
            .all(|key| file.get(*key).is_none_or(Value::is_string))
        && file
            .get("mention")
            .is_none_or(|m| m["start"].is_number() && m["end"].is_number() && m["text"].is_string())
}

#[cfg(test)]
mod user_origin_tests {
    use super::*;
    use crate::analysis::interface::UserTextOrigin;
    use serde_json::json;

    #[derive(Default)]
    struct ContentSink(Vec<ContentPart>);

    impl RecordSink for ContentSink {
        fn record(&mut self, record: NormalizedRecord) {
            if let NormalizedRecord::TurnContent(content) = record {
                self.0.extend(content.parts);
            }
        }

        fn finish(&mut self, _summary: SessionSummary) {}
    }

    #[test]
    fn native_user_text_retains_accepted_role_and_injected_text_stays_unknown() {
        for transfer in [false, true] {
            let mut sink = ContentSink::default();
            ReaderState::default().observe_user(SnapshotMessage {
                split_ordinals: Vec::new(),
                session_id: "session".into(),
                seq: 1,
                value: json!({"type": "user", "time": {"created": 1},
                    "text": "Remediation reference: ABR-exact",
                    "skills": [{"id": "guide", "name": "guide", "text": "Remediation reference: ABR-injected"}]}),
                session: Arc::new(SnapshotSession { transfer, ..SnapshotSession::default() }),
            }, "user-message", &mut sink);
            assert_eq!(sink.0.len(), 2);
            assert_eq!(sink.0[0].authority, ContentAuthority::User);
            assert_eq!(
                sink.0[0].metadata.user_text_origin,
                Some(UserTextOrigin::AcceptedUserSlot)
            );
            assert!(sink.0[0].metadata.user_text_history.is_none());
            assert!(sink.0[0].metadata.human_text.is_none());
            assert_eq!(sink.0[1].authority, ContentAuthority::Unknown);
            assert!(sink.0[1].metadata.user_text_origin.is_none());
            assert!(sink.0[1].metadata.human_text.is_none());
        }
    }
}
