//! Remember the activity of a complete, expired Pi file until its source changes.

use super::{AgentKind, DescriptionLog, SessionLog, SessionSource};
use antiburn_local::discovery::{SourceStat, session_history};
use std::{
    collections::{HashMap, VecDeque},
    path::{Path, PathBuf},
    sync::{LazyLock, Mutex},
};

const MAX_FILES: usize = 2048;
static EXPIRED: LazyLock<Mutex<ExpiredFiles>> = LazyLock::new(Mutex::default);

#[derive(Default)]
struct ExpiredFiles {
    entries: HashMap<PathBuf, (SourceStat, i64)>,
    insertion_order: VecDeque<PathBuf>,
}

impl ExpiredFiles {
    fn insert(&mut self, path: PathBuf, entry: (SourceStat, i64)) {
        if let Some(existing) = self.entries.get_mut(&path) {
            *existing = entry;
            return;
        }
        if self.entries.len() == MAX_FILES {
            let oldest = self.insertion_order.pop_front().expect("full cache");
            self.entries.remove(&oldest);
        }
        self.insertion_order.push_back(path.clone());
        self.entries.insert(path, entry);
    }
}

/// Skip only expired leaves. A new worker directory or a change inside an
/// existing one can make the parent active without changing the parent file.
pub(super) async fn is_expired(log: &SessionLog, cutoff: i64) -> bool {
    let Some(path) = native_pi_path(log) else {
        return false;
    };
    let cached = match EXPIRED.lock() {
        Ok(cache) => cache.entries.get(path).cloned(),
        Err(_) => return false,
    };
    let Some((version, activity)) = cached else {
        return false;
    };
    if activity >= cutoff
        || session_history::file_history_stat(path).await.as_ref() != Some(&version)
    {
        return false;
    }
    let workers = path.with_extension("");
    tokio::task::spawn_blocking(move || {
        antiburn_local::discovery::source_path_access(&workers).is_allowed()
            && matches!(workers.try_exists(), Ok(false))
    })
    .await
    .unwrap_or(false)
}

/// Keep only complete first-party Pi reads with a verified date outside the
/// current window. The same stat must still match when the cache is used.
pub(super) async fn remember_expired(description: &DescriptionLog, cutoff: i64, now: i64) {
    let Some(path) = native_pi_path(&description.log) else {
        return;
    };
    let Some(read) = description.read.as_ref().map(|read| &read.source) else {
        return;
    };
    let Some((stat, content)) = read.stat.as_ref().zip(read.content.as_ref()) else {
        return;
    };
    if stat.size != content.len() as u64
        || stat.identity.is_none()
        || stat.modified_nanos.is_none()
        || stat.changed_nanos.is_none()
        || path.as_os_str().as_encoded_bytes().len() > 4096
    {
        return;
    }
    let path = path.to_path_buf();
    let stat = stat.clone();
    let content = content.clone();
    let session_id = description.key.provider_session_id().to_owned();
    let _ = tokio::task::spawn_blocking(move || {
        let Some(at) = session_history::verified_pi_activity(&content, &session_id, now)
            .filter(|&at| at < cutoff)
        else {
            return;
        };
        if let Ok(mut cache) = EXPIRED.lock() {
            cache.insert(path, (stat, at));
        }
    })
    .await;
}

fn native_pi_path(log: &SessionLog) -> Option<&Path> {
    match &log.source {
        SessionSource::File(path)
            if log.agent_type == AgentKind::Pi && log.environment.is_native() =>
        {
            Some(path)
        }
        _ => None,
    }
}

#[cfg(test)]
#[test]
fn expired_files_cache_evicts_the_oldest_entry_at_capacity() {
    let file = tempfile::NamedTempFile::new().unwrap();
    let stat = SourceStat::from_open_std_file(file.as_file()).unwrap();
    let mut cache = ExpiredFiles::default();
    for index in 0..=MAX_FILES {
        cache.insert(index.to_string().into(), (stat.clone(), 1));
    }
    assert_eq!(cache.entries.len(), MAX_FILES);
    assert!(!cache.entries.contains_key(Path::new("0")));
    assert!(
        cache
            .entries
            .contains_key(&PathBuf::from(MAX_FILES.to_string()))
    );
}

#[cfg(test)]
#[tokio::test]
async fn old_pi_cache_reopens_when_the_same_file_changes() {
    use super::{DiscoveryEnvironment, SessionKey, scan_read};
    use std::fs::{File, FileTimes};
    use std::time::{Duration, UNIX_EPOCH};

    let folder = tempfile::tempdir().unwrap();
    let path = folder
        .path()
        .canonicalize()
        .unwrap()
        .join("fixture_old.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"session","id":"old"}"#,
            "\n",
            r#"{"type":"message","timestamp":"2026-10-07T10:00:02Z","message":{"role":"user"}}"#,
            "\n",
        ),
    )
    .unwrap();
    let log = SessionLog {
        agent_type: AgentKind::Pi,
        source: SessionSource::File(path.clone()),
        updated_at: Some(1),
        environment: DiscoveryEnvironment::Native,
    };
    let description = DescriptionLog {
        pi_children: None,
        read: scan_read(&log).await,
        log: log.clone(),
        key: SessionKey::new("native", "pi", "old"),
        admission_revision: None,
    };
    let cutoff = 1_799_000_000;
    remember_expired(&description, cutoff, cutoff).await;
    assert!(is_expired(&log, cutoff).await);
    assert!(!is_expired(&log, 1_791_367_202).await);
    File::options()
        .write(true)
        .open(path)
        .unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(20)))
        .unwrap();
    assert!(!is_expired(&log, cutoff).await);
}
