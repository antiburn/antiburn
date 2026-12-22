use super::*;

fn save_and_read(store: &Store, record: &SessionRecord) -> SessionRecord {
    let guard = store
        .begin_session_write(&record.key, &record.source_label)
        .unwrap();
    assert!(matches!(
        store
            .upsert_session_if_current(&guard, record, &[])
            .unwrap(),
        SessionCommitOutcome::Upserted(_)
    ));
    store.session(&record.key).unwrap().unwrap()
}

#[test]
fn same_size_worker_replacement_saves_the_earlier_event_with_its_cursor() {
    let store = store();
    let mut record = session("worker", 2_000);
    record.activity_source = "event".into();
    record.source_fingerprint = Some("same-parent".into());
    record.subagent_count = 1;
    let cursor = |generation: &str| {
        serde_json::json!(["parent.jsonl", 100, [["worker.jsonl", generation, null]]]).to_string()
    };
    record.activity_cursor = cursor("file-a:42");
    save_and_read(&store, &record);

    record.activity_cursor = cursor("file-b:42");
    record.updated_at_epoch = Some(1_000);
    let saved = save_and_read(&store, &record);
    assert_eq!(saved.updated_at_epoch, Some(1_000));
    assert_eq!(saved.activity_cursor, record.activity_cursor);
    assert_eq!(saved.activity_source, "event");
}

#[test]
fn only_a_verified_parent_change_can_correct_an_event_with_the_same_size_cursor() {
    let store = store();
    let mut record = session("parent", 2_000);
    record.activity_source = "event".into();
    record.activity_cursor = "parent:100".into();
    record.source_fingerprint = Some("original".into());
    save_and_read(&store, &record);

    record.updated_at_epoch = Some(1_000);
    assert_eq!(save_and_read(&store, &record).updated_at_epoch, Some(2_000));
    record.source_fingerprint = Some("replacement".into());
    assert_eq!(save_and_read(&store, &record).updated_at_epoch, Some(1_000));

    record.updated_at_epoch = Some(500);
    record.activity_cursor.clear();
    record.source_fingerprint = Some("uncertain".into());
    let saved = save_and_read(&store, &record);
    assert_eq!(saved.updated_at_epoch, Some(1_000));
    assert!(saved.activity_cursor.is_empty());
}

#[test]
fn failed_file_recovery_clears_the_old_event_until_a_retry_succeeds() {
    let store = store();
    let mut record = session("retry", 2_000);
    record.activity_source = "event".into();
    record.activity_cursor = "parent:100".into();
    record.source_fingerprint = Some("original".into());
    save_and_read(&store, &record);

    record.source_fingerprint = Some("replacement".into());
    record.activity_source = "unknown".into();
    record.updated_at_epoch = None;
    record.activity_cursor = "retry-activity:2000".into();
    for _ in 0..2 {
        record = save_and_read(&store, &record);
        assert_eq!(record.source_fingerprint.as_deref(), Some("replacement"));
        assert_eq!(record.activity_source, "unknown");
        assert_eq!(record.updated_at_epoch, None);
        assert_eq!(record.activity_cursor, "retry-activity:2000");
    }

    record.activity_source = "event".into();
    record.updated_at_epoch = Some(1_000);
    record.activity_cursor = "parent:100".into();
    let saved = save_and_read(&store, &record);
    assert_eq!(saved.updated_at_epoch, Some(1_000));
    assert_eq!(saved.activity_source, "event");
    assert_eq!(saved.activity_cursor, record.activity_cursor);
}

#[test]
fn a_verified_empty_rewrite_clears_the_event_and_keeps_the_new_cursor() {
    let store = store();
    let mut record = session("empty-rewrite", 2_000);
    record.activity_source = "event".into();
    record.source_fingerprint = Some("before".into());
    save_and_read(&store, &record);
    record.activity_source = "unknown".into();
    record.updated_at_epoch = None;
    record.source_fingerprint = Some("after".into());
    record.activity_cursor = "empty-activity:after".into();
    let saved = save_and_read(&store, &record);
    assert_eq!(saved.updated_at_epoch, None);
    assert_eq!(saved.activity_source, "unknown");
    assert_eq!(saved.activity_cursor, record.activity_cursor);
}

#[test]
fn an_uncertain_codex_window_keeps_the_saved_event() {
    let store = store();
    let mut record = session("uncertain", 2_000);
    record.key.agent = "codex".into();
    record.activity_source = "event".into();
    record.activity_cursor = "parent:100".into();
    save_and_read(&store, &record);
    record.updated_at_epoch = None;
    record.activity_source = "unknown".into();
    record.activity_cursor = "parent:200".into();
    let saved = save_and_read(&store, &record);
    assert_eq!(saved.updated_at_epoch, Some(2_000));
    assert_eq!(saved.activity_source, "event");
    assert!(saved.activity_cursor.is_empty());

    record.key.session_id = "no-event".into();
    for _ in 0..2 {
        assert_eq!(save_and_read(&store, &record).updated_at_epoch, None);
    }
}

#[test]
fn a_non_file_retry_cannot_clear_or_rewind_the_saved_event() {
    let store = store();
    let mut record = session("inline", 2_000);
    record.source_kind = "inline".into();
    record.activity_source = "event".into();
    save_and_read(&store, &record);
    record.updated_at_epoch = None;
    record.activity_source = "unknown".into();
    record.activity_cursor = "retry-activity:2000".into();
    let saved = save_and_read(&store, &record);
    assert_eq!(saved.updated_at_epoch, Some(2_000));
    assert_eq!(saved.activity_source, "event");
    record.updated_at_epoch = Some(1_000);
    record.activity_source = "event".into();
    record.activity_cursor = "changed".into();
    assert_eq!(save_and_read(&store, &record).updated_at_epoch, Some(2_000));
}

#[test]
fn an_older_opencode_page_cannot_rewind_activity_on_a_revision_change() {
    let store = store();
    let mut record = session("page", 2_000);
    record.key.agent = "opencode".into();
    record.source_kind = "providerDb".into();
    record.source_label = "opencode:page".into();
    record.activity_source = "unknown".into();
    record.activity_cursor = "opencode-admission-v1:database:revision-two".into();
    save_and_read(&store, &record);

    record.updated_at_epoch = Some(1_000);
    record.activity_cursor = "opencode-admission-v1:database:revision-one".into();
    assert_eq!(save_and_read(&store, &record).updated_at_epoch, Some(2_000));
}
