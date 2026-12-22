use super::*;

#[tokio::test]
async fn mixed_logs_count_each_admitted_session_once_across_restart() {
    let home = tempfile::tempdir().unwrap();
    let state = tempfile::tempdir().unwrap();
    let now = unix_now();
    let parent = write_claude_session(home.path(), "11111111-2222-3333-4444-555555555556");
    let child = write_claude_sidechain(home.path(), "aaaa-2222");
    let excluded = write_codex_session(home.path(), "codex-abc");
    let logs = vec![
        log(AgentKind::Claude, parent.clone(), now),
        log(AgentKind::Claude, parent, now),
        log(AgentKind::Claude, child, now),
        log(AgentKind::Codex, excluded, now),
    ];
    let ignored = HashSet::from(["/home/avery/code/gadgets".to_owned()]);
    let described = describe(logs, home.path(), &ignored).await;
    assert_eq!(described.records.len(), 1);
    assert_eq!(described.gate.ignored, 1);
    assert_eq!(described.gate.subagent, 1);

    let mut status = ScanStatus {
        found_by_agent: ["claude-code", "codex"]
            .map(|agent| AgentFoundCount {
                agent: agent.into(),
                sessions: 0,
                done: false,
            })
            .into(),
        ..Default::default()
    };
    let mut admitted = progress::AdmittedCounts::default();
    let key = &described.records[0].key;
    admitted.set(key, false, true);
    admitted.set(key, true, true);
    admitted.publish(&mut status, &described.gate);
    assert_eq!(status.sessions, 1);
    assert_eq!(status.gate.unwrap().kept, status.sessions);
    assert_eq!(status.found_by_agent[1].sessions, 0);
    admitted.set(key, true, false);
    admitted.publish(&mut status, &described.gate);
    assert_eq!(status.sessions, 0);

    let store = Store::open(state.path()).unwrap();
    let mut rows = described.records;
    rows[0].updated_at_epoch = Some(now);
    rows.push(record("codex", "retained", Some(now)));
    rows.push(record(
        "codex",
        "expired",
        Some(current_window_cutoff(now) - 1),
    ));
    store.upsert_sessions(&rows, &[]).unwrap();
    store.upsert_sessions(&rows, &[]).unwrap();
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER interrupt_write BEFORE INSERT ON session
         BEGIN SELECT RAISE(ABORT, 'interrupted'); END;",
        )
        .unwrap();
    assert!(
        store
            .upsert_sessions(&[record("codex", "failed", Some(now))], &[])
            .is_err()
    );
    drop(store);

    let reopened = Store::open(state.path()).unwrap();
    let mut restored = ScanStatus::default();
    restore_indexed_counts(&mut restored, &reopened).unwrap();
    assert_eq!(restored.sessions, 2);
    for agent in ["codex", "claude-code"] {
        let row = restored
            .found_by_agent
            .iter()
            .find(|row| row.agent == agent)
            .unwrap();
        assert_eq!(row.sessions, 1);
        assert!(row.done);
    }
}
