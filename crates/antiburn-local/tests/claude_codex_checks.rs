//! Synthetic provider records exercise the six built-in checks independently of YAML.
use antiburn_local::analysis::*;
use antiburn_local::insights::{BadgeStatus, NotAssessedReason, ReportCatalogs, session_badges};
use serde_json::{Value, json};
use std::sync::Arc;

use BadgeStatus::{Clean, Finding, NotAssessed};

fn read(
    agent: &str,
    id: &str,
    records: &[Value],
    store: &Arc<MemoryTurnRowStore>,
) -> SessionEvidenceAccumulator {
    let input = SessionInput {
        agent: agent.into(),
        session_id: id.into(),
        source: RawSource::Jsonl(records.iter().map(|row| format!("{row}\n")).collect()),
        source_format: if agent == "claude" {
            SourceFormat::ClaudeJsonl
        } else {
            SourceFormat::CodexRolloutJsonl
        },
        fork_parent_session_id: None,
    };
    let reader = reader_for_input(&input);
    let mut sink = CompositeSink::with_turn_rows(
        SessionMetricsAccumulator::new(agent, id),
        SessionEvidenceAccumulator::new(EvidenceSource {
            agent: agent.into(),
            session_id: id.into(),
            kind: SourceKind::Jsonl,
            capabilities: reader.capabilities(&input),
        }),
        TurnRowSink::new(
            store.clone(),
            id,
            (id != "root").then_some(TurnScope::Delegated),
        ),
    );
    let outcome = reader.visit(&input, &mut sink).unwrap();
    sink.observe_source_outcome(outcome);
    assert!(!sink.turn_row_write_failed());
    sink.into_parts().unwrap().1
}

fn verdicts(parent: &SessionEvidenceAccumulator, store: &MemoryTurnRowStore) -> [BadgeStatus; 6] {
    let facts = store.query_turn_facts().unwrap();
    let live = parent.evidence(&facts);
    store
        .write_coverage_record(&parent.coverage_record())
        .unwrap();
    let saved = store.query_coverage_record().unwrap().unwrap();
    let restored = evidence_from_facts(&facts, &saved);
    assert_eq!(live, restored);
    let badges = |evidence| session_badges(evidence, &ReportCatalogs::default()).map(|b| b.status);
    assert_eq!(badges(&live), badges(&restored));
    badges(&live)
}

fn checks(agent: &str, rows: &[Value]) -> [BadgeStatus; 6] {
    let store = MemoryTurnRowStore::new(agent, "root");
    let parent = read(agent, "root", rows, &store);
    verdicts(&parent, &store)
}

fn claude(first: &str, last: &str) -> Vec<Value> {
    let mut records = vec![
        json!({"type":"user","uuid":"prompt","parentUuid":null,"sessionId":"root",
        "timestamp":"2026-12-01T10:00:00Z","version":first,"entrypoint":"cli","isSidechain":false,
        "message":{"role":"user","content":"Inspect the fixture."}}),
    ];
    let mut parent = "prompt";
    if first != last {
        records.push(
            json!({"type":"system","subtype":"bridge_status","uuid":"bridge","parentUuid":parent,
            "timestamp":"2026-12-01T10:00:01Z","version":last,"entrypoint":"cli","sessionId":"root",
            "isSidechain":false,"isMeta":false,"content":"Connected"}),
        );
        parent = "bridge";
    }
    records.push(json!({"type":"assistant","uuid":"answer","parentUuid":parent,"sessionId":"root",
        "timestamp":"2026-12-01T10:00:02Z","version":last,"entrypoint":"cli","isSidechain":false,
        "effort":"medium","message":{"role":"assistant","id":"m1","model":"claude-opus-5",
        "usage":{"input_tokens":1000,"output_tokens":10,"cache_creation_input_tokens":100,"cache_read_input_tokens":0,"speed":"standard"},
        "content":[{"type":"text","text":"Done."}]}}));
    records
}

const MISSING: BadgeStatus = NotAssessed(NotAssessedReason::SignalMissing);

#[test]
fn cli_versions_and_resumes_keep_effort_speed_depth_and_model_date_independent() {
    for (first, last) in [
        ("2.1.278", "2.1.278"),
        ("2.1.309", "2.1.309"),
        ("2.1.278", "2.1.309"),
    ] {
        let mut rows = claude(first, last);
        assert_eq!(checks("claude", &rows), [Clean; 6]);
        rows.last_mut().unwrap()["message"]["usage"]["speed"] = json!("fast");
        assert_eq!(checks("claude", &rows), [Clean; 6]);
        rows.last_mut().unwrap()["effort"] = Value::Null;
        assert_eq!(
            checks("claude", &rows),
            [Clean, MISSING, Clean, Clean, Clean, Clean]
        );
        rows.last_mut().unwrap()["message"]["usage"]["speed"] = Value::Null;
        assert_eq!(
            checks("claude", &rows),
            [Clean, MISSING, Clean, Clean, MISSING, Clean]
        );
        let turn = rows.last_mut().unwrap();
        turn["effort"] = json!("max");
        turn["message"]["usage"]["input_tokens"] = json!(500_000);
        turn["message"]["model"] = json!("claude-opus-4-6");
        assert_eq!(
            checks("claude", &rows),
            [Finding, Finding, Clean, Finding, MISSING, Clean]
        );
        rows.last_mut().unwrap()["timestamp"] = Value::Null;
        assert!(matches!(checks("claude", &rows)[3], NotAssessed(_)));
        rows.last_mut().unwrap()["parentUuid"] = json!("missing");
        let partial = checks("claude", &rows);
        assert_eq!(partial[0], Finding);
        assert!(matches!(partial[5], NotAssessed(_)));
    }
}

#[test]
fn claude_child_append_requires_one_launch_for_premium_usage() {
    for duplicate in [false, true] {
        let mut rows = claude("2.1.278", "2.1.309");
        let call = json!({"type":"tool_use","id":"task","name":"Agent","input":{"model":"opus"}});
        let calls = &mut rows.last_mut().unwrap()["message"]["content"];
        *calls = json!([call]);
        if duplicate {
            calls.as_array_mut().unwrap().push(call);
        }
        let store = MemoryTurnRowStore::new("claude", "root");
        let mut parent = read("claude", "root", &rows, &store);
        assert!(matches!(verdicts(&parent, &store)[2], NotAssessed(_)));
        let child = json!({"type":"assistant","uuid":"worker","parentUuid":null,"isSidechain":true,
            "timestamp":"2026-12-01T10:00:03Z","message":{"role":"assistant","model":"claude-opus-5",
            "usage":{"input_tokens":200,"output_tokens":8,"speed":"fast"},"content":"Done."}});
        let worker = read("claude", "child", &[child], &store);
        parent.observe_child_coverage(&worker);
        let facts = store.query_turn_facts().unwrap();
        parent.observe_child_models(
            Some("task"),
            facts.delegated_models.iter().map(String::as_str),
        );
        let result = verdicts(&parent, &store);
        assert_eq!(result[2] == Finding, !duplicate);
        assert_eq!(result[4], Finding);
        assert_eq!(result[1], MISSING);
    }
}

fn codex() -> Vec<Value> {
    vec![
        json!({"timestamp":"2026-12-01T10:00:00Z","type":"session_meta","payload":{"id":"root","model_provider":"openai"}}),
        json!({"timestamp":"2026-12-01T10:00:01Z","type":"turn_context","payload":{"model":"gpt-5.6-sol","service_tier":"default","effort":"medium"}}),
        json!({"timestamp":"2026-12-01T10:00:02Z","type":"event_msg","payload":{"type":"token_count","info":{"last_token_usage":{"input_tokens":1000,"cached_input_tokens":0,"output_tokens":20}}}}),
    ]
}

#[test]
fn absent_codex_effort_only_changes_overthinking() {
    let mut rows = codex();
    assert_eq!(checks("codex", &rows), [Clean; 6]);
    rows[1]["payload"].as_object_mut().unwrap().remove("effort");
    assert_eq!(
        checks("codex", &rows),
        [Clean, MISSING, Clean, Clean, Clean, Clean]
    );
    rows[1]["payload"].as_object_mut().unwrap().remove("model");
    assert!(
        checks("codex", &rows)
            .iter()
            .all(|v| matches!(v, NotAssessed(_)))
    );
}

#[test]
fn missing_request_size_blocks_depth_without_hiding_observed_effort() {
    for agent in ["claude", "codex"] {
        let rows = if agent == "claude" {
            let mut rows = claude("2.1.309", "2.1.309");
            rows[1]["message"]["usage"] = json!({"output_tokens":12,"speed":"standard"});
            rows[1]["effort"] = json!("max");
            rows
        } else {
            let mut rows = codex();
            rows[2]["payload"]["info"]["last_token_usage"] = json!({"output_tokens":12});
            rows[1]["payload"]["effort"] = json!("xhigh");
            rows
        };
        let result = checks(agent, &rows);
        assert!(matches!(result[0], NotAssessed(_)), "{agent}");
        assert_eq!(result[1], Finding, "{agent}");
        assert!(matches!(result[5], NotAssessed(_)), "{agent}");
    }
}

#[test]
fn codex_only_metered_requests_need_a_depth_measurement() {
    let assess = |rows: &[Value], missing: bool| {
        let store = MemoryTurnRowStore::new("codex", "root");
        let parent = read("codex", "root", rows, &store);
        let facts = store.query_turn_facts().unwrap();
        assert_eq!(facts.eligibility.depth_eligible_turns, 1);
        assert_eq!(facts.codex_request_depth_missing, missing);
        assert_eq!(
            matches!(
                parent.evidence(&facts).context,
                EvidenceValue::Partial { .. }
            ),
            missing
        );
        verdicts(&parent, &store)
    };
    let mut rows = codex();
    rows.push(
        json!({"timestamp":"2026-12-01T10:00:03Z","type":"response_item","payload":{
        "type":"message","role":"assistant","content":[{"type":"output_text","text":"Ready."}]}}),
    );
    assert_eq!(assess(&rows, false), [Clean; 6]);
    rows.push(
        json!({"timestamp":"2026-12-01T10:00:04Z","type":"event_msg","payload":{
        "type":"token_count","info":{"last_token_usage":{"output_tokens":12}}}}),
    );
    let incomplete = NotAssessed(NotAssessedReason::IncompleteEvidence);
    assert_eq!(
        assess(&rows, true),
        [incomplete, Clean, Clean, Clean, Clean, incomplete]
    );
    rows[2]["payload"]["info"]["last_token_usage"]["input_tokens"] = json!(500_000);
    assert_eq!(assess(&rows, true)[0], Finding);
}

#[test]
fn expired_miss_needs_recovery_in_the_same_thread_without_compaction() {
    for agent in ["claude", "codex"] {
        let mut rows = if agent == "claude" {
            claude("2.1.309", "2.1.309")
        } else {
            codex()
        };
        let mut request = rows.pop().unwrap();
        for (index, time, cached) in [
            (0, "10:00:02", 8_000),
            (1, "11:01:01", 0),
            (2, "11:01:03", 8_000),
        ] {
            if index == 1 {
                rows.push(if agent == "claude" {
                    json!({"type":"user","uuid":"continue","parentUuid":"a0","sessionId":"root",
                        "timestamp":"2026-12-01T11:01:00Z","version":"2.1.309","entrypoint":"cli",
                        "isSidechain":false,"message":{"role":"user","content":"Continue."}})
                } else {
                    json!({"type":"response_item","timestamp":"2026-12-01T11:01:00Z",
                        "payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"Continue."}]}})
                });
            }
            request["timestamp"] = json!(format!("2026-12-01T{time}Z"));
            if agent == "claude" {
                request["uuid"] = json!(format!("a{index}"));
                request["parentUuid"] = json!(["prompt", "continue", "a1"][index]);
                request["message"]["id"] = json!(format!("m{index}"));
                request["message"]["usage"] = json!({"input_tokens":10,"output_tokens":10,
                    "cache_creation_input_tokens":9990-cached,"cache_read_input_tokens":cached,"speed":"standard"});
            } else {
                request["payload"]["info"]["last_token_usage"] = json!({"input_tokens":10000,
                    "cached_input_tokens":cached,"output_tokens":10+index});
            }
            rows.push(request.clone());
        }
        assert_eq!(checks(agent, &rows)[5], Finding, "{agent}");
        let recovery = rows.pop().unwrap();
        assert_eq!(checks(agent, &rows)[5], MISSING, "{agent}");
        if agent == "claude" {
            let mut broken = recovery;
            broken["parentUuid"] = json!("unknown");
            rows.push(broken);
        } else {
            rows.push(json!({"timestamp":"2026-12-01T11:01:02Z","type":"compacted","payload":{"message":"Summary."}}));
            rows.push(recovery);
        }
        assert_ne!(checks(agent, &rows)[5], Finding, "{agent}");
    }
}

#[test]
fn codex_unknown_or_missing_tiers_do_not_prove_standard_speed() {
    for tier in [
        None,
        Some(Value::Null),
        Some(json!("unreviewed")),
        Some(json!(7)),
        Some(json!("default")),
    ] {
        let mut rows = codex();
        let settings = rows[1]["payload"].as_object_mut().unwrap();
        settings.remove("service_tier");
        if let Some(value) = &tier {
            settings.insert("service_tier".into(), value.clone());
        }
        let speed = checks("codex", &rows)[4];
        assert_eq!(speed == Clean, tier == Some(json!("default")));
    }
}

#[test]
fn codex_delegation_requires_a_unique_launch_and_owned_child_usage() {
    for case in [
        "matched",
        "different-thread",
        "duplicate-result",
        "duplicate-launch",
        "configuration-only",
        "replayed-controls",
        "unresolved",
    ] {
        let mut rows = codex();
        rows.push(json!({"timestamp":"2026-12-01T10:00:03Z","type":"response_item","payload":{"type":"function_call","name":"spawn_agent","arguments":"{}","call_id":"launch"}}));
        if case == "duplicate-launch" {
            rows.push(rows.last().unwrap().clone());
        }
        rows.push(json!({"timestamp":"2026-12-01T10:00:04Z","type":"event_msg","payload":{"type":"collab_agent_spawn_end","sender_thread_id":"root","call_id":"launch","new_thread_id":if case == "different-thread" {"other"} else {"child"},"model":"gpt-5.6-sol","reasoning_effort":"max"}}));
        if case == "duplicate-result" {
            rows.push(rows.last().unwrap().clone());
        }
        let store = MemoryTurnRowStore::new("codex", "root");
        let mut parent = read("codex", "root", &rows, &store);
        if case != "configuration-only" {
            let mut child = codex();
            child[0]["payload"] = json!({"id":"child","model_provider":"openai","thread_source":"subagent","agent_path":"worker"});
            child[1]["payload"]["service_tier"] = json!("priority");
            if case == "replayed-controls" {
                child[1]["payload"]["effort"] = json!("xhigh");
                child.insert(2, json!({"timestamp":"2026-12-01T10:00:01Z","type":"response_item","payload":{"type":"agent_message","recipient":"worker"}}));
            } else if case != "unresolved" {
                child.insert(1, json!({"timestamp":"2026-12-01T10:00:00Z","type":"response_item","payload":{"type":"agent_message","recipient":"worker"}}));
            }
            let worker = read("codex", "child", &child, &store);
            parent.observe_child_coverage(&worker);
        }
        let result = verdicts(&parent, &store);
        if case == "replayed-controls" {
            for index in [1, 2, 4] {
                assert!(matches!(result[index], NotAssessed(_)), "{result:?}");
            }
        }
        assert_eq!(
            result[2] == Finding,
            case == "matched",
            "{case}: {result:?}"
        );
        assert_eq!(
            result[4] == Finding,
            case == "matched",
            "{case}: {result:?}"
        );
        assert_ne!(result[1], Finding);
    }
}
