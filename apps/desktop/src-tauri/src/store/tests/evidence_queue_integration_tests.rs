use super::{Store, tests::retry_fixture};

#[test]
fn failed_claim_rolls_back_the_fence_and_leaves_work_available() {
    let state = tempfile::tempdir().unwrap();
    let store = Store::open(state.path()).unwrap();
    let agents = ["claude-code"];
    let record = retry_fixture(agents[0]);
    store
        .upsert_sessions(std::slice::from_ref(&record), &agents)
        .unwrap();
    let fence = || {
        store
            .lock()
            .query_row(
                "SELECT value FROM evidence_claim_fence_seq WHERE id = 1",
                [],
                |row| row.get::<_, i64>(0),
            )
            .unwrap()
    };
    let before = fence();
    store
        .lock()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_claim BEFORE UPDATE OF status ON session_evidence
             WHEN NEW.status = 'processing' BEGIN SELECT RAISE(ABORT, 'failed claim'); END;",
        )
        .unwrap();
    assert!(store.claim_next_evidence(&agents, 100, 60).is_err());
    assert_eq!(fence(), before);
    store
        .lock()
        .execute_batch("DROP TRIGGER reject_claim")
        .unwrap();
    let claim = store
        .claim_next_evidence(&agents, 100, 60)
        .unwrap()
        .unwrap();
    assert_eq!(claim.key, record.key);
    assert_eq!(claim.claim_fence, before + 1);
    assert_eq!(claim.retry_count, 0);
}
