use antiburn_local::analysis::{
    RawSource, SessionInput, SourceFormat, analyze_session, normalize_source,
};
use rusqlite::Connection;

#[test]
fn opencode_served_standard_and_unlinked_generation_use_session_rates_once() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.db");
    Connection::open(&path)
        .unwrap()
        .execute_batch(include_str!(concat!(
            env!("ANTIBURN_TEST_FIXTURES"),
            "/cloud/six-routes/opencode/opencode.sql"
        )))
        .unwrap();
    let input = SessionInput {
        agent: "opencode".into(),
        session_id: "synthetic-opencode-session".into(),
        source: RawSource::Sqlite(path),
        source_format: SourceFormat::OpenCodeSqliteV2,
        fork_parent_session_id: None,
    };
    let session = normalize_source(&input).unwrap();
    let assistant = session
        .events
        .iter()
        .find(|e| e.usage.input_tokens == 12)
        .unwrap();
    assert_eq!(assistant.speed.as_deref(), Some("standard"));
    let metrics = analyze_session(&session);
    let measured = &metrics.model_breakdown["synthetic-model"];
    assert_eq!((measured.input_tokens, measured.output_tokens), (12, 3));
    let priced = &metrics.pricing_breakdown["synthetic-model"];
    assert_eq!((priced.input_tokens, priced.output_tokens), (19, 4));
    assert_eq!(priced.cache_read_tokens, 4);
    assert_eq!(metrics.pricing_breakdown.len(), 1);
}
