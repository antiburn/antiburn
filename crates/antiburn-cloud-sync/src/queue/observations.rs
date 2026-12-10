//! Durable source pages and revision-checked reevaluation behind the cursor.

use super::{
    Delivery, MAX_BATCH_BYTES, MAX_BATCH_DELIVERIES, MAX_DELIVERY_BYTES, Queue, Service, now_ms,
};
use crate::policy::{
    Activity, Coverage, CoverageGap, ObservationFence, PolicyError, PolicyOwner, PolicySnapshot,
    PolicyStore, RouteEvidence, Routing, SourceEvidence, Workspace, resolve,
};
use antiburn_cloud_capture::activity::ActivityEvidence;
use antiburn_cloud_capture::{CaptureIdentity, CaptureSourceKind, SourceLocator};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, path::PathBuf};

type Result<T> = std::result::Result<T, PolicyError>;

/// Durable progress for one provider store. Advance `sequence` on every
/// committed page, including an empty last page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SourceCursor {
    pub sequence: i64,
    pub cursor: Option<String>,
    pub coverage: Coverage,
}

/// The bounded evidence for one exact source version. Retain a copy of a page
/// until commit so a storage retry keeps the original `read_at_ms`.
#[derive(Clone)]
pub struct SourceObservation {
    pub fence: ObservationFence,
    pub source_id: String,
    pub locator: SourceLocator,
    pub source_version: String,
    pub evidence: SourceEvidence,
    /// Exact CWD paths checked by the reader. These constrain the provider
    /// export, but only the resolver's saved approval IDs grant upload consent.
    pub capture_folders: Vec<PathBuf>,
}

/// One ordered source page for one current policy revision and scoped root.
#[derive(Clone)]
pub struct SourcePage {
    pub owner: PolicyOwner,
    pub revision: i64,
    pub root: String,
    pub expected_sequence: i64,
    pub next_cursor: Option<String>,
    pub coverage: Coverage,
    pub observations: Vec<SourceObservation>,
}

/// What a committed source page added and the next durable cursor.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourcePageResult {
    pub cursor: SourceCursor,
    pub new_deliveries: usize,
}

#[derive(Deserialize, Serialize)]
struct SavedObservation {
    source_id: String,
    locator: SourceLocator,
    source_version: String,
    evidence: SourceEvidence,
    capture_folders: Vec<PathBuf>,
}

/// Own the exact generation until `begin_observation` returns it to its caller.
/// Dropping the join handle can leave the blocking transaction running.
struct UndeliveredObservation {
    queue: Queue,
    fence: Option<ObservationFence>,
    runtime: tokio::runtime::Handle,
}

impl Drop for UndeliveredObservation {
    fn drop(&mut self) {
        if let Some(fence) = self.fence.take() {
            let queue = self.queue.clone();
            self.runtime
                .spawn(async move { queue.release_undelivered_observation(fence).await });
        }
    }
}

/// The export lane owns at most one unpublished read. Keep its exact result
/// and fence until a transaction saves the boundary and releases the fence.
pub(super) struct PendingActivityRead {
    fence: ObservationFence,
    read_at_ms: i64,
    observed: antiburn_cloud_capture::Result<ActivityEvidence>,
}

impl PendingActivityRead {
    fn finish(&self, tx: &Transaction<'_>) -> Result<Option<Activity>> {
        let activity = if let Ok(ActivityEvidence::Verified {
            latest_unix_millis,
            fingerprint,
        }) = &self.observed
        {
            match PolicyStore::record_activity(
                tx,
                &self.fence,
                fingerprint,
                *latest_unix_millis,
                self.read_at_ms,
            ) {
                Ok(activity) => Some(activity),
                Err(PolicyError::InvalidActivity)
                    if PolicyStore::has_recorded_activity(tx, &self.fence, fingerprint)? =>
                {
                    // A timestamp edit did not change this fingerprint. Keep its
                    // saved boundary and reject the edited time.
                    None
                }
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        PolicyStore::finish_observation(tx, &self.fence)?;
        Ok(activity)
    }
}

pub(super) fn migrate(db: &mut Connection) -> rusqlite::Result<()> {
    db.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_source_cursors (
             owner TEXT NOT NULL, root TEXT NOT NULL, sequence INTEGER NOT NULL,
             cursor TEXT, coverage TEXT NOT NULL, PRIMARY KEY (owner, root)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_source_inventory (
             owner TEXT PRIMARY KEY NOT NULL, revision INTEGER NOT NULL, coverage TEXT NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_source_observations (
             owner TEXT NOT NULL, source_id TEXT NOT NULL, observation BLOB NOT NULL,
             read_at_ms INTEGER NOT NULL, gap TEXT, PRIMARY KEY (owner, source_id)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_policy_reevaluation (
             owner TEXT PRIMARY KEY NOT NULL, revision INTEGER NOT NULL, after_source TEXT NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_pending_routes (
             owner TEXT NOT NULL, source_id TEXT NOT NULL, PRIMARY KEY (owner, source_id)
         ) STRICT;",
    )
}

impl Queue {
    /// Read the durable cursor for one scoped store. A new policy revision does
    /// not reset this cursor. The queue separately reevaluates saved sources.
    pub async fn load_source_cursor(
        &self,
        owner: &PolicyOwner,
        root: &str,
    ) -> Result<SourceCursor> {
        let owner = serde_json::to_string(owner)?;
        let root = root.to_owned();
        self.read(move |tx| load_cursor(tx, &owner, &root)).await
    }

    /// Acquire a source read fence before inspecting activity. Defer if another
    /// read owns the fence or the last observation still has pending routes.
    /// Release any committed fence if the caller stops waiting before receipt.
    /// Keep the source cursor unchanged when a read is deferred.
    pub async fn begin_observation(
        &self,
        owner: &PolicyOwner,
        source_id: &str,
    ) -> Result<Option<ObservationFence>> {
        let key = observation_key(owner, source_id)?;
        let owner = serde_json::to_string(owner)?;
        let source_id = source_id.to_owned();
        let queue = self.clone();
        let runtime = tokio::runtime::Handle::current();
        // The token is coordination state. It does not make work ready.
        let mut pending = self
            .run::<_, PolicyError>(move |connection| {
                let tx =
                    connection.transaction_with_behavior(super::TransactionBehavior::Immediate)?;
                let pending: bool = tx.query_row(
                    "SELECT EXISTS (
                    SELECT 1 FROM sync_pending_routes
                    WHERE owner = ?1 AND source_id = ?2
                 )",
                    params![owner, source_id],
                    |row| row.get(0),
                )?;
                if pending {
                    return Ok(None);
                }
                let fence = PolicyStore::begin_observation(&tx, &key)?;
                tx.commit()?;
                Ok(fence.map(|fence| UndeliveredObservation {
                    queue,
                    fence: Some(fence),
                    runtime,
                }))
            })
            .await?;
        Ok(pending.as_mut().and_then(|read| read.fence.take()))
    }

    /// Release a fence when the provider could not produce an observation.
    /// Do not use this for a timed event already read. Submit that evidence
    /// with its original read time, even if it cannot qualify for delivery.
    pub async fn abandon_observation(&self, fence: ObservationFence) -> Result<()> {
        self.write(move |tx| PolicyStore::finish_observation(tx, &fence))
            .await
    }

    /// Retry SQLite lock contention. If release still fails, leave the fence
    /// active so restart recovery preserves its conservative read boundary.
    async fn release_undelivered_observation(&self, fence: ObservationFence) {
        for delay_ms in [0, 100, 200, 400] {
            if delay_ms != 0 {
                tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
            }
            let fence = fence.clone();
            let result = self
                .run_on_database::<_, super::QueueError>(move |path| {
                    Ok((|| -> rusqlite::Result<bool> {
                        let mut db = super::open(path)?;
                        let tx =
                            db.transaction_with_behavior(super::TransactionBehavior::Immediate)?;
                        let released = fence.release(&tx)?;
                        tx.commit()?;
                        Ok(released)
                    })())
                })
                .await;
            if matches!(result, Ok(Ok(true))) {
                self.wake.notify_one();
            }
            if !matches!(
                result,
                Ok(Err(rusqlite::Error::SqliteFailure(error, _)))
                    if matches!(error.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
            ) {
                break;
            }
        }
    }

    /// Commit first-read times, routing, and cursor advancement in one write.
    /// If selections exceed the transaction limit, reuse the saved observation
    /// to continue routing. `new_deliveries` counts only selections made here.
    /// If the revision or cursor is stale, resubmit the unchanged evidence with
    /// the current revision or cursor if it still applies.
    pub async fn submit_source_page(&self, page: SourcePage) -> Result<SourcePageResult> {
        self.write(move |tx| submit_page(tx, page)).await
    }

    /// Report whether the host has enumerated all readable roots for this
    /// revision. Per-root pages still have to prove their own coverage.
    pub async fn set_inventory_coverage(
        &self,
        owner: &PolicyOwner,
        revision: i64,
        coverage: Coverage,
    ) -> Result<()> {
        let owner = owner.clone();
        self.write(move |tx| {
            require_revision(tx, &owner, revision)?;
            tx.execute(
                "INSERT INTO sync_source_inventory (owner, revision, coverage) VALUES (?1, ?2, ?3)
                 ON CONFLICT (owner) DO UPDATE SET revision = excluded.revision, coverage = excluded.coverage",
                params![serde_json::to_string(&owner)?, revision, serde_json::to_string(&coverage)?],
            )?;
            Ok(())
        }).await
    }

    /// Continue pending routes or reevaluate saved observations after a policy
    /// change. Run one bounded transaction and return whether work advanced.
    pub async fn reevaluate_saved_page(&self) -> Result<bool> {
        self.reevaluate_page(None).await
    }

    pub(crate) async fn reevaluate_owned_page(&self, owner: super::WorkerOwner) -> Result<bool> {
        if self
            .pending_activity
            .try_lock()
            .is_ok_and(|pending| pending.is_some())
        {
            let queue = self.clone();
            let worker = owner.clone();
            let saved = self
                .run(move |db| queue.commit_pending_activity(db, &worker).map(|_| ()))
                .await;
            match saved {
                Ok(()) | Err(PolicyError::StorageUnavailable | PolicyError::StaleObservation) => {}
                Err(error) => return Err(error),
            }
        }
        self.reevaluate_page(Some(owner)).await
    }

    async fn reevaluate_page(&self, owner: Option<super::WorkerOwner>) -> Result<bool> {
        let pending = self
            .read::<_, PolicyError>(|tx| {
                Ok(tx.query_row(
                    "SELECT EXISTS (SELECT 1 FROM sync_policy_reevaluation)
                       OR EXISTS (SELECT 1 FROM sync_pending_routes)",
                    [],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await?;
        if !pending {
            return Ok(false);
        }
        self.write(move |tx| {
            if let Some(owner) = owner {
                owner.check()?;
            }
            reevaluate_page(tx)
        })
        .await
    }

    pub(crate) async fn recover_observations(&self) -> Result<()> {
        let queue = self.clone();
        self.run(move |db| {
            let mut pending = queue
                .pending_activity
                .lock()
                .map_err(|_| PolicyError::StorageUnavailable)?;
            let tx = db.transaction_with_behavior(super::TransactionBehavior::Immediate)?;
            if let Some(read) = pending.as_ref() {
                match read.finish(&tx) {
                    Ok(_) | Err(PolicyError::StaleObservation | PolicyError::InvalidActivity) => {}
                    Err(error) => return Err(error),
                }
            }
            PolicyStore::recover_observations(&tx)?;
            super::policy::fence_legacy_export_routes(&tx)?;
            tx.commit()?;
            pending.take();
            Ok(())
        })
        .await
    }

    /// Recheck a delivery's owned activity before native export. Files and
    /// SQLite are also pinned to their selected exact version by the capture
    /// worker. Record future evidence before deciding to defer the selection.
    pub(crate) fn verify_activity(
        &self,
        delivery: &Delivery,
        owner: &super::WorkerOwner,
        read: impl FnOnce() -> antiburn_cloud_capture::Result<
            antiburn_cloud_capture::activity::ActivityEvidence,
        >,
    ) -> antiburn_cloud_capture::Result<()> {
        use antiburn_cloud_capture::{Error, TransportError};
        let offline = |_| Error::Transport(TransportError::Offline);
        let mut db = super::open(&self.path).map_err(offline)?;
        let key = observation_key(
            &super::policy::owner(delivery),
            &delivery.identity.source_id,
        )
        .map_err(|_| Error::InvalidIdentity)?;
        self.commit_pending_activity(&mut db, owner)
            .map_err(|_| Error::Busy)?;
        let tx = db
            .transaction_with_behavior(super::TransactionBehavior::Immediate)
            .map_err(|_| Error::Busy)?;
        owner.check().map_err(|_| Error::Busy)?;
        let fence = PolicyStore::begin_observation(&tx, &key)
            .map_err(|_| Error::Busy)?
            .ok_or(Error::Busy)?;
        tx.commit().map_err(|_| Error::Busy)?;
        let read = PendingActivityRead {
            fence,
            read_at_ms: now_ms(),
            observed: read(),
        };
        let mut pending = self.pending_activity.lock().map_err(|_| Error::Busy)?;
        *pending = Some(read);
        let (read, activity) = commit_activity(&mut db, owner, &mut pending)
            .map_err(|_| Error::Busy)?
            .ok_or(Error::Busy)?;
        read.observed?;
        if !activity.is_some_and(|activity| {
            activity.id == delivery.activity_key
                && activity.unix_millis == delivery.activity_at_ms
                && activity.verified_at(read.read_at_ms)
        }) {
            return Err(Error::SourceChanged);
        }
        Ok(())
    }

    fn commit_pending_activity(
        &self,
        db: &mut Connection,
        owner: &super::WorkerOwner,
    ) -> Result<()> {
        let mut pending = self
            .pending_activity
            .lock()
            .map_err(|_| PolicyError::StorageUnavailable)?;
        commit_activity(db, owner, &mut pending)?;
        Ok(())
    }
}

fn commit_activity(
    db: &mut Connection,
    owner: &super::WorkerOwner,
    pending: &mut Option<PendingActivityRead>,
) -> Result<Option<(PendingActivityRead, Option<Activity>)>> {
    let Some(read) = pending.as_ref() else {
        return Ok(None);
    };
    let tx = db.transaction_with_behavior(super::TransactionBehavior::Immediate)?;
    owner.check()?;
    let activity = match read.finish(&tx) {
        Ok(activity) => activity,
        Err(PolicyError::StaleObservation) => {
            // Restart already fenced this token and saved its conservative
            // boundary. A stale result cannot replace it.
            pending.take();
            return Err(PolicyError::StaleObservation);
        }
        Err(error) => return Err(error),
    };
    tx.commit()?;
    Ok(pending.take().map(|read| (read, activity)))
}

fn observation_key(owner: &PolicyOwner, source_id: &str) -> Result<String> {
    if source_id.is_empty() || source_id.len() > 512 || source_id.chars().any(char::is_control) {
        return Err(PolicyError::InvalidActivity);
    }
    Ok(serde_json::to_string(&(owner, source_id))?)
}

fn require_revision(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    revision: i64,
) -> Result<PolicySnapshot> {
    let policy = PolicyStore::load(tx, owner)?;
    if policy.revision != revision {
        return Err(PolicyError::StaleRevision {
            current: policy.revision,
        });
    }
    Ok(policy)
}

fn load_cursor(tx: &Transaction<'_>, owner: &str, root: &str) -> Result<SourceCursor> {
    let saved: Option<(i64, Option<String>, String)> = tx.query_row(
        "SELECT sequence, cursor, coverage FROM sync_source_cursors WHERE owner = ?1 AND root = ?2",
        params![owner, root],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    saved
        .map(|(sequence, cursor, coverage)| {
            Ok(SourceCursor {
                sequence,
                cursor,
                coverage: serde_json::from_str(&coverage)?,
            })
        })
        .transpose()
        .map(Option::unwrap_or_default)
}

fn submit_page(tx: &Transaction<'_>, page: SourcePage) -> Result<SourcePageResult> {
    if page.observations.len() > MAX_BATCH_DELIVERIES
        || page.root.is_empty()
        || page.root.len() > 512
        || page
            .next_cursor
            .as_ref()
            .is_some_and(|cursor| cursor.len() > MAX_DELIVERY_BYTES)
        || (!page.coverage.discovering && page.next_cursor.is_some())
    {
        return Err(PolicyError::InvalidRecord);
    }
    let policy = require_revision(tx, &page.owner, page.revision)?;
    let owner = serde_json::to_string(&page.owner)?;
    let cursor = load_cursor(tx, &owner, &page.root)?;
    if cursor.sequence != page.expected_sequence {
        return Err(PolicyError::StaleCursor);
    }
    let mut new_deliveries = 0;
    let mut bytes = 0;
    let mut batch = SelectionBatch::default();
    for observation in page.observations {
        let mut read = make_observation(tx, &page.owner, &page.root, observation)?;
        let encoded = match super::try_encode_bounded(&read, MAX_DELIVERY_BYTES)? {
            Some(encoded) => encoded,
            None => {
                read.evidence.routes.clear();
                read.evidence.routes_complete = false;
                read.capture_folders.clear();
                super::encode_bounded(&read, MAX_DELIVERY_BYTES)?
            }
        };
        bytes += encoded.len();
        if bytes > MAX_BATCH_BYTES {
            return Err(PolicyError::InvalidRecord);
        }
        let changed = tx.execute(
            "INSERT INTO sync_source_observations (owner, source_id, observation, read_at_ms)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (owner, source_id) DO UPDATE
             SET observation = excluded.observation, read_at_ms = excluded.read_at_ms
             WHERE excluded.read_at_ms >= sync_source_observations.read_at_ms",
            params![owner, read.source_id, encoded, read.evidence.read_at_ms],
        )?;
        if changed == 1 {
            new_deliveries += route_observation(tx, &owner, &policy, &read, &mut batch)?;
        }
    }
    let sequence = cursor
        .sequence
        .checked_add(1)
        .ok_or(PolicyError::InvalidRecord)?;
    tx.execute(
        "INSERT INTO sync_source_cursors (owner, root, sequence, cursor, coverage) VALUES (?1, ?2, ?3, ?4, ?5)
         ON CONFLICT (owner, root) DO UPDATE SET sequence = excluded.sequence,
             cursor = excluded.cursor, coverage = excluded.coverage",
        params![owner, page.root, sequence, page.next_cursor, serde_json::to_string(&page.coverage)?],
    )?;
    Ok(SourcePageResult {
        cursor: SourceCursor {
            sequence,
            cursor: page.next_cursor,
            coverage: page.coverage,
        },
        new_deliveries,
    })
}

fn make_observation(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    root: &str,
    observation: SourceObservation,
) -> Result<SavedObservation> {
    let SourceObservation {
        fence,
        source_id,
        locator,
        source_version,
        mut evidence,
        capture_folders,
    } = observation;
    if !fence.matches(&observation_key(owner, &source_id)?)
        || !locator.location.is_absolute()
        || locator.source_scope_id != root
        || evidence.source_scope != root
        || evidence.read_at_ms <= 0
        || evidence.read_at_ms > now_ms()
        || source_version.len() > 512
        || capture_folders.len() > 100
        || capture_folders.iter().any(|path| !path.is_absolute())
    {
        return Err(PolicyError::InvalidActivity);
    }
    if let Some(activity) = evidence.activity.take() {
        if activity.id.is_empty()
            || activity.id.len() > 512
            || activity.id.chars().any(char::is_control)
            || activity.unix_millis <= 0
            || source_version.is_empty()
        {
            return Err(PolicyError::InvalidActivity);
        }
        evidence.activity = match PolicyStore::record_activity(
            tx,
            &fence,
            &activity.id,
            activity.unix_millis,
            evidence.read_at_ms,
        ) {
            Ok(activity) => Some(activity),
            Err(PolicyError::InvalidActivity) => None,
            Err(error) => return Err(error),
        };
    }
    PolicyStore::finish_observation(tx, &fence)?;
    Ok(SavedObservation {
        source_id,
        locator,
        source_version,
        evidence,
        capture_folders,
    })
}

#[derive(Clone, Copy, Default)]
struct SelectionBatch {
    count: usize,
    bytes: usize,
}

impl SelectionBatch {
    fn admit(&mut self, bytes: usize) -> bool {
        if self.count == MAX_BATCH_DELIVERIES || self.bytes + bytes > MAX_BATCH_BYTES {
            return false;
        }
        self.count += 1;
        self.bytes += bytes;
        true
    }
}

/// Validate all destinations before writing any selection for this observation.
/// On overflow, commit the prefix that fits. Revisit the saved observation
/// with current authority and skip selections that already match.
fn route_observation(
    tx: &Transaction<'_>,
    owner: &str,
    policy: &PolicySnapshot,
    read: &SavedObservation,
    batch: &mut SelectionBatch,
) -> Result<usize> {
    let mut next_batch = *batch;
    let prepared = prepare_routes(tx, policy, read, &mut next_batch);
    let (selections, gap, pending) = match prepared {
        Ok(routes) => {
            *batch = next_batch;
            routes
        }
        Err(PolicyError::InvalidRecord) => {
            (Vec::new(), Some(CoverageGap::IncompleteEvidence), false)
        }
        Err(error) => return Err(error),
    };
    let mut new_deliveries = 0;
    for selection in selections {
        new_deliveries += save_delivery(tx, selection)?;
    }
    tx.execute(
        "UPDATE sync_source_observations SET gap = ?3 WHERE owner = ?1 AND source_id = ?2",
        params![
            owner,
            read.source_id,
            gap.map(|gap| serde_json::to_string(&gap)).transpose()?
        ],
    )?;
    if pending {
        tx.execute(
            "INSERT INTO sync_pending_routes (owner, source_id) VALUES (?1, ?2)
             ON CONFLICT DO NOTHING",
            params![owner, read.source_id],
        )?;
    } else {
        tx.execute(
            "DELETE FROM sync_pending_routes WHERE owner = ?1 AND source_id = ?2",
            params![owner, read.source_id],
        )?;
    }
    Ok(new_deliveries)
}

type PreparedRoutes = (Vec<PreparedSelection>, Option<CoverageGap>, bool);

fn prepare_routes(
    tx: &Transaction<'_>,
    policy: &PolicySnapshot,
    read: &SavedObservation,
    batch: &mut SelectionBatch,
) -> Result<PreparedRoutes> {
    let destinations = match resolve(policy, &read.evidence) {
        Routing::Matched(destinations) => destinations,
        Routing::UnknownActivity => {
            return Ok((Vec::new(), Some(CoverageGap::UnknownActivity), false));
        }
        Routing::IncompleteEvidence => {
            return Ok((Vec::new(), Some(CoverageGap::IncompleteEvidence), false));
        }
    };
    let (cwd, cwd_destinations) = export_routes(policy, &read.evidence, false)?;
    let (pinned, pinned_destinations) = if read.locator.format == CaptureSourceKind::PiJsonl {
        export_routes(policy, &read.evidence, true)?
    } else {
        Default::default()
    };
    let mut selections = Vec::new();
    let mut destination_ids = BTreeSet::new();
    let mut gap = None;
    let mut pending = false;
    for (workspace, _) in destinations {
        let (approvals, folders, evidence) = if let Some(ids) = cwd_destinations.get(&workspace)
            && !read.capture_folders.is_empty()
        {
            (ids.clone(), read.capture_folders.as_slice(), &cwd)
        } else if let Some(ids) = pinned_destinations.get(&workspace) {
            (ids.clone(), &[][..], &pinned)
        } else {
            gap = Some(CoverageGap::IncompleteEvidence);
            continue;
        };
        // Two membership generations cannot share one delivery row.
        if !destination_ids.insert(workspace.id.clone()) {
            return Err(PolicyError::InvalidRecord);
        }
        let Some(selection) = prepare_delivery(tx, read, workspace, approvals, folders, evidence)?
        else {
            continue;
        };
        if !pending && batch.admit(selection.selection.len() + evidence.len()) {
            selections.push(selection);
        } else {
            pending = true;
        }
    }
    Ok((selections, gap, pending))
}

/// Keep only routes that the selected export can recheck. A CWD export checks
/// the directory, so an origin attached to that directory cannot authorize it.
pub(super) fn export_evidence(source: &SourceEvidence, pinned_pi: bool) -> SourceEvidence {
    let mut evidence = source.clone();
    evidence.routes.retain_mut(|route| {
        if pinned_pi {
            return route.is_pinned_pi();
        }
        if let RouteEvidence::OwnedCwd(folder) = route {
            folder.checkout_origin = None;
            return true;
        }
        false
    });
    evidence
}

type Destinations = std::collections::BTreeMap<Workspace, BTreeSet<i64>>;

fn export_routes(
    policy: &PolicySnapshot,
    source: &SourceEvidence,
    pinned_pi: bool,
) -> Result<(Vec<u8>, Destinations)> {
    let evidence = export_evidence(source, pinned_pi);
    let Routing::Matched(routes) = resolve(policy, &evidence) else {
        return Ok(Default::default());
    };
    Ok((
        super::encode_bounded(&evidence, MAX_DELIVERY_BYTES)?,
        routes,
    ))
}

struct PreparedSelection {
    delivery: Delivery,
    selection: Vec<u8>,
    evidence: Vec<u8>,
    stale_id: Option<String>,
    cancelled_id: Option<String>,
    insert: bool,
}

fn prepare_delivery(
    tx: &Transaction<'_>,
    read: &SavedObservation,
    workspace: Workspace,
    approval_ids: BTreeSet<i64>,
    approved_folders: &[PathBuf],
    evidence: &[u8],
) -> Result<Option<PreparedSelection>> {
    let activity = read
        .evidence
        .activity
        .as_ref()
        .ok_or(PolicyError::InvalidActivity)?;
    struct SavedSelection {
        id: String,
        state: String,
        export_started: bool,
        version_changed: bool,
        selection: Vec<u8>,
        evidence: Option<Vec<u8>>,
    }
    let saved = tx
        .query_row(
            "SELECT capture_id, state, export_started,
                    json_extract(CAST(selection AS TEXT), '$.source_version') IS NOT ?7,
                    selection, evidence
               FROM sync_deliveries LEFT JOIN sync_delivery_policy USING (capture_id)
         WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND destination_id = ?4
           AND source_id = ?5 AND activity_key = ?6",
            params![
                workspace.owner.issuer,
                workspace.owner.resource,
                workspace.owner.account_id,
                workspace.id,
                read.source_id,
                activity.id,
                read.source_version,
            ],
            |row| {
                Ok(SavedSelection {
                    id: row.get(0)?,
                    state: row.get(1)?,
                    export_started: row.get(2)?,
                    version_changed: row.get(3)?,
                    selection: row.get(4)?,
                    evidence: row.get(5)?,
                })
            },
        )
        .optional()?;
    let (selected_id, stale_id, cancelled_id) = match &saved {
        Some(saved) if !saved.export_started && saved.state == "selected" => {
            (Some(&saved.id), None, None)
        }
        Some(saved) if !saved.export_started && saved.state == "stale" && saved.version_changed => {
            (None, Some(saved.id.clone()), None)
        }
        Some(saved)
            if saved.state == "cancelled" && (!saved.export_started || saved.version_changed) =>
        {
            (None, None, Some(saved.id.clone()))
        }
        Some(_) => return Ok(None),
        None => (None, None, None),
    };
    let capture_id = match selected_id {
        Some(capture_id) => capture_id.clone(),
        None => tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?,
    };
    let delivery = Delivery {
        identity: CaptureIdentity {
            capture_id,
            account_id: workspace.owner.account_id,
            destination_id: workspace.id,
            source_id: read.source_id.clone(),
        },
        service: Service {
            resource: workspace.owner.resource,
            issuer: workspace.owner.issuer,
        },
        membership_generation: workspace.membership_generation,
        locator: read.locator.clone(),
        source_version: read.source_version.clone(),
        activity_key: activity.id.clone(),
        activity_at_ms: activity.unix_millis,
        approval_ids,
        approved_folders: approved_folders.to_vec(),
    };
    if super::policy::prior_activity_delivery(tx, &delivery)? {
        return Ok(None);
    }
    let selection = delivery.encode()?;
    if saved.as_ref().is_some_and(|saved| {
        saved.selection == selection && saved.evidence.as_deref() == Some(evidence)
    }) {
        return Ok(None);
    }
    let insert = saved.is_none() || cancelled_id.is_some();
    Ok(Some(PreparedSelection {
        delivery,
        selection,
        evidence: evidence.to_vec(),
        stale_id,
        cancelled_id,
        insert,
    }))
}

fn save_delivery(tx: &Transaction<'_>, prepared: PreparedSelection) -> Result<usize> {
    let PreparedSelection {
        delivery,
        selection,
        evidence,
        stale_id,
        cancelled_id,
        insert,
    } = prepared;
    let capture_id = &delivery.identity.capture_id;
    if let Some(cancelled_id) = cancelled_id {
        tx.execute(
            "UPDATE sync_deliveries SET activity_key = char(0) || capture_id WHERE capture_id = ?1",
            [cancelled_id],
        )?;
    }
    // Free the activity key only if export did not start. Keep the capture ID
    // and evidence so the worker can release any local state.
    tx.execute(
        "UPDATE sync_deliveries SET state = 'cancelled', ready_at_ms = 0,
             activity_key = char(0) || capture_id
         WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND destination_id = ?4
           AND source_id = ?5 AND activity_key != ?6 AND activity_at_ms <= ?7
           AND state = 'selected' AND export_started = 0",
        params![
            delivery.service.issuer,
            delivery.service.resource,
            delivery.identity.account_id,
            delivery.identity.destination_id,
            delivery.identity.source_id,
            delivery.activity_key,
            delivery.activity_at_ms,
        ],
    )?;
    let inserted = if let Some(stale_id) = stale_id {
        tx.execute(
            "DELETE FROM sync_delivery_policy WHERE capture_id = ?1",
            [&stale_id],
        )?;
        tx.execute(
            "UPDATE sync_deliveries SET capture_id = ?2, activity_at_ms = ?3,
                 selection = ?4, state = 'selected', ready_at_ms = 0, failures = 0
             WHERE capture_id = ?1",
            params![stale_id, capture_id, delivery.activity_at_ms, selection],
        )?
    } else if insert {
        tx.execute(
            "INSERT INTO sync_deliveries (
                capture_id, issuer, resource, account_id, destination_id, source_id,
                activity_key, activity_at_ms, selection
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)",
            params![
                capture_id,
                delivery.service.issuer,
                delivery.service.resource,
                delivery.identity.account_id,
                delivery.identity.destination_id,
                delivery.identity.source_id,
                delivery.activity_key,
                delivery.activity_at_ms,
                selection
            ],
        )?
    } else {
        tx.execute(
            "UPDATE sync_deliveries SET selection = ?2, activity_at_ms = ?3, ready_at_ms = 0
             WHERE capture_id = ?1 AND selection != ?2",
            params![capture_id, selection, delivery.activity_at_ms],
        )?;
        0
    };
    tx.execute(
        "INSERT INTO sync_delivery_policy (capture_id, evidence) VALUES (?1, ?2)
         ON CONFLICT (capture_id) DO UPDATE SET evidence = excluded.evidence",
        params![capture_id, evidence],
    )?;
    Ok(inserted)
}

pub(super) fn schedule_reevaluation(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    revision: i64,
) -> Result<()> {
    tx.execute(
        "INSERT INTO sync_policy_reevaluation (owner, revision, after_source) VALUES (?1, ?2, '')
         ON CONFLICT (owner) DO UPDATE SET revision = excluded.revision, after_source = ''",
        params![serde_json::to_string(owner)?, revision],
    )?;
    Ok(())
}

fn reevaluate_page(tx: &Transaction<'_>) -> Result<bool> {
    let pending: Option<(String, Vec<u8>)> = tx
        .query_row(
            "SELECT owner, observation FROM sync_pending_routes
             JOIN sync_source_observations USING (owner, source_id)
             ORDER BY owner, source_id LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let mut batch = SelectionBatch::default();
    if let Some((owner, bytes)) = pending {
        let policy = PolicyStore::load(tx, &serde_json::from_str(&owner)?)?;
        let read = serde_json::from_slice(&bytes)?;
        route_observation(tx, &owner, &policy, &read, &mut batch)?;
        return Ok(true);
    }

    let work: Option<(String, i64, String)> = tx.query_row(
        "SELECT owner, revision, after_source FROM sync_policy_reevaluation ORDER BY owner LIMIT 1",
        [],
        |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
    ).optional()?;
    let Some((owner, revision, after_source)) = work else {
        return Ok(false);
    };
    let policy = require_revision(tx, &serde_json::from_str(&owner)?, revision)?;
    let mut statement = tx.prepare(
        "SELECT source_id, observation FROM sync_source_observations
         WHERE owner = ?1 AND source_id > ?2 ORDER BY source_id LIMIT ?3",
    )?;
    let mut rows = statement.query(params![owner, after_source, MAX_BATCH_DELIVERIES])?;
    let mut read_bytes = 0;
    let mut last = None;
    while let Some(row) = rows.next()? {
        let bytes: Vec<u8> = row.get(1)?;
        if bytes.len() > MAX_DELIVERY_BYTES {
            return Err(PolicyError::InvalidRecord);
        }
        read_bytes += bytes.len();
        if read_bytes > MAX_BATCH_BYTES {
            break;
        }
        let read = serde_json::from_slice(&bytes)?;
        route_observation(tx, &owner, &policy, &read, &mut batch)?;
        last = Some(row.get::<_, String>(0)?);
    }
    if let Some(last) = last {
        tx.execute(
            "UPDATE sync_policy_reevaluation SET after_source = ?2 WHERE owner = ?1",
            params![owner, last],
        )?;
    } else {
        tx.execute(
            "DELETE FROM sync_policy_reevaluation WHERE owner = ?1",
            [owner],
        )?;
    }
    Ok(true)
}

pub(super) fn coverage(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<Coverage> {
    let policy = PolicyStore::load(tx, owner)?;
    if policy.approvals.is_empty() {
        return Ok(Coverage {
            discovering: false,
            gaps: Default::default(),
        });
    }
    let owner_key = serde_json::to_string(owner)?;
    let inventory: Option<String> = tx
        .query_row(
            "SELECT coverage FROM sync_source_inventory WHERE owner = ?1 AND revision = ?2",
            params![owner_key, policy.revision],
            |row| row.get(0),
        )
        .optional()?;
    let mut result: Coverage = inventory
        .map(|value| serde_json::from_str(&value))
        .transpose()?
        .unwrap_or_default();
    let recovery: bool = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM sync_deliveries
             WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
               AND state = 'recovery_required' AND spool_released = 0
         )",
        params![owner.issuer, owner.resource, owner.account_id],
        |row| row.get(0),
    )?;
    if recovery {
        result.gaps.insert(CoverageGap::StorageUnavailable);
    }
    result.discovering |= tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_policy_reevaluation WHERE owner = ?1)
           OR EXISTS (SELECT 1 FROM sync_pending_routes WHERE owner = ?1)",
        [&owner_key],
        |row| row.get::<_, bool>(0),
    )?;
    let scopes = policy
        .approvals
        .iter()
        .map(|approval| &approval.source_scope)
        .collect::<std::collections::BTreeSet<_>>();
    for scope in scopes {
        let cursor = load_cursor(tx, &owner_key, scope)?;
        result.discovering |= cursor.coverage.discovering;
        result.gaps.extend(cursor.coverage.gaps);
    }
    let mut statement = tx.prepare(
        "SELECT DISTINCT gap FROM sync_source_observations WHERE owner = ?1 AND gap IS NOT NULL",
    )?;
    let mut rows = statement.query([&owner_key])?;
    while let Some(row) = rows.next()? {
        let gap: String = row.get(0)?;
        result.gaps.insert(serde_json::from_str(&gap)?);
    }
    PolicyStore::merge_recorded_coverage(tx, owner, result)
}

#[cfg(all(test, unix))]
#[path = "../tests/observations_integration_tests.rs"]
mod tests;
