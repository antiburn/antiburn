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
