//! Bounded OpenCode message and part analysis.
//!
//! OpenCode stores one JSON message blob and zero or more JSON part blobs in
//! SQLite. Discovery exports the same records as JSONL with each message
//! immediately followed by its parts. This adapter retains only one normalized
//! message while it consumes either representation.

use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Cursor, Read};
use std::path::Path;

use anyhow::Context;
use rusqlite::{Connection, OpenFlags, Statement, params};
use serde_json::{Map, Value};

use crate::analysis::EVIDENCE_STRING_CAP;
use crate::analysis::SourceChangedReason;
use crate::analysis::framing::{
    BoundedJsonlReader, FramedRecord, MAX_RECORD_BYTES, PartialReason, RecordSkip,
};
use crate::analysis::interface::{
    ContentAuthority, ContentKind, ContentPart, ContextWindowSource, EvidenceObservation,
    NormalizedRecord, ProviderHint, RawSource, RecordSink, RelationProvenance, SessionCollector,
    SessionInput, SessionReader, SessionSummary, TurnContent, UserMessage, UserMessageChange,
    UserMessageCompleteness, UserMessageOrigin, UserMessagePart, UserMessagePosition,
    UserMessageScope, VisitOutcome, push_provider_hint,
};
use crate::analysis::model::{
    CompactionTrigger, EventSource, NormalizedEvent, NormalizedSession, Role, ToolCall,
    ToolCategory, Usage,
};
use crate::analysis::records::{compact_json_text, parse_ts, tool_call_from_input};
use crate::discovery::agents::opencode::{
    database_identity_at_path, db_session_fingerprint_cancellable_with_identity,
    db_session_has_parent_id, db_session_source_format_connection, opencode_fork_parent_title,
    verify_database_identity,
};
use crate::discovery::source_version::provider_db_fingerprint;

pub(crate) mod journal;
mod request_context;
mod scope;

const MAX_MESSAGE_PART_BYTES: usize = MAX_RECORD_BYTES;

/// Caps the descendant sessions [`OpenCodeStreamState`] tracks by identity,
/// mirroring [`crate::analysis::threads::ThreadResolver`]'s bound for a
/// pathologically wide fan-out of subagents.
const MAX_TRACKED_CHILD_SESSIONS: usize = 50_000;

pub struct OpenCodeSessionReader;

impl SessionReader for OpenCodeSessionReader {
    fn agent(&self) -> &'static str {
        "opencode"
    }

    fn capabilities(&self, input: &SessionInput) -> crate::analysis::SourceCapabilities {
        let source_format = match input.source_format {
            crate::analysis::SourceFormat::Uncharacterized => match &input.source {
                RawSource::Sqlite(_) => crate::analysis::SourceFormat::Uncharacterized,
                _ => crate::analysis::SourceFormat::OpenCodeJsonl,
            },
            format => format,
        };
        if matches!(
            source_format,
            crate::analysis::SourceFormat::Uncharacterized
                | crate::analysis::SourceFormat::OpenCodeSqliteV2
        ) {
            return crate::analysis::SourceCapabilities::uncharacterized(source_format);
        }
        let mut capabilities = crate::analysis::SourceCapabilities::opencode();
        capabilities.source_format = source_format;
        capabilities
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
        validate_input(input)?;
        let mut summary = match &input.source {
            RawSource::File(path) => {
                self.visit_reader(BufReader::new(File::open(path)?), &|| false, sink)?
            }
            RawSource::Jsonl(content) => {
                let suffix: &[u8] = if content.ends_with('\n') { b"" } else { b"\n" };
                let source = Cursor::new(content.as_bytes()).chain(suffix);
                self.visit_reader(BufReader::new(source), &|| false, sink)?
            }
            RawSource::Sqlite(path) => self.visit_database(
                path,
                &input.session_id,
                input.source_format,
                &|| false,
                sink,
            )?,
            RawSource::ClineBundle { .. } => {
                anyhow::bail!("Cline bundle is not an OpenCode source")
            }
            RawSource::KiroCliV2Bundle { .. } => {
                anyhow::bail!("Kiro bundle is not an OpenCode source")
            }
            RawSource::KiroCliV3Bundle { .. } => {
                anyhow::bail!("Kiro bundle is not an OpenCode source")
            }
            RawSource::CopilotCliBundle { .. } => {
                anyhow::bail!("Copilot bundle is not an OpenCode source")
            }
        };
        if input.fork_parent_session_id.is_some() {
            summary
                .coverage_gaps
                .push(PartialReason::AttributionIncomplete);
        }
        sink.finish(summary);
        Ok(VisitOutcome::Unvalidated)
    }

    fn visit_db_claimed(
        &self,
        input: &SessionInput,
        claimed_fingerprint: &str,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<VisitOutcome> {
        let RawSource::Sqlite(path) = &input.source else {
            anyhow::bail!("a claimed OpenCode database source must be SQLite");
        };
        validate_input(input)?;
        if cancel() {
            anyhow::bail!("OpenCode database read was cancelled");
        }
        let database_identity =
            database_identity_at_path(path).context("OpenCode database identity is unavailable")?;
        let conn = open_database(path)?;
        conn.execute_batch("BEGIN")?;
        validate_database_schema(&conn)?;
        let source_format = database_source_format(&conn, &input.session_id, input.source_format)?;
        let actual = db_session_fingerprint_cancellable_with_identity(
            &conn,
            &input.session_id,
            &database_identity,
            cancel,
        )
        .map(|(latest, rows)| provider_db_fingerprint(latest, rows));
        if cancel() {
            anyhow::bail!("OpenCode database read was cancelled");
        }
        if actual.as_deref() != Some(claimed_fingerprint) {
            return Ok(VisitOutcome::SourceChanged(
                SourceChangedReason::FingerprintMismatch,
            ));
        }
        let mut summary = visit_database_connection(
            &conn,
            &input.session_id,
            source_format,
            cancel,
            false,
            sink,
        )?;
        if sink.tool_results_requested()
            && !visit_native_tool_results(
                &conn,
                &input.session_id,
                input.fork_parent_session_id.is_none(),
                cancel,
                sink,
            )?
        {
            sink.tool_result_gap();
        }
        if input.fork_parent_session_id.is_some() {
            summary
                .coverage_gaps
                .push(PartialReason::AttributionIncomplete);
        }
        if cancel() {
            anyhow::bail!("OpenCode database read was cancelled");
        }
        if verify_database_identity(&conn, &database_identity).is_none() {
            return Ok(VisitOutcome::SourceChanged(
                SourceChangedReason::FingerprintMismatch,
            ));
        }
        conn.execute_batch("COMMIT")?;
        sink.finish(summary);
        Ok(VisitOutcome::AcceptedFull)
    }
}

#[cfg(test)]
mod claimed_database_tests {
    use super::*;
    use crate::analysis::interface::SessionCollector;
    use crate::analysis::{SessionInput, SourceFormat, VisitOutcome};
    use crate::discovery::source_version::provider_db_fingerprint;
    use rusqlite::params;
    use tempfile::tempdir;

    fn database_input(path: &Path) -> SessionInput {
        let connection = Connection::open(path).unwrap();
        connection
            .execute_batch(
                "CREATE TABLE session (id TEXT PRIMARY KEY, time_created INTEGER);
                 CREATE TABLE message (
                     id TEXT PRIMARY KEY, session_id TEXT, data TEXT,
                     time_created INTEGER, time_updated INTEGER
                 );
                 CREATE TABLE part (message_id TEXT, session_id TEXT, data TEXT);
                 CREATE TABLE event_sequence (aggregate_id TEXT, seq INTEGER, owner_id TEXT);
                 CREATE TABLE event (
                     id TEXT, aggregate_id TEXT, seq INTEGER, type TEXT, data TEXT
                 );
                 INSERT INTO session (id, time_created) VALUES ('session', 1);
                 INSERT INTO event_sequence (aggregate_id, seq) VALUES ('session', 0);",
            )
            .unwrap();
        SessionInput {
            agent: "opencode".to_owned(),
            session_id: "session".to_owned(),
            source: RawSource::Sqlite(path.to_owned()),
            source_format: SourceFormat::OpenCodeSqliteV1,
            fork_parent_session_id: None,
        }
    }

    fn fingerprint(input: &SessionInput) -> String {
        let RawSource::Sqlite(path) = &input.source else {
            unreachable!();
        };
        let connection = open_database(path).unwrap();
        let identity = database_identity_at_path(path).unwrap();
        let (latest, rows) = db_session_fingerprint_cancellable_with_identity(
            &connection,
            &input.session_id,
            &identity,
            &|| false,
        )
        .unwrap();
        provider_db_fingerprint(latest, rows)
    }

    #[test]
    fn claimed_database_accepts_appends_only_with_the_matching_prefix_fingerprint() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        let input = database_input(&path);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO event (id, aggregate_id, seq, type, data)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params!["event-0", "session", 0, "session.created.1", "{}"],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE event_sequence SET seq = 0 WHERE aggregate_id = 'session'",
                [],
            )
            .unwrap();
        drop(connection);
        let previous_prefix = fingerprint(&input);

        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO event (id, aggregate_id, seq, type, data)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params!["event-1", "session", 1, "session.updated.1", "{}"],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE event_sequence SET seq = 1 WHERE aggregate_id = 'session'",
                [],
            )
            .unwrap();
        drop(connection);

        let mut stale_collector = SessionCollector::new(&input.agent, &input.session_id);
        let stale_outcome = OpenCodeSessionReader
            .visit_db_claimed(&input, &previous_prefix, &|| false, &mut stale_collector)
            .unwrap();
        assert_eq!(
            stale_outcome,
            VisitOutcome::SourceChanged(SourceChangedReason::FingerprintMismatch)
        );

        let current_prefix = fingerprint(&input);

        let mut collector = SessionCollector::new(&input.agent, &input.session_id);
        let outcome = OpenCodeSessionReader
            .visit_db_claimed(&input, &current_prefix, &|| false, &mut collector)
            .unwrap();

        assert_eq!(outcome, VisitOutcome::AcceptedFull);
    }

    #[test]
    fn claimed_database_rejects_projection_edits_even_with_journal_schema() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        let input = database_input(&path);
        let claimed = fingerprint(&input);
        let connection = Connection::open(&path).unwrap();
        connection
            .execute(
                "INSERT INTO event (id, aggregate_id, seq, type, data)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params!["event-0", "session", 0, "session.created.1", "{}"],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO message (id, session_id, data) VALUES ('message', 'session', '{}')",
                [],
            )
            .unwrap();
        drop(connection);

        let mut collector = SessionCollector::new(&input.agent, &input.session_id);
        let outcome = OpenCodeSessionReader
            .visit_db_claimed(&input, &claimed, &|| false, &mut collector)
            .unwrap();

        assert_eq!(
            outcome,
            VisitOutcome::SourceChanged(SourceChangedReason::FingerprintMismatch)
        );
    }

    #[test]
    fn uncharacterized_sqlite_keeps_the_legacy_v1_route() {
        let directory = tempdir().unwrap();
        let mut input = database_input(&directory.path().join("opencode.db"));
        input.source_format = SourceFormat::Uncharacterized;
        let mut collector = SessionCollector::new(&input.agent, &input.session_id);
        assert_eq!(
            OpenCodeSessionReader.visit(&input, &mut collector).unwrap(),
            VisitOutcome::Unvalidated
        );
        let mut collector = SessionCollector::new(&input.agent, &input.session_id);
        assert_eq!(
            OpenCodeSessionReader
                .visit_db_claimed(&input, &fingerprint(&input), &|| false, &mut collector)
                .unwrap(),
            VisitOutcome::AcceptedFull
        );
    }

    #[test]
    fn uncharacterized_sqlite_does_not_fall_back_past_a_v2_marker() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        let mut input = database_input(&path);
        Connection::open(&path)
            .unwrap()
            .execute_batch("CREATE TABLE session_v2 (id TEXT PRIMARY KEY);")
            .unwrap();
        input.source_format = SourceFormat::Uncharacterized;
        let mut collector = SessionCollector::new(&input.agent, &input.session_id);
        assert!(OpenCodeSessionReader.visit(&input, &mut collector).is_err());
    }

    #[test]
    fn cancellation_before_or_during_fingerprinting_is_not_a_source_change() {
        use std::cell::Cell;

        let directory = tempdir().unwrap();
        let input = database_input(&directory.path().join("opencode.db"));
        let claimed = fingerprint(&input);
        for checks_before_cancel in [0, 1] {
            let checks = Cell::new(0);
            let cancel = || {
                let check = checks.get();
                checks.set(check + 1);
                check >= checks_before_cancel
            };
            let mut collector = SessionCollector::new(&input.agent, &input.session_id);
            let error = OpenCodeSessionReader
                .visit_db_claimed(&input, &claimed, &cancel, &mut collector)
                .unwrap_err();
            assert!(error.to_string().contains("cancelled"));
        }
    }

    struct HookSink<F: FnMut()> {
        on_record: F,
        finished: bool,
    }

    impl<F: FnMut()> RecordSink for HookSink<F> {
        fn record(&mut self, _: NormalizedRecord) {
            (self.on_record)();
        }

        fn finish(&mut self, _: SessionSummary) {
            self.finished = true;
        }
    }

    #[test]
    fn cancellation_after_reading_is_not_a_source_change() {
        use std::cell::Cell;

        let directory = tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        let input = database_input(&path);
        Connection::open(&path).unwrap().execute_batch(
            "INSERT INTO message (id, session_id, data) VALUES ('message','session','{\"role\":\"user\"}');"
        ).unwrap();
        let claimed = fingerprint(&input);
        let cancelled = Cell::new(false);
        let mut sink = HookSink {
            on_record: || cancelled.set(true),
            finished: false,
        };
        let error = OpenCodeSessionReader
            .visit_db_claimed(&input, &claimed, &|| cancelled.get(), &mut sink)
            .unwrap_err();
        assert!(error.to_string().contains("cancelled"));
        assert!(!sink.finished);
    }

    #[test]
    fn claimed_read_keeps_one_wal_snapshot_while_the_writer_changes_rows() {
        use std::cell::Cell;

        let directory = tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        let input = database_input(&path);
        let writer = Connection::open(&path).unwrap();
        writer.execute_batch(
            "PRAGMA journal_mode=WAL;
             INSERT INTO message (id, session_id, data) VALUES ('message','session','{\"role\":\"user\"}');"
        ).unwrap();
        let claimed = fingerprint(&input);
        let written = Cell::new(false);
        let mut sink = HookSink {
            on_record: || {
                if !written.replace(true) {
                    writer
                        .execute("UPDATE message SET data = '{}'", [])
                        .unwrap();
                }
            },
            finished: false,
        };
        assert_eq!(
            OpenCodeSessionReader
                .visit_db_claimed(&input, &claimed, &|| false, &mut sink)
                .unwrap(),
            VisitOutcome::AcceptedFull
        );
        assert!(written.get());
        assert!(sink.finished);
        assert_ne!(fingerprint(&input), claimed);
    }

    #[test]
    #[cfg(unix)]
    fn claimed_read_rejects_a_replaced_database_path() {
        let directory = tempdir().unwrap();
        let path = directory.path().join("opencode.db");
        let input = database_input(&path);
        Connection::open(&path).unwrap().execute_batch(
            "INSERT INTO message (id, session_id, data) VALUES ('message','session','{\"role\":\"user\"}');"
        ).unwrap();
        let claimed = fingerprint(&input);
        let mut replaced = false;
        let mut sink = HookSink {
            on_record: || {
                if !replaced {
                    std::fs::rename(&path, directory.path().join("previous.db")).unwrap();
                    database_input(&path);
                    replaced = true;
                }
            },
            finished: false,
        };
        assert_eq!(
            OpenCodeSessionReader
                .visit_db_claimed(&input, &claimed, &|| false, &mut sink)
                .unwrap(),
            VisitOutcome::SourceChanged(SourceChangedReason::FingerprintMismatch)
        );
        assert!(!sink.finished);
    }
}

impl OpenCodeSessionReader {
    fn visit_reader(
        &self,
        reader: impl BufRead,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<SessionSummary> {
        let mut reader = BoundedJsonlReader::new(reader);
        let mut state = OpenCodeStreamState::default();
        while let Some(record) = reader.next_record(cancel) {
            match record {
                FramedRecord::Skipped(skip) => match skip {
                    RecordSkip::Oversized { .. } | RecordSkip::IncompleteTail { .. } => {
                        state.flush(sink);
                        sink.record(NormalizedRecord::Unusable(skip.partial_reason()));
                    }
                    RecordSkip::ReadFailed { index, kind } => {
                        anyhow::bail!("OpenCode record {index} read failed: {kind:?}");
                    }
                    RecordSkip::Cancelled { index } => {
                        anyhow::bail!("OpenCode record {index} read was cancelled");
                    }
                },
                FramedRecord::Complete { bytes, .. } => {
                    let Ok(value) = serde_json::from_slice::<Value>(bytes) else {
                        state.flush(sink);
                        sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
                        continue;
                    };
                    state.observe_export(value, bytes.len(), sink);
                }
            }
        }
        state.flush(sink);
        Ok(state.finish())
    }

    fn visit_database(
        &self,
        path: &Path,
        session_id: &str,
        source_format: crate::analysis::SourceFormat,
        cancel: &dyn Fn() -> bool,
        sink: &mut dyn RecordSink,
    ) -> anyhow::Result<SessionSummary> {
        let conn = open_database(path)?;
        conn.execute_batch("BEGIN")?;
        validate_database_schema(&conn)?;
        let source_format = database_source_format(&conn, session_id, source_format)?;
        let summary =
            visit_database_connection(&conn, session_id, source_format, cancel, true, sink)?;
        conn.execute_batch("COMMIT")?;
        Ok(summary)
    }
}

fn open_database(path: &Path) -> anyhow::Result<Connection> {
    Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .with_context(|| format!("opening OpenCode database {}", path.display()))
}

fn visit_native_tool_results(
    connection: &Connection,
    session_id: &str,
    main_session: bool,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<bool> {
    let Some(page) = journal::read(
        connection,
        session_id,
        None,
        journal::ReadMode::Tail,
        cancel,
    )?
    else {
        return Ok(false);
    };
    for mut result in page.results {
        if !main_session {
            result.completeness = crate::analysis::ToolResultCompleteness::UnsafeOwnership;
            if let Some(context) = &mut result.context {
                context.main_session = false;
            }
        }
        sink.record(NormalizedRecord::ToolResult(Box::new(result)));
    }
    Ok(page.complete)
}

fn validate_input(input: &SessionInput) -> anyhow::Result<()> {
    use crate::analysis::SourceFormat;

    match (input.source_format, &input.source) {
        (SourceFormat::OpenCodeSqliteV1 | SourceFormat::Uncharacterized, RawSource::Sqlite(_))
        | (SourceFormat::OpenCodeJsonl, RawSource::File(_) | RawSource::Jsonl(_))
        | (SourceFormat::Uncharacterized, RawSource::File(_) | RawSource::Jsonl(_)) => Ok(()),
        (format, _) => anyhow::bail!("OpenCode source format {format:?} does not match its source"),
    }
}

fn database_source_format(
    connection: &Connection,
    session_id: &str,
    source_format: crate::analysis::SourceFormat,
) -> anyhow::Result<crate::analysis::SourceFormat> {
    use crate::analysis::SourceFormat;

    let format = if source_format == SourceFormat::Uncharacterized {
        db_session_source_format_connection(connection, session_id)
            .context("OpenCode SQLite source format is unavailable")?
    } else {
        source_format
    };
    anyhow::ensure!(
        format == SourceFormat::OpenCodeSqliteV1,
        "OpenCode V1 reader cannot read source format {format:?}"
    );
    Ok(format)
}

fn validate_database_schema(connection: &Connection) -> anyhow::Result<()> {
    for (table, columns) in [
        ("session", &["id"] as &[_]),
        ("message", &["id", "session_id", "data"] as &[_]),
        ("part", &["message_id", "data"] as &[_]),
    ] {
        let found = table_columns(connection, table)?;
        if !columns.iter().all(|column| found.contains(*column)) {
            anyhow::bail!("OpenCode SQLite source has an unsupported {table} schema");
        }
    }
    Ok(())
}

fn table_columns(connection: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut statement = connection.prepare(&format!("PRAGMA table_info({table})"))?;
    statement
        .query_map([], |row| row.get::<_, String>(1))?
        .collect()
}

fn column_or_null(columns: &HashSet<String>, table: &str, column: &str) -> String {
    if columns.contains(column) {
        format!("{table}.{column}")
    } else {
        "NULL".to_owned()
    }
}

fn ordering_expression(columns: &HashSet<String>, table: &str) -> String {
    let created = column_or_null(columns, table, "time_created");
    let updated = column_or_null(columns, table, "time_updated");
    let tie_breaker = if columns.contains("id") {
        format!("{table}.id")
    } else {
        format!("{table}.rowid")
    };
    format!("COALESCE({created}, {updated}, 0), {tie_breaker}")
}

fn part_ordering_expression(columns: &HashSet<String>) -> String {
    if columns.contains("id") {
        "part.id".to_owned()
    } else {
        ordering_expression(columns, "part")
    }
}

fn query_root_timestamp(
    connection: &Connection,
    root_session_id: &str,
    session_columns: &HashSet<String>,
) -> anyhow::Result<Option<i64>> {
    let created = column_or_null(session_columns, "session", "time_created");
    let updated = column_or_null(session_columns, "session", "time_updated");
    let timestamp = connection.query_row(
        &format!("SELECT COALESCE({created}, {updated}) FROM session WHERE id = ?1"),
        [root_session_id],
        |row| row.get::<_, Option<i64>>(0),
    );
    match timestamp {
        Ok(timestamp) => Ok(timestamp.and_then(parse_db_ts)),
        Err(rusqlite::Error::QueryReturnedNoRows) => {
            anyhow::bail!("OpenCode SQLite source has no session {root_session_id}")
        }
        Err(error) => Err(error.into()),
    }
}

fn visit_database_connection(
    conn: &Connection,
    root_session_id: &str,
    source_format: crate::analysis::SourceFormat,
    cancel: &dyn Fn() -> bool,
    snapshot_requests: bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<SessionSummary> {
    let session_columns = table_columns(conn, "session")?;
    let message_columns = table_columns(conn, "message")?;
    let part_columns = table_columns(conn, "part")?;
    let root_created = query_root_timestamp(conn, root_session_id, &session_columns)?;
    let mut state = OpenCodeStreamState {
        root_session_id: Some(root_session_id.to_owned()),
        root_created,
        ordering_incomplete: root_created.is_none(),
        ..Default::default()
    };
    let has_parent_id = db_session_has_parent_id(conn);
    let standalone_root = has_parent_id
        && conn.query_row(
            "SELECT parent_id IS NULL FROM session WHERE id = ?1",
            [root_session_id],
            |row| row.get::<_, bool>(0),
        )?;
    let cluster = if has_parent_id {
        "WITH RECURSIVE cluster(id) AS (
             SELECT id FROM session WHERE id = ?1
             UNION
             SELECT session.id FROM session JOIN cluster ON session.parent_id = cluster.id
         )"
    } else {
        "WITH cluster(id) AS (SELECT id FROM session WHERE id = ?1)"
    };
    state.descendant_sessions = query_db_descendant_sessions(conn, cluster, root_session_id)?;
    let message_created = column_or_null(&message_columns, "message", "time_created");
    let message_updated = column_or_null(&message_columns, "message", "time_updated");
    let message_order = ordering_expression(&message_columns, "message");
    let mut messages = conn.prepare(&format!(
        "{cluster}
         SELECT message.id, {message_created}, {message_updated},
                CASE WHEN length(CAST(message.data AS BLOB)) <= ?2 THEN message.data END,
                length(CAST(message.data AS BLOB)),
                message.session_id
          FROM message JOIN cluster ON message.session_id = cluster.id
          ORDER BY {message_order}, message.session_id, message.id"
    ))?;
    let mut parts = prepare_db_parts(conn, &part_columns)?;
    let mut rows = messages.query(params![root_session_id, MAX_RECORD_BYTES as i64])?;
    while let Some(row) = rows.next()? {
        if cancel() {
            anyhow::bail!("OpenCode database read was cancelled");
        }
        let message_id: String = row.get(0)?;
        let created: Option<i64> = row.get(1).ok();
        let updated: Option<i64> = row.get(2).ok();
        let data: Option<String> = row.get(3).ok().flatten();
        let data_len = row.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as usize;
        let session_id: String = row.get(5)?;
        let fallback_ts = created.or(updated).and_then(parse_db_ts);

        if data_len > MAX_RECORD_BYTES {
            sink.record(NormalizedRecord::Unusable(PartialReason::Oversized));
            drain_message_parts(&mut parts, &message_id, cancel, sink)?;
            continue;
        }
        let Some(data) = data else {
            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
            drain_message_parts(&mut parts, &message_id, cancel, sink)?;
            continue;
        };
        let Ok(value) = serde_json::from_str::<Value>(&data) else {
            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
            drain_message_parts(&mut parts, &message_id, cancel, sink)?;
            continue;
        };
        let Some(mut event) = message_event(&value, fallback_ts) else {
            report_invalid_message(&value, sink);
            drain_message_parts(&mut parts, &message_id, cancel, sink)?;
            continue;
        };
        event.uuid = Some(message_id.clone());
        state.observe_order(
            &message_id,
            &session_id,
            created.and_then(parse_db_ts),
            &event,
        );
        state.apply_session(&mut event, &session_id, session_id != root_session_id, sink);
        state.observe_provider_hint(&value, &event);
        state.observe_model(&event);
        let mut pending = PendingMessage {
            id: message_id,
            build_user: scope::is_build_user(&value),
            event,
            content: Vec::new(),
            part_bytes: 0,
            parts_oversized: false,
            tasks: Vec::new(),
            task_incomplete: false,
            sqlite_v2: true,
        };
        let (text_complete, user_content_complete) =
            visit_db_parts(&mut parts, &mut pending, cancel, sink)?;
        if standalone_root
            && session_id == root_session_id
            && root_session_id.len() <= EVIDENCE_STRING_CAP
            && pending.id.len() <= EVIDENCE_STRING_CAP
            && pending.event.role == Role::User
            && text_complete
            && !pending.content.is_empty()
            && pending.content.iter().all(|part| {
                part.kind == ContentKind::UserText
                    && part.authority == ContentAuthority::User
                    && !part.truncated
            })
        {
            for part in &mut pending.content {
                part.metadata.user_text_history =
                    Some(crate::analysis::jev_evidence::UserTextHistoryProof {
                        source_format: crate::analysis::SourceFormat::OpenCodeSqliteV1,
                        session_id: root_session_id.to_owned(),
                        message_id: pending.id.clone(),
                        revision: 1,
                    });
            }
        }
        if snapshot_requests {
            let created_ms = created.and_then(parse_db_ts);
            let unchanged_time = updated.is_none_or(|updated| Some(updated) == created);
            let user_message = source_format == crate::analysis::SourceFormat::OpenCodeSqliteV1
                && standalone_root
                && session_id == root_session_id
                && created_ms.is_some()
                && unchanged_time
                && pending.event.role == Role::User
                && user_content_complete
                && pending
                    .content
                    .iter()
                    .any(|part| part.authority == ContentAuthority::User)
                && pending
                    .content
                    .iter()
                    .all(|part| part.kind == ContentKind::UserText && !part.truncated);
            if user_message {
                let parts = pending
                    .content
                    .iter()
                    .filter(|part| part.authority == ContentAuthority::User)
                    .enumerate()
                    .map(|(index, part)| {
                        Some(UserMessagePart {
                            item_index: u32::try_from(index).ok()?,
                            native_part_id: None,
                            text: part.text.clone(),
                        })
                    })
                    .collect::<Option<Vec<_>>>();
                if let (Some(created_at_ms), Some(parts)) = (created_ms, parts) {
                    let request = UserMessage {
                        source_format,
                        session_id: root_session_id.to_owned(),
                        message_id: pending.id.clone(),
                        position: UserMessagePosition::OpenCodeSqlite { created_at_ms },
                        origin: UserMessageOrigin::OpenCodeUserText,
                        scope: UserMessageScope::MainSession,
                        change: UserMessageChange::Present,
                        completeness: UserMessageCompleteness::Complete,
                        parts,
                        proof_revision: 1,
                    };
                    if request.is_bounded() {
                        sink.user_message(request);
                    } else {
                        sink.tool_result_gap();
                    }
                } else {
                    sink.tool_result_gap();
                }
            } else if standalone_root
                && session_id == root_session_id
                && pending.event.role == Role::User
                && (updated.is_some_and(|updated| Some(updated) != created)
                    || pending.content.iter().any(|part| {
                        part.kind == ContentKind::UserText
                            && part.authority == ContentAuthority::Unknown
                    })
                    || text_complete
                        && pending.content.iter().any(|part| {
                            part.kind == ContentKind::UserText
                                && part.authority == ContentAuthority::User
                                && part.metadata.user_text_history.is_some()
                        }))
            {
                sink.tool_result_gap();
            }
        }
        state.pending = Some(pending);
        state.flush(sink);
    }
    Ok(state.finish())
}

/// Loads ancestry and fork titles without a join for each message.
fn query_db_descendant_sessions(
    conn: &Connection,
    cluster: &str,
    root_session_id: &str,
) -> rusqlite::Result<HashMap<String, DescendantSessionMeta>> {
    if !db_session_has_parent_id(conn) {
        return Ok(HashMap::new());
    }
    let columns = table_columns(conn, "session")?;
    let title = column_or_null(&columns, "session", "title");
    let mut statement = conn.prepare(&format!(
        "{cluster}
         SELECT session.id, session.parent_id, {title}
          FROM session JOIN cluster ON session.id = cluster.id
          WHERE session.id != ?1"
    ))?;
    let mut rows = statement.query(params![root_session_id])?;
    let mut out = HashMap::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let parent_id: Option<String> = row.get(1)?;
        let title: Option<String> = row.get(2).ok();
        out.insert(
            id,
            DescendantSessionMeta {
                parent_id,
                looks_like_fork: title
                    .as_deref()
                    .is_some_and(|title| opencode_fork_parent_title(title).is_some()),
            },
        );
    }
    Ok(out)
}

fn prepare_db_parts<'a>(
    conn: &'a Connection,
    columns: &HashSet<String>,
) -> rusqlite::Result<Statement<'a>> {
    let id = if columns.contains("id") {
        "part.id".to_owned()
    } else {
        "part.rowid".to_owned()
    };
    let created = column_or_null(columns, "part", "time_created");
    let updated = column_or_null(columns, "part", "time_updated");
    let order = part_ordering_expression(columns);
    conn.prepare(&format!(
        "SELECT {id}, {created}, {updated},
                CASE
                    WHEN length(CAST(data AS BLOB)) <= ?2
                     AND SUM(length(CAST(data AS BLOB))) OVER (
                             ORDER BY {order}
                             ROWS UNBOUNDED PRECEDING
                         ) <= ?2
                    THEN data
                END,
                length(CAST(data AS BLOB)),
                SUM(length(CAST(data AS BLOB))) OVER (
                     ORDER BY {order}
                     ROWS UNBOUNDED PRECEDING
                 )
            FROM part
           WHERE message_id = ?1
           ORDER BY {order}"
    ))
}

fn visit_db_parts(
    statement: &mut Statement<'_>,
    pending: &mut PendingMessage,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<(bool, bool)> {
    let mut text_complete = true;
    let mut user_content_complete = true;
    let mut rows = statement.query(params![pending.id, MAX_RECORD_BYTES as i64])?;
    while let Some(row) = rows.next()? {
        if cancel() {
            anyhow::bail!("OpenCode database read was cancelled");
        }
        let created: Option<i64> = row.get(1).ok();
        let updated: Option<i64> = row.get(2).ok();
        let data: Option<String> = row.get(3).ok().flatten();
        let data_len = row.get::<_, Option<i64>>(4)?.unwrap_or(0).max(0) as usize;
        pending.part_bytes = row.get::<_, Option<i64>>(5)?.unwrap_or(0).max(0) as usize;
        if data_len > MAX_RECORD_BYTES || pending.part_bytes > MAX_MESSAGE_PART_BYTES {
            text_complete = false;
            user_content_complete = false;
            if !pending.parts_oversized {
                sink.record(NormalizedRecord::Unusable(PartialReason::Oversized));
                pending.parts_oversized = true;
            }
            continue;
        }
        let Some(data) = data else {
            text_complete = false;
            user_content_complete = false;
            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
            continue;
        };
        let Ok(mut value) = serde_json::from_str::<Value>(&data) else {
            text_complete = false;
            user_content_complete = false;
            sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
            continue;
        };
        if let Some(object) = value.as_object_mut() {
            let id = row
                .get::<_, String>(0)
                .ok()
                .or_else(|| row.get::<_, i64>(0).ok().map(|id| id.to_string()));
            if let Some(id) = id {
                object.insert("id".into(), Value::String(id));
            }
        }
        let content_start = pending.content.len();
        let complete = value.get("type").and_then(Value::as_str) == Some("text")
            && value
                .get("messageID")
                .is_none_or(|id| id.as_str() == Some(&pending.id))
            && value
                .get("sessionID")
                .is_none_or(|id| id.as_str() == pending.event.thread_id.as_deref())
            && value
                .get("text")
                .and_then(Value::as_str)
                .is_some_and(|text| !text.is_empty())
            && value
                .get("ignored")
                .is_none_or(|value| value == &Value::Bool(false));
        user_content_complete &= complete;
        text_complete &= complete && value.get("synthetic").is_none_or(|value| value == false);
        apply_part(
            &value,
            created.or(updated).and_then(parse_db_ts),
            pending,
            sink,
        );
        bind_sqlite_content(&value, pending, content_start);
        for content in &mut pending.content[content_start..] {
            for answer in &mut content.metadata.user_answers {
                answer.source.source_format = crate::analysis::SourceFormat::OpenCodeSqliteV1;
            }
            for plan in &mut content.metadata.plan_references {
                plan.source.source_format = crate::analysis::SourceFormat::OpenCodeSqliteV1;
            }
        }
    }
    Ok((text_complete, user_content_complete))
}

fn bind_sqlite_content(value: &Value, pending: &mut PendingMessage, start: usize) {
    use crate::analysis::jev::JevInputField;
    use crate::analysis::jev_evidence::{
        JevNativeFieldContainer, JevNativeFieldRange, JevOperationState, native_text_matches,
    };
    if value
        .get("messageID")
        .is_some_and(|id| id.as_str() != Some(&pending.id))
        || value
            .get("sessionID")
            .is_some_and(|id| id.as_str() != pending.event.thread_id.as_deref())
    {
        return;
    }
    for part in &mut pending.content[start..] {
        if part.truncated {
            continue;
        }
        if part.kind == ContentKind::ToolInput && pending.event.role == Role::Assistant {
            for range in &mut part.metadata.bindings {
                range.native_record_id = Some(pending.id.clone());
            }
        }
        let (field, pointer) = match part.kind {
            ContentKind::UserText
                if pending.event.role == Role::User
                    && part.authority == ContentAuthority::User
                    && value.get("synthetic").is_none_or(|flag| flag == false)
                    && value.get("ignored").is_none_or(|flag| flag == false) =>
            {
                (JevInputField::UserMessage, "/text")
            }
            ContentKind::ToolResult
                if pending.event.role == Role::Assistant
                    && value["type"] == "tool"
                    && value["callID"].as_str() == part.tool_call_id.as_deref()
                    && value["callID"].as_str().is_some_and(|id| !id.is_empty())
                    && value["tool"].as_str() == part.tool_name.as_deref()
                    && value
                        .pointer("/state/metadata/truncated")
                        .is_none_or(|flag| flag == false)
                    && value
                        .pointer("/state/metadata/interrupted")
                        .is_none_or(|flag| flag == false)
                    && value.pointer("/state/time/compacted").is_none() =>
            {
                let (state, pointer) = match value.pointer("/state/status").and_then(Value::as_str)
                {
                    Some("completed") => (JevOperationState::Completed, "/state/output"),
                    Some("error") => (JevOperationState::Error, "/state/error"),
                    _ => continue,
                };
                let field = crate::analysis::jev_evidence::tool_output_field(
                    part.tool_name.as_deref().expect("validated tool name"),
                );
                part.metadata.state = state;
                (field, pointer)
            }
            _ => continue,
        };
        let Some(text) = value.pointer(pointer).and_then(Value::as_str) else {
            continue;
        };
        let range = JevNativeFieldRange {
            native_record_id: Some(pending.id.clone()),
            field,
            container: JevNativeFieldContainer::Part,
            pointer: pointer.into(),
            start: 0,
            end: text.len(),
        };
        if native_text_matches(&range, text, &part.text) && !part.metadata.bindings.contains(&range)
        {
            part.metadata.bindings.push(range);
        }
    }
}

fn drain_message_parts(
    statement: &mut Statement<'_>,
    message_id: &str,
    cancel: &dyn Fn() -> bool,
    sink: &mut dyn RecordSink,
) -> anyhow::Result<()> {
    let mut pending = PendingMessage {
        id: message_id.to_owned(),
        build_user: false,
        event: NormalizedEvent::new(Role::Assistant),
        content: Vec::new(),
        part_bytes: 0,
        parts_oversized: false,
        tasks: Vec::new(),
        task_incomplete: false,
        sqlite_v2: true,
    };
    visit_db_parts(statement, &mut pending, cancel, sink).map(|_| ())
}

/// Stores ancestry separately from proof of delegation.
#[derive(Default)]
struct DescendantSessionMeta {
    parent_id: Option<String>,
    looks_like_fork: bool,
}

struct NativeTask {
    child_id: String,
    child_model: String,
    parent_id: String,
    parent_model: String,
    ts_ms: Option<i64>,
}

#[derive(Default)]
struct OpenCodeStreamState {
    pending: Option<PendingMessage>,
    model: Option<String>,
    provider_hints: Vec<ProviderHint>,
    /// The root session id, known from the export's `session_meta` row.
    /// `None` for a synthetic stream with no session wrapper; every message
    /// then stays main-scope, matching the pre-relationship behavior.
    root_session_id: Option<String>,
    tasks: HashMap<String, NativeTask>,
    /// Stores descendant metadata before its messages arrive.
    descendant_sessions: HashMap<String, DescendantSessionMeta>,
    /// Descendant sessions already reported through `SubagentSpawn`, capped
    /// like [`crate::analysis::threads::ThreadResolver`].
    seen_child_sessions: HashSet<String>,
    /// True once [`MAX_TRACKED_CHILD_SESSIONS`] is reached and a further
    /// descendant session goes unreported.
    children_capped: bool,
    attribution_incomplete: bool,
    root_created: Option<i64>,
    last_root_order: Option<(i64, String)>,
    ordering_incomplete: bool,
}

struct PendingMessage {
    id: String,
    build_user: bool,
    event: NormalizedEvent,
    /// Content captured from this message's `text`, `reasoning`, and `tool`
    /// parts, in part order. Emitted as one `TurnContent` record right after
    /// this message's `MetricsEvent`.
    content: Vec<ContentPart>,
    part_bytes: usize,
    parts_oversized: bool,
    tasks: Vec<NativeTask>,
    task_incomplete: bool,
    sqlite_v2: bool,
}

impl OpenCodeStreamState {
    fn observe_export(&mut self, mut value: Value, bytes: usize, sink: &mut dyn RecordSink) {
        let row_type = value.get("type").and_then(Value::as_str);
        match row_type {
            Some("message") => {
                self.flush(sink);
                let Some(id) = value.get("messageID").and_then(Value::as_str) else {
                    sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
                    return;
                };
                let payload = value.get("payload").unwrap_or(&value);
                let fallback_ts = value.pointer("/time/created").and_then(parse_ts);
                let Some(mut event) = message_event(payload, fallback_ts) else {
                    report_invalid_message(payload, sink);
                    return;
                };
                event.uuid = Some(id.to_owned());
                self.observe_order(
                    id,
                    value.get("sessionID").and_then(Value::as_str).unwrap_or(""),
                    fallback_ts,
                    &event,
                );
                if let Some(session_id) = value.get("sessionID").and_then(Value::as_str) {
                    let session_role = value.get("sessionRole").and_then(Value::as_str);
                    let is_child = session_role == Some("child")
                        || self
                            .root_session_id
                            .as_deref()
                            .is_some_and(|root| root != session_id);
                    self.apply_session(&mut event, session_id, is_child, sink);
                }
                self.observe_provider_hint(payload, &event);
                self.observe_model(&event);
                self.pending = Some(PendingMessage {
                    id: id.to_owned(),
                    build_user: scope::is_build_user(payload),
                    event,
                    content: Vec::new(),
                    part_bytes: 0,
                    parts_oversized: false,
                    tasks: Vec::new(),
                    task_incomplete: false,
                    sqlite_v2: false,
                });
            }
            Some("part") => {
                let Some(pending) = self.pending.as_mut() else {
                    unrecognized("part_without_message", sink);
                    return;
                };
                if value.get("messageID").and_then(Value::as_str) != Some(pending.id.as_str()) {
                    self.flush(sink);
                    unrecognized("noncontiguous_part", sink);
                    return;
                }
                pending.part_bytes = pending.part_bytes.saturating_add(bytes);
                if pending.part_bytes > MAX_MESSAGE_PART_BYTES {
                    if !pending.parts_oversized {
                        sink.record(NormalizedRecord::Unusable(PartialReason::Oversized));
                        pending.parts_oversized = true;
                    }
                    return;
                }
                let part_id = value.get("partID").cloned();
                if let Some(part_id) = part_id
                    && let Some(payload) = value.get_mut("payload").and_then(Value::as_object_mut)
                {
                    payload.insert("id".into(), part_id);
                }
                let payload = value.get("payload").unwrap_or(&value);
                let fallback_ts = value.pointer("/time/created").and_then(parse_ts);
                apply_part(payload, fallback_ts, pending, sink);
            }
            Some("session_meta") => {
                self.flush(sink);
                if self.root_session_id.is_some() {
                    self.ordering_incomplete = true;
                }
                self.root_created = value.pointer("/time/created").and_then(parse_ts);
                self.ordering_incomplete |= self.root_created.is_none();
                if self.root_session_id.is_none() {
                    self.root_session_id = value
                        .pointer("/payload/id")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                }
                self.observe_record_timestamp(&value, sink);
            }
            Some("session_member") => {
                self.flush(sink);
                if let Some(child_id) = value.get("originSessionID").and_then(Value::as_str) {
                    let parent_id = value
                        .get("parentSessionID")
                        .and_then(Value::as_str)
                        .map(str::to_owned);
                    let title = value.pointer("/payload/title").and_then(Value::as_str);
                    self.descendant_sessions.insert(
                        child_id.to_owned(),
                        DescendantSessionMeta {
                            parent_id,
                            looks_like_fork: title
                                .is_some_and(|title| opencode_fork_parent_title(title).is_some()),
                        },
                    );
                }
                self.observe_record_timestamp(&value, sink);
            }
            Some(discriminator) => {
                self.flush(sink);
                unrecognized(discriminator, sink);
            }
            None => {
                self.flush(sink);
                unrecognized("<missing>", sink);
            }
        }
    }

    fn observe_record_timestamp(&self, value: &Value, sink: &mut dyn RecordSink) {
        if let Some(ts_ms) = value
            .pointer("/time/created")
            .and_then(parse_ts)
            .or_else(|| value.pointer("/time/updated").and_then(parse_ts))
        {
            sink.record(NormalizedRecord::Observation(Box::new(
                EvidenceObservation::RecordTimestamp { ts_ms },
            )));
        }
    }

    fn observe_order(
        &mut self,
        id: &str,
        session_id: &str,
        created: Option<i64>,
        event: &NormalizedEvent,
    ) {
        if self.root_session_id.is_none() || session_id.is_empty() || id.is_empty() {
            self.ordering_incomplete = true;
        }
        let Some(created) = created else {
            self.ordering_incomplete = true;
            return;
        };
        self.ordering_incomplete |= event.ts_ms != Some(created);
        if self.root_session_id.as_deref() != Some(session_id) {
            return;
        }
        let order = (created, id.to_owned());
        self.ordering_incomplete |= self
            .last_root_order
            .as_ref()
            .is_some_and(|last| last >= &order)
            || self.root_created.is_some_and(|start| created < start);
        self.last_root_order = Some(order);
    }

    /// Separates descendant scope from native task proof.
    fn apply_session(
        &mut self,
        event: &mut NormalizedEvent,
        session_id: &str,
        is_child: bool,
        sink: &mut dyn RecordSink,
    ) {
        event.thread_id = Some(session_id.to_owned());
        if !is_child {
            return;
        }
        if self
            .descendant_sessions
            .get(session_id)
            .is_some_and(|meta| !meta.looks_like_fork)
        {
            event.source = EventSource::Subagent;
        }
        let proved = self.tasks.get(session_id).is_some_and(|task| {
            self.descendant_sessions
                .get(session_id)
                .is_some_and(|meta| {
                    !meta.looks_like_fork
                        && meta.parent_id.as_deref() == Some(task.parent_id.as_str())
                })
                && (event.role != Role::Assistant
                    || event.model.as_deref() == Some(task.child_model.as_str()))
        });
        if !proved {
            self.attribution_incomplete = true;
            return;
        }
        if event.role == Role::Assistant {
            self.spawn_child(session_id, sink);
        }
    }

    /// Emits one spawn when the first assistant message confirms the task model.
    fn spawn_child(&mut self, session_id: &str, sink: &mut dyn RecordSink) {
        if self.seen_child_sessions.contains(session_id) {
            return;
        }
        if self.seen_child_sessions.len() >= MAX_TRACKED_CHILD_SESSIONS {
            self.children_capped = true;
            return;
        }
        self.seen_child_sessions.insert(session_id.to_owned());
        let task = &self.tasks[session_id];
        sink.record(NormalizedRecord::Observation(Box::new(
            EvidenceObservation::SubagentSpawn {
                ts_ms: task.ts_ms,
                parent_model: Some(task.parent_model.clone()),
                parent_call_id: None,
                child_model: Some(task.child_model.clone()),
                provenance: RelationProvenance::TaskToolUse,
                config_binding: None,
            },
        )));
    }

    fn observe_model(&mut self, event: &NormalizedEvent) {
        if self.model.is_none() {
            self.model = event.model.clone();
        }
    }

    fn observe_provider_hint(&mut self, value: &Value, event: &NormalizedEvent) {
        if event.role != Role::Assistant {
            return;
        }
        if let Some(provider) = value.get("providerID").and_then(Value::as_str) {
            push_provider_hint(&mut self.provider_hints, provider, event.model.as_deref());
        }
    }

    fn flush(&mut self, sink: &mut dyn RecordSink) {
        if let Some(pending) = self.pending.take() {
            self.attribution_incomplete |= pending.task_incomplete;
            for task in pending.tasks {
                if self.tasks.len() >= MAX_TRACKED_CHILD_SESSIONS {
                    self.children_capped = true;
                    break;
                }
                self.tasks.insert(task.child_id.clone(), task);
            }
            sink.record(NormalizedRecord::MetricsEvent(Box::new(pending.event)));
            if !pending.content.is_empty() {
                sink.record(NormalizedRecord::TurnContent(Box::new(TurnContent {
                    parts: pending.content,
                })));
            }
        }
    }

    fn finish(&self) -> SessionSummary {
        let mut coverage_gaps = Vec::new();
        if self.ordering_incomplete
            || self.children_capped
            || self.attribution_incomplete
            || self
                .tasks
                .keys()
                .any(|id| !self.seen_child_sessions.contains(id))
            || self
                .descendant_sessions
                .keys()
                .any(|id| !self.seen_child_sessions.contains(id))
        {
            coverage_gaps.push(PartialReason::AttributionIncomplete);
        }
        SessionSummary {
            accounting: None,
            cache_write_tokens_available: true,
            context_window: None,
            context_window_source: ContextWindowSource::Inferred,
            model: self.model.clone(),
            provider_hints: self.provider_hints.clone(),
            started_at_ms: None,
            coverage_gaps,
            late_tools: Vec::new(),
            initial_context: None,
            skill_descriptions: HashMap::new(),
        }
    }
}

fn message_event(value: &Value, fallback_ts: Option<i64>) -> Option<NormalizedEvent> {
    let object = value.as_object()?;
    let role = role_of(object.get("role").and_then(Value::as_str))?;
    let mut event = NormalizedEvent::new(role);
    event.ts_ms = object
        .get("time")
        .and_then(|time| time.get("created"))
        .and_then(parse_ts)
        .or(fallback_ts);
    event.ts_ms?;
    event.model = string_field(object, &["modelID", "modelId", "model"]);
    event.provider = string_field(object, &["providerID"]);
    event.speed = crate::analysis::pricing::message_speed(value, event.provider.as_deref());
    event.missing_usage = ["input", "output", "cache/read", "cache/write"].map(|key| {
        value
            .pointer(&format!("/tokens/{key}"))
            .and_then(Value::as_u64)
            .is_none()
    });
    // A variant label does not prove a reasoning policy.
    event.thinking_mode = None;
    event.usage = object
        .get("tokens")
        .and_then(Value::as_object)
        .map(opencode_usage)
        .unwrap_or_default();
    Some(event)
}

fn apply_part(
    value: &Value,
    fallback_ts: Option<i64>,
    pending: &mut PendingMessage,
    sink: &mut dyn RecordSink,
) {
    let Some(object) = value.as_object() else {
        sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
        return;
    };
    if pending.event.ts_ms.is_none() {
        pending.event.ts_ms = object
            .get("time")
            .and_then(|time| time.get("created"))
            .and_then(parse_ts)
            .or(fallback_ts);
    }
    let part_type = object.get("type").and_then(Value::as_str).unwrap_or("");
    match part_type {
        "text" => {
            if let Some(text) = object
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                let kind = if pending.event.role == Role::Assistant {
                    ContentKind::AssistantText
                } else {
                    ContentKind::UserText
                };
                let synthetic = object.get("synthetic").and_then(Value::as_bool) == Some(true);
                let authority = if synthetic && pending.event.role == Role::User {
                    ContentAuthority::Unknown
                } else {
                    content_authority(pending.event.role)
                };
                let captured = ContentPart::new(kind, text).with_authority(authority);
                scope::capture_synthetic_plan(object, pending, captured, sink);
            }
        }
        "file" | "snapshot" | "step-start" | "step-finish" | "agent" | "retry" => {}
        "reasoning" => {
            pending.event.has_thinking = true;
            if let Some(text) = object
                .get("text")
                .and_then(Value::as_str)
                .filter(|text| !text.is_empty())
            {
                pending.content.push(
                    ContentPart::new(ContentKind::Thinking, text)
                        .with_authority(ContentAuthority::Assistant),
                );
            }
        }
        "tool" => apply_tool_part(object, pending, sink),
        // A native subtask request does not identify the child session.
        "subtask" => pending.task_incomplete = true,
        "patch" => pending.event.tools.push(ToolCall {
            name: "patch".to_owned(),
            category: ToolCategory::Edit,
            detail: None,
        }),
        "compaction" => {
            pending.event.is_compaction_boundary = true;
            pending.event.compaction_trigger =
                object.get("auto").and_then(Value::as_bool).map(|auto| {
                    if auto {
                        CompactionTrigger::Auto
                    } else {
                        CompactionTrigger::Manual
                    }
                });
        }
        discriminator if !discriminator.is_empty() => unrecognized(discriminator, sink),
        _ => unrecognized("<missing_part_type>", sink),
    }
}

fn content_authority(role: Role) -> ContentAuthority {
    match role {
        Role::User => ContentAuthority::User,
        Role::Assistant => ContentAuthority::Assistant,
        Role::System => ContentAuthority::System,
        Role::Tool => ContentAuthority::Tool,
    }
}

fn apply_tool_part(
    part: &Map<String, Value>,
    pending: &mut PendingMessage,
    sink: &mut dyn RecordSink,
) {
    let name = part
        .get("tool")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty())
        .unwrap_or("tool");
    let state = part.get("state");
    if name == "skill"
        && pending.event.role == Role::Assistant
        && let Some(name) = state.and_then(completed_skill_name)
    {
        sink.record(NormalizedRecord::Observation(Box::new(
            EvidenceObservation::SkillInjection {
                name: name.to_owned(),
                invoked: true,
            },
        )));
    }
    if name == "task" {
        let task = (|| {
            if pending.event.role != Role::Assistant
                || !matches!(state?.get("status")?.as_str()?, "running" | "completed")
            {
                return None;
            }
            let metadata = state?.get("metadata")?.as_object()?;
            let task = NativeTask {
                child_id: string_field(metadata, &["sessionId"])?,
                child_model: string_field(metadata.get("model")?.as_object()?, &["modelID"])?,
                parent_id: pending.event.thread_id.clone()?,
                parent_model: pending.event.model.clone()?,
                ts_ms: state?
                    .pointer("/time/start")
                    .and_then(parse_ts)
                    .or(pending.event.ts_ms),
            };
            if [
                &task.child_id,
                &task.child_model,
                &task.parent_id,
                &task.parent_model,
            ]
            .iter()
            .any(|value| value.len() > EVIDENCE_STRING_CAP)
                || metadata
                    .get("parentSessionId")
                    .is_some_and(|parent| parent.as_str() != Some(task.parent_id.as_str()))
            {
                return None;
            }
            Some(task)
        })();
        if let Some(task) = task {
            pending.tasks.push(task);
        } else {
            pending.task_incomplete = true;
        }
    }
    let input = state.and_then(|state| state.get("input"));
    scope::capture_tool(part, pending, sink);
    pending.event.tools.push(tool_call_from_input(name, input));
    let proof = (pending.sqlite_v2 && name == "skill")
        .then(|| opencode_skill_proof(part, pending))
        .flatten();
    if let Some(text) = input.and_then(compact_json_text) {
        let mut captured = ContentPart::new(ContentKind::ToolInput, text).with_tool_identity(
            Some(name.to_owned()),
            part.get("callID")
                .or_else(|| part.get("callId"))
                .or_else(|| part.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        );
        use crate::analysis::jev_evidence::JevOperationState;
        captured.metadata.state = match state
            .and_then(|state| state.get("status"))
            .and_then(Value::as_str)
        {
            Some("pending") => JevOperationState::Pending,
            Some("running") => JevOperationState::Running,
            Some("completed") => JevOperationState::Completed,
            Some("error") => JevOperationState::Error,
            _ => JevOperationState::Unknown,
        };
        if let Some(proof) = &proof {
            let mut request = proof.clone();
            request.identity = crate::analysis::jev_evidence::JevRecordedSkillIdentityKind::Name;
            request.location = None;
            request.status = crate::analysis::jev_evidence::JevRecordedSkillStatus::Requested;
            request.field = crate::analysis::jev::JevInputField::OtherToolInput;
            request.part_index = proof.part_index - 1;
            request.request_message_id = None;
            request.request_part_index = None;
            request.text_digest = crate::analysis::jev_evidence::skill_text_digest(&captured.text);
            request.ranges.clear();
            captured.metadata.recorded_skill_result = Some(request);
        }
        if !captured.truncated
            && let Some(fields) = captured.normalized_fields.as_ref()
        {
            captured.metadata.bindings = crate::analysis::jev_evidence::native_input_bindings(
                input.expect("captured native input"),
                "/state/input",
                fields,
                crate::analysis::jev_evidence::JevNativeFieldContainer::Part,
            );
        }
        pending.content.push(captured);
    }
    if let Some(output) = state
        .and_then(|state| state.get("output"))
        .and_then(Value::as_str)
    {
        let mut result = ContentPart::new(ContentKind::ToolResult, output).with_tool_identity(
            Some(name.to_owned()),
            part.get("callID")
                .or_else(|| part.get("callId"))
                .or_else(|| part.get("id"))
                .and_then(Value::as_str)
                .map(str::to_owned),
        );
        if let Some(proof) = &proof {
            result.metadata.state = proof.state;
            result.metadata.bindings = proof.ranges.clone();
        }
        result.metadata.recorded_skill_result = proof;
        pending.content.push(result);
    } else if let Some(error) = state
        .and_then(|state| state.get("error"))
        .and_then(Value::as_str)
        .filter(|error| !error.is_empty())
    {
        pending.content.push(
            ContentPart::new(ContentKind::ToolResult, error).with_tool_identity(
                Some(name.to_owned()),
                part.get("callID")
                    .or_else(|| part.get("callId"))
                    .or_else(|| part.get("id"))
                    .and_then(Value::as_str)
                    .map(str::to_owned),
            ),
        );
    }
}

fn opencode_skill_proof(
    part: &Map<String, Value>,
    pending: &PendingMessage,
) -> Option<crate::analysis::jev_evidence::JevRecordedSkillResult> {
    use crate::analysis::SourceFormat;
    use crate::analysis::jev::JevInputField;
    use crate::analysis::jev_evidence::{
        JevNativeFieldContainer, JevNativeFieldRange, JevOperationState,
        JevRecordedSkillIdentityKind, JevRecordedSkillResult, JevRecordedSkillStatus,
        skill_text_digest,
    };
    let state = part.get("state")?;
    let input = state.get("input")?;
    let output = state.get("output")?.as_str()?;
    let metadata = state.get("metadata")?;
    let name = metadata.get("name")?.as_str()?;
    let directory = metadata.get("dir")?.as_str()?;
    let part_id = part.get("id")?.as_str()?;
    let call_id = part.get("callID")?.as_str()?;
    let session_id = pending.event.thread_id.as_deref()?;
    if !pending.sqlite_v2
        || pending.event.role != Role::Assistant
        || part.get("tool").and_then(Value::as_str) != Some("skill")
        || part
            .get("sessionID")
            .is_some_and(|id| id.as_str() != Some(session_id))
        || part
            .get("messageID")
            .is_some_and(|id| id.as_str() != Some(pending.id.as_str()))
        || [session_id, &pending.id, part_id, call_id]
            .iter()
            .any(|value| value.is_empty() || value.len() > EVIDENCE_STRING_CAP)
        || name.len() > EVIDENCE_STRING_CAP
        || directory.len() > 4096 - "/SKILL.md".len()
        || output.len() > crate::analysis::interface::MAX_CONTENT_PART_BYTES
        || serde_json::to_vec(&input).ok()?.len() > 16 * 1024
        || state.get("status")?.as_str()? != "completed"
        || !valid_skill_name(name)
        || input.get("name")?.as_str()? != name
        || directory.is_empty()
        || directory.chars().any(char::is_control)
        || metadata.get("truncated") != Some(&Value::Bool(false))
        || metadata.get("interrupted") != Some(&Value::Bool(false))
        || state.pointer("/time/compacted").is_some()
        || part
            .get("metadata")
            .and_then(|metadata| metadata.get("providerExecuted"))
            .is_some_and(|value| value != &Value::Bool(false))
    {
        return None;
    }
    if !opencode_skill_document(output, name, directory) {
        return None;
    }
    Some(JevRecordedSkillResult {
        identity: JevRecordedSkillIdentityKind::Document,
        name: Some(name.to_owned()),
        location: Some(format!("{}/SKILL.md", directory.trim_end_matches('/'))),
        state: JevOperationState::Completed,
        status: JevRecordedSkillStatus::DocumentSelected,
        source_format: SourceFormat::OpenCodeSqliteV1,
        session_id: Some(session_id.to_owned()),
        message_id: Some(pending.id.clone()),
        part_index: pending.content.len().saturating_add(1).try_into().ok()?,
        call_id: Some(call_id.to_owned()),
        request_message_id: Some(pending.id.clone()),
        request_part_index: Some(pending.content.len().try_into().ok()?),
        field: JevInputField::OtherToolOutput,
        ranges: vec![JevNativeFieldRange {
            native_record_id: Some(pending.id.clone()),
            field: JevInputField::OtherToolOutput,
            container: JevNativeFieldContainer::Part,
            pointer: "/state/output".into(),
            start: 0,
            end: output.len(),
        }],
        text_digest: skill_text_digest(output),
        complete: true,
        truncated: false,
        native_skill: None,
    })
}

fn opencode_skill_document(output: &str, name: &str, directory: &str) -> bool {
    let Some(content) = output
        .strip_prefix(&format!(
            "<skill_content name=\"{name}\">\n# Skill: {name}\n\n"
        ))
        .and_then(|content| content.strip_suffix("\n</skill_files>\n</skill_content>"))
    else {
        return false;
    };
    let Some((body, footer)) = content.split_once("\n\nBase directory for this skill: ") else {
        return false;
    };
    !body.trim().is_empty()
        && footer.starts_with(&format!("{directory}\n"))
        && footer.contains("\n<skill_files>\n")
        && !body.contains("</skill_content>")
        && !["redacted", "truncated"]
            .iter()
            .any(|marker| output.to_ascii_lowercase().contains(marker))
}

fn valid_skill_name(name: &str) -> bool {
    crate::analysis::jev_evidence::skill_name_is_valid(name)
}

fn completed_skill_name(state: &Value) -> Option<&str> {
    if state.get("status")?.as_str()? != "completed"
        || state
            .pointer("/metadata/truncated")
            .is_some_and(|value| value != &Value::Bool(false))
        || state.pointer("/time/compacted").is_some()
    {
        return None;
    }
    let name = state.pointer("/metadata/name")?.as_str()?;
    if name.is_empty()
        || name.len() > EVIDENCE_STRING_CAP
        || name.trim() != name
        || name
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '"' | '<' | '>'))
    {
        return None;
    }
    let output = state.get("output")?.as_str()?;
    let content = output
        .strip_prefix(&format!(
            "<skill_content name=\"{name}\">\n# Skill: {name}\n\n"
        ))?
        .strip_suffix("\n</skill_files>\n</skill_content>")?;
    let (body, footer) = content.split_once("\n\nBase directory for this skill: ")?;
    if body.trim().is_empty()
        || !footer.contains("\n<skill_files>\n")
        || ["redacted", "truncated"]
            .iter()
            .any(|marker| output.to_ascii_lowercase().contains(marker))
    {
        return None;
    }
    Some(name)
}

fn unrecognized(discriminator: &str, sink: &mut dyn RecordSink) {
    let discriminator = discriminator
        .chars()
        .take(EVIDENCE_STRING_CAP)
        .collect::<String>();
    sink.record(NormalizedRecord::Observation(Box::new(
        EvidenceObservation::UnrecognizedType {
            discriminator,
            inert: false,
        },
    )));
    sink.record(NormalizedRecord::Unusable(
        PartialReason::UnrecognizedRecordType,
    ));
}

fn message_discriminator(value: &Value) -> &str {
    value
        .get("role")
        .and_then(Value::as_str)
        .unwrap_or("<missing_message_role>")
}

fn report_invalid_message(value: &Value, sink: &mut dyn RecordSink) {
    if role_of(value.get("role").and_then(Value::as_str)).is_none() {
        unrecognized(message_discriminator(value), sink);
    } else {
        sink.record(NormalizedRecord::Unusable(PartialReason::MalformedRecord));
    }
}

fn role_of(role: Option<&str>) -> Option<Role> {
    match role {
        Some("user") => Some(Role::User),
        Some("assistant") => Some(Role::Assistant),
        Some("system") => Some(Role::System),
        Some("tool" | "toolResult") => Some(Role::Tool),
        _ => None,
    }
}

fn string_field(object: &Map<String, Value>, names: &[&str]) -> Option<String> {
    names.iter().find_map(|name| {
        object
            .get(*name)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|value| !value.is_empty())
            .map(str::to_owned)
    })
}

fn opencode_usage(tokens: &Map<String, Value>) -> Usage {
    let number = |name: &str| tokens.get(name).and_then(Value::as_u64).unwrap_or(0);
    let cache = tokens.get("cache").and_then(Value::as_object);
    let cache_number = |name: &str| {
        cache
            .and_then(|cache| cache.get(name))
            .and_then(Value::as_u64)
            .unwrap_or(0)
    };
    Usage {
        input_tokens: number("input"),
        output_tokens: number("output").saturating_add(number("reasoning")),
        cache_read_tokens: cache_number("read"),
        cache_creation_tokens: cache_number("write"),
        // OpenCode does not report a one-hour cache-write split.
        cache_creation_1h_tokens: 0,
    }
}

fn parse_db_ts(value: i64) -> Option<i64> {
    parse_ts(&Value::from(value))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct CountingSink(u64);

    impl RecordSink for CountingSink {
        fn record(&mut self, record: NormalizedRecord) {
            if matches!(record, NormalizedRecord::MetricsEvent(_)) {
                self.0 += 1;
            }
        }

        fn finish(&mut self, _summary: SessionSummary) {}
    }

    #[test]
    fn assistant_provider_id_is_retained_without_tokens() {
        let mut state = OpenCodeStreamState::default();
        let mut sink = CountingSink(0);
        state.observe_export(
            serde_json::json!({
                "type": "message",
                "messageID": "m1",
                "time": {"created": 1000},
                "payload": {
                    "role": "assistant",
                    "modelID": "copilot-model",
                    "providerID": "github-copilot",
                    "tokens": {"input": 0, "output": 0}
                }
            }),
            128,
            &mut sink,
        );

        assert_eq!(
            state.finish().provider_hints,
            vec![ProviderHint {
                provider: "github-copilot".to_owned(),
                model: Some("copilot-model".to_owned()),
            }]
        );
    }

    #[test]
    fn retained_state_never_exceeds_one_message() {
        let mut state = OpenCodeStreamState::default();
        let mut sink = CountingSink(0);

        for index in 0..10_000 {
            state.observe_export(
                serde_json::json!({
                    "type": "message",
                    "messageID": format!("m{index}"),
                    "time": {"created": index as i64},
                    "payload": {"role": "user"}
                }),
                64,
                &mut sink,
            );
            assert!(state.pending.iter().count() <= 1);
        }
        state.flush(&mut sink);

        assert!(state.pending.is_none());
        assert_eq!(sink.0, 10_000);
    }

    #[test]
    fn sqlite_admission_requires_the_v1_table_contract() {
        let connection = Connection::open_in_memory().unwrap();
        connection
            .execute_batch(
                "CREATE TABLE session (id TEXT, time_created INTEGER);
                 CREATE TABLE message (id TEXT, session_id TEXT, data TEXT);",
            )
            .unwrap();
        assert!(validate_database_schema(&connection).is_err());

        connection
            .execute_batch("CREATE TABLE part (message_id TEXT, data TEXT);")
            .unwrap();
        assert!(validate_database_schema(&connection).is_ok());
    }

    #[test]
    fn explicit_format_cannot_be_reclassified_from_the_raw_source() {
        let input = SessionInput {
            agent: "opencode".to_owned(),
            session_id: "synthetic".to_owned(),
            source: RawSource::Jsonl(String::new()),
            source_format: crate::analysis::SourceFormat::OpenCodeSqliteV1,
            fork_parent_session_id: None,
        };
        assert!(validate_input(&input).is_err());
    }

    #[test]
    fn true_v2_format_cannot_enter_the_v1_sqlite_reader() {
        let input = SessionInput {
            agent: "opencode".to_owned(),
            session_id: "synthetic".to_owned(),
            source: RawSource::Sqlite("/tmp/opencode-v2.db".into()),
            source_format: crate::analysis::SourceFormat::OpenCodeSqliteV2,
            fork_parent_session_id: None,
        };
        assert!(validate_input(&input).is_err());
    }

    /// Collects every `TurnContent` record a visit emits, in order.
    #[derive(Default)]
    struct ContentCapturingSink {
        contents: Vec<TurnContent>,
    }

    impl RecordSink for ContentCapturingSink {
        fn record(&mut self, record: NormalizedRecord) {
            if let NormalizedRecord::TurnContent(content) = record {
                self.contents.push(*content);
            }
        }

        fn finish(&mut self, _summary: SessionSummary) {}
    }

    #[test]
    fn content_capture_maps_text_reasoning_and_tool_parts() {
        let mut state = OpenCodeStreamState::default();
        let mut sink = ContentCapturingSink::default();

        state.observe_export(
            serde_json::json!({
                "type": "message",
                "messageID": "m1",
                "time": {"created": 1000},
                "payload": {"role": "assistant", "modelID": "model-a"}
            }),
            64,
            &mut sink,
        );
        state.observe_export(
            serde_json::json!({
                "type": "part",
                "messageID": "m1",
                "payload": {"type": "text", "text": "hello there"}
            }),
            64,
            &mut sink,
        );
        state.observe_export(
            serde_json::json!({
                "type": "part",
                "messageID": "m1",
                "payload": {"type": "reasoning", "text": "pondering"}
            }),
            64,
            &mut sink,
        );
        state.observe_export(
            serde_json::json!({
                "type": "part",
                "messageID": "m1",
                "payload": {
                    "type": "tool",
                    "tool": "bash",
                    "state": {"input": {"command": "ls"}, "output": "ok"}
                }
            }),
            64,
            &mut sink,
        );
        state.flush(&mut sink);

        assert_eq!(
            sink.contents.len(),
            1,
            "one TurnContent for the one message"
        );
        let parts = &sink.contents[0].parts;
        assert_eq!(parts.len(), 4);
        assert_eq!(parts[0].kind, ContentKind::AssistantText);
        assert_eq!(parts[0].text, "hello there");
        assert_eq!(parts[1].kind, ContentKind::Thinking);
        assert_eq!(parts[1].text, "pondering");
        assert_eq!(parts[2].kind, ContentKind::ToolInput);
        assert_eq!(parts[2].text, r#"{"command":"ls"}"#);
        assert_eq!(parts[3].kind, ContentKind::ToolResult);
        assert_eq!(parts[3].text, "ok");
    }

    #[test]
    fn tool_part_keeps_present_empty_output_distinct_from_missing_output() {
        let mut pending = PendingMessage {
            id: "m1".to_owned(),
            build_user: false,
            event: NormalizedEvent::new(Role::Assistant),
            content: Vec::new(),
            part_bytes: 0,
            parts_oversized: false,
            tasks: Vec::new(),
            task_incomplete: false,
            sqlite_v2: false,
        };
        let mut sink = ContentCapturingSink::default();
        apply_tool_part(
            serde_json::json!({
                "tool": "bash",
                "callID": "call-empty",
                "state": {"status": "completed", "input": {"command": "true"}, "output": ""}
            })
            .as_object()
            .unwrap(),
            &mut pending,
            &mut sink,
        );
        apply_tool_part(
            serde_json::json!({
                "tool": "bash",
                "callID": "call-missing",
                "state": {"status": "completed", "input": {"command": "true"}}
            })
            .as_object()
            .unwrap(),
            &mut pending,
            &mut sink,
        );
        let results: Vec<_> = pending
            .content
            .iter()
            .filter(|part| part.kind == ContentKind::ToolResult)
            .collect();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0].text, "");
        assert_eq!(results[0].tool_call_id.as_deref(), Some("call-empty"));
    }
}
