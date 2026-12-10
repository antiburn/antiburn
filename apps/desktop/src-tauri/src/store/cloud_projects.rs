//! Recent local working directories that help rank catalog worktrees.

use crate::store::Store;
use anyhow::Result;

// Bound the activity index read before filtering or grouping paths.
const RECENT_WORKTREE_CWDS: &str = "WITH recent_sessions AS MATERIALIZED (
        SELECT CASE
            WHEN environment_key = 'native'
              AND length(CAST(recorded_cwd AS BLOB)) <= 4096
            THEN recorded_cwd
        END AS working_folder, updated_at_epoch
        FROM session INDEXED BY session_recency_keyset
        WHERE COALESCE(updated_at_epoch, 0) > 0
        ORDER BY COALESCE(updated_at_epoch, 0) DESC
        LIMIT 4096
    )
    SELECT working_folder FROM recent_sessions
    WHERE working_folder IS NOT NULL AND working_folder <> ''
    GROUP BY working_folder
    ORDER BY MAX(updated_at_epoch) DESC, working_folder
    LIMIT 512";

impl Store {
    /// Rank up to 512 distinct worktree hints by indexed session activity.
    /// Call on a blocking worker. A cached path does not prove checkout membership or access.
    pub(crate) fn cloud_recent_worktree_cwds(&self) -> Result<Vec<String>> {
        let connection = self.lock();
        let mut statement = connection.prepare(RECENT_WORKTREE_CWDS)?;
        let rows = statement.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<Vec<String>>>()?)
    }
}

#[cfg(test)]
#[path = "tests/cloud_projects_integration_tests.rs"]
mod tests;
