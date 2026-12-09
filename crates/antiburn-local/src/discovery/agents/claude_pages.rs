//! Source pages for native Claude Code parent transcripts.

use std::collections::HashMap;
use std::fs::{DirEntry, ReadDir};
use std::path::{Path, PathBuf};

use tokio::sync::{Semaphore, mpsc};

use super::{
    AgentKind, DiscoveryBatch, ForkJobLog, SessionLog, SessionSource, TranscriptIndex,
    file_mtime_epoch_blocking, interactive_fork_job_logs, is_audit_log, log_roots_in,
    recent_desktop_manifests, subagents_dir_mtime_epoch_blocking,
};
use crate::discovery::{agents::claude_subagents, source_fs};

const VISITS_PER_TURN: usize = 256;
const MAX_PAGE_LOCATORS: usize = 64;
const MAX_PAGE_PATH_BYTES: usize = 128 * 1024;
static FILE_READERS: Semaphore = Semaphore::const_new(4);

/// Send parent transcript pages and finish with any companions that have no
/// recent transcript page. A fork job replaces its file candidate even if
/// their mtimes are equal. Stop reading when the receiver closes.
pub(super) async fn send_recent(
    home: &Path,
    agent: AgentKind,
    now: i64,
    since_secs: i64,
    batch_size: usize,
    sender: mpsc::Sender<DiscoveryBatch>,
) {
    let cutoff = now - since_secs;
    let roots = tokio::select! {
        _ = sender.closed() => return,
        roots = log_roots_in(home) => roots,
    };
    let (mut manifests, mut forks) = tokio::select! {
        _ = sender.closed() => return,
        sources = recent_companions(home, &roots, now, since_secs) => sources,
    };
    let limit = batch_size.clamp(1, MAX_PAGE_LOCATORS);
    let mut pages = TranscriptPages::new(roots, cutoff);
    loop {
        // A full channel pauses the next filesystem turn, even if the next
        // turn would find no recent sessions. Other agents can use the slot.
        let Ok(slot) = sender.reserve().await else {
            return;
        };
        drop(slot);
        let permit = tokio::select! {
            _ = sender.closed() => return,
            result = FILE_READERS.acquire() => match result {
                Ok(permit) => permit,
                Err(_) => return,
            },
        };
        let read = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let page = pages.read_turn(agent, limit);
            (pages, page)
        });
        let (next, page) = match read.await {
            Ok(result) => result,
            Err(error) => {
                tracing::warn!(%error, "Claude transcript discovery stopped");
                return;
            }
        };
        pages = next;
        let mut candidates = Vec::new();
        for log in page.candidates {
            let label = log.source_label();
            let manifest = manifests.remove(&label);
            if let Some(fork) = forks.remove(&label) {
                if !send(&sender, agent, std::mem::take(&mut candidates), false).await
                    || !send_fork(&sender, agent, fork).await
                {
                    return;
                }
            } else {
                candidates.push(
                    manifest
                        .filter(|manifest| manifest.updated_at > log.updated_at)
                        .unwrap_or(log),
                );
            }
        }
        if !send(&sender, agent, candidates, false).await {
            return;
        }
        if page.complete {
            break;
        }
    }

    for (label, manifest) in manifests {
        if !forks.contains_key(&label) && !send(&sender, agent, vec![manifest], false).await {
            return;
        }
    }
    for fork in forks.into_values() {
        if !send_fork(&sender, agent, fork).await {
            return;
        }
    }
    send(&sender, agent, Vec::new(), true).await;
}

/// Resolve the companions that can replace or advance a file before its page
/// is sent. The existing per-scan index preserves project and path precedence.
async fn recent_companions(
    home: &Path,
    roots: &[PathBuf],
    now: i64,
    since_secs: i64,
) -> (HashMap<String, SessionLog>, HashMap<String, ForkJobLog>) {
    let transcripts = TranscriptIndex::for_roots(roots);
    let manifests = recent_desktop_manifests(home, &transcripts, now, since_secs).await;
    let forks = interactive_fork_job_logs(home, &transcripts, now - since_secs)
        .await
        .into_iter()
        .map(|log| (log.label.clone(), log))
        .collect();
    (manifests, forks)
}

/// A fork can carry a full transcript. Wait for a channel slot before reading
/// its body and send it alone so one page never stages several fork transcripts.
async fn send_fork(
    sender: &mpsc::Sender<DiscoveryBatch>,
    agent: AgentKind,
    fork: ForkJobLog,
) -> bool {
    let Ok(permit) = sender.reserve().await else {
        return false;
    };
    let log = tokio::select! {
        _ = sender.closed() => return false,
        log = fork.into_session_log() => log,
    };
    permit.send(DiscoveryBatch {
        agent,
        candidates: vec![log],
        complete: false,
    });
    true
}

/// Skip empty turns. Only the last message marks this agent complete.
async fn send(
    sender: &mpsc::Sender<DiscoveryBatch>,
    agent: AgentKind,
    candidates: Vec<SessionLog>,
    complete: bool,
) -> bool {
    if candidates.is_empty() && !complete {
        return !sender.is_closed();
    }
    sender
        .send(DiscoveryBatch {
            agent,
            candidates,
            complete,
        })
        .await
        .is_ok()
}

/// Hold one root and one project directory, plus at most one child sweep.
/// Each turn has fixed entry and path budgets, even when all entries are old.
struct TranscriptPages {
    roots: std::vec::IntoIter<PathBuf>,
    projects: Option<ReadDir>,
    entries: Option<ReadDir>,
    parent: Option<ParentActivity>,
    next_candidate: Option<SessionLog>,
    cutoff: i64,
}

/// Keep a parent's activity while its children are visited across turns.
struct ParentActivity {
    path: PathBuf,
    updated_at: i64,
    children: Option<ReadDir>,
}

impl TranscriptPages {
    fn new(roots: Vec<PathBuf>, cutoff: i64) -> Self {
        Self {
            roots: roots.into_iter(),
            projects: None,
            entries: None,
            parent: None,
            next_candidate: None,
            cutoff,
        }
    }

    /// Resume at the next source entry. An empty, incomplete page means the
    /// entry budget ran out before the next recent parent was found.
    fn read_turn(&mut self, agent: AgentKind, limit: usize) -> DiscoveryBatch {
        let mut page = DiscoveryBatch {
            agent,
            candidates: self.next_candidate.take().into_iter().collect(),
            complete: false,
        };
        let mut bytes = page.candidates.first().map_or(0, path_bytes);
        for _ in 0..VISITS_PER_TURN {
            if page.candidates.len() >= limit {
                break;
            }
            if let Some(parent) = &mut self.parent {
                if parent.read_child() {
                    continue;
                }
                let Some(log) = self
                    .parent
                    .take()
                    .and_then(|parent| parent.into_log(agent, self.cutoff))
                else {
                    continue;
                };
                bytes += path_bytes(&log);
                if bytes > MAX_PAGE_PATH_BYTES && !page.candidates.is_empty() {
                    self.next_candidate = Some(log);
                    break;
                }
                page.candidates.push(log);
                continue;
            }
            if let Some(entries) = &mut self.entries {
                match entries.next() {
                    Some(Ok(entry)) => self.parent = ParentActivity::open(entry, self.cutoff),
                    Some(Err(_)) => {}
                    None => self.entries = None,
                }
                continue;
            }
            if let Some(projects) = &mut self.projects {
                match projects.next() {
                    Some(Ok(project)) => self.entries = source_fs::read_dir(project.path()).ok(),
                    Some(Err(_)) => {}
                    None => self.projects = None,
                }
                continue;
            }
            let Some(root) = self.roots.next() else {
                page.complete = true;
                break;
            };
            self.projects = source_fs::read_dir(root).ok();
        }
        page
    }
}

impl ParentActivity {
    /// A recent file starts its own sweep. A real session directory starts
    /// a sweep only when its parent file is stale and its child roster changed.
    fn open(entry: DirEntry, cutoff: i64) -> Option<Self> {
        let path = entry.path();
        let name = path.file_name()?.to_str()?;
        if path
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("jsonl"))
            && !is_audit_log(&path)
            && let Some(updated_at) = file_mtime_epoch_blocking(&path)
            && updated_at >= cutoff
        {
            return Some(Self::with_children(path, updated_at));
        }
        if !entry.file_type().is_ok_and(|file_type| file_type.is_dir()) {
            return None;
        }
        let parent = path.with_file_name(format!("{name}.jsonl"));
        if is_audit_log(&parent)
            || subagents_dir_mtime_epoch_blocking(&parent).is_none_or(|mtime| mtime < cutoff)
        {
            return None;
        }
        let updated_at = file_mtime_epoch_blocking(&parent)?;
        (updated_at < cutoff).then(|| Self::with_children(parent, updated_at))
    }

    fn with_children(path: PathBuf, updated_at: i64) -> Self {
        let children = claude_subagents::subagents_dir(&path).and_then(|dir| {
            #[cfg(any(test, feature = "test-instrumentation"))]
            super::record_tracked_subagent_sweep(&path);
            source_fs::read_dir(dir).ok()
        });
        Self {
            path,
            updated_at,
            children,
        }
    }

    /// Count an unreadable child entry toward the turn's entry budget.
    fn read_child(&mut self) -> bool {
        let Some(entry) = self.children.as_mut().and_then(Iterator::next) else {
            return false;
        };
        if let Ok(entry) = entry {
            let path = entry.path();
            if claude_subagents::is_subagent_transcript(&path)
                && let Some(mtime) = file_mtime_epoch_blocking(&path)
            {
                self.updated_at = self.updated_at.max(mtime);
            }
        }
        true
    }

    fn into_log(self, agent: AgentKind, cutoff: i64) -> Option<SessionLog> {
        (self.updated_at >= cutoff).then_some(SessionLog {
            environment: Default::default(),
            agent_type: agent,
            source: SessionSource::File(self.path),
            updated_at: Some(self.updated_at),
        })
    }
}

fn path_bytes(log: &SessionLog) -> usize {
    match &log.source {
        SessionSource::File(path) => path.as_os_str().as_encoded_bytes().len(),
        _ => unreachable!("Claude transcript pages contain only file paths"),
    }
}

#[cfg(test)]
#[path = "tests/claude_pages_tests.rs"]
mod tests;
