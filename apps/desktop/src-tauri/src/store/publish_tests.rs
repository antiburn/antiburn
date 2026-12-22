//! Store-level pinning tests for atomic evidence publication.
//!
//! `Store::publish_projections` guards its write with the evidence row's own
//! claim fence and the session's current source generation (see `store/mod.rs`).
//! A losing pass must publish nothing it computed, and a winning pass must
//! remove every turn row an earlier, superseded pass left behind. This module
//! pins both halves directly against turn rows and a zero-baseline session,
//! a case the existing suite in `store/tests.rs` does not cover on its own.

use std::path::Path;

use antiburn_local::analysis::{
    ContentKind, ContentPart, TurnRow, TurnScope, count_turn_rows, insert_turn_rows,
};

use super::model::PublishedEvidence;
use super::*;

#[path = "evidence_cleanup_tests.rs"]
mod evidence_cleanup_tests;

fn store() -> Store {
    Store::open_in_memory(Path::new("/tmp/antiburn-publish-test-state")).expect("in-memory store")
}

fn session(session_id: &str, updated_at: i64) -> SessionRecord {
    SessionRecord {
        key: SessionKey::new("native", "claude-code", session_id),
        source_kind: "file".into(),
        source_label: format!("/home/avery/.claude/projects/demo/{session_id}.jsonl"),
        wsl_distro: None,
        title: Some("Wire the popover".into()),
        title_source: Some("explicit".into()),
        cwd: Some("/home/avery/code/widgets".into()),
        recorded_cwd: Some(String::new()),
        project_root: None,
        surface: "cli".into(),
        updated_at_epoch: Some(updated_at),
        activity_cursor: String::new(),
        activity_source: "mtime".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: None,
    }
}

fn projection_record(key: SessionKey, fingerprint: &str, generation: i64) -> AnalysisRecord {
    let revisions = crate::analysis::projection_revisions();
    AnalysisRecord {
        key,
        model_breakdown_json: "{}".into(),
        pricing_breakdown_json: "{}".into(),
        inclusive_models_json: "[]".into(),
        initial_context_json: None,
        source_summaries_json: None,
        provider_hints_json: None,
        source_fingerprint: fingerprint.into(),
        pricing_generation: 1,
        analyzed_generation: generation,
        parser_revision: revisions.parser_revision,
        analyzer_revision: revisions.analyzer_revision,
        metrics_schema_revision: revisions.metrics_schema_revision,
    }
}

fn claimed_projection(
    store: &Store,
    session_id: &str,
    now_epoch: i64,
    lease_secs: i64,
) -> (AnalysisRecord, EvidenceClaim) {
    let mut record = session(session_id, 1_000);
    let fingerprint = format!("sv1:{session_id}");
    record.source_fingerprint = Some(fingerprint.clone());
    store
        .upsert_sessions(
            std::slice::from_ref(&record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let claim = store
        .claim_next_evidence(&["claude-code"], now_epoch, lease_secs)
        .unwrap()
        .unwrap();
    (
        projection_record(record.key, &fingerprint, claim.source_generation),
        claim,
    )
}

fn evidence_completion(
    claim: &EvidenceClaim,
    status: PublishedEvidence,
    evidence_json: String,
) -> EvidenceCompletion {
    EvidenceCompletion {
        claim_fence: claim.claim_fence,
        status,
        evidence_schema_revision: EVIDENCE_SCHEMA_REVISION,
        evidence_json,
    }
}

fn turn_row(turn_index: u64) -> TurnRow {
    TurnRow {
        accounting: None,
        source_key: "s1".into(),
        thread_id: "s1".into(),
        turn_index,
        scope: TurnScope::Main,
        child_id: None,
        role: "assistant",
        ts_ms: Some(1_000 + turn_index as i64),
        model: Some("claude-opus-4-6".into()),
        provider: None,
        api: None,
        effort: None,
        speed: None,
        input_tokens: 10,
        cache_read_tokens: 0,
        cache_write_tokens: 0,
        cache_write_1h_tokens: 0,
        output_tokens: 5,
        is_compaction_boundary: false,
        message_id: None,
        uuid: None,
        parent_uuid: None,
        compaction_trigger: None,
        compaction_pre_tokens: None,
        compaction_post_tokens: None,
        has_thinking: false,
        last_tool: None,
        subagent_launches: 0,
        content: Vec::new(),
    }
}

fn turn_row_for(source_key: &str, turn_index: u64) -> TurnRow {
    TurnRow {
        source_key: source_key.to_owned(),
        thread_id: source_key.to_owned(),
        ..turn_row(turn_index)
    }
}

fn resume_snapshot(source_fingerprint: &str) -> StoredResume {
    let revisions = crate::analysis::resume_revisions();
    StoredResume {
        snapshot: vec![1, 2, 3],
        snapshot_revision: revisions.snapshot_revision,
        parser_revision: revisions.parser_revision,
        analyzer_revision: revisions.analyzer_revision,
        metrics_schema_revision: revisions.metrics_schema_revision,
        evidence_schema_revision: revisions.evidence_schema_revision,
        coverage_schema_revision: revisions.coverage_schema_revision,
        source_fingerprint: source_fingerprint.to_owned(),
    }
}

fn user_turn_with_content(turn_index: u64, content: &str) -> TurnRow {
    TurnRow {
        role: "user",
        content: vec![ContentPart::new(ContentKind::UserText, content)],
        ..turn_row(turn_index)
    }
}

#[test]
fn source_resumes_survive_appends_and_follow_source_replacement() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "instruction-epoch-publication", 100, 60);
    let key = record.key.clone();
    FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence)
        .write_turn_rows(&[turn_row(1), turn_row_for("second", 0)])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    let initial_sources = ["s1", "second"]
        .into_iter()
        .map(|source_key| SourcePublishOutcome {
            source_key: source_key.into(),
            mode: SourcePublishMode::Full,
            resume: Some(resume_snapshot("fp-initial")),
        })
        .collect::<Vec<_>>();
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &initial_sources)
            .unwrap()
    );
    let source_names = || {
        store
            .lock()
            .prepare("SELECT source_key FROM source_resume ORDER BY source_key")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    assert_eq!(source_names(), ["s1", "second"]);

    let mut appended_session = session("instruction-epoch-publication", 1_000);
    appended_session.source_fingerprint = Some("sv1:instruction-epoch-append".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&appended_session),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let append_claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .expect("append is pending");
    let append_record = projection_record(
        key.clone(),
        appended_session.source_fingerprint.as_deref().unwrap(),
        append_claim.source_generation,
    );
    FencedTurnRowStore::new(store.clone(), key.clone(), append_claim.claim_fence)
        .write_turn_rows(&[turn_row(2), turn_row_for("new-source", 0)])
        .unwrap();
    let append_completion = evidence_completion(
        &append_claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&append_claim.key),
    );
    let append_sources = [
        SourcePublishOutcome {
            source_key: "s1".into(),
            mode: SourcePublishMode::Resumed,
            resume: Some(resume_snapshot("fp-append")),
        },
        SourcePublishOutcome {
            source_key: "second".into(),
            mode: SourcePublishMode::Resumed,
            resume: Some(resume_snapshot("fp-append")),
        },
        SourcePublishOutcome {
            source_key: "new-source".into(),
            mode: SourcePublishMode::Full,
            resume: Some(resume_snapshot("fp-new")),
        },
    ];
    assert!(
        store
            .publish_projections(
                &append_record,
                None,
                &append_completion,
                &[],
                &append_sources,
            )
            .unwrap()
    );
    assert_eq!(source_names(), ["new-source", "s1", "second"]);

    let mut replaced_session = appended_session;
    replaced_session.source_fingerprint = Some("sv1:instruction-epoch-rewrite".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&replaced_session),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let replacement_claim = store
        .claim_next_evidence(&["claude-code"], 300, 60)
        .unwrap()
        .expect("replacement is pending");
    let replacement_record = projection_record(
        key.clone(),
        replaced_session.source_fingerprint.as_deref().unwrap(),
        replacement_claim.source_generation,
    );
    FencedTurnRowStore::new(store.clone(), key.clone(), replacement_claim.claim_fence)
        .write_turn_rows(&[turn_row(3)])
        .unwrap();
    let replacement_completion = evidence_completion(
        &replacement_claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&replacement_claim.key),
    );
    let replacement_sources = [
        SourcePublishOutcome {
            source_key: "s1".into(),
            mode: SourcePublishMode::Full,
            resume: Some(resume_snapshot("fp-rewrite")),
        },
        SourcePublishOutcome {
            source_key: "second".into(),
            mode: SourcePublishMode::Resumed,
            resume: Some(resume_snapshot("fp-append")),
        },
        SourcePublishOutcome {
            source_key: "new-source".into(),
            mode: SourcePublishMode::Resumed,
            resume: Some(resume_snapshot("fp-new")),
        },
    ];
    assert!(
        store
            .publish_projections(
                &replacement_record,
                None,
                &replacement_completion,
                &[],
                &replacement_sources,
            )
            .unwrap()
    );
    assert_eq!(source_names(), ["new-source", "s1", "second"]);

    let mut removed_session = replaced_session;
    removed_session.source_fingerprint = Some("sv1:instruction-epoch-source-removed".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&removed_session),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let removal_claim = store
        .claim_next_evidence(&["claude-code"], 400, 60)
        .unwrap()
        .expect("source removal is pending");
    let removal_record = projection_record(
        key.clone(),
        removed_session.source_fingerprint.as_deref().unwrap(),
        removal_claim.source_generation,
    );
    let removal_completion = evidence_completion(
        &removal_claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&removal_claim.key),
    );
    let remaining_sources = [SourcePublishOutcome {
        source_key: "s1".into(),
        mode: SourcePublishMode::Resumed,
        resume: Some(resume_snapshot("fp-rewrite")),
    }];
    assert!(
        store
            .publish_projections(
                &removal_record,
                None,
                &removal_completion,
                &[],
                &remaining_sources,
            )
            .unwrap()
    );
    assert_eq!(source_names(), ["s1"]);
}

fn insert_waiting_prompt(store: &Store, remediation_id: &str, target_key: &str) {
    store
        .lock()
        .execute(
            "INSERT INTO remediation (
                remediation_id, target_key, environment_key, agent, scope_kind, scope_key,
                state, definition_json, result_json, created_at_epoch, updated_at_epoch)
             VALUES (?1, ?2, 'native', 'claude-code', 'project', 'scope',
                'waitingForPromptUse', '{\"version\":1}', '{\"version\":1}', 1, 1)",
            params![remediation_id, target_key],
        )
        .unwrap();
}

fn insert_waiting_prompt_group(
    store: &Store,
    remediation_id: &str,
    target_key: &str,
    prompt_group_id: &str,
) {
    store
        .lock()
        .execute(
            "INSERT INTO remediation (
                remediation_id, target_key, environment_key, agent, scope_kind, scope_key,
                state, definition_json, result_json, created_at_epoch, updated_at_epoch,
                origin, prompt_group_id)
             VALUES (?1, ?2, 'native', 'claude-code', 'project', 'scope',
                'waitingForPromptUse', '{\"version\":1}', '{\"version\":1}', 1, 1,
                'action', ?3)",
            params![remediation_id, target_key, prompt_group_id],
        )
        .unwrap();
}

fn insert_waiting_prompt_group_with_snapshot(
    store: &Store,
    remediation_id: &str,
    target_key: &str,
    prompt_group_id: &str,
) {
    insert_waiting_prompt_group(store, remediation_id, target_key, prompt_group_id);
    store
        .lock()
        .execute(
            "UPDATE remediation SET origin = 'action', display_snapshot_json = ?2
              WHERE remediation_id = ?1",
            params![remediation_id, r#"{"version":1,"findingId":"finding"}"#],
        )
        .unwrap();
}

/// Advances the session's source generation past the given claim, the same
/// way a concurrent, faster pass would before this pass tries to publish.
fn advance_source_generation_past(store: &Store, key: &SessionKey) {
    store
        .lock()
        .execute(
            "UPDATE session SET source_generation = source_generation + 1
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![key.environment_key, key.agent, key.session_id],
        )
        .unwrap();
}

/* I1(a): a lost race publishes nothing, from a zero baseline. */

#[test]
fn a_lost_race_from_a_zero_baseline_publishes_no_evidence_no_analysis_and_no_turn_rows() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "lost-race-zero-baseline", 100, 60);
    let key = record.key.clone();
    // Nothing has ever published for this session: no session_analysis row
    // exists yet, and session_evidence still sits at its claimed, unpublished
    // state.
    assert!(store.analysis(&key).unwrap().is_none());

    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer.write_turn_rows(&[turn_row(0)]).unwrap();

    // A faster, concurrent pass wins the race first, which advances the
    // session's source generation past this pass's own claim. The baseline
    // is captured after this, so the comparison below isolates exactly what
    // `publish_projections` itself is and is not allowed to change.
    advance_source_generation_past(&store, &key);
    let evidence_before = store.evidence(&key).unwrap().unwrap();
    assert_eq!(evidence_before.evidence_json, None);
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );

    let published = store
        .publish_projections(&record, None, &completion, &[], &[])
        .unwrap();
    assert!(
        !published,
        "a lost race must report that it did not publish"
    );

    // No session_analysis row appeared, the evidence row is exactly what it
    // was before this pass ran, and this pass's own turn rows are gone.
    assert!(store.analysis(&key).unwrap().is_none());
    assert_eq!(store.evidence(&key).unwrap().unwrap(), evidence_before);
    let connection = store.lock();
    assert_eq!(
        count_turn_rows(&connection, &turn_session_key(&key), claim.claim_fence).unwrap(),
        0
    );
}

#[test]
fn a_lost_race_leaves_relations_untouched() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "lost-race-relations", 100, 60);
    let key = record.key.clone();
    store
        .replace_relations(
            &key,
            RelationKind::Subagent,
            &[RelationRecord {
                kind: RelationKind::Subagent,
                related_id: "kept-child".into(),
                label: None,
            }],
        )
        .unwrap();
    let relations_before = store.relations(&key).unwrap();

    advance_source_generation_past(&store, &key);
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    let losing_relations = [RelationRecord {
        kind: RelationKind::Subagent,
        related_id: "should-not-land".into(),
        label: None,
    }];

    assert!(
        !store
            .publish_projections(&record, None, &completion, &losing_relations, &[])
            .unwrap()
    );
    assert_eq!(store.relations(&key).unwrap(), relations_before);
}

/* I1(b): a won race removes every turn row from every superseded fence. */

#[test]
fn a_won_race_removes_turn_rows_from_every_superseded_fence_and_keeps_only_its_own() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "won-race-many-fences", 100, 60);
    let key = record.key.clone();

    // Two fences older than the winning one, left over from two earlier,
    // superseded passes.
    {
        let connection = store.lock();
        insert_turn_rows(
            &connection,
            &turn_session_key(&key),
            claim.claim_fence - 2,
            &[turn_row(0)],
        )
        .unwrap();
        insert_turn_rows(
            &connection,
            &turn_session_key(&key),
            claim.claim_fence - 1,
            &[turn_row(0)],
        )
        .unwrap();
    }
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer
        .write_turn_rows(&[turn_row(0), turn_row(1), turn_row(2)])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );

    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );

    let connection = store.lock();
    assert_eq!(
        count_turn_rows(&connection, &turn_session_key(&key), claim.claim_fence - 2).unwrap(),
        0,
        "the oldest superseded fence must be gone"
    );
    assert_eq!(
        count_turn_rows(&connection, &turn_session_key(&key), claim.claim_fence - 1).unwrap(),
        0,
        "the nearer superseded fence must be gone"
    );
    assert_eq!(
        count_turn_rows(&connection, &turn_session_key(&key), claim.claim_fence).unwrap(),
        3,
        "the winning fence's own rows must survive untouched"
    );
}

/* R1: `Store::published_turn_rows` only ever exposes `published_fence`'s own
 * rows — never a superseded fence, and never a claim in flight's partial
 * rows, even while that claim moves `status` and `claim_fence` out from
 * under it. */

fn revisions() -> ProjectionRevisions {
    ProjectionRevisions {
        parser_revision: 1,
        analyzer_revision: 1,
        metrics_schema_revision: 1,
        evidence_schema_revision: 1,
    }
}

#[test]
fn published_turn_rows_returns_the_winning_pass_rows_in_order() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "published-rows-order", 100, 60);
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    let written = [turn_row(2), turn_row(0), turn_row(1)];
    writer.write_turn_rows(&written).unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );

    let rows = store.published_turn_rows(&key).unwrap().expect("ready");
    assert_eq!(
        rows,
        vec![turn_row(0), turn_row(1), turn_row(2)],
        "rows must come back sorted by (source_key, turn_index), not insertion order"
    );
}

/// The whole point of `published_fence`: an actively-written session is
/// reclaimed and requeued constantly, so its evidence `status` is almost
/// never terminal at drilldown-open. Before `published_fence`,
/// `published_turn_rows` gated on `status`, so this in-flight claim made it
/// return `None` — the "Analyzing this session…" screen for minutes, even
/// though the last publish's rows were still sitting right there. Now it
/// keeps serving them: only the *next* winning publish moves
/// `published_fence` (and only then does it delete this fence's rows).
#[test]
fn published_turn_rows_serves_the_last_published_fence_while_a_newer_claim_is_in_flight() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "claim-in-flight", 100, 60);
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer.write_turn_rows(&[turn_row(0), turn_row(1)]).unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    let published = store.published_turn_rows(&key).unwrap();
    assert!(published.is_some());

    // A newer pass claims the session: status flips to `processing` and the
    // fence bumps, while `published_fence` still names the earlier, winning
    // fence — only a publish moves it. This pass then writes some, but not
    // all, of its own rows before this check runs.
    mark_evidence_pending_in(&store.lock(), &key).unwrap();
    let next_claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .expect("reclaimable");
    assert_eq!(next_claim.claim_fence, claim.claim_fence + 1);
    let next_writer = FencedTurnRowStore::new(store.clone(), key.clone(), next_claim.claim_fence);
    next_writer.write_turn_rows(&[turn_row(0)]).unwrap();

    assert_eq!(
        store.published_turn_rows(&key).unwrap(),
        published,
        "an in-flight claim's partial rows must never leak into a published_fence read"
    );
}

#[test]
fn published_replay_requires_a_publication_and_an_analysis_record() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "replay-admission", 100, 60);
    let key = &record.key;
    assert!(store.published_replay(key).unwrap().is_none());
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Unsupported,
        crate::store::test_support::evidence_json(key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    let snapshot = store.published_replay(key).unwrap().unwrap();
    assert!(!snapshot.stale);
    assert!(snapshot.rows.is_empty());
    assert_eq!(snapshot.record, record);
    assert!(snapshot.relations.is_empty());
    for (status, stale) in [
        ("pending", true),
        ("processing", true),
        ("failed", false),
        ("ready", false),
    ] {
        store
            .lock()
            .execute("UPDATE session_evidence SET status = ?1", [status])
            .unwrap();
        assert_eq!(
            store.published_replay(key).unwrap().unwrap().stale,
            stale,
            "{status}"
        );
    }
    store
        .lock()
        .execute(
            "UPDATE session SET source_generation = source_generation + 1",
            [],
        )
        .unwrap();
    assert!(store.published_replay(key).unwrap().unwrap().stale);
    store
        .lock()
        .execute("UPDATE session_evidence SET status = 'failed'", [])
        .unwrap();
    let failed = store.published_replay(key).unwrap().unwrap();
    assert!(failed.stale);
    assert!(failed.refresh_failed);
    store
        .lock()
        .execute("DELETE FROM session_analysis", [])
        .unwrap();
    assert!(store.published_replay(key).unwrap().is_none());
}

#[test]
fn published_replay_marks_failed_upgrades_stale_without_a_source_change() {
    let current = crate::analysis::projection_revisions();
    for (revision, parser, analyzer, metrics) in [
        ("parser", 1, 0, 0),
        ("analyzer", 0, 1, 0),
        ("metrics", 0, 0, 1),
    ] {
        let store = store();
        let (mut record, claim) = claimed_projection(&store, revision, 100, 60);
        record.parser_revision -= parser;
        record.analyzer_revision -= analyzer;
        record.metrics_schema_revision -= metrics;
        let completion = evidence_completion(
            &claim,
            PublishedEvidence::Ready,
            crate::store::test_support::evidence_json(&record.key),
        );
        assert!(
            store
                .publish_projections(&record, None, &completion, &[], &[])
                .unwrap()
        );
        let agents = &["claude-code"];
        assert_eq!(
            store.reconcile_evidence_revisions(agents, current).unwrap(),
            1
        );
        let upgrade = store.claim_next_evidence(agents, 200, 60).unwrap().unwrap();
        assert_eq!(upgrade.source_generation, record.analyzed_generation);
        assert!(
            store
                .fail_evidence(
                    &upgrade,
                    EvidenceFailure::Failed { revisions: current },
                    "source-unreadable",
                )
                .unwrap()
        );
        let replay = store.published_replay(&record.key).unwrap().unwrap();
        assert_eq!(replay.record, record);
        assert!(replay.stale && replay.refresh_failed, "{revision}");
    }
}

#[test]
fn published_replay_keeps_rows_summaries_and_relations_in_one_publication() {
    use std::sync::Barrier;

    let store = store();
    let (mut record, mut claim) = claimed_projection(&store, "replay-snapshot", 100, 60);
    let key = record.key.clone();
    let publish = |record: &mut AnalysisRecord, claim: &EvidenceClaim, index: u64| {
        let source_key = format!("source-{index}");
        record.source_summaries_json = Some(
            serde_json::to_string(&std::collections::BTreeMap::from([(
                source_key.clone(),
                antiburn_local::analysis::SessionSummary::default(),
            )]))
            .unwrap(),
        );
        let completion = evidence_completion(
            claim,
            PublishedEvidence::Unsupported,
            crate::store::test_support::evidence_json(&key),
        );
        assert!(
            store
                .publish_projections(
                    record,
                    None,
                    &completion,
                    &[RelationRecord {
                        kind: RelationKind::Subagent,
                        related_id: source_key.clone(),
                        label: Some(source_key),
                    }],
                    &[],
                )
                .unwrap()
        );
    };
    FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence)
        .write_turn_rows(&[turn_row_for("source-0", 0)])
        .unwrap();
    publish(&mut record, &claim, 0);
    let check_snapshot = |snapshot: PublishedReplay| {
        let summaries: std::collections::BTreeMap<
            String,
            antiburn_local::analysis::SessionSummary,
        > = serde_json::from_str(snapshot.record.source_summaries_json.as_deref().unwrap())
            .unwrap();
        assert_eq!(snapshot.rows.len(), 1);
        let row = &snapshot.rows[0];
        assert_eq!(row.source_key, format!("source-{}", row.turn_index));
        assert_eq!(summaries.keys().collect::<Vec<_>>(), [&row.source_key]);
        assert_eq!(snapshot.relations.len(), 1);
        assert_eq!(snapshot.relations[0].related_id, row.source_key);
        assert_eq!(
            snapshot.relations[0].label.as_deref(),
            Some(row.source_key.as_str())
        );
    };
    check_snapshot(store.published_replay(&key).unwrap().unwrap());

    mark_evidence_pending_in(&store.lock(), &key).unwrap();
    claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .unwrap();
    FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence)
        .write_turn_rows(&[turn_row_for("source-1", 1)])
        .unwrap();
    check_snapshot(store.published_replay(&key).unwrap().unwrap());

    let barrier = Barrier::new(2);
    let snapshots = std::thread::scope(|scope| {
        let writer = scope.spawn(|| {
            for index in 1..=32 {
                barrier.wait();
                publish(&mut record, &claim, index);
                barrier.wait();
                if index < 32 {
                    mark_evidence_pending_in(&store.lock(), &key).unwrap();
                    claim = store
                        .claim_next_evidence(&["claude-code"], 200 + index as i64, 60)
                        .unwrap()
                        .unwrap();
                    FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence)
                        .write_turn_rows(&[turn_row_for(
                            &format!("source-{}", index + 1),
                            index + 1,
                        )])
                        .unwrap();
                }
            }
        });
        let mut snapshots = Vec::new();
        for _ in 1..=32 {
            barrier.wait();
            for _ in 0..4 {
                snapshots.push(store.published_replay(&key).unwrap().unwrap());
            }
            barrier.wait();
        }
        writer.join().unwrap();
        snapshots
    });
    for snapshot in snapshots {
        check_snapshot(snapshot);
    }
    check_snapshot(store.published_replay(&key).unwrap().unwrap());
    assert_eq!(
        store.published_replay(&key).unwrap().unwrap().rows[0].turn_index,
        32
    );
}

#[test]
fn published_turn_content_requires_a_fresh_winning_fence() {
    let store = store();
    let (mut record, claim) = claimed_projection(&store, "published-content", 100, 60);
    record.parser_revision = PARSER_REVISION;
    record.analyzer_revision = ANALYZER_REVISION;
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    let mut published_row = turn_row(0);
    published_row.content = vec![ContentPart::new(ContentKind::UserText, "published text")];
    writer.write_turn_rows(&[published_row]).unwrap();
    let mut completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    completion.evidence_schema_revision = EVIDENCE_SCHEMA_REVISION;
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );

    let published = store
        .published_turn_content(&key)
        .unwrap()
        .expect("published content");
    assert_eq!(published.parts.len(), 1);
    assert_eq!(published.parts[0].part.text, "published text");

    advance_source_generation_past(&store, &key);
    assert_eq!(
        store.published_turn_content(&key).unwrap(),
        None,
        "a publication from an older source generation is stale"
    );

    mark_evidence_pending_in(&store.lock(), &key).unwrap();
    let next_claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .expect("reclaimable");
    let next_writer = FencedTurnRowStore::new(store.clone(), key.clone(), next_claim.claim_fence);
    let mut in_flight_row = turn_row(0);
    in_flight_row.content = vec![ContentPart::new(ContentKind::UserText, "in flight text")];
    next_writer.write_turn_rows(&[in_flight_row]).unwrap();

    assert_eq!(
        store.published_turn_content(&key).unwrap(),
        None,
        "a previous publication must not be used while a newer claim is in flight"
    );
}

#[test]
fn published_turn_rows_is_none_with_no_evidence_row() {
    let store = store();
    let key = SessionKey::new("native", "claude-code", "never-claimed");
    assert_eq!(store.published_turn_rows(&key).unwrap(), None);
}

#[test]
fn published_turn_rows_is_none_while_pending() {
    let store = store();
    let mut record = session("pending-status", 1_000);
    record.source_fingerprint = Some("sv1:pending-status".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    assert_eq!(store.published_turn_rows(&record.key).unwrap(), None);
}

#[test]
fn published_turn_rows_is_none_when_failed() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "failed-status", 100, 60);
    let key = record.key.clone();
    assert!(
        store
            .fail_evidence(
                &claim,
                EvidenceFailure::Failed {
                    revisions: revisions(),
                },
                "source-unreadable",
            )
            .unwrap()
    );
    assert_eq!(store.published_turn_rows(&key).unwrap(), None);
}

/// For a terminal row (`ready` or `unsupported`), `published_fence` always
/// equals `claim_fence`: a winning publish stamps both from the same
/// completion in the same statement. So reading rows by `published_fence`
/// alone serves exactly the rows the old status-gated read served for these
/// two statuses — including `unsupported`, which is an insights verdict (no
/// detector was eligible for this source), not a parse-quality one: the
/// rows and the `session_analysis` record a winning pass wrote are still
/// complete for it, same as `ready`.
#[test]
fn published_fence_equals_claim_fence_for_every_terminal_status() {
    let store = store();
    for status in [PublishedEvidence::Ready, PublishedEvidence::Unsupported] {
        let session_id = format!("terminal-equivalence-{}", status.as_str());
        let (record, claim) = claimed_projection(&store, &session_id, 100, 60);
        let key = record.key.clone();
        let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
        writer.write_turn_rows(&[turn_row(0), turn_row(1)]).unwrap();
        let completion = evidence_completion(
            &claim,
            status,
            crate::store::test_support::evidence_json(&claim.key),
        );
        assert!(
            store
                .publish_projections(&record, None, &completion, &[], &[])
                .unwrap(),
            "a {} completion still publishes",
            status.as_str()
        );

        let evidence = store.evidence(&key).unwrap().unwrap();
        assert_eq!(
            evidence.published_fence,
            Some(evidence.claim_fence),
            "a winning publish stamps published_fence and claim_fence together"
        );
        assert_eq!(
            store.published_turn_rows(&key).unwrap(),
            Some(vec![turn_row(0), turn_row(1)]),
            "status `{}` names a complete row projection, same as `ready`",
            status.as_str()
        );
    }
}

#[test]
fn a_second_publish_supersedes_the_first_in_published_turn_rows() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "second-publish-supersedes", 100, 60);
    let key = record.key.clone();
    let first_writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    first_writer.write_turn_rows(&[turn_row(0)]).unwrap();
    let first_completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &first_completion, &[], &[])
            .unwrap()
    );
    assert_eq!(
        store.published_turn_rows(&key).unwrap().expect("ready"),
        vec![turn_row(0)]
    );

    mark_evidence_pending_in(&store.lock(), &key).unwrap();
    let next_claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .expect("reclaimable");
    let next_record = projection_record(
        key.clone(),
        "sv1:second-publish-supersedes",
        next_claim.source_generation,
    );
    let next_writer = FencedTurnRowStore::new(store.clone(), key.clone(), next_claim.claim_fence);
    next_writer
        .write_turn_rows(&[turn_row(0), turn_row(1)])
        .unwrap();
    let next_completion = evidence_completion(
        &next_claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&next_claim.key),
    );
    assert!(
        store
            .publish_projections(&next_record, None, &next_completion, &[], &[])
            .unwrap()
    );

    assert_eq!(
        store.published_turn_rows(&key).unwrap().expect("ready"),
        vec![turn_row(0), turn_row(1)],
        "only the new pass's rows must come back, none of the superseded fence's"
    );
}

#[test]
fn a_winning_ready_publication_activates_only_exact_markers_from_new_user_content() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "prompt-marker", 100, 60);
    let key = record.key.clone();
    insert_waiting_prompt(&store, "exact", "exact-target");
    insert_waiting_prompt(&store, "extended", "extended-target");
    insert_waiting_prompt(&store, "assistant", "assistant-target");
    insert_waiting_prompt(&store, "thinking", "thinking-target");
    insert_waiting_prompt(&store, "tool-input", "tool-input-target");
    let writer = FencedTurnRowStore::new(store.clone(), key, claim.claim_fence);
    writer
        .write_turn_rows(&[
            user_turn_with_content(0, "Remediation reference: ABR-exact"),
            user_turn_with_content(1, "Remediation reference: ABR-extended-more"),
            TurnRow {
                content: vec![ContentPart::new(
                    ContentKind::AssistantText,
                    "Remediation reference: ABR-assistant",
                )],
                ..turn_row(2)
            },
            TurnRow {
                role: "user",
                content: vec![ContentPart::new(
                    ContentKind::Thinking,
                    "Remediation reference: ABR-thinking",
                )],
                ..turn_row(3)
            },
            TurnRow {
                role: "user",
                content: vec![ContentPart::new(
                    ContentKind::ToolInput,
                    "Remediation reference: ABR-tool-input",
                )],
                ..turn_row(4)
            },
        ])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );

    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    let exact = store.remediation("exact").unwrap().unwrap();
    assert_eq!(exact.state, RemediationState::Watching);
    assert!(exact.effective_boundary_ms.is_some());
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&exact.definition_json).unwrap()["promptAction"],
        true
    );
    assert_eq!(
        store.remediation("extended").unwrap().unwrap().state,
        RemediationState::WaitingForPromptUse
    );
    assert_eq!(
        store.remediation("assistant").unwrap().unwrap().state,
        RemediationState::WaitingForPromptUse
    );
    for remediation_id in ["thinking", "tool-input"] {
        assert_eq!(
            store.remediation(remediation_id).unwrap().unwrap().state,
            RemediationState::WaitingForPromptUse
        );
    }
}

#[test]
fn prompt_marker_enrollment_rejects_synthetic_parts_and_keeps_real_text_in_mixed_turns() {
    use antiburn_local::analysis::ContentAuthority;

    let store = store();
    let (record, claim) = claimed_projection(&store, "prompt-marker-authority", 100, 60);
    for id in ["synthetic", "mixed-synthetic", "mixed-user", "api-user"] {
        insert_waiting_prompt(&store, id, &format!("target-{id}"));
    }
    let synthetic = |id: &str| {
        ContentPart::new(
            ContentKind::UserText,
            format!("Remediation reference: ABR-{id}"),
        )
        .with_authority(ContentAuthority::Unknown)
    };
    FencedTurnRowStore::new(store.clone(), record.key.clone(), claim.claim_fence)
        .write_turn_rows(&[
            TurnRow {
                role: "user",
                content: vec![synthetic("synthetic")],
                ..turn_row(0)
            },
            TurnRow {
                role: "user",
                content: vec![
                    synthetic("mixed-synthetic"),
                    ContentPart::new(
                        ContentKind::UserText,
                        "Remediation reference: ABR-mixed-user",
                    ),
                ],
                ..turn_row(1)
            },
            user_turn_with_content(2, "Remediation reference: ABR-api-user"),
        ])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    for id in ["synthetic", "mixed-synthetic"] {
        assert_eq!(
            store.remediation(id).unwrap().unwrap().state,
            RemediationState::WaitingForPromptUse,
            "synthetic part {id} must not activate a copied prompt"
        );
    }
    for id in ["mixed-user", "api-user"] {
        assert_eq!(
            store.remediation(id).unwrap().unwrap().state,
            RemediationState::Watching,
            "accepted user text {id} does not need separate human-approval metadata"
        );
    }
}

#[test]
fn prompt_marker_enrollment_does_not_promote_unknown_authority_from_form_answers() {
    use antiburn_local::analysis::ContentAuthority;
    use antiburn_local::analysis::jev_evidence::{
        JevScopeEvidenceProvenance, JevScopeEvidenceRole, JevScopeEvidenceSource, JevUserAnswer,
        JevUserAnswerOrigin, JevUserAnswerStatus,
    };

    let store = store();
    let (record, claim) = claimed_projection(&store, "prompt-form-answer", 100, 60);
    insert_waiting_prompt(&store, "form-answer", "form-target");
    let marker = "Remediation reference: ABR-form-answer";
    let answer = JevUserAnswer {
        source: JevScopeEvidenceSource {
            source_format: antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1,
            role: JevScopeEvidenceRole::Tool,
            native_record_id: Some("form-result".into()),
            call_id: Some("question-call".into()),
            question_id: Some("question".into()),
            order: 0,
            acceptance_order: Some(1),
            provenance: JevScopeEvidenceProvenance::RecognizedQuestionWorkflow,
            producer_revision: "test-producer".into(),
            normalization_revision: 1,
            bindings: Vec::new(),
            truncated: false,
        },
        prompt: "What should happen next?".into(),
        header: None,
        context: None,
        comment: None,
        options: Vec::new(),
        multi_select: Some(false),
        selections: Vec::new(),
        free_text: Some(marker.into()),
        status: JevUserAnswerStatus::Submitted,
        origin: JevUserAnswerOrigin::User,
    };
    assert!(answer.is_authoritative_user_response());
    let user_part = ContentPart::new(ContentKind::UserText, marker)
        .with_authority(ContentAuthority::Unknown)
        .with_scope_evidence(vec![answer.clone()], Vec::new())
        .unwrap();
    let tool_part = ContentPart::new(ContentKind::ToolResult, marker)
        .with_scope_evidence(vec![answer], Vec::new())
        .unwrap();
    FencedTurnRowStore::new(store.clone(), record.key.clone(), claim.claim_fence)
        .write_turn_rows(&[TurnRow {
            role: "user",
            content: vec![user_part, tool_part],
            ..turn_row(0)
        }])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    assert_eq!(
        store.remediation("form-answer").unwrap().unwrap().state,
        RemediationState::WaitingForPromptUse
    );
}

#[test]
fn a_prompt_group_marker_activates_every_selected_action_without_using_other_content() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "prompt-group-marker", 100, 60);
    let key = record.key.clone();
    insert_waiting_prompt_group(&store, "group-one", "target-one", "shared-group");
    insert_waiting_prompt_group(&store, "group-two", "target-two", "shared-group");
    insert_waiting_prompt_group(
        &store,
        "group-extended",
        "target-three",
        "shared-group-extra",
    );
    let writer = FencedTurnRowStore::new(store.clone(), key, claim.claim_fence);
    writer
        .write_turn_rows(&[
            user_turn_with_content(0, "Remediation reference: ABR-shared-group"),
            TurnRow {
                content: vec![ContentPart::new(
                    ContentKind::AssistantText,
                    "Remediation reference: ABR-shared-group-extra",
                )],
                ..turn_row(1)
            },
        ])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );

    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    for remediation_id in ["group-one", "group-two"] {
        assert_eq!(
            store.remediation(remediation_id).unwrap().unwrap().state,
            RemediationState::Watching
        );
    }
    assert_eq!(
        store.remediation("group-extended").unwrap().unwrap().state,
        RemediationState::WaitingForPromptUse
    );
}

#[test]
fn per_attempt_markers_activate_only_selected_rows_from_legacy_prompt_groups() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "selected-attempt-markers", 100, 60);
    for (id, group) in [
        ("selected-one", "old-group"),
        ("unselected-one", "old-group"),
        ("selected-two", "other-group"),
        ("unselected-two", "other-group"),
    ] {
        insert_waiting_prompt_group(&store, id, &format!("target-{id}"), group);
    }
    insert_waiting_prompt(&store, "new-selected", "new-selected-target");
    insert_waiting_prompt(&store, "new-unselected", "new-unselected-target");
    FencedTurnRowStore::new(store.clone(), record.key.clone(), claim.claim_fence)
        .write_turn_rows(&[user_turn_with_content(
            0,
            "Remediation reference: ABR-selected-one\n\
             Remediation reference: ABR-selected-two\n\
             Remediation reference: ABR-new-selected",
        )])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    for id in ["selected-one", "selected-two", "new-selected"] {
        assert_eq!(
            store.remediation(id).unwrap().unwrap().state,
            RemediationState::Watching
        );
    }
    for id in ["unselected-one", "unselected-two", "new-unselected"] {
        assert_eq!(
            store.remediation(id).unwrap().unwrap().state,
            RemediationState::WaitingForPromptUse
        );
    }
}

#[test]
fn prompt_activation_sets_the_action_boundary_and_dirties_only_the_activated_cycle() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "prompt-activation-boundary", 100, 60);
    let key = record.key.clone();
    insert_waiting_prompt_group_with_snapshot(&store, "activated", "target", "shared-group");
    insert_waiting_prompt_group(&store, "untouched", "other-target", "other-group");
    let writer = FencedTurnRowStore::new(store.clone(), key, claim.claim_fence);
    writer
        .write_turn_rows(&[user_turn_with_content(
            0,
            "Remediation reference: ABR-shared-group",
        )])
        .unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );

    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );

    let activated = store.remediation("activated").unwrap().unwrap();
    assert_eq!(activated.state, RemediationState::Watching);
    assert!(activated.effective_boundary_ms.is_some());
    assert!(activated.dirty_revision > activated.evaluated_revision);
    assert_eq!(
        store.remediation("untouched").unwrap().unwrap().state,
        RemediationState::WaitingForPromptUse
    );
}

/* R6: `published_fence` itself — a winning publish stamps it, a lost race
 * and every other evidence transition leave it exactly where it was. */

#[test]
fn publish_projections_stamps_published_fence_with_the_completion_claim_fence() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "publish-stamps-fence", 100, 60);
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer.write_turn_rows(&[turn_row(0)]).unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );

    assert_eq!(
        store.evidence(&key).unwrap().unwrap().published_fence,
        Some(claim.claim_fence)
    );
}

#[test]
fn a_lost_race_does_not_stamp_published_fence() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "lost-race-no-fence-stamp", 100, 60);
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer.write_turn_rows(&[turn_row(0)]).unwrap();
    advance_source_generation_past(&store, &key);
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );

    assert!(
        !store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );

    assert_eq!(store.evidence(&key).unwrap().unwrap().published_fence, None);
}

#[test]
fn a_requeue_and_a_reclaim_leave_published_fence_intact() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "requeue-claim-preserve-fence", 100, 60);
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer.write_turn_rows(&[turn_row(0)]).unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    let published_fence = store.evidence(&key).unwrap().unwrap().published_fence;
    assert_eq!(published_fence, Some(claim.claim_fence));

    // A fingerprint change requeues the session: status flips back to
    // `pending`. Only the next winning publish may move `published_fence`.
    mark_evidence_pending_in(&store.lock(), &key).unwrap();
    assert_eq!(
        store.evidence(&key).unwrap().unwrap().published_fence,
        published_fence
    );

    // The worker reclaims it: status flips to `processing` and `claim_fence`
    // bumps, while `published_fence` still names the earlier, winning fence.
    let next_claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .expect("reclaimable");
    assert_eq!(next_claim.claim_fence, claim.claim_fence + 1);
    assert_eq!(
        store.evidence(&key).unwrap().unwrap().published_fence,
        published_fence
    );
}

#[test]
fn fail_evidence_leaves_published_fence_intact() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "fail-preserve-fence", 100, 60);
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer.write_turn_rows(&[turn_row(0)]).unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );
    let published_fence = store.evidence(&key).unwrap().unwrap().published_fence;

    mark_evidence_pending_in(&store.lock(), &key).unwrap();
    let next_claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .expect("reclaimable");
    assert!(
        store
            .fail_evidence(
                &next_claim,
                EvidenceFailure::Retry {
                    next_attempt_at_epoch: 300,
                    counts_as_attempt: true,
                },
                "transient",
            )
            .unwrap()
    );

    assert_eq!(
        store.evidence(&key).unwrap().unwrap().published_fence,
        published_fence
    );
}

/// The published-analysis carve-out this change exists for: a session
/// requeued after a publish (an actively-written transcript, fingerprinted
/// again) still serves its last published rows, not `None`, while the fresh
/// pass is only queued and has not run yet.
#[test]
fn published_turn_rows_serves_the_last_published_fence_after_a_requeue() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "requeue-after-publish", 100, 60);
    let key = record.key.clone();
    let writer = FencedTurnRowStore::new(store.clone(), key.clone(), claim.claim_fence);
    writer.write_turn_rows(&[turn_row(0), turn_row(1)]).unwrap();
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, None, &completion, &[], &[])
            .unwrap()
    );

    mark_evidence_pending_in(&store.lock(), &key).unwrap();
    assert_eq!(
        store.evidence(&key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );

    assert_eq!(
        store.published_turn_rows(&key).unwrap(),
        Some(vec![turn_row(0), turn_row(1)]),
        "a requeue must not hide the last published pass's rows"
    );
}

#[test]
#[ignore = "Runs the large synthetic session reproduction."]
fn large_resumed_publication_reports_contention() {
    use std::time::Instant;
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let fingerprint = "sv1:synthetic-large-session";
    let mut record = session("synthetic-large-session", 1_000);
    record.source_fingerprint = Some(fingerprint.into());
    store
        .upsert_sessions(
            std::slice::from_ref(&record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let start = Instant::now();
    {
        let mut connection = store.lock();
        let tx = connection.transaction().unwrap();
        tx.execute_batch(
            "WITH RECURSIVE sequence(i) AS (
                 SELECT 0 UNION ALL SELECT i + 1 FROM sequence WHERE i < 310906
             ), rows AS (
                 SELECT i,
                        CASE WHEN i < 310841 THEN 1 ELSE 2 END AS fence,
                        CASE WHEN i < 36787 OR (i >= 310841 AND i < 310883)
                             THEN 'main' ELSE 'delegated' END AS scope,
                        CASE WHEN i < 36787 OR (i >= 310841 AND i < 310883)
                             THEN 'main'
                             WHEN i >= 310883 THEN 'child-0'
                             ELSE 'child-' || (i % 855) END AS source
                   FROM sequence
             )
             INSERT INTO turn (
                 environment_key, agent, session_id, claim_fence, source_key,
                 thread_id, turn_index, scope, child_id, role, ts_ms, model,
                 input_tokens, cache_read_tokens, cache_write_tokens,
                 output_tokens, is_compaction_boundary, uuid
             )
             SELECT 'native', 'claude-code', 'synthetic-large-session', fence,
                    source, source, i, scope,
                    CASE WHEN scope = 'main' THEN NULL ELSE source END,
                    CASE WHEN i % 2 = 0 THEN 'assistant' ELSE 'user' END,
                    1700000000000 + i * 5000, 'claude-opus-4-6',
                    1000, 2000, 100, 100, 0, 'synthetic-' || i
               FROM rows;
             INSERT INTO turn_content (turn_rowid, part_index, kind, content, truncated, authority)
                 SELECT rowid, 0, 'text', zeroblob(1275), 0, role FROM turn;
             UPDATE session_evidence
                SET status = 'processing', claim_fence = 2,
                    published_fence = 1, evidence_json = '{}';",
        )
        .unwrap();
        tx.commit().unwrap();
    }
    eprintln!("REPRO seed_seconds={:.3}", start.elapsed().as_secs_f64());
    let generation: i64 = store
        .lock()
        .query_row("SELECT source_generation FROM session", [], |r| r.get(0))
        .unwrap();
    let projection = projection_record(record.key.clone(), fingerprint, generation);
    let completion = EvidenceCompletion {
        claim_fence: 2,
        status: PublishedEvidence::Ready,
        evidence_schema_revision: 1,
        evidence_json: crate::store::test_support::evidence_json(&record.key),
    };
    let sources: Vec<SourcePublishOutcome> = std::iter::once("main".to_string())
        .chain((0..855).map(|i| format!("child-{i}")))
        .map(|source_key| SourcePublishOutcome {
            source_key,
            mode: SourcePublishMode::Resumed,
            resume: None,
        })
        .collect();
    std::thread::scope(|scope| {
        let task = scope.spawn(|| {
            let start = Instant::now();
            assert!(
                store
                    .publish_projections(&projection, None, &completion, &[], &sources)
                    .unwrap()
            );
            eprintln!("REPRO publish_seconds={:.3}", start.elapsed().as_secs_f64());
        });
        let mut maximum_wait = std::time::Duration::ZERO;
        while !task.is_finished() {
            let start = Instant::now();
            store.settings().unwrap();
            maximum_wait = maximum_wait.max(start.elapsed());
            std::thread::sleep(std::time::Duration::from_millis(1));
        }
        eprintln!(
            "REPRO publish_settings_max_wait_seconds={:.3}",
            maximum_wait.as_secs_f64()
        );
        task.join().unwrap();
    });
    {
        let connection = store.lock();
        let (rows, published, sources, content_rows): (i64, i64, i64, i64) = connection
            .query_row(
                "SELECT COUNT(*), SUM(claim_fence = 1), COUNT(DISTINCT source_key),
                        (SELECT COUNT(*) FROM turn_content) FROM turn",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
            )
            .unwrap();
        assert_eq!(
            (rows, published, sources, content_rows),
            (310_907, 310_907, 856, 310_907)
        );
    }
    let start = Instant::now();
    let export = crate::diagnostics_export::build(directory.path(), "0.5.2".into())
        .unwrap()
        .to_json()
        .unwrap();
    eprintln!(
        "REPRO export_seconds={:.3} export_bytes={}",
        start.elapsed().as_secs_f64(),
        export.len()
    );
}
