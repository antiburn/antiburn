//! Apply folder policy and dispatch fences to the durable delivery queue.

use super::{Delivery, DeliveryState, FolderProof, LiveOriginProof, Queue, QueueError, open};
use crate::policy::{
    BytesLeft, FolderChoice, PolicyError, PolicyOwner, PolicySnapshot, PolicyStore,
    RetryPermission, RouteEvidence, SaveAuthority, SourceEvidence, SyncProgress, Workspace,
    historical_path_is_under, retry_permission, route_paths_equal,
};
use antiburn_cloud_capture::TransportError;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::{BTreeMap, BTreeSet};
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
    status_only: bool,
}

/// The row before and after charging one recovery request. The count can
/// stay at eight when the charge updates only the next retry time.
pub(crate) struct RecoveryCharge {
    previous: Option<(i64, i64)>,
    charged: (i64, i64),
}

impl DispatchGuard {
    /// True only for a revoked delivery. The adapter may only reconcile the
    /// saved reservation, read its status, or request its cancellation.
    pub fn is_reconciliation(&self) -> bool {
        self.reconcile
    }

    /// Read an existing plan's receipt while the current route cannot send.
    /// Keep the normal queue fence, including pause and approval checks.
    pub(crate) fn for_saved_status(mut self) -> Self {
        self.status_only = true;
        self
    }

    /// A status probe can read its exact plan and cannot renew or register it.
    pub fn is_status_only(&self) -> bool {
        self.status_only
    }

    /// Validate the saved destination, selection, and current approval.
    /// Stop normal work if the account is paused on this device.
    pub fn check(&self, delivery: &Delivery) -> std::result::Result<(), TransportError> {
        self.check_owner()?;
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction()
            .map_err(|_| TransportError::Offline)?;
        self.check_in(&tx, delivery)
    }

    /// Yield to newer waiting work. The other slot already owns its transfer.
    pub(crate) fn still_first(
        &self,
        delivery: &Delivery,
        other_transfer: Option<String>,
    ) -> std::result::Result<bool, TransportError> {
        self.check_owner()?;
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction()
            .map_err(|_| TransportError::Offline)?;
        self.check_in(&tx, delivery)?;
        let active = [
            other_transfer.unwrap_or_default(),
            String::new(),
            String::new(),
        ];
        let (first, _) = super::Lane::Transfer
            .next_id(&tx, super::now_ms(), &active, None)
            .map_err(|_| TransportError::Offline)?;
        Ok(first.as_ref() == Some(&delivery.identity.capture_id))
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
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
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
    /// The caller checks and passes the file generation to the spool before reserve.
    pub(crate) fn verify_pi_route(
        &self,
        delivery: &Delivery,
        read: &antiburn_cloud_capture::routing::RoutingEvidence,
    ) -> std::result::Result<(), TransportError> {
        if delivery
            .pi_origin_cwd
            .as_ref()
            .is_some_and(|cwd| cwd != &read.recorded_cwd)
        {
            return Err(TransportError::Unauthorized);
        }
        self.check_owner()?;
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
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
        let policy = PolicyStore::load_for_scope(&tx, &owner(delivery), &evidence.source_scope)
            .map_err(|_| TransportError::Offline)?;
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
            if !matches!(state.as_str(), "selected" | "frozen")
                || prior_activity_delivery(tx, delivery)?
            {
                return Ok(false);
            }
            let owner = owner(delivery);
            if Queue::paused_in(tx, &owner)? {
                return Ok(false);
            }
            match evidence {
                Some(evidence) => {
                    let evidence: SourceEvidence = serde_json::from_slice(&evidence)?;
                    let policy = PolicyStore::load_for_scope(tx, &owner, &evidence.source_scope)?;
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

    /// Commit possible manifest dispatch after authorization and before the
    /// first poll. Admission checks the queue again after this commit. A stop
    /// between this commit and the first poll or a proved-unsent refund leaves
    /// delivery uncertain. Committing after the poll could lose a real send.
    pub(crate) fn mark_manifest_dispatch(
        &self,
        delivery: &Delivery,
    ) -> std::result::Result<bool, TransportError> {
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        self.check_in(&tx, delivery)?;
        let was_unsent =
            Queue::mark_manifest_dispatch_in(&tx, delivery).map_err(|_| TransportError::Offline)?;
        tx.commit().map_err(|_| TransportError::Offline)?;
        Ok(was_unsent)
    }

    /// Restore prior proof after a pre-poll denial. Revocation does not prevent
    /// this update because the exclusive spool claim still covers the capture.
    pub(crate) fn restore_unsent_manifest(
        &self,
        delivery: &Delivery,
    ) -> std::result::Result<(), TransportError> {
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        Queue::restore_unsent_manifest_in(&tx, delivery).map_err(|_| TransportError::Offline)?;
        tx.commit().map_err(|_| TransportError::Offline)
    }

    /// Space recovery sends for the saved attempt. After eight sends, allow
    /// one send per five minutes. Commit the charge before dispatch.
    pub(crate) fn permit_recovery(
        &self,
        delivery: &Delivery,
        attempt: Option<&str>,
        operation: &str,
    ) -> std::result::Result<RecoveryCharge, TransportError> {
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        let id = &delivery.identity.capture_id;
        let attempt = attempt.unwrap_or("legacy");
        let previous = tx
            .query_row(
                "SELECT sent, last_sent_at_ms FROM sync_transfer_replays
                 WHERE capture_id = ?1 AND attempt = ?2 AND operation = ?3",
                params![id, attempt, operation],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|_| TransportError::Offline)?;
        let charged = tx
            .query_row(
                "INSERT INTO sync_transfer_replays (capture_id, attempt, operation, sent, last_sent_at_ms)
                 VALUES (?1, ?2, ?3, 1, ?4)
                 ON CONFLICT (capture_id, attempt, operation) DO UPDATE
                 SET sent = min(sent + 1, 8), last_sent_at_ms = excluded.last_sent_at_ms
                 WHERE last_sent_at_ms + CASE
                           WHEN sent >= 8 THEN 300000 ELSE 2000 << (sent - 1)
                        END <= ?4
                 RETURNING sent, last_sent_at_ms",
                params![id, attempt, operation, super::now_ms()],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()
            .map_err(|_| TransportError::Offline)?
            .ok_or(TransportError::Backpressure)?;
        tx.commit().map_err(|_| TransportError::Offline)?;
        Ok(RecoveryCharge { previous, charged })
    }

    /// Restore the prior retry state only if the adapter did not poll the request.
    /// The adapter still holds its exclusive claim on the capture.
    pub(crate) fn refund_recovery(
        &self,
        delivery: &Delivery,
        attempt: Option<&str>,
        operation: &str,
        charge: RecoveryCharge,
    ) -> std::result::Result<(), TransportError> {
        let mut connection = open(&self.queue).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        let id = &delivery.identity.capture_id;
        let attempt = attempt.unwrap_or("legacy");
        let (charged_count, charged_at) = charge.charged;
        let changed = match charge.previous {
            Some((previous_count, previous_at)) => tx.execute(
                "UPDATE sync_transfer_replays SET sent = ?6, last_sent_at_ms = ?7
                 WHERE capture_id = ?1 AND attempt = ?2 AND operation = ?3
                   AND sent = ?4 AND last_sent_at_ms = ?5",
                params![
                    id,
                    attempt,
                    operation,
                    charged_count,
                    charged_at,
                    previous_count,
                    previous_at
                ],
            ),
            None => tx.execute(
                "DELETE FROM sync_transfer_replays
                 WHERE capture_id = ?1 AND attempt = ?2 AND operation = ?3
                   AND sent = ?4 AND last_sent_at_ms = ?5",
                params![id, attempt, operation, charged_count, charged_at],
            ),
        }
        .map_err(|_| TransportError::Offline)?;
        if changed != 1 {
            return Err(TransportError::Offline);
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
        let evidence: Vec<u8> = tx.query_row(
            "SELECT evidence FROM sync_delivery_policy WHERE capture_id = ?1",
            [&delivery.identity.capture_id],
            |row| row.get(0),
        )?;
        let mut evidence: SourceEvidence = serde_json::from_slice(&evidence)?;
        let policy = PolicyStore::load_for_scope(tx, &owner(delivery), &evidence.source_scope)?;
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
            status_only: false,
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

    /// Attach verified stores to existing folder rules. The host must verify
    /// store identities, folder access and live memberships before this write.
    /// Roll back on error. Returns choices without grants. Read each store's
    /// grants separately. A new store never moves the backfill cutoff.
    pub fn extend_folder_scopes_in(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        revision: i64,
        folders: &BTreeMap<String, Workspace>,
        scopes: &BTreeSet<String>,
    ) -> Result<PolicySnapshot> {
        if Self::paused_in(tx, owner)? {
            return Err(PolicyError::UnavailableChoice);
        }
        let updated = PolicyStore::extend_scopes(tx, owner, revision, folders, scopes)?;
        if updated.revision != revision {
            // No old grant changed. Saved evidence can gain a new destination.
            super::observations::schedule_reevaluation(tx, owner, updated.revision)?;
        }
        Ok(updated)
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

    /// Check whether the scheduler can reevaluate saved observations now.
    /// Staged source pages require the Desktop scan and may be waiting for access.
    pub fn routing_ready_in(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<bool> {
        let key = serde_json::to_string(owner)?;
        Ok(tx.query_row(
            "SELECT EXISTS (SELECT 1 FROM sync_policy_reevaluation WHERE owner = ?1)",
            [key],
            |row| row.get(0),
        )?)
    }
}

fn approval_scopes(policy: &PolicySnapshot) -> std::collections::BTreeSet<&str> {
    policy
        .approvals
        .iter()
        .map(|approval| approval.source_scope.as_str())
        .collect()
}

/// At worker startup, fence deliveries that an older build kept active on
/// authority that cannot support their saved export path.
pub(super) fn fence_legacy_export_routes(tx: &Transaction<'_>) -> Result<()> {
    let mut statement = tx.prepare("SELECT owner FROM cloud_policy_account")?;
    let mut rows = statement.query([])?;
    while let Some(row) = rows.next()? {
        let key: String = row.get(0)?;
        let owner = serde_json::from_str(&key)?;
        fence_revoked(tx, &owner, &PolicyStore::load(tx, &owner)?)?;
    }
    Ok(())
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
                        && !accepted_activity_delivery(tx, &delivery)?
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

/// Block another capture for this activity if Cloud already accepted it or
/// a revoked capture can still accept a request.
pub(super) fn prior_activity_delivery(tx: &Transaction<'_>, delivery: &Delivery) -> Result<bool> {
    if accepted_activity_delivery(tx, delivery)? {
        return Ok(true);
    }
    // Revocation can replace the queue key. Prefer the key in the saved
    // selection when it is readable.
    Ok(tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM sync_deliveries
             WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
               AND destination_id = ?4 AND source_id = ?5 AND capture_id != ?7
               AND state = 'revoked' AND export_started = 1
               AND coalesce(
                   CASE WHEN json_valid(CAST(selection AS TEXT))
                        THEN json_extract(CAST(selection AS TEXT), '$.activity_key')
                   END,
                   activity_key
               ) = ?6
         )",
        params![
            delivery.service.issuer,
            delivery.service.resource,
            delivery.identity.account_id,
            delivery.identity.destination_id,
            delivery.identity.source_id,
            delivery.activity_key,
            delivery.identity.capture_id,
        ],
        |row| row.get(0),
    )?)
}

/// Check accepted history separately so SQLite can use its partial index.
fn accepted_activity_delivery(tx: &Transaction<'_>, delivery: &Delivery) -> Result<bool> {
    Ok(tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM sync_deliveries
             WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
               AND destination_id = ?4 AND source_id = ?5 AND capture_id != ?7
               AND state = 'accepted'
               AND json_extract(CAST(selection AS TEXT), '$.activity_key') = ?6
         )",
        params![
            delivery.service.issuer,
            delivery.service.resource,
            delivery.identity.account_id,
            delivery.identity.destination_id,
            delivery.identity.source_id,
            delivery.activity_key,
            delivery.identity.capture_id,
        ],
        |row| row.get(0),
    )?)
}

fn permission(
    tx: &Transaction<'_>,
    policy: &PolicySnapshot,
    delivery: &Delivery,
    evidence: &SourceEvidence,
) -> Result<RetryPermission> {
    let pinned_pi = delivery.approved_folders.is_empty();
    if pinned_pi && delivery.locator.format != antiburn_cloud_capture::CaptureSourceKind::PiJsonl {
        return Ok(RetryPermission::Revoked);
    }
    let workspace = Workspace {
        owner: owner(delivery),
        id: delivery.identity.destination_id.clone(),
        membership_generation: delivery.membership_generation.clone(),
    };
    if !delivery.approved_folders.is_empty() && delivery.folder_proofs.is_empty() {
        // A standalone folder export can recheck its CWD, but it has no
        // checkout proof that can authorize an origin grant.
        let mut evidence = evidence.clone();
        evidence.routes.retain_mut(|route| {
            if let RouteEvidence::OwnedCwd(folder) = route {
                folder.checkout_origin = None;
                true
            } else {
                false
            }
        });
        return Ok(retry_permission(
            policy,
            &workspace,
            &evidence,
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
    for route in &mut evidence.routes {
        if let RouteEvidence::OwnedCwd(folder) = route {
            folder.checkout_origin = None;
        }
    }
    Ok(retry_permission(
        policy,
        &workspace,
        &evidence,
        &delivery.approval_ids,
        available,
    ))
}

/// A reviewed ancestor can have an older editor ID. Require evidence for the
/// current choice at that location before routing a cached observation.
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
    proofs
        .iter()
        .filter(|folder| origin.includes_path(&folder.path))
}

fn unknown_folder_paths<'a>(
    policy: &PolicySnapshot,
    paths: &BTreeMap<String, PathBuf>,
    mut proofs: impl Iterator<Item = &'a FolderProof>,
    ids: impl Iterator<Item = &'a String>,
) -> bool {
    let recorded: std::collections::BTreeSet<_> = ids.collect();
    proofs.any(|proof| {
        let mut choices = policy.choices.values().filter(|choice| {
            paths
                .get(&choice.id)
                .is_some_and(|path| route_paths_equal(&proof.path, path))
        });
        let Some(first) = choices.next() else {
            return false;
        };
        // An equivalent legacy row needs no second grant. A conflicting row
        // cannot supply authority, even if both IDs occur in cached evidence.
        let mut known = recorded.contains(&first.id);
        for choice in choices {
            if choice.decision != first.decision {
                return true;
            }
            known |= recorded.contains(&choice.id);
        }
        !known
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
