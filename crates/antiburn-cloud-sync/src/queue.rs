//! Durable Cloud delivery selection, retry state, and verified receipts.

mod lookup;
mod observations;
mod owner;
mod policy;

pub use crate::policy::{FolderProof, LiveOriginProof};
pub use lookup::LookupAcceptance;
pub use observations::{SourceCursor, SourceObservation, SourcePage, SourcePageResult};
pub(crate) use owner::{QueueOwner, WorkerOwner};
pub use policy::DispatchGuard;

use crate::runtime::{DeliveryActivity, SyncObserver};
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
use tokio::sync::{Notify, Semaphore, watch};

const CLOUD_WAIT_MIN_MS: i64 = 5_000;

/// Acquire the shared Desktop writer on a blocking thread. Retry only before
/// reading a revision or applying a choice. Never replay a commit. Bound the
/// wait so a persistent lock still lets the user leave setup.
pub fn begin_desktop_write(connection: &mut Connection) -> rusqlite::Result<Transaction<'_>> {
    let started = std::time::Instant::now();
    for delay in [50, 150, 350] {
        // The exclusive borrow above rules out nested transactions. Borrow
        // immutably here so a failed BEGIN can release its borrow and retry.
        match Transaction::new_unchecked(connection, TransactionBehavior::Immediate) {
            Err(error)
                if matches!(
                    error.sqlite_error_code(),
                    Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
                ) =>
            {
                // The connection's busy handler can already have waited five
                // seconds. Allow one more such wait, not four in succession.
                if started.elapsed() >= Duration::from_secs(6) {
                    return Err(error);
                }
                std::thread::sleep(Duration::from_millis(delay));
            }
            result => return result,
        }
    }
    Transaction::new_unchecked(connection, TransactionBehavior::Immediate)
}

/// Bound each page a producer can submit to the delivery queue.
pub const MAX_BATCH_DELIVERIES: usize = 64;
/// Bound the serialized locators and routing evidence in one submitted page.
pub const MAX_BATCH_BYTES: usize = 1024 * 1024;
const MAX_DELIVERY_BYTES: usize = 64 * 1024;
// Advance only when the reader can recover previously absent checkout data.
const CHECKOUT_SCAN_VERSION: u32 = 2;
const MALFORMED_WORK_RETRY: Duration = Duration::from_secs(300);

#[cfg(test)]
pub(crate) static DATABASE_OPENS: std::sync::atomic::AtomicUsize =
    std::sync::atomic::AtomicUsize::new(0);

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
    /// Key for the owned activity and any selected title observation.
    pub activity_key: String,
    /// Verified activity time in Unix milliseconds. Orders ready claims.
    pub activity_at_ms: i64,
    /// Exact saved rules that matched this activity and destination.
    pub approval_ids: BTreeSet<i64>,
    /// Folder roots that must still match the owned evidence at export.
    pub approved_folders: Vec<PathBuf>,
    /// Full sorted CWD set used to route this version. Older selections may
    /// lack this proof. Hosts can require it before dispatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_cwds: Option<Vec<PathBuf>>,
    /// Exact live directories and checkout boundaries behind the saved routes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub folder_proofs: Vec<FolderProof>,
    /// Live origin routes that the host verifies again before content dispatch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub live_origins: Vec<LiveOriginProof>,
    /// The missing recorded directory for a historical Pi origin route.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_origin_cwd: Option<PathBuf>,
    /// Policy revision used by the observation. A host without saved folder
    /// paths can reuse this proof only within that revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pi_origin_revision: Option<i64>,
}

const MAX_FOLDER_PROOFS: usize = 128;

fn valid_folder_proofs(proofs: &[FolderProof]) -> bool {
    proofs.len() <= MAX_FOLDER_PROOFS
        && proofs.iter().all(|proof| {
            proof.path.is_absolute()
                && !proof.directory_id.is_empty()
                && proof.directory_id.len() <= 128
        })
}

fn valid_recorded_cwds(paths: &[PathBuf]) -> bool {
    paths.len() <= 256
        && paths.iter().all(|path| path.is_absolute())
        && paths.windows(2).all(|pair| pair[0] < pair[1])
}

impl Delivery {
    /// A checkout review reuses the original provider activity digest.
    pub(crate) fn checkout_review(&self) -> Option<(&str, &str)> {
        let (activity, review) = self.activity_key.rsplit_once(":checkout-v")?;
        let (version, accepted) = review.split_once(':')?;
        let version = version.parse::<u32>().ok()?;
        ((1..=CHECKOUT_SCAN_VERSION).contains(&version) && valid_fingerprint(accepted))
            .then_some((activity, accepted))
    }

    /// Return the title digest the worker must verify before a new export.
    pub fn selected_title_fingerprint(&self) -> Option<&str> {
        self.activity_and_title().1
    }

    /// Split the provider activity from an optional verified title digest.
    /// The sequence separates observed changes that return to an older title.
    pub(crate) fn activity_and_title(&self) -> (&str, Option<&str>) {
        let key = self
            .checkout_review()
            .map_or(self.activity_key.as_str(), |(activity, _)| activity);
        if self.locator.format == antiburn_cloud_capture::CaptureSourceKind::ClaudeJsonl
            && let Some((activity, sequence)) = key.rsplit_once(":claude-claim-v1:")
            && sequence.parse::<i64>().is_ok_and(|sequence| sequence > 0)
        {
            return (activity, None);
        }
        if antiburn_cloud_capture::title::supports(self.locator.format)
            && let Some((activity, title)) = key.rsplit_once(":title-v1:")
            && let Some((sequence, fingerprint)) = title.split_once(':')
            && sequence.parse::<i64>().is_ok_and(|sequence| sequence > 0)
            && valid_fingerprint(fingerprint)
        {
            return (activity, Some(fingerprint));
        }
        (key, None)
    }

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
            || !valid_folder_proofs(&self.folder_proofs)
            || self.recorded_cwds.as_ref().is_some_and(|paths| {
                !valid_recorded_cwds(paths)
                    || self.approved_folders.iter().any(|cwd| !paths.contains(cwd))
            })
            || self.live_origins.len() > self.approved_folders.len()
            || self.live_origins.iter().any(|origin| {
                !self.approved_folders.contains(&origin.cwd)
                    || !origin.includes_path(&origin.checkout.path)
                    || !origin.checkout.checkout_root
                    || !self.folder_proofs.contains(&origin.checkout)
                    || origin.repository.0.is_empty()
            })
            || self.pi_origin_cwd.is_some() != self.pi_origin_revision.is_some()
            || self.pi_origin_cwd.as_ref().is_some_and(|cwd| {
                !cwd.is_absolute()
                    || self.locator.format != antiburn_cloud_capture::CaptureSourceKind::PiJsonl
                    || !self.approved_folders.is_empty()
                    || !self.folder_proofs.is_empty()
            })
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

fn valid_fingerprint(fingerprint: &str) -> bool {
    fingerprint.len() == 64
        && fingerprint
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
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
    /// A nonretryable reply stopped this delivery. The saved bytes remain
    /// available for [`Queue::retry_held_request`] or authorized recovery.
    pub request_held: bool,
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

/// Owed deliveries with a finalization reply, scheduled retry, or explicit hold.
pub struct UploadProgress {
    /// Held requests cannot advance through automatic confirmation or retry.
    pub has_held_upload: bool,
    pub awaiting_confirmation: u64,
    /// At least one owed finalization can be checked without a service delay.
    pub confirming: bool,
    pub retrying: u64,
    /// Owed work has a saved service-directed retry deadline.
    pub waiting_for_cloud: bool,
}

/// Evidence from the committed acceptance of an owed delivery.
pub struct AcceptedSource {
    pub source_id: String,
    /// This worker observed a new acceptance after finalization started.
    pub newly_uploaded: bool,
    capture_ids: Option<Vec<String>>,
}

impl AcceptedSource {
    /// Return true when this acceptance settled the last known owed delivery.
    pub fn settled(&self) -> bool {
        self.capture_ids.is_some()
    }

    /// Check for late routing, including a new delivery that was already canceled.
    /// Use the same snapshot to rule out pending routing for this source and
    /// pending policy reevaluation. The proof covers only routes found so far.
    pub fn is_current_in(
        &self,
        tx: &Transaction<'_>,
        owner: &crate::policy::PolicyOwner,
    ) -> Result<bool> {
        Ok(self.settled() && source_deliveries_in(tx, owner, &self.source_id)? == self.capture_ids)
    }

    /// Check whether an active read or staged page can still add a delivery.
    pub fn routing_pending_in(
        &self,
        tx: &Transaction<'_>,
        owner: &crate::policy::PolicyOwner,
    ) -> Result<bool> {
        let key = serde_json::to_string(owner).map_err(|_| QueueError::InvalidState)?;
        let source_key = observations::observation_key(owner, &self.source_id)
            .map_err(|_| QueueError::InvalidState)?;
        Ok(tx
            .prepare_cached(
                "SELECT EXISTS (
                 SELECT 1 FROM sync_pending_source_pages AS page
                 CROSS JOIN json_each(page.work, '$.sources') AS source
                 WHERE page.owner = ?1
                   AND json_extract(page.work, '$.revision') = (
                       SELECT revision FROM cloud_policy_account WHERE owner = ?1
                   )
                   AND source.value = ?2
                   AND source.key >= json_extract(page.work, '$.next_source')
              ) OR EXISTS (
                  SELECT 1 FROM cloud_policy_observation
                  WHERE source_key = ?3 AND active = 1
              )",
            )?
            .query_row(params![key, self.source_id, source_key], |row| row.get(0))?)
    }
}

/// Access the Cloud database through one bounded blocking lane. Only the worker
/// with the spool owner lock changes delivery state. Readers and selection
/// producers can use clones while uploads are in progress.
#[derive(Clone)]
pub struct Queue {
    path: Arc<PathBuf>,
    desktop: bool,
    blocking: Arc<Semaphore>,
    pub(crate) wake: Arc<Notify>,
    changes: watch::Sender<u64>,
    pending_activity: Arc<std::sync::Mutex<Option<observations::PendingActivityRead>>>,
}

#[derive(Clone, Copy)]
pub(crate) enum Lane {
    Export,
    Transfer,
}

pub(crate) struct Work {
    pub delivery: Delivery,
    pub status_rejected: bool,
    pub state: DeliveryState,
    pub export_started: bool,
    pub failures: u32,
    pub evidence: Option<crate::policy::SourceEvidence>,
    pub activity: Option<Box<dyn DeliveryActivity>>,
}

/// Claims and the next times that can change lane readiness or receipt credit.
#[derive(Default)]
pub(crate) struct Schedule {
    pub export: Option<Work>,
    pub transfers: Vec<Work>,
    pub ready_at_ms: Option<i64>,
    pub expires_at_ms: Option<i64>,
}

impl Lane {
    /// Probe a bounded priority prefix for dense queues. Sparse queues and
    /// priority misses use the deadline index. The caller loads the winner's payload.
    fn next_id(
        self,
        tx: &Transaction<'_>,
        now: i64,
        active: &[String; 3],
        spool_ids: Option<&str>,
    ) -> Result<(Option<String>, Option<i64>)> {
        const ORDER: &str =
            "activity_at_ms DESC, source_id, destination_id, issuer, resource, capture_id";
        const ELIGIBLE: &str = "capture_id NOT IN (?2, ?3, ?4)
            AND NOT EXISTS (
                SELECT 1 FROM sync_request_holds AS held
                WHERE held.capture_id = jobs.capture_id AND
                    (jobs.state = 'frozen' OR
                     (jobs.state IN ('revoked', 'recovery_required') AND held.recovery))
            )
            AND (state NOT IN ('selected', 'frozen') OR NOT EXISTS (
                SELECT 1 FROM sync_paused_accounts AS paused
                WHERE (paused.issuer, paused.resource, paused.account_id) =
                      (jobs.issuer, jobs.resource, jobs.account_id)
            ))";
        const SERVICE_READY_AT: &str = "CASE WHEN state IN ('accepted', 'cancelled') THEN 0
            ELSE max(
                coalesce((SELECT ready_at_ms FROM sync_delivery_retries
                          WHERE capture_id = jobs.capture_id), 0),
                coalesce((SELECT retry.ready_at_ms FROM sync_destination_retries AS retry
                          WHERE (retry.issuer, retry.resource, retry.account_id, retry.destination_id) =
                                (jobs.issuer, jobs.resource, jobs.account_id, jobs.destination_id)), 0)
            ) END";
        let (states, ready, priority) = match self {
            Self::Export => (
                "state = 'selected'",
                "sync_export_ready",
                "sync_export_priority",
            ),
            Self::Transfer => (
                "state IN ('accepted', 'frozen', 'revoked', 'recovery_required', 'cancelled')",
                "sync_transfer_ready",
                "sync_transfer_priority",
            ),
        };
        let filter = format!("{states} AND spool_released = 0");
        let (candidates, spool_filter) = if spool_ids.is_some() {
            ("json_each(?5) CROSS JOIN sync_deliveries AS jobs ON jobs.capture_id = json_each.value".to_owned(), "")
        } else {
            (
                format!("sync_deliveries AS jobs INDEXED BY {ready}"),
                "AND ?5 IS NULL",
            )
        };
        let args = params![now, active[0], active[1], active[2], spool_ids];
        // A lone ready job needs no sort. If several jobs are ready, the
        // priority index can find the newest without reading all ready rows.
        let mut sample = tx.prepare(&format!(
            "SELECT capture_id FROM {candidates} WHERE {filter} {spool_filter}
                 AND ready_at_ms <= ?1 AND {ELIGIBLE} AND ({SERVICE_READY_AT}) <= ?1 LIMIT 2"
        ))?;
        let mut rows = sample.query(args)?;
        let Some(first) = rows
            .next()?
            .map(|row| row.get::<_, String>(0))
            .transpose()?
        else {
            let deadline = tx.query_row(
                &format!(
                    "SELECT min(max(jobs.ready_at_ms, ({SERVICE_READY_AT})))
                     FROM {candidates} WHERE {filter} {spool_filter}
                     AND {ELIGIBLE} AND (jobs.ready_at_ms > ?1 OR ({SERVICE_READY_AT}) > ?1)"
                ),
                args,
                |row| row.get(0),
            )?;
            return Ok((None, deadline));
        };
        let id = if rows.next()?.is_none() {
            first
        } else {
            let newest = if spool_ids.is_none() {
                tx.query_row(
                    &format!(
                        "SELECT capture_id FROM (
                            SELECT capture_id, state, account_id, ready_at_ms, activity_at_ms,
                                   source_id, destination_id, issuer, resource
                            FROM sync_deliveries INDEXED BY {priority}
                            WHERE {filter} ORDER BY {ORDER} LIMIT 16
                         ) AS jobs WHERE ready_at_ms <= ?1 AND {ELIGIBLE}
                         AND ({SERVICE_READY_AT}) <= ?1
                         ORDER BY {ORDER} LIMIT 1"
                    ),
                    params![now, active[0], active[1], active[2]],
                    |row| row.get(0),
                )
                .optional()
                .ok()
                .flatten()
            } else {
                None
            };
            match newest {
                Some(id) => id,
                None => tx.query_row(
                    &format!(
                        "SELECT capture_id FROM {candidates} WHERE {filter} {spool_filter}
                         AND ready_at_ms <= ?1 AND {ELIGIBLE}
                         AND ({SERVICE_READY_AT}) <= ?1 ORDER BY {ORDER} LIMIT 1"
                    ),
                    args,
                    |row| row.get(0),
                )?,
            }
        };
        Ok((Some(id), None))
    }
}

impl Work {
    /// Read the payload only after the scheduler picks its capture ID.
    fn load(tx: &Transaction<'_>, id: &str) -> Result<Self> {
        let (selection, state, export_started, failures, evidence, status_rejected) = tx
            .query_row(
                "SELECT selection, state, export_started, failures, evidence,
                    EXISTS (SELECT 1 FROM sync_request_holds WHERE capture_id = ?1)
                 FROM sync_deliveries LEFT JOIN sync_delivery_policy USING (capture_id)
                 WHERE capture_id = ?1",
                [id],
                |row| {
                    Ok((
                        row.get::<_, Vec<u8>>(0)?,
                        row.get::<_, String>(1)?,
                        row.get(2)?,
                        row.get(3)?,
                        row.get::<_, Option<Vec<u8>>>(4)?,
                        row.get(5)?,
                    ))
                },
            )?;
        let deserialize_evidence =
            |bytes: Vec<u8>| serde_json::from_slice(&bytes).map_err(|_| QueueError::InvalidState);
        let delivery: Delivery =
            serde_json::from_slice(&selection).map_err(|_| QueueError::InvalidState)?;
        if delivery.identity.capture_id != id {
            return Err(QueueError::InvalidState);
        }
        Ok(Self {
            delivery,
            status_rejected,
            state: DeliveryState::parse(&state)?,
            export_started,
            failures,
            evidence: evidence.map(deserialize_evidence).transpose()?,
            activity: None,
        })
    }
}

impl Queue {
    /// Open a new or existing standalone Cloud database. It needs no Desktop
    /// tables. The host supplies a path in its private application data directory.
    /// On Windows, the existing parent must use a protected current-user ACL.
    pub async fn open(path: PathBuf) -> Result<Self> {
        Self::initialize(path, false).await
    }

    /// Add the queue to the existing Desktop store after Desktop opens it.
    /// On Windows, each connection checks the profile, database and sidecars
    /// against the Desktop ACL policy. It never creates a missing store.
    pub async fn open_desktop(path: PathBuf) -> Result<Self> {
        Self::initialize(path, true).await
    }

    async fn initialize(path: PathBuf, desktop: bool) -> Result<Self> {
        let queue = Self {
            path: Arc::new(path),
            desktop,
            blocking: Arc::new(Semaphore::new(1)),
            wake: Arc::new(Notify::new()),
            changes: watch::channel(0).0,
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
                     CREATE TABLE IF NOT EXISTS sync_delivery_retries (
                         capture_id TEXT PRIMARY KEY NOT NULL,
                         ready_at_ms INTEGER NOT NULL
                     ) STRICT;
                     CREATE INDEX IF NOT EXISTS sync_delivery_retry_deadline
                     ON sync_delivery_retries (ready_at_ms);
                     CREATE TABLE IF NOT EXISTS sync_request_holds (
                         capture_id TEXT PRIMARY KEY NOT NULL,
                         recovery INTEGER NOT NULL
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
                     CREATE TABLE IF NOT EXISTS sync_lookup_receipts (
                         issuer TEXT NOT NULL, resource TEXT NOT NULL, account_id TEXT NOT NULL,
                         destination_id TEXT NOT NULL, membership_generation TEXT,
                         source_id TEXT NOT NULL, activity_sha256 TEXT NOT NULL,
                         capture_id TEXT NOT NULL, source_fingerprint TEXT NOT NULL,
                         revision INTEGER NOT NULL,
                         routing_stale INTEGER NOT NULL DEFAULT 0,
                         PRIMARY KEY (issuer, resource, account_id, source_id, destination_id)
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS sync_lookup_retries (
                         workspace TEXT NOT NULL, source_id TEXT NOT NULL,
                         revision INTEGER NOT NULL, retry_at_ms INTEGER NOT NULL,
                         PRIMARY KEY (workspace, source_id)
                     ) STRICT;
                     CREATE INDEX IF NOT EXISTS sync_lookup_retries_by_source
                     ON sync_lookup_retries (source_id);
                     CREATE TABLE IF NOT EXISTS sync_manifest_dispatch (
                         capture_id TEXT PRIMARY KEY NOT NULL,
                         started INTEGER NOT NULL
                     ) STRICT;
                     CREATE TABLE IF NOT EXISTS sync_pending_integrity (
                         capture_id TEXT PRIMARY KEY NOT NULL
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
                     CREATE INDEX IF NOT EXISTS sync_export_priority
                     ON sync_deliveries (
                         activity_at_ms DESC, source_id, destination_id, issuer, resource, capture_id,
                         ready_at_ms, account_id, state
                     ) WHERE state = 'selected' AND spool_released = 0;
                     CREATE INDEX IF NOT EXISTS sync_transfer_priority
                     ON sync_deliveries (
                         activity_at_ms DESC, source_id, destination_id, issuer, resource, capture_id,
                         ready_at_ms, account_id, state
                     ) WHERE state IN ('accepted', 'frozen', 'revoked', 'recovery_required', 'cancelled')
                         AND spool_released = 0;
                      DROP INDEX IF EXISTS sync_outstanding;
                      CREATE INDEX IF NOT EXISTS sync_outstanding_with_blocked
                      ON sync_deliveries (issuer, resource, account_id, source_id)
                      WHERE state IN ('selected', 'frozen', 'blocked');
                      CREATE INDEX IF NOT EXISTS sync_source_history
                      ON sync_deliveries (issuer, resource, account_id, source_id, capture_id, state);
                     CREATE INDEX IF NOT EXISTS sync_retry_status
                     ON sync_deliveries (issuer, resource, account_id, ready_at_ms)
                     WHERE state IN ('selected', 'frozen') AND failures > 0;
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

    /// Return the original and current device numbers for a verified macOS
    /// spool. Desktop uses the original number only to reproduce source keys.
    #[cfg(target_os = "macos")]
    pub async fn spool_devices(&self, path: PathBuf) -> Result<Option<(u64, u64)>> {
        self.read(move |tx| {
            let saved: Option<String> = tx
                .query_row(
                    "SELECT physical_id FROM sync_spool_identity JOIN sync_spool USING (id)
                 WHERE id = 1 AND path = ?1",
                    [path.to_str().ok_or(QueueError::InvalidState)?],
                    |row| row.get(0),
                )
                .optional()?;
            let Some(saved) = saved else { return Ok(None) };
            let current = owner::named_identity(&path, owner::IdentityKind::Directory)?;
            owner::spool_binding(&path, Some(&saved), current)?;
            let original = saved
                .split_once(':')
                .and_then(|(device, _)| device.parse().ok())
                .ok_or(QueueError::InvalidState)?;
            Ok(Some((original, current.0)))
        })
        .await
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
                    let current = owner::named_identity(&path, owner::IdentityKind::Directory)?;
                    owner::spool_binding(&path, Some(&id), current)?;
                }
            }
            Ok(())
        })
        .await
    }

    /// Bind the database to the admitted spool path and directory identity.
    pub(crate) async fn bind_spool(&self, path: &Path, (device, inode): (u64, u64)) -> Result<()> {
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
            let saved: Option<String> = transaction
                .query_row(
                    "SELECT physical_id FROM sync_spool_identity WHERE id = 1",
                    [],
                    |row| row.get(0),
                )
                .optional()?;
            let binding =
                owner::spool_binding(Path::new(&path), saved.as_deref(), (device, inode))?;
            if saved.as_ref() != Some(&binding) {
                transaction.execute(
                    "INSERT INTO sync_spool_identity (id, physical_id) VALUES (1, ?1)
                     ON CONFLICT(id) DO UPDATE SET physical_id = excluded.physical_id",
                    [&binding],
                )?;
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
        let queue = self.clone();
        self.run::<_, E>(move |connection| {
            let transaction = if queue.desktop {
                begin_desktop_write(connection)
            } else {
                connection.transaction_with_behavior(TransactionBehavior::Immediate)
            }
            .map_err(QueueError::from)?;
            let result = work(&transaction)?;
            transaction.commit().map_err(QueueError::from)?;
            queue.publish_change();
            queue.wake.notify_one();
            Ok(result)
        })
        .await
    }

    /// Subscribe to committed queue changes and receipt expiry. Read a fresh
    /// snapshot after a change. Several commits can produce one notification.
    pub fn subscribe_changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    pub(crate) fn publish_change(&self) {
        self.changes
            .send_modify(|revision| *revision = revision.wrapping_add(1));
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
        let queue = self.clone();
        self.run::<_, E>(move |connection| {
            if retire_expired_credit(connection, now_ms()).map_err(QueueError::from)? {
                queue.publish_change();
            }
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
                    coalesce(sum(required_bytes -
                      CASE WHEN attempt_expires_at_ms <= ?4 THEN 0 ELSE confirmed_bytes END), 0)
             FROM sync_deliveries
             WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
               AND state IN ('selected', 'frozen', 'blocked')",
            params![service.issuer, service.resource, account_id, now_ms()],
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

    /// Read owed deliveries with verified finalization or a retry deadline.
    /// Use the same snapshot as the outstanding counters.
    /// A part lease expiry removes byte credit but does not undo finalization.
    pub fn upload_progress_in(
        transaction: &Transaction<'_>,
        service: &Service,
        account_id: &str,
    ) -> Result<UploadProgress> {
        let now = now_ms();
        Ok(transaction.query_row(
            "SELECT (
                 SELECT count(*)
                 FROM sync_pending_integrity AS pending
                 CROSS JOIN sync_deliveries AS job USING (capture_id)
                 WHERE job.issuer = ?1 AND job.resource = ?2 AND job.account_id = ?3
                   AND job.state IN ('selected', 'frozen')
                   AND NOT EXISTS (SELECT 1 FROM sync_request_holds WHERE capture_id = job.capture_id)
             ), (
                 SELECT count(*) FROM (
                     SELECT capture_id FROM sync_deliveries
                     WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
                       AND state IN ('selected', 'frozen') AND failures > 0 AND ready_at_ms > ?4
                     UNION
                     SELECT job.capture_id FROM sync_delivery_retries AS retry
                     CROSS JOIN sync_deliveries AS job USING (capture_id)
                     WHERE retry.ready_at_ms > ?4
                       AND job.issuer = ?1 AND job.resource = ?2 AND job.account_id = ?3
                       AND job.state IN ('selected', 'frozen')
                 ) AS retries
                 WHERE NOT EXISTS (SELECT 1 FROM sync_request_holds WHERE capture_id = retries.capture_id)
               ), EXISTS (
                   SELECT 1 FROM sync_deliveries AS job
                  WHERE job.issuer = ?1 AND job.resource = ?2 AND job.account_id = ?3
                    AND job.state IN ('selected', 'frozen')
                    AND NOT EXISTS (SELECT 1 FROM sync_request_holds WHERE capture_id = job.capture_id)
                    AND (
                        EXISTS (SELECT 1 FROM sync_delivery_retries
                                   WHERE capture_id = job.capture_id AND ready_at_ms >= ?5)
                        OR EXISTS (SELECT 1 FROM sync_destination_retries AS retry
                                   WHERE (retry.issuer, retry.resource, retry.account_id, retry.destination_id) =
                                         (job.issuer, job.resource, job.account_id, job.destination_id)
                                      AND retry.ready_at_ms >= ?5)
                    )
               ), EXISTS (
                   SELECT 1
                   FROM sync_pending_integrity AS pending
                   CROSS JOIN sync_deliveries AS job USING (capture_id)
                   WHERE job.issuer = ?1 AND job.resource = ?2 AND job.account_id = ?3
                     AND job.state IN ('selected', 'frozen')
                     AND NOT EXISTS (SELECT 1 FROM sync_request_holds WHERE capture_id = job.capture_id)
                     AND NOT EXISTS (SELECT 1 FROM sync_delivery_retries
                                     WHERE capture_id = job.capture_id AND ready_at_ms > ?4)
                     AND NOT EXISTS (SELECT 1 FROM sync_destination_retries AS retry
                                     WHERE (retry.issuer, retry.resource, retry.account_id, retry.destination_id) =
                                           (job.issuer, job.resource, job.account_id, job.destination_id)
                                       AND retry.ready_at_ms > ?4)
               ), EXISTS (
                   SELECT 1 FROM sync_request_holds AS held
                   CROSS JOIN sync_deliveries AS job USING (capture_id)
                   WHERE job.issuer = ?1 AND job.resource = ?2 AND job.account_id = ?3
                     AND job.state = 'frozen' AND job.spool_released = 0 AND job.export_started = 1
               )",
            params![
                service.issuer,
                service.resource,
                account_id,
                now,
                now.saturating_add(CLOUD_WAIT_MIN_MS),
            ],
            |row| {
                Ok(UploadProgress {
                    awaiting_confirmation: row.get(0)?,
                    retrying: row.get(1)?,
                    waiting_for_cloud: row.get(2)?,
                    confirming: row.get(3)?,
                    has_held_upload: row.get(4)?,
                })
            },
        )?)
    }

    /// Read saved state without acquiring the spool or waiting for network I/O.
    pub async fn status(&self, capture_id: &str) -> Result<Option<DeliveryStatus>> {
        let capture_id = capture_id.to_owned();
        self.run(move |connection| {
            let row = connection
                .query_row(
                    "SELECT state, receipt, spool_released,
                         EXISTS (SELECT 1 FROM sync_request_holds WHERE capture_id = ?1
                                 AND (state = 'frozen' OR (state IN ('revoked', 'recovery_required') AND recovery)))
                     FROM sync_deliveries WHERE capture_id = ?1",
                    [&capture_id],
                    |row| Ok((row.get::<_, String>(0)?, row.get::<_, Option<Vec<u8>>>(1)?, row.get(2)?, row.get(3)?)),
                )
                .optional()?;
            row.map(|(state, receipt, spool_released, request_held)| {
                Ok(DeliveryStatus {
                    request_held,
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

    /// Retry a held request under its original binding and current authority.
    /// Keep service deadlines, pause state, and all saved transfer evidence.
    pub async fn retry_held_request(&self, identity: CaptureIdentity) -> Result<bool> {
        self.write(move |tx| {
            let id = &identity.capture_id;
            let delivery = Work::load(tx, id)?.delivery;
            if delivery.identity != identity {
                return Err(QueueError::InvalidState);
            }
            if Self::paused_in(tx, &policy::owner(&delivery))
                .map_err(|_| QueueError::Unavailable)?
            {
                return Ok(false);
            }
            Ok(tx.execute("DELETE FROM sync_request_holds WHERE capture_id = ?1", [id])? != 0)
        })
        .await
    }

    /// Show the owner a retry action even after removal of the last folder.
    /// The retry transaction checks the saved binding again.
    pub fn has_held_recovery_in(
        tx: &Transaction<'_>,
        owner: &crate::policy::PolicyOwner,
    ) -> Result<bool> {
        Ok(tx.query_row(
            "SELECT EXISTS (
                SELECT 1 FROM sync_request_holds AS held
                CROSS JOIN sync_deliveries AS job USING (capture_id)
                WHERE job.issuer = ?1 AND job.resource = ?2 AND job.account_id = ?3
                  AND job.spool_released = 0 AND job.export_started = 1
                  AND held.recovery AND job.state IN ('revoked', 'recovery_required')
             )",
            params![owner.issuer, owner.resource, owner.account_id],
            |row| row.get(0),
        )?)
    }

    /// Release request holds during an explicit Desktop check. Only the original
    /// grants can permit content. Revoked deliveries can only reconcile or cancel.
    /// Keep every local and service deadline. Dispatch rechecks live authority.
    pub fn retry_held_requests_in(
        tx: &Transaction<'_>,
        owner: &crate::policy::PolicyOwner,
    ) -> std::result::Result<usize, crate::policy::PolicyError> {
        use crate::policy::PolicyStore;
        if Self::paused_in(tx, owner)? {
            return Ok(0);
        }
        let approved = PolicyStore::has_approvals(tx, owner)?;
        let mut statement = tx.prepare(
            "SELECT job.capture_id, job.destination_id, job.source_id
             FROM sync_request_holds AS held
             CROSS JOIN sync_deliveries AS job USING (capture_id)
             WHERE job.issuer = ?1 AND job.resource = ?2 AND job.account_id = ?3
               AND job.spool_released = 0 AND job.export_started = 1
               AND ((?4 AND job.state = 'frozen') OR
                    (held.recovery AND job.state IN ('revoked', 'recovery_required')))",
        )?;
        let mut rows = statement.query(params![
            owner.issuer,
            owner.resource,
            owner.account_id,
            approved
        ])?;
        let mut retry = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let work = Work::load(tx, &id)?;
            let delivery = &work.delivery;
            if policy::owner(delivery) != *owner
                || delivery.identity.destination_id != row.get::<_, String>(1)?
                || delivery.identity.source_id != row.get::<_, String>(2)?
            {
                continue;
            }
            if work.state == DeliveryState::Frozen
                && (work.evidence.is_none()
                    || policy::prior_activity_delivery(tx, delivery)?
                    || Self::verified_routes_in(tx, delivery, true, &delivery.live_origins)?
                        .is_none())
            {
                continue;
            }
            retry.push(id);
        }
        for id in &retry {
            tx.execute("DELETE FROM sync_request_holds WHERE capture_id = ?1", [id])?;
        }
        Ok(retry.len())
    }

    /// A status refusal still permits exact cancellation after revocation.
    /// Hold recovery too if the service refuses that request.
    pub(crate) async fn hold_request(
        &self,
        id: &str,
        recovery: bool,
        owner: WorkerOwner,
    ) -> Result<()> {
        let id = id.to_owned();
        self.write(move |tx| {
            owner.check()?;
            tx.execute(
                "INSERT INTO sync_request_holds (capture_id, recovery) VALUES (?1, ?2)
                 ON CONFLICT (capture_id) DO UPDATE SET recovery = excluded.recovery",
                params![id, recovery],
            )?;
            Ok(())
        })
        .await
    }

    /// Retire due receipt credit and get the next deadline without selecting work.
    pub(crate) async fn next_receipt_expiry(
        &self,
        notified_through_ms: i64,
    ) -> Result<Option<i64>> {
        self.read(move |tx| {
            Ok(next_receipt_expiry_in(
                tx,
                notified_through_ms.min(now_ms()),
            )?)
        })
        .await
    }

    /// Take the newest ready jobs in one snapshot. When all spool slots are
    /// used, only check existing spool IDs in the export lane.
    /// Include receipt deadlines that passed since the last notification.
    /// Defer malformed selections or evidence without changing capture state.
    pub(crate) async fn schedule(
        &self,
        can_export: bool,
        full_spool: Option<Vec<String>>,
        mut active: [String; 3],
        expiry_notified_through_ms: i64,
        owner: WorkerOwner,
        observer: Option<Arc<dyn SyncObserver>>,
    ) -> Result<Schedule> {
        let read_owner = owner.clone();
        let (mut schedule, malformed) = self
            .read::<_, QueueError>(move |tx| {
                read_owner.check()?;
                let now = now_ms();
                let mut schedule = Schedule::default();
                let mut malformed = Vec::new();
                let mut load = |id: &str| match Work::load(tx, id) {
                    Ok(mut work) => {
                        if let Some(observer) = &observer
                            && matches!(work.state, DeliveryState::Selected | DeliveryState::Frozen)
                        {
                            work.activity = observer.claim(
                                tx,
                                &work.delivery,
                                work.state == DeliveryState::Selected,
                            );
                        }
                        Ok(Some(work))
                    }
                    Err(QueueError::InvalidState) => {
                        malformed.push(id.to_owned());
                        Ok(None)
                    }
                    Err(error) => Err(error),
                };
                if can_export {
                    let ids = full_spool
                        .as_ref()
                        .map(serde_json::to_string)
                        .transpose()
                        .map_err(|_| QueueError::InvalidState)?;
                    let (id, deadline) = Lane::Export.next_id(tx, now, &active, ids.as_deref())?;
                    if let Some(id) = id {
                        schedule.export = load(&id)?;
                        active[2] = id;
                    }
                    schedule.ready_at_ms = deadline;
                }
                for index in 0..2 {
                    if active[index].is_empty() {
                        let (id, deadline) = Lane::Transfer.next_id(tx, now, &active, None)?;
                        let Some(id) = id else {
                            schedule.ready_at_ms =
                                schedule.ready_at_ms.into_iter().chain(deadline).min();
                            break;
                        };
                        if let Some(work) = load(&id)? {
                            schedule.transfers.push(work);
                        }
                        active[index] = id;
                    }
                }
                schedule.expires_at_ms =
                    next_receipt_expiry_in(tx, expiry_notified_through_ms.min(now))?;
                Ok((schedule, malformed))
            })
            .await?;
        if !malformed.is_empty() {
            self.run(move |connection| {
                let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
                owner.check()?;
                let retry_at_ms = due_at(MALFORMED_WORK_RETRY);
                for id in malformed {
                    // The discovery worker can repair selection or evidence after the read.
                    match Work::load(&tx, &id) {
                        Ok(_) => {}
                        Err(QueueError::InvalidState) => {
                            tx.execute(
                                "UPDATE sync_deliveries SET ready_at_ms = max(ready_at_ms, ?2)
                                 WHERE capture_id = ?1 AND spool_released = 0",
                                params![id, retry_at_ms],
                            )?;
                        }
                        Err(error) => return Err(error),
                    }
                }
                tx.commit()?;
                Ok(())
            })
            .await?;
            schedule.ready_at_ms = Some(now_ms());
        }
        Ok(schedule)
    }

    /// Keep the exact unstarted selection stable until local discard finishes.
    /// The caller holds the spool claim and must not send a request here.
    pub(crate) fn with_unstarted_preparation<T>(
        &self,
        delivery: &Delivery,
        owner: &WorkerOwner,
        discard: impl FnOnce() -> T,
    ) -> Result<T> {
        let mut connection = open(self)?;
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
        let mut connection = open(self)?;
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

    pub(crate) async fn save_entry(
        &self,
        entry: QueueEntry,
        delay: Duration,
        service_wait: Option<Duration>,
        backoff: bool,
        owner: WorkerOwner,
        observe: Option<bool>,
    ) -> Result<Option<AcceptedSource>> {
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
        let awaiting_confirmation =
            entry.state == CaptureState::AwaitingIntegrity && entry.completion_submitted;
        let observe = observe.filter(|_| state == DeliveryState::Accepted);
        let queue = self.clone();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            let id = &entry.identity.capture_id;
            let completion_owner = if observe.is_some() {
                tx.query_row(
                    "SELECT issuer, resource, account_id FROM sync_deliveries
                     WHERE capture_id = ?1 AND state IN ('selected', 'frozen')",
                    [id],
                    |row| {
                        Ok(crate::policy::PolicyOwner {
                            issuer: row.get(0)?,
                            resource: row.get(1)?,
                            account_id: row.get(2)?,
                        })
                    },
                )
                .optional()?
            } else {
                None
            };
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
                       reused_bytes = ?6,
                       ready_at_ms = CASE WHEN state IN ('revoked', 'recovery_required')
                                          THEN 0 ELSE ?7 END,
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
                    clamp_to_expiry(due_at(delay), attempt_deadline),
                    attempt_deadline,
                    backoff,
                ],
            )?;
            expect_one(updated)?;
            record_delivery_retry(&tx, id, service_wait)?;
            if awaiting_confirmation {
                tx.execute(
                    "INSERT OR IGNORE INTO sync_pending_integrity (capture_id) VALUES (?1)",
                    [id],
                )?;
            } else {
                tx.execute("DELETE FROM sync_pending_integrity WHERE capture_id = ?1", [id])?;
            }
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
            // Progress evidence cannot prevent the receipt from committing.
            let completed = completion_owner.zip(observe).and_then(|(owner, newly_uploaded)| {
                if Self::paused_in(&tx, &owner).ok()? {
                    return None;
                }
                let source_id = entry.identity.source_id;
                let capture_ids = source_deliveries_in(&tx, &owner, &source_id).ok()?;
                Some(AcceptedSource { source_id, newly_uploaded, capture_ids })
            });
            tx.commit()?;
            queue.publish_change();
            Ok(completed)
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
        open(self)?
            .query_row(
                "SELECT EXISTS (
                 SELECT 1 FROM sync_manifest_dispatch WHERE capture_id = ?1 AND started = 0
             )",
                [&delivery.identity.capture_id],
                |row| row.get(0),
            )
            .map_err(Into::into)
    }

    /// Apply local backoff only while the claim's state matches. Keep any
    /// service wait for the original capture even after a policy change.
    pub(crate) async fn defer(
        &self,
        capture_id: &str,
        claimed_state: DeliveryState,
        delay: Duration,
        service_wait: Option<Duration>,
        owner: WorkerOwner,
    ) -> Result<()> {
        let capture_id = capture_id.to_owned();
        let queue = self.clone();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            let updated = tx.execute(
                "UPDATE sync_deliveries
                 SET ready_at_ms = CASE WHEN attempt_expires_at_ms > ?3
                                        THEN min(?2, attempt_expires_at_ms) ELSE ?2 END,
                     failures = min(failures + 1, 20)
                 WHERE capture_id = ?1 AND state = ?4 AND spool_released = 0",
                params![capture_id, due_at(delay), now_ms(), claimed_state.as_str(),],
            )?;
            let retry_saved = record_delivery_retry(&tx, &capture_id, service_wait)?;
            tx.commit()?;
            if updated != 0 || retry_saved {
                queue.publish_change();
            }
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
        self.write(move |transaction| {
            owner.check()?;
            expect_one(transaction.execute(
                "UPDATE sync_deliveries SET spool_released = 1
                 WHERE capture_id = ?1 AND state IN ('accepted', 'cancelled')",
                [&capture_id],
            )?)?;
            transaction.execute(
                "DELETE FROM sync_transfer_replays WHERE capture_id = ?1",
                [&capture_id],
            )?;
            transaction.execute(
                "DELETE FROM sync_request_holds WHERE capture_id = ?1",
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
            if retry_routing
                && crate::policy::PolicyStore::has_approvals(tx, &policy_owner)
                    .map_err(|_| QueueError::Unavailable)?
            {
                let revision = crate::policy::PolicyStore::revision(tx, &policy_owner)
                    .map_err(|_| QueueError::Unavailable)?;
                observations::schedule_reevaluation(tx, &policy_owner, revision)
                    .map_err(|_| QueueError::Unavailable)?;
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
        let queue = self.clone();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            let changed = tx.execute(
                "UPDATE sync_deliveries SET state = 'stale'
                 WHERE capture_id = ?1 AND selection = ?2
                   AND state = 'selected' AND export_started = 0",
                params![delivery.identity.capture_id, delivery.encode()?],
            )?;
            tx.commit()?;
            if changed != 0 {
                queue.publish_change();
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn mark_blocked(&self, capture_id: &str, owner: WorkerOwner) -> Result<()> {
        let capture_id = capture_id.to_owned();
        let queue = self.clone();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            let changed = tx.execute(
                "UPDATE sync_deliveries SET state = 'blocked', confirmed_bytes = 0
                 WHERE capture_id = ?1 AND state IN ('selected', 'frozen')",
                [capture_id],
            )?;
            tx.commit()?;
            if changed != 0 {
                queue.publish_change();
            }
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
        let queue = self.clone();
        self.run(move |connection| {
            let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
            owner.check()?;
            expect_one(tx.execute(statement, [capture_id])?)?;
            tx.commit()?;
            queue.publish_change();
            Ok(())
        })
        .await
    }

    async fn run<T: Send + 'static, E: From<QueueError> + Send + 'static>(
        &self,
        work: impl FnOnce(&mut Connection) -> std::result::Result<T, E> + Send + 'static,
    ) -> std::result::Result<T, E> {
        self.run_on_database(move |queue| {
            let mut connection = open(queue).map_err(QueueError::from)?;
            work(&mut connection)
        })
        .await
    }

    async fn run_on_database<T: Send + 'static, E: From<QueueError> + Send + 'static>(
        &self,
        work: impl FnOnce(&Queue) -> std::result::Result<T, E> + Send + 'static,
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
            work(&queue)
        })
        .await
        .map_err(|_| QueueError::Unavailable)?
    }
}

#[cfg(not(windows))]
type QueueConnection = Connection;

#[cfg(windows)]
struct QueueConnection {
    connection: Connection,
    _access: antiburn_cloud_capture::windows::QueueDatabaseAccess,
}

#[cfg(windows)]
impl std::ops::Deref for QueueConnection {
    type Target = Connection;

    fn deref(&self) -> &Connection {
        &self.connection
    }
}

#[cfg(windows)]
impl std::ops::DerefMut for QueueConnection {
    fn deref_mut(&mut self) -> &mut Connection {
        &mut self.connection
    }
}

fn open(queue: &Queue) -> rusqlite::Result<QueueConnection> {
    let path = queue.path.as_path();
    #[cfg(test)]
    DATABASE_OPENS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    #[cfg(windows)]
    let access = {
        use antiburn_cloud_capture::windows::QueueDatabaseAccess;
        if queue.desktop {
            QueueDatabaseAccess::pin_desktop(path)
        } else {
            QueueDatabaseAccess::pin(path)
        }
        .map_err(|_| rusqlite::Error::InvalidPath(path.to_path_buf()))?
    };
    let connection = if queue.desktop {
        Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_WRITE)?
    } else {
        Connection::open(path)?
    };
    #[cfg(windows)]
    {
        use rusqlite::ffi;

        // A sidecar probe can overlap the last SQLite close. Windows refuses
        // new opens while a file is pending deletion. Keep both sidecar names
        // and let SQLite checkpoint and truncate the WAL on the last close.
        let mut persist: std::ffi::c_int = 1;
        // SAFETY: The connection and the writable C integer stay live for the call.
        let result = unsafe {
            ffi::sqlite3_file_control(
                connection.handle(),
                c"main".as_ptr(),
                ffi::SQLITE_FCNTL_PERSIST_WAL,
                (&raw mut persist).cast(),
            )
        };
        if result != ffi::SQLITE_OK {
            return Err(rusqlite::Error::SqliteFailure(
                ffi::Error::new(result),
                None,
            ));
        }
        connection.pragma_update(None, "journal_size_limit", 0)?;
    }
    connection.busy_timeout(Duration::from_secs(5))?;
    connection.pragma_update(None, "synchronous", "FULL")?;
    connection.pragma_update(None, "cache_size", -512)?;
    #[cfg(windows)]
    let connection = QueueConnection {
        connection,
        _access: access,
    };
    Ok(connection)
}

/// Keep server waits separate from local readiness, which a selection or
/// policy update can reset without changing the capture ID.
fn source_deliveries_in(
    tx: &Transaction<'_>,
    owner: &crate::policy::PolicyOwner,
    source_id: &str,
) -> Result<Option<Vec<String>>> {
    let mut statement = tx.prepare_cached(
        "SELECT capture_id, state IN ('selected', 'frozen', 'blocked') FROM sync_deliveries
         WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND source_id = ?4
         ORDER BY capture_id",
    )?;
    let mut rows = statement.query(params![
        owner.issuer,
        owner.resource,
        owner.account_id,
        source_id
    ])?;
    let mut ids = Vec::new();
    while let Some(row) = rows.next()? {
        if row.get::<_, bool>(1)? {
            return Ok(None);
        }
        ids.push(row.get(0)?);
    }
    Ok(Some(ids))
}

fn record_delivery_retry(
    tx: &Transaction<'_>,
    capture_id: &str,
    delay: Option<Duration>,
) -> rusqlite::Result<bool> {
    let Some(delay) = delay else {
        return Ok(false);
    };
    tx.execute(
        "DELETE FROM sync_delivery_retries WHERE ready_at_ms <= ?1",
        [now_ms()],
    )?;
    Ok(tx.execute(
        "INSERT INTO sync_delivery_retries (capture_id, ready_at_ms) VALUES (?1, ?2)
         ON CONFLICT (capture_id)
         DO UPDATE SET ready_at_ms = excluded.ready_at_ms
         WHERE excluded.ready_at_ms > sync_delivery_retries.ready_at_ms",
        params![capture_id, due_at(delay)],
    )? > 0)
}

fn next_receipt_expiry_in(tx: &Transaction<'_>, after_ms: i64) -> rusqlite::Result<Option<i64>> {
    tx.query_row(
        "SELECT min(attempt_expires_at_ms) FROM sync_deliveries
         WHERE state = 'frozen' AND confirmed_bytes > 0 AND attempt_expires_at_ms > ?1",
        [after_ms],
        |row| row.get(0),
    )
}

/// Keep a retired deadline as `-deadline - 1`. An older checkpoint for the
/// same attempt cannot restore its provisional credit after a clock change.
fn retire_expired_credit(connection: &Connection, now: i64) -> rusqlite::Result<bool> {
    const DUE: &str = "state = 'frozen' AND confirmed_bytes > 0
                       AND attempt_expires_at_ms BETWEEN 0 AND ?1";
    let due: bool = connection.query_row(
        &format!("SELECT EXISTS (SELECT 1 FROM sync_deliveries WHERE {DUE})"),
        [now],
        |row| row.get(0),
    )?;
    if !due {
        return Ok(false);
    }
    let retired = connection.execute(
        &format!(
            "UPDATE sync_deliveries
             SET confirmed_bytes = 0, attempt_expires_at_ms = -attempt_expires_at_ms - 1
             WHERE {DUE}"
        ),
        [now],
    )?;
    Ok(retired > 0)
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

fn clamp_to_expiry(ready_at: i64, expiry: Option<i64>) -> i64 {
    expiry
        .filter(|deadline| *deadline > now_ms())
        .map_or(ready_at, |deadline| ready_at.min(deadline))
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
