use super::*;
use crate::queue::{Delivery, LookupAcceptance, Queue, SourceObservation, SourcePage, now_ms};
use antiburn_cloud_capture::{CaptureSourceKind, Relationship, SourceLocator};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

const ROOT: &str = "scope-0";

async fn setup(
    folders: usize,
    scopes: usize,
    origin: bool,
) -> (tempfile::TempDir, Queue, PolicySnapshot) {
    let temp = tempfile::tempdir().unwrap();
    let queue = Queue::open(temp.path().join("queue.sqlite")).await.unwrap();
    let proposed = choices((0..folders).map(|i| {
        let mut choice = folder(
            &format!("folder-{i}"),
            "personal",
            origin.then_some("github.com/example/project"),
        );
        if let FolderDecision::Approved { source_scopes, .. } = &mut choice.decision {
            *source_scopes = (0..scopes).map(|n| format!("scope-{n}")).collect();
        }
        choice
    }));
    let authority = access(&proposed);
    let policy = queue
        .save_policy(
            &workspace("personal").owner,
            0,
            proposed,
            authority,
            now_ms(),
        )
        .await
        .unwrap();
    assert_eq!(
        policy.approvals.len(),
        scopes * (2 * folders + usize::from(origin))
    );
    (temp, queue, policy)
}

async fn observation(
    queue: &Queue,
    index: usize,
    time: i64,
    format: CaptureSourceKind,
) -> SourceObservation {
    let id = format!("session-{index}");
    let (provider, location) = match format {
        CaptureSourceKind::OpenCodeSqliteV2 => ("opencode", "/synthetic/opencode.db"),
        CaptureSourceKind::PiJsonl => ("pi", "/synthetic/session.jsonl"),
        _ => unreachable!(),
    };
    let source_id = format!("{ROOT}/{provider}/{id}");
    let fence = queue
        .begin_observation(&workspace("personal").owner, &source_id)
        .await
        .unwrap()
        .unwrap();
    let read_at_ms = now_ms();
    let activity = queue
        .record_observed_activity(
            &fence,
            Some(Activity {
                id: "event".into(),
                unix_millis: time,
                first_read_at_ms: read_at_ms,
            }),
            read_at_ms,
        )
        .await
        .unwrap();
    SourceObservation {
        fence,
        source_id,
        locator: SourceLocator {
            format,
            location: location.into(),
            native_session_id: id,
            native_agent_id: None,
            pi_parent_ids: Vec::new(),
            source_scope_id: ROOT.into(),
        },
        source_version: "version".into(),
        verified_no_work: false,
        title_fingerprint: None,
        evidence: SourceEvidence {
            source_scope: ROOT.into(),
            read_at_ms,
            activity,
            routes: vec![RouteEvidence::OwnedCwd(path(&["folder-0"], None))],
            routes_complete: true,
        },
        capture_folders: vec!["/synthetic".into()],
        recorded_cwds: Some(vec!["/synthetic".into()]),
        folder_proofs: Vec::new(),
        pi_origin_cwd: None,
    }
}

fn page(
    revision: i64,
    sequence: i64,
    observations: Vec<SourceObservation>,
    more: bool,
) -> SourcePage {
    SourcePage {
        owner: workspace("personal").owner,
        revision,
        root: ROOT.into(),
        expected_sequence: sequence,
        next_cursor: more.then(|| sequence.to_string()),
        coverage: Coverage {
            discovering: more,
            gaps: Default::default(),
        },
        observations,
    }
}

#[tokio::test]
async fn proved_parent_changes_lookup_and_selection_once_and_keeps_the_old_receipt() {
    let (_temp, queue, policy) = setup(1, 1, false).await;
    let time = now_ms() - 10;
    let mut first = observation(&queue, 0, time, CaptureSourceKind::PiJsonl).await;
    let original = first.lookup_digest().unwrap();
    first.bind_relationship(&Relationship::Unknown).unwrap();
    assert_eq!(first.lookup_digest().unwrap(), original);
    queue
        .restore_acceptances(
            policy.revision,
            vec![LookupAcceptance {
                workspace: workspace("personal"),
                source_id: first.source_id.clone(),
                activity_sha256: original.clone(),
                capture_id: "old".into(),
                source_fingerprint: "a".repeat(64),
            }],
        )
        .await
        .unwrap();
    assert!(queue.verify_lookup(&policy, &mut first).await.unwrap());
    assert_eq!(
        queue
            .submit_source_page(page(policy.revision, 0, vec![first], false))
            .await
            .unwrap()
            .new_deliveries,
        0
    );
    for sequence in 1..=2 {
        let mut read = observation(&queue, 0, time, CaptureSourceKind::PiJsonl).await;
        read.bind_relationship(&Relationship::Child {
            parent_source_id: format!("{ROOT}/pi/parent"),
            proof: "pi-subagents-v1".into(),
        })
        .unwrap();
        assert!(!queue.verify_lookup(&policy, &mut read).await.unwrap());
        let digest = read.lookup_digest().unwrap();
        assert_ne!(digest, original);
        let result = queue
            .submit_source_page(page(policy.revision, sequence, vec![read], false))
            .await
            .unwrap();
        assert_eq!(result.new_deliveries, usize::from(sequence == 1));
        queue
            .read(move |tx| {
                let bytes: Vec<u8> =
                    tx.query_row("SELECT selection FROM sync_deliveries", [], |row| {
                        row.get(0)
                    })?;
                let delivery: Delivery = serde_json::from_slice(&bytes)?;
                assert_eq!(delivery.lookup_digest(), Some(digest));
                assert_eq!(delivery.identity.source_id, format!("{ROOT}/pi/session-0"));
                Ok::<_, PolicyError>(())
            })
            .await
            .unwrap();
    }
    queue
        .read(move |tx| {
            let old: String = tx.query_row(
                "SELECT activity_sha256 FROM sync_lookup_receipts WHERE capture_id = 'old'",
                [],
                |row| row.get(0),
            )?;
            assert_eq!(old, original);
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
}

#[derive(Default)]
struct Samples {
    elapsed: Vec<Duration>,
    grants: usize,
}

impl Samples {
    fn start() -> (Instant, usize) {
        (Instant::now(), DECODED_GRANTS.load(Ordering::Relaxed))
    }

    fn record(&mut self, (start, before): (Instant, usize)) {
        self.elapsed.push(start.elapsed());
        self.grants += DECODED_GRANTS.load(Ordering::Relaxed) - before;
    }

    fn report(mut self, operation: &str) {
        self.elapsed.sort_unstable();
        let n = self.elapsed.len();
        let percentile = |p: usize| self.elapsed[(n * p).div_ceil(100) - 1];
        eprintln!(
            "{operation}: samples={n} p50={:?} p95={:?} grants_decoded={}",
            percentile(50),
            percentile(95),
            self.grants
        );
    }
}

fn query_plans(tx: &Transaction<'_>) -> Result<()> {
    for (name, query) in [
        (
            "revision",
            "SELECT revision FROM cloud_policy_account WHERE owner = ?1",
        ),
        (
            "status",
            "SELECT DISTINCT scope FROM cloud_policy_approval WHERE owner = ?1",
        ),
        (
            "status",
            "SELECT DISTINCT workspace FROM cloud_policy_approval WHERE owner = ?1",
        ),
        (
            "page, lookup, dispatch",
            "SELECT id, workspace, scope, rule, approved_at_ms, folders FROM cloud_policy_approval WHERE owner = ?1 AND scope = ?2 ORDER BY id",
        ),
        (
            "lookup",
            "SELECT EXISTS(SELECT 1 FROM cloud_policy_approval WHERE owner = ?1 AND workspace = ?2)",
        ),
        (
            "dispatch",
            "SELECT evidence FROM sync_delivery_policy WHERE capture_id = ?1",
        ),
    ] {
        let mut statement = tx.prepare(&format!("EXPLAIN QUERY PLAN {query}"))?;
        let mut rows = statement.raw_query();
        while let Some(row) = rows.next()? {
            eprintln!("{name}: {}", row.get::<_, String>(3)?);
        }
    }
    Ok(())
}

/// Run separately so the process-wide decode counter measures this workload only.
#[tokio::test]
#[ignore = "synthetic policy and receipt benchmark; run alone in release mode"]
async fn benchmark_approval_reads_and_5230_restored_sessions() {
    for (folders, scopes, origin) in [(1, 1, false), (100, 128, false), (65, 512, true)] {
        let (_temp, queue, policy) = setup(folders, scopes, origin).await;
        let revision = policy.revision;
        eprintln!(
            "folders={folders} scopes={scopes} grants={}",
            policy.approvals.len()
        );
        queue
            .read(move |tx| {
                query_plans(tx)?;
                let owner = workspace("personal").owner;
                let mut full = Samples::default();
                let mut scoped = Samples::default();
                let mut status = Samples::default();
                let mut revisions = Samples::default();
                for _ in 0..25 {
                    let start = Samples::start();
                    assert_eq!(PolicyStore::revision(tx, &owner)?, revision);
                    revisions.record(start);
                    let start = Samples::start();
                    std::hint::black_box(PolicyStore::load(tx, &owner)?);
                    full.record(start);
                    let start = Samples::start();
                    std::hint::black_box(PolicyStore::load_for_scope(tx, &owner, ROOT)?);
                    scoped.record(start);
                    let start = Samples::start();
                    PolicyStore::approved_workspaces(tx, &owner)?;
                    Queue::policy_progress_in(tx, &owner)?;
                    status.record(start);
                }
                assert_eq!((revisions.grants, status.grants), (0, 0));
                revisions.report("revision");
                full.report("full");
                scoped.report("scoped");
                status.report("status");
                Ok::<_, PolicyError>(())
            })
            .await
            .unwrap();
        if scopes == 512 {
            continue;
        }
        receipt_pages(&queue, &policy).await;
    }
}

async fn receipt_pages(queue: &Queue, policy: &PolicySnapshot) {
    let mut lookup = Samples::default();
    let mut pages = Samples::default();
    let mut sequence = 0;
    let time = now_ms() - 10;
    for start in (0..5230).step_by(8) {
        let mut reads = Vec::new();
        let mut receipts = Vec::new();
        for index in start..(start + 8).min(5230) {
            let mut read =
                observation(queue, index, time, CaptureSourceKind::OpenCodeSqliteV2).await;
            read.source_version.clear();
            let started = Samples::start();
            let routes = queue.lookup_needed(policy, &read).await.unwrap();
            let delivery = queue
                .lookup_delivery(policy, &read, &routes[0])
                .await
                .unwrap()
                .unwrap();
            lookup.record(started);
            assert_eq!(delivery.lookup_digest(), read.lookup_digest());
            receipts.push(LookupAcceptance {
                workspace: routes[0].clone(),
                source_id: read.source_id.clone(),
                activity_sha256: read.lookup_digest().unwrap(),
                capture_id: format!("accepted-{index}"),
                source_fingerprint: "a".repeat(64),
            });
            reads.push(read);
        }
        queue
            .restore_acceptances(policy.revision, receipts)
            .await
            .unwrap();
        for read in &mut reads {
            assert!(queue.verify_lookup(policy, read).await.unwrap());
        }
        let input = page(policy.revision, sequence, reads, start + 8 < 5230);
        let started = Samples::start();
        let result = queue.submit_source_page(input).await.unwrap();
        pages.record(started);
        assert_eq!(result.new_deliveries, 0);
        sequence = result.cursor.sequence;
    }
    assert_eq!((sequence, lookup.elapsed.len()), (654, 5230));
    lookup.report("lookup and selection");
    pages.report("submit page");
    let revision = policy.revision;
    let read = observation(queue, 5230, time, CaptureSourceKind::OpenCodeSqliteV2).await;
    assert_eq!(
        queue
            .submit_source_page(page(revision, sequence, vec![read], false))
            .await
            .unwrap()
            .new_deliveries,
        1
    );
    queue
        .read(move |tx| {
            let selection: Vec<u8> =
                tx.query_row("SELECT selection FROM sync_deliveries", [], |row| {
                    row.get(0)
                })?;
            let delivery: Delivery = serde_json::from_slice(&selection)?;
            let mut dispatch = Samples::default();
            for _ in 0..25 {
                let started = Samples::start();
                assert_eq!(
                    Queue::verified_routes_in(tx, &delivery, true, &[])?,
                    Some(revision)
                );
                dispatch.record(started);
            }
            dispatch.report("dispatch");
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
}
