//! Historical resource checks use only the evidence retained for one session.

use DetectorId::{UnusedBuiltInTools, UnusedMcpServers, UnusedSkills};
use FindingAssessment::Unavailable;
use antiburn_local::analysis::*;
use antiburn_local::insights::{DetectorId, ReportCatalogs};
use antiburn_local::remediation::{
    FindingAssessment, FindingCause, FindingUnavailableReason::*, assess_detector,
};
use serde_json::json;

fn parse(agent: &str, format: SourceFormat, text: &str) -> SessionEvidence {
    let input = SessionInput {
        agent: agent.into(),
        session_id: "synthetic".into(),
        source: RawSource::Jsonl(text.into()),
        source_format: format,
        fork_parent_session_id: None,
    };
    let reader = reader_for_input(&input);
    let mut sink = CompositeSink::with_turn_rows(
        SessionMetricsAccumulator::new(agent, "synthetic"),
        SessionEvidenceAccumulator::new(EvidenceSource {
            agent: agent.into(),
            session_id: input.session_id.clone(),
            kind: SourceKind::Jsonl,
            capabilities: reader.capabilities(&input),
        }),
        TurnRowSink::new(
            MemoryTurnRowStore::new(agent, "synthetic"),
            "synthetic",
            None,
        ),
    );
    let outcome = reader.visit(&input, &mut sink).unwrap();
    sink.observe_source_outcome(outcome);
    assert!(!sink.turn_row_write_failed());
    let evidence = sink.evidence().unwrap();
    assert_eq!(evidence.capabilities.source_format, format);
    evidence
}

fn assess(evidence: &SessionEvidence, detector: DetectorId) -> FindingAssessment {
    assess_detector(detector, evidence, &ReportCatalogs::default())
}

fn targets(evidence: &SessionEvidence, detector: DetectorId) -> Vec<String> {
    let result = assess(evidence, detector);
    let FindingAssessment::Findings(items) = result else {
        panic!("{detector:?}: {result:?}");
    };
    items
        .iter()
        .map(|item| {
            assert_eq!(item.detector, detector);
            assert_eq!(item.source_format, evidence.capabilities.source_format);
            match item.cause() {
                FindingCause::UnusedMcpServer { server, .. } => server.clone(),
                FindingCause::UnusedBuiltInTool { tool, .. } => tool.clone(),
                FindingCause::UnusedSkill { skill, .. } => skill.clone(),
                other => panic!("unexpected cause: {other:?}"),
            }
        })
        .collect()
}

const CLAUDE: &str = include_str!("fixtures/claude_characterization/mcp_and_skill_sources.jsonl");
const CODEX: &str = include_str!("fixtures/codex_characterization/obsolete_model_finding.jsonl");

fn claude(text: &str) -> SessionEvidence {
    parse("claude", SourceFormat::ClaudeJsonl, text)
}

fn codex(text: &str) -> SessionEvidence {
    parse("codex", SourceFormat::CodexRolloutJsonl, text)
}

fn claude_with_document() -> String {
    let document = json!({"type":"user","isMeta":true,"message":{"role":"user",
        "content":"Base directory for this skill: /synthetic/skills/atlas-index\nIndex the notes."}});
    format!("{document}\n{CLAUDE}")
        .replace(
            "\"type\":\"assistant\"",
            "\"type\":\"assistant\",\"version\":\"2.1.246\"",
        )
        .replace("claude-3-5-haiku-20241022", "claude-fable-5")
}

#[test]
fn claude_distinguishes_listed_injected_and_called_resources() {
    let listed = claude(CLAUDE);
    assert_eq!(targets(&listed, UnusedMcpServers), ["lunar-data"]);
    assert_eq!(
        assess(&listed, UnusedSkills),
        Unavailable(IncompleteEvidence)
    );
    let text = claude_with_document();
    assert_eq!(targets(&claude(&text), UnusedSkills), ["atlas-index"]);
    let calls = json!({"type":"assistant","message":{"id":"second","role":"assistant",
    "model":"claude-fable-5","usage":{"input_tokens":20,"output_tokens":5},
    "content":[
        {"type":"tool_use","id":"s","name":"Skill","input":{"skill":"atlas-index"}},
        {"type":"tool_use","id":"m","name":"mcp__lunar-data__read","input":{}}
    ]}});
    let invoked = claude(&format!("{text}\n{calls}"));
    for detector in [UnusedMcpServers, UnusedSkills] {
        assert_eq!(assess(&invoked, detector), Unavailable(IncompleteEvidence));
    }
}

#[test]
fn codex_keeps_namespace_identity_and_counts_selected_skills_as_used() {
    let exposure = include_str!("fixtures/codex_characterization/resource_exposure.jsonl");
    let text = format!("{CODEX}\n{exposure}");
    let evidence = codex(&text);
    assert_eq!(targets(&evidence, UnusedMcpServers), ["CalendarBackup"]);
    let EvidenceValue::Complete(sources) = &evidence.context_sources else {
        panic!("missing resources")
    };
    assert!(sources.skills["verify"].injected && sources.skills["verify"].invoked);
    assert_eq!(
        assess(&evidence, UnusedSkills),
        Unavailable(IncompleteEvidence)
    );
    let call = json!({"type":"response_item","payload":{"type":"function_call",
        "namespace":"mcp__CalendarBackup","name":"read","arguments":"{}","call_id":"read-2"}});
    assert_eq!(
        assess(&codex(&format!("{text}\n{call}")), UnusedMcpServers),
        Unavailable(IncompleteEvidence)
    );
}

#[test]
fn versions_resolve_optional_built_ins_and_calls_remove_targets() {
    let text = claude_with_document();
    let tools = targets(&claude(&text), UnusedBuiltInTools);
    assert_eq!(
        tools,
        [
            "ReportFindings",
            "ScheduleWakeup",
            "WebFetch",
            "WebSearch",
            "Workflow"
        ]
    );
    let calls = tools
        .iter()
        .enumerate()
        .map(|(i, name)| json!({"type":"tool_use","id":format!("t{i}"),"name":name,"input":{}}))
        .collect::<Vec<_>>();
    let mut assistant: serde_json::Value =
        serde_json::from_str(text.lines().last().unwrap()).unwrap();
    assistant["message"]["content"] = json!(calls);
    assert_eq!(
        assess(&claude(&assistant.to_string()), UnusedBuiltInTools),
        Unavailable(IncompleteEvidence)
    );

    let text = CODEX.replace("0.0.0-test", "0.149.1");
    assert_eq!(targets(&codex(&text), UnusedBuiltInTools), ["web_search"]);
    let call = json!({"type":"response_item","payload":{"type":"web_search_call","status":"completed","action":{"type":"search","query":"sample"}}});
    assert_eq!(
        assess(&codex(&format!("{text}\n{call}")), UnusedBuiltInTools),
        Unavailable(IncompleteEvidence)
    );
}

#[test]
fn a_lost_record_can_hide_a_call() {
    let text = claude_with_document();
    let complete = claude(&text);
    let partial = claude(&format!("{{broken\n{text}"));
    assert!(matches!(partial.tools, EvidenceValue::Partial { .. }));
    for detector in [UnusedMcpServers, UnusedBuiltInTools, UnusedSkills] {
        assert!(!targets(&complete, detector).is_empty());
        assert_eq!(assess(&partial, detector), Unavailable(IncompleteEvidence));
    }
}

#[test]
fn missing_inventory_and_unresolved_versions_do_not_prove_absence() {
    let assistant = r#"{"type":"assistant","message":{"id":"a","role":"assistant","model":"claude-fable-5","content":[{"type":"text","text":"Done."}],"usage":{"input_tokens":5,"output_tokens":2}}}"#;
    for evidence in [claude(assistant), codex(CODEX)] {
        for detector in [UnusedMcpServers, UnusedBuiltInTools, UnusedSkills] {
            assert_eq!(
                assess(&evidence, detector),
                Unavailable(CapabilityMissing),
                "{:?} {detector:?}",
                evidence.identity.agent
            );
        }
    }
}

#[test]
fn providers_without_historical_inventory_do_not_report_unused_resources() {
    let pi = parse(
        "pi",
        SourceFormat::PiV3Jsonl,
        include_str!("fixtures/pi_characterization/skill_tool_privacy.jsonl"),
    );
    let cursor = parse(
        "cursor",
        SourceFormat::CursorCliAgentJsonl,
        r#"{"role":"assistant","id":"a","content":[{"type":"text","text":"Done."}]}"#,
    );
    let mut facts = TurnFacts::default();
    facts.eligibility.assistant_turns = 1;
    let opencode = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: "opencode".into(),
        session_id: "synthetic".into(),
        kind: SourceKind::Sqlite,
        capabilities: SourceCapabilities::opencode_v2(),
    })
    .evidence(&facts);
    assert_eq!(
        opencode.capabilities.source_format,
        SourceFormat::OpenCodeSqliteV2
    );
    for evidence in [pi, cursor, opencode] {
        for detector in [UnusedMcpServers, UnusedBuiltInTools, UnusedSkills] {
            assert_eq!(
                assess(&evidence, detector),
                Unavailable(CapabilityMissing),
                "{:?} {detector:?}",
                evidence.identity.agent
            );
        }
    }
}
