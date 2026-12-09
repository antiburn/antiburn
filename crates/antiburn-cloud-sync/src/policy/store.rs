//! SQLite storage for reviewed choices and dated approvals.

use super::{
    Activity, Approval, ApprovalId, ApprovalRule, Coverage, FolderChoice, FolderDecision,
    FolderRoutes, PolicyOwner, Workspace,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};

/// A revision and its active grants, read from one SQLite snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PolicySnapshot {
    pub revision: i64,
    pub choices: BTreeMap<String, FolderChoice>,
    pub approvals: Vec<Approval>,
}

/// Current authority for newly approved choices. Unchanged choices keep consent
/// through temporary loss of access.
#[derive(Debug, Default)]
pub struct SaveAuthority {
    /// Workspaces the verified account and the device can upload to now.
    pub workspaces: BTreeSet<Workspace>,
    /// Exact `(folder ID, provider scope)` pairs the host has verified.
    pub folder_scopes: BTreeSet<(String, String)>,
    /// The verified fetch origin for each currently accessible checkout.
    pub origins: BTreeMap<String, super::RepositoryId>,
}

/// A legacy choice and its proved approval times, keyed by exact CWD scope.
/// The times use Unix milliseconds. Migration never enables write or
/// repository-target matches.
#[derive(Clone, Debug)]
pub struct LegacyChoice {
    pub choice: FolderChoice,
    pub proved_cwd_approvals: BTreeMap<String, i64>,
}

/// A failed policy read or write. Safe for status because it carries no record contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyError {
    StorageUnavailable,
    InvalidRecord,
    StaleRevision { current: i64 },
    InvalidChoice,
    UnavailableChoice,
    InvalidActivity,
}

impl std::fmt::Display for PolicyError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::StorageUnavailable => f.write_str("Could not read or write Cloud policy storage"),
            Self::InvalidRecord => f.write_str("Saved Cloud policy has an invalid record"),
            Self::StaleRevision { .. } => {
                f.write_str("Folder choices changed. Reload them before saving")
            }
            Self::InvalidChoice => f.write_str("Invalid Cloud folder choice"),
            Self::UnavailableChoice => f.write_str("Could not verify access for the folder choice"),
            Self::InvalidActivity => f.write_str("Invalid Cloud activity evidence"),
        }
    }
}

impl std::error::Error for PolicyError {}

impl From<rusqlite::Error> for PolicyError {
    fn from(_: rusqlite::Error) -> Self {
        Self::StorageUnavailable
    }
}

impl From<serde_json::Error> for PolicyError {
    fn from(_: serde_json::Error) -> Self {
        Self::InvalidRecord
    }
}

type Result<T> = std::result::Result<T, PolicyError>;
type GrantKey = (Workspace, String, ApprovalRule);
type Grants = BTreeMap<GrantKey, BTreeSet<String>>;

/// Policy queries on the runtime's SQLite connection. Call on a blocking worker.
pub struct PolicyStore;

impl PolicyStore {
    /// Add policy tables in one transaction. This migration does not read or
    /// change the spool. It leaves queue rows, receipts, and deletion markers intact.
    pub fn migrate(db: &mut Connection) -> Result<()> {
        let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(
            "CREATE TABLE IF NOT EXISTS cloud_policy_account (
                 owner TEXT PRIMARY KEY NOT NULL,
                 revision INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_choice (
                 owner TEXT NOT NULL,
                 folder TEXT NOT NULL,
                 choice TEXT NOT NULL,
                 PRIMARY KEY (owner, folder)
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_approval (
                 id INTEGER PRIMARY KEY AUTOINCREMENT,
                 owner TEXT NOT NULL,
                 workspace TEXT NOT NULL,
                 scope TEXT NOT NULL,
                 rule TEXT NOT NULL,
                 approved_at_ms INTEGER NOT NULL,
                 folders TEXT NOT NULL,
                 UNIQUE (owner, workspace, scope, rule)
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_import (
                 owner TEXT PRIMARY KEY NOT NULL
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_coverage (
                 approval_id INTEGER PRIMARY KEY NOT NULL,
                 revision INTEGER NOT NULL,
                 coverage TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_activity (
                 source_key TEXT NOT NULL,
                 activity_id TEXT NOT NULL,
                 activity_at_ms INTEGER NOT NULL,
                 first_read_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (source_key, activity_id)
             );",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Read policy and grants within the caller's queue or status transaction.
    pub fn load(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<PolicySnapshot> {
        let owner = encode(owner)?;
        let revision = tx
            .query_row(
                "SELECT revision FROM cloud_policy_account WHERE owner = ?1",
                [&owner],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default();
        let mut choices = BTreeMap::new();
        let mut select =
            tx.prepare("SELECT choice FROM cloud_policy_choice WHERE owner = ?1 ORDER BY folder")?;
        let mut rows = select.query([&owner])?;
        while let Some(row) = rows.next()? {
            let choice: FolderChoice = decode(row.get(0)?)?;
            choices.insert(choice.id.clone(), choice);
        }
        let mut select = tx.prepare(
            "SELECT id, workspace, scope, rule, approved_at_ms, folders
             FROM cloud_policy_approval WHERE owner = ?1 ORDER BY id",
        )?;
        let mut rows = select.query([&owner])?;
        let mut approvals = Vec::new();
        while let Some(row) = rows.next()? {
            approvals.push(Approval {
                id: row.get(0)?,
                workspace: decode(row.get(1)?)?,
                source_scope: row.get(2)?,
                rule: decode(row.get(3)?)?,
                approved_at_ms: row.get(4)?,
                folders: decode(row.get(5)?)?,
            });
        }
        Ok(PolicySnapshot {
            revision,
            choices,
            approvals,
        })
    }

    /// Save the complete reviewed choices if the revision still matches.
    ///
    /// The caller supplies the time of this consent in Unix milliseconds.
    /// Only new grants use it.
    /// Save inside the runtime's immediate write transaction. Roll back that
    /// transaction on error. This lets the runtime fence revoked queue rows and
    /// schedule reevaluation against the new revision in the same commit.
    pub fn save(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        expected_revision: i64,
        choices: BTreeMap<String, FolderChoice>,
        authority: &SaveAuthority,
        approved_at_ms: i64,
    ) -> Result<PolicySnapshot> {
        let current = Self::load(tx, owner)?;
        if current.revision != expected_revision {
            return Err(PolicyError::StaleRevision {
                current: current.revision,
            });
        }
        validate_choices(owner, &choices)?;
        for choice in choices.values() {
            validate_change(current.choices.get(&choice.id), choice, authority)?;
        }
        if current.choices == choices {
            return Ok(current);
        }
        let grants = grants_for(&choices);
        write_policy(tx, owner, &current, &choices, grants, |_, _| {
            Ok(approved_at_ms)
        })?;
        Self::load(tx, owner)
    }

    /// Import verified legacy choices once for this account.
    ///
    /// Legacy approvals must name exact CWD scopes. With no proved time, only
    /// the choice survives. Run before accepting edits, in the same immediate
    /// transaction as legacy queue migration. Use the returned grant IDs to
    /// bind only legacy jobs with independently proved source, time, and route.
    /// Roll back the caller's transaction on error.
    pub fn import_legacy(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        legacy: impl IntoIterator<Item = LegacyChoice>,
    ) -> Result<PolicySnapshot> {
        let current = Self::load(tx, owner)?;
        let owner_key = encode(owner)?;
        if tx
            .query_row(
                "SELECT 1 FROM cloud_policy_import WHERE owner = ?1",
                [&owner_key],
                |_| Ok(()),
            )
            .optional()?
            .is_some()
        {
            return Ok(current);
        }
        if current.revision != 0 {
            return Err(PolicyError::StaleRevision {
                current: current.revision,
            });
        }
        let mut choices = BTreeMap::new();
        let mut dates = BTreeMap::new();
        for legacy in legacy {
            let mut choice = legacy.choice;
            if let FolderDecision::Approved {
                workspace,
                source_scopes,
                inherited,
                routes,
            } = &mut choice.decision
            {
                let proofs = legacy.proved_cwd_approvals;
                if proofs.is_empty() {
                    choice.decision = FolderDecision::NeedsReview {
                        workspace: workspace.clone(),
                    };
                } else {
                    if !proofs.keys().all(|scope| source_scopes.contains(scope)) {
                        return Err(PolicyError::InvalidChoice);
                    }
                    source_scopes.retain(|scope| proofs.contains_key(scope));
                    *inherited = false;
                    *routes = FolderRoutes::CwdOnly;
                    dates.insert(choice.id.clone(), proofs);
                }
            }
            if choices.insert(choice.id.clone(), choice).is_some() {
                return Err(PolicyError::InvalidChoice);
            }
        }
        validate_choices(owner, &choices)?;
        let grants = grants_for(&choices);
        write_policy(tx, owner, &current, &choices, grants, |scope, folders| {
            folders
                .first()
                .and_then(|folder| dates.get(folder))
                .and_then(|scopes| scopes.get(scope).copied())
                .ok_or(PolicyError::InvalidChoice)
        })?;
        tx.execute(
            "INSERT INTO cloud_policy_import (owner) VALUES (?1)",
            [&owner_key],
        )?;
        Self::load(tx, owner)
    }

    /// Record discovery and routing coverage for one approval and the exact
    /// revision evaluated. Ignore work from a worker whose revision is stale.
    ///
    /// Commit with its cursor and observations. Mark complete only after
    /// evaluating all in-scope saved observations as well as unread entries.
    pub fn record_coverage(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        revision: i64,
        approval: ApprovalId,
        coverage: &Coverage,
    ) -> Result<bool> {
        let saved = tx.execute(
            "INSERT INTO cloud_policy_coverage (approval_id, revision, coverage)
             SELECT ?2, ?3, ?4
             FROM cloud_policy_account
             JOIN cloud_policy_approval USING (owner)
             WHERE owner = ?1 AND id = ?2 AND revision = ?3
             ON CONFLICT (approval_id) DO UPDATE
             SET revision = excluded.revision, coverage = excluded.coverage",
            params![encode(owner)?, approval, revision, encode(coverage)?],
        )?;
        Ok(saved == 1)
    }

    /// Combine per-approval coverage with current provider inventory coverage.
    ///
    /// Read this in the same transaction as the outstanding delivery rows.
    /// Missing or stale approval coverage makes the result incomplete.
    pub fn coverage(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        mut inventory: Coverage,
    ) -> Result<Coverage> {
        let mut select = tx.prepare(
            "SELECT c.coverage
             FROM cloud_policy_approval a
             JOIN cloud_policy_account p USING (owner)
             LEFT JOIN cloud_policy_coverage c ON c.approval_id = a.id AND c.revision = p.revision
             WHERE a.owner = ?1",
        )?;
        let mut rows = select.query([encode(owner)?])?;
        while let Some(row) = rows.next()? {
            let Some(saved): Option<String> = row.get(0)? else {
                inventory.discovering = true;
                continue;
            };
            let approval: Coverage = decode(saved)?;
            inventory.discovering |= approval.discovering;
            inventory.gaps.extend(approval.gaps);
        }
        Ok(inventory)
    }

    /// Save and return the first-read boundary for one activity identity.
    ///
    /// `source_key` includes the environment, provider, store, and full native
    /// key. Save this in the same transaction as the observation and provider
    /// cursor. An earlier read that commits later can lower the saved boundary.
    /// The same immutable evidence ID must keep its original timestamp.
    pub fn record_activity(
        tx: &Transaction<'_>,
        source_key: &str,
        id: &str,
        unix_millis: i64,
        read_at_ms: i64,
    ) -> Result<Activity> {
        if source_key.is_empty() || id.is_empty() {
            return Err(PolicyError::InvalidActivity);
        }
        let first_read_at_ms = tx
            .query_row(
                "INSERT INTO cloud_policy_activity (source_key, activity_id, activity_at_ms, first_read_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (source_key, activity_id) DO UPDATE
                 SET first_read_at_ms = min(first_read_at_ms, excluded.first_read_at_ms)
                 WHERE activity_at_ms = excluded.activity_at_ms
                 RETURNING first_read_at_ms",
                params![source_key, id, unix_millis, read_at_ms],
                |row| row.get(0),
            )
            .optional()?
            .ok_or(PolicyError::InvalidActivity)?;
        Ok(Activity {
            id: id.to_owned(),
            unix_millis,
            first_read_at_ms,
        })
    }
}

fn validate_choices(owner: &PolicyOwner, choices: &BTreeMap<String, FolderChoice>) -> Result<()> {
    for (id, choice) in choices {
        if id.is_empty() || id != &choice.id {
            return Err(PolicyError::InvalidChoice);
        }
        let workspace = match &choice.decision {
            FolderDecision::Approved {
                workspace,
                source_scopes,
                inherited,
                routes,
            } => {
                if source_scopes.is_empty()
                    || source_scopes.contains("")
                    || matches!(routes, FolderRoutes::Full { origin: Some(repo) } if repo.0.is_empty())
                {
                    return Err(PolicyError::InvalidChoice);
                }
                if *inherited
                    && !choice
                        .parent
                        .as_ref()
                        .and_then(|parent| choices.get(parent))
                        .is_some_and(|parent| {
                            matches!(&parent.decision, FolderDecision::Approved { workspace: dest, .. } if dest == workspace)
                        })
                {
                    return Err(PolicyError::InvalidChoice);
                }
                workspace
            }
            FolderDecision::Blocked { workspace } | FolderDecision::NeedsReview { workspace } => {
                workspace
            }
            FolderDecision::Excluded => continue,
        };
        if &workspace.owner != owner
            || workspace.id.is_empty()
            || workspace.membership_generation.as_deref() == Some("")
        {
            return Err(PolicyError::InvalidChoice);
        }
    }
    for id in choices.keys() {
        let mut seen = BTreeSet::new();
        let mut next = Some(id);
        while let Some(parent) = next {
            if !seen.insert(parent) {
                return Err(PolicyError::InvalidChoice);
            }
            next = choices
                .get(parent)
                .and_then(|choice| choice.parent.as_ref());
        }
    }
    Ok(())
}

fn validate_change(
    previous: Option<&FolderChoice>,
    choice: &FolderChoice,
    authority: &SaveAuthority,
) -> Result<()> {
    if previous == Some(choice) {
        return Ok(());
    }
    match &choice.decision {
        FolderDecision::Approved {
            workspace,
            source_scopes,
            routes,
            ..
        } => {
            if let Some(FolderDecision::Approved {
                workspace: old_workspace,
                source_scopes: old_scopes,
                routes: old_routes,
                ..
            }) = previous.map(|old| &old.decision)
                && workspace == old_workspace
                && source_scopes.is_subset(old_scopes)
                && routes == old_routes
            {
                return Ok(());
            }
            let FolderRoutes::Full { origin } = routes else {
                return Err(PolicyError::InvalidChoice);
            };
            if !authority.workspaces.contains(workspace)
                || !source_scopes.iter().all(|scope| {
                    authority
                        .folder_scopes
                        .contains(&(choice.id.clone(), scope.clone()))
                })
                || authority.origins.get(&choice.id) != origin.as_ref()
            {
                return Err(PolicyError::UnavailableChoice);
            }
        }
        FolderDecision::Blocked { .. }
            if previous
                .is_some_and(|old| matches!(old.decision, FolderDecision::Approved { .. })) =>
        {
            return Err(PolicyError::UnavailableChoice);
        }
        FolderDecision::NeedsReview { .. } => return Err(PolicyError::InvalidChoice),
        FolderDecision::Blocked { .. } | FolderDecision::Excluded => {}
    }
    Ok(())
}

fn grants_for(choices: &BTreeMap<String, FolderChoice>) -> Grants {
    let mut grants = Grants::new();
    for choice in choices.values() {
        let FolderDecision::Approved {
            workspace,
            source_scopes,
            routes,
            ..
        } = &choice.decision
        else {
            continue;
        };
        let mut rules = vec![ApprovalRule::OwnedCwd(choice.id.clone())];
        if let FolderRoutes::Full { origin } = routes {
            rules.push(ApprovalRule::SuccessfulWrite(choice.id.clone()));
            if let Some(repo) = origin {
                rules.push(ApprovalRule::Origin(repo.clone()));
            }
        }
        for scope in source_scopes {
            for rule in &rules {
                grants
                    .entry((workspace.clone(), scope.clone(), rule.clone()))
                    .or_default()
                    .insert(choice.id.clone());
            }
        }
    }
    grants
}

fn write_policy(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    current: &PolicySnapshot,
    choices: &BTreeMap<String, FolderChoice>,
    mut grants: Grants,
    approval_time: impl Fn(&str, &BTreeSet<String>) -> Result<i64>,
) -> Result<()> {
    let owner = encode(owner)?;
    for approval in &current.approvals {
        let key = (
            approval.workspace.clone(),
            approval.source_scope.clone(),
            approval.rule.clone(),
        );
        match grants.remove(&key) {
            None => {
                tx.execute(
                    "DELETE FROM cloud_policy_coverage WHERE approval_id = ?1",
                    [approval.id],
                )?;
                tx.execute(
                    "DELETE FROM cloud_policy_approval WHERE id = ?1",
                    [approval.id],
                )?;
            }
            Some(folders) if folders != approval.folders => {
                tx.execute(
                    "UPDATE cloud_policy_approval SET folders = ?1 WHERE id = ?2",
                    params![encode(&folders)?, approval.id],
                )?;
            }
            Some(_) => {}
        }
    }
    for ((workspace, scope, rule), folders) in grants {
        tx.execute(
            "INSERT INTO cloud_policy_approval (owner, workspace, scope, rule, approved_at_ms, folders)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            params![
                owner,
                encode(&workspace)?,
                scope,
                encode(&rule)?,
                approval_time(&scope, &folders)?,
                encode(&folders)?
            ],
        )?;
    }
    tx.execute("DELETE FROM cloud_policy_choice WHERE owner = ?1", [&owner])?;
    for choice in choices.values() {
        tx.execute(
            "INSERT INTO cloud_policy_choice (owner, folder, choice) VALUES (?1, ?2, ?3)",
            params![owner, choice.id, encode(choice)?],
        )?;
    }
    tx.execute(
        "INSERT INTO cloud_policy_account (owner, revision) VALUES (?1, 1)
         ON CONFLICT (owner) DO UPDATE SET revision = revision + 1",
        [&owner],
    )?;
    Ok(())
}

fn encode(value: &impl Serialize) -> Result<String> {
    Ok(serde_json::to_string(value)?)
}

fn decode<T: DeserializeOwned>(value: String) -> Result<T> {
    Ok(serde_json::from_str(&value)?)
}

#[cfg(test)]
#[path = "tests/policy_integration_tests.rs"]
mod tests;
