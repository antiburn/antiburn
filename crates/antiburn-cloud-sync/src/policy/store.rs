//! SQLite storage for reviewed choices and dated approvals.

use super::{
    Approval, ApprovalRule, FolderChoice, FolderDecision, FolderRoutes, PolicyOwner, Workspace,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Serialize, de::DeserializeOwned};
use std::collections::{BTreeMap, BTreeSet};

mod scans;

pub use scans::{CoverageScan, ObservationFence};

/// A revision and its active grants, read from one SQLite snapshot.
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct PolicySnapshot {
    pub revision: i64,
    pub choices: BTreeMap<String, FolderChoice>,
    /// Keep grants in source scope order, then ID order within each scope.
    /// Routing uses this order to find the grants for each source.
    pub approvals: Vec<Approval>,
}

impl PolicySnapshot {
    /// Borrow only the matching grants. Keep all choices for folder precedence.
    pub(crate) fn approvals_for_scope(&self, scope: &str) -> impl Iterator<Item = &Approval> {
        let start = self
            .approvals
            .partition_point(|approval| approval.source_scope.as_str() < scope);
        self.approvals[start..]
            .iter()
            .take_while(move |approval| approval.source_scope == scope)
    }

    /// Return saved choices in host catalog order, then append saved choices
    /// that are absent from the catalog in stable ID order.
    pub fn ordered_choices(&self, catalog_order: &[String]) -> Vec<FolderChoice> {
        let mut remaining = self.choices.clone();
        let mut ordered = Vec::with_capacity(remaining.len());
        for id in catalog_order {
            if let Some(choice) = remaining.remove(id) {
                ordered.push(choice);
            }
        }
        ordered.extend(remaining.into_values());
        ordered
    }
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

/// A failed policy read or write. Safe for status because it carries no record contents.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PolicyError {
    StorageUnavailable,
    InvalidRecord,
    StaleRevision { current: i64 },
    InvalidChoice,
    UnavailableChoice,
    InvalidActivity,
    StaleObservation,
    StaleCursor,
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
            Self::StaleObservation => f.write_str("Cloud source observation expired"),
            Self::StaleCursor => {
                f.write_str("Cloud source cursor changed. Reload it before saving")
            }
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

#[cfg(test)]
static DECODED_GRANTS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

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
             CREATE INDEX IF NOT EXISTS cloud_policy_approval_owner_scope
                 ON cloud_policy_approval (owner, scope);
             CREATE TABLE IF NOT EXISTS cloud_policy_coverage (
                 approval_id INTEGER PRIMARY KEY NOT NULL,
                 revision INTEGER NOT NULL,
                 scan_generation INTEGER NOT NULL,
                 coverage TEXT NOT NULL
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_observation (
                 source_key TEXT PRIMARY KEY NOT NULL,
                 generation INTEGER NOT NULL,
                 active INTEGER NOT NULL
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_observation_timing (
                 source_key TEXT PRIMARY KEY NOT NULL,
                 started_at_ms INTEGER NOT NULL,
                 interrupted_before_ms INTEGER
             );
             CREATE TABLE IF NOT EXISTS cloud_policy_activity (
                 source_key TEXT NOT NULL,
                 activity_id TEXT NOT NULL,
                 activity_at_ms INTEGER NOT NULL,
                 first_read_at_ms INTEGER NOT NULL,
                 PRIMARY KEY (source_key, activity_id)
             );",
        )?;
        let has_generation = tx.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM pragma_table_info('cloud_policy_coverage')
                 WHERE name = 'scan_generation'
             )",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        if !has_generation {
            tx.execute(
                "ALTER TABLE cloud_policy_coverage ADD COLUMN scan_generation INTEGER NOT NULL DEFAULT 0",
                [],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Read the account's policy revision without loading its grants.
    pub fn revision(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<i64> {
        Ok(tx
            .query_row(
                "SELECT revision FROM cloud_policy_account WHERE owner = ?1",
                [encode(owner)?],
                |row| row.get(0),
            )
            .optional()?
            .unwrap_or_default())
    }

    /// Read policy and grants within the caller's queue or status transaction.
    pub fn load(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<PolicySnapshot> {
        Self::snapshot(tx, owner, None)
    }

    /// Read all choices and only the grants for one provider-store scope.
    ///
    /// Approvals grow with folders times scopes times rules, so a full load
    /// can parse tens of thousands of rows. The resolver and retry checks only
    /// use grants in the evidence's own scope. Use this snapshot only for
    /// sources in `source_scope`. Do not pass it to `save` or to code that
    /// lists grants across scopes.
    pub fn load_for_scope(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        source_scope: &str,
    ) -> Result<PolicySnapshot> {
        Self::snapshot(tx, owner, Some(source_scope))
    }

    /// Check whether the account has any active approval.
    pub fn has_approvals(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<bool> {
        Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM cloud_policy_approval WHERE owner = ?1)",
            [encode(owner)?],
            |row| row.get(0),
        )?)
    }

    /// Check the exact membership before saving a lookup result.
    pub(crate) fn approves_workspace(tx: &Transaction<'_>, workspace: &Workspace) -> Result<bool> {
        Ok(tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM cloud_policy_approval WHERE owner = ?1 AND workspace = ?2)",
            params![encode(&workspace.owner)?, encode(workspace)?],
            |row| row.get(0),
        )?)
    }

    /// Read the provider-store scopes that have at least one grant.
    pub fn approved_scopes(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<BTreeSet<String>> {
        let mut select =
            tx.prepare_cached("SELECT DISTINCT scope FROM cloud_policy_approval WHERE owner = ?1")?;
        let scopes = select
            .query_map([encode(owner)?], |row| row.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok(scopes)
    }

    /// Read the workspaces that have at least one grant. An empty set means
    /// that the account has no approvals.
    pub fn approved_workspaces(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
    ) -> Result<BTreeSet<Workspace>> {
        let mut select = tx.prepare_cached(
            "SELECT DISTINCT workspace FROM cloud_policy_approval WHERE owner = ?1",
        )?;
        let mut rows = select.query([encode(owner)?])?;
        let mut workspaces = BTreeSet::new();
        while let Some(row) = rows.next()? {
            workspaces.insert(decode(row.get(0)?)?);
        }
        Ok(workspaces)
    }

    /// Load the reviewed folders once per discovery pass. The empty grants
    /// give no upload authority. Load matching grants at the same revision
    /// before resolving any evidence.
    pub fn load_choices(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<PolicySnapshot> {
        let revision = Self::revision(tx, owner)?;
        let owner = encode(owner)?;
        let mut choices = BTreeMap::new();
        let mut select =
            tx.prepare("SELECT choice FROM cloud_policy_choice WHERE owner = ?1 ORDER BY folder")?;
        let mut rows = select.query([&owner])?;
        while let Some(row) = rows.next()? {
            let choice: FolderChoice = decode(row.get(0)?)?;
            choices.insert(choice.id.clone(), choice);
        }
        Ok(PolicySnapshot {
            revision,
            choices,
            approvals: Vec::new(),
        })
    }

    fn snapshot(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        source_scope: Option<&str>,
    ) -> Result<PolicySnapshot> {
        let mut snapshot = Self::load_choices(tx, owner)?;
        snapshot.approvals = Self::grants(tx, owner, source_scope)?;
        Ok(snapshot)
    }

    /// Supply only the grants for the current page of a discovery pass.
    /// Combine them only with choices for this same owner and revision.
    pub fn grants_for_scope(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        revision: i64,
        scope: &str,
    ) -> Result<Vec<Approval>> {
        let current = Self::revision(tx, owner)?;
        if current != revision {
            return Err(PolicyError::StaleRevision { current });
        }
        Self::grants(tx, owner, Some(scope))
    }

    fn grants(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        source_scope: Option<&str>,
    ) -> Result<Vec<Approval>> {
        let owner = encode(owner)?;
        let mut select;
        let mut rows = match source_scope {
            None => {
                select = tx.prepare_cached(
                    "SELECT id, workspace, scope, rule, approved_at_ms, folders
                     FROM cloud_policy_approval WHERE owner = ?1 ORDER BY scope, id",
                )?;
                select.query([&owner])?
            }
            Some(scope) => {
                select = tx.prepare_cached(
                    "SELECT id, workspace, scope, rule, approved_at_ms, folders
                     FROM cloud_policy_approval WHERE owner = ?1 AND scope = ?2 ORDER BY id",
                )?;
                select.query(params![owner, scope])?
            }
        };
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
        #[cfg(test)]
        DECODED_GRANTS.fetch_add(approvals.len(), std::sync::atomic::Ordering::Relaxed);
        Ok(approvals)
    }

    /// Add only the new store bindings. Existing delivery IDs, dates and
    /// authority for all other stores must survive discovery unchanged.
    pub(crate) fn extend_scopes(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        revision: i64,
        folders: &BTreeMap<String, Workspace>,
        scopes: &BTreeSet<String>,
    ) -> Result<PolicySnapshot> {
        let mut policy = Self::load_choices(tx, owner)?;
        if policy.revision != revision {
            return Err(PolicyError::StaleRevision {
                current: policy.revision,
            });
        }
        let mut additions = BTreeMap::new();
        for (id, destination) in folders {
            let choice = policy
                .choices
                .get_mut(id)
                .ok_or(PolicyError::InvalidChoice)?;
            let FolderDecision::Approved {
                workspace,
                source_scopes,
                ..
            } = &mut choice.decision
            else {
                return Err(PolicyError::UnavailableChoice);
            };
            if &*workspace != destination || &workspace.owner != owner {
                return Err(PolicyError::UnavailableChoice);
            }
            let new: BTreeSet<_> = scopes.difference(source_scopes).cloned().collect();
            if !new.is_empty() {
                source_scopes.extend(new.iter().cloned());
                let mut added = choice.clone();
                if let FolderDecision::Approved { source_scopes, .. } = &mut added.decision {
                    *source_scopes = new;
                }
                additions.insert(id.clone(), added);
            }
        }
        if additions.is_empty() {
            return Ok(policy);
        }
        validate_choices(owner, &policy.choices)?;
        let owner = encode(owner)?;
        // If dates differ across stores, use the most restrictive cutoff.
        let mut select = tx.prepare_cached(
            "SELECT workspace, rule, max(approved_at_ms) FROM cloud_policy_approval
             WHERE owner = ?1 GROUP BY workspace, rule",
        )?;
        let dates = select
            .query_map([&owner], |row| {
                Ok((
                    (row.get::<_, String>(0)?, row.get::<_, String>(1)?),
                    row.get::<_, i64>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
        let mut write = tx.prepare_cached(
            "INSERT INTO cloud_policy_approval(owner, workspace, scope, rule, approved_at_ms, folders)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(owner, workspace, scope, rule) DO UPDATE SET folders = (
                 SELECT json_group_array(value) FROM (
                     SELECT value FROM json_each(cloud_policy_approval.folders)
                     UNION SELECT value FROM json_each(excluded.folders)
                 )
             )",
        )?;
        for ((workspace, scope, rule), ids) in grants_for(&additions) {
            let key = (encode(&workspace)?, encode(&rule)?);
            let date = dates.get(&key).ok_or(PolicyError::UnavailableChoice)?;
            write.execute(params![owner, key.0, scope, key.1, date, encode(&ids)?])?;
        }
        for id in additions.keys() {
            tx.prepare_cached(
                "UPDATE cloud_policy_choice SET choice = ?3 WHERE owner = ?1 AND folder = ?2",
            )?
            .execute(params![owner, id, encode(&policy.choices[id])?])?;
        }
        policy.revision = tx.query_row(
            "UPDATE cloud_policy_account SET revision = revision + 1
            WHERE owner = ?1 RETURNING revision",
            [&owner],
            |row| row.get(0),
        )?;
        Ok(policy)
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
        write_policy(tx, owner, &current, &choices, approved_at_ms)?;
        Self::load(tx, owner)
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
            FolderDecision::Blocked { workspace } => workspace,
            FolderDecision::Excluded => continue,
        };
        if !valid_workspace(owner, workspace) {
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

fn valid_workspace(owner: &PolicyOwner, workspace: &Workspace) -> bool {
    &workspace.owner == owner
        && !workspace.id.is_empty()
        && workspace.membership_generation.as_deref() != Some("")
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
            let FolderRoutes::Full { origin } = routes;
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
        let mut rules = vec![
            ApprovalRule::OwnedCwd(choice.id.clone()),
            ApprovalRule::SuccessfulWrite(choice.id.clone()),
        ];
        let FolderRoutes::Full { origin } = routes;
        if let Some(repo) = origin {
            rules.push(ApprovalRule::Origin(repo.clone()));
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
    approved_at_ms: i64,
) -> Result<()> {
    let owner = encode(owner)?;
    let mut grants = grants_for(choices);
    for approval in &current.approvals {
        let key = approval_key(approval);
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
                 approved_at_ms,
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

fn approval_key(approval: &Approval) -> GrantKey {
    (
        approval.workspace.clone(),
        approval.source_scope.clone(),
        approval.rule.clone(),
    )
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
