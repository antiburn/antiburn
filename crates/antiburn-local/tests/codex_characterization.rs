use std::collections::BTreeSet;
use std::fs;
use std::io::{Read, Write};
use std::path::PathBuf;
use std::sync::Arc;

use antiburn_local::analysis::{
    AppendOnlyGuarantee, CompositeSink, CoverageReason, EvidenceCoverage, EvidenceSource,
    EvidenceValue, FAST_SPEED_KEY, MemoryTurnRowStore, NormalizedSession, PartialReason,
    ProviderIncidentKind, QuotaHitSeverity, QuotaLimitKind, RawSource, RecordCoverage,
    SessionCollector, SessionEvidence, SessionEvidenceAccumulator, SessionInput,
    SessionMetricsAccumulator, SourceCapabilities, SourceClaim, SourceKind, TurnContent,
    TurnCounts, TurnFacts, TurnRowSink, TurnRowStore, VisitOutcome, analyze_sources_with,
    append_only_guarantee, normalize_source, reader_for,
};
use antiburn_local::discovery::source_version::{
    FINGERPRINT_HEAD_BYTES, FingerprintInputs, SourceStat, head_hash_of,
};
use antiburn_local::insights::{
    BadgeId, BadgeStatus, CoverageCounts, DetectorId, DetectorStatus, EfficiencyReportAccumulator,
    ReportCatalogs, ReportContext, ReportWindow, clean_facts_complete, eligible, session_badges,
};
use serde_json::{Value, json};

#[path = "support/private_content.rs"]
mod private_content;
use private_content::{
    collect_private_message_content, collect_private_strings, collect_tool_private_input,
};

#[path = "support/pricing.rs"]
mod pricing;

#[path = "support/codex_scope.rs"]
mod codex_scope;

fn fixture(name: &str) -> &'static str {
    pricing::install();
    match name {
        "records_all_kinds" => {
            include_str!("fixtures/codex_characterization/records_all_kinds.jsonl")
        }
        "malformed_between_valid" => {
            include_str!("fixtures/codex_characterization/malformed_between_valid.jsonl")
        }
        "unrecognized_type" => {
            include_str!("fixtures/codex_characterization/unrecognized_type.jsonl")
        }
        "absent_model_and_effort" => {
            include_str!("fixtures/codex_characterization/absent_model_and_effort.jsonl")
        }
        "resolved_fork" => include_str!("fixtures/codex_characterization/resolved_fork.jsonl"),
        "fork_developer_lookbehind" => {
            include_str!("fixtures/codex_characterization/fork_developer_lookbehind.jsonl")
        }
        "fork_disputed_window" => {
            include_str!("fixtures/codex_characterization/fork_disputed_window.jsonl")
        }
        "unresolved_fork" => {
            include_str!("fixtures/codex_characterization/unresolved_fork.jsonl")
        }
        "incomplete_final_record" => {
            include_str!("fixtures/codex_characterization/incomplete_final_record.jsonl")
        }
        "service_tier_priority" => {
            include_str!("fixtures/codex_characterization/service_tier_priority.jsonl")
        }
        "service_tier_absent" => {
            include_str!("fixtures/codex_characterization/service_tier_absent.jsonl")
        }
        "spawn_agent" => include_str!("fixtures/codex_characterization/spawn_agent.jsonl"),
        "item_completed_echo" => {
            include_str!("fixtures/codex_characterization/item_completed_echo.jsonl")
        }
        "inert_unknown_event" => {
            include_str!("fixtures/codex_characterization/inert_unknown_event.jsonl")
        }
        "unknown_event_with_usage" => {
            include_str!("fixtures/codex_characterization/unknown_event_with_usage.jsonl")
        }
        "unknown_event_with_tool_shape" => {
            include_str!("fixtures/codex_characterization/unknown_event_with_tool_shape.jsonl")
        }
        "token_count_without_usage" => {
            include_str!("fixtures/codex_characterization/token_count_without_usage.jsonl")
        }
        "session_overdepth_finding" => {
            include_str!("fixtures/codex_characterization/session_overdepth_finding.jsonl")
        }
        "model_overthinking_finding" => {
            include_str!("fixtures/codex_characterization/model_overthinking_finding.jsonl")
        }
        "context_reread" => {
            include_str!("fixtures/codex_characterization/context_reread.jsonl")
        }
        "cache_write_tokens" => {
            include_str!("fixtures/codex_characterization/cache_write_tokens.jsonl")
        }
        "collab_agent_records" => {
            include_str!("fixtures/codex_characterization/collab_agent_records.jsonl")
        }
        "task_complete_errors" => {
            include_str!("fixtures/codex_characterization/task_complete_errors.jsonl")
        }
        "reverted_fork" => include_str!("fixtures/codex_characterization/reverted_fork.jsonl"),
        "eventless_protocol_records" => {
            include_str!("fixtures/codex_characterization/eventless_protocol_records.jsonl")
        }
        "response_item_native_shapes" => {
            include_str!("fixtures/codex_characterization/response_item_native_shapes.jsonl")
        }
        _ => panic!("unknown Codex characterization fixture: {name}"),
    }
}

fn fixture_names() -> [&'static str; 26] {
    [
        "records_all_kinds",
        "malformed_between_valid",
        "unrecognized_type",
        "absent_model_and_effort",
        "resolved_fork",
        "fork_developer_lookbehind",
        "fork_disputed_window",
        "unresolved_fork",
        "incomplete_final_record",
        "service_tier_priority",
        "service_tier_absent",
        "spawn_agent",
        "item_completed_echo",
        "inert_unknown_event",
        "unknown_event_with_usage",
        "unknown_event_with_tool_shape",
        "token_count_without_usage",
        "session_overdepth_finding",
        "model_overthinking_finding",
        "context_reread",
        "cache_write_tokens",
        "collab_agent_records",
        "task_complete_errors",
        "reverted_fork",
        "eventless_protocol_records",
        "response_item_native_shapes",
    ]
}

#[derive(Default)]
struct ContentCapturingSink {
    contents: Vec<TurnContent>,
}

impl antiburn_local::analysis::RecordSink for ContentCapturingSink {
    fn record(&mut self, record: antiburn_local::analysis::NormalizedRecord) {
        if let antiburn_local::analysis::NormalizedRecord::TurnContent(content) = record {
            self.contents.push(*content);
        }
    }

    fn finish(&mut self, _summary: antiburn_local::analysis::SessionSummary) {}
}

#[derive(Default)]
struct NativeResultCapturingSink {
    results: Vec<antiburn_local::analysis::ToolResultObservation>,
}

impl antiburn_local::analysis::RecordSink for NativeResultCapturingSink {
    fn record(&mut self, record: antiburn_local::analysis::NormalizedRecord) {
        if let antiburn_local::analysis::NormalizedRecord::ToolResult(result) = record {
            self.results.push(*result);
        }
    }

    fn finish(&mut self, _summary: antiburn_local::analysis::SessionSummary) {}
}

#[test]
fn native_results_preserve_call_links_output_order_and_host_status() {
    use antiburn_local::analysis::{
        SourceFormat, ToolResultCompleteness as Completeness, ToolResultPosition as Position,
        ToolResultStatus as Status,
    };

    let input = input("response_item_native_shapes");
    let mut sink = NativeResultCapturingSink::default();
    reader_for("codex")
        .visit(&input, &mut sink)
        .expect("native-shape fixture must stream");

    assert_eq!(sink.results.len(), 6);
    let command = &sink.results[0];
    assert_eq!(command.source_format, SourceFormat::CodexRolloutJsonl);
    assert_eq!(command.session_id, "response_item_native_shapes");
    assert_eq!(command.call_id.as_deref(), Some("fn-exact-1"));
    assert_eq!(command.tool_name.as_deref(), Some("exec_command"));
    assert!(command.tool_category.is_some());
    assert_eq!(command.arguments, Some(json!({"cmd":"printf synthetic"})));
    assert_eq!(command.content.as_deref(), Some("synthetic command output"));
    assert_eq!(command.status, Status::Unknown);
    assert!(command.finality);
    assert_eq!(command.completeness, Completeness::Complete);
    assert_eq!(
        command.position,
        Position::Jsonl {
            record_index: 5,
            item_index: 0
        }
    );

    let custom = &sink.results[1];
    assert_eq!(custom.call_id.as_deref(), Some("custom-exact-2"));
    assert_eq!(custom.tool_name.as_deref(), Some("exec"));
    assert_eq!(
        custom.arguments,
        Some(json!(
            "tools.apply_patch(\"*** Begin Patch\\n*** Add File: synthetic.txt\\n+synthetic body\\n*** End Patch\")"
        ))
    );
    assert_eq!(custom.content.as_deref(), Some("synthetic patch result"));
    assert_eq!(custom.completeness, Completeness::Complete);
    assert_eq!(
        custom.position,
        Position::Jsonl {
            record_index: 7,
            item_index: 0
        }
    );

    let search = &sink.results[2];
    assert_eq!(search.call_id.as_deref(), Some("search-exact-4"));
    assert_eq!(search.tool_name.as_deref(), Some("tool_search"));
    assert_eq!(
        search.arguments,
        Some(json!({"query":"synthetic tool query"}))
    );
    assert_eq!(search.content.as_deref(), Some("synthetic tool result"));
    assert_eq!(search.completeness, Completeness::Complete);
    assert_eq!(
        search.position,
        Position::Jsonl {
            record_index: 10,
            item_index: 0
        }
    );

    let web = &sink.results[3];
    assert_eq!(web.call_id.as_deref(), Some("web-exact-5"));
    assert_eq!(web.tool_name.as_deref(), Some("web_search"));
    assert_eq!(web.arguments, Some(json!({"query":"synthetic web query"})));
    assert_eq!(web.content.as_deref(), Some("synthetic web result"));
    assert_eq!(web.completeness, Completeness::Complete);
    assert_eq!(
        web.position,
        Position::Jsonl {
            record_index: 12,
            item_index: 0
        }
    );

    let calendar = &sink.results[4];
    assert_eq!(calendar.call_id.as_deref(), Some("mcp-object-6"));
    assert_eq!(calendar.tool_name.as_deref(), Some("mcp__Calendar__read"));
    assert_eq!(
        calendar.content.as_deref(),
        Some("synthetic calendar result")
    );
    assert_eq!(calendar.completeness, Completeness::Complete);
    assert_eq!(
        calendar.position,
        Position::Jsonl {
            record_index: 17,
            item_index: 0
        }
    );

    let nested = &sink.results[5];
    assert_eq!(nested.call_id.as_deref(), Some("fn-object-7"));
    assert_eq!(
        nested.arguments,
        Some(json!({"cmd":"printf nested-object","workdir":"/synthetic"}))
    );
    assert_eq!(
        nested.position,
        Position::Jsonl {
            record_index: 19,
            item_index: 0
        }
    );
    assert_eq!(nested.completeness, Completeness::Complete);

    let missing_input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "missing-native-result-content".to_owned(),
        source: RawSource::Jsonl(
            concat!(
                r#"{"timestamp":"2026-10-14T00:00:00Z","type":"response_item","payload":{"type":"function_call_output","call_id":"unknown-call"}}"#,
                "\n",
                r#"{"timestamp":"2026-10-14T00:00:01Z","type":"response_item","payload":{"type":"function_call","name":"exec_command","arguments":"{\"cmd\":\"cargo test\"}","call_id":"call-status"}}"#,
                "\n",
                r#"{"timestamp":"2026-10-14T00:00:02Z","type":"response_item","payload":{"type":"function_call_output","call_id":"call-status","status":"failed","output":"the command text says success"}}"#,
            )
            .to_owned(),
        ),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let mut missing_sink = NativeResultCapturingSink::default();
    reader_for("codex")
        .visit(&missing_input, &mut missing_sink)
        .expect("missing-result fixture must stream");
    assert_eq!(missing_sink.results.len(), 2);
    assert_eq!(missing_sink.results[0].content, None);
    assert_eq!(missing_sink.results[0].status, Status::Unknown);
    assert_eq!(
        missing_sink.results[0].completeness,
        Completeness::Incomplete
    );
    assert_eq!(
        missing_sink.results[1].content.as_deref(),
        Some("the command text says success")
    );
    assert_eq!(missing_sink.results[1].status, Status::Error);
    assert_eq!(missing_sink.results[1].completeness, Completeness::Complete);
}

#[test]
fn completed_items_emit_native_results_with_item_identity_and_terminal_status() {
    use antiburn_local::analysis::{
        SourceFormat, ToolResultCompleteness as Completeness, ToolResultPosition as Position,
        ToolResultStatus as Status,
    };

    let input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "synthetic-root".to_owned(),
        source: RawSource::Jsonl(
            include_str!("fixtures/codex_characterization/paginated_completed.jsonl").to_owned(),
        ),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let mut sink = NativeResultCapturingSink::default();
    reader_for("codex")
        .visit(&input, &mut sink)
        .expect("completed-item fixture must stream");

    assert_eq!(sink.results.len(), 3);
    let edit = &sink.results[0];
    assert_eq!(edit.source_format, SourceFormat::CodexRolloutJsonl);
    assert_eq!(edit.session_id, "synthetic-root");
    assert_eq!(edit.record_id.as_deref(), Some("edit-1"));
    assert_eq!(edit.call_id.as_deref(), Some("edit-1"));
    assert_eq!(edit.result_id.as_deref(), Some("edit-1"));
    assert_eq!(edit.tool_name.as_deref(), Some("apply_patch"));
    assert_eq!(edit.content.as_deref(), Some("Updated sample.py\n"));
    assert_eq!(edit.status, Status::Success);
    assert_eq!(edit.completeness, Completeness::Complete);
    assert_eq!(
        edit.position,
        Position::Jsonl {
            record_index: 6,
            item_index: 0
        }
    );

    let failed_command = &sink.results[1];
    assert_eq!(failed_command.record_id.as_deref(), Some("test-1"));
    assert_eq!(failed_command.call_id.as_deref(), Some("test-1"));
    assert_eq!(failed_command.tool_name.as_deref(), Some("exec_command"));
    assert_eq!(
        failed_command.content.as_deref(),
        Some("FAILED (failures=1)\n")
    );
    assert_eq!(failed_command.status, Status::Error);
    assert_eq!(failed_command.completeness, Completeness::Complete);
    assert_eq!(
        failed_command.position,
        Position::Jsonl {
            record_index: 7,
            item_index: 0
        }
    );

    let read = &sink.results[2];
    assert_eq!(read.record_id.as_deref(), Some("read-1"));
    assert_eq!(read.call_id.as_deref(), Some("read-1"));
    assert_eq!(read.content.as_deref(), Some("     2\t    return 7\n"));
    assert_eq!(read.status, Status::Success);
    assert_eq!(read.completeness, Completeness::Complete);
    assert_eq!(
        read.position,
        Position::Jsonl {
            record_index: 8,
            item_index: 0
        }
    );
}

#[test]
fn response_item_native_shapes_preserve_authority_inputs_and_exact_result_joins() {
    use antiburn_local::analysis::{ContentAuthority, ContentKind};

    let input = input("response_item_native_shapes");
    let mut sink = ContentCapturingSink::default();
    reader_for("codex")
        .visit(&input, &mut sink)
        .expect("native-shape fixture must stream");

    let mut observed = Vec::new();
    for content in &sink.contents {
        for part in &content.parts {
            observed.push((
                part.kind,
                part.authority,
                part.text.as_str(),
                part.tool_name.as_deref(),
                part.tool_call_id.as_deref(),
            ));
        }
    }
    assert_eq!(
        observed,
        vec![
            (
                ContentKind::UserText,
                ContentAuthority::User,
                "synthetic user text",
                None,
                None
            ),
            (
                ContentKind::AssistantText,
                ContentAuthority::Assistant,
                "synthetic assistant text",
                None,
                None
            ),
            (
                ContentKind::UserText,
                ContentAuthority::System,
                "synthetic system policy",
                None,
                None
            ),
            (
                ContentKind::UserText,
                ContentAuthority::Developer,
                "synthetic developer policy",
                None,
                None
            ),
            (
                ContentKind::ToolInput,
                ContentAuthority::Assistant,
                "{\"cmd\":\"printf synthetic\"}",
                Some("exec_command"),
                Some("fn-exact-1")
            ),
            (
                ContentKind::ToolResult,
                ContentAuthority::Tool,
                "synthetic command output",
                Some("exec_command"),
                Some("fn-exact-1")
            ),
            (
                ContentKind::ToolInput,
                ContentAuthority::Assistant,
                "tools.apply_patch(\"*** Begin Patch\\n*** Add File: synthetic.txt\\n+synthetic body\\n*** End Patch\")",
                Some("exec"),
                Some("custom-exact-2")
            ),
            (
                ContentKind::ToolResult,
                ContentAuthority::Tool,
                "synthetic patch result",
                Some("exec"),
                Some("custom-exact-2")
            ),
            (
                ContentKind::ToolResult,
                ContentAuthority::Tool,
                "synthetic tool result",
                None,
                Some("search-exact-4")
            ),
            (
                ContentKind::ToolInput,
                ContentAuthority::Assistant,
                r#"{"query":{"range":{"end":"synthetic-end","start":"synthetic-start"}}}"#,
                Some("mcp__Calendar__read"),
                Some("mcp-object-6")
            ),
            (
                ContentKind::ToolResult,
                ContentAuthority::Tool,
                "synthetic calendar result",
                Some("mcp__Calendar__read"),
                Some("mcp-object-6")
            ),
            (
                ContentKind::ToolInput,
                ContentAuthority::Assistant,
                r#"{"cmd":"printf nested-object","workdir":"/synthetic"}"#,
                Some("exec_command"),
                Some("fn-object-7")
            ),
            (
                ContentKind::ToolResult,
                ContentAuthority::Tool,
                "synthetic nested command output",
                Some("exec_command"),
                Some("fn-object-7")
            ),
        ]
    );

    let (_, _, normalized) = collect(&input);
    assert_eq!(normalized.events.len(), 17);
    assert_eq!(
        normalized.events[0].role,
        antiburn_local::analysis::Role::User
    );
    assert_eq!(
        normalized.events[1].role,
        antiburn_local::analysis::Role::Assistant
    );
    assert_eq!(
        normalized.events[2].role,
        antiburn_local::analysis::Role::System
    );
    assert_eq!(
        normalized.events[3].role,
        antiburn_local::analysis::Role::System
    );
    assert_eq!(normalized.events[4].tools[0].name, "exec_command");
    assert_eq!(normalized.events[6].tools[0].name, "apply_patch");
    assert_eq!(normalized.events[8].tools[0].name, "local_shell");
    assert_eq!(normalized.events[9].tools[0].name, "tool_search");
    assert_eq!(normalized.events[11].tools[0].name, "web_search");
    assert_eq!(normalized.events[13].tools[0].name, "mcp__Calendar__read");
    assert_eq!(normalized.events[15].tools[0].name, "exec_command");
    assert_eq!(
        normalized
            .events
            .iter()
            .filter(|event| event.is_compaction_boundary)
            .count(),
        1
    );
}

#[test]
fn native_calls_without_captured_content_remain_unavailable() {
    let input = input("response_item_native_shapes");
    let mut sink = ContentCapturingSink::default();
    reader_for("codex")
        .visit(&input, &mut sink)
        .expect("native-shape fixture must stream");

    let all_text = sink
        .contents
        .iter()
        .flat_map(|content| &content.parts)
        .map(|part| part.text.as_str())
        .collect::<Vec<_>>();
    for unavailable in [
        "synthetic shell",
        "synthetic tool query",
        "synthetic web query",
    ] {
        assert!(!all_text.contains(&unavailable));
    }
    assert!(all_text.contains(&"synthetic tool result"));
    assert!(!all_text.contains(&"synthetic web result"));
}

fn input(name: &str) -> SessionInput {
    SessionInput {
        agent: "codex".to_owned(),
        session_id: name.to_owned(),
        source: RawSource::Jsonl(fixture(name).to_owned()),
        fork_parent_session_id: None,
        source_format: Default::default(),
    }
}

fn collect(input: &SessionInput) -> (RecordCoverage, BTreeSet<PartialReason>, NormalizedSession) {
    let mut collector = SessionCollector::new(input.agent.clone(), input.session_id.clone());
    reader_for("codex")
        .visit(input, &mut collector)
        .expect("Codex fixture must stream");
    let coverage = collector.coverage();
    let reasons = collector.partial_reasons().clone();
    let session = collector.into_session().expect("Codex stream must finish");
    (coverage, reasons, session)
}

fn composite(input: &SessionInput) -> (SessionEvidence, SessionMetricsAccumulator) {
    let metrics = SessionMetricsAccumulator::new(input.agent.clone(), input.session_id.clone());
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: input.agent.clone(),
        session_id: input.session_id.clone(),
        kind: SourceKind::from(&input.source),
        capabilities: SourceCapabilities::codex(),
    });
    let store = MemoryTurnRowStore::new(input.agent.clone(), input.session_id.clone());
    let turn_rows = TurnRowSink::new(
        Arc::clone(&store) as Arc<dyn TurnRowStore>,
        input.session_id.clone(),
        None,
    );
    let mut sink = CompositeSink::with_turn_rows(metrics, evidence, turn_rows);
    let outcome = reader_for("codex")
        .visit(input, &mut sink)
        .expect("Codex fixture must stream");
    sink.observe_source_outcome(outcome);
    let evidence = sink.evidence().expect("Codex evidence must publish");
    let (metrics, _evidence_accumulator) = sink.into_parts().expect("Codex metrics must publish");
    (evidence, metrics)
}

fn provider_input(records: Vec<Value>) -> SessionInput {
    SessionInput {
        agent: "codex".to_owned(),
        session_id: "provider-controls".to_owned(),
        source: RawSource::Jsonl(
            records
                .into_iter()
                .enumerate()
                .map(|(index, mut record)| {
                    record["timestamp"] = json!(format!("2026-08-05T10:00:{index:02}Z"));
                    record.to_string() + "\n"
                })
                .collect(),
        ),
        fork_parent_session_id: None,
        source_format: Default::default(),
    }
}

fn provider_usage() -> Value {
    json!({"type":"event_msg","payload":{"type":"token_count","info":{
        "last_token_usage":{"input_tokens":300,"output_tokens":40}
    }}})
}

#[test]
fn provider_routes_from_the_reader_fail_closed_for_custom_and_invalid_providers() {
    use antiburn_local::model_catalog::{
        ModelCatalog, ReviewedModelCatalog, Support, model_control_target,
    };

    for provider in [
        None,
        Some(json!("openai")),
        Some(json!("custom")),
        Some(json!("azure")),
        Some(Value::Null),
        Some(json!("")),
        Some(json!(42)),
        Some(json!("openai".to_owned() + &"x".repeat(4096))),
    ] {
        let mut meta = json!({"type":"session_meta","payload":{}});
        if let Some(provider) = &provider {
            meta["payload"]["model_provider"] = provider.clone();
        }
        let input = provider_input(vec![
            meta,
            json!({"type":"turn_context","payload":{"model":"gpt-5.6","effort":"high"}}),
            provider_usage(),
        ]);
        let (_, _, streamed) = collect(&input);
        let legacy = reader_for("codex").normalize(&input).unwrap();
        assert_eq!(streamed.events, legacy.events);
        let (evidence, _) = composite(&input);
        let EvidenceValue::Complete(models) = &evidence.models else {
            panic!("provider evidence must be complete");
        };
        assert_eq!(models.control_observations.len(), 1);
        let observation = &models.control_observations[0];
        let default_route = provider.is_none() || provider == Some(json!("openai"));
        if provider == Some(json!("openai")) {
            assert_eq!(observation.provider.as_deref(), Some("openai"));
            assert_eq!(observation.api.as_deref(), Some("responses"));
        } else {
            assert!(observation.api.is_none());
        }
        if !default_route {
            assert!(observation.provider.is_some());
        }
        let target = model_control_target(
            "codex",
            observation.provider.as_deref(),
            observation.api.as_deref(),
            &observation.model,
        );
        assert_eq!(
            matches!(
                ReviewedModelCatalog::default().resolve(&target),
                Support::Supported(_)
            ),
            default_route,
            "unexpected catalog route for {provider:?}"
        );
    }
}

#[test]
fn configuration_updates_change_effort_for_subsequent_requests() {
    let usage = |tokens: u64| {
        let mut record = provider_usage();
        record["payload"]["info"]["last_token_usage"]["input_tokens"] = json!(tokens);
        record
    };
    let input = provider_input(vec![
        json!({"type":"turn_context","payload":{"model":"gpt-5.6","effort":"low"}}),
        usage(300),
        json!({"type":"response_item","ordinal":2,"metadata":{"client_authored":true},
            "payload":{"type":"configuration_update","reasoning":{"effort":"high"}}}),
        usage(400),
        json!({"type":"response_item","payload":{"type":"configuration_update",
            "reasoning":{"effort":"model-specific"}}}),
        usage(500),
    ]);
    let (coverage, reasons, streamed) = collect(&input);
    assert_eq!(coverage, RecordCoverage::Complete);
    assert!(reasons.is_empty());
    assert_eq!(
        streamed.events,
        reader_for("codex").normalize(&input).unwrap().events
    );
    assert_eq!(
        streamed
            .events
            .iter()
            .map(|event| event.thinking_mode.as_deref())
            .collect::<Vec<_>>(),
        [Some("low"), Some("high"), Some("model-specific")]
    );
    let (evidence, _) = composite(&input);
    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    assert!(evidence.diagnostics.unrecognized_types.is_empty());
}

#[test]
fn malformed_or_mixed_configuration_updates_keep_coverage_partial() {
    for reasoning in [
        json!({}),
        json!({"effort":null}),
        json!({"effort":" "}),
        json!({"effort":"high","usage":{"input_tokens":1}}),
    ] {
        let input = provider_input(vec![
            json!({"type":"turn_context","payload":{"model":"gpt-5.6","effort":"low"}}),
            json!({"type":"response_item","payload":{"type":"configuration_update","reasoning":reasoning}}),
            provider_usage(),
        ]);
        let (coverage, _, streamed) = collect(&input);
        assert_eq!(coverage, RecordCoverage::Partial);
        assert!(streamed.events[0].thinking_mode.is_none());
    }
}

#[test]
fn provider_effort_and_tier_changes_stay_on_their_own_requests() {
    let input = provider_input(vec![
        json!({"type":"session_meta","payload":{"model_provider":"openai"}}),
        json!({"type":"turn_context","payload":{"model":"gpt-5.6","effort":"high"}}),
        provider_usage(),
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{
            "model_provider_id":"custom","model":"gpt-5.6","reasoning_effort":"low","service_tier":"priority"
        }}}),
        provider_usage(),
        json!({"type":"event_msg","payload":{"type":"collab_agent_spawn_end","model":"child-model","reasoning_effort":"xhigh"}}),
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{
            "reasoning_effort":null,"service_tier":null
        }}}),
        provider_usage(),
        json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{
            "model_provider_id":"openai","reasoning_effort":"medium","service_tier":"default"
        }}}),
        provider_usage(),
    ]);
    let (_, _, streamed) = collect(&input);
    assert_eq!(
        streamed.events,
        reader_for("codex").normalize(&input).unwrap().events
    );
    assert_eq!(streamed.events.len(), 4);
    assert_eq!(streamed.events[2].provider.as_deref(), Some("custom"));
    assert!(streamed.events[2].api.is_none());
    assert!(streamed.events[2].thinking_mode.is_none());
    assert!(streamed.events[2].speed.is_none());
    let (evidence, _) = composite(&input);
    let EvidenceValue::Complete(models) = &evidence.models else {
        panic!("provider evidence must be complete");
    };
    let controls = models
        .control_observations
        .iter()
        .map(|row| {
            (
                row.provider.as_deref(),
                row.api.as_deref(),
                row.effort.as_deref(),
                row.speed.as_deref(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        controls,
        vec![
            (Some("openai"), Some("responses"), Some("high"), None),
            (Some("custom"), None, Some("low"), None),
            (
                Some("openai"),
                Some("responses"),
                Some("medium"),
                Some("standard")
            ),
        ]
    );
    assert!(
        models
            .control_observations
            .iter()
            .all(|row| row.model == "gpt-5.6" && row.turns.main_loop == 1)
    );
}

#[test]
fn native_skill_listing_is_inventory_not_injection_or_invocation() {
    let input = provider_input(vec![
        json!({"type":"response_item","payload":{
            "type":"message","role":"developer","content":[{"type":"input_text","text":
                "## Skills\n- verify: Check the result. (file: /synthetic/.codex/skills/verify/SKILL.md)\n"
            }]
        }}),
        json!({"type":"response_item","payload":{
            "type":"message","role":"user","content":[{"type":"input_text","text":
                "## Skills\n- invented: Do not treat user text as inventory.\n"
            }]
        }}),
    ]);
    let (evidence, _) = composite(&input);
    let EvidenceValue::Complete(sources) = evidence.context_sources else {
        panic!("context sources must be available");
    };
    assert_eq!(sources.skills.len(), 1);
    let skill = &sources.skills["verify"];
    assert!(skill.available);
    assert!(!skill.injected);
    assert!(!skill.invoked);
    assert_eq!(sources.skill_coverage, EvidenceValue::Complete(()));
}

#[test]
fn persisted_resource_exposure_keeps_exact_names_and_private_documents_out_of_evidence() {
    let input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "resource-exposure".to_owned(),
        source: RawSource::Jsonl(
            include_str!("fixtures/codex_characterization/resource_exposure.jsonl").to_owned(),
        ),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let (evidence, _) = composite(&input);
    let persisted = serde_json::to_string(&evidence).unwrap();
    for private in ["/synthetic/private", "Synthetic private", "# Verify"] {
        assert!(!persisted.contains(private));
    }
    let EvidenceValue::Complete(sources) = evidence.context_sources else {
        panic!("valid resource observations must remain available");
    };
    assert_eq!(sources.mcp_servers.len(), 2);
    assert!(sources.mcp_servers["Calendar"].injected);
    assert!(sources.mcp_servers["Calendar"].invoked);
    assert!(!sources.mcp_servers["CalendarBackup"].invoked);
    assert!(sources.skills["verify"].injected);
    assert!(sources.skills["verify"].invoked);
    let (_, _, streamed) = collect(&input);
    assert_eq!(streamed, reader_for("codex").normalize(&input).unwrap());
}

#[test]
fn tool_search_exposure_reaches_the_report_without_inventory_capabilities() {
    for invoked in [false, true] {
        for record_loss in [false, true] {
            let mut records = vec![
                json!({"type":"turn_context","payload":{"model":"gpt-5.6","effort":"high"}}),
                json!({"type":"response_item","payload":{
                    "type":"tool_search_output","status":"completed","execution":"client",
                    "tools":[{"type":"namespace","name":"mcp__Calendar","tools":[{
                        "type":"function","name":"read","parameters":{"type":"object"}
                    }]}]
                }}),
                provider_usage(),
            ];
            if invoked {
                records.push(json!({"type":"response_item","payload":{
                    "type":"function_call","namespace":"mcp__Calendar","name":"read",
                    "arguments":"{}","call_id":"read-1"
                }}));
            }
            let mut input = provider_input(records);
            if record_loss {
                let RawSource::Jsonl(text) = &mut input.source else {
                    unreachable!()
                };
                text.push_str("{malformed}\n");
            }
            let (evidence, _) = composite(&input);
            assert!(!evidence.capabilities.mcp_inventory);
            assert!(!evidence.capabilities.skill_inventory);
            let sources = match &evidence.context_sources {
                EvidenceValue::Complete(sources)
                | EvidenceValue::Partial {
                    observed: sources, ..
                } => sources,
                EvidenceValue::Unsupported => panic!("MCP-only observations must survive"),
            };
            assert_eq!(sources.skill_coverage, EvidenceValue::Unsupported);
            assert_eq!(sources.mcp_servers["Calendar"].invoked, invoked);
            assert_eq!(
                matches!(sources.mcp_coverage, EvidenceValue::Complete(())),
                !record_loss
            );
            let detector = DetectorId::UnusedMcpServers;
            assert!(eligible(detector, &evidence));
            assert!(!clean_facts_complete(detector, &evidence));
            let mut accumulator = EfficiencyReportAccumulator::new();
            accumulator.observe_session(evidence);
            let report = accumulator.finish(ReportContext {
                environment_key: "native".to_owned(),
                window: ReportWindow {
                    start_epoch: 0,
                    end_epoch: 1,
                },
                computed_at_epoch: 1,
                parser_revision: antiburn_local::analysis::PARSER_REVISION,
                analyzer_revision: antiburn_local::analysis::ANALYZER_REVISION,
                evidence_schema_revision: antiburn_local::analysis::EVIDENCE_SCHEMA_REVISION,
                coverage: CoverageCounts::default(),
            });
            assert_eq!(
                report.detectors[detector.index()].finding,
                u64::from(!invoked && !record_loss)
            );
            assert_eq!(report.detectors[detector.index()].clean, 0);
            assert_ne!(
                report.detector_statuses[detector.index()],
                DetectorStatus::Clean
            );
        }
    }
}

#[test]
fn selected_skill_schema_rejects_prose_listings_empty_documents_and_wrong_roles() {
    for (role, text) in [
        ("user", "Please use <skill>verify</skill>"),
        (
            "user",
            "<skill>\n<name>verify</name>\n<path>/synthetic/SKILL.md</path>\n\n</skill>",
        ),
        (
            "user",
            "<skill>\n<name>verify</name>\nA listing only.\n</skill>",
        ),
        (
            "assistant",
            "<skill>\n<name>verify</name>\n<path>/synthetic/SKILL.md</path>\nFull document.\n</skill>",
        ),
    ] {
        let (evidence, _) = composite(&provider_input(vec![
            json!({"type":"response_item","payload":{
                "type":"message","role":role,"content":[{"type":"input_text","text":text}]
            }}),
        ]));
        match evidence.context_sources {
            EvidenceValue::Complete(sources)
            | EvidenceValue::Partial {
                observed: sources, ..
            } => {
                assert!(sources.skills.values().all(|skill| !skill.injected));
            }
            EvidenceValue::Unsupported => {}
        }
    }
}

#[test]
fn ambiguous_search_results_are_partial_not_injected() {
    for payload in [
        json!({"type":"tool_search_output","tools":[]}),
        json!({"type":"tool_search_output","status":"completed","execution":"client","tools":[{"type":"namespace","name":"mcp__ambiguous__server","tools":[]}]}),
        json!({"type":"tool_search_output","status":"completed","execution":"client","tools":[{"type":"namespace","name":"mcp__server","tools":[{"name":"read"}]}]}),
    ] {
        let (evidence, _) = composite(&provider_input(vec![
            json!({"type":"response_item","payload":payload}),
        ]));
        assert!(matches!(evidence.coverage, EvidenceCoverage::Partial(_)));
        let observed = match evidence.context_sources {
            EvidenceValue::Complete(observed) | EvidenceValue::Partial { observed, .. } => observed,
            EvidenceValue::Unsupported => panic!("Codex context sources must be available"),
        };
        assert!(observed.mcp_servers.is_empty());
        assert!(!matches!(
            observed.mcp_coverage,
            EvidenceValue::Complete(())
        ));
    }
}

#[test]
fn fork_requests_keep_the_child_header_provider_without_parent_controls() {
    for provider in ["openai", "custom"] {
        let input = provider_input(vec![
            json!({"type":"session_meta","payload":{"thread_source":"subagent","agent_path":"worker","model_provider":provider}}),
            json!({"type":"event_msg","payload":{"type":"thread_settings_applied","thread_settings":{
                "model":"gpt-5.6","reasoning_effort":"high","service_tier":"priority"
            }}}),
            provider_usage(),
            json!({"type":"event_msg","payload":{"type":"task_started"}}),
            json!({"type":"response_item","payload":{"type":"agent_message","recipient":"worker"}}),
            provider_usage(),
        ]);
        let (_, _, streamed) = collect(&input);
        assert_eq!(
            streamed.events,
            reader_for("codex").normalize(&input).unwrap().events
        );
        assert_eq!(streamed.events.len(), 1);
        let row = &streamed.events[0];
        assert_eq!(row.provider.as_deref(), Some(provider));
        assert_eq!(
            row.api.as_deref(),
            (provider == "openai").then_some("responses")
        );
        assert!(row.model.is_none());
        assert!(row.thinking_mode.is_none());
        assert!(row.speed.is_none());
        let (evidence, _) = composite(&input);
        let EvidenceValue::Partial {
            observed: models, ..
        } = evidence.models
        else {
            panic!("the child request has no observed model");
        };
        assert!(models.control_observations.is_empty());
    }
}

fn golden_path(name: &str) -> PathBuf {
    PathBuf::from(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/codex_characterization/goldens"
    ))
    .join(format!("{name}.json"))
}

fn check_golden(name: &str) {
    let input = input(name);
    let (evidence, metrics) = composite(&input);
    let (_, reasons, normalized) = collect(&input);
    let actual = json!({
        "normalizedSession": normalized,
        "partialReasons": reasons.into_iter().map(|reason| format!("{reason:?}")).collect::<Vec<_>>(),
        "metrics": metrics.metrics(),
        "evidence": evidence,
    });
    let rendered = serde_json::to_string_pretty(&actual).unwrap();
    let path = golden_path(name);
    if std::env::var("UPDATE_GOLDENS").as_deref() == Ok("1") {
        fs::write(&path, format!("{rendered}\n")).unwrap();
    }
    let expected: Value = serde_json::from_str(&fs::read_to_string(path).unwrap()).unwrap();
    // Compare through the same text round trip on both sides: serde_json's
    // default float parser is not always bit-exact, so an `actual` value
    // built straight from the Rust struct can land one ULP away from the
    // same value re-parsed from disk. Re-parsing `rendered` keeps the two
    // sides on equal footing.
    let actual: Value = serde_json::from_str(&rendered).unwrap();
    assert_eq!(
        golden_difference(&actual, &expected, ""),
        None,
        "golden differs for {name}"
    );
}

fn golden_difference(actual: &Value, expected: &Value, path: &str) -> Option<String> {
    match (actual, expected) {
        (Value::Object(actual), Value::Object(expected)) => {
            for key in actual.keys().chain(expected.keys()) {
                if !actual.contains_key(key) || !expected.contains_key(key) {
                    return Some(format!("{path}/{key}: missing field"));
                }
                let difference =
                    golden_difference(&actual[key], &expected[key], &format!("{path}/{key}"));
                if difference.is_some() {
                    return difference;
                }
            }
            None
        }
        (Value::Array(actual), Value::Array(expected)) if actual.len() == expected.len() => actual
            .iter()
            .zip(expected)
            .enumerate()
            .find_map(|(index, (actual, expected))| {
                golden_difference(actual, expected, &format!("{path}/{index}"))
            }),
        _ if actual == expected => None,
        _ => Some(format!("{path}: actual={actual}, expected={expected}")),
    }
}

fn is_supported<T>(value: &EvidenceValue<T>) -> bool {
    !matches!(value, EvidenceValue::Unsupported)
}

#[test]
fn evidence_holds_no_prompt_or_message_text() {
    for name in fixture_names() {
        let (evidence, _) = composite(&input(name));
        let persisted = serde_json::to_value(evidence).expect("evidence must serialize");
        let mut persisted_strings = Vec::new();
        collect_private_strings(&persisted, &mut persisted_strings);

        for line in fixture(name).lines() {
            let Ok(record) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let payload = record.get("payload").unwrap_or(&record);
            let mut private_strings = Vec::new();
            if let Some(content) = payload.get("content") {
                collect_private_message_content(content, &mut private_strings);
            }
            for key in ["input", "arguments", "output", "action", "command"] {
                if let Some(value) = payload.get(key) {
                    collect_tool_private_input(value, &mut private_strings);
                }
            }
            for value in private_strings {
                assert!(
                    !persisted_strings.contains(&value),
                    "fixture {name} persisted private transcript text: {value}"
                );
            }
        }
    }
}

#[test]
fn codex_capabilities_match_published_evidence() {
    let (evidence, _) = composite(&input("records_all_kinds"));
    let capabilities = evidence.capabilities;

    assert_eq!(capabilities, SourceCapabilities::codex());
    assert!(capabilities.request_context_tokens && is_supported(&evidence.context));
    assert!(capabilities.timestamps_and_order && is_supported(&evidence.time_range));
    assert!(capabilities.tool_invocations && is_supported(&evidence.tools));
    assert!(capabilities.model_identity && is_supported(&evidence.models));
    assert!(capabilities.token_classes && is_supported(&evidence.models));
    assert!(capabilities.reasoning_effort_tier && is_supported(&evidence.models));
    assert!(capabilities.compaction_boundaries && is_supported(&evidence.compactions));

    assert!(capabilities.fast_tier);
    assert!(capabilities.cache_write_tokens);
    assert!(!capabilities.skill_inventory);
    assert!(!capabilities.mcp_inventory);
    assert!(capabilities.tool_definitions);
    assert!(capabilities.harness_version);
    assert!(!capabilities.service_tier);
    assert!(capabilities.subagent_relationships && is_supported(&evidence.subagents));
    assert!(capabilities.subagent_models);
    assert!(capabilities.thread_identity);
    assert!(!capabilities.record_identity);
    assert!(capabilities.linear_record_order);
    assert!(capabilities.quota_incidents);
    assert!(capabilities.provider_incidents);
    assert!(capabilities.harness_version);
    assert!(matches!(
        evidence.context_sources,
        EvidenceValue::Complete(_)
    ));
    // `records_all_kinds` has no `task_complete` error, so the group is a
    // complete, empty incident list, not `Unsupported`.
    assert!(matches!(
        evidence.quota_incidents,
        EvidenceValue::Complete(_)
    ));
    assert!(matches!(
        evidence.provider_incidents,
        EvidenceValue::Complete(_)
    ));
    assert!(matches!(
        evidence.provenance.harness_version,
        EvidenceValue::Complete(())
    ));
    let EvidenceValue::Complete(cache) = evidence.cache else {
        panic!("the supported cache fields must remain available");
    };
    assert_eq!(cache.cache_creation_tokens, 0);
    // No record loss in this fixture: the order route attests linkage complete.
    assert!(matches!(cache.previous_turn, EvidenceValue::Complete(())));
    let EvidenceValue::Complete(models) = evidence.models else {
        panic!("model evidence must be complete");
    };
    assert!(models.fast_modes.is_empty());
    assert!(matches!(models.service_tiers, EvidenceValue::Unsupported));
}

#[test]
fn claude_capabilities_still_match_published_evidence() {
    let input = SessionInput { agent: "claude".to_owned(),
    session_id: "claude-contract".to_owned(),
    source: RawSource::Jsonl(
        concat!(
            r#"{"type":"assistant","uuid":"record-1","timestamp":"2026-08-01T10:00:00Z","message":{"id":"message-1","role":"assistant","model":"claude-test","usage":{"input_tokens":10,"output_tokens":2,"cache_creation_input_tokens":3},"content":[]}}"#,
            "\n"
        )
        .to_owned(),
    ),
    fork_parent_session_id: None, source_format: Default::default() };
    let metrics = SessionMetricsAccumulator::new(input.agent.clone(), input.session_id.clone());
    let accumulator = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: input.agent.clone(),
        session_id: input.session_id.clone(),
        kind: SourceKind::from(&input.source),
        capabilities: SourceCapabilities::claude(),
    });
    let store = MemoryTurnRowStore::new(input.agent.clone(), input.session_id.clone());
    let turn_rows = TurnRowSink::new(
        Arc::clone(&store) as Arc<dyn TurnRowStore>,
        input.session_id.clone(),
        None,
    );
    let mut sink = CompositeSink::with_turn_rows(metrics, accumulator, turn_rows);
    let outcome = reader_for("claude").visit(&input, &mut sink).unwrap();
    sink.observe_source_outcome(outcome);
    let evidence = sink.evidence().unwrap();

    assert_eq!(evidence.capabilities, SourceCapabilities::claude());
    assert!(is_supported(&evidence.context));
    assert!(is_supported(&evidence.time_range));
    assert!(is_supported(&evidence.tools));
    assert!(is_supported(&evidence.context_sources));
    assert!(is_supported(&evidence.models));
    assert!(is_supported(&evidence.subagents));
    assert!(is_supported(&evidence.cache));
    assert!(is_supported(&evidence.compactions));
    assert!(matches!(
        evidence.quota_incidents,
        EvidenceValue::Complete(ref quota) if quota.incidents.is_empty()
    ));
    assert!(matches!(
        evidence.provider_incidents,
        EvidenceValue::Complete(ref provider) if provider.incidents.is_empty()
    ));
    assert!(matches!(
        evidence.provenance.harness_version,
        EvidenceValue::Unsupported
    ));
    let EvidenceValue::Complete(context_sources) = evidence.context_sources else {
        panic!("Claude context sources must be complete");
    };
    assert!(matches!(
        context_sources.tool_definitions,
        EvidenceValue::Unsupported
    ));
    let EvidenceValue::Complete(models) = evidence.models else {
        panic!("Claude models must be complete");
    };
    assert!(matches!(models.service_tiers, EvidenceValue::Unsupported));
}

#[test]
fn codex_detector_prerequisites_assess_only_supported_detectors() {
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: "codex".to_owned(),
        session_id: "codex-prerequisites".to_owned(),
        kind: SourceKind::Jsonl,
        capabilities: SourceCapabilities::codex(),
    })
    .evidence(&TurnFacts::default());
    let assessed = DetectorId::ALL
        .into_iter()
        .filter(|detector| eligible(*detector, &evidence))
        .collect::<Vec<_>>();

    assert_eq!(
        assessed,
        vec![
            DetectorId::SessionsOverDepth,
            DetectorId::ModelOverthinking,
            DetectorId::OverpoweredSubagents,
            DetectorId::OldModelUsage,
            DetectorId::OveruseOfFastMode,
            // Codex reports `token_classes` and `request_context_tokens`.
            // `evidence_sink` pins Codex to uncached-input accounting for
            // `repeated_context` regardless of `cache_write_tokens`.
            // Cache Churn is eligible. Linear record order lets it read clean.
            DetectorId::CacheChurn,
        ]
    );
}

#[test]
fn resolved_fork_stream_matches_the_existing_parser_and_owns_only_child_usage() {
    let input = input("resolved_fork");
    let parsed = normalize_source(&input).unwrap();
    let (coverage, reasons, streamed) = collect(&input);

    assert_eq!(coverage, RecordCoverage::Complete);
    assert!(reasons.is_empty());
    assert_eq!(streamed, parsed);
    assert_eq!(streamed.events.len(), 1);
    assert_eq!(streamed.events[0].usage.context_tokens(), 300);
    assert_eq!(streamed.events[0].model.as_deref(), Some("gpt-child"));
}

#[test]
fn fork_developer_lookbehind_matches_the_existing_parser() {
    let input = input("fork_developer_lookbehind");
    let parsed = normalize_source(&input).unwrap();
    let (coverage, reasons, streamed) = collect(&input);

    assert_eq!(coverage, RecordCoverage::Complete);
    assert!(reasons.is_empty());
    assert_eq!(streamed, parsed);
    assert_eq!(streamed.events.len(), 2);
    assert_eq!(
        streamed.events[0].role,
        antiburn_local::analysis::Role::System
    );
    assert_eq!(streamed.events[1].usage.context_tokens(), 320);
}

#[test]
fn fork_usage_between_task_start_and_discriminator_is_owned() {
    let input = input("fork_disputed_window");
    let parsed = normalize_source(&input).unwrap();
    let (coverage, reasons, streamed) = collect(&input);

    assert_eq!(coverage, RecordCoverage::Complete);
    assert!(reasons.is_empty());
    assert_eq!(streamed, parsed);
    assert_eq!(streamed.events.len(), 2);
    assert_eq!(streamed.events[0].usage.context_tokens(), 450);
    assert_eq!(streamed.events[1].usage.context_tokens(), 250);
}

#[test]
fn unresolved_fork_matches_batch_and_attributes_all_usage() {
    let input = input("unresolved_fork");
    let parsed = normalize_source(&input).unwrap();
    let (coverage, reasons, streamed) = collect(&input);
    let (evidence, metrics) = composite(&input);

    assert_eq!(coverage, RecordCoverage::Complete);
    assert!(reasons.is_empty());
    assert_eq!(streamed, parsed);
    assert_eq!(streamed.events.len(), 1);
    assert_eq!(streamed.events[0].usage.context_tokens(), 700);
    assert_eq!(metrics.metrics().tokens_in, 200);
    assert_eq!(metrics.metrics().peak_context_tokens, 700);
    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
}

#[test]
fn legacy_reverted_fork_without_an_owned_boundary_is_partial() {
    let input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "legacy-unresolved-revert".to_owned(),
        source: RawSource::Jsonl(
            concat!(
                r#"{"timestamp":"2026-08-10T10:00:00Z","type":"session_meta","payload":{"id":"child","forked_from_id":"parent"}}"#,
                "\n",
                r#"{"timestamp":"2026-08-10T10:00:00Z","type":"session_meta","payload":{"id":"parent"}}"#,
                "\n",
                r#"{"timestamp":"2026-08-10T10:00:00Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":900,"output_tokens":1,"total_tokens":901}}}}"#,
            )
            .to_owned(),
        ),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let (coverage, reasons, _) = collect(&input);
    let (_, metrics) = composite(&input);
    assert_eq!(coverage, RecordCoverage::Partial);
    assert!(reasons.contains(&PartialReason::AttributionIncomplete));
    assert_eq!(metrics.metrics().tokens_in, 0);
}

#[test]
fn reverted_fork_skips_the_replayed_parent_usage_after_its_owned_boundary() {
    let input = input("reverted_fork");
    let (coverage, reasons, streamed) = collect(&input);
    let normalized = normalize_source(&input).unwrap();

    assert_eq!(coverage, RecordCoverage::Complete);
    assert!(reasons.is_empty());
    assert_eq!(streamed, normalized);
    assert_eq!(streamed.events.len(), 3);
    assert_eq!(
        streamed
            .events
            .iter()
            .map(|event| event.usage.context_tokens())
            .sum::<u64>(),
        300
    );
    assert_eq!(streamed.context_window, Some(128_000));
    assert_eq!(streamed.model.as_deref(), Some("gpt-child"));
}

#[test]
fn protocol_lifecycle_and_interagent_records_are_eventless() {
    let (coverage, reasons, session) = collect(&input("eventless_protocol_records"));
    let (evidence, metrics) = composite(&input("eventless_protocol_records"));

    assert_eq!(coverage, RecordCoverage::Complete);
    assert!(reasons.is_empty());
    assert!(session.events.is_empty());
    assert_eq!(metrics.metrics().event_count, 0);
    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    assert_eq!(evidence.diagnostics.records_unusable, 0);
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 0);
    assert!(evidence.diagnostics.unrecognized_types.is_empty());
}

#[test]
fn streaming_metrics_equal_the_shipped_batch_for_every_fixture() {
    for name in fixture_names() {
        let input = input(name);
        let parsed = normalize_source(&input).expect("fixture must normalize");
        let (_, _, streamed) = collect(&input);
        assert_eq!(streamed, parsed, "normalized fixture {name}");

        let expected = analyze_sources_with(vec![input.clone()], true)
            .sessions
            .into_iter()
            .next();
        let (_, metrics) = composite(&input);
        let actual = metrics.metrics();
        if let Some(expected) = expected {
            assert_eq!(actual, expected, "metrics fixture {name}");
        } else {
            assert!(parsed.events.is_empty(), "batch omitted fixture {name}");
            assert_eq!(actual.event_count, 0, "metrics fixture {name}");
        }
    }
}

#[test]
fn missing_event_timestamp_is_unusable_and_not_counted() {
    let input = SessionInput { agent: "codex".to_owned(),
    session_id: "missing-event-timestamp".to_owned(),
    source: RawSource::Jsonl(
        concat!(
            r#"{"timestamp":"2026-08-09T10:00:00Z","type":"session_meta","payload":{"id":"synthetic-missing-timestamp","timestamp":"2026-08-09T10:00:00Z","source":"cli"}}"#,
            "\n",
            r#"{"timestamp":"2026-08-09T10:00:01Z","type":"turn_context","payload":{"model":"gpt-test","effort":"low"}}"#,
            "\n",
            r#"{"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":300,"cached_input_tokens":100,"output_tokens":20,"total_tokens":320},"total_token_usage":{"input_tokens":300,"cached_input_tokens":100,"output_tokens":20,"total_tokens":320},"model_context_window":100000}}}"#,
            "\n"
        )
        .to_owned(),
    ),
    fork_parent_session_id: None, source_format: Default::default() };
    let (coverage, reasons, streamed) = collect(&input);
    let (_, metrics) = composite(&input);

    assert_eq!(coverage, RecordCoverage::Partial);
    assert_eq!(reasons, BTreeSet::from([PartialReason::MalformedRecord]));
    assert!(streamed.events.is_empty());
    assert_eq!(metrics.metrics().event_count, 0);
    assert_eq!(metrics.metrics().tokens_in, 0);
}

#[test]
fn missing_model_and_effort_never_publish_a_clean_model_group() {
    let (evidence, _) = composite(&input("absent_model_and_effort"));

    assert!(matches!(
        evidence.models,
        EvidenceValue::Partial {
            reason: CoverageReason::AttributionIncomplete,
            ..
        }
    ));
}

#[test]
fn incomplete_active_writer_tail_is_partial_and_keeps_the_valid_prefix() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("active.jsonl");
    let bytes = fixture("incomplete_final_record").as_bytes();
    fs::write(&path, bytes.strip_suffix(b"\n").unwrap_or(bytes)).unwrap();
    let input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "active".to_owned(),
        source: RawSource::File(path),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let (coverage, reasons, session) = collect(&input);
    let (evidence, _) = composite(&input);

    assert_eq!(coverage, RecordCoverage::Partial);
    assert_eq!(reasons, BTreeSet::from([PartialReason::IncompleteTail]));
    assert!(session.events.is_empty());
    assert_eq!(
        evidence.coverage,
        EvidenceCoverage::Partial(CoverageReason::IncompleteTail)
    );
}

fn source_claim(path: &std::path::Path) -> SourceClaim {
    let mut file = fs::File::open(path).unwrap();
    let stat = SourceStat::from_open_std_file(&file).unwrap();
    let mut head = Vec::new();
    Read::by_ref(&mut file)
        .take(FINGERPRINT_HEAD_BYTES as u64)
        .read_to_end(&mut head)
        .unwrap();
    SourceClaim::from_fingerprint_inputs(&FingerprintInputs {
        stat,
        head_hash: Some(head_hash_of(&head)),
    })
}

#[test]
fn claimed_codex_source_rejects_a_change_instead_of_publishing() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("changed.jsonl");
    fs::write(&path, fixture("records_all_kinds")).unwrap();
    let claim = source_claim(&path);
    fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{}\n")
        .unwrap();
    let input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "changed".to_owned(),
        source: RawSource::File(path),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let mut collector = SessionCollector::new("codex", "changed");
    let outcome = reader_for("codex")
        .visit_claimed(
            &input,
            &claim,
            AppendOnlyGuarantee::Absent,
            &|| false,
            &mut collector,
        )
        .unwrap();

    assert!(matches!(outcome, VisitOutcome::SourceChanged(_)));
    assert_eq!(append_only_guarantee("codex"), AppendOnlyGuarantee::Absent);
    assert_eq!(
        collector.into_session().unwrap_err().to_string(),
        "record stream ended without a session summary"
    );
}

#[test]
fn session_metadata_start_precedes_the_first_normalized_event() {
    let (_, metrics) = composite(&input("records_all_kinds"));

    assert_eq!(metrics.started_at_ms(), Some(1_785_578_398_000));
    assert_eq!(metrics.earliest_ts_ms(), Some(1_785_578_402_000));
}

#[test]
fn complete_codex_fixture_matches_golden() {
    check_golden("records_all_kinds");
}

#[test]
fn malformed_codex_fixture_matches_golden() {
    check_golden("malformed_between_valid");
}

#[test]
fn unrecognized_codex_fixture_matches_golden() {
    check_golden("unrecognized_type");
}

#[test]
fn spawn_agent_codex_fixture_matches_golden() {
    check_golden("spawn_agent");
}

#[test]
fn session_overdepth_finding_codex_fixture_matches_golden() {
    check_golden("session_overdepth_finding");
}

#[test]
fn model_overthinking_finding_codex_fixture_matches_golden() {
    check_golden("model_overthinking_finding");
}

#[test]
fn context_reread_codex_fixture_matches_golden() {
    check_golden("context_reread");
}

#[test]
fn cache_write_tokens_codex_fixture_matches_golden() {
    check_golden("cache_write_tokens");
}

#[test]
fn collab_agent_records_codex_fixture_matches_golden() {
    check_golden("collab_agent_records");
}

#[test]
fn task_complete_errors_codex_fixture_matches_golden() {
    check_golden("task_complete_errors");
}

/// The fixture's mapped `task_complete` errors become a `QuotaIncident` or a
/// `ProviderIncident`, in file order, with the model from the request's own
/// `turn_context`. `server_overloaded` and `internal_server_error` are
/// provider incidents, since a provider outage is not caused by the user's
/// own usage; `rate_limit_exceeded` and `usage_limit_exceeded` are quota
/// incidents. The four transport struct variants map by their
/// `http_status_code`: a `5xx` status is a `ServerError`, an absent or
/// `null` status is a `Connection` failure. Every other shape (a clean
/// turn, a non-5xx or non-integer transport status, `context_window_exceeded`,
/// `active_turn_not_steerable`, a missing `codex_error_info`, and a missing
/// top-level `timestamp`) produces no observation, and the record stays
/// allowlisted-eventless.
#[test]
fn task_complete_errors_map_only_the_reviewed_codes() {
    let (evidence, _) = composite(&input("task_complete_errors"));

    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 0);

    let EvidenceValue::Complete(quota) = &evidence.quota_incidents else {
        panic!("quota incidents must be complete for this fixture");
    };
    let observed: Vec<_> = quota
        .incidents
        .iter()
        .map(|incident| {
            (
                incident.ts_ms,
                incident.limit_kind,
                incident.severity,
                incident.model.clone(),
            )
        })
        .collect();
    assert_eq!(
        observed,
        vec![
            (
                1_767_607_207_000,
                QuotaLimitKind::RateLimit,
                QuotaHitSeverity::HardHit,
                Some("gpt-6-astra".to_owned())
            ),
            (
                1_767_607_208_000,
                QuotaLimitKind::UsageLimit,
                QuotaHitSeverity::HardHit,
                Some("gpt-6-astra".to_owned())
            ),
        ]
    );

    let EvidenceValue::Complete(provider) = &evidence.provider_incidents else {
        panic!("provider incidents must be complete for this fixture");
    };
    let observed_provider: Vec<_> = provider
        .incidents
        .iter()
        .map(|incident| (incident.ts_ms, incident.kind, incident.model.clone()))
        .collect();
    assert_eq!(
        observed_provider,
        vec![
            (
                1_767_607_206_000,
                ProviderIncidentKind::Capacity,
                Some("gpt-6-astra".to_owned())
            ),
            (
                1_767_607_209_000,
                ProviderIncidentKind::ServerError,
                Some("gpt-6-astra".to_owned())
            ),
            (
                1_767_607_212_000,
                ProviderIncidentKind::ServerError,
                Some("gpt-6-astra".to_owned())
            ),
            (
                1_767_607_213_000,
                ProviderIncidentKind::ServerError,
                Some("gpt-6-astra".to_owned())
            ),
            (
                1_767_607_214_000,
                ProviderIncidentKind::Connection,
                Some("gpt-6-astra".to_owned())
            ),
            (
                1_767_607_215_000,
                ProviderIncidentKind::Connection,
                Some("gpt-6-astra".to_owned())
            ),
        ]
    );

    let rendered = serde_json::to_string(&evidence).unwrap();
    assert!(!rendered.contains("synthetic capacity error"));
}

/// Mirrors the compaction-boundaries cap: a bounded pass keeps the first
/// `MAX_QUOTA_INCIDENTS` (64) incidents and reports the group `Partial`
/// with [`CoverageReason::CapExceeded`], the same reason the compaction
/// cap path uses.
#[test]
fn quota_incidents_cap_at_the_bound_and_flag_the_overflow() {
    const MAX_QUOTA_INCIDENTS: usize = 64;

    let mut source = String::new();
    source.push_str(
        &json!({"timestamp":"2026-08-05T10:00:00Z","type":"session_meta","payload":{}}).to_string(),
    );
    source.push('\n');
    source.push_str(
        &json!({"timestamp":"2026-08-05T10:00:01Z","type":"turn_context","payload":{"model":"gpt-6-astra","effort":"medium"}})
            .to_string(),
    );
    source.push('\n');
    for index in 0..70 {
        let minute = 1 + index / 60;
        let second = index % 60;
        let record = json!({
            "timestamp": format!("2026-08-05T10:{minute:02}:{second:02}Z"),
            "type": "event_msg",
            "payload": {
                "type": "task_complete",
                "last_agent_message": null,
                "error": {"message":"synthetic quota error","codex_error_info":"rate_limit_exceeded"}
            }
        });
        source.push_str(&record.to_string());
        source.push('\n');
    }
    let input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "quota-incidents-cap".to_owned(),
        source: RawSource::Jsonl(source),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let (evidence, _) = composite(&input);

    let EvidenceValue::Partial { observed, reason } = &evidence.quota_incidents else {
        panic!("a capped incident collection must report Partial");
    };
    assert_eq!(*reason, CoverageReason::CapExceeded);
    assert_eq!(observed.incidents.len(), MAX_QUOTA_INCIDENTS);
}

/// Mirrors [`quota_incidents_cap_at_the_bound_and_flag_the_overflow`] for the
/// sibling provider-incidents group: a bounded pass keeps the first
/// `MAX_PROVIDER_INCIDENTS` (64) incidents and reports the group `Partial`
/// with [`CoverageReason::CapExceeded`].
#[test]
fn provider_incidents_cap_at_the_bound_and_flag_the_overflow() {
    const MAX_PROVIDER_INCIDENTS: usize = 64;

    let mut source = String::new();
    source.push_str(
        &json!({"timestamp":"2026-08-05T10:00:00Z","type":"session_meta","payload":{}}).to_string(),
    );
    source.push('\n');
    source.push_str(
        &json!({"timestamp":"2026-08-05T10:00:01Z","type":"turn_context","payload":{"model":"gpt-6-astra","effort":"medium"}})
            .to_string(),
    );
    source.push('\n');
    for index in 0..70 {
        let minute = 1 + index / 60;
        let second = index % 60;
        let record = json!({
            "timestamp": format!("2026-08-05T10:{minute:02}:{second:02}Z"),
            "type": "event_msg",
            "payload": {
                "type": "task_complete",
                "last_agent_message": null,
                "error": {"message":"synthetic capacity error","codex_error_info":"server_overloaded"}
            }
        });
        source.push_str(&record.to_string());
        source.push('\n');
    }
    let input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "provider-incidents-cap".to_owned(),
        source: RawSource::Jsonl(source),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };
    let (evidence, _) = composite(&input);

    let EvidenceValue::Partial { observed, reason } = &evidence.provider_incidents else {
        panic!("a capped incident collection must report Partial");
    };
    assert_eq!(*reason, CoverageReason::CapExceeded);
    assert_eq!(observed.incidents.len(), MAX_PROVIDER_INCIDENTS);
}

#[test]
fn collab_agent_records_are_allowlisted_and_add_no_signal() {
    let with_collab = fixture("collab_agent_records");
    let without_collab: String = with_collab
        .lines()
        .filter(|line| !line.contains(r#""type":"collab_"#))
        .map(|line| format!("{line}\n"))
        .collect();

    let collab_input = input("collab_agent_records");
    let bare_input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "collab_agent_records_bare".to_owned(),
        source: RawSource::Jsonl(without_collab),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };

    let (evidence, metrics) = composite(&collab_input);
    let (bare_evidence, bare_metrics) = composite(&bare_input);

    // The ten collab-family records clear coverage instead of degrading it
    // to `Partial` — this is the coverage fix the fixture exists to prove.
    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    assert_eq!(evidence.diagnostics.records_unusable, 0);
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 0);
    assert!(evidence.diagnostics.unrecognized_types.is_empty());

    // The collab records add eight extra lines but no extra signal: metrics
    // match a version of the same fixture with those lines removed.
    assert_eq!(
        metrics.metrics().event_count,
        bare_metrics.metrics().event_count
    );
    assert_eq!(
        metrics.metrics().tokens_in,
        bare_metrics.metrics().tokens_in
    );
    assert_eq!(
        metrics.metrics().tokens_out,
        bare_metrics.metrics().tokens_out
    );
    assert_eq!(evidence.tools, bare_evidence.tools);
    assert_eq!(evidence.models, bare_evidence.models);

    // The `spawn_agent` function call still publishes its subagent
    // relationship exactly once — the collab family duplicates the same
    // fact but never emits a second `SubagentSpawn`.
    let EvidenceValue::Complete(subagents) = &evidence.subagents else {
        panic!("collab_agent_records fixture must publish complete subagent evidence");
    };
    assert_eq!(subagents.spawn_count, 1);
}

#[test]
fn context_reread_keeps_overhead_without_a_recovered_rehydration_episode() {
    let (evidence, _) = composite(&input("context_reread"));
    let EvidenceValue::Complete(cache) = &evidence.cache else {
        panic!("Codex cache evidence must be complete for this fixture");
    };
    let EvidenceValue::Complete(repeated_context) = &cache.repeated_context else {
        panic!("repeated_context must be complete: no record loss, no skipped pairs");
    };
    assert_eq!(
        repeated_context.accounting,
        antiburn_local::analysis::RepeatedContextAccounting::UncachedInput
    );
    // The initial payment and both later payments contribute to the denominator.
    assert_eq!(repeated_context.repeated_tokens, 60_000);
    assert_eq!(repeated_context.paid_tokens, 64_000);
    let unique_paid_tokens = repeated_context.paid_tokens - repeated_context.repeated_tokens;
    let multiple = repeated_context.paid_tokens as f64 / unique_paid_tokens as f64;
    assert!(multiple >= 2.0);

    let badges = session_badges(&evidence, &ReportCatalogs::default());
    let cache_churn_badge = badges
        .iter()
        .find(|badge| badge.id == BadgeId::ExcessCacheRehydration)
        .expect("BadgeId::ALL covers ExcessCacheRehydration");
    assert_eq!(
        cache_churn_badge.status,
        BadgeStatus::NotAssessed(antiburn_local::insights::NotAssessedReason::SignalMissing)
    );
}

/// `cache_write_tokens` extends `context_reread`'s shape with a
/// `cache_write_input_tokens` count on every `token_count` record. Reading
/// the field turns `capabilities.cache_write_tokens` on, but Codex's
/// repeated-context accounting must stay `uncached_input` regardless (the
/// codex overpay band bounds are derived under uncached-input accounting;
/// see `evidence_sink`'s accounting chooser), and every turn's context
/// occupancy must land on the same figure the unsplit interpretation (cache
/// writes folded into `input_tokens`) would have reported.
#[test]
fn cache_write_tokens_reads_the_split_keeps_uncached_input_accounting() {
    let (_, _, normalized) = collect(&input("cache_write_tokens"));
    assert_eq!(normalized.events.len(), 3);
    assert!(normalized.cache_write_tokens_available);

    // Turn one: input 2000, no cache read, 500 written. Split out the write:
    // 2000 - 0 - 500 = 1500 fresh input. Occupancy (input + read + write)
    // still lands on the raw `input_tokens` figure Codex reported: 2000.
    let turn_one = &normalized.events[0].usage;
    assert_eq!(turn_one.input_tokens, 1_500);
    assert_eq!(turn_one.cache_read_tokens, 0);
    assert_eq!(turn_one.cache_creation_tokens, 500);
    assert_eq!(turn_one.context_tokens(), 2_000);

    // Turn two: input 60000, 58000 read, 1000 written. 60000 - 58000 - 1000
    // = 1000 fresh input. Occupancy still lands on 60000.
    let turn_two = &normalized.events[1].usage;
    assert_eq!(turn_two.input_tokens, 1_000);
    assert_eq!(turn_two.cache_read_tokens, 58_000);
    assert_eq!(turn_two.cache_creation_tokens, 1_000);
    assert_eq!(turn_two.context_tokens(), 60_000);

    // Turn three: input 60000, no cache read (idle gap evicted it), 2000
    // written. 60000 - 0 - 2000 = 58000 fresh input. Occupancy still lands
    // on 60000.
    let turn_three = &normalized.events[2].usage;
    assert_eq!(turn_three.input_tokens, 58_000);
    assert_eq!(turn_three.cache_read_tokens, 0);
    assert_eq!(turn_three.cache_creation_tokens, 2_000);
    assert_eq!(turn_three.context_tokens(), 60_000);

    let (evidence, _) = composite(&input("cache_write_tokens"));
    assert!(evidence.capabilities.cache_write_tokens);
    let EvidenceValue::Complete(cache) = &evidence.cache else {
        panic!("Codex cache evidence must be complete for this fixture");
    };
    assert_eq!(cache.cache_creation_tokens, 3_500);
    let EvidenceValue::Complete(repeated_context) = &cache.repeated_context else {
        panic!("repeated_context must be complete: no record loss, no skipped pairs");
    };
    assert_eq!(
        repeated_context.accounting,
        antiburn_local::analysis::RepeatedContextAccounting::UncachedInput
    );
    // The initial payment adds 1,500 uncached tokens to the denominator.
    assert_eq!(repeated_context.repeated_tokens, 58_000);
    assert_eq!(repeated_context.paid_tokens, 60_500);
}

/// `records_all_kinds` carries no `cache_write_input_tokens` key anywhere,
/// so `cache_write_tokens_available` must stay false — an old Codex CLI
/// rollout keeps reporting no cache-write capability.
#[test]
fn a_fixture_without_cache_write_keys_keeps_the_capability_false() {
    let (_, _, normalized) = collect(&input("records_all_kinds"));
    assert!(!normalized.cache_write_tokens_available);
}

#[test]
fn service_tier_changes_split_fast_modes_and_cover_every_assistant_turn() {
    let (evidence, _) = composite(&input("service_tier_priority"));

    let EvidenceValue::Complete(models) = evidence.models else {
        panic!("service_tier_priority must publish a complete model group");
    };
    assert_eq!(
        models.speed_signal.present_turns,
        models.speed_signal.eligible_turns
    );
    assert_eq!(models.speed_signal.eligible_turns, 5);
    assert_eq!(
        models.fast_modes.get("standard"),
        Some(&TurnCounts {
            main_loop: 3,
            delegated: 0
        })
    );
    assert_eq!(
        models.fast_modes.get(FAST_SPEED_KEY),
        Some(&TurnCounts {
            main_loop: 2,
            delegated: 0
        })
    );
}

#[test]
fn absent_service_tier_reports_the_speed_signal_as_missing() {
    let (evidence, _) = composite(&input("service_tier_absent"));

    let EvidenceValue::Complete(models) = evidence.models else {
        panic!("service_tier_absent must publish a complete model group");
    };
    assert_eq!(models.speed_signal.present_turns, 0);
    // Every turn is eligible (assistant role, model attributed) but none
    // carries a speed value, so `overuse_of_fast_mode::evaluate` reads this
    // as `SignalMissing`, never as clean: `eligible_turns > 0` and
    // `present_turns < eligible_turns`.
    assert!(models.speed_signal.eligible_turns > 0);
    assert!(models.fast_modes.is_empty());
}

#[test]
fn spawn_agent_call_creates_a_subagent_relationship_and_keeps_detectors_assessable() {
    let (evidence, _) = composite(&input("spawn_agent"));

    let EvidenceValue::Complete(subagents) = &evidence.subagents else {
        panic!("spawn_agent fixture must publish complete subagent evidence");
    };
    assert_eq!(subagents.spawn_count, 1);
    assert_eq!(subagents.children.len(), 1);
    assert_eq!(
        subagents.children[0].parent_model.as_deref(),
        Some("gpt-alpha")
    );

    for detector in [
        DetectorId::OverpoweredSubagents,
        DetectorId::OveruseOfFastMode,
    ] {
        assert!(
            eligible(detector, &evidence),
            "{detector:?} must be assessable for the spawn_agent fixture"
        );
    }
}

#[test]
fn item_completed_echoes_are_allowlisted_and_add_no_signal() {
    let with_echoes = fixture("item_completed_echo");
    let without_echoes: String = with_echoes
        .lines()
        .filter(|line| !line.contains(r#""type":"item_completed""#))
        .map(|line| format!("{line}\n"))
        .collect();

    let echoed_input = input("item_completed_echo");
    let bare_input = SessionInput {
        agent: "codex".to_owned(),
        session_id: "item_completed_echo_bare".to_owned(),
        source: RawSource::Jsonl(without_echoes),
        fork_parent_session_id: None,
        source_format: Default::default(),
    };

    let (evidence, metrics) = composite(&echoed_input);
    let (bare_evidence, bare_metrics) = composite(&bare_input);

    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 0);
    assert!(evidence.diagnostics.unrecognized_types.is_empty());

    // The echoes add three extra lines but no extra signal: metrics and
    // evidence match a version of the same fixture with the echoes removed.
    assert_eq!(
        metrics.metrics().event_count,
        bare_metrics.metrics().event_count
    );
    assert_eq!(
        metrics.metrics().tokens_in,
        bare_metrics.metrics().tokens_in
    );
    assert_eq!(
        metrics.metrics().tokens_out,
        bare_metrics.metrics().tokens_out
    );
    assert_eq!(evidence.tools, bare_evidence.tools);
    assert_eq!(evidence.models, bare_evidence.models);
}

#[test]
fn inert_unknown_event_keeps_complete_coverage_and_records_its_discriminator() {
    let (evidence, _) = composite(&input("inert_unknown_event"));

    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 1);
    assert_eq!(evidence.diagnostics.records_unusable, 0);
    assert!(
        evidence
            .diagnostics
            .unrecognized_types
            .contains("event_msg.synthetic_progress")
    );

    // Every group Complete coverage would normally publish stays published —
    // an inert unknown record degrades nothing.
    for group in [
        is_supported(&evidence.context),
        is_supported(&evidence.time_range),
        is_supported(&evidence.tools),
        is_supported(&evidence.models),
        is_supported(&evidence.compactions),
    ] {
        assert!(group, "a supported group must stay supported");
    }
    assert!(!matches!(evidence.context, EvidenceValue::Partial { .. }));
    assert!(!matches!(evidence.models, EvidenceValue::Partial { .. }));
}

#[test]
fn unknown_event_with_usage_fails_closed_and_drops_the_usage() {
    let (evidence, _) = composite(&input("unknown_event_with_usage"));

    assert_eq!(
        evidence.coverage,
        EvidenceCoverage::Partial(CoverageReason::UnrecognizedRecordType)
    );
    assert!(
        evidence
            .diagnostics
            .unrecognized_types
            .contains("event_msg.synthetic_usage_probe")
    );
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 0);
    assert_eq!(evidence.diagnostics.records_unusable, 1);

    let EvidenceValue::Partial { observed, .. } = &evidence.context else {
        panic!("unknown_event_with_usage must publish partial context evidence");
    };
    assert_eq!(observed.max_request_context_tokens, 0);
}

#[test]
fn unknown_event_with_tool_shape_fails_closed_like_usage() {
    let (evidence, _) = composite(&input("unknown_event_with_tool_shape"));

    assert_eq!(
        evidence.coverage,
        EvidenceCoverage::Partial(CoverageReason::UnrecognizedRecordType)
    );
    assert!(
        evidence
            .diagnostics
            .unrecognized_types
            .contains("response_item.synthetic_tool_echo")
    );
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 0);
    assert_eq!(evidence.diagnostics.records_unusable, 1);
}

#[test]
fn usage_free_token_count_records_are_recognized_eventless() {
    let (evidence, metrics) = composite(&input("token_count_without_usage"));

    assert_eq!(evidence.coverage, EvidenceCoverage::Complete);
    assert_eq!(evidence.diagnostics.records_unusable, 0);
    assert_eq!(evidence.diagnostics.records_unrecognized_inert, 0);
    assert!(evidence.diagnostics.unrecognized_types.is_empty());
    // Only the third `token_count` carries usage. The heartbeat, the
    // zero-usage record, and the trailing zero-component heartbeat (whose
    // `last_token_usage` components are all zero beside a nonzero derived
    // `total_tokens`, beside a real nonzero `total_token_usage` cumulative)
    // add nothing. `codex_usage` splits the 100 cached tokens out of the
    // 300 `input_tokens`.
    assert_eq!(metrics.metrics().tokens_in, 200);
    assert_eq!(metrics.metrics().tokens_out, 40);
}

#[test]
fn delayed_usage_copies_and_assistant_messages_preserve_cache_accounting() {
    pricing::install();
    for reversed in [false, true] {
        let mut records = vec![
            json!({"type":"session_meta","payload":{"model":"gpt-5.6","model_provider":"openai","effort":"medium"}}),
        ];
        let mut cumulative_input = 0;
        let mut cumulative_cached = 0;
        for (input, cached) in [(1000, 0), (1080, 980), (1160, 1060)] {
            let usage =
                json!({"input_tokens":input,"cached_input_tokens":cached,"output_tokens":10});
            cumulative_input += input;
            cumulative_cached += cached;
            let total = json!({"input_tokens":cumulative_input,"cached_input_tokens":cumulative_cached,"output_tokens":10});
            let mut pair = vec![
                json!({"type":"token_usage_record","payload":{"usage":usage,"turn_token_usage":total,"thread_token_usage":total}}),
                json!({"type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":usage,"total_token_usage":total}}}),
            ];
            if reversed {
                pair.reverse();
            }
            records.push(json!({"type":"response_item","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Synthetic progress."}]}}));
            records.push(pair.remove(0));
            records.push(json!({"type":"response_item","payload":{"type":"function_call_output","call_id":"synthetic-tool","output":"done"}}));
            records.push(pair.remove(0));
        }
        let source = records
            .into_iter()
            .enumerate()
            .map(|(index, mut record)| {
                record["timestamp"] = json!(format!("2026-08-05T10:{index:02}:00Z"));
                record.to_string() + "\n"
            })
            .collect();
        let input = SessionInput {
            source: RawSource::Jsonl(source),
            ..provider_input(vec![])
        };
        let (evidence, metrics) = composite(&input);
        assert_eq!(metrics.metrics().tokens_in, 1200);
        let EvidenceValue::Complete(cache) = &evidence.cache else {
            panic!(
                "complete cache: {:?}; {:?}",
                evidence.cache, evidence.diagnostics
            );
        };
        let EvidenceValue::Complete(repeated) = &cache.repeated_context else {
            panic!("complete request accounting: {:?}", cache.repeated_context);
        };
        assert_eq!(repeated.paid_tokens, 1200);
        assert_eq!(repeated.repeated_tokens, 40);
        assert_eq!(repeated.pairs_considered, 2);
        assert_eq!(repeated.pairs_skipped, 0);
        let badges = session_badges(&evidence, &ReportCatalogs::default());
        assert_eq!(
            badges
                .iter()
                .find(|badge| badge.id == BadgeId::ExcessCacheRehydration)
                .unwrap()
                .status,
            BadgeStatus::Clean
        );
    }
}
