//! Resume transcript parsing after the lines that the last read parsed.
//!
//! Agents append to transcript files, and a scan reads a changed file from
//! the start again. Parsing every line again after each append costs more as
//! the file grows. This module keeps the parse state of each file after its
//! last complete line, and parses only the lines after that point.
//!
//! A saved state is used only when a hash of the text it covers matches the
//! new text, so a rewritten or truncated file starts again from its first
//! line. The results are the same as a parse of the full text.

use super::{AgentKind, MetadataFold, SessionMetadata, activity_event_epoch};
use std::collections::HashMap;
use std::hash::{DefaultHasher, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

/// The cache removes all saved states when it holds this many files.
const SAVED_LIMIT: usize = 4096;

/// Parse state after a sequence of transcript lines.
#[derive(Debug, Clone, Default)]
struct TranscriptFold {
    metadata: MetadataFold,
    activity: Option<i64>,
}

impl TranscriptFold {
    fn apply(&mut self, line: &str, agent: AgentKind) {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            return;
        };
        self.metadata.apply(&value);
        if let Some(epoch) = activity_event_epoch(&value, agent) {
            self.activity = Some(self.activity.map_or(epoch, |latest| latest.max(epoch)));
        }
    }
}

/// Parse state of a file after the first `parsed` bytes of its last text.
#[derive(Debug, Clone)]
struct Saved {
    agent: AgentKind,
    parsed: usize,
    prefix_hash: u64,
    fold: TranscriptFold,
}

type SavedFolds = Mutex<HashMap<PathBuf, Saved>>;

static SAVED_FOLDS: LazyLock<SavedFolds> = LazyLock::new(Default::default);

/// Return the metadata that [`super::parse_session_metadata_str`] gives for
/// `content`, the text of `file`. Path-based recovery is not applied.
pub fn file_session_metadata(file: &Path, content: &str, agent: AgentKind) -> SessionMetadata {
    fold_file(&SAVED_FOLDS, file, content, agent)
        .metadata
        .finish(content)
}

/// Return the value that [`super::max_activity_event_epoch`] gives for
/// `content`, the text of `file`.
pub fn file_activity_event_epoch(file: &Path, content: &str, agent: AgentKind) -> Option<i64> {
    fold_file(&SAVED_FOLDS, file, content, agent).activity
}

/// Fold every line of `content`. Resume from the saved state of `file` when
/// it covers an unchanged prefix of `content`, then save the state after the
/// last complete line.
fn fold_file(saved: &SavedFolds, file: &Path, content: &str, agent: AgentKind) -> TranscriptFold {
    let complete = content.rfind('\n').map_or(0, |newline| newline + 1);
    let previous = saved
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .get(file)
        .filter(|state| state.agent == agent && state.parsed <= complete)
        .cloned();
    let mut hasher = DefaultHasher::new();
    let mut start = 0;
    let mut fold = TranscriptFold::default();
    if let Some(previous) = previous {
        hasher.write(&content.as_bytes()[..previous.parsed]);
        if hasher.finish() == previous.prefix_hash {
            start = previous.parsed;
            fold = previous.fold;
        } else {
            hasher = DefaultHasher::new();
        }
    }
    for line in content[start..complete].lines() {
        fold.apply(line, agent);
    }
    // The hasher reads bytes as one stream, so it now covers the full prefix.
    hasher.write(&content.as_bytes()[start..complete]);
    let state = Saved {
        agent,
        parsed: complete,
        prefix_hash: hasher.finish(),
        fold: fold.clone(),
    };
    {
        let mut saved = saved.lock().unwrap_or_else(PoisonError::into_inner);
        if saved.len() >= SAVED_LIMIT && !saved.contains_key(file) {
            saved.clear();
        }
        saved.insert(file.to_path_buf(), state);
    }
    for line in content[complete..].lines() {
        fold.apply(line, agent);
    }
    fold
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::discovery::scanner::{max_activity_event_epoch, parse_session_metadata_str};

    const FIRST: &str = concat!(
        r#"{"type":"user","sessionId":"synthetic-1","cwd":"/work/example","timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"Start the example"}}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2026-01-01T00:01:00Z","message":{"role":"assistant","content":"Done"}}"#,
        "\n",
    );
    const NEXT: &str = concat!(
        r#"{"type":"ai-title","aiTitle":"Synthetic title"}"#,
        "\n",
        r#"{"type":"assistant","timestamp":"2026-01-01T00:05:00Z","message":{"role":"assistant","content":"More"}}"#,
    );

    fn same_as_full_parse(saved: &SavedFolds, content: &str) {
        let file = Path::new("/work/example.jsonl");
        let fold = fold_file(saved, file, content, AgentKind::Claude);
        assert_eq!(
            fold.activity,
            max_activity_event_epoch(content, AgentKind::Claude)
        );
        let metadata = fold.metadata.finish(content);
        let full = parse_session_metadata_str(content);
        assert_eq!(metadata.session_id, full.session_id);
        assert_eq!(metadata.cwd, full.cwd);
        assert_eq!(metadata.title, full.title);
        assert_eq!(metadata.title_source, full.title_source);
    }

    #[test]
    fn appended_and_rewritten_text_matches_a_full_parse() {
        let saved = SavedFolds::default();
        let grown = format!("{FIRST}{NEXT}");
        same_as_full_parse(&saved, FIRST);
        same_as_full_parse(&saved, &grown[..FIRST.len() + 20]);
        same_as_full_parse(&saved, &grown);
        same_as_full_parse(&saved, &format!("{grown}\n"));
        same_as_full_parse(&saved, NEXT);
        same_as_full_parse(&saved, &grown.replace("synthetic-1", "synthetic-2"));
    }

    #[test]
    fn growth_resumes_after_the_saved_lines() {
        let saved = SavedFolds::default();
        let file = Path::new("/work/example.jsonl");
        fold_file(&saved, file, FIRST, AgentKind::Claude);
        let marker = i64::MAX;
        saved.lock().unwrap().get_mut(file).unwrap().fold.activity = Some(marker);

        let grown = format!("{FIRST}{NEXT}");
        let resumed = fold_file(&saved, file, &grown, AgentKind::Claude);
        assert_eq!(resumed.activity, Some(marker));
        let state = saved.lock().unwrap().get(file).unwrap().clone();
        let mut whole = DefaultHasher::new();
        whole.write(&grown.as_bytes()[..state.parsed]);
        assert_eq!(state.prefix_hash, whole.finish());

        let changed = grown.replace("Done", "Gone");
        let restarted = fold_file(&saved, file, &changed, AgentKind::Claude);
        assert_ne!(restarted.activity, Some(marker));
        let other_agent = fold_file(&saved, file, &changed, AgentKind::Codex);
        assert_eq!(other_agent.activity, None);
    }
}
