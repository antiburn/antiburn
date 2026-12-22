use super::*;
use crate::queue::{Delivery, LookupAcceptance, Queue, SourceObservation, SourcePage, now_ms};
use antiburn_cloud_capture::{Candidate, CaptureSourceKind, Limits, SourceLocator, reopen_pi};
use std::sync::atomic::Ordering;
use std::time::{Duration, Instant};

// Exercise the last scope so a linear search cannot stop at the first grant.
const ROOT: &str = "scope-z";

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
            *source_scopes = (1..scopes).map(|n| format!("scope-{n}")).collect();
            source_scopes.insert(ROOT.into());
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
    scoped_observation(queue, ROOT, index, time, format).await
}

async fn scoped_observation(
    queue: &Queue,
    scope: &str,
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
    let source_id = format!("{scope}/{provider}/{id}");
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
            source_scope_id: scope.into(),
        },
        source_version: "version".into(),
        verified_no_work: false,
        title_fingerprint: None,
        evidence: SourceEvidence {
            source_scope: scope.into(),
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
async fn changing_only_the_pi_result_changes_lookup_and_selection_once() {
    use serde_json::json;
    use std::fs;
    let (temp, queue, policy) = setup(1, 1, false).await;
    let root = temp.path().canonicalize().unwrap();
    let parent = root.join("time_parent.jsonl");
    let child = root.join("time_parent/run/run-0/session.jsonl");
    fs::create_dir_all(child.parent().unwrap()).unwrap();
    let header =
        json!({"type":"session","version":3,"id":"session-0","parentSession":parent,"cwd":root});
    let event = json!({"type":"message","id":"owned","parentId":null,"timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"work"}});
    fs::write(&child, format!("{header}\n{event}\n")).unwrap();
    let open = |result_id: &str| {
        let header = json!({"type":"session","version":3,"id":"parent","cwd":root});
        let launch = json!({"type":"message","id":"launch","parentId":null,"message":{"role":"assistant",
            "content":[{"type":"toolCall","name":"subagent","id":"call","arguments":{}}]}});
        let result = json!({"type":"message","id":result_id,"parentId":"launch","message":{
            "role":"toolResult","toolName":"subagent","toolCallId":"call",
            "details":{"runId":"run","results":[{"sessionFile":child,"index":0}]}}});
        fs::write(&parent, format!("{header}\n{launch}\n{result}\n")).unwrap();
        let limits = Limits::default();
        let parent = reopen_pi(&parent, "parent", &limits).unwrap();
        let mut candidate = Candidate::reopen_pi_child(&child, "session-0", &parent, &limits)
            .unwrap()
            .in_source_scope(ROOT)
            .unwrap();
        let (activity, proof) = candidate.activity_with_proof(&limits).unwrap();
        let version = candidate.capture_version(&limits).unwrap();
        let measured = candidate.measure_lookup(&limits, Some(&version)).unwrap();
        assert_eq!(proof, measured.relationship_proof().unwrap());
        (activity, version, proof)
    };
    let (activity, version, old_proof) = open("answer");
    let time = now_ms() - 10;
    let mut first = observation(&queue, 0, time, CaptureSourceKind::PiJsonl).await;
    first.locator.location = child.clone();
    first.locator.pi_parent_ids = vec!["parent".into()];
    first.source_version = version.clone();
    first.bind_relationship(&old_proof).unwrap();
    let original = first.lookup_digest().unwrap();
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
    let (current_activity, current_version, proof) = open("corrected");
    assert_eq!((activity, &version), (current_activity, &current_version));
    assert_eq!(old_proof.relationship(), proof.relationship());
    assert_ne!(old_proof.digest(), proof.digest());
    for sequence in 1..=2 {
        let mut read = observation(&queue, 0, time, CaptureSourceKind::PiJsonl).await;
        read.locator.location = child.clone();
        read.locator.pi_parent_ids = vec!["parent".into()];
        read.source_version = version.clone();
        read.bind_relationship(&proof).unwrap();
        assert!(!queue.verify_lookup(&policy, &mut read).await.unwrap());
        let digest = read.lookup_digest().unwrap();
        assert_ne!(digest, original);
        let result = queue
            .submit_source_page(page(policy.revision, sequence, vec![read], false))
            .await
            .unwrap();
        assert_eq!(result.new_deliveries, usize::from(sequence == 1));
        let proof = proof.clone();
        let old_proof = old_proof.clone();
        queue
            .read(move |tx| {
                let bytes: Vec<u8> =
                    tx.query_row("SELECT selection FROM sync_deliveries", [], |row| {
                        row.get(0)
                    })?;
                let delivery: Delivery = serde_json::from_slice(&bytes)?;
                assert!(delivery.matches_relationship(&proof));
                assert!(!delivery.matches_relationship(&old_proof));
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
            "full",
            "SELECT id, workspace, scope, rule, approved_at_ms, folders
             FROM cloud_policy_approval WHERE owner = ?1 ORDER BY scope, id",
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
            "receipt",
            "SELECT EXISTS (SELECT 1 FROM sync_lookup_receipts
             WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND destination_id = ?4
               AND source_id = ?5 AND membership_generation IS ?6 AND activity_sha256 = ?7
               AND revision = ?8 AND routing_stale = 0)",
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
                assert_eq!(
                    scoped.grants,
                    scoped.elapsed.len() * (2 * folders + usize::from(origin))
                );
                assert_eq!(full.grants, scoped.grants * scopes);
                revisions.report("revision");
                full.report("full");
                scoped.report("scoped");
                status.report("status");
                Ok::<_, PolicyError>(())
            })
            .await
            .unwrap();
        receipt_pages(&queue, &policy).await;
    }
}

#[tokio::test]
async fn lookup_page_preserves_order_and_rechecks_authority_on_each_pass() {
    let (temp, queue, policy) = setup(2, 3, false).await;
    let destination = workspace("personal");
    let time = now_ms() - 10;
    let mut first = observation(&queue, 1, time, CaptureSourceKind::OpenCodeSqliteV2).await;
    let mut skipped = observation(&queue, 2, time, CaptureSourceKind::OpenCodeSqliteV2).await;
    skipped.evidence.activity = None;
    let mut last = observation(&queue, 3, time, CaptureSourceKind::OpenCodeSqliteV2).await;
    for read in [&mut first, &mut skipped, &mut last] {
        read.locator.location = temp.path().join("opencode.db");
        read.capture_folders = vec![temp.path().to_owned()];
        read.recorded_cwds = Some(read.capture_folders.clone());
    }
    let reads = [&first, &skipped, &last];
    let routes = queue.lookup_needed_page(&policy, &reads).await.unwrap();
    assert_eq!(
        routes,
        [vec![destination.clone()], vec![], vec![destination.clone()]]
    );
    queue
        .defer_lookup(
            &destination,
            vec![first.source_id.clone()],
            policy.revision,
            Duration::from_secs(60),
        )
        .await
        .unwrap();
    let deliveries = queue
        .lookup_delivery_page(&policy, &reads, &destination)
        .await
        .unwrap();
    assert!(deliveries[0].is_none() && deliveries[1].is_none());
    assert_eq!(
        deliveries[2].as_ref().unwrap().identity.source_id,
        last.source_id
    );

    let owner = destination.owner.clone();
    queue
        .write(move |tx| Queue::set_paused_in(tx, &owner, true))
        .await
        .unwrap();
    assert!(
        queue
            .lookup_delivery_page(&policy, &reads, &destination)
            .await
            .unwrap()
            .iter()
            .all(Option::is_none)
    );
    let owner = destination.owner.clone();
    queue
        .write(move |tx| Queue::set_paused_in(tx, &owner, false))
        .await
        .unwrap();
    queue
        .save_policy(
            &destination.owner,
            policy.revision,
            Default::default(),
            Default::default(),
            now_ms(),
        )
        .await
        .unwrap();
    assert!(
        queue
            .lookup_delivery_page(&policy, &reads, &destination)
            .await
            .unwrap()
            .iter()
            .all(Option::is_none)
    );
    let mut other = last.clone();
    other.evidence.source_scope = "scope-1".into();
    assert_eq!(
        queue.lookup_needed_page(&policy, &[&first, &other]).await,
        Err(PolicyError::InvalidRecord)
    );
    assert_eq!(
        queue
            .lookup_needed_page(&policy, &[&first; crate::queue::MAX_BATCH_DELIVERIES + 1])
            .await,
        Err(PolicyError::InvalidRecord)
    );
}

#[tokio::test]
async fn final_receipts_keep_previous_checks_and_bind_only_current_matches() {
    let (temp, queue, policy) = setup(1, 2, false).await;
    let time = now_ms() - 10;
    let mut reads = Vec::new();
    for index in 0..3 {
        let mut read = observation(&queue, index, time, CaptureSourceKind::OpenCodeSqliteV2).await;
        read.locator.location = temp.path().join("opencode.db");
        read.capture_folders = vec![temp.path().to_owned()];
        read.recorded_cwds = Some(read.capture_folders.clone());
        reads.push(read);
    }
    reads[1].verified_no_work = true;
    reads[1].source_version.clear();
    queue
        .restore_acceptances(
            policy.revision,
            vec![LookupAcceptance {
                workspace: workspace("personal"),
                source_id: reads[2].source_id.clone(),
                activity_sha256: reads[2].lookup_digest().unwrap(),
                capture_id: "accepted-2".into(),
                source_fingerprint: "a".repeat(64),
            }],
        )
        .await
        .unwrap();
    let mut inputs = reads.iter_mut().collect::<Vec<_>>();
    assert_eq!(
        queue.apply_lookup_page(&policy, &mut inputs).await.unwrap(),
        [false, false, true]
    );
    assert!(!reads[0].verified_no_work);
    assert_eq!(reads[0].source_version, "version");
    assert!(reads[1].verified_no_work && reads[2].verified_no_work);
    assert!(reads[2].source_version.is_empty());

    let next = queue
        .write(move |tx| {
            Queue::extend_folder_scopes_in(
                tx,
                &workspace("personal").owner,
                policy.revision,
                &[("folder-0".into(), workspace("personal"))].into(),
                &["new-project".into()].into(),
            )
        })
        .await
        .unwrap();
    assert_ne!(next.revision, policy.revision);
    let current = queue
        .load_policy(&workspace("personal").owner)
        .await
        .unwrap();
    assert!(!queue.verify_lookup(&current, &mut reads[2]).await.unwrap());
}

#[tokio::test]
async fn reevaluation_routes_only_the_approved_scope_in_a_mixed_page() {
    let temp = tempfile::tempdir().unwrap();
    let queue = Queue::open(temp.path().join("queue.sqlite")).await.unwrap();
    let time = now_ms() - 10;
    for scope in [SCOPE, ROOT] {
        let mut read = scoped_observation(&queue, scope, 0, time, CaptureSourceKind::PiJsonl).await;
        read.locator.location = temp.path().join("session.jsonl");
        read.capture_folders = vec![temp.path().to_owned()];
        read.recorded_cwds = Some(read.capture_folders.clone());
        let mut input = page(0, 0, vec![read], false);
        input.root = scope.into();
        assert_eq!(
            queue
                .submit_source_page(input)
                .await
                .unwrap()
                .new_deliveries,
            0
        );
    }
    let proposed = choices([folder("folder-0", "personal", None)]);
    let authority = access(&proposed);
    queue
        .save_policy(
            &workspace("personal").owner,
            0,
            proposed,
            authority,
            now_ms(),
        )
        .await
        .unwrap();
    assert!(queue.reevaluate_saved_page().await.unwrap());
    let (count, source) = queue
        .read(|tx| {
            Ok::<_, PolicyError>(tx.query_row(
                "SELECT count(*), min(source_id) FROM sync_deliveries",
                [],
                |row| Ok((row.get::<_, usize>(0)?, row.get::<_, String>(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!((count, source), (1, format!("{SCOPE}/pi/session-0")));
}

async fn receipt_pages(queue: &Queue, policy: &PolicySnapshot) {
    let mut routing = Samples::default();
    let mut lookup = Samples::default();
    let mut verification = Samples::default();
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
            let destinations = resolve(policy, &read.evidence);
            routing.record(started);
            assert!(matches!(destinations, Routing::Matched(routes) if routes.len() == 1));
            reads.push(read);
        }
        let inputs = reads.iter().collect::<Vec<_>>();
        let started = Samples::start();
        let routes = queue.lookup_needed_page(policy, &inputs).await.unwrap();
        let destination = &routes[0][0];
        let deliveries = queue
            .lookup_delivery_page(policy, &inputs, destination)
            .await
            .unwrap();
        lookup.record(started);
        assert_eq!(deliveries.len(), reads.len());
        assert_eq!(routes.len(), reads.len());
        for (offset, (read, delivery)) in reads.iter().zip(deliveries).enumerate() {
            assert_eq!(routes[offset], std::slice::from_ref(destination));
            assert_eq!(delivery.unwrap().lookup_digest(), read.lookup_digest());
            receipts.push(LookupAcceptance {
                workspace: destination.clone(),
                source_id: read.source_id.clone(),
                activity_sha256: read.lookup_digest().unwrap(),
                capture_id: format!("accepted-{}", start + offset),
                source_fingerprint: "a".repeat(64),
            });
        }
        queue
            .restore_acceptances(policy.revision, receipts)
            .await
            .unwrap();
        let mut inputs = reads.iter_mut().collect::<Vec<_>>();
        let started = Samples::start();
        let bindings = queue.apply_lookup_page(policy, &mut inputs).await.unwrap();
        verification.record(started);
        assert_eq!(bindings, vec![true; reads.len()]);
        assert!(reads.iter().all(|read| read.verified_no_work));
        let input = page(policy.revision, sequence, reads, start + 8 < 5230);
        let started = Samples::start();
        let result = queue.submit_source_page(input).await.unwrap();
        pages.record(started);
        assert_eq!(result.new_deliveries, 0);
        sequence = result.cursor.sequence;
    }
    assert_eq!(
        (sequence, lookup.elapsed.len(), verification.elapsed.len()),
        (654, 654, 654)
    );
    assert_eq!(routing.grants, 0);
    let grants_per_scope = policy.approvals_for_scope(ROOT).count();
    assert_eq!(lookup.grants, 2 * grants_per_scope * lookup.elapsed.len());
    assert_eq!(
        verification.grants,
        grants_per_scope * verification.elapsed.len()
    );
    assert!(pages.grants <= grants_per_scope * pages.elapsed.len());
    routing.report("resolve");
    lookup.report("lookup and selection per page");
    verification.report("verify restored receipts per page");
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
