use super::*;

#[test]
fn reconciliation_stops_observer_work_and_project_publications_for_hidden_aliases() {
    let store = Store::open_in_memory(std::path::Path::new("/synthetic/alias")).unwrap();
    let key = SessionKey::new("native", "opencode", "old");
    store
        .lock()
        .execute_batch(
            "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
             cwd, first_seen_at, last_seen_at) VALUES
         ('native', 'opencode', 'old', 'providerDb', 'opencode:old:open_code_v2_sqlite',
             '/synthetic/repo', 'now', 'now');",
        )
        .unwrap();
    let activation = ActivationId {
        definition_id: "one".into(),
        generation: Generation(1),
        scope: ActivationScope {
            environment: "native".into(),
            session_cwd: "/synthetic/repo".into(),
            run: RunScope::Live,
        },
    };
    saved_candidate(&store, &key, &activation, "one", "pending");
    let publications = || {
        store
            .native_evidence_publications_for_project_after(
                "native",
                "/synthetic/repo",
                Some(&activation),
                0,
                20,
            )
            .unwrap()
    };
    let current = || {
        crate::store::native_tool_results::admission::candidate_current_in(&store.lock(), "one")
            .unwrap()
    };
    assert!(current());
    assert_eq!(publications().len(), 1);
    assert_eq!(store.next_session_idle_deadline().unwrap(), Some(121_000));
    assert!(store.needs_opencode_v2_idle_frontier(121_000).unwrap());
    store
        .lock()
        .execute_batch(
            "INSERT INTO opencode_database_alias VALUES
            ('old', 'stable', 'current'), ('current', 'stable', 'current');",
        )
        .unwrap();
    assert!(!current());
    assert!(publications().is_empty());
    assert_eq!(store.next_session_idle_deadline().unwrap(), None);
    assert!(!store.needs_opencode_v2_idle_frontier(121_000).unwrap());
    assert_eq!(store.request_due_session_idle_catchup(121_000).unwrap(), 0);
}
