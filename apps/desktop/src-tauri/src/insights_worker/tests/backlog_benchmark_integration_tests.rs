//! Time one evidence worker and a Burn Checks report. Discovery supplies
//! synthetic fingerprints so this test never searches installed agent stores.

use super::*;
use serde_json::json;
use std::time::Instant;

#[cfg(target_os = "macos")]
#[path = "../../benchmark_usage.rs"]
mod benchmark_usage;

const NOW: i64 = 1_700_002_000;

fn analyze_fixture(
    _: AgentKind,
    session_id: String,
    _: Option<String>,
    claimed: analysis::ClaimedSource,
    signal: PassSignal,
    writer: Option<Arc<dyn TurnRowStore>>,
    _: Option<String>,
) -> PassFuture {
    Box::pin(async move {
        let input = SessionInput {
            agent: "claude".into(),
            session_id,
            source: RawSource::File(claimed.path.unwrap()),
            source_format: Default::default(),
            fork_parent_session_id: None,
        };
        let mut pass =
            analysis::evidence_pass_with_turn_rows(&[input], &|| signal.observe(), writer);
        pass.source_fingerprint = claimed.fingerprint;
        pass
    })
}

#[tokio::test]
#[ignore = "opt-in synthetic Burn Checks backlog"]
async fn synthetic_burn_check_backlog() {
    let count: usize = std::env::var("ANTIBURN_BENCH_SESSIONS")
        .map(|value| value.parse().unwrap())
        .unwrap_or(100);
    assert!(matches!(count, 100 | 1000 | 5000 | 10000));
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let mut records: Vec<_> = (0..count)
        .map(|index| {
            let mut row = record(&format!("sample-{index:05}"));
            let path = dir.path().join(format!("{index}.jsonl"));
            std::fs::write(&path, lines("sample", 0..32, 0)).unwrap();
            row.source_label = path.to_string_lossy().into_owned();
            row.updated_at_epoch = Some(if index == 0 { NOW - 1 } else { NOW - 2 });
            row
        })
        .collect();
    let agents = crate::agents::evidence_cohort();
    store.upsert_sessions(&records, &agents).unwrap();
    assert_eq!(store.pending_evidence_count(&agents).unwrap(), count);
    let run = |row: &SessionRecord, signal, fence| {
        run_record_pass_with(row, signal, fence, store.clone(), &analyze_fixture)
    };
    let mut edited = None;
    let mut edit_us = None;
    let mut first_us = None;
    #[cfg(target_os = "macos")]
    let cpu = benchmark_usage::process_usage().0;
    let start = Instant::now();
    for completed in 0..=count {
        if completed == count / 4 {
            let active = &mut records[0];
            assert_eq!(
                store.evidence(&active.key).unwrap().unwrap().status,
                EvidenceStatus::Ready
            );
            edited = Some(Instant::now());
            std::fs::write(&active.source_label, lines("sample", 0..40, 0)).unwrap();
            active.source_fingerprint = Some("sv1:edited".into());
            active.updated_at_epoch = Some(NOW);
            store
                .upsert_sessions(std::slice::from_ref(active), &agents)
                .unwrap();
        }
        let published = Mutex::new(None);
        let announce = |key: &SessionKey| *published.lock().unwrap() = Some(key.clone());
        assert!(
            process_next(&store, &|| NOW, &run, &announce, &|_, _| {}, &|| {})
                .await
                .unwrap()
        );
        let key = published
            .into_inner()
            .unwrap()
            .expect("missing publication");
        first_us.get_or_insert_with(|| start.elapsed().as_micros());
        if let Some(edit) = edited
            && key == records[0].key
        {
            edit_us = Some(edit.elapsed().as_micros());
        }
    }
    let drain_us = start.elapsed().as_micros();
    let report_start = Instant::now();
    let result = crate::insights_report::reduce_report_blocking_with_home(
        dir.path(),
        crate::insights_report::ReportRequest {
            environment_key: "native".into(),
            window: antiburn_local::insights::ReportWindow {
                start_epoch: NOW - 3600,
                end_epoch: NOW + 1,
            },
            computed_at_epoch: NOW + 1,
        },
        dir.path(),
    )
    .unwrap();
    let report_us = report_start.elapsed().as_micros();
    let elapsed_us = start.elapsed().as_micros();
    #[cfg(target_os = "macos")]
    let usage = {
        let (end, peak) = benchmark_usage::process_usage();
        json!({"cpuUs": end - cpu, "processPeakRssBytes": peak})
    };
    #[cfg(not(target_os = "macos"))]
    let usage = serde_json::Value::Null;

    assert!(result.evidence_settled);
    assert_eq!(result.report.assessed_sessions as usize, count);
    assert!(edit_us.is_some());
    drop(store);
    let reopened = Store::open(dir.path()).unwrap();
    let backlog = reopened.evidence_backlog_counts("native").unwrap();
    assert_eq!(backlog.pending + backlog.processing, 0);
    let mut turns = 0;
    for (index, session) in records.iter().enumerate() {
        let evidence = reopened.evidence(&session.key).unwrap().unwrap();
        assert_eq!(evidence.status, EvidenceStatus::Ready);
        assert!(evidence.processed_fingerprint == session.source_fingerprint);
        let rows = reopened.published_turn_rows(&session.key).unwrap().unwrap();
        assert_eq!(rows.len(), if index == 0 { 40 } else { 32 });
        turns += rows.len();
    }
    println!(
        "desktop-work {}",
        json!({
            "workload":"evidence", "sessions":count, "turns":turns,
            "assessed":result.report.assessed_sessions, "pending":result.pending_evidence,
            "firstUs":first_us, "editUs":edit_us, "drainUs":drain_us,
            "reportUs":report_us, "elapsedUs":elapsed_us, "usage":usage
        })
    );
}
