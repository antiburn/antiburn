use super::*;

const NOW: i64 = 1_800_000_000;

async fn advance(
    state: &mut DatabaseReconciliation,
    roots: &[PathBuf],
    now: i64,
) -> (Vec<String>, Option<Duration>) {
    let (sender, mut receiver) = tokio::sync::mpsc::channel(64);
    let delay = state
        .advance_in(roots.to_vec(), now, 86400, true, 64, sender)
        .await;
    let mut labels = Vec::new();
    while let Some(batch) = receiver.recv().await {
        labels.extend(batch.candidates.iter().map(SessionLog::source_label));
    }
    (labels, delay)
}

#[tokio::test]
async fn shared_budget_resumes_empty_pages_and_rechecks_edits_behind_cursor() {
    let directory = tempfile::tempdir().unwrap();
    let roots = [directory.path().to_path_buf()];
    let mut stores = Vec::new();
    for name in ["opencode.db", "opencode-beta.db"] {
        let connection = rusqlite::Connection::open(directory.path().join(name)).unwrap();
        connection
            .execute_batch(include_str!("fixtures/opencode_pinned_mixed.sql"))
            .unwrap();
        connection
            .execute_batch(
                "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x < 1500)
             INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
             SELECT 'ses_'||x,'global','old','/test','2',1700000000000,1700000000000 FROM n;
             UPDATE session_v2 SET time_updated = 1800000000000 WHERE id = 'ses_1';",
            )
            .unwrap();
        stores.push(connection);
    }
    let mut state = DatabaseReconciliation::default();
    let (first, delay) = advance(&mut state, &roots, NOW).await;
    assert!(first.is_empty());
    assert!(!state.range_complete());
    assert!(delay.is_some());
    stores[0]
        .execute_batch("UPDATE session_v2 SET time_updated = 1800000000000 WHERE id = 'ses_1500'")
        .unwrap();
    let (second, delay) = advance(&mut state, &roots, NOW + 1).await;
    assert_eq!(second.len(), 2);
    assert!(
        state.range_complete(),
        "a changed stamp must not extend the range"
    );
    assert!(delay.is_some());
    let (third, delay) = advance(&mut state, &roots, NOW + 2).await;
    assert!(third.iter().any(|label| label.contains("ses_1500")));
    assert_eq!(third.len(), 2);
    assert_eq!(delay, None);
    assert_eq!(advance(&mut state, &roots, NOW + 3).await, (vec![], None));
}

#[tokio::test]
async fn a_retry_keeps_its_cursor_after_a_watcher_hint() {
    let directory = tempfile::tempdir().unwrap();
    let roots = [directory.path().to_path_buf()];
    let db = rusqlite::Connection::open(directory.path().join("opencode.db")).unwrap();
    db.execute_batch(include_str!("fixtures/opencode_pinned_mixed.sql"))
        .unwrap();
    db.execute_batch(
        "WITH RECURSIVE n(x) AS (VALUES(1) UNION ALL SELECT x+1 FROM n WHERE x < 2200)
         INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
         SELECT 'ses_'||x,'global','old','/test','2',1700000000000,1700000000000 FROM n;
         UPDATE session_v2 SET time_updated = 1800000000000 WHERE id = 'ses_1';",
    )
    .unwrap();
    let mut state = DatabaseReconciliation::default();
    assert!(advance(&mut state, &roots, NOW).await.0.is_empty());
    let sweep = state.pending.pop_front().unwrap();
    state
        .retries
        .insert(sweep.path.clone(), (sweep, Instant::now()));
    state.invalidate();
    let (labels, delay) = advance(&mut state, &roots, NOW + 30).await;
    assert_eq!(labels.len(), 1);
    assert!(state.range_complete());
    assert_eq!(delay, Some(Duration::from_secs(5)));
}

#[tokio::test]
async fn a_broken_store_does_not_block_edits_in_a_healthy_store() {
    let directory = tempfile::tempdir().unwrap();
    let roots = [directory.path().to_path_buf()];
    std::fs::write(directory.path().join("opencode-beta.db"), b"broken").unwrap();
    let db = rusqlite::Connection::open(directory.path().join("opencode.db")).unwrap();
    db.execute_batch(include_str!("fixtures/opencode_pinned_mixed.sql"))
        .unwrap();
    let mut state = DatabaseReconciliation::default();
    assert_eq!(
        advance(&mut state, &roots, NOW).await.1,
        Some(Duration::from_secs(30))
    );
    assert!(state.active_ranges_finished());
    assert!(!state.range_complete());
    let deadline = state.retries.values().next().unwrap().1;
    db.execute_batch(
        "INSERT INTO session_v2 (id,project_id,slug,directory,version,time_created,time_updated)
         VALUES ('ses_edit','global','old','/test','2',1700000000000,1800000000000)",
    )
    .unwrap();
    let (labels, _) = advance(&mut state, &roots, NOW + 1).await;
    assert!(labels.iter().any(|label| label.contains("ses_edit")));
    assert_eq!(state.retries.values().next().unwrap().1, deadline);
}

#[tokio::test]
async fn unchanged_store_does_not_hide_legacy_history_or_failed_store_retry() {
    let directory = tempfile::tempdir().unwrap();
    let legacy = tempfile::tempdir().unwrap();
    let roots = [directory.path().to_path_buf(), legacy.path().to_path_buf()];
    let file = legacy.path().join("storage/session/global/ses_legacy.json");
    std::fs::create_dir_all(file.parent().unwrap()).unwrap();
    std::fs::write(
        file,
        r#"{"id":"ses_legacy","time":{"updated":1799980000000}}"#,
    )
    .unwrap();
    std::fs::File::options()
        .write(true)
        .open(legacy.path().join("storage/session/global/ses_legacy.json"))
        .unwrap()
        .set_modified(UNIX_EPOCH + Duration::from_secs(1_799_980_000))
        .unwrap();
    let path = directory.path().join("opencode.db");
    std::fs::write(&path, b"broken").unwrap();
    let mut state = DatabaseReconciliation::default();
    let (labels, delay) = advance(&mut state, &roots, NOW).await;
    assert_eq!(labels, ["opencode:ses_legacy"]);
    assert!(!state.range_complete());
    assert!(delay.is_some());
    std::fs::remove_file(&path).unwrap();
    let connection = rusqlite::Connection::open(path).unwrap();
    connection
        .execute_batch(include_str!("fixtures/opencode_pinned_mixed.sql"))
        .unwrap();
    state.retries.values_mut().next().unwrap().1 = Instant::now();
    for now in [NOW + 30, NOW + 31] {
        let (labels, delay) = advance(&mut state, &roots, now).await;
        assert_eq!(labels, ["opencode:ses_legacy"]);
        assert_eq!(delay, None);
        assert!(state.range_complete());
    }
}
