//! Reuse a complete ownership check only after a new listing and file opens.

use super::*;
use std::collections::VecDeque;
use std::sync::Mutex;

// Bound retained paths across families. Large trees still use normal verification.
const MAX_PATHS: usize = 1024;
static ROSTERS: Mutex<VecDeque<Roster>> = Mutex::new(VecDeque::new());

struct Roster {
    parent: PathBuf,
    versions: BTreeMap<PathBuf, SourceStat>,
    children: BTreeMap<String, PathBuf>,
}

/// Reopen through source_fs even on hits. Never cache permission decisions,
/// failed reads, incomplete trees or paths taken from transcript content.
pub(super) fn verified_tree(parent: PathBuf, files: Vec<SessionLog>) -> BTreeMap<String, PathBuf> {
    let paths = files.iter().filter_map(|log| match &log.source {
        SessionSource::File(path) => Some(path),
        _ => None,
    });
    let Some(before) = std::iter::once(&parent)
        .chain(paths)
        .map(|path| Some((path.clone(), generation(path)?)))
        .collect::<Option<BTreeMap<_, _>>>()
    else {
        return BTreeMap::new();
    };
    let cacheable = before.len() <= MAX_PATHS
        && before.iter().all(|(path, stat)| {
            path.as_os_str().len() <= 4096
                && stat.modified_nanos.is_some()
                && stat.changed_nanos.is_some()
        });
    let cached = ROSTERS.lock().ok().and_then(|cache| {
        cache
            .iter()
            .find(|r| r.parent == parent && r.versions == before)
            .map(|hit| hit.children.clone())
    });
    let count = files.len();
    let hit = cached.is_some();
    let children = cached.unwrap_or_else(|| verify_tree(parent.clone(), files, MAX_JOURNAL * 4));
    // Recheck launchers last, after their workers. A cache hit can race a
    // replacement just as a journal read can.
    let mut checks = before.iter().collect::<Vec<_>>();
    checks.sort_by_cached_key(|(path, _)| std::cmp::Reverse(path.components().count()));
    if checks
        .into_iter()
        .any(|(path, version)| generation(path).as_ref() != Some(version))
    {
        return BTreeMap::new();
    }
    if !hit
        && cacheable
        && children.len() == count
        && let Ok(mut cache) = ROSTERS.lock()
    {
        cache.retain(|r| r.parent != parent);
        let mut paths = cache.iter().map(|r| r.versions.len()).sum::<usize>() + before.len();
        while paths > MAX_PATHS {
            paths -= cache
                .pop_front()
                .expect("the new roster fits alone")
                .versions
                .len();
        }
        cache.push_back(Roster {
            parent,
            versions: before,
            children: children.clone(),
        });
    }
    children
}
