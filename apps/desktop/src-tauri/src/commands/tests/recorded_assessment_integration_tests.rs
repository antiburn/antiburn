//! Offline assessment of explicit, isolated native sessions. Emit only counters.
use super::*;
use crate::analysis::{ClaimedSource, EvidencePass, LocatedTranscripts, PassSignal};
use crate::store::selected_source::{OPENCODE_DATABASE_CURSOR_PREFIX, OpenCodeDatabaseBinding};
use antiburn_local::analysis::{MemoryTurnRowStore, SourceFormat};
use antiburn_local::discovery::{SessionSource, SourceStat, open_native_companion_database};
use antiburn_local::insights::DetectorId;
use antiburn_local::model::AgentKind;
use antiburn_local::remediation::{FindingAssessment, assess_detector};

#[derive(Default)]
struct Counts(BTreeMap<String, u64>);

impl Counts {
    fn add(&mut self, key: &str, count: u64) {
        *self.0.entry(key.into()).or_default() += count;
    }

    fn record(&mut self, pass: EvidencePass) {
        self.add(&format!("pass:{:?}", pass.outcome), 1);
        self.add("results", pass.tool_result_observations.len() as u64);
        if let Some(metrics) = pass.analysis.metrics {
            self.add("events", metrics.event_count as u64);
            self.add("tokens_in", metrics.tokens_in);
            self.add("tokens_out", metrics.tokens_out);
        }
        let Some(evidence) = pass.evidence else {
            return;
        };
        self.add("evidence", 1);
        self.add("records", evidence.diagnostics.records_observed);
        self.add("unusable", evidence.diagnostics.records_unusable);
        self.add(&format!("coverage:{:?}", evidence.coverage), 1);
        if let EvidenceValue::Complete(tools)
        | EvidenceValue::Partial {
            observed: tools, ..
        } = &evidence.tools
        {
            self.add("calls", tools.by_name.values().map(|t| t.calls).sum());
        }
        for id in DetectorId::ALL {
            let status = match assess_detector(id, &evidence, &BADGE_CATALOGS) {
                FindingAssessment::Clean => "clean".into(),
                FindingAssessment::Findings(details) => {
                    self.add(&format!("causes:{}", id.key()), details.len() as u64);
                    "finding".into()
                }
                FindingAssessment::NotApplicable => "notApplicable".into(),
                FindingAssessment::Unavailable(reason) => format!("{reason:?}"),
            };
            self.add(&format!("engine:{}:{status}", id.key()), 1);
        }
        let row = evidence_row(crate::store::EvidenceStatus::Ready, Some(evidence));
        let payload = session_hygiene_payload(Some(row), Some(1));
        assert_eq!(payload.badges.len(), 6);
        self.add(payload.evidence_state, 1);
        for badge in payload.badges {
            self.add(
                &format!(
                    "desktop:{}:{:?}:{}",
                    badge.id,
                    badge.status,
                    badge.not_assessed_reason.unwrap_or("")
                ),
                1,
            );
        }
    }
}

fn claim(path: Option<PathBuf>) -> ClaimedSource {
    ClaimedSource {
        path,
        generation: 1,
        fingerprint: None,
        inline_claude_desktop: false,
    }
}

#[tokio::test]
#[ignore = "requires explicit isolated native session files"]
async fn recorded_desktop_assessments() {
    for (key, agent) in [
        ("AB_CLAUDE_FILES", AgentKind::Claude),
        ("AB_CODEX_FILES", AgentKind::Codex),
        ("AB_PI_FILES", AgentKind::Pi),
        ("AB_CURSOR_FILE", AgentKind::Cursor),
    ] {
        let paths = std::env::var_os(key).expect("missing recorded files");
        let mut counts = Counts::default();
        for path in std::env::split_paths(&paths) {
            assert!(path.is_absolute() && path.canonicalize().is_ok_and(|p| p == path));
            let stem = path.file_stem().unwrap().to_str().unwrap();
            let id = match agent {
                AgentKind::Pi => stem.rsplit_once('_').unwrap().1,
                AgentKind::Codex => stem
                    .strip_prefix("rollout-")
                    .and_then(|s| s.get(20..))
                    .unwrap(),
                _ => stem,
            }
            .to_owned();
            let rows = MemoryTurnRowStore::new(agent.slug(), &id);
            let pass = analysis::analyze_for_evidence(
                agent,
                &id,
                None,
                claim(Some(path)),
                PassSignal::new(),
                Some(rows),
                None,
            )
            .await;
            counts.record(pass);
        }
        println!(
            "assessment {} {}",
            agent.slug(),
            serde_json::to_string(&counts.0).unwrap()
        );
        assert!(counts.0.contains_key("evidence"));
    }
}

#[tokio::test]
#[ignore = "requires an isolated idle OpenCode database"]
async fn recorded_desktop_opencode_assessments() {
    let path = PathBuf::from(std::env::var_os("ANTIBURN_RECORDED_OPENCODE_DB").unwrap());
    assert!(path.is_absolute() && path.canonicalize().is_ok_and(|p| p == path));
    let file = std::fs::File::open(&path).unwrap();
    let identity = SourceStat::opencode_database_identity(&file).unwrap();
    let roots = {
        let db = open_native_companion_database(&path).unwrap();
        let mut query = db
            .prepare("SELECT id, fork_session_id FROM session_v2 WHERE parent_id IS NULL")
            .unwrap();
        query
            .query_map([], |r| {
                Ok((r.get::<_, String>(0)?, r.get::<_, Option<String>>(1)?))
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap()
    };
    let mut counts = Counts::default();
    for (id, fork) in roots {
        let cursor = format!(
            "{OPENCODE_DATABASE_CURSOR_PREFIX}{}",
            serde_json::json!([path, id, identity, "offline"])
        );
        let binding = OpenCodeDatabaseBinding::from_activity_cursor(&cursor, &id).unwrap();
        let key = binding.session_key(&id);
        assert!(key.session_id != id && key.provider_session_id() == id);
        let format = SourceFormat::OpenCodeSqliteV2;
        let source = analysis::locate_opencode_database(key.provider_session_id(), format, &cursor)
            .await
            .unwrap();
        assert!(matches!(&source, SessionSource::ProviderDb { db_path, .. } if db_path == &path));
        assert!(
            analysis::locate_opencode_database("unrelated", format, &cursor)
                .await
                .is_none()
        );
        counts.add("scoped", 1);
        let rows = MemoryTurnRowStore::new("opencode", &id);
        let pass = analysis::analyze_located_for_evidence(
            AgentKind::OpenCode,
            &id,
            claim(None),
            PassSignal::new(),
            Some(rows),
            fork,
            LocatedTranscripts {
                source,
                children: vec![],
            },
        )
        .await;
        counts.record(pass);
    }
    println!(
        "assessment opencode {}",
        serde_json::to_string(&counts.0).unwrap()
    );
    assert!(counts.0.contains_key("evidence"));
}
