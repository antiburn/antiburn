use std::path::Path;

use antiburn_local::analysis::{
    MemoryTurnRowStore, TurnRowStore, TurnScope, count_turn_rows, insert_turn_rows,
};
use antiburn_local::model::AgentKind;

use super::model::{
    PublishedEvidence, SESSION_DATA_RETENTION_DAYS_30, SESSION_DATA_RETENTION_DAYS_90,
};
use super::*;

mod activity_tests;
mod claim_fence_tests;
mod coverage_tests;
mod evidence_tests;
mod reader_tests;
mod reconcile_tests;
mod remediation_tests;
mod resume_tests;
mod revision_tests;
mod session_write_tests;
mod settings_tests;
mod turn_row_tests;

fn store() -> Store {
    Store::open_in_memory(Path::new("/tmp/antiburn-test-state")).expect("in-memory store")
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
        surface: "cli".into(),
        updated_at_epoch: Some(updated_at),
        activity_cursor: String::new(),
        activity_source: "mtime".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: None,
    }
}

fn seed_historical_sessions(store: &Store, count: usize) {
    let mut connection = store.lock();
    let transaction = connection.transaction().unwrap();
    {
        let mut insert = transaction
            .prepare(
                "INSERT INTO session (
                     environment_key, agent, session_id, source_kind, source_label,
                     updated_at_epoch, first_seen_at, last_seen_at
                 ) VALUES ('native', 'cursor', ?1, 'file', ?2, 1,
                           '2025-01-01T00:00:00Z', '2025-01-01T00:00:00Z')",
            )
            .unwrap();
        for index in 0..count {
            let session_id = format!("historical-{index}");
            let source_label = format!("/history/{index}.jsonl");
            insert.execute(params![session_id, source_label]).unwrap();
        }
    }
    transaction.commit().unwrap();
}

fn bounded_activity_history_result(
    history_count: usize,
) -> HashMap<SessionActivityKey, SessionRecord> {
    let store = store();
    seed_historical_sessions(&store, history_count);

    let mut native = session("current-native", 2_000);
    native.activity_cursor = "native-cursor".into();
    native.activity_source = "event".into();
    native.source_fingerprint = Some("native-fingerprint".into());
    let mut wsl = session("current-wsl", 2_100);
    wsl.key.environment_key = "wsl:ubuntu".into();
    wsl.wsl_distro = Some("Ubuntu".into());
    wsl.source_label = native.source_label.clone();
    wsl.activity_cursor = "wsl-cursor".into();
    store
        .upsert_sessions(&[native.clone(), wsl.clone()], &[])
        .unwrap();

    let keys = [
        SessionActivityKey::new(
            native.key.environment_key.clone(),
            native.key.agent.clone(),
            native.source_label.clone(),
        ),
        SessionActivityKey::new(
            wsl.key.environment_key.clone(),
            wsl.key.agent.clone(),
            wsl.source_label.clone(),
        ),
        SessionActivityKey::new("native", "claude-code", "/missing/recent.jsonl"),
    ];
    store.session_records_for_activity_keys(&keys).unwrap()
}

#[test]
fn bounded_activity_history_does_not_load_the_lifetime_corpus() {
    let small = bounded_activity_history_result(1_000);
    let large = bounded_activity_history_result(100_000);

    assert_eq!(small.len(), 2);
    assert_eq!(large.len(), 2);
    assert_eq!(small, large);

    let native_key = SessionActivityKey::new(
        "native",
        "claude-code",
        "/home/avery/.claude/projects/demo/current-native.jsonl",
    );
    let native = large.get(&native_key).expect("native prior state");
    assert_eq!(native.activity_cursor, "native-cursor");
    assert_eq!(native.activity_source, "event");
    assert_eq!(
        native.source_fingerprint.as_deref(),
        Some("native-fingerprint")
    );

    let wsl_key = SessionActivityKey::new(
        "wsl:ubuntu",
        "claude-code",
        "/home/avery/.claude/projects/demo/current-native.jsonl",
    );
    assert_eq!(
        large
            .get(&wsl_key)
            .and_then(|record| record.wsl_distro.as_deref()),
        Some("Ubuntu")
    );
}

#[test]
fn scan_history_queries_cross_the_key_batch_boundary() {
    let store = store();
    let records = (0..=SCAN_HISTORY_KEY_BATCH_SIZE)
        .map(|index| {
            let mut record = session(
                &format!("batch-{index:03}"),
                2_000 + i64::try_from(index).unwrap(),
            );
            record.source_label = format!("/batch/{index:03}.jsonl");
            record.activity_cursor = format!("cursor-{index:03}");
            record
        })
        .collect::<Vec<_>>();
    store
        .upsert_sessions(&records, &crate::agents::evidence_cohort())
        .unwrap();
    let activity_keys = records
        .iter()
        .map(|record| {
            SessionActivityKey::new(
                &record.key.environment_key,
                &record.key.agent,
                &record.source_label,
            )
        })
        .collect::<Vec<_>>();
    let by_activity = store
        .session_records_for_activity_keys(&activity_keys)
        .unwrap();
    assert_eq!(by_activity.len(), records.len());
    assert_eq!(
        by_activity
            .get(activity_keys.last().unwrap())
            .map(|record| record.activity_cursor.as_str()),
        Some("cursor-256")
    );

    let session_keys = records
        .iter()
        .map(|record| record.key.clone())
        .collect::<Vec<_>>();
    let by_session = store
        .session_records_for_session_keys(&session_keys)
        .unwrap();
    assert_eq!(by_session.len(), records.len());
    assert!(
        by_session
            .iter()
            .any(|record| record.key.session_id == "batch-256")
    );

    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET status = 'failed', last_error = ?1
              WHERE session_id IN ('batch-000', 'batch-256')",
            params![crate::insights_worker::EVIDENCE_ERROR_SOURCE_MISSING],
        )
        .unwrap();
    let missing = store
        .sessions_with_missing_source_for(&session_keys)
        .unwrap()
        .into_iter()
        .map(|key| key.session_id)
        .collect::<HashSet<_>>();
    assert_eq!(
        missing,
        HashSet::from(["batch-000".to_string(), "batch-256".to_string()])
    );
}

#[test]
fn title_history_cohort_preserves_all_native_agent_rows() {
    let store = store();
    let mut old_codex = session("old-codex", 1_000);
    old_codex.key.agent = "codex".into();
    let mut recent_codex = session("recent-codex", 2_000);
    recent_codex.key.agent = "codex".into();
    recent_codex.title = Some("Indexed title".into());
    recent_codex.title_source = Some("aiGenerated".into());
    let mut wsl_codex = recent_codex.clone();
    wsl_codex.key.environment_key = "wsl:ubuntu".into();
    wsl_codex.key.session_id = "wsl-codex".into();
    let recent_claude = session("recent-claude", 2_000);
    store
        .upsert_sessions(
            &[old_codex, recent_codex.clone(), wsl_codex, recent_claude],
            &[],
        )
        .unwrap();

    let session_ids = store.native_session_ids_for_agent("codex").unwrap();
    let records = store
        .session_records_for_session_keys(&[
            SessionKey::new("native", "codex", "old-codex"),
            SessionKey::new("native", "codex", "recent-codex"),
        ])
        .unwrap();

    assert_eq!(session_ids, ["old-codex", "recent-codex"]);
    assert_eq!(records.len(), 2);
    let recent = records
        .iter()
        .find(|record| record.key.session_id == "recent-codex")
        .expect("recent native Codex row");
    assert_eq!(recent.title.as_deref(), Some("Indexed title"));
    assert_eq!(recent.title_source.as_deref(), Some("aiGenerated"));
}

fn projection_revisions() -> ProjectionRevisions {
    crate::analysis::projection_revisions()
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
    let mut session = session(session_id, 1_000);
    let fingerprint = format!("sv1:{session_id}");
    session.source_fingerprint = Some(fingerprint.clone());
    store
        .upsert_sessions(
            std::slice::from_ref(&session),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let claim = store
        .claim_next_evidence(&["claude-code"], now_epoch, lease_secs)
        .unwrap()
        .unwrap();
    (
        projection_record(session.key, &fingerprint, claim.source_generation),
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
        evidence_schema_revision: crate::analysis::projection_revisions().evidence_schema_revision,
        evidence_json,
    }
}

/// Seed a session and mark its evidence row Ready with every column current,
/// but write no `session_analysis` row. Use this to isolate the
/// missing-analysis requeue arm from the `metrics_schema_revision` join it
/// depends on.
fn seed_ready_evidence_row(store: &Store, session_id: &str) -> SessionRecord {
    let mut record = session(session_id, 1_000);
    record.source_fingerprint = Some("sv1:current".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET status = 'ready', analyzed_generation = 1,
                    processed_fingerprint = 'sv1:current', parser_revision = ?4,
                    analyzer_revision = ?5, evidence_schema_revision = ?6,
                    evidence_json = '{\"groups\":[]}',
                    retry_count = 0, claim_fence = 4, analyzed_at_epoch = 900
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id,
                crate::analysis::projection_revisions().parser_revision,
                crate::analysis::projection_revisions().analyzer_revision,
                crate::analysis::projection_revisions().evidence_schema_revision,
            ],
        )
        .unwrap();
    record
}

fn seed_current_session_evidence(store: &Store, session_id: &str) -> SessionRecord {
    let record = seed_ready_evidence_row(store, session_id);
    store
        .save_analysis(
            &projection_record(record.key.clone(), "sv1:current", 1),
            None,
        )
        .unwrap();
    record
}

fn seed_revision_one_placeholder(store: &Store, session_id: &str) -> SessionRecord {
    let record = seed_current_session_evidence(store, session_id);
    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET evidence_json = '{\"state\":\"unimplemented\"}'
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )
        .unwrap();
    record
}

fn published_evidence_pass(record: &SessionRecord) -> crate::analysis::EvidencePass {
    let store: Arc<dyn TurnRowStore> =
        MemoryTurnRowStore::new("claude", record.key.session_id.clone());
    let mut pass = crate::analysis::evidence_pass_with_turn_rows(
        &[antiburn_local::analysis::SessionInput {
            agent: "claude".into(),
            session_id: record.key.session_id.clone(),
            source: antiburn_local::analysis::RawSource::Jsonl(
                r#"{"type":"assistant","timestamp":100,"message":{"id":"m","role":"assistant","model":"claude-opus-4-6","usage":{"input_tokens":2,"output_tokens":3},"content":[]}}
"#
                .into(),
            ),
            source_format: Default::default(),
            fork_parent_session_id: None,
        }],
        &|| false,
        Some(store),
    );
    pass.source_fingerprint = record.source_fingerprint.clone();
    pass.analysis.fingerprint = record
        .source_fingerprint
        .clone()
        .unwrap_or_else(|| crate::analysis::MISSING_FINGERPRINT.into());
    pass
}

fn assert_unchanged_session_evidence(
    session_id: &str,
    status: &str,
    retry_count: i64,
    claimed_at_epoch: Option<i64>,
    lease_expires_at_epoch: Option<i64>,
    next_attempt_at_epoch: Option<i64>,
    last_error: Option<&str>,
) {
    let store = store();
    let record = seed_current_session_evidence(&store, session_id);
    store
        .lock()
        .execute(
            "UPDATE session_evidence
                SET status = ?4, retry_count = ?5, claimed_at_epoch = ?6,
                    lease_expires_at_epoch = ?7, next_attempt_at_epoch = ?8,
                    last_error = ?9
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id,
                status,
                retry_count,
                claimed_at_epoch,
                lease_expires_at_epoch,
                next_attempt_at_epoch,
                last_error,
            ],
        )
        .unwrap();
    let before = store.evidence(&record.key).unwrap().unwrap();

    store
        .upsert_sessions(
            std::slice::from_ref(&record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    assert_eq!(
        store
            .reconcile_evidence_revisions(&["claude-code"], projection_revisions())
            .unwrap(),
        0
    );

    assert_eq!(store.evidence(&record.key).unwrap().unwrap(), before);
}

#[test]
fn a_fresh_database_is_migrated_to_the_latest_version() {
    let store = store();
    assert_eq!(
        store.schema_version().unwrap(),
        super::schema::MIGRATIONS.len() as i64
    );
}

#[test]
fn evidence_batch_preserves_keys_and_missing_rows_in_request_order() {
    let store = store();
    let first = seed_current_session_evidence(&store, "synthetic-batch-first");
    let second = seed_current_session_evidence(&store, "synthetic-batch-second");
    let missing = SessionKey::new("native", "claude-code", "synthetic-batch-missing");

    let rows = store
        .evidence_batch(&[second.key.clone(), missing, first.key.clone()])
        .unwrap();

    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].as_ref().map(|row| &row.key), Some(&second.key));
    assert!(rows[1].is_none());
    assert_eq!(rows[2].as_ref().map(|row| &row.key), Some(&first.key));
}

#[test]
fn a_fresh_database_selects_every_ten_percent_milestone() {
    let settings = store().settings().unwrap();

    for threshold in MILESTONE_OPTIONS {
        let expected = threshold % 10 == 0;
        assert_eq!(settings.milestones_5h.contains(threshold), expected);
        assert_eq!(settings.milestones_weekly.contains(threshold), expected);
    }
}

#[test]
fn session_analysis_holds_the_cache_values_and_the_projection_revisions() {
    let store = store();
    let connection = store.lock();
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_info('session_analysis')")
        .unwrap();
    let columns: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    assert_eq!(
        columns,
        vec![
            "environment_key",
            "agent",
            "session_id",
            "model_breakdown_json",
            "inclusive_models_json",
            "source_fingerprint",
            "pricing_generation",
            "analyzed_generation",
            "parser_revision",
            "analyzer_revision",
            "metrics_schema_revision",
            "initial_context_json",
            "source_summaries_json",
            "provider_hints_json",
            "pricing_breakdown_json",
        ]
    );
}

#[test]
fn account_observation_migration_initializes_the_latest_timestamp() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    for &sql in &super::schema::MIGRATIONS[..26] {
        connection.execute_batch(sql).unwrap();
    }
    connection
        .execute(
            "INSERT INTO provider_account_seen (
                agent, provider, account_key, first_seen_epoch
             ) VALUES ('pi', 'anthropic', ?1, 1234)",
            ["a".repeat(64)],
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 26).unwrap();

    let store = Store::from_connection(
        connection,
        Path::new("/tmp/antiburn-account-observation-migration-test").to_path_buf(),
    )
    .unwrap();
    let latest = store
        .lock()
        .query_row(
            "SELECT last_seen_epoch FROM provider_account_seen",
            [],
            |row| row.get::<_, i64>(0),
        )
        .unwrap();

    assert_eq!(latest, 1234);
}

#[test]
fn surface_migration_reopens_only_claude_rows_labelled_cli() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    for &sql in &super::schema::MIGRATIONS[..74] {
        connection.execute_batch(sql).unwrap();
    }
    for (agent, session_id, surface) in [
        ("claude-code", "desktop-labelled-cli", "cli"),
        ("claude-code", "already-ide", "ide_desktop"),
        ("codex", "codex-cli", "cli"),
    ] {
        connection
            .execute(
                "INSERT INTO session (
                    environment_key, agent, session_id, source_kind, source_label,
                    surface, first_seen_at, last_seen_at, activity_cursor
                 ) VALUES ('native', ?1, ?2, 'file', 'synthetic', ?3, 't', 't', 'cursor')",
                [agent, session_id, surface],
            )
            .unwrap();
    }
    connection
        .execute(
            "INSERT INTO setting (key, value)
             VALUES ('internal:historyDoneForRetentionDays', '90')",
            [],
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 74).unwrap();

    let store = Store::from_connection(
        connection,
        Path::new("/tmp/antiburn-surface-migration-test").to_path_buf(),
    )
    .unwrap();
    let cursor = |session_id: &str| {
        store
            .lock()
            .query_row(
                "SELECT activity_cursor FROM session WHERE session_id = ?1",
                [session_id],
                |row| row.get::<_, String>(0),
            )
            .unwrap()
    };

    assert_eq!(cursor("desktop-labelled-cli"), "");
    assert_eq!(cursor("already-ide"), "cursor");
    assert_eq!(cursor("codex-cli"), "cursor");
    // Older rows change only in the historical pass, so it must run again.
    assert_eq!(
        store
            .internal_value("internal:historyDoneForRetentionDays")
            .as_deref(),
        Some("")
    );
}

/// Opting out is a withdrawal, not a pause: nothing queued survives it, and
/// neither does the identifier that would let a later opt-in be joined to it.
#[test]
fn opting_out_destroys_the_queue_and_the_installation_identity() {
    let store = store();
    store
        .set_analytics_identity("11111111-1111-4111-8111-111111111111")
        .unwrap();
    store.queue_analytics_event("app_launched", "{}").unwrap();
    assert_eq!(store.pending_analytics_events(10).unwrap().len(), 1);
    assert!(store.analytics_identity().unwrap().is_some());

    store.clear_analytics().unwrap();

    assert!(store.pending_analytics_events(10).unwrap().is_empty());
    assert!(store.analytics_identity().unwrap().is_none());
}

#[test]
fn opt_out_signal_is_prioritized_over_a_full_backlog() {
    let store = store();
    for index in 0..500 {
        store
            .queue_analytics_event("antiburn.app_launched", &index.to_string())
            .unwrap();
    }
    store
        .queue_analytics_event("antiburn.analytics_opted_out", "opt-out")
        .unwrap();

    let pending = store.pending_analytics_events(1).unwrap();
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].1, "opt-out");
}

/// An undeliverable event is dropped rather than retried forever: a queue that
/// grows without bound on a machine that is offline for a week is a
/// disk-space bug, not a feature.
#[test]
fn events_are_given_up_on_after_a_bounded_number_of_attempts() {
    let store = store();
    store.queue_analytics_event("app_launched", "{}").unwrap();
    let ids: Vec<i64> = store
        .pending_analytics_events(10)
        .unwrap()
        .into_iter()
        .map(|(id, _)| id)
        .collect();

    for _ in 0..2 {
        assert_eq!(store.fail_analytics_events(&ids, 3).unwrap(), 0);
        assert_eq!(store.pending_analytics_events(10).unwrap().len(), 1);
    }
    assert_eq!(store.fail_analytics_events(&ids, 3).unwrap(), 1);
    assert!(store.pending_analytics_events(10).unwrap().is_empty());
}

#[test]
fn the_analytics_queue_reports_depth_and_keeps_the_newest_five_hundred() {
    let store = store();
    for index in 0..510 {
        store
            .queue_analytics_event("surface_viewed", &index.to_string())
            .unwrap();
        let depth = store.analytics_event_count().unwrap();
        assert_eq!(depth, (index + 1).min(500));
    }

    assert_eq!(store.analytics_event_count().unwrap(), 500);
    let pending = store.pending_analytics_events(500).unwrap();
    assert_eq!(pending.first().unwrap().1, "10");
    assert_eq!(pending.last().unwrap().1, "509");
}

#[test]
fn burn_check_snoozes_distinguish_empty_and_malformed_state() {
    let store = store();
    assert!(store.burn_check_snoozes().unwrap().is_empty());

    store.save_burn_check_snoozes("[]").unwrap();
    assert!(store.burn_check_snoozes().unwrap().is_empty());

    store.save_burn_check_snoozes("not json").unwrap();
    assert!(store.burn_check_snoozes().is_err());
}

#[test]
fn migrating_an_already_current_database_is_a_no_op() {
    let store = store();
    // `migrate` runs on open; running it again must neither fail nor re-apply.
    store.migrate().unwrap();
    store.migrate().unwrap();
    assert_eq!(
        store.schema_version().unwrap(),
        super::schema::MIGRATIONS.len() as i64
    );
}

/// Pin the current session shape so migrations remain deliberate. This is not
/// a restriction on what a future local visibility feature may store.
#[test]
fn the_session_table_shape_is_stable() {
    let store = store();
    let connection = store.lock();
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_info('session')")
        .unwrap();
    let columns: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    assert_eq!(
        columns,
        vec![
            "environment_key",
            "agent",
            "session_id",
            "source_kind",
            "source_label",
            "wsl_distro",
            "title",
            "title_source",
            "cwd",
            "surface",
            "updated_at_epoch",
            "subagent_count",
            "first_seen_at",
            "last_seen_at",
            "activity_source",
            "activity_cursor",
            "source_fingerprint",
            "source_generation",
            "started_at_epoch",
            "incarnation",
            "admission_revision",
            "strict_fingerprint_pending",
            "fingerprint_source_path",
            "fingerprint_checked_at_epoch",
            "fingerprint_next_attempt_at_epoch",
            "fingerprint_retry_count",
            "fingerprint_in_flight",
            "source_format",
            "recorded_cwd",
        ]
    );
}

#[test]
fn session_evidence_table_shape_is_stable() {
    let store = store();
    let connection = store.lock();
    let mut statement = connection
        .prepare("SELECT name FROM pragma_table_info('session_evidence')")
        .unwrap();
    let columns: Vec<String> = statement
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    assert_eq!(
        columns,
        vec![
            "environment_key",
            "agent",
            "session_id",
            "status",
            "analyzed_generation",
            "processed_fingerprint",
            "parser_revision",
            "analyzer_revision",
            "evidence_schema_revision",
            "evidence_json",
            "retry_count",
            "claim_fence",
            "claimed_at_epoch",
            "lease_expires_at_epoch",
            "next_attempt_at_epoch",
            "analyzed_at_epoch",
            "last_error",
            "published_fence",
            "effective_model_target_hash",
            "effective_model_scope",
            "effective_model",
            "effective_reasoning_target_hash",
            "effective_reasoning_scope",
            "effective_reasoning",
            "effective_config_path",
            "effective_config_selector",
            "effective_config_precedence_hash",
            "effective_config_resource_name",
            "effective_config_value_json",
            "service_ticket",
        ]
    );
}

#[test]
fn session_evidence_status_index_exists() {
    let store = store();
    let connection = store.lock();
    let columns: Vec<String> = connection
        .prepare("SELECT name FROM pragma_index_info('session_evidence_status') ORDER BY seqno")
        .unwrap()
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();

    assert_eq!(
        columns,
        vec!["status", "next_attempt_at_epoch", "lease_expires_at_epoch"]
    );
}

#[test]
fn session_evidence_rejects_an_unknown_status() {
    let store = store();
    store
        .upsert_sessions(
            &[session("bad-status", 1_000)],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let result = store.lock().execute(
        "INSERT INTO session_evidence (environment_key, agent, session_id, status)
         VALUES ('native', 'claude-code', 'bad-status', 'unknown')",
        [],
    );

    assert!(result.is_err());
}

#[test]
fn session_evidence_survives_an_upgrade_from_the_shipped_head() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    for &sql in &super::schema::MIGRATIONS[..10] {
        connection.execute_batch(sql).unwrap();
    }
    connection
        .execute(
            "INSERT INTO session (
                 environment_key, agent, session_id, source_kind, source_label,
                 first_seen_at, last_seen_at)
             VALUES ('native', 'claude-code', 'upgrade', 'file',
                     '/home/avery/.claude/projects/demo/upgrade.jsonl',
                     '2026-01-01T00:00:00Z', '2026-01-01T00:00:00Z')",
            [],
        )
        .unwrap();
    connection.pragma_update(None, "user_version", 10).unwrap();

    let store = Store::from_connection(
        connection,
        Path::new("/tmp/antiburn-evidence-migration-test").to_path_buf(),
    )
    .expect("V11 migrates the shipped schema");
    let key = SessionKey::new("native", "claude-code", "upgrade");

    assert_eq!(store.session_count().unwrap(), 1);

    // Verify the original session row survives the migration unchanged.
    let session_record = store
        .session(&key)
        .unwrap()
        .expect("session row survives migration");
    assert_eq!(session_record.source_kind, "file");
    assert_eq!(
        session_record.source_label,
        "/home/avery/.claude/projects/demo/upgrade.jsonl"
    );

    // Verify the timestamp fields survive unchanged.
    let (first_seen, last_seen): (String, String) = store
        .lock()
        .query_row(
            "SELECT first_seen_at, last_seen_at FROM session
             WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            rusqlite::params!["native", "claude-code", "upgrade"],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .unwrap();
    assert_eq!(first_seen, "2026-01-01T00:00:00Z");
    assert_eq!(last_seen, "2026-01-01T00:00:00Z");

    assert!(store.evidence(&key).unwrap().is_none());
    store
        .lock()
        .execute(
            "INSERT INTO session_evidence (environment_key, agent, session_id)
             VALUES ('native', 'claude-code', 'upgrade')",
            [],
        )
        .unwrap();
    assert_eq!(
        store.evidence(&key).unwrap().unwrap().status,
        EvidenceStatus::Pending
    );
}

#[test]
fn clearing_local_data_forgets_session_records_and_keeps_the_readers_choices() {
    let store = store();
    store
        .upsert_sessions(&[session("abc", 2_000)], &crate::agents::evidence_cohort())
        .unwrap();
    store
        .save_analysis(
            &AnalysisRecord {
                key: SessionKey::new("native", "claude-code", "abc"),
                model_breakdown_json: "{}".into(),
                pricing_breakdown_json: "{}".into(),
                inclusive_models_json: "[]".into(),
                initial_context_json: None,
                source_summaries_json: None,
                provider_hints_json: None,
                source_fingerprint: "1:1".into(),
                pricing_generation: 0,
                analyzed_generation: 0,
                parser_revision: 0,
                analyzer_revision: 0,
                metrics_schema_revision: 0,
            },
            None,
        )
        .unwrap();
    store
        .replace_relations(
            &SessionKey::new("native", "claude-code", "abc"),
            RelationKind::Subagent,
            &[RelationRecord {
                kind: RelationKind::Subagent,
                related_id: "child".into(),
                label: Some("Reviewer".into()),
            }],
        )
        .unwrap();
    store
        .record_agent_scan("claude-code", Some(2_000), 1)
        .unwrap();
    store.add_scan_root("/home/avery/work").unwrap();
    let settings = store
        .save_settings(&AppSettings {
            ..AppSettings::default()
        })
        .unwrap();
    store
        .replace_repositories(&[RepositoryRecord {
            key: "widgets".into(),
            repo_name: "widgets".into(),
            full_name: "avery/widgets".into(),
            status: "accessible".into(),
            repo_root: Some("/home/avery/code/widgets".into()),
            suspected_path: None,
            worktree_count: 1,
            session_count: 3,
            wsl_distro: None,
            enabled: false,
        }])
        .unwrap();

    assert_eq!(store.clear_local_session_data().unwrap().0, 1);

    assert!(store.recent_sessions(0, 100).unwrap().is_empty());
    assert!(
        store
            .analysis(&SessionKey::new("native", "claude-code", "abc"))
            .unwrap()
            .is_none()
    );
    assert!(
        store
            .relations(&SessionKey::new("native", "claude-code", "abc"))
            .unwrap()
            .is_empty()
    );
    assert!(store.scan_state().unwrap().is_empty());

    // Everything that is a choice rather than a derivation survives.
    assert_eq!(store.settings().unwrap(), settings);
    assert_eq!(store.scan_roots().unwrap(), vec!["/home/avery/work"]);
    let repositories = store.repositories().unwrap();
    assert_eq!(repositories.len(), 1);
    assert!(
        !repositories[0].enabled,
        "the include choice is the reader's"
    );
    assert_eq!(
        repositories[0].session_count, 0,
        "the count was derived from the index that just went away"
    );
}

#[test]
fn clearing_an_already_empty_index_is_a_no_op() {
    let store = store();
    assert_eq!(store.clear_local_session_data().unwrap().0, 0);
    assert_eq!(store.clear_local_session_data().unwrap().0, 0);
}

#[test]
fn a_key_delete_conservatively_rejects_in_flight_discovery() {
    let store = store();
    let deleted = session("delete-race", 1_000);
    let kept = session("keep-race", 1_000);
    let deleted_guard = store
        .begin_session_write(&deleted.key, &deleted.source_label)
        .unwrap();
    let kept_guard = store
        .begin_session_write(&kept.key, &kept.source_label)
        .unwrap();

    store.delete_session(&deleted.key).unwrap();

    assert_eq!(
        store
            .upsert_session_if_current(&deleted_guard, &deleted, &crate::agents::evidence_cohort(),)
            .unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::GlobalFenceChanged)
    );
    assert_eq!(
        store
            .upsert_session_if_current(&kept_guard, &kept, &crate::agents::evidence_cohort())
            .unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::GlobalFenceChanged)
    );
    assert_eq!(store.session_count().unwrap(), 0);
}

#[test]
fn a_global_clear_rejects_every_in_flight_session_write() {
    let store = store();
    let first = session("clear-race-first", 1_000);
    let second = session("clear-race-second", 1_000);
    let first_guard = store
        .begin_session_write(&first.key, &first.source_label)
        .unwrap();
    let second_guard = store
        .begin_session_write(&second.key, &second.source_label)
        .unwrap();

    store.clear_local_session_data().unwrap();

    for (guard, record) in [(&first_guard, &first), (&second_guard, &second)] {
        assert_eq!(
            store
                .upsert_session_if_current(guard, record, &crate::agents::evidence_cohort())
                .unwrap(),
            SessionCommitOutcome::Rejected(SessionCommitRejection::GlobalFenceChanged)
        );
    }
    assert_eq!(store.session_count().unwrap(), 0);
}

#[test]
fn a_newer_source_attempt_supersedes_an_older_attempt() {
    let store = store();
    let mut record = session("attempt-race", 1_000);
    let old = store
        .begin_session_write(&record.key, &record.source_label)
        .unwrap();
    let current = store
        .begin_session_write(&record.key, &record.source_label)
        .unwrap();

    assert_eq!(
        store
            .upsert_session_if_current(&old, &record, &crate::agents::evidence_cohort())
            .unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::Superseded)
    );
    record.source_label.push_str("/replaced");
    assert_eq!(
        store
            .upsert_session_if_current(&current, &record, &crate::agents::evidence_cohort())
            .unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::SourceChanged)
    );
}

#[test]
fn a_newer_rejection_after_acceptance_removes_the_session() {
    let store = store();
    let accepted = session("accept-then-reject", 1_000);
    let accepted_guard = store
        .begin_session_write(&accepted.key, &accepted.source_label)
        .unwrap();
    assert!(matches!(
        store
            .upsert_session_if_current(
                &accepted_guard,
                &accepted,
                &crate::agents::evidence_cohort()
            )
            .unwrap(),
        SessionCommitOutcome::Upserted(_)
    ));

    let rejected_guard = store
        .begin_session_write(&accepted.key, &accepted.source_label)
        .unwrap();
    assert!(matches!(
        store.delete_session_if_current(&rejected_guard).unwrap(),
        SessionCommitOutcome::Deleted(Some(_))
    ));
    assert!(store.session(&accepted.key).unwrap().is_none());
    assert_eq!(
        store
            .upsert_session_if_current(
                &accepted_guard,
                &accepted,
                &crate::agents::evidence_cohort()
            )
            .unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::Deleted)
    );
}

#[test]
fn a_newer_acceptance_after_rejection_creates_the_session() {
    let store = store();
    let accepted = session("reject-then-accept", 1_000);
    let rejected_guard = store
        .begin_session_write(&accepted.key, &accepted.source_label)
        .unwrap();
    assert_eq!(
        store.delete_session_if_current(&rejected_guard).unwrap(),
        SessionCommitOutcome::Deleted(None)
    );

    let accepted_guard = store
        .begin_session_write(&accepted.key, &accepted.source_label)
        .unwrap();
    assert!(matches!(
        store
            .upsert_session_if_current(
                &accepted_guard,
                &accepted,
                &crate::agents::evidence_cohort()
            )
            .unwrap(),
        SessionCommitOutcome::Upserted(_)
    ));
    assert_eq!(store.session(&accepted.key).unwrap(), Some(accepted));
}

#[test]
fn a_failed_newer_commit_keeps_the_prior_row_and_can_retry_its_attempt() {
    let store = store();
    let mut record = session("commit-retry", 1_000);
    let first_guard = store
        .begin_session_write(&record.key, &record.source_label)
        .unwrap();
    store
        .upsert_session_if_current(&first_guard, &record, &crate::agents::evidence_cohort())
        .unwrap();

    let retry_guard = store
        .begin_session_write(&record.key, &record.source_label)
        .unwrap();
    record.title = Some("new title".into());
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER reject_session_update BEFORE UPDATE ON session
             BEGIN SELECT RAISE(ABORT, 'scripted commit failure'); END;",
        )
        .unwrap();
    assert!(
        store
            .upsert_session_if_current(&retry_guard, &record, &crate::agents::evidence_cohort())
            .is_err()
    );
    assert_eq!(
        store
            .session(&record.key)
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("Wire the popover")
    );

    store
        .lock()
        .execute_batch("DROP TRIGGER reject_session_update;")
        .unwrap();
    assert!(matches!(
        store
            .upsert_session_if_current(&retry_guard, &record, &crate::agents::evidence_cohort())
            .unwrap(),
        SessionCommitOutcome::Upserted(_)
    ));
    assert_eq!(
        store
            .session(&record.key)
            .unwrap()
            .unwrap()
            .title
            .as_deref(),
        Some("new title")
    );
}

#[test]
fn a_guard_rejects_a_result_when_the_stored_source_binding_changed() {
    let store = store();
    let original = session("source-binding-race", 1_000);
    store
        .upsert_sessions(std::slice::from_ref(&original), &[])
        .unwrap();
    let guard = store
        .begin_session_write(&original.key, &original.source_label)
        .unwrap();
    let mut replacement = original.clone();
    replacement.source_label.push_str(".rotated");
    store.upsert_sessions(&[replacement], &[]).unwrap();

    assert_eq!(
        store
            .upsert_session_if_current(&guard, &original, &crate::agents::evidence_cohort())
            .unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::SourceChanged)
    );
    assert_eq!(
        store.delete_session_if_current(&guard).unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::SourceChanged)
    );
    assert!(store.session(&original.key).unwrap().is_some());
}

#[test]
fn a_guard_rejects_a_result_when_the_stored_incarnation_changed() {
    let store = store();
    let original = session("incarnation-race", 1_000);
    store
        .upsert_sessions(std::slice::from_ref(&original), &[])
        .unwrap();
    let guard = store
        .begin_session_write(&original.key, &original.source_label)
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE session SET incarnation = incarnation + 1
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            rusqlite::params![
                original.key.environment_key,
                original.key.agent,
                original.key.session_id
            ],
        )
        .unwrap();

    assert_eq!(
        store
            .upsert_session_if_current(&guard, &original, &crate::agents::evidence_cohort())
            .unwrap(),
        SessionCommitOutcome::Rejected(SessionCommitRejection::SourceChanged)
    );
    assert!(store.session(&original.key).unwrap().is_some());
}

#[test]
fn a_stale_indexed_title_cannot_recreate_or_modify_a_deleted_session() {
    let store = store();
    let original = session("title-refresh-delete-race", 1_000);
    store
        .upsert_sessions(std::slice::from_ref(&original), &[])
        .unwrap();
    let guard = store
        .native_session_title_refresh_guards("claude-code")
        .unwrap()
        .into_iter()
        .next()
        .expect("captured session title row");
    assert_eq!(guard.key, original.key);

    store.delete_session(&original.key).unwrap();
    assert!(
        !store
            .update_session_title_if_current(&guard, Some("stale title"), Some("userRename"))
            .unwrap()
    );
    assert!(store.session(&original.key).unwrap().is_none());

    let mut replacement = original.clone();
    replacement.source_label.push_str(".replacement");
    replacement.title = Some("replacement title".into());
    replacement.title_source = Some("explicit".into());
    store
        .upsert_sessions(std::slice::from_ref(&replacement), &[])
        .unwrap();

    assert!(
        !store
            .update_session_title_if_current(&guard, Some("stale title"), Some("userRename"))
            .unwrap()
    );
    assert_eq!(store.session(&original.key).unwrap(), Some(replacement));
}

#[test]
fn repository_refresh_publishes_only_against_the_policy_generation_it_read() {
    let store = store();
    store
        .replace_repositories(&[RepositoryRecord {
            key: "widgets".into(),
            repo_name: "widgets".into(),
            full_name: "avery/widgets".into(),
            status: "accessible".into(),
            repo_root: Some("/home/avery/code/widgets".into()),
            suspected_path: None,
            worktree_count: 1,
            session_count: 1,
            wsl_distro: None,
            enabled: true,
        }])
        .unwrap();
    let policy = store.repository_policy_snapshot().unwrap();
    store.set_repository_enabled("widgets", false).unwrap();

    assert_eq!(
        store
            .publish_repository_refresh(policy.generation, &[], Vec::new(),)
            .unwrap(),
        RepositoryPolicyPublishOutcome::Superseded
    );
    let current = store.repository_policy_snapshot().unwrap();
    assert!(current.ignored_paths.contains("/home/avery/code/widgets"));
    assert!(current.deferred_dirs.is_empty());
}

#[test]
fn a_folder_grant_invalidates_an_in_flight_repository_refresh() {
    let store = store();
    let policy = store.repository_policy_snapshot().unwrap();
    store.grant_dir("Documents").unwrap();

    assert_eq!(
        store
            .publish_repository_refresh(policy.generation, &[], Vec::new())
            .unwrap(),
        RepositoryPolicyPublishOutcome::Superseded
    );
    assert!(
        store
            .repository_policy_snapshot()
            .unwrap()
            .granted_dirs
            .contains("Documents")
    );
}

#[test]
fn clearing_local_data_forgets_account_pseudonyms_and_rotates_the_install_key() {
    let store = store();
    let old_secret = store.provider_account_secret().unwrap();
    store
        .observe_provider_account("pi", "anthropic", &"a".repeat(64), 2_000, "tool_oauth")
        .unwrap();
    store.set_internal_value("internal:liveUsageSnapshotV2", "old-account-key");

    assert_eq!(
        store
            .lock()
            .query_row("SELECT COUNT(*) FROM provider_account_seen", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        1
    );

    assert_eq!(store.clear_local_session_data().unwrap().0, 0);

    let connection = store.lock();
    assert_eq!(
        connection
            .query_row("SELECT COUNT(*) FROM provider_account_seen", [], |row| {
                row.get::<_, i64>(0)
            })
            .unwrap(),
        0
    );
    assert!(
        connection
            .query_row(
                "SELECT value FROM setting WHERE key = 'internal:providerAccountHmacSecretV1'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .unwrap()
            .is_none()
    );
    assert!(
        connection
            .query_row(
                "SELECT value FROM setting WHERE key = 'internal:liveUsageSnapshotV2'",
                [],
                |row| row.get::<_, String>(0),
            )
            .optional()
            .unwrap()
            .is_none()
    );
    drop(connection);
    assert_ne!(store.provider_account_secret().unwrap(), old_secret);
}

#[test]
fn session_retention_removes_only_sessions_before_the_cutoff() {
    const NOW: i64 = 2_000_000_000;
    const DAY: i64 = 86_400;
    let store = store();
    store
        .upsert_sessions(
            &[
                session("expired", NOW - 30 * DAY - 1),
                session("boundary", NOW - 30 * DAY),
                session("recent", NOW - DAY),
            ],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .save_settings(&AppSettings {
            session_data_retention_days: SESSION_DATA_RETENTION_DAYS_30,
            ..AppSettings::default()
        })
        .unwrap();

    assert_eq!(store.apply_session_retention(NOW).unwrap().0, 1);
    let remaining = store.recent_sessions(0, 100).unwrap();
    assert_eq!(remaining.len(), 2);
    assert!(
        remaining
            .iter()
            .any(|record| record.key.session_id == "boundary")
    );
    assert!(
        remaining
            .iter()
            .any(|record| record.key.session_id == "recent")
    );
}

#[test]
fn session_retention_uses_last_seen_when_activity_time_is_unknown() {
    let store = store();
    store
        .upsert_sessions(
            &[session("unknown-time", 1_000)],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE session
                SET updated_at_epoch = NULL, last_seen_at = '2020-01-01T00:00:00Z'
              WHERE session_id = 'unknown-time'",
            [],
        )
        .unwrap();
    store
        .save_settings(&AppSettings {
            session_data_retention_days: SESSION_DATA_RETENTION_DAYS_90,
            ..AppSettings::default()
        })
        .unwrap();

    assert_eq!(store.apply_session_retention(2_000_000_000).unwrap().0, 1);
    assert_eq!(store.session_count().unwrap(), 0);
}

#[test]
fn session_retention_removes_all_derived_session_data() {
    let store = store();
    let key = SessionKey::new("native", "claude-code", "expired-derived");
    store
        .upsert_sessions(
            &[session("expired-derived", 1_000)],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .save_analysis(
            &AnalysisRecord {
                key: key.clone(),
                model_breakdown_json: "{}".into(),
                pricing_breakdown_json: "{}".into(),
                inclusive_models_json: "[]".into(),
                initial_context_json: None,
                source_summaries_json: None,
                provider_hints_json: None,
                source_fingerprint: "1:1".into(),
                pricing_generation: 0,
                analyzed_generation: 0,
                parser_revision: 0,
                analyzer_revision: 0,
                metrics_schema_revision: 0,
            },
            None,
        )
        .unwrap();
    store
        .replace_relations(
            &key,
            RelationKind::Subagent,
            &[RelationRecord {
                kind: RelationKind::Subagent,
                related_id: "child".into(),
                label: None,
            }],
        )
        .unwrap();
    {
        let connection = store.lock();
        insert_turn_rows(&connection, &turn_session_key(&key), 1, &[turn_row(0)]).unwrap();
    }
    store
        .save_settings(&AppSettings {
            session_data_retention_days: SESSION_DATA_RETENTION_DAYS_30,
            ..AppSettings::default()
        })
        .unwrap();

    assert_eq!(store.apply_session_retention(2_000_000_000).unwrap().0, 1);
    assert!(store.analysis(&key).unwrap().is_none());
    assert!(store.evidence(&key).unwrap().is_none());
    assert!(store.relations(&key).unwrap().is_empty());
    assert_eq!(
        count_turn_rows(&store.lock(), &turn_session_key(&key), 1).unwrap(),
        0
    );
}

#[test]
fn forever_retention_is_a_no_op() {
    let store = store();
    store
        .upsert_sessions(&[session("kept", 1)], &crate::agents::evidence_cohort())
        .unwrap();

    assert_eq!(store.apply_session_retention(2_000_000_000).unwrap().0, 0);
    assert_eq!(store.session_count().unwrap(), 1);
}

#[test]
fn saving_retention_and_removing_expired_sessions_is_one_store_operation() {
    let store = store();
    let (sessions, _) = store
        .upsert_sessions(&[session("expired", 1)], &crate::agents::evidence_cohort())
        .unwrap();
    let (key, incarnation) = &sessions[0];
    store
        .publish_session_project_deferrals(
            store.repository_policy_snapshot().unwrap().generation,
            HashMap::from([(
                key.clone(),
                (
                    *incarnation,
                    Some(DeferredProtectedPath {
                        cwd: "/home/avery/Documents/expired".into(),
                        protected_dir: "Documents".into(),
                    }),
                ),
            )]),
        )
        .unwrap();
    assert_eq!(store.deferred_permission_dirs().unwrap().len(), 1);

    let (_, saved, removed) = store
        .replace_settings_with(
            &AppSettings {
                session_data_retention_days: SESSION_DATA_RETENTION_DAYS_30,
                ..AppSettings::default()
            },
            |tx, saved| {
                apply_session_retention_in(tx, saved.session_data_retention_days, 2_000_000_000)
            },
        )
        .unwrap();

    assert_eq!(removed, 1);
    assert_eq!(
        saved.session_data_retention_days,
        SESSION_DATA_RETENTION_DAYS_30
    );
    assert_eq!(store.settings().unwrap(), saved);
    assert!(store.deferred_permission_dirs().unwrap().is_empty());
}

#[test]
fn unsupported_session_retention_values_normalize_to_forever() {
    let store = store();
    for value in [0, 60, -2] {
        let saved = store
            .save_settings(&AppSettings {
                session_data_retention_days: value,
                ..AppSettings::default()
            })
            .unwrap();
        assert_eq!(
            saved.session_data_retention_days,
            RETAIN_SESSION_DATA_FOREVER
        );
    }

    store
        .lock()
        .execute(
            "UPDATE setting SET value = 'not-a-number' WHERE key = 'sessionDataRetentionDays'",
            [],
        )
        .unwrap();
    assert_eq!(
        store.settings().unwrap().session_data_retention_days,
        RETAIN_SESSION_DATA_FOREVER
    );
}

#[test]
fn repository_counts_can_be_refreshed_after_retention_cleanup() {
    const NOW: i64 = 2_000_000_000;
    let store = store();
    store
        .upsert_sessions(
            &[session("expired", 1), session("recent", NOW - 1)],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .replace_repositories(&[RepositoryRecord {
            key: "widgets".into(),
            repo_name: "widgets".into(),
            full_name: "avery/widgets".into(),
            status: "accessible".into(),
            repo_root: Some("/home/avery/code/widgets".into()),
            suspected_path: None,
            worktree_count: 1,
            session_count: 2,
            wsl_distro: None,
            enabled: true,
        }])
        .unwrap();
    store
        .save_settings(&AppSettings {
            session_data_retention_days: SESSION_DATA_RETENTION_DAYS_30,
            ..AppSettings::default()
        })
        .unwrap();

    assert_eq!(store.apply_session_retention(NOW).unwrap().0, 1);
    crate::repositories::refresh_session_counts(&store).unwrap();

    assert_eq!(store.repositories().unwrap()[0].session_count, 1);
}

#[test]
fn an_out_of_range_activity_window_is_clamped_on_the_way_in() {
    let store = store();
    let saved = store
        .save_settings(&AppSettings {
            activity_window_days: 9_000,
            ..AppSettings::default()
        })
        .unwrap();
    assert_eq!(saved.activity_window_days, MAX_ACTIVITY_DAYS);
    assert_eq!(
        store.settings().unwrap().activity_window_days,
        MAX_ACTIVITY_DAYS
    );

    let saved = store
        .save_settings(&AppSettings {
            activity_window_days: 0,
            ..AppSettings::default()
        })
        .unwrap();
    assert_eq!(saved.activity_window_days, MIN_ACTIVITY_DAYS);
}

#[test]
fn a_session_round_trips_and_a_rescan_updates_it_in_place() {
    let store = store();
    store
        .upsert_sessions(&[session("abc", 1_000)], &crate::agents::evidence_cohort())
        .unwrap();

    let mut later = session("abc", 2_000);
    later.title = Some("Wire the popover, take two".into());
    later.subagent_count = 3;
    store
        .upsert_sessions(
            std::slice::from_ref(&later),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();

    // Idempotent: a rescan that sees the same session again must not duplicate
    // it, and must not rewind the activity timestamp.
    store
        .upsert_sessions(&[session("abc", 1_500)], &crate::agents::evidence_cohort())
        .unwrap();

    assert_eq!(store.recent_sessions(0, 100).unwrap().len(), 1);
    let stored = store
        .session(&SessionKey::new("native", "claude-code", "abc"))
        .unwrap()
        .expect("session");
    assert_eq!(stored.updated_at_epoch, Some(2_000));
    assert_eq!(stored.subagent_count, 0, "the last scan saw no sub-agents");
    assert_eq!(stored.title.as_deref(), Some("Wire the popover"));
}

#[test]
fn an_event_timestamp_survives_a_newer_mtime_only_upsert() {
    let store = store();
    let mut event = session("semantic", 1_000);
    event.activity_cursor = "[\"parent\",10]".into();
    event.activity_source = "event".into();
    store
        .upsert_sessions(&[event], &crate::agents::evidence_cohort())
        .unwrap();

    let mut mtime = session("semantic", 2_000);
    mtime.activity_cursor = "[\"parent\",20]".into();
    mtime.activity_source = "mtime".into();
    store
        .upsert_sessions(&[mtime], &crate::agents::evidence_cohort())
        .unwrap();

    let stored = store
        .session(&SessionKey::new("native", "claude-code", "semantic"))
        .unwrap()
        .expect("session");
    assert_eq!(stored.updated_at_epoch, Some(1_000));
    assert_eq!(stored.activity_source, "event");
    assert_eq!(stored.activity_cursor, "[\"parent\",20]");
}

#[test]
fn activity_cursors_do_not_collide_across_environments() {
    let store = store();
    let native = session("shared", 1_000);
    let mut wsl = native.clone();
    wsl.key = SessionKey::new("wsl:ubuntu", "claude-code", "shared");
    store
        .upsert_sessions(&[native, wsl], &crate::agents::evidence_cohort())
        .unwrap();

    let records = store.session_records().unwrap();
    assert_eq!(records.len(), 2);
    assert!(records.contains_key(&SessionActivityKey::new(
        "native",
        "claude-code",
        "/home/avery/.claude/projects/demo/shared.jsonl",
    )));
    assert!(records.contains_key(&SessionActivityKey::new(
        "wsl:ubuntu",
        "claude-code",
        "/home/avery/.claude/projects/demo/shared.jsonl",
    )));
}

#[test]
fn title_and_source_are_replaced_or_preserved_as_one_pair() {
    let store = store();

    let mut source_without_title = session("orphan-source", 500);
    source_without_title.title = None;
    source_without_title.title_source = Some("firstMessage".into());
    store
        .upsert_sessions(&[source_without_title], &crate::agents::evidence_cohort())
        .unwrap();
    let stored = store
        .session(&SessionKey::new("native", "claude-code", "orphan-source"))
        .unwrap()
        .expect("session");
    assert_eq!((stored.title, stored.title_source), (None, None));

    // Heal rows written by the older independent-COALESCE upsert, where a
    // sanitized-away title could leave provenance behind.
    store
        .lock()
        .execute(
            "UPDATE session SET title_source = 'firstMessage'\
             WHERE environment_key = 'native' AND agent = 'claude-code'\
               AND session_id = 'orphan-source'",
            [],
        )
        .unwrap();
    let mut no_title_again = session("orphan-source", 750);
    no_title_again.title = None;
    no_title_again.title_source = None;
    store
        .upsert_sessions(&[no_title_again], &crate::agents::evidence_cohort())
        .unwrap();
    let healed = store
        .session(&SessionKey::new("native", "claude-code", "orphan-source"))
        .unwrap()
        .expect("session");
    assert_eq!((healed.title, healed.title_source), (None, None));

    store
        .upsert_sessions(&[session("abc", 1_000)], &crate::agents::evidence_cohort())
        .unwrap();

    let mut renamed = session("abc", 2_000);
    renamed.title = Some("Reader supplied title".into());
    renamed.title_source = Some("userRename".into());
    store
        .upsert_sessions(&[renamed], &crate::agents::evidence_cohort())
        .unwrap();

    let mut missing = session("abc", 3_000);
    missing.title = None;
    missing.title_source = Some("firstMessage".into());
    store
        .upsert_sessions(&[missing], &crate::agents::evidence_cohort())
        .unwrap();

    let stored = store
        .session(&SessionKey::new("native", "claude-code", "abc"))
        .unwrap()
        .expect("session");
    assert_eq!(stored.title.as_deref(), Some("Reader supplied title"));
    assert_eq!(stored.title_source.as_deref(), Some("userRename"));
}

#[test]
fn the_same_session_id_in_two_environments_stays_two_sessions() {
    let store = store();
    store
        .upsert_sessions(&[session("abc", 1_000)], &crate::agents::evidence_cohort())
        .unwrap();

    let mut in_wsl = session("abc", 1_100);
    in_wsl.key.environment_key = "wsl:ubuntu".into();
    in_wsl.wsl_distro = Some("Ubuntu".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&in_wsl),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();

    assert_eq!(store.recent_sessions(0, 100).unwrap().len(), 2);
}

#[test]
fn recent_sessions_are_windowed_and_ordered_newest_first() {
    let store = store();
    store
        .upsert_sessions(&[session("old", 1_000)], &crate::agents::evidence_cohort())
        .unwrap();
    store
        .upsert_sessions(&[session("mid", 2_000)], &crate::agents::evidence_cohort())
        .unwrap();
    store
        .upsert_sessions(&[session("new", 3_000)], &crate::agents::evidence_cohort())
        .unwrap();

    let recent = store.recent_sessions(1_500, 100).unwrap();
    let ids: Vec<_> = recent
        .iter()
        .map(|record| record.key.session_id.as_str())
        .collect();
    assert_eq!(ids, vec!["new", "mid"]);

    assert_eq!(
        store.recent_sessions(0, 2).unwrap().len(),
        2,
        "limit applies"
    );
}

#[test]
fn recent_sessions_uses_the_keyset_index() {
    let store = store();
    let connection = store.lock();
    let sql = recent_sessions_sql("", "", "");
    let mut statement = connection
        .prepare(&format!("EXPLAIN QUERY PLAN {sql}"))
        .unwrap();
    let plan_lines: Vec<String> = statement
        .query_map(
            named_params![":limit": 100_i64, ":since_epoch": 0_i64],
            |row| row.get::<_, String>(3),
        )
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let plan = plan_lines.join("\n");
    assert!(
        plan.contains("USING INDEX session_recency_keyset") && !plan.contains("TEMP B-TREE"),
        "query plan did not use the keyset index: {plan}"
    );
}

#[test]
fn hygiene_summary_binds_revisions_window_and_each_excluded_agent() {
    let store = store();
    let records = ["claude-code", "codex", "pi"].map(|agent| {
        let mut record = session(agent, 2_000);
        record.key.agent = agent.to_owned();
        record
    });
    store
        .upsert_sessions(&records, &crate::agents::evidence_cohort())
        .unwrap();
    store
        .lock()
        .execute(
        "UPDATE session_evidence SET status = 'ready', analyzed_generation = (
             SELECT source_generation FROM session s
              WHERE s.environment_key = session_evidence.environment_key
                AND s.agent = session_evidence.agent AND s.session_id = session_evidence.session_id),
             parser_revision = :parser_revision, analyzer_revision = :analyzer_revision,
             evidence_schema_revision = :evidence_schema_revision, evidence_json = 'current'",
            named_params![
                ":evidence_schema_revision": EVIDENCE_SCHEMA_REVISION,
                ":analyzer_revision": ANALYZER_REVISION,
                ":parser_revision": PARSER_REVISION,
            ],
        )
        .unwrap();
    for (excluded, count) in [
        ("", 3),
        ("codex", 2),
        ("codex,pi", 1),
        ("claude-code,codex,pi", 0),
    ] {
        let rows = store
            .hygiene_summary_rows("native", 2_000, &DisabledAgents::parse(excluded))
            .unwrap();
        assert_eq!(rows.len(), count, "excluded agents: {excluded}");
        assert!(
            rows.iter()
                .all(|row| row.settled && row.evidence_json.as_deref() == Some("current"))
        );
    }
    assert!(
        store
            .hygiene_summary_rows("native", 2_001, &DisabledAgents::default())
            .unwrap()
            .is_empty()
    );
    assert!(
        store
            .hygiene_summary_rows("ssh:test", 0, &DisabledAgents::default())
            .unwrap()
            .is_empty()
    );
    store
        .lock()
        .execute("UPDATE session_evidence SET analyzer_revision = NULL", [])
        .unwrap();
    let rows = store
        .hygiene_summary_rows("native", 0, &DisabledAgents::default())
        .unwrap();
    assert!(
        rows.iter()
            .all(|row| !row.settled && row.evidence_json.is_none())
    );
    store
        .lock()
        .execute("UPDATE session_evidence SET status = 'unsupported'", [])
        .unwrap();
    let rows = store
        .hygiene_summary_rows("native", 0, &DisabledAgents::default())
        .unwrap();
    assert!(
        rows.iter()
            .all(|row| row.settled && row.evidence_json.is_none())
    );
}

#[test]
fn active_native_file_source_labels_uses_the_keyset_index() {
    let store = store();
    let connection = store.lock();
    let mut statement = connection
        .prepare(&format!(
            "EXPLAIN QUERY PLAN {ACTIVE_NATIVE_FILE_SOURCE_LABELS_SQL}"
        ))
        .unwrap();
    let plan_lines: Vec<String> = statement
        .query_map(params![0_i64], |row| row.get::<_, String>(3))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    let plan = plan_lines.join("\n");
    assert!(
        plan.contains("USING INDEX session_recency_keyset") && !plan.contains("TEMP B-TREE"),
        "query plan did not use the keyset index: {plan}"
    );
}

#[test]
fn active_native_file_source_labels_matches_native_file_sessions_inside_the_window() {
    let store = store();
    store
        .upsert_sessions(&[session("in-window", 950), session("stale", 500)], &[])
        .unwrap();
    let mut wsl = session("wsl-in-window", 950);
    wsl.key.environment_key = "wsl:ubuntu".into();
    wsl.wsl_distro = Some("Ubuntu".into());
    store.upsert_sessions(&[wsl], &[]).unwrap();

    // The window is `ACTIVE_SESSION_WINDOW_SECS` wide, ending at `now`.
    let now = 950 + ACTIVE_SESSION_WINDOW_SECS - 1;
    let labels = store.active_native_file_source_labels(now).unwrap();

    assert_eq!(
        labels,
        vec!["/home/avery/.claude/projects/demo/in-window.jsonl".to_string()],
        "only the native, in-window, file-backed session's label is returned"
    );
}

#[test]
fn a_disabled_agent_leaves_the_recent_list_but_not_the_index() {
    let store = store();
    let mut codex = session("codex-session", 2_000);
    codex.key = SessionKey::new("native", "codex", "codex-session");
    store
        .upsert_sessions(
            &[session("claude-session", 3_000), codex],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();

    let disabled = DisabledAgents::parse("codex");
    let shown = store.recent_sessions_excluding(0, 100, &disabled).unwrap();
    let ids: Vec<_> = shown
        .iter()
        .map(|record| record.key.agent.as_str())
        .collect();
    assert_eq!(ids, vec!["claude-code"], "the disabled agent is filtered");

    // The filter is display-only: the unfiltered read still sees both, so
    // re-enabling the agent brings its sessions straight back.
    assert_eq!(store.recent_sessions(0, 100).unwrap().len(), 2);

    // An empty set filters nothing.
    let all = store
        .recent_sessions_excluding(0, 100, &DisabledAgents::default())
        .unwrap();
    assert_eq!(all.len(), 2);
}

#[test]
fn a_fork_parent_rides_with_the_session_and_resolves_children_back() {
    let store = store();
    store
        .upsert_sessions(
            &[session("parent", 1_000)],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    let mut child = session("child", 2_000);
    child.fork_parent_session_id = Some("parent".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&child),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();

    let stored = store
        .session(&SessionKey::new("native", "claude-code", "child"))
        .unwrap()
        .expect("child");
    assert_eq!(stored.fork_parent_session_id.as_deref(), Some("parent"));

    let parent = store
        .fork_parent(&SessionKey::new("native", "claude-code", "child"))
        .unwrap();
    assert_eq!(parent.as_deref(), Some("parent"));
    assert_eq!(
        store
            .fork_parent(&SessionKey::new("native", "claude-code", "parent"))
            .unwrap(),
        None,
        "the parent recorded no fork parent of its own"
    );

    let children = store
        .fork_children(&SessionKey::new("native", "claude-code", "parent"))
        .unwrap();
    assert_eq!(children, vec!["child".to_string()]);

    // A later scan can carry no observation. It must keep the recorded lineage.
    store
        .upsert_sessions(
            &[session("child", 2_100)],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    assert_eq!(
        store
            .fork_children(&SessionKey::new("native", "claude-code", "parent"))
            .unwrap(),
        vec!["child".to_string()]
    );
}

#[test]
fn analysis_round_trips_and_is_replaced_rather_than_duplicated() {
    let store = store();
    let key = SessionKey::new("native", "claude-code", "abc");
    store
        .upsert_sessions(&[session("abc", 1_000)], &crate::agents::evidence_cohort())
        .unwrap();

    let record = AnalysisRecord {
        key: key.clone(),
        model_breakdown_json: r#"{"claude-opus-4-6":{"inputTokens":10}}"#.into(),
        pricing_breakdown_json: r#"{"claude-opus-4-6":{"inputTokens":10}}"#.into(),
        inclusive_models_json:
            r#"[{"model":"claude-haiku-4-5"},{"model":"claude-opus-4-6","thinkingMode":"high"}]"#
                .into(),
        initial_context_json: None,
        source_summaries_json: None,
        provider_hints_json: None,
        source_fingerprint: "1700000000:4096".into(),
        pricing_generation: 0,
        analyzed_generation: 7,
        parser_revision: 1,
        analyzer_revision: 1,
        metrics_schema_revision: 1,
    };
    store.save_analysis(&record, None).unwrap();
    assert_eq!(store.analysis(&key).unwrap().as_ref(), Some(&record));

    let updated = AnalysisRecord {
        source_fingerprint: "1700000900:8192".into(),
        ..record
    };
    store.save_analysis(&updated, None).unwrap();
    let stored = store.analysis(&key).unwrap().expect("analysis");
    assert_eq!(stored.source_fingerprint, "1700000900:8192");
}

/// `publish_projections` is the worker's own write path (`save_analysis` is
/// test scaffolding only), so this pins the generation and revision columns
/// against the path production actually uses.
#[test]
fn publish_projections_writes_the_generation_and_revision_columns() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "revisions", 100, 60);
    let record = AnalysisRecord {
        pricing_generation: 3,
        parser_revision: 1,
        analyzer_revision: 2,
        metrics_schema_revision: 3,
        ..record
    };
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );

    assert!(
        store
            .publish_projections(&record, Some(900), &completion, &[], &[])
            .unwrap()
    );

    assert_eq!(store.analysis(&record.key).unwrap(), Some(record.clone()));
    assert_eq!(
        store
            .session_source_state(&record.key)
            .unwrap()
            .expect("source state")
            .started_at_epoch,
        Some(900)
    );
}

#[test]
fn publish_projections_round_trips_initial_context_json() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "publish-initial-context", 100, 60);
    let record = AnalysisRecord {
        initial_context_json: Some(
            r#"{"sources":[{"source":"skill","sourceName":"CLAUDE.md","tokenCount":120}]}"#.into(),
        ),
        source_summaries_json: None,
        ..record
    };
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
        store
            .analysis(&record.key)
            .unwrap()
            .and_then(|stored| stored.initial_context_json),
        record.initial_context_json
    );
}

/// V19 adds `source_summaries_json`. `publish_projections` — the worker's
/// own publish path — is what actually writes it; the drilldown's
/// rows-replay path (seam R3c) reads it back through `analysis()`.
#[test]
fn publish_projections_round_trips_source_summaries_json() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "publish-source-summaries", 100, 60);
    let record = AnalysisRecord {
        source_summaries_json: Some(
            r#"{"child-1":{"model":"claude-haiku-4-6"},"publish-source-summaries":{"model":"claude-opus-4-6"}}"#
                .into(),
        ),
        ..record
    };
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
        store
            .analysis(&record.key)
            .unwrap()
            .and_then(|stored| stored.source_summaries_json),
        record.source_summaries_json
    );
}

#[test]
fn publish_projections_round_trips_provider_hints_json() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "publish-provider-hints", 100, 60);
    let record = AnalysisRecord {
        provider_hints_json: Some(r#"[{"provider":"anthropic","model":"claude-opus-4-6"}]"#.into()),
        ..record
    };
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
        store
            .analysis(&record.key)
            .unwrap()
            .and_then(|stored| stored.provider_hints_json),
        record.provider_hints_json
    );
}

/// A later publish with no `started_at_epoch` (the common case: the worker
/// already learned the start time on an earlier pass) must not clear it.
#[test]
fn publish_projections_never_clears_a_known_start_time() {
    let store = store();
    let (record, claim) = claimed_projection(&store, "known-start", 100, 60);
    let completion = evidence_completion(
        &claim,
        PublishedEvidence::Ready,
        crate::store::test_support::evidence_json(&claim.key),
    );
    assert!(
        store
            .publish_projections(&record, Some(800), &completion, &[], &[])
            .unwrap()
    );

    // Requeue and reclaim, mirroring a second worker pass over the same
    // session, then publish again with no start time.
    store.requeue_session_evidence(&record.key).unwrap();
    let claim = store
        .claim_next_evidence(&["claude-code"], 200, 60)
        .unwrap()
        .expect("requeued session is claimable");
    let record = AnalysisRecord {
        analyzed_generation: claim.source_generation,
        ..record
    };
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
        store
            .session_source_state(&record.key)
            .unwrap()
            .expect("source state")
            .started_at_epoch,
        Some(800)
    );
}

#[test]
fn subagent_relations_are_replaced_wholesale() {
    let store = store();
    let key = SessionKey::new("native", "claude-code", "abc");
    store
        .upsert_sessions(&[session("abc", 1_000)], &crate::agents::evidence_cohort())
        .unwrap();

    store
        .replace_relations(
            &key,
            RelationKind::Subagent,
            &[
                RelationRecord {
                    kind: RelationKind::Subagent,
                    related_id: "agent-1".into(),
                    label: Some("Review the diff".into()),
                },
                RelationRecord {
                    kind: RelationKind::Subagent,
                    related_id: "agent-2".into(),
                    label: None,
                },
            ],
        )
        .unwrap();
    assert_eq!(store.relations(&key).unwrap().len(), 2);

    store
        .replace_relations(
            &key,
            RelationKind::Subagent,
            &[RelationRecord {
                kind: RelationKind::Subagent,
                related_id: "agent-2".into(),
                label: Some("Run the tests".into()),
            }],
        )
        .unwrap();
    let relations = store.relations(&key).unwrap();
    assert_eq!(relations.len(), 1);
    assert_eq!(relations[0].related_id, "agent-2");
    assert_eq!(relations[0].label.as_deref(), Some("Run the tests"));
}

#[test]
fn deleting_a_session_takes_its_derived_records_with_it() {
    let store = store();
    let key = SessionKey::new("native", "claude-code", "abc");
    store
        .upsert_sessions(&[session("abc", 1_000)], &crate::agents::evidence_cohort())
        .unwrap();
    store
        .save_analysis(
            &AnalysisRecord {
                key: key.clone(),
                model_breakdown_json: "{}".into(),
                pricing_breakdown_json: "{}".into(),
                inclusive_models_json: "[]".into(),
                initial_context_json: None,
                source_summaries_json: None,
                provider_hints_json: None,
                source_fingerprint: "x".into(),
                pricing_generation: 0,
                analyzed_generation: 0,
                parser_revision: 0,
                analyzer_revision: 0,
                metrics_schema_revision: 0,
            },
            None,
        )
        .unwrap();
    store
        .replace_relations(
            &key,
            RelationKind::Subagent,
            &[RelationRecord {
                kind: RelationKind::Subagent,
                related_id: "agent-1".into(),
                label: None,
            }],
        )
        .unwrap();

    assert!(store.delete_session(&key).unwrap().is_some());
    assert!(store.session(&key).unwrap().is_none());
    assert!(store.analysis(&key).unwrap().is_none());
    assert!(store.relations(&key).unwrap().is_empty());
    assert!(store.delete_session(&key).unwrap().is_none());
}

#[test]
fn scan_roots_dedup_and_ignore_a_trailing_separator() {
    let store = store();
    store.add_scan_root("/home/avery/work/").unwrap();
    store.add_scan_root("/home/avery/work").unwrap();
    store.add_scan_root("").unwrap();
    assert_eq!(store.scan_roots().unwrap(), vec!["/home/avery/work"]);

    store.remove_scan_root("/home/avery/work/").unwrap();
    assert!(store.scan_roots().unwrap().is_empty());
    store.remove_scan_root("/home/avery/work").unwrap();
}

#[test]
fn disabled_scan_root_stays_listed_and_is_excluded_from_discovery() {
    let store = store();
    let path = "/home/avery/work";
    store.add_scan_root(path).unwrap();
    store.set_scan_root_enabled(path, false).unwrap();
    assert!(store.scan_roots().unwrap().is_empty());
    let roots = store.scan_root_entries().unwrap();
    assert_eq!(roots.len(), 1);
    assert_eq!(roots[0].path, path);
    assert!(!roots[0].enabled);
    store.add_scan_root(path).unwrap();
    assert_eq!(store.scan_roots().unwrap(), vec![path]);
    assert_eq!(store.scan_root_entries().unwrap().len(), 1);
    store.remove_scan_root(path).unwrap();
    assert!(store.scan_root_entries().unwrap().is_empty());
}

#[test]
fn a_disabled_session_folder_is_retained_as_a_choice_after_purge() {
    let store = store();
    // Windows requires a drive or UNC prefix for an absolute path.
    let dir = tempfile::tempdir().unwrap();
    let path = antiburn_local::paths::ignored_paths::normalize(dir.path().to_str().unwrap());
    let mut item = session("folder", 2_000);
    item.cwd = Some(path.clone());
    store.upsert_sessions(&[item], &[]).unwrap();
    assert_eq!(
        store.indexed_session_folders().unwrap(),
        vec![(path.clone(), 1, true)]
    );

    store.set_session_folder_enabled(&path, false, &[]).unwrap();
    assert_eq!(store.purge_ignored_sessions().unwrap(), 1);
    assert_eq!(
        store.indexed_session_folders().unwrap(),
        vec![(path.clone(), 0, false)]
    );
    assert!(
        store
            .repository_policy_snapshot()
            .unwrap()
            .ignored_paths
            .contains(&path)
    );

    store.set_session_folder_enabled(&path, true, &[]).unwrap();
    assert!(store.indexed_session_folders().unwrap().is_empty());
    assert!(
        !store
            .repository_policy_snapshot()
            .unwrap()
            .ignored_paths
            .contains(&path)
    );
}

#[cfg(any(windows, target_os = "macos"))]
#[test]
fn a_session_folder_can_be_excluded_when_its_sessions_use_both_path_spellings() {
    let store = store();
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("project").to_str().unwrap().to_owned();
    let mut original = session("original", 2_000);
    original.cwd = Some(path.clone());
    let mut alternate = session("alternate", 2_000);
    alternate.cwd = Some(path.to_ascii_uppercase());
    store.upsert_sessions(&[original, alternate], &[]).unwrap();

    store.set_session_folder_enabled(&path, false, &[]).unwrap();
    assert_eq!(store.purge_ignored_sessions().unwrap(), 2);
    assert_eq!(
        store.indexed_session_folders().unwrap(),
        vec![(path, 0, false)]
    );
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn exclusions_name_the_nested_folder_when_settings_cannot_show_it() {
    let dir = tempfile::Builder::new()
        .prefix("antiburn-session-folders-")
        .tempdir()
        .unwrap();
    let store = Store::open_in_memory(dir.path()).unwrap();
    let mut settings = store.settings_snapshot();
    settings.include_non_repo_folders = true;
    store.save_settings(&settings).unwrap();

    let parent = dir.path().to_str().unwrap();
    let child = dir.path().join("CloudStorage").to_str().unwrap().to_owned();
    let mut standalone = session("standalone", 2_000);
    standalone.cwd = Some(parent.into());
    let mut hidden = session("hidden", 2_000);
    hidden.cwd = Some(child.clone());
    store.upsert_sessions(&[standalone, hidden], &[]).unwrap();
    let rows = crate::repositories::list_session_folders(&store)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].repo_root.as_deref(), Some(parent));

    let error = crate::repositories::set_enabled(&store, &rows[0].key, false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains(&child));
    assert!(error.to_string().contains("choose a more specific folder"));
    assert!(store.excluded_session_folders().unwrap().is_empty());
}

#[tokio::test]
async fn an_indexed_repository_under_a_dot_directory_stays_manageable() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path().join(".dotfiles").to_str().unwrap().to_owned();
    let store = Store::open_in_memory(dir.path()).unwrap();
    store
        .replace_repositories(&[RepositoryRecord {
            key: root.clone(),
            repo_name: "dotfiles".into(),
            full_name: "avery/dotfiles".into(),
            status: "accessible".into(),
            repo_root: Some(root.clone()),
            suspected_path: None,
            worktree_count: 1,
            session_count: 1,
            wsl_distro: None,
            enabled: true,
        }])
        .unwrap();

    let rows = crate::repositories::list_session_folders(&store)
        .await
        .unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].key, root);
    assert!(rows[0].is_repository);
    assert!(rows[0].enabled);
}

#[tokio::test]
async fn excluding_a_folder_preserves_an_enabled_linked_worktree_without_sessions() {
    let dir = tempfile::Builder::new()
        .prefix("antiburn-session-folders-")
        .tempdir()
        .unwrap();
    let main = dir.path().join("main");
    let folder = dir.path().join("other");
    let linked = folder.join("linked");
    std::fs::create_dir(&main).unwrap();
    std::fs::create_dir(&folder).unwrap();
    let git = |args: &[&str]| {
        let output = std::process::Command::new("git")
            .current_dir(&main)
            .args(args)
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8(output.stdout).unwrap()
    };
    git(&["init", "--quiet"]);
    git(&[
        "-c",
        "user.name=Test",
        "-c",
        "user.email=test@example.test",
        "commit",
        "--allow-empty",
        "--no-gpg-sign",
        "-m",
        "Initial commit",
    ]);
    git(&["worktree", "add", "--detach", linked.to_str().unwrap()]);
    let root = git(&["rev-parse", "--show-toplevel"]).trim().to_owned();

    let store = Store::open_in_memory(dir.path()).unwrap();
    let mut settings = store.settings_snapshot();
    settings.include_non_repo_folders = true;
    store.save_settings(&settings).unwrap();
    let path = folder.to_str().unwrap();
    let mut item = session("standalone", 2_000);
    item.cwd = Some(path.into());
    store.upsert_sessions(&[item], &[]).unwrap();
    store
        .replace_repositories(&[RepositoryRecord {
            key: root.clone(),
            repo_name: "main".into(),
            full_name: "avery/main".into(),
            status: "accessible".into(),
            repo_root: Some(root),
            suspected_path: None,
            worktree_count: 2,
            session_count: 0,
            wsl_distro: None,
            enabled: true,
        }])
        .unwrap();

    let error = crate::repositories::set_enabled(&store, &format!("session-folder:{path}"), false)
        .await
        .unwrap_err();
    assert!(error.to_string().contains("uses the worktree"));
    assert!(error.to_string().contains("linked"));
    assert!(store.excluded_session_folders().unwrap().is_empty());
    assert!(store.repositories().unwrap()[0].enabled);
}

#[test]
fn a_rescan_refreshes_repositories_but_keeps_the_users_include_choice() {
    let store = store();
    let located = |session_count: u32| RepositoryRecord {
        key: "/home/avery/code/widgets".into(),
        repo_name: "widgets".into(),
        full_name: "avery/widgets".into(),
        status: "accessible".into(),
        repo_root: Some("/home/avery/code/widgets".into()),
        suspected_path: None,
        worktree_count: 1,
        session_count,
        wsl_distro: None,
        enabled: true,
    };

    store.replace_repositories(&[located(2)]).unwrap();
    assert!(
        store
            .set_repository_enabled("/home/avery/code/widgets", false)
            .unwrap()
    );

    store.replace_repositories(&[located(7)]).unwrap();
    let repositories = store.repositories().unwrap();
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0].session_count, 7, "facts refresh");
    assert!(
        !repositories[0].enabled,
        "the user's choice survives a rescan"
    );
}

#[test]
fn a_repository_the_scan_no_longer_sees_is_dropped() {
    let store = store();
    let record = |key: &str| RepositoryRecord {
        key: key.into(),
        repo_name: "widgets".into(),
        full_name: "avery/widgets".into(),
        status: "accessible".into(),
        repo_root: Some(key.into()),
        suspected_path: None,
        worktree_count: 1,
        session_count: 0,
        wsl_distro: None,
        enabled: true,
    };
    store
        .replace_repositories(&[record("/a/widgets"), record("/b/widgets")])
        .unwrap();
    assert_eq!(store.repositories().unwrap().len(), 2);

    store.replace_repositories(&[record("/a/widgets")]).unwrap();
    let repositories = store.repositories().unwrap();
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0].key, "/a/widgets");
}

#[test]
fn agent_scan_state_records_the_high_water_cursor() {
    let store = store();
    store
        .record_agent_scan("claude-code", Some(1_000), 4)
        .unwrap();
    store
        .record_agent_scan("claude-code", Some(500), 2)
        .unwrap();

    let state = store.scan_state().unwrap();
    assert_eq!(state.len(), 1);
    assert_eq!(state[0].0, "claude-code");
    assert_eq!(state[0].2, 2, "the latest pass's count wins");

    let cursor: i64 = store
        .lock()
        .query_row(
            "SELECT cursor_epoch FROM scan_state WHERE agent = 'claude-code'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(cursor, 1_000, "the cursor never rewinds");
}

#[test]
fn usage_evidence_joins_the_analysis_and_keeps_sessions_that_have_none() {
    let store = store();
    store
        .upsert_sessions(
            &[session("analyzed", 2_000), session("pending", 1_500)],
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    store
        .save_analysis(
            &AnalysisRecord {
                key: SessionKey::new("native", "claude-code", "analyzed"),
                model_breakdown_json: r#"{"claude-opus-4-6":{"input_tokens":10}}"#.into(),
                pricing_breakdown_json: r#"{"claude-opus-4-6":{"input_tokens":10}}"#.into(),
                inclusive_models_json: r#"[{"model":"claude-opus-4-6","thinkingMode":"high"}]"#
                    .into(),
                initial_context_json: None,
                source_summaries_json: None,
                provider_hints_json: Some(
                    r#"[{"provider":"anthropic","model":"claude-opus-4-6"}]"#.into(),
                ),
                source_fingerprint: "1:1".into(),
                pricing_generation: 0,
                analyzed_generation: 0,
                parser_revision: 0,
                analyzer_revision: 0,
                metrics_schema_revision: 0,
            },
            None,
        )
        .unwrap();

    let evidence = store.usage_evidence(1_000).unwrap();
    assert_eq!(evidence.len(), 2, "newest first");
    assert_eq!(evidence[0].updated_at_epoch, 2_000);
    assert!(
        evidence[0]
            .model_breakdown_json
            .as_deref()
            .is_some_and(|json| json.contains("claude-opus-4-6"))
    );
    assert_eq!(
        evidence[0].provider_hints_json.as_deref(),
        Some(r#"[{"provider":"anthropic","model":"claude-opus-4-6"}]"#)
    );
    // A session analysis has not reached yet comes back with no breakdown
    // rather than being dropped: "not measured" is not "measured zero".
    assert_eq!(evidence[1].updated_at_epoch, 1_500);
    assert_eq!(evidence[1].model_breakdown_json, None);
    assert_eq!(evidence[1].provider_hints_json, None);
    assert_eq!(evidence[1].agent, "claude-code");

    // The bound is inclusive and excludes everything below it.
    assert_eq!(store.usage_evidence(2_000).unwrap().len(), 1);
    assert!(store.usage_evidence(2_001).unwrap().is_empty());
}

#[test]
fn close_account_switches_keep_completed_sessions_with_the_previous_account() {
    for environment in ["native", "wsl:Ubuntu", "ssh:host"] {
        let store = store();
        let session = |id: &str, epoch| {
            let mut row = session(id, epoch);
            row.key.environment_key = environment.into();
            row
        };
        store.set_internal_value("internal:providerAccountRolloutV1", "1000");
        let mut completed = session("completed-a", 2_000);
        completed.key.agent = "pi".into();
        let mut spanning = session("spanning", 2_000);
        spanning.key.agent = "pi".into();
        let mut old = session("old", 900);
        old.key.agent = "pi".into();
        store
            .upsert_sessions(
                &[completed, spanning.clone(), old],
                &crate::agents::evidence_cohort(),
            )
            .unwrap();

        let first = "a".repeat(64);
        let second = "b".repeat(64);
        store
            .observe_provider_account("pi", "anthropic", &first, 2_025, "tool_oauth")
            .unwrap();
        store
            .observe_provider_account("pi", "anthropic", &first, 2_050, "tool_oauth")
            .unwrap();
        spanning.updated_at_epoch = Some(2_075);
        let mut new = session("new-b", 2_075);
        new.key.agent = "pi".into();
        store
            .upsert_sessions(&[spanning, new], &crate::agents::evidence_cohort())
            .unwrap();
        store
            .observe_provider_account("pi", "anthropic", &second, 2_100, "tool_oauth")
            .unwrap();

        let accounts_for = |session_id: &str| {
            let connection = store.lock();
            let mut statement = connection
                .prepare(
                    "SELECT account_key FROM session_provider_account
                  WHERE agent = 'pi' AND session_id = ?1
                  ORDER BY account_key",
                )
                .unwrap();
            statement
                .query_map([session_id], |row| row.get::<_, String>(0))
                .unwrap()
                .map(Result::unwrap)
                .collect::<Vec<_>>()
        };
        if environment.starts_with("ssh:") {
            assert!(accounts_for("completed-a").is_empty());
            assert!(accounts_for("new-b").is_empty());
            assert!(accounts_for("spanning").is_empty());
            continue;
        }
        assert_eq!(accounts_for("completed-a"), vec![first.clone()]);
        assert_eq!(accounts_for("new-b"), vec![second.clone()]);
        assert_eq!(accounts_for("spanning"), vec![first, second]);
        assert!(accounts_for("old").is_empty());
    }
}

#[test]
fn account_switches_bind_only_sessions_near_each_observation() {
    let store = store();
    store.set_internal_value("internal:providerAccountRolloutV1", "0");
    let mut first = session("account-a-first", 1_000);
    first.key.agent = "pi".into();
    let mut middle = session("account-b", 2_000);
    middle.key.agent = "pi".into();
    let mut future = session("account-a-return", 3_000);
    future.key.agent = "pi".into();
    store
        .upsert_sessions(&[first, middle, future], &crate::agents::evidence_cohort())
        .unwrap();

    let account_a = "a".repeat(64);
    let account_b = "b".repeat(64);
    store
        .observe_provider_account("pi", "anthropic", &account_a, 1_050, "tool_oauth")
        .unwrap();
    store
        .observe_provider_account("pi", "anthropic", &account_b, 2_050, "tool_oauth")
        .unwrap();
    store
        .observe_provider_account("pi", "anthropic", &account_a, 3_050, "tool_oauth")
        .unwrap();

    let evidence = store.usage_evidence(0).unwrap();
    let accounts_at = |updated_at| {
        let json = &evidence
            .iter()
            .find(|record| record.updated_at_epoch == updated_at)
            .unwrap()
            .provider_accounts_json;
        serde_json::from_str::<Vec<serde_json::Value>>(json)
            .unwrap()
            .into_iter()
            .map(|value| value["accountKey"].as_str().unwrap().to_owned())
            .collect::<Vec<_>>()
    };
    assert_eq!(
        accounts_at(1_000).as_slice(),
        std::slice::from_ref(&account_a)
    );
    assert_eq!(
        accounts_at(2_000).as_slice(),
        std::slice::from_ref(&account_b)
    );
    assert_eq!(
        accounts_at(3_000).as_slice(),
        std::slice::from_ref(&account_a)
    );
}

#[test]
fn live_usage_defaults_on_and_preserves_the_master_opt_out() {
    let mut settings = AppSettings::default();
    assert!(settings.live_usage_enabled);
    assert!(settings.live_usage_started);
    assert!(settings.live_usage_active());
    settings.live_usage_enabled = false;
    assert!(!settings.live_usage_active());
}

#[test]
fn migrating_from_every_prior_schema_version_reaches_the_current_head() {
    for start in 0..super::schema::MIGRATIONS.len() {
        let connection = rusqlite::Connection::open_in_memory().unwrap();
        for &sql in &super::schema::MIGRATIONS[..start] {
            connection.execute_batch(sql).unwrap();
        }
        connection
            .pragma_update(None, "user_version", start as i64)
            .unwrap();

        let store = Store::from_connection(
            connection,
            Path::new("/tmp/antiburn-all-migrations-test").to_path_buf(),
        )
        .expect("migration reaches the head");
        assert_eq!(
            store.schema_version().unwrap(),
            super::schema::MIGRATIONS.len() as i64
        );
        let connection = store.lock();
        let added_columns: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('session')
                   WHERE name IN ('source_fingerprint', 'source_generation', 'started_at_epoch')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        let projection_columns: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('session_analysis')
                   WHERE name IN ('analyzed_generation', 'parser_revision',
                                  'analyzer_revision', 'metrics_schema_revision')",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(added_columns, 3, "start version {start}");
        assert_eq!(projection_columns, 4, "start version {start}");

        let diagnostics_column: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('session_evidence')
                   WHERE name = 'diagnostics_json'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(diagnostics_column, 0, "start version {start}");

        let index_names: Vec<String> = connection
            .prepare("SELECT name FROM pragma_index_list('session')")
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert!(
            index_names
                .iter()
                .any(|name| name == "session_recency_keyset"),
            "start version {start}: {index_names:?}"
        );
        assert!(
            !index_names
                .iter()
                .any(|name| name == "session_recency" || name == "session_recency_coalesced"),
            "start version {start}: {index_names:?}"
        );

        let incarnation_column: i64 = connection
            .query_row(
                "SELECT COUNT(*) FROM pragma_table_info('session')
                   WHERE name = 'incarnation' AND \"notnull\" = 1 AND dflt_value = '0'",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(incarnation_column, 1, "start version {start}");
        let counter: i64 = connection
            .query_row(
                "SELECT value FROM session_incarnation_seq WHERE id = 1",
                [],
                |row| row.get(0),
            )
            .unwrap();
        assert_eq!(
            counter, 0,
            "start version {start}: the counter starts at zero"
        );
    }
}

/// v53 review step: confirm the new table's shape. Delete after merge; the
/// ladder test above is the durable coverage for this migration.
#[test]
fn v53_creates_the_quota_window_reported_marker_table() {
    let connection = rusqlite::Connection::open_in_memory().unwrap();
    for &sql in super::schema::MIGRATIONS {
        connection.execute_batch(sql).unwrap();
    }
    let columns: Vec<(String, i64)> = connection
        .prepare("SELECT name, pk FROM pragma_table_info('quota_window_reported')")
        .unwrap()
        .query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        columns,
        vec![
            ("period_id".to_string(), 1),
            ("reported_at_epoch".to_string(), 0),
        ]
    );

    // A period referenced by the marker must already exist: the column is a
    // real foreign key, not just a same-named integer.
    let foreign_keys: Vec<String> = connection
        .prepare("SELECT \"table\" FROM pragma_foreign_key_list('quota_window_reported')")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(foreign_keys, vec!["provider_usage_period".to_string()]);
}

#[test]
fn started_at_epoch_stays_null_through_scan_upserts() {
    let store = store();
    let key = SessionKey::new("native", "claude-code", "no-start");
    let mut record = session("no-start", 1_000);
    record.source_fingerprint = Some("sv1:first".to_string());
    store
        .upsert_sessions(
            std::slice::from_ref(&record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    record.source_fingerprint = Some("sv1:second".to_string());
    store
        .upsert_sessions(&[record], &crate::agents::evidence_cohort())
        .unwrap();

    let state = store
        .session_source_state(&key)
        .unwrap()
        .expect("source state");
    assert_eq!(state.started_at_epoch, None);
}

#[test]
fn internal_values_round_trip_and_stay_out_of_settings() {
    let store = store();
    assert_eq!(store.internal_value("internal:diskSpaceLowFiredMs"), None);

    store.set_internal_value("internal:diskSpaceLowFiredMs", "1723600000000");
    assert_eq!(
        store
            .internal_value("internal:diskSpaceLowFiredMs")
            .as_deref(),
        Some("1723600000000")
    );

    // Overwrite, not append: one row per key, like every setting.
    store.set_internal_value("internal:diskSpaceLowFiredMs", "1723600001000");
    assert_eq!(
        store
            .internal_value("internal:diskSpaceLowFiredMs")
            .as_deref(),
        Some("1723600001000")
    );

    // Internal rows share the table but never surface as preferences.
    assert_eq!(store.settings().unwrap(), AppSettings::default());
}

#[test]
fn evidence_backlog_counts_split_pending_from_processing_within_one_environment() {
    let store = store();
    for session_id in ["backlog-one", "backlog-two", "backlog-three"] {
        let mut record = session(session_id, 1_000);
        record.source_fingerprint = Some(format!("sv1:{session_id}"));
        store
            .upsert_sessions(
                std::slice::from_ref(&record),
                &crate::agents::evidence_cohort(),
            )
            .unwrap();
    }
    // One claim moves one native row from pending to processing.
    let claim = store
        .claim_next_evidence(&["claude-code"], 10, 60)
        .unwrap()
        .unwrap();
    assert_eq!(claim.key.environment_key, "native");

    // A backlog in another environment must not leak into the native counts.
    let mut other = session("backlog-wsl", 1_000);
    other.key.environment_key = "wsl:ubuntu".into();
    other.source_fingerprint = Some("sv1:backlog-wsl".into());
    store
        .upsert_sessions(
            std::slice::from_ref(&other),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();

    let native = store.evidence_backlog_counts("native").unwrap();
    assert_eq!(native.pending, 2);
    assert_eq!(native.processing, 1);

    let wsl = store.evidence_backlog_counts("wsl:ubuntu").unwrap();
    assert_eq!(wsl.pending, 1);
    assert_eq!(wsl.processing, 0);
}

/* --------------------------------------------------------------------
 * Turn rows
 * ----------------------------------------------------------------- */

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

#[test]
fn local_overview_rows_survive_more_than_the_shared_remote_limit() {
    let store = store();
    let mut rows = (0..501)
        .map(|index| {
            let mut row = session(&format!("remote-{index}"), 3000 + index);
            row.key.environment_key = "ssh:host".into();
            row
        })
        .collect::<Vec<_>>();
    let native = session("native", 1000);
    let mut wsl = session("wsl", 2000);
    wsl.key.environment_key = "wsl:ubuntu".into();
    wsl.wsl_distro = Some("Ubuntu".into());
    rows.extend([native, wsl]);
    store
        .upsert_sessions(&rows, &crate::agents::evidence_cohort())
        .unwrap();
    let all = store.recent_sessions(0, 500).unwrap();
    assert_eq!(all.len(), 500);
    assert!(all.iter().all(|row| row.key.remote_host_id().is_some()));
    let local = store
        .recent_local_sessions_excluding(0, 6, &DisabledAgents::default())
        .unwrap();
    assert_eq!(
        local
            .iter()
            .map(|row| row.key.session_id.as_str())
            .collect::<Vec<_>>(),
        ["wsl", "native"]
    );
    assert!(
        store
            .recent_local_sessions_excluding(0, 6, &DisabledAgents::parse("claude-code"))
            .unwrap()
            .is_empty()
    );
}
