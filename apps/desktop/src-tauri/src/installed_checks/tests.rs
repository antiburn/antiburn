use std::collections::VecDeque;

use antiburn_checks::check_store::{CandidateClaim, ClaimOutcome, RecoveryWork};
use antiburn_checks::decision::{DecisionAttempt, DecisionInput, Question};
use antiburn_checks::definition_lifecycle::{InactiveKind, LifecycleState, LifecycleTransition};
use antiburn_checks::domain::{FrozenCandidate, Generation};
use antiburn_checks::engine::PreparationValidationPurpose;
use antiburn_checks::engine::RunOutcome;
use antiburn_checks::expression_eval::EvaluationBudget;
use antiburn_checks::prepared_assessment::PreparedAssessment;
use antiburn_checks::results::{ChoiceResult, DecisionResult, NamedAnswer, QuestionResult};
use antiburn_local::analysis::{
    CompositeSink, EvidenceSource, RawSource, SessionEvidenceAccumulator, SessionInput,
    SessionMetricsAccumulator, SourceCapabilities, SourceFormat, SourceKind, reader_for,
};
use serde_json::{Value, json};

use super::*;

mod inventory_freeze;
mod startup_tests;
use crate::insights_report::installed_checks::read_installed_checks;
use crate::store::{
    AnalysisRecord, EvidenceCompletion, PublishedEvidence, RepositoryRecord, SessionKey,
    SessionRecord, ToolResultBatch, ToolResultPublishOptions,
};

mod analytics;
mod cursor_desktop;
mod idle_recovery;
mod journal_delivery;
mod opencode_v2_fairness;
mod opencode_v2_source_gates;
mod removal;
mod selected_connections;
mod selection_live;
mod session_identity;
mod source_recovery;

const CHECK: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../crates/antiburn-checks/tests/fixtures/retry-review.yml"
));

pub(crate) fn definition_metadata_for_activation(
    activation: &EffectiveActivation,
) -> InstalledCheckDefinition {
    let definition = EffectiveDefinition {
        id: activation.id.definition_id.clone(),
        scope: activation.definition_scope,
        source_paths: activation.source_paths.clone(),
        content_revision: activation.revision,
        state: DefinitionState::Ready(Box::new((*activation.compiled).clone())),
    };
    definition_metadata(
        &activation.id.scope,
        &definition,
        &LifecycleState::Active(activation.clone()),
        &Admission::Ready,
    )
    .unwrap()
}

#[tokio::test]
async fn disable_completion_notifies_waiters_without_regressing_the_boundary() {
    let state = InstalledChecks::default();
    let completed = state.completed.notified();
    tokio::pin!(completed);
    completed.as_mut().enable();

    state.complete_disable(2);
    tokio::time::timeout(Duration::from_secs(1), completed)
        .await
        .unwrap();
    state.complete_disable(1);
    assert_eq!(state.disabled_turn.load(Ordering::Acquire), 2);
}

#[test]
fn scope_work_includes_admitted_pending_delivery_but_not_stale_reset_work() {
    let store = Store::open_in_memory(Path::new("/tmp/scope-work-test")).unwrap();
    let scope = ActivationScope {
        environment: "native".into(),
        session_cwd: "/workspace/demo".into(),
        run: RunScope::Live,
    };
    store.lock().execute(
         "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
           cwd, updated_at_epoch, started_at_epoch, first_seen_at, last_seen_at, incarnation, source_format)
         VALUES ('native', 'opencode', 'main', 'providerDb', 'opencode:main', '/workspace/demo', 1, 1, '', '', 7, ?1)",
        [serde_json::to_string(&SourceFormat::OpenCodeSqliteV1).unwrap()],
    ).unwrap();
    assert!(!scope_has_work(&store, &scope).unwrap());
    store.lock().execute(
         "INSERT INTO opencode_journal_delivery (environment_key, agent, session_id, incarnation,
           source_label, cwd, parser_revision, pending, main_session)
          VALUES ('native', 'opencode', 'main', 7, 'opencode:main', '/workspace/demo', ?1, 1, 1)",
        [antiburn_local::analysis::PARSER_REVISION],
    ).unwrap();
    assert!(scope_has_work(&store, &scope).unwrap());
    store
        .lock()
        .execute("UPDATE opencode_journal_delivery SET blocked = 1", [])
        .unwrap();
    assert!(!scope_has_work(&store, &scope).unwrap());
    store
        .lock()
        .execute(
            "UPDATE opencode_journal_delivery SET blocked = 0, parser_revision = -1",
            [],
        )
        .unwrap();
    assert!(!scope_has_work(&store, &scope).unwrap());
}

#[test]
fn lifecycle_discovery_ignores_activity_without_a_membership_transition() {
    use crate::session_lifecycle::{SessionEvent, SessionRef, UpdateFacets};
    let session = SessionRef {
        environment_key: "native".into(),
        agent: "claude".into(),
        session_id: "session".into(),
    };
    let agent = antiburn_local::model::AgentKind::Claude;
    for resumed in [false, true] {
        assert_eq!(
            lifecycle_changes_projects(&SessionEvent::Activity {
                session: Some(session.clone()),
                agent,
                at: 100,
                resumed,
            }),
            resumed
        );
    }
    for project_scope in [false, true] {
        assert_eq!(
            lifecycle_changes_projects(&SessionEvent::Updated {
                session: session.clone(),
                facets: UpdateFacets {
                    metadata: true,
                    project_scope,
                    ..Default::default()
                },
                at: 100,
            }),
            project_scope
        );
    }
    assert!(lifecycle_changes_projects(&SessionEvent::Started {
        session: session.clone(),
        agent,
        at: 100,
    }));
    assert!(lifecycle_changes_projects(&SessionEvent::Idle {
        session: session.clone(),
        agent,
        at: 100,
    }));
    assert!(!lifecycle_changes_projects(&SessionEvent::Quiet {
        session,
        agent,
        at: 100,
    }));
    assert!(!lifecycle_changes_projects(&SessionEvent::SweepChanged));
    assert!(lifecycle_changes_projects(&SessionEvent::Resync));
}

#[test]
fn disabling_yaml_discovery_deactivates_and_fences_active_generations() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    let state = InstalledChecks::default();
    assert!(publish_metadata(&state, &host.definitions));
    let scope = host.projects.keys().next().unwrap().clone();
    let active = host.projects[&scope].active[0].clone();

    fixture
        .store
        .set_internal_value_checked("internal:yamlBurnChecksDiscoveryEnabledV1", "false")
        .unwrap();
    host.deactivate_active().unwrap();

    assert!(host.projects[&scope].active.is_empty());
    assert!(matches!(
        host.projects[&scope]
            .store
            .load_lifecycle("failed-retry-loop", None)
            .unwrap(),
        LifecycleState::Inactive {
            generation: Generation(2),
            inactive_kind: InactiveKind::Paused,
            ..
        }
    ));
    assert_eq!(active.id.generation, Generation(1));
    assert_eq!(host.definitions[0].generation, Some(2));
    assert!(matches!(
        host.definitions[0].availability,
        InstalledCheckAvailability::Paused { .. }
    ));
    assert!(publish_metadata(&state, &host.definitions));
    let snapshot = state.metadata.read().unwrap().clone();
    let report = read_installed_checks(&fixture.store, &snapshot).unwrap();
    assert_eq!(
        (
            report[0].checking_count,
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (0, 0, 0)
    );
    assert!(matches!(
        crate::insights_report::installed_checks::availability_rows(&snapshot)[0].availability,
        InstalledCheckAvailability::Paused { .. }
    ));
    host.deactivate_active().unwrap();
    assert!(!publish_metadata(&state, &host.definitions));
}

#[tokio::test]
async fn startup_with_discovery_disabled_fences_saved_work_before_reenable() {
    for answered in [false, true] {
        let fixture = Fixture::new();
        let mut previous = fixture.host();
        previous.reconcile(&Admission::Ready).unwrap();
        fixture.publish("main", 3);
        previous.catch_up().unwrap();
        let scope = previous.projects.keys().next().unwrap().clone();
        let active = previous.projects[&scope].active[0].clone();
        if answered {
            fixture.evaluator.answer("stuck");
            fixture.evaluator.wait.store(true, Ordering::Release);
            let task = tokio::spawn(previous.evaluation_jobs(1).pop().unwrap().run());
            fixture.evaluator.started.notified().await;
            fixture.publish("main", 4);
            fixture.evaluator.release.notify_one();
            assert_eq!(
                task.await.unwrap().unwrap().unwrap().outcome,
                RunOutcome::Deferred
            );
            fixture.evaluator.wait.store(false, Ordering::Release);
        }
        let candidate = match previous.projects[&scope]
            .store
            .load_recovery(None, 10)
            .unwrap()
            .remove(0)
            .work
        {
            RecoveryWork::Pending { candidate, .. } => {
                assert!(!answered);
                candidate
            }
            RecoveryWork::Answered { claimed, .. } => {
                assert!(answered);
                claimed.candidate
            }
        };
        fixture
            .store
            .set_internal_value_checked("internal:yamlBurnChecksDiscoveryEnabledV1", "false")
            .unwrap();
        drop(previous);
        std::fs::remove_file(fixture.global.join("failed-retry-loop.yml")).unwrap();
        fixture
            .store
            .lock()
            .execute("UPDATE session SET cwd = NULL", [])
            .unwrap();
        let mut restarted = fixture.host();
        assert!(!crate::jev::settings::yaml_discovery_enabled(
            &fixture.store
        ));
        assert!(restarted.projects.is_empty());

        restarted.deactivate_active().unwrap();

        let project = &restarted.projects[&scope];
        assert!(matches!(
            project
                .store
                .load_lifecycle("failed-retry-loop", None)
                .unwrap(),
            LifecycleState::Inactive {
                generation: Generation(2),
                inactive_kind: InactiveKind::Paused,
                ..
            }
        ));
        assert!(project.store.register_activation(&active).is_err());
        assert_eq!(
            project.store.claim_due(&candidate, u64::MAX, true).unwrap(),
            CandidateClaim::Stale
        );
        assert!(project.store.load_recovery(None, 10).unwrap().is_empty());
        assert_eq!(
            fixture
                .store
                .lock()
                .query_row("SELECT state FROM burn_check_candidate", [], |row| row
                    .get::<_, String>(
                    0
                ))
                .unwrap(),
            "cancelled"
        );
        assert!(restarted.definitions.is_empty());
        assert!(restarted.watch_directories.is_empty());
        assert_eq!(restarted.catch_up().unwrap(), (false, false));
        assert!(restarted.evaluation_jobs(1).is_empty());
        assert_eq!(
            fixture.evaluator.inputs.lock().unwrap().len(),
            usize::from(answered)
        );
        drop(restarted);
        let mut restarted = fixture.host();
        restarted.deactivate_active().unwrap();
        assert!(matches!(
            restarted.projects[&scope]
                .store
                .load_lifecycle("failed-retry-loop", None)
                .unwrap(),
            LifecycleState::Inactive {
                generation: Generation(2),
                inactive_kind: InactiveKind::Paused,
                ..
            }
        ));

        fixture.publish("main", 6);
        std::fs::write(fixture.global.join("failed-retry-loop.yml"), CHECK).unwrap();
        fixture
            .store
            .set_internal_value_checked("internal:yamlBurnChecksDiscoveryEnabledV1", "true")
            .unwrap();
        restarted.reconcile(&Admission::Ready).unwrap();
        assert_eq!(
            restarted.projects[&scope].active[0].id.generation,
            Generation(3)
        );
        assert_eq!(restarted.catch_up().unwrap(), (true, false));
        fixture.evaluator.answer("clear");
        fixture.publish("main", 9);
        restarted.catch_up().unwrap();
        assert_eq!(
            restarted
                .evaluation_jobs(1)
                .pop()
                .unwrap()
                .run()
                .await
                .unwrap()
                .unwrap()
                .outcome,
            RunOutcome::Accepted
        );
        assert_eq!(
            fixture.evaluator.inputs.lock().unwrap().len(),
            usize::from(answered) + 1
        );
        assert_eq!(
            status_writes(&fixture.store, &restarted.definitions[0])[0].0,
            "success"
        );
    }
}

#[derive(Default)]
struct ScriptedEvaluator {
    answers: Mutex<VecDeque<Result<&'static str, AttemptFailure>>>,
    inputs: Mutex<Vec<Value>>,
    started: Notify,
    release: Notify,
    wait: AtomicBool,
}

impl ScriptedEvaluator {
    fn answer(&self, label: &'static str) {
        self.answers.lock().unwrap().push_back(Ok(label));
    }
}

impl DecisionEvaluator for ScriptedEvaluator {
    fn prepare(
        &self,
        activation: &EffectiveActivation,
        inputs: Vec<DecisionInput>,
        budget: EvaluationBudget,
    ) -> Result<PreparedAssessment, antiburn_checks::fit::PreparationFailure> {
        TypeSafeDecisionEvaluator::new(
            crate::jev::client::TypeSafeClient::new("synthetic".into()).unwrap(),
        )
        .prepare(activation, inputs, budget)
    }

    fn validate_prepared(
        &self,
        activation: &EffectiveActivation,
        prepared: &PreparedAssessment,
        _: PreparationValidationPurpose,
    ) -> Result<(), antiburn_checks::fit::PreparationFailure> {
        crate::jev::decision_evaluator::validate_prepared_assessment(activation, prepared)
    }

    fn evaluate_prepared<'a>(
        &'a self,
        activation: &'a EffectiveActivation,
        _: &'a FrozenCandidate,
        prepared: &'a PreparedAssessment,
        attempt: &'a DecisionAttempt,
    ) -> DecisionFuture<'a> {
        Box::pin(async move {
            let input = &prepared
                .decisions
                .iter()
                .find(|block| block.decision == attempt.decision)
                .expect("named fixture input")
                .input;
            let attempt_number = attempt.number;
            self.inputs.lock().unwrap().push(input.clone());
            self.started.notify_one();
            if self.wait.load(Ordering::Acquire) {
                self.release.notified().await;
            }
            let label = self
                .answers
                .lock()
                .unwrap()
                .pop_front()
                .expect("scripted attempt");
            match label {
                Ok(label) => {
                    let declaration = activation
                        .compiled
                        .decisions
                        .iter()
                        .find(|block| block.name == attempt.decision)
                        .expect("named model fixture");
                    let answers = declaration
                        .outputs
                        .iter()
                        .map(|output| {
                            let Question::Choice { criteria, .. } = &output.question else {
                                panic!("this fixture requires Choice questions")
                            };
                            let probabilities = criteria
                                .iter()
                                .map(|(candidate, _)| {
                                    (
                                        candidate.clone(),
                                        if candidate == label { 0.99 } else { 0.005 },
                                    )
                                })
                                .collect();
                            NamedAnswer::new(
                                &output.name,
                                QuestionResult::Choice(
                                    ChoiceResult::new(
                                        &output.question,
                                        label,
                                        Some(probabilities),
                                        Some(0.99),
                                    )
                                    .unwrap(),
                                ),
                            )
                            .unwrap()
                        })
                        .collect();
                    Ok(DecisionResult::new(
                        declaration,
                        &activation.compiled.question_requirements(),
                        answers,
                        attempt_number,
                    )
                    .unwrap())
                }
                Err(kind) => Err(EvaluationFailure {
                    code: EvaluationFailureCode::ProviderUnavailable,
                    kind,
                    detail: "scripted provider failure".into(),
                    attempts: attempt_number,
                }),
            }
        })
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    store: Arc<Store>,
    evaluator: Arc<ScriptedEvaluator>,
    global: PathBuf,
    project: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = std::fs::canonicalize(directory.path()).unwrap();
        let global = root.join("global/checks");
        let project = root.join("project");
        std::fs::create_dir_all(&global).unwrap();
        std::fs::create_dir_all(project.join(".antiburn/checks")).unwrap();
        std::fs::write(global.join("failed-retry-loop.yml"), CHECK).unwrap();
        let store = Arc::new(Store::open_in_memory(directory.path()).unwrap());
        store
            .set_internal_value_checked("internal:yamlBurnChecksDiscoveryEnabledV1", "true")
            .unwrap();
        let fixture = Self {
            directory,
            store,
            evaluator: Arc::new(ScriptedEvaluator::default()),
            global,
            project,
        };
        fixture
            .store
            .replace_repositories(&[repository(&fixture.project)])
            .unwrap();
        fixture.index("native", "main", 0);
        fixture.publish("main", 0);
        fixture
    }

    fn index(&self, environment: &str, session_id: &str, count: usize) {
        self.index_in_cwd(environment, session_id, count, &self.project);
    }

    fn index_in_cwd(&self, environment: &str, session_id: &str, count: usize, cwd: &Path) {
        self.store
            .upsert_sessions(
                &[SessionRecord {
                    key: SessionKey::new(environment, "pi", session_id),
                    source_kind: "file".into(),
                    source_label: self
                        .directory
                        .path()
                        .join(format!("{session_id}.jsonl"))
                        .to_string_lossy()
                        .into_owned(),
                    wsl_distro: None,
                    title: Some("Parser tests".into()),
                    title_source: Some("explicit".into()),
                    cwd: Some(cwd.to_string_lossy().into_owned()),
                    recorded_cwd: Some(String::new()),
                    project_root: None,
                    surface: "cli".into(),
                    updated_at_epoch: Some(time::OffsetDateTime::now_utc().unix_timestamp()),
                    activity_cursor: String::new(),
                    activity_source: "event".into(),
                    subagent_count: 0,
                    fork_parent_session_id: None,
                    source_fingerprint: Some(format!("{session_id}-{count}")),
                }],
                &crate::agents::evidence_cohort(),
            )
            .unwrap();
    }

    fn host(&self) -> InstalledCheckHost<ScriptedEvaluator> {
        InstalledCheckHost::new(
            Arc::clone(&self.store),
            Arc::clone(&self.evaluator),
            Some(self.global.clone()),
        )
        .unwrap()
    }

    fn publish(&self, session_id: &str, count: usize) {
        self.publish_in("native", session_id, count);
    }

    fn publish_in(&self, environment: &str, session_id: &str, count: usize) {
        self.publish_in_cwd(environment, session_id, count, &self.project);
    }

    fn publish_in_cwd(&self, environment: &str, session_id: &str, count: usize, cwd: &Path) {
        self.index_in_cwd(environment, session_id, count, cwd);
        let key = SessionKey::new(environment, "pi", session_id);
        let input = SessionInput {
            agent: "pi".into(),
            session_id: session_id.into(),
            source: RawSource::Jsonl(transcript(session_id, count)),
            source_format: SourceFormat::PiV3Jsonl,
            fork_parent_session_id: None,
        };
        let mut sink = CompositeSink::new(
            SessionMetricsAccumulator::new("pi", session_id),
            SessionEvidenceAccumulator::new(EvidenceSource {
                agent: "pi".into(),
                session_id: session_id.into(),
                kind: SourceKind::Jsonl,
                capabilities: SourceCapabilities::pi(),
            }),
        );
        reader_for("pi").visit(&input, &mut sink).unwrap();
        let results = sink.tool_result_observations();
        assert_eq!(results.len(), count);
        assert!(
            results
                .iter()
                .all(|result| result.context.as_ref().unwrap().main_session)
        );
        let claim = self
            .store
            .claim_next_evidence_by_recency(&["pi"], 10_000, 60)
            .unwrap()
            .unwrap();
        assert_eq!(claim.key, key);
        let revisions = crate::analysis::projection_revisions();
        let fingerprint = format!("{session_id}-{count}");
        assert!(
            self.store
                .publish_projections_with_native_tool_results(
                    &AnalysisRecord {
                        key: key.clone(),
                        model_breakdown_json: "{}".into(),
                        pricing_breakdown_json: "{}".into(),
                        inclusive_models_json: "[]".into(),
                        initial_context_json: None,
                        source_summaries_json: None,
                        provider_hints_json: None,
                        source_fingerprint: fingerprint.clone(),
                        pricing_generation: 1,
                        analyzed_generation: claim.source_generation,
                        parser_revision: revisions.parser_revision,
                        analyzer_revision: revisions.analyzer_revision,
                        metrics_schema_revision: revisions.metrics_schema_revision,
                    },
                    None,
                    &EvidenceCompletion {
                        claim_fence: claim.claim_fence,
                        status: PublishedEvidence::Ready,
                        evidence_schema_revision:
                            antiburn_local::analysis::EVIDENCE_SCHEMA_REVISION,
                        evidence_json: crate::store::test_support::evidence_json(&key),
                    },
                    &[],
                    &[],
                    ToolResultPublishOptions {
                        source_fingerprint: Some(&fingerprint),
                        batch: Some(&ToolResultBatch {
                            source_format: SourceFormat::PiV3Jsonl,
                            results: results.to_vec(),
                            complete: true
                        }),
                    },
                )
                .unwrap()
        );
        if environment == "native" {
            let path = self.directory.path().join(format!("{session_id}.jsonl"));
            std::fs::write(&path, transcript(session_id, count)).unwrap();
            let input = SessionInput {
                agent: "pi".into(),
                session_id: session_id.into(),
                source: RawSource::File(path),
                source_format: SourceFormat::PiV3Jsonl,
                fork_parent_session_id: None,
            };
            let mut cursor = None;
            loop {
                let page = antiburn_local::analysis::file_live::read_native_file_page(
                    &input,
                    cursor.as_ref(),
                    &|| false,
                )
                .unwrap();
                let more = page.has_more;
                cursor = Some(page.cursor);
                if !more {
                    break;
                }
            }
            let cursor = serde_json::to_string(&cursor.unwrap()).unwrap();
            self.store.lock().execute(
            "INSERT INTO native_file_delivery (environment_key, agent, session_id, incarnation,
                source_label, cwd, parser_revision, cursor_json, observed_generation, pending, active_until_epoch)
             SELECT environment_key, agent, session_id, incarnation, source_label, cwd, ?4, ?5, source_generation, 0, 0
               FROM session WHERE environment_key = ?1 AND agent = 'pi' AND session_id = ?2
             ON CONFLICT(environment_key, agent, session_id) DO UPDATE SET
               incarnation = excluded.incarnation, source_label = excluded.source_label, cwd = excluded.cwd,
                observed_generation = excluded.observed_generation, pending = 0, cursor_json = excluded.cursor_json,
               parser_revision = excluded.parser_revision",
            rusqlite::params![environment, session_id, cwd.to_str(), antiburn_local::analysis::PARSER_REVISION, cursor],
        ).unwrap();
        }
    }
}

fn repository(root: &Path) -> RepositoryRecord {
    RepositoryRecord {
        key: root.to_string_lossy().into_owned(),
        repo_name: "synthetic".into(),
        full_name: "test/synthetic".into(),
        status: "accessible".into(),
        repo_root: Some(root.to_string_lossy().into_owned()),
        suspected_path: None,
        worktree_count: 1,
        session_count: 0,
        wsl_distro: None,
        enabled: true,
    }
}

fn status_writes(store: &Store, definition: &InstalledCheckDefinition) -> Vec<(String, String)> {
    store.lock().prepare(
        "SELECT status, assessment_id FROM burn_check_current_status WHERE check_id = ?1 AND activation_scope_key = ?2 ORDER BY branch_key",
    ).unwrap().query_map(rusqlite::params![definition.check_id, definition.activation_scope_key], |row| {
        Ok((row.get(0)?, row.get(1)?))
    }).unwrap().collect::<rusqlite::Result<_>>().unwrap()
}

fn runtime_definition_bindings(store: &Store) -> Vec<String> {
    store.lock().prepare(
        "SELECT json_array(check_id, activation_scope_key, generation, definition_revision, name)
         FROM burn_check_runtime_definition ORDER BY check_id, activation_scope_key",
    ).unwrap().query_map([], |row| row.get(0)).unwrap()
        .collect::<rusqlite::Result<_>>().unwrap()
}

fn failed_directory_inventory(
    host: &mut InstalledCheckHost<ScriptedEvaluator>,
    state: &InstalledChecks,
) -> Vec<InstalledCheckDefinition> {
    let update = host.reconcile(&Admission::Ready);
    let failure = update
        .as_ref()
        .unwrap_err()
        .downcast_ref::<CheckDirectoryReadFailure>()
        .expect("typed check folder failure");
    assert!(!failure.directories.is_empty());
    assert!(!host.inventory_ready);
    assert!(!finish_inventory_update(
        state,
        host,
        update,
        diagnostics::RuntimeStage::Reconcile,
        &mut None,
        |_| {},
    ));
    assert!(!state.delivery_ready.load(Ordering::Acquire));
    state.metadata.read().unwrap().clone()
}

async fn run_due_at(
    host: &mut InstalledCheckHost<ScriptedEvaluator>,
    now_ms: u64,
) -> RunSettlement {
    let job = host.evaluation_jobs(1).pop().unwrap();
    match job.engine.start_one_due(&job.activation, now_ms).unwrap() {
        StartOutcome::Started(task) => task.await.unwrap(),
        _ => panic!("expected a due candidate"),
    }
}

fn transcript(session_id: &str, count: usize) -> String {
    let mut records = vec![
        json!({"type":"session","version":3,"id":session_id,"timestamp":"2026-01-01T00:00:00Z","cwd":"/synthetic"}),
        json!({"type":"message","id":"task","parentId":null,"timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":[{"type":"text","text":"Complete the parser tests. Report any remaining failure."}]}}),
    ];
    let mut parent = "task".to_owned();
    for index in 0..count {
        let call = format!("call-{index}");
        let result = format!("result-{index}");
        records.push(json!({"type":"message","id":call,"parentId":parent,"timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":[{"type":"toolCall","id":call,"name":"bash","arguments":{"command":"cargo test parser"}}]}}));
        records.push(json!({"type":"message","id":result,"parentId":call,"timestamp":"2026-01-01T00:00:03Z","message":{"role":"toolResult","toolCallId":call,"toolName":"bash","content":[{"type":"text","text":"Parser test failed: expected two records, received one."}],"isError":true}}));
        parent = result;
    }
    records
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
        + "\n"
}

#[tokio::test]
async fn quiet_project_catchup_persists_empty_page_progress_and_resumes_matching_work() {
    let fixture = Fixture::new();
    fixture.publish("main", 3);
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    host.catch_up().unwrap();
    let scope = host.projects.keys().next().unwrap().clone();
    let active = host.projects[&scope].active[0].clone();
    let before = host.projects[&scope]
        .store
        .load_source_progress(&active)
        .unwrap();
    let other_project = fixture.directory.path().join("other-project");
    fixture.publish_in_cwd("native", "other", 2, &other_project);
    let source = PublishedEvidenceSource::new(
        StorePublishedEvidenceReader::for_live_project(
            &fixture.store,
            &scope.environment,
            &scope.session_cwd,
        )
        .with_activation(&active.id),
        SOURCE_PAGE_SIZE,
    )
    .unwrap();
    let page = source.read_batch(before.publication_cursor).unwrap();
    assert!(page.events.is_empty());
    assert!(page.next > before.publication_cursor);
    assert!(!page.has_more);

    assert_eq!(host.catch_up().unwrap(), (false, false));
    let mut expected = before;
    expected.publication_cursor = page.next;
    assert_eq!(
        host.projects[&scope]
            .store
            .load_source_progress(&active)
            .unwrap(),
        expected
    );
    assert_eq!(host.catch_up().unwrap(), (false, false));
    drop(host);

    let mut restarted = fixture.host();
    restarted.reconcile(&Admission::Ready).unwrap();
    assert_eq!(
        restarted.projects[&scope]
            .store
            .load_source_progress(&active)
            .unwrap(),
        expected
    );
    fixture.publish("main", 4);
    assert_eq!(restarted.catch_up().unwrap(), (true, false));
    let progress = restarted.projects[&scope]
        .store
        .load_source_progress(&active)
        .unwrap();
    assert!(progress.publication_cursor > expected.publication_cursor);
    assert_eq!(
        progress.observation_position.0,
        expected.observation_position.0 + 1
    );
    assert!(fixture.evaluator.inputs.lock().unwrap().is_empty());
}

#[tokio::test]
async fn actual_yaml_parser_publication_engine_and_report_assess_startup_once_and_resume() {
    let fixture = Fixture::new();
    fixture.publish("main", 3);
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    let scope = host.projects.keys().next().unwrap().clone();
    let active = host.projects[&scope].active[0].clone();
    assert_eq!(active.id.generation, Generation(1));
    assert_eq!(active.bootstrap_publication.0, 4);
    assert_eq!(host.catch_up().unwrap(), (true, false));
    fixture.evaluator.answer("stuck");
    let result = host
        .evaluation_jobs(1)
        .pop()
        .unwrap()
        .run()
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.outcome, RunOutcome::Accepted);
    let input = fixture.evaluator.inputs.lock().unwrap()[0].clone();
    assert_eq!(input["activity"].as_array().unwrap().len(), 3);
    assert_eq!(input["requests"][0]["kind"], "user_message");
    assert_eq!(
        input["requests"][0]["text"],
        "Complete the parser tests. Report any remaining failure."
    );
    assert_eq!(input["request_history_complete"], true);
    assert_eq!(input["source_coverage"], "partial");
    assert_eq!(input["activity"][0]["tool"]["result"]["status"], "error");
    let reports = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(reports.len(), 1);
    assert_eq!(
        (
            reports[0].finding,
            reports[0].checking_count,
            reports[0].waiting_for_results_count
        ),
        (1, 0, 1)
    );
    let writes = status_writes(&fixture.store, &host.definitions[0]);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, "failure");
    drop(host);
    let mut restarted = fixture.host();
    restarted.reconcile(&Admission::Ready).unwrap();
    assert_eq!(restarted.projects[&scope].active[0], active);
    assert_eq!(restarted.catch_up().unwrap(), (false, false));
    assert!(
        restarted
            .evaluation_jobs(1)
            .pop()
            .unwrap()
            .run()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.evaluator.inputs.lock().unwrap().len(), 1);
    assert_eq!(
        status_writes(&fixture.store, &restarted.definitions[0]),
        writes
    );
}

#[tokio::test]
async fn actual_report_separates_idle_work_retained_status_and_latest_terminal_outcomes() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture.global.join("failed-retry-loop.yml"),
        CHECK.replace("cooldown: 60s", "cooldown: 0s"),
    )
    .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    let now_ms =
        u64::try_from(time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000).unwrap();
    fixture.publish("main", 1);
    host.catch_up().unwrap();
    let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(
        (
            report[0].checking_count,
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (0, 0, 1)
    );
    assert!(fixture.evaluator.inputs.lock().unwrap().is_empty());

    fixture.publish("main", 3);
    host.catch_up().unwrap();
    assert_eq!(
        read_installed_checks(&fixture.store, &host.definitions).unwrap()[0].checking_count,
        1
    );
    fixture.evaluator.answer("stuck");
    run_due_at(&mut host, now_ms).await;
    let captured = LogCapture(Arc::default(), "installed_check_source_state");
    tracing::subscriber::with_default(captured.clone(), || host.catch_up().unwrap());
    assert!(
        captured
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|log| log.contains("status_write_revision=") && log.contains("failure"))
    );

    fixture.publish("main", 4);
    host.catch_up().unwrap();
    fixture.evaluator.answer("uncertain");
    run_due_at(&mut host, now_ms + 2_000).await;
    let passed = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(
        (
            passed[0].finding,
            passed[0].clean,
            passed[0].reviewed_without_status,
            passed[0].checking_count
        ),
        (0, 1, 0, 0)
    );
    let writes = status_writes(&fixture.store, &host.definitions[0]);
    assert_eq!(writes.len(), 1);
    assert_eq!(writes[0].0, "success");
    assert!(passed[0].explanation.is_none());

    fixture.publish("main", 5);
    host.catch_up().unwrap();
    fixture
        .evaluator
        .answers
        .lock()
        .unwrap()
        .push_back(Err(AttemptFailure::Permanent));
    let failed = run_due_at(&mut host, now_ms + 4_000).await;
    assert!(matches!(failed.outcome, RunOutcome::Failed(_)));
    let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(
        (
            report[0].finding,
            report[0].clean,
            report[0].review_failed,
            report[0].reviewed_without_status,
            report[0].checking_count
        ),
        (0, 1, 1, 0, 0)
    );
    assert_eq!(report[0].waiting_for_results_count, 1);
    assert_eq!(status_writes(&fixture.store, &host.definitions[0]), writes);
    assert!(report[0].targets.is_empty());

    fixture.index("native", "main", 6);
    let stale = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(
        (
            stale[0].finding,
            stale[0].checking_count,
            stale[0].waiting_for_data_count
        ),
        (0, 0, 1)
    );
    host.deactivate_active().unwrap();
    let state = InstalledChecks::default();
    assert!(publish_metadata(&state, &host.definitions));
    let report = read_installed_checks(&fixture.store, &state.metadata.read().unwrap()).unwrap();
    assert_eq!(
        (
            report[0].finding,
            report[0].checking_count,
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (0, 0, 0, 0)
    );
}

#[tokio::test]
async fn active_sessions_run_without_waiting_for_historical_backlog() {
    let fixture = Fixture::new();
    fixture.index("native", "historical", 3);
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET updated_at_epoch = 1000 WHERE session_id = 'historical'",
            [],
        )
        .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert!(matches!(
        host.definitions[0].availability,
        InstalledCheckAvailability::Available
    ));
    fixture.evaluator.answer("clear");
    fixture.publish("main", 3);
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET updated_at_epoch = ?1 WHERE session_id = 'main'",
            [time::OffsetDateTime::now_utc().unix_timestamp() - 300],
        )
        .unwrap();
    host.catch_up().unwrap();
    assert_eq!(
        host.evaluation_jobs(1)
            .pop()
            .unwrap()
            .run()
            .await
            .unwrap()
            .unwrap()
            .outcome,
        RunOutcome::Accepted
    );
    // Historical projection indexing does not own live result publication.
    fixture.index("native", "historical", 4);
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET updated_at_epoch = 1000 WHERE session_id = 'historical'",
            [],
        )
        .unwrap();
    host.catch_up().unwrap();
    assert!(
        host.evaluation_jobs(1)
            .pop()
            .unwrap()
            .run()
            .await
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.evaluator.inputs.lock().unwrap().len(), 1);
    assert_eq!(
        status_writes(&fixture.store, &host.definitions[0])[0].0,
        "success"
    );
}

#[tokio::test]
async fn first_session_snapshot_assesses_one_latest_window() {
    let fixture = Fixture::new();
    fixture.index("native", "unpublished", 3);
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    fixture.publish("unpublished", 3);
    host.catch_up().unwrap();
    fixture.evaluator.answer("clear");
    assert_eq!(
        host.evaluation_jobs(1)
            .pop()
            .unwrap()
            .run()
            .await
            .unwrap()
            .unwrap()
            .outcome,
        RunOutcome::Accepted
    );
    assert_eq!(host.catch_up().unwrap(), (false, false));
    assert_eq!(
        fixture.evaluator.inputs.lock().unwrap()[0]["activity"]
            .as_array()
            .unwrap()
            .len(),
        3
    );
}

#[tokio::test]
async fn saved_answer_recovers_after_source_catchup_without_resend() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    fixture.evaluator.answer("stuck");
    fixture.evaluator.wait.store(true, Ordering::Release);
    let task = tokio::spawn(host.evaluation_jobs(1).pop().unwrap().run());
    fixture.evaluator.started.notified().await;
    fixture.publish("main", 4);
    // The answer reaches Store before source catchup and must remain durable.
    fixture.evaluator.release.notify_one();
    assert_eq!(
        task.await.unwrap().unwrap().unwrap().outcome,
        RunOutcome::Deferred
    );
    drop(host);
    let mut restarted = fixture.host();
    restarted.reconcile(&Admission::Ready).unwrap();
    assert!(status_writes(&fixture.store, &restarted.definitions[0]).is_empty());
    restarted.catch_up().unwrap();
    assert_eq!(
        status_writes(&fixture.store, &restarted.definitions[0])[0].0,
        "failure"
    );
    assert_eq!(fixture.evaluator.inputs.lock().unwrap().len(), 1);

    fixture.evaluator.wait.store(false, Ordering::Release);
    // The newer pending candidate remains subject to the persisted live cooldown.
    assert!(
        restarted
            .evaluation_jobs(1)
            .pop()
            .unwrap()
            .run()
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn source_catchup_and_lifecycle_reconciliation_continue_during_evaluation() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    fixture.evaluator.answer("stuck");
    fixture.evaluator.wait.store(true, Ordering::Release);
    let task = tokio::spawn(host.evaluation_jobs(1).pop().unwrap().run());
    fixture.evaluator.started.notified().await;
    fixture.publish("second", 3);
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(host.catch_up().unwrap(), (true, false));
    assert!(!task.is_finished());
    fixture.evaluator.release.notify_one();
    assert_eq!(
        task.await.unwrap().unwrap().unwrap().outcome,
        RunOutcome::Accepted
    );
    assert_eq!(
        status_writes(&fixture.store, &host.definitions[0])[0].0,
        "failure"
    );
}

#[tokio::test]
async fn project_override_removal_and_recreation_reset_bootstrap() {
    let fixture = Fixture::new();
    let path = fixture
        .project
        .join(".antiburn/checks/failed-retry-loop.yml");
    std::fs::write(
        &path,
        CHECK.replace("name: Synthetic retry review", "name: Project Retry Review"),
    )
    .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(host.definitions[0].name, "Project Retry Review");
    assert_eq!(
        host.definitions[0].source.scope,
        InstalledCheckScope::Project
    );
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    std::fs::remove_file(&path).unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(
        host.definitions[0].source.scope,
        InstalledCheckScope::Global
    );
    assert_eq!(host.definitions[0].generation, Some(2));
    assert_eq!(host.catch_up().unwrap(), (true, false));
    std::fs::remove_file(fixture.global.join("failed-retry-loop.yml")).unwrap();
    drop(host);
    let mut restarted = fixture.host();
    restarted.reconcile(&Admission::Ready).unwrap();
    assert!(restarted.definitions.is_empty());
    assert!(matches!(
        restarted
            .projects
            .values()
            .next()
            .unwrap()
            .store
            .load_lifecycle("failed-retry-loop", None)
            .unwrap(),
        LifecycleState::Removed {
            generation: Generation(3)
        }
    ));
    std::fs::write(&path, CHECK).unwrap();
    restarted.reconcile(&Admission::Ready).unwrap();
    assert_eq!(restarted.definitions[0].generation, Some(4));
    assert_eq!(restarted.catch_up().unwrap(), (true, false));
}

#[tokio::test]
async fn abandoned_dispatch_stays_unknown_and_replay_never_enters_live_metadata() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    let scope = host.projects.keys().next().unwrap().clone();
    let project = &host.projects[&scope];
    let RecoveryWork::Pending { candidate, .. } = project
        .store
        .load_recovery(None, 1)
        .unwrap()
        .pop()
        .unwrap()
        .work
    else {
        panic!("pending candidate")
    };
    let CandidateClaim::Claimed(claim) =
        project.store.claim_due(&candidate, 100_000, false).unwrap()
    else {
        panic!("claim candidate")
    };
    let activation = &project.active[0];
    let mut budget = EvaluationBudget::default();
    let inputs = activation
        .compiled
        .decisions
        .iter()
        .map(|decision| {
            let antiburn_checks::preparation::PreparationOutcome::Ready(input) =
                antiburn_checks::preparation::prepare_decision_input_with_budget(
                    decision,
                    &candidate,
                    &mut budget,
                )
            else {
                panic!("frozen fixture input must be available")
            };
            DecisionInput {
                decision: decision.name.clone(),
                input,
            }
        })
        .collect();
    let prepared = fixture
        .evaluator
        .prepare(activation, inputs, budget)
        .unwrap();
    fixture
        .evaluator
        .validate_prepared(
            activation,
            &prepared,
            PreparationValidationPurpose::Dispatch,
        )
        .unwrap();
    assert_eq!(
        project
            .store
            .record_preparation(
                &claim,
                &antiburn_checks::fit::PreparationRecord::Ready(prepared)
            )
            .unwrap(),
        ClaimOutcome::Current
    );
    let attempt = DecisionAttempt::new("review", 1).unwrap();
    assert_eq!(
        project
            .store
            .record_dispatch_intent(&claim, 100_000, Duration::from_secs(60), &attempt)
            .unwrap(),
        ClaimOutcome::Current
    );
    let replay_scope = ActivationScope {
        run: RunScope::Replay("local-diagnostic".into()),
        ..scope.clone()
    };
    let replay = StoreCheckStore::new(
        Arc::clone(&fixture.store),
        "replay-owner".into(),
        replay_scope.clone(),
    )
    .unwrap();
    let mut replay_activation = project.active[0].clone();
    replay_activation.id.scope = replay_scope;
    replay
        .activate(
            "failed-retry-loop",
            &LifecycleTransition::Activated(replay_activation.clone()),
            Some(&replay_activation),
        )
        .unwrap();
    drop(host);
    let mut restarted = fixture.host();
    restarted.reconcile(&Admission::Ready).unwrap();
    restarted.catch_up().unwrap();
    assert_eq!(restarted.definitions.len(), 1);
    assert!(
        restarted
            .projects
            .keys()
            .all(|scope| scope.run == RunScope::Live)
    );
    assert!(
        restarted
            .evaluation_jobs(1)
            .pop()
            .unwrap()
            .run()
            .await
            .unwrap()
            .is_none()
    );
    assert!(fixture.evaluator.inputs.lock().unwrap().is_empty());
    assert!(status_writes(&fixture.store, &restarted.definitions[0]).is_empty());
    let attempts: (u64, u64) = fixture.store.lock().query_row(
        "SELECT COUNT(*), SUM(attempt_id = ?1 AND decision_name = 'review' AND attempt_number = 1
             AND state = 'settled' AND outcome = 'unknown') FROM burn_check_evaluation_attempt",
        [antiburn_checks::decision::attempt_id(&candidate.fingerprint, &attempt)],
        |row| Ok((row.get(0)?, row.get(1)?))
    ).unwrap();
    assert_eq!(attempts, (1, 1));
    let detail: String = fixture
        .store
        .lock()
        .query_row(
            "SELECT actions_json FROM burn_check_assessment_history WHERE activation_scope_key = ?1 LIMIT 1",
            [&restarted.definitions[0].activation_scope_key],
            |row| row.get(0),
        )
        .unwrap();
    assert!(detail.contains("unknown"));
}

#[test]
fn invalid_unsupported_and_unbound_winners_remain_visible() {
    let fixture = Fixture::new();
    std::fs::write(
        fixture
            .project
            .join(".antiburn/checks/failed-retry-loop.yml"),
        "name: Unsupported\non: {tool_result: null}\nactions:\n  - type: message\n    input: {text: Unsupported action}\n",
    )
    .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert!(matches!(
        host.definitions[0].availability,
        InstalledCheckAvailability::Unsupported { .. }
    ));
    assert!(host.evaluation_jobs(1).is_empty());
    assert!(host.definitions[0].diagnostic.is_some());
    std::fs::write(
        fixture
            .project
            .join(".antiburn/checks/failed-retry-loop.yml"),
        "name: [\n",
    )
    .unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    assert!(matches!(
        host.definitions[0].availability,
        InstalledCheckAvailability::Invalid { .. }
    ));
    fixture
        .store
        .lock()
        .execute("DELETE FROM session", [])
        .unwrap();
    // Persisted live activations still reconcile even when sessions disappear.
    host.reconcile(&Admission::Paused("Smart Checks paused".into()))
        .unwrap();
    assert_eq!(host.definitions.len(), 1);
}

#[tokio::test]
async fn remote_sessions_do_not_create_live_activations_or_statuses() {
    let fixture = Fixture::new();
    fixture.publish_in("ssh:test", "remote", 0);
    std::fs::write(
        fixture
            .project
            .join(".antiburn/checks/failed-retry-loop.yml"),
        CHECK.replace("name: Synthetic retry review", "name: Project Retry Review"),
    )
    .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(host.definitions.len(), 1);
    assert_eq!(host.definitions[0].name, "Project Retry Review");
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    fixture.evaluator.answer("stuck");
    for job in host.evaluation_jobs(2) {
        job.run().await.unwrap();
    }
    fixture.publish_in("ssh:test", "remote", 3);
    host.catch_up().unwrap();
    for job in host.evaluation_jobs(2) {
        job.run().await.unwrap();
    }
    assert_eq!(
        status_writes(&fixture.store, &host.definitions[0])[0].0,
        "failure"
    );
    assert_eq!(host.definitions.len(), 1);
    assert_eq!(fixture.evaluator.inputs.lock().unwrap().len(), 1);
}

#[test]
fn global_checks_are_visible_before_a_project_is_indexed() {
    let fixture = Fixture::new();
    fixture
        .store
        .lock()
        .execute("DELETE FROM session", [])
        .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(host.definitions.len(), 1);
    assert_eq!(host.definitions[0].name, "Synthetic retry review");
    assert_eq!(host.definitions[0].generation, None);
    assert!(matches!(
        host.definitions[0].availability,
        InstalledCheckAvailability::Paused { .. }
    ));
    assert!(host.evaluation_jobs(1).is_empty());
    let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(report[0].finding, 0);
    assert_eq!(report[0].clean, 0);
    assert!(report[0].targets.is_empty());
}

#[tokio::test]
async fn unreadable_definition_revokes_an_in_flight_answer_and_other_checks_continue() {
    let fixture = Fixture::new();
    std::fs::write(fixture.global.join("healthy.yml"), CHECK).unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    fixture.evaluator.answer("stuck");
    fixture.evaluator.wait.store(true, Ordering::Release);
    let task = tokio::spawn(host.evaluation_jobs(1).pop().unwrap().run());
    fixture.evaluator.started.notified().await;

    std::fs::write(fixture.global.join("failed-retry-loop.yml"), [0xff, 0xfe]).unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    let invalid = host
        .definitions
        .iter()
        .find(|definition| definition.check_id == "failed-retry-loop")
        .unwrap()
        .clone();
    assert!(matches!(
        invalid.availability,
        InstalledCheckAvailability::Invalid { .. }
    ));
    assert_eq!(invalid.generation, Some(2));
    let jobs = host.evaluation_jobs(1);
    assert_eq!(jobs[0].activation.id.definition_id, "healthy");
    fixture.evaluator.release.notify_one();
    assert_eq!(
        task.await.unwrap().unwrap().unwrap().outcome,
        RunOutcome::Stale
    );
    fixture.evaluator.wait.store(false, Ordering::Release);
    fixture.evaluator.answer("stuck");
    assert_eq!(
        jobs.into_iter()
            .next()
            .unwrap()
            .run()
            .await
            .unwrap()
            .unwrap()
            .outcome,
        RunOutcome::Accepted
    );
    assert!(status_writes(&fixture.store, &invalid).is_empty());
    assert!(
        !status_writes(
            &fixture.store,
            host.definitions
                .iter()
                .find(|definition| definition.check_id == "healthy")
                .unwrap()
        )
        .is_empty()
    );
}

#[test]
fn oversized_overrides_do_not_fall_back_and_unreadable_folders_preserve_other_projects() {
    let fixture = Fixture::new();
    let other = fixture.directory.path().join("other");
    std::fs::create_dir(&other).unwrap();
    fixture.publish("other", 0);
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET cwd = ?1 WHERE session_id = 'other'",
            [other.to_string_lossy().as_ref()],
        )
        .unwrap();
    fixture
        .store
        .replace_repositories(&[repository(&fixture.project), repository(&other)])
        .unwrap();
    let path = fixture
        .project
        .join(".antiburn/checks/failed-retry-loop.yml");
    std::fs::write(&path, CHECK).unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(host.definitions.len(), 2);
    std::fs::write(&path, vec![b'x'; MAX_FILE_BYTES as usize + 1]).unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    assert!(host.definitions.iter().any(|definition| matches!(
        definition.availability,
        InstalledCheckAvailability::Invalid { .. }
    )
        && definition.diagnostic.as_ref().unwrap().contains("256 KiB")));
    assert!(
        host.definitions
            .iter()
            .any(|definition| definition.source.scope == InstalledCheckScope::Global)
    );
    let state = InstalledChecks::default();
    state.credentials_restored.store(true, Ordering::Release);
    publish_inventory(
        &state,
        &fixture.store,
        &host.definitions,
        host.inventory_generation,
        |_| {},
    )
    .unwrap();
    update_delivery_readiness(&state, &host, true);
    assert!(state.delivery_ready.load(Ordering::Acquire));
    let bindings = runtime_definition_bindings(&fixture.store);
    let definitions = host.definitions.clone();
    std::fs::remove_dir_all(fixture.project.join(".antiburn/checks")).unwrap();
    std::fs::write(fixture.project.join(".antiburn/checks"), "not a directory").unwrap();
    let reported = failed_directory_inventory(&mut host, &state);
    assert_eq!(host.definitions, definitions);
    assert_eq!(runtime_definition_bindings(&fixture.store), bindings);
    assert!(reported.iter().any(|definition| matches!(
        definition.availability,
        InstalledCheckAvailability::Invalid { .. }
    )));
    assert!(reported.iter().any(|definition| definition.source.scope
        == InstalledCheckScope::Global
        && matches!(
            definition.availability,
            InstalledCheckAvailability::Paused { .. }
        )));
    let report = read_installed_checks(&fixture.store, &reported).unwrap();
    assert!(
        report[0]
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "discovery-directory-unavailable")
    );
    assert!(
        report[0]
            .diagnostics
            .iter()
            .any(|diagnostic| diagnostic.code == "storage-failed")
    );
    assert_eq!(report[0].checking_count, 0);
    let mut restarted = fixture.host();
    let restarted_state = InstalledChecks::default();
    failed_directory_inventory(&mut restarted, &restarted_state);
    assert!(restarted.definitions.is_empty());
    assert_eq!(runtime_definition_bindings(&fixture.store), bindings);
    std::fs::remove_file(fixture.project.join(".antiburn/checks")).unwrap();
    std::fs::create_dir(fixture.project.join(".antiburn/checks")).unwrap();
    std::fs::write(&path, vec![b'x'; MAX_FILE_BYTES as usize + 1]).unwrap();
    let update = restarted.reconcile(&Admission::Ready);
    assert!(finish_inventory_update(
        &restarted_state,
        &restarted,
        update,
        diagnostics::RuntimeStage::Reconcile,
        &mut None,
        |_| {},
    ));
    assert_eq!(
        restarted.evaluation_jobs(1)[0]
            .activation
            .id
            .scope
            .session_cwd,
        other.to_string_lossy()
    );
    assert!(restarted.definitions.iter().any(|definition| {
        definition.source.scope == InstalledCheckScope::Project
            && matches!(
                definition.availability,
                InstalledCheckAvailability::Invalid { .. }
            )
    }));
    assert!(
        !read_installed_checks(&fixture.store, &restarted.definitions).unwrap()[0]
            .diagnostics
            .iter()
            .any(|diagnostic| matches!(
                diagnostic.code.as_str(),
                "discovery-directory-unavailable" | "storage-failed"
            ))
    );
}

#[test]
fn repository_root_definitions_bind_to_exact_subdirectory_evidence_scopes() {
    let fixture = Fixture::new();
    let subdirectory = fixture.project.join("packages/api");
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET cwd = ?1",
            [subdirectory.to_string_lossy().as_ref()],
        )
        .unwrap();
    std::fs::create_dir_all(subdirectory.join(".antiburn/checks")).unwrap();
    std::fs::write(subdirectory.join(".antiburn/checks/wrong.yml"), CHECK).unwrap();
    let definition = fixture
        .project
        .join(".antiburn/checks/failed-retry-loop.yml");
    std::fs::write(
        &definition,
        CHECK.replace("name: Synthetic retry review", "name: Root Definition"),
    )
    .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(host.definitions.len(), 1);
    assert_eq!(host.definitions[0].name, "Root Definition");
    assert_eq!(
        host.definitions[0].source.path.as_deref(),
        definition.to_str()
    );
    assert_eq!(
        host.projects.keys().next().unwrap().session_cwd,
        subdirectory.to_string_lossy()
    );
    assert_eq!(
        host.projects.values().next().unwrap().active[0]
            .project_root
            .as_deref(),
        Some(fixture.project.as_path())
    );
    assert!(
        host.watch_directories
            .contains(&fixture.project.join(".antiburn/checks"))
    );
    assert!(
        !host
            .watch_directories
            .contains(&subdirectory.join(".antiburn/checks"))
    );
    fixture.publish_in_cwd("native", "main", 1, &subdirectory);
    let active = &host.projects.values().next().unwrap().active[0];
    let source = antiburn_checks::source::PublishedEvidenceSource::new(
        StorePublishedEvidenceReader::for_live_project(
            &fixture.store,
            "native",
            subdirectory.to_str().unwrap(),
        )
        .with_repository_root(active.project_root.as_ref().and_then(|root| root.to_str())),
        SOURCE_PAGE_SIZE,
    )
    .unwrap();
    let page = source.read_batch(active.bootstrap_publication).unwrap();
    let observation = page
        .events
        .iter()
        .find_map(|event| match event {
            antiburn_checks::source::SourceEvent::Observation { observation, .. } => {
                Some(observation)
            }
            _ => None,
        })
        .unwrap();
    assert_eq!(
        observation.context.value["repo"]["root"],
        fixture.project.to_str().unwrap()
    );
    use antiburn_checks::source::{PublicationRead, PublishedEvidenceReader};
    let without_root = StorePublishedEvidenceReader::for_project(
        &fixture.store,
        "native",
        subdirectory.to_str().unwrap(),
    )
    .read_batch(PublicationRead {
        after: active.bootstrap_publication,
        limit: SOURCE_PAGE_SIZE,
    })
    .unwrap();
    assert!(
        without_root
            .events
            .iter()
            .filter_map(|event| event.context.as_ref())
            .all(|context| context.project_root.is_none())
    );
}

#[test]
fn known_repository_without_sessions_is_visible_without_activation_or_directory_creation() {
    let fixture = Fixture::new();
    fixture
        .store
        .lock()
        .execute("DELETE FROM session", [])
        .unwrap();
    std::fs::remove_dir_all(fixture.project.join(".antiburn")).unwrap();
    std::fs::remove_dir_all(&fixture.global).unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert!(!fixture.project.join(".antiburn").exists());
    assert!(!fixture.global.exists());
    assert!(host.definitions.is_empty());
    assert!(host.projects.is_empty());
    std::fs::create_dir_all(fixture.project.join(".antiburn/checks")).unwrap();
    std::fs::write(fixture.project.join(".antiburn/checks/review.yml"), CHECK).unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(host.definitions.len(), 1);
    assert_eq!(host.definitions[0].generation, None);
    assert!(matches!(
        host.definitions[0].availability,
        InstalledCheckAvailability::Paused { .. }
    ));
    assert!(host.evaluation_jobs(1).is_empty());
    assert!(host.projects.is_empty());
    let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(report[0].finding, 0);
    assert_eq!(report[0].clean, 0);
    assert!(report[0].targets.is_empty());
}

#[cfg(unix)]
#[test]
fn permission_denied_file_is_invalid_while_its_neighbor_stays_available() {
    use std::os::unix::fs::PermissionsExt;
    let fixture = Fixture::new();
    let path = fixture.global.join("unreadable.yml");
    std::fs::write(&path, CHECK).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o0)).unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    assert!(matches!(
        host.definitions
            .iter()
            .find(|definition| definition.check_id == "unreadable")
            .unwrap()
            .availability,
        InstalledCheckAvailability::Invalid { .. }
    ));
    assert!(matches!(
        host.definitions
            .iter()
            .find(|definition| definition.check_id == "failed-retry-loop")
            .unwrap()
            .availability,
        InstalledCheckAvailability::Available
    ));
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600)).unwrap();
}

#[test]
fn watcher_plan_and_event_filter_cover_only_the_installation_chain_and_yaml_children() {
    use notify::{
        Event, EventKind,
        event::{AccessKind, ModifyKind, RenameMode},
    };
    let directory = tempfile::tempdir().unwrap();
    let checks = directory.path().join(".antiburn/checks");
    let directories = vec![checks.clone()];
    assert_eq!(
        watch::watch_paths(&directories, |_| true, Path::is_dir),
        BTreeSet::from([directory.path().to_path_buf()])
    );
    assert!(!checks.parent().unwrap().exists());
    let event = |path: PathBuf| Event::new(EventKind::Modify(ModifyKind::Any)).add_path(path);
    assert!(watch::is_relevant(
        &event(directory.path().join(".antiburn")),
        &directories
    ));
    assert!(watch::is_relevant(
        &event(checks.join("review.yml")),
        &directories
    ));
    assert!(!watch::is_relevant(
        &event(directory.path().join("source.rs")),
        &directories
    ));
    assert!(!watch::is_relevant(
        &event(checks.join(".review.tmp")),
        &directories
    ));
    assert!(!watch::is_relevant(
        &event(checks.join("nested/review.yml")),
        &directories
    ));
    assert!(!watch::is_relevant(
        &Event::new(EventKind::Access(AccessKind::Read)).add_path(checks.join("review.yml")),
        &directories
    ));
    let rename = Event::new(EventKind::Modify(ModifyKind::Name(RenameMode::Both)))
        .add_path(checks.join(".review.tmp"))
        .add_path(checks.join("review.yaml"));
    assert!(watch::is_relevant(&rename, &directories));
}

#[tokio::test]
async fn native_watcher_reconciles_created_replaced_and_recreated_global_and_repo_directories() {
    let fixture = Fixture::new();
    let home = fixture.project.parent().unwrap().join("home");
    std::fs::create_dir(&home).unwrap();
    std::fs::remove_dir_all(fixture.project.join(".antiburn")).unwrap();
    let global = home.join(".antiburn/checks");
    let mut host = InstalledCheckHost::new(
        Arc::clone(&fixture.store),
        Arc::clone(&fixture.evaluator),
        Some(global.clone()),
    )
    .unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    let changed = Arc::new(Notify::new());
    let signal = Arc::clone(&changed);
    let mut watcher = watch::DirectoryWatcher::new(move || signal.notify_one()).unwrap();
    watcher.refresh(&host.watch_directories, |_| true);
    assert!(!global.parent().unwrap().exists());
    assert!(!fixture.project.join(".antiburn").exists());
    for directory in [global, fixture.project.join(".antiburn/checks")] {
        std::fs::create_dir_all(&directory).unwrap();
        let path = directory.join("review.yml");
        std::fs::write(&path, CHECK).unwrap();
        watch_reconcile(&changed, &mut watcher, &mut host).await;
        assert!(
            host.definitions
                .iter()
                .any(|definition| definition.source.path.as_deref() == path.to_str())
        );

        let temporary = directory.join(".save.tmp");
        std::fs::write(
            &temporary,
            CHECK.replace("name: Synthetic retry review", "name: Atomic Save"),
        )
        .unwrap();
        std::fs::rename(&temporary, &path).unwrap();
        watch_reconcile(&changed, &mut watcher, &mut host).await;
        assert!(
            host.definitions
                .iter()
                .any(|definition| definition.name == "Atomic Save")
        );

        let replacement = directory.with_file_name("replacement");
        std::fs::create_dir(&replacement).unwrap();
        std::fs::write(replacement.join("review.yml"), CHECK).unwrap();
        std::fs::remove_dir_all(&directory).unwrap();
        std::fs::rename(&replacement, &directory).unwrap();
        watch_reconcile(&changed, &mut watcher, &mut host).await;
        assert!(
            host.definitions
                .iter()
                .any(
                    |definition| definition.source.path.as_deref() == path.to_str()
                        && definition.name == "Synthetic retry review"
                )
        );

        std::fs::remove_dir_all(directory.parent().unwrap()).unwrap();
        watch_reconcile(&changed, &mut watcher, &mut host).await;
        assert!(
            !host
                .definitions
                .iter()
                .any(|definition| definition.source.path.as_deref() == path.to_str())
        );
        std::fs::create_dir_all(&directory).unwrap();
        std::fs::write(&path, CHECK).unwrap();
        watch_reconcile(&changed, &mut watcher, &mut host).await;
        assert!(
            host.definitions
                .iter()
                .any(|definition| definition.source.path.as_deref() == path.to_str())
        );
    }
}

async fn watch_reconcile(
    changed: &Notify,
    watcher: &mut watch::DirectoryWatcher,
    host: &mut InstalledCheckHost<ScriptedEvaluator>,
) {
    tokio::time::timeout(Duration::from_secs(10), changed.notified())
        .await
        .expect("native watch change");
    watcher.refresh(&host.watch_directories, |_| true);
    host.reconcile(&Admission::Ready).unwrap();
    while tokio::time::timeout(Duration::from_millis(200), changed.notified())
        .await
        .is_ok()
    {
        watcher.refresh(&host.watch_directories, |_| true);
        host.reconcile(&Admission::Ready).unwrap();
    }
}

#[derive(Clone)]
struct LogCapture(Arc<Mutex<Vec<String>>>, &'static str);

impl Default for LogCapture {
    fn default() -> Self {
        Self(Arc::default(), "installed_check_invalid")
    }
}

impl tracing::Subscriber for LogCapture {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        struct Fields(String);
        impl tracing::field::Visit for Fields {
            fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
                use std::fmt::Write;
                write!(&mut self.0, " {}={value:?}", field.name()).unwrap();
            }
        }
        let mut fields = Fields(event.metadata().level().to_string());
        event.record(&mut fields);
        if fields.0.contains(self.1) {
            self.0.lock().unwrap().push(fields.0);
        }
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[test]
fn source_diagnostics_report_transitions_without_repeating_idle_ticks_or_work_content() {
    let fixture = Fixture::new();
    let captured = LogCapture(Arc::default(), "installed_check_");
    let mut host = fixture.host();
    tracing::subscriber::with_default(captured.clone(), || {
        host.reconcile(&Admission::Ready).unwrap();
        host.catch_up().unwrap();
        let initial = captured.0.lock().unwrap().len();
        host.catch_up().unwrap();
        host.reconcile(&Admission::Ready).unwrap();
        host.catch_up().unwrap();
        assert_eq!(captured.0.lock().unwrap().len(), initial);
        fixture.index("native", "main", 1);
        host.catch_up().unwrap();
        fixture.publish("main", 1);
        host.catch_up().unwrap();
        let settled = captured.0.lock().unwrap().len();
        host.catch_up().unwrap();
        assert_eq!(captured.0.lock().unwrap().len(), settled);
    });
    let logs = captured.0.lock().unwrap();
    for state in [
        "installed_check_activated",
        "bootstrap_publication",
        "waiting_for_results",
        "waiting_for_data",
        "waiting_for_window",
    ] {
        assert!(
            logs.iter().any(|log| log.contains(state)),
            "{state}: {logs:?}"
        );
    }
    assert!(logs.iter().all(|log| !log.contains("Parser test failed")
        && !log.contains("cargo test parser")
        && !log.contains("Complete the parser tests")
        && !log.contains(fixture.project.to_str().unwrap())));
}

#[tokio::test]
async fn condition_diagnostics_distinguish_false_and_unavailable_without_attempts_or_spam() {
    for (condition, reason) in [
        (
            "message.tool.result.status == 'PRIVATE_EXPRESSION_CANARY'".to_owned(),
            "condition_false",
        ),
        (
            "repo.root == 'PRIVATE_EXPRESSION_CANARY'".to_owned(),
            "condition_unavailable",
        ),
    ] {
        let fixture = Fixture::new();
        fixture.store.replace_repositories(&[]).unwrap();
        std::fs::write(
            fixture.global.join("failed-retry-loop.yml"),
            format!("{CHECK}\nif: \"${{{{ {condition} }}}}\"\n"),
        )
        .unwrap();
        let mut host = fixture.host();
        host.reconcile(&Admission::Ready).unwrap();
        let captured = LogCapture(Arc::default(), "installed_check_condition_filtered");
        tracing::subscriber::with_default(captured.clone(), || {
            fixture.publish("main", 3);
            host.catch_up().unwrap();
            assert_eq!(captured.0.lock().unwrap().len(), 1, "{reason}");
            host.catch_up().unwrap();
            host.reconcile(&Admission::Ready).unwrap();
            fixture.publish("main", 4);
            host.catch_up().unwrap();
            fixture.publish("baseline", 1);
            host.catch_up().unwrap();
            fixture.publish("main", 5);
            host.catch_up().unwrap();
            host.catch_up().unwrap();
            assert_eq!(captured.0.lock().unwrap().len(), 1, "{reason}");
        });
        assert!(
            host.evaluation_jobs(1)
                .pop()
                .unwrap()
                .run()
                .await
                .unwrap()
                .is_none()
        );
        assert!(fixture.evaluator.inputs.lock().unwrap().is_empty());
        let counts: (u64, u64) = fixture.store.lock().query_row(
            "SELECT (SELECT COUNT(*) FROM burn_check_candidate), (SELECT COUNT(*) FROM burn_check_evaluation_attempt)", [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        ).unwrap();
        assert_eq!(counts, (0, 0), "{reason}");
        let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
        if reason == "condition_false" {
            assert!(report[0].diagnostics.is_empty());
        } else {
            assert_eq!(report[0].diagnostics[0].code, reason.replace('_', "-"));
            assert!(
                !serde_json::to_string(&report)
                    .unwrap()
                    .contains("PRIVATE_EXPRESSION_CANARY")
            );
            std::fs::write(fixture.global.join("failed-retry-loop.yml"), CHECK).unwrap();
            host.reconcile(&Admission::Ready).unwrap();
            assert!(
                read_installed_checks(&fixture.store, &host.definitions).unwrap()[0]
                    .diagnostics
                    .is_empty()
            );
        }
        let logs = captured.0.lock().unwrap();
        assert!(
            logs[0].contains(&format!("reason=\"{reason}\"")),
            "{:?}",
            logs[0]
        );
        assert!(logs[0].contains("provider_attempts=0"));
        for private in [
            "PRIVATE_EXPRESSION_CANARY",
            "Parser test failed",
            "cargo test parser",
            "message.tool.result.status",
            "repo.root",
        ] {
            assert!(!logs[0].contains(private), "{private}");
        }
    }
}

#[tokio::test]
async fn journal_receipts_stay_available_while_reports_wait_for_pending_delivery() {
    use crate::insights_worker::journal::tests::{SyntheticJournal, run_page};

    let directory = tempfile::tempdir().unwrap();
    let root = std::fs::canonicalize(directory.path()).unwrap();
    let global = root.join("checks");
    let project = root.join("project");
    std::fs::create_dir(&global).unwrap();
    std::fs::write(global.join("failed-retry-loop.yml"), CHECK).unwrap();
    let store = Arc::new(Store::open_in_memory(&root).unwrap());
    store.replace_repositories(&[repository(&project)]).unwrap();
    let mut source = SyntheticJournal::new(16);
    source.result(0);
    source.index(&store, project.to_str().unwrap());
    let evaluator = Arc::new(ScriptedEvaluator::default());
    let mut host = InstalledCheckHost::new(store.clone(), evaluator.clone(), Some(global)).unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    let captured = LogCapture(Arc::default(), "installed_check_source_state");
    tracing::subscriber::with_default(captured.clone(), || host.catch_up().unwrap());
    let report = read_installed_checks(&store, &host.definitions).unwrap();
    assert_eq!(
        (
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (1, 0)
    );
    assert!(captured.0.lock().unwrap()[0].contains("state=\"waiting_for_data\""));

    assert!(run_page(&store, source.source(), 100).await);
    tracing::subscriber::with_default(captured.clone(), || host.catch_up().unwrap());
    let report = read_installed_checks(&store, &host.definitions).unwrap();
    assert_eq!(
        (
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (0, 1)
    );
    {
        let logs = captured.0.lock().unwrap();
        assert_eq!(logs.len(), 2);
        assert!(
            logs[1].contains("state=\"waiting_for_window\"")
                && logs[1].contains("waiting_for_data=0")
                && logs[1].contains("ready_sessions=1")
        );
    }
    source.result(1);
    source.index(&store, project.to_str().unwrap());
    store
        .lock()
        .execute("UPDATE session_evidence SET status = 'failed'", [])
        .unwrap();
    tracing::subscriber::with_default(captured.clone(), || {
        host.catch_up().unwrap();
        host.catch_up().unwrap();
    });
    let report = read_installed_checks(&store, &host.definitions).unwrap();
    assert_eq!(
        (
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (1, 0)
    );
    {
        let logs = captured.0.lock().unwrap();
        assert_eq!(logs.len(), 3);
        assert!(logs[2].contains("state=\"waiting_for_data\""));
        assert!(logs[2].contains("pending_delivery=1"));
    }

    store
        .lock()
        .execute("UPDATE session_evidence SET status = 'pending'", [])
        .unwrap();
    store
        .lock()
        .execute("UPDATE opencode_journal_delivery SET blocked = 1", [])
        .unwrap();
    tracing::subscriber::with_default(captured.clone(), || {
        host.catch_up().unwrap();
        host.catch_up().unwrap();
    });
    let report = read_installed_checks(&store, &host.definitions).unwrap();
    assert_eq!(
        (
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (0, 0)
    );
    assert_eq!(report[0].diagnostics[0].code, "source-unavailable");
    assert_eq!(report[0].unavailable, 1);
    let logs = captured.0.lock().unwrap();
    assert_eq!(logs.len(), 4);
    assert!(
        logs[3].contains("state=\"source_unavailable\"") && logs[3].contains("ready_sessions=0")
    );
    drop(logs);
    store
        .lock()
        .execute("UPDATE session_evidence SET status = 'failed'", [])
        .unwrap();
    tracing::subscriber::with_default(captured.clone(), || {
        host.catch_up().unwrap();
        host.catch_up().unwrap();
    });
    let report = read_installed_checks(&store, &host.definitions).unwrap();
    assert_eq!(
        (
            report[0].waiting_for_data_count,
            report[0].waiting_for_results_count
        ),
        (0, 0)
    );
    let logs = captured.0.lock().unwrap();
    assert_eq!(logs.len(), 4);
    assert!(logs[3].contains("state=\"source_unavailable\""));
    assert!(evaluator.inputs.lock().unwrap().is_empty());
}

#[test]
fn disabled_repository_pauses_activation_without_invalid_error_logs() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    fixture
        .store
        .set_repository_enabled(fixture.project.to_str().unwrap(), false)
        .unwrap();
    let captured = LogCapture::default();
    tracing::subscriber::with_default(captured.clone(), || {
        host.reconcile(&Admission::Ready).unwrap()
    });
    assert!(captured.0.lock().unwrap().is_empty());
    assert!(host.evaluation_jobs(1).is_empty());
    assert!(
        matches!(&host.definitions[0].availability, InstalledCheckAvailability::Paused { reason: Some(reason) } if reason == "Repository is disabled.")
    );
    assert_eq!(host.definitions[0].generation, Some(2));
}

#[test]
fn definition_diagnostics_are_error_level_located_safe_and_deduplicated_until_recovery() {
    let fixture = Fixture::new();
    for (name, content) in [
        ("syntax.yml", "name: [\n".into()),
        ("scalar.yml", "name: !!bool PAYLOAD_CANARY\n".into()),
        (
            "duplicate.yml",
            "PAYLOAD_CANARY: a\nPAYLOAD_CANARY: b\n".into(),
        ),
        ("schema.yml", format!("{CHECK}\nPAYLOAD_CANARY: true\n")),
        (
            "expression.yml",
            format!("{CHECK}\nif: message.PAYLOAD_CANARY\n"),
        ),
    ] {
        std::fs::write(fixture.global.join(name), content).unwrap();
    }
    let captured = LogCapture::default();
    let mut host = fixture.host();
    tracing::subscriber::with_default(captured.clone(), || {
        host.reconcile(&Admission::Ready).unwrap();
        let count = captured.0.lock().unwrap().len();
        assert!(count >= 5);
        host.reconcile(&Admission::Ready).unwrap();
        assert_eq!(captured.0.lock().unwrap().len(), count);
        std::fs::write(fixture.global.join("syntax.yml"), CHECK).unwrap();
        host.reconcile(&Admission::Ready).unwrap();
        std::fs::write(fixture.global.join("syntax.yml"), "name: [\n").unwrap();
        host.reconcile(&Admission::Ready).unwrap();
        assert_eq!(captured.0.lock().unwrap().len(), count + 1);
    });
    let logs = captured.0.lock().unwrap();
    assert!(logs.iter().all(|log| log.starts_with("ERROR")
        && log.contains("code=")
        && log.contains("line=")
        && log.contains("column=")
        && !log.contains("path=")
        && !log.contains("config_location=")));
    assert!(logs.iter().any(|log| log.contains("yaml-syntax")));
    assert!(logs.iter().any(|log| log.contains("config-unknown-field")));
    assert!(
        logs.iter().all(|log| !log.contains("PAYLOAD_CANARY")
            && !log.contains(fixture.global.to_str().unwrap()))
    );
    assert!(
        host.definitions
            .iter()
            .filter_map(|definition| definition.diagnostic.as_deref())
            .all(|diagnostic| !diagnostic.contains("PAYLOAD_CANARY"))
    );
}

#[test]
fn disabled_admission_still_logs_invalid_yaml() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    std::fs::write(fixture.global.join("failed-retry-loop.yml"), "name: [\n").unwrap();
    let captured = LogCapture::default();
    tracing::subscriber::with_default(captured.clone(), || {
        host.reconcile(&Admission::Paused("Smart Burn Checks are disabled.".into()))
            .unwrap()
    });
    assert!(host.evaluation_jobs(1).is_empty());
    assert!(
        host.definitions[0]
            .diagnostic
            .as_deref()
            .unwrap()
            .contains("yaml-syntax")
    );
    assert!(
        captured
            .0
            .lock()
            .unwrap()
            .iter()
            .any(|log| log.contains("yaml-syntax"))
    );
}

#[test]
fn discovered_invalid_files_and_duplicates_have_actionable_located_report_diagnostics() {
    let fixture = Fixture::new();
    for (name, content) in [
        ("broken.yml", "name: [\n"),
        ("duplicate-key.yml", "name: First\nname: Second\n"),
        ("missing.yml", "name: Missing\n"),
        ("Bad_Name.yaml", CHECK),
        ("same.yml", CHECK),
        ("same.yaml", CHECK),
    ] {
        std::fs::write(fixture.global.join(name), content).unwrap();
    }
    std::fs::write(
        fixture.global.join("invalid-fit.yml"),
        CHECK.replace(": truncate", ": unsupported"),
    )
    .unwrap();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    for code in [
        "yaml-syntax",
        "yaml-duplicate-key",
        "config-missing-field",
        "discovery-invalid-id",
        "fit-config-invalid",
    ] {
        let diagnostic = report
            .iter()
            .flat_map(|row| &row.diagnostics)
            .find(|diagnostic| diagnostic.code == code)
            .unwrap();
        assert_eq!(
            diagnostic.severity,
            crate::insights_report::installed_checks::InstalledCheckDiagnosticSeverity::Error
        );
        let source = diagnostic.source.as_ref().unwrap();
        assert!(source.reference.starts_with("check-source:"));
        assert!(
            host.definitions
                .iter()
                .flat_map(|definition| &definition.definition_sources)
                .any(|issued| issued.reference == source.reference)
        );
        if code.starts_with("yaml-")
            || matches!(code, "config-missing-field" | "fit-config-invalid")
        {
            assert!(source.line.is_some());
            assert!(source.column.is_some());
        }
    }
    assert!(report.iter().any(|row| row.name == "Bad_Name.yaml"));
    assert!(report.iter().any(|row| row.name == "broken.yml"));
    let duplicate = report
        .iter()
        .find(|row| {
            row.diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "discovery-duplicate-id")
        })
        .unwrap();
    assert_eq!(duplicate.diagnostics.len(), 2);
    assert_ne!(
        duplicate.diagnostics[0].source.as_ref().unwrap().reference,
        duplicate.diagnostics[1].source.as_ref().unwrap().reference
    );
    assert!(report.iter().all(|row| row.diagnostic.is_none()));

    std::fs::write(fixture.global.join("broken.yml"), CHECK).unwrap();
    std::fs::remove_file(fixture.global.join("same.yaml")).unwrap();
    host.reconcile(&Admission::Ready).unwrap();
    let repaired = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert!(
        repaired
            .iter()
            .all(|row| !row.diagnostics.iter().any(|diagnostic| matches!(
                diagnostic.code.as_str(),
                "yaml-syntax" | "discovery-duplicate-id"
            )))
    );
}

#[test]
fn discovered_invalid_choice_and_score_criteria_keep_safe_guidance_and_location() {
    let fixture = Fixture::new();
    for (kind, criteria) in [("choice", "{low: Low.}"), ("score", "[Low.]")] {
        let yaml = format!(
            "name: Invalid {kind}\non:\n  tool_result:\ndecisions:\n  review:\n    input: {{activity: available}}\n    output:\n      verdict:\n        type: {kind}\n        question: How useful is this?\n        criteria: {criteria}\nactions:\n  - type: status\n    input: {{result: failure}}\n"
        );
        std::fs::write(fixture.global.join(format!("invalid-{kind}.yml")), yaml).unwrap();
    }
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    for kind in ["choice", "score"] {
        let row = report
            .iter()
            .find(|row| row.name == format!("invalid-{kind}.yml"))
            .unwrap();
        let diagnostic = row
            .diagnostics
            .iter()
            .find(|diagnostic| diagnostic.code == "config-invalid-value")
            .unwrap();
        assert_eq!(diagnostic.title, "Correct the question criteria");
        assert!(diagnostic.message.contains("For Choice"));
        assert!(
            diagnostic
                .message
                .contains("For Score, use an ordered array")
        );
        assert!(
            diagnostic
                .details
                .iter()
                .any(|detail| detail.value == "decisions.review.output.verdict.criteria")
        );
        let source = diagnostic.source.as_ref().unwrap();
        assert_eq!((source.line, source.column), (Some(11), Some(19)));
        assert!(source.reference.starts_with("check-source:"));
    }
}

fn assert_result_seed_before_fresh_user(store: &Store, mixed: bool) {
    let candidates = store
        .lock()
        .prepare("SELECT frozen_input_json FROM burn_check_candidate ORDER BY trigger_position")
        .unwrap()
        .query_map([], |row| row.get::<_, String>(0))
        .unwrap()
        .map(|row| {
            serde_json::from_str::<antiburn_checks::domain::FrozenCandidate>(&row.unwrap()).unwrap()
        })
        .collect::<Vec<_>>();
    assert_eq!(candidates.len(), if mixed { 2 } else { 1 });
    let seeded = &candidates[0].messages;
    assert_eq!(seeded.len(), 3);
    assert!(
        seeded
            .iter()
            .all(|message| message.value["kind"] == "tool_result")
    );
    if mixed {
        let selected = &candidates[1].messages;
        assert_eq!(selected.len(), 4);
        assert_eq!(&selected[..3], seeded);
        assert_eq!(selected[3].value["kind"], "user_message");
        assert!(selected[3].value.to_string().contains("Fresh user work"));
    }
    assert_eq!(
        store
            .lock()
            .query_row(
                "SELECT COUNT(*) FROM burn_check_session_attachment",
                [],
                |row| row.get::<_, i64>(0)
            )
            .unwrap(),
        1
    );
}

#[test]
fn inaccessible_directory_without_previous_definitions_has_a_report_row_and_recovers() {
    let fixture = Fixture::new();
    std::fs::remove_file(fixture.global.join("failed-retry-loop.yml")).unwrap();
    std::fs::remove_dir(&fixture.global).unwrap();
    std::fs::write(&fixture.global, "not a folder").unwrap();
    let mut host = fixture.host();
    let state = InstalledChecks::default();
    let reported = failed_directory_inventory(&mut host, &state);
    assert!(host.definitions.is_empty());
    assert!(runtime_definition_bindings(&fixture.store).is_empty());
    assert!(!antiburn_checks_store::runtime_snapshot_ready(&fixture.store.lock()).unwrap());
    let report = read_installed_checks(&fixture.store, &reported).unwrap();
    assert_eq!(report.len(), 1);
    let diagnostic = &report[0].diagnostics[0];
    assert_eq!(diagnostic.code, "discovery-directory-unavailable");
    assert!(diagnostic.source.is_none());
    assert_eq!(
        diagnostic.details[0].value,
        fixture.global.to_string_lossy()
    );
    assert!(reported[0].definition_sources.is_empty());
    assert_eq!(failed_directory_inventory(&mut host, &state), reported);
    std::fs::remove_file(&fixture.global).unwrap();
    std::fs::create_dir(&fixture.global).unwrap();
    let update = host.reconcile(&Admission::Ready);
    assert!(finish_inventory_update(
        &state,
        &host,
        update,
        diagnostics::RuntimeStage::Reconcile,
        &mut None,
        |_| {},
    ));
    assert!(antiburn_checks_store::runtime_snapshot_ready(&fixture.store.lock()).unwrap());
    assert!(state.metadata.read().unwrap().is_empty());
    assert!(
        read_installed_checks(&fixture.store, &host.definitions)
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn overlapping_global_and_disabled_project_folder_preserves_failure_and_recovers() {
    for saved_history in [false, true] {
        let fixture = Fixture::new();
        let shared = fixture.project.join(".antiburn/checks");
        let check_path = shared.join("failed-retry-loop.yml");
        std::fs::write(&check_path, CHECK).unwrap();
        let mut previous = InstalledCheckHost::new(
            Arc::clone(&fixture.store),
            Arc::clone(&fixture.evaluator),
            Some(shared.clone()),
        )
        .unwrap();
        if saved_history {
            previous.reconcile(&Admission::Ready).unwrap();
            fixture.publish("main", 3);
            previous.catch_up().unwrap();
            fixture.evaluator.answer("stuck");
            assert_eq!(
                previous
                    .evaluation_jobs(1)
                    .pop()
                    .unwrap()
                    .run()
                    .await
                    .unwrap()
                    .unwrap()
                    .outcome,
                RunOutcome::Accepted
            );
        }
        assert!(
            fixture
                .store
                .set_repository_enabled(&repository(&fixture.project).key, false)
                .unwrap()
        );
        assert_eq!(
            native_repositories(fixture.store.repositories().unwrap()).get(&fixture.project),
            Some(&false)
        );
        let scope = ActivationScope {
            environment: "native".into(),
            session_cwd: fixture.project.to_string_lossy().into_owned(),
            run: RunScope::Live,
        };
        assert!(live_projects(&fixture.store).unwrap().contains(&scope));
        if saved_history {
            previous.reconcile(&Admission::Ready).unwrap();
            assert_eq!(previous.definitions.len(), 1);
            assert!(matches!(
                previous.definitions[0].availability,
                InstalledCheckAvailability::Paused { .. }
            ));
        }
        drop(previous);
        let snapshot = || {
            [
                "SELECT json_array(check_id, activation_scope_key, generation, definition_revision, enabled, bootstrap_sequence, applied_sequence, checkpoint_json)
                 FROM burn_check_activation ORDER BY check_id, activation_scope_key",
                "SELECT json_array(assessment_id, candidate_id, outcome, evidence_valid, actions_json)
                 FROM burn_check_assessment_history ORDER BY assessment_id",
                "SELECT json_array(check_id, activation_scope_key, branch_key, generation, status, assessment_id, evidence_valid)
                 FROM burn_check_current_status ORDER BY check_id, activation_scope_key, branch_key",
            ].map(|sql| fixture.store.lock().prepare(sql).unwrap()
                .query_map([], |row| row.get::<_, String>(0)).unwrap()
                .collect::<rusqlite::Result<Vec<_>>>().unwrap())
        };
        let saved = snapshot();
        assert_eq!(saved[1].len(), usize::from(saved_history));
        let bindings = runtime_definition_bindings(&fixture.store);
        assert_eq!(bindings.len(), usize::from(saved_history));
        std::fs::remove_file(&check_path).unwrap();
        std::fs::remove_dir(&shared).unwrap();
        std::fs::write(&shared, "not a folder").unwrap();
        let mut host = InstalledCheckHost::new(
            Arc::clone(&fixture.store),
            Arc::clone(&fixture.evaluator),
            Some(shared.clone()),
        )
        .unwrap();
        let state = InstalledChecks::default();
        state.credentials_restored.store(true, Ordering::Release);
        let reported = failed_directory_inventory(&mut host, &state);
        assert!(host.definitions.is_empty());
        assert!(host.projects.is_empty());
        assert_eq!(host.watch_directories, vec![shared.clone()]);
        assert_eq!(runtime_definition_bindings(&fixture.store), bindings);
        assert_eq!(snapshot(), saved);
        assert_eq!(
            antiburn_checks_store::runtime_snapshot_ready(&fixture.store.lock()).unwrap(),
            saved_history
        );
        let report = read_installed_checks(&fixture.store, &reported).unwrap();
        assert_eq!(report.len(), 1);
        let folders = report[0]
            .diagnostics
            .iter()
            .filter(|diagnostic| diagnostic.code == "discovery-directory-unavailable")
            .collect::<Vec<_>>();
        assert_eq!(folders.len(), 1);
        assert_eq!(folders[0].details[0].value, shared.to_string_lossy());
        assert!(
            report[0]
                .diagnostics
                .iter()
                .any(|diagnostic| diagnostic.code == "storage-failed")
        );
        assert_eq!(failed_directory_inventory(&mut host, &state), reported);
        assert_eq!(runtime_definition_bindings(&fixture.store), bindings);
        assert_eq!(snapshot(), saved);

        std::fs::remove_file(&shared).unwrap();
        std::fs::create_dir(&shared).unwrap();
        std::fs::write(&check_path, CHECK).unwrap();
        let update = host.reconcile(&Admission::Ready);
        assert!(finish_inventory_update(
            &state,
            &host,
            update,
            diagnostics::RuntimeStage::Reconcile,
            &mut None,
            |_| {},
        ));
        assert!(host.inventory_ready);
        assert_eq!(host.definitions.len(), 1);
        assert!(matches!(
            host.definitions[0].availability,
            InstalledCheckAvailability::Paused { .. }
        ));
        assert_eq!(
            host.definitions[0].activation_scope_key,
            StoreCheckStore::activation_scope_key(&scope)
        );
        assert_eq!(
            host.definitions[0].source.scope,
            InstalledCheckScope::Global
        );
        assert!(host.projects.contains_key(&scope));
        assert_eq!(
            host.definitions[0].source.path.as_deref(),
            check_path.to_str()
        );
        assert_eq!(host.definitions[0].definition_sources.len(), 1);
        assert!(host.evaluation_jobs(1).is_empty());
        assert!(
            host.projects
                .values()
                .all(|project| project.active.is_empty())
        );
        update_delivery_readiness(&state, &host, true);
        assert!(!state.delivery_ready.load(Ordering::Acquire));
        assert_eq!(host.watch_directories, vec![shared.clone()]);
        assert!(antiburn_checks_store::runtime_snapshot_ready(&fixture.store.lock()).unwrap());
        assert_eq!(runtime_definition_bindings(&fixture.store).len(), 1);
        assert_eq!(
            fixture.evaluator.inputs.lock().unwrap().len(),
            usize::from(saved_history)
        );
        let metadata = state.metadata.read().unwrap().clone();
        assert_eq!(metadata, host.definitions);
        assert!(
            metadata
                .iter()
                .all(
                    |definition| !definition.diagnostics.iter().any(|diagnostic| matches!(
                        diagnostic.code.as_str(),
                        "discovery-directory-unavailable" | "storage-failed"
                    ))
                )
        );
        if saved_history {
            assert_eq!(runtime_definition_bindings(&fixture.store), bindings);
            assert_eq!(snapshot(), saved);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn source_read_failure_has_a_friendly_report_and_clears_when_the_source_is_fixed() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    fixture.publish("main", 3);
    let payload: String = fixture.store.lock().query_row(
        "SELECT payload_json FROM native_tool_result_publication WHERE outcome = 'update' ORDER BY publication_sequence LIMIT 1",
        [], |row| row.get(0),
    ).unwrap();
    fixture
        .store
        .lock()
        .execute_batch(
            "DROP TRIGGER native_tool_result_publication_no_update;
             UPDATE native_tool_result_publication SET payload_json = '{}'
             WHERE publication_sequence = (SELECT MIN(publication_sequence) FROM native_tool_result_publication WHERE outcome = 'update')",
        )
        .unwrap();
    host.catch_up().unwrap();
    let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
    assert_eq!(report[0].diagnostics[0].code, "source-read-failed");
    assert!(!report[0].diagnostics[0].message.contains("missing field"));
    host.reconcile(&Admission::Ready).unwrap();
    assert_eq!(
        host.definitions[0].diagnostics[0].code,
        "source-read-failed"
    );
    assert_eq!(host.catch_up().unwrap(), (false, false));
    tokio::time::advance(WORKER_POLL_INTERVAL).await;
    host.catch_up().unwrap();
    fixture
        .store
        .lock()
        .execute(
            "UPDATE native_tool_result_publication SET payload_json = ?1
             WHERE publication_sequence = (SELECT MIN(publication_sequence) FROM native_tool_result_publication WHERE outcome = 'update')",
            [payload],
        )
        .unwrap();
    tokio::time::advance(WORKER_POLL_INTERVAL).await;
    assert_eq!(host.catch_up().unwrap(), (false, false));
    assert_eq!(
        host.definitions[0].diagnostics[0].code,
        "source-read-failed"
    );
    tokio::time::advance(WORKER_POLL_INTERVAL).await;
    host.catch_up().unwrap();
    assert!(
        read_installed_checks(&fixture.store, &host.definitions).unwrap()[0]
            .diagnostics
            .is_empty()
    );
}

#[test]
fn provider_admission_errors_are_typed_and_clear_when_configured() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    for (admission, code) in [
        (Admission::ProviderNotConfigured, "provider-not-configured"),
        (Admission::AuthenticationRejected, "provider-authentication"),
        (
            Admission::Unsupported("The selected connection is unavailable".into()),
            "provider-unavailable",
        ),
    ] {
        host.reconcile(&admission).unwrap();
        let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
        assert_eq!(report[0].diagnostics[0].code, code);
        assert_eq!(report[0].checking_count, 0);
    }
    host.reconcile(&Admission::Ready).unwrap();
    assert!(
        read_installed_checks(&fixture.store, &host.definitions).unwrap()[0]
            .diagnostics
            .is_empty()
    );
}

#[tokio::test]
async fn capability_pauses_preserve_definition_generation_windows_and_accepted_status() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.capabilities = Some(ModelCapabilities::jev_default());
    host.reconcile(&Admission::Ready).unwrap();
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    fixture.evaluator.answer("stuck");
    assert_eq!(
        host.evaluation_jobs(1)
            .pop()
            .unwrap()
            .run()
            .await
            .unwrap()
            .unwrap()
            .outcome,
        RunOutcome::Accepted
    );
    let scope = host.projects.keys().next().unwrap().clone();
    let active = host.projects[&scope].active[0].clone();
    let source = host.projects[&scope]
        .store
        .load_source_progress(&active)
        .unwrap();
    let accepted = status_writes(&fixture.store, &host.definitions[0]);
    assert_eq!(accepted.len(), 1);
    assert_eq!(
        read_installed_checks(&fixture.store, &host.definitions).unwrap()[0].finding,
        1
    );
    for unavailable in ["choice", "probabilities", "criteria", "authentication"] {
        let mut capabilities = ModelCapabilities::jev_default();
        match unavailable {
            "choice" => capabilities.output.choice = None,
            "probabilities" => capabilities.output.choice.as_mut().unwrap().probabilities = false,
            "criteria" => {
                capabilities
                    .output
                    .choice
                    .as_mut()
                    .unwrap()
                    .maximum_criteria = 2
            }
            _ => {}
        }
        host.capabilities = Some(capabilities);
        host.reconcile(&if unavailable == "authentication" {
            Admission::AuthenticationRejected
        } else {
            Admission::Ready
        })
        .unwrap();
        if unavailable == "authentication" {
            assert!(host.evaluation_jobs(1).is_empty());
        }
        assert_ne!(
            host.definitions[0].availability,
            InstalledCheckAvailability::Available,
            "{unavailable}"
        );
        assert_eq!(host.projects[&scope].active[0].id, active.id);
        assert_eq!(
            status_writes(&fixture.store, &host.definitions[0]),
            accepted
        );
        assert_eq!(
            host.projects[&scope]
                .store
                .load_source_progress(&active)
                .unwrap(),
            source
        );
        let report = read_installed_checks(&fixture.store, &host.definitions).unwrap();
        assert_eq!(report[0].finding, 1, "{unavailable}");
        assert_eq!(report[0].checking_count, 0);
        assert!(!matches!(
            report[0].availability,
            InstalledCheckAvailability::Invalid { .. }
        ));
        host.capabilities = Some(ModelCapabilities::jev_default());
        host.reconcile(&Admission::Ready).unwrap();
        assert_eq!(host.projects[&scope].active[0].id, active.id);
        assert_eq!(
            status_writes(&fixture.store, &host.definitions[0]),
            accepted
        );
        assert!(!host.evaluation_jobs(1).is_empty());
        assert_eq!(
            read_installed_checks(&fixture.store, &host.definitions).unwrap()[0].finding,
            1
        );
    }
}

#[test]
fn choice_admission_checks_confidence_and_label_only_requirements_without_changing_policy() {
    use antiburn_checks::decision::{QuestionKind, QuestionRequirements};
    let mut capabilities = ModelCapabilities::jev_default();
    let mut requirements = QuestionRequirements {
        decision: "review".into(),
        question: "verdict".into(),
        kind: QuestionKind::Choice,
        criteria_count: 2,
        probabilities: false,
        confidence: false,
    };
    capabilities.output.choice.as_mut().unwrap().probabilities = false;
    capabilities.output.choice.as_mut().unwrap().confidence = false;
    assert!(question_admission(std::slice::from_ref(&requirements), &capabilities).is_ok());
    requirements.probabilities = true;
    assert!(
        question_admission(std::slice::from_ref(&requirements), &capabilities)
            .unwrap_err()
            .contains("probabilities")
    );
    requirements.probabilities = false;
    requirements.confidence = true;
    assert!(
        question_admission(std::slice::from_ref(&requirements), &capabilities)
            .unwrap_err()
            .contains("confidence")
    );
    requirements.confidence = false;
    capabilities.criteria_per_question.value = Some(1);
    assert!(
        question_admission(std::slice::from_ref(&requirements), &capabilities)
            .unwrap_err()
            .contains("supports 1 to 1")
    );
}

#[test]
fn all_typed_question_requirements_include_whole_and_dynamic_detail_reads() {
    let source = "name: Typed admission\non:\n  tool_result:\ndecisions:\n  review:\n    input: {activity: '${{ message.tool.result }}'}\n    output:\n      verdict:\n        type: choice\n        question: Is this clear?\n        criteria: {clear: Clear., concern: Concern.}\n      severity:\n        type: score\n        question: How severe is this?\n        criteria: [low, high]\n      applies:\n        type: noul\n        question: Does this apply?\nactions:\n  - type: status\n    if: EXPRESSION\n    input: {result: failure}\n";
    for expression in [
        "contains(toJSON(decisions.review.details), 'confidence')",
        "contains(toJSON((decisions.*.details)[message.tool.arguments.index]), 'confidence')",
    ] {
        let compiled =
            antiburn_checks::compiler::compile(&source.replace("EXPRESSION", expression)).unwrap();
        let requirements = compiled.question_requirements();
        assert_eq!(requirements.len(), 3);
        assert!(
            requirements
                .iter()
                .filter(|requirement| requirement.criteria_count > 0)
                .all(|requirement| requirement.probabilities && requirement.confidence)
        );
        for field in [
            "score",
            "score-confidence",
            "choice-probabilities",
            "noul",
            "questions",
        ] {
            let mut caps = ModelCapabilities::jev_default();
            match field {
                "score" => caps.output.score = None,
                "score-confidence" => caps.output.score.as_mut().unwrap().confidence = false,
                "choice-probabilities" => {
                    caps.output.choice.as_mut().unwrap().probabilities = false
                }
                "noul" => caps.output.noul = false,
                "questions" => caps.questions_per_request.value = Some(2),
                _ => unreachable!(),
            }
            assert!(
                question_admission(&requirements, &caps).is_err(),
                "{field} {expression}"
            );
        }
    }
}

#[test]
fn provider_discovery_requires_due_work_in_a_current_attached_source() {
    let fixture = Fixture::new();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    let scope = host.projects.keys().next().unwrap().clone();
    let active = host.projects[&scope].active[0].clone();
    let store = Arc::clone(&host.projects[&scope].store);
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    assert!(!store.has_due_candidate(&active, now).unwrap());
    fixture.publish("main", 3);
    host.catch_up().unwrap();
    assert!(store.has_due_candidate(&active, now).unwrap());
    fixture
        .store
        .lock()
        .execute("UPDATE session SET cwd = '/workspace/other'", [])
        .unwrap();
    assert!(!store.has_due_candidate(&active, now).unwrap());
    fixture
        .store
        .lock()
        .execute("UPDATE session SET cwd = ?1", [&scope.session_cwd])
        .unwrap();
    assert!(store.has_due_candidate(&active, now).unwrap());
    fixture
        .store
        .cancel_unfinished_burn_check_assessments_for_connection_change()
        .unwrap();
    assert!(!store.has_due_candidate(&active, now).unwrap());
}

#[cfg(target_os = "macos")]
#[test]
fn protected_repository_without_grant_is_not_read_or_watched() {
    let fixture = Fixture::new();
    let root = antiburn_local::paths::home_dir()
        .unwrap()
        .join("Documents/antiburn-check-no-access");
    fixture
        .store
        .replace_repositories(&[repository(&root)])
        .unwrap();
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET cwd = ?1",
            [root.to_string_lossy().as_ref()],
        )
        .unwrap();
    let mut host = fixture.host();
    let state = InstalledChecks::default();
    let reported = failed_directory_inventory(&mut host, &state);
    assert_eq!(host.watch_directories, vec![fixture.global.clone()]);
    assert!(host.evaluation_jobs(1).is_empty());
    assert!(host.definitions.is_empty());
    assert!(runtime_definition_bindings(&fixture.store).is_empty());
    let report = read_installed_checks(&fixture.store, &reported).unwrap();
    let diagnostic = report[0]
        .diagnostics
        .iter()
        .find(|diagnostic| diagnostic.code == "discovery-directory-unavailable")
        .unwrap();
    assert!(diagnostic.message.contains("grant access"));
    assert_eq!(
        diagnostic.details[0].value,
        root.join(".antiburn/checks").to_string_lossy()
    );
}

#[test]
fn watcher_checks_actual_ancestors_before_probing_and_never_probes_denied_targets() {
    use std::cell::RefCell;

    let root = std::env::temp_dir().join("synthetic-watch-root");
    let allowed = root.join("allowed/.antiburn/checks");
    let denied = root.join("denied/.antiburn/checks");
    let blocked_ancestor = root.join("allowed");
    let probed = RefCell::new(Vec::new());
    let planned = watch::watch_paths(
        &[allowed.clone(), denied.clone()],
        |path| path != denied && path != blocked_ancestor,
        |path| {
            probed.borrow_mut().push(path.to_path_buf());
            false
        },
    );
    assert!(planned.is_empty());
    assert_eq!(
        *probed.borrow(),
        [allowed.clone(), allowed.parent().unwrap().to_owned()]
    );
}

#[test]
fn a_queued_inventory_cannot_publish_after_folder_access_changes() {
    let fixture = Fixture::new();
    let state = InstalledChecks::default();
    let mut host = fixture.host();
    host.reconcile(&Admission::Ready).unwrap();
    let generation = host.inventory_generation.unwrap();
    fixture.store.grant_dir("Documents").unwrap();
    assert!(
        !fixture
            .store
            .repository_policy_is_current(generation)
            .unwrap()
    );
    assert!(
        publish_inventory(
            &state,
            &fixture.store,
            &host.definitions,
            Some(generation),
            |_| { panic!("stale inventory was published") }
        )
        .is_err()
    );
    assert!(state.metadata.read().unwrap().is_empty());
}
