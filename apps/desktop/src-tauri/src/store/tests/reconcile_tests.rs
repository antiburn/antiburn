use super::*;

#[test]
fn parser_50_requeues_legacy_path_only_reads_and_rejects_their_resume_state() {
    use antiburn_local::analysis::{ContentKind, ContentPart, StoredResume};

    let store = store();
    let record = seed_current_session_evidence(&store, "read-range-upgrade");
    let key = antiburn_local::analysis::TurnSessionKey {
        environment_key: &record.key.environment_key,
        agent: &record.key.agent,
        session_id: &record.key.session_id,
    };
    let mut row = turn_row(0);
    row.content = vec![
        ContentPart::new(
            ContentKind::ToolInput,
            r#"{"file_path":"src/a.rs","offset":7,"limit":3}"#,
        )
        .with_tool_identity(Some("Read".into()), Some("read-call".into())),
    ];
    insert_turn_rows(&store.lock(), &key, 4, &[row]).unwrap();
    let current_resume = crate::analysis::resume_revisions();
    let stale_resume = StoredResume {
        snapshot: vec![],
        snapshot_revision: current_resume.snapshot_revision,
        parser_revision: 49,
        analyzer_revision: current_resume.analyzer_revision,
        metrics_schema_revision: current_resume.metrics_schema_revision,
        evidence_schema_revision: current_resume.evidence_schema_revision,
        coverage_schema_revision: current_resume.coverage_schema_revision,
        source_fingerprint: "sv1:current".into(),
    };
    {
        let conn = store.lock();
        conn.execute(
            "UPDATE evidence_claim_fence_seq SET value = MAX(value, 4) WHERE id = 1",
            [],
        )
        .unwrap();
        conn.execute("UPDATE turn_content SET normalized_fields_json = json_remove(normalized_fields_json, '$.values.read_file_request')", []).unwrap();
        conn.execute(
            "UPDATE session_evidence SET parser_revision = 49, published_fence = 4",
            [],
        )
        .unwrap();
        conn.execute("UPDATE session_analysis SET parser_revision = 49", [])
            .unwrap();
        antiburn_local::analysis::insert_source_resume(&conn, &key, "read-source", &stale_resume)
            .unwrap();
        let fields: String = conn
            .query_row(
                "SELECT normalized_fields_json FROM turn_content",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let fields: serde_json::Value = serde_json::from_str(&fields).unwrap();
        assert_eq!(
            fields["values"]["read_file_path"],
            r#"{"paths":["src/a.rs"]}"#
        );
        assert!(fields["values"].get("read_file_request").is_none());
    }
    let before = store.session_source_state(&record.key).unwrap().unwrap();
    let revisions = projection_revisions();
    assert_eq!(revisions.parser_revision, 70);
    assert_eq!(revisions.evidence_schema_revision, 22);
    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );
    assert_eq!(
        store.evidence(&record.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
    assert_eq!(
        store.session_source_state(&record.key).unwrap().unwrap(),
        before
    );
    assert!(!current_resume.matches(&stale_resume));
    assert_eq!(store.purge_stale_source_resume(current_resume).unwrap(), 1);
    let claim = store
        .claim_next_evidence(&["claude-code"], 1000, 60)
        .unwrap()
        .unwrap();
    assert!(claim.claim_fence > 4);
    assert_eq!(claim.source_generation, before.source_generation);
}

/// Parser revision 53 adds OMP startup skills and `skill://` uses. A
/// completed OMP session from revision 52 has an unchanged source file, so
/// only the revision change can requeue it.
#[test]
fn parser_53_requeues_completed_omp_sessions() {
    let store = store();
    let mut omp = session("omp-startup-context", 1_000);
    omp.key.agent = "omp".to_owned();
    omp.source_label = "/synthetic/omp-startup-context.jsonl".to_owned();
    omp.source_fingerprint = Some("sv1:current".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&omp),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let revisions = crate::analysis::projection_revisions();
    assert_eq!(revisions.parser_revision, 70);
    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET status = 'ready', analyzed_generation = 1,
                    processed_fingerprint = 'sv1:current', parser_revision = 52,
                    analyzer_revision = ?4, evidence_schema_revision = ?5,
                    evidence_json = '{\"groups\":[]}',
                    retry_count = 0, claim_fence = 4, analyzed_at_epoch = 900
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                omp.key.environment_key,
                omp.key.agent,
                omp.key.session_id,
                revisions.analyzer_revision,
                revisions.evidence_schema_revision,
            ],
        )
        .unwrap();
    let before = store.session_source_state(&omp.key).unwrap().unwrap();

    assert_eq!(
        store
            .reconcile_evidence_revisions(&crate::agents::evidence_cohort(), revisions)
            .unwrap(),
        1
    );
    assert_eq!(
        store.evidence(&omp.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
    assert_eq!(
        store.session_source_state(&omp.key).unwrap().unwrap(),
        before
    );
}

#[test]
fn parser_65_requeues_parser_64_evidence_without_changing_source_progress() {
    prior_parser_evidence_requeues_without_changing_source_progress(64);
}

#[test]
fn parser_67_requeues_parser_66_evidence_without_changing_source_progress() {
    prior_parser_evidence_requeues_without_changing_source_progress(66);
}

#[test]
fn parser_68_requeues_parser_67_evidence_without_changing_source_progress() {
    prior_parser_evidence_requeues_without_changing_source_progress(67);
}

#[test]
fn parser_69_requeues_parser_68_evidence_without_changing_source_progress() {
    prior_parser_evidence_requeues_without_changing_source_progress(68);
}

#[test]
fn parser_70_requeues_parser_69_evidence_without_changing_source_progress() {
    prior_parser_evidence_requeues_without_changing_source_progress(69);
}

fn prior_parser_evidence_requeues_without_changing_source_progress(parser_revision: i64) {
    let store = store();
    let record = seed_current_session_evidence(&store, "parser-65-requeue");
    store
        .lock()
        .execute(
            "UPDATE session_evidence SET parser_revision = ?1",
            [parser_revision],
        )
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE session_analysis SET parser_revision = ?1",
            [parser_revision],
        )
        .unwrap();
    let before = store.session_source_state(&record.key).unwrap().unwrap();
    let revisions = projection_revisions();
    assert_eq!(revisions.parser_revision, 70);
    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );
    let evidence = store.evidence(&record.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Pending);
    assert_eq!(evidence.evidence_json.as_deref(), Some("{\"groups\":[]}"));
    assert_eq!(
        store.session_source_state(&record.key).unwrap().unwrap(),
        before
    );
    assert!(
        store
            .claim_next_evidence(&["claude-code"], 1000, 60)
            .unwrap()
            .is_some()
    );
}

#[test]
fn pi_accounting_upgrade_invalidates_only_prior_pi_evidence() {
    let store = store();
    let other = seed_current_session_evidence(&store, "unchanged");
    let mut pi = session("pi-accounting-upgrade", 1_000);
    pi.key.agent = "pi".to_owned();
    pi.source_fingerprint = Some("sv1:synthetic".to_owned());
    store
        .upsert_sessions(std::slice::from_ref(&pi), &["pi"])
        .unwrap();
    let before = store.session_source_state(&pi.key).unwrap().unwrap();
    {
        let db = store.lock();
        db.execute(
            "UPDATE session_evidence SET status='ready', parser_revision=68,
                analyzed_generation=1, processed_fingerprint='sv1:synthetic'
             WHERE agent='pi'",
            [],
        )
        .unwrap();
        db.execute_batch(super::schema::MIGRATIONS[108]).unwrap();
        let stale: Vec<String> = db
            .prepare("SELECT agent FROM session_evidence WHERE parser_revision IS NULL")
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap();
        assert_eq!(stale, ["pi"]);
    }
    assert_eq!(
        store
            .reconcile_evidence_revisions(&["pi"], projection_revisions())
            .unwrap(),
        1
    );
    assert_eq!(
        store.session_source_state(&pi.key).unwrap().unwrap(),
        before
    );
    assert_eq!(
        store.evidence(&pi.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
    assert_eq!(
        store.evidence(&other.key).unwrap().unwrap().status,
        EvidenceStatus::Ready
    );
}

#[test]
fn reconciling_backfills_existing_pi_sessions_with_current_revisions() {
    let store = store();
    let mut pi = session("pi-upgrade-enrollment", 1_000);
    pi.key.agent = "pi".to_owned();
    pi.source_label = "/synthetic/pi-upgrade-enrollment.jsonl".to_owned();
    pi.source_fingerprint = Some("sv1:synthetic".to_owned());
    store
        .upsert_sessions(std::slice::from_ref(&pi), &[])
        .unwrap();
    assert!(store.evidence(&pi.key).unwrap().is_none());

    assert_eq!(
        store
            .reconcile_evidence_revisions(
                &crate::agents::evidence_cohort(),
                crate::analysis::projection_revisions(),
            )
            .unwrap(),
        1
    );
    assert_eq!(
        store.evidence(&pi.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
    assert_eq!(
        crate::analysis::projection_revisions(),
        ProjectionRevisions {
            parser_revision: crate::analysis::projection_revisions().parser_revision,
            analyzer_revision: 26,
            metrics_schema_revision: antiburn_local::analysis::METRICS_SCHEMA_REVISION,
            evidence_schema_revision: 22,
        }
    );
}

#[test]
fn a_revision_change_requeues_session_evidence_without_touching_the_generation() {
    let store = store();
    let record = seed_current_session_evidence(&store, "revision-requeue");
    // Set nonzero retry state first. Then the test can show that
    // reconcile resets the state, not that it was already zero.
    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET retry_count = 3, last_error = 'stale attempt',
                    next_attempt_at_epoch = 500
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();
    let before = store.session_source_state(&record.key).unwrap().unwrap();
    let revisions = ProjectionRevisions {
        evidence_schema_revision: 2,
        ..projection_revisions()
    };

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );

    let evidence = store.evidence(&record.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Pending);
    assert_eq!(evidence.evidence_json.as_deref(), Some("{\"groups\":[]}"));
    assert_eq!(evidence.retry_count, 0);
    assert_eq!(evidence.last_error, None);
    assert_eq!(evidence.next_attempt_at_epoch, None);
    assert_eq!(
        store.session_source_state(&record.key).unwrap().unwrap(),
        before
    );
}

// The tests below pin `reconcile_evidence_revisions`'s individual requeue
// decisions. Each test isolates one arm of its SQL. A future edit that
// changes requeue behavior then fails one named test.

#[test]
fn a_parser_revision_mismatch_alone_requeues_and_resets_retry_state() {
    let store = store();
    let record = seed_current_session_evidence(&store, "parser-revision-requeue");
    // Set nonzero retry state first. Then the test can show that
    // reconcile resets the state, not that it was already zero.
    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET retry_count = 3, last_error = 'stale attempt',
                    next_attempt_at_epoch = 500
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();
    let before = store.session_source_state(&record.key).unwrap().unwrap();
    let revisions = ProjectionRevisions {
        parser_revision: 2,
        ..projection_revisions()
    };

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );

    let evidence = store.evidence(&record.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Pending);
    assert_eq!(evidence.retry_count, 0);
    assert_eq!(evidence.last_error, None);
    assert_eq!(evidence.next_attempt_at_epoch, None);
    assert_eq!(
        store.session_source_state(&record.key).unwrap().unwrap(),
        before
    );
}

#[test]
fn an_analyzer_revision_mismatch_alone_requeues_session_evidence() {
    let store = store();
    let record = seed_current_session_evidence(&store, "analyzer-revision-requeue");
    let before = store.session_source_state(&record.key).unwrap().unwrap();
    let revisions = ProjectionRevisions {
        analyzer_revision: 2,
        ..projection_revisions()
    };

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );

    let evidence = store.evidence(&record.key).unwrap().unwrap();
    assert_eq!(evidence.status, EvidenceStatus::Pending);
    assert_eq!(evidence.evidence_json.as_deref(), Some("{\"groups\":[]}"));
    assert_eq!(
        store.session_source_state(&record.key).unwrap().unwrap(),
        before
    );
}

#[test]
fn a_stale_metrics_schema_revision_in_session_analysis_requeues_a_current_row() {
    let store = store();
    let record = seed_current_session_evidence(&store, "metrics-stale-requeue");
    // The evidence row's own columns, and `analyzed_generation`, are current.
    // Only the joined `session_analysis` row's `metrics_schema_revision` is
    // stale, so this isolates the missing-analysis requeue arm.
    store
        .lock()
        .execute(
            "UPDATE session_analysis SET metrics_schema_revision = 0
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], projection_revisions())
            .unwrap(),
        1
    );

    assert_eq!(
        store.evidence(&record.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}

#[test]
fn a_missing_session_analysis_row_requeues_an_otherwise_current_evidence_row() {
    let store = store();
    let record = seed_ready_evidence_row(&store, "metrics-missing-requeue");

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], projection_revisions())
            .unwrap(),
        1
    );

    assert_eq!(
        store.evidence(&record.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}

#[test]
fn an_analyzed_generation_behind_the_session_requeues_even_when_revisions_match() {
    let store = store();
    let record = seed_current_session_evidence(&store, "generation-behind-requeue");
    // Increase the session's generation directly. This bypasses
    // `upsert_sessions` and tests only the generation check in
    // `reconcile_evidence_revisions`.
    store
        .lock()
        .execute(
            "UPDATE session SET source_generation = 2
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], projection_revisions())
            .unwrap(),
        1
    );

    assert_eq!(
        store.evidence(&record.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}

#[test]
fn a_failed_row_with_a_revision_mismatch_requeues_despite_its_status() {
    let store = store();
    let record = seed_current_session_evidence(&store, "failed-revision-requeue");
    store
        .lock()
        .execute(
            "UPDATE session_evidence SET status = 'failed', last_error = 'earlier failure'
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();
    let revisions = ProjectionRevisions {
        evidence_schema_revision: 2,
        ..projection_revisions()
    };

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );

    assert_eq!(
        store.evidence(&record.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}

#[test]
fn a_failed_row_current_except_for_a_missing_analysis_row_does_not_requeue() {
    let store = store();
    let record = seed_ready_evidence_row(&store, "failed-missing-analysis-guard");
    store
        .lock()
        .execute(
            "UPDATE session_evidence SET status = 'failed', last_error = 'earlier failure'
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();
    let before = store.evidence(&record.key).unwrap().unwrap();

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], projection_revisions())
            .unwrap(),
        0
    );

    assert_eq!(store.evidence(&record.key).unwrap().unwrap(), before);
}

#[test]
fn an_unsupported_row_with_a_revision_mismatch_requeues_despite_its_status() {
    let store = store();
    let record = seed_current_session_evidence(&store, "unsupported-revision-requeue");
    store
        .lock()
        .execute(
            "UPDATE session_evidence SET status = 'unsupported'
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();
    let revisions = ProjectionRevisions {
        evidence_schema_revision: 2,
        ..projection_revisions()
    };

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );

    assert_eq!(
        store.evidence(&record.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}

#[test]
fn an_unsupported_row_current_except_for_a_missing_analysis_row_does_not_requeue() {
    let store = store();
    let record = seed_ready_evidence_row(&store, "unsupported-missing-analysis-guard");
    store
        .lock()
        .execute(
            "UPDATE session_evidence SET status = 'unsupported'
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();
    let before = store.evidence(&record.key).unwrap().unwrap();

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], projection_revisions())
            .unwrap(),
        0
    );

    assert_eq!(store.evidence(&record.key).unwrap().unwrap(), before);
}

#[test]
fn a_stale_row_for_an_agent_outside_the_list_is_neither_enrolled_nor_requeued() {
    let store = store();
    let claude = seed_current_session_evidence(&store, "agent-filter-claude");
    let mut codex = session("agent-filter-codex", 1_000);
    codex.key.agent = "codex".into();
    codex.source_fingerprint = Some("sv1:current".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&codex),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .save_analysis(
            &projection_record(codex.key.clone(), "sv1:current", 1),
            None,
        )
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET status = 'ready', analyzed_generation = 1,
                    processed_fingerprint = 'sv1:current', parser_revision = 1,
                    analyzer_revision = 1, evidence_schema_revision = 1,
                    evidence_json = '{\"groups\":[]}',
                    retry_count = 0, claim_fence = 4, analyzed_at_epoch = 900
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                codex.key.environment_key,
                codex.key.agent,
                codex.key.session_id
            ],
        )
        .unwrap();
    let codex_before = store.evidence(&codex.key).unwrap().unwrap();
    let mut codex_unseen = session("agent-filter-codex-unseen", 1_000);
    codex_unseen.key.agent = "codex".into();
    store
        .upsert_sessions(std::slice::from_ref(&codex_unseen), &[])
        .unwrap();
    // The mismatch spans two revisions, not one. An agent-filter
    // bug would still requeue this row.
    let revisions = ProjectionRevisions {
        evidence_schema_revision: 2,
        ..projection_revisions()
    };

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        1
    );

    assert_eq!(
        store.evidence(&claude.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
    assert_eq!(store.evidence(&codex.key).unwrap().unwrap(), codex_before);
    assert!(store.evidence(&codex_unseen.key).unwrap().is_none());
}

#[test]
fn reconcile_counts_enrollment_and_requeue_together_in_one_call() {
    let store = store();
    let requeue_target = seed_current_session_evidence(&store, "combined-requeue");
    let mut new_session = session("combined-enroll", 1_000);
    new_session.source_fingerprint = Some("sv1:new".into());
    store
        .upsert_sessions(std::slice::from_ref(&new_session), &[])
        .unwrap();
    assert!(store.evidence(&new_session.key).unwrap().is_none());
    let revisions = ProjectionRevisions {
        parser_revision: 2,
        ..projection_revisions()
    };

    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], revisions)
            .unwrap(),
        2
    );

    assert!(store.evidence(&new_session.key).unwrap().is_some());
    assert_eq!(
        store.evidence(&requeue_target.key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}
