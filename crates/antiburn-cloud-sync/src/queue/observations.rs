//! Durable source pages and revision-checked reevaluation behind the cursor.

use super::{
    Delivery, FolderProof, LiveOriginProof, MAX_BATCH_BYTES, MAX_BATCH_DELIVERIES,
    MAX_DELIVERY_BYTES, Queue, Service, now_ms, valid_fingerprint, valid_folder_proofs,
    valid_recorded_cwds,
};
use crate::policy::{
    Activity, ApprovalRule, Coverage, CoverageGap, ObservationFence, PolicyError, PolicyOwner,
    PolicySnapshot, PolicyStore, RouteEvidence, Routing, SourceEvidence, Workspace, resolve,
};
use antiburn_cloud_capture::activity::ActivityEvidence;
use antiburn_cloud_capture::{CaptureIdentity, CaptureSourceKind, SourceLocator};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

type Result<T> = std::result::Result<T, PolicyError>;
// Each workspace can write one bounded selection and one bounded evidence row.
const WORKSPACES_PER_TRANSACTION: usize = MAX_BATCH_BYTES / (2 * MAX_DELIVERY_BYTES);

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
    /// Set by `Queue::verify_accepted_activity` or `Queue::verify_lookup`.
    /// This read has no measured version and cannot supply a delivery.
    pub verified_no_work: bool,
    /// Digest of an exact provider title or clear. An unavailable read supplies
    /// `None` and does not replace the last verified title state.
    pub title_fingerprint: Option<String>,
    pub evidence: SourceEvidence,
    /// Exact CWD paths checked by the reader. These constrain the provider
    /// export, but only the resolver's saved approval IDs grant upload consent.
    pub capture_folders: Vec<PathBuf>,
    /// Full sorted CWD set from provider evidence, including unrouted paths.
    pub recorded_cwds: Option<Vec<PathBuf>>,
    /// The complete directory identities and boundaries checked for owned CWDs.
    pub folder_proofs: Vec<FolderProof>,
    /// The CWD whose absence the host verified for a historical Pi origin.
    pub pi_origin_cwd: Option<PathBuf>,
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
pub(super) struct SavedObservation {
    source_id: String,
    locator: SourceLocator,
    source_version: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    relationship_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    claude_claim_sequence: Option<i64>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    verified_no_work: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    title: Option<TitleSelection>,
    pub(super) evidence: SourceEvidence,
    capture_folders: Vec<PathBuf>,
    #[serde(default)]
    recorded_cwds: Option<Vec<PathBuf>>,
    #[serde(default)]
    folder_proofs: Vec<FolderProof>,
    #[serde(default)]
    pi_origin_cwd: Option<PathBuf>,
    #[serde(default)]
    policy_revision: Option<i64>,
}

#[derive(Deserialize, Serialize)]
struct TitleSelection {
    fingerprint: String,
    sequence: i64,
    available: bool,
}

/// Keep the provider activity unchanged for first-read and export checks.
/// Only the selection and exact receipt keys depend on the proved edge.
pub(super) fn selection_activity<'a>(
    activity: &'a str,
    relationship: Option<&str>,
) -> std::borrow::Cow<'a, str> {
    match relationship {
        Some(digest) => format!("{activity}:relationship-v1:{digest}").into(),
        None => activity.into(),
    }
}

impl SavedObservation {
    pub(super) fn activity_key(&self) -> Result<String> {
        let activity = self
            .evidence
            .activity
            .as_ref()
            .ok_or(PolicyError::InvalidActivity)?;
        let key = selection_activity(&activity.id, self.relationship_digest.as_deref());
        if let Some(sequence) = self.claude_claim_sequence {
            return Ok(format!("{key}:claude-claim-v1:{sequence}"));
        }
        Ok(match &self.title {
            Some(title) if title.available => {
                format!("{}:title-v1:{}:{}", key, title.sequence, title.fingerprint)
            }
            _ => key.into_owned(),
        })
    }

    fn lookup_digest(&self) -> Option<String> {
        let activity = self.evidence.activity.as_ref()?;
        super::lookup::digest(
            &self.locator,
            &selection_activity(&activity.id, self.relationship_digest.as_deref()),
            activity.unix_millis,
            self.title
                .as_ref()
                .filter(|title| title.available)
                .map(|title| title.fingerprint.as_str()),
        )
    }
}

#[derive(Deserialize, Serialize)]
struct PendingPage {
    revision: i64,
    sequence: i64,
    next_cursor: Option<String>,
    coverage: Coverage,
    sources: Vec<String>,
    next_source: usize,
    routing: RoutingPosition,
    new_deliveries: usize,
}

#[derive(Default, Deserialize, Serialize)]
struct RoutingPosition {
    next_workspace: usize,
    incomplete: bool,
    #[serde(default)]
    workspace_access: bool,
}

struct RoutingTurn {
    added: usize,
    complete: bool,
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

/// One export read whose exact activity has not committed yet.
pub(super) struct PendingActivityRead {
    fence: ObservationFence,
    read_at_ms: i64,
    observed: antiburn_cloud_capture::Result<ActivityEvidence>,
}

impl PendingActivityRead {
    fn finish(&self, tx: &Transaction<'_>) -> Result<Option<Activity>> {
        let activity = match &self.observed {
            Ok(ActivityEvidence::Verified {
                latest_unix_millis,
                fingerprint,
            }) => match PolicyStore::record_activity(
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
                    None
                }
                Err(error) => return Err(error),
            },
            _ => None,
        };
        PolicyStore::finish_observation(tx, &self.fence)?;
        Ok(activity)
    }
}

pub(super) fn migrate(db: &mut Connection) -> rusqlite::Result<()> {
    let tx = db.transaction()?;
    tx.execute_batch(
        "CREATE TABLE IF NOT EXISTS sync_source_cursors (
             owner TEXT NOT NULL, root TEXT NOT NULL, sequence INTEGER NOT NULL,
             cursor TEXT, coverage TEXT NOT NULL, PRIMARY KEY (owner, root)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_source_inventory (
             owner TEXT PRIMARY KEY NOT NULL, revision INTEGER NOT NULL, coverage TEXT NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_inventory_finished (
             owner TEXT NOT NULL, root TEXT NOT NULL, revision INTEGER NOT NULL,
             PRIMARY KEY(owner, root)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_source_observations (
             owner TEXT NOT NULL, source_id TEXT NOT NULL, observation BLOB NOT NULL,
             read_at_ms INTEGER NOT NULL, gap TEXT, PRIMARY KEY (owner, source_id)
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_policy_reevaluation (
             owner TEXT PRIMARY KEY NOT NULL, revision INTEGER NOT NULL, after_source TEXT NOT NULL
         ) STRICT;
         CREATE TABLE IF NOT EXISTS sync_pending_source_pages (
             owner TEXT NOT NULL, root TEXT NOT NULL, work TEXT NOT NULL,
             PRIMARY KEY (owner, root)
         ) STRICT;",
    )?;
    let scoped = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM pragma_table_info('sync_source_observations')
             WHERE name = 'source_scope'
         )",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !scoped {
        tx.execute_batch(
            "ALTER TABLE sync_source_observations ADD COLUMN source_scope TEXT;
             ALTER TABLE sync_source_observations ADD COLUMN seen_sequence INTEGER NOT NULL DEFAULT 0;
             UPDATE sync_source_observations
             SET source_scope = json_extract(CAST(observation AS TEXT), '$.locator.source_scope_id');
             ALTER TABLE sync_source_cursors ADD COLUMN sweep_start INTEGER NOT NULL DEFAULT 0;
             ALTER TABLE sync_source_cursors ADD COLUMN complete_start INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    let reevaluation_routing = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM pragma_table_info('sync_policy_reevaluation') WHERE name = 'routing'
         )",
        [],
        |row| row.get::<_, bool>(0),
    )?;
    if !reevaluation_routing {
        tx.execute_batch("ALTER TABLE sync_policy_reevaluation ADD COLUMN routing TEXT;")?;
    }
    let has_routing_stale: bool = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM pragma_table_info('sync_lookup_receipts') WHERE name = 'routing_stale'
         )",
        [],
        |row| row.get(0),
    )?;
    if !has_routing_stale {
        tx.execute_batch(
            "ALTER TABLE sync_lookup_receipts ADD COLUMN routing_stale INTEGER NOT NULL DEFAULT 0;",
        )?;
    }
    let legacy_routes: bool = tx.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'sync_pending_routes'
         )",
        [],
        |row| row.get(0),
    )?;
    if legacy_routes {
        // Older builds could commit the provider cursor before all destinations
        // were selected. Route their saved observations under current policy.
        tx.execute_batch(
            "INSERT INTO sync_policy_reevaluation (owner, revision, after_source)
             SELECT DISTINCT p.owner, a.revision, ''
             FROM sync_pending_routes p JOIN cloud_policy_account a USING (owner)
             WHERE true
             ON CONFLICT (owner) DO UPDATE
             SET revision = excluded.revision, after_source = '', routing = NULL;
             DELETE FROM sync_pending_routes
             WHERE owner IN (SELECT owner FROM cloud_policy_account);",
        )?;
    }
    tx.execute_batch(
        "CREATE INDEX IF NOT EXISTS sync_current_source_gaps
         ON sync_source_observations (owner, source_scope, seen_sequence, gap)
         WHERE gap IS NOT NULL;",
    )?;
    tx.commit()
}

impl Queue {
    /// Check whether this discovery pass can read another provider page.
    pub async fn source_scan_is_current(&self, owner: &PolicyOwner, revision: i64) -> Result<bool> {
        let owner = owner.clone();
        self.read(move |tx| {
            let current = tx.query_row(
                "SELECT EXISTS (SELECT 1 FROM cloud_policy_account
                 WHERE owner = ?1 AND revision = ?2)",
                params![serde_json::to_string(&owner)?, revision],
                |row| row.get::<_, bool>(0),
            )?;
            Ok(current && !Queue::paused_in(tx, &owner)?)
        })
        .await
    }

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

    /// Acquire a source read fence before inspecting activity. Defer the read
    /// while a reader owns the fence or reevaluation is routing this source.
    /// Release any committed fence if the caller stops waiting before receipt.
    /// Leave the source cursor unchanged when a read is deferred.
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
                if reevaluating_source(&tx, &owner)?.as_deref() == Some(source_id.as_str()) {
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

    /// Release a reader whose result could not be saved. Later observations
    /// retain the earliest time at which the failed reader could have seen it.
    pub async fn interrupt_observation(&self, fence: ObservationFence) -> Result<()> {
        self.write(move |tx| PolicyStore::interrupt_observation(tx, &fence))
            .await
    }

    /// Record the observed date before route checks or export sizing. Keep the
    /// fence active so no later reader can publish ahead of this source page.
    pub async fn record_observed_activity(
        &self,
        fence: &ObservationFence,
        activity: Option<Activity>,
        read_at_ms: i64,
    ) -> Result<Option<Activity>> {
        let fence = fence.clone();
        self.write(move |tx| {
            let activity = record_activity(tx, &fence, activity, read_at_ms)?;
            PolicyStore::mark_read_complete(tx, &fence)?;
            Ok(activity)
        })
        .await
    }

    /// Skip export measurement only when the last complete observation and all
    /// current receipts cover this OpenCode activity. Routing checks again.
    pub async fn verify_accepted_activity(
        &self,
        policy: &PolicySnapshot,
        observation: &mut SourceObservation,
    ) -> Result<()> {
        self.verify_accepted_activity_if(policy, observation, |_, _, _, _| Ok(true))
            .await
    }

    /// Check each accepted version against the host's local index in the same
    /// snapshot as its receipt. Return false from `bound` to require measurement.
    pub async fn verify_accepted_activity_if(
        &self,
        policy: &PolicySnapshot,
        observation: &mut SourceObservation,
        bound: impl Fn(&Transaction<'_>, &PolicyOwner, &str, &str) -> rusqlite::Result<bool>
        + Send
        + 'static,
    ) -> Result<()> {
        observation.verified_no_work = false;
        if !matches!(
            observation.locator.format,
            CaptureSourceKind::OpenCodeSqliteV2 | CaptureSourceKind::CursorIdeComposer
        ) || observation.title_fingerprint.is_some()
            || !observation.source_version.is_empty()
        {
            return Ok(());
        }
        let Routing::Matched(destinations) = resolve(policy, &observation.evidence) else {
            return Ok(());
        };
        let Some(workspace) = destinations.keys().next() else {
            return Ok(());
        };
        let owner = workspace.owner.clone();
        if !observation
            .fence
            .matches(&observation_key(&owner, &observation.source_id)?)
        {
            return Err(PolicyError::InvalidActivity);
        }
        let revision = policy.revision;
        let current = observation.clone();
        observation.verified_no_work = self
            .read(move |tx| -> Result<bool> {
                if Queue::paused_in(tx, &owner)? || PolicyStore::revision(tx, &owner)? != revision {
                    return Ok(false);
                }
                let owner_key = serde_json::to_string(&owner)?;
                let previous: Option<Vec<u8>> = tx
                    .query_row(
                        "SELECT observation FROM sync_source_observations
                         WHERE owner = ?1 AND source_id = ?2 AND gap IS NULL
                           AND length(observation) <= ?3",
                        params![owner_key, current.source_id, MAX_DELIVERY_BYTES],
                        |row| row.get(0),
                    )
                    .optional()?;
                let Some(previous) = previous else {
                    return Ok(false);
                };
                let mut read: SavedObservation = serde_json::from_slice(&previous)?;
                read.evidence.read_at_ms = current.evidence.read_at_ms;
                if read.policy_revision != Some(revision)
                    || read.relationship_digest != current.fence.relationship_digest
                    || read.source_id != current.source_id
                    || serde_json::to_vec(&read.locator)? != serde_json::to_vec(&current.locator)?
                    || read.evidence != current.evidence
                    || read.capture_folders != current.capture_folders
                    || read.folder_proofs != current.folder_proofs
                    || read.recorded_cwds != current.recorded_cwds
                    || read.title.is_some()
                    || (!read.verified_no_work && read.source_version.is_empty())
                {
                    return Ok(false);
                }
                for workspace in destinations.keys() {
                    if let Some(digest) = read.lookup_digest()
                        && super::lookup::restored(
                            tx,
                            workspace,
                            &read.source_id,
                            &digest,
                            revision,
                        )?
                        && bound(
                            tx,
                            &workspace.owner,
                            &read.source_id,
                            &format!("lookup-v1:{digest}"),
                        )?
                    {
                        continue;
                    }
                    let Some(version) = accepted_activity_version(tx, workspace, &read)? else {
                        return Ok(false);
                    };
                    if !bound(tx, &workspace.owner, &read.source_id, &version)? {
                        return Ok(false);
                    }
                }
                Ok(true)
            })
            .await?;
        Ok(())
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
                .run_on_database::<_, super::QueueError>(move |queue| {
                    Ok((|| -> rusqlite::Result<bool> {
                        let mut db = super::open(queue)?;
                        let tx =
                            db.transaction_with_behavior(super::TransactionBehavior::Immediate)?;
                        let released = fence.release(&tx)?;
                        tx.commit()?;
                        Ok(released)
                    })())
                })
                .await;
            if matches!(result, Ok(Ok(true))) {
                self.publish_change();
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

    /// Save observations, route them in bounded writes, then advance the cursor.
    /// A stale page only records first-read times and releases read tokens.
    /// A failed stage releases its tokens without advancing the cursor.
    pub async fn submit_source_page(&self, page: SourcePage) -> Result<SourcePageResult> {
        let owner = page.owner.clone();
        let root = page.root.clone();
        let fences: Vec<_> = page
            .observations
            .iter()
            .map(|observation| observation.fence.clone())
            .collect();
        match self.write(move |tx| stage_page(tx, page)).await {
            Ok(result) => result?,
            Err(error) => {
                self.write(move |tx| {
                    for fence in fences {
                        match PolicyStore::interrupt_observation(tx, &fence) {
                            Ok(()) | Err(PolicyError::StaleObservation) => {}
                            Err(error) => return Err(error),
                        }
                    }
                    Ok(())
                })
                .await?;
                return Err(error);
            }
        }
        self.resume_source_page(&owner, &root)
            .await?
            .ok_or(PolicyError::StaleCursor)
    }

    /// Finish any page interrupted after its observations committed. Call before
    /// reading the provider. A different revision leaves the cursor unchanged.
    pub async fn resume_source_page(
        &self,
        owner: &PolicyOwner,
        root: &str,
    ) -> Result<Option<SourcePageResult>> {
        let owner_key = serde_json::to_string(owner)?;
        let root = root.to_owned();
        let pending = {
            let owner_key = owner_key.clone();
            let root = root.clone();
            self.read(move |tx| {
                Ok::<_, PolicyError>(tx.query_row(
                    "SELECT EXISTS (
                         SELECT 1 FROM sync_pending_source_pages WHERE owner = ?1 AND root = ?2
                     )",
                    params![owner_key, root],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await?
        };
        if !pending {
            return Ok(None);
        }
        loop {
            let (owner, owner_key, root) = (owner.clone(), owner_key.clone(), root.clone());
            match self
                .write(move |tx| resume_page(tx, &owner, &owner_key, &root))
                .await?
            {
                PageTurn::Pending => continue,
                PageTurn::Finished(result) => return Ok(result),
            }
        }
    }

    /// Find staged pages for approved scopes even when provider inventory
    /// cannot reopen them. The host can finish them without new source reads.
    pub async fn pending_approved_source_scopes(
        &self,
        owner: &PolicyOwner,
        revision: i64,
    ) -> Result<Vec<String>> {
        let owner = owner.clone();
        self.read(move |tx| {
            if PolicyStore::revision(tx, &owner)? != revision || Queue::paused_in(tx, &owner)? {
                return Ok(Vec::new());
            }
            let mut select = tx.prepare(
                "SELECT p.root FROM sync_pending_source_pages p
                 WHERE p.owner = ?1 AND EXISTS (
                     SELECT 1 FROM cloud_policy_approval a
                     WHERE a.owner = p.owner AND a.scope = p.root
                 )
                 ORDER BY p.root",
            )?;
            Ok(select
                .query_map([serde_json::to_string(&owner)?], |row| row.get(0))?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// Resume a round by exact store identity. Directory offsets do not survive
    /// a restart or a change in listing order. Always list the roots again.
    pub async fn finished_inventory_roots(
        &self,
        owner: &PolicyOwner,
        revision: i64,
    ) -> Result<BTreeSet<String>> {
        let owner = owner.clone();
        self.read(move |tx| {
            require_revision(tx, &owner, revision)?;
            let mut select = tx.prepare_cached(
                "SELECT root FROM sync_inventory_finished WHERE owner = ?1 AND revision = ?2",
            )?;
            Ok(select
                .query_map(params![serde_json::to_string(&owner)?, revision], |row| {
                    row.get(0)
                })?
                .collect::<rusqlite::Result<_>>()?)
        })
        .await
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
            if !coverage.discovering {
                tx.execute("DELETE FROM sync_inventory_finished WHERE owner = ?1",
                    [serde_json::to_string(&owner)?])?;
            }
            tx.execute(
                "INSERT INTO sync_source_inventory (owner, revision, coverage) VALUES (?1, ?2, ?3)
                 ON CONFLICT (owner) DO UPDATE SET revision = excluded.revision, coverage = excluded.coverage",
                params![serde_json::to_string(&owner)?, revision, serde_json::to_string(&coverage)?],
            )?;
            Ok(())
        }).await
    }

    /// Reevaluation uses only saved evidence. Run one bounded page and report
    /// whether work advanced. The runtime calls this while it dispatches.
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
            match self
                .run(move |db| queue.commit_pending_activity(db, &worker))
                .await
            {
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
                    "SELECT EXISTS (SELECT 1 FROM sync_policy_reevaluation)",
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
        let mut db = super::open(self).map_err(offline)?;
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
        self.publish_change();
        read.observed?;
        if !activity.is_some_and(|activity| {
            let key = delivery.activity_and_title().0;
            (activity.id == key
                || key
                    .rsplit_once(":relationship-v1:")
                    .is_some_and(|(id, digest)| id == activity.id && valid_fingerprint(digest)))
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
        if commit_activity(db, owner, &mut pending)?.is_some() {
            self.publish_change();
        }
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
            pending.take();
            return Err(PolicyError::StaleObservation);
        }
        Err(error) => return Err(error),
    };
    tx.commit()?;
    Ok(pending.take().map(|read| (read, activity)))
}

/// Bind each source read to its account and service.
pub(super) fn observation_key(owner: &PolicyOwner, source_id: &str) -> Result<String> {
    if source_id.is_empty() || source_id.len() > 512 || source_id.chars().any(char::is_control) {
        return Err(PolicyError::InvalidActivity);
    }
    Ok(serde_json::to_string(&(owner, source_id))?)
}

pub(super) fn require_revision(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    revision: i64,
) -> Result<()> {
    let current = PolicyStore::revision(tx, owner)?;
    if current != revision {
        return Err(PolicyError::StaleRevision { current });
    }
    Ok(())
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

fn stage_page(tx: &Transaction<'_>, page: SourcePage) -> Result<Result<()>> {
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
    match require_revision(tx, &page.owner, page.revision) {
        Ok(()) => (),
        Err(error @ PolicyError::StaleRevision { .. }) => return discard_page(tx, page, error),
        Err(error) => return Err(error),
    };
    let owner = serde_json::to_string(&page.owner)?;
    let cursor = load_cursor(tx, &owner, &page.root)?;
    let pending = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_pending_source_pages WHERE owner = ?1 AND root = ?2)",
        params![owner, page.root],
        |row| row.get::<_, bool>(0),
    )?;
    if cursor.sequence != page.expected_sequence
        || pending
        || reevaluating_source(tx, &owner)?.is_some_and(|source| {
            page.observations
                .iter()
                .any(|read| read.source_id == source)
        })
    {
        // A reader can acquire its fence before reevaluation starts. Keep its
        // first-read time without replacing the observation still being routed.
        return discard_page(tx, page, PolicyError::StaleCursor);
    }
    let sequence = cursor
        .sequence
        .checked_add(1)
        .ok_or(PolicyError::InvalidRecord)?;
    let mut sources = BTreeSet::new();
    let mut bytes = 0;
    for observation in page.observations {
        let mut read = make_observation(
            tx,
            &page.owner,
            &page.root,
            page.revision,
            sequence,
            observation,
        )?;
        // A sibling can dispute a launch and later release it without changing
        // this child's activity. An earlier accepted delivery cannot restore it.
        if read.locator.format == CaptureSourceKind::ClaudeJsonl
            && read.locator.native_agent_id.is_some()
            && read.relationship_digest.is_some()
        {
            let previous: Option<(Option<String>, Option<i64>)> = tx
                .query_row(
                    "SELECT json_extract(CAST(observation AS TEXT), '$.relationship_digest'),
                            json_extract(CAST(observation AS TEXT), '$.claude_claim_sequence')
                     FROM sync_source_observations WHERE owner = ?1 AND source_id = ?2",
                    params![owner, read.source_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            read.claude_claim_sequence = match previous {
                Some((digest, prior)) if digest == read.relationship_digest => prior,
                Some(_) => Some(sequence),
                None => None,
            };
        }
        if antiburn_cloud_capture::title::supports(read.locator.format) {
            let previous: Option<String> = tx
                .query_row(
                    "SELECT json_extract(CAST(observation AS TEXT), '$.title')
                   FROM sync_source_observations WHERE owner = ?1 AND source_id = ?2",
                    params![owner, read.source_id],
                    |row| row.get(0),
                )
                .optional()?
                .flatten();
            if let Some(previous) = previous {
                let mut previous: TitleSelection = serde_json::from_str(&previous)?;
                if let Some(current) = &mut read.title {
                    if current.fingerprint == previous.fingerprint {
                        current.sequence = previous.sequence;
                    }
                } else {
                    previous.available = false;
                    read.title = Some(previous);
                }
            }
        }
        let encoded = match super::try_encode_bounded(&read, MAX_DELIVERY_BYTES)? {
            Some(encoded) => encoded,
            None => {
                read.evidence.routes.clear();
                read.evidence.routes_complete = false;
                read.capture_folders.clear();
                read.recorded_cwds = None;
                read.folder_proofs.clear();
                read.pi_origin_cwd = None;
                super::encode_bounded(&read, MAX_DELIVERY_BYTES)?
            }
        };
        bytes += encoded.len();
        if bytes > MAX_BATCH_BYTES {
            return Err(PolicyError::InvalidRecord);
        }
        let changed = tx.execute(
            "INSERT INTO sync_source_observations (
                 owner, source_id, observation, read_at_ms, source_scope, seen_sequence
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT (owner, source_id) DO UPDATE
             SET observation = excluded.observation, read_at_ms = excluded.read_at_ms,
                 source_scope = excluded.source_scope, seen_sequence = excluded.seen_sequence
             WHERE excluded.read_at_ms >= sync_source_observations.read_at_ms
               AND (sync_source_observations.source_scope IS NULL
                    OR sync_source_observations.source_scope = excluded.source_scope)",
            params![
                owner,
                read.source_id,
                encoded,
                read.evidence.read_at_ms,
                page.root,
                sequence
            ],
        )?;
        if changed == 1 {
            // Keep the accepted copy for Sessions. A changed title or edge
            // needs a fresh lookup before routing can use the receipt again.
            if read.relationship_digest.is_some()
                || read
                    .title
                    .as_ref()
                    .is_some_and(|title| title.available && title.sequence == sequence)
            {
                tx.execute(
                    "UPDATE sync_lookup_receipts SET routing_stale = 1
                     WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND source_id = ?4
                       AND routing_stale = 0 AND activity_sha256 IS NOT ?5",
                    params![
                        page.owner.issuer,
                        page.owner.resource,
                        page.owner.account_id,
                        read.source_id,
                        read.lookup_digest()
                    ],
                )?;
            }
            sources.insert(read.source_id);
        } else {
            let seen = tx.execute(
                "UPDATE sync_source_observations SET seen_sequence = ?4
                 WHERE owner = ?1 AND source_id = ?2 AND source_scope = ?3",
                params![owner, read.source_id, page.root, sequence],
            )?;
            if seen != 1 {
                return Err(PolicyError::InvalidActivity);
            }
        }
    }
    let work = PendingPage {
        revision: page.revision,
        sequence,
        next_cursor: page.next_cursor,
        coverage: page.coverage,
        sources: sources.into_iter().collect(),
        next_source: 0,
        routing: RoutingPosition::default(),
        new_deliveries: 0,
    };
    tx.execute(
        "INSERT INTO sync_pending_source_pages (owner, root, work) VALUES (?1, ?2, ?3)",
        params![owner, page.root, serde_json::to_string(&work)?],
    )?;
    Ok(Ok(()))
}

enum PageTurn {
    Pending,
    Finished(Option<SourcePageResult>),
}

fn resume_page(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    owner_key: &str,
    root: &str,
) -> Result<PageTurn> {
    let work: Option<String> = tx
        .query_row(
            "SELECT work FROM sync_pending_source_pages WHERE owner = ?1 AND root = ?2",
            params![owner_key, root],
            |row| row.get(0),
        )
        .optional()?;
    let Some(work) = work else {
        return Ok(PageTurn::Finished(None));
    };
    let mut work: PendingPage = serde_json::from_str(&work)?;
    let cursor = load_cursor(tx, owner_key, root)?;
    if PolicyStore::revision(tx, owner)? != work.revision {
        // Uncommitted sightings cannot mark a source present in the next
        // page at this cursor. Reevaluation can still use the saved facts.
        tx.execute(
            "UPDATE sync_source_observations SET seen_sequence = ?4
             WHERE owner = ?1 AND source_scope = ?2 AND seen_sequence = ?3",
            params![owner_key, root, work.sequence, cursor.sequence],
        )?;
        delete_pending_page(tx, owner_key, root)?;
        return Ok(PageTurn::Finished(None));
    }
    let policy = (work.next_source < work.sources.len())
        .then(|| PolicyStore::load_for_scope(tx, owner, root))
        .transpose()?;
    let mut remaining = WORKSPACES_PER_TRANSACTION;
    while remaining > 0
        && let Some(policy) = &policy
        && let Some(source) = work.sources.get(work.next_source)
    {
        let encoded: Vec<u8> = tx.query_row(
            "SELECT observation FROM sync_source_observations
             WHERE owner = ?1 AND source_id = ?2 AND source_scope = ?3",
            params![owner_key, source, root],
            |row| row.get(0),
        )?;
        let read = serde_json::from_slice(&encoded)?;
        let turn = route_observation(
            tx,
            owner_key,
            policy,
            &read,
            &mut work.routing,
            &mut remaining,
        )?;
        work.new_deliveries += turn.added;
        if turn.complete {
            work.next_source += 1;
            work.routing = RoutingPosition::default();
        }
    }
    if work.next_source < work.sources.len() {
        tx.execute(
            "UPDATE sync_pending_source_pages SET work = ?3 WHERE owner = ?1 AND root = ?2",
            params![owner_key, root, serde_json::to_string(&work)?],
        )?;
        return Ok(PageTurn::Pending);
    }

    // A default cursor has no sweep. A partial sweep must never prove absence.
    let starts_sweep = cursor.sequence == 0 || !cursor.coverage.discovering;
    let complete = work.coverage.is_complete();
    tx.execute(
        "INSERT INTO sync_source_cursors
             (owner, root, sequence, cursor, coverage, sweep_start, complete_start)
         VALUES (?1, ?2, ?3, ?4, ?5, ?3, CASE WHEN ?7 THEN ?3 ELSE 0 END)
         ON CONFLICT (owner, root) DO UPDATE SET sequence = excluded.sequence,
             cursor = excluded.cursor, coverage = excluded.coverage,
             sweep_start = CASE WHEN ?6 THEN excluded.sequence ELSE sweep_start END,
             complete_start = CASE
                 WHEN ?7 AND ?6 THEN excluded.sequence
                 WHEN ?7 THEN max(complete_start, sweep_start)
                 ELSE complete_start END",
        params![
            owner_key,
            root,
            work.sequence,
            work.next_cursor,
            serde_json::to_string(&work.coverage)?,
            starts_sweep,
            complete
        ],
    )?;
    if !work.coverage.discovering
        && !work
            .coverage
            .gaps
            .contains(&CoverageGap::StorageUnavailable)
    {
        tx.execute(
            "INSERT OR REPLACE INTO sync_inventory_finished(owner, root, revision)
             SELECT owner, ?2, revision FROM sync_source_inventory
             WHERE owner = ?1 AND revision = ?3 AND json_extract(coverage, '$.discovering')",
            params![owner_key, root, work.revision],
        )?;
    }
    delete_pending_page(tx, owner_key, root)?;
    Ok(PageTurn::Finished(Some(SourcePageResult {
        cursor: SourceCursor {
            sequence: work.sequence,
            cursor: work.next_cursor,
            coverage: work.coverage,
        },
        new_deliveries: work.new_deliveries,
    })))
}

fn delete_pending_page(tx: &Transaction<'_>, owner: &str, root: &str) -> Result<()> {
    tx.execute(
        "DELETE FROM sync_pending_source_pages WHERE owner = ?1 AND root = ?2",
        params![owner, root],
    )?;
    Ok(())
}

/// Keep the original read time without keeping a decision made under stale
/// folder choices. Ignore tokens superseded by a newer reader.
fn discard_page(tx: &Transaction<'_>, page: SourcePage, reason: PolicyError) -> Result<Result<()>> {
    for observation in page.observations {
        match make_observation(tx, &page.owner, &page.root, page.revision, 0, observation) {
            Ok(_) | Err(PolicyError::StaleObservation) => {}
            Err(error) => return Err(error),
        }
    }
    Ok(Err(reason))
}

fn make_observation(
    tx: &Transaction<'_>,
    owner: &PolicyOwner,
    root: &str,
    policy_revision: i64,
    sequence: i64,
    observation: SourceObservation,
) -> Result<SavedObservation> {
    let (fence, mut read) =
        validate_observation(owner, root, policy_revision, sequence, observation)?;
    let evidence = &mut read.evidence;
    evidence.activity = record_activity(tx, &fence, evidence.activity.take(), evidence.read_at_ms)?;
    PolicyStore::finish_observation(tx, &fence)?;
    Ok(read)
}

/// Validate the source without committing the read or releasing its fence.
pub(super) fn validate_observation(
    owner: &PolicyOwner,
    root: &str,
    policy_revision: i64,
    sequence: i64,
    observation: SourceObservation,
) -> Result<(ObservationFence, SavedObservation)> {
    let SourceObservation {
        fence,
        source_id,
        locator,
        source_version,
        verified_no_work,
        title_fingerprint,
        evidence,
        capture_folders,
        recorded_cwds,
        folder_proofs,
        pi_origin_cwd,
    } = observation;
    if !fence.matches(&observation_key(owner, &source_id)?)
        || !locator.location.is_absolute()
        || locator.source_scope_id != root
        || evidence.source_scope != root
        || evidence.read_at_ms <= 0
        || evidence.read_at_ms > now_ms()
        || source_version.len() > 512
        || (verified_no_work && !source_version.is_empty())
        || title_fingerprint.as_ref().is_some_and(|fingerprint| {
            !valid_fingerprint(fingerprint)
                || !antiburn_cloud_capture::title::supports(locator.format)
        })
        || capture_folders.len() > 100
        || capture_folders.iter().any(|path| !path.is_absolute())
        || !valid_folder_proofs(&folder_proofs)
        || recorded_cwds.as_ref().is_some_and(|paths| {
            !valid_recorded_cwds(paths) || capture_folders.iter().any(|cwd| !paths.contains(cwd))
        })
        || pi_origin_cwd
            .as_ref()
            .is_some_and(|path| !path.is_absolute())
    {
        return Err(PolicyError::InvalidActivity);
    }
    let title = title_fingerprint.map(|fingerprint| TitleSelection {
        fingerprint,
        sequence,
        available: true,
    });
    let relationship_digest = fence.relationship_digest.clone();
    Ok((
        fence,
        SavedObservation {
            source_id,
            locator,
            source_version,
            relationship_digest,
            claude_claim_sequence: None,
            verified_no_work,
            title,
            evidence,
            capture_folders,
            recorded_cwds,
            folder_proofs,
            pi_origin_cwd,
            policy_revision: Some(policy_revision),
        },
    ))
}

fn record_activity(
    tx: &Transaction<'_>,
    fence: &ObservationFence,
    activity: Option<Activity>,
    read_at_ms: i64,
) -> Result<Option<Activity>> {
    if read_at_ms <= 0 || read_at_ms > now_ms() {
        return Err(PolicyError::InvalidActivity);
    }
    if let Some(activity) = activity {
        if activity.id.is_empty()
            || activity.id.len() > 512
            || activity.id.chars().any(char::is_control)
            || activity.unix_millis <= 0
        {
            return Err(PolicyError::InvalidActivity);
        }
        return match PolicyStore::record_activity(
            tx,
            fence,
            &activity.id,
            activity.unix_millis,
            read_at_ms,
        ) {
            Ok(activity) => Ok(Some(activity)),
            Err(PolicyError::InvalidActivity)
                if PolicyStore::has_recorded_activity(tx, fence, &activity.id)? =>
            {
                Ok(None)
            }
            Err(error) => Err(error),
        };
    }
    Ok(None)
}

/// The plain provider key is sufficient only for readers without title
/// revisions and receipts that already include the current checkout scan.
fn accepted_activity_version(
    tx: &Transaction<'_>,
    workspace: &Workspace,
    read: &SavedObservation,
) -> Result<Option<String>> {
    let Some(activity) = &read.evidence.activity else {
        return Ok(None);
    };
    if !matches!(
        read.locator.format,
        CaptureSourceKind::OpenCodeSqliteV2 | CaptureSourceKind::CursorIdeComposer
    ) || antiburn_cloud_capture::title::supports(read.locator.format)
        || read.title.is_some()
    {
        return Ok(None);
    }
    let receipt: Option<(String, Vec<u8>, Option<String>)> = tx
        .query_row(
            "SELECT d.capture_id, d.receipt,
                    json_extract(CAST(d.selection AS TEXT), '$.source_version')
               FROM sync_deliveries d
               JOIN sync_delivery_policy p USING (capture_id)
              WHERE d.issuer = ?1 AND d.resource = ?2 AND d.account_id = ?3
                AND d.destination_id = ?4 AND d.source_id = ?5 AND d.activity_key = ?6
                AND d.activity_at_ms = ?7 AND d.state = 'accepted'
                AND json_extract(CAST(p.evidence AS TEXT), '$.checkout_scan_version') = ?8
                AND json_extract(CAST(d.selection AS TEXT), '$.membership_generation') IS ?9
                AND json_extract(CAST(d.selection AS TEXT), '$.locator') = ?10
                AND d.receipt IS NOT NULL",
            params![
                workspace.owner.issuer,
                workspace.owner.resource,
                workspace.owner.account_id,
                workspace.id,
                read.source_id,
                read.activity_key()?,
                activity.unix_millis,
                super::CHECKOUT_SCAN_VERSION,
                workspace.membership_generation,
                serde_json::to_string(&read.locator)?,
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?;
    let Some((capture_id, bytes, Some(version))) = receipt else {
        return Ok(None);
    };
    let Ok(receipt) = serde_json::from_slice::<super::VerifiedReceipt>(&bytes) else {
        return Ok(None);
    };
    let identity = &receipt.status.identity;
    let accepted = receipt.status.integrity_accepted
        && receipt.required_bytes == receipt.confirmed_bytes
        && identity.capture_id == capture_id
        && identity.account_id == workspace.owner.account_id
        && identity.destination_id == workspace.id
        && identity.source_id == read.source_id
        && receipt.fingerprint.account_id == identity.account_id
        && receipt.fingerprint.destination_id == identity.destination_id
        && receipt.fingerprint.source_id == identity.source_id
        && valid_fingerprint(&receipt.fingerprint.source_fingerprint)
        && !version.is_empty();
    Ok(accepted.then_some(version))
}

fn route_observation(
    tx: &Transaction<'_>,
    owner: &str,
    policy: &PolicySnapshot,
    read: &SavedObservation,
    position: &mut RoutingPosition,
    remaining: &mut usize,
) -> Result<RoutingTurn> {
    let current_policy = read.policy_revision == Some(policy.revision);
    let (new_deliveries, gap) = match resolve(policy, &read.evidence) {
        Routing::Matched(destinations)
            if !destinations.is_empty()
                && ((read.source_version.is_empty()
                    && !(read.verified_no_work && current_policy))
                    || (!current_policy
                        && super::lookup::requires_refresh(tx, owner, &read.source_id)?)) =>
        {
            (0, Some(CoverageGap::IncompleteEvidence))
        }
        Routing::Matched(destinations) => {
            let workspace_count = destinations.len();
            let lookup = if current_policy {
                read.lookup_digest()
            } else {
                None
            };
            let routes = DeliveryRoutes::new(tx, owner, policy, read)?;
            let start = position.next_workspace.min(workspace_count);
            let end = (start + *remaining).min(workspace_count);
            // Check every selection before the first routing turn writes rows.
            // Later turns resume at the exact workspace saved with this page.
            let check_until = if start == 0 { workspace_count } else { end };
            let mut prepared = Vec::new();
            let mut destination_ids = BTreeSet::new();
            let mut invalid = false;
            for (index, (workspace, approvals)) in destinations
                .into_iter()
                .enumerate()
                .take(check_until)
                .skip(start)
            {
                let Some((ids, route)) = routes.select(&workspace, &approvals) else {
                    position.incomplete = true;
                    continue;
                };
                if !destination_ids.insert(workspace.id.clone()) {
                    invalid = true;
                    break;
                }
                if let Some(digest) = &lookup
                    && super::lookup::restored(
                        tx,
                        &workspace,
                        &read.source_id,
                        digest,
                        policy.revision,
                    )?
                {
                    continue;
                }
                if super::lookup::deferred(
                    tx,
                    &workspace,
                    &read.source_id,
                    policy.revision,
                    read.evidence.read_at_ms,
                )? {
                    position.workspace_access = true;
                    continue;
                }
                if read.verified_no_work {
                    if accepted_activity_version(tx, &workspace, read)?.is_none() {
                        invalid = true;
                        break;
                    }
                    continue;
                }
                match prepare_delivery(tx, policy, read, workspace, ids, route) {
                    Ok(Some(selection)) if index < end => prepared.push(selection),
                    Ok(_) => {}
                    Err(PolicyError::InvalidRecord) => {
                        invalid = true;
                        break;
                    }
                    Err(error) => return Err(error),
                }
            }
            if invalid {
                (0, Some(CoverageGap::IncompleteEvidence))
            } else {
                let mut added = 0;
                if !prepared.is_empty() {
                    let evidence = delivery_evidence(read)?;
                    for selection in prepared {
                        added += save_delivery(tx, selection, &evidence)?;
                    }
                }
                *remaining -= end - start;
                position.next_workspace = end;
                if position.next_workspace < workspace_count {
                    return Ok(RoutingTurn {
                        added,
                        complete: false,
                    });
                }
                let gap = if position.workspace_access {
                    Some(CoverageGap::WorkspaceAccess)
                } else {
                    position
                        .incomplete
                        .then_some(CoverageGap::IncompleteEvidence)
                };
                (added, gap)
            }
        }
        Routing::UnknownActivity => (0, Some(CoverageGap::UnknownActivity)),
        Routing::IncompleteEvidence => (0, Some(CoverageGap::IncompleteEvidence)),
    };
    tx.execute(
        "UPDATE sync_source_observations SET gap = ?3 WHERE owner = ?1 AND source_id = ?2",
        params![
            owner,
            read.source_id,
            gap.map(|gap| serde_json::to_string(&gap)).transpose()?
        ],
    )?;
    Ok(RoutingTurn {
        added: new_deliveries,
        complete: true,
    })
}

fn live_origin_grants(
    policy: &PolicySnapshot,
    read: &SavedObservation,
    workspace: &Workspace,
    approvals: &BTreeSet<i64>,
) -> Option<(BTreeSet<i64>, Vec<LiveOriginProof>)> {
    let mut ids = BTreeSet::new();
    let mut proofs = BTreeSet::new();
    for (proof, folder_workspace) in read
        .evidence
        .routes
        .iter()
        .filter_map(|route| route.live_origin(policy))
    {
        if folder_workspace.is_none_or(|folder_workspace| folder_workspace == workspace)
            && read.capture_folders.contains(&proof.cwd)
            && read.folder_proofs.contains(&proof.checkout)
        {
            let grants: Vec<_> = policy.approvals.iter().filter(|approval| {
                approvals.contains(&approval.id)
                    && matches!(&approval.rule, ApprovalRule::Origin(origin) if origin == &proof.repository)
            }).map(|approval| approval.id).collect();
            if !grants.is_empty() {
                ids.extend(grants);
                proofs.insert(proof.clone());
            }
        }
    }
    (!ids.is_empty()).then(|| (ids, proofs.into_iter().collect()))
}

pub(super) enum DeliveryRoute<'a> {
    Cwd(Vec<LiveOriginProof>),
    LiveOrigin(Vec<LiveOriginProof>),
    PiAction,
    PiOrigin(&'a Path),
}

/// Use the same physical proofs and grant priority for lookup and export.
pub(super) struct DeliveryRoutes<'a> {
    policy: &'a PolicySnapshot,
    read: &'a SavedObservation,
    folders_current: bool,
    pi_actions: std::collections::BTreeMap<Workspace, BTreeSet<i64>>,
    pi_origins: std::collections::BTreeMap<Workspace, BTreeSet<i64>>,
}

impl<'a> DeliveryRoutes<'a> {
    pub(super) fn new(
        tx: &Transaction<'_>,
        owner: &str,
        policy: &'a PolicySnapshot,
        read: &'a SavedObservation,
    ) -> Result<Self> {
        let folders_current = !super::policy::unknown_reviewed_folders(
            tx,
            owner,
            policy,
            &read.folder_proofs,
            &read.evidence,
        )?;
        let resolve_pi = |keep: fn(&RouteEvidence) -> bool| {
            let mut evidence = read.evidence.clone();
            evidence.routes.retain(keep);
            match resolve(policy, &evidence) {
                Routing::Matched(routes) => routes,
                _ => Default::default(),
            }
        };
        let pi = read.locator.format == CaptureSourceKind::PiJsonl;
        let pi_actions = if pi {
            resolve_pi(|route| matches!(route, RouteEvidence::PiRepositoryAction(..)))
        } else {
            Default::default()
        };
        let pi_origins = if pi
            && read.pi_origin_cwd.is_some()
            && read.policy_revision == Some(policy.revision)
        {
            resolve_pi(|route| matches!(route, RouteEvidence::PiOrigin(..)))
        } else {
            Default::default()
        };
        Ok(Self {
            policy,
            read,
            folders_current,
            pi_actions,
            pi_origins,
        })
    }

    pub(super) fn select(
        &self,
        workspace: &Workspace,
        approvals: &BTreeSet<i64>,
    ) -> Option<(BTreeSet<i64>, DeliveryRoute<'a>)> {
        let mut cwd_grants: BTreeSet<_> = self
            .policy
            .approvals
            .iter()
            .filter(|approval| {
                approvals.contains(&approval.id)
                    && matches!(approval.rule, ApprovalRule::OwnedCwd(_))
            })
            .map(|approval| approval.id)
            .collect();
        let live_origins = self
            .folders_current
            .then(|| live_origin_grants(self.policy, self.read, workspace, approvals))
            .flatten();
        if self.folders_current && !cwd_grants.is_empty() && !self.read.capture_folders.is_empty() {
            let proofs = match live_origins {
                Some((ids, proofs)) => {
                    cwd_grants.extend(ids);
                    proofs
                }
                None => Vec::new(),
            };
            Some((cwd_grants, DeliveryRoute::Cwd(proofs)))
        } else if let Some(ids) = self.pi_actions.get(workspace) {
            Some((ids.clone(), DeliveryRoute::PiAction))
        } else if let Some((ids, proofs)) = live_origins {
            Some((ids, DeliveryRoute::LiveOrigin(proofs)))
        } else {
            Some((
                self.pi_origins.get(workspace)?.clone(),
                DeliveryRoute::PiOrigin(self.read.pi_origin_cwd.as_deref()?),
            ))
        }
    }
}

struct PreparedSelection {
    delivery: Delivery,
    selection: Vec<u8>,
    stale_id: Option<String>,
    cancelled_id: Option<String>,
    insert: bool,
}

/// Keep the capability in local policy evidence. The original selection
/// bytes and all saved upload manifests retain their existing format.
fn delivery_evidence(read: &SavedObservation) -> Result<Vec<u8>> {
    #[derive(Serialize)]
    struct CheckoutEvidence<'a> {
        #[serde(flatten)]
        source: &'a SourceEvidence,
        checkout_scan_version: u32,
    }
    Ok(super::encode_bounded(
        &CheckoutEvidence {
            source: &read.evidence,
            checkout_scan_version: super::CHECKOUT_SCAN_VERSION,
        },
        MAX_DELIVERY_BYTES,
    )?)
}

fn prepare_delivery(
    tx: &Transaction<'_>,
    policy: &PolicySnapshot,
    read: &SavedObservation,
    workspace: Workspace,
    approval_ids: BTreeSet<i64>,
    route: DeliveryRoute<'_>,
) -> Result<Option<PreparedSelection>> {
    let activity = read
        .evidence
        .activity
        .as_ref()
        .ok_or(PolicyError::InvalidActivity)?;
    if read.title.as_ref().is_some_and(|title| !title.available)
        && has_started_title_delivery(
            tx,
            &workspace,
            &read.source_id,
            &selection_activity(&activity.id, read.relationship_digest.as_deref()),
        )?
    {
        return Ok(None);
    }
    let mut activity_key = read.activity_key()?;
    if matches!(route, DeliveryRoute::Cwd(_))
        && let Some(accepted) =
            checkout_review_fingerprint(tx, policy, &workspace, &approval_ids, read, &activity_key)?
    {
        activity_key = format!(
            "{activity_key}:checkout-v{}:{accepted}",
            super::CHECKOUT_SCAN_VERSION
        );
    }
    let saved: Option<(String, String, bool, bool)> = tx
        .query_row(
            "SELECT capture_id, state, export_started,
                    json_extract(CAST(selection AS TEXT), '$.source_version') IS NOT ?7
               FROM sync_deliveries
         WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3 AND destination_id = ?4
           AND source_id = ?5 AND activity_key = ?6",
            params![
                workspace.owner.issuer,
                workspace.owner.resource,
                workspace.owner.account_id,
                workspace.id,
                read.source_id,
                activity_key,
                read.source_version,
            ],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let (selected_id, stale_id, cancelled_id) = match &saved {
        Some((capture_id, state, false, _)) if state == "selected" => {
            (Some(capture_id), None, None)
        }
        Some((capture_id, state, false, true)) if state == "stale" => {
            (None, Some(capture_id.clone()), None)
        }
        Some((capture_id, state, export_started, version_changed))
            if state == "cancelled" && (!export_started || *version_changed) =>
        {
            (None, None, Some(capture_id.clone()))
        }
        Some(_) => return Ok(None),
        None => (None, None, None),
    };
    let capture_id = match selected_id {
        Some(capture_id) => capture_id.clone(),
        None => tx.query_row("SELECT lower(hex(randomblob(16)))", [], |row| row.get(0))?,
    };
    let delivery = routed_delivery(
        read,
        workspace,
        approval_ids,
        route,
        capture_id,
        activity_key,
    )?;
    if super::policy::prior_activity_delivery(tx, &delivery)? {
        return Ok(None);
    }
    let selection = delivery.encode()?;
    let insert = saved.is_none() || cancelled_id.is_some();
    Ok(Some(PreparedSelection {
        delivery,
        selection,
        stale_id,
        cancelled_id,
        insert,
    }))
}

pub(super) fn routed_delivery(
    read: &SavedObservation,
    workspace: Workspace,
    approval_ids: BTreeSet<i64>,
    route: DeliveryRoute<'_>,
    capture_id: String,
    activity_key: String,
) -> Result<Delivery> {
    let activity = read
        .evidence
        .activity
        .as_ref()
        .ok_or(PolicyError::InvalidActivity)?;
    let (approved_folders, folder_proofs, live_origins, pi_origin_cwd, pi_origin_revision) =
        match route {
            DeliveryRoute::Cwd(proofs) => (
                read.capture_folders.clone(),
                read.folder_proofs.clone(),
                proofs,
                None,
                None,
            ),
            DeliveryRoute::LiveOrigin(proofs) => (
                proofs.iter().map(|proof| proof.cwd.clone()).collect(),
                read.folder_proofs.clone(),
                proofs,
                None,
                None,
            ),
            DeliveryRoute::PiAction => (Vec::new(), Vec::new(), Vec::new(), None, None),
            DeliveryRoute::PiOrigin(cwd) => (
                Vec::new(),
                Vec::new(),
                Vec::new(),
                Some(cwd.to_owned()),
                read.policy_revision,
            ),
        };
    Ok(Delivery {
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
        activity_key,
        activity_at_ms: activity.unix_millis,
        approval_ids,
        approved_folders,
        recorded_cwds: read.recorded_cwds.clone(),
        folder_proofs,
        live_origins,
        pi_origin_cwd,
        pi_origin_revision,
    })
}

/// Only revisit an accepted generation under its original permissions. The
/// worker checks the receipt before it can start a new upload. A pending or
/// accepted review already owns this activity, even after a client upgrade.
fn checkout_review_fingerprint(
    tx: &Transaction<'_>,
    policy: &PolicySnapshot,
    workspace: &Workspace,
    approval_ids: &BTreeSet<i64>,
    read: &SavedObservation,
    activity: &str,
) -> Result<Option<String>> {
    // Desktop records one OwnedCwd route per live path, nearest folder first.
    // An origin grant or a subfolder approval does not cover the checkout.
    let mut routes = read.evidence.routes.iter().filter_map(|route| match route {
        RouteEvidence::OwnedCwd(folder) => Some(folder),
        _ => None,
    });
    let mut eligible = false;
    for cwd in &read.capture_folders {
        let Some(folder) = routes.next() else {
            return Ok(None);
        };
        if read.folder_proofs.iter().any(|proof| {
            proof.checkout_root && crate::policy::route_path_is_under(cwd, &proof.path)
        })
            && policy.approvals.iter().any(|approval| {
                approval_ids.contains(&approval.id)
                    && matches!(&approval.rule, ApprovalRule::OwnedCwd(id) if Some(id) == folder.folders.last())
            }) {
            eligible = true;
        }
    }
    if !eligible || routes.next().is_some() {
        return Ok(None);
    }
    let previous: Option<(Vec<u8>, Option<String>)> = tx
        .query_row(
            "SELECT d.selection, json_extract(CAST(d.receipt AS TEXT), '$.fingerprint.source_fingerprint')
               FROM sync_deliveries d
               JOIN sync_delivery_policy p USING (capture_id)
              WHERE d.issuer = ?1 AND d.resource = ?2 AND d.account_id = ?3
                AND d.destination_id = ?4 AND d.source_id = ?5 AND d.activity_key = ?6
                AND d.state = 'accepted'
                AND coalesce(json_extract(CAST(p.evidence AS TEXT), '$.checkout_scan_version'), 0) < ?7
                AND NOT EXISTS (
                    SELECT 1 FROM sync_deliveries r
                     WHERE r.issuer = ?1 AND r.resource = ?2 AND r.account_id = ?3
                       AND r.destination_id = ?4 AND r.source_id = ?5
                       AND substr(r.activity_key, 1, length(?6 || ':checkout-v')) = ?6 || ':checkout-v'
                       AND r.state IN ('selected', 'frozen', 'accepted', 'recovery_required')
                )",
            params![
                workspace.owner.issuer,
                workspace.owner.resource,
                workspace.owner.account_id,
                workspace.id,
                read.source_id,
                activity,
                super::CHECKOUT_SCAN_VERSION
            ],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    let Some((previous, Some(accepted))) = previous else {
        return Ok(None);
    };
    let previous: Delivery = serde_json::from_slice(&previous)?;
    Ok((valid_fingerprint(&accepted)
        && previous.source_version == read.source_version
        && previous.approval_ids == *approval_ids
        && previous.membership_generation == workspace.membership_generation
        && previous.approved_folders == read.capture_folders
        && previous.folder_proofs == read.folder_proofs
        && previous.recorded_cwds == read.recorded_cwds)
        .then_some(accepted))
}

/// A temporary title read failure must not recapture the same activity just
/// to omit its title. A new activity can still upload without title evidence.
fn has_started_title_delivery(
    tx: &Transaction<'_>,
    workspace: &Workspace,
    source_id: &str,
    activity_id: &str,
) -> Result<bool> {
    let prefix = format!("{activity_id}:title-v1:");
    Ok(tx.query_row(
        "SELECT EXISTS (
            SELECT 1 FROM sync_deliveries
            WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
              AND destination_id = ?4 AND source_id = ?5
              AND substr(
                    CASE WHEN json_valid(CAST(selection AS TEXT))
                         THEN json_extract(CAST(selection AS TEXT), '$.activity_key')
                         ELSE activity_key END, 1, length(?6)) = ?6
              AND (state IN ('frozen', 'accepted')
                   OR (export_started = 1 AND state IN ('selected', 'revoked', 'recovery_required')))
        )",
        params![
            workspace.owner.issuer,
            workspace.owner.resource,
            workspace.owner.account_id,
            workspace.id,
            source_id,
            prefix,
        ],
        |row| row.get(0),
    )?)
}

fn save_delivery(
    tx: &Transaction<'_>,
    prepared: PreparedSelection,
    evidence: &[u8],
) -> Result<usize> {
    let PreparedSelection {
        delivery,
        selection,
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
         ON CONFLICT (owner) DO UPDATE SET revision = excluded.revision, after_source = '', routing = NULL",
        params![serde_json::to_string(owner)?, revision],
    )?;
    Ok(())
}

fn reevaluate_page(tx: &Transaction<'_>) -> Result<bool> {
    type SavedWork = (String, i64, String, Option<String>);
    let work: Option<SavedWork> = tx
        .query_row(
            "SELECT owner, revision, after_source, routing
         FROM sync_policy_reevaluation ORDER BY owner LIMIT 1",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )
        .optional()?;
    let Some((owner, revision, after_source, routing)) = work else {
        return Ok(false);
    };
    let policy_owner = serde_json::from_str(&owner)?;
    let mut policy = PolicyStore::load_choices(tx, &policy_owner)?;
    if policy.revision != revision {
        return Err(PolicyError::StaleRevision {
            current: policy.revision,
        });
    }
    let mut grants = std::collections::BTreeMap::new();
    let mut statement = tx.prepare(
        "SELECT source_id, observation, seen_sequence FROM sync_source_observations o
         WHERE owner = ?1 AND source_id >= ?2 AND (source_id > ?2 OR ?4)
           AND seen_sequence >= coalesce((
             SELECT complete_start FROM sync_source_cursors
             WHERE owner = o.owner AND root = o.source_scope
         ), 0)
         ORDER BY source_id LIMIT ?3",
    )?;
    let mut rows = statement.query(params![
        owner,
        after_source,
        MAX_BATCH_DELIVERIES,
        routing.is_some()
    ])?;
    let mut read_bytes = 0;
    let mut last = None;
    let mut remaining = WORKSPACES_PER_TRANSACTION;
    let continuation: Option<(i64, RoutingPosition)> = routing
        .map(|value| serde_json::from_str(&value))
        .transpose()?;
    let mut next_routing = None;
    while remaining > 0
        && let Some(row) = rows.next()?
    {
        let bytes: Vec<u8> = row.get(1)?;
        if bytes.len() > MAX_DELIVERY_BYTES {
            return Err(PolicyError::InvalidRecord);
        }
        read_bytes += bytes.len();
        if read_bytes > MAX_BATCH_BYTES {
            break;
        }
        let read: SavedObservation = serde_json::from_slice(&bytes)?;
        let scope = &read.evidence.source_scope;
        let scoped = match grants.entry(scope.clone()) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => entry.insert(
                PolicyStore::grants_for_scope(tx, &policy_owner, revision, scope)?,
            ),
        };
        let source = row.get::<_, String>(0)?;
        let sequence = row.get::<_, i64>(2)?;
        let mut position = RoutingPosition::default();
        if source == after_source
            && let Some((saved_sequence, saved_position)) = &continuation
            && *saved_sequence == sequence
        {
            position.next_workspace = saved_position.next_workspace;
            position.incomplete = saved_position.incomplete;
            position.workspace_access = saved_position.workspace_access;
        }
        // Keep the choices for this transaction and expose only this store's grants.
        policy.approvals = std::mem::take(scoped);
        let turn = route_observation(tx, &owner, &policy, &read, &mut position, &mut remaining)?;
        *scoped = std::mem::take(&mut policy.approvals);
        last = Some(source);
        if !turn.complete {
            next_routing = Some(serde_json::to_string(&(sequence, position))?);
            break;
        }
    }
    if let Some(last) = last {
        tx.execute(
            "UPDATE sync_policy_reevaluation SET after_source = ?2, routing = ?3 WHERE owner = ?1",
            params![owner, last, next_routing],
        )?;
    } else {
        tx.execute(
            "DELETE FROM sync_policy_reevaluation WHERE owner = ?1",
            [owner],
        )?;
    }
    Ok(true)
}

/// Only the source with a saved workspace position needs its observation
/// protected. `after_source` alone can also name a finished source.
fn reevaluating_source(tx: &Transaction<'_>, owner: &str) -> Result<Option<String>> {
    Ok(tx
        .query_row(
            "SELECT after_source FROM sync_policy_reevaluation r
             JOIN cloud_policy_account a USING (owner)
             WHERE owner = ?1 AND r.revision = a.revision AND routing IS NOT NULL",
            [owner],
            |row| row.get(0),
        )
        .optional()?)
}

/// Read durable coverage and report whether saved work still needs routing.
pub(super) fn coverage(tx: &Transaction<'_>, owner: &PolicyOwner) -> Result<(Coverage, bool)> {
    if !PolicyStore::has_approvals(tx, owner)? {
        return Ok((
            Coverage {
                discovering: false,
                gaps: Default::default(),
            },
            false,
        ));
    }
    let revision = PolicyStore::revision(tx, owner)?;
    let owner_key = serde_json::to_string(owner)?;
    let inventory: Option<String> = tx
        .query_row(
            "SELECT coverage FROM sync_source_inventory WHERE owner = ?1 AND revision = ?2",
            params![owner_key, revision],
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
    let routing_pending: bool = tx.query_row(
        "SELECT EXISTS (SELECT 1 FROM sync_policy_reevaluation WHERE owner = ?1 AND revision = ?2)
             OR EXISTS (SELECT 1 FROM sync_pending_source_pages
                        WHERE owner = ?1 AND json_extract(work, '$.revision') = ?2)",
        params![owner_key, revision],
        |row| row.get::<_, bool>(0),
    )?;
    result.discovering |= routing_pending;
    // A missing cursor means the store still needs its first page.
    let mut cursors = tx.prepare_cached(
        "SELECT DISTINCT c.coverage
         FROM (SELECT DISTINCT scope FROM cloud_policy_approval WHERE owner = ?1) a
         LEFT JOIN sync_source_cursors c ON c.owner = ?1 AND c.root = a.scope",
    )?;
    let mut rows = cursors.query([&owner_key])?;
    while let Some(row) = rows.next()? {
        let saved: Option<String> = row.get(0)?;
        let cursor: Coverage = saved
            .map(|s| serde_json::from_str(&s))
            .transpose()?
            .unwrap_or_default();
        result.discovering |= cursor.discovering;
        result.gaps.extend(cursor.gaps);
    }
    let mut gaps = tx.prepare_cached(
        "SELECT DISTINCT o.gap FROM sync_source_observations o
         LEFT JOIN sync_source_cursors c ON c.owner = o.owner AND c.root = o.source_scope
         WHERE o.owner = ?1 AND o.gap IS NOT NULL AND o.seen_sequence >= coalesce(c.complete_start, 0)
           AND EXISTS (SELECT 1 FROM cloud_policy_approval a
                       WHERE a.owner = o.owner AND a.scope = o.source_scope)",
    )?;
    let mut rows = gaps.query([&owner_key])?;
    while let Some(row) = rows.next()? {
        let gap: String = row.get(0)?;
        result.gaps.insert(serde_json::from_str(&gap)?);
    }
    Ok((
        PolicyStore::merge_recorded_coverage(tx, owner, result)?,
        routing_pending,
    ))
}

#[cfg(all(test, unix))]
#[path = "../tests/observations_integration_tests.rs"]
mod tests;
