//! The evidence queue: enrollment, claims, leases, and failures.
//!
//! A claim fence names one pass over one session. Turn rows, coverage
//! records, lease renewal, and publication all match on it. Each claim takes
//! its fence from `evidence_claim_fence_seq`, which only increases and which
//! [`Store::clear_local_session_data`] and session deletes never reset. A
//! session row that is deleted and then discovered again starts with a new
//! evidence row, so a per-row counter would give its first claim the same
//! fence as a claim that started before the delete. That pass could then
//! write rows into the new claim's fence and delete them when it loses the
//! publish race. A fence from the shared counter never repeats.

use anyhow::Result;
use rusqlite::{OptionalExtension, Transaction, TransactionBehavior, params};

use super::{
    EvidenceBacklogCounts, EvidenceClaim, EvidenceFailure, NOT_PARKED_SQL, SessionKey, Store,
    delete_turn_rows_for_fence, read_published_fence, turn_session_key,
};

impl Store {
    /// Count visible work for the Insights pane in one environment.
    pub fn evidence_backlog_counts(&self, environment_key: &str) -> Result<EvidenceBacklogCounts> {
        Ok(self.lock().query_row(
            &format!(
                "SELECT COUNT(*) FILTER (WHERE status = 'pending'),
                        COUNT(*) FILTER (WHERE status = 'processing')
                   FROM session_evidence
                   JOIN current_session AS session USING (environment_key, agent, session_id)
                  WHERE environment_key = ?1 AND status IN ('pending', 'processing')
                    AND {NOT_PARKED_SQL}"
            ),
            [environment_key],
            |row| {
                Ok(EvidenceBacklogCounts {
                    pending: row.get(0)?,
                    processing: row.get(1)?,
                })
            },
        )?)
    }

    /// Claim the next eligible evidence row for an enabled agent.
    pub fn claim_next_evidence(
        &self,
        agents: &[&str],
        now_epoch: i64,
        lease_secs: i64,
    ) -> Result<Option<EvidenceClaim>> {
        self.claim_next_evidence_in_order(agents, now_epoch, lease_secs, false)
    }

    /// Claim the next pending or expired-lease evidence row using recent-first
    /// turns with durable fair service.
    ///
    /// Only the worker can read a V2 family before the strict hash is ready.
    /// It must check the observed identity before publishing.
    pub fn claim_next_evidence_by_recency(
        &self,
        agents: &[&str],
        now_epoch: i64,
        lease_secs: i64,
    ) -> Result<Option<EvidenceClaim>> {
        self.claim_next_evidence_in_order(agents, now_epoch, lease_secs, true)
    }

    /// Claim a pending or expired-lease row with a due `next_attempt_at_epoch`.
    /// The claim takes a new fence from [`next_claim_fence_in`].
    fn claim_next_evidence_in_order(
        &self,
        agents: &[&str],
        now_epoch: i64,
        lease_secs: i64,
        allow_snapshot: bool,
    ) -> Result<Option<EvidenceClaim>> {
        if agents.is_empty() {
            return Ok(None);
        }

        // The SELECT list also references the clock, before the agent filter.
        let agent_placeholders = (1..=agents.len())
            .map(|index| format!("?{index}"))
            .collect::<Vec<_>>()
            .join(", ");
        let mut values: Vec<rusqlite::types::Value> = agents
            .iter()
            .map(|agent| rusqlite::types::Value::Text((*agent).to_string()))
            .collect();
        values.push(rusqlite::types::Value::Integer(now_epoch));
        let now_parameter = values.len();
        let active_snapshot = if allow_snapshot {
            format!(
                "(session.environment_key = 'native' AND session.agent = 'opencode'
                  AND session.source_kind = 'providerDb' AND session.wsl_distro IS NULL
                  AND session.source_format = '\"open_code_v2_sqlite\"'
                  AND session.updated_at_epoch > ?{now_parameter} - {}
                  AND session.fingerprint_source_path IS NOT NULL
                  AND session.admission_revision LIKE 'opencode-admission-v2:%scope-v2:%:%')",
                antiburn_local::discovery::ACTIVE_SESSION_WINDOW_SECS
            )
        } else {
            "0".to_owned()
        };
        let started = std::time::Instant::now();
        let snapshot_interval = crate::insights_worker::BACKOFF_BASE_SECS;
        let mut connection = self.lock();
        let transaction = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let acquired = std::time::Instant::now();
        let unassigned = transaction.query_row(
            &format!(
                "SELECT COUNT(*) FROM session_evidence AS evidence
                   JOIN current_session AS session ON session.environment_key = evidence.environment_key
                    AND session.agent = evidence.agent AND session.session_id = evidence.session_id
                  WHERE evidence.agent IN ({agent_placeholders})
                    AND evidence.service_ticket IS NULL
                    AND {NOT_PARKED_SQL}
                    AND evidence.status IN ('pending', 'processing')"
            ),
            rusqlite::params_from_iter(agents.iter().copied()),
            |row| row.get::<_, i64>(0),
        )?;
        if unassigned > 0 {
            transaction.execute(
                &format!(
                    "WITH unassigned AS (
                         SELECT evidence.rowid, ROW_NUMBER() OVER (
                             ORDER BY session.first_seen_at, session.environment_key,
                                      session.agent, session.session_id) AS row_number
                           FROM session_evidence AS evidence
                           JOIN current_session AS session ON session.environment_key = evidence.environment_key
                            AND session.agent = evidence.agent AND session.session_id = evidence.session_id
                          WHERE evidence.agent IN ({agent_placeholders})
                            AND evidence.service_ticket IS NULL
                            AND {NOT_PARKED_SQL}
                            AND evidence.status IN ('pending', 'processing')
                     )
                     UPDATE session_evidence
                        SET service_ticket = (SELECT schedule.next_ticket + unassigned.row_number - 1
                                                FROM unassigned, work_queue_schedule AS schedule
                                               WHERE unassigned.rowid = session_evidence.rowid
                                                 AND schedule.domain = 'evidence')
                      WHERE rowid IN (SELECT rowid FROM unassigned)"
                ),
                rusqlite::params_from_iter(agents.iter().copied()),
            )?;
            transaction.execute(
                "UPDATE work_queue_schedule SET next_ticket = next_ticket + ?1
                  WHERE domain = 'evidence'",
                [unassigned],
            )?;
        }
        let (fair_turn, next_ticket) = transaction.query_row(
            "SELECT successful_turns % 4 = 3, next_ticket FROM work_queue_schedule
              WHERE domain = 'evidence'",
            [],
            |row| Ok((row.get::<_, bool>(0)?, row.get::<_, i64>(1)?)),
        )?;
        let order_prefix = if fair_turn {
            "evidence.service_ticket ASC,"
        } else {
            "session.updated_at_epoch IS NULL, session.updated_at_epoch DESC,"
        };
        let candidate = transaction
            .query_row(
                &format!(
                    "SELECT evidence.environment_key, evidence.agent, evidence.session_id,
                            session.source_generation, evidence.retry_count,
                            COALESCE({active_snapshot}, 0)
                       FROM session_evidence AS evidence
                       JOIN current_session AS session
                         ON session.environment_key = evidence.environment_key
                        AND session.agent = evidence.agent
                        AND session.session_id = evidence.session_id
                       WHERE evidence.agent IN ({agent_placeholders})
                         AND {NOT_PARKED_SQL}
                         AND (session.strict_fingerprint_pending = 0 OR {active_snapshot})
                         AND (
                            evidence.status = 'pending'
                            OR (evidence.status = 'processing'
                                AND evidence.lease_expires_at_epoch <= ?{now_parameter})
                        )
                        AND (evidence.next_attempt_at_epoch IS NULL
                             OR evidence.next_attempt_at_epoch <= ?{now_parameter}
                             OR ({active_snapshot} AND evidence.last_error = 'source-changed'
                                 AND evidence.next_attempt_at_epoch > ?{now_parameter} + {snapshot_interval}))
                       ORDER BY {order_prefix}
                                evidence.service_ticket,
                                evidence.next_attempt_at_epoch,
                               evidence.claimed_at_epoch,
                               evidence.environment_key, evidence.agent, evidence.session_id
                      LIMIT 1"
                ),
                rusqlite::params_from_iter(values.iter()),
                |row| {
                    Ok((
                        SessionKey::new(
                            row.get::<_, String>(0)?,
                            row.get::<_, String>(1)?,
                            row.get::<_, String>(2)?,
                        ),
                        row.get(3)?,
                        row.get(4)?,
                        row.get::<_, bool>(5)?,
                    ))
                },
            )
            .optional()?;
        let Some((key, source_generation, retry_count, snapshot)) = candidate else {
            transaction.commit()?;
            return Ok(None);
        };

        transaction.execute(
            "UPDATE work_queue_schedule
                SET next_ticket = next_ticket + 1, successful_turns = successful_turns + 1
              WHERE domain = 'evidence'",
            [],
        )?;
        let claim_fence = next_claim_fence_in(&transaction)?;
        // Ordinary claims only take due rows. A future deadline on a processing
        // row reserves the next V2 snapshot. Discovery must keep this lease
        // until the reader stops, even if it sees a newer message generation.
        transaction.execute(
            "UPDATE session_evidence
                SET status = 'processing', claim_fence = ?6, service_ticket = ?7,
                    claimed_at_epoch = ?4, lease_expires_at_epoch = ?5,
                    next_attempt_at_epoch = CASE WHEN ?8 THEN ?9 ELSE next_attempt_at_epoch END
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                key.environment_key,
                key.agent,
                key.session_id,
                now_epoch,
                now_epoch + lease_secs,
                claim_fence,
                next_ticket,
                snapshot,
                now_epoch.saturating_add(snapshot_interval),
            ],
        )?;
        transaction.commit()?;
        drop(connection);
        ::tracing::debug!(
            event = "evidence_claim",
            wait_us = acquired.duration_since(started).as_micros(),
            held_us = acquired.elapsed().as_micros()
        );
        Ok(Some(EvidenceClaim {
            key,
            source_generation,
            claim_fence,
            retry_count,
        }))
    }

    /// A V2 snapshot keeps its original start and follow-up deadline across
    /// message edits. A different family loses the processing fence at admission.
    /// Other claims must still match the generation to renew.
    /// Read the clock under the Store lock. The clock must not use the Store.
    pub fn renew_evidence_lease(
        &self,
        claim: &EvidenceClaim,
        clock: impl FnOnce() -> i64,
        lease_secs: i64,
    ) -> Result<bool> {
        let connection = self.lock();
        let now_epoch = clock();
        let updated = connection.execute(
            "UPDATE session_evidence AS evidence
                SET claimed_at_epoch = CASE WHEN next_attempt_at_epoch > claimed_at_epoch
                                            THEN claimed_at_epoch ELSE ?6 END,
                    lease_expires_at_epoch = ?7
              WHERE evidence.environment_key = ?1
                AND evidence.agent = ?2 AND evidence.session_id = ?3
                AND evidence.status = 'processing' AND evidence.claim_fence = ?4
                AND EXISTS (
                    SELECT 1 FROM current_session AS session
                     WHERE session.environment_key = evidence.environment_key
                       AND session.agent = evidence.agent
                        AND session.session_id = evidence.session_id
                        AND (session.source_generation = ?5
                             OR evidence.next_attempt_at_epoch > evidence.claimed_at_epoch)
                )",
            params![
                claim.key.environment_key,
                claim.key.agent,
                claim.key.session_id,
                claim.claim_fence,
                claim.source_generation,
                now_epoch,
                now_epoch + lease_secs,
            ],
        )?;
        Ok(updated > 0)
    }

    /// Record a retry or terminal failure and discard this pass's unpublished rows.
    /// A superseded claim can discard its own rows without changing the current claim.
    /// Call after the pass stops.
    pub fn fail_evidence(
        &self,
        claim: &EvidenceClaim,
        failure: EvidenceFailure,
        last_error: &str,
    ) -> Result<bool> {
        let mut connection = self.lock();
        let transaction = connection.transaction()?;
        let updated = match failure {
            EvidenceFailure::Retry {
                next_attempt_at_epoch,
                counts_as_attempt,
            } => transaction.execute(
                "UPDATE session_evidence AS evidence
                    SET status = 'pending', retry_count = retry_count + ?8,
                        last_error = ?6, claimed_at_epoch = NULL,
                        lease_expires_at_epoch = NULL, next_attempt_at_epoch = ?7
                  WHERE evidence.environment_key = ?1
                    AND evidence.agent = ?2 AND evidence.session_id = ?3
                    AND evidence.status = 'processing' AND evidence.claim_fence = ?4
                    AND EXISTS (
                        SELECT 1 FROM current_session AS session
                         WHERE session.environment_key = evidence.environment_key
                           AND session.agent = evidence.agent
                           AND session.session_id = evidence.session_id
                           AND session.source_generation = ?5
                    )",
                params![
                    claim.key.environment_key,
                    claim.key.agent,
                    claim.key.session_id,
                    claim.claim_fence,
                    claim.source_generation,
                    last_error,
                    next_attempt_at_epoch,
                    i64::from(counts_as_attempt),
                ],
            )?,
            EvidenceFailure::Failed { revisions } => transaction.execute(
                "UPDATE session_evidence AS evidence
                    SET status = 'failed', retry_count = retry_count + 1,
                        analyzed_generation = ?5, parser_revision = ?7,
                        analyzer_revision = ?8, evidence_schema_revision = ?9,
                        evidence_json = NULL,
                        last_error = ?6, claimed_at_epoch = NULL,
                        lease_expires_at_epoch = NULL, next_attempt_at_epoch = NULL
                  WHERE evidence.environment_key = ?1
                    AND evidence.agent = ?2 AND evidence.session_id = ?3
                    AND evidence.status = 'processing' AND evidence.claim_fence = ?4
                    AND EXISTS (
                        SELECT 1 FROM current_session AS session
                         WHERE session.environment_key = evidence.environment_key
                           AND session.agent = evidence.agent
                           AND session.session_id = evidence.session_id
                           AND session.source_generation = ?5
                    )",
                params![
                    claim.key.environment_key,
                    claim.key.agent,
                    claim.key.session_id,
                    claim.claim_fence,
                    claim.source_generation,
                    last_error,
                    revisions.parser_revision,
                    revisions.analyzer_revision,
                    revisions.evidence_schema_revision,
                ],
            )?,
        };
        if updated == 0 {
            release_superseded_snapshot_in(&transaction, &claim.key, claim.claim_fence)?;
        }
        discard_evidence_claim_rows_in(&transaction, &claim.key, claim.claim_fence)?;
        transaction.commit()?;
        Ok(updated > 0)
    }
}

/// A late failure or strict publication loss cannot decide a newer generation.
/// Release only the old reader's lease and keep the original follow-up deadline.
pub(super) fn release_superseded_snapshot_in(
    transaction: &Transaction<'_>,
    key: &SessionKey,
    fence: i64,
) -> Result<()> {
    transaction.execute(
        "UPDATE session_evidence
            SET status = 'pending', last_error = ?5, retry_count = 0,
                claimed_at_epoch = NULL, lease_expires_at_epoch = NULL
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
            AND claim_fence = ?4 AND status = 'processing'
            AND next_attempt_at_epoch > claimed_at_epoch",
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            fence,
            crate::insights_worker::EVIDENCE_ERROR_SOURCE_CHANGED
        ],
    )?;
    Ok(())
}

/// The caller holds a write transaction across the fence check and deletion.
pub(super) fn discard_evidence_claim_rows_in(
    transaction: &Transaction<'_>,
    key: &SessionKey,
    claim_fence: i64,
) -> Result<usize> {
    if read_published_fence(transaction, key)? == Some(claim_fence) {
        return Ok(0);
    }
    Ok(delete_turn_rows_for_fence(
        transaction,
        &turn_session_key(key),
        claim_fence,
    )?)
}

/// Take the next claim fence. It is higher than every fence any claim has
/// had before, for every session.
fn next_claim_fence_in(transaction: &Transaction<'_>) -> Result<i64> {
    Ok(transaction.query_row(
        "UPDATE evidence_claim_fence_seq SET value = value + 1 WHERE id = 1 RETURNING value",
        [],
        |row| row.get(0),
    )?)
}

#[cfg(test)]
#[path = "tests/evidence_queue_integration_tests.rs"]
mod evidence_queue_integration_tests;

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::SessionRecord;

    pub(super) fn retry_fixture(agent: &str) -> SessionRecord {
        SessionRecord {
            key: SessionKey::new("native", agent, "retry-fixture"),
            source_kind: "file".into(),
            source_label: "/synthetic/retry-fixture.jsonl".into(),
            wsl_distro: None,
            title: None,
            title_source: None,
            cwd: None,
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".into(),
            updated_at_epoch: Some(100),
            activity_cursor: "original".into(),
            activity_source: "mtime".into(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: Some("original".into()),
        }
    }

    #[test]
    fn retry_storm_discovery_and_restart_preserve_the_deadline_for_each_agent() {
        let mut violations = Vec::new();
        for agent in crate::agents::evidence_cohort() {
            let state = tempfile::tempdir().unwrap();
            let store = Store::open(state.path()).unwrap();
            let mut record = retry_fixture(agent);
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            let claim = store
                .claim_next_evidence(&[agent], 100, 60)
                .unwrap()
                .unwrap();
            assert!(
                store
                    .fail_evidence(
                        &claim,
                        EvidenceFailure::Retry {
                            next_attempt_at_epoch: 400,
                            counts_as_attempt: true,
                        },
                        crate::insights_worker::EVIDENCE_ERROR_SOURCE_CHANGED
                    )
                    .unwrap()
            );
            store.request_drilldown_evidence(&record.key).unwrap();
            record.source_fingerprint = Some("new".into());
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            record.activity_cursor = "new".into();
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            drop(store);

            let store = Store::open(state.path()).unwrap();
            store
                .reconcile_evidence_revisions(&[agent], crate::analysis::projection_revisions())
                .unwrap();
            let row = store.evidence(&record.key).unwrap().unwrap();
            let early = store
                .claim_next_evidence(&[agent], 399, 60)
                .unwrap()
                .is_some();
            if row.retry_count != 1 || row.next_attempt_at_epoch != Some(400) || early {
                violations.push(agent);
                continue;
            }
            let current = store
                .claim_next_evidence(&[agent], 400, 60)
                .unwrap()
                .unwrap();
            assert!(
                current.source_generation > claim.source_generation,
                "{agent}"
            );
        }
        assert!(
            violations.is_empty(),
            "automatic discovery cleared the retry for {violations:?}"
        );
    }

    #[test]
    fn retry_storm_discovery_defers_a_replacement_claim_for_each_agent() {
        let mut violations = Vec::new();
        for agent in crate::agents::evidence_cohort() {
            let state = tempfile::tempdir().unwrap();
            let store = Store::open(state.path()).unwrap();
            let mut record = retry_fixture(agent);
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            let now = crate::retention::unix_now();
            let old = store
                .claim_next_evidence(&[agent], now, 60)
                .unwrap()
                .unwrap();
            record.source_fingerprint = Some("new".into());
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            assert!(
                !store
                    .fail_evidence(
                        &old,
                        EvidenceFailure::Retry {
                            next_attempt_at_epoch: now + 3,
                            counts_as_attempt: true,
                        },
                        crate::insights_worker::EVIDENCE_ERROR_SOURCE_CHANGED
                    )
                    .unwrap()
            );
            let row = store.evidence(&record.key).unwrap().unwrap();
            if row.next_attempt_at_epoch.is_none_or(|due| due < now + 30)
                || store
                    .claim_next_evidence(&[agent], now + 29, 60)
                    .unwrap()
                    .is_some()
            {
                violations.push(agent);
            }
        }
        assert!(
            violations.is_empty(),
            "superseded claims were immediately eligible for {violations:?}"
        );
    }

    #[test]
    fn retry_storm_stale_records_cannot_revive_missing_sources_for_any_agent() {
        let mut violations = Vec::new();
        for agent in crate::agents::evidence_cohort() {
            let state = tempfile::tempdir().unwrap();
            let store = Store::open(state.path()).unwrap();
            let mut record = retry_fixture(agent);
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            let claim = store
                .claim_next_evidence(&[agent], 100, 60)
                .unwrap()
                .unwrap();
            assert!(
                store
                    .fail_evidence(
                        &claim,
                        EvidenceFailure::Failed {
                            revisions: crate::analysis::projection_revisions(),
                        },
                        crate::insights_worker::EVIDENCE_ERROR_SOURCE_MISSING
                    )
                    .unwrap()
            );
            store.request_drilldown_evidence(&record.key).unwrap();
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            record.activity_cursor = "cached cursor".into();
            record.source_fingerprint = Some("cached fingerprint".into());
            store.upsert_sessions(&[record.clone()], &[agent]).unwrap();
            store
                .reconcile_evidence_revisions(&[agent], crate::analysis::projection_revisions())
                .unwrap();
            if store
                .claim_next_evidence(&[agent], 1000, 60)
                .unwrap()
                .is_some()
            {
                violations.push(agent);
            }
        }
        assert!(
            violations.is_empty(),
            "missing sources were reclaimed for {violations:?}"
        );
    }

    #[test]
    fn evidence_claims_use_three_recent_turns_then_the_oldest_ticket() {
        let state = tempfile::tempdir().unwrap();
        let store = Store::open(state.path()).unwrap();
        let records = (0..5)
            .map(|index| SessionRecord {
                key: SessionKey::new("native", "claude-code", format!("session-{index}")),
                source_kind: "file".into(),
                source_label: format!("/synthetic/session-{index}.jsonl"),
                wsl_distro: None,
                title: None,
                title_source: None,
                cwd: Some("/synthetic".into()),
                recorded_cwd: Some(String::new()),
                project_root: None,
                surface: "cli".into(),
                updated_at_epoch: Some(1_000 - index),
                activity_cursor: String::new(),
                activity_source: "mtime".into(),
                subagent_count: 0,
                fork_parent_session_id: None,
                source_fingerprint: None,
            })
            .collect::<Vec<_>>();
        store.upsert_sessions(&records, &["claude-code"]).unwrap();

        let claimed = (0..3)
            .map(|_| {
                store
                    .claim_next_evidence(&["claude-code"], 100, 60)
                    .unwrap()
                    .unwrap()
                    .key
                    .session_id
            })
            .collect::<Vec<_>>();

        assert_eq!(claimed, ["session-0", "session-1", "session-2"]);
        drop(store);
        let store = Store::open(state.path()).unwrap();
        assert_eq!(
            store
                .claim_next_evidence(&["claude-code"], 100, 60)
                .unwrap()
                .unwrap()
                .key
                .session_id,
            "session-3"
        );
        let (turns, next_ticket): (i64, i64) = store
            .lock()
            .query_row(
                "SELECT successful_turns, next_ticket FROM work_queue_schedule
                  WHERE domain = 'evidence'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .unwrap();
        assert_eq!(turns, 4);
        assert_eq!(next_ticket, 10);
    }
}
