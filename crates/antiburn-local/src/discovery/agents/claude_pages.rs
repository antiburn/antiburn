//! Source pages for native Claude Code parent transcripts.

use std::collections::HashMap;
use std::fs::ReadDir;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use tokio::sync::{Semaphore, mpsc};

use super::{
    AgentKind, DiscoveryBatch, ForkJobLog, SessionLog, SessionSource, file_mtime,
    file_mtime_epoch_blocking, interactive_fork_jobs, is_audit_log, is_cli_session_id,
    log_roots_in, merge_session_log, read_desktop_manifest, recent_desktop_manifest_files,
    subagents_dir_mtime_epoch_blocking,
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
    if !wait_for_slot(&sender).await {
        return;
    }
    let cutoff = now - since_secs;
    let roots: Arc<[PathBuf]> = tokio::select! {
        _ = sender.closed() => return,
        roots = log_roots_in(home) => roots.into(),
    };
    let companions = tokio::select! {
        _ = sender.closed() => return,
        sources = recent_companions(home, roots.clone(), now, since_secs, &sender) => sources,
    };
    let limit = batch_size.clamp(1, MAX_PAGE_LOCATORS);
    send_transcript_pages(
        TranscriptPages::new(roots, cutoff),
        companions,
        agent,
        limit,
        sender,
    )
    .await;
}

struct Companions {
    manifests: HashMap<String, SessionLog>,
    forks: HashMap<String, Vec<ForkJobLog>>,
}

async fn send_transcript_pages(
    mut pages: TranscriptPages,
    Companions {
        mut manifests,
        mut forks,
    }: Companions,
    agent: AgentKind,
    limit: usize,
    sender: mpsc::Sender<DiscoveryBatch>,
) {
    let cutoff = pages.cutoff;
    loop {
        let Some((next, page)) = read_source_turn(&sender, move || {
            let page = pages.read_turn(agent, limit);
            (pages, page)
        })
        .await
        else {
            return;
        };
        pages = next;
        let mut candidates = Vec::new();
        for log in page.candidates {
            let label = log.source_label();
            let manifest = manifests.remove(&label);
            if let Some((fork, updated_at)) =
                recent_fork(forks.remove(&label).unwrap_or_default(), cutoff).await
            {
                if !send(&sender, agent, std::mem::take(&mut candidates), false).await
                    || !send_fork(&sender, agent, fork, updated_at).await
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

    for (label, jobs) in forks {
        if !wait_for_slot(&sender).await {
            return;
        }
        if let Some((fork, updated_at)) = recent_fork(jobs, cutoff).await {
            manifests.remove(&label);
            if !send_fork(&sender, agent, fork, updated_at).await {
                return;
            }
        }
    }
    for manifest in manifests.into_values() {
        if !send(&sender, agent, vec![manifest], false).await {
            return;
        }
    }
    send(&sender, agent, Vec::new(), true).await;
}

/// Keep companion bindings only for the IDs named by manifests and jobs.
async fn recent_companions(
    home: &Path,
    roots: Arc<[PathBuf]>,
    now: i64,
    since_secs: i64,
    sender: &mpsc::Sender<DiscoveryBatch>,
) -> Companions {
    let mut transcripts = CompanionLookup::new(roots);
    let mut manifests = HashMap::new();
    for file in recent_desktop_manifest_files(home, now, since_secs).await {
        if !wait_for_slot(sender).await {
            break;
        }
        if let Some(manifest) = read_desktop_manifest(home, file.path, file.mtime_epoch).await {
            let transcript = transcripts.resolve(&manifest.session_id, sender).await;
            merge_session_log(&mut manifests, manifest.into_session_log(transcript));
        }
    }
    let mut forks: HashMap<_, Vec<_>> = HashMap::new();
    for job in interactive_fork_jobs(home).await {
        if !wait_for_slot(sender).await {
            break;
        }
        let transcript = transcripts.resolve(&job.session_id, sender).await;
        let fork = ForkJobLog { job, transcript };
        forks.entry(fork.label()).or_default().push(fork);
    }
    Companions { manifests, forks }
}

/// Resolve a named transcript with exact filename probes in project order.
/// Cache only requested IDs, including misses. One probe does not walk any
/// transcript directory, even if it holds years of history.
struct CompanionLookup {
    roots: Arc<[PathBuf]>,
    resolved: HashMap<String, Option<PathBuf>>,
}

impl CompanionLookup {
    fn new(roots: Arc<[PathBuf]>) -> Self {
        Self {
            roots,
            resolved: HashMap::new(),
        }
    }

    async fn resolve(
        &mut self,
        session_id: &str,
        sender: &mpsc::Sender<DiscoveryBatch>,
    ) -> Option<PathBuf> {
        if !is_cli_session_id(session_id) {
            return None;
        }
        let name = format!("{session_id}.jsonl");
        if is_audit_log(Path::new(&name)) {
            return None;
        }
        if let Some(path) = self.resolved.get(session_id) {
            return path.clone();
        }
        let mut projects = ProjectDirectories::new(self.roots.clone());
        let name: Arc<str> = name.into();
        loop {
            let name = name.clone();
            let (next, result) = read_source_turn(sender, move || {
                let result = projects.probe_turn(&name);
                (projects, result)
            })
            .await?;
            projects = next;
            match result {
                ProjectStep::Path(path) => {
                    self.resolved
                        .insert(session_id.to_owned(), Some(path.clone()));
                    return Some(path);
                }
                ProjectStep::Complete => {
                    self.resolved.insert(session_id.to_owned(), None);
                    return None;
                }
                ProjectStep::Continue => {}
            }
        }
    }
}

/// Choose the last eligible job for a binding. A job that was stale during
/// lookup can become recent when Claude appends to its transcript.
async fn recent_fork(jobs: Vec<ForkJobLog>, cutoff: i64) -> Option<(ForkJobLog, i64)> {
    let transcript_mtime = file_mtime(jobs.last()?.transcript.as_deref()).await;
    jobs.into_iter().rev().find_map(|fork| {
        let updated_at = transcript_mtime.max(fork.job.state_mtime);
        (updated_at >= cutoff).then_some((fork, updated_at))
    })
}

/// A fork can carry a full transcript. Wait for a channel slot before reading
/// its body and send it alone so one page never stages several fork transcripts.
async fn send_fork(
    sender: &mpsc::Sender<DiscoveryBatch>,
    agent: AgentKind,
    fork: ForkJobLog,
    updated_at: i64,
) -> bool {
    let Ok(permit) = sender.reserve().await else {
        return false;
    };
    let log = tokio::select! {
        _ = sender.closed() => return false,
        log = fork.into_session_log(updated_at) => log,
    };
    permit.send(DiscoveryBatch {
        agent,
        candidates: vec![log],
        complete: false,
    });
    true
}

/// Pause source work when the channel is full without holding a slot during I/O.
async fn wait_for_slot(sender: &mpsc::Sender<DiscoveryBatch>) -> bool {
    sender.reserve().await.is_ok()
}

/// Limit filesystem turns across scans. A started blocking turn can finish
/// after the consumer closes its channel.
async fn read_source_turn<T: Send + 'static>(
    sender: &mpsc::Sender<DiscoveryBatch>,
    read: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    if !wait_for_slot(sender).await {
        return None;
    }
    let permit = tokio::select! {
        _ = sender.closed() => return None,
        result = FILE_READERS.acquire() => result.ok()?,
    };
    match tokio::task::spawn_blocking(move || {
        let _permit = permit;
        read()
    })
    .await
    {
        Ok(result) => Some(result),
        Err(error) => {
            tracing::warn!(%error, "Claude source discovery stopped");
            None
        }
    }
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
    projects: ProjectDirectories,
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

/// Visit project directories in lookup order without keeping a project list.
struct ProjectDirectories {
    roots: Arc<[PathBuf]>,
    next_root: usize,
    entries: Option<ReadDir>,
}

enum ProjectStep {
    Path(PathBuf),
    Continue,
    Complete,
}

impl ProjectDirectories {
    fn new(roots: Arc<[PathBuf]>) -> Self {
        Self {
            roots,
            next_root: 0,
            entries: None,
        }
    }

    /// Open one root or visit one entry. The entry can be a non-directory.
    fn visit(&mut self) -> ProjectStep {
        if let Some(entries) = &mut self.entries {
            return match entries.next() {
                Some(Ok(entry)) => ProjectStep::Path(entry.path()),
                Some(Err(_)) => ProjectStep::Continue,
                None => {
                    self.entries = None;
                    ProjectStep::Continue
                }
            };
        }
        let Some(root) = self.roots.get(self.next_root) else {
            return ProjectStep::Complete;
        };
        self.next_root += 1;
        self.entries = source_fs::read_dir(root).ok();
        ProjectStep::Continue
    }

    /// Probe the exact name in each project. Do not list any transcript files.
    fn probe_turn(&mut self, name: &str) -> ProjectStep {
        for _ in 0..VISITS_PER_TURN {
            match self.visit() {
                ProjectStep::Path(project) => {
                    let path = project.join(name);
                    if source_fs::is_file(&path) {
                        // Use the directory entry's spelling on case-insensitive
                        // volumes so the binding matches the transcript page.
                        let canonical = path.canonicalize().ok();
                        let actual_name = canonical
                            .as_deref()
                            .and_then(Path::file_name)
                            .and_then(|actual| actual.to_str())
                            .filter(|actual| actual.eq_ignore_ascii_case(name));
                        return ProjectStep::Path(
                            actual_name.map_or(path, |actual| project.join(actual)),
                        );
                    }
                }
                ProjectStep::Continue => {}
                ProjectStep::Complete => return ProjectStep::Complete,
            }
        }
        ProjectStep::Continue
    }
}

impl TranscriptPages {
    fn new(roots: Arc<[PathBuf]>, cutoff: i64) -> Self {
        Self {
            projects: ProjectDirectories::new(roots),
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
                    Some(Ok(entry)) => {
                        self.parent = ParentActivity::open(entry.path(), self.cutoff)
                    }
                    Some(Err(_)) => {}
                    None => self.entries = None,
                }
                continue;
            }
            match self.projects.visit() {
                ProjectStep::Path(project) => self.entries = source_fs::read_dir(project).ok(),
                ProjectStep::Continue => {}
                ProjectStep::Complete => {
                    page.complete = true;
                    break;
                }
            }
        }
        page
    }
}

impl ParentActivity {
    /// Use the transcript entry for both fresh and stale parents. A stale
    /// transcript needs a real session directory and a recent child roster.
    fn open(path: PathBuf, cutoff: i64) -> Option<Self> {
        path.file_name()?.to_str()?;
        if !path.extension()?.to_str()?.eq_ignore_ascii_case("jsonl") || is_audit_log(&path) {
            return None;
        }
        let updated_at = file_mtime_epoch_blocking(&path)?;
        let children = claude_subagents::subagents_dir(&path).and_then(|dir| {
            if updated_at < cutoff {
                let session = dir.parent()?;
                if subagents_dir_mtime_epoch_blocking(&path).is_none_or(|mtime| mtime < cutoff)
                    || source_fs::admit(session).is_err()
                    || !std::fs::symlink_metadata(session).is_ok_and(|metadata| metadata.is_dir())
                {
                    return None;
                }
            }
            #[cfg(any(test, feature = "test-instrumentation"))]
            super::record_tracked_subagent_sweep(&path);
            source_fs::read_dir(dir).ok()
        });
        Some(Self {
            path,
            updated_at,
            children,
        })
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
        // A large child sweep can span turns while Claude appends to the file.
        let updated_at = if self.children.is_some() {
            self.updated_at
                .max(file_mtime_epoch_blocking(&self.path).unwrap_or_default())
        } else {
            self.updated_at
        };
        (updated_at >= cutoff).then_some(SessionLog {
            environment: Default::default(),
            agent_type: agent,
            source: SessionSource::File(self.path),
            updated_at: Some(updated_at),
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
