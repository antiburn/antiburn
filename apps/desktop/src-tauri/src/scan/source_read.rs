//! Verify unchanged file sources and carry activity with each refreshed preview.

use super::{
    AgentKind, SessionLog, SessionRecord, SessionSource, scanner, session_log_read,
    subagent_children_for,
};
use antiburn_local::discovery::{FingerprintInputs, SourceRead, SourceStat};
use std::path::PathBuf;

/// Stat the children and read Claude sidecars in one blocking task per parent.
/// Refresh legacy size cursors once. They cannot rule out a same-size replacement.
pub(super) async fn source_activity_cursor(
    agent: AgentKind,
    parent: &std::path::Path,
    size: u64,
    children: &[PathBuf],
) -> Option<String> {
    if children.is_empty() {
        return Some(activity_cursor(parent, size, &[]));
    }
    let parent = parent.to_path_buf();
    let children = children.to_vec();
    tokio::task::spawn_blocking(move || {
        use antiburn_local::discovery::source_version::{
            child_file_generation, claude_sidecar_fingerprint,
        };
        let mut generations = Vec::with_capacity(children.len());
        for path in &children {
            let generation = match child_file_generation(path) {
                Some(generation) => generation,
                // A child can disappear after listing. Other errors leave
                // its identity unknown, so do not cache those failures.
                None if agent == AgentKind::Claude && !path.try_exists().ok()? => {
                    "missing".to_owned()
                }
                None => return None,
            };
            let sidecar = if agent == AgentKind::Claude {
                Some(claude_sidecar_fingerprint(path).ok()?)
            } else {
                None
            };
            generations.push((path, generation, sidecar));
        }
        serde_json::to_string(&(parent, size, generations)).ok()
    })
    .await
    .ok()
    .flatten()
}

/// Keep the stored order and string encoding stable. A format change would
/// queue fresh analysis for every session that uses a size cursor.
pub(super) fn activity_cursor(
    parent: &std::path::Path,
    parent_size: u64,
    children: &[(PathBuf, Option<u64>)],
) -> String {
    let mut cursor_parts = vec![[
        "parent".to_string(),
        parent.to_string_lossy().into_owned(),
        parent_size.to_string(),
    ]];
    for (child, child_size) in children {
        cursor_parts.push([
            "child".to_string(),
            child.to_string_lossy().into_owned(),
            child_size.map_or_else(|| "missing".to_string(), |size| size.to_string()),
        ]);
    }
    cursor_parts.sort_unstable();
    serde_json::to_string(&cursor_parts).expect("activity cursor is serializable")
}

/// Activity refers to this exact preview. Child files and tails have separate reads.
pub(super) struct ScanRead {
    pub(super) source: SourceRead,
    pub(super) activity: Option<i64>,
}

impl ScanRead {
    pub(super) fn parent_matches(&self, previous: &SessionRecord) -> bool {
        let Some(stat) = self.source.stat.clone() else {
            return false;
        };
        let inputs = FingerprintInputs {
            stat,
            head_hash: self.source.head_hash,
        };
        previous.source_fingerprint.as_deref() == Some(inputs.fingerprint().as_str())
    }

    /// A growing file can move a known event outside both bounded reads.
    pub(super) fn grew_since(&self, previous: &SessionRecord) -> bool {
        let Some(stat) = self.source.stat.as_ref() else {
            return false;
        };
        previous
            .source_fingerprint
            .as_deref()
            .and_then(FingerprintInputs::parse)
            .is_some_and(|old| same_file_grew(&old.stat, stat))
    }
}

type FamilyCursor = (PathBuf, u64, Vec<(PathBuf, String, serde::de::IgnoredAny)>);

/// The previous event can belong to a worker whose last useful line moved
/// outside the tail. Keep it only for the same parent and child roster.
pub(super) fn keep_child_activity(previous: &SessionRecord, read: &ScanRead, cursor: &str) -> bool {
    if cursor.is_empty() || !read.parent_matches(previous) {
        return false;
    }
    if cursor == previous.activity_cursor {
        return true;
    }
    let (Ok((old_parent, _, old)), Ok((parent, _, new))) = (
        serde_json::from_str::<FamilyCursor>(&previous.activity_cursor),
        serde_json::from_str::<FamilyCursor>(cursor),
    ) else {
        return false;
    };
    parent == old_parent
        && old.len() == new.len()
        && !old.is_empty()
        && old
            .iter()
            .zip(&new)
            .all(|((path, before, _), (current, after, _))| path == current && before == after)
}

fn same_file_grew(old: &SourceStat, new: &SourceStat) -> bool {
    old.identity.is_some() && old.identity == new.identity && old.size < new.size
}

/// Keep each tail's timestamp so one worker cannot hide another's activity.
pub(super) async fn worker_activity(
    children: &[PathBuf],
    agent: AgentKind,
) -> Vec<(&PathBuf, Option<i64>)> {
    let mut workers = Vec::with_capacity(children.len());
    for child in children {
        let at = super::session_source_tail(&SessionSource::File(child.clone()))
            .await
            .and_then(|tail| scanner::max_activity_event_epoch(&tail, agent));
        workers.push((child, at));
    }
    workers
}

/// Limit extra transcript reads across one family, including unchanged files.
/// This allows recovery past the 16 MiB preview without scanning arbitrary logs.
const FAMILY_RECOVERY_BYTES: u64 = 32 * 1024 * 1024;

struct ParentPreview {
    path: PathBuf,
    stat: SourceStat,
    complete_bytes: u64,
    visible: Option<i64>,
    previous: Option<i64>,
}

pub(super) fn recovery_epoch(previous: &SessionRecord) -> Option<i64> {
    previous.updated_at_epoch.or_else(|| {
        previous
            .activity_cursor
            .strip_prefix(SessionRecord::ACTIVITY_RETRY_PREFIX)?
            .parse()
            .ok()
    })
}

/// Check each changed transcript whose own bounded reads did not
/// reveal a newer event. An unchanged transcript cannot
/// improve on the previous maximum. Check those files only if the changed
/// files lost that event and the cursor does not identify its owner.
/// Include the parent only when the preview did not cover it. On error the
/// caller must leave activity unknown and retry without caching the generation.
pub(super) async fn recover_family_activity(
    parent: Option<(&PathBuf, Option<i64>)>,
    workers: &[(&PathBuf, Option<i64>)],
    agent: AgentKind,
    previous: &SessionRecord,
    read: Option<&ScanRead>,
    visible: Option<i64>,
    cursor: &str,
) -> Result<Option<i64>, ()> {
    let epoch = recovery_epoch(previous);
    let previous_cursor = &previous.activity_cursor;
    if agent != AgentKind::Claude
        && (!matches!(agent, AgentKind::Pi | AgentKind::Codex)
            || (previous.subagent_count == 0 && workers.is_empty()))
    {
        return Ok(None);
    }
    // A changed worker can contain a later event before an old tail, even
    // when another worker still shows the previous maximum.
    let needs_recovery = |at: Option<i64>| epoch >= at;
    let parent = parent.filter(|(_, at)| needs_recovery(*at));
    if parent.is_none() && !workers.iter().any(|(_, at)| needs_recovery(*at)) {
        return Ok(None);
    }
    let mut changed = Vec::new();
    let mut unchanged = Vec::new();
    if let (Ok((_, _, old)), Ok((_, _, new))) = (
        serde_json::from_str::<FamilyCursor>(previous_cursor),
        serde_json::from_str::<FamilyCursor>(cursor),
    ) {
        let generations: std::collections::HashMap<_, _> = old
            .into_iter()
            .map(|(path, stamp, _)| (path, stamp))
            .collect();
        for ((path, stamp, _), (_, at)) in new.into_iter().zip(workers) {
            if !needs_recovery(*at) {
                continue;
            }
            if generations.get(&path) == Some(&stamp) {
                unchanged.push(path);
            } else {
                changed.push(path);
            }
        }
    } else {
        changed.extend(
            workers
                .iter()
                .filter(|(_, at)| needs_recovery(*at))
                .map(|(path, _)| (*path).clone()),
        );
    }
    let mut parent_preview = None;
    if let Some((path, at)) = parent {
        if let Some(read) = read
            && let Some(stat) = &read.source.stat
            && let Some(content) = &read.source.content
        {
            // Read a split event again, starting just after the last newline.
            parent_preview = Some(ParentPreview {
                path: path.clone(),
                stat: stat.clone(),
                complete_bytes: content.rfind('\n').map_or(0, |end| end as u64 + 1),
                visible: at,
                previous: epoch,
            });
        }
        if read.is_some_and(|read| read.parent_matches(previous)) {
            unchanged.push(path.clone());
        } else {
            changed.push(path.clone());
        }
    }
    tokio::task::spawn_blocking(move || {
        let mut latest = visible;
        let mut remaining = FAMILY_RECOVERY_BYTES;
        let mut recover = |path: &std::path::Path| {
            let preview = parent_preview.as_ref().filter(|parent| parent.path == path);
            file_activity(path, agent, &mut remaining, preview)
        };
        for path in &changed {
            latest = latest.max(recover(path)?);
        }
        for path in &unchanged {
            if epoch.is_some() && latest >= epoch {
                break;
            }
            latest = latest.max(recover(path)?);
        }
        Ok(latest)
    })
    .await
    .map_err(|_| ())?
}

/// Only accept an event that still exists in the same file generation.
fn file_activity(
    path: &std::path::Path,
    agent: AgentKind,
    remaining: &mut u64,
    preview: Option<&ParentPreview>,
) -> Result<Option<i64>, ()> {
    use antiburn_local::discovery::{ACTIVITY_TAIL_BYTES, SourceStat, source_path_access};
    use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
    let open = || {
        if !source_path_access(path).is_allowed() {
            return None;
        }
        let file = std::fs::File::open(path).ok()?;
        let stat = SourceStat::from_open_std_file(&file)?;
        stat.identity.as_ref()?;
        stat.modified_nanos?;
        stat.changed_nanos?;
        Some((file, stat))
    };
    let (mut file, stat) = open().ok_or(())?;
    if preview.is_some_and(|preview| preview.stat != stat) {
        return Err(());
    }
    // The tail already covers every record in a small transcript.
    if stat.size <= ACTIVITY_TAIL_BYTES {
        return Ok(None);
    }
    let mut start = preview.map_or(0, |preview| preview.complete_bytes);
    let partial = stat.size.checked_sub(start).ok_or(())? > *remaining;
    if partial {
        // Check the most recent lines after housekeeping pushes an event
        // outside the normal tail. Workers still need a complete read.
        let parent = preview.ok_or(())?;
        if parent.visible.is_some() && parent.visible >= parent.previous {
            return Ok(parent.visible);
        }
        start = stat.size - *remaining;
    }
    let bytes = stat.size - start;
    *remaining = remaining.checked_sub(bytes).ok_or(())?;
    if start != 0 {
        file.seek(SeekFrom::Start(start)).map_err(|_| ())?;
    }
    let mut latest = None;
    let mut reader = BufReader::new(file.take(bytes));
    if partial {
        reader.skip_until(b'\n').map_err(|_| ())?;
    }
    let mut line = Vec::new();
    loop {
        line.clear();
        let bytes = reader
            .by_ref()
            .take(ACTIVITY_TAIL_BYTES + 1)
            .read_until(b'\n', &mut line)
            .map_err(|_| ())?;
        if bytes == 0 {
            break;
        }
        if bytes as u64 > ACTIVITY_TAIL_BYTES {
            if !line.ends_with(b"\n") {
                reader.skip_until(b'\n').map_err(|_| ())?;
            }
            continue;
        }
        if let Ok(text) = std::str::from_utf8(&line)
            && let Some(at) = scanner::max_activity_event_epoch(text, agent)
        {
            latest = latest.max(Some(at));
        }
    }
    // Growth alone cannot prove an append. A writer can also edit earlier lines.
    if open().ok_or(())?.1 != stat {
        return Err(());
    }
    // A gap cannot prove that an older event replaced the saved one.
    if partial && (latest.is_none() || latest < preview.and_then(|parent| parent.previous)) {
        return Err(());
    }
    Ok(latest)
}

fn has_transcript_activity(agent: AgentKind) -> bool {
    matches!(agent, AgentKind::Claude | AgentKind::Codex | AgentKind::Pi)
}

/// Keep the provider and mounted WSL adapters responsible for their own metadata.
pub(super) async fn scan_read(log: &SessionLog) -> Option<ScanRead> {
    if log.environment.is_native()
        && has_transcript_activity(log.agent_type)
        && let SessionSource::File(path) = &log.source
    {
        let (source, activity) = scanner::read_native_transcript(path, log.agent_type).await?;
        return Some(ScanRead { source, activity });
    }
    let source = session_log_read(log).await?;
    let activity = if matches!(log.source, SessionSource::File(_))
        && has_transcript_activity(log.agent_type)
    {
        source
            .content
            .as_deref()
            .and_then(|text| scanner::max_activity_event_epoch(text, log.agent_type))
    } else {
        None
    };
    Some(ScanRead { source, activity })
}

/// Reuse the parent only if its file facts still match. Always check child
/// sizes and sidecars. Mounted WSL files require a fresh description.
pub(super) async fn stat_activity_cursor(
    log: &SessionLog,
    previous: &SessionRecord,
    pi_children: Option<&[PathBuf]>,
) -> Option<String> {
    if !log.environment.is_native() {
        return None;
    }
    let SessionSource::File(path) = &log.source else {
        return None;
    };
    let size = if has_transcript_activity(log.agent_type) {
        let previous = FingerprintInputs::parse(previous.source_fingerprint.as_deref()?)?;
        previous.head_hash?;
        #[cfg(unix)]
        let stat = SourceStat::from_path(path).await?;
        #[cfg(not(unix))]
        let stat = antiburn_local::discovery::session_history::file_history_stat(path).await?;
        stat.identity.as_ref()?;
        stat.modified_nanos?;
        stat.changed_nanos?;
        if previous.stat != stat {
            return None;
        }
        stat.size
    } else {
        tokio::fs::metadata(path).await.ok()?.len()
    };
    let listed;
    let children = if let Some(children) = pi_children {
        children
    } else {
        listed = subagent_children_for(log).await;
        &listed
    };
    source_activity_cursor(log.agent_type, path, size, children).await
}
