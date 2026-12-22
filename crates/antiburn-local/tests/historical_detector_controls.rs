//! Synthetic sessions exercise the readers, turn store, and historical detector decisions.

use antiburn_local::analysis::{
    CompositeSink, EvidenceSource, EvidenceValue, MemoryTurnRowStore, RawSource, SessionEvidence,
    SessionEvidenceAccumulator, SessionInput, SessionMetricsAccumulator, SourceKind, TurnRowSink,
    reader_for_input,
};
use antiburn_local::insights::{DetectorId, ReportCatalogs};
use antiburn_local::remediation::{FindingAssessment, assess_detector};
use serde_json::json;

fn parse(agent: &str, text: &str) -> SessionEvidence {
    let input = SessionInput {
        agent: agent.into(),
        session_id: "synthetic".into(),
        source: RawSource::Jsonl(text.into()),
        source_format: Default::default(),
        fork_parent_session_id: None,
    };
    let reader = reader_for_input(&input);
    let mut sink = CompositeSink::with_turn_rows(
        SessionMetricsAccumulator::new(agent, "synthetic"),
        SessionEvidenceAccumulator::new(EvidenceSource {
            agent: agent.into(),
            session_id: input.session_id.clone(),
            kind: SourceKind::from(&input.source),
            capabilities: reader.capabilities(&input),
        }),
        TurnRowSink::new(
            MemoryTurnRowStore::new(agent, "synthetic"),
            "synthetic",
            None,
        ),
    );
    let outcome = reader
        .visit(&input, &mut sink)
        .expect("the reader must accept the synthetic session");
    sink.observe_source_outcome(outcome);
    sink.evidence().expect("the session must publish evidence")
}

#[derive(Debug, PartialEq)]
enum Verdict {
    Finding,
    Clean,
    Unknown,
}
use Verdict::*;

fn verdict(evidence: &SessionEvidence, detector: DetectorId) -> Verdict {
    match assess_detector(detector, evidence, &ReportCatalogs::default()) {
        FindingAssessment::Findings(items) => {
            assert!(!items.is_empty());
            assert!(items.iter().all(|item| item.detector == detector));
            Finding
        }
        FindingAssessment::Clean => Clean,
        FindingAssessment::Unavailable(_) => Unknown,
        FindingAssessment::NotApplicable => panic!("{detector:?} outside the denominator"),
    }
}

#[test]
fn cursor_only_assesses_model_age_on_a_dated_assistant_message() {
    for (model, expected) in [
        ("gpt-5.5", Finding),
        ("gpt-5.6-sol", Unknown),
        ("unlisted", Unknown),
    ] {
        let row = json!({"role":"assistant","timestamp":2_000_000_000_000_i64,"model":model});
        let evidence = parse("cursor", &row.to_string());
        assert_eq!(
            verdict(&evidence, DetectorId::OldModelUsage),
            expected,
            "{model}"
        );
        for detector in [
            DetectorId::SessionsOverDepth,
            DetectorId::ModelOverthinking,
            DetectorId::OverpoweredSubagents,
            DetectorId::OveruseOfFastMode,
            DetectorId::CacheChurn,
        ] {
            assert_eq!(verdict(&evidence, detector), Unknown, "{detector:?}");
        }
    }
}

#[test]
fn pi_and_codex_use_the_recorded_model_and_date() {
    let pi = cache_session("pi", false);
    let codex = include_str!("fixtures/codex_characterization/obsolete_model_finding.jsonl");
    for (agent, text, original) in [
        ("pi", pi.as_str(), "gpt-5.6-sol"),
        ("codex", codex, "gpt-5.5"),
    ] {
        for (model, expected) in [
            ("gpt-5.5", Finding),
            ("gpt-5.6-sol", Clean),
            ("unlisted", Unknown),
        ] {
            let evidence = parse(agent, &text.replace(original, model));
            assert_eq!(
                verdict(&evidence, DetectorId::OldModelUsage),
                expected,
                "{agent} {model}"
            );
        }
    }
}

#[test]
fn standalone_codex_child_records_priority_on_its_own_main_loop() {
    let main = include_str!("fixtures/codex_characterization/service_tier_priority.jsonl");
    let (_, turns) = main.split_once('\n').unwrap();
    let prefix = r#"{"timestamp":"2026-08-01T09:59:58Z","type":"session_meta","payload":{"id":"synthetic","source":"cli","thread_source":"subagent","agent_path":"worker"}}
{"timestamp":"2026-08-01T09:59:59Z","type":"event_msg","payload":{"type":"task_started"}}
{"timestamp":"2026-08-01T10:00:00Z","type":"response_item","payload":{"type":"agent_message","author":"parent","recipient":"worker","content":[{"type":"input_text","text":"Review."}]}}"#;
    let child = format!("{prefix}\n{turns}");
    let evidence = parse("codex", &child);
    let EvidenceValue::Complete(models) = &evidence.models else {
        panic!("missing child model data")
    };
    let fast = &models.fast_modes["fast"];
    assert_eq!((fast.main_loop, fast.delegated), (2, 0));
    assert_eq!(verdict(&evidence, DetectorId::OveruseOfFastMode), Clean);
}

#[test]
fn codex_spawn_request_does_not_prove_which_model_ran() {
    let main = include_str!("fixtures/codex_characterization/records_all_kinds.jsonl");
    assert_eq!(
        verdict(&parse("codex", main), DetectorId::OverpoweredSubagents),
        Clean
    );
    let spawn = include_str!("fixtures/codex_characterization/spawn_agent.jsonl")
        .replace("gpt-alpha", "gpt-5.6-sol")
        .replace("gpt-child", "gpt-5.6-sol");
    assert_eq!(
        verdict(&parse("codex", &spawn), DetectorId::OverpoweredSubagents),
        Unknown
    );
}

#[test]
fn claude_main_loop_without_delegation_is_clean() {
    let main = cache_session("claude", false);
    assert_eq!(
        verdict(&parse("claude", &main), DetectorId::OverpoweredSubagents),
        Clean
    );
}

fn cache_session(agent: &str, miss: bool) -> String {
    let mut rows = match agent {
        "pi" => vec![
            json!({"type":"session","version":3,"id":"synthetic","timestamp":"2026-08-01T09:59:59Z"}),
        ],
        "codex" => vec![
            json!({"type":"session_meta","timestamp":"2026-08-01T09:59:58Z","payload":{"id":"synthetic","source":"cli"}}),
            json!({"type":"turn_context","timestamp":"2026-08-01T09:59:59Z","payload":{"model":"gpt-5.6-sol","effort":"medium"}}),
        ],
        "claude" => vec![],
        _ => unreachable!(),
    };
    for (i, time) in ["10:00:00", "11:01:00", "11:01:01", "11:01:02", "11:01:03"]
        .iter()
        .enumerate()
    {
        let timestamp = format!("2026-08-01T{time}Z");
        let user = i % 2 == 1;
        let id = format!("row-{i}");
        let parent = i.checked_sub(1).map(|p| format!("row-{p}"));
        let cached = if !miss && i > 0 {
            10000
        } else if miss && i == 2 {
            0
        } else {
            8000
        };
        let fresh = 10000 - cached;
        rows.push(match agent {
            "pi" => {
                let message = if user {
                    json!({"role":"user","content":[{"type":"text","text":"Continue."}]})
                } else {
                    json!({"role":"assistant","model":"gpt-5.6-sol","provider":"openai-codex","api":"openai-codex-responses",
                        "usage":{"input":fresh,"output":1,"cacheRead":cached,"cacheWrite":0},"content":[{"type":"text","text":"Done."}]})
                };
                json!({"type":"message","id":id,"parentId":parent,"timestamp":timestamp,"message":message})
            }
            "claude" if user => json!({"type":"user","uuid":id,"parentUuid":parent,"timestamp":timestamp,"message":{"role":"user","content":"Continue."}}),
            "claude" => json!({"type":"assistant","uuid":id,"parentUuid":parent,"timestamp":timestamp,
                "message":{"role":"assistant","id":id,"model":"claude-opus-4-6","content":[{"type":"text","text":"Done."}],
                "usage":{"input_tokens":0,"output_tokens":1,"cache_read_input_tokens":cached,"cache_creation_input_tokens":fresh}}}),
            "codex" if user => json!({"type":"response_item","timestamp":timestamp,"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Continue."}]}}),
            "codex" => json!({"type":"event_msg","timestamp":timestamp,"payload":{"type":"token_count","info":{
                "last_token_usage":{"input_tokens":10000,"cached_input_tokens":cached,"output_tokens":1,"total_tokens":10001},
                "model_context_window":200000}}}),
            _ => unreachable!(),
        });
    }
    rows.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn cache_churn_requires_a_recovered_miss_after_idle_time() {
    for agent in ["pi", "codex", "claude"] {
        let expired = cache_session(agent, true);
        let transient = expired.replace("11:01:", "10:01:");
        let hits = cache_session(agent, false);
        for (text, expected, episodes) in [
            (expired, Finding, (1, 0)),
            (transient, Unknown, (0, 1)),
            (hits, Clean, (0, 0)),
        ] {
            let evidence = parse(agent, &text);
            let EvidenceValue::Complete(cache) = &evidence.cache else {
                panic!("{agent} needs complete cache evidence");
            };
            let EvidenceValue::Complete(repeated) = &cache.repeated_context else {
                panic!("{agent} needs complete repeated context");
            };
            assert_eq!(
                (
                    repeated.possible_rehydration_episodes,
                    repeated.transient_miss_episodes
                ),
                episodes,
                "{agent}"
            );
            assert_eq!(
                verdict(&evidence, DetectorId::CacheChurn),
                expected,
                "{agent} {:?}",
                evidence.cache
            );
        }
    }
}
