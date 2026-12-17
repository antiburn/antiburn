use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::Path,
    sync::atomic::Ordering,
};

use antiburn_local::repositories::repo_root_identity;
use anyhow::Result;
use rusqlite::{Connection, TransactionBehavior, params};

use crate::repositories::project_path_is_ignored;
use crate::repositories::{ScanFolderPolicyError, is_project_descendant, project_path_identity};

use super::{
    ProjectDeferrals, RepositoryDeferral, RepositoryPolicyPublishOutcome, RepositoryRecord,
    SessionKey, Store, bump_repository_policy_generation_in, delete_session_in,
    ignored_repository_paths_in, now_rfc3339, read_repository_policy_generation,
    reconcile_project_deferrals,
};

/// A verified repository group saved only to enforce an exclusion after index deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct ExcludedSessionGroup {
    pub source_kind: String,
    pub source_label: String,
    pub cwd: Option<String>,
    pub project_root: String,
}

/// Load source bindings for one scan policy snapshot.
pub(super) fn read_excluded_session_groups_in(
    connection: &Connection,
) -> Result<HashMap<SessionKey, ExcludedSessionGroup>> {
    let mut statement = connection.prepare(
        "SELECT environment_key, agent, session_id, source_kind, source_label, cwd, project_root
           FROM excluded_session_group",
    )?;
    let rows = statement.query_map([], |row| {
        Ok((
            SessionKey::new(
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ),
            ExcludedSessionGroup {
                source_kind: row.get(3)?,
                source_label: row.get(4)?,
                cwd: row.get(5)?,
                project_root: row.get(6)?,
            },
        ))
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

impl Store {
    /// Remove sessions that match the saved path exclusions.
    pub fn purge_ignored_sessions(&self) -> Result<usize> {
        self.reconcile_ignored_sessions(&HashSet::new())
    }

    /// Save legacy exclusions and remove their indexed sessions in one transaction.
    /// A missing checkout still excludes its path. Source files are left in place.
    pub(crate) fn reconcile_ignored_sessions(&self, legacy: &HashSet<String>) -> Result<usize> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let mut ignored = ignored_repository_paths_in(&tx)?;
        let mut imported = false;
        for path in legacy.difference(&ignored) {
            tx.execute(
                "INSERT INTO excluded_session_folder (path) VALUES (?1)",
                [path],
            )?;
            imported = true;
        }
        if imported {
            ignored.extend(legacy.iter().cloned());
            bump_repository_policy_generation_in(&tx)?;
        }
        let keys = if ignored.is_empty() {
            Vec::new()
        } else {
            let mut statement = tx.prepare(
                "SELECT environment_key, agent, session_id, cwd, project_root FROM session
                  WHERE cwd IS NOT NULL OR project_root IS NOT NULL",
            )?;
            let rows = statement.query_map([], |row| {
                Ok((
                    SessionKey::new(
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ),
                    row.get::<_, Option<String>>(3)?,
                    row.get::<_, Option<String>>(4)?,
                ))
            })?;
            let mut keys = Vec::new();
            for row in rows {
                let (key, cwd, project_root) = row?;
                if key.remote_host_id().is_some() {
                    continue;
                }
                let excludes = |path: &str| {
                    (key.environment_key == "native" && project_path_is_ignored(&ignored, path))
                        || antiburn_local::paths::ignored_paths::set_contains(&ignored, path)
                };
                if cwd.as_deref().is_some_and(excludes) {
                    keys.push(key);
                } else if project_root.as_deref().is_some_and(excludes) {
                    tx.execute(
                        "INSERT OR REPLACE INTO excluded_session_group
                         SELECT environment_key, agent, session_id, source_kind, source_label, cwd,
                                project_root, COALESCE(updated_at_epoch, unixepoch(last_seen_at))
                           FROM session
                          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
                        params![key.environment_key, key.agent, key.session_id],
                    )?;
                    keys.push(key);
                }
            }
            keys
        };
        for key in &keys {
            delete_session_in(&tx, key)?;
        }
        if imported || !keys.is_empty() {
            reconcile_project_deferrals(&tx)?;
        }
        tx.commit()?;
        for key in &keys {
            self.bump_session_key_fence(key);
        }
        if imported || !keys.is_empty() {
            self.destructive_write_epoch.fetch_add(1, Ordering::Release);
        }
        Ok(keys.len())
    }

    /// Update counts without replacing repository paths or include choices.
    pub fn update_repository_session_counts(&self, counts: &[(String, u32)]) -> Result<()> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        for (key, count) in counts {
            tx.execute(
                "UPDATE repository SET session_count = ?2 WHERE key = ?1",
                params![key, count],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Refresh the located repositories, preserving each one's include choice.
    ///
    /// A repository the user turned off stays off across rescans: the incoming
    /// records describe what is on disk, never what the user decided.
    pub fn replace_repositories(&self, records: &[RepositoryRecord]) -> Result<()> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let generation = read_repository_policy_generation(&tx)?;
        replace_repositories_in(&tx, records)?;
        let policy_changed = read_repository_policy_generation(&tx)? != generation;
        tx.commit()?;
        if policy_changed {
            self.destructive_write_epoch.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    /// Publish repository and deferred-folder results only if the policy used
    /// to build them is still current. Both result sets share one commit.
    /// The second result reports whether the transaction changed any rows.
    pub(crate) fn publish_repository_refresh(
        &self,
        expected_generation: u64,
        records: &[RepositoryRecord],
        deferred: Vec<RepositoryDeferral>,
    ) -> Result<(RepositoryPolicyPublishOutcome, bool)> {
        let mut connection = self.lock();
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if read_repository_policy_generation(&tx)? != expected_generation {
            return Ok((RepositoryPolicyPublishOutcome::Superseded, false));
        }
        // Persisting a repository's last-seen time also exercises the write path.
        let changes_before = tx.total_changes();
        replace_repositories_in(&tx, records)?;
        let mut observations = ProjectDeferrals::read(&tx)?.unwrap_or_default();
        observations.replace_repositories(deferred);
        observations.reconcile(&tx)?;
        observations.write(&tx)?;
        let policy_changed = read_repository_policy_generation(&tx)? != expected_generation;
        let wrote = tx.total_changes() != changes_before;
        tx.commit()?;
        if policy_changed {
            self.destructive_write_epoch.fetch_add(1, Ordering::Release);
        }
        Ok((RepositoryPolicyPublishOutcome::Published, wrote))
    }

    /// Count standalone sessions by CWD. A listed repository owns the sessions
    /// with its verified group, including sessions whose worktrees are gone.
    pub fn indexed_session_folders(
        &self,
        listed_roots: &HashSet<String>,
    ) -> Result<Vec<(String, u32, bool)>> {
        let connection = self.lock();
        let mut statement = connection.prepare(
            "SELECT cwd, project_root, COUNT(*), 1 FROM current_session
              WHERE environment_key = 'native' AND cwd <> ''
                AND length(CAST(cwd AS BLOB)) <= 4096
                AND NOT EXISTS (SELECT 1 FROM excluded_session_folder WHERE path = cwd)
              GROUP BY cwd, project_root
             UNION ALL SELECT path, NULL, 0, 0 FROM excluded_session_folder",
        )?;
        let rows = statement.query_map([], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, Option<String>>(1)?,
                row.get::<_, u32>(2)?,
                row.get::<_, bool>(3)?,
            ))
        })?;
        let mut counts = BTreeMap::<_, u32>::new();
        for row in rows {
            let (path, root, count, enabled) = row?;
            if root.is_some_and(|root| listed_roots.contains(&repo_root_identity(Path::new(&root))))
            {
                continue;
            }
            let total = counts.entry((path, enabled)).or_default();
            *total = total.saturating_add(count);
        }
        Ok(counts
            .into_iter()
            .map(|((path, enabled), count)| (path, count, enabled))
            .collect())
    }

    pub fn excluded_session_folders(&self) -> Result<HashSet<String>> {
        let connection = self.lock();
        let mut statement = connection.prepare("SELECT path FROM excluded_session_folder")?;
        let rows = statement.query_map([], |row| row.get(0))?;
        Ok(rows.collect::<rusqlite::Result<HashSet<_>>>()?)
    }

    pub fn set_session_folder_enabled(
        &self,
        path: &str,
        enabled: bool,
        enabled_worktrees: &[String],
    ) -> Result<()> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let changed = if enabled {
            tx.execute(
                "DELETE FROM excluded_session_folder WHERE path = ?1",
                [path],
            )?
        } else {
            validate_standalone_exclusion(&tx, path, enabled_worktrees)?;
            tx.execute(
                "INSERT OR IGNORE INTO excluded_session_folder (path) VALUES (?1)",
                [path],
            )?
        };
        if changed > 0 {
            bump_repository_policy_generation_in(&tx)?;
        }
        tx.commit()?;
        if changed > 0 {
            self.destructive_write_epoch.fetch_add(1, Ordering::Release);
        }
        Ok(())
    }

    /// Every known repository, by owner-qualified name.
    pub fn repositories(&self) -> Result<Vec<RepositoryRecord>> {
        let connection = self.lock();
        let mut statement = connection.prepare(
            "SELECT key, repo_name, full_name, status, repo_root, suspected_path,
                    worktree_count, session_count, wsl_distro, enabled
               FROM repository ORDER BY full_name, key",
        )?;
        let rows = statement.query_map([], |row| {
            Ok(RepositoryRecord {
                key: row.get(0)?,
                repo_name: row.get(1)?,
                full_name: row.get(2)?,
                status: row.get(3)?,
                repo_root: row.get(4)?,
                suspected_path: row.get(5)?,
                worktree_count: row.get(6)?,
                session_count: row.get(7)?,
                wsl_distro: row.get(8)?,
                enabled: row.get(9)?,
            })
        })?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }

    /// Include or ignore one repository.
    pub fn set_repository_enabled(&self, key: &str, enabled: bool) -> Result<bool> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let exists: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM repository WHERE key = ?1)",
            params![key],
            |row| row.get(0),
        )?;
        if !exists {
            tx.commit()?;
            return Ok(false);
        }
        let changed = tx.execute(
            "UPDATE repository SET enabled = ?2 WHERE key = ?1 AND enabled <> ?2",
            params![key, enabled],
        )?;
        if changed > 0 {
            if !enabled {
                reconcile_project_deferrals(&tx)?;
            }
            bump_repository_policy_generation_in(&tx)?;
        }
        tx.commit()?;
        if changed > 0 {
            self.destructive_write_epoch.fetch_add(1, Ordering::Release);
        }
        Ok(true)
    }
}

fn replace_repositories_in(
    transaction: &rusqlite::Transaction<'_>,
    records: &[RepositoryRecord],
) -> Result<()> {
    let previous_policy = ignored_repository_paths_in(transaction)?;
    let seen_at = now_rfc3339();
    for record in records {
        transaction.execute(
            "INSERT INTO repository (
                 key, repo_name, full_name, status, repo_root, suspected_path,
                 worktree_count, session_count, wsl_distro, enabled, last_seen_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)
             ON CONFLICT(key) DO UPDATE SET
                 repo_name = excluded.repo_name,
                 full_name = excluded.full_name,
                 status = excluded.status,
                 repo_root = excluded.repo_root,
                 suspected_path = excluded.suspected_path,
                 worktree_count = excluded.worktree_count,
                 session_count = excluded.session_count,
                 wsl_distro = excluded.wsl_distro,
                 last_seen_at = excluded.last_seen_at",
            params![
                record.key,
                record.repo_name,
                record.full_name,
                record.status,
                record.repo_root,
                record.suspected_path,
                record.worktree_count,
                record.session_count,
                record.wsl_distro,
                record.enabled,
                seen_at,
            ],
        )?;
    }
    transaction.execute(
        "DELETE FROM repository WHERE last_seen_at <> ?1",
        params![seen_at],
    )?;
    if previous_policy != ignored_repository_paths_in(transaction)? {
        bump_repository_policy_generation_in(transaction)?;
    }
    Ok(())
}

fn validate_standalone_exclusion(
    tx: &rusqlite::Transaction<'_>,
    path: &str,
    enabled_worktrees: &[String],
) -> Result<()> {
    use antiburn_local::paths::home_dir;
    use std::path::Path;

    if tx.query_row(
        "SELECT EXISTS(SELECT 1 FROM excluded_session_folder WHERE path = ?1)",
        [path],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let folder = Path::new(path);
    let root = project_path_identity(path);
    let canonical_root = canonical_project_path_identity(folder);
    let covers = |candidate: &str, include_same: bool| {
        let candidate_identity = project_path_identity(candidate);
        if candidate_identity == root {
            return include_same;
        }
        if is_project_descendant(&candidate_identity, &root) {
            return true;
        }
        canonical_root
            .as_ref()
            .zip(canonical_project_path_identity(Path::new(candidate)))
            .is_some_and(|(root, candidate)| {
                (include_same && candidate == *root) || is_project_descendant(&candidate, root)
            })
    };
    let hides_home = home_dir().is_some_and(|home| covers(&home.to_string_lossy(), true));
    anyhow::ensure!(
        folder.is_absolute() && folder.parent().is_some() && !hides_home,
        ScanFolderPolicyError("Choose a more specific folder to stop scanning.".into())
    );

    for worktree in enabled_worktrees {
        if covers(worktree, true) {
            return Err(ScanFolderPolicyError(format!(
                "An enabled repository uses the worktree {worktree}. Turn off that repository or choose a more specific folder."
            ))
            .into());
        }
    }

    let mut statement = tx.prepare(
        "SELECT COALESCE(repo_root, suspected_path), 1 FROM repository
         WHERE enabled = 1 AND wsl_distro IS NULL
         UNION ALL SELECT DISTINCT cwd, 0 FROM session
         WHERE environment_key = 'native' AND cwd IS NOT NULL",
    )?;
    let paths = statement.query_map([], |row| {
        Ok((row.get::<_, Option<String>>(0)?, row.get::<_, bool>(1)?))
    })?;
    for child in paths {
        let (child, is_repository) = child?;
        if let Some(child) = child
            && covers(&child, is_repository)
        {
            return Err(ScanFolderPolicyError(format!(
                "This exclusion also covers {child}. Turn off its scan folder or repository if listed, or choose a more specific folder."
            ))
            .into());
        }
    }
    Ok(())
}

fn canonical_project_path_identity(_path: &std::path::Path) -> Option<String> {
    #[cfg(windows)]
    return std::fs::canonicalize(_path)
        .ok()
        .map(|path| project_path_identity(&path.to_string_lossy()));

    #[cfg(not(windows))]
    None
}
