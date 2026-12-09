//! Bounded Cloud project suggestions from all retained local session metadata.
//! Cached CWD values can be inferred or stale. They are suggestions, never native
//! upload proof. Queries do not read or copy cached messages or source bodies.

use crate::store::Store;
use anyhow::{Result, ensure};
use rusqlite::params;
use serde::{Deserialize, Serialize};

const OPENCODE_HINT_FILTER: &str = "WHERE environment_key='native' AND wsl_distro IS NULL
      AND agent='opencode' AND source_kind='providerDb'
      AND source_format='\"open_code_v2_sqlite\"'
      AND source_label='opencode:' || session_id || ':open_code_v2_sqlite'
      AND length(CAST(native_id AS BLOB)) BETWEEN 1 AND 128
      AND cwd=?1
    ORDER BY session_id COLLATE BINARY LIMIT ?2";

fn opencode_hints_sql() -> String {
    let native_id = antiburn_checks_store::opencode_native_session_id_sql("session_id");
    format!("SELECT ({native_id}) AS native_id FROM session {OPENCODE_HINT_FILTER}")
}
const SUGGESTION_PAGE: &str =
    "SELECT environment_key, cwd, json_group_array(DISTINCT agent), count(*),
            MAX(updated_at_epoch)
    FROM session
    WHERE cwd IS NOT NULL AND cwd <> '' AND length(CAST(cwd AS BLOB)) <= 4096
      AND (environment_key, cwd) > (?1, ?2)
    GROUP BY environment_key, cwd
    ORDER BY environment_key, cwd
    LIMIT ?3";
const REFRESH_PROJECTS: &str =
    "SELECT s.environment_key, s.cwd, json_group_array(DISTINCT s.agent), count(*),
            MAX(s.updated_at_epoch)
     FROM json_each(?1) AS folder CROSS JOIN session AS s
     WHERE s.environment_key=json_extract(folder.value, '$[0]')
       AND s.cwd=json_extract(folder.value, '$[1]')
       AND s.cwd IS NOT NULL AND s.cwd <> '' AND length(CAST(s.cwd AS BLOB)) <= 4096
     GROUP BY s.environment_key, s.cwd
     ORDER BY MAX(s.updated_at_epoch) DESC, s.environment_key, s.cwd";
// Limit the index read before grouping paths or filtering by environment.
const RECENT_SESSIONS: &str = "WITH recent_sessions AS MATERIALIZED (
        SELECT environment_key, cwd, updated_at_epoch
        FROM session INDEXED BY session_recency_keyset
        WHERE COALESCE(updated_at_epoch, 0) > 0
        ORDER BY COALESCE(updated_at_epoch, 0) DESC
        LIMIT 4096
    )";
const RECENT_PROJECTS: &str = ", recent_folders AS MATERIALIZED (
        SELECT environment_key, cwd, MAX(updated_at_epoch) AS activity
        FROM recent_sessions
        WHERE cwd IS NOT NULL AND cwd <> '' AND length(CAST(cwd AS BLOB)) <= 4096
        GROUP BY environment_key, cwd
        ORDER BY activity DESC, environment_key, cwd
        LIMIT ?1
    )
    SELECT f.environment_key, f.cwd, json_group_array(DISTINCT s.agent),
           count(*), f.activity
    FROM recent_folders f CROSS JOIN session s
    WHERE s.environment_key=f.environment_key AND s.cwd=f.cwd
      AND s.cwd IS NOT NULL AND s.cwd <> '' AND length(CAST(s.cwd AS BLOB)) <= 4096
    GROUP BY f.environment_key, f.cwd
    ORDER BY f.activity DESC, f.environment_key, f.cwd";
const RECENT_WORKTREE_CWDS: &str = "SELECT cwd FROM recent_sessions
    WHERE environment_key='native'
      AND cwd IS NOT NULL AND cwd <> '' AND length(CAST(cwd AS BLOB)) <= 4096
    GROUP BY cwd
    ORDER BY MAX(updated_at_epoch) DESC, cwd
    LIMIT 512";
const CLAUDE_SOURCE_PAGE: &str = "SELECT DISTINCT source_label FROM session
    WHERE environment_key='native' AND wsl_distro IS NULL
      AND agent='claude-code' AND source_kind='file' AND source_label > ?1
      AND length(CAST(source_label AS BLOB)) <= 4096
    ORDER BY source_label LIMIT ?2";

/// Stable keyset position across environments and cached CWD values.
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Cursor {
    pub environment: String,
    pub cwd: String,
    /// Identifies the listing that supplied the recent page.
    #[serde(default)]
    pub scan_id: String,
}

/// One cached folder suggestion across all agents. Its environment namespace
/// prevents a remote or WSL path from being treated as a local folder.
#[derive(Clone, Debug)]
pub(crate) struct Suggestion {
    pub environment: String,
    pub cwd: String,
    pub agents: Vec<String>,
    pub session_count: u64,
    pub activity_epoch: Option<i64>,
}

impl Store {
    /// Read bounded native-ID hints for displayed or selected local OpenCode folders.
    /// Give each folder a share so one large project cannot hide the rest.
    /// These IDs grant no database or CWD permission. Reopen each ID in an
    /// authorized source and check its current recorded CWD before use.
    pub(crate) fn cloud_opencode_session_ids(
        &self,
        cwds: &[String],
        limit: usize,
    ) -> Result<Vec<String>> {
        ensure!(
            cwds.len() <= 100
                && cwds.iter().all(|cwd| cwd.len() <= 4096)
                && limit > 0
                && limit <= 512,
            "Choose bounded cached project metadata"
        );
        let connection = self.lock();
        let mut statement = connection.prepare(&opencode_hints_sql())?;
        let mut ids = Vec::new();
        for (index, cwd) in cwds.iter().enumerate() {
            let remaining = limit - ids.len();
            if remaining == 0 {
                break;
            }
            let share = remaining.div_ceil(cwds.len() - index);
            let rows = statement.query_map(params![cwd, share as u32], |row| row.get(0))?;
            ids.extend(rows.collect::<rusqlite::Result<Vec<String>>>()?);
        }
        Ok(ids)
    }

    /// Page over every retained CWD. The cursor stays valid as activity changes.
    /// Run in admitted blocking work. At most 256 metadata rows are returned.
    pub(crate) fn cloud_project_suggestions_page(
        &self,
        after: Option<&Cursor>,
        limit: usize,
    ) -> Result<Vec<Suggestion>> {
        ensure!(limit > 0 && limit <= 256, "Choose a bounded project page");
        let (environment, cwd) = after.map_or(("", ""), |cursor| {
            (cursor.environment.as_str(), cursor.cwd.as_str())
        });
        self.cloud_project_suggestions(SUGGESTION_PAGE, params![environment, cwd, limit])
    }

    /// Find the latest distinct folders in a bounded activity window. Return
    /// their full indexed counts so later pages can skip these same folders.
    pub(crate) fn cloud_recent_project_suggestions(&self, limit: usize) -> Result<Vec<Suggestion>> {
        ensure!(limit > 0 && limit <= 256, "Choose a bounded project page");
        self.cloud_project_suggestions(
            &format!("{RECENT_SESSIONS}{RECENT_PROJECTS}"),
            params![limit],
        )
    }

    /// Refresh indexed metadata for the fixed membership of a recent page.
    pub(crate) fn cloud_refresh_project_suggestions(
        &self,
        previous: &[Suggestion],
    ) -> Result<Vec<Suggestion>> {
        ensure!(previous.len() <= 256, "Choose a bounded project page");
        let keys: Vec<_> = previous
            .iter()
            .map(|item| (&item.environment, &item.cwd))
            .collect();
        self.cloud_project_suggestions(REFRESH_PROJECTS, params![serde_json::to_string(&keys)?])
    }

    fn cloud_project_suggestions(
        &self,
        query: &str,
        params: impl rusqlite::Params,
    ) -> Result<Vec<Suggestion>> {
        let connection = self.lock();
        let mut statement = connection.prepare(query)?;
        let rows = statement.query_map(params, |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, u64>(3)?,
                row.get::<_, Option<i64>>(4)?,
            ))
        })?;
        rows.map(|row| {
            let (environment, cwd, agents, session_count, activity_epoch) = row?;
            let agents: Vec<String> = serde_json::from_str(&agents)?;
            ensure!(
                environment.len() <= 256
                    && agents.len() <= 64
                    && agents.iter().all(|agent| agent.len() <= 64),
                "Project metadata exceeds its limit"
            );
            Ok(Suggestion {
                environment,
                cwd,
                agents,
                session_count,
                activity_epoch,
            })
        })
        .collect()
    }

    /// Rank worktree hints from the latest indexed sessions without scanning
    /// the full history. These paths do not prove checkout membership or access.
    pub(crate) fn cloud_recent_worktree_cwds(&self) -> Result<Vec<String>> {
        let connection = self.lock();
        let mut statement =
            connection.prepare(&format!("{RECENT_SESSIONS} {RECENT_WORKTREE_CWDS}"))?;
        let rows = statement.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }

    /// Confirm an indexed main transcript or a child under `session/subagents`.
    /// A child does not make its `subagents` directory a selectable root.
    pub(crate) fn cloud_has_claude_source_root(&self, root: &str) -> Result<bool> {
        // In binary order, the range [root/, root0) contains exactly this prefix.
        let prefix = format!("{root}/");
        self.lock()
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM (
            SELECT substr(source_label, length(?1)+1) AS relative FROM session
            WHERE environment_key='native' AND wsl_distro IS NULL AND agent='claude-code'
              AND source_kind='file' AND source_label >= ?1 AND source_label < ?3
              AND length(CAST(source_label AS BLOB)) <= 4096
        ) WHERE relative<>'' AND ((?2 AND instr(relative,'/')=0) OR (
            instr(relative,'/')>1 AND substr(relative,instr(relative,'/')+1,10)='subagents/'
            AND length(relative)>instr(relative,'/')+10
            AND instr(substr(relative,instr(relative,'/')+11),'/')=0)))",
                params![
                    prefix,
                    !std::path::Path::new(root).ends_with("subagents"),
                    format!("{root}0")
                ],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Page indexed paths in binary order. The caller advances past examined paths only.
    pub(crate) fn cloud_claude_source_paths_page(
        &self,
        after: &str,
        limit: usize,
    ) -> Result<Vec<String>> {
        ensure!(limit > 0 && limit <= 512, "Choose a bounded source page");
        let connection = self.lock();
        let mut statement = connection.prepare(CLAUDE_SOURCE_PAGE)?;
        let rows = statement.query_map(params![after, limit as u32], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }
}

#[cfg(test)]
#[path = "tests/cloud_projects_integration_tests.rs"]
mod tests;
