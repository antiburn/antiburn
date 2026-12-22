use std::collections::BTreeSet;
use std::sync::Arc;

use antiburn_local::analysis::{
    CompositeSink, EvidenceSource, EvidenceValue, MemoryTurnRowStore, NormalizedRecord,
    PiSessionReader, RawSource, RecordSink, SessionEvidence, SessionEvidenceAccumulator,
    SessionInput, SessionMetricsAccumulator, SessionReader, SessionSummary, SourceCapabilities,
    SourceFormat, SourceKind, ToolResultCompleteness, TurnRowSink, TurnRowStore,
};
use antiburn_local::insights::{
    BadgeId, BadgeStatus, NotAssessedReason, ReportCatalogs, session_badges,
};
use serde_json::{Value, json};

#[path = "support/pricing.rs"]
mod pricing;

const FIXTURE: &str = include_str!("fixtures/pi_characterization/official_subagent.jsonl");

fn analyze(source: RawSource) -> (SessionEvidence, SessionMetricsAccumulator) {
    analyze_format(source, Default::default())
}

fn analyze_format(
    source: RawSource,
    source_format: SourceFormat,
) -> (SessionEvidence, SessionMetricsAccumulator) {
    pricing::install();
    let input = SessionInput {
        agent: "pi".to_owned(),
        session_id: "synthetic-subagent".to_owned(),
        source,
        fork_parent_session_id: None,
        source_format,
    };
    let metrics = SessionMetricsAccumulator::new("pi", &input.session_id);
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: input.agent.clone(),
        session_id: input.session_id.clone(),
        kind: SourceKind::from(&input.source),
        capabilities: SourceCapabilities::pi(),
    });
    let store = MemoryTurnRowStore::new("pi", &input.session_id);
    let rows = TurnRowSink::new(
        store as Arc<dyn TurnRowStore>,
        input.session_id.clone(),
        None,
    );
    let mut sink = CompositeSink::with_turn_rows(metrics, evidence, rows);
    let outcome = PiSessionReader.visit(&input, &mut sink).unwrap();
    sink.observe_source_outcome(outcome);
    let evidence = sink.evidence().unwrap();
    let (metrics, _) = sink.into_parts().unwrap();
    (evidence, metrics)
}

fn journal(rows: &[Value]) -> String {
    rows.iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

fn usage_rows() -> Vec<Value> {
    let mut rows: Vec<Value> = FIXTURE
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect();
    let mut result = rows.pop().unwrap();
    for (kind, parent) in [("subagent", "dispatch"), ("cache_warm", "subagent")] {
        rows.push(
            json!({"type":"usage","id":kind,"parentId":parent,"kind":kind,
            "timestamp":"2026-01-01T00:00:02Z","model":"claude-opus-4-6","provider":"anthropic",
            "note":"worker run","usage":{"input":2,"output":1,"cacheRead":0,"cacheWrite":0}}),
        );
    }
    result["parentId"] = json!("cache_warm");
    result["message"]["isError"] = json!(false);
    rows.push(result);
    rows
}

#[derive(Default)]
struct Results(Vec<ToolResultCompleteness>);

impl RecordSink for Results {
    fn record(&mut self, record: NormalizedRecord) {
        if let NormalizedRecord::ToolResult(result) = record {
            self.0.push(result.completeness);
        }
    }
    fn finish(&mut self, _: SessionSummary) {}
}

fn results(rows: &[Value]) -> Vec<ToolResultCompleteness> {
    let input = SessionInput {
        agent: "pi".into(),
        session_id: "synthetic-subagent".into(),
        source: RawSource::Jsonl(journal(rows)),
        fork_parent_session_id: None,
        source_format: SourceFormat::PiV3Jsonl,
    };
    let mut sink = Results::default();
    PiSessionReader.visit(&input, &mut sink).unwrap();
    sink.0
}

#[test]
fn accounting_preserves_the_v3_call_and_charges_cache_warming_once() {
    let rows = usage_rows();
    assert_eq!(results(&rows), [ToolResultCompleteness::Complete]);
    for format in [SourceFormat::default(), SourceFormat::PiV3Jsonl] {
        let (evidence, metrics) = analyze_format(RawSource::Jsonl(journal(&rows)), format);
        assert_eq!(status(&evidence), BadgeStatus::Finding);
        assert_eq!(metrics.metrics().billable_input_tokens, 16);
    }
}

#[test]
fn accounting_cannot_bridge_an_unknown_row_or_an_unrelated_call() {
    for (index, pointer, replacement) in [
        (2, "/parentId", json!("missing")),
        (3, "/id", json!("dispatch")),
        (3, "/kind", json!("other")),
        (2, "/usage/input", json!(-1)),
        (4, "/message/toolCallId", json!("other")),
        (4, "/message/toolName", json!("read")),
    ] {
        let mut rows = usage_rows();
        *rows[index].pointer_mut(pointer).unwrap() = replacement;
        assert!(
            !results(&rows).contains(&ToolResultCompleteness::Complete),
            "{pointer}"
        );
    }
}

#[test]
fn repeated_wait_accounting_and_saved_results_do_not_add_worker_usage_to_the_parent() {
    let mut rows = usage_rows();
    rows[4]["message"]["details"]["results"][0]["sessionFile"] = json!("/untrusted/session.jsonl");
    rows[4]["message"]["usage"] = json!({"input":123,"output":10,"cacheRead":0,"cacheWrite":0});
    let mut repeated = rows[2].clone();
    repeated["id"] = json!("replay");
    repeated["parentId"] = json!("result");
    rows.push(repeated);
    for end in [2, 5, 6] {
        let (evidence, metrics) = analyze_format(
            RawSource::Jsonl(journal(&rows[..end])),
            SourceFormat::PiV3Jsonl,
        );
        assert_eq!(
            metrics.metrics().billable_input_tokens,
            if end == 2 { 11 } else { 13 }
        );
        assert!(matches!(status(&evidence), BadgeStatus::NotAssessed(_)));
        assert_eq!(
            evidence.coverage,
            antiburn_local::analysis::EvidenceCoverage::Complete
        );
        assert!(matches!(evidence.tools, EvidenceValue::Complete(_)));
        assert!(matches!(evidence.models, EvidenceValue::Partial { .. }));
        assert!(matches!(
            evidence.eligibility,
            EvidenceValue::Partial { .. }
        ));
    }
}

#[test]
fn reused_call_ids_pair_with_their_own_branch() {
    let mut rows = usage_rows();
    rows.insert(1, json!({"type":"model_change","id":"root","parentId":null,"timestamp":1767225600000_i64,"modelId":"parent","provider":"anthropic"}));
    rows[2]["parentId"] = json!("root");
    let mut other = rows[2].clone();
    other["id"] = json!("other");
    let mut result = rows[5].clone();
    result["id"] = json!("other-result");
    result["parentId"] = json!("other");
    result["message"]["details"]["results"][0]["messages"][1]["model"] = json!("claude-sonnet-4-6");
    rows.insert(3, other);
    rows.insert(4, result);
    let (evidence, metrics) =
        analyze_format(RawSource::Jsonl(journal(&rows)), SourceFormat::PiV3Jsonl);
    let EvidenceValue::Partial { observed, .. } = evidence.subagents else {
        panic!("expected partial branch evidence")
    };
    assert_eq!(observed.delegated_models.len(), 2);
    assert_eq!(metrics.metrics().billable_input_tokens, 30);
}

fn status(evidence: &SessionEvidence) -> BadgeStatus {
    session_badges(evidence, &ReportCatalogs::default())
        .into_iter()
        .find(|badge| badge.id == BadgeId::OverpoweredSubagents)
        .unwrap()
        .status
}

#[test]
fn official_extension_observations_find_premium_subagents_without_blanket_capabilities() {
    let (evidence, metrics) = analyze(RawSource::Jsonl(FIXTURE.to_owned()));
    assert!(!evidence.capabilities.subagent_relationships);
    assert!(!evidence.capabilities.subagent_models);
    let EvidenceValue::Partial { observed, .. } = &evidence.subagents else {
        panic!("direct Pi observations must publish partial subagent evidence");
    };
    assert_eq!(observed.spawn_count, 1);
    assert_eq!(observed.delegated_turns, 1);
    assert_eq!(
        observed.delegated_models,
        BTreeSet::from(["claude-opus-4-6".to_owned()])
    );
    assert_eq!(observed.children.len(), 1);
    assert_eq!(
        observed.children[0].parent_model.as_deref(),
        Some("claude-opus-4-6")
    );
    assert_eq!(status(&evidence), BadgeStatus::Finding);

    let metrics = metrics.metrics();
    assert_eq!(metrics.billable_input_tokens, 14);
    assert_eq!(metrics.billable_output_tokens, 18);
    assert_eq!(metrics.billable_cache_read_tokens, 24);
    assert_eq!(metrics.billable_cache_creation_tokens, 21);
    assert_eq!(
        metrics
            .buckets
            .iter()
            .map(|bucket| bucket.tokens_in)
            .sum::<u64>(),
        30
    );
    assert_eq!(
        metrics
            .buckets
            .iter()
            .map(|bucket| bucket.tokens_out)
            .sum::<u64>(),
        13
    );
    assert_eq!(
        metrics
            .buckets
            .iter()
            .map(|bucket| bucket.cache_read_tokens)
            .sum::<u64>(),
        17
    );
    assert_eq!(
        metrics
            .buckets
            .iter()
            .map(|bucket| bucket.cache_write_tokens)
            .sum::<u64>(),
        19
    );
    assert_eq!(metrics.peak_context_tokens, 47);
    assert_eq!(
        metrics
            .buckets
            .iter()
            .map(|bucket| bucket.subagent_tokens)
            .sum::<u64>(),
        10
    );
    let retained = serde_json::to_string(&evidence).unwrap();
    assert!(!retained.contains("synthetic private"));
}

#[test]
fn nonpremium_observed_worker_is_unavailable_not_false_clean_or_dispatch_alias_finding() {
    let mut rows: Vec<Value> = FIXTURE
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    rows[2]["message"]["details"]["results"][0]["messages"][1]["model"] =
        Value::String("claude-sonnet-4-6".to_owned());
    let source = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    let (evidence, _) = analyze(RawSource::Jsonl(source));
    let EvidenceValue::Partial { observed, .. } = &evidence.subagents else {
        panic!("observed worker models do not prove complete Pi coverage");
    };
    assert_eq!(
        observed.delegated_models,
        BTreeSet::from(["claude-sonnet-4-6".to_owned()])
    );
    assert_eq!(
        status(&evidence),
        BadgeStatus::NotAssessed(NotAssessedReason::IncompleteEvidence)
    );
}

#[test]
fn malformed_or_incomplete_worker_results_do_not_infer_premium_models() {
    for pointer in [
        "/message/toolCallId",
        "/message/details",
        "/message/details/mode",
        "/message/details/results/0/messages",
        "/message/details/results/0/messages/1/model",
    ] {
        let mut rows: Vec<Value> = FIXTURE
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        *rows[2].pointer_mut(pointer).unwrap() = Value::Null;
        let source = rows
            .iter()
            .map(Value::to_string)
            .collect::<Vec<_>>()
            .join("\n");
        let (evidence, _) = analyze(RawSource::Jsonl(source));
        assert!(
            matches!(status(&evidence), BadgeStatus::NotAssessed(_)),
            "{pointer}"
        );
    }

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("incomplete.jsonl");
    let result_start = FIXTURE.rfind("{\"type\":\"message\"").unwrap();
    for suffix in ["", "{malformed}\n", "{\"type\":\"message\",\"message\":"] {
        std::fs::write(&path, format!("{}{suffix}", &FIXTURE[..result_start])).unwrap();
        let (evidence, _) = analyze(RawSource::File(path.clone()));
        assert!(
            matches!(status(&evidence), BadgeStatus::NotAssessed(_)),
            "{suffix}"
        );
    }
}
