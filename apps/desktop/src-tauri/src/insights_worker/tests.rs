use std::sync::atomic::{AtomicBool, AtomicI64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use antiburn_local::analysis::{
    EvidenceSource, EvidenceValue, MemoryTurnRowStore, ProviderIncident, ProviderIncidentKind,
    RawSource, SessionEvidenceAccumulator, SessionInput, SessionProviderEvidence,
    SourceCapabilities, SourceKind, TurnFacts, TurnRowStore,
};

use super::*;
use crate::analytics::ingested_incidents::IngestedIncidentKind;
use crate::store::EvidenceStatus;
use crate::store::{Remediation, RemediationEvidenceGuard, RemediationState};

mod resume_tests;
mod supervision_tests;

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

#[tokio::test]
async fn reserved_live_turns_alternate_source_families_without_projection_work() {
    let journal_turns = AtomicUsize::new(0);
    let file_turns = AtomicUsize::new(0);
    let journal = || async {
        journal_turns.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    };
    let file = || async {
        file_turns.fetch_add(1, Ordering::SeqCst);
        Ok(true)
    };
    let mut next = 0;
    for _ in 0..20 {
        assert!(process_next_live(&mut next, &journal, &file).await.unwrap());
    }
    assert_eq!(journal_turns.load(Ordering::SeqCst), 10);
    assert_eq!(file_turns.load(Ordering::SeqCst), 10);
    let idle = || async { Ok(false) };
    assert!(process_next_live(&mut next, &idle, &file).await.unwrap());
    assert_eq!(file_turns.load(Ordering::SeqCst), 11);
}

fn store() -> Store {
    Store::open_in_memory(std::path::Path::new("/tmp/antiburn-worker-test")).unwrap()
}

fn record(id: &str) -> SessionRecord {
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

fn claim(store: &Store, id: &str, now: i64) -> EvidenceClaim {
    store
        .upsert_sessions(&[record(id)], &crate::agents::evidence_cohort())
        .unwrap();
    store
        .claim_next_evidence(&crate::agents::evidence_cohort(), now, LEASE_SECS)
        .unwrap()
        .unwrap()
}

fn seed_dirty_remediation(store: &Store) {
    let claim = claim(store, "remediation-baseline", 10);
    let source = store.session(&claim.key).unwrap().unwrap();
    let mut pass = published_pass(&source);
    pass.analysis.analyzed_generation = claim.source_generation;
    assert!(apply_outcome(store, &claim, &pass, 10).unwrap().applied);
    let evidence = store.evidence(&claim.key).unwrap().unwrap();
    let guard = RemediationEvidenceGuard {
        environment_key: "native".into(),
        agent: "claude-code".into(),
        session_id: "remediation-baseline".into(),
        source_generation: claim.source_generation,
        published_fence: evidence.published_fence.unwrap(),
        source_fingerprint: Some("sv1:remediation-baseline".into()),
        processed_fingerprint: evidence.processed_fingerprint,
        parser_revision: evidence.parser_revision.unwrap(),
        analyzer_revision: evidence.analyzer_revision.unwrap(),
        evidence_schema_revision: evidence.evidence_schema_revision.unwrap(),
    };
    assert!(store.create_or_reuse_remediation(&Remediation {
        remediation_id: "worker-remediation".into(), target_key: "worker-target".into(),
         environment_key: "native".into(), agent: "claude-code".into(),
         scope_kind: "session".into(), scope_key: "scope".into(), state: RemediationState::Watching,
         origin: "action".into(),
         prompt_group_id: None,
         definition_json: r#"{"version":1,"detector":"unused_skills","canonicalIdentity":"target","sourceFormat":"ClaudeJsonl","workspaceKey":null,"provider":null,"api":null,"oldModel":null,"replacement":null,"physicalTargetKey":null,"verificationMethodRevision":1,"savingsMethodRevision":1,"pricingRevision":null,"oldPricing":null,"replacementPricing":null}"#.into(),
        result_json: r#"{"version":1}"#.into(), created_at_epoch: 10, effective_boundary_ms: Some(10_000),
    }, &[guard]).unwrap().is_some());
}

#[tokio::test]
async fn a_dirty_watch_has_priority_and_a_restart_loses_no_work() {
    let temporary = tempfile::tempdir().unwrap();
    let store = Store::open(temporary.path()).unwrap();
    seed_dirty_remediation(&store);
    store
        .upsert_sessions(
            &[record("priority-evidence")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let passes = AtomicUsize::new(0);
    let runner = |record: &SessionRecord, _: PassSignal, _: i64| {
        passes.fetch_add(1, Ordering::SeqCst);
        let pass = published_pass(record);
        Box::pin(async move { pass }) as PassFuture
    };
    assert!(
        process_next_work(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
            .await
            .unwrap()
    );
    assert_eq!(passes.load(Ordering::SeqCst), 0);
    assert_eq!(
        store
            .remediation("worker-remediation")
            .unwrap()
            .unwrap()
            .evaluated_revision,
        1
    );
    drop(store);

    let restarted = Store::open(temporary.path()).unwrap();
    let no_evidence = |record: &SessionRecord, _: PassSignal, _: i64| {
        let pass = published_pass(record);
        Box::pin(async move { pass }) as PassFuture
    };
    assert!(
        process_next_work(
            &restarted,
            &|| 101,
            &no_evidence,
            &|_| {},
            &|_, _| {},
            &|| {}
        )
        .await
        .unwrap()
    );
    assert_eq!(
        restarted
            .remediation("worker-remediation")
            .unwrap()
            .unwrap()
            .state,
        RemediationState::Watching
    );
}

#[tokio::test]
async fn evidence_and_remediation_work_alternate_when_both_stay_ready() {
    let store = store();
    seed_dirty_remediation(&store);
    store
        .upsert_sessions(
            &[record("fair-evidence")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let passes = AtomicUsize::new(0);
    let runner = |record: &SessionRecord, _: PassSignal, _: i64| {
        passes.fetch_add(1, Ordering::SeqCst);
        let pass = published_pass(record);
        Box::pin(async move { pass }) as PassFuture
    };
    assert!(
        process_next_work(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
            .await
            .unwrap()
    );
    {
        let connection = store.lock();
        connection
            .execute(
                "UPDATE remediation SET dirty_revision = dirty_revision + 1,
                    updated_at_epoch = 101 WHERE remediation_id = 'worker-remediation'",
                [],
            )
            .unwrap();
    }
    assert!(
        process_next_work(&store, &|| 101, &runner, &|_| {}, &|_, _| {}, &|| {})
            .await
            .unwrap()
    );
    assert_eq!(passes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn live_journal_delivery_runs_while_evidence_and_verification_stay_ready() {
    let store = store();
    seed_dirty_remediation(&store);
    let mut source = journal::tests::SyntheticJournal::new(16);
    source.index(&store, "/synthetic");
    journal::tests::SyntheticJournal::enable_live(&store, "/synthetic");
    assert!(journal::tests::run_page(&store, source.source(), 99).await);
    source.result(0);
    source.index(&store, "/synthetic");
    let mut evidence = record("fair-evidence");
    evidence.updated_at_epoch = Some(unix_now() + 1);
    store
        .upsert_sessions(&[evidence], &crate::agents::evidence_cohort())
        .unwrap();
    let journal_source = source.source();
    let passes = AtomicUsize::new(0);
    let runner = |record: &SessionRecord, _: PassSignal, _: i64| {
        passes.fetch_add(1, Ordering::SeqCst);
        let pass = published_pass(record);
        Box::pin(async move { pass }) as PassFuture
    };
    for _ in 0..3 {
        store
            .lock()
            .execute(
                "UPDATE remediation SET dirty_revision = dirty_revision + 1
             WHERE remediation_id = 'worker-remediation'",
                [],
            )
            .unwrap();
        assert!(
            process_next_work_with_journal(
                &store,
                &|| 100,
                &runner,
                &|_| {},
                &|_, _| {},
                &WorkProgress {
                    claimed: &|| {},
                    published: &|| {},
                    source_changed: &|_| {},
                    authorities: Arc::new(tokio::sync::Mutex::new(None)),
                },
                &|| async {
                    Ok(journal::tests::run_page(&store, journal_source.clone(), 100).await)
                },
            )
            .await
            .unwrap()
        );
    }
    assert_eq!(passes.load(Ordering::SeqCst), 1);
    assert!(store.next_dirty_remediation().unwrap().is_some());
    let publications = store
        .native_tool_result_publications_after(0, 10)
        .unwrap()
        .into_iter()
        .filter(|event| event.session.agent == "opencode" && event.payload.is_some())
        .collect::<Vec<_>>();
    assert_eq!(publications.len(), 1);
    assert_eq!(publications[0].live_eligible, Some(true));
}

fn failed_pass(outcome: PassOutcome) -> EvidencePass {
    EvidencePass {
        analysis: analysis::SessionAnalysis::unavailable(),
        source_fingerprint: None,
        evidence: None,
        outcome,
        source_outcomes: Vec::new(),
        tool_result_observations: Vec::new(),
        tool_result_observations_complete: false,
        native_tool_result_source_format: None,
    }
}

#[test]
fn source_refresh_uses_local_discovery_only() {
    assert_eq!(
        local_source_refresh_agent(&SessionKey::new("native", "opencode", "session")),
        Some(AgentKind::OpenCode)
    );
    assert!(local_source_refresh_agent(&SessionKey::new("native", "unknown", "session")).is_none());
    assert!(
        local_source_refresh_agent(&SessionKey::new("ssh:host", "claude-code", "session"))
            .is_none()
    );
}

#[tokio::test]
async fn source_refresh_follows_only_a_committed_retry() {
    for superseded in [false, true] {
        let store = store();
        let session = record("refresh-after-retry");
        let agents = crate::agents::evidence_cohort();
        store
            .upsert_sessions(std::slice::from_ref(&session), &agents)
            .unwrap();
        let runner = |record: &SessionRecord, _: PassSignal, _: i64| -> PassFuture {
            if superseded {
                let mut updated = record.clone();
                updated.activity_cursor = "new".into();
                store.upsert_sessions(&[updated], &agents).unwrap();
            }
            Box::pin(async { failed_pass(PassOutcome::SourceChanged) })
        };
        let refreshes = AtomicUsize::new(0);
        let refresh = |key: &SessionKey| {
            let row = store.evidence(key).unwrap().unwrap();
            assert_eq!(
                row.next_attempt_at_epoch,
                Some(100 + crate::scan::TICK.as_secs() as i64)
            );
            refreshes.fetch_add(1, Ordering::SeqCst);
        };
        assert!(
            process_next_with_progress(
                &store,
                &|| 100,
                &runner,
                &|_| {},
                &|_, _| {},
                &WorkProgress {
                    claimed: &|| {},
                    published: &|| {},
                    source_changed: &refresh,
                    authorities: Arc::new(tokio::sync::Mutex::new(None)),
                },
            )
            .await
            .unwrap()
        );
        assert_eq!(refreshes.load(Ordering::SeqCst), usize::from(!superseded));
    }
}

fn published_pass(record: &SessionRecord) -> EvidencePass {
    let store: Arc<dyn TurnRowStore> =
        MemoryTurnRowStore::new("claude", record.key.session_id.clone());
    let mut pass = analysis::evidence_pass_with_turn_rows(
        &[SessionInput { agent: "claude".into(),
        session_id: record.key.session_id.clone(),
        source: RawSource::Jsonl(
            r#"{"type":"assistant","timestamp":100,"message":{"id":"m","role":"assistant","model":"claude-opus-4-6","usage":{"input_tokens":2,"output_tokens":3},"content":[]}}
        "#
            .into(),
        ),
        fork_parent_session_id: None, source_format: Default::default() }],
        &|| false,
        Some(store),
    );
    pass.source_fingerprint = record
        .source_fingerprint
        .clone()
        .or_else(|| Some(analysis::MISSING_FINGERPRINT.into()));
    pass.analysis.fingerprint = record
        .source_fingerprint
        .clone()
        .unwrap_or_else(|| analysis::MISSING_FINGERPRINT.into());
    pass
}

#[test]
fn projection_publication_leaves_native_file_results_to_delivery() {
    let store = store();
    let claim = claim(&store, "native-result-publication", 100);
    let record = store.session(&claim.key).unwrap().unwrap();
    let mut pass = published_pass(&record);
    pass.analysis.analyzed_generation = claim.source_generation;
    pass.native_tool_result_source_format =
        Some(antiburn_local::analysis::SourceFormat::ClaudeJsonl);
    pass.tool_result_observations = vec![antiburn_local::analysis::ToolResultObservation {
        facts: None,
        outcome: None,
        provider_executed: None,
        context: None,
        source_format: antiburn_local::analysis::SourceFormat::ClaudeJsonl,
        session_id: claim.key.session_id.clone(),
        record_id: Some("assistant-message".into()),
        call_id: Some("tool-call".into()),
        result_id: Some("tool-result".into()),
        position: antiburn_local::analysis::ToolResultPosition::Jsonl {
            record_index: 1,
            item_index: 0,
        },
        revision: 1,
        change: antiburn_local::analysis::ToolResultChange::Update,
        tool_name: Some("Bash".into()),
        tool_category: Some(antiburn_local::analysis::ToolCategory::Bash),
        arguments: Some(serde_json::json!({"command": "false"})),
        content: Some("command failed".into()),
        status: antiburn_local::analysis::ToolResultStatus::Error,
        finality: true,
        completeness: antiburn_local::analysis::ToolResultCompleteness::Complete,
    }];

    assert!(apply_outcome(&store, &claim, &pass, 100).unwrap().applied);
    let publications = store.native_tool_result_publications_after(0, 10).unwrap();
    assert!(publications.is_empty());
    assert!(
        store
            .native_tool_results_current(&claim.key)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        store.evidence(&claim.key).unwrap().unwrap().status,
        EvidenceStatus::Ready
    );
}

#[test]
fn publication_keeps_the_configuration_attribution_prepared_by_the_worker() {
    let store = store();
    let claim = claim(&store, "prepared-attribution", 100);
    let record = store.session(&claim.key).unwrap().unwrap();
    let mut pass = published_pass(&record);
    pass.analysis.analyzed_generation = claim.source_generation;
    let attribution = crate::remediation::PublicationConfigAttribution {
        model: Some((
            "synthetic-target".into(),
            "project".into(),
            "prepared-model".into(),
        )),
        ..Default::default()
    };
    assert!(
        apply_outcome_with_attribution(&store, &claim, &pass, 100, Some(&attribution))
            .unwrap()
            .applied
    );
    let model: String = store.lock().query_row(
        "SELECT effective_model FROM session_evidence WHERE session_id = 'prepared-attribution'",
        [], |row| row.get(0),
    ).unwrap();
    assert_eq!(model, "prepared-model");
}

/// Like [`published_pass`], but for a generic-JSONL agent (Copilot):
/// `capabilities_for_vendor` maps it to `SourceCapabilities::generic()`
/// (every field unset), so this exercises the real GENERIC-adapter path
/// a widened-cohort worker pass now takes for an uncharacterized vendor.
fn generic_published_pass(record: &SessionRecord) -> EvidencePass {
    let store: Arc<dyn TurnRowStore> =
        MemoryTurnRowStore::new("copilot", record.key.session_id.clone());
    let mut pass = analysis::evidence_pass_with_turn_rows(
        &[SessionInput {
            agent: "copilot".into(),
            session_id: record.key.session_id.clone(),
            source: RawSource::Jsonl(
                r#"{"role":"user","content":"hi"}
        {"role":"assistant","content":"hello","usage":{"prompt_tokens":2,"completion_tokens":3}}
        "#
                .into(),
            ),
            fork_parent_session_id: None,
            source_format: Default::default(),
        }],
        &|| false,
        Some(store),
    );
    pass.source_fingerprint = record
        .source_fingerprint
        .clone()
        .or_else(|| Some(analysis::MISSING_FINGERPRINT.into()));
    pass.analysis.fingerprint = record
        .source_fingerprint
        .clone()
        .unwrap_or_else(|| analysis::MISSING_FINGERPRINT.into());
    pass
}

async fn captured_signal(slot: &Mutex<Option<PassSignal>>) -> PassSignal {
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if let Some(signal) = slot.lock().unwrap().clone() {
                break signal;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the pass receives its signal")
}

async fn wait_until(mut condition: impl FnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(1), async {
        while !condition() {
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
    })
    .await
    .expect("the worker reaches the expected state");
}

fn evidence_with(capabilities: SourceCapabilities) -> SessionEvidence {
    SessionEvidenceAccumulator::new(EvidenceSource {
        agent: "claude".to_owned(),
        session_id: "caps".to_owned(),
        kind: SourceKind::File,
        capabilities,
    })
    .evidence(&TurnFacts::default())
}

fn no_capabilities() -> SourceCapabilities {
    SourceCapabilities {
        source_format: antiburn_local::analysis::SourceFormat::Uncharacterized,
        request_context_tokens: false,
        cache_write_tokens: false,
        timestamps_and_order: false,
        tool_invocations: false,
        skill_inventory: false,
        mcp_inventory: false,
        tool_definitions: false,
        model_identity: false,
        token_classes: false,
        reasoning_effort_tier: false,
        fast_tier: false,
        service_tier: false,
        subagent_relationships: false,
        subagent_models: false,
        compaction_boundaries: false,
        thread_identity: false,
        record_identity: false,
        linear_record_order: false,
        quota_incidents: false,
        provider_incidents: false,
        harness_version: false,
        repeated_context_accounting: None,
    }
}

#[tokio::test]
async fn unknown_store_slug_is_rejected_instead_of_routing_to_claude() {
    let mut unknown = record("unknown");
    unknown.key.agent = "unknown-agent".to_owned();

    let pass = run_record_pass(&unknown, PassSignal::new(), 1, store()).await;

    assert_eq!(pass.outcome, PassOutcome::Unsupported);
    assert!(pass.evidence.is_none());
    assert!(pass.analysis.metrics.is_none());
}

#[test]
fn published_status_requires_a_surviving_detector_prerequisite() {
    for capabilities in [
        SourceCapabilities::claude(),
        SourceCapabilities::codex(),
        SourceCapabilities::opencode(),
        SourceCapabilities::opencode_v2(),
        SourceCapabilities::pi(),
    ] {
        assert_eq!(
            published_status(&evidence_with(capabilities)),
            PublishedEvidence::Ready
        );
    }
    assert_eq!(
        published_status(&evidence_with(no_capabilities())),
        PublishedEvidence::Unsupported
    );
    for source_format in [
        antiburn_local::analysis::SourceFormat::ClaudeJsonl,
        antiburn_local::analysis::SourceFormat::CodexRolloutJsonl,
        antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1,
        antiburn_local::analysis::SourceFormat::PiV3Jsonl,
        antiburn_local::analysis::SourceFormat::CursorCliAgentJsonl,
        antiburn_local::analysis::SourceFormat::CursorCliStoreDb,
        antiburn_local::analysis::SourceFormat::CursorChatStoreDb,
        antiburn_local::analysis::SourceFormat::CursorIdeComposer,
        antiburn_local::analysis::SourceFormat::AntigravityBrainJsonl,
        antiburn_local::analysis::SourceFormat::AntigravitySqlite,
    ] {
        let capabilities = SourceCapabilities {
            source_format,
            ..no_capabilities()
        };
        assert_eq!(
            published_status(&evidence_with(capabilities)),
            PublishedEvidence::Unsupported,
            "{source_format:?} cannot replace missing detector prerequisites"
        );
    }
}

#[test]
fn a_capability_free_source_publishes_as_unsupported() {
    let store = store();
    let claim = claim(&store, "unsupported-caps", 100);
    let source = store.session(&claim.key).unwrap().unwrap();
    let mut published = published_pass(&source);
    published.analysis.analyzed_generation = claim.source_generation;
    // Replace the whole evidence value rather than only its
    // `capabilities` field: every fact this session's evidence
    // already carries (`context`, `models`, ...) was derived from
    // the real Claude capability set the fixture streamed under,
    // and swapping only the `capabilities` field afterward leaves
    // that already-derived evidence untouched.
    published.evidence = Some(evidence_with(no_capabilities()));

    assert!(
        apply_outcome(&store, &claim, &published, 100)
            .unwrap()
            .applied
    );
    assert_eq!(
        store.evidence(&claim.key).unwrap().unwrap().status,
        EvidenceStatus::Unsupported
    );
}

/// Rows of superseded passes go before the pass starts, so publication does
/// not delete them in one long transaction.
#[tokio::test]
async fn a_claim_clears_superseded_rows_before_its_pass_starts() {
    let store = Arc::new(store());
    store
        .upsert_sessions(&[record("leftovers")], &crate::agents::evidence_cohort())
        .unwrap();
    let key = SessionKey::new("native", "claude-code", "leftovers");
    {
        let connection = store.lock();
        for fence in 1..=3 {
            for turn in 0..2_000 {
                connection
                    .execute(
                        "INSERT INTO turn (
                            environment_key, agent, session_id, claim_fence, thread_id,
                            turn_index, scope, role, source_key, input_tokens,
                            cache_read_tokens, cache_write_tokens, output_tokens,
                            is_compaction_boundary
                         ) VALUES ('native', 'claude-code', 'leftovers', ?1, 't', ?2,
                            'main', 'user', 's', 0, 0, 0, 0, 0)",
                        rusqlite::params![-fence, turn],
                    )
                    .unwrap();
            }
        }
    }
    let seen = Arc::new(AtomicI64::new(-1));
    let pass_seen = Arc::clone(&seen);
    let pass_store = Arc::clone(&store);
    let runner = move |_: &SessionRecord, _: PassSignal, _: i64| {
        let rows: i64 = pass_store
            .lock()
            .query_row("SELECT COUNT(*) FROM turn", [], |row| row.get(0))
            .unwrap();
        pass_seen.store(rows, Ordering::SeqCst);
        Box::pin(async { failed_pass(PassOutcome::SourceMissing) }) as PassFuture
    };

    assert!(
        process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
            .await
            .unwrap()
    );
    assert_eq!(seen.load(Ordering::SeqCst), 0);
    assert!(store.evidence(&key).unwrap().is_some());
}

/// A completed removal still requires the original claim.
#[tokio::test]
async fn an_empty_final_batch_rejects_a_superseded_claim() {
    let store = store();
    let claim = claim(&store, "empty-final-batch", 100);
    let now = 100 + LEASE_SECS + 1;
    let replacement = store
        .claim_next_evidence(&["claude-code"], now, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert_ne!(replacement.claim_fence, claim.claim_fence);
    assert!(
        !clear_claim_leftovers(&store, &claim, &move || now)
            .await
            .unwrap()
    );
}

/// A removal error permits the pass only while its claim is current.
#[tokio::test]
async fn a_cleanup_error_checks_the_original_claim() {
    let store = store();
    let claim = claim(&store, "cleanup-error", 100);
    store
        .lock()
        .execute_batch(
            "INSERT INTO turn (
                environment_key, agent, session_id, claim_fence, thread_id,
                turn_index, scope, role, source_key, input_tokens,
                cache_read_tokens, cache_write_tokens, output_tokens,
                is_compaction_boundary
             ) VALUES ('native', 'claude-code', 'cleanup-error', -1, 't', 0,
                'main', 'user', 's', 0, 0, 0, 0, 0);
             CREATE TEMP TRIGGER reject_leftover_delete BEFORE DELETE ON turn
             BEGIN SELECT RAISE(ABORT, 'cleanup error'); END;",
        )
        .unwrap();
    assert!(store.clear_leftover_batch(&claim.key).is_err());
    assert!(
        clear_claim_leftovers(&store, &claim, &|| 100)
            .await
            .unwrap()
    );

    let now = 100 + LEASE_SECS + 1;
    let replacement = store
        .claim_next_evidence(&["claude-code"], now, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert_ne!(replacement.claim_fence, claim.claim_fence);
    assert!(
        !clear_claim_leftovers(&store, &claim, &move || now)
            .await
            .unwrap()
    );
}

/// A superseded claim stops cleanup with rows still waiting for removal.
#[tokio::test(start_paused = true)]
async fn a_claim_lost_during_the_removal_stops_it() {
    let store = store();
    store
        .upsert_sessions(&[record("removal-lost")], &crate::agents::evidence_cohort())
        .unwrap();
    let claim = store
        .claim_next_evidence(&["claude-code"], 100, 60)
        .unwrap()
        .unwrap();
    {
        let connection = store.lock();
        for turn in 0..32 {
            connection
                .execute(
                    "INSERT INTO turn (
                        environment_key, agent, session_id, claim_fence, thread_id,
                        turn_index, scope, role, source_key, input_tokens,
                            cache_read_tokens, cache_write_tokens, output_tokens,
                            is_compaction_boundary
                     ) VALUES ('native', 'claude-code', 'removal-lost', -1, 't', ?1,
                        'main', 'user', 's', 0, 0, 0, 0, 0)",
                    [turn],
                )
                .unwrap();
        }
    }
    let mut batches = 0;
    let held = clear_claim_leftovers_with(&store, &claim, &|| 200, || {
        let first_batch = batches == 0;
        batches += 1;
        let (store, claim) = (&store, &claim);
        async move {
            let batch = store.clear_leftover_batch_within(&claim.key, Duration::ZERO)?;
            if first_batch {
                assert!(batch.more);
                let replacement = store
                    .claim_next_evidence(&["claude-code"], 200, 60)?
                    .expect("replace the expired claim after the first batch commits");
                assert!(replacement.claim_fence > claim.claim_fence);
                tokio::time::advance(lease_renew_interval()).await;
            }
            Ok(batch.more)
        }
    })
    .await
    .unwrap();
    assert!(!held);
    assert_eq!(batches, 1);
    let remaining: i64 = store
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM turn WHERE claim_fence = -1",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert!((1..32).contains(&remaining));
}

/// A renewal error releases the claim for retry without running analysis.
#[tokio::test]
async fn a_pre_pass_renewal_error_retries_without_counting_an_attempt() {
    let store = store();
    let target = record("pre-pass-renewal-error");
    store
        .upsert_sessions(
            std::slice::from_ref(&target),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .lock()
        .execute_batch(
            "CREATE TEMP TRIGGER reject_renewal BEFORE UPDATE OF lease_expires_at_epoch
             ON session_evidence WHEN OLD.status = 'processing' AND NEW.status = 'processing'
             BEGIN SELECT RAISE(ABORT, 'synthetic renewal error'); END;",
        )
        .unwrap();
    let ran = AtomicBool::new(false);
    let runner = |_: &SessionRecord, _: PassSignal, _: i64| {
        ran.store(true, Ordering::SeqCst);
        Box::pin(async { failed_pass(PassOutcome::SourceMissing) }) as PassFuture
    };
    assert!(
        process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
            .await
            .unwrap()
    );
    assert!(!ran.load(Ordering::SeqCst));

    let evidence = store.evidence(&target.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Pending);
    assert_eq!(evidence.retry_count, 0);
    assert_eq!(evidence.lease_expires_at_epoch, None);
    assert_eq!(evidence.next_attempt_at_epoch, Some(100 + backoff_secs(0)));
    assert_eq!(
        evidence.last_error.as_deref(),
        Some("worker-pre-pass-check-failed")
    );
}

/// A generic session must complete through the normal terminal path.
#[tokio::test]
async fn a_generic_agent_session_completes_terminally_through_process_next() {
    let store = store();
    let mut copilot_record = record("generic-terminal");
    copilot_record.key.agent = "copilot".to_owned();
    store
        .upsert_sessions(&[copilot_record], &crate::agents::evidence_cohort())
        .unwrap();
    let runner = |record: &SessionRecord, _: PassSignal, _: i64| {
        let pass = generic_published_pass(record);
        Box::pin(async move { pass }) as PassFuture
    };

    let processed = process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
        .await
        .unwrap();
    assert!(processed);

    let key = SessionKey::new("native", "copilot", "generic-terminal");
    let evidence = store.evidence(&key).unwrap().unwrap();
    assert_eq!(
        evidence.status,
        EvidenceStatus::Ready,
        "a parsed source publishes ready evidence, not a stuck processing claim"
    );
    assert_ne!(evidence.status, EvidenceStatus::Processing);
}

#[test]
fn backoff_grows_and_saturates() {
    let values: Vec<_> = (0..12).map(backoff_secs).collect();
    assert_eq!(values[0], BACKOFF_BASE_SECS);
    assert!(values.windows(2).all(|pair| pair[0] <= pair[1]));
    assert_eq!(*values.last().unwrap(), BACKOFF_MAX_SECS);
}

#[test]
fn a_repeatedly_changing_transcript_backs_off_without_spinning() {
    let store = store();
    let mut now = 100;
    for attempt in 0..3 {
        let claim = if attempt == 0 {
            claim(&store, "changing", now)
        } else {
            store
                .claim_next_evidence(&crate::agents::evidence_cohort(), now, LEASE_SECS)
                .unwrap()
                .unwrap()
        };
        assert!(
            apply_outcome(
                &store,
                &claim,
                &failed_pass(PassOutcome::SourceChanged),
                now
            )
            .unwrap()
            .applied
        );
        let row = store.evidence(&claim.key).unwrap().unwrap();
        assert_eq!(row.status, EvidenceStatus::Pending);
        assert!(row.next_attempt_at_epoch.unwrap() > now);
        now = row.next_attempt_at_epoch.unwrap();
    }
}

#[test]
fn source_changed_leaves_both_stored_projections_untouched() {
    let store = store();
    let first = claim(&store, "unchanged-projections", 100);
    let source = store.session(&first.key).unwrap().unwrap();
    let mut published = published_pass(&source);
    published.analysis.analyzed_generation = first.source_generation;
    assert!(
        apply_outcome(&store, &first, &published, 100)
            .unwrap()
            .applied
    );
    let analysis_before = store.analysis(&first.key).unwrap().unwrap();
    let evidence_before = store.evidence(&first.key).unwrap().unwrap();
    let mut changed = source;
    changed.source_fingerprint = Some("sv1:changed".into());
    store
        .upsert_sessions(&[changed], &crate::agents::evidence_cohort())
        .unwrap();
    let second = store
        .claim_next_evidence(&crate::agents::evidence_cohort(), 101, LEASE_SECS)
        .unwrap()
        .unwrap();

    assert!(
        apply_outcome(
            &store,
            &second,
            &failed_pass(PassOutcome::SourceChanged),
            101,
        )
        .unwrap()
        .applied
    );
    assert_eq!(
        store.analysis(&first.key).unwrap().unwrap(),
        analysis_before
    );
    let evidence_after = store.evidence(&first.key).unwrap().unwrap();
    assert_eq!(evidence_after.evidence_json, evidence_before.evidence_json);
    assert_eq!(evidence_after.status, EvidenceStatus::Pending);
    assert_eq!(evidence_after.retry_count, 1);
    assert_eq!(
        evidence_after.next_attempt_at_epoch,
        Some(101 + crate::scan::TICK.as_secs() as i64)
    );
}

#[tokio::test]
async fn a_hot_source_does_not_starve_a_stable_session() {
    let store = store();
    let hot = claim(&store, "hot", 100);
    apply_outcome(&store, &hot, &failed_pass(PassOutcome::SourceChanged), 100).unwrap();
    store
        .upsert_sessions(&[record("stable")], &crate::agents::evidence_cohort())
        .unwrap();
    let next = store
        .claim_next_evidence(&crate::agents::evidence_cohort(), 101, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert_eq!(next.key.session_id, "stable");
}

#[test]
fn claim_next_evidence_by_recency_prefers_the_most_recently_active_session() {
    let store = store();
    store
        .upsert_sessions(
            &[
                SessionRecord {
                    updated_at_epoch: Some(50),
                    ..record("old")
                },
                SessionRecord {
                    updated_at_epoch: Some(500),
                    ..record("new")
                },
                SessionRecord {
                    updated_at_epoch: None,
                    ..record("unknown-activity")
                },
            ],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();

    let first = store
        .claim_next_evidence_by_recency(&crate::agents::evidence_cohort(), 1_000, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert_eq!(first.key.session_id, "new");

    let second = store
        .claim_next_evidence_by_recency(&crate::agents::evidence_cohort(), 1_000, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert_eq!(second.key.session_id, "old");

    // Unknown activity never jumps ahead of a known one: it claims last.
    let third = store
        .claim_next_evidence_by_recency(&crate::agents::evidence_cohort(), 1_000, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert_eq!(third.key.session_id, "unknown-activity");
}

#[test]
fn an_un_stat_able_source_stops_being_claimed() {
    let store = store();
    let claim = claim(&store, "missing", 100);
    apply_outcome(
        &store,
        &claim,
        &failed_pass(PassOutcome::SourceMissing),
        100,
    )
    .unwrap();
    let row = store.evidence(&claim.key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Failed);
    assert_eq!(row.next_attempt_at_epoch, None);
    assert!(
        store
            .claim_next_evidence(&crate::agents::evidence_cohort(), 101, LEASE_SECS)
            .unwrap()
            .is_none()
    );
}

#[test]
fn an_unsupported_pass_is_terminal_at_once() {
    let store = store();
    let claim = claim(&store, "unsupported", 100);
    apply_outcome(&store, &claim, &failed_pass(PassOutcome::Unsupported), 100).unwrap();
    let row = store.evidence(&claim.key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Failed);
    assert!(store.analysis(&claim.key).unwrap().is_none());
    assert!(row.evidence_json.is_none());
}

#[test]
fn an_unreadable_source_is_terminal_after_the_attempt_cap() {
    let store = store();
    let mut now = 100;
    for attempt in 0..=MAX_EVIDENCE_ATTEMPTS {
        let claim = if attempt == 0 {
            claim(&store, "unreadable", now)
        } else {
            store
                .claim_next_evidence(&crate::agents::evidence_cohort(), now, LEASE_SECS)
                .unwrap()
                .unwrap()
        };
        apply_outcome(
            &store,
            &claim,
            &failed_pass(PassOutcome::Unreadable(UnreadableReason::AdapterFailed)),
            now,
        )
        .unwrap();
        let row = store.evidence(&claim.key).unwrap().unwrap();
        if attempt == MAX_EVIDENCE_ATTEMPTS {
            assert_eq!(row.status, EvidenceStatus::Failed);
        } else {
            assert_eq!(row.status, EvidenceStatus::Pending);
            now = row.next_attempt_at_epoch.unwrap();
        }
    }
}

#[test]
fn a_cancelled_pass_does_not_consume_a_retry() {
    let store = store();
    let claim = claim(&store, "cancelled", 100);
    apply_outcome(
        &store,
        &claim,
        &failed_pass(PassOutcome::Unreadable(UnreadableReason::Cancelled)),
        100,
    )
    .unwrap();
    let row = store.evidence(&claim.key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Pending);
    assert_eq!(row.retry_count, 0);
    assert_eq!(
        row.last_error.as_deref(),
        Some("source-unreadable:cancelled")
    );
}

#[test]
fn an_unreadable_last_error_carries_the_reason_suffix() {
    let store = store();
    let claim = claim(&store, "no-events", 100);
    apply_outcome(
        &store,
        &claim,
        &failed_pass(PassOutcome::Unreadable(UnreadableReason::NoEvents)),
        100,
    )
    .unwrap();
    let row = store.evidence(&claim.key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Pending);
    assert_eq!(row.retry_count, 1);
    assert_eq!(
        row.last_error.as_deref(),
        Some("source-unreadable:no-events")
    );
}

#[test]
fn a_newer_pending_generation_preserves_the_last_payload() {
    let store = store();
    let claim = claim(&store, "payload", 100);
    let source = store.session(&claim.key).unwrap().unwrap();
    let mut published = published_pass(&source);
    published.analysis.analyzed_generation = claim.source_generation;
    assert!(
        apply_outcome(&store, &claim, &published, 100)
            .unwrap()
            .applied
    );
    let payload = store.evidence(&claim.key).unwrap().unwrap().evidence_json;
    let mut next = record("payload");
    next.source_fingerprint = Some("sv1:payload-next".into());
    store
        .upsert_sessions(&[next], &crate::agents::evidence_cohort())
        .unwrap();
    assert_eq!(
        store.evidence(&claim.key).unwrap().unwrap().evidence_json,
        payload
    );
}

#[test]
fn a_restart_loses_no_pending_work() {
    let store = store();
    let first = claim(&store, "restart", 100);
    let reclaimed = store
        .claim_next_evidence(&crate::agents::evidence_cohort(), 401, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert_eq!(reclaimed.key, first.key);
    assert!(reclaimed.claim_fence > first.claim_fence);
}

#[test]
fn an_active_session_is_claimable_at_once() {
    let store = store();
    let mut active = record("active");
    active.updated_at_epoch = Some(100);
    store
        .upsert_sessions(&[active], &crate::agents::evidence_cohort())
        .unwrap();
    assert!(
        store
            .claim_next_evidence(&crate::agents::evidence_cohort(), 100, LEASE_SECS)
            .unwrap()
            .is_some()
    );
}

#[tokio::test]
async fn progress_renews_the_lease() {
    let store = Arc::new(store());
    store
        .upsert_sessions(&[record("progress")], &crate::agents::evidence_cohort())
        .unwrap();
    let clock = Arc::new(AtomicI64::new(100));
    let signal = Arc::new(Mutex::new(None::<PassSignal>));
    let release = Arc::new(Notify::new());
    let task_store = Arc::clone(&store);
    let task_clock = Arc::clone(&clock);
    let task_signal = Arc::clone(&signal);
    let task_release = Arc::clone(&release);
    let task = tokio::spawn(async move {
        let runner = move |_: &SessionRecord, pass_signal: PassSignal, _: i64| {
            *task_signal.lock().unwrap() = Some(pass_signal);
            let release = Arc::clone(&task_release);
            Box::pin(async move {
                release.notified().await;
                failed_pass(PassOutcome::SourceMissing)
            }) as PassFuture
        };
        process_next(
            &task_store,
            &move || task_clock.load(Ordering::SeqCst),
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {},
        )
        .await
        .unwrap()
    });
    let pass_signal = captured_signal(&signal).await;
    let key = SessionKey::new("native", "claude-code", "progress");

    assert!(!pass_signal.observe());
    clock.store(160, Ordering::SeqCst);
    wait_until(|| {
        store
            .evidence(&key)
            .unwrap()
            .unwrap()
            .lease_expires_at_epoch
            == Some(460)
    })
    .await;
    assert!(!pass_signal.observe());
    clock.store(220, Ordering::SeqCst);
    wait_until(|| {
        store
            .evidence(&key)
            .unwrap()
            .unwrap()
            .lease_expires_at_epoch
            == Some(520)
    })
    .await;

    release.notify_one();
    assert!(task.await.unwrap());
}

#[tokio::test]
async fn a_stalled_pass_stops_renewing() {
    let store = Arc::new(store());
    store
        .upsert_sessions(&[record("stalled")], &crate::agents::evidence_cohort())
        .unwrap();
    let clock = Arc::new(AtomicI64::new(100));
    let entered = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Notify::new());
    let task_store = Arc::clone(&store);
    let task_clock = Arc::clone(&clock);
    let task_entered = Arc::clone(&entered);
    let task_release = Arc::clone(&release);
    let task = tokio::spawn(async move {
        let runner = move |_: &SessionRecord, _: PassSignal, _: i64| {
            task_entered.store(true, Ordering::SeqCst);
            let release = Arc::clone(&task_release);
            Box::pin(async move {
                release.notified().await;
                failed_pass(PassOutcome::SourceMissing)
            }) as PassFuture
        };
        process_next(
            &task_store,
            &move || task_clock.load(Ordering::SeqCst),
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {},
        )
        .await
        .unwrap()
    });
    wait_until(|| entered.load(Ordering::SeqCst)).await;
    let key = SessionKey::new("native", "claude-code", "stalled");
    let first = store.evidence(&key).unwrap().unwrap();

    clock.store(160, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        store
            .evidence(&key)
            .unwrap()
            .unwrap()
            .lease_expires_at_epoch,
        Some(100 + LEASE_SECS)
    );
    clock.store(401, Ordering::SeqCst);
    let reclaimed = store
        .claim_next_evidence(&crate::agents::evidence_cohort(), 401, LEASE_SECS)
        .unwrap()
        .unwrap();
    assert!(reclaimed.claim_fence > first.claim_fence);

    release.notify_one();
    assert!(task.await.unwrap());
}

#[tokio::test]
async fn a_lost_renewal_cancels_without_a_post_claim_write() {
    let store = Arc::new(store());
    store
        .upsert_sessions(&[record("lost")], &crate::agents::evidence_cohort())
        .unwrap();
    let clock = Arc::new(AtomicI64::new(100));
    let signal = Arc::new(Mutex::new(None::<PassSignal>));
    let release = Arc::new(Notify::new());
    let task_store = Arc::clone(&store);
    let task_clock = Arc::clone(&clock);
    let task_signal = Arc::clone(&signal);
    let task_release = Arc::clone(&release);
    let task = tokio::spawn(async move {
        let runner = move |_: &SessionRecord, pass_signal: PassSignal, _: i64| {
            *task_signal.lock().unwrap() = Some(pass_signal);
            let release = Arc::clone(&task_release);
            Box::pin(async move {
                release.notified().await;
                failed_pass(PassOutcome::SourceMissing)
            }) as PassFuture
        };
        process_next(
            &task_store,
            &move || task_clock.load(Ordering::SeqCst),
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {},
        )
        .await
        .unwrap()
    });
    let pass_signal = captured_signal(&signal).await;
    let key = SessionKey::new("native", "claude-code", "lost");
    let successor = store
        .claim_next_evidence(&crate::agents::evidence_cohort(), 401, LEASE_SECS)
        .unwrap()
        .unwrap();
    let before = store.evidence(&key).unwrap().unwrap();

    assert!(!pass_signal.observe());
    clock.store(402, Ordering::SeqCst);
    wait_until(|| pass_signal.observe()).await;
    release.notify_one();
    assert!(task.await.unwrap());

    assert_eq!(store.evidence(&key).unwrap().unwrap(), before);
    assert_eq!(successor.claim_fence, before.claim_fence);
    assert!(store.analysis(&key).unwrap().is_none());
}

#[tokio::test]
async fn a_stale_pass_cannot_affect_the_next_claim() {
    let store = Arc::new(store());
    store
        .upsert_sessions(&[record("stale-pass")], &crate::agents::evidence_cohort())
        .unwrap();
    let clock = Arc::new(AtomicI64::new(100));
    let first_signal_slot = Arc::new(Mutex::new(None::<PassSignal>));
    let first_release = Arc::new(Notify::new());
    let first_store = Arc::clone(&store);
    let first_clock = Arc::clone(&clock);
    let first_task_signal = Arc::clone(&first_signal_slot);
    let first_task_release = Arc::clone(&first_release);
    let first_task = tokio::spawn(async move {
        let runner = move |_: &SessionRecord, pass_signal: PassSignal, _: i64| {
            *first_task_signal.lock().unwrap() = Some(pass_signal);
            let release = Arc::clone(&first_task_release);
            Box::pin(async move {
                release.notified().await;
                failed_pass(PassOutcome::SourceMissing)
            }) as PassFuture
        };
        process_next(
            &first_store,
            &move || first_clock.load(Ordering::SeqCst),
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {},
        )
        .await
        .unwrap()
    });
    let first_signal = captured_signal(&first_signal_slot).await;
    let mut changed = record("stale-pass");
    changed.source_fingerprint = Some("sv1:stale-pass-next".into());
    assert!(!first_signal.observe());
    store
        .upsert_sessions(&[changed], &crate::agents::evidence_cohort())
        .unwrap();
    clock.store(160, Ordering::SeqCst);
    wait_until(|| first_signal.observe()).await;
    first_release.notify_one();
    assert!(first_task.await.unwrap());

    let key = SessionKey::new("native", "claude-code", "stale-pass");
    let due = store
        .evidence(&key)
        .unwrap()
        .unwrap()
        .next_attempt_at_epoch
        .unwrap();
    clock.store(due, Ordering::SeqCst);
    let second_signal_slot = Arc::new(Mutex::new(None::<PassSignal>));
    let second_release = Arc::new(Notify::new());
    let second_store = Arc::clone(&store);
    let second_clock = Arc::clone(&clock);
    let second_task_signal = Arc::clone(&second_signal_slot);
    let second_task_release = Arc::clone(&second_release);
    let second_task = tokio::spawn(async move {
        let runner = move |record: &SessionRecord, pass_signal: PassSignal, _: i64| {
            *second_task_signal.lock().unwrap() = Some(pass_signal);
            let pass = published_pass(record);
            let release = Arc::clone(&second_task_release);
            Box::pin(async move {
                release.notified().await;
                pass
            }) as PassFuture
        };
        process_next(
            &second_store,
            &move || second_clock.load(Ordering::SeqCst),
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {},
        )
        .await
        .unwrap()
    });
    let second_signal = captured_signal(&second_signal_slot).await;
    let successor_lease = store
        .evidence(&key)
        .unwrap()
        .unwrap()
        .lease_expires_at_epoch;

    first_signal.cancel();
    assert!(first_signal.observe());
    clock.store(due + 60, Ordering::SeqCst);
    tokio::time::sleep(Duration::from_millis(25)).await;
    assert_eq!(
        store
            .evidence(&key)
            .unwrap()
            .unwrap()
            .lease_expires_at_epoch,
        successor_lease
    );
    assert!(!second_signal.observe());

    second_release.notify_one();
    assert!(second_task.await.unwrap());
    assert_eq!(
        store.evidence(&key).unwrap().unwrap().status,
        EvidenceStatus::Ready
    );
    assert!(store.analysis(&key).unwrap().is_some());
}

#[tokio::test]
async fn the_worker_loop_runs_one_pass_at_a_time() {
    let store = Arc::new(store());
    store
        .upsert_sessions(
            &[record("serial-one"), record("serial-two")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let handle = Arc::new(WorkerHandle::default());
    let active = Arc::new(AtomicUsize::new(0));
    let maximum = Arc::new(AtomicUsize::new(0));
    let completed = Arc::new(AtomicUsize::new(0));
    let all_completed = Arc::new(Notify::new());

    let task_store = Arc::clone(&store);
    let task_handle = Arc::clone(&handle);
    let task_active = Arc::clone(&active);
    let task_maximum = Arc::clone(&maximum);
    let task_completed = Arc::clone(&completed);
    let task_all_completed = Arc::clone(&all_completed);
    let task = tokio::spawn(async move {
        let runner = move |_: &SessionRecord, _: PassSignal, _: i64| {
            let active = Arc::clone(&task_active);
            let maximum = Arc::clone(&task_maximum);
            let completed = Arc::clone(&task_completed);
            let all_completed = Arc::clone(&task_all_completed);
            Box::pin(async move {
                let current = active.fetch_add(1, Ordering::SeqCst) + 1;
                maximum.fetch_max(current, Ordering::SeqCst);
                tokio::task::yield_now().await;
                active.fetch_sub(1, Ordering::SeqCst);
                if completed.fetch_add(1, Ordering::SeqCst) + 1 == 2 {
                    all_completed.notify_one();
                }
                failed_pass(PassOutcome::SourceMissing)
            }) as PassFuture
        };
        worker_loop(
            &task_store,
            &task_handle,
            &|| 100,
            &runner,
            &|_| {},
            &WorkerLoopSignals {
                report_changed: &|| {},
                backlog: &|_| {},
                before_claim: &continue_before_claim,
            },
            &|_, _| {},
        )
        .await;
    });

    tokio::time::timeout(Duration::from_secs(1), all_completed.notified())
        .await
        .expect("both passes complete");
    task.abort();
    assert_eq!(maximum.load(Ordering::SeqCst), 1);
}

#[test]
fn backlog_transitions_report_once_per_busy_stretch() {
    let store = store();
    store
        .upsert_sessions(
            &[record("backlog-pending-one"), record("backlog-pending-two")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let handle = WorkerHandle::default();

    // Both sessions are still pending, so the first worker to go busy
    // reports the whole queue; a second worker reports nothing new.
    assert_eq!(handle.note_backlog_busy(&store), Some(2));
    assert_eq!(handle.note_backlog_busy(&store), None);

    handle.note_backlog_processed();
    handle.note_backlog_processed();

    // One worker going idle while the other is still busy reports nothing.
    assert_eq!(handle.note_backlog_idle(), None);
    let drained = handle.note_backlog_idle();
    assert!(matches!(drained, Some((2, _, false))));

    // A failed first item must also announce that the pool is idle.
    assert_eq!(handle.note_backlog_busy(&store), Some(2));
    assert!(matches!(handle.note_backlog_idle(), Some((0, _, false))));
}

#[tokio::test(start_paused = true)]
async fn a_report_burst_keeps_one_trailing_change_after_the_pool_stops() {
    let changed = Arc::new(Notify::new());
    let (sender, mut reports) = tokio::sync::mpsc::unbounded_channel();
    let worker = Arc::clone(&changed);
    let task = tokio::spawn(async move {
        publish_report_changes(&worker, || sender.send(()).unwrap()).await;
    });
    changed.notify_one();
    reports.recv().await.unwrap();
    let start = tokio::time::Instant::now();
    for _ in 0..10 {
        changed.notify_one();
    }
    reports.recv().await.unwrap();
    assert_eq!(start.elapsed(), REPORT_PROGRESS_INTERVAL);
    assert!(
        tokio::time::timeout(REPORT_PROGRESS_INTERVAL * 2, reports.recv())
            .await
            .is_err()
    );
    task.abort();
}

#[test]
fn a_busy_pool_asks_for_a_report_refresh_at_most_once_per_interval() {
    let store = store();
    store
        .upsert_sessions(
            &[record("progress-pending")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let handle = WorkerHandle::default();
    handle.note_backlog_busy(&store);

    assert!(
        !handle.note_backlog_processed(),
        "the stretch has only just started"
    );
    handle.backlog.lock().unwrap().reported_at =
        Instant::now().checked_sub(REPORT_PROGRESS_INTERVAL);
    assert!(handle.note_backlog_processed(), "the interval has passed");
    assert!(
        !handle.note_backlog_processed(),
        "the refresh just now starts a new interval"
    );
}

/// `backlog_transitions_report_once_per_busy_stretch` proves the transition
/// logic directly for two simulated workers. This test proves the same
/// counters reset correctly when `worker_loop` drives that logic for real,
/// with one worker — the fake `PassRunner` here has no await of its own, so
/// a second concurrent worker would race its claim against this one for the
/// one seeded session instead of overlapping it.
#[tokio::test]
async fn a_worker_loop_pass_reports_one_busy_stretch_and_resets() {
    let store = Arc::new(store());
    store
        .upsert_sessions(&[record("backlog-live")], &crate::agents::evidence_cohort())
        .unwrap();
    let handle = Arc::new(WorkerHandle::default());
    let task_store = Arc::clone(&store);
    let task_handle = Arc::clone(&handle);
    let task = tokio::spawn(async move {
        let runner = |record: &SessionRecord, _: PassSignal, _: i64| {
            let pass = published_pass(record);
            Box::pin(async move { pass }) as PassFuture
        };
        worker_loop(
            &task_store,
            &task_handle,
            &|| 100,
            &runner,
            &|_| {},
            &WorkerLoopSignals {
                report_changed: &|| {},
                backlog: &|_| {},
                before_claim: &continue_before_claim,
            },
            &|_, _| {},
        )
        .await;
    });

    let key = SessionKey::new("native", "claude-code", "backlog-live");
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            let published = store
                .evidence(&key)
                .unwrap()
                .is_some_and(|row| row.status == EvidenceStatus::Ready);
            if published {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the session publishes");

    // The loop needs one more scheduling pass, past its own claim of
    // nothing left, to reach its idle branch and reset the counters.
    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if handle.backlog.lock().unwrap().active == 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the backlog returns to idle");

    task.abort();
    let backlog = handle.backlog.lock().unwrap();
    assert_eq!(backlog.active, 0);
    assert_eq!(backlog.processed, 0);
}

/// The `announce_backlog` closure is the frontend's only signal that a
/// backlog started or drained. It must see `true` exactly once, when the
/// pool goes from idle to busy, and `false` exactly once, when the loop next
/// finds no more work — never once per processed session.
#[tokio::test]
async fn the_worker_loop_announces_backlog_start_and_drain_once() {
    let store = Arc::new(store());
    store
        .upsert_sessions(
            &[record("backlog-announce")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let handle = Arc::new(WorkerHandle::default());
    let announced = Arc::new(Mutex::new(Vec::new()));
    let task_store = Arc::clone(&store);
    let task_handle = Arc::clone(&handle);
    let task_announced = Arc::clone(&announced);
    let task = tokio::spawn(async move {
        let runner = |record: &SessionRecord, _: PassSignal, _: i64| {
            let pass = published_pass(record);
            Box::pin(async move { pass }) as PassFuture
        };
        worker_loop(
            &task_store,
            &task_handle,
            &|| 100,
            &runner,
            &|_| {},
            &WorkerLoopSignals {
                report_changed: &|| {},
                backlog: &|active| task_announced.lock().unwrap().push(active),
                before_claim: &continue_before_claim,
            },
            &|_, _| {},
        )
        .await;
    });

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if announced.lock().unwrap().len() >= 2 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the loop announces both the start and the drain");

    task.abort();
    assert_eq!(*announced.lock().unwrap(), vec![true, false]);
}

/// The backlog must go busy as soon as the loop claims a session, not only
/// after that session's pass finishes: a published pass's `announce` event
/// reaches the frontend the moment the pass returns, so a signal that waits
/// for the same return would let the event arrive while `get_insights_
/// backlog` still read idle. This orders an entry per event — `backlog:
/// true` from the backlog signal, `pass:<id>` from the pass runner itself —
/// and asserts the claim's entry precedes the pass's.
#[tokio::test]
async fn the_worker_loop_marks_the_backlog_busy_before_the_first_pass_runs() {
    let store = Arc::new(store());
    store
        .upsert_sessions(
            &[record("backlog-claim-order")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let handle = Arc::new(WorkerHandle::default());
    let log: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
    let task_store = Arc::clone(&store);
    let task_handle = Arc::clone(&handle);
    let backlog_log = Arc::clone(&log);
    let runner_log = Arc::clone(&log);
    let task = tokio::spawn(async move {
        let runner = move |record: &SessionRecord, _: PassSignal, _: i64| {
            runner_log
                .lock()
                .unwrap()
                .push(format!("pass:{}", record.key.session_id));
            let pass = published_pass(record);
            Box::pin(async move { pass }) as PassFuture
        };
        worker_loop(
            &task_store,
            &task_handle,
            &|| 100,
            &runner,
            &|_| {},
            &WorkerLoopSignals {
                report_changed: &|| {},
                backlog: &|active| {
                    backlog_log
                        .lock()
                        .unwrap()
                        .push(format!("backlog:{active}"));
                },
                before_claim: &continue_before_claim,
            },
            &|_, _| {},
        )
        .await;
    });

    tokio::time::timeout(Duration::from_secs(1), async {
        loop {
            if log.lock().unwrap().len() >= 3 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the loop logs the claim, the pass, and the drain");

    task.abort();
    let entries = log.lock().unwrap();
    let claimed_at = entries
        .iter()
        .position(|entry| entry == "backlog:true")
        .expect("the backlog reports busy");
    let pass_at = entries
        .iter()
        .position(|entry| entry.starts_with("pass:"))
        .expect("the pass runs");
    assert!(
        claimed_at < pass_at,
        "the backlog must go busy before the claimed pass runs, got {entries:?}"
    );
}

#[tokio::test]
async fn the_store_is_lockable_while_a_pass_runs() {
    let store = store();
    store
        .upsert_sessions(&[record("lockable")], &crate::agents::evidence_cohort())
        .unwrap();
    let pending = Arc::new(Notify::new());
    let pending_pass = pending.clone();
    let runner = move |_: &SessionRecord, _: PassSignal, _: i64| {
        let pending = pending_pass.clone();
        Box::pin(async move {
            pending.notified().await;
            failed_pass(PassOutcome::SourceMissing)
        }) as PassFuture
    };
    let future = process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {});
    tokio::pin!(future);
    assert!(
        tokio::time::timeout(Duration::from_millis(10), &mut future)
            .await
            .is_err()
    );
    assert!(
        store
            .session(&SessionKey::new("native", "claude-code", "lockable"))
            .unwrap()
            .is_some()
    );
    pending.notify_one();
    assert!(future.await.unwrap());
}

#[tokio::test]
async fn a_published_completion_announces_one_session_key() {
    let store = store();
    store
        .upsert_sessions(&[record("announcement")], &crate::agents::evidence_cohort())
        .unwrap();
    let runner = |record: &SessionRecord, _: PassSignal, _: i64| {
        let pass = published_pass(record);
        Box::pin(async move { pass }) as PassFuture
    };
    let announced = Mutex::new(Vec::new());

    assert!(
        process_next(
            &store,
            &|| 100,
            &runner,
            &|key| {
                announced.lock().unwrap().push(key.clone());
            },
            &|_, _| {},
            &|| {}
        )
        .await
        .unwrap()
    );
    let keys = announced.lock().unwrap();
    assert_eq!(keys.len(), 1);
    assert_eq!(keys[0].session_id, "announcement");
    // The compact key is the whole contract now: the projection worker owns
    // the rich row reconstruction.
}

#[tokio::test]
async fn a_backed_off_outcome_announces_nothing() {
    let store = store();
    store
        .upsert_sessions(
            &[record("no-announcement")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let runner = |_: &SessionRecord, _: PassSignal, _: i64| {
        Box::pin(async { failed_pass(PassOutcome::SourceChanged) }) as PassFuture
    };
    let announced = Mutex::new(Vec::new());

    assert!(
        process_next(
            &store,
            &|| 100,
            &runner,
            &|key| {
                announced.lock().unwrap().push(key.clone());
            },
            &|_, _| {},
            &|| {}
        )
        .await
        .unwrap()
    );
    assert!(announced.lock().unwrap().is_empty());
}

#[tokio::test]
async fn a_changed_source_backs_off_through_the_worker() {
    let store = store();
    store
        .upsert_sessions(
            &[record("worker-changed")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let runner = |_: &SessionRecord, _: PassSignal, _: i64| {
        Box::pin(async { failed_pass(PassOutcome::SourceChanged) }) as PassFuture
    };

    process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
        .await
        .unwrap();
    let key = SessionKey::new("native", "claude-code", "worker-changed");
    let row = store.evidence(&key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Pending);
    assert_eq!(row.retry_count, 1);
    assert_eq!(
        row.next_attempt_at_epoch,
        Some(100 + crate::scan::TICK.as_secs() as i64)
    );
}

#[tokio::test]
async fn an_unsupported_pass_is_terminal_through_the_worker() {
    let store = store();
    store
        .upsert_sessions(
            &[record("worker-unsupported")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let runner = |_: &SessionRecord, _: PassSignal, _: i64| {
        Box::pin(async { failed_pass(PassOutcome::Unsupported) }) as PassFuture
    };

    process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
        .await
        .unwrap();
    let key = SessionKey::new("native", "claude-code", "worker-unsupported");
    let row = store.evidence(&key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Failed);
    assert_eq!(row.next_attempt_at_epoch, None);
}

#[tokio::test]
async fn a_missing_source_stops_being_claimed_through_the_worker() {
    let store = store();
    store
        .upsert_sessions(
            &[record("worker-missing")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let runner = |_: &SessionRecord, _: PassSignal, _: i64| {
        Box::pin(async { failed_pass(PassOutcome::SourceMissing) }) as PassFuture
    };

    let announced = Mutex::new(Vec::new());
    process_next(
        &store,
        &|| 100,
        &runner,
        &|key| announced.lock().unwrap().push(key.clone()),
        &|_, _| {},
        &|| {},
    )
    .await
    .unwrap();
    let key = SessionKey::new("native", "claude-code", "worker-missing");
    assert_eq!(*announced.lock().unwrap(), vec![key.clone()]);
    let row = store.evidence(&key).unwrap().unwrap();
    assert_eq!(row.status, EvidenceStatus::Failed);
    assert!(
        store
            .claim_next_evidence(&crate::agents::evidence_cohort(), 401, LEASE_SECS)
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_unreadable_source_reaches_the_cap_through_the_worker() {
    let store = store();
    store
        .upsert_sessions(
            &[record("worker-unreadable")],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let mut now = 100;
    let runner = |_: &SessionRecord, _: PassSignal, _: i64| {
        Box::pin(async { failed_pass(PassOutcome::Unreadable(UnreadableReason::AdapterFailed)) })
            as PassFuture
    };
    let key = SessionKey::new("native", "claude-code", "worker-unreadable");
    let announced = Mutex::new(Vec::new());

    for attempt in 0..=MAX_EVIDENCE_ATTEMPTS {
        process_next(
            &store,
            &move || now,
            &runner,
            &|key| announced.lock().unwrap().push(key.clone()),
            &|_, _| {},
            &|| {},
        )
        .await
        .unwrap();
        let row = store.evidence(&key).unwrap().unwrap();
        assert_eq!(announced.lock().unwrap().pop(), Some(key.clone()));
        if attempt == MAX_EVIDENCE_ATTEMPTS {
            assert_eq!(row.status, EvidenceStatus::Failed);
            assert_eq!(row.next_attempt_at_epoch, None);
        } else {
            assert_eq!(row.status, EvidenceStatus::Pending);
            now = row.next_attempt_at_epoch.unwrap();
        }
    }
}

#[tokio::test]
async fn a_published_pass_leaves_the_expected_turn_rows_under_its_claim_fence() {
    let store = store();
    let target = record("turn-rows-worker");
    store
        .upsert_sessions(
            std::slice::from_ref(&target),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();

    // A custom analyzer, like the fixture-backed tests above: it
    // bypasses real filesystem discovery, but runs the real
    // `evidence_pass_with_turn_rows` -> `stream_vendor_with_hooks` ->
    // `TurnRowSink` -> `FencedTurnRowStore` path the worker uses in
    // production, so this test proves rows a published pass writes
    // actually land under the claim's fence.
    let analyzer = |_agent: AgentKind,
                    session_id: String,
                    _wsl_distro: Option<String>,
                    claimed: analysis::ClaimedSource,
                    signal: PassSignal,
                    turn_row_store: Option<Arc<dyn TurnRowStore>>,
                    _fork_parent_session_id: Option<String>| {
        Box::pin(async move {
            let mut pass = analysis::evidence_pass_with_turn_rows(
                &[SessionInput { agent: "claude".into(),
                session_id,
                source: RawSource::Jsonl(concat!(
                    r#"{"type":"assistant","timestamp":100,"message":{"id":"m1","role":"assistant","model":"claude-opus-4-6","usage":{"input_tokens":2,"output_tokens":3},"content":[]}}"#,
                    "\n",
                    r#"{"type":"assistant","timestamp":200,"message":{"id":"m2","role":"assistant","model":"claude-opus-4-6","usage":{"input_tokens":4,"output_tokens":6},"content":[]}}"#,
                    "\n",
                )
                .into()),
                fork_parent_session_id: None, source_format: Default::default() }],
                &|| signal.observe(),
                turn_row_store,
            );
            pass.source_fingerprint = claimed.fingerprint;
            pass
        }) as PassFuture
    };
    let store_for_runner = store.clone();
    let runner = move |record: &SessionRecord, signal: PassSignal, claim_fence: i64| {
        run_record_pass_with(
            record,
            signal,
            claim_fence,
            store_for_runner.clone(),
            &analyzer,
        )
    };

    assert!(
        process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
            .await
            .unwrap()
    );

    let evidence = store.evidence(&target.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Ready);
    assert_eq!(
        store
            .count_turn_rows_for_session(&target.key, evidence.claim_fence)
            .unwrap(),
        2
    );
}

#[tokio::test]
async fn file_source_identity_survives_real_publication_and_revision_reconciliation() {
    use std::io::Read as _;

    let store = store();
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("claude-session.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"user","uuid":"u1","message":{"role":"user","content":"Do not use shell."}}"#,
            "\n",
            r#"{"type":"assistant","uuid":"a1","parentUuid":"u1","timestamp":"2026-01-01T00:00:01Z","message":{"role":"assistant","id":"m1","model":"claude-opus-4-6","usage":{"input_tokens":2,"output_tokens":3},"content":[{"type":"text","text":"I will check the project instructions."},{"type":"tool_use","id":"call-1","name":"Bash","input":{"command":"true"}}]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let mut file = std::fs::File::open(&path).unwrap();
    let stat =
        antiburn_local::discovery::source_version::SourceStat::from_open_std_file(&file).unwrap();
    let mut head = Vec::new();
    file.by_ref()
        .take(antiburn_local::discovery::source_version::FINGERPRINT_HEAD_BYTES as u64)
        .read_to_end(&mut head)
        .unwrap();
    let discovered_fingerprint = antiburn_local::discovery::source_version::FingerprintInputs {
        stat,
        head_hash: Some(antiburn_local::discovery::source_version::head_hash_of(
            &head,
        )),
    }
    .fingerprint();
    let mut session = record("file-source-identity");
    session.source_label = path.to_string_lossy().into_owned();
    session.source_fingerprint = Some(discovered_fingerprint.clone());
    session.updated_at_epoch = Some(1_767_225_600);
    store
        .upsert_sessions(
            std::slice::from_ref(&session),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let source_generation = store
        .session_source_state(&session.key)
        .unwrap()
        .unwrap()
        .source_generation;

    let store_for_runner = store.clone();
    let runner = move |record: &SessionRecord, signal: PassSignal, claim_fence: i64| {
        let writer: Arc<dyn TurnRowStore> = Arc::new(FencedTurnRowStore::new(
            store_for_runner.clone(),
            record.key.clone(),
            claim_fence,
        ));
        let source = antiburn_local::discovery::SessionSource::File(path.clone());
        let session_id = record.key.session_id.clone();
        let fingerprint = record.source_fingerprint.clone();
        Box::pin(async move {
            analysis::analyze_located_for_evidence(
                AgentKind::Claude,
                &session_id,
                analysis::ClaimedSource {
                    path: None,
                    fingerprint,
                    generation: source_generation,
                    inline_claude_desktop: false,
                },
                signal,
                Some(writer),
                None,
                analysis::LocatedTranscripts {
                    source,
                    children: Vec::new(),
                },
            )
            .await
        }) as PassFuture
    };
    assert!(
        process_next(
            &store,
            &|| 1_767_225_800,
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {}
        )
        .await
        .unwrap()
    );

    let evidence = store.evidence(&session.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Ready);
    assert_eq!(
        evidence.processed_fingerprint.as_deref(),
        Some(discovered_fingerprint.as_str())
    );
    let aggregate: String = store
        .lock()
        .query_row(
            "SELECT source_fingerprint FROM session_analysis
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            rusqlite::params![
                session.key.environment_key,
                session.key.agent,
                session.key.session_id
            ],
            |row| row.get(0),
        )
        .unwrap();
    assert!(aggregate.starts_with("v3:"));
    assert_ne!(aggregate, discovered_fingerprint);

    store
        .lock()
        .execute(
            "UPDATE session_evidence SET analyzer_revision = ?4
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            rusqlite::params![
                session.key.environment_key,
                session.key.agent,
                session.key.session_id,
                antiburn_local::analysis::ANALYZER_REVISION - 1,
            ],
        )
        .unwrap();
    assert_eq!(
        store
            .reconcile_evidence_revisions(
                &crate::agents::evidence_cohort(),
                analysis::projection_revisions(),
            )
            .unwrap(),
        1
    );
    assert_eq!(
        store.evidence(&session.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}

/// A Claude "resume as fork" session, already linked to its parent (as
/// `fork_lineage::link_claude_fork` would have done from an earlier
/// publish), produces turn rows only for its own new turns — not the
/// parent's records it copies into its own leading prefix. Exercises the
/// whole wiring `run_record_pass_with` adds: it looks up `store.
/// fork_parent(&record.key)` itself and hands the result to the analyzer,
/// same as production hands it to `analysis::analyze_for_evidence`.
#[tokio::test]
async fn a_linked_forks_pass_publishes_turn_rows_only_for_its_own_turns() {
    let store = store();
    let directory = tempfile::tempdir().unwrap();
    let parent_prefix = concat!(
        r#"{"type":"user","uuid":"p1","parentUuid":null,"timestamp":"2026-08-20T09:00:00Z","message":{"role":"user","content":"hi"}}"#,
        "\n",
        r#"{"type":"assistant","uuid":"p2","parentUuid":"p1","timestamp":"2026-08-20T09:00:05Z","message":{"id":"m1","role":"assistant","model":"claude-opus-4-6","usage":{"input_tokens":30,"output_tokens":12},"content":[{"type":"text","text":"ok"}]}}"#,
        "\n",
    );
    std::fs::write(directory.path().join("parent.jsonl"), parent_prefix).unwrap();
    let fork_path = directory.path().join("fork.jsonl");
    std::fs::write(
        &fork_path,
        format!(
            "{parent_prefix}{}",
            concat!(
                r#"{"type":"user","uuid":"c1","parentUuid":"p2","timestamp":"2026-08-20T09:00:10Z","message":{"role":"user","content":"more"}}"#,
                "\n",
                r#"{"type":"assistant","uuid":"c2","parentUuid":"c1","timestamp":"2026-08-20T09:00:15Z","message":{"id":"m2","role":"assistant","model":"claude-opus-4-6","usage":{"input_tokens":8,"output_tokens":4},"content":[{"type":"text","text":"done"}]}}"#,
                "\n",
            )
        ),
    )
    .unwrap();

    let fork_record = record("fork");
    store
        .upsert_sessions(
            std::slice::from_ref(&fork_record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    // The parent has no session row of its own here — only its published
    // relation matters to this pass, and a real parent publish is covered
    // by the `fork_lineage` tests.
    assert!(
        store
            .record_fork_parent(&fork_record.key, "parent")
            .unwrap()
    );

    let analyzer = move |_agent: AgentKind,
                         session_id: String,
                         _wsl_distro: Option<String>,
                         claimed: analysis::ClaimedSource,
                         signal: PassSignal,
                         turn_row_store: Option<Arc<dyn TurnRowStore>>,
                         fork_parent_session_id: Option<String>| {
        let path = fork_path.clone();
        Box::pin(async move {
            let mut pass = analysis::evidence_pass_with_turn_rows(
                &[SessionInput {
                    agent: "claude".into(),
                    session_id,
                    source: RawSource::File(path),
                    fork_parent_session_id,
                    source_format: Default::default(),
                }],
                &|| signal.observe(),
                turn_row_store,
            );
            pass.source_fingerprint = claimed.fingerprint;
            pass
        }) as PassFuture
    };
    let store_for_runner = store.clone();
    let runner = move |rec: &SessionRecord, signal: PassSignal, claim_fence: i64| {
        run_record_pass_with(
            rec,
            signal,
            claim_fence,
            store_for_runner.clone(),
            &analyzer,
        )
    };

    assert!(
        process_next(&store, &|| 100, &runner, &|_| {}, &|_, _| {}, &|| {})
            .await
            .unwrap()
    );

    let evidence = store.evidence(&fork_record.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Ready);
    // Only the fork's two own turns became rows — the two inherited ones
    // contribute no row of their own.
    assert_eq!(
        store
            .count_turn_rows_for_session(&fork_record.key, evidence.claim_fence)
            .unwrap(),
        2
    );
    let session_evidence: SessionEvidence =
        serde_json::from_str(evidence.evidence_json.as_deref().unwrap()).unwrap();
    // The inherited records still counted for coverage: two inherited,
    // two new.
    assert_eq!(session_evidence.diagnostics.records_observed, 4);
}

#[tokio::test]
async fn pi_file_flows_through_worker_persistence_and_report() {
    let data_dir = tempfile::tempdir().unwrap();
    let source_path = data_dir.path().join("synthetic-pi.jsonl");
    std::fs::write(
        &source_path,
        concat!(
            r#"{"type":"session","version":3,"timestamp":"2026-01-01T00:00:00Z"}"#,
            "\n",
            r#"{"type":"thinking_level_change","timestamp":"2026-01-01T00:00:01Z","thinkingLevel":"low"}"#,
            "\n",
            r#"{"type":"message","timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","api":"anthropic-messages","model":"model-a","usage":{"input":2,"output":3,"cacheRead":5,"cacheWrite":7},"content":[]}}"#,
            "\n"
        ),
    )
    .unwrap();
    let store = Store::open(data_dir.path()).unwrap();
    let mut pi = record("pi-worker-report");
    pi.key.agent = "pi".to_owned();
    pi.source_label = source_path.to_string_lossy().into_owned();
    pi.source_fingerprint = Some("sv1:synthetic-pi-worker".to_owned());
    // The report below windows by last activity now, not by start time, so
    // this fixture's activity must fall inside the window it queries.
    pi.updated_at_epoch = Some(1_767_225_610);
    store
        .upsert_sessions(std::slice::from_ref(&pi), &crate::agents::evidence_cohort())
        .unwrap();
    let pi_source = source_path.clone();
    let analyzer = move |agent: AgentKind,
                         session_id: String,
                         wsl_distro: Option<String>,
                         claimed: analysis::ClaimedSource,
                         signal: PassSignal,
                         turn_row_store: Option<Arc<dyn TurnRowStore>>,
                         fork_parent_session_id: Option<String>| {
        if agent != AgentKind::Pi || session_id != "pi-worker-report" {
            return Box::pin(async move {
                analysis::analyze_for_evidence(
                    agent,
                    &session_id,
                    wsl_distro.as_deref(),
                    claimed,
                    signal,
                    turn_row_store,
                    fork_parent_session_id,
                )
                .await
            }) as PassFuture;
        }
        let input = antiburn_local::analysis::SessionInput {
            agent: crate::agents::vendor_label(agent).to_owned(),
            session_id,
            source: antiburn_local::analysis::RawSource::File(pi_source.clone()),
            source_format: Default::default(),
            fork_parent_session_id: None,
        };
        Box::pin(async move {
            let mut pass = analysis::evidence_pass_with_turn_rows(
                &[input],
                &|| signal.observe(),
                turn_row_store,
            );
            pass.source_fingerprint = claimed.fingerprint;
            pass
        }) as PassFuture
    };
    let store_for_runner = store.clone();
    let runner = move |record: &SessionRecord, signal: PassSignal, claim_fence: i64| {
        run_record_pass_with(
            record,
            signal,
            claim_fence,
            store_for_runner.clone(),
            &analyzer,
        )
    };

    assert!(
        process_next(
            &store,
            &|| 1_767_225_610,
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {}
        )
        .await
        .unwrap()
    );
    let stored = store.evidence(&pi.key).unwrap().unwrap();
    assert_eq!(stored.status, EvidenceStatus::Ready);
    let evidence_json = stored.evidence_json.as_deref().unwrap();
    assert!(evidence_json.contains("\"schemaRevision\":22"));
    let evidence: SessionEvidence = serde_json::from_str(evidence_json).unwrap();
    assert_eq!(evidence.capabilities, SourceCapabilities::pi());
    assert_eq!(evidence.schema_revision, 22);

    let report = crate::insights_report::reduce_report(
        data_dir.path().to_path_buf(),
        crate::insights_report::ReportRequest {
            environment_key: "native".to_owned(),
            window: antiburn_local::insights::ReportWindow {
                start_epoch: 1_767_225_000,
                end_epoch: 1_767_226_000,
            },
            computed_at_epoch: 1_767_226_000,
        },
        Arc::new(AtomicBool::new(false)),
    )
    .await
    .unwrap()
    .report;
    assert_eq!(report.assessed_sessions, 1);
    assert_eq!(
        report.detectors[DetectorId::ModelOverthinking.index()].assessed,
        0
    );
    assert_eq!(
        report.detectors[DetectorId::ModelOverthinking.index()].unavailable,
        1
    );
    assert_eq!(
        report.detectors[DetectorId::OldModelUsage.index()].assessed,
        0
    );
    assert_eq!(
        report.detectors[DetectorId::OldModelUsage.index()].unavailable,
        1
    );
}

#[test]
fn errors_carry_no_transcript_content() {
    const SOURCE_CONTENT: &str = "PRIVATE_TRANSCRIPT_MARKER";
    const EVIDENCE_ERROR_UNREADABLE_ADAPTER_FAILED: &str = "source-unreadable:adapter-failed";
    let mappings = [
        (PassOutcome::SourceChanged, EVIDENCE_ERROR_SOURCE_CHANGED),
        (PassOutcome::SourceMissing, EVIDENCE_ERROR_SOURCE_MISSING),
        (
            PassOutcome::Unreadable(UnreadableReason::AdapterFailed),
            EVIDENCE_ERROR_UNREADABLE_ADAPTER_FAILED,
        ),
        (PassOutcome::Unsupported, EVIDENCE_ERROR_UNSUPPORTED),
    ];
    let allowed = [
        EVIDENCE_ERROR_SOURCE_CHANGED,
        EVIDENCE_ERROR_SOURCE_MISSING,
        EVIDENCE_ERROR_UNREADABLE_ADAPTER_FAILED,
        EVIDENCE_ERROR_UNSUPPORTED,
    ];

    for (index, (outcome, expected)) in mappings.into_iter().enumerate() {
        let store = store();
        let id = format!("{SOURCE_CONTENT}-{index}");
        let claim = claim(&store, &id, 100);
        assert!(
            apply_outcome(&store, &claim, &failed_pass(outcome), 100)
                .unwrap()
                .applied
        );

        let error = store
            .evidence(&claim.key)
            .unwrap()
            .unwrap()
            .last_error
            .unwrap();
        assert_eq!(error, expected);
        assert!(allowed.contains(&error.as_str()));
        assert!(!error.contains(SOURCE_CONTENT));
    }
}

#[tokio::test]
async fn a_wake_releases_the_idle_wait() {
    let handle = WorkerHandle::default();
    handle.wake.notify_one();
    tokio::time::timeout(Duration::from_millis(10), handle.wake.notified())
        .await
        .unwrap();
}

#[tokio::test(start_paused = true)]
async fn await_ramp_reports_content_ready_when_already_notified() {
    let ramp = Notify::new();
    ramp.notify_one();
    let (reason, elapsed) = await_ramp(&ramp, Duration::from_secs(30)).await;
    assert_eq!(reason, "content_ready");
    assert_eq!(elapsed, Duration::ZERO);
}

#[tokio::test(start_paused = true)]
async fn await_ramp_reports_timeout_when_never_notified() {
    let ramp = Notify::new();
    let (reason, elapsed) = await_ramp(&ramp, Duration::from_secs(30)).await;
    assert_eq!(reason, "timeout");
    assert_eq!(elapsed, Duration::from_secs(30));
}

/* --------------------------------------------------------------------
 * `antiburn.provider_incidents_ingested`: `apply_outcome`'s `ingested`
 * result.
 *
 * `tauri::AppHandle` cannot be constructed in this crate's unit tests (no
 * test builds one anywhere in this codebase), so these tests stop at the
 * boundary `apply_outcome` itself draws: they assert its returned
 * `AppliedOutcome::ingested`, the same value `process_next_work`'s real
 * worker loop would hand to `analytics::record_provider_incidents_ingested`.
 * That function's own `allowed(app)` gate — exercised nowhere in this crate
 * for the same reason — is unit tested by construction: it is a pure
 * `if !allowed(app) { return; }` guard ahead of a loop over this exact
 * value, mirroring `record_quota_incidents` and `record_provider_incidents`,
 * neither of which has an app-handle-driven test either.
 * ----------------------------------------------------------------- */

/// Like [`published_pass`], but the published evidence also carries one
/// provider incident.
fn published_pass_with_provider_incident(record: &SessionRecord, ts_ms: i64) -> EvidencePass {
    let mut pass = published_pass(record);
    let evidence = pass
        .evidence
        .as_mut()
        .expect("a published pass has evidence");
    evidence.provider_incidents = EvidenceValue::Complete(SessionProviderEvidence {
        incidents: vec![ProviderIncident {
            ts_ms,
            kind: ProviderIncidentKind::Capacity,
            model: None,
        }],
    });
    pass
}

/// Test 9: a first publish with a fresh incident reports it.
#[test]
fn a_first_publish_with_a_fresh_incident_is_ingested() {
    let store = store();
    let claim = claim(&store, "ingest-first", 1_000);
    let source = store.session(&claim.key).unwrap().unwrap();
    let mut pass = published_pass_with_provider_incident(&source, 1_000_000);
    pass.analysis.analyzed_generation = claim.source_generation;

    let outcome = apply_outcome(&store, &claim, &pass, 1_000).unwrap();
    assert!(outcome.applied);
    let (agent, ingested) = outcome.ingested.expect("a fresh incident is ingested");
    assert_eq!(agent, AgentKind::Claude);
    assert_eq!(
        ingested.counts.get(&IngestedIncidentKind::Capacity),
        Some(&1)
    );
}

/// Test 10: republishing identical evidence (a revision-bump requeue)
/// reports nothing: the incident is already in the previously published
/// evidence.
#[test]
fn republishing_identical_evidence_ingests_nothing() {
    let store = store();
    let claim = claim(&store, "ingest-requeue", 1_000);
    let source = store.session(&claim.key).unwrap().unwrap();
    let mut first_pass = published_pass_with_provider_incident(&source, 1_000_000);
    first_pass.analysis.analyzed_generation = claim.source_generation;
    let first = apply_outcome(&store, &claim, &first_pass, 1_000).unwrap();
    assert!(first.applied);
    assert!(first.ingested.is_some());

    // Simulate a revision-bump requeue: the same session re-derives the
    // same evidence from the same transcript.
    store.requeue_session_evidence(&claim.key).unwrap();
    let second_claim = store
        .claim_next_evidence(&crate::agents::evidence_cohort(), 1_001, LEASE_SECS)
        .unwrap()
        .unwrap();
    let mut second_pass = published_pass_with_provider_incident(&source, 1_000_000);
    second_pass.analysis.analyzed_generation = second_claim.source_generation;
    let second = apply_outcome(&store, &second_claim, &second_pass, 1_001).unwrap();
    assert!(second.applied);
    assert!(
        second.ingested.is_none(),
        "an incident already in the previously published evidence is not new"
    );
}

/// Test 11: a previous `evidence_json` that fails to deserialize (an
/// older schema revision) still reports the fresh incidents, exactly as a
/// first publish would.
#[test]
fn an_unreadable_previous_blob_still_reports_the_fresh_incident() {
    let store = store();
    let claim = claim(&store, "ingest-unreadable-previous", 1_000);
    {
        let connection = store.lock();
        connection
            .execute(
                "UPDATE session_evidence SET status = 'ready', evidence_json = ?1
                  WHERE environment_key = 'native' AND agent = 'claude-code'
                    AND session_id = 'ingest-unreadable-previous'",
                rusqlite::params!["not valid json"],
            )
            .unwrap();
    }
    store.requeue_session_evidence(&claim.key).unwrap();
    let second_claim = store
        .claim_next_evidence(&crate::agents::evidence_cohort(), 1_001, LEASE_SECS)
        .unwrap()
        .unwrap();
    let source = store.session(&second_claim.key).unwrap().unwrap();
    let mut pass = published_pass_with_provider_incident(&source, 1_000_000);
    pass.analysis.analyzed_generation = second_claim.source_generation;

    let outcome = apply_outcome(&store, &second_claim, &pass, 1_001).unwrap();
    assert!(outcome.applied);
    let (_, ingested) = outcome
        .ingested
        .expect("an unreadable previous blob is treated as no previous evidence");
    assert_eq!(
        ingested.counts.get(&IngestedIncidentKind::Capacity),
        Some(&1)
    );
}

/// Test 12: a publish with nothing new to report still succeeds;
/// computing `ingested` never affects whether the pass publishes.
#[test]
fn a_publish_with_no_incidents_still_succeeds_and_ingests_nothing() {
    let store = store();
    let claim = claim(&store, "ingest-none", 100);
    let source = store.session(&claim.key).unwrap().unwrap();
    let mut pass = published_pass(&source);
    pass.analysis.analyzed_generation = claim.source_generation;

    let outcome = apply_outcome(&store, &claim, &pass, 100).unwrap();
    assert!(outcome.applied);
    assert!(outcome.ingested.is_none());
}

#[tokio::test]
async fn worker_pins_file_claims_to_the_scanned_source() {
    for kind in ["file", "provider_db", "inline"] {
        let mut source = record("duplicate-rollout");
        source.source_kind = kind.into();
        let expected = (kind == "file").then(|| std::path::PathBuf::from(&source.source_label));
        let analyzer = |_, _, _, claimed: analysis::ClaimedSource, _, _, _| {
            assert_eq!(claimed.path, expected);
            assert_eq!(claimed.fingerprint, source.source_fingerprint);
            Box::pin(async { failed_pass(PassOutcome::Unsupported) }) as PassFuture
        };
        run_record_pass_with(&source, PassSignal::new(), 1, store(), &analyzer).await;
    }
}
