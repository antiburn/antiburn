//! Persisted strict fingerprint work and completion fences.
//!
//! Check scan ownership under the store lock. A dropped scan can leave a
//! blocking task that finishes after a new scan starts.

use super::*;
use antiburn_local::analysis::SourceFormat;

const V2_HASH_UPGRADE: &str = "internal:openCodeV2AnalysisInputs2";

/// Both inline and split sessions need new accounting. Block evidence claims
/// until the bounded worker replaces each hash. Keep the admission cursor and
/// the last publication intact.
fn schedule_v2_hash_upgrade(connection: &mut Connection) -> Result<()> {
    if connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM setting WHERE key=?1)",
        [V2_HASH_UPGRADE],
        |row| row.get::<_, bool>(0),
    )? {
        return Ok(());
    }
    let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if tx.execute(
        "INSERT OR IGNORE INTO setting(key,value) VALUES (?1,'true')",
        [V2_HASH_UPGRADE],
    )? == 1
    {
        tx.execute(
            "UPDATE session SET strict_fingerprint_pending=1,
                     fingerprint_next_attempt_at_epoch=NULL, fingerprint_retry_count=0,
                     fingerprint_checked_at_epoch=NULL
                 WHERE environment_key='native' AND agent='opencode' AND source_kind='providerDb'
                   AND source_format='\"open_code_v2_sqlite\"'
                   AND admission_revision IS NOT NULL AND fingerprint_source_path IS NOT NULL
                   AND source_fingerprint IS NOT NULL AND strict_fingerprint_pending=0",
            [],
        )?;
    }
    tx.commit()?;
    Ok(())
}

// A payload repair can leave the admission revision unchanged. Check a size
// failure once a day, without keeping the evidence queue active between checks.
const DUE_EPOCH: &str = "CASE WHEN fingerprint_next_attempt_at_epoch = 9223372036854775807
    THEN COALESCE(fingerprint_checked_at_epoch, 0) +
        CASE WHEN fingerprint_retry_count = 0 THEN 86400 ELSE MIN(300, 1 << MIN(fingerprint_retry_count - 1, 9)) END
    ELSE COALESCE(fingerprint_next_attempt_at_epoch, 0) END";

fn reconciliation_delay(updated_at_epoch: Option<i64>, now: i64) -> i64 {
    match updated_at_epoch.map(|updated| now.saturating_sub(updated).max(0)) {
        None | Some(0..=3600) => 300,
        Some(3601..=86400) => 3600,
        Some(_) => 86400,
    }
}

/// A pending strict hash bound to one committed metadata revision.
#[derive(Debug, Clone)]
pub(crate) struct PendingSourceFingerprint {
    pub(crate) key: SessionKey,
    pub(super) incarnation: u64,
    pub(super) generation: i64,
    pub(super) source_label: String,
    pub(crate) source_format: SourceFormat,
    pub(crate) admission_revision: String,
    pub(crate) source_path: Option<String>,
    pub(super) fingerprint: Option<String>,
    oversized: bool,
    pub(crate) updated_at_epoch: Option<i64>,
    pub(super) global_fence: u64,
}

impl Store {
    #[cfg(test)]
    pub(crate) fn pending_source_fingerprint(
        &self,
        key: &SessionKey,
    ) -> Result<Option<PendingSourceFingerprint>> {
        Ok(self
            .source_fingerprint_snapshot(key)?
            .filter(|pending| pending.fingerprint.is_none()))
    }

    /// Read the snapshot for a fingerprint claim without claiming the row.
    #[cfg(test)]
    pub(super) fn source_fingerprint_snapshot(
        &self,
        key: &SessionKey,
    ) -> Result<Option<PendingSourceFingerprint>> {
        self.source_fingerprint_snapshot_in(&self.lock(), key)
    }

    fn source_fingerprint_snapshot_in(
        &self,
        connection: &Connection,
        key: &SessionKey,
    ) -> Result<Option<PendingSourceFingerprint>> {
        Ok(connection
            .query_row(
                "SELECT incarnation, source_generation, source_label, admission_revision,
                    fingerprint_source_path, source_fingerprint, updated_at_epoch, source_format,
                    fingerprint_next_attempt_at_epoch IS 9223372036854775807
                FROM current_session WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                  AND admission_revision IS NOT NULL AND source_kind = 'providerDb'
                  AND environment_key = 'native' AND agent = 'opencode'
                   AND source_format IN ('\"open_code_sqlite_v2\"', '\"open_code_v2_sqlite\"')",
                params![key.environment_key, key.agent, key.session_id],
                |row| {
                    let source_label: String = row.get(2)?;
                    let source_format =
                        serde_json::from_str(&row.get::<_, String>(7)?).map_err(|error| {
                            rusqlite::Error::FromSqlConversionFailure(
                                7,
                                rusqlite::types::Type::Text,
                                Box::new(error),
                            )
                        })?;
                    Ok(PendingSourceFingerprint {
                        key: key.clone(),
                        incarnation: row.get(0)?,
                        generation: row.get(1)?,
                        source_label,
                        source_format,
                        admission_revision: row.get(3)?,
                        source_path: row.get(4)?,
                        fingerprint: row.get(5)?,
                        oversized: row.get(8)?,
                        updated_at_epoch: row.get(6)?,
                        global_fence: self.destructive_write_epoch.load(Ordering::Acquire),
                    })
                },
            )
            .optional()?)
    }

    /// Check if discovery needs to restore the source path for this exact revision.
    pub(crate) fn source_fingerprint_path_is_missing(
        &self,
        key: &SessionKey,
        revision: &str,
    ) -> Result<bool> {
        Ok(self.lock().query_row(
            "SELECT EXISTS(SELECT 1 FROM current_session
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND admission_revision = ?4 AND fingerprint_source_path IS NULL)",
            params![key.environment_key, key.agent, key.session_id, revision],
            |row| row.get(0),
        )?)
    }

    pub(crate) fn complete_source_fingerprint(
        &self,
        pending: &PendingSourceFingerprint,
        fingerprint: &str,
        now: i64,
        stopped: impl Fn() -> bool,
    ) -> Result<bool> {
        let mut connection = self.lock();
        let stale = || {
            stopped()
                || self.destructive_write_epoch.load(Ordering::Acquire) != pending.global_fence
        };
        if stale() {
            return Ok(false);
        }
        let next_attempt = now + reconciliation_delay(pending.updated_at_epoch, now);
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if stale() {
            return Ok(false);
        }
        let changed = transaction.execute(
            "UPDATE session SET source_fingerprint = ?8, strict_fingerprint_pending = 0,
                    source_generation = source_generation + CASE
                        WHEN source_fingerprint IS NOT NULL AND source_fingerprint <> ?8 THEN 1 ELSE 0 END,
                    fingerprint_checked_at_epoch = ?10,
                    fingerprint_next_attempt_at_epoch = ?11,
                    fingerprint_retry_count = 0, fingerprint_in_flight = 0
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND incarnation = ?4 AND source_generation = ?5 AND source_label = ?6
                AND source_kind = 'providerDb'
                AND admission_revision = ?7 AND source_fingerprint IS ?9
                AND fingerprint_source_path IS ?12
                AND EXISTS (SELECT 1 FROM current_session
                    WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3)",
            params![pending.key.environment_key, pending.key.agent, pending.key.session_id,
                pending.incarnation, pending.generation, pending.source_label,
                pending.admission_revision, fingerprint, pending.fingerprint, now, next_attempt,pending.source_path],
        )? == 1;
        if changed
            && (pending.oversized
                || pending
                    .fingerprint
                    .as_deref()
                    .is_some_and(|old| old != fingerprint)
                || evidence_source_failure_in(&transaction, &pending.key, true)?)
        {
            enroll_evidence_after_source_update_in(
                &transaction,
                &pending.key,
                now,
                true,
                pending.source_format == SourceFormat::OpenCodeSqliteV2,
            )?;
        }
        transaction.commit()?;
        Ok(changed)
    }

    /// Keep the last publication, but stop rapid retries for this revision. A
    /// changed admission revision resets the deadline in session persistence.
    pub(crate) fn stop_oversized_fingerprint(
        &self,
        pending: &PendingSourceFingerprint,
        now: i64,
        stopped: impl Fn() -> bool,
    ) -> Result<bool> {
        let mut connection = self.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if stopped() || self.destructive_write_epoch.load(Ordering::Acquire) != pending.global_fence
        {
            return Ok(false);
        }
        let changed = transaction.execute(
            "UPDATE session SET fingerprint_in_flight = 0, strict_fingerprint_pending = 1,
                    fingerprint_next_attempt_at_epoch = ?9, fingerprint_retry_count = 0,
                    fingerprint_checked_at_epoch = ?11
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND incarnation = ?4 AND source_generation = ?5 AND admission_revision = ?6
                AND source_label = ?7 AND fingerprint_source_path IS ?8
                AND fingerprint_in_flight = 1 AND source_fingerprint IS ?10
                AND EXISTS (SELECT 1 FROM current_session
                    WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3)",
            params![
                pending.key.environment_key,
                pending.key.agent,
                pending.key.session_id,
                pending.incarnation,
                pending.generation,
                pending.admission_revision,
                pending.source_label,
                pending.source_path,
                i64::MAX,
                pending.fingerprint,
                now
            ],
        )? == 1;
        if changed {
            transaction.execute(
                "UPDATE session_evidence SET status = 'failed',
                    last_error = ?4,
                    lease_expires_at_epoch = NULL, next_attempt_at_epoch = NULL
                 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
                params![
                    pending.key.environment_key,
                    pending.key.agent,
                    pending.key.session_id,
                    FINGERPRINT_SIZE_LIMIT_ERROR
                ],
            )?;
        }
        transaction.commit()?;
        Ok(changed)
    }

    pub(crate) fn next_source_fingerprint_attempt(&self) -> Result<Option<i64>> {
        Ok(self.lock().query_row(
            &format!(
                "SELECT MIN({DUE_EPOCH}) FROM current_session
              WHERE fingerprint_source_path IS NOT NULL AND fingerprint_in_flight = 0
                AND environment_key = 'native' AND agent = 'opencode' AND source_kind = 'providerDb'
                 AND source_format IN ('\"open_code_sqlite_v2\"', '\"open_code_v2_sqlite\"')"
            ),
            [],
            |row| row.get(0),
        )?)
    }

    /// Clear in-flight flags at the start of a scan pass, after the prior owner
    /// stops claiming work. Keep each session's retry schedule.
    pub(crate) fn release_interrupted_fingerprint_claims(
        &self,
        is_current_owner: impl FnOnce() -> bool,
    ) -> Result<()> {
        let mut connection = self.lock();
        if !is_current_owner() {
            return Ok(());
        }
        schedule_v2_hash_upgrade(&mut connection)?;
        let has_claims = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM session WHERE fingerprint_in_flight = 1)",
            [],
            |row| row.get::<_, bool>(0),
        )?;
        if has_claims {
            connection.execute(
                "UPDATE session SET fingerprint_in_flight = 0 WHERE fingerprint_in_flight = 1",
                [],
            )?;
        }
        Ok(())
    }

    /// Return snapshots only after all claims in this batch commit.
    /// An error rolls back the batch so the scan owner can retry it.
    /// Check the owner under the store lock so a dropped task cannot claim work
    /// after the next scan has checked for interrupted claims.
    pub(crate) fn claim_source_fingerprints(
        &self,
        now: i64,
        excluded: &HashSet<SessionKey>,
        limit: usize,
        pass_started_at: i64,
        stopped: impl Fn() -> bool,
    ) -> Result<Vec<PendingSourceFingerprint>> {
        let mut connection = self.lock();
        if stopped() || limit == 0 {
            return Ok(Vec::new());
        }
        // An idle scan needs no writer. Recheck eligibility when claiming each candidate.
        let keys = {
            let mut statement = connection.prepare(&format!(
                "SELECT environment_key, agent, session_id FROM current_session
                  WHERE fingerprint_source_path IS NOT NULL AND fingerprint_in_flight = 0
                    AND environment_key = 'native' AND agent = 'opencode' AND source_kind = 'providerDb'
                     AND source_format IN ('\"open_code_sqlite_v2\"', '\"open_code_v2_sqlite\"')
                    AND ({DUE_EPOCH}) <= ?1
                    AND (strict_fingerprint_pending = 1 OR fingerprint_checked_at_epoch IS NULL
                         OR fingerprint_checked_at_epoch < ?3)
                  ORDER BY {DUE_EPOCH}, first_seen_at LIMIT ?2"
            ))?;
            statement
                .query_map(
                    params![now, limit + excluded.len(), pass_started_at],
                    |row| {
                        Ok(SessionKey::new(
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ))
                    },
                )?
                .collect::<rusqlite::Result<Vec<_>>>()?
        };
        let mut keys = keys
            .into_iter()
            .filter(|key| !excluded.contains(key))
            .take(limit)
            .peekable();
        if keys.peek().is_none() {
            return Ok(Vec::new());
        }
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if stopped() {
            return Ok(Vec::new());
        }
        let mut work = Vec::new();
        for key in keys {
            if let Some(pending) = self.source_fingerprint_snapshot_in(&transaction, &key)?
                && pending.source_path.is_some()
            {
                let claimed = transaction.execute(
                    &format!("UPDATE session SET fingerprint_in_flight = 1 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                       AND incarnation = ?4 AND source_generation = ?5 AND admission_revision = ?6
                       AND source_fingerprint IS ?7 AND fingerprint_in_flight = 0
                       AND source_kind = 'providerDb' AND fingerprint_source_path IS ?9
                       AND source_label = ?10
                       AND ({DUE_EPOCH}) <= ?8
                       AND source_format IN ('\"open_code_sqlite_v2\"', '\"open_code_v2_sqlite\"')
                       AND (strict_fingerprint_pending = 1 OR fingerprint_checked_at_epoch IS NULL
                            OR fingerprint_checked_at_epoch < ?11)"),
                    params![key.environment_key, key.agent, key.session_id, pending.incarnation,
                        pending.generation, pending.admission_revision, pending.fingerprint, now,
                        pending.source_path, pending.source_label, pass_started_at],
                )? == 1;
                if claimed {
                    work.push(pending);
                }
            }
        }
        transaction.commit()?;
        Ok(work)
    }

    pub(crate) fn retry_source_fingerprint(
        &self,
        pending: &PendingSourceFingerprint,
        now: i64,
        cancelled: bool,
        is_current_owner: impl FnOnce() -> bool,
    ) -> Result<()> {
        let connection = self.lock();
        if !is_current_owner() {
            return Ok(());
        }
        connection.execute(
            "UPDATE session SET fingerprint_in_flight = 0,
                    fingerprint_checked_at_epoch = CASE WHEN ?12 AND NOT ?5 THEN ?4 ELSE fingerprint_checked_at_epoch END,
                    fingerprint_next_attempt_at_epoch = MAX(COALESCE(fingerprint_next_attempt_at_epoch, 0),
                        ?4 + CASE WHEN ?5 THEN 0 ELSE MIN(300, 1 << MIN(fingerprint_retry_count, 9)) END),
                    fingerprint_retry_count = fingerprint_retry_count + CASE WHEN ?5 THEN 0 ELSE 1 END
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND incarnation = ?6 AND source_label = ?7 AND fingerprint_source_path IS ?8
                AND source_kind = 'providerDb' AND source_generation = ?9
                AND admission_revision = ?10 AND source_fingerprint IS ?11",
            params![pending.key.environment_key, pending.key.agent, pending.key.session_id, now, cancelled,
                pending.incarnation, pending.source_label, pending.source_path,
                pending.generation, pending.admission_revision, pending.fingerprint, pending.oversized],
        )?;
        Ok(())
    }

    pub(crate) fn quarantine_missing_source_fingerprint(
        &self,
        pending: &PendingSourceFingerprint,
        is_current_owner: impl FnOnce() -> bool,
    ) -> Result<()> {
        let connection = self.lock();
        if !is_current_owner() {
            return Ok(());
        }
        connection.execute(
            "UPDATE session SET fingerprint_source_path = NULL,
                     source_fingerprint = CASE
                         WHEN admission_revision LIKE 'opencode-admission-v1:%'
                         THEN source_fingerprint END,
                    strict_fingerprint_pending = 0, fingerprint_in_flight = 0,
                    fingerprint_next_attempt_at_epoch = NULL, fingerprint_retry_count = 0
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND incarnation = ?4 AND source_generation = ?5 AND admission_revision = ?6
                AND source_label = ?7 AND fingerprint_source_path IS ?8
                AND source_kind = 'providerDb'",
            params![
                pending.key.environment_key,
                pending.key.agent,
                pending.key.session_id,
                pending.incarnation,
                pending.generation,
                pending.admission_revision,
                pending.source_label,
                pending.source_path
            ],
        )?;
        Ok(())
    }

    pub(crate) fn defer_source_fingerprint_retry(
        &self,
        pending: &PendingSourceFingerprint,
        now: i64,
        is_current_owner: impl FnOnce() -> bool,
    ) -> Result<()> {
        let connection = self.lock();
        if !is_current_owner() {
            return Ok(());
        }
        connection.execute(
            "UPDATE session SET fingerprint_next_attempt_at_epoch = MAX(
                COALESCE(fingerprint_next_attempt_at_epoch, 0),
                ?4 + MIN(300, 1 << MIN(fingerprint_retry_count - 1, 9)))
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND incarnation = ?5 AND source_label = ?6 AND fingerprint_source_path IS ?7
                AND source_kind = 'providerDb' AND fingerprint_retry_count > 0",
            params![
                pending.key.environment_key,
                pending.key.agent,
                pending.key.session_id,
                now,
                pending.incarnation,
                pending.source_label,
                pending.source_path
            ],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/source_fingerprint_integration_tests.rs"]
mod integration_tests;

#[cfg(test)]
mod tests {
    use super::reconciliation_delay;

    #[test]
    fn strict_reconciliation_backs_off_as_sessions_become_idle() {
        assert_eq!(reconciliation_delay(None, 100_000), 300);
        assert_eq!(reconciliation_delay(Some(99_000), 100_000), 300);
        assert_eq!(reconciliation_delay(Some(96_399), 100_000), 3600);
        assert_eq!(reconciliation_delay(Some(13_599), 100_000), 86400);
        assert_eq!(reconciliation_delay(Some(100_001), 100_000), 300);
    }
}
