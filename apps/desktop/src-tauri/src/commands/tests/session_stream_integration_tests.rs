use super::*;

#[test]
fn labels_refresh_on_commit_without_waiting_for_the_writer() {
    let directory = tempfile::tempdir().unwrap();
    let writer = Store::open(directory.path()).unwrap();
    writer
        .start_activity_tracking(&DisabledAgents::default(), false)
        .unwrap();
    let reader = writer
        .open_reader(crate::UI_READ_STORE_BUSY_TIMEOUT)
        .unwrap();
    writer
        .lock()
        .execute(
            "INSERT INTO repository (key, repo_name, full_name, status, repo_root, last_seen_at)
         VALUES ('example', 'example', 'org/example', 'accessible', '/example', '2026-01-01')",
            [],
        )
        .unwrap();
    let mut cached = None;
    let mut fallback = None;
    let original = repository_labels(&reader, &mut cached).unwrap();
    assert_eq!(original[0].repo_name, "example");
    assert_eq!(
        repository_labels(&writer, &mut fallback).unwrap()[0].repo_name,
        "example"
    );
    {
        let mut connection = writer.lock();
        let transaction = connection.transaction().unwrap();
        transaction
            .execute("UPDATE repository SET repo_name = 'renamed'", [])
            .unwrap();
        let labels = repository_labels(&reader, &mut cached).unwrap();
        assert!(Arc::ptr_eq(&original, &labels));
        transaction.commit().unwrap();
        assert_eq!(
            repository_labels(&reader, &mut cached).unwrap()[0].repo_name,
            "renamed"
        );
    }
    assert_eq!(
        repository_labels(&writer, &mut fallback).unwrap()[0].repo_name,
        "renamed"
    );
}
