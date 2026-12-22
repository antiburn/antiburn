//! Keep only the state of complete lines. A preview can end inside a record.

use super::{AgentKind, Explorers, PreviewState, finish_file_metadata};
use crate::discovery::{SourceRead, SourceStat, read_file_source, source_fs};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{LazyLock, Mutex, PoisonError};

const CACHE_BYTES: usize = 8 * 1024 * 1024;
const MAX_FILES: usize = 8192;
static PREVIEWS: LazyLock<Mutex<PreviewCache>> = LazyLock::new(Default::default);

#[derive(Clone)]
struct SavedPreview {
    agent: AgentKind,
    identity: String,
    complete: usize,
    digest: [u8; 32],
    state: PreviewState,
}

impl SavedPreview {
    fn bytes(&self, path: &Path) -> usize {
        let metadata = &self.state.metadata;
        let strings = [
            &metadata.session_id,
            &metadata.cwd,
            &metadata.recorded_cwd,
            &metadata.title,
            &self.state.pi_header_id,
        ];
        size_of::<Self>()
            + 2 * (size_of::<PathBuf>() + path.as_os_str().len())
            + self.identity.capacity()
            + strings
                .into_iter()
                .flatten()
                .map(String::capacity)
                .sum::<usize>()
    }
}

#[derive(Default)]
struct PreviewCache {
    entries: HashMap<PathBuf, SavedPreview>,
    order: VecDeque<PathBuf>,
    bytes: usize,
}

impl PreviewCache {
    fn save(&mut self, path: &Path, entry: SavedPreview) {
        let bytes = entry.bytes(path);
        if bytes > CACHE_BYTES {
            return;
        }
        if let Some(previous) = self.entries.insert(path.to_owned(), entry) {
            self.bytes -= previous.bytes(path);
        } else {
            self.order.push_back(path.to_owned());
        }
        self.bytes += bytes;
        while self.bytes > CACHE_BYTES || self.entries.len() > MAX_FILES {
            let oldest = self
                .order
                .pop_front()
                .expect("each preview has an insertion order");
            let removed = self
                .entries
                .remove(&oldest)
                .expect("each path has a preview");
            self.bytes -= removed.bytes(&oldest);
        }
    }
}

/// Read a local file preview and its latest activity from the same open file.
/// Retry once if a Pi file grows. Reject replacements and unstable retries.
/// Callers must read the tail and child files separately. Use `session_log_read`
/// for mounted WSL logs because they need title lookup and path conversion.
pub async fn read_native_transcript(
    path: &Path,
    agent: AgentKind,
) -> Option<(SourceRead, Option<i64>)> {
    let preview = read_preview(path, agent).await?;
    if agent == AgentKind::Pi {
        return validate_pi_preview(path, preview).await;
    }
    Some(preview)
}

async fn read_preview(path: &Path, agent: AgentKind) -> Option<(SourceRead, Option<i64>)> {
    let (stat, head_hash, content) = read_file_source(path)
        .await
        .map_or((None, None, None), |(stat, hash, content)| {
            (stat, Some(hash), content)
        });
    let file = path.to_owned();
    let identity = stat.as_ref().and_then(|stat| stat.identity.clone());
    let (content, metadata, activity) = tokio::task::spawn_blocking(move || {
        let text = content.as_deref().unwrap_or_default();
        let state = parse_preview(&PREVIEWS, &file, identity.as_deref(), agent, text);
        let activity = state.activity;
        let metadata = state.finish(text, Some(agent));
        (content, metadata, activity)
    })
    .await
    .ok()?;
    let metadata = finish_file_metadata(
        Explorers::DISK,
        path,
        content.as_deref().unwrap_or_default(),
        agent,
        metadata,
    )
    .await;
    Some((
        SourceRead {
            metadata,
            stat,
            head_hash,
            content,
        },
        activity,
    ))
}

/// Growth can include edits to earlier lines. Read the whole preview again
/// and check that the path still names the original file after parsing.
async fn validate_pi_preview(
    path: &Path,
    preview: (SourceRead, Option<i64>),
) -> Option<(SourceRead, Option<i64>)> {
    let original = preview.0.stat.as_ref()?;
    let current = pi_path_stat(path).await?;
    if original == &current {
        return Some(preview);
    }
    if original.identity != current.identity || current.size <= original.size {
        return None;
    }
    let retry = read_preview(path, AgentKind::Pi).await?;
    let stat = retry.0.stat.as_ref()?;
    if stat.identity != current.identity || stat.size < current.size {
        return None;
    }
    (stat == &pi_path_stat(path).await?).then_some(retry)
}

/// Reopen the path because the original handle cannot detect a replacement.
async fn pi_path_stat(path: &Path) -> Option<SourceStat> {
    let file = source_fs::asynchronous::open(path).await.ok()?;
    SourceStat::from_open_file(&file)
        .await
        .filter(|stat| stat.identity.is_some())
}

fn parse_preview(
    cache: &Mutex<PreviewCache>,
    path: &Path,
    identity: Option<&str>,
    agent: AgentKind,
    text: &str,
) -> PreviewState {
    let complete = text.rfind('\n').map_or(0, |end| end + 1);
    let mut state = PreviewState::default();
    let Some(identity) = identity.filter(|_| complete > 0) else {
        state.parse(text, Some(agent));
        return state;
    };
    let previous = cache
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .entries
        .get(path)
        .filter(|saved| {
            saved.agent == agent && saved.identity == identity && saved.complete <= complete
        })
        .cloned();
    let mut hash = Sha256::new();
    let mut start = 0;
    let mut hashed = 0;
    if let Some(previous) = previous {
        hashed = previous.complete;
        // An in-place edit can preserve the file identity and every byte in the
        // head fingerprint. Verify all complete lines before reusing their state.
        hash.update(&text.as_bytes()[..hashed]);
        if hash.clone().finalize()[..] == previous.digest {
            state = previous.state;
            #[cfg(test)]
            {
                state.decodes = 0;
            }
            start = hashed;
        }
    }
    if start < complete {
        hash.update(&text.as_bytes()[hashed..complete]);
        state.parse(&text[start..complete], Some(agent));
        let saved = SavedPreview {
            agent,
            identity: identity.to_owned(),
            complete,
            digest: hash.finalize().into(),
            state: state.clone(),
        };
        cache
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .save(path, saved);
    }
    state.parse(&text[complete..], Some(agent));
    tracing::trace!(
        event = "scan_preview_parsed",
        preview_bytes = text.len(),
        hashed_bytes = complete,
        reused_bytes = start
    );
    state
}

#[cfg(test)]
#[path = "tests/transcript_preview_tests.rs"]
mod tests;
