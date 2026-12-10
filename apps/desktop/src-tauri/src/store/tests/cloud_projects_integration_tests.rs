use super::*;
use rusqlite::params;

#[test]
fn recent_worktree_hints_seek_the_session_activity_index() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let connection = store.lock();
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {RECENT_WORKTREE_CWDS}"))
        .unwrap();
    let steps = statement
        .query_map([], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert!(
        steps
            .iter()
            .any(|step| step.contains("SEARCH session USING INDEX session_recency_keyset")),
        "{steps:?}"
    );
}

#[test]
fn recent_worktree_hints_rank_distinct_local_directories() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    for (index, environment, cwd, activity) in [
        (1, "native", "/Example/project", Some(400)),
        (2, "native", "/Example/project", Some(100)),
        (3, "wsl:example", "/Example/remote", Some(600)),
        (4, "native", "/Example/older", Some(500)),
        (5, "native", "/Example/inferred", Some(700)),
    ] {
        store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,recorded_cwd,
                 first_seen_at,last_seen_at,updated_at_epoch)
                 VALUES(?1,'pi',?2,'file','synthetic',?3,?4,'synthetic','synthetic',?5)",
                params![
                    environment,
                    format!("session-{index}"),
                    cwd,
                    (index != 5).then_some(cwd),
                    activity
                ],
            )
            .unwrap();
    }
    let oversized = format!("/Example/{}", "é".repeat(2_050));
    store.lock().execute(
        "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,recorded_cwd,
         first_seen_at,last_seen_at,updated_at_epoch)
         VALUES('native','pi','oversized','file','synthetic',?1,'synthetic','synthetic',900)",
        [oversized],
    ).unwrap();
    assert_eq!(
        store.cloud_recent_worktree_cwds().unwrap(),
        ["/Example/older", "/Example/project"]
    );
}
