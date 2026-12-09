//! Apply folder policy and dispatch fences to the durable delivery queue.

use super::{Delivery, DeliveryState, FolderProof, LiveOriginProof, Queue, QueueError, open};
use crate::policy::{
    BytesLeft, FolderChoice, PolicyError, PolicyOwner, PolicySnapshot, PolicyStore,
    RetryPermission, RouteEvidence, SaveAuthority, SourceEvidence, SyncProgress, Workspace,
    historical_path_is_under, retry_permission,
};
use antiburn_cloud_capture::TransportError;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

type Result<T> = std::result::Result<T, PolicyError>;

impl From<QueueError> for PolicyError {
    fn from(error: QueueError) -> Self {
        match error {
            QueueError::Unavailable => Self::StorageUnavailable,
            _ => Self::InvalidRecord,
        }
    }
}

pub(super) fn migrate(connection: &mut Connection) -> Result<()> {
    PolicyStore::migrate(connection)?;
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_delivery_policy (
            capture_id TEXT PRIMARY KEY NOT NULL,
            evidence BLOB NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_paused_accounts (
             issuer TEXT NOT NULL,
             resource TEXT NOT NULL,
             account_id TEXT NOT NULL,
             PRIMARY KEY (issuer, resource, account_id)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_policy_folder_paths (
             owner TEXT PRIMARY KEY NOT NULL,
             paths BLOB NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_transfer_replays (
            capture_id TEXT NOT NULL,
            attempt TEXT NOT NULL,
             operation TEXT NOT NULL,
             sent INTEGER NOT NULL,
             last_sent_at_ms INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (capture_id, attempt, operation)
         ) STRICT;",
    )?;
    let has_last_send = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM pragma_table_info('sync_transfer_replays') WHERE name = 'last_sent_at_ms'
         )",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !has_last_send {
        tx.execute(
            "ALTER TABLE sync_transfer_replays ADD COLUMN last_sent_at_ms INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

/// Fence each transport operation against the current policy and the exact
/// saved selection. Use only on a blocking worker.
#[derive(Clone)]
pub struct DispatchGuard {
    queue: Queue,
    owner_lock: Arc<super::QueueOwner>,
    reconcile: bool,
}

impl DispatchGuard {
    /// True only for a revoked delivery. The adapter may only reconcile the
    /// saved reservation, read its status, or request its cancellation.
    pub fn is_reconciliation(&self) -> bool {
        self.reconcile
    }

    /// Validate the saved destination, selection, and current approval.
    /// Stop normal work if the account is paused on this device.
    pub fn check(&self, delivery: &Delivery) -> std::result::Result<(), TransportError> {
        self.check_owner()?;
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction()
            .map_err(|_| TransportError::Offline)?;
        self.check_in(&tx, delivery)
    }

    /// Admit a request under the same SQLite writer lock as policy and pause saves.
    /// Call `start` for the first poll only. Never wait for the network in
    /// `start`.
    pub fn admit<T, E>(
        &self,
        delivery: &Delivery,
        start: impl FnOnce() -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        E: From<TransportError>,
    {
        self.admit_with_transaction(delivery, |_| start())
    }

    /// Give the first-poll caller the existing dispatch transaction for
    /// additional revision reads. The caller must not write or open another
    /// connection while this transaction holds the SQLite writer lock.
    pub(crate) fn admit_with_transaction<T, E>(
        &self,
        delivery: &Delivery,
        start: impl FnOnce(&Transaction<'_>) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E>
    where
        E: From<TransportError>,
    {
        self.check_owner()?;
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        self.check_in(&tx, delivery)?;
        start(&tx)
    }

    /// Check database ownership without dropping replies to revoked requests.
    pub(crate) fn check_owner(&self) -> std::result::Result<(), TransportError> {
        self.owner_lock.check().map_err(|_| TransportError::Offline)
    }

    /// Recheck the exact recorded Pi proof and a surviving original approval.
    /// The caller passes the same file generation to the spool before reserve.
    pub(crate) fn verify_pi_route(
        &self,
        delivery: &Delivery,
        read: &antiburn_cloud_capture::routing::RoutingEvidence,
    ) -> std::result::Result<(), TransportError> {
        if read.file_generation != delivery.source_version
            || delivery
                .pi_origin_cwd
                .as_ref()
                .is_some_and(|cwd| cwd != &read.recorded_cwd)
        {
            return Err(TransportError::Unauthorized);
        }
        self.check_owner()?;
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction()
            .map_err(|_| TransportError::Offline)?;
        self.check_in(&tx, delivery)?;
        let evidence: Vec<u8> = tx
            .query_row(
                "SELECT evidence FROM sync_delivery_policy WHERE capture_id = ?1",
                [&delivery.identity.capture_id],
                |row| row.get(0),
            )
            .map_err(|_| TransportError::Offline)?;
        let mut evidence: SourceEvidence =
            serde_json::from_slice(&evidence).map_err(|_| TransportError::Rejected)?;
        evidence.routes.retain(|route| route.matches_pi(read));
        let policy =
            PolicyStore::load(&tx, &owner(delivery)).map_err(|_| TransportError::Offline)?;
        if permission(&tx, &policy, delivery, &evidence).map_err(|_| TransportError::Offline)?
            == RetryPermission::Send
        {
            Ok(())
        } else {
            Err(TransportError::Unauthorized)
        }
    }

    fn check_in(
        &self,
        tx: &Transaction<'_>,
        delivery: &Delivery,
    ) -> std::result::Result<(), TransportError> {
        let check = || -> Result<bool> {
            let id = &delivery.identity.capture_id;
            let row: Option<(String, Vec<u8>, Option<Vec<u8>>)> = tx
                .query_row(
                    "SELECT state, selection, evidence FROM sync_deliveries
                     LEFT JOIN sync_delivery_policy USING (capture_id) WHERE capture_id = ?1",
                    [id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((state, selection, evidence)) = row else {
                return Ok(false);
            };
            if selection != delivery.encode()? {
                return Ok(false);
            }
            if self.reconcile {
                return Ok(matches!(state.as_str(), "revoked" | "recovery_required"));
            }
            if state != "selected" && state != "frozen" {
                return Ok(false);
            }
            let owner = owner(delivery);
            if Queue::paused_in(tx, &owner)? {
                return Ok(false);
            }
            let policy = PolicyStore::load(tx, &owner)?;
            match evidence {
                Some(evidence) => {
                    let evidence = serde_json::from_slice(&evidence)?;
                    Ok(permission(tx, &policy, delivery, &evidence)? == RetryPermission::Send)
                }
                None => Ok(!has_policy(tx, &owner)?),
            }
        };
        match check() {
            Ok(true) => Ok(()),
            Ok(false) => Err(TransportError::Unauthorized),
            Err(_) => Err(TransportError::Offline),
        }
    }

    /// Limit each recovery operation for the saved attempt. After eight
    /// sends, allow at most one send per five minutes. The caller must check
    /// status before replaying finalization. Restart preserves the wait.
    pub(crate) fn permit_recovery(
        &self,
        delivery: &Delivery,
        attempt: Option<&str>,
        operation: &str,
    ) -> std::result::Result<(), TransportError> {
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        let changed = tx.execute(
            "INSERT INTO sync_transfer_replays (capture_id, attempt, operation, sent, last_sent_at_ms)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT (capture_id, attempt, operation) DO UPDATE
             SET sent = min(sent + 1, 8), last_sent_at_ms = excluded.last_sent_at_ms
             WHERE last_sent_at_ms + CASE
                       WHEN sent >= 8 THEN 300000 ELSE 2000 << (sent - 1)
                   END <= ?4",
            params![delivery.identity.capture_id, attempt.unwrap_or("legacy"), operation, super::now_ms()],
        ).map_err(|_| TransportError::Offline)?;
        if changed == 0 {
            return Err(TransportError::Backpressure);
        }
        tx.commit().map_err(|_| TransportError::Offline)
    }
}

impl Queue {
    /// Check the original grants against the physical proofs the host could
    /// reverify. Return the policy revision to fence request admission.
    pub fn verified_routes_in(
        tx: &Transaction<'_>,
        delivery: &Delivery,
        cwd_current: bool,
        origins_current: &[LiveOriginProof],
    ) -> Result<Option<i64>> {
        let policy = PolicyStore::load(tx, &owner(delivery))?;
        let evidence: Vec<u8> = tx.query_row(
            "SELECT evidence FROM sync_delivery_policy WHERE capture_id = ?1",
            [&delivery.identity.capture_id],
            |row| row.get(0),
        )?;
        let mut evidence: SourceEvidence = serde_json::from_slice(&evidence)?;
        evidence.routes.retain(|route| match route {
            RouteEvidence::OwnedCwd(_) => cwd_current,
            RouteEvidence::LiveCheckoutOrigin { proof, .. } => origins_current.contains(proof),
            _ => true,
        });
        Ok(
            (permission(tx, &policy, delivery, &evidence)? == RetryPermission::Send)
                .then_some(policy.revision),
        )
    }

    /// Bind the editor's current folder locators to the same transaction as
    /// the policy. Call before saving choices so dispatch and revocation see
    /// the exact paths that restrict historical Pi origin fallback.
    pub fn set_folder_paths_in(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        paths: &BTreeMap<String, PathBuf>,
    ) -> Result<()> {
        if paths.len() > 512 || paths.values().any(|path| !path.is_absolute()) {
            return Err(PolicyError::InvalidChoice);
        }
        tx.execute(
            "INSERT INTO sync_policy_folder_paths (owner, paths) VALUES (?1, ?2)
             ON CONFLICT (owner) DO UPDATE SET paths = excluded.paths",
            params![
                serde_json::to_string(owner)?,
                super::encode_bounded(paths, 512 * 1024)?
            ],
        )?;
        Ok(())
    }

    pub(crate) fn dispatch_guard(
        &self,
        owner_lock: Arc<super::QueueOwner>,
        reconcile: bool,
    ) -> DispatchGuard {
        DispatchGuard {
            queue: self.clone(),
            owner_lock,
            reconcile,
        }
    }

    /// Read the current saved choices and revision for one exact owner.
    pub async fn load_policy(&self, owner: &PolicyOwner) -> Result<PolicySnapshot> {
        let owner = owner.clone();
        self.read(move |tx| PolicyStore::load(tx, &owner)).await
    }

    /// Save the account's upload pause on this device. Use the editor's write
    /// transaction so pause and folder changes become visible together.
    /// This does not change approvals, delivery IDs, or reconciliation.
    pub fn set_paused_in(tx: &Transaction<'_>, owner: &PolicyOwner, paused: bool) -> Result<()> {
        let key = params![owner.issuer, owner.resource, owner.account_id];
        if paused {
            tx.execute(
                "INSERT INTO sync_paused_accounts (issuer, resource, account_id)
                 VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
                key,
            )?;
        } else {
            tx.execute(
                "DELETE FROM sync_paused_accounts
                 WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3",
                key,
            )?;
        }
        Ok(())
    }

    /// Read the account's upload pause in the caller's database snapshot.
    /// An account with no pause record can dispatch approved work.
    pub fn paused_in(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<bool> {
        Ok(tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM sync_paused_accounts
                WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
             )",
            params![owner.issuer, owner.resource, owner.account_id],
            |row| row.get(0),
        )?)
    }

    /// Commit the complete reviewed choice set, stop revoked delivery dispatch,
    /// and schedule a bounded pass over observations already behind the cursor.
    pub async fn save_policy(
        &self,
        owner: &PolicyOwner,
        expected_revision: i64,
        choices: BTreeMap<String, FolderChoice>,
        authority: SaveAuthority,
        approved_at_ms: i64,
    ) -> Result<PolicySnapshot> {
        let owner = owner.clone();
        self.write(move |tx| {
            Self::save_policy_in(
                tx,
                &owner,
                expected_revision,
                choices,
                &authority,
                approved_at_ms,
            )
        })
        .await
    }

    /// Save policy and update the dispatch fences in the caller's write
    /// transaction. The host can commit its editor selection in the same write.
    /// Roll back the transaction if any part of the write fails.
    pub fn save_policy_in(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        expected_revision: i64,
        choices: BTreeMap<String, FolderChoice>,
        authority: &SaveAuthority,
        approved_at_ms: i64,
    ) -> Result<PolicySnapshot> {
        let previous = PolicyStore::load(tx, owner)?;
        let policy = PolicyStore::save(
            tx,
            owner,
            expected_revision,
            choices,
            authority,
            approved_at_ms,
        )?;
        if policy.revision != expected_revision {
            fence_revoked(tx, owner, &policy)?;
            super::observations::schedule_reevaluation(tx, owner, policy.revision)?;
            if approval_scopes(&previous) == approval_scopes(&policy) {
                tx.execute(
                    "UPDATE sync_source_inventory SET revision = ?2 WHERE owner = ?1 AND revision = ?3",
                    params![serde_json::to_string(owner)?, policy.revision, previous.revision],
                )?;
            }
        }
        Ok(policy)
    }

    /// Read current discovery coverage and owed work in one SQLite snapshot.
    /// Revoked jobs kept for reconciliation do not contribute to any count.
    pub async fn policy_progress(&self, owner: &PolicyOwner) -> Result<SyncProgress> {
        let owner = owner.clone();
        self.read(move |tx| Self::policy_progress_in(tx, &owner))
            .await
    }

    /// Read coverage and owed work beside the host's saved selection. Use the
    /// same read transaction so a reply never mixes different policy revisions.
    pub fn policy_progress_in(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<SyncProgress> {
        let (coverage, routing_pending) = super::observations::coverage(tx, owner)?;
        let counts = Self::outstanding_in(
            tx,
            &super::Service {
                issuer: owner.issuer.clone(),
                resource: owner.resource.clone(),
            },
            &owner.account_id,
        )?;
        let bytes_left = if coverage.is_complete() && counts.measured_uploads == counts.uploads {
            BytesLeft::Exact(counts.measured_bytes)
        } else if counts.measured_uploads > 0 {
            BytesLeft::Measured(counts.measured_bytes)
        } else {
            BytesLeft::Unknown
        };
        Ok(SyncProgress {
            coverage,
            routing_pending,
            sessions_left: usize::try_from(counts.sessions)
                .map_err(|_| PolicyError::InvalidRecord)?,
            uploads_left: usize::try_from(counts.uploads)
                .map_err(|_| PolicyError::InvalidRecord)?,
            bytes_left,
        })
    }
}

fn approval_scopes(policy: &PolicySnapshot) -> std::collections::BTreeSet<&str> {
    policy
        .approvals
        .iter()
        .map(|approval| approval.source_scope.as_str())
        .collect()
}

/// Fence rows before the policy revision commits. Page by immutable capture ID
/// to keep memory bounded while snapshots already held by the worker finish.
fn fence_revoked(tx: &Transaction<'_>, owner: &PolicyOwner, policy: &PolicySnapshot) -> Result<()> {
    let mut last_id = String::new();
    loop {
        let mut select = tx.prepare(
            "SELECT capture_id, selection, evidence
             FROM sync_deliveries LEFT JOIN sync_delivery_policy USING (capture_id)
             WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND capture_id > ?4
               AND state IN ('selected', 'frozen')
             ORDER BY capture_id LIMIT 64",
        )?;
        type Record = (String, Vec<u8>, Option<Vec<u8>>);
        let page: Vec<Record> = select
            .query_map(
                params![owner.issuer, owner.resource, owner.account_id, last_id],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )?
            .collect::<std::result::Result<_, _>>()?;
        if page.is_empty() {
            return Ok(());
        }
        for (id, selection, evidence) in page {
            let delivery = serde_json::from_slice::<Delivery>(&selection);
            let evidence = evidence.and_then(|bytes| serde_json::from_slice(&bytes).ok());
            // An unreadable record cannot keep permission to send after a policy edit.
            let allowed = match (delivery, evidence) {
                (Ok(delivery), Some(evidence)) if delivery.identity.capture_id == id => {
                    permission(tx, policy, &delivery, &evidence)? != RetryPermission::Revoked
                }
                _ => false,
            };
            if !allowed {
                tx.execute(
                    "UPDATE sync_deliveries SET state = ?2, ready_at_ms = 0,
                        activity_key = char(0) || capture_id WHERE capture_id = ?1",
                    params![id, DeliveryState::Revoked.as_str()],
                )?;
            }
            last_id = id;
        }
    }
}

pub(super) fn has_policy(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
) -> std::result::Result<bool, QueueError> {
    let owner = serde_json::to_string(owner).map_err(|_| QueueError::InvalidState)?;
    Ok(tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM cloud_policy_account WHERE owner = ?1
        )",
        [owner],
        |row| row.get(0),
    )?)
}

pub(super) fn owner(delivery: &Delivery) -> PolicyOwner {
    PolicyOwner {
        issuer: delivery.service.issuer.clone(),
        resource: delivery.service.resource.clone(),
        account_id: delivery.identity.account_id.clone(),
    }
}

fn permission(
    tx: &Transaction<'_>,
    policy: &PolicySnapshot,
    delivery: &Delivery,
    evidence: &SourceEvidence,
) -> Result<RetryPermission> {
    let workspace = Workspace {
        owner: owner(delivery),
        id: delivery.identity.destination_id.clone(),
        membership_generation: delivery.membership_generation.clone(),
    };
    if !delivery.approved_folders.is_empty() && delivery.folder_proofs.is_empty() {
        // Standalone callers can check their own folder identities in the adapter.
        return Ok(retry_permission(
            policy,
            &workspace,
            evidence,
            &delivery.approval_ids,
            true,
        ));
    }
    let owner_key = serde_json::to_string(&workspace.owner)?;
    let paths = if delivery.approved_folders.is_empty() {
        None
    } else {
        folder_paths(tx, &owner_key)?
    };
    let cwd_current = paths.as_ref().is_none_or(|paths| {
        !unknown_folder_paths(
            policy,
            paths,
            delivery.folder_proofs.iter(),
            recorded_folder_ids(evidence),
        )
    });
    let mut evidence = evidence.clone();
    let mut available = true;
    if !delivery.live_origins.is_empty() {
        evidence.routes.retain(|route| match route {
            RouteEvidence::OwnedCwd(_) => cwd_current,
            RouteEvidence::LiveCheckoutOrigin { folders, proof } => {
                delivery.live_origins.contains(proof)
                    && paths.as_ref().is_none_or(|paths| {
                        !unknown_folder_paths(
                            policy,
                            paths,
                            live_origin_folders(&delivery.folder_proofs, proof),
                            folders.iter(),
                        )
                    })
            }
            _ => false,
        });
    } else if !delivery.approved_folders.is_empty() {
        evidence
            .routes
            .retain(|route| cwd_current && matches!(route, RouteEvidence::OwnedCwd(_)));
    } else if let Some(cwd) = &delivery.pi_origin_cwd {
        evidence
            .routes
            .retain(|route| matches!(route, RouteEvidence::PiOrigin(..)));
        let paths = folder_paths(tx, &owner_key)?;
        if let Some(paths) =
            paths.filter(|paths| policy.choices.keys().all(|id| paths.contains_key(id)))
        {
            let folders: Vec<_> = policy
                .choices
                .keys()
                .filter(|id| historical_path_is_under(cwd, &paths[*id]))
                .cloned()
                .collect();
            for route in &mut evidence.routes {
                if let RouteEvidence::PiOrigin(folder, _) = route {
                    folder.folders.clone_from(&folders);
                }
            }
        } else {
            available = delivery.pi_origin_revision == Some(policy.revision);
        }
    } else {
        evidence
            .routes
            .retain(|route| matches!(route, RouteEvidence::PiRepositoryAction(..)));
    }
    Ok(retry_permission(
        policy,
        &workspace,
        &evidence,
        &delivery.approval_ids,
        available,
    ))
}

/// A new editor ID can identify an ancestor recorded under its raw directory
/// ID. Do not let that older evidence skip the choice. Let discovery rebuild it.
pub(super) fn unknown_reviewed_folders(
    tx: &Transaction<'_>,
    owner_key: &str,
    policy: &PolicySnapshot,
    proofs: &[FolderProof],
    evidence: &SourceEvidence,
) -> Result<bool> {
    if proofs.is_empty() {
        return Ok(false);
    }
    let Some(paths) = folder_paths(tx, owner_key)? else {
        return Ok(false);
    };
    Ok(unknown_folder_paths(
        policy,
        &paths,
        proofs.iter(),
        recorded_folder_ids(evidence),
    ))
}

fn recorded_folder_ids(evidence: &SourceEvidence) -> impl Iterator<Item = &String> {
    evidence
        .routes
        .iter()
        .filter_map(|route| match route {
            RouteEvidence::OwnedCwd(folder) => Some(&folder.folders),
            RouteEvidence::LiveCheckoutOrigin { folders, .. } => Some(folders),
            _ => None,
        })
        .flatten()
}

/// Recheck policy paths only along the checkout proof used by this origin.
fn live_origin_folders<'a>(
    proofs: &'a [FolderProof],
    origin: &'a LiveOriginProof,
) -> impl Iterator<Item = &'a FolderProof> + Clone {
    proofs.iter().filter(|folder| {
        origin.cwd.starts_with(&folder.path) && folder.path.starts_with(&origin.checkout.path)
    })
}

fn unknown_folder_paths<'a>(
    policy: &PolicySnapshot,
    paths: &BTreeMap<String, PathBuf>,
    proofs: impl Iterator<Item = &'a FolderProof> + Clone,
    ids: impl Iterator<Item = &'a String>,
) -> bool {
    let recorded: std::collections::BTreeSet<_> = ids.collect();
    policy.choices.keys().any(|id| {
        !recorded.contains(id)
            && paths.get(id).is_some_and(|path| {
                proofs.clone().any(|proof| {
                    historical_path_is_under(&proof.path, path)
                        && historical_path_is_under(path, &proof.path)
                })
            })
    })
}

fn folder_paths(
    tx: &Transaction<'_>,
    owner_key: &str,
) -> Result<Option<BTreeMap<String, PathBuf>>> {
    let paths: Option<Vec<u8>> = tx
        .query_row(
            "SELECT paths FROM sync_policy_folder_paths WHERE owner = ?1",
            [owner_key],
            |row| row.get(0),
        )
        .optional()?;
    paths
        .map(|paths| serde_json::from_slice(&paths).map_err(PolicyError::from))
        .transpose()
}

#[cfg(all(test, unix))]
#[path = "../tests/dispatch_integration_tests.rs"]
mod tests;
