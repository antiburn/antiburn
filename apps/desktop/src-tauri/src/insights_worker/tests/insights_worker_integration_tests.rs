use super::*;

pub(super) fn store() -> Store {
    Store::open_in_memory(std::path::Path::new("/tmp/antiburn-worker-test")).unwrap()
}

pub(super) fn record(id: &str) -> SessionRecord {
    SessionRecord {
        key: SessionKey::new("native", "claude-code", id),
        source_kind: "file".into(),
        source_label: format!("/tmp/{id}.jsonl"),
        wsl_distro: None,
        title: None,
        title_source: None,
        cwd: None,
        recorded_cwd: Some(String::new()),
        project_root: None,
        surface: "cli".into(),
        updated_at_epoch: Some(100),
        activity_cursor: String::new(),
        activity_source: "event".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: Some(format!("sv1:{id}")),
    }
}

#[tokio::test]
async fn cursor_claim_rejects_a_composer_label_for_another_id() {
    let mut row = record("selected");
    row.key = SessionKey::new("native", "cursor", "selected");
    row.source_kind = "inline".into();
    row.source_label = "cursor-desktop:synthetic:other".into();
    let pass = run_record_pass(&row, PassSignal::new(), 1, store()).await;
    assert_eq!(pass.outcome, PassOutcome::SourceMissing);
    assert!(pass.evidence.is_none());
}

#[test]
fn cursor_claim_retries_a_concurrent_composer_change() {
    use antiburn_local::discovery::agents::cursor::ClaimError;

    let store = store();
    let mut row = record("selected");
    row.key = SessionKey::new("native", "cursor", "selected");
    row.source_kind = "inline".into();
    row.source_label = "cursor-desktop:synthetic:selected".into();
    let cohort = crate::agents::evidence_cohort();
    store.upsert_sessions(&[row], &cohort).unwrap();
    let claim = store
        .claim_next_evidence(&cohort, 100, LEASE_SECS)
        .unwrap()
        .unwrap();
    let pass = failed_pass(cursor_claim_outcome(ClaimError::Changed));
    assert!(apply_outcome(&store, &claim, &pass, 100).unwrap().applied);
    let evidence = store.evidence(&claim.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Pending);
    assert_eq!(
        evidence.next_attempt_at_epoch,
        Some(100 + crate::scan::TICK.as_secs() as i64)
    );
}
