//! Verify unchanged file sources and carry activity with each refreshed preview.

use super::{
    AgentKind, SessionLog, SessionRecord, SessionSource, scanner, session_log_read,
    source_activity_cursor, subagent_children_for,
};
use antiburn_local::discovery::{FingerprintInputs, SourceRead};
use std::path::PathBuf;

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
    fn parent_matches(&self, previous: &SessionRecord) -> bool {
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
        let Some(identity) = stat.identity.as_deref() else {
            return false;
        };
        let prefix = format!("sv1:{identity}:");
        previous
            .source_fingerprint
            .as_deref()
            .and_then(|stamp| stamp.strip_prefix(&prefix))
            .and_then(|stamp| stamp.split_once(':'))
            .and_then(|(bytes, _)| bytes.parse::<u64>().ok())
            .is_some_and(|bytes| bytes < stat.size)
    }
}

/// The previous event can belong to a worker whose last useful line moved
/// outside the tail. Keep it only for the same parent and child roster.
pub(super) fn keep_child_activity(
    agent: AgentKind,
    previous: &SessionRecord,
    read: &ScanRead,
    cursor: &str,
) -> bool {
    if previous.subagent_count == 0
        || cursor.is_empty()
        || !(read.parent_matches(previous) || read.grew_since(previous))
    {
        return false;
    }
    if agent == AgentKind::Claude {
        type ClaudeCursor = (PathBuf, u64, Vec<(PathBuf, String, serde::de::IgnoredAny)>);
        let (Ok((old_parent, _, old)), Ok((parent, _, new))) = (
            serde_json::from_str::<ClaudeCursor>(&previous.activity_cursor),
            serde_json::from_str::<ClaudeCursor>(cursor),
        ) else {
            return false;
        };
        return parent == old_parent
            && old.len() == new.len()
            && !old.is_empty()
            && old
                .iter()
                .zip(&new)
                .all(|((path, before, _), (current, after, _))| {
                    path == current && (before == after || generation_grew(before, after))
                });
    }
    let (Ok(old), Ok(new)) = (
        serde_json::from_str::<Vec<[String; 3]>>(&previous.activity_cursor),
        serde_json::from_str::<Vec<[String; 3]>>(cursor),
    ) else {
        return false;
    };
    old.len() == new.len() && old.len() > 1 && old.iter().zip(&new).all(|(before, after)| {
        before[..2] == after[..2]
            && matches!((before[2].parse::<u64>(), after[2].parse::<u64>()), (Ok(a), Ok(b)) if a <= b)
    })
}

fn generation_grew(before: &str, after: &str) -> bool {
    fn parts(stamp: &str) -> Option<(&str, u64)> {
        // The identity itself can contain colons.
        let mut fields = stamp.rsplitn(5, ':');
        let size = fields.nth(3)?.parse().ok()?;
        Some((fields.next()?, size))
    }
    matches!((parts(before), parts(after)), (Some((a, old)), Some((b, new))) if a == b && old < new)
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
        let fingerprint = previous.source_fingerprint.as_deref()?;
        #[cfg(unix)]
        let stat = antiburn_local::discovery::SourceStat::from_path(path).await?;
        #[cfg(not(unix))]
        let stat = antiburn_local::discovery::session_history::file_history_stat(path).await?;
        stat.identity.as_ref()?;
        stat.modified_nanos?;
        stat.changed_nanos?;
        let size = stat.size;
        // Compare the stored stat fields without reading the file head again.
        let head_hash = u64::from_str_radix(fingerprint.rsplit_once(':')?.1, 16).ok()?;
        let current = FingerprintInputs {
            stat,
            head_hash: Some(head_hash),
        };
        if current.fingerprint() != fingerprint {
            return None;
        }
        size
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
