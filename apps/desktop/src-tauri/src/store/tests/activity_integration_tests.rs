use super::*;

#[test]
fn projection_reuses_records_and_prepared_details_after_one_bad_row() {
    use crate::session_projection::RowLoader;
    use rusqlite::hooks::{AuthAction, AuthContext, Authorization};
    use std::sync::atomic::{AtomicUsize, Ordering};

    let store = store();
    let good = seed_current_session_evidence(&store, "good");
    let bad = seed_current_session_evidence(&store, "bad");
    store
        .lock()
        .execute(
            "UPDATE session_analysis SET model_breakdown_json = CAST(x'80' AS TEXT)
              WHERE session_id = 'bad'",
            [],
        )
        .unwrap();

    // SQLite authorizes column reads when it prepares a statement. The record
    // query is uncached. The detail query should prepare once for both sizes.
    let prepares = Arc::new([AtomicUsize::new(0), AtomicUsize::new(0)]);
    let counts = Arc::clone(&prepares);
    store
        .lock()
        .authorizer(Some(move |context: AuthContext<'_>| {
            match context.action {
                AuthAction::Read {
                    table_name: "session",
                    column_name: "incarnation",
                } => {
                    counts[0].fetch_add(1, Ordering::Relaxed);
                }
                AuthAction::Read {
                    table_name: "session_analysis",
                    column_name: "model_breakdown_json",
                } => {
                    counts[1].fetch_add(1, Ordering::Relaxed);
                }
                _ => {}
            }
            Authorization::Allow
        }));

    // A view can authorize the same column more than once per query.
    let keys = [bad.key.clone(), good.key.clone()];
    store.activity_records_for_session_keys(&keys).unwrap();
    let one_query = prepares[0].swap(0, Ordering::Relaxed);
    assert!(one_query > 0);
    let entries = store.load(&keys, 1000).unwrap();
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[&good.key].session_id, good.key.session_id);
    assert_eq!(prepares[0].load(Ordering::Relaxed), one_query);
    assert_eq!(prepares[1].load(Ordering::Relaxed), 1);
    assert!(store.load(&[bad.key], 1000).is_err());
}

#[test]
fn unchanged_refreshes_do_not_claim_current_evidence() {
    let store = store();
    let record = seed_current_session_evidence(&store, "unchanged");
    let agents = crate::agents::evidence_cohort();
    for _ in 0..3 {
        store
            .upsert_sessions(std::slice::from_ref(&record), &agents)
            .unwrap();
        store
            .reconcile_evidence_revisions(&agents, projection_revisions())
            .unwrap();
        let page = std::slice::from_ref(&record.key);
        assert!(
            store.activity_details(page).unwrap()[0]
                .breakdowns
                .is_some()
        );
        let (row, generation) = store.hygiene_page(page).unwrap().pop().unwrap();
        let row = row.unwrap();
        assert_eq!(row.status, EvidenceStatus::Ready);
        assert_eq!(row.analyzed_generation, generation);
        assert!(
            store
                .claim_next_evidence(&agents, 2000, 60)
                .unwrap()
                .is_none()
        );
    }
}

#[test]
fn page_details_and_badges_preserve_full_identity_order_and_duplicates() {
    let store = store();
    let first = seed_current_session_evidence(&store, "first");
    let child = seed_current_session_evidence(&store, "child");
    store.record_fork_parent(&child.key, "first").unwrap();
    let keys = [
        child.key.clone(),
        SessionKey::new("wsl:other", &first.key.agent, "first"),
        first.key.clone(),
        SessionKey::new("native", "codex", "first"),
        first.key.clone(),
    ];
    for size in [0, 1, 50, 256, 257, 500] {
        let page = keys.iter().cycle().take(size).cloned().collect::<Vec<_>>();
        for _ in 0..2 {
            let start = std::time::Instant::now();
            let details = store.activity_details(&page).unwrap();
            let badges = store.hygiene_page(&page).unwrap();
            eprintln!("{size} activity and badge rows: {:?}", start.elapsed());
            assert_eq!(details.len(), size);
            assert_eq!(badges.len(), size);
            for ((key, activity), (row, generation)) in page.iter().zip(details).zip(badges) {
                let present = key == &first.key || key == &child.key;
                assert_eq!(activity.fork_child_count, u32::from(key == &first.key));
                assert_eq!(activity.breakdowns.is_some(), present);
                assert_eq!(row.as_ref().map(|row| &row.key), present.then_some(key));
                assert_eq!(generation, present.then_some(1));
            }
        }
    }
}
