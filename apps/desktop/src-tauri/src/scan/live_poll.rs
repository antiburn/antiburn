//! Poll active native transcript files for changes that the watcher does not report.
//!
//! Some writers keep transcript files open between records. File metadata
//! can change before the operating system sends a watcher notification.
//! Changed paths use the existing scan queue and its admission limits.
//! The poll waits longer when no native file session is active.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use tauri::{AppHandle, Manager};

use crate::store::Store;

use super::ScanController;
use super::watch::WatchBurst;

/// Poll cadence while the last poll found at least one active native file
/// session.
pub const LIVE_POLL_ACTIVE: Duration = Duration::from_secs(5);

/// Poll cadence while the last poll found none.
pub const LIVE_POLL_IDLE: Duration = Duration::from_secs(15);

/// One path's last-seen size and modification time.
type FileStamp = (u64, SystemTime);
type DatabaseStamps = HashMap<PathBuf, FileStamp>;

/// Only a completed database probe can suppress a timer poll. Expire even
/// successful stamps because a later metadata read can still fail.
#[derive(Default)]
pub(super) struct OpenCodePoll {
    pending: Option<DatabaseStamps>,
    successful: Option<(DatabaseStamps, tokio::time::Instant)>,
}

impl OpenCodePoll {
    pub(super) fn begin(
        &mut self,
        stamps: Option<DatabaseStamps>,
        now: tokio::time::Instant,
    ) -> bool {
        if let Some((last, expires)) = &self.successful
            && now < *expires
            && stamps.as_ref() == Some(last)
        {
            return false;
        }
        self.pending = stamps;
        true
    }

    pub(super) fn finish(&mut self, complete: bool, now: tokio::time::Instant) {
        self.successful = self
            .pending
            .take()
            .filter(|_| complete)
            .map(|stamps| (stamps, now + Duration::from_secs(60)));
    }
}

/// Compare both files. A WAL commit does not have to touch the database.
/// Unknown stamps must not suppress a poll. Watcher hints bypass this check.
pub(super) fn opencode_stamps() -> Option<DatabaseStamps> {
    let (paths, failed) =
        antiburn_local::discovery::agents::opencode::native_database_paths_with_failures();
    if failed {
        return None;
    }
    database_stamps(paths)
}

fn database_stamps(paths: Vec<PathBuf>) -> Option<DatabaseStamps> {
    let mut stamps = HashMap::new();
    for path in paths {
        let mut wal = path.as_os_str().to_owned();
        wal.push("-wal");
        for file in [path, PathBuf::from(wal)] {
            if !super::watch::source_path_allowed(&file) {
                return None;
            }
            match std::fs::metadata(&file) {
                Ok(metadata) => {
                    stamps.insert(file, (metadata.len(), metadata.modified().ok()?));
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(_) => return None,
            }
        }
    }
    // Legacy JSON stores have no database stamp.
    (!stamps.is_empty()).then_some(stamps)
}

/// Start the live poll. The returned handle is aborted when the app exits,
/// alongside the other schedulers.
pub fn spawn_live_poll(app: &AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut seen: HashMap<PathBuf, FileStamp> = HashMap::new();
        loop {
            let poll_app = app.clone();
            let result = tauri::async_runtime::spawn_blocking(move || {
                let next = poll_once(&poll_app, &mut seen);
                (seen, next)
            })
            .await;
            let (returned_seen, next) = match result {
                Ok(result) => result,
                Err(error) => {
                    ::tracing::error!(event = "scan_live_poll_task_failed", error = %error);
                    return;
                }
            };
            seen = returned_seen;
            tokio::time::sleep(next).await;
        }
    })
}

/// Run one poll and return how long to sleep before the next one.
fn poll_once(app: &AppHandle, seen: &mut HashMap<PathBuf, FileStamp>) -> Duration {
    // Check each wake so discovery can resume without an app restart.
    if !super::scheduled_scanning_allowed(app) {
        return LIVE_POLL_IDLE;
    }
    let now = crate::retention::unix_now();
    let labels = match app.state::<Store>().active_native_file_source_labels(now) {
        Ok(labels) => labels,
        Err(error) => {
            ::tracing::warn!(event = "scan_live_poll_query_failed", error = %error);
            return LIVE_POLL_IDLE;
        }
    };
    let active: Vec<PathBuf> = labels.into_iter().map(PathBuf::from).collect();
    let changed = changed_paths(seen, &active);
    if active.is_empty() {
        return LIVE_POLL_IDLE;
    }
    if !changed.is_empty() {
        let burst = build_burst(changed);
        ::tracing::debug!(event = "scan_live_poll_pushed", paths = burst.paths.len());
        app.state::<ScanController>().push_burst(burst);
    }
    LIVE_POLL_ACTIVE
}

/// Compare `active`'s current stat against what `seen` last recorded, and
/// return the paths whose size or modification time changed.
///
/// Queue first sightings too. A file can change after discovery and before
/// this poll first records its metadata. Without a refresh, a missed watcher
/// event can leave that change unseen until the next full pass.
/// A path outside `active` or with a stat error loses its saved stamp.
fn changed_paths(seen: &mut HashMap<PathBuf, FileStamp>, active: &[PathBuf]) -> Vec<PathBuf> {
    let active_set: std::collections::HashSet<&PathBuf> = active.iter().collect();
    seen.retain(|path, _| active_set.contains(path));

    let mut changed = Vec::new();
    for path in active {
        let Some(stamp) = stat(path) else {
            seen.remove(path);
            continue;
        };
        match seen.insert(path.clone(), stamp) {
            Some(previous) if previous == stamp => {}
            _ => changed.push(path.clone()),
        }
    }
    changed
}

fn stat(path: &Path) -> Option<FileStamp> {
    if !super::watch::source_path_allowed(path) {
        return None;
    }
    let metadata = std::fs::metadata(path).ok()?;
    let modified = metadata.modified().ok()?;
    Some((metadata.len(), modified))
}

/// Apply the watcher's path count and byte limits to one poll's changes.
fn build_burst(changed: Vec<PathBuf>) -> WatchBurst {
    let mut burst = WatchBurst::default();
    burst.merge(&WatchBurst {
        events: changed.len(),
        paths: changed,
        overflowed: false,
    });
    burst
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::io::Write;

    use tempfile::tempdir;

    use super::*;

    #[test]
    fn unchanged_database_retries_after_probe_failure_and_stamp_expiry() {
        let mut poll = OpenCodePoll::default();
        let now = tokio::time::Instant::now();
        let stamps = Some(HashMap::from([(
            PathBuf::from("opencode.db"),
            (1, SystemTime::UNIX_EPOCH),
        )]));
        assert!(poll.begin(stamps.clone(), now));
        poll.finish(false, now);
        assert!(poll.begin(stamps.clone(), now + Duration::from_secs(10)));
        poll.finish(true, now + Duration::from_secs(10));
        assert!(!poll.begin(stamps.clone(), now + Duration::from_secs(20)));
        assert!(poll.begin(stamps.clone(), now + Duration::from_secs(70)));
        poll.finish(false, now + Duration::from_secs(70));
        assert!(poll.begin(stamps, now + Duration::from_secs(80)));
    }

    #[test]
    fn opencode_poll_detects_wal_writes_and_checkpoints() {
        let dir = tempdir().unwrap();
        let db = dir.path().join("opencode-beta.db");
        let wal = dir.path().join("opencode-beta.db-wal");
        let stamps = || database_stamps(vec![db.clone()]);
        assert!(stamps().is_none());
        fs::write(&db, b"db").unwrap();
        let initial = stamps().unwrap();
        assert_eq!(stamps().unwrap(), initial);
        fs::write(&wal, b"write").unwrap();
        let written = stamps().unwrap();
        assert_ne!(written, initial);
        fs::write(&wal, b"more writes").unwrap();
        assert_ne!(stamps().unwrap(), written);
        fs::remove_file(&wal).unwrap();
        assert_eq!(stamps().unwrap(), initial);
    }
    use crate::scan::watch::{MAX_BURST_PATH_BYTES, MAX_BURST_PATHS};

    #[test]
    fn an_append_before_the_first_poll_is_pushed_without_another_write() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, b"first record\n").unwrap();
        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"record after discovery\n").unwrap();
        let mut seen = HashMap::new();

        let changed = changed_paths(&mut seen, std::slice::from_ref(&path));

        assert_eq!(changed, vec![path.clone()]);
        assert!(seen.contains_key(&path));
        assert!(changed_paths(&mut seen, &[path]).is_empty());
    }

    #[test]
    fn an_append_is_pushed_once_and_not_again_until_it_changes() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, b"first record\n").unwrap();
        let mut seen = HashMap::new();
        changed_paths(&mut seen, std::slice::from_ref(&path));

        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"second record\n").unwrap();
        drop(file);
        let first_poll = changed_paths(&mut seen, std::slice::from_ref(&path));
        let second_poll = changed_paths(&mut seen, std::slice::from_ref(&path));

        assert_eq!(first_poll, vec![path]);
        assert!(second_poll.is_empty());
    }

    #[test]
    fn a_path_leaving_the_active_set_is_forgotten() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("session.jsonl");
        fs::write(&path, b"first record\n").unwrap();
        let mut seen = HashMap::new();
        changed_paths(&mut seen, std::slice::from_ref(&path));

        // The session goes inactive: an empty active set forgets its stamp.
        changed_paths(&mut seen, &[]);
        assert!(seen.is_empty());

        let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
        file.write_all(b"record while inactive\n").unwrap();

        let changed = changed_paths(&mut seen, std::slice::from_ref(&path));
        assert_eq!(changed, vec![path.clone()]);
        assert!(seen.contains_key(&path));
    }

    #[test]
    fn a_missing_file_is_dropped_and_not_pushed() {
        let dir = tempdir().unwrap();
        let path = dir.path().join("gone.jsonl");
        fs::write(&path, b"first record\n").unwrap();
        let mut seen = HashMap::new();
        changed_paths(&mut seen, std::slice::from_ref(&path));

        fs::remove_file(&path).unwrap();
        let changed = changed_paths(&mut seen, std::slice::from_ref(&path));

        assert!(changed.is_empty());
        assert!(!seen.contains_key(&path));

        fs::write(&path, b"restored record\n").unwrap();
        assert_eq!(
            changed_paths(&mut seen, std::slice::from_ref(&path)),
            vec![path]
        );
    }

    #[test]
    fn build_burst_bounds_and_overflows_past_the_watcher_limit() {
        let changed: Vec<PathBuf> = (0..MAX_BURST_PATHS + 5)
            .map(|index| PathBuf::from(format!("/session-{index}.jsonl")))
            .collect();

        let burst = build_burst(changed);

        assert_eq!(burst.paths.len(), MAX_BURST_PATHS);
        assert_eq!(burst.events, MAX_BURST_PATHS + 5);
        assert!(burst.overflowed);
    }

    #[test]
    fn build_burst_preserves_byte_limits_and_overflow_wakes() {
        let oversized = PathBuf::from(format!("/{}", "x".repeat(MAX_BURST_PATH_BYTES)));

        let burst = build_burst(vec![oversized]);

        assert!(burst.paths.is_empty());
        assert_eq!(burst.events, 1);
        assert!(burst.overflowed);
    }
}
