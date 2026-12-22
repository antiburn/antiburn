use super::{SnapshotReadSummary, visit_snapshot_connection};
use crate::analysis::{
    ContentKind, NormalizedRecord, RawSource, RecordSink, SessionInput, SessionSummary,
    SourceFormat, reader_for_input,
};
use crate::discovery::agents::opencode::db_session_fingerprint_snapshot;
use rusqlite::Connection;

#[derive(Default)]
struct AssistantText(Vec<String>);

impl RecordSink for AssistantText {
    fn record(&mut self, record: NormalizedRecord) {
        if let NormalizedRecord::TurnContent(content) = record {
            self.0.extend(
                content
                    .parts
                    .into_iter()
                    .filter(|part| part.kind == ContentKind::AssistantText)
                    .map(|part| part.text),
            );
        }
    }

    fn finish(&mut self, _: SessionSummary) {}
}

#[test]
fn six_route_fixture_reads_owned_split_text_once_and_tracks_edits() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(include_str!(concat!(
        env!("ANTIBURN_TEST_FIXTURES"),
        "/cloud/six-routes/opencode/opencode.sql"
    )))
    .unwrap();
    let input = SessionInput {
        agent: "opencode".into(),
        session_id: "synthetic-opencode-session".into(),
        source: RawSource::Sqlite(path.clone()),
        source_format: SourceFormat::OpenCodeSqliteV2,
        fork_parent_session_id: None,
    };
    let read = || {
        let mut sink = AssistantText::default();
        reader_for_input(&input).visit(&input, &mut sink).unwrap();
        sink.0
    };
    let fingerprint = || {
        db_session_fingerprint_snapshot(&path, &input.session_id, &|| false)
            .unwrap()
            .1
    };
    let before = fingerprint();
    assert_eq!(read(), ["Synthetic response."]);
    db.execute_batch(r#"INSERT INTO session_part VALUES
        ('synthetic-msg-2','synthetic-opencode-parent',1,'text',NULL,1,1,'{"type":"text","text":"Wrong session"}'),
        ('synthetic-parent-msg','synthetic-opencode-session',0,'text',NULL,1,1,'{"type":"text","text":"Wrong message"}');"#).unwrap();
    assert_eq!(fingerprint(), before);
    assert_eq!(read(), ["Synthetic response."]);
    db.execute_batch("UPDATE session_part SET data = replace(data,'response','revision')")
        .unwrap();
    assert_ne!(fingerprint(), before);
    assert_eq!(read(), ["Synthetic revision."]);
    db.execute_batch(r#"UPDATE session_message SET data = json_remove(data,'$.content') WHERE id='synthetic-msg-2';
        INSERT INTO session_part VALUES
        ('synthetic-msg-2','synthetic-opencode-session',3,'text',NULL,1,1,'{"type":"text","text":"Last"}'),
        ('synthetic-msg-2','synthetic-opencode-session',2,'text',NULL,1,1,'{"type":"text","text":"Next"}');"#).unwrap();
    assert_eq!(read(), ["Synthetic revision.", "Next", "Last"]);
    db.execute_batch(r#"UPDATE session_message SET data = json_set(data,'$.content',json('[{"type":"text","text":"Inline"}]')) WHERE id='synthetic-msg-2'"#).unwrap();
    let inline = fingerprint();
    assert_eq!(read(), ["Inline"]);
    db.execute_batch("DELETE FROM session_part").unwrap();
    assert_eq!(inline, fingerprint());
}

fn database() -> Connection {
    let db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT,
            title TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT,
            seq INTEGER, data TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE UNIQUE INDEX messages ON session_message(session_id, seq);
         CREATE TABLE event (aggregate_id TEXT, seq INTEGER, type TEXT, data TEXT);
         CREATE UNIQUE INDEX event_aggregate_seq_idx ON event(aggregate_id, seq);
         INSERT INTO session_v2 VALUES ('root', NULL, '/synthetic', '', 0, 0);
         INSERT INTO session_message VALUES ('a','root','assistant',1,'{}',0,0);
         INSERT INTO event VALUES ('root', 1, 'session.step.ended.1', '{}');",
    )
    .unwrap();
    db
}

fn snapshot(db: &Connection, rows: u64, bytes: u64) -> SnapshotReadSummary {
    visit_snapshot_connection(db, "root", &|| false, &mut |_| Ok(()), rows, bytes).unwrap()
}

#[test]
fn steps_and_messages_share_the_remaining_cluster_budget() {
    let db = database();
    let message_bytes = ("a".len() + "root".len() + "assistant".len() + "{}".len()) as u64;
    let full = snapshot(&db, 2, message_bytes + 2);
    assert!(!full.is_partial());
    assert_eq!(full.rows_seen, 2);
    assert_eq!(full.bytes_visited, message_bytes + 2);

    for (rows, bytes) in [(1, 1024), (2, message_bytes + 1), (0, 1024), (2, 1)] {
        let limited = snapshot(&db, rows, bytes);
        assert!(limited.capacity_limit_reached);
        assert!(limited.rows_seen <= rows);
        assert!(limited.bytes_visited <= bytes);
    }
    db.execute("UPDATE event SET data = zeroblob(65537)", [])
        .unwrap();
    let oversized = snapshot(&db, 2, message_bytes);
    assert_eq!(oversized.oversized_rows, 1);
    assert_eq!(oversized.bytes_visited, message_bytes);
    assert!(oversized.is_partial());
}

#[test]
fn a_large_unrelated_journal_does_not_require_a_table_scan() {
    let db = database();
    db.execute_batch(
        "WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 50000)
         INSERT INTO event SELECT 'other', i, 'session.step.ended.1', '{}' FROM n;",
    )
    .unwrap();
    db.progress_handler(10_000, Some(|| true));
    assert_eq!(snapshot(&db, 2, 1024).rows_seen, 2);
    db.progress_handler(0, None::<fn() -> bool>);
    db.execute_batch(
        "UPDATE event SET type = 'other', aggregate_id = 'root', seq = seq+1 WHERE aggregate_id = 'other';",
    ).unwrap();
    db.progress_handler(10_000, Some(|| true));
    let sparse = snapshot(&db, 10, 1024);
    assert_eq!(sparse.rows_seen, 10);
    assert!(sparse.capacity_limit_reached);
    db.progress_handler(0, None::<fn() -> bool>);
    db.execute_batch(
        "DROP INDEX event_aggregate_seq_idx;
        CREATE UNIQUE INDEX event_aggregate_seq_idx ON event(seq, aggregate_id);",
    )
    .unwrap();
    db.progress_handler(10_000, Some(|| true));
    assert_eq!(snapshot(&db, 2, 1024).rows_seen, 1);
}

#[test]
fn split_text_requires_an_index_and_shares_the_message_budget() {
    let db = database();
    db.execute_batch(
        r#"CREATE TABLE session_part(session_id TEXT, message_id TEXT, ordinal INTEGER, type TEXT, data TEXT);
        INSERT INTO session_part VALUES('root','a',0,'text','{"type":"text","text":"Synthetic"}');
        WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i < 50000)
        INSERT INTO session_part SELECT 'other','b',i,'text','{}' FROM n;"#,
    ).unwrap();
    db.progress_handler(10_000, Some(|| true));
    let before = snapshot(&db, 3, 1024);
    assert_eq!(before.rows_seen, 2);
    db.progress_handler(0, None::<fn() -> bool>);
    db.execute_batch("CREATE INDEX session_part_session_message_idx ON session_part(session_id,message_id,ordinal);").unwrap();
    db.progress_handler(10_000, Some(|| true));
    let full = snapshot(&db, 3, 1024);
    assert_eq!(full.rows_seen, 3);
    assert!(full.bytes_visited > before.bytes_visited);
    assert!(snapshot(&db, 2, 1024).capacity_limit_reached);
    assert!(snapshot(&db, 3, full.bytes_visited - 1).capacity_limit_reached);
}

#[test]
fn split_batches_keep_message_sequence_and_charge_unusable_parts() {
    let db = database();
    db.execute_batch(r#"CREATE TABLE session_part(session_id TEXT,message_id TEXT,ordinal INTEGER,type TEXT,call_id TEXT,data TEXT);
        CREATE INDEX session_part_session_message_idx ON session_part(session_id,message_id,ordinal);
        INSERT INTO session_message VALUES ('z','root','assistant',0,'{"content":[]}',0,0);
        INSERT INTO session_part VALUES
            ('root','a',0,'unknown',NULL,'{"type":"unknown"}'),
            ('root','a',1,'text',NULL,'{"type":"text","messageID":"z","text":"wrong"}'),
            ('root','a',2,'text',NULL,'{"type":"text","text":"second"}'),
            ('root','z',4,'text',NULL,'{"type":"text","text":"first"}'),
            ('root','z',5,'tool','call',zeroblob(8388609));"#).unwrap();
    let mut messages = Vec::new();
    let summary = visit_snapshot_connection(
        &db,
        "root",
        &|| false,
        &mut |message| {
            messages.push(message);
            Ok(())
        },
        8,
        2048,
    )
    .unwrap();
    assert_eq!(summary.rows_seen, 8);
    assert_eq!(summary.oversized_rows, 1);
    assert_eq!(summary.malformed_rows, 2);
    assert_eq!(messages[0].value["content"][0]["text"], "first");
    assert_eq!(messages[0].split_ordinals, [4]);
    assert_eq!(messages[1].value["content"][0]["text"], "second");
    assert_eq!(messages[1].split_ordinals, [2]);
    let schema = super::v2_inputs::part_layout(&db).unwrap();
    let checks = std::cell::Cell::new(0);
    let result = schema.read(
        &db,
        "root",
        &["a", "z"],
        &|| {
            checks.set(checks.get() + 1);
            checks.get() == 3
        },
        (8, 2048),
    );
    assert!(matches!(result,Err(error) if error.to_string().contains("cancelled")));
    db.execute_batch("INSERT INTO session_part SELECT * FROM session_part WHERE ordinal=2;")
        .unwrap();
    let limited = schema
        .read(&db, "root", &["a"], &|| false, (3, 2048))
        .unwrap();
    assert!(limited.exhausted);
    assert_eq!(limited.rows, 3);
    assert!(limited.by_message["a"].is_empty());
}
