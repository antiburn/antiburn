use super::*;
use crate::commands::session_hygiene_payload;
use crate::dto::{
    SessionHygieneFindingEvidencePayload as Cause, SessionHygienePayload, SessionHygieneStatus::*,
};
use crate::store::selected_source::{OPENCODE_DATABASE_CURSOR_PREFIX, OpenCodeDatabaseBinding};
use antiburn_local::analysis::{RawSource, SessionEvidence, SessionInput, SourceFormat};
use antiburn_local::insights::{DetectorId, ReportCatalogs};
use antiburn_local::remediation::{FindingAssessment, FindingUnavailableReason, assess_detector};
use serde_json::{Value, json};

async fn published(input: SessionInput) -> SessionHygienePayload {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let mut record = session(&input.session_id, 1000);
    if let RawSource::Sqlite(path) = &input.source {
        let binding = OpenCodeDatabaseBinding {
            database_path: path.clone(),
            file_identity: antiburn_local::discovery::SourceStat::opencode_database_identity(
                &std::fs::File::open(path).unwrap(),
            )
            .unwrap(),
        };
        record.key = binding.session_key(&input.session_id);
        record.source_kind = "providerDb".into();
        record.source_label = selected_source::opencode_v2_source_label(&record.key.session_id);
        record.activity_cursor = format!(
            "{OPENCODE_DATABASE_CURSOR_PREFIX}{}",
            json!([path, input.session_id, binding.file_identity, "revision"])
        );
    } else {
        record.source_fingerprint = Some("sv1:synthetic".into());
    }
    store
        .upsert_sessions(
            std::slice::from_ref(&record),
            &crate::agents::evidence_cohort(),
        )
        .unwrap();
    if input.source_format == SourceFormat::OpenCodeSqliteV2 {
        let pending = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        assert!(
            store
                .complete_source_fingerprint(&pending, "sv1:synthetic", 1000, || false)
                .unwrap()
        );
    }
    let runner = |claimed: &SessionRecord, _: crate::analysis::PassSignal, fence| {
        assert_eq!(claimed.key, record.key);
        let rows = FencedTurnRowStore::new(store.clone(), claimed.key.clone(), fence);
        let mut pass = crate::analysis::evidence_pass_with_turn_rows(
            std::slice::from_ref(&input),
            &|| false,
            Some(Arc::new(rows)),
        );
        pass.source_fingerprint = claimed.source_fingerprint.clone();
        pass.analysis.fingerprint = claimed.source_fingerprint.clone().unwrap();
        Box::pin(async move { pass }) as crate::insights_worker::PassFuture
    };
    assert!(
        crate::insights_worker::process_next(
            &store,
            &|| 1100,
            &runner,
            &|_| {},
            &|_, _| {},
            &|| {}
        )
        .await
        .unwrap()
    );
    let reader = store
        .open_reader(std::time::Duration::from_secs(1))
        .unwrap();
    let (row, generation) = reader.hygiene_page(&[record.key]).unwrap().pop().unwrap();
    let row = row.unwrap();
    let evidence: SessionEvidence =
        serde_json::from_str(row.evidence_json.as_deref().unwrap()).unwrap();
    assert_eq!(evidence.capabilities.source_format, input.source_format);
    if input.source_format == SourceFormat::OpenCodeSqliteV2 {
        for detector in [
            DetectorId::UnusedSkills,
            DetectorId::UnusedMcpServers,
            DetectorId::UnusedBuiltInTools,
        ] {
            assert_eq!(
                assess_detector(detector, &evidence, &ReportCatalogs::default()),
                FindingAssessment::Unavailable(FindingUnavailableReason::CapabilityMissing),
                "{detector:?}"
            );
        }
    }
    let payload = session_hygiene_payload(Some(row), generation);
    assert_eq!(payload.evidence_state, "ready");
    payload
}

fn assistant(model: &str, input: u64) -> Value {
    json!({
        "time":{"created":2_000_000_000_000_i64}, "agent":"build",
        "model":{"id":model,"providerID":"openai"},
        "tokens":{"input":input,"output":1,"reasoning":0,"cache":{"read":0,"write":0}},
        "native":{"serviceTier":"default"}, "cost":0.0, "content":[]
    })
}

async fn opencode(messages: &[Value], child: Option<Value>) -> SessionHygienePayload {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("native.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(
        "CREATE TABLE session_v2 (id TEXT PRIMARY KEY, parent_id TEXT, directory TEXT NOT NULL, title TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE TABLE session_message (id TEXT PRIMARY KEY, session_id TEXT, type TEXT, seq INTEGER, data TEXT, time_created INTEGER, time_updated INTEGER);
         CREATE UNIQUE INDEX native_order ON session_message(session_id, seq);
         INSERT INTO session_v2 VALUES ('root', NULL, '/synthetic', '', 0, 0);"
    ).unwrap();
    for (seq, data) in messages.iter().enumerate() {
        let kind = if data.get("text").is_some() {
            "user"
        } else {
            "assistant"
        };
        db.execute(
            "INSERT INTO session_message VALUES (?1, 'root', ?2, ?3, ?4, 0, 0)",
            params![format!("msg{seq}"), kind, seq, data.to_string()],
        )
        .unwrap();
    }
    if let Some(child) = child {
        db.execute(
            "INSERT INTO session_v2 VALUES ('child','root','/synthetic','',0,0)",
            [],
        )
        .unwrap();
        db.execute(
            "INSERT INTO session_message VALUES ('worker','child','assistant',0,?1,0,0)",
            [child.to_string()],
        )
        .unwrap();
    }
    drop(db);
    let payload = published(SessionInput {
        agent: "opencode".into(),
        session_id: "root".into(),
        source: RawSource::Sqlite(path),
        source_format: SourceFormat::OpenCodeSqliteV2,
        fork_parent_session_id: None,
    })
    .await;
    assert!(payload.unused_resources.is_none());
    payload
}

#[tokio::test]
async fn opencode_persisted_badges_distinguish_unsupported_effort_and_missing_usage() {
    let complete = assistant("gpt-5.6-sol", 100);
    let mut missing = complete.clone();
    missing.as_object_mut().unwrap().remove("tokens");
    let mut no_tier = complete.clone();
    no_tier.as_object_mut().unwrap().remove("native");
    for (message, usage, speed) in [
        (complete, (Clean, None), (Clean, None)),
        (no_tier, (Clean, None), (NotAssessed, Some("missingSpeed"))),
        (
            missing,
            (NotAssessed, Some("missingRequestUsage")),
            (Clean, None),
        ),
    ] {
        let payload = opencode(&[message], None).await;
        assert_eq!(
            payload
                .badges
                .iter()
                .map(|b| (b.id, (b.status, b.not_assessed_reason)))
                .collect::<Vec<_>>(),
            [
                ("sessionOverdepth", usage),
                (
                    "modelOverthinking",
                    (NotAssessed, Some("unsupportedEffort"))
                ),
                ("overpoweredSubagents", (Clean, None)),
                ("obsoleteModel", (Clean, None)),
                ("fastModeOveruse", speed),
                ("excessCacheRehydration", usage),
            ]
        );
    }
}

#[tokio::test]
async fn opencode_persisted_findings_retain_request_and_worker_evidence() {
    let mut parent = assistant("gpt-5.6-sol", 450_000);
    parent["content"] = json!([{"type":"tool","id":"delegate","name":"subagent",
        "time":{"created":2_000_000_000_000_i64,"ran":2_000_000_000_001_i64,"completed":2_000_000_000_010_i64},
        "state":{"status":"completed","input":{"agent":"review","description":"Review changes","prompt":"Review the test."},
        "metadata":{"sessionID":"child","status":"completed"},"content":[{"type":"text","text":"Reviewed."}]}}]);
    let mut child = assistant("gpt-5.6-sol", 100);
    child["time"]["created"] = json!(2_000_000_000_005_i64);
    child["native"]["serviceTier"] = json!("priority");
    let mut later = assistant("gpt-5.5", 100);
    later["time"]["created"] = json!(2_000_000_000_020_i64);
    let payload = opencode(&[parent, later], Some(child)).await;
    assert_eq!(
        payload
            .badges
            .iter()
            .map(|b| (b.id, b.status, b.not_assessed_reason))
            .collect::<Vec<_>>(),
        [
            ("sessionOverdepth", Finding, None),
            ("modelOverthinking", NotAssessed, Some("unsupportedEffort")),
            ("overpoweredSubagents", Finding, None),
            ("obsoleteModel", Finding, None),
            ("fastModeOveruse", Finding, None),
            (
                "excessCacheRehydration",
                NotAssessed,
                Some("incompleteEvidence")
            ),
        ]
    );
    for badge in payload.badges {
        if badge.status != Finding {
            assert!(badge.finding_evidence.is_none());
            continue;
        }
        match (badge.id, badge.finding_evidence.as_ref().unwrap()) {
            (
                "sessionOverdepth",
                Cause::SessionOverdepth {
                    max_request_context_tokens,
                    ..
                },
            ) => assert_eq!(*max_request_context_tokens, 450_000),
            (
                "overpoweredSubagents",
                Cause::OverpoweredSubagents {
                    main_models,
                    delegated_models,
                },
            ) => {
                assert_eq!(main_models, &["gpt-5.6-sol"]);
                assert_eq!(delegated_models, &["gpt-5.6-sol"]);
            }
            ("obsoleteModel", Cause::ObsoleteModel { models }) => {
                assert_eq!(models.len(), 1);
                assert_eq!(models[0].model, "gpt-5.5");
                assert_eq!(models[0].replacement, "gpt-5.6-sol");
            }
            ("fastModeOveruse", Cause::FastModeOveruse { delegated_turns }) => {
                assert_eq!(*delegated_turns, 1)
            }
            cause => panic!("unexpected cause: {cause:?}"),
        }
    }
}

#[tokio::test]
async fn opencode_persisted_cache_finding_requires_recovery() {
    let base = 2_000_000_000_000_i64;
    let step = |offset: i64, cached: u64| {
        let mut request = assistant("gpt-5.6-sol", 10_000 - cached);
        request["time"]["created"] = json!(base + offset);
        request["tokens"]["cache"]["read"] = json!(cached);
        request
    };
    let messages = [
        step(0, 8000),
        json!({"time":{"created":base + 1_800_000},"text":"Continue."}),
        step(1_801_000, 0),
        json!({"time":{"created":base + 1_801_001},"text":"Continue."}),
        step(1_803_000, 8000),
    ];
    for (length, expected) in [(3, NotAssessed), (5, Finding)] {
        let payload = opencode(&messages[..length], None).await;
        let cache = payload
            .badges
            .iter()
            .find(|b| b.id == "excessCacheRehydration")
            .unwrap();
        assert_eq!(cache.status, expected);
        if length == 3 {
            assert_eq!(cache.not_assessed_reason, Some("signalMissing"));
            assert!(cache.finding_evidence.is_none());
        } else {
            assert!(
                matches!(
                    cache.finding_evidence,
                    Some(Cause::ExcessCacheRehydration {
                        repeated_tokens: 12_000,
                        paid_tokens: 14_000,
                        ..
                    })
                ),
                "{cache:?}"
            );
        }
    }
}

#[tokio::test]
async fn persisted_unused_resources_exclude_invoked_skills_and_servers() {
    let text = include_str!(
        "../../../../../../crates/antiburn-local/tests/fixtures/claude_characterization/mcp_and_skill_sources.jsonl"
    );
    let document = |name: &str| {
        json!({"type":"user","isMeta":true,"message":{"role":"user",
        "content":format!("Base directory for this skill: /synthetic/skills/{name}\nIndex the notes.")}})
    };
    let payload = published(SessionInput {
        agent: "claude".into(),
        session_id: "synthetic".into(),
        source: RawSource::Jsonl(format!(
            "{}\n{}\n{text}",
            document("atlas-index"),
            document("orbit-planner")
        )),
        source_format: SourceFormat::ClaudeJsonl,
        fork_parent_session_id: None,
    })
    .await;
    let resources = payload.unused_resources.unwrap();
    assert_eq!(resources.skills.len(), 1);
    assert_eq!(resources.skills[0].name, "atlas-index");
    assert_eq!(resources.mcp_servers.len(), 1);
    assert_eq!(resources.mcp_servers[0].name, "lunar-data");
}
