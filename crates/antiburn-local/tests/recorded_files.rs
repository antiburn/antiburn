//! Offline replay of explicit JSONL file lists. Use the platform path separator.
//! Keep source paths, parse errors, and event contents out of test output.

use std::{collections::BTreeMap, env, fs, path::PathBuf};

use antiburn_local::analysis::{
    CompositeSink, CoverageReason, EvidenceCoverage, EvidenceSource, MemoryTurnRowStore, RawSource,
    SessionEvidenceAccumulator, SessionInput, SessionMetricsAccumulator, SourceFormat, SourceKind,
    TurnRowSink, reader_for,
};

#[derive(Debug, Default)]
struct Counts {
    files: usize,
    events: usize,
    users: usize,
    results: usize,
    tokens_in: u64,
    tokens_out: u64,
    missing_model: usize,
    partial: BTreeMap<CoverageReason, usize>,
    unusable: u64,
    records: u64,
    empty: usize,
    failed: usize,
}

fn replay(agent: &str, format: SourceFormat, paths: Vec<PathBuf>) -> bool {
    let reader = reader_for(agent);
    let mut counts = Counts::default();
    for path in paths {
        counts.files += 1;
        let Ok(source) = fs::read_to_string(&path) else {
            counts.failed += 1;
            continue;
        };
        // The adapters check ownership against the session ID in the file name.
        let stem = path
            .file_stem()
            .and_then(|s| s.to_str())
            .expect("invalid file name");
        let id = if agent == "codex" {
            stem.strip_prefix("rollout-")
                .and_then(|s| s.get(20..))
                .expect("invalid rollout name")
        } else {
            stem
        };
        let input = SessionInput {
            agent: agent.into(),
            session_id: id.into(),
            source_format: format,
            source: RawSource::Jsonl(source),
            fork_parent_session_id: None,
        };
        let store = MemoryTurnRowStore::new(agent, &input.session_id);
        let mut sink = CompositeSink::with_turn_rows(
            SessionMetricsAccumulator::new(agent, &input.session_id),
            SessionEvidenceAccumulator::new(EvidenceSource {
                agent: agent.into(),
                session_id: input.session_id.clone(),
                kind: SourceKind::Jsonl,
                capabilities: reader.capabilities(&input),
            }),
            TurnRowSink::new(store, &input.session_id, None),
        );
        let Ok(outcome) = reader.visit(&input, &mut sink) else {
            counts.failed += 1;
            continue;
        };
        sink.observe_source_outcome(outcome);
        let (Some(metrics), Some(evidence)) = (sink.metrics(), sink.evidence()) else {
            counts.failed += 1;
            continue;
        };
        counts.events += metrics.event_count;
        counts.empty += usize::from(metrics.event_count == 0);
        counts.users += sink.user_messages().len();
        counts.results += sink.tool_result_observations().len();
        counts.tokens_in += metrics.tokens_in;
        counts.tokens_out += metrics.tokens_out;
        counts.missing_model += usize::from(metrics.model.is_none());
        counts.records += evidence.diagnostics.records_observed;
        counts.unusable += evidence.diagnostics.records_unusable;
        if let EvidenceCoverage::Partial(reason) = evidence.coverage {
            *counts.partial.entry(reason).or_default() += 1;
        }
    }
    println!("{agent}: {counts:?}");
    counts.failed == 0 && counts.empty == 0
}

#[test]
#[ignore = "requires explicit isolated session files"]
fn recorded_files() {
    let mut passed = true;
    for (key, agent, format) in [
        ("AB_CLAUDE_FILES", "claude", SourceFormat::ClaudeJsonl),
        ("AB_CODEX_FILES", "codex", SourceFormat::CodexRolloutJsonl),
        (
            "AB_CURSOR_FILE",
            "cursor",
            SourceFormat::CursorCliAgentJsonl,
        ),
    ] {
        let files = env::var_os(key).expect("missing session file list");
        let paths: Vec<_> = env::split_paths(&files).collect();
        assert!(!paths.is_empty() && (agent != "cursor" || paths.len() == 1));
        assert!(paths.iter().all(|path| path.is_absolute()
            && path.extension().is_some_and(|ext| ext == "jsonl")
            && path.canonicalize().is_ok_and(|resolved| resolved == *path)
            && path.is_file()));
        passed &= replay(agent, format, paths);
    }
    assert!(passed, "some recordings failed or produced no events");
}
