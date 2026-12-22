//! Dated V2 results belong to the session view only. Never put them in
//! session_evidence, the report, or the tool result delivery tables.

use super::selected_source::OpenCodeDatabaseBinding;
use super::*;
use crate::dto::SessionHygienePayload;
use antiburn_local::analysis::{OpenCodeV2Observation, SourceFormat};
use antiburn_local::insights::DetectorSelection;

const MAX_ASSESSMENTS: usize = 500;
const SNAPSHOT_INTERVAL: i64 = crate::insights_worker::BACKOFF_BASE_SECS;

#[derive(Default)]
pub(super) struct Assessments {
    epoch: u64,
    rows: HashMap<SessionKey, Summary>,
}

struct Summary {
    scope: Scope,
    fence: i64,
    payload: SessionHygienePayload,
}

#[derive(Clone, PartialEq, Eq)]
struct Scope {
    incarnation: u64,
    access: u64,
    epoch: u64,
    preferences: u64,
    label: String,
    cwd: Option<String>,
    binding: OpenCodeDatabaseBinding,
    family: String,
}

/// One worker owns the fence. Activity can change the generation, but
/// cannot extend the next attempt or authorize a different family.
pub(crate) struct Attempt {
    pub(crate) snapshot: Arc<crate::analysis::V2Snapshot>,
    pending_hash: bool,
    scope: Scope,
    revision: String,
    started: i64,
    selection: DetectorSelection,
}

fn family(scope: &str) -> Option<&str> {
    let (_, family) = scope.strip_prefix("scope-v2:")?.split_once(':')?;
    (family.len() == 16 && family.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(family)
}

fn revision(cursor: &str) -> Option<String> {
    let cursor = cursor.strip_prefix(selected_source::OPENCODE_DATABASE_CURSOR_PREFIX)?;
    let (_, _, _, scope): (String, String, String, String) = serde_json::from_str(cursor).ok()?;
    Some(scope)
}

/// Ignore message edits only when both cursors bind the same family and file.
pub(super) fn same_family(previous: &str, current: &str, id: &str) -> bool {
    let Some(binding) = OpenCodeDatabaseBinding::from_activity_cursor(previous, id) else {
        return false;
    };
    let Some(old) = revision(previous) else {
        return false;
    };
    OpenCodeDatabaseBinding::from_activity_cursor(current, id).as_ref() == Some(&binding)
        && family(&old)
            .is_some_and(|stamp| revision(current).as_deref().and_then(family) == Some(stamp))
}

/// Only an exact match permits publication. A change within the same
/// family leaves the completed check available for display.
#[derive(PartialEq, Eq)]
pub(super) enum SourceMatch {
    Exact,
    SameFamily,
    Unverified,
}

impl Attempt {
    pub(super) fn source_match(&self, key: &SessionKey) -> SourceMatch {
        use antiburn_local::discovery::agents::opencode::db_session_fingerprint_snapshot_with_identity;
        let Some(observed) = self.snapshot.observation.get() else {
            return SourceMatch::Unverified;
        };
        let binding = &self.scope.binding;
        if !binding.matches_file() {
            return SourceMatch::Unverified;
        }
        if observed.unchanged() {
            return SourceMatch::Exact;
        }
        // Admission samples recent headers. Older rows and data-only edits
        // require a full family hash after any intervening database write.
        let Some((revision, (hash, rows))) = db_session_fingerprint_snapshot_with_identity(
            &binding.database_path,
            key.provider_session_id(),
            &binding.file_identity,
            &|| false,
        ) else {
            return SourceMatch::Unverified;
        };
        if revision == self.revision && observed.fingerprint == format!("sv1:db:{hash}:{rows}") {
            SourceMatch::Exact
        } else if family(&revision) == Some(self.scope.family.as_str()) {
            SourceMatch::SameFamily
        } else {
            SourceMatch::Unverified
        }
    }

    /// Validate the current file after reading. A new activity revision
    /// can still describe the same family, but cannot authorize publication.
    fn current_revision(&self, key: &SessionKey) -> Option<String> {
        use antiburn_local::discovery::agents::opencode::db_session_admission_revision_connection_with_identity;
        let binding = &self.scope.binding;
        if !binding.matches_file() {
            return None;
        }
        let connection =
            antiburn_local::discovery::open_native_companion_database(&binding.database_path)
                .ok()?;
        let snapshot = connection.unchecked_transaction().ok()?;
        db_session_admission_revision_connection_with_identity(
            &snapshot,
            key.provider_session_id(),
            &binding.file_identity,
        )
    }
}

struct State {
    incarnation: u64,
    label: String,
    cwd: Option<String>,
    cursor: Option<String>,
    path: Option<String>,
    v2: bool,
    pending: bool,
    retry: Option<i64>,
    generation: i64,
    fingerprint: Option<String>,
    fence: Option<i64>,
    status: Option<String>,
}

impl State {
    const COLUMNS: &str = "s.incarnation, s.source_label, s.cwd, s.admission_revision,
                    s.fingerprint_source_path, s.source_format IS '\"open_code_v2_sqlite\"',
                    s.strict_fingerprint_pending, s.fingerprint_next_attempt_at_epoch,
                    s.source_generation, s.source_fingerprint, e.claim_fence, e.status";

    fn read(connection: &Connection, key: &SessionKey) -> Result<Option<Self>> {
        Ok(connection
            .query_row(
                &format!(
                    "SELECT {}
               FROM current_session s LEFT JOIN session_evidence e
                 USING (environment_key, agent, session_id)
              WHERE s.environment_key = ?1 AND s.agent = ?2 AND s.session_id = ?3",
                    Self::COLUMNS
                ),
                params![key.environment_key, key.agent, key.session_id],
                Self::decode,
            )
            .optional()?)
    }

    fn decode(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            incarnation: row.get(0)?,
            label: row.get(1)?,
            cwd: row.get(2)?,
            cursor: row.get(3)?,
            path: row.get(4)?,
            v2: row.get(5)?,
            pending: row.get(6)?,
            retry: row.get(7)?,
            generation: row.get(8)?,
            fingerprint: row.get(9)?,
            fence: row.get(10)?,
            status: row.get(11)?,
        })
    }

    fn scope(&self, key: &SessionKey, preferences: u64, access: u64, epoch: u64) -> Option<Scope> {
        let cursor = self.cursor.as_deref()?;
        let binding =
            OpenCodeDatabaseBinding::from_activity_cursor(cursor, key.provider_session_id())?;
        if !self.v2 || self.path.as_deref()? != binding.database_path.to_str()? {
            return None;
        }
        Some(Scope {
            incarnation: self.incarnation,
            access,
            epoch,
            preferences,
            label: self.label.clone(),
            cwd: self.cwd.clone(),
            binding,
            family: family(&revision(cursor)?)?.to_owned(),
        })
    }
}

impl Store {
    /// A request must finish under the same access and account policy.
    pub(crate) fn hygiene_epoch(&self) -> (u64, u64) {
        (
            self.destructive_write_epoch.load(Ordering::Acquire),
            self.assessments.lock().expect("assessment lock").epoch,
        )
    }

    /// Check policy again inside publication, after config attribution.
    pub(super) fn assessment_is_current(
        &self,
        tx: &Connection,
        key: &SessionKey,
        attempt: &Attempt,
    ) -> Result<bool> {
        let preferences = check_preferences::check_preferences_snapshot_in(tx)?.1;
        let epoch = self.assessments.lock().expect("assessment lock").epoch;
        Ok(State::read(tx, key)?
            .and_then(|state| {
                state.scope(
                    key,
                    preferences,
                    self.destructive_write_epoch.load(Ordering::Acquire),
                    epoch,
                )
            })
            .as_ref()
            == Some(&attempt.scope))
    }

    pub(super) fn reject_v2_publication(
        &self,
        tx: &rusqlite::Transaction<'_>,
        key: &SessionKey,
        fence: i64,
        attempt: &Attempt,
        source: SourceMatch,
    ) -> Result<()> {
        if source != SourceMatch::SameFamily || !self.assessment_is_current(tx, key, attempt)? {
            let mut cache = self.assessments.lock().expect("assessment lock");
            if cache.rows.get(key).is_some_and(|row| row.fence == fence) {
                cache.rows.remove(key);
            }
        }
        Self::discard_v2_attempt(tx, key, fence, attempt)
    }

    fn discard_v2_attempt(
        tx: &rusqlite::Transaction<'_>,
        key: &SessionKey,
        fence: i64,
        attempt: &Attempt,
    ) -> Result<()> {
        tx.execute(
            "UPDATE session_evidence
                SET status = 'pending', last_error = ?5, retry_count = 0,
                    next_attempt_at_epoch = ?6, claimed_at_epoch = NULL, lease_expires_at_epoch = NULL
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND claim_fence = ?4 AND status = 'processing'",
            params![key.environment_key, key.agent, key.session_id, fence,
                crate::insights_worker::EVIDENCE_ERROR_SOURCE_CHANGED,
                attempt.started.saturating_add(SNAPSHOT_INTERVAL)],
        )?;
        evidence_queue::discard_evidence_claim_rows_in(tx, key, fence)?;
        Ok(())
    }

    /// Remove the display cache and invalidate readers that still hold its old scope.
    pub(crate) fn invalidate_hygiene_snapshots(&self) -> Vec<SessionKey> {
        let mut cache = self.assessments.lock().expect("assessment lock");
        cache.epoch += 1;
        cache.rows.drain().map(|(key, _)| key).collect()
    }

    pub(crate) fn v2_attempt(
        &self,
        claim: &EvidenceClaim,
        record: &SessionRecord,
        now: i64,
    ) -> Result<Option<Attempt>> {
        if native_opencode_sqlite_format(&record.key, &record.source_kind, &record.source_label)
            != Some(SourceFormat::OpenCodeSqliteV2)
            || record.wsl_distro.is_some()
            || !crate::analysis::is_active(record.updated_at_epoch, now)
        {
            return Ok(None);
        }
        let connection = self.lock();
        let Some(state) = State::read(&connection, &record.key)? else {
            return Ok(None);
        };
        if state.fence != Some(claim.claim_fence)
            || state.cursor.as_ref() != Some(&record.activity_cursor)
        {
            return Ok(None);
        }
        let (enabled, preferences) = check_preferences::check_preferences_snapshot_in(&connection)?;
        let cache = self.assessments.lock().expect("assessment lock");
        let Some(scope) = state.scope(
            &record.key,
            preferences,
            self.destructive_write_epoch.load(Ordering::Acquire),
            cache.epoch,
        ) else {
            return Ok(None);
        };
        Ok(Some(Attempt {
            pending_hash: state.pending,
            snapshot: Arc::new(crate::analysis::V2Snapshot {
                binding: scope.binding.clone(),
                observation: Default::default(),
                limited: Default::default(),
            }),
            scope,
            revision: revision(&record.activity_cursor).context("missing V2 revision")?,
            started: now,
            selection: DetectorSelection::from_enabled(enabled),
        }))
    }

    /// A snapshot limit must not erase prior evidence or override a strict
    /// hash that completed while this reader was running.
    pub(crate) fn finish_limited_snapshot(
        &self,
        claim: &EvidenceClaim,
        attempt: &Attempt,
    ) -> Result<()> {
        let mut connection = self.lock();
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let key = &claim.key;
        if State::read(&tx, key)?.is_some_and(|state| {
            state.generation == claim.source_generation && state.pending == attempt.pending_hash
        }) && self.assessment_is_current(&tx, key, attempt)?
        {
            tx.execute(
                "UPDATE session_evidence SET status = 'failed', last_error = ?5,
                    claimed_at_epoch = NULL, lease_expires_at_epoch = NULL, next_attempt_at_epoch = NULL
                 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                   AND claim_fence = ?4 AND status = 'processing'",
                params![key.environment_key, key.agent, key.session_id, claim.claim_fence, FINGERPRINT_SIZE_LIMIT_ERROR],
            )?;
        }
        Self::discard_v2_attempt(&tx, key, claim.claim_fence, attempt)?;
        tx.commit()?;
        Ok(())
    }

    /// Return true only for the original, strict claim. Otherwise discard
    /// the staged turn rows and retain at most one dated set of results.
    pub(crate) fn finish_v2_snapshot(
        &self,
        claim: &EvidenceClaim,
        attempt: &Attempt,
        observation: &OpenCodeV2Observation,
        evidence: &antiburn_local::analysis::SessionEvidence,
    ) -> Result<bool> {
        let current = if observation.unchanged() && attempt.scope.binding.matches_file() {
            Some(observation.scope.clone())
        } else {
            attempt.current_revision(&claim.key)
        };
        let payload =
            crate::commands::hygiene_snapshot(evidence, &attempt.selection, attempt.started);
        let mut connection = self.lock();
        let tx = connection.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        let state = State::read(&tx, &claim.key)?;
        let preferences = check_preferences::check_preferences_snapshot_in(&tx)?.1;
        let mut cache = self.assessments.lock().expect("assessment lock");
        let key = &claim.key;
        let valid = state.as_ref().is_some_and(|state| {
            state.fence == Some(claim.claim_fence)
                && state.status.as_deref() == Some("processing")
                && state.retry != Some(i64::MAX)
                && state
                    .scope(
                        key,
                        preferences,
                        self.destructive_write_epoch.load(Ordering::Acquire),
                        cache.epoch,
                    )
                    .as_ref()
                    == Some(&attempt.scope)
                && family(&observation.scope) == Some(attempt.scope.family.as_str())
                && current.as_deref().and_then(family) == Some(attempt.scope.family.as_str())
        });
        let exact = valid
            && state.as_ref().is_some_and(|state| {
                !state.pending
                    && state.generation == claim.source_generation
                    && state.fingerprint.as_ref() == Some(&observation.fingerprint)
                    && observation.scope == attempt.revision
                    && current.as_ref() == Some(&attempt.revision)
            });
        if !exact {
            Self::discard_v2_attempt(&tx, key, claim.claim_fence, attempt)?;
        }
        tx.commit()?;
        if valid {
            if cache.rows.len() >= MAX_ASSESSMENTS
                && !cache.rows.contains_key(key)
                && let Some(oldest) = cache
                    .rows
                    .iter()
                    .min_by_key(|(_, row)| row.fence)
                    .map(|(key, _)| key.clone())
            {
                cache.rows.remove(&oldest);
            }
            cache.rows.insert(
                key.clone(),
                Summary {
                    scope: attempt.scope.clone(),
                    fence: claim.claim_fence,
                    payload,
                },
            );
        } else if cache
            .rows
            .get(key)
            .is_some_and(|row| row.fence <= claim.claim_fence)
        {
            cache.rows.remove(key);
        }
        Ok(exact)
    }

    /// Recheck the selected sources after badge calculation. The keys, evidence
    /// and payloads must have the same order, including duplicate requests.
    pub(crate) fn hygiene_progress(
        &self,
        keys: &[SessionKey],
        rows: &[(Option<EvidenceRow>, Option<i64>)],
        preferences: u64,
        payloads: &mut [SessionHygienePayload],
    ) -> Result<()> {
        anyhow::ensure!(
            keys.len() == rows.len() && keys.len() == payloads.len(),
            "inconsistent hygiene page"
        );
        let positions: Vec<_> = keys
            .iter()
            .enumerate()
            .filter_map(|(i, key)| {
                (key.agent == "opencode" && key.environment_key == "native").then_some(i)
            })
            .collect();
        if positions.is_empty() {
            return Ok(());
        }
        let requested: Vec<_> = positions.iter().map(|&i| keys[i].clone()).collect();
        let states = self.session_page(
            &requested,
            &format!(
                "SELECT {}, requested.position FROM requested
                LEFT JOIN current_session s USING (environment_key, agent, session_id)
                LEFT JOIN session_evidence e USING (environment_key, agent, session_id)",
                State::COLUMNS
            ),
            |row| match row.get_ref(0)? {
                rusqlite::types::ValueRef::Null => Ok(None),
                _ => State::decode(row).map(Some),
            },
        )?;
        for (i, state) in positions.into_iter().zip(states) {
            let (row, generation) = &rows[i];
            self.apply_hygiene_progress(
                &keys[i],
                state,
                row.as_ref(),
                *generation,
                preferences,
                &mut payloads[i],
            );
        }
        Ok(())
    }

    /// Only the private session view reads dated assessments. The report
    /// and remediation paths continue to require published evidence.
    fn apply_hygiene_progress(
        &self,
        key: &SessionKey,
        state: Option<State>,
        row: Option<&EvidenceRow>,
        generation: Option<i64>,
        preferences: u64,
        payload: &mut SessionHygienePayload,
    ) {
        let binding_missing = state.as_ref().is_some_and(|state| {
            (state.v2 && state.cursor.is_some() || state.pending && state.path.is_some())
                && state
                    .cursor
                    .as_deref()
                    .and_then(|cursor| {
                        OpenCodeDatabaseBinding::from_activity_cursor(
                            cursor,
                            key.provider_session_id(),
                        )
                    })
                    .is_none_or(|binding| {
                        binding.database_path.to_str() != state.path.as_deref()
                            || !binding.matches_file()
                    })
        });
        let mut cache = self.assessments.lock().expect("assessment lock");
        let Some(state) = state else {
            cache.rows.remove(key);
            payload.unavailable();
            return;
        };
        if generation != Some(state.generation)
            || state.fence != row.map(|row| row.claim_fence)
            || state.status.as_deref() != row.map(|row| row.status.as_str())
        {
            payload.wait_for("snapshot");
            // A new claim can start while the session view computes badges.
            // Only a snapshot bound to the new scope can survive this race.
            if !state.v2 || !matches!(state.status.as_deref(), Some("pending" | "processing")) {
                return;
            }
        }
        if binding_missing || state.pending && state.retry == Some(i64::MAX) {
            cache.rows.remove(key);
            payload.unavailable();
            return;
        }
        if state.pending
            && !matches!(state.status.as_deref(), Some("processing" | "failed"))
            && payload.wait_reason.is_none()
        {
            if !state.v2 && state.path.is_some() && payload.evidence_state == "stale" {
                payload.wait_reason = Some("fingerprint");
            } else {
                payload.wait_for("fingerprint");
            }
            if !state.v2 {
                payload.retry_at_epoch = state.retry;
            }
        }
        if !state.v2 {
            cache.rows.remove(key);
            return;
        }
        if payload.evidence_state == "failed" {
            cache.rows.remove(key);
            return;
        }
        if matches!(payload.evidence_state, "ready" | "unsupported") {
            return;
        }
        let scope = state.scope(
            key,
            preferences,
            self.destructive_write_epoch.load(Ordering::Acquire),
            cache.epoch,
        );
        if payload.evidence_state == "stale" {
            payload.wait_for(payload.wait_reason.unwrap_or("snapshot"));
        }
        let Some(summary) = cache.rows.get(key) else {
            return;
        };
        if Some(&summary.scope) != scope.as_ref()
            || row.is_none_or(|row| {
                row.published_fence
                    .is_some_and(|fence| fence > summary.fence)
            })
        {
            cache.rows.remove(key);
            return;
        }
        let mut dated = summary.payload.clone();
        dated.retry_at_epoch = payload.retry_at_epoch;
        dated.wait_reason = payload.wait_reason;
        *payload = dated;
    }
}
