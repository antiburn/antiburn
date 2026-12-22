//! SQLite tokens for source reads and per-approval coverage scans.

use super::{PolicyError, PolicyStore, Result, decode, encode};
use crate::policy::{Activity, ApprovalId, Coverage, PolicyOwner};
use rusqlite::{OptionalExtension, Transaction, params};

/// The current writer for one approval's coverage at one policy revision.
#[derive(Debug)]
pub struct CoverageScan {
    approval: ApprovalId,
    revision: i64,
    generation: i64,
}

/// Exclusive permission to read and publish one Cloud source observation.
#[derive(Clone)]
pub struct ObservationFence {
    source_key: String,
    generation: i64,
    /// The reader binds this digest to the current read only. A new fence
    /// must never inherit a previous reader's parent evidence.
    pub(crate) relationship_digest: Option<String>,
}

impl ObservationFence {
    pub(crate) fn matches(&self, source_key: &str) -> bool {
        self.source_key == source_key
    }

    /// Release this exact active generation. Keep SQLite error codes for
    /// undelivered fences that can retry after database lock contention.
    pub(crate) fn release(&self, tx: &Transaction<'_>) -> rusqlite::Result<bool> {
        Ok(tx.execute(
            "UPDATE cloud_policy_observation SET active = 0
             WHERE source_key = ?1 AND generation = ?2 AND active = 1",
            params![self.source_key, self.generation],
        )? == 1)
    }
}

impl PolicyStore {
    /// Start a coverage scan before reading its sources or evaluating saved
    /// observations. Commit the token before work starts. This replaces any
    /// earlier scan of the same approval, even at the same policy revision.
    /// Return `None` for an approval or policy revision that is no longer current.
    pub fn begin_coverage_scan(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        revision: i64,
        approval: ApprovalId,
    ) -> Result<Option<CoverageScan>> {
        let generation = tx
            .query_row(
                "INSERT INTO cloud_policy_coverage
                     (approval_id, revision, scan_generation, coverage)
                 SELECT ?2, ?3, 1, ?4
                 FROM cloud_policy_account
                 JOIN cloud_policy_approval USING (owner)
                 WHERE owner = ?1 AND id = ?2 AND revision = ?3
                 ON CONFLICT (approval_id) DO UPDATE
                 SET revision = excluded.revision,
                     scan_generation = scan_generation + 1,
                     coverage = excluded.coverage
                 RETURNING scan_generation",
                params![
                    encode(owner)?,
                    approval,
                    revision,
                    encode(&Coverage::default())?
                ],
                |row| row.get(0),
            )
            .optional()?;
        Ok(generation.map(|generation| CoverageScan {
            approval,
            revision,
            generation,
        }))
    }

    /// Commit coverage with its cursor and observations. Return `false` if a
    /// newer revision or scan replaced this token. Discard the stale scan's
    /// cursor and coverage if this returns `false`.
    ///
    /// Publish pages in cursor order within each scan. Mark complete only
    /// after evaluating saved observations and sources still to read.
    pub fn record_coverage(
        tx: &Transaction<'_>,
        scan: &CoverageScan,
        coverage: &Coverage,
    ) -> Result<bool> {
        let saved = tx.execute(
            "UPDATE cloud_policy_coverage SET coverage = ?4
             WHERE approval_id = ?1 AND revision = ?2 AND scan_generation = ?3
               AND EXISTS (
                   SELECT 1 FROM cloud_policy_approval a
                   JOIN cloud_policy_account p USING (owner)
                   WHERE a.id = ?1 AND p.revision = ?2
               )",
            params![
                scan.approval,
                scan.revision,
                scan.generation,
                encode(coverage)?
            ],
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
        inventory: Coverage,
    ) -> Result<Coverage> {
        Self::merge_coverage(tx, owner, inventory, true)
    }

    /// Include current approval scan results in queue coverage. The queue's
    /// inventory and source cursors supply coverage when no scan was recorded.
    pub(crate) fn merge_recorded_coverage(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        coverage: Coverage,
    ) -> Result<Coverage> {
        Self::merge_coverage(tx, owner, coverage, false)
    }

    fn merge_coverage(
        tx: &Transaction<'_>,
        owner: &PolicyOwner,
        mut coverage: Coverage,
        require_results: bool,
    ) -> Result<Coverage> {
        let mut select = tx.prepare(
            "SELECT DISTINCT c.coverage
             FROM cloud_policy_approval a
             JOIN cloud_policy_account p USING (owner)
             LEFT JOIN cloud_policy_coverage c
                 ON c.approval_id = a.id AND c.revision = p.revision AND c.scan_generation > 0
             WHERE a.owner = ?1 AND (?2 OR c.coverage IS NOT NULL)",
        )?;
        let mut rows = select.query(params![encode(owner)?, require_results])?;
        while let Some(row) = rows.next()? {
            let Some(saved): Option<String> = row.get(0)? else {
                coverage.discovering |= require_results;
                continue;
            };
            let approval: Coverage = decode(saved)?;
            coverage.discovering |= approval.discovering;
            coverage.gaps.extend(approval.gaps);
        }
        Ok(coverage)
    }

    /// Acquire and commit this token before reading activity evidence for a
    /// source. `source_key` includes environment, provider, store, and the full
    /// native key. Return `None` if another reader still owns the token.
    ///
    /// Apply this to all Cloud observation reads, including export rechecks.
    /// When busy, defer the read. A source read without a token cannot establish
    /// the first-read boundary or authorize a new dispatch.
    pub fn begin_observation(
        tx: &Transaction<'_>,
        source_key: &str,
    ) -> Result<Option<ObservationFence>> {
        Self::begin_observation_at(tx, source_key, crate::queue::now_ms())
    }

    pub(super) fn begin_observation_at(
        tx: &Transaction<'_>,
        source_key: &str,
        started_at_ms: i64,
    ) -> Result<Option<ObservationFence>> {
        if source_key.is_empty() {
            return Err(PolicyError::InvalidActivity);
        }
        let generation = tx
            .query_row(
                "INSERT INTO cloud_policy_observation (source_key, generation, active)
                 VALUES (?1, 1, 1)
                 ON CONFLICT (source_key) DO UPDATE
                 SET generation = generation + 1, active = 1
                 WHERE active = 0
                 RETURNING generation",
                [source_key],
                |row| row.get(0),
            )
            .optional()?;
        if generation.is_some() {
            tx.execute(
                "INSERT INTO cloud_policy_observation_timing (source_key, started_at_ms)
                 VALUES (?1, ?2) ON CONFLICT (source_key) DO UPDATE
                 SET started_at_ms = excluded.started_at_ms",
                params![source_key, started_at_ms],
            )?;
        }
        Ok(generation.map(|generation| ObservationFence {
            source_key: source_key.to_owned(),
            generation,
            relationship_digest: None,
        }))
    }

    /// Save the first-read boundary for an immutable activity evidence ID.
    ///
    /// Commit this with the source observation, any new selection, and cursor
    /// before dispatch. Use `finish_observation` in the same transaction to
    /// release the read. The same evidence ID must keep its original timestamp.
    pub fn record_activity(
        tx: &Transaction<'_>,
        fence: &ObservationFence,
        id: &str,
        unix_millis: i64,
        read_at_ms: i64,
    ) -> Result<Activity> {
        let active = tx.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM cloud_policy_observation
                 WHERE source_key = ?1 AND generation = ?2 AND active = 1
             )",
            params![fence.source_key, fence.generation],
            |row| row.get::<_, bool>(0),
        )?;
        if !active {
            return Err(PolicyError::StaleObservation);
        }
        if id.is_empty() {
            return Err(PolicyError::InvalidActivity);
        }
        // The interrupted reader did not save the fingerprint. A rewrite
        // can hide it during a complete read and restore it later. The
        // event time can be later than the restart, so it cannot end the bound.
        let interrupted_before: Option<i64> = tx.query_row(
            "SELECT interrupted_before_ms FROM cloud_policy_observation_timing WHERE source_key = ?1",
            [&fence.source_key],
            |row| row.get::<_, Option<i64>>(0),
        ).optional()?.flatten();
        let bound = interrupted_before.map_or(read_at_ms, |at| at.min(read_at_ms));
        let first_read_at_ms = tx
            .query_row(
                "INSERT INTO cloud_policy_activity (source_key, activity_id, activity_at_ms, first_read_at_ms)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT (source_key, activity_id) DO UPDATE
                 SET first_read_at_ms = first_read_at_ms
                 WHERE activity_at_ms = excluded.activity_at_ms
                 RETURNING first_read_at_ms",
                params![fence.source_key, id, unix_millis, bound],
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

    /// Mark the read as complete once its activity result is durable. A crash
    /// during later routing must not make the next unseen event ambiguous.
    pub(crate) fn mark_read_complete(tx: &Transaction<'_>, fence: &ObservationFence) -> Result<()> {
        let changed = tx.execute(
            "UPDATE cloud_policy_observation_timing SET started_at_ms = -1
             WHERE source_key = ?1 AND EXISTS (
                 SELECT 1 FROM cloud_policy_observation
                 WHERE source_key = ?1 AND generation = ?2 AND active = 1
             )",
            params![fence.source_key, fence.generation],
        )?;
        if changed != 1 {
            return Err(PolicyError::StaleObservation);
        }
        Ok(())
    }

    /// An immutable fingerprint conflict already has a saved read boundary.
    pub(crate) fn has_recorded_activity(
        tx: &Transaction<'_>,
        fence: &ObservationFence,
        id: &str,
    ) -> Result<bool> {
        Ok(tx.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM cloud_policy_activity WHERE source_key = ?1 AND activity_id = ?2
             )",
            params![fence.source_key, id],
            |row| row.get(0),
        )?)
    }

    /// Release the current source token after saving its observation or read
    /// failure. On `StaleObservation`, roll back any work saved for this read.
    pub fn finish_observation(tx: &Transaction<'_>, fence: &ObservationFence) -> Result<()> {
        if !fence.release(tx)? {
            return Err(PolicyError::StaleObservation);
        }
        Ok(())
    }

    /// Release a failed reader without losing the earliest time of a read
    /// whose activity could not be saved. Roll back on a stale token.
    pub(crate) fn interrupt_observation(
        tx: &Transaction<'_>,
        fence: &ObservationFence,
    ) -> Result<()> {
        Self::finish_observation(tx, fence)?;
        tx.execute(
            "UPDATE cloud_policy_observation_timing
             SET interrupted_before_ms = min(
                 coalesce(interrupted_before_ms, started_at_ms), started_at_ms
             )
             WHERE source_key = ?1 AND started_at_ms >= 0",
            [&fence.source_key],
        )?;
        Ok(())
    }

    /// Release interrupted tokens at restart. Call only after taking exclusive
    /// ownership of the database and before starting any source readers.
    pub fn recover_observations(tx: &Transaction<'_>) -> Result<()> {
        // Preexisting tokens without a stored start time cannot establish a
        // later first read. Zero keeps unseen fingerprints unverified.
        tx.execute(
            "INSERT INTO cloud_policy_observation_timing (source_key, started_at_ms, interrupted_before_ms)
             SELECT o.source_key, coalesce(t.started_at_ms, 0),
                 min(coalesce(t.interrupted_before_ms, t.started_at_ms, 0), coalesce(t.started_at_ms, 0))
             FROM cloud_policy_observation o LEFT JOIN cloud_policy_observation_timing t USING (source_key)
             WHERE o.active = 1 AND coalesce(t.started_at_ms, 0) >= 0
             ON CONFLICT (source_key) DO UPDATE SET interrupted_before_ms = excluded.interrupted_before_ms",
            [],
        )?;
        tx.execute(
            "UPDATE cloud_policy_observation SET active = 0 WHERE active = 1",
            [],
        )?;
        Ok(())
    }
}
