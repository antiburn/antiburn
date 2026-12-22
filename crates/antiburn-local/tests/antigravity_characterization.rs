use std::sync::Arc;

use antiburn_local::analysis::{
    CompositeSink, CoverageReason, EvidenceCoverage, EvidenceSource, EvidenceValue, FenceScope,
    MemoryTurnRowStore, RawSource, SessionEvidence, SessionEvidenceAccumulator, SessionInput,
    SessionMetricsAccumulator, SourceFormat, SourceKind, ToolCategory, ToolClass, TurnRowSink,
    TurnRowStore, TurnSessionKey, query_turn_content, reader_for,
};
use antiburn_local::insights::{
    CoverageCounts, DetectorCounts, DetectorId, EfficiencyReport, EfficiencyReportAccumulator,
    ModelRegistry, ModelReplacementEntry, ReportCatalogs, ReportContext, ReportWindow,
};
use rusqlite::{Connection, params};

#[derive(Default)]
struct ContentSink(Vec<antiburn_local::analysis::ContentPart>);

impl antiburn_local::analysis::RecordSink for ContentSink {
    fn record(&mut self, record: antiburn_local::analysis::NormalizedRecord) {
        if let antiburn_local::analysis::NormalizedRecord::TurnContent(content) = record {
            self.0.extend(content.parts);
        }
    }

    fn finish(&mut self, _: antiburn_local::analysis::SessionSummary) {}
}

fn content_parts(input: &SessionInput) -> Vec<antiburn_local::analysis::ContentPart> {
    let mut sink = ContentSink::default();
    reader_for("antigravity").visit(input, &mut sink).unwrap();
    sink.0
}

fn input(source: RawSource) -> SessionInput {
    let source_format = match &source {
        RawSource::Sqlite(_) => SourceFormat::AntigravitySqlite,
        RawSource::File(_) => SourceFormat::AntigravityBrainJsonl,
        RawSource::Jsonl(content) if content.contains("\"steps\"") => {
            SourceFormat::AntigravityCascadeJson
        }
        RawSource::Jsonl(_) => SourceFormat::AntigravityBrainJsonl,
        RawSource::ClineBundle { .. } => SourceFormat::Uncharacterized,
        RawSource::KiroCliV2Bundle { .. } => SourceFormat::Uncharacterized,
        RawSource::KiroCliV3Bundle { .. } => SourceFormat::Uncharacterized,
        RawSource::CopilotCliBundle { .. } => SourceFormat::Uncharacterized,
    };
    SessionInput {
        agent: "antigravity".into(),
        session_id: "synthetic".into(),
        source,
        fork_parent_session_id: None,
        source_format,
    }
}

fn evidence(input: &SessionInput) -> SessionEvidence {
    let reader = reader_for("antigravity");
    let store = MemoryTurnRowStore::new("antigravity", "synthetic");
    let mut sink = CompositeSink::with_turn_rows(
        SessionMetricsAccumulator::new("antigravity", "synthetic"),
        SessionEvidenceAccumulator::new(EvidenceSource {
            agent: input.agent.clone(),
            session_id: input.session_id.clone(),
            kind: SourceKind::from(&input.source),
            capabilities: reader.capabilities(input),
        }),
        TurnRowSink::new(
            Arc::clone(&store) as Arc<dyn TurnRowStore>,
            "synthetic",
            None,
        ),
    );
    let outcome = reader.visit(input, &mut sink).unwrap();
    sink.observe_source_outcome(outcome);
    sink.evidence().unwrap()
}

fn old_model_report(evidence: SessionEvidence) -> DetectorCounts {
    report(evidence).detectors[DetectorId::OldModelUsage.index()]
}

fn report(evidence: SessionEvidence) -> EfficiencyReport {
    let mut report = EfficiencyReportAccumulator::with_catalogs(ReportCatalogs {
        model_replacements: ModelRegistry {
            revision: 1,
            entries: [(
                "old-model".into(),
                ModelReplacementEntry {
                    replacement: "new-model".into(),
                    available_since_ts_ms: 100,
                    rationale: "Synthetic replacement".into(),
                    source_url: "https://example.invalid/model".into(),
                },
            )]
            .into(),
        },
        ..ReportCatalogs::default()
    });
    report.observe_session(evidence);
    report.finish(ReportContext {
        environment_key: "native".into(),
        window: ReportWindow {
            start_epoch: 0,
            end_epoch: 2_000_000_000,
        },
        computed_at_epoch: 2_000_000_000,
        parser_revision: 1,
        analyzer_revision: 1,
        evidence_schema_revision: 1,
        coverage: CoverageCounts::default(),
    })
}

fn assert_verdicts(evidence: SessionEvidence, depth: bool, old_model: bool) {
    let caps = &evidence.capabilities;
    assert!(!caps.reasoning_effort_tier);
    assert!(!caps.fast_tier && !caps.service_tier);
    assert!(!caps.subagent_relationships && !caps.subagent_models && !caps.thread_identity);
    assert!(!caps.compaction_boundaries && caps.repeated_context_accounting.is_none());
    let saved = serde_json::to_string(&evidence).unwrap();
    assert!(!saved.contains("PRIVATE"));
    let fresh = report(evidence);
    assert_eq!(fresh, report(serde_json::from_str(&saved).unwrap()));
    for (id, finding) in [
        (DetectorId::SessionsOverDepth, depth),
        (DetectorId::OldModelUsage, old_model),
    ] {
        let counts = fresh.detectors[id.index()];
        assert_eq!(counts.eligible, 1, "{id:?}");
        assert_eq!(counts.clean, 0, "{id:?}");
        assert_eq!(counts.finding, u64::from(finding), "{id:?}");
        assert_eq!(counts.unavailable, u64::from(!finding), "{id:?}");
        assert!(!fresh.capability_gaps.contains_key(&id));
    }
    for id in [
        DetectorId::ModelOverthinking,
        DetectorId::OverpoweredSubagents,
        DetectorId::OveruseOfFastMode,
        DetectorId::CacheChurn,
    ] {
        assert_eq!(
            fresh.detectors[id.index()],
            DetectorCounts {
                unavailable: 1,
                ..Default::default()
            },
            "{id:?}"
        );
        assert_eq!(fresh.capability_gaps.get(&id), Some(&1));
    }
}

#[test]
fn brain_and_cascade_only_report_direct_findings() {
    let quiet = r#"{"type":"PLANNER_RESPONSE","created_at":1000,"model":"new-model","thinking":"PRIVATE","content":"PRIVATE","usage":{"input_tokens":10},"service_tier":"fast","reasoning_effort":"high","child_id":"child"}"#;
    let unknown = r#"{"type":"FUTURE_RESPONSE","model":"old-model","created_at":1001,"content":"PRIVATE","usage":{"input_tokens":400001},"tool_calls":["deploy"]}"#;
    for result in brain_and_cascade(&[quiet]) {
        assert_verdicts(result, false, false);
    }
    for result in brain_and_cascade(&[quiet, unknown]) {
        assert_eq!(result.diagnostics.records_unusable, 1);
        assert!(!serde_json::to_string(&result).unwrap().contains("deploy"));
        assert_verdicts(result, false, false);
    }
    let signal = r#"{"type":"PLANNER_RESPONSE","created_at":1002,"model":"old-model","usage":{"input_tokens":400001}}"#;
    for result in brain_and_cascade(&[unknown, signal]) {
        assert_verdicts(result, true, true);
    }
    let mut workspace = input(RawSource::Jsonl(signal.into()));
    workspace.source_format = SourceFormat::AntigravityWorkspaceChatJson;
    let reader = reader_for("antigravity");
    assert!(reader.empty_resume_state().is_none());
    assert!(!reader.capabilities(&workspace).model_identity);
    assert!(reader.normalize(&workspace).is_err());
}

#[test]
fn brain_model_changes_require_a_complete_setting_after_the_request() {
    let setting = "<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` from None to old-model.\n</USER_SETTINGS_CHANGE>";
    let request = "<USER_REQUEST>PRIVATE</USER_REQUEST>";
    let planner = r#"{"type":"PLANNER_RESPONSE","created_at":1000,"usage":{"input_tokens":10}}"#;
    let user = |content: String, truncated: bool| {
        serde_json::json!({
            "type":"USER_INPUT", "source":"USER_EXPLICIT", "created_at":999, "content":content,
            "truncated_fields": if truncated {vec!["content"]} else {vec![]}
        })
        .to_string()
    };
    let valid = user(format!("{request}\n{setting}"), false);
    for (content, truncated) in [
        (format!("<USER_REQUEST>{setting}</USER_REQUEST>"), false),
        (format!("<USER_REQUEST>PRIVATE\n{setting}"), false),
        (
            format!(
                "{request}\n{}",
                setting.trim_end_matches("</USER_SETTINGS_CHANGE>")
            ),
            false,
        ),
        (format!("{request}\n{setting}\n{setting}"), false),
        (format!("{request}\n{setting}"), true),
    ] {
        let invalid = user(content, truncated);
        let source = input(RawSource::Jsonl(format!("{valid}\n{invalid}\n{planner}")));
        let session = reader_for("antigravity").normalize(&source).unwrap();
        assert_eq!(session.events.last().unwrap().model, None);
        assert_verdicts(evidence(&source), false, false);
    }
    let override_step = valid.replace("old-model", "new-model");
    let source = input(RawSource::Jsonl(format!(
        "{valid}\n{override_step}\n{planner}"
    )));
    let session = reader_for("antigravity").normalize(&source).unwrap();
    assert_eq!(
        session.events.last().unwrap().model.as_deref(),
        Some("new-model")
    );
    assert_verdicts(evidence(&source), false, false);
    let direct = r#"{"type":"PLANNER_RESPONSE","model":"new-model","created_at":1000,"usage":{"input_tokens":10}}"#;
    let source = input(RawSource::Jsonl(format!("{valid}\n{direct}")));
    assert_verdicts(evidence(&source), false, false);
}

#[test]
fn brain_and_cascade_keep_direct_findings_with_unknown_steps() {
    let known = r#"{"type":"PLANNER_RESPONSE","model":"old-model","created_at":1000}"#;
    for unknown in [
        r#"{"type":"FUTURE"}"#,
        r#"{"type":"FUTURE","content":"PRIVATE"}"#,
    ] {
        for content in [
            format!("{known}\n{unknown}"),
            format!("{{\"steps\":{{\"steps\":[{known},{unknown}]}}}}"),
        ] {
            let evidence = evidence(&input(RawSource::Jsonl(content)));
            assert!(matches!(evidence.coverage, EvidenceCoverage::Partial(_)));
            assert_eq!(old_model_report(evidence).finding, 1);
        }
    }
    let evidence = evidence(&input(RawSource::Jsonl(format!("{known}\n{{broken"))));
    assert!(matches!(evidence.coverage, EvidenceCoverage::Partial(_)));
    assert_eq!(old_model_report(evidence).finding, 1);
}

#[test]
fn brain_and_cascade_do_not_inherit_a_previous_step_model() {
    let steps = [
        r#"{"type":"PLANNER_RESPONSE","model":"old-model","created_at":1000}"#,
        r#"{"type":"PLANNER_RESPONSE","created_at":2000}"#,
        r#"{"type":"PLANNER_RESPONSE","model":"old-model"}"#,
    ];
    for content in [
        steps.join("\n"),
        format!("{{\"steps\":[{}]}}", steps.join(",")),
    ] {
        let input = input(RawSource::Jsonl(content));
        let session = reader_for("antigravity").normalize(&input).unwrap();
        assert_eq!(session.events[1].model, None);
        assert_eq!(session.events[2].ts_ms, None);
        let evidence = evidence(&input);
        assert!(matches!(evidence.models, EvidenceValue::Partial { .. }));
        assert!(matches!(evidence.time_range, EvidenceValue::Partial { .. }));
        assert_eq!(old_model_report(evidence).finding, 1);
    }
}

fn database(
    companion: bool,
    missing_model: bool,
    missing_time: bool,
    malformed: bool,
) -> (tempfile::TempDir, SessionInput) {
    let directory = tempfile::tempdir().unwrap();
    let conversations = directory.path().join("conversations");
    std::fs::create_dir(&conversations).unwrap();
    if companion {
        let logs = directory
            .path()
            .join("brain/synthetic/.system_generated/logs");
        std::fs::create_dir_all(&logs).unwrap();
        std::fs::write(logs.join("transcript.jsonl"),
            "{\"source\":\"antigravity_brain\",\"model\":\"old-model\"}\n{\"type\":\"USER_INPUT\",\"created_at\":1000}\n").unwrap();
    }
    let path = conversations.join("synthetic.db");
    let connection = Connection::open(&path).unwrap();
    connection.execute_batch("PRAGMA user_version = 1; CREATE TABLE steps (idx INTEGER, metadata BLOB); CREATE TABLE gen_metadata (idx INTEGER, data BLOB);").unwrap();
    let usage = [0x10, 10, 0x18, 2, 0x3a, 1, b'a'];
    let mut step = Vec::new();
    if !missing_time {
        step.extend_from_slice(&[0x0a, 3, 0x08, 0xe8, 7]);
    }
    step.extend_from_slice(&[0x4a, usage.len() as u8]);
    step.extend_from_slice(&usage);
    connection
        .execute("INSERT INTO steps VALUES (0, ?1)", params![step])
        .unwrap();
    if !missing_model {
        insert_generation(&connection, 0, &usage, "old-model");
    }
    if malformed {
        connection.execute_batch("INSERT INTO steps VALUES (1, X'80'); INSERT INTO steps VALUES (2, NULL); INSERT INTO gen_metadata VALUES (1, X'80');").unwrap();
    }
    let mut input = input(RawSource::Sqlite(path));
    input.source_format = SourceFormat::AntigravitySqlite;
    (directory, input)
}

fn insert_generation(connection: &Connection, idx: i64, usage: &[u8], model: &str) {
    let mut chat = vec![0x22, usage.len() as u8];
    chat.extend_from_slice(usage);
    chat.extend_from_slice(&[0x9a, 1, model.len() as u8]);
    chat.extend_from_slice(model.as_bytes());
    let mut generation = vec![0x0a, chat.len() as u8];
    generation.extend(chat);
    connection
        .execute(
            "INSERT INTO gen_metadata VALUES (?1, ?2)",
            params![idx, generation],
        )
        .unwrap();
}

#[test]
fn conflicting_request_sizes_cannot_prove_a_depth_pass() {
    let (_directory, source) = database(false, true, false, false);
    let RawSource::Sqlite(path) = &source.source else {
        unreachable!()
    };
    let usage = [0x10, 0x81, 0xb5, 0x18, 0x18, 2, 0x3a, 1, b'a'];
    insert_generation(
        &Connection::open(path).unwrap(),
        0,
        &usage,
        "gemini-3.6-flash",
    );
    let mut row = evidence(&source);
    row.provenance.source_acceptance = antiburn_local::analysis::SourceAcceptance::AcceptedFull;
    assert!(matches!(row.coverage, EvidenceCoverage::Partial(_)));
    assert_eq!(
        report(row).detectors[DetectorId::SessionsOverDepth.index()].clean,
        0
    );
}

#[test]
fn joined_sqlite_usage_supplies_context_and_model_with_or_without_a_companion() {
    for companion in [false, true] {
        let (directory, source) = database(companion, true, false, false);
        let RawSource::Sqlite(path) = &source.source else {
            unreachable!()
        };
        let usage = [0x10, 10, 0x18, 2, 0x3a, 1, b'a'];
        insert_generation(
            &Connection::open(path).unwrap(),
            0,
            &usage,
            "gemini-3.6-flash",
        );
        if companion {
            std::fs::write(
                directory.path().join("brain/synthetic/.system_generated/logs/transcript.jsonl"),
                "{\"type\":\"USER_INPUT\",\"source\":\"USER_EXPLICIT\",\"created_at\":1000,\"content\":\"<USER_REQUEST>Read the files.</USER_REQUEST>\"}\n",
            ).unwrap();
        }
        let first = evidence(&source);
        assert!(first.capabilities.token_classes && first.capabilities.cache_write_tokens);
        assert_eq!(report(first.clone()), report(evidence(&source)));
        let mut accepted = first.clone();
        accepted.provenance.source_acceptance =
            antiburn_local::analysis::SourceAcceptance::AcceptedFull;
        for detector in DetectorId::ALL {
            assert_eq!(
                antiburn_local::insights::clean_facts_complete(detector, &accepted),
                matches!(
                    detector,
                    DetectorId::SessionsOverDepth | DetectorId::OldModelUsage
                ),
                "{detector:?}"
            );
        }
        assert_eq!(
            report(accepted.clone()).detectors[DetectorId::SessionsOverDepth.index()].clean,
            1
        );
        accepted.coverage = EvidenceCoverage::Partial(CoverageReason::MalformedRecord);
        assert_eq!(
            report(accepted).detectors[DetectorId::SessionsOverDepth.index()].clean,
            0
        );
        assert!(matches!(first.coverage, EvidenceCoverage::Complete));
        assert!(
            matches!(first.context, EvidenceValue::Complete(context) if context.max_request_context_tokens == 10)
        );
        assert!(
            matches!(first.models, EvidenceValue::Complete(models) if models.by_model.contains_key("gemini-3.6-flash"))
        );
    }
}

#[test]
fn sqlite_suppresses_conflicting_models_per_identity_in_either_order() {
    for companion in [false, true] {
        for joined in [false, true] {
            for models in [["old-model", "new-model"], ["new-model", "old-model"]] {
                let (_dir, source) = database(companion, true, false, false);
                let RawSource::Sqlite(path) = &source.source else {
                    unreachable!()
                };
                let connection = Connection::open(path).unwrap();
                if !joined {
                    connection.execute("DELETE FROM steps", []).unwrap();
                }
                let usage = [0x10, 10, 0x18, 2, 0x3a, 1, b'a'];
                for (idx, model) in [models[0], models[1], models[0]].into_iter().enumerate() {
                    insert_generation(&connection, idx as i64, &usage, model);
                }
                let normalized = reader_for("antigravity").normalize(&source).unwrap();
                let events: Vec<_> = normalized
                    .events
                    .iter()
                    .filter(|ev| ev.usage.input_tokens > 0)
                    .collect();
                assert_eq!(events.len(), 1);
                assert_eq!(events[0].usage.input_tokens, 10);
                assert_eq!(events[0].ts_ms.is_some(), joined);
                assert_eq!(events[0].model, None);
                let result = evidence(&source);
                assert!(matches!(result.models, EvidenceValue::Partial { .. }));
                assert_verdicts(result, false, false);

                // A separate response has 400001 input tokens and a trusted model.
                let large = [0x10, 0x81, 0xb5, 0x18, 0x18, 2, 0x3a, 1, b'b'];
                let mut step = vec![0x0a, 3, 0x08, 0xe8, 7, 0x4a, large.len() as u8];
                step.extend(large);
                connection
                    .execute("INSERT INTO steps VALUES (1, ?1)", params![step])
                    .unwrap();
                insert_generation(&connection, 3, &large, "old-model");
                assert_verdicts(evidence(&source), true, true);
            }
        }
    }
}

#[test]
fn database_and_companion_do_not_fabricate_model_or_time_completeness() {
    for companion in [false, true] {
        for (missing_model, missing_time, malformed) in [
            (false, false, false),
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let (_directory, input) = database(companion, missing_model, missing_time, malformed);
            let evidence = evidence(&input);
            assert_eq!(
                evidence.capabilities.source_format,
                SourceFormat::AntigravitySqlite
            );
            if missing_model {
                assert!(matches!(evidence.models, EvidenceValue::Partial { .. }));
            }
            if missing_time {
                assert!(matches!(evidence.time_range, EvidenceValue::Partial { .. }));
            }
            if malformed {
                assert!(matches!(evidence.coverage, EvidenceCoverage::Partial(_)));
            }
            let report = old_model_report(evidence);
            assert_eq!(report.finding, u64::from(!missing_model && !missing_time));
            if missing_model || missing_time || malformed {
                assert_eq!(report.clean, 0);
            }
        }
    }
}

#[test]
fn companion_parse_gaps_do_not_hide_database_findings() {
    for suffix in ["{broken\n", "{\"type\":\"FUTURE\"}\n"] {
        let (directory, input) = database(true, false, false, false);
        let path = directory
            .path()
            .join("brain/synthetic/.system_generated/logs/transcript.jsonl");
        let content = std::fs::read_to_string(&path).unwrap();
        std::fs::write(path, format!("{content}{suffix}")).unwrap();
        let evidence = evidence(&input);
        assert!(matches!(evidence.coverage, EvidenceCoverage::Partial(_)));
        let report = old_model_report(evidence);
        assert_eq!(report.finding, 1);
        assert_eq!(report.clean, 0);
    }
}

#[test]
fn clipped_companion_text_keeps_database_usage_and_marks_content_partial() {
    let (directory, input) = database(true, false, false, false);
    let path = directory
        .path()
        .join("brain/synthetic/.system_generated/logs/transcript.jsonl");
    let clipped = "{\"type\":\"PLANNER_RESPONSE\",\"created_at\":1000,\"content\":\"PRIVATE\",\"truncated_fields\":[\"content\"]}\n";
    let transcript = clipped.repeat(7);
    std::fs::write(&path, &transcript).unwrap();
    let parts = content_parts(&input);
    assert_eq!(parts.len(), 7);
    assert!(parts.iter().all(|part| part.truncated));
    let result = evidence(&input);
    assert_eq!(result.diagnostics.records_unusable, 0);
    assert!(matches!(result.coverage, EvidenceCoverage::Complete));
    assert!(matches!(result.context, EvidenceValue::Complete(_)));
    assert!(matches!(result.models, EvidenceValue::Complete(_)));
    assert_eq!(old_model_report(result).finding, 1);

    std::fs::write(
        &path,
        clipped.replace("[\"content\"]", "[\"content\",\"tool_calls\"]"),
    )
    .unwrap();
    let result = evidence(&input);
    assert_eq!(result.diagnostics.records_unusable, 1);
    assert_eq!(
        result.coverage,
        EvidenceCoverage::Partial(CoverageReason::Oversized)
    );

    std::fs::write(path, format!("{transcript}{{\"type\":\"FUTURE\"}}\n")).unwrap();
    let result = evidence(&input);
    assert_eq!(result.diagnostics.records_unusable, 1);
    assert_verdicts(result, false, true);
}

#[test]
fn sqlite_companion_retains_assistant_content_without_double_counting_usage() {
    let (directory, input) = database(true, false, false, false);
    let path = directory
        .path()
        .join("brain/synthetic/.system_generated/logs/transcript.jsonl");
    let mut transcript = std::fs::read_to_string(&path).unwrap();
    transcript.push_str(
        r#"{"type":"PLANNER_RESPONSE","step_index":2,"content":"companion assistant content","usage":{"input_tokens":900,"output_tokens":900}}"#,
    );
    transcript.push('\n');
    std::fs::write(path, transcript).unwrap();

    let normalized = reader_for("antigravity").normalize(&input).unwrap();
    let assistant_events = normalized
        .events
        .iter()
        .filter(|event| event.role == antiburn_local::analysis::Role::Assistant)
        .collect::<Vec<_>>();
    assert_eq!(assistant_events.len(), 1);
    assert_eq!(assistant_events[0].usage.input_tokens, 10);
    assert_eq!(assistant_events[0].usage.output_tokens, 2);
    let result = evidence(&input);
    assert!(
        !serde_json::to_string(&result)
            .unwrap()
            .contains("companion assistant content")
    );
    assert_verdicts(result, false, true);

    let store = MemoryTurnRowStore::new("antigravity", "synthetic");
    let mut rows = TurnRowSink::new(
        Arc::clone(&store) as Arc<dyn TurnRowStore>,
        "synthetic",
        None,
    );
    reader_for("antigravity").visit(&input, &mut rows).unwrap();
    let key = TurnSessionKey {
        environment_key: "native",
        agent: "antigravity",
        session_id: "synthetic",
    };
    let content = store.with_connection(|connection| {
        query_turn_content(connection, &key, &FenceScope::single(1)).unwrap()
    });
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.text == "companion assistant content")
    );
}

#[test]
fn cli_transcript_recovers_settings_model_thinking_tools_and_clipped_coverage() {
    let mut input = input(RawSource::Jsonl(
        include_str!("fixtures/antigravity_characterization/cli_realistic.jsonl").to_owned(),
    ));
    input.source_format = SourceFormat::AntigravityBrainJsonl;

    let session = reader_for("antigravity").normalize(&input).unwrap();
    assert_eq!(session.model.as_deref(), Some("old-model"));
    assert!(session.events.iter().any(|event| event.has_thinking));
    assert_eq!(session.events[2].tools.len(), 1);
    assert_eq!(session.events[2].tools[0].category, ToolCategory::Read);
    assert_eq!(session.events[3].role, antiburn_local::analysis::Role::Tool);

    let evidence = evidence(&input);
    assert!(matches!(evidence.coverage, EvidenceCoverage::Partial(_)));
    assert_eq!(old_model_report(evidence).finding, 1);
}

#[test]
fn cascade_transcript_preserves_thinking_and_nested_tool_calls() {
    let mut input = input(RawSource::Jsonl(
        include_str!("fixtures/antigravity_characterization/cascade_content.json").to_owned(),
    ));
    input.source_format = SourceFormat::AntigravityCascadeJson;

    let session = reader_for("antigravity").normalize(&input).unwrap();
    assert_eq!(session.events.len(), 3);
    assert!(session.events[1].has_thinking);
    assert_eq!(session.events[1].model.as_deref(), Some("gemini-3.6-flash"));
    assert_eq!(session.events[1].tools.len(), 1);
    assert_eq!(session.events[1].tools[0].category, ToolCategory::Read);
    assert_eq!(session.events[2].role, antiburn_local::analysis::Role::Tool);

    let store = MemoryTurnRowStore::new("antigravity", "synthetic");
    let mut rows = TurnRowSink::new(
        Arc::clone(&store) as Arc<dyn TurnRowStore>,
        "synthetic",
        None,
    );
    reader_for("antigravity").visit(&input, &mut rows).unwrap();
    let key = TurnSessionKey {
        environment_key: "native",
        agent: "antigravity",
        session_id: "synthetic",
    };
    let content = store.with_connection(|connection| {
        query_turn_content(connection, &key, &FenceScope::single(1)).unwrap()
    });
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.text == "cascade-user-response")
    );
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.text == "cascade-user-item")
    );
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.text == "cascade-assistant-text")
    );
}

#[test]
fn depth_finding_survives_complete_and_incomplete_antigravity_evidence() {
    let over_depth = r#"{"type":"PLANNER_RESPONSE","model":"test-model","created_at":1000,"usage":{"input_tokens":400001}}"#;
    for (content, expected_incomplete) in [
        (over_depth.to_owned(), false),
        (format!("{over_depth}\n{{\"type\":\"FUTURE\"}}"), true),
    ] {
        let evidence = evidence(&input(RawSource::Jsonl(content)));
        let incomplete = matches!(evidence.coverage, EvidenceCoverage::Partial(_));
        assert_eq!(incomplete, expected_incomplete);
        let mut report = EfficiencyReportAccumulator::new();
        report.observe_session(evidence);
        let counts = report
            .finish(ReportContext {
                environment_key: "native".into(),
                window: ReportWindow {
                    start_epoch: 0,
                    end_epoch: 2_000_000_000,
                },
                computed_at_epoch: 2_000_000_000,
                parser_revision: 1,
                analyzer_revision: 1,
                evidence_schema_revision: 1,
                coverage: CoverageCounts::default(),
            })
            .detectors[DetectorId::SessionsOverDepth.index()];
        assert_eq!(counts.finding, 1);
        assert_eq!(counts.clean, 0);
        assert_eq!(counts.unavailable, 0, "incomplete={incomplete}");
    }
}

#[test]
fn missing_model_keeps_tool_calls_but_a_missing_name_blocks_absence_claims() {
    let source =
        include_str!("fixtures/antigravity_characterization/unclassified_resource_calls.jsonl");
    let complete = evidence(&input(RawSource::Jsonl(source.to_owned())));
    assert!(matches!(complete.tools, EvidenceValue::Complete(_)));
    for name in ["null", "\"   \""] {
        let damaged = source.replace("\"docs_search\"", name);
        let partial = evidence(&input(RawSource::Jsonl(damaged)));
        let EvidenceValue::Partial { observed, .. } = partial.tools else {
            panic!("a missing name can hide use");
        };
        assert!(observed.by_name.contains_key("deploy"));
    }
}

#[test]
fn brain_inline_tool_names_distinguish_invalid_aliases_from_unnamed_results() {
    for step in [
        r#"{"type":"TOOL","toolName":"read_file"}"#,
        r#"{"type":"TOOL","tool_name":"read_file"}"#,
        r#"{"type":"TOOL","name":"read_file"}"#,
        r#"{"type":"TOOL","toolCall":{"name":"read_file"}}"#,
        r#"{"type":"TOOL","tool":{"name":"read_file"}}"#,
        r#"{"type":"TOOL","action":{"name":"read_file"}}"#,
    ] {
        let valid = evidence(&input(RawSource::Jsonl(format!(
            "{step}\n{{\"type\":\"VIEW_FILE\"}}"
        ))));
        let EvidenceValue::Complete(tools) = valid.tools else {
            panic!("missing time alone must preserve {step}");
        };
        assert_eq!(tools.by_name["read_file"].calls, 1);

        for invalid in ["null", "7", r#""""#, r#""   ""#] {
            let damaged = step.replace("\"read_file\"", invalid);
            let source = format!("{damaged}\n{{\"type\":\"TOOL\",\"name\":\"deploy\"}}");
            let partial = evidence(&input(RawSource::Jsonl(source)));
            let EvidenceValue::Partial {
                observed,
                reason: CoverageReason::MalformedRecord,
            } = partial.tools
            else {
                panic!("{damaged} must prevent complete tool evidence");
            };
            assert_eq!(observed.by_name.len(), 1);
            assert_eq!(observed.by_name["deploy"].calls, 1);
        }
    }
}

fn brain_and_cascade(steps: &[&str]) -> [SessionEvidence; 2] {
    let brain = steps.join("\n");
    let cascade = format!(
        r#"{{"source":"antigravity_api","steps":{{"steps":[{}]}}}}"#,
        steps.join(",")
    );
    [brain, cascade].map(|source| evidence(&input(RawSource::Jsonl(source))))
}

#[test]
fn named_results_consume_only_their_call() {
    let planner = r#"{"type":"PLANNER_RESPONSE","model":"test","created_at":1000,"tool_calls":[{"id":"a","name":"read_file"},{"id":"b","name":"shell"}]}"#;
    for first in [
        r#"{"type":"TOOL","toolName":"read_file","tool_call_id":"a"}"#,
        r#"{"type":"TOOL","tool":{"name":"read_file"}}"#,
    ] {
        for sibling in [
            r#"{"type":"TOOL","toolCallId":"b"}"#,
            r#"{"type":"RUN_COMMAND"}"#,
        ] {
            for result in brain_and_cascade(&[planner, first, sibling]) {
                assert_eq!(result.diagnostics.records_unusable, 0);
                assert!(matches!(
                    result.time_range,
                    EvidenceValue::Partial {
                        reason: CoverageReason::AttributionIncomplete,
                        ..
                    }
                ));
                let EvidenceValue::Complete(tools) = result.tools else {
                    panic!("the sibling must still match after {first}");
                };
                assert_eq!(tools.by_name["read_file"].calls, 1);
                assert_eq!(tools.by_name["shell"].calls, 1);
            }
            for result in brain_and_cascade(&[
                planner,
                first,
                sibling,
                r#"{"type":"TOOL","tool_call_id":"a"}"#,
            ]) {
                assert_eq!(result.diagnostics.records_unusable, 1);
            }
        }
    }
    for result in brain_and_cascade(&[
        planner,
        r#"{"type":"TOOL","name":"shell","tool_call_id":"a"}"#,
        r#"{"type":"TOOL","tool_call_id":"b"}"#,
    ]) {
        assert_eq!(result.diagnostics.records_unusable, 1);
    }
}

#[test]
fn errors_and_unmapped_actions_do_not_require_or_consume_calls() {
    let steps = [
        r#"{"type":"PLANNER_RESPONSE","tool_calls":["grep_search","write_to_file"]}"#,
        r#"{"type":"GREP_SEARCH"}"#,
        r#"{"type":"WRITE_TO_FILE"}"#,
        r#"{"type":"ERROR_MESSAGE","content":"boom"}"#,
        r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"id":"one","name":"list_dir"}]}"#,
        r#"{"type":"CODE_ACTION"}"#,
        r#"{"type":"SEARCH_WEB"}"#,
        r#"{"type":"LIST_DIRECTORY"}"#,
        r#"{"type":"TOOL","tool_call_id":"one"}"#,
    ];
    for result in brain_and_cascade(&steps) {
        assert_eq!(result.diagnostics.records_unusable, 0);
        assert!(matches!(
            result.models,
            EvidenceValue::Partial {
                reason: CoverageReason::AttributionIncomplete,
                ..
            }
        ));
        let EvidenceValue::Complete(tools) = result.tools else {
            panic!("unmapped actions do not imply a missing call");
        };
        assert_eq!(tools.by_name.len(), 3);
        for name in ["grep_search", "write_to_file", "list_dir"] {
            assert_eq!(tools.by_name[name].calls, 1);
        }
    }
}

#[test]
fn cascade_attribution_gap_does_not_hide_an_oversized_header() {
    let source = format!(
        r#"{{"source":"antigravity_api","model":"{}","steps":[{{"type":"TOOL","name":"deploy"}}]}}"#,
        "x".repeat(4097)
    );
    let result = evidence(&input(RawSource::Jsonl(source)));
    assert_eq!(result.diagnostics.records_unusable, 0);
    let EvidenceValue::Partial {
        observed,
        reason: CoverageReason::Oversized,
    } = result.tools
    else {
        panic!("an oversized header must keep tool evidence partial");
    };
    assert_eq!(observed.by_name["deploy"].calls, 1);
}

#[test]
fn both_readers_apply_the_same_inline_name_rules() {
    for alias in [
        "toolName",
        "tool_name",
        "name",
        "toolCall",
        "tool",
        "action",
    ] {
        for value in [r#""read_file""#, "false", "null", r#"" ""#] {
            let field = if matches!(alias, "toolCall" | "tool" | "action") {
                format!(r#"{{"name":{value}}}"#)
            } else {
                value.to_owned()
            };
            let step = format!(r#"{{"type":"TOOL","{alias}":{field}}}"#);
            let [brain, cascade] =
                brain_and_cascade(&[&step, r#"{"type":"TOOL","name":"deploy"}"#]);
            assert_eq!(brain.tools, cascade.tools, "{step}");
            assert_eq!(
                brain.diagnostics.records_unusable, cascade.diagnostics.records_unusable,
                "{step}"
            );
            assert_eq!(
                brain.diagnostics.records_unusable,
                u64::from(value != r#""read_file""#),
                "{step}"
            );
        }
    }
}

#[test]
fn tool_calls_take_priority_over_invalid_inline_names() {
    for step in [
        r#"{"type":"TOOL","created_at":1000,"toolName":"","tool_calls":[{"name":"deploy"}]}"#,
        r#"{"type":"TOOL","created_at":1000,"tool_calls":[{"name":"deploy"}],"tool":{"name":false}}"#,
        r#"{"type":"TOOL","created_at":1000,"tool_calls":["deploy"],"tool":false}"#,
        r#"{"type":"TOOL","created_at":1000,"name":null,"action":{"name":"read_file"},"tool_calls":["deploy"]}"#,
    ] {
        for result in brain_and_cascade(&[step]) {
            assert_eq!(result.diagnostics.records_unusable, 0);
            let EvidenceValue::Complete(tools) = result.tools else {
                panic!("unused aliases must not invalidate {step}");
            };
            assert_eq!(tools.by_name.len(), 1);
            assert_eq!(tools.by_name["deploy"].calls, 1);
        }
    }
}

#[test]
fn invalid_fallback_alias_keeps_a_usable_name_on_the_same_step() {
    for step in [
        r#"{"type":"TOOL","created_at":1000,"toolName":"","action":{"name":"read_file"}}"#,
        r#"{"type":"TOOL","created_at":1000,"tool":{"name":false},"name":"read_file"}"#,
        r#"{"type":"TOOL","created_at":1000,"tool_calls":false,"name":"read_file"}"#,
    ] {
        for result in brain_and_cascade(&[step]) {
            assert_eq!(result.diagnostics.records_unusable, 1);
            let EvidenceValue::Partial {
                observed,
                reason: CoverageReason::MalformedRecord,
            } = result.tools
            else {
                panic!("invalid fallback must prevent complete tool evidence for {step}");
            };
            assert_eq!(observed.by_name["read_file"].calls, 1);
        }
    }
}

#[test]
fn only_tool_accepts_a_string_in_place_of_a_named_object() {
    for result in brain_and_cascade(&[r#"{"type":"TOOL","created_at":1000,"tool":"read_file"}"#]) {
        let EvidenceValue::Complete(tools) = result.tools else {
            panic!("a string tool names the call: {:?}", result.tools);
        };
        assert_eq!(tools.by_name["read_file"].calls, 1);
    }
    for step in [
        r#"{"type":"TOOL","toolCall":"deploy"}"#,
        r#"{"type":"TOOL","action":"deploy"}"#,
    ] {
        for result in brain_and_cascade(&[step, r#"{"type":"TOOL","name":"read_file"}"#]) {
            assert_eq!(result.diagnostics.records_unusable, 1);
            let EvidenceValue::Partial { observed, .. } = result.tools else {
                panic!("a scalar container cannot name a call: {step}");
            };
            assert_eq!(observed.by_name.len(), 1);
            assert_eq!(observed.by_name["read_file"].calls, 1);
        }
    }
}

#[test]
fn unnamed_action_leaves_either_call_id_available_for_a_later_result() {
    let planner = r#"{"type":"PLANNER_RESPONSE","created_at":1000,"model":"test","tool_calls":[{"id":"a","name":"view_file"},{"id":"b","name":"view_file"}]}"#;
    let unnamed = r#"{"type":"VIEW_FILE","created_at":2000}"#;
    for id in ["a", "b"] {
        let explicit = format!(r#"{{"type":"VIEW_FILE","created_at":3000,"tool_call_id":"{id}"}}"#);
        for result in brain_and_cascade(&[planner, unnamed, &explicit]) {
            let EvidenceValue::Complete(tools) = result.tools else {
                panic!("the unnamed result can belong to the call other than {id}");
            };
            assert_eq!(tools.by_name["view_file"].calls, 2);
        }
        for result in brain_and_cascade(&[planner, unnamed, &explicit, unnamed]) {
            assert_eq!(result.diagnostics.records_unusable, 1);
            assert!(matches!(result.tools, EvidenceValue::Partial { .. }));
        }
    }
}

#[test]
fn unnamed_results_require_an_unconsumed_earlier_call() {
    let planner = r#"{"type":"PLANNER_RESPONSE","created_at":1000,"model":"test","tool_calls":[{"id":"one","name":"view_file"}]}"#;
    let result = r#"{"type":"VIEW_FILE","created_at":2000}"#;
    let deploy = r#"{"type":"TOOL","name":"deploy"}"#;
    for step in [
        result,
        r#"{"type":"TOOL","created_at":2000}"#,
        r#"{"type":"TOOL","created_at":2000,"tool_call_id":"one"}"#,
    ] {
        for valid in brain_and_cascade(&[planner, step]) {
            let EvidenceValue::Complete(tools) = valid.tools else {
                panic!("an earlier planner call explains {step}");
            };
            assert_eq!(tools.by_name["view_file"].calls, 1);
        }
    }
    for steps in [
        &[r#"{"type":"TOOL"}"#, deploy][..],
        &[planner, result, result, deploy],
        &[planner, r#"{"type":"TOOL","toolCallId":"other"}"#, deploy],
        &[planner, r#"{"type":"TOOL","tool_call_id":7}"#, deploy],
        &[planner, r#"{"type":"RUN_COMMAND"}"#, deploy],
        &[
            planner,
            r#"{"type":"USER_INPUT","content":"next"}"#,
            result,
            deploy,
        ],
    ] {
        for partial in brain_and_cascade(steps) {
            assert_eq!(partial.diagnostics.records_unusable, 1, "{steps:?}");
            let EvidenceValue::Partial { observed, .. } = partial.tools else {
                panic!("unmatched results must block absence claims for {steps:?}");
            };
            assert_eq!(observed.by_name["deploy"].calls, 1);
        }
    }
}

#[test]
fn missing_call_name_does_not_shift_later_call_ids() {
    let planner =
        r#"{"type":"PLANNER_RESPONSE","tool_calls":[{"id":"bad"},{"id":"good","name":"deploy"}]}"#;
    for result in brain_and_cascade(&[planner, r#"{"type":"TOOL","tool_call_id":"good"}"#]) {
        assert_eq!(result.diagnostics.records_unusable, 1);
        let EvidenceValue::Partial { observed, .. } = result.tools else {
            panic!("the nameless call must block complete evidence");
        };
        assert_eq!(observed.by_name["deploy"].calls, 1);
    }
}

#[test]
fn resource_tool_calls_remain_unclassified_without_resource_metadata() {
    let input = input(RawSource::Jsonl(
        include_str!("fixtures/antigravity_characterization/unclassified_resource_calls.jsonl")
            .to_owned(),
    ));
    let evidence = evidence(&input);
    let tools = match evidence.tools {
        EvidenceValue::Complete(tools)
        | EvidenceValue::Partial {
            observed: tools, ..
        } => tools,
        EvidenceValue::Unsupported => panic!("antigravity tool evidence must be available"),
    };

    assert_eq!(tools.by_name.len(), 5);
    assert!(
        tools
            .by_name
            .values()
            .all(|tool| tool.calls == 1 && tool.class == ToolClass::Unclassified)
    );
}

#[test]
fn antigravity_brain_content_reaches_the_shared_private_turn_content_path() {
    let input = input(RawSource::Jsonl(
        include_str!("fixtures/antigravity_characterization/ignored_instructions_content.jsonl")
            .to_owned(),
    ));
    let store = MemoryTurnRowStore::new("antigravity", "synthetic");
    let mut rows = TurnRowSink::new(
        Arc::clone(&store) as Arc<dyn TurnRowStore>,
        "synthetic",
        None,
    );
    reader_for("antigravity").visit(&input, &mut rows).unwrap();

    let key = TurnSessionKey {
        environment_key: "native",
        agent: "antigravity",
        session_id: "synthetic",
    };
    let content = store.with_connection(|connection| {
        query_turn_content(connection, &key, &FenceScope::single(1)).unwrap()
    });
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.text == "ANTIGRAVITY-USER")
    );
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.text.contains("focused tests passed"))
    );
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.kind.as_str() == "tool_input")
    );
    assert!(content.parts.iter().all(|part| {
        part.part.text != "test result: ok" || part.part.kind.as_str() != "user_text"
    }));
    assert!(
        content
            .parts
            .iter()
            .any(|part| part.part.kind.as_str() == "thinking")
    );
}

#[test]
fn recorded_proposals_tasks_and_user_corrections_keep_order_and_authority() {
    use antiburn_local::analysis::{ContentAuthority, ContentKind};

    let input = input(RawSource::Jsonl(
        include_str!("fixtures/antigravity_characterization/scope_records.jsonl").into(),
    ));
    let parts = content_parts(&input);
    assert_eq!(parts.len(), 6);
    assert_eq!(parts[0].authority, ContentAuthority::User);
    assert!(
        parts[0]
            .text
            .contains("Keep the database schema unchanged.")
    );
    assert_eq!(parts[1].authority, ContentAuthority::Assistant);
    assert!(parts[1].text.starts_with("Proposed work:"));
    assert_eq!(parts[2].kind, ContentKind::ToolInput);
    assert_eq!(parts[2].authority, ContentAuthority::Assistant);
    let args: serde_json::Value = serde_json::from_str(&parts[2].text).unwrap();
    assert_eq!(
        args["CodeContent"],
        "# Tasks\n\n- [ ] Update the parser\n- [ ] Run focused tests\n"
    );
    assert_eq!(parts[2].tool_call_id, None);
    assert_eq!(parts[3].authority, ContentAuthority::Tool);
    assert_eq!(parts[3].tool_call_id, None);
    assert_eq!(parts[4].authority, ContentAuthority::User);
    assert_eq!(
        parts[4].text,
        "Proceed with the parser change only. Do not change discovery."
    );
    assert_eq!(parts[5].authority, ContentAuthority::User);
    assert_eq!(
        parts[5].text,
        "Actually, reject that proposal. Investigate first."
    );
    assert!(
        parts
            .iter()
            .all(|part| part.metadata.user_answers.is_empty()
                && part.metadata.plan_references.is_empty())
    );
}

#[test]
fn accepted_user_fields_retain_conditions_and_repeated_text() {
    let step = r#"{"type":"USER_INPUT","content":"Do not change the schema.","userInput":{"userResponse":"Proceed only after tests pass.","items":[{"text":"Do not change the schema."},{"text":"Actually, investigate first."}]}}"#;
    for source in [step.to_owned(), format!("{{\"steps\":[{step}]}}")] {
        let parts = content_parts(&input(RawSource::Jsonl(source)));
        assert_eq!(
            parts
                .iter()
                .map(|part| part.text.as_str())
                .collect::<Vec<_>>(),
            [
                "Proceed only after tests pass.",
                "Do not change the schema.",
                "Do not change the schema.",
                "Actually, investigate first.",
            ]
        );
        assert!(
            parts
                .iter()
                .all(|part| part.authority == antiburn_local::analysis::ContentAuthority::Unknown)
        );
    }
}

#[test]
fn brain_human_authority_requires_pinned_explicit_source_and_scalar_content() {
    use antiburn_local::analysis::{ContentAuthority, ContentKind, Role};

    for (source, expected) in [
        (
            Some(serde_json::json!("USER_EXPLICIT")),
            ContentAuthority::User,
        ),
        (Some(serde_json::json!("SYSTEM")), ContentAuthority::Unknown),
        (Some(serde_json::json!("MODEL")), ContentAuthority::Unknown),
        (Some(serde_json::json!("FUTURE")), ContentAuthority::Unknown),
        (
            Some(serde_json::json!("user_explicit")),
            ContentAuthority::Unknown,
        ),
        (Some(serde_json::json!(null)), ContentAuthority::Unknown),
        (
            Some(serde_json::json!(["USER_EXPLICIT", "SYSTEM"])),
            ContentAuthority::Unknown,
        ),
        (None, ContentAuthority::Unknown),
    ] {
        let mut record = serde_json::json!({
            "type": "USER_INPUT", "created_at": 1000,
            "content": "Proceed only after tests pass. Do not change the schema.",
        });
        if let Some(source) = source {
            record["source"] = source;
        }
        let input = input(RawSource::Jsonl(record.to_string()));
        let parts = content_parts(&input);
        assert_eq!(parts.len(), 1, "{record}");
        assert_eq!(parts[0].text, record["content"].as_str().unwrap());
        assert_eq!(parts[0].kind, ContentKind::UserText);
        assert_eq!(parts[0].authority, expected, "{record}");
        assert!(parts[0].metadata.user_answers.is_empty());
        assert!(parts[0].metadata.plan_references.is_empty());
        let session = reader_for("antigravity").normalize(&input).unwrap();
        assert_eq!(session.events.len(), 1);
        assert_eq!(session.events[0].role, Role::User);
        assert_eq!(session.events[0].ts_ms, Some(1_000_000));
        assert_eq!(
            matches!(evidence(&input).coverage, EvidenceCoverage::Partial(_)),
            expected != ContentAuthority::User,
            "{record}"
        );
    }
}

#[test]
fn unpinned_nested_user_fields_never_inherit_explicit_scalar_authority() {
    use antiburn_local::analysis::ContentAuthority;

    let record = serde_json::json!({
        "type": "USER_INPUT", "source": "USER_EXPLICIT", "created_at": 1000,
        "content": "Investigate first.",
        "userInput": {
            "userResponse": "Proceed",
            "items": [{"text": "Approve the plan"}],
        },
    });
    let session_input = input(RawSource::Jsonl(record.to_string()));
    let parts = content_parts(&session_input);
    assert_eq!(
        parts
            .iter()
            .map(|part| part.text.as_str())
            .collect::<Vec<_>>(),
        ["Proceed", "Investigate first.", "Approve the plan"]
    );
    assert_eq!(
        parts.iter().map(|part| part.authority).collect::<Vec<_>>(),
        [
            ContentAuthority::Unknown,
            ContentAuthority::User,
            ContentAuthority::Unknown
        ]
    );
    assert!(
        parts
            .iter()
            .all(|part| part.metadata.user_answers.is_empty()
                && part.metadata.plan_references.is_empty())
    );
    assert!(matches!(
        evidence(&session_input).coverage,
        EvidenceCoverage::Partial(_)
    ));

    for kind in ["USER_INPUT", "CORTEX_STEP_TYPE_USER_INPUT"] {
        let mut nested_only = record.clone();
        nested_only["type"] = serde_json::json!(kind);
        nested_only.as_object_mut().unwrap().remove("content");
        for source in [
            nested_only.to_string(),
            format!("{{\"steps\":[{nested_only}]}}"),
        ] {
            let input = input(RawSource::Jsonl(source));
            let parts = content_parts(&input);
            assert_eq!(parts.len(), 2);
            assert!(
                parts
                    .iter()
                    .all(|part| part.authority == ContentAuthority::Unknown)
            );
            assert!(
                parts
                    .iter()
                    .all(|part| part.metadata.user_answers.is_empty()
                        && part.metadata.plan_references.is_empty())
            );
            assert!(matches!(
                evidence(&input).coverage,
                EvidenceCoverage::Partial(_)
            ));
        }
    }
}

#[test]
fn brain_source_provenance_does_not_establish_cascade_human_authority() {
    let input = input(RawSource::Jsonl(r#"{"steps":[{"type":"USER_INPUT","source":"USER_EXPLICIT","created_at":1000,"content":"Proceed"}]}"#.into()));
    let parts = content_parts(&input);
    assert_eq!(parts.len(), 1);
    assert_eq!(parts[0].text, "Proceed");
    assert_eq!(
        parts[0].authority,
        antiburn_local::analysis::ContentAuthority::Unknown
    );
    assert!(matches!(
        evidence(&input).coverage,
        EvidenceCoverage::Partial(_)
    ));
}

#[test]
fn optional_native_call_ids_are_preserved_without_invented_joins() {
    let parts = content_parts(&input(RawSource::Jsonl(concat!(
        "{\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{\"id\":\"recorded-call\",\"name\":\"view_file\",\"args\":{\"AbsolutePath\":\"/synthetic/plan.md\"}},{\"name\":\"view_file\",\"args\":{\"AbsolutePath\":\"/synthetic/task.md\"}}]}\n",
        "{\"type\":\"VIEW_FILE\",\"tool_call_id\":\"recorded-call\",\"content\":\"# Proposed work\"}\n"
    ).into())));
    assert_eq!(parts[0].tool_call_id.as_deref(), Some("recorded-call"));
    assert_eq!(parts[1].tool_call_id, None);
    assert_eq!(parts[2].tool_call_id.as_deref(), Some("recorded-call"));
    assert_eq!(
        parts[2].authority,
        antiburn_local::analysis::ContentAuthority::Tool
    );
    assert!(parts[2].metadata.plan_references.is_empty());
}

#[test]
fn notification_policy_and_unproven_review_fields_do_not_grant_approval() {
    let parts = content_parts(&input(RawSource::Jsonl(concat!(
        "{\"type\":\"PLANNER_RESPONSE\",\"tool_calls\":[{\"name\":\"notify_user\",\"args\":{\"Message\":\"Review requested\",\"PathsToReview\":[\"/synthetic/implementation_plan.md\"]}}]}\n",
        "{\"type\":\"TOOL\",\"content\":\"Notification delivered. approved\"}\n",
        "{\"type\":\"SETTINGS\",\"content\":\"Always Proceed\"}\n",
        "{\"type\":\"USER_INPUT\",\"review\":{\"proceed\":true,\"comments\":[\"approved\"],\"version\":1}}\n"
    ).into())));
    assert_eq!(parts.len(), 3);
    assert!(
        parts
            .iter()
            .all(|part| part.authority != antiburn_local::analysis::ContentAuthority::User)
    );
    assert!(
        parts
            .iter()
            .all(|part| part.metadata.user_answers.is_empty()
                && part.metadata.plan_references.is_empty())
    );
}

#[test]
fn missing_wrong_owner_and_stale_plan_companions_supply_no_historical_approval() {
    for status in ["missing", "wrong-owner", "stale-plan"] {
        let (directory, mut input) = database(false, false, false, false);
        let brain = directory.path().join("brain/synthetic");
        std::fs::create_dir_all(&brain).unwrap();
        if status == "wrong-owner" {
            let logs = directory.path().join("brain/other/.system_generated/logs");
            std::fs::create_dir_all(&logs).unwrap();
            std::fs::write(
                logs.join("transcript.jsonl"),
                "{\"type\":\"USER_INPUT\",\"content\":\"Proceed\"}\n",
            )
            .unwrap();
            input.session_id = "other".into();
        } else if status == "stale-plan" {
            std::fs::write(
                brain.join("implementation_plan.md"),
                "# Current unreviewed revision\nChange the schema.\n",
            )
            .unwrap();
            std::fs::write(
                brain.join("implementation_plan.md.metadata.json"),
                "{\"unproven_review\":\"approved\",\"unproven_version\":1}",
            )
            .unwrap();
        }
        assert!(content_parts(&input).is_empty(), "{status}");
        let session = reader_for("antigravity").normalize(&input).unwrap();
        assert_eq!(session.events.len(), 1);
        assert_eq!(session.events[0].usage.input_tokens, 10);
    }
}

#[test]
fn unsupported_sqlite_versions_do_not_admit_companion_review_text() {
    for version in [0, 2] {
        let (_directory, input) = database(true, false, false, false);
        let RawSource::Sqlite(path) = &input.source else {
            unreachable!()
        };
        Connection::open(path)
            .unwrap()
            .pragma_update(None, "user_version", version)
            .unwrap();
        let error = reader_for("antigravity").normalize(&input).unwrap_err();
        assert!(format!("{error:#}").contains(&format!("unsupported user_version {version}")));
    }
}
