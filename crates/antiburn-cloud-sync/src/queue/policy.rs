//! Apply folder policy and dispatch fences to the durable delivery queue.

use super::{Delivery, DeliveryState, Queue, QueueError, open};
use crate::policy::{
    BytesLeft, FolderChoice, PolicyError, PolicyOwner, PolicySnapshot, PolicyStore,
    RetryPermission, SaveAuthority, SourceEvidence, SyncProgress, Workspace, retry_permission,
};
use antiburn_cloud_capture::TransportError;
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use std::collections::BTreeMap;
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
        self.check_owner()?;
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        self.check_in(&tx, delivery)?;
        start()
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
        if permission(&policy, delivery, &evidence) == RetryPermission::Send {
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
            let policy = PolicyStore::load(tx, &owner)?;
            match evidence {
                Some(evidence) => {
                    let evidence = serde_json::from_slice(&evidence)?;
                    Ok(permission(&policy, delivery, &evidence) == RetryPermission::Send)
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
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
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
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        Queue::restore_unsent_manifest_in(&tx, delivery).map_err(|_| TransportError::Offline)?;
        tx.commit().map_err(|_| TransportError::Offline)
    }

    /// Charge one renewal before dispatch and return the previous send time.
    /// Keep the charge if a request may have reached the service.
    pub(crate) fn permit_renewal(
        &self,
        delivery: &Delivery,
        attempt: Option<&str>,
    ) -> std::result::Result<Option<i64>, TransportError> {
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        let id = &delivery.identity.capture_id;
        let attempt = attempt.unwrap_or("legacy");
        let previous_send = tx
            .query_row(
                "SELECT last_sent_at_ms FROM sync_transfer_replays
                 WHERE capture_id = ?1 AND attempt = ?2 AND operation = 'renew'",
                params![id, attempt],
                |row| row.get(0),
            )
            .optional()
            .map_err(|_| TransportError::Offline)?;
        let changed = tx.execute(
            "INSERT INTO sync_transfer_replays (capture_id, attempt, operation, sent, last_sent_at_ms)
             VALUES (?1, ?2, 'renew', 1, ?3)
             ON CONFLICT (capture_id, attempt, operation) DO UPDATE
             SET sent = sent + 1, last_sent_at_ms = excluded.last_sent_at_ms
             WHERE sent < 8",
            params![id, attempt, super::now_ms()],
        ).map_err(|_| TransportError::Offline)?;
        if changed == 0 {
            return Err(TransportError::Backpressure);
        }
        tx.commit().map_err(|_| TransportError::Offline)?;
        Ok(previous_send)
    }

    /// Restore the prior allowance only if the adapter did not poll the renewal.
    /// The adapter still holds its exclusive claim on the capture.
    pub(crate) fn refund_renewal(
        &self,
        delivery: &Delivery,
        attempt: Option<&str>,
        previous_send: Option<i64>,
    ) -> std::result::Result<(), TransportError> {
        let mut connection = open(&self.queue.path).map_err(|_| TransportError::Offline)?;
        let tx = connection
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| TransportError::Offline)?;
        self.check_owner()?;
        let id = &delivery.identity.capture_id;
        let attempt = attempt.unwrap_or("legacy");
        let changed = match previous_send {
            Some(previous_send) => tx.execute(
                "UPDATE sync_transfer_replays SET sent = sent - 1, last_sent_at_ms = ?3
                 WHERE capture_id = ?1 AND attempt = ?2 AND operation = 'renew' AND sent > 1",
                params![id, attempt, previous_send],
            ),
            None => tx.execute(
                "DELETE FROM sync_transfer_replays
                 WHERE capture_id = ?1 AND attempt = ?2 AND operation = 'renew' AND sent = 1",
                params![id, attempt],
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
        let coverage = super::observations::coverage(tx, owner)?;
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
            let delivery: Delivery = serde_json::from_slice(&selection)?;
            let allowed = match evidence {
                Some(evidence) => {
                    let evidence = serde_json::from_slice(&evidence)?;
                    permission(policy, &delivery, &evidence) == RetryPermission::Send
                }
                None => false,
            };
            if !allowed || accepted_activity_delivery(tx, &delivery)? {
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
    policy: &PolicySnapshot,
    delivery: &Delivery,
    evidence: &SourceEvidence,
) -> RetryPermission {
    let pinned_pi = delivery.approved_folders.is_empty();
    if pinned_pi && delivery.locator.format != antiburn_cloud_capture::CaptureSourceKind::PiJsonl {
        return RetryPermission::Revoked;
    }
    // Older selections saved routes that their export did not check. Apply
    // the same route limit before they can start another content request.
    let evidence = super::observations::export_evidence(evidence, pinned_pi);
    let workspace = Workspace {
        owner: owner(delivery),
        id: delivery.identity.destination_id.clone(),
        membership_generation: delivery.membership_generation.clone(),
    };
    retry_permission(policy, &workspace, &evidence, &delivery.approval_ids, true)
}

#[cfg(all(test, unix))]
#[path = "../tests/dispatch_integration_tests.rs"]
mod tests;
