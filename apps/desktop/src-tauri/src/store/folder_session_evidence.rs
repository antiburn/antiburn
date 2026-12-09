//! Store a session's observed directories and count distinct sessions.

use super::{SessionKey, Store};
use std::path::PathBuf;

use rusqlite::{Connection, OptionalExtension, params};

/// One bounded source read. A missing activity time must never use file mtime.
#[derive(Debug)]
pub(crate) struct FolderSessionEvidence {
    pub(crate) source_version: String,
    pub(crate) activity_epoch: Option<i64>,
    pub(crate) directories: Vec<PathBuf>,
    pub(crate) complete: bool,
}

/// Replace the prior version's evidence as part of the guarded session write.
pub(super) fn replace_in(
    connection: &Connection,
    key: &SessionKey,
    evidence: &FolderSessionEvidence,
) -> anyhow::Result<()> {
    connection.execute(
        "INSERT INTO folder_session_evidence
          (environment_key, agent, session_id, source_version, activity_epoch, directories, complete)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
         ON CONFLICT(environment_key, agent, session_id) DO UPDATE SET
           source_version = excluded.source_version,
           activity_epoch = excluded.activity_epoch,
           directories = excluded.directories,
           complete = excluded.complete
         WHERE source_version IS NOT excluded.source_version
            OR activity_epoch IS NOT excluded.activity_epoch
            OR directories IS NOT excluded.directories
            OR complete IS NOT excluded.complete",
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            evidence.source_version,
            evidence.activity_epoch,
            serde_json::to_string(&evidence.directories)?,
            evidence.complete,
        ],
    )?;
    Ok(())
}

impl Store {
    /// Check if the same source version has already supplied folder evidence.
    pub(crate) fn folder_session_evidence_checked(
        &self,
        key: &SessionKey,
        source_version: &str,
    ) -> rusqlite::Result<bool> {
        Ok(self
            .folder_session_activity_for_version(key, source_version)?
            .is_some())
    }

    /// Read the activity and completeness of one checked source version.
    pub(crate) fn folder_session_activity_for_version(
        &self,
        key: &SessionKey,
        source_version: &str,
    ) -> rusqlite::Result<Option<(Option<i64>, bool)>> {
        let connection = self.lock();
        connection
            .query_row(
                "SELECT activity_epoch, complete FROM folder_session_evidence
                 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                   AND source_version = ?4",
                params![
                    key.environment_key,
                    key.agent,
                    key.session_id,
                    source_version
                ],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
    }
}

#[cfg(feature = "cloud")]
mod counts {
    use super::*;
    use std::{
        collections::{HashMap, HashSet},
        path::Path,
    };

    const WINDOW_SECONDS: i64 = super::super::model::CURRENT_WINDOW_DAYS as i64 * 86_400;
    const MAX_DIRECTORY_BYTES: usize = 16 * 1024 * 1024;
    const MAX_SESSIONS: usize = 8192;

    /// Both counts use the same index revision and date window.
    #[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
    pub(crate) struct FolderSessionCount {
        pub(crate) exact: u64,
        pub(crate) subtree: u64,
    }

    /// A count snapshot expires when its oldest checked activity leaves the window.
    /// If a read limit prevents a full count, `counts` is empty.
    #[derive(Debug, Default)]
    pub(crate) struct FolderSessionCounts {
        pub(crate) revision: u64,
        pub(crate) checked_at: i64,
        pub(crate) expires_at: i64,
        pub(crate) counts: HashMap<PathBuf, FolderSessionCount>,
    }

    impl Store {
        /// Read one committed index snapshot for the requested physical paths.
        /// An unchanged snapshot can be reused through unrelated IPC updates.
        pub(crate) fn folder_session_counts(
            &self,
            paths: &[PathBuf],
            now: i64,
            previous: Option<(u64, i64, i64)>,
        ) -> anyhow::Result<Option<FolderSessionCounts>> {
            let connection = self.lock();
            let revision =
                connection.query_row("SELECT value FROM folder_session_revision", [], |row| {
                    row.get(0)
                })?;
            if previous.is_some_and(|(cached, checked_at, expires)| {
                cached == revision && (checked_at..expires).contains(&now)
            }) {
                return Ok(None);
            }
            let mut snapshot = FolderSessionCounts {
                revision,
                checked_at: now,
                expires_at: i64::MAX,
                counts: paths
                    .iter()
                    .filter_map(|path| {
                        let path = local_path(path)?;
                        Some((path, FolderSessionCount::default()))
                    })
                    .collect(),
            };
            let mut query = connection.prepare(
                "SELECT activity_epoch, directories FROM folder_session_evidence
                 WHERE environment_key = 'native' AND activity_epoch BETWEEN ?1 AND ?2
                 ORDER BY activity_epoch DESC LIMIT ?3",
            )?;
            let mut rows = query.query(params![
                now.saturating_sub(WINDOW_SECONDS),
                now,
                MAX_SESSIONS + 1
            ])?;
            let mut subtree = HashSet::new();
            let mut remaining_bytes = MAX_DIRECTORY_BYTES;
            let mut remaining_sessions = MAX_SESSIONS;
            while let Some(row) = rows.next()? {
                let activity: i64 = row.get(0)?;
                snapshot.expires_at = snapshot
                    .expires_at
                    .min(activity.saturating_add(WINDOW_SECONDS).saturating_add(1));
                let directories = row.get_ref(1)?.as_str()?;
                if remaining_sessions == 0 || directories.len() > remaining_bytes {
                    snapshot.counts.clear();
                    break;
                }
                remaining_sessions -= 1;
                remaining_bytes -= directories.len();
                let directories: Vec<PathBuf> = serde_json::from_str(directories)?;
                subtree.clear();
                let directories: HashSet<_> = directories
                    .iter()
                    .filter_map(|path| local_path(path))
                    .collect();
                for directory in directories {
                    if let Some(counts) = snapshot.counts.get_mut(&directory) {
                        counts.exact += 1;
                    }
                    for ancestor in directory.ancestors() {
                        if snapshot.counts.contains_key(ancestor) {
                            subtree.insert(ancestor.to_owned());
                        }
                    }
                }
                for path in subtree.drain() {
                    snapshot
                        .counts
                        .get_mut(&path)
                        .expect("matched folder")
                        .subtree += 1;
                }
            }
            Ok(Some(snapshot))
        }
    }

    fn local_path(path: &Path) -> Option<PathBuf> {
        antiburn_local::discovery::session_history::local_absolute_path(path.to_str()?)
    }
}

#[cfg(feature = "cloud")]
pub(crate) use counts::FolderSessionCounts;

#[cfg(all(test, feature = "cloud"))]
#[path = "tests/folder_session_evidence_integration_tests.rs"]
mod tests;
