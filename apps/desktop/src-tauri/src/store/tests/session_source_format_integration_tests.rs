use rusqlite::params;

use super::{SessionCommitOutcome, SessionRecord, Store, session};

fn saved_source_format(store: &Store, record: &SessionRecord) -> Option<String> {
    store
        .lock()
        .query_row(
            "SELECT source_format FROM session
             WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id,
            ],
            |row| row.get(0),
        )
        .unwrap()
}

#[test]
fn saves_indexed_jsonl_formats_on_insert_and_refresh() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    for (agent, expected) in [
        ("claude-code", r#""claude_jsonl""#),
        ("codex", r#""codex_rollout_jsonl""#),
        ("pi", r#""pi_v3_jsonl""#),
        ("cursor", r#""cursor_cli_agent_jsonl""#),
    ] {
        let mut record = session("indexed-file", 1_000);
        record.key.agent = agent.into();
        record.source_label = directory
            .path()
            .join(format!("{agent}.jsonl"))
            .to_str()
            .unwrap()
            .into();
        store
            .upsert_sessions(std::slice::from_ref(&record), &[])
            .unwrap();
        assert_eq!(
            saved_source_format(&store, &record).as_deref(),
            Some(expected)
        );

        // Simulate a row saved before the writer recorded file formats.
        store
            .lock()
            .execute(
                "UPDATE session SET source_format = NULL WHERE agent = ?1",
                [agent],
            )
            .unwrap();
        let guard = store
            .begin_session_write(&record.key, &record.source_label)
            .unwrap();
        assert!(matches!(
            store
                .upsert_session_if_current(&guard, &record, &[])
                .unwrap(),
            SessionCommitOutcome::Upserted(_)
        ));
        assert_eq!(
            saved_source_format(&store, &record).as_deref(),
            Some(expected)
        );
    }
}

#[test]
fn clears_indexed_jsonl_format_when_the_source_becomes_inline() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let mut record = session("indexed-file", 1_000);
    record.key.agent = "cursor".into();
    record.source_label = directory
        .path()
        .join("session.jsonl")
        .to_str()
        .unwrap()
        .into();
    store
        .upsert_sessions(std::slice::from_ref(&record), &[])
        .unwrap();
    assert_eq!(
        saved_source_format(&store, &record).as_deref(),
        Some(r#""cursor_cli_agent_jsonl""#)
    );

    record.source_kind = "inline".into();
    store
        .upsert_sessions(std::slice::from_ref(&record), &[])
        .unwrap();
    assert_eq!(saved_source_format(&store, &record), None);
}
