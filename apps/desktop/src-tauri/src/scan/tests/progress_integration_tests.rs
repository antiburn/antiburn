use super::*;

#[test]
fn full_scan_updates_agents_without_records_and_preserves_cursors() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    store.record_agent_scan("codex", Some(900), 3).unwrap();
    store.record_agent_scan("claude-code", None, 2).unwrap();
    store.record_agent_scan("opencode", Some(800), 4).unwrap();
    store
        .upsert_sessions(
            &[
                record("codex", "expired", Some(900)),
                record("claude-code", "retained", Some(1100)),
            ],
            &[],
        )
        .unwrap();
    let indexed = progress::indexed_totals(&store, 1000).unwrap();
    let history = OpenCodeResult::History(Default::default(), None);
    let totals = progress::completed_totals(&[], Some(&indexed), Some(&history));
    let before = store.scan_state().unwrap();
    assert!(!store.record_scan_totals(&totals, || true).unwrap());
    assert_eq!(store.scan_state().unwrap(), before);
    assert!(store.record_scan_totals(&totals, || false).unwrap());

    let saved = |agent: &str| {
        store
            .lock()
            .query_row(
                "SELECT sessions_seen, cursor_epoch FROM scan_state WHERE agent = ?1",
                [agent],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, Option<i64>>(1)?)),
            )
            .unwrap()
    };
    assert_eq!(saved("codex"), (0, Some(900)));
    assert_eq!(saved("claude-code"), (1, None));
    assert_eq!(saved("opencode"), (4, Some(800)));

    let empty = progress::completed_totals(&[], Some(&[]), None);
    assert!(store.record_scan_totals(&empty, || false).unwrap());
    assert_eq!(saved("opencode"), (0, Some(800)));
    assert_eq!(saved("claude-code"), (0, None));
}

#[test]
fn scoped_scan_does_not_replace_probe_or_unseen_agent_totals() {
    let records = [
        record("codex", "new", Some(1200)),
        record("opencode", "probe", Some(1300)),
    ];
    assert_eq!(
        progress::completed_totals(&records, None, Some(&OpenCodeResult::Probe(true))),
        vec![("codex".to_owned(), 1, Some(1200))]
    );
    assert!(progress::completed_totals(&[], None, None).is_empty());
}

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
