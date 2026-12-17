use super::*;

#[test]
fn hidden_aliases_do_not_keep_usage_learning_or_retries_waiting() {
    let store = store();
    store
        .lock()
        .execute_batch(
            "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
                first_seen_at, last_seen_at) VALUES
                ('native', 'opencode', 'old', 'providerDb', 'opencode:old', 'now', 'now'),
                ('native', 'opencode', 'current', 'providerDb', 'opencode:current', 'now', 'now');
             INSERT INTO session_evidence (environment_key, agent, session_id)
                SELECT environment_key, agent, session_id FROM session;
             INSERT INTO opencode_database_alias VALUES
                ('old', 'stable', 'current'), ('current', 'stable', 'current');",
        )
        .unwrap();
    let agents = &["opencode"];
    assert_eq!(store.pending_evidence_count(agents).unwrap(), 1);
    assert_eq!(store.evidence_backlog_counts("native").unwrap().pending, 1);
    let claim = store.claim_next_evidence(agents, 100, 60).unwrap().unwrap();
    assert_eq!(claim.key.session_id, "current");
    assert_eq!(store.pending_evidence_count(agents).unwrap(), 0);
    assert_eq!(
        store.evidence_backlog_counts("native").unwrap(),
        EvidenceBacklogCounts {
            pending: 0,
            processing: 1,
        }
    );
    store
        .lock()
        .execute(
            "UPDATE session_evidence SET status = 'failed', last_error = ?1 WHERE session_id = 'old'",
            [crate::insights_worker::EVIDENCE_ERROR_SOURCE_MISSING],
        )
        .unwrap();
    let old = SessionKey::new("native", "opencode", "old");
    assert!(
        !store
            .has_local_evidence_source_refresh_targets("opencode")
            .unwrap()
    );
    assert!(
        store
            .evidence_source_refresh_reason(&old)
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .sessions_with_missing_source_for(&[old])
            .unwrap()
            .is_empty()
    );
}

#[test]
fn parked_fingerprints_stay_out_of_the_backlog_after_a_stale_requeue() {
    let store = store();
    let record = session("oversize", 100);
    let agents = &["claude-code"];
    store
        .upsert_sessions(std::slice::from_ref(&record), agents)
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE session_evidence SET status = 'failed', last_error = ?1",
            [FINGERPRINT_SIZE_LIMIT_ERROR],
        )
        .unwrap();
    assert!(!store.request_drilldown_evidence(&record.key).unwrap());
    let row = store.evidence(&record.key).unwrap().unwrap();
    assert_eq!(
        row.last_error.as_deref(),
        Some(FINGERPRINT_SIZE_LIMIT_ERROR)
    );
    store.lock().execute(
        "UPDATE session SET strict_fingerprint_pending = 1, fingerprint_next_attempt_at_epoch = ?1",
        [i64::MAX],
    ).unwrap();
    assert_eq!(
        store
            .reconcile_evidence_revisions(agents, crate::analysis::projection_revisions())
            .unwrap(),
        0
    );
    store.requeue_session_evidence(&record.key).unwrap();
    assert!(!store.request_drilldown_evidence(&record.key).unwrap());
    assert_eq!(store.pending_evidence_count(agents).unwrap(), 0);
    assert_eq!(
        store.evidence_backlog_counts("native").unwrap(),
        EvidenceBacklogCounts::default()
    );
    store
        .lock()
        .execute(
            "UPDATE session SET fingerprint_next_attempt_at_epoch = NULL",
            [],
        )
        .unwrap();
    assert_eq!(store.pending_evidence_count(agents).unwrap(), 1);
}
