//! Persist the sources and confirmed compressed bytes for each destination's scan.
//! The scheduler owns discovery. Only the acceptance transaction can retain a
//! transfer after its spool entry is removed.

use super::{
    Job, JobState, Policy, SourceState, excluded_codex_source, manifest_observation, saved_policy,
    source_in,
};
use crate::store::Store;
use antiburn_cloud_capture::{CaptureState, QueueEntry, TransferProgress};
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, Transaction, params};
use std::{borrow::Cow, collections::BTreeMap};

// refresh_needed is 0 for a current observation and 1 for a refresh request.
// Only requests present at the start of a discovery pass can end as not_found.
const CHECKING_THIS_PASS: i64 = 2;
// An incomplete pass could not verify this source. A later pass can recheck it.
const DEFERRED_REFRESH: i64 = 3;

/// Install the progress tables in the same transaction as the other Cloud tables.
pub(crate) fn initialize(transaction: &Transaction<'_>) -> Result<()> {
    transaction.execute_batch(
        "CREATE TABLE IF NOT EXISTS cloud_upload_scan (
             id INTEGER PRIMARY KEY AUTOINCREMENT,
             account_id TEXT NOT NULL,
             destination_id TEXT NOT NULL,
             resource_origin TEXT NOT NULL,
             issuer_origin TEXT NOT NULL,
             membership_generation TEXT,
             revision TEXT NOT NULL,
             grant_id TEXT NOT NULL,
             background INTEGER NOT NULL,
             finished INTEGER NOT NULL DEFAULT 0,
             incomplete INTEGER NOT NULL DEFAULT 0,
             settled INTEGER NOT NULL DEFAULT 0,
             UNIQUE(account_id, destination_id, background)
         );
         CREATE TABLE IF NOT EXISTS cloud_upload_scan_source (
             scan_id INTEGER NOT NULL REFERENCES cloud_upload_scan(id) ON DELETE CASCADE,
             source_id TEXT NOT NULL,
             observation TEXT NOT NULL,
             folder_id TEXT,
             accepted INTEGER NOT NULL,
             refresh_needed INTEGER NOT NULL DEFAULT 0,
             problem TEXT,
             PRIMARY KEY(scan_id, source_id)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS cloud_upload_scan_transfer (
             scan_id INTEGER NOT NULL REFERENCES cloud_upload_scan(id) ON DELETE CASCADE,
             capture_id TEXT NOT NULL,
             source_id TEXT NOT NULL,
             planned_observation TEXT,
             required_bytes INTEGER NOT NULL CHECK(required_bytes >= 0),
             confirmed_bytes INTEGER NOT NULL CHECK(confirmed_bytes BETWEEN 0 AND required_bytes),
             attempt_id TEXT,
             confirmed_parts TEXT NOT NULL,
             terminal INTEGER NOT NULL,
             PRIMARY KEY(scan_id, capture_id)
         ) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS cloud_upload_scan_prior_receipt (
             scan_id INTEGER NOT NULL REFERENCES cloud_upload_scan(id) ON DELETE CASCADE,
             capture_id TEXT NOT NULL,
             PRIMARY KEY(scan_id, capture_id)
         ) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS cloud_upload_scan_transfer_source
             ON cloud_upload_scan_transfer(scan_id, source_id, planned_observation);
         CREATE INDEX IF NOT EXISTS cloud_upload_scan_provisional
             ON cloud_upload_scan_transfer(scan_id, capture_id) WHERE NOT terminal;",
    )?;
    Ok(())
}

/// An ID belongs to one scan, even after a newer scan replaces it.
#[derive(Clone, Copy)]
pub(crate) struct Scan {
    id: i64,
    pub(crate) background: bool,
    pub(crate) finished: bool,
    pub(crate) settled: bool,
}

/// One discovery observation. The folder ID labels the row and grants no access.
pub(crate) struct Observation<'a> {
    pub(crate) source_id: &'a str,
    pub(crate) version: &'a str,
    pub(crate) folder_id: Option<&'a str>,
}

/// A validated plan and the required chunks Cloud currently confirms for it.
/// Keep chunk identities only for provisional credit that can still expire.
pub(crate) struct CaptureTransfer<'a> {
    job: &'a Job,
    pub(crate) progress: TransferProgress,
    matches_queued_job: bool,
    observation: Cow<'a, str>,
    attempt_id: Option<&'a str>,
    parts: BTreeMap<String, u64>,
}

impl<'a> CaptureTransfer<'a> {
    /// Read the spool snapshot for this exact job. The caller checks current policy.
    pub(crate) fn read(job: &'a Job, entry: &'a QueueEntry) -> Result<Self> {
        let manifest = entry.manifest.as_ref();
        ensure!(
            entry.identity == job.identity
                && manifest.is_none_or(|manifest| manifest.identity == job.identity),
            "Cloud transfer does not match its job"
        );
        let progress = entry.progress()?;
        // Integrity acceptance can arrive before status publishes the first plan.
        let matches_queued_job = job.state == JobState::Queued
            && progress.negotiated
            && matches!(
                entry.state,
                CaptureState::Queued | CaptureState::AwaitingIntegrity | CaptureState::Accepted
            );
        let mut parts = BTreeMap::new();
        if let (Some(manifest), Some(status)) = (manifest, &entry.server_status) {
            for receipt in &status.uploaded_parts {
                let key = &receipt.key;
                let chunk = manifest
                    .chunk(key)
                    .ok_or_else(|| anyhow::anyhow!("Unknown confirmed chunk"))?;
                parts.insert(
                    format!("{}/{}", key.stream_id, key.index),
                    chunk.compressed_bytes,
                );
            }
        }
        Ok(Self {
            job,
            progress,
            matches_queued_job,
            observation: manifest
                .and_then(manifest_observation)
                .map_or(Cow::Borrowed(job.observation_key.as_str()), Cow::Owned),
            attempt_id: entry
                .upload_attempt
                .as_ref()
                .map(|attempt| attempt.id.as_str()),
            parts,
        })
    }
}

/// Counts from one consistent local read. Missing byte totals mean that
/// discovery or at least one required upload plan is incomplete.
pub(crate) struct Counts {
    pub(crate) found: usize,
    pub(crate) accepted: usize,
    pub(crate) blocked: usize,
    pub(crate) unsupported: usize,
    pub(crate) folders: BTreeMap<String, usize>,
    pub(crate) incomplete: bool,
    pub(crate) finished: bool,
    pub(crate) confirmed_bytes: u64,
    pub(crate) total_bytes: Option<u64>,
    pub(crate) bytes_measured: bool,
    pub(crate) has_provisional: bool,
}

impl Scan {
    /// The shared spool can replay receipts before a destination's runner loads.
    /// Mark unsettled scans for refresh before replay can add version credit.
    pub(crate) fn invalidate_unsettled_scans(store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan_source SET refresh_needed=1
                 WHERE refresh_needed NOT IN (1,?1) AND scan_id IN (
                      SELECT id FROM cloud_upload_scan WHERE NOT settled)",
                [DEFERRED_REFRESH],
            )?;
            Ok(())
        })
    }

    /// Replace prior scans of the same kind for this destination. A new explicit
    /// scan takes over background work. A new background scan keeps the last
    /// explicit result for the same policy and grant.
    pub(crate) fn start(
        store: &Store,
        policy: &Policy,
        grant: &str,
        background: bool,
        entries: &[QueueEntry],
    ) -> Result<Self> {
        let id = store.durable_cloud_transaction(|tx| {
            tx.execute(
                "DELETE FROM cloud_upload_scan WHERE account_id=?1 AND destination_id=?2
                 AND (NOT ?3 OR background OR revision<>?4 OR grant_id<>?5
                      OR resource_origin IS NOT ?6 OR issuer_origin IS NOT ?7
                      OR membership_generation IS NOT ?8)",
                params![
                    policy.account_id,
                    policy.destination_id,
                    background,
                    policy.revision,
                    grant,
                    policy.resource_origin,
                    policy.issuer_origin,
                    policy.membership_generation
                ],
            )?;
            tx.execute(
                "UPDATE cloud_upload_scan SET settled=1
                 WHERE account_id=?1 AND destination_id=?2 AND NOT settled",
                params![policy.account_id, policy.destination_id],
            )?;
            tx.execute(
                "INSERT INTO cloud_upload_scan
                 (account_id, destination_id, resource_origin, issuer_origin,
                  revision, grant_id, background, membership_generation)
                 VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    policy.account_id,
                    policy.destination_id,
                    policy.resource_origin,
                    policy.issuer_origin,
                    policy.revision,
                    grant,
                    background,
                    policy.membership_generation
                ],
            )?;
            let id = tx.last_insert_rowid();
            // A crash can leave a verified receipt in the spool. When the scheduler
            // commits it, credit its source version but charge no bytes to this scan.
            for entry in entries.iter().filter(|entry| {
                entry.state == antiburn_cloud_capture::CaptureState::Accepted
                    && entry.identity.account_id == policy.account_id
                    && entry.identity.destination_id == policy.destination_id
            }) {
                tx.execute(
                    "INSERT INTO cloud_upload_scan_prior_receipt VALUES (?1,?2)",
                    params![id, entry.identity.capture_id],
                )?;
            }
            Ok(id)
        })?;
        Ok(Self {
            id,
            background,
            finished: false,
            settled: false,
        })
    }

    /// Read at most two scans. The caller must check live Team access before
    /// it shares a result. A new sign-in or folder revision cannot match.
    pub(crate) fn saved(store: &Store, policy: &Policy, grant: &str) -> Result<Vec<Self>> {
        let connection = store.lock();
        let mut stmt = connection.prepare(
            "SELECT id, background, finished, settled FROM cloud_upload_scan
             WHERE account_id=?1 AND destination_id=?2 AND resource_origin=?3
             AND issuer_origin=?4 AND revision=?5 AND grant_id=?6 AND membership_generation IS ?7",
        )?;
        Ok(stmt
            .query_map(
                params![
                    policy.account_id,
                    policy.destination_id,
                    policy.resource_origin,
                    policy.issuer_origin,
                    policy.revision,
                    grant,
                    policy.membership_generation
                ],
                |row| {
                    Ok(Self {
                        id: row.get(0)?,
                        background: row.get(1)?,
                        finished: row.get(2)?,
                        settled: row.get(3)?,
                    })
                },
            )?
            .collect::<rusqlite::Result<_>>()?)
    }

    /// Keep the last counts while the scheduler checks source versions again.
    /// Discovery clears each flag. A missing source leaves a gap.
    pub(crate) fn restart_discovery(&self, store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan_source SET refresh_needed=1
                 WHERE scan_id=?1 AND refresh_needed NOT IN (1,?2)",
                [self.id, DEFERRED_REFRESH],
            )?;
            Ok(())
        })
    }

    /// Compare a page with accepted observations while the writing connection
    /// is locked. Replaying a page after a restart cannot add a second source.
    pub(crate) fn observe<'a>(
        &self,
        store: &Store,
        policy: &Policy,
        observations: impl Iterator<Item = Observation<'a>>,
        refresh_only: bool,
    ) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            let mut save = tx.prepare_cached(
                "INSERT INTO cloud_upload_scan_source
                 (scan_id,source_id,observation,folder_id,accepted) VALUES (?1,?2,?3,?4,?5)
                 ON CONFLICT(scan_id,source_id) DO UPDATE SET observation=excluded.observation,
                     folder_id=excluded.folder_id, accepted=excluded.accepted,
                     refresh_needed=0, problem=NULL",
            )?;
            let mut changed_or_unverified = tx.prepare_cached(
                "SELECT 1 FROM cloud_upload_scan_source
                 WHERE scan_id=?1 AND source_id=?2
                    AND (observation<>?3 OR refresh_needed OR problem='not_found')",
            )?;
            for seen in observations {
                if refresh_only
                    && !changed_or_unverified.exists(params![
                        self.id,
                        seen.source_id,
                        seen.version
                    ])?
                {
                    continue;
                }
                let codex = seen
                    .source_id
                    .split_once('/')
                    .is_some_and(|(_, key)| key.starts_with("codex/"));
                if codex && excluded_codex_source(tx, policy, seen.source_id)? {
                    remove_source(tx, self.id, seen.source_id)?;
                    continue;
                }
                let receipt = source_in(
                    tx,
                    &policy.account_id,
                    &policy.destination_id,
                    seen.source_id,
                )?;
                if let Some(receipt) = &receipt {
                    ensure!(
                        receipt.resource_origin == policy.resource_origin,
                        "Cloud receipt service changed"
                    );
                    if receipt.suppressed {
                        remove_source(tx, self.id, seen.source_id)?;
                        continue;
                    }
                }
                let accepted = receipt.is_some_and(|receipt| {
                    receipt.fingerprint.is_some()
                        && receipt.observation_key.as_deref() == Some(seen.version)
                });
                save.execute(params![
                    self.id,
                    seen.source_id,
                    seen.version,
                    seen.folder_id,
                    accepted
                ])?;
            }
            Ok(())
        })
    }

    pub(crate) fn problem(&self, store: &Store, source: &str, problem: Option<&str>) -> Result<()> {
        store.lock().execute(
            "UPDATE cloud_upload_scan_source SET problem=?3
             WHERE scan_id=?1 AND source_id=?2 AND problem IS NOT 'not_found'",
            params![self.id, source, problem],
        )?;
        Ok(())
    }

    /// The next discovery pass must check the source again before crediting its version.
    pub(crate) fn refresh(&self, store: &Store, source: &str) -> Result<bool> {
        store.durable_cloud_transaction(|tx| {
            Ok(tx.execute(
                "UPDATE cloud_upload_scan_source SET accepted=0,problem=NULL,refresh_needed=1
             WHERE scan_id=?1 AND source_id=?2",
                params![self.id, source],
            )? != 0)
        })
    }

    #[cfg(test)]
    pub(crate) fn needs_refresh(&self, store: &Store) -> Result<bool> {
        Ok(store
            .lock()
            .prepare_cached(
                "SELECT 1 FROM cloud_upload_scan_source WHERE scan_id=? AND refresh_needed LIMIT 1",
            )?
            .exists([self.id])?)
    }

    /// A deferred source keeps totals unknown but does not keep a scan active.
    pub(crate) fn has_active_refresh(&self, store: &Store) -> Result<bool> {
        Ok(store
            .lock()
            .prepare_cached(
                "SELECT 1 FROM cloud_upload_scan_source
                 WHERE scan_id=?1 AND refresh_needed IN (1,?2) LIMIT 1",
            )?
            .exists([self.id, CHECKING_THIS_PASS])?)
    }

    /// Include only requests the next pass can check from its first page.
    pub(crate) fn begin_refresh(&self, store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan_source SET refresh_needed=?2
                 WHERE scan_id=?1 AND refresh_needed IN (1,?3)",
                params![self.id, CHECKING_THIS_PASS, DEFERRED_REFRESH],
            )?;
            Ok(())
        })
    }

    /// Close a refresh only after discovery checks all roots without gaps.
    /// A missing source stays blocked even if its frozen upload succeeds.
    pub(crate) fn finish_refresh(&self, store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan_source SET accepted=0,refresh_needed=0,problem='not_found'
                 WHERE scan_id=?1 AND refresh_needed=?2",
                params![self.id, CHECKING_THIS_PASS],
            )?;
            Ok(())
        })
    }

    /// Close an incomplete pass without treating unchecked sources as missing.
    /// Leave requests made during the pass for the next pass to check.
    pub(crate) fn defer_refresh(&self, store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan_source SET accepted=0, refresh_needed=?2
                 WHERE scan_id=?1 AND refresh_needed=?3",
                params![self.id, DEFERRED_REFRESH, CHECKING_THIS_PASS],
            )?;
            Ok(())
        })
    }

    pub(crate) fn exclude(&self, store: &Store, source: &str) -> Result<()> {
        store.durable_cloud_transaction(|tx| remove_source(tx, self.id, source))
    }

    pub(crate) fn incomplete(&self, store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan SET incomplete=1 WHERE id=?",
                [self.id],
            )?;
            Ok(())
        })
    }

    pub(crate) fn finish(&mut self, store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan SET finished=1 WHERE id=?",
                [self.id],
            )?;
            Ok(())
        })?;
        self.finished = true;
        Ok(())
    }

    /// Later captures must not change a settled scan, even if a source changes.
    pub(crate) fn settle(&mut self, store: &Store) -> Result<()> {
        store.durable_cloud_transaction(|tx| {
            tx.execute(
                "UPDATE cloud_upload_scan SET settled=1 WHERE id=?",
                [self.id],
            )?;
            Ok(())
        })?;
        self.settled = true;
        Ok(())
    }

    /// Sync provisional receipts with the latest validated spool snapshot.
    /// Expired parts, cancelled jobs, and retries cannot add transfer credit.
    pub(crate) fn replace_transfers(
        &self,
        store: &Store,
        transfers: &[CaptureTransfer<'_>],
    ) -> Result<()> {
        let mut connection = store.lock();
        let tx = connection.transaction()?;
        if self.settled {
            self.expire_settled_receipts(&tx, transfers)?;
            tx.commit()?;
            return Ok(());
        }
        let mut retained = Vec::with_capacity(transfers.len());
        for transfer in transfers {
            if write_transfer(&tx, self.id, transfer, false)? {
                retained.push(&transfer.job.identity.capture_id);
            }
        }
        tx.execute(
            "DELETE FROM cloud_upload_scan_transfer WHERE scan_id=?1 AND NOT terminal
             AND capture_id NOT IN (SELECT value FROM json_each(?2))",
            params![self.id, serde_json::to_string(&retained)?],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// A settled scan can lose provisional receipts. Later retries, chunks,
    /// attempts, and captures cannot add to the result of that scan.
    fn expire_settled_receipts(
        &self,
        tx: &Transaction<'_>,
        transfers: &[CaptureTransfer<'_>],
    ) -> Result<()> {
        let rows = tx
            .prepare_cached(
                "SELECT capture_id, attempt_id, confirmed_parts FROM cloud_upload_scan_transfer
             WHERE scan_id=? AND NOT terminal",
            )?
            .query_map([self.id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, String>(2)?,
                ))
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        for (capture_id, attempt, saved) in rows {
            let Some(current) = transfers
                .iter()
                .find(|item| item.job.identity.capture_id == capture_id)
            else {
                tx.execute(
                    "DELETE FROM cloud_upload_scan_transfer WHERE scan_id=?1 AND capture_id=?2",
                    params![self.id, capture_id],
                )?;
                continue;
            };
            let mut parts: BTreeMap<String, u64> = serde_json::from_str(&saved)?;
            let before = parts.len();
            parts.retain(|key, bytes| {
                current.attempt_id == attempt.as_deref() && current.parts.get(key) == Some(bytes)
            });
            if parts.len() != before {
                tx.execute(
                    "UPDATE cloud_upload_scan_transfer SET confirmed_bytes=?3, confirmed_parts=?4
                     WHERE scan_id=?1 AND capture_id=?2",
                    params![
                        self.id,
                        capture_id,
                        parts.values().sum::<u64>(),
                        serde_json::to_string(&parts)?
                    ],
                )?;
            }
        }
        Ok(())
    }

    pub(crate) fn counts(&self, store: &Store) -> Result<Counts> {
        let mut database = store.lock();
        let connection = database.transaction()?;
        let (finished, incomplete): (bool, bool) = connection.query_row(
            "SELECT finished, incomplete FROM cloud_upload_scan WHERE id=?",
            [self.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
        let (found, accepted, blocked, unsupported, unplanned, refresh_gap, missing): (
            usize,
            usize,
            usize,
            usize,
            usize,
            bool,
            bool,
        ) = connection.query_row(
            "SELECT COUNT(*), COUNT(*) FILTER (WHERE accepted),
                        COUNT(*) FILTER (WHERE NOT accepted AND problem IN ('blocked','not_found')),
                        COUNT(*) FILTER (WHERE NOT accepted AND problem='unsupported'),
                        COUNT(*) FILTER (WHERE NOT accepted AND (refresh_needed OR NOT EXISTS (
                            SELECT 1 FROM cloud_upload_scan_transfer t WHERE t.scan_id=s.scan_id
                             AND t.source_id=s.source_id AND t.planned_observation=s.observation))),
                        COUNT(*) FILTER (WHERE refresh_needed AND (?2 OR refresh_needed=?3)) > 0,
                        COUNT(*) FILTER (WHERE problem='not_found') > 0
                 FROM cloud_upload_scan_source s WHERE scan_id=?1",
            params![self.id, finished, DEFERRED_REFRESH],
            |row| {
                Ok((
                    row.get(0)?,
                    row.get(1)?,
                    row.get(2)?,
                    row.get(3)?,
                    row.get(4)?,
                    row.get(5)?,
                    row.get(6)?,
                ))
            },
        )?;
        let (plans, required, confirmed, has_provisional): (usize, u64, u64, bool) = connection.query_row(
            "SELECT COUNT(*), COALESCE(SUM(t.required_bytes),0), COALESCE(SUM(t.confirmed_bytes),0),
                 COUNT(*) FILTER (WHERE NOT t.terminal) > 0
             FROM cloud_upload_scan_transfer t JOIN cloud_upload_scan_source s
             ON t.scan_id=s.scan_id AND t.source_id=s.source_id WHERE t.scan_id=?",
            [self.id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?)),
        )?;
        let mut statement = connection.prepare_cached(
            "SELECT folder_id, COUNT(*) FROM cloud_upload_scan_source
             WHERE scan_id=? AND folder_id IS NOT NULL GROUP BY folder_id",
        )?;
        let folders = statement
            .query_map([self.id], |row| Ok((row.get(0)?, row.get(1)?)))?
            .collect::<rusqlite::Result<_>>()?;
        drop(statement);
        connection.commit()?;
        let incomplete = incomplete || missing || refresh_gap;
        let total_bytes = (finished && !incomplete && unplanned == 0).then_some(required);
        Ok(Counts {
            found,
            accepted,
            blocked,
            unsupported,
            folders,
            finished,
            incomplete,
            confirmed_bytes: confirmed,
            total_bytes,
            bytes_measured: total_bytes.is_some() || plans > 0 || accepted > 0,
            has_provisional,
        })
    }
}

fn remove_source(connection: &Connection, scan: i64, source: &str) -> Result<()> {
    connection.execute(
        "DELETE FROM cloud_upload_scan_source WHERE scan_id=?1 AND source_id=?2",
        params![scan, source],
    )?;
    connection.execute(
        "DELETE FROM cloud_upload_scan_transfer WHERE scan_id=?1 AND source_id=?2",
        params![scan, source],
    )?;
    Ok(())
}

/// Remove the source in the same transaction as a Cloud deletion marker or
/// a proved Codex exclusion, before the worker releases its retry bytes.
pub(super) fn remove_excluded_source(tx: &Transaction<'_>, job: &Job) -> Result<()> {
    let scan = tx.query_row(
        "SELECT id FROM cloud_upload_scan WHERE account_id=?1 AND destination_id=?2
         AND resource_origin=?3 AND issuer_origin=?4 AND membership_generation IS ?5 AND NOT settled",
        params![job.identity.account_id, job.identity.destination_id, job.resource_origin,
                job.issuer_origin, job.membership_generation],
        |row| row.get(0),
    ).optional()?;
    if let Some(scan) = scan {
        remove_source(tx, scan, &job.identity.source_id)?;
    }
    Ok(())
}

/// A tracked capture remains eligible when discovery matches another receipt.
/// The exact queued job can also add its first plan after a different version matches.
/// A terminal transfer retains its bytes. Its plan cannot supply a total for
/// an unaccepted version, even if discovery sees that observation again.
/// Returns whether the scan can retain this transfer, even if no write is needed.
fn write_transfer(
    tx: &Transaction<'_>,
    scan: i64,
    transfer: &CaptureTransfer<'_>,
    terminal: bool,
) -> Result<bool> {
    let job = transfer.job;
    let eligible: bool = tx
        .prepare_cached(
            "SELECT EXISTS (
                 SELECT 1 FROM cloud_upload_scan r WHERE r.id=?1 AND NOT r.settled
                 AND (NOT r.finished OR EXISTS (
                     SELECT 1 FROM cloud_upload_scan_source s
                     WHERE s.scan_id=r.id AND s.source_id=?3
                     AND (NOT s.accepted OR s.observation=?4 OR ?5 OR EXISTS (
                         SELECT 1 FROM cloud_upload_scan_transfer t
                         WHERE t.scan_id=r.id AND t.capture_id=?2 AND t.source_id=s.source_id
                         AND NOT t.terminal
                     ))
                 ))
             ) AND NOT EXISTS (
                 SELECT 1 FROM cloud_upload_scan_prior_receipt WHERE scan_id=?1 AND capture_id=?2
             )",
        )?
        .query_row(
            params![
                scan,
                job.identity.capture_id,
                job.identity.source_id,
                transfer.observation.as_ref(),
                transfer.matches_queued_job
            ],
            |row| row.get(0),
        )?;
    if !eligible {
        return Ok(false);
    }
    tx.prepare_cached(
        "INSERT INTO cloud_upload_scan_transfer
         (scan_id,capture_id,source_id,planned_observation,required_bytes,confirmed_bytes,terminal,attempt_id,confirmed_parts)
         VALUES (?1,?2,?3,CASE WHEN NOT ?7 THEN ?4 END,?5,?6,?7,?8,?9)
         ON CONFLICT(scan_id,capture_id) DO UPDATE SET
              source_id=excluded.source_id, planned_observation=excluded.planned_observation,
              required_bytes=excluded.required_bytes,
              confirmed_bytes=excluded.confirmed_bytes, terminal=excluded.terminal,
              attempt_id=excluded.attempt_id, confirmed_parts=excluded.confirmed_parts
         WHERE NOT cloud_upload_scan_transfer.terminal
           AND (cloud_upload_scan_transfer.source_id IS NOT excluded.source_id
             OR cloud_upload_scan_transfer.planned_observation IS NOT excluded.planned_observation
             OR cloud_upload_scan_transfer.required_bytes IS NOT excluded.required_bytes
             OR cloud_upload_scan_transfer.confirmed_bytes IS NOT excluded.confirmed_bytes
             OR cloud_upload_scan_transfer.terminal IS NOT excluded.terminal
             OR cloud_upload_scan_transfer.attempt_id IS NOT excluded.attempt_id
             OR cloud_upload_scan_transfer.confirmed_parts IS NOT excluded.confirmed_parts)",
    )?.execute(
        params![
            scan,
            job.identity.capture_id,
            job.identity.source_id,
            transfer.observation.as_ref(),
            transfer.progress.required_transfer_bytes,
            transfer.progress.confirmed_upload_bytes,
            terminal,
            transfer.attempt_id,
            if terminal { "{}".to_owned() } else { serde_json::to_string(&transfer.parts)? }
        ],
    )?;
    Ok(true)
}

/// Commit validated transfer bytes and the actual accepted observation with the
/// terminal job. Call once on the transition to Accepted, before spool acknowledgement.
pub(super) fn record_acceptance(
    tx: &Transaction<'_>,
    job: &Job,
    source: &SourceState,
    entry: &QueueEntry,
) -> Result<()> {
    let Some(policy) = saved_policy(tx, &job.identity.account_id, &job.identity.destination_id)?
        .filter(|policy| job.allowed(policy))
    else {
        return Ok(());
    };
    // The final receipt makes the same attempt's earlier partial credit
    // permanent. Do not count later chunks toward an already settled scan.
    let settled_transfers = tx.execute(
        "UPDATE cloud_upload_scan_transfer SET terminal=1, confirmed_parts='{}',
             confirmed_bytes=CASE WHEN attempt_id IS ?2 THEN confirmed_bytes ELSE 0 END
         WHERE capture_id=?1 AND NOT terminal AND scan_id IN
             (SELECT id FROM cloud_upload_scan WHERE account_id=?3 AND destination_id=?4 AND settled)",
        params![job.identity.capture_id, entry.upload_attempt.as_ref().map(|attempt| &attempt.id),
                policy.account_id, policy.destination_id],
    )?;
    let scan: Option<i64> = tx.query_row(
        "SELECT id FROM cloud_upload_scan WHERE account_id=?1 AND destination_id=?2
         AND revision=?3 AND resource_origin=?4 AND issuer_origin=?5 AND membership_generation IS ?7 AND NOT settled
         AND (NOT finished OR EXISTS (SELECT 1 FROM cloud_upload_scan_source s
             WHERE s.scan_id=cloud_upload_scan.id AND s.source_id=?6))",
        params![policy.account_id, policy.destination_id, policy.revision, policy.resource_origin,
                 policy.issuer_origin, job.identity.source_id, policy.membership_generation],
        |row| row.get(0),
    ).optional()?;
    if scan.is_none() && settled_transfers == 0 {
        return Ok(());
    }
    if source.suppressed {
        if let Some(scan) = scan {
            remove_source(tx, scan, &job.identity.source_id)?;
        }
        return Ok(());
    }
    // QueueEntry validates the exact manifest, plan, chunk keys, and digests.
    // Its sum excludes both reused chunks and duplicate receipt keys.
    let transfer = CaptureTransfer::read(job, entry)?;
    let progress = &transfer.progress;
    ensure!(
        progress.negotiated && progress.confirmed_upload_bytes == progress.required_transfer_bytes,
        "Cloud acceptance has no matching transfer receipts"
    );
    let Some(scan) = scan else { return Ok(()) };
    write_transfer(tx, scan, &transfer, true)?;
    // Only discovery can confirm a version marked for refresh. A late receipt
    // for an older selection cannot invalidate a newer observation.
    // Recheck the selected version only if capture actually read a different version.
    let matched = tx
        .query_row(
            "UPDATE cloud_upload_scan_source SET accepted=(observation=?3),
                 refresh_needed=(observation<>?3), problem=NULL
             WHERE scan_id=?1 AND source_id=?2 AND problem IS NOT 'not_found'
                 AND (observation=?3 OR observation=?4)
                 AND (NOT refresh_needed OR observation<>?3)
             RETURNING accepted",
            params![
                scan,
                job.identity.source_id,
                source.observation_key,
                job.observation_key
            ],
            |row| row.get::<_, bool>(0),
        )
        .optional()?;
    if let Some(matched) = matched {
        tracing::debug!(
            event = "cloud_backfill_receipt_outcome",
            outcome = if matched { "matched" } else { "refresh" }
        );
    }
    Ok(())
}

#[cfg(test)]
#[path = "tests/progress_integration_tests.rs"]
mod tests;
