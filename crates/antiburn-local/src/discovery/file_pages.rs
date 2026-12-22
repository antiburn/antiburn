//! Read a bounded part of an agent store before returning to the caller.

use std::{
    fs::{Metadata, ReadDir},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::UNIX_EPOCH,
};

use tokio::sync::{Semaphore, mpsc};

use super::{AgentKind, DiscoveryBatch, SessionLog, SessionSource, source_fs};

const VISITS_PER_TURN: usize = 256;
const MAX_PAGE_LOCATORS: usize = 64;
const MAX_PAGE_PATH_BYTES: usize = 128 * 1024;
static FILE_READERS: Semaphore = Semaphore::const_new(4);

/// One file store traversal. A depth-first walk retains one handle per level.
/// Reopening a store starts a new traversal; callers can see a locator again.
pub(super) struct FilePages {
    roots: std::vec::IntoIter<PathBuf>,
    directories: Vec<ReadDir>,
    next_file: Option<SessionLog>,
    min_depth: usize,
    max_depth: usize,
    accepts: fn(&Path, usize, bool) -> bool,
    has_gap: bool,
}

impl FilePages {
    /// Depth zero includes files directly under each store root.
    pub(super) fn new(roots: Vec<PathBuf>, min_depth: usize, max_depth: usize) -> Self {
        Self {
            roots: roots.into_iter(),
            directories: Vec::new(),
            next_file: None,
            min_depth,
            max_depth,
            accepts: |_, _, _| true,
            has_gap: false,
        }
    }

    /// Limit descent and file selection to the vendor's store layout.
    pub(super) fn with_layout(mut self, accepts: fn(&Path, usize, bool) -> bool) -> Self {
        self.accepts = accepts;
        self
    }

    fn read(
        &mut self,
        agent: AgentKind,
        limit: usize,
        matches: &impl Fn(&Path) -> bool,
    ) -> (DiscoveryBatch, bool) {
        let mut candidates = Vec::new();
        let mut bytes = 0;
        if let Some(candidate) = self.next_file.take() {
            bytes += file_path_bytes(&candidate);
            candidates.push(candidate);
        }
        for _ in 0..VISITS_PER_TURN {
            if candidates.len() >= limit {
                break;
            }
            let Some(directory) = self.directories.last_mut() else {
                let Some(root) = self.roots.next() else {
                    return (
                        DiscoveryBatch {
                            agent,
                            candidates,
                            complete: !self.has_gap,
                        },
                        true,
                    );
                };
                match source_fs::read_dir(root) {
                    Ok(entries) => self.directories.push(entries),
                    Err(error) if error.kind() == ErrorKind::NotFound => {}
                    Err(_) => self.has_gap = true,
                }
                continue;
            };
            let Some(entry) = directory.next() else {
                self.directories.pop();
                continue;
            };
            let Ok(entry) = entry else {
                self.has_gap = true;
                continue;
            };
            let Ok(file_type) = entry.file_type() else {
                self.has_gap = true;
                continue;
            };
            let path = entry.path();
            let depth = self.directories.len() - 1;
            if !(self.accepts)(&path, depth, file_type.is_dir()) {
                continue;
            }
            if file_type.is_dir() && depth < self.max_depth {
                if let Ok(entries) = source_fs::read_dir(path) {
                    self.directories.push(entries);
                } else {
                    self.has_gap = true;
                }
                continue;
            }
            if depth < self.min_depth {
                continue;
            }
            if !file_type.is_file() {
                self.has_gap |= file_type.is_symlink()
                    && if agent == AgentKind::Pi {
                        is_jsonl(&path)
                    } else {
                        matches(&path)
                    };
                continue;
            }
            if !matches(&path) {
                continue;
            }
            let Ok(metadata) = source_fs::listed_file_metadata(&path) else {
                self.has_gap = true;
                continue;
            };
            let candidate = SessionLog {
                agent_type: agent,
                source: SessionSource::File(path),
                updated_at: modified_epoch(&metadata),
                environment: Default::default(),
            };
            bytes += file_path_bytes(&candidate);
            if bytes > MAX_PAGE_PATH_BYTES && !candidates.is_empty() {
                self.next_file = Some(candidate);
                break;
            }
            candidates.push(candidate);
        }
        (
            DiscoveryBatch {
                agent,
                candidates,
                complete: false,
            },
            false,
        )
    }

    /// Read and send one page at a time. Stop if the consumer drops its receiver.
    pub(super) async fn send(
        mut self,
        agent: AgentKind,
        limit: usize,
        matches: impl Fn(&Path) -> bool + Send + Sync + 'static,
        sender: mpsc::Sender<DiscoveryBatch>,
    ) {
        let matches = std::sync::Arc::new(matches);
        let limit = limit.clamp(1, MAX_PAGE_LOCATORS);
        while let Ok(output) = sender.reserve().await {
            let Ok(permit) = FILE_READERS.acquire().await else {
                break;
            };
            let matches = matches.clone();
            let read = tokio::task::spawn_blocking(move || {
                let _permit = permit;
                let page = self.read(agent, limit, &*matches);
                (self, page)
            });
            let (next, (page, done)) = match read.await {
                Ok(result) => result,
                Err(error) => {
                    tracing::warn!(%error, "agent file discovery stopped");
                    break;
                }
            };
            self = next;
            if done || !page.candidates.is_empty() {
                output.send(page);
            }
            if done {
                break;
            }
        }
    }

    /// Collect pages for callers that still need a complete result.
    pub(super) async fn collect(
        self,
        agent: AgentKind,
        matches: impl Fn(&Path) -> bool + Send + Sync + 'static,
    ) -> Vec<SessionLog> {
        let (sender, mut receiver) = mpsc::channel::<DiscoveryBatch>(1);
        let collect = async {
            let mut logs = Vec::new();
            while let Some(page) = receiver.recv().await {
                logs.extend(page.candidates);
            }
            logs
        };
        let (_, logs) = tokio::join!(
            self.send(agent, MAX_PAGE_LOCATORS, matches, sender),
            collect
        );
        logs
    }
}

pub(super) fn is_jsonl(path: &Path) -> bool {
    path.extension()
        .and_then(|extension| extension.to_str())
        .is_some_and(|extension| extension.eq_ignore_ascii_case("jsonl"))
}

fn modified_epoch(metadata: &Metadata) -> Option<i64> {
    let duration = metadata.modified().ok()?.duration_since(UNIX_EPOCH).ok()?;
    i64::try_from(duration.as_secs()).ok()
}

fn file_path_bytes(log: &SessionLog) -> usize {
    match &log.source {
        SessionSource::File(path) => path.as_os_str().as_encoded_bytes().len(),
        _ => unreachable!("file pages only contain file locators"),
    }
}

#[cfg(test)]
#[path = "tests/file_pages_tests.rs"]
mod tests;
