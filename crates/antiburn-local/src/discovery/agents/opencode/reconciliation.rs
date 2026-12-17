//! Resume native SQLite discovery without retaining an open snapshot.

use super::*;
use crate::discovery::{
    DiscoveryBatch, dedupe_environment_sessions, send_discovery_batches, source_fs,
};
use std::time::{Instant, SystemTime};
use tokio::sync::mpsc::Sender;

#[cfg(test)]
#[path = "../tests/opencode_reconciliation_integration_tests.rs"]
mod tests;

const PAGES: usize = 8;
const ROWS: usize = 256;
const RECHECK: Duration = Duration::from_secs(1800);

#[derive(Clone, PartialEq)]
struct Stamp {
    identity: String,
    database: (u64, SystemTime),
    wal: Option<(u64, SystemTime)>,
}

fn stamp(path: &Path) -> Option<Stamp> {
    let mut wal = path.as_os_str().to_owned();
    wal.push("-wal");
    let metadata = source_fs::metadata(path).ok()?;
    let wal = match source_fs::metadata(PathBuf::from(wal)) {
        Ok(file) => Some((file.len(), file.modified().ok()?)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    Some(Stamp {
        identity: database_identity_at_path(path)?,
        database: (metadata.len(), metadata.modified().ok()?),
        wal,
    })
}

#[derive(Clone)]
struct Sweep {
    path: PathBuf,
    start: Option<Stamp>,
    cutoff: i64,
    next: Option<DatabaseDiscoveryCheckpoint>,
}

impl Sweep {
    /// Keep the fixed range across writes. The page reader rejects a checkpoint
    /// if the database identity or schema changes.
    fn resume(&mut self, current: Option<Stamp>, cutoff: i64) {
        if self.next.is_none() {
            self.start = current;
            self.cutoff = cutoff;
        } else if self.start != current {
            self.start = None;
        }
    }
}

/// Keep one cursor per store. Clone before a pass and commit the copy only
/// after the consumer saves its batches. A restart begins a fresh sweep.
#[derive(Clone, Default)]
pub struct DatabaseReconciliation {
    pending: VecDeque<Sweep>,
    retries: HashMap<PathBuf, (Sweep, Instant)>,
    completed: HashMap<PathBuf, (Stamp, Instant, i64)>,
    incomplete: bool,
    revisit: bool,
}

impl DatabaseReconciliation {
    /// A fixed range can finish even when writes require a new sweep.
    /// Use this result to settle only work captured before the first slice.
    pub fn range_complete(&self) -> bool {
        !self.incomplete
    }

    /// A failed store still needs coverage, but it must not stall other providers.
    pub fn active_ranges_finished(&self) -> bool {
        self.pending.is_empty()
    }

    /// A watcher can detect an edit that preserves the size and timestamp.
    /// Finish any open ranges before revisiting rows behind their cursors.
    pub fn invalidate(&mut self) {
        self.completed.clear();
        for sweep in &mut self.pending {
            sweep.start = None;
        }
        for (sweep, _) in self.retries.values_mut() {
            sweep.start = None;
        }
    }

    /// Read at most eight SQLite pages across all stores. Scheduled full
    /// passes also read the complete legacy JSON window. Return the delay
    /// before the next SQLite slice, or `None` when no work remains.
    pub async fn advance(
        &mut self,
        now: i64,
        since_secs: i64,
        include_legacy: bool,
        batch_size: usize,
        sender: Sender<DiscoveryBatch>,
    ) -> Option<Duration> {
        self.advance_in(
            data_roots(),
            now,
            since_secs,
            include_legacy,
            batch_size,
            sender,
        )
        .await
    }

    async fn advance_in(
        &mut self,
        roots: Vec<PathBuf>,
        now: i64,
        since_secs: i64,
        include_legacy: bool,
        batch_size: usize,
        sender: Sender<DiscoveryBatch>,
    ) -> Option<Duration> {
        let retry = Some(Duration::from_secs(30));
        let continuing = !self.pending.is_empty();
        self.incomplete = true;
        let inventory = tokio::task::spawn_blocking(move || {
            let mut paths = BTreeMap::new();
            let mut legacy = Vec::new();
            let mut failed = false;
            for root in roots {
                match existing_database_paths(&root) {
                    Ok(found) if found.is_empty() => legacy.push(root),
                    Ok(found) => paths.extend(found.into_iter().map(|path| {
                        let current = stamp(&path);
                        (path, current)
                    })),
                    Err(stage) => {
                        tracing::warn!(event = "opencode_sqlite_paths_failed", stage);
                        failed = true;
                    }
                }
            }
            (paths, legacy, failed)
        })
        .await;
        let Ok((mut paths, legacy, mut failed)) = inventory else {
            tracing::warn!(event = "opencode_sqlite_discovery_worker_failed");
            return retry;
        };
        let cutoff = now.saturating_sub(since_secs.max(0));
        self.completed.retain(|path, (last, at, previous)| {
            at.elapsed() < RECHECK
                && *previous <= cutoff
                && paths.get(path).and_then(Option::as_ref) == Some(last)
        });
        self.pending.retain_mut(|sweep| {
            if sweep.cutoff > cutoff {
                return false;
            }
            let Some(current) = paths.remove(&sweep.path) else {
                return false;
            };
            sweep.resume(current, cutoff);
            true
        });
        self.retries.retain(|path, _| paths.contains_key(path));
        for (path, start) in paths {
            if let Some((_, due)) = self.retries.get(&path)
                && *due > Instant::now()
            {
                continue;
            }
            if !self.completed.contains_key(&path) {
                // Freeze the store set too. An active store that finished
                // early must not extend another store's fixed range.
                if continuing {
                    self.revisit = true;
                    continue;
                }
                if let Some((mut sweep, _)) = self.retries.remove(&path)
                    && sweep.cutoff <= cutoff
                {
                    sweep.resume(start, cutoff);
                    self.pending.push_back(sweep);
                    continue;
                }
                self.pending.push_back(Sweep {
                    path,
                    start,
                    cutoff,
                    next: None,
                });
            }
        }
        for _ in 0..PAGES {
            let Some(mut sweep) = self.pending.pop_front() else {
                break;
            };
            let page = tokio::select! {
                _ = sender.closed() => return retry,
                result = read_database_page(sweep.path.clone(), sweep.cutoff, ROWS, sweep.next.clone()) => result,
            };
            let mut page = match page {
                Ok(page) => page,
                Err(stage) => {
                    tracing::warn!(event = "opencode_sqlite_discovery_failed", stage);
                    if stage == "database_checkpoint_changed" {
                        sweep.next = None;
                        sweep.start = None;
                    }
                    self.retries.insert(
                        sweep.path.clone(),
                        (sweep, Instant::now() + Duration::from_secs(30)),
                    );
                    continue;
                }
            };
            if !page.logs.is_empty()
                && !send_discovery_batches(
                    AgentKind::OpenCode,
                    &mut page.logs,
                    batch_size,
                    false,
                    &sender,
                )
                .await
            {
                return retry;
            }
            sweep.next = page.next;
            if sweep.next.is_some() {
                self.pending.push_back(sweep);
            } else {
                let path = sweep.path.clone();
                let end = tokio::task::spawn_blocking(move || stamp(&path))
                    .await
                    .ok()
                    .flatten();
                if let Some(start) = sweep.start
                    && Some(&start) == end.as_ref()
                {
                    self.completed
                        .insert(sweep.path, (start, Instant::now(), sweep.cutoff));
                } else {
                    self.revisit = true;
                }
            }
        }
        let more = !self.pending.is_empty();
        failed |= !self.retries.is_empty();
        if include_legacy {
            let mut logs = tokio::select! {
                _ = sender.closed() => return retry,
                logs = discover_recent_in_impl(&legacy, now, since_secs, false) => logs,
            };
            dedupe_environment_sessions(&mut logs);
            if !send_discovery_batches(
                AgentKind::OpenCode,
                &mut logs,
                batch_size,
                !more && !failed,
                &sender,
            )
            .await
            {
                return retry;
            }
        }
        self.incomplete = more || failed;
        if more || std::mem::take(&mut self.revisit) {
            Some(Duration::from_secs(5))
        } else if failed {
            retry
        } else {
            None
        }
    }
}
