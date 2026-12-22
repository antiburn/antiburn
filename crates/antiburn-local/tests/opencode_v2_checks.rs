use antiburn_local::analysis::*;
use antiburn_local::insights::{
    BadgeId, BadgeStatus, CoverageCounts, DetectorId, EfficiencyReportAccumulator,
    NotAssessedReason, ReportCatalogs, ReportContext, ReportWindow, session_badges,
};
use antiburn_local::remediation::{FindingAssessment, assess_detector, remediation_prompt};
use rusqlite::{Connection, params};
use serde_json::{Value, json};

struct Fixture {
    _directory: tempfile::TempDir,
    connection: Connection,
    input: SessionInput,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("native.db");
        let connection = Connection::open(&path).unwrap();
        connection.execute_batch("CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, title TEXT, time_created INTEGER, time_updated INTEGER);
            CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, data TEXT, time_created INTEGER, time_updated INTEGER);
            CREATE UNIQUE INDEX native_order ON session_message(session_id, seq);
            INSERT INTO session_v2 VALUES ('root', NULL, '/synthetic', '', 0, 0);").unwrap();
        Self {
            _directory: directory,
            connection,
            input: SessionInput {
                agent: "opencode".into(),
                session_id: "root".into(),
                source: RawSource::Sqlite(path),
                source_format: SourceFormat::OpenCodeSqliteV2,
                fork_parent_session_id: None,
            },
        }
    }
    fn child(&self, id: &str, parent: &str) {
        self.connection
            .execute(
                "INSERT INTO session_v2 VALUES (?1, ?2, '/synthetic', '', 0, 0)",
                params![id, parent],
            )
            .unwrap();
    }
    fn message(&self, session: &str, id: &str, kind: &str, seq: i64, data: Value) {
        self.connection
            .execute(
                "INSERT INTO session_message VALUES (?1, ?2, ?3, ?4, ?5, 0, 0)",
                params![id, session, kind, seq, data.to_string()],
            )
            .unwrap();
    }
    fn evidence(&self) -> SessionEvidence {
        self.analyze().evidence().unwrap()
    }
    fn analyze(&self) -> CompositeSink {
        let reader = reader_for_input(&self.input);
        let metrics = SessionMetricsAccumulator::new("opencode", "root");
        let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
            agent: "opencode".into(),
            session_id: "root".into(),
            kind: SourceKind::from(&self.input.source),
            capabilities: reader.capabilities(&self.input),
        });
        let store = MemoryTurnRowStore::new("opencode", "root");
        let rows = TurnRowSink::new(store, "root", None);
        let mut sink = CompositeSink::with_turn_rows(metrics, evidence, rows);
        let outcome = reader.visit(&self.input, &mut sink).unwrap();
        sink.observe_source_outcome(outcome);
        assert!(!sink.turn_row_write_failed());
        sink
    }
}

fn assistant(model: &str, timestamp: i64, input: u64, cached: u64) -> Value {
    json!({"time":{"created":timestamp},"agent":"build","model":{"id":model,"providerID":"openai"},"tokens":{"input":input,"output":1,"reasoning":0,"cache":{"read":cached,"write":0}},"cost":0.0,"content":[]})
}

fn has_finding(detector: DetectorId, evidence: &SessionEvidence) -> bool {
    matches!(
        assess_detector(detector, evidence, &ReportCatalogs::default()),
        FindingAssessment::Findings(_)
    )
}

fn assert_report_estimate(detector: DetectorId, evidence: &SessionEvidence) {
    let FindingAssessment::Findings(findings) =
        assess_detector(detector, evidence, &ReportCatalogs::default())
    else {
        panic!("native evidence must reach the production finding gate for {detector:?}");
    };
    for finding in findings {
        assert_eq!(finding.source_format, SourceFormat::OpenCodeSqliteV2);
        let prompt = remediation_prompt(&finding).unwrap();
        assert!(prompt.as_str().contains("Native V2"));
        assert!(!prompt.as_str().contains("not CoreV2 session_message"));
        assert_eq!(prompt, remediation_prompt(&finding).unwrap());
    }
    let report = report_for(evidence);
    let estimate = report.detector_estimated_token_burn_basis_points[detector.index()]
        .expect("a reachable native finding has a bounded report estimate");
    assert!((1..=10_000).contains(&estimate));
}

fn report_for(evidence: &SessionEvidence) -> antiburn_local::insights::EfficiencyReport {
    let mut accumulator = EfficiencyReportAccumulator::with_catalogs(ReportCatalogs::default());
    accumulator.observe_session(evidence.clone());
    accumulator.finish(ReportContext {
        environment_key: "native".into(),
        window: ReportWindow {
            start_epoch: 0,
            end_epoch: 2_000_000_010,
        },
        computed_at_epoch: 2_000_000_010,
        parser_revision: PARSER_REVISION,
        analyzer_revision: ANALYZER_REVISION,
        evidence_schema_revision: EVIDENCE_SCHEMA_REVISION,
        coverage: CoverageCounts {
            ready: 1,
            discovered: 1,
            ..Default::default()
        },
    })
}

#[test]
fn complete_native_request_supports_clean_results() {
    let fixture = Fixture::new();
    let mut request = assistant("gpt-5.6-sol", 2_000_000_000_000, 100, 0);
    request["native"] = json!({"serviceTier":"default"});
    request["model"]["variant"] = json!("fast");
    fixture.message("root", "a", "assistant", 0, request);
    let sink = fixture.analyze();
    assert_eq!(
        sink.metrics().unwrap().pricing_breakdown["gpt-5.6-sol"].input_tokens,
        100
    );
    let evidence = sink.evidence().unwrap();
    let badges = session_badges(&evidence, &ReportCatalogs::default());
    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    for badge in badges {
        let expected = if badge.id == BadgeId::ModelOverthinking {
            BadgeStatus::NotAssessed(NotAssessedReason::CapabilityMissing)
        } else {
            BadgeStatus::Clean
        };
        assert_eq!(badge.status, expected, "{:?}", badge.id);
    }
}

#[test]
fn extra_aggregate_usage_keeps_the_same_retained_request_assessments() {
    let fixture = Fixture::new();
    let mut request = assistant("gpt-6.3-astra", 2_000_000_000_000, 100, 0);
    request["native"] = json!({"serviceTier":"default"});
    request["model"]["variant"] = json!("max");
    fixture.message("root", "a", "assistant", 0, request);
    fixture
        .connection
        .execute_batch(
            "
        ALTER TABLE session_v2 ADD COLUMN cost REAL DEFAULT 0;
        ALTER TABLE session_v2 ADD COLUMN tokens_input INTEGER DEFAULT 100;
        ALTER TABLE session_v2 ADD COLUMN tokens_output INTEGER DEFAULT 1;
        ALTER TABLE session_v2 ADD COLUMN tokens_reasoning INTEGER DEFAULT 0;
        ALTER TABLE session_v2 ADD COLUMN tokens_cache_read INTEGER DEFAULT 0;
        ALTER TABLE session_v2 ADD COLUMN tokens_cache_write INTEGER DEFAULT 0;
    ",
        )
        .unwrap();
    let catalogs = ReportCatalogs::default();
    let before = session_badges(&fixture.evidence(), &catalogs);
    fixture
        .connection
        .execute_batch("UPDATE session_v2 SET title='Title', tokens_input=716, tokens_output=10")
        .unwrap();
    let evidence: SessionEvidence =
        serde_json::from_slice(&serde_json::to_vec(&fixture.evidence()).unwrap()).unwrap();
    assert_eq!(
        evidence.coverage,
        EvidenceCoverage::Partial(CoverageReason::UnallocatedUsage)
    );
    assert_eq!(evidence.diagnostics.records_unusable, 0);
    assert_eq!(before, session_badges(&evidence, &catalogs));
    let report = report_for(&evidence);
    for badge in before {
        let detector = badge.id.detector();
        if badge.id == BadgeId::ModelOverthinking {
            assert_eq!(
                badge.status,
                BadgeStatus::NotAssessed(NotAssessedReason::CapabilityMissing)
            );
            assert!(!has_finding(detector, &evidence));
        } else {
            assert_eq!(badge.status, BadgeStatus::Clean, "{detector:?}");
            assert_eq!(
                report.detector_statuses[detector.index()],
                antiburn_local::insights::DetectorStatus::Clean
            );
            assert!(matches!(
                assess_detector(detector, &evidence, &catalogs),
                FindingAssessment::Clean
            ));
        }
    }
    fixture
        .connection
        .execute_batch("UPDATE session_v2 SET tokens_cache_read=2")
        .unwrap();
    assert!(
        session_badges(&fixture.evidence(), &catalogs)
            .iter()
            .all(|badge| badge.status != BadgeStatus::Clean)
    );
}

#[test]
fn a_compaction_cannot_replace_a_missing_request_or_raise_its_depth() {
    for missing in [true, false] {
        let fixture = Fixture::new();
        let mut request = assistant("gpt-6.3-astra", 1000, 100, 0);
        if missing {
            request.as_object_mut().unwrap().remove("tokens");
        }
        fixture.message("root", "a", "assistant", 0, request);
        let mut compact = assistant("gpt-6.3-astra", 2000, 1_000_000, 0);
        compact["status"] = json!("completed");
        compact["reason"] = json!("auto");
        fixture.message("root", "c", "compaction", 1, compact);
        let sink = fixture.analyze();
        assert_eq!(
            sink.metrics().unwrap().peak_context_tokens,
            if missing { 0 } else { 100 }
        );
        let evidence = sink.evidence().unwrap();
        let badges = session_badges(&evidence, &ReportCatalogs::default());
        let depth = badges
            .iter()
            .find(|badge| badge.id == BadgeId::SessionOverdepth)
            .unwrap();
        assert_eq!(
            depth.status,
            if missing {
                BadgeStatus::NotAssessed(NotAssessedReason::IncompleteEvidence)
            } else {
                BadgeStatus::Clean
            }
        );
    }
}

#[test]
fn unreviewed_routes_and_model_aliases_cannot_clear_lifecycle_or_speed() {
    for (provider, model) in [
        ("proxy", "gpt-6.3-astra"),
        ("openai", "reseller/gpt-6.3-astra"),
        ("openai", "gpt-6.3-astra-beta"),
    ] {
        let fixture = Fixture::new();
        let mut request = assistant(model, 1000, 100, 0);
        request["model"]["providerID"] = json!(provider);
        request["native"] = json!({"serviceTier":"default"});
        fixture.message("root", "a", "assistant", 0, request);
        for badge in session_badges(&fixture.evidence(), &ReportCatalogs::default()) {
            if matches!(badge.id, BadgeId::FastModeOveruse | BadgeId::ObsoleteModel) {
                assert!(
                    matches!(badge.status, BadgeStatus::NotAssessed(_)),
                    "{badge:?}"
                );
            }
        }
    }
}

#[test]
fn pricing_hints_cannot_prove_a_served_tier() {
    for hint in [
        json!({"variant":"fast"}),
        json!({"variant":"default"}),
        json!({"speed":"fast"}),
        json!({"serviceTier":"default"}),
        json!({"service_tier":"priority"}),
        json!({"response":{"serviceTier":"priority"}}),
        json!({"usage":{"speed":"fast"}}),
        json!({"providerMetadata":{"openai":{"serviceTier":"priority"}}}),
    ] {
        let fixture = Fixture::new();
        let mut request = assistant("gpt-6-astra", 2_000_000_000_000, 100, 0);
        request
            .as_object_mut()
            .unwrap()
            .extend(hint.as_object().unwrap().clone());
        fixture.message("root", "a", "assistant", 0, request);
        let evidence = fixture.evidence();
        let badge = session_badges(&evidence, &ReportCatalogs::default())
            .into_iter()
            .find(|badge| badge.id == BadgeId::FastModeOveruse)
            .unwrap();
        assert!(
            matches!(badge.status, BadgeStatus::NotAssessed(_)),
            "{hint}"
        );
    }

    let mut request = assistant("gpt-6-astra", 2_000_000_000_005, 100, 0);
    request["model"]["variant"] = json!("fast");
    request["native"] = json!({"serviceTier":"unknown"});
    let child = child_evidence(true, request.clone());
    assert!(!has_finding(DetectorId::OveruseOfFastMode, &child));
    let fixture = Fixture::new();
    fixture.message("root", "a", "assistant", 0, request);
    let sink = fixture.analyze();
    assert_eq!(
        sink.metrics().unwrap().pricing_breakdown["gpt-6-astra-fast"].input_tokens,
        100
    );
}

#[test]
fn step_speed_requires_a_matching_session_assistant_and_provider() {
    for (aggregate, session, id, provider, tier, expected) in [
        ("root", "root", "a", "openai", "default", Some("standard")),
        ("root", "root", "a", "openai", "priority", Some("fast")),
        ("root", "root", "a", "openai", "unknown", None),
        ("other", "root", "a", "openai", "priority", None),
        ("root", "other", "a", "openai", "priority", None),
        ("root", "root", "b", "openai", "priority", None),
        ("root", "root", "a", "other", "fast", None),
    ] {
        let fixture = Fixture::new();
        let mut request = assistant("gpt-6-astra", 2_000_000_000_000, 100, 0);
        request["model"]["variant"] = json!("fast");
        fixture.message("root", "a", "assistant", 0, request);
        fixture
            .connection
            .execute_batch(
                "CREATE TABLE event (aggregate_id TEXT, seq INTEGER, type TEXT, data TEXT);
                 CREATE UNIQUE INDEX event_aggregate_seq_idx ON event(aggregate_id, seq);",
            )
            .unwrap();
        let step = json!({"sessionID":session,"assistantMessageID":id,"native":{(provider):{"serviceTier":tier}}});
        fixture
            .connection
            .execute(
                "INSERT INTO event VALUES (?1, 1, 'session.step.ended.1', ?2)",
                params![aggregate, step.to_string()],
            )
            .unwrap();
        let EvidenceValue::Complete(models) = fixture.evidence().models else {
            panic!("expected complete models")
        };
        assert_eq!(
            models.speed_signal.present_turns,
            u64::from(expected.is_some())
        );
        assert_eq!(
            models.fast_modes.keys().next().map(String::as_str),
            expected
        );
    }
}

#[test]
fn a_user_message_alone_cannot_prove_a_clean_request() {
    let fixture = Fixture::new();
    fixture.message(
        "root",
        "u",
        "user",
        0,
        json!({"time":{"created":2_000_000_000_000_i64},"text":"Continue."}),
    );
    let evidence = fixture.evidence();
    assert!(
        session_badges(&evidence, &ReportCatalogs::default())
            .iter()
            .all(|badge| matches!(badge.status, BadgeStatus::NotAssessed(_)))
    );
}

#[test]
fn missing_usage_cannot_prove_depth_or_cache_clean() {
    let fixture = Fixture::new();
    let mut request = assistant("gpt-5.6-sol", 2_000_000_000_000, 100, 0);
    request.as_object_mut().unwrap().remove("tokens");
    fixture.message("root", "a", "assistant", 0, request);
    let evidence = fixture.evidence();
    for badge in session_badges(&evidence, &ReportCatalogs::default()) {
        if matches!(
            badge.id,
            BadgeId::SessionOverdepth | BadgeId::ExcessCacheRehydration | BadgeId::FastModeOveruse
        ) {
            assert!(
                matches!(badge.status, BadgeStatus::NotAssessed(_)),
                "{badge:?}"
            );
        }
    }
}

#[test]
fn native_depth_and_old_model_findings_require_observed_request_facts() {
    let fixture = Fixture::new();
    let now = 2_000_000_000_000_i64;
    fixture.message(
        "root",
        "a",
        "assistant",
        0,
        assistant(
            "gpt-5.5",
            now,
            ReportCatalogs::default().depth_cap_tokens + 1,
            0,
        ),
    );
    let evidence = fixture.evidence();
    assert!(
        has_finding(DetectorId::SessionsOverDepth, &evidence),
        "{evidence:#?}"
    );
    assert!(has_finding(DetectorId::OldModelUsage, &evidence));
    for detector in [DetectorId::SessionsOverDepth, DetectorId::OldModelUsage] {
        assert_report_estimate(detector, &evidence);
    }
    let unsafe_fixture = Fixture::new();
    let mut missing = assistant("gpt-5.5", now, 250_000, 0);
    missing.as_object_mut().unwrap().remove("tokens");
    missing.as_object_mut().unwrap().remove("model");
    unsafe_fixture.message("root", "missing", "assistant", 0, missing);
    let missing = unsafe_fixture.evidence();
    assert!(
        session_badges(&missing, &ReportCatalogs::default())
            .iter()
            .all(|badge| badge.status != BadgeStatus::Clean)
    );
    assert!(!has_finding(DetectorId::SessionsOverDepth, &missing));
    assert!(!has_finding(DetectorId::OldModelUsage, &missing));
    for detector in [DetectorId::ModelOverthinking, DetectorId::OveruseOfFastMode] {
        assert!(matches!(
            assess_detector(detector, &evidence, &ReportCatalogs::default()),
            FindingAssessment::NotApplicable | FindingAssessment::Unavailable(_)
        ));
    }
}

fn launch(call: &str, child: &str) -> Value {
    json!({"type":"tool","id":call,"name":"subagent",
        "time":{"created":2_000_000_000_000_i64,"ran":2_000_000_000_001_i64,"completed":2_000_000_000_010_i64},
        "state":{"status":"completed","input":{"agent":"review","description":"Review changes","prompt":"Review the test change."},
        "metadata":{"sessionID":child,"status":"completed"},"content":[{"type":"text","text":"Reviewed."}]}})
}

fn child_evidence(bound: bool, child: Value) -> SessionEvidence {
    let fixture = Fixture::new();
    fixture.child("child", "root");
    let mut parent = assistant("gpt-5.6-sol", 2_000_000_000_000, 100, 0);
    parent["content"] = json!([launch("delegate", if bound { "child" } else { "other" })]);
    fixture.message("root", "parent", "assistant", 0, parent);
    fixture.message("child", "worker", "assistant", 0, child);
    fixture.evidence()
}

#[test]
fn unresolved_launch_blocks_clean_but_preserves_proven_findings_and_depth() {
    let detector = DetectorId::OverpoweredSubagents;
    for (model, follow_up) in [
        ("gpt-5.6-terra", false),
        ("gpt-5.6-terra", true),
        ("gpt-5.6-sol", false),
    ] {
        let fixture = Fixture::new();
        fixture.child("child", "root");
        let mut parent = assistant("gpt-5.6-sol", 2_000_000_000_000, 100, 0);
        let mut second = launch("second", "missing");
        if follow_up {
            second["state"]["input"]["sessionID"] = json!("child");
            second["state"]["metadata"]["sessionID"] = json!("child");
        }
        parent["content"] = json!([launch("first", "child"), second]);
        fixture.message("root", "parent", "assistant", 0, parent);
        fixture.message(
            "child",
            "worker",
            "assistant",
            0,
            assistant(model, 2_000_000_000_005, 100, 0),
        );
        let evidence: SessionEvidence =
            serde_json::from_slice(&serde_json::to_vec(&fixture.evidence()).unwrap()).unwrap();
        let catalogs = ReportCatalogs::default();
        let badges = session_badges(&evidence, &catalogs);
        let status = |id| badges.iter().find(|b| b.id == id).unwrap().status;
        assert_eq!(status(BadgeId::SessionOverdepth), BadgeStatus::Clean);
        if follow_up {
            assert_eq!(status(BadgeId::OverpoweredSubagents), BadgeStatus::Clean);
        } else if model == "gpt-5.6-sol" {
            assert_report_estimate(detector, &evidence);
        } else {
            assert_eq!(
                status(BadgeId::OverpoweredSubagents),
                BadgeStatus::NotAssessed(NotAssessedReason::IncompleteEvidence)
            );
            assert!(matches!(
                assess_detector(detector, &evidence, &catalogs),
                FindingAssessment::Unavailable(_)
            ));
            assert!(matches!(
                report_for(&evidence).detector_statuses[detector.index()],
                antiburn_local::insights::DetectorStatus::NotAssessed(_)
            ));
        }
    }
}

#[test]
fn failed_launch_with_child_metadata_blocks_clean_without_counting_a_spawn() {
    let fixture = Fixture::new();
    fixture.child("worker", "root");
    fixture.child("aborted", "root");
    let mut parent = assistant("gpt-5.6-sol", 2_000_000_000_000, 100, 0);
    let mut failed = launch("failed", "aborted");
    failed["state"]["status"] = json!("error");
    failed["state"]["error"] = json!({"type":"Tool.Error","message":"Aborted"});
    failed["state"].as_object_mut().unwrap().remove("content");
    parent["content"] = json!([launch("first", "worker"), failed]);
    fixture.message("root", "parent", "assistant", 0, parent);
    fixture.message(
        "worker",
        "step",
        "assistant",
        0,
        assistant("gpt-5.6-luna", 2_000_000_000_005, 100, 0),
    );
    fixture.message(
        "aborted",
        "partial-step",
        "assistant",
        0,
        assistant("gpt-5.6-sol", 2_000_000_000_006, 100, 0),
    );
    let evidence = fixture.evidence();
    assert!(
        matches!(&evidence.subagents, EvidenceValue::Partial { observed, reason: CoverageReason::AttributionIncomplete } if observed.spawn_count == 1)
    );
    assert!(matches!(
        assess_detector(
            DetectorId::OverpoweredSubagents,
            &evidence,
            &ReportCatalogs::default()
        ),
        FindingAssessment::Unavailable(_)
    ));
}

#[test]
fn one_worker_using_two_providers_cannot_prove_a_premium_pair() {
    for providers in [["openai", "proxy"], ["proxy", "openai"]] {
        let fixture = Fixture::new();
        fixture.child("child", "root");
        let mut parent = assistant("gpt-6.3-astra", 2_000_000_000_000, 100, 0);
        parent["content"] = json!([launch("first", "child")]);
        fixture.message("root", "parent", "assistant", 0, parent);
        for (seq, provider) in [0, 1].into_iter().zip(providers) {
            let mut step = assistant("gpt-5.6-sol", 2_000_000_000_005 + seq, 100, 0);
            step["model"]["providerID"] = json!(provider);
            fixture.message("child", provider, "assistant", seq, step);
        }
        assert!(matches!(
            assess_detector(
                DetectorId::OverpoweredSubagents,
                &fixture.evidence(),
                &ReportCatalogs::default()
            ),
            FindingAssessment::Unavailable(_)
        ));
    }
}

#[test]
fn report_catalog_alone_decides_whether_a_direct_model_is_reviewed() {
    let model = "gpt-5.6-test";
    let evidence = child_evidence(true, assistant(model, 2_000_000_000_005, 100, 0));
    let detector = DetectorId::OverpoweredSubagents;
    assert!(!has_finding(detector, &evidence));
    let EvidenceValue::Complete(subagents) = &evidence.subagents else {
        panic!("a missing catalog entry must preserve the observed pair");
    };
    assert_eq!(
        subagents.children[0].parent_model.as_deref(),
        Some("gpt-5.6-sol")
    );
    let mut catalogs = ReportCatalogs::default();
    let entry = catalogs
        .model_replacements
        .entries
        .values()
        .next()
        .unwrap()
        .clone();
    catalogs
        .model_replacements
        .entries
        .insert(model.into(), entry);
    assert!(matches!(
        assess_detector(detector, &evidence, &catalogs),
        FindingAssessment::Findings(_)
    ));
}

#[test]
fn launch_routes_are_bound_to_the_request_even_with_a_matching_proxy_model() {
    for (launcher, unrelated, peer_model) in [
        ("openai", "proxy", "gpt-6.3-astra"),
        ("openai", "proxy", "gpt-5.6-sol"),
        ("proxy", "openai", "gpt-6.3-astra"),
    ] {
        let fixture = Fixture::new();
        fixture.child("child", "root");
        fixture.child("peer", "root");
        let mut root = assistant("gpt-6.3-astra", 2_000_000_000_000, 100, 0);
        root["model"]["providerID"] = json!(launcher);
        root["content"] = json!([launch("first", "child"), launch("second", "peer")]);
        fixture.message("root", "parent", "assistant", 0, root);
        let mut other = assistant("gpt-6.3-astra", 2_000_000_000_011, 100, 0);
        other["model"]["providerID"] = json!(unrelated);
        fixture.message("root", "unrelated", "assistant", 1, other);
        fixture.message(
            "child",
            "worker",
            "assistant",
            0,
            assistant("gpt-5.6-sol", 2_000_000_000_005, 100, 0),
        );
        let mut peer = assistant(peer_model, 2_000_000_000_006, 100, 0);
        peer["model"]["providerID"] = json!(unrelated);
        fixture.message("peer", "other", "assistant", 0, peer);
        let evidence = fixture.evidence();
        let assessment = assess_detector(
            DetectorId::OverpoweredSubagents,
            &evidence,
            &ReportCatalogs::default(),
        );
        if launcher == "openai" {
            assert!(
                matches!(assessment, FindingAssessment::Findings(findings) if findings.len() == 1)
            );
        } else {
            assert!(matches!(assessment, FindingAssessment::Unavailable(_)));
        }
    }
}

#[test]
fn a_dropped_proxy_route_cannot_borrow_another_workers_model() {
    let fixture = Fixture::new();
    fixture.child("child", "root");
    fixture.child("peer", "root");
    let mut root = assistant("gpt-6.3-astra", 2_000_000_000_000, 100, 0);
    root["content"] = json!([launch("first", "peer")]);
    fixture.message("root", "parent", "assistant", 0, root);
    fixture.message(
        "child",
        "worker",
        "assistant",
        0,
        assistant("gpt-5.6-sol", 2_000_000_000_005, 100, 0),
    );
    for i in 1..=128 {
        fixture.message(
            "child",
            &format!("filler-{i}"),
            "assistant",
            i,
            assistant(&format!("unknown-{i}"), 2_000_000_000_005, 100, 0),
        );
    }
    let mut peer = assistant("gpt-5.6-sol", 2_000_000_000_006, 100, 0);
    peer["model"]["providerID"] = json!("proxy");
    fixture.message("peer", "other", "assistant", 0, peer);
    let evidence = fixture.evidence();
    assert!(
        evidence
            .diagnostics
            .capped_collections
            .contains("models.control_observations")
    );
    assert!(matches!(
        assess_detector(
            DetectorId::OverpoweredSubagents,
            &evidence,
            &ReportCatalogs::default()
        ),
        FindingAssessment::Unavailable(_)
    ));
}

#[test]
fn nested_launch_requires_the_delegated_launchers_reviewed_route() {
    for provider in ["openai", "proxy"] {
        let fixture = Fixture::new();
        fixture.child("child", "root");
        fixture.child("nested", "child");
        let mut root = assistant("gpt-5.6-terra", 2_000_000_000_000, 100, 0);
        root["content"] = json!([launch("first", "child")]);
        fixture.message("root", "parent", "assistant", 0, root);
        let mut child = assistant("gpt-6.3-astra", 2_000_000_000_002, 100, 0);
        child["model"]["providerID"] = json!(provider);
        let mut second = launch("second", "nested");
        second["time"]["created"] = json!(2_000_000_000_003_i64);
        second["time"]["ran"] = json!(2_000_000_000_004_i64);
        child["content"] = json!([second]);
        fixture.message("child", "worker", "assistant", 0, child);
        fixture.message(
            "nested",
            "nested-worker",
            "assistant",
            0,
            assistant("gpt-5.6-sol", 2_000_000_000_005, 100, 0),
        );
        let evidence = fixture.evidence();
        let detector = DetectorId::OverpoweredSubagents;
        let badges = session_badges(&evidence, &ReportCatalogs::default());
        let badge = badges
            .iter()
            .find(|badge| badge.id.detector() == detector)
            .unwrap();
        assert_eq!(badge.status == BadgeStatus::Finding, provider == "openai");
        if provider == "openai" {
            assert_report_estimate(detector, &evidence);
        } else {
            assert!(matches!(
                assess_detector(detector, &evidence, &ReportCatalogs::default()),
                FindingAssessment::Unavailable(_)
            ));
        }
    }
}

#[test]
fn delegated_astra_needs_a_recorded_tier_for_a_fast_finding() {
    for (tier, fast) in [
        (Some("priority"), true),
        (Some("fast"), true),
        (Some("ultrafast"), true),
        (Some("standard"), false),
        (Some("default"), false),
        (Some("unknown"), false),
        (None, false),
    ] {
        let mut child = assistant("gpt-6.3-astra", 2_000_000_000_005, 100, 0);
        if let Some(tier) = tier {
            child["native"] = json!({"serviceTier":tier});
        }
        let evidence = child_evidence(true, child);
        assert_eq!(
            has_finding(DetectorId::OveruseOfFastMode, &evidence),
            fast,
            "{tier:?}"
        );
        assert!(has_finding(DetectorId::OverpoweredSubagents, &evidence));
    }
}

#[test]
fn native_priority_tier_on_a_delegated_request_produces_a_fast_mode_estimate() {
    let mut child = assistant("gpt-5.5", 2_000_000_000_005, 100, 0);
    child["native"] = json!({"serviceTier":"priority"});
    let evidence = child_evidence(true, child);
    assert_report_estimate(DetectorId::OveruseOfFastMode, &evidence);
}

#[test]
fn native_subagent_finding_needs_exact_child_model_and_foreground_binding() {
    for bound in [true, false] {
        let evidence = child_evidence(bound, assistant("gpt-5.6-sol", 2_000_000_000_005, 100, 0));
        assert_eq!(
            has_finding(DetectorId::OverpoweredSubagents, &evidence),
            bound,
            "{evidence:#?}"
        );
        if bound {
            assert_report_estimate(DetectorId::OverpoweredSubagents, &evidence);
        }
    }
}

#[test]
fn native_cache_finding_requires_a_same_route_expired_miss_and_recovery() {
    for recovered in [true, false] {
        let fixture = Fixture::new();
        let base = 2_000_000_000_000_i64;
        for (seq, time, input, cached) in [
            (0, base, 2_000, 8_000),
            (2, base + 1_801_000, 10_000, 0),
            (4, base + 1_803_000, 2_000, 8_000),
        ] {
            let mut step = assistant("gpt-5.6-sol", time, input, cached);
            if !recovered && seq == 4 {
                step["model"]["providerID"] = "custom".into();
            }
            fixture.message("root", &format!("a{seq}"), "assistant", seq, step);
            if seq < 4 {
                fixture.message("root", &format!("u{seq}"), "user", seq + 1, json!({"time":{"created":if seq == 0 { base + 1_800_000 } else { time + 1 }},"text":"Continue."}));
            }
        }
        let evidence = fixture.evidence();
        assert_eq!(
            has_finding(DetectorId::CacheChurn, &evidence),
            recovered,
            "{evidence:#?}"
        );
        if recovered {
            assert_report_estimate(DetectorId::CacheChurn, &evidence);
        }
    }
}
