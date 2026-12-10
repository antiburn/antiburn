//! Durable Cloud delivery selection, retry state, and verified receipts.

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
    sync::{Arc, Mutex},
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
            || self.source_version.is_empty()
            || self.source_version.len() > 512
            || self.approval_ids.is_empty()
            || self.approval_ids.len() > 100
            || self.approval_ids.iter().any(|id| *id <= 0)
            || self.approved_folders.is_empty()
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
        let mut bytes = DeliveryBuffer(Vec::new());
        serde_json::to_writer(&mut bytes, self).map_err(|_| QueueError::InvalidDelivery)?;
        Ok(bytes.0)
    }
}

struct DeliveryBuffer(Vec<u8>);

impl Write for DeliveryBuffer {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        if bytes.len() > MAX_DELIVERY_BYTES - self.0.len() {
            return Err(io::ErrorKind::InvalidData.into());
        }
        self.0.write(bytes)
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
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
}

impl DeliveryState {
    fn as_str(self) -> &'static str {
        match self {
            Self::Selected => "selected",
            Self::Frozen => "frozen",
            Self::Accepted => "accepted",
            Self::Stale => "stale",
            Self::Blocked => "blocked",
        }
    }

    fn parse(value: &str) -> Result<Self> {
        match value {
            "selected" => Ok(Self::Selected),
            "frozen" => Ok(Self::Frozen),
            "accepted" => Ok(Self::Accepted),
            "stale" => Ok(Self::Stale),
            "blocked" => Ok(Self::Blocked),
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
    database: Arc<Mutex<()>>,
    pub(crate) wake: Arc<Notify>,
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
}

impl Queue {
    /// Open a new or existing standalone Cloud database. It needs no Desktop
    /// tables. The host supplies a path in its private application data directory.
    pub async fn open(path: PathBuf) -> Result<Self> {
        let queue = Self {
            path: Arc::new(path),
            blocking: Arc::new(Semaphore::new(1)),
            database: Arc::default(),
            wake: Arc::new(Notify::new()),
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
                      CREATE INDEX IF NOT EXISTS sync_delivery_unreleased
                      ON sync_deliveries (
                          state, activity_at_ms DESC, source_id, destination_id, issuer, resource, capture_id
                      ) WHERE spool_released = 0;
                      CREATE INDEX IF NOT EXISTS sync_delivery_credit_expiry
                      ON sync_deliveries (attempt_expires_at_ms)
                      WHERE state = 'frozen' AND confirmed_bytes > 0;
                      DROP INDEX IF EXISTS sync_delivery_ready;",
                )?;
                Ok(())
            })
            .await?;
        Ok(queue)
    }

    /// Require the same spool path on every worker start for this database.
    pub(crate) async fn bind_spool(&self, path: &Path) -> Result<()> {
        let path = path.to_str().ok_or(QueueError::InvalidState)?.to_owned();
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

    /// Select the newest ready delivery across all workspaces. The worker
    /// excludes its current claims and holds one spool owner lock.
    pub(crate) async fn next(&self, lane: Lane, active: [String; 2]) -> Result<Option<Work>> {
        self.run(move |connection| {
            let now = now_ms();
            retire_expired_credit(connection, now)?;
            let states = match lane {
                Lane::Export => "'selected'",
                Lane::Transfer => "'accepted', 'frozen'",
            };
            let query = format!(
                "SELECT selection, state, export_started, failures
                 FROM sync_deliveries AS delivery
                 WHERE state IN ({states}) AND ready_at_ms <= ?1
                   AND capture_id NOT IN (?2, ?3) AND spool_released = 0
                   AND (state = 'accepted' OR NOT EXISTS (
                       SELECT 1 FROM sync_destination_retries AS retry
                       WHERE retry.issuer = delivery.issuer AND retry.resource = delivery.resource
                         AND retry.account_id = delivery.account_id
                         AND retry.destination_id = delivery.destination_id AND retry.ready_at_ms > ?1
                   ))
                 ORDER BY activity_at_ms DESC, source_id, destination_id, issuer, resource, capture_id
                 LIMIT 1"
            );
            let row: Option<(Vec<u8>, String, bool, u32)> = connection
                .query_row(&query, params![now, active[0], active[1]], |row| {
                    Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
                })
                .optional()?;
            row.map(|(selection, state, export_started, failures)| {
                Ok(Work {
                    delivery: serde_json::from_slice(&selection).map_err(|_| QueueError::InvalidState)?,
                    state: DeliveryState::parse(&state)?,
                    export_started,
                    failures,
                })
            })
            .transpose()
        })
        .await
    }

    /// Run directly on the export worker between spool publication and reserve.
    pub(crate) fn mark_reservation_intent(&self, capture_id: &str) -> Result<()> {
        self.run_blocking(|connection| {
            expect_one(connection.execute(
                "UPDATE sync_deliveries SET export_started = 1 WHERE capture_id = ?1 AND state = 'selected'",
                [capture_id],
            )?)
        })
    }

    /// Charge a recovery turn before replay. A process restart cannot restore
    /// the budget after a request may have reached the service.
    pub(crate) fn claim_finalization_replay(&self, capture_id: &str, limit: u32) -> Result<bool> {
        self.run_blocking(|connection| {
            Ok(connection.execute(
                "INSERT INTO sync_finalization_replays (capture_id, replays) VALUES (?1, 1)
                 ON CONFLICT (capture_id) DO UPDATE SET replays = replays + 1 WHERE replays < ?2",
                params![capture_id, limit],
            )? == 1)
        })
    }

    pub(crate) async fn save_entry(
        &self,
        entry: QueueEntry,
        delay: Duration,
        failed: bool,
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
            let updated = connection.execute(
                "UPDATE sync_deliveries
                  SET state = ?2, receipt = ?3, required_bytes = ?4,
                      confirmed_bytes = CASE
                          WHEN ?2 = 'frozen' AND (?8 < 0 OR attempt_expires_at_ms = -1 - ?8)
                          THEN 0 ELSE ?5 END,
                      reused_bytes = ?6, ready_at_ms = ?7,
                      attempt_expires_at_ms = CASE
                          WHEN ?2 = 'frozen' AND ?8 >= 0 AND attempt_expires_at_ms = -1 - ?8
                          THEN -1 - ?8 ELSE ?8 END,
                     failures = CASE WHEN ?9 THEN min(failures + 1, 20) ELSE 0 END
                 WHERE capture_id = ?1 AND state IN ('selected', 'frozen')",
                params![
                    entry.identity.capture_id,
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
            expect_one(updated)
        })
        .await
    }

    pub(crate) async fn defer(&self, capture_id: &str, delay: Duration) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.run(move |connection| {
            expect_one(connection.execute(
                "UPDATE sync_deliveries
                 SET ready_at_ms = ?2, failures = min(failures + 1, 20) WHERE capture_id = ?1",
                params![capture_id, due_at(delay)],
            )?)
        })
        .await
    }

    /// Hold future requests for the saved destination, including new selections.
    /// Accepted spool entries can still release locally.
    pub(crate) async fn defer_destination(&self, capture_id: &str, delay: Duration) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.write(move |transaction| {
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

    pub(crate) async fn release(&self, capture_id: &str) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.write(move |tx| {
            expect_one(tx.execute(
                "UPDATE sync_deliveries SET spool_released = 1
                 WHERE capture_id = ?1 AND state = 'accepted'",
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

    pub(crate) async fn mark_stale(&self, capture_id: &str) -> Result<()> {
        self.update(
            capture_id,
            "UPDATE sync_deliveries SET state = 'stale'
             WHERE capture_id = ?1 AND state = 'selected' AND export_started = 0",
        )
        .await
    }

    pub(crate) async fn mark_blocked(&self, capture_id: &str) -> Result<()> {
        self.update(
            capture_id,
            "UPDATE sync_deliveries SET state = 'blocked', confirmed_bytes = 0
             WHERE capture_id = ?1 AND state IN ('selected', 'frozen')",
        )
        .await
    }

    async fn update(&self, capture_id: &str, statement: &'static str) -> Result<()> {
        let capture_id = capture_id.to_owned();
        self.run(move |connection| expect_one(connection.execute(statement, [capture_id])?))
            .await
    }

    async fn run<T: Send + 'static, E: From<QueueError> + Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E> {
        let permit = self
            .blocking
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| QueueError::Unavailable)?;
        let queue = self.clone();
        tokio::task::spawn_blocking(move || {
            let _permit = permit;
            queue.run_blocking(work)
        })
        .await
        .map_err(|_| QueueError::Unavailable)?
    }

    /// Share the queue lock with capture checkpoints already on blocking workers.
    /// Take it only after the blocking task starts.
    fn run_blocking<T, E: From<QueueError>>(
        &self,
        work: impl FnOnce(&mut Connection) -> std::result::Result<T, E>,
    ) -> std::result::Result<T, E> {
        let _lock = self.database.lock().map_err(|_| QueueError::Unavailable)?;
        let mut connection = open(&self.path)?;
        work(&mut connection)
    }
}

fn open(path: &Path) -> Result<Connection> {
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

fn now_ms() -> i64 {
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
