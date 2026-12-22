use super::*;

// Use three statement shapes so single-row retries do not bind a full page.
fn page_slots(count: usize) -> String {
    let values = (0..count)
        .map(|i| format!("({i}, ?, ?, ?)"))
        .collect::<Vec<_>>()
        .join(",");
    format!(
        "WITH slots(position, environment_key, agent, session_id) AS (VALUES {values}),
              requested AS (SELECT * FROM slots WHERE environment_key IS NOT NULL)"
    )
}

fn page_shape(len: usize) -> (usize, &'static str) {
    use std::sync::LazyLock;
    const SMALL: usize = 4;
    const MEDIUM: usize = 64;
    static FEW: LazyLock<String> = LazyLock::new(|| page_slots(SMALL));
    static PAGE: LazyLock<String> = LazyLock::new(|| page_slots(MEDIUM));
    static BATCH: LazyLock<String> = LazyLock::new(|| page_slots(SCAN_HISTORY_KEY_BATCH_SIZE));
    if len <= SMALL {
        (SMALL, &FEW)
    } else if len <= MEDIUM {
        (MEDIUM, &PAGE)
    } else {
        (SCAN_HISTORY_KEY_BATCH_SIZE, &BATCH)
    }
}

/// Only the cached fields that the activity list displays.
pub(crate) struct ActivityDetails {
    pub(crate) breakdowns: Option<(String, String, String)>,
    pub(crate) fork_child_count: u32,
}

impl Store {
    /// Read one result per requested key, including duplicates and missing rows.
    /// Each query must return one row per position. Restore order here so SQLite
    /// does not copy large evidence strings into a temporary sort table.
    pub(super) fn session_page<T>(
        &self,
        keys: &[SessionKey],
        select: &str,
        decode: impl Fn(&rusqlite::Row<'_>) -> rusqlite::Result<T>,
    ) -> Result<Vec<T>> {
        if keys.is_empty() {
            return Ok(Vec::new());
        }
        let (slots, prefix) = page_shape(keys.len());
        let sql = format!("{prefix} {select}");
        let mut ordered = std::iter::repeat_with(|| None)
            .take(keys.len())
            .collect::<Vec<_>>();
        {
            // Keep one snapshot across chunks. A writer can change a repeated
            // key between queries if we release the connection earlier.
            let mut connection = self.lock();
            let transaction = connection.transaction()?;
            let mut statement = transaction.prepare_cached(&sql)?;
            for (chunk, output) in keys.chunks(slots).zip(ordered.chunks_mut(slots)) {
                let bindings = chunk
                    .iter()
                    .flat_map(|key| [&key.environment_key, &key.agent, &key.session_id])
                    .map(Some)
                    .chain(std::iter::repeat_n(None, 3 * (slots - chunk.len())));
                let mut rows = statement.query(rusqlite::params_from_iter(bindings))?;
                while let Some(row) = rows.next()? {
                    output[row.get::<_, usize>("position")?] = Some(decode(row)?);
                }
            }
            drop(statement);
            transaction.commit()?;
        }
        ordered
            .into_iter()
            .map(|value| value.ok_or_else(|| anyhow::anyhow!("missing session page position")))
            .collect()
    }

    /// Count children without loading their IDs or the full analysis.
    pub(crate) fn activity_details(&self, keys: &[SessionKey]) -> Result<Vec<ActivityDetails>> {
        self.session_page(keys,
            "SELECT a.model_breakdown_json, a.pricing_breakdown_json, a.inclusive_models_json,
                    (SELECT COUNT(*) FROM session_relation r
                      WHERE r.environment_key = requested.environment_key
                        AND r.agent = requested.agent AND r.kind = 'forkParent'
                        AND r.related_id = requested.session_id), requested.position
               FROM requested LEFT JOIN session_analysis a USING (environment_key, agent, session_id)",
            |row| Ok(ActivityDetails {
                breakdowns: match row.get::<_, Option<String>>(0)? {
                    Some(models) => Some((models, row.get(1)?, row.get(2)?)),
                    None => None,
                },
                fork_child_count: row.get(3)?,
            }))
    }

    /// Read evidence and generation in the same snapshot so badges cannot mix revisions.
    pub(crate) fn hygiene_page(
        &self,
        keys: &[SessionKey],
    ) -> Result<Vec<(Option<EvidenceRow>, Option<i64>)>> {
        self.session_page(
            keys,
            "SELECT e.environment_key, e.agent, e.session_id, e.status,
                    e.analyzed_generation, e.processed_fingerprint,
                    e.parser_revision, e.analyzer_revision, e.evidence_schema_revision,
                    e.evidence_json, e.retry_count, e.claim_fence,
                    e.claimed_at_epoch, e.lease_expires_at_epoch, e.next_attempt_at_epoch,
                    e.analyzed_at_epoch, e.last_error, e.published_fence, s.source_generation,
                    requested.position
               FROM requested
               LEFT JOIN session_evidence e USING (environment_key, agent, session_id)
               LEFT JOIN session s USING (environment_key, agent, session_id)",
            |row| {
                let evidence = match row.get_ref(0)? {
                    rusqlite::types::ValueRef::Null => None,
                    _ => Some(evidence_from_row(row)?),
                };
                Ok((evidence, row.get(18)?))
            },
        )
    }
}

#[cfg(test)]
mod admission_tests {
    use super::*;

    fn record() -> SessionRecord {
        SessionRecord {
            key: SessionKey::new("native", "opencode", "admission-fixture"),
            source_kind: "providerDb".into(),
            source_label: "opencode:admission-fixture".into(),
            wsl_distro: None,
            title: None,
            title_source: None,
            cwd: Some("/synthetic".into()),
            project_root: None,
            recorded_cwd: Some(String::new()),
            surface: "cli".into(),
            updated_at_epoch: Some(1000),
            activity_cursor: "opencode-admission-v1:database-one:revision-one".into(),
            activity_source: "unknown".into(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: None,
        }
    }

    #[test]
    fn pending_admission_survives_restart_and_rejects_old_completion_after_new_generation() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open(directory.path()).unwrap();
        let mut record = record();
        store
            .upsert_sessions(std::slice::from_ref(&record), &["opencode"])
            .unwrap();
        let old = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        assert!(
            store
                .claim_next_evidence(&["opencode"], 1000, 60)
                .unwrap()
                .is_none()
        );
        assert!(
            store
                .complete_source_fingerprint(&old, "strict-one", 1000, || false)
                .unwrap()
        );
        let claim = store
            .claim_next_evidence(&["opencode"], 1000, 60)
            .unwrap()
            .unwrap();
        record.activity_cursor = "opencode-admission-v1:database-one:revision-two".into();
        store
            .upsert_sessions(std::slice::from_ref(&record), &["opencode"])
            .unwrap();
        let stale = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        assert!(stale.generation > claim.source_generation);
        assert!(
            store
                .session(&record.key)
                .unwrap()
                .unwrap()
                .source_fingerprint
                .is_none()
        );
        drop(store);
        let store = Store::open(directory.path()).unwrap();
        let current = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        assert_eq!(current.generation, stale.generation);
        assert!(
            store
                .claim_next_evidence(&["opencode"], 2000, 60)
                .unwrap()
                .is_none()
        );
        record.activity_cursor = "opencode-admission-v1:database-two:revision-two".into();
        store
            .upsert_sessions(std::slice::from_ref(&record), &["opencode"])
            .unwrap();
        assert!(
            !store
                .complete_source_fingerprint(&current, "stale-strict", 2000, || false)
                .unwrap()
        );
        let current = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        assert!(
            store
                .complete_source_fingerprint(&current, "strict-two", 2000, || false)
                .unwrap()
        );
        assert!(
            !store
                .complete_source_fingerprint(&current, "duplicate-strict", 2000, || false)
                .unwrap()
        );
        let due = store
            .evidence(&record.key)
            .unwrap()
            .unwrap()
            .next_attempt_at_epoch
            .unwrap();
        assert!(
            store
                .claim_next_evidence(&["opencode"], due - 1, 60)
                .unwrap()
                .is_none()
        );
        let next = store
            .claim_next_evidence(&["opencode"], due, 60)
            .unwrap()
            .unwrap();
        assert!(next.source_generation > claim.source_generation);
        assert_eq!(
            store
                .session(&record.key)
                .unwrap()
                .unwrap()
                .source_fingerprint
                .as_deref(),
            Some("strict-two")
        );
    }

    #[test]
    fn unchanged_admission_does_not_cancel_a_hash_but_policy_and_recreation_do() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(directory.path()).unwrap();
        let record = record();
        store
            .upsert_sessions(std::slice::from_ref(&record), &["opencode"])
            .unwrap();
        let pending = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        store
            .upsert_sessions(std::slice::from_ref(&record), &["opencode"])
            .unwrap();
        assert!(
            store
                .complete_source_fingerprint(&pending, "strict-one", 1000, || false)
                .unwrap()
        );
        store
            .lock()
            .execute(
                "UPDATE session SET strict_fingerprint_pending = 1, source_fingerprint = NULL",
                [],
            )
            .unwrap();
        let pending = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        store.grant_dir("Documents").unwrap();
        assert!(
            !store
                .complete_source_fingerprint(&pending, "stale-policy", 1000, || false)
                .unwrap()
        );
        let pending = store
            .pending_source_fingerprint(&record.key)
            .unwrap()
            .unwrap();
        let guard = store
            .begin_session_write(&record.key, &record.source_label)
            .unwrap();
        store.delete_session_if_current(&guard, None).unwrap();
        store
            .upsert_sessions(std::slice::from_ref(&record), &["opencode"])
            .unwrap();
        assert!(
            !store
                .complete_source_fingerprint(&pending, "stale-incarnation", 1000, || false)
                .unwrap()
        );
    }
}

/// One session's analysis state, as [`Store::hygiene_summary_rows`] reads it.
#[derive(Debug, Clone)]
pub struct HygieneSummaryRow {
    /// True when analysis reached a terminal state for the current source.
    pub settled: bool,
    /// Current ready evidence JSON, when the session has one.
    pub evidence_json: Option<String>,
}

/// The current UTC time as a fixed-width RFC 3339 stamp, so plain string
/// comparison of two values stays chronological.
pub fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// An epoch stamp as the RFC 3339 string the views parse.
///
/// Lives beside [`now_rfc3339`] because the two answer the same question in the
/// same spelling; every payload that carries a time uses one of them, so the
/// webview never has to guess a format.
pub fn iso_from_epoch(epoch: Option<i64>) -> String {
    let epoch = epoch.unwrap_or(0);
    time::OffsetDateTime::from_unix_timestamp(epoch)
        .ok()
        .and_then(|at| {
            at.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "1970-01-01T00:00:00Z".to_string())
}

/// Insert a `forkParent` relation naming `parent` as `key`'s fork parent.
///
/// The table's primary key covers `related_id`, so this only guards a
/// repeat call naming the same `parent` — it does not stop a second call
/// from giving `key` a second, different parent. A caller that must keep
/// one parent per session checks for an existing one first.
///
/// Returns whether this call inserted the row, using `changes()` rather
/// than the `execute` row count so a caller can log only a real insert.
pub(super) fn insert_fork_parent_in(
    connection: &Connection,
    key: &SessionKey,
    parent: &str,
) -> Result<bool> {
    connection.execute(
        "INSERT INTO session_relation
             (environment_key, agent, session_id, kind, related_id, label)
         VALUES (?1, ?2, ?3, 'forkParent', ?4, NULL)
         ON CONFLICT DO NOTHING",
        params![key.environment_key, key.agent, key.session_id, parent],
    )?;
    Ok(connection.changes() > 0)
}

/// Read the writer revision while the caller holds the Store mutex.
pub(super) fn revision_of(connection: &Connection) -> Revision {
    Revision(connection.total_changes())
}

/// Allocate an incarnation inside the write transaction. Rollback also restores the
/// counter.
pub(super) fn allocate_incarnation_in(connection: &Connection) -> Result<Incarnation> {
    let value = connection.query_row(
        "UPDATE session_incarnation_seq SET value = value + 1 WHERE id = 1 RETURNING value",
        [],
        |row| row.get::<_, u64>(0),
    )?;
    Ok(Incarnation(value))
}

/// What one [`upsert_session_in`] call found and wrote.
struct UpsertedSession {
    previous_generation: Option<i64>,
    source_generation: i64,
    activity_cursor_changed: bool,
    same_v2_family: bool,
    /// The row's incarnation after the write: the existing one on an update,
    /// a newly allocated one on an insert.
    incarnation: Incarnation,
}

/// Reserve the writer before checking source bindings or reading session state.
pub(super) fn upsert_sessions_in(
    tx: &rusqlite::Transaction<'_>,
    records: &[SessionRecord],
    evidence_agents: &[&str],
    source_confirmed: bool,
    folder_evidence: Option<&folder_session_evidence::FolderSessionEvidence>,
    checkout: Option<&model::PiCheckoutCheck>,
) -> Result<Vec<(SessionKey, Incarnation)>> {
    let mut incarnations = Vec::with_capacity(records.len());
    let now = crate::retention::unix_now();
    for record in records {
        let upserted = upsert_session_in(tx, record)?;
        if let Some(evidence) = folder_evidence {
            folder_session_evidence::replace_in(tx, &record.key, evidence)?;
        }
        if let Some(checkout) = checkout {
            write_pi_checkout_check(
                tx,
                &record.key,
                upserted.previous_generation.is_none(),
                checkout,
            )?;
        }
        let generation_increased = upserted
            .previous_generation
            .is_none_or(|previous| upserted.source_generation > previous);
        if evidence_agents.contains(&record.key.agent.as_str())
            && (generation_increased
                || upserted.activity_cursor_changed
                || (source_confirmed && evidence_source_failure_in(tx, &record.key, false)?))
        {
            enroll_evidence_after_source_update_in(
                tx,
                &record.key,
                now,
                source_confirmed,
                upserted.same_v2_family,
            )?;
        }
        incarnations.push((record.key.clone(), upserted.incarnation));
    }
    Ok(incarnations)
}

fn write_pi_checkout_check(
    connection: &Connection,
    key: &SessionKey,
    new_session: bool,
    check: &model::PiCheckoutCheck,
) -> Result<()> {
    let keys = params![key.environment_key, key.agent, key.session_id];
    match check {
        model::PiCheckoutCheck::Deferred => {
            connection.execute(
                "INSERT OR IGNORE INTO pending_pi_checkout VALUES (?1, ?2, ?3)",
                keys,
            )?;
        }
        model::PiCheckoutCheck::Finished(observation) => {
            let was_pending = connection.execute(
                "DELETE FROM pending_pi_checkout
                    WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
                keys,
            )? > 0;
            if (new_session || was_pending)
                && let Some(observation) = observation
            {
                connection.execute(
                    "INSERT INTO session_checkout_observation
                        (environment_key, agent, session_id, checkout_root, checkout_identity,
                         main_root, fetch_origin, observed_at_epoch)
                     VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
                     ON CONFLICT(environment_key, agent, session_id) DO NOTHING",
                    params![
                        key.environment_key,
                        key.agent,
                        key.session_id,
                        observation.checkout_root,
                        observation.checkout_identity,
                        observation.main_root,
                        observation.fetch_origin,
                        observation.observed_at_epoch,
                    ],
                )?;
            }
        }
    }
    Ok(())
}

impl Store {
    /// Read the durable checkout marker for this session, independent of the grant prompt.
    pub(crate) fn pi_checkout_pending(&self, key: &SessionKey) -> Result<bool> {
        let connection = self.lock();
        Ok(connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM pending_pi_checkout
                WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3)",
            params![key.environment_key, key.agent, key.session_id],
            |row| row.get(0),
        )?)
    }
}

fn upsert_session_in(connection: &Connection, record: &SessionRecord) -> Result<UpsertedSession> {
    selected_source::persist_selection_in(connection, record)?;
    let admission_revision = (record.key.environment_key == "native"
        && record.key.agent == "opencode"
        && record.source_kind == "providerDb"
        && (record.activity_cursor.starts_with("opencode-admission-v1:")
            || record
                .activity_cursor
                .starts_with(selected_source::OPENCODE_DATABASE_CURSOR_PREFIX)))
    .then_some(record.activity_cursor.as_str());
    let database_binding = admission_revision.and_then(|revision| {
        selected_source::OpenCodeDatabaseBinding::from_activity_cursor(
            revision,
            record.key.provider_session_id(),
        )
    });
    let source_path = database_binding
        .as_ref()
        .and_then(|binding| binding.database_path.to_str());
    let previous_state = connection
        .query_row(
            "SELECT source_generation, activity_cursor, incarnation,
                    source_kind = 'providerDb' AND source_label = ?4 AND cwd IS ?5
                    AND wsl_distro IS NULL AND fingerprint_source_path IS ?6
               FROM session
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id,
                record.source_label,
                record.cwd,
                source_path,
            ],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    Incarnation(row.get::<_, u64>(2)?),
                    row.get::<_, bool>(3)?,
                ))
            },
        )
        .optional()?;
    let previous_generation = previous_state.as_ref().map(|(generation, ..)| *generation);
    let native_file = record.key.environment_key == "native" && record.source_kind == "file";
    let unknown_file_activity =
        native_file && record.activity_source == "unknown" && record.updated_at_epoch.is_none();
    let clear_file_activity = unknown_file_activity
        && (record
            .activity_cursor
            .starts_with(SessionRecord::ACTIVITY_RETRY_PREFIX)
            || record
                .activity_cursor
                .starts_with(SessionRecord::EMPTY_ACTIVITY_PREFIX));
    // An incomplete Codex window check cannot disprove a saved event or
    // associate it with the new file generation.
    let activity_cursor = if unknown_file_activity && !clear_file_activity {
        ""
    } else {
        record.activity_cursor.as_str()
    };
    let activity_cursor_changed = previous_state
        .as_ref()
        .is_some_and(|(_, cursor, ..)| cursor != activity_cursor);
    let same_v2_family = database_binding.is_some()
        && record.wsl_distro.is_none()
        && previous_state
            .as_ref()
            .is_some_and(|(_, cursor, _, same_source)| {
                *same_source
                    && v2_assessment::same_family(
                        cursor,
                        activity_cursor,
                        record.key.provider_session_id(),
                    )
            });
    // Conflict updates preserve the incarnation. Only new rows advance the counter.
    let incarnation = match previous_state {
        Some((_, _, incarnation, _)) => incarnation,
        None => allocate_incarnation_in(connection)?,
    };
    let now = now_rfc3339();
    let source_format = match (
        record.key.environment_key.as_str(),
        record.source_kind.as_str(),
        &record.wsl_distro,
    ) {
        ("native", "file", None) => antiburn_local::analysis::SourceFormat::indexed_jsonl(
            &record.key.agent,
            Path::new(&record.source_label),
        ),
        _ => selected_source::stored_native_opencode_format(
            &record.key,
            &record.source_kind,
            &record.source_label,
        ),
    }
    .map(|format| serde_json::to_string(&format))
    .transpose()?;
    connection.execute(
        "INSERT INTO session (
             environment_key, agent, session_id, source_kind, source_label, wsl_distro,
             title, title_source, cwd, surface, updated_at_epoch,
             activity_cursor, activity_source, subagent_count,
             first_seen_at, last_seen_at, source_fingerprint, source_generation,
               incarnation, admission_revision, strict_fingerprint_pending, fingerprint_source_path,
               source_format, recorded_cwd, project_root)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7,
                 CASE WHEN ?7 IS NOT NULL THEN ?8 ELSE NULL END,
                 ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?15, ?16,
                 CASE WHEN ?16 IS NOT NULL THEN 1 ELSE 0 END,
                   ?17, ?18, CASE WHEN ?18 IS NOT NULL THEN 1 ELSE 0 END, ?19, ?20, ?21, ?22)
         ON CONFLICT(environment_key, agent, session_id) DO UPDATE SET
             source_kind = excluded.source_kind,
              source_label = excluded.source_label,
              source_format = excluded.source_format,
             wsl_distro = excluded.wsl_distro,
             title = COALESCE(excluded.title, session.title),
             title_source = CASE
                 WHEN excluded.title IS NOT NULL THEN excluded.title_source
                 WHEN session.title IS NOT NULL THEN session.title_source
                 ELSE NULL
             END,
             cwd = CASE WHEN excluded.recorded_cwd IS NOT NULL THEN excluded.cwd
                        ELSE COALESCE(excluded.cwd, session.cwd) END,
             recorded_cwd = COALESCE(excluded.recorded_cwd, session.recorded_cwd),
             project_root = excluded.project_root,
             surface = excluded.surface,
             updated_at_epoch = CASE
                 WHEN ?23 THEN NULL
                 WHEN session.activity_source = 'event'
                      AND excluded.activity_source <> 'event'
                     THEN session.updated_at_epoch
                 WHEN ?25 THEN NULL
                 WHEN excluded.activity_source = 'event'
                      AND excluded.updated_at_epoch IS NOT NULL
                       AND ?24
                      AND excluded.activity_cursor <> ''
                      AND (excluded.activity_cursor <> session.activity_cursor
                           OR excluded.source_fingerprint <> session.source_fingerprint)
                     THEN excluded.updated_at_epoch
                 WHEN excluded.activity_source = 'event'
                      AND session.activity_source = 'event'
                     THEN MAX(COALESCE(excluded.updated_at_epoch, 0),
                              COALESCE(session.updated_at_epoch, 0))
                 WHEN excluded.activity_source = 'event'
                     THEN excluded.updated_at_epoch
                 ELSE MAX(COALESCE(excluded.updated_at_epoch, 0),
                          COALESCE(session.updated_at_epoch, 0))
             END,
             activity_cursor = excluded.activity_cursor,
             activity_source = CASE
                 WHEN ?23 THEN excluded.activity_source
                 WHEN excluded.activity_source = 'event'
                     THEN 'event'
                 WHEN session.activity_source = 'event'
                     THEN 'event'
                 ELSE excluded.activity_source
             END,
             subagent_count = excluded.subagent_count,
               source_fingerprint = CASE
                   WHEN excluded.agent = 'opencode'
                        AND session.source_label IS NOT excluded.source_label THEN NULL
                   WHEN excluded.admission_revision IS NOT NULL AND
                        (session.admission_revision IS NOT excluded.admission_revision
                         OR session.source_label IS NOT excluded.source_label)
                      THEN NULL
                  ELSE COALESCE(excluded.source_fingerprint, session.source_fingerprint) END,
               source_generation = CASE
                   WHEN excluded.agent = 'opencode'
                        AND session.source_label IS NOT excluded.source_label
                       THEN session.source_generation + 1
                   WHEN excluded.admission_revision IS NOT NULL AND
                       (session.admission_revision IS NOT excluded.admission_revision
                        OR session.source_label IS NOT excluded.source_label)
                      THEN session.source_generation + 1
                  WHEN excluded.source_fingerprint IS NULL THEN session.source_generation
                 WHEN session.source_fingerprint = excluded.source_fingerprint
                     THEN session.source_generation
                 ELSE session.source_generation + 1
              END,
                strict_fingerprint_pending = CASE
                    WHEN excluded.agent = 'opencode'
                         AND session.source_label IS NOT excluded.source_label THEN 1
                    WHEN excluded.admission_revision IS NOT NULL AND
                        (session.admission_revision IS NOT excluded.admission_revision
                         OR session.source_label IS NOT excluded.source_label
                         OR session.fingerprint_source_path IS NOT excluded.fingerprint_source_path)
                       THEN 1
                  WHEN excluded.source_fingerprint IS NOT NULL THEN 0
                  ELSE session.strict_fingerprint_pending END,
              admission_revision = excluded.admission_revision,
              fingerprint_source_path = excluded.fingerprint_source_path,
                fingerprint_next_attempt_at_epoch = CASE
                     WHEN excluded.agent = 'opencode'
                          AND session.source_label IS NOT excluded.source_label THEN NULL
                     WHEN excluded.admission_revision IS NOT NULL AND
                         (session.admission_revision IS NOT excluded.admission_revision
                          OR session.fingerprint_source_path IS NOT excluded.fingerprint_source_path
                          OR session.source_label IS NOT excluded.source_label) THEN NULL
                   ELSE session.fingerprint_next_attempt_at_epoch END,
                fingerprint_retry_count = CASE
                    WHEN excluded.agent = 'opencode'
                         AND session.source_label IS NOT excluded.source_label THEN 0
                    WHEN excluded.admission_revision IS NOT NULL AND
                         (session.admission_revision IS NOT excluded.admission_revision
                          OR session.fingerprint_source_path IS NOT excluded.fingerprint_source_path
                          OR session.source_label IS NOT excluded.source_label) THEN 0
                   ELSE session.fingerprint_retry_count END,
               fingerprint_in_flight = CASE
                   WHEN session.admission_revision IS NOT excluded.admission_revision
                        OR (excluded.agent = 'opencode'
                            AND session.source_label IS NOT excluded.source_label) THEN 0
                  ELSE session.fingerprint_in_flight END,
              last_seen_at = excluded.last_seen_at",
        params![
            record.key.environment_key,
            record.key.agent,
            record.key.session_id,
            record.source_kind,
            record.source_label,
            record.wsl_distro,
            record.title,
            record.title_source,
            record.cwd,
            record.surface,
            record.updated_at_epoch,
            activity_cursor,
            record.activity_source,
            record.subagent_count,
            now,
            record.source_fingerprint,
            incarnation.0,
            admission_revision,
            source_path,
            source_format,
            record.recorded_cwd,
            record.project_root,
            clear_file_activity,
            native_file,
            unknown_file_activity,
        ],
    )?;

    if record.key.agent == "opencode"
        && selected_source::native_opencode_sqlite_format(
            &record.key,
            &record.source_kind,
            &record.source_label,
        ) != Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1)
    {
        connection.execute(
            "DELETE FROM opencode_journal_delivery
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )?;
    }

    // A fork parent is written only when the caller actually observed one.
    //
    // Absence is not evidence. Some adapters resolve lineage only when a
    // session opens. A later scan must not erase that relation.
    if let Some(parent) = &record.fork_parent_session_id {
        let scoped_parent = database_binding
            .as_ref()
            .map(|binding| {
                selected_source::opencode_database_session_key_in(connection, binding, parent)
            })
            .transpose()?;
        let parent_key = scoped_parent
            .as_ref()
            .map_or(parent.as_str(), |key| key.session_id.as_str());
        if parent_key != parent {
            connection.execute(
                "DELETE FROM session_relation
                  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                    AND kind = 'forkParent' AND related_id = ?4",
                params![
                    record.key.environment_key,
                    record.key.agent,
                    record.key.session_id,
                    parent
                ],
            )?;
        }
        insert_fork_parent_in(connection, &record.key, parent_key)?;
    }
    // Read the row back inside the same transaction: the values are exact
    // and the incarnation is the one the row holds, whichever branch ran.
    let (source_generation, incarnation) = connection.query_row(
        "SELECT source_generation, incarnation FROM session
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
        params![
            record.key.environment_key,
            record.key.agent,
            record.key.session_id
        ],
        |row| Ok((row.get::<_, i64>(0)?, Incarnation(row.get::<_, u64>(1)?))),
    )?;
    Ok(UpsertedSession {
        previous_generation,
        source_generation,
        activity_cursor_changed,
        same_v2_family,
        incarnation,
    })
}

pub(super) fn replace_relations_in(
    connection: &Connection,
    key: &SessionKey,
    kind: RelationKind,
    relations: &[RelationRecord],
) -> Result<()> {
    let database_binding =
        if key.environment_key == "native" && key.agent == "opencode" && !relations.is_empty() {
            let cursor: Option<String> = connection
                .query_row(
                    "SELECT activity_cursor FROM session
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND source_kind = 'providerDb'",
                    params![key.environment_key, key.agent, key.session_id],
                    |row| row.get(0),
                )
                .optional()?;
            cursor.and_then(|cursor| {
                selected_source::OpenCodeDatabaseBinding::from_activity_cursor(
                    &cursor,
                    key.provider_session_id(),
                )
            })
        } else {
            None
        };
    connection.execute(
        "DELETE FROM session_relation
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3 AND kind = ?4",
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            kind.as_str()
        ],
    )?;
    for relation in relations {
        let related_key = database_binding
            .as_ref()
            .filter(|_| !relation.related_id.contains(':'))
            .map(|binding| {
                selected_source::opencode_database_session_key_in(
                    connection,
                    binding,
                    &relation.related_id,
                )
            })
            .transpose()?;
        let related_id = related_key
            .as_ref()
            .map_or(relation.related_id.as_str(), |key| key.session_id.as_str());
        connection.execute(
            "INSERT INTO session_relation
                 (environment_key, agent, session_id, kind, related_id, label)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT DO UPDATE SET label = excluded.label",
            params![
                key.environment_key,
                key.agent,
                key.session_id,
                relation.kind.as_str(),
                related_id,
                relation.label,
            ],
        )?;
    }
    Ok(())
}

/// Only a successful full hash proves that a size failure has cleared.
pub(super) fn evidence_source_failure_in(
    connection: &Connection,
    key: &SessionKey,
    hashed: bool,
) -> Result<bool> {
    Ok(connection.query_row(
        "SELECT EXISTS (
             SELECT 1 FROM session_evidence
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                AND status = 'failed' AND (last_error = ?4 OR (?5 AND last_error = ?6))
         )",
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            crate::insights_worker::EVIDENCE_ERROR_SOURCE_MISSING,
            hashed,
            FINGERPRINT_SIZE_LIMIT_ERROR,
        ],
        |row| row.get(0),
    )?)
}

pub(super) fn enroll_evidence_after_source_update_in(
    connection: &Connection,
    key: &SessionKey,
    now: i64,
    source_confirmed: bool,
    same_v2_family: bool,
) -> Result<()> {
    use crate::insights_worker::{
        BACKOFF_BASE_SECS, EVIDENCE_ERROR_SOURCE_CHANGED, EVIDENCE_ERROR_SOURCE_MISSING,
    };
    connection.execute(
        "INSERT INTO session_evidence (environment_key, agent, session_id)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(environment_key, agent, session_id) DO UPDATE SET
             status = 'pending',
             last_error = CASE
                 WHEN status = 'processing' OR last_error = ?4 THEN ?4 ELSE NULL END,
             next_attempt_at_epoch = CASE
                 WHEN status = 'processing' THEN ?5
                 WHEN last_error = ?4 THEN next_attempt_at_epoch ELSE NULL END,
             retry_count = CASE WHEN last_error = ?4 THEN retry_count ELSE 0 END,
             claimed_at_epoch = NULL,
             lease_expires_at_epoch = NULL
         WHERE (?6 OR status <> 'failed' OR last_error IS NOT ?7)
           AND NOT (?8 AND status = 'processing' AND next_attempt_at_epoch IS NOT NULL
                    AND next_attempt_at_epoch > claimed_at_epoch)",
        params![
            key.environment_key,
            key.agent,
            key.session_id,
            EVIDENCE_ERROR_SOURCE_CHANGED,
            now.saturating_add(BACKOFF_BASE_SECS),
            source_confirmed,
            EVIDENCE_ERROR_SOURCE_MISSING,
            same_v2_family,
        ],
    )?;
    Ok(())
}

#[cfg(test)]
pub(super) fn mark_evidence_pending_in(connection: &Connection, key: &SessionKey) -> Result<()> {
    connection.execute(
        "INSERT INTO session_evidence (environment_key, agent, session_id)
         VALUES (?1, ?2, ?3)
         ON CONFLICT(environment_key, agent, session_id) DO UPDATE SET
             status = 'pending', last_error = NULL,
             next_attempt_at_epoch = NULL, retry_count = 0",
        params![key.environment_key, key.agent, key.session_id],
    )?;
    Ok(())
}

/// Delete one session and its owned rows. Returns the deleted row's
/// incarnation, or `None` when there was no row.
pub(super) fn delete_session_in(
    connection: &Connection,
    key: &SessionKey,
) -> Result<Option<Incarnation>> {
    let parameters = params![key.environment_key, key.agent, key.session_id];
    connection.execute(
        "DELETE FROM session_relation
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
        parameters,
    )?;
    connection.execute(
        "DELETE FROM session_analysis
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
        parameters,
    )?;
    // The v11 `ON DELETE CASCADE` also covers this row, but the cascade rides
    // on the per-connection `foreign_keys` pragma; deleting explicitly keeps
    // session deletion pragma-independent.
    connection.execute(
        "DELETE FROM session_evidence
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
        parameters,
    )?;
    // Same reasoning as `session_evidence` above: the v15 and v28 cascades
    // from `session` cover `turn`, `turn_content`, and `session_coverage`,
    // but this stays explicit and pragma-independent. `turn_content` has no
    // direct session key, so it is deleted through `turn`'s rowid.
    delete_turn_rows_in(connection, key)?;
    // Same reasoning again: the v30 cascade from `session` covers
    // `source_resume`, but this stays explicit and pragma-independent.
    connection.execute(
        "DELETE FROM source_resume
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
        parameters,
    )?;
    let removed = connection
        .query_row(
            "DELETE FROM session
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
          RETURNING incarnation",
            parameters,
            |row| row.get::<_, u64>(0),
        )
        .optional()?;
    if removed.is_some() {
        native_tool_results::delete_session_data_in(connection, key)?;
        Store::delete_burn_check_session_in(connection, key)?;
    }
    Ok(removed.map(Incarnation))
}

pub(crate) fn apply_session_retention_in(
    connection: &Connection,
    retention_days: i32,
    now_epoch: i64,
) -> Result<usize> {
    let cutoff = now_epoch.saturating_sub(i64::from(retention_days).saturating_mul(86_400));
    connection.execute(
        "DELETE FROM excluded_session_group WHERE last_activity_epoch < ?1",
        [cutoff],
    )?;
    let mut statement = connection.prepare(
        "SELECT environment_key, agent, session_id
           FROM session
          WHERE COALESCE(
                    updated_at_epoch,
                    CAST(strftime('%s', last_seen_at) AS INTEGER)
                ) < ?1",
    )?;
    let keys = statement
        .query_map([cutoff], |row| {
            Ok(SessionKey::new(
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(statement);

    let mut removed = 0;
    let mut removed_native = false;
    for key in keys {
        if delete_session_in(connection, &key)?.is_some() {
            removed += 1;
            removed_native |= key.environment_key == "native";
        }
    }
    if removed_native {
        reconcile_project_deferrals(connection)?;
    }
    Store::prune_burn_check_candidate_payloads_in(connection, cutoff)?;
    Ok(removed)
}

pub(super) fn turn_session_key(key: &SessionKey) -> TurnSessionKey<'_> {
    TurnSessionKey {
        environment_key: &key.environment_key,
        agent: &key.agent,
        session_id: &key.session_id,
    }
}

/// This session's current `published_fence`, or `None` when it has never
/// published. Shared by `Store::publish_projections` (deciding the fence
/// this pass's winning rows join) and `FencedTurnRowStore` (widening a
/// mid-pass read for a source that resumed — see [`FenceScope`]).
pub(super) fn read_published_fence(
    connection: &Connection,
    key: &SessionKey,
) -> rusqlite::Result<Option<i64>> {
    connection
        .query_row(
            "SELECT published_fence FROM session_evidence
              WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
            params![key.environment_key, key.agent, key.session_id],
            |row| row.get::<_, Option<i64>>(0),
        )
        .optional()
        .map(Option::flatten)
}

pub(super) fn delete_turn_rows_in(connection: &Connection, key: &SessionKey) -> Result<usize> {
    Ok(delete_turn_rows(connection, &turn_session_key(key))?)
}

/// Read the analysis in the same snapshot as its turn rows and roster.
pub(super) fn analysis_in(
    connection: &Connection,
    key: &SessionKey,
) -> Result<Option<AnalysisRecord>> {
    let mut statement = connection.prepare_cached(
        "SELECT model_breakdown_json, pricing_breakdown_json, inclusive_models_json,
                initial_context_json, source_summaries_json, provider_hints_json,
                source_fingerprint, pricing_generation, analyzed_generation,
                parser_revision, analyzer_revision, metrics_schema_revision
           FROM session_analysis
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3",
    )?;
    Ok(statement
        .query_row(
            params![key.environment_key, key.agent, key.session_id],
            |row| {
                Ok(AnalysisRecord {
                    key: key.clone(),
                    model_breakdown_json: row.get(0)?,
                    pricing_breakdown_json: row.get(1)?,
                    inclusive_models_json: row.get(2)?,
                    initial_context_json: row.get(3)?,
                    source_summaries_json: row.get(4)?,
                    provider_hints_json: row.get(5)?,
                    source_fingerprint: row.get(6)?,
                    pricing_generation: row.get(7)?,
                    analyzed_generation: row.get(8)?,
                    parser_revision: row.get(9)?,
                    analyzer_revision: row.get(10)?,
                    metrics_schema_revision: row.get(11)?,
                })
            },
        )
        .optional()?)
}

/// Keep a stable order so a replay can compare the roster with its last read.
pub(super) fn relations_in(
    connection: &Connection,
    key: &SessionKey,
) -> Result<Vec<RelationRecord>> {
    let mut statement = connection.prepare_cached(
        "SELECT kind, related_id, label FROM session_relation
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
          ORDER BY kind, related_id",
    )?;
    let mut rows = statement.query(params![key.environment_key, key.agent, key.session_id])?;
    let mut relations = Vec::new();
    while let Some(row) = rows.next()? {
        if let Some(kind) = RelationKind::parse(&row.get::<_, String>(0)?) {
            relations.push(RelationRecord {
                kind,
                related_id: row.get(1)?,
                label: row.get(2)?,
            });
        }
    }
    Ok(relations)
}

pub(super) fn evidence_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<EvidenceRow> {
    let status: EvidenceStatus = row
        .get::<_, String>(3)?
        .parse()
        .map_err(|_| rusqlite::Error::InvalidQuery)?;
    Ok(EvidenceRow {
        key: SessionKey::new(
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ),
        status,
        analyzed_generation: row.get(4)?,
        processed_fingerprint: row.get(5)?,
        parser_revision: row.get(6)?,
        analyzer_revision: row.get(7)?,
        evidence_schema_revision: row.get(8)?,
        evidence_json: row.get(9)?,
        retry_count: row.get(10)?,
        claim_fence: row.get(11)?,
        claimed_at_epoch: row.get(12)?,
        lease_expires_at_epoch: row.get(13)?,
        next_attempt_at_epoch: row.get(14)?,
        analyzed_at_epoch: row.get(15)?,
        last_error: row.get(16)?,
        published_fence: row.get(17)?,
    })
}

/// Every full-record session reader uses this column list and join. One copy
/// keeps schema changes aligned with [`session_from_row`].
pub(super) const SESSION_SELECT_SQL: &str =
    "SELECT environment_key, agent, session_id, source_kind, source_label, wsl_distro,
                    title, title_source, cwd, surface, updated_at_epoch,
                    activity_cursor, activity_source, subagent_count,
                    (SELECT related_id FROM session_relation r
                       WHERE r.environment_key = s.environment_key
                         AND r.agent = s.agent
                         AND r.session_id = s.session_id
                         AND r.kind = 'forkParent'
                       LIMIT 1),
                    s.source_fingerprint, s.recorded_cwd, s.project_root, s.incarnation
               FROM session s";

pub(super) fn session_from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<SessionRecord> {
    Ok(SessionRecord {
        key: SessionKey::new(
            row.get::<_, String>(0)?,
            row.get::<_, String>(1)?,
            row.get::<_, String>(2)?,
        ),
        source_kind: row.get(3)?,
        source_label: row.get(4)?,
        wsl_distro: row.get(5)?,
        title: row.get(6)?,
        title_source: row.get(7)?,
        cwd: row.get(8)?,
        surface: row.get(9)?,
        updated_at_epoch: row.get(10)?,
        activity_cursor: row.get(11)?,
        activity_source: row.get(12)?,
        subagent_count: row.get(13)?,
        fork_parent_session_id: row.get(14)?,
        source_fingerprint: row.get(15)?,
        recorded_cwd: row.get(16)?,
        project_root: row.get(17)?,
    })
}

/// Read the activity row and its persisted source incarnation in one snapshot.
pub(super) fn activity_session_from_row(
    row: &rusqlite::Row<'_>,
) -> rusqlite::Result<(SessionRecord, i64)> {
    Ok((session_from_row(row)?, row.get(18)?))
}

/// Writes and reads turn rows for one claimed evidence pass.
///
/// Mutations require the matching evidence claim to remain `processing`.
/// Completed, requeued, superseded, and deleted claims cannot write again.
///
/// Holds an owned [`Store`] handle (cheap: it shares the app's one
/// connection, see [`Store`]'s doc comment) plus the session key and claim
/// fence the durable worker already knows for this pass. `Store` cannot
/// implement [`TurnRowStore`] directly — reading and writing rows needs the
/// session key and fence, and `Store` itself does not carry either.
#[derive(Clone)]
pub struct FencedTurnRowStore {
    store: Store,
    key: SessionKey,
    claim_fence: i64,
    /// Source keys the worker has told this pass genuinely resumed (see
    /// [`TurnRowStore::note_resumed_source`]). A mid-pass fact query widens
    /// its fence scope to include these sources' already-published rows,
    /// since only their new rows have moved to `claim_fence` so far.
    resumed_sources: Arc<Mutex<Vec<String>>>,
}

impl FencedTurnRowStore {
    pub fn new(store: Store, key: SessionKey, claim_fence: i64) -> Self {
        Self {
            store,
            key,
            claim_fence,
            resumed_sources: Arc::new(Mutex::new(Vec::new())),
        }
    }

    fn require_active_claim(&self, connection: &Connection) -> Result<(), TurnRowError> {
        let active = connection.query_row(
            "SELECT EXISTS (
                 SELECT 1 FROM session_evidence AS evidence
                 JOIN current_session USING (environment_key, agent, session_id)
                  WHERE evidence.environment_key = ?1 AND evidence.agent = ?2
                    AND evidence.session_id = ?3 AND evidence.claim_fence = ?4
                    AND evidence.status = 'processing'
                    AND evidence.published_fence IS NOT ?4
             )",
            params![
                self.key.environment_key,
                self.key.agent,
                self.key.session_id,
                self.claim_fence,
            ],
            |row| row.get::<_, bool>(0),
        )?;
        if !active {
            return Err(TurnRowError("evidence claim is no longer active".into()));
        }
        Ok(())
    }

    /// The source keys the worker has told this pass genuinely resumed so
    /// far, cloned out of the mutex for a single query call.
    fn resumed_sources(&self) -> Vec<String> {
        self.resumed_sources
            .lock()
            .expect("resumed_sources mutex poisoned")
            .clone()
    }

    /// Builds the fence scope for a mid-pass fact query against `resumed`:
    /// the claim fence alone when nothing has resumed this pass, or a union
    /// with the session's published fence over the resumed source keys
    /// otherwise. `resumed` must be a slice this call's caller keeps alive
    /// for as long as the returned scope is in use.
    fn fact_query_scope<'a>(
        &self,
        connection: &Connection,
        resumed: &'a [String],
    ) -> Result<FenceScope<'a>, TurnRowError> {
        if resumed.is_empty() {
            return Ok(FenceScope::single(self.claim_fence));
        }
        let published_fence =
            read_published_fence(connection, &self.key)?.unwrap_or(self.claim_fence);
        Ok(FenceScope {
            claim_fence: self.claim_fence,
            published: Some(PublishedScope {
                fence: published_fence,
                source_keys: resumed,
            }),
        })
    }
}

impl TurnRowStore for FencedTurnRowStore {
    fn write_turn_rows(&self, rows: &[TurnRow]) -> Result<(), TurnRowError> {
        // One transaction per batch: one fsync for the batch instead of
        // one for each row, and the lock is held only for the batch.
        let started = std::time::Instant::now();
        let mut connection = self.store.lock();
        let acquired = std::time::Instant::now();
        let transaction = connection.transaction()?;
        self.require_active_claim(&transaction)?;
        insert_turn_rows(
            &transaction,
            &turn_session_key(&self.key),
            self.claim_fence,
            rows,
        )?;
        transaction.commit()?;
        drop(connection);
        ::tracing::debug!(
            event = "evidence_turn_write",
            rows = rows.len(),
            wait_us = acquired.duration_since(started).as_micros(),
            held_us = acquired.elapsed().as_micros()
        );
        Ok(())
    }

    fn query_turn_facts(&self) -> Result<TurnFacts, TurnRowError> {
        let connection = self.store.lock();
        let resumed = self.resumed_sources();
        let scope = self.fact_query_scope(&connection, &resumed)?;
        Ok(query_turn_facts(
            &connection,
            &turn_session_key(&self.key),
            &scope,
        )?)
    }

    fn query_model_breakdown(
        &self,
    ) -> Result<
        std::collections::BTreeMap<String, antiburn_local::pricing::ModelTokens>,
        TurnRowError,
    > {
        let connection = self.store.lock();
        let resumed = self.resumed_sources();
        let scope = self.fact_query_scope(&connection, &resumed)?;
        Ok(query_model_breakdown(
            &connection,
            &turn_session_key(&self.key),
            &scope,
        )?)
    }

    fn query_model_runs(&self) -> Result<Vec<ModelRun>, TurnRowError> {
        let connection = self.store.lock();
        let resumed = self.resumed_sources();
        let scope = self.fact_query_scope(&connection, &resumed)?;
        Ok(query_model_runs(
            &connection,
            &turn_session_key(&self.key),
            &scope,
        )?)
    }

    fn query_pricing_breakdown(
        &self,
    ) -> Result<
        std::collections::BTreeMap<String, antiburn_local::pricing::ModelTokens>,
        TurnRowError,
    > {
        let connection = self.store.lock();
        let resumed = self.resumed_sources();
        let scope = self.fact_query_scope(&connection, &resumed)?;
        Ok(query_pricing_breakdown(
            &connection,
            &turn_session_key(&self.key),
            &scope,
        )?)
    }

    fn write_coverage_record(&self, record: &SessionCoverageRecord) -> Result<(), TurnRowError> {
        let mut connection = self.store.lock();
        let transaction = connection.transaction()?;
        self.require_active_claim(&transaction)?;
        insert_coverage_record(
            &transaction,
            &turn_session_key(&self.key),
            self.claim_fence,
            record,
        )?;
        transaction.commit()?;
        Ok(())
    }

    // R3: the coverage record is rebuilt complete every pass, resumed or
    // full, so it never needs the published-fence widening — the claim
    // fence alone always has this pass's whole record.
    fn query_coverage_record(&self) -> Result<Option<SessionCoverageRecord>, TurnRowError> {
        let connection = self.store.lock();
        Ok(query_coverage_record(
            &connection,
            &turn_session_key(&self.key),
            &FenceScope::single(self.claim_fence),
        )?)
    }

    /// Not scoped to `self.claim_fence` — `source_resume` carries no fence
    /// column, unlike every other row this store reads or writes.
    fn read_resume(&self, source_key: &str) -> Result<Option<StoredResume>, TurnRowError> {
        let connection = self.store.lock();
        Ok(query_source_resume(
            &connection,
            &turn_session_key(&self.key),
            source_key,
        )?)
    }

    fn write_resume(&self, source_key: &str, resume: StoredResume) -> Result<(), TurnRowError> {
        let mut connection = self.store.lock();
        let transaction = connection.transaction()?;
        self.require_active_claim(&transaction)?;
        insert_source_resume(
            &transaction,
            &turn_session_key(&self.key),
            source_key,
            &resume,
        )?;
        transaction.commit()?;
        Ok(())
    }

    fn drop_resume(&self, source_key: &str) -> Result<(), TurnRowError> {
        let mut connection = self.store.lock();
        let transaction = connection.transaction()?;
        self.require_active_claim(&transaction)?;
        delete_source_resume(&transaction, &turn_session_key(&self.key), source_key)?;
        transaction.commit()?;
        Ok(())
    }

    fn delete_rows_for_source(&self, source_key: &str) -> Result<(), TurnRowError> {
        let mut connection = self.store.lock();
        let transaction = connection.transaction()?;
        self.require_active_claim(&transaction)?;
        delete_source_rows_at_fence(
            &transaction,
            &turn_session_key(&self.key),
            source_key,
            self.claim_fence,
        )?;
        transaction.commit()?;
        Ok(())
    }

    fn note_resumed_source(&self, source_key: &str) {
        self.resumed_sources
            .lock()
            .expect("resumed_sources mutex poisoned")
            .push(source_key.to_string());
    }
}
