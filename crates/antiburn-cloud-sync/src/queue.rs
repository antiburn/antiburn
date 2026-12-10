//! Durable Cloud delivery selection, retry state, and verified receipts.

mod observations;
mod owner;
mod policy;

pub use observations::{SourceCursor, SourceObservation, SourcePage, SourcePageResult};
pub(crate) use owner::{QueueOwner, WorkerOwner};
pub use policy::DispatchGuard;

use antiburn_cloud_capture::{
    AcceptedSourceFingerprint, CaptureIdentity, CaptureState, QueueEntry, ServerStatus,
    SourceLocator,
};
use rusqlite::{Connection, OptionalExtension, Transaction, TransactionBehavior, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    fmt,
    io::{self, Write},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::sync::{Notify, Semaphore};

/// Bound each page a producer can submit to the delivery queue.
pub const MAX_BATCH_DELIVERIES: usize = 64;
/// Bound the serialized locators and routing evidence in one submitted page.
pub const MAX_BATCH_BYTES: usize = 1024 * 1024;
const MAX_DELIVERY_BYTES: usize = 64 * 1024;

/// Closed errors. These values contain no source paths or database contents.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueueError {
    /// A delivery has missing, invalid, or oversized selection data.
    InvalidDelivery,
    /// The same capture ID already has different bindings.
    IdentityConflict,
    /// A durable row does not match the expected state.
    InvalidState,
    /// An I/O, SQLite, or blocking worker failure.
    Unavailable,
    /// Another worker owns the Cloud database, or its name has been replaced.
    OwnerBusy,
}

impl fmt::Display for QueueError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Cloud delivery queue: {self:?}")
    }
}

impl std::error::Error for QueueError {}

impl From<rusqlite::Error> for QueueError {
    fn from(_: rusqlite::Error) -> Self {
        Self::Unavailable
    }
}

type Result<T> = std::result::Result<T, QueueError>;

/// Stable route to the original service. The runtime never redirects a retry
/// to another issuer, API origin, account, destination, or membership.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Service {
    pub issuer: String,
    pub resource: String,
}

/// One selected source activity for one destination. Only a host that has
/// verified the source version, activity evidence, and current approval can
/// submit a delivery. The queue never derives authority from these fields.
#[derive(Clone, Serialize, Deserialize)]
pub struct Delivery {
    pub identity: CaptureIdentity,
    pub service: Service,
    pub membership_generation: Option<String>,
    pub locator: SourceLocator,
    /// Native file generation or measured SQLite digest for reservation and export.
    pub source_version: String,
    /// Stable key for the owned activity. Metadata rewrites keep the same key.
    pub activity_key: String,
    /// Verified activity time in Unix milliseconds. Orders ready claims.
    pub activity_at_ms: i64,
    /// Exact saved rules that matched this activity and destination.
    pub approval_ids: BTreeSet<i64>,
    /// Folder roots that must still match the owned evidence at export.
    pub approved_folders: Vec<PathBuf>,
}

impl Delivery {
    fn encode(&self) -> Result<Vec<u8>> {
        let identity = &self.identity;
        if [
            identity.capture_id.as_str(),
            &identity.account_id,
            &identity.destination_id,
        ]
        .into_iter()
        .any(|value| {
            value.is_empty()
                || value.len() > 128
                || !value
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        }) || identity.source_id.is_empty()
            || identity.source_id.len() > 512
            || identity.source_id.chars().any(char::is_control)
            || !self.locator.location.is_absolute()
            || self.activity_at_ms <= 0
            || self.activity_key.is_empty()
            || self.activity_key.len() > 512
            || self.activity_key.chars().any(char::is_control)
            || self.source_version.is_empty()
            || self.source_version.len() > 512
            || self.approval_ids.is_empty()
            || self.approval_ids.len() > 100
            || self.approval_ids.iter().any(|id| *id <= 0)
            || self.approved_folders.len() > 100
            || self.approved_folders.iter().any(|path| !path.is_absolute())
            || self
                .membership_generation
                .as_ref()
                .is_some_and(|generation| {
                    generation.is_empty()
                        || generation.len() > 256
                        || generation.chars().any(char::is_control)
                })
        {
            return Err(QueueError::InvalidDelivery);
        }
        encode_bounded(self, MAX_DELIVERY_BYTES)
    }
}

/// State for a selected or frozen delivery without exposing the source locator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeliveryState {
    /// Source has not published an immutable manifest to the spool.
    Selected,
    /// The private spool has an immutable manifest and captured bytes.
    Frozen,
    /// SQLite holds the verified integrity receipt and terminal byte counts.
    Accepted,
    /// The source changed before any preparation or reservation could survive.
    /// A fresh selection for this activity can replace this row.
    Stale,
    /// Export or transfer was interrupted and the saved state cannot resume.
    /// The worker keeps any saved bytes and does not retry or replace this row.
    Blocked,
    /// Current policy revoked this work. Only its original request can reconcile.
    Revoked,
    /// An interrupted export must reconcile before it can release saved bytes.
    RecoveryRequired,
    /// The worker saved proof of cancellation or that no request could have sent.
    Cancelled,
}

impl DeliveryState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Frozen => "frozen",
            Self::Accepted => "accepted",
            Self::Stale => "stale",
            Self::Blocked => "blocked",
            Self::Revoked => "revoked",
            Self::RecoveryRequired => "recovery_required",
            Self::Cancelled => "cancelled",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "selected" => Ok(Self::Selected),
            "frozen" => Ok(Self::Frozen),
            "accepted" => Ok(Self::Accepted),
            "stale" => Ok(Self::Stale),
            "blocked" => Ok(Self::Blocked),
            "revoked" => Ok(Self::Revoked),
            "recovery_required" => Ok(Self::RecoveryRequired),
            "cancelled" => Ok(Self::Cancelled),
            _ => Err(QueueError::InvalidState),
        }
    }
}

/// Accepted state commits in one transaction before the worker releases the spool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifiedReceipt {
    pub status: ServerStatus,
    pub fingerprint: AcceptedSourceFingerprint,
    pub required_bytes: u64,
    pub confirmed_bytes: u64,
    pub reused_bytes: u64,
}

/// Safe delivery state as committed in SQLite. An accepted receipt remains
/// queryable after release of the spool record and chunk files.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeliveryStatus {
    pub state: DeliveryState,
    pub receipt: Option<VerifiedReceipt>,
    pub spool_released: bool,
}

/// Lower bounds from the durable queue. Approval coverage determines when
/// these counts and the compressed byte measurement are complete.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Outstanding {
    pub sessions: u64,
    pub uploads: u64,
    pub measured_uploads: u64,
    pub measured_bytes: u64,
}

/// Access the Cloud database through one bounded blocking lane. Only the worker
/// with the spool owner lock changes delivery state. Readers and selection
/// producers can use clones while uploads are in progress.
#[derive(Clone)]
pub struct Queue {
    path: Arc<PathBuf>,
    blocking: Arc<Semaphore>,
    pub(crate) wake: Arc<Notify>,
    pending_activity: Arc<std::sync::Mutex<Option<observations::PendingActivityRead>>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Lane {
    Export,
    Transfer,
}

pub(crate) struct Work {
    pub delivery: Delivery,
    pub state: DeliveryState,
    pub export_started: bool,
    pub failures: u32,
    pub evidence: Option<crate::policy::SourceEvidence>,
}

impl Queue {
    /// Open a new or existing standalone Cloud database. It needs no Desktop
    /// tables. The host supplies a path in its private application data directory.
    pub async fn open(path: PathBuf) -> Result<Self> {
        let queue = Self {
            path: Arc::new(path),
            blocking: Arc::new(Semaphore::new(1)),
            wake: Arc::new(Notify::new()),
            pending_activity: Default::default(),
        };
        queue
            .run::<_, QueueError>(|connection| {
                connection.execute_batch(
                    "PRAGMA journal_mode = WAL;
                     CREATE TABLE IF NOT EXISTS sync_spool (
                         id INTEGER PRIMARY KEY CHECK (id = 1),
                         path TEXT NOT NULL
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS sync_finalization_replays (
                         capture_id TEXT PRIMARY KEY NOT NULL,
                         replays INTEGER NOT NULL
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS sync_spool_identity (
                         id INTEGER PRIMARY KEY CHECK (id = 1),
                         physical_id TEXT NOT NULL
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS sync_destination_retries (
                         issuer TEXT NOT NULL,
                         resource TEXT NOT NULL,
                         account_id TEXT NOT NULL,
                         destination_id TEXT NOT NULL,
                         ready_at_ms INTEGER NOT NULL,
                         PRIMARY KEY (issuer, resource, account_id, destination_id)
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS sync_deliveries (
                         capture_id TEXT PRIMARY KEY NOT NULL,
                         issuer TEXT NOT NULL,
                         resource TEXT NOT NULL,
                         account_id TEXT NOT NULL,
                         destination_id TEXT NOT NULL,
                         source_id TEXT NOT NULL,
                         activity_key TEXT NOT NULL,
                         activity_at_ms INTEGER NOT NULL,
                         selection BLOB NOT NULL,
                         state TEXT NOT NULL DEFAULT 'selected',
                         ready_at_ms INTEGER NOT NULL DEFAULT 0,
                         failures INTEGER NOT NULL DEFAULT 0,
                         export_started INTEGER NOT NULL DEFAULT 0,
                         required_bytes INTEGER,
                         confirmed_bytes INTEGER NOT NULL DEFAULT 0,
                         reused_bytes INTEGER NOT NULL DEFAULT 0,
                         attempt_expires_at_ms INTEGER,
                         receipt BLOB,
                         spool_released INTEGER NOT NULL DEFAULT 0,
                         UNIQUE (issuer, resource, account_id, destination_id, source_id, activity_key)
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS sync_manifest_dispatch (
                         capture_id TEXT PRIMARY KEY NOT NULL,
                         started INTEGER NOT NULL
                     ) STRICT;
                     DROP INDEX IF EXISTS sync_delivery_ready;
                     DROP INDEX IF EXISTS sync_delivery_unreleased;
                     CREATE INDEX IF NOT EXISTS sync_delivery_credit_expiry
                     ON sync_deliveries (attempt_expires_at_ms)
                     WHERE state = 'frozen' AND confirmed_bytes > 0;
                     CREATE INDEX IF NOT EXISTS sync_export_ready
                     ON sync_deliveries (ready_at_ms)
                     WHERE state = 'selected' AND spool_released = 0;
                     CREATE INDEX IF NOT EXISTS sync_transfer_ready
                     ON sync_deliveries (ready_at_ms)
                     WHERE state IN ('accepted', 'frozen', 'revoked', 'recovery_required', 'cancelled')
                       AND spool_released = 0;
                     DROP INDEX IF EXISTS sync_outstanding;
                     CREATE INDEX IF NOT EXISTS sync_outstanding_with_blocked
                     ON sync_deliveries (issuer, resource, account_id, source_id)
                      WHERE state IN ('selected', 'frozen', 'blocked');
                     CREATE INDEX IF NOT EXISTS sync_accepted_activity
                     ON sync_deliveries (
                         issuer, resource, account_id, destination_id, source_id,
                         json_extract(CAST(selection AS TEXT), '$.activity_key')
                     ) WHERE state = 'accepted';",
                )?;
                policy::migrate(connection).map_err(|_| QueueError::Unavailable)?;
                observations::migrate(connection)?;
                Ok(())
            })
            .await?;
        Ok(queue)
    }

    /// Check a previously bound spool before opening its directory.
    pub(crate) async fn check_spool_binding(&self, path: &Path) -> Result<()> {
        let path = path.to_owned();
        self.read(move |tx| {
            let binding: Option<(String, Option<String>)> = tx.query_row(
                "SELECT path, physical_id FROM sync_spool LEFT JOIN sync_spool_identity USING (id)
                 WHERE id = 1",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            ).optional()?;
            if let Some((saved, physical_id)) = binding {
                if path.to_str() != Some(saved.as_str()) {
                    return Err(QueueError::InvalidState);
                }
                if let Some(id) = physical_id {
                    let (device, inode) = owner::named_identity(&path)?;
                    if id != format!("{device}:{inode}") {
                        return Err(QueueError::InvalidState);
                    }
                }
            }
            Ok(())
        })
        .await
    }

    /// Bind the database to the admitted spool path and directory identity.
    pub(crate) async fn bind_spool(&self, path: &Path, (device, inode): (u64, u64)) -> Result<()> {
        let path = path.to_str().ok_or(QueueError::InvalidState)?.to_owned();
        let physical_id = format!("{device}:{inode}");
        self.write(move |transaction| {
            transaction.execute(
                "INSERT INTO sync_spool (id, path) VALUES (1, ?1) ON CONFLICT DO NOTHING",
                [&path],
            )?;
            let saved: String =
                transaction.query_row("SELECT path FROM sync_spool WHERE id = 1", [], |row| {
                    row.get(0)
                })?;
            if saved != path {
                return Err(QueueError::InvalidState);
            }
            transaction.execute(
                "INSERT INTO sync_spool_identity (id, physical_id) VALUES (1, ?1) ON CONFLICT DO NOTHING",
                [&physical_id],
            )?;
            let saved: String = transaction.query_row(
                "SELECT physical_id FROM sync_spool_identity WHERE id = 1",
                [],
                |row| row.get(0),
            )?;
            if saved != physical_id {
                return Err(QueueError::InvalidState);
            }
            Ok(())
        })
        .await
    }

    /// Commit one bounded page of selected deliveries. Repeating the same
    /// activity at a destination creates no second delivery. A different source
    /// version can replace a stale selection with a fresh capture ID. Existing
    /// preparations, reservations, and frozen bytes are never modified.
    pub async fn enqueue(&self, deliveries: Vec<Delivery>) -> Result<usize> {
        self.write(move |transaction| Self::enqueue_in(transaction, deliveries))
            .await
    }

    /// Insert one bounded page in an existing write transaction. A producer can
    /// commit observations, policy revision checks, and its cursor with the page.
    /// Roll back the enclosing transaction on error.
    pub fn enqueue_in(transaction: &Transaction<'_>, deliveries: Vec<Delivery>) -> Result<usize> {
        if deliveries.len() > MAX_BATCH_DELIVERIES {
            return Err(QueueError::InvalidDelivery);
        }
        let mut inserted = 0;
        let mut bytes = 0;
        for delivery in deliveries {
            if delivery.approved_folders.is_empty()
                || policy::has_policy(transaction, &policy::owner(&delivery))?
            {
                return Err(QueueError::InvalidDelivery);
            }
            let selection = delivery.encode()?;
            bytes += selection.len();
            if bytes > MAX_BATCH_BYTES {
                return Err(QueueError::InvalidDelivery);
            }
            let identity = delivery.identity;
            let existing: Option<Vec<u8>> = transaction
                .query_row(
                    "SELECT selection FROM sync_deliveries WHERE capture_id = ?1",
                    [&identity.capture_id],
                    |row| row.get(0),
                )
                .optional()?;
            if let Some(existing) = existing {
                if selection != existing {
                    return Err(QueueError::IdentityConflict);
                }
                continue;
            }
            inserted += transaction.execute(
                    "INSERT INTO sync_deliveries (
                         capture_id, issuer, resource, account_id, destination_id, source_id,
                         activity_key, activity_at_ms, selection
                      ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
                      ON CONFLICT (issuer, resource, account_id, destination_id, source_id, activity_key)
                      DO UPDATE SET capture_id = excluded.capture_id,
                          activity_at_ms = excluded.activity_at_ms,
                          selection = excluded.selection,
                          state = 'selected', ready_at_ms = 0, failures = 0
                      WHERE sync_deliveries.state = 'stale'
                        AND sync_deliveries.export_started = 0
                        AND json_extract(CAST(sync_deliveries.selection AS TEXT), '$.source_version') <> ?10",
                    params![
                        identity.capture_id,
                        delivery.service.issuer,
                        delivery.service.resource,
                        identity.account_id,
                        identity.destination_id,
                        identity.source_id,
                        delivery.activity_key,
                        delivery.activity_at_ms,
                         selection,
                         delivery.source_version,
                    ],
                )?;
        }
        Ok(inserted)
    }

    /// Run a bounded synchronous write in an immediate SQLite transaction.
    /// Wake the worker only after commit. Never call HTTP or await in `work`.
    pub async fn write<T, E>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E>
    where
        T: Send + 'static,
        E: From<QueueError> + Send + 'static,
    {
        let result = self
            .run::<_, E>(move |connection| {
                let transaction = connection
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(QueueError::from)?;
                let result = work(&transaction)?;
                transaction.commit().map_err(QueueError::from)?;
                Ok(result)
            })
            .await?;
        self.wake.notify_one();
        Ok(result)
    }

    /// Read queue and approval data in one SQLite snapshot. Do not write in
    /// `work`. Use [`Self::write`] to apply a revision or commit selections.
    pub async fn read<T, E>(
        &self,
        work: impl FnOnce(&Transaction<'_>) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E>
    where
        T: Send + 'static,
        E: From<QueueError> + Send + 'static,
    {
        self.run::<_, E>(move |connection| {
            retire_expired_credit(connection, now_ms()).map_err(QueueError::from)?;
            let transaction = connection.transaction().map_err(QueueError::from)?;
            work(&transaction)
        })
        .await
    }

    /// Count owed activities across an account's destinations. Count each
    /// provider-scoped session once. Use the same transaction to read approval
    /// coverage. [`Self::read`] retires due credit before opening the snapshot.
    pub fn outstanding_in(
        transaction: &Transaction<'_>,
        service: &Service,
        account_id: &str,
    ) -> Result<Outstanding> {
        Ok(transaction.query_row(
            "SELECT count(DISTINCT source_id), count(*), count(required_bytes),
                    coalesce(sum(required_bytes - confirmed_bytes), 0)
             FROM sync_deliveries
             WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
               AND state IN ('selected', 'frozen', 'blocked')",
            params![service.issuer, service.resource, account_id],
            |row| {
                Ok(Outstanding {
                    sessions: row.get(0)?,
                    uploads: row.get(1)?,
                    measured_uploads: row.get(2)?,
                    measured_bytes: row.get(3)?,
                })
            },
        )?)
    }

    /// Read saved state without acquiring the spool or waiting for network I/O.
    pub async fn status(&self, capture_id: &str) -> Result<Option<DeliveryStatus>> {
        let capture_id = capture_id.to_owned();
        self.run(move |connection| {
            let row: Option<(String, Option<Vec<u8>>, bool)> = connection
                .query_row(
                    "SELECT state, receipt, spool_released FROM sync_deliveries WHERE capture_id = ?1",
                    [&capture_id],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            row.map(|(state, receipt, spool_released)| {
                Ok(DeliveryStatus {
                    state: DeliveryState::parse(&state)?,
                    receipt: receipt
                        .map(|bytes| serde_json::from_slice(&bytes).map_err(|_| QueueError::InvalidState))
                        .transpose()?,
                    spool_released,
                })
            })
            .transpose()
        })
        .await
    }

    /// Select the newest ready delivery across all workspaces. For paused
    /// accounts, select only reconciliation and terminal cleanup. Exclude
    /// current claims and check spool ownership.
    pub(crate) async fn next(
        &self,
        lane: Lane,
        active: [String; 3],
        owner: WorkerOwner,
    ) -> Result<Option<Work>> {
        self.run(move |connection| {
            owner.check()?;
            let now = now_ms();
            retire_expired_credit(connection, now)?;
            let states = match lane {
                Lane::Export => "state = 'selected'",
                Lane::Transfer => "state IN ('accepted', 'frozen', 'revoked', 'recovery_required', 'cancelled')",
            };
            let query = format!(
                "SELECT selection, state, export_started, failures, evidence
                  FROM sync_deliveries LEFT JOIN sync_delivery_policy USING (capture_id)
                  WHERE {states} AND ready_at_ms <= ?1
                    AND capture_id NOT IN (?2, ?3, ?4) AND spool_released = 0
                    AND (state NOT IN ('selected', 'frozen') OR NOT EXISTS (
                        SELECT 1 FROM sync_paused_accounts AS paused
                        WHERE (paused.issuer, paused.resource, paused.account_id) =
                              (sync_deliveries.issuer, sync_deliveries.resource, sync_deliveries.account_id)
                    ))
                    AND (state IN ('accepted', 'cancelled') OR NOT EXISTS (
                        SELECT 1 FROM sync_destination_retries AS retry
                        WHERE (retry.issuer, retry.resource, retry.account_id, retry.destination_id) =
                              (sync_deliveries.issuer, sync_deliveries.resource,
                               sync_deliveries.account_id, sync_deliveries.destination_id)
                          AND retry.ready_at_ms > ?1
                    ))
                 ORDER BY activity_at_ms DESC, source_id, destination_id, issuer, resource, capture_id
                 LIMIT 1"
            );
            type SelectedRow = (Vec<u8>, String, bool, u32, Option<Vec<u8>>);
            let row: Option<SelectedRow> = connection
                .query_row(&query, params![now, active[0], active[1], active[2]], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?, row.get(4)?))
                })
                .optional()?;
            row.map(|(selection, state, export_started, failures, evidence)| {
                Ok(Work {
                    delivery: serde_json::from_slice(&selection).map_err(|_| QueueError::InvalidState)?,
                    state: DeliveryState::parse(&state)?,
                    export_started,
                    failures,
                    evidence: evidence.map(|bytes| serde_json::from_slice(&bytes).map_err(|_| QueueError::InvalidState)).transpose()?,
                })
            })
            .transpose()
        })
        .await
    }

    /// Keep the exact unstarted selection stable until local discard finishes.
    /// The caller holds the spool claim and must not send a request here.
    pub(crate) fn with_unstarted_preparation<T>(
        &self,
        delivery: &Delivery,
        owner: &WorkerOwner,
        discard: impl FnOnce() -> T,
    ) -> Result<T> {
        let mut connection = open(&self.path)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        owner.check()?;
        let unstarted: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM sync_deliveries
                WHERE capture_id = ?1 AND selection = ?2 AND export_started = 0
                  AND state IN ('selected', 'revoked', 'recovery_required', 'cancelled')
            )",
            params![delivery.identity.capture_id, delivery.encode()?],
            |row| row.get(0),
        )?;
        if !unstarted {
            return Err(QueueError::InvalidState);
        }
        Ok(discard())
    }

    /// Run directly on the export worker between spool publication and reserve.
    pub(crate) fn mark_reservation_intent(
        &self,
        delivery: &Delivery,
        reconcile: bool,
        owner: &WorkerOwner,
    ) -> Result<()> {
        let mut connection = open(&self.path)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        owner.check()?;
        expect_one(tx.execute(
            "UPDATE sync_deliveries SET export_started = 1
             WHERE capture_id = ?1 AND selection = ?2
               AND ((?3 AND state IN ('revoked', 'recovery_required')) OR (NOT ?3 AND state = 'selected'))",
            params![delivery.identity.capture_id, delivery.encode()?, reconcile],
        )?)?;
        if !reconcile {
            // The selected row cannot enter transfer until the spool freezes.
            // Keep this proof even if revocation wins before that checkpoint.
            tx.execute(
                "INSERT INTO sync_manifest_dispatch (capture_id, started) VALUES (?1, 0)
                 ON CONFLICT (capture_id) DO NOTHING",
                [&delivery.identity.capture_id],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Charge a recovery turn before replay. A process restart cannot restore
    /// the budget after a request may have reached the service.
    pub(crate) fn claim_finalization_replay(
        &self,
        capture_id: &str,
        limit: u32,
        owner: &WorkerOwner,
    ) -> Result<bool> {
        let mut connection = open(&self.path)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        owner.check()?;
        let permitted = tx.execute(
            "INSERT INTO sync_finalization_replays (capture_id, replays)
             SELECT capture_id, 1 FROM sync_deliveries WHERE capture_id = ?1 AND state = 'frozen'
             ON CONFLICT (capture_id) DO UPDATE SET replays = replays + 1 WHERE replays < ?2",
            params![capture_id, limit],
        )? == 1;
        tx.commit()?;
        Ok(permitted)
    }

    /// Refund this turn only after the adapter proves no replay poll ran.
    pub(crate) fn refund_finalization_replay(
        &self,
        capture_id: &str,
        owner: &WorkerOwner,
    ) -> Result<()> {
        let mut connection = open(&self.path)?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        owner.check()?;
        expect_one(tx.execute(
            "UPDATE sync_finalization_replays SET replays = replays - 1
             WHERE capture_id = ?1 AND replays > 0",
            [capture_id],
        )?)?;
        tx.commit()?;
        Ok(())
    }

    pub(crate) async fn save_entry(
        &self,
        entry: QueueEntry,
        delay: Duration,
        failed: bool,
        owner: WorkerOwner,
    ) -> Result<()> {
        let progress = entry.progress().map_err(|_| QueueError::InvalidState)?;
        let (state, receipt) = match entry.state {
            CaptureState::Queued | CaptureState::AwaitingIntegrity => (DeliveryState::Frozen, None),
            CaptureState::Accepted => {
                let receipt = VerifiedReceipt {
                    fingerprint: entry
                        .accepted_source_fingerprint()
                        .ok_or(QueueError::InvalidState)?,
                    status: entry.server_status.ok_or(QueueError::InvalidState)?,
                    required_bytes: progress.required_transfer_bytes,
                    confirmed_bytes: progress.confirmed_upload_bytes,
                    reused_bytes: progress.reused_bytes,
                };
                (
                    DeliveryState::Accepted,
                    Some(serde_json::to_vec(&receipt).map_err(|_| QueueError::InvalidState)?),
                )
            }
            _ => return Err(QueueError::InvalidState),
        };
        let attempt_deadline = entry.upload_attempt.map(|attempt| {
            let deadline = unix_ms(attempt.expires_at);
            if state != DeliveryState::Accepted && (entry.attempt_retired || deadline <= now_ms()) {
                -deadline - 1
            } else {
                deadline
            }
        });
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            let id = &entry.identity.capture_id;
            if state == DeliveryState::Frozen && !progress.negotiated {
                tx.execute(
                    "INSERT INTO sync_manifest_dispatch (capture_id, started)
                     SELECT capture_id, 0 FROM sync_deliveries WHERE capture_id = ?1 AND state = 'selected'
                     ON CONFLICT (capture_id) DO NOTHING",
                    [id],
                )?;
            }
            let updated = tx.execute(
                "UPDATE sync_deliveries
                 SET state = CASE WHEN state IN ('revoked', 'recovery_required')
                                    AND ?2 != 'accepted' THEN state ELSE ?2 END,
                      receipt = ?3, required_bytes = ?4,
                      confirmed_bytes = CASE
                          WHEN ?2 = 'frozen' AND (?8 < 0 OR attempt_expires_at_ms = -1 - ?8)
                          THEN 0 ELSE ?5 END,
                      reused_bytes = ?6, ready_at_ms = ?7,
                      attempt_expires_at_ms = CASE
                          WHEN ?2 = 'frozen' AND ?8 >= 0 AND attempt_expires_at_ms = -1 - ?8
                          THEN -1 - ?8 ELSE ?8 END,
                     failures = CASE WHEN ?9 THEN min(failures + 1, 20) ELSE 0 END
                 WHERE capture_id = ?1 AND state IN ('selected', 'frozen', 'revoked', 'recovery_required')",
                params![
                     id,
                    state.as_str(),
                    receipt,
                    progress
                        .negotiated
                        .then_some(progress.required_transfer_bytes),
                    progress.confirmed_upload_bytes,
                    progress.reused_bytes,
                    due_at(delay),
                    attempt_deadline,
                    failed,
                ],
            )?;
            expect_one(updated)?;
            if state == DeliveryState::Accepted {
                // A later approval may have selected this activity while this
                // original ID was still reconciling. Keep the old receipt and
                // reconcile any replacement under that replacement's ID.
                tx.execute(
                    "UPDATE sync_deliveries SET state = 'revoked', ready_at_ms = 0,
                         activity_key = char(0) || capture_id
                     WHERE capture_id != ?1 AND state IN ('selected', 'frozen')
                         AND (issuer, resource, account_id, destination_id, source_id, activity_key) = (
                             SELECT issuer, resource, account_id, destination_id, source_id,
                                 json_extract(CAST(selection AS TEXT), '$.activity_key')
                             FROM sync_deliveries WHERE capture_id = ?1
                         )",
                    [id],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Record possible manifest delivery before the first poll. The caller
    /// must commit before sending. Return true if the prior marker was unsent.
    pub(crate) fn mark_manifest_dispatch_in(
        tx: &Transaction<'_>,
        delivery: &Delivery,
    ) -> Result<bool> {
        let was_unsent: bool = tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM sync_manifest_dispatch WHERE capture_id = ?1 AND started = 0
            )",
            [&delivery.identity.capture_id],
            |row| row.get(0),
        )?;
        expect_one(tx.execute(
            "INSERT INTO sync_manifest_dispatch (capture_id, started)
             SELECT capture_id, 1 FROM sync_deliveries
             WHERE capture_id = ?1 AND selection = ?2 AND state = 'frozen'
             ON CONFLICT (capture_id) DO UPDATE SET started = 1",
            params![delivery.identity.capture_id, delivery.encode()?],
        )?)?;
        Ok(was_unsent)
    }

    /// Restore a marker changed by this turn, while the same spool claim
    /// still excludes other transfer turns. Never infer proof for old rows.
    pub(crate) fn restore_unsent_manifest_in(
        tx: &Transaction<'_>,
        delivery: &Delivery,
    ) -> Result<()> {
        expect_one(tx.execute(
            "UPDATE sync_manifest_dispatch SET started = 0
             WHERE capture_id = ?1 AND started = 1",
            [&delivery.identity.capture_id],
        )?)
    }

    /// True only for a new frozen capture with durable proof of no dispatch.
    /// An older row with no marker remains uncertain.
    pub(crate) fn manifest_never_dispatched(
        &self,
        delivery: &Delivery,
        owner: &WorkerOwner,
    ) -> Result<bool> {
        owner.check()?;
        open(&self.path)?
            .query_row(
                "SELECT EXISTS (
                 SELECT 1 FROM sync_manifest_dispatch WHERE capture_id = ?1 AND started = 0
             )",
                [&delivery.identity.capture_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    pub(crate) async fn defer(
        &self,
        capture_id: &str,
        delay: Duration,
        owner: WorkerOwner,
    ) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            expect_one(tx.execute(
                "UPDATE sync_deliveries
                 SET ready_at_ms = ?2, failures = min(failures + 1, 20) WHERE capture_id = ?1",
                params![capture_id, due_at(delay)],
            )?)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    /// Hold future requests for the saved destination, including new selections.
    /// The worker can still release bytes after acceptance or cancellation.
    pub(crate) async fn defer_destination(
        &self,
        capture_id: &str,
        delay: Duration,
        owner: WorkerOwner,
    ) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.write(move |transaction| {
            owner.check()?;
            transaction.execute(
                "DELETE FROM sync_destination_retries WHERE ready_at_ms <= ?1",
                [now_ms()],
            )?;
            expect_one(transaction.execute(
                "INSERT INTO sync_destination_retries
                     (issuer, resource, account_id, destination_id, ready_at_ms)
                 SELECT issuer, resource, account_id, destination_id, ?2
                 FROM sync_deliveries WHERE capture_id = ?1
                 ON CONFLICT (issuer, resource, account_id, destination_id)
                 DO UPDATE SET ready_at_ms = max(ready_at_ms, excluded.ready_at_ms)",
                params![capture_id, due_at(delay)],
            )?)
        })
        .await
    }

    pub(crate) async fn release(&self, capture_id: &str, owner: WorkerOwner) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.write(move |tx| {
            owner.check()?;
            expect_one(tx.execute(
                "UPDATE sync_deliveries SET spool_released = 1
                 WHERE capture_id = ?1 AND state IN ('accepted', 'cancelled')",
                [&capture_id],
            )?)?;
            tx.execute(
                "DELETE FROM sync_finalization_replays WHERE capture_id = ?1",
                [&capture_id],
            )?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn confirm_cancelled(
        &self,
        capture_id: &str,
        owner: WorkerOwner,
    ) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.write(move |tx| {
            owner.check()?;
            let (policy_owner, retry_routing) = tx.query_row(
                "UPDATE sync_deliveries SET state = 'cancelled', ready_at_ms = 0
                 WHERE capture_id = ?1 AND state IN ('revoked', 'recovery_required')
                 RETURNING issuer, resource, account_id, export_started",
                [&capture_id],
                |row| {
                    Ok((
                        crate::policy::PolicyOwner {
                            issuer: row.get(0)?,
                            resource: row.get(1)?,
                            account_id: row.get(2)?,
                        },
                        row.get::<_, bool>(3)?,
                    ))
                },
            )?;
            if retry_routing {
                let policy = crate::policy::PolicyStore::load(tx, &policy_owner)
                    .map_err(|_| QueueError::Unavailable)?;
                if !policy.approvals.is_empty() {
                    observations::schedule_reevaluation(tx, &policy_owner, policy.revision)
                        .map_err(|_| QueueError::Unavailable)?;
                }
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn require_recovery(
        &self,
        capture_id: &str,
        owner: WorkerOwner,
    ) -> Result<()> {
        self.update(
            capture_id,
            owner,
            "UPDATE sync_deliveries
             SET state = CASE WHEN state = 'revoked' THEN state ELSE 'recovery_required' END,
                 ready_at_ms = 0
              WHERE capture_id = ?1 AND state IN ('selected', 'frozen', 'revoked')",
        )
        .await
    }

    /// A dated source page may replace this selection while export checks it.
    /// Leave a newer selection or policy decision in place.
    pub(crate) async fn mark_stale(&self, delivery: Delivery, owner: WorkerOwner) -> Result<()> {
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            tx.execute(
                "UPDATE sync_deliveries SET state = 'stale'
                 WHERE capture_id = ?1 AND selection = ?2
                   AND state = 'selected' AND export_started = 0",
                params![delivery.identity.capture_id, delivery.encode()?],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub(crate) async fn mark_blocked(&self, capture_id: &str, owner: WorkerOwner) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            tx.execute(
                "UPDATE sync_deliveries SET state = 'blocked', confirmed_bytes = 0
                 WHERE capture_id = ?1 AND state IN ('selected', 'frozen')",
                [capture_id],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    async fn update(
        &self,
        capture_id: &str,
        owner: WorkerOwner,
        statement: &'static str,
    ) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            expect_one(tx.execute(statement, [capture_id])?)?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    async fn run<T: Send + 'static, E: From<QueueError> + Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E> {
        self.run_on_database(move |path| {
            let mut connection = open(path).map_err(QueueError::from)?;
            work(&mut connection)
        })
        .await
    }

    async fn run_on_database<T: Send + 'static, E: From<QueueError> + Send + 'static>(
        &self,
        work: impl FnOnce(&Path) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E> {
        let permit = self
            .blocking
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| QueueError::Unavailable)?;
        let path = self.path.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            work(&path)
        })
        .await
        .map_err(|_| QueueError::Unavailable)?
    }
}

fn open(path: &Path) -> rusqlite::Result<Connection> {
    let connection = Connection::open(path)?;
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "synchronous", "FULL")?;
    connection.pragma_update(None, "cache_size", -512)?;
    Ok(connection)
}

/// Keep a retired deadline as `-deadline - 1`. An older checkpoint for the
/// same attempt cannot restore its provisional credit after a clock change.
fn retire_expired_credit(connection: &Connection, now: i64) -> rusqlite::Result<()> {
    const DUE: &str = "state = 'frozen' AND confirmed_bytes > 0
                       AND attempt_expires_at_ms BETWEEN 0 AND ?1";
    let due: bool = connection.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM sync_deliveries WHERE {DUE})"),
        [now],
        |row| row.get(0),
    )?;
    if due {
        connection.execute(
            &format!(
                "UPDATE sync_deliveries
                 SET confirmed_bytes = 0, attempt_expires_at_ms = -attempt_expires_at_ms - 1
                 WHERE {DUE}"
            ),
            [now],
        )?;
    }
    Ok(())
}

fn expect_one(rows: usize) -> Result<()> {
    if rows != 1 {
        return Err(QueueError::InvalidState);
    }
    Ok(())
}

pub(crate) fn now_ms() -> i64 {
    unix_ms(SystemTime::now())
}

fn unix_ms(time: SystemTime) -> i64 {
    i64::try_from(
        time.duration_since(SystemTime::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis(),
    )
    .unwrap_or(i64::MAX)
}

fn due_at(delay: Duration) -> i64 {
    now_ms().saturating_add(i64::try_from(delay.as_millis()).unwrap_or(i64::MAX))
}

/// Stop before an oversized selection or API message can grow the buffer.
pub(crate) fn encode_bounded(value: &impl Serialize, maximum: usize) -> Result<Vec<u8>> {
    try_encode_bounded(value, maximum)
        .map_err(|_| QueueError::InvalidDelivery)?
        .ok_or(QueueError::InvalidDelivery)
}

/// Distinguish the byte limit from an invalid value so source pages can
/// retain activity even when the complete routing evidence does not fit.
fn try_encode_bounded(
    value: &impl Serialize,
    maximum: usize,
) -> std::result::Result<Option<Vec<u8>>, serde_json::Error> {
    struct Buffer(Vec<u8>, usize);
    impl Write for Buffer {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() > self.1 - self.0.len() {
                return Err(io::ErrorKind::FileTooLarge.into());
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut output = Buffer(Vec::new(), maximum);
    match serde_json::to_writer(&mut output, value) {
        Ok(()) => Ok(Some(output.0)),
        Err(error) if error.io_error_kind() == Some(io::ErrorKind::FileTooLarge) => Ok(None),
        Err(error) => Err(error),
    }
}
