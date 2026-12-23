//! The app database's schema and its migration ladder.
//!
//! Migrations are embedded, ordered, and applied inside one transaction each.
//! The applied version is the SQLite `user_version` pragma — the database is
//! app-private and single-writer, so a pragma is the whole mechanism a
//! migration table would otherwise provide.
//!
//! Adding a migration means appending one entry to [`MIGRATIONS`]. Never edit
//! an entry that has shipped: an installed database has already run it.

mod compatibility;
#[cfg(test)]
mod usage_observation_tests;
pub(super) use compatibility::{prepare_source_metadata, repair_branch_version};

/// V26 stores the time of the provider account rollout with this key.
pub(super) const PROVIDER_ACCOUNT_ROLLOUT_KEY: &str = "internal:providerAccountRolloutV1";

/// Every migration, in order. The index of an entry plus one is the
/// `user_version` it leaves behind.
pub const MIGRATIONS: &[&str] = &[
    V1,
    V2,
    V3,
    V4,
    V5,
    V6,
    V7,
    V8,
    V9,
    V10,
    V11,
    V12,
    V13,
    V14,
    V15,
    V16,
    V17,
    V18,
    V19,
    V20,
    V21,
    V22,
    V23,
    V24,
    V25,
    V26,
    V27,
    V28,
    V29,
    V30,
    V31,
    V32,
    V33,
    V34,
    V35,
    V36,
    V37,
    V38,
    V39,
    V40,
    V41,
    V42,
    V43,
    V44,
    V45,
    V46,
    V47,
    V48,
    V49,
    V50,
    V51,
    V52,
    V53,
    V54,
    V55,
    V56,
    V57,
    V58,
    V59,
    V60,
    V61,
    V62,
    V63,
    V64,
    antiburn_local::analysis::TURN_SCHEMA_V11_SQL,
    V66,
    V67,
    V68,
    V69,
    V70,
    V71,
    V72,
    V73,
    V74,
    V75,
    V76,
    V77,
    V78,
    V79,
    V80,
    V81,
    V82,
    V83,
    antiburn_local::analysis::TURN_SCHEMA_V12_SQL,
    V85,
    V86,
    V87,
    V88,
    V89,
    V90,
    V91,
    V92,
    V93,
    V94,
    V95,
    V96,
    V97,
    V98,
    V99,
    V100,
    V101,
    V102,
    V103,
    V104,
    V105,
    V106,
    include_str!("selected_source_alias.sql"),
    "ALTER TABLE analytics_identity ADD COLUMN user_id TEXT;",
    // Earlier Pi readers could lose the active branch at an accounting entry.
    // Reconcile only these projections. Keep the live delivery cursors intact.
    "UPDATE session_evidence SET parser_revision = NULL
       WHERE agent IN ('pi', 'omp') AND status IN ('ready', 'failed', 'unsupported')
         AND parser_revision = 68;",
    // Read the header once more for unnamed Claude transcripts. Older scans
    // discarded command names. Keep retry markers and live delivery cursors.
    "UPDATE session SET activity_cursor = ''
       WHERE agent = 'claude-code' AND source_kind = 'file'
         AND title IS NULL AND activity_cursor LIKE '[%';",
];

/// Older rows without a checkout need one scan with the current grouping rules.
const V106: &str = r#"
INSERT OR IGNORE INTO pending_pi_checkout
SELECT s.environment_key, s.agent, s.session_id
  FROM session AS s
 WHERE s.environment_key = 'native' AND s.agent = 'pi' AND s.source_kind = 'file'
   AND s.project_root IS NULL AND s.recorded_cwd <> ''
   AND NOT EXISTS (
       SELECT 1 FROM session_checkout_observation AS o
        WHERE o.environment_key = s.environment_key AND o.agent = s.agent
          AND o.session_id = s.session_id
   );
"#;

/// Keep a deferred Pi checkout check pending across a permission grant or restart.
const V105: &str = r#"
CREATE TABLE pending_pi_checkout (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
        REFERENCES session(environment_key, agent, session_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;

WITH deferrals AS (
    SELECT CASE WHEN d.type = 'object' THEN d.value ELSE '{}' END AS entry
      FROM setting
      CROSS JOIN json_each(
          CASE WHEN json_valid(setting.value) THEN setting.value ELSE '{}' END, '$.sessions'
      ) AS d
     WHERE setting.key = 'internal:projectDeferralsV1'
)
INSERT OR IGNORE INTO pending_pi_checkout
SELECT s.environment_key, s.agent, s.session_id
  FROM deferrals
  JOIN session AS s
    ON s.environment_key = json_extract(deferrals.entry, '$.key.environment_key')
   AND s.agent = json_extract(deferrals.entry, '$.key.agent')
   AND s.session_id = json_extract(deferrals.entry, '$.key.session_id')
   AND s.incarnation = json_extract(deferrals.entry, '$.incarnation')
 WHERE s.environment_key = 'native' AND s.agent = 'pi' AND s.source_kind = 'file'
   AND s.project_root IS NULL AND s.recorded_cwd <> ''
   AND NOT EXISTS (
       SELECT 1 FROM session_checkout_observation AS o
        WHERE o.environment_key = s.environment_key AND o.agent = s.agent
          AND o.session_id = s.session_id
   );

CREATE TRIGGER pending_pi_checkout_source_changed
AFTER UPDATE OF source_kind, source_label, recorded_cwd ON session
WHEN OLD.source_kind IS NOT NEW.source_kind OR OLD.source_label IS NOT NEW.source_label
  OR OLD.recorded_cwd IS NOT NEW.recorded_cwd
BEGIN
    DELETE FROM pending_pi_checkout
        WHERE environment_key = OLD.environment_key AND agent = OLD.agent
          AND session_id = OLD.session_id;
END;
"#;

/// Keep the first observed local checkout with the exact indexed session.
const V104: &str = r#"
CREATE TABLE session_checkout_observation (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    checkout_root TEXT NOT NULL,
    checkout_identity TEXT NOT NULL,
    main_root TEXT,
    fetch_origin TEXT,
    observed_at_epoch INTEGER NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
        REFERENCES session(environment_key, agent, session_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE TRIGGER session_checkout_source_changed AFTER UPDATE OF source_kind, source_label ON session
WHEN OLD.source_kind IS NOT NEW.source_kind OR OLD.source_label IS NOT NEW.source_label
BEGIN
    DELETE FROM session_checkout_observation
        WHERE environment_key = OLD.environment_key AND agent = OLD.agent
          AND session_id = OLD.session_id;
END;
"#;

/// Rebuild file count evidence with the owned-turn and activity date rules.
const V103: &str = r#"
DELETE FROM folder_session_evidence WHERE source_version LIKE 'file-history-v1:%';
"#;

/// Store local folder evidence with the session that owns it.
const V102: &str = r#"
CREATE TABLE folder_session_evidence (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    source_version TEXT NOT NULL,
    activity_epoch INTEGER,
    directories TEXT NOT NULL,
    complete INTEGER NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
        REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT, WITHOUT ROWID;
CREATE INDEX folder_session_evidence_activity ON folder_session_evidence(activity_epoch)
    WHERE environment_key = 'native' AND activity_epoch IS NOT NULL;

CREATE TABLE folder_session_revision (value INTEGER NOT NULL) STRICT;
INSERT INTO folder_session_revision VALUES (0);
CREATE TRIGGER folder_session_insert AFTER INSERT ON folder_session_evidence
BEGIN UPDATE folder_session_revision SET value = value + 1; END;
CREATE TRIGGER folder_session_update AFTER UPDATE ON folder_session_evidence
BEGIN UPDATE folder_session_revision SET value = value + 1; END;
CREATE TRIGGER folder_session_delete AFTER DELETE ON folder_session_evidence
BEGIN UPDATE folder_session_revision SET value = value + 1; END;
CREATE TRIGGER folder_session_source_changed AFTER UPDATE OF source_kind, source_label ON session
WHEN OLD.source_kind IS NOT NEW.source_kind OR OLD.source_label IS NOT NEW.source_label
BEGIN
    DELETE FROM folder_session_evidence
        WHERE environment_key = OLD.environment_key AND agent = OLD.agent
          AND session_id = OLD.session_id;
END;
"#;

/// Keep the source binding when an excluded session loses its index row.
const V101: &str = r#"
CREATE TABLE excluded_session_group (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    source_kind TEXT NOT NULL,
    source_label TEXT NOT NULL,
    cwd TEXT,
    project_root TEXT NOT NULL,
    last_activity_epoch INTEGER NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id)
) STRICT, WITHOUT ROWID;
"#;

/// Keep local repository grouping separate from the working directory.
const V100: &str = r#"
ALTER TABLE session ADD COLUMN project_root TEXT;
UPDATE session SET cwd = recorded_cwd
 WHERE recorded_cwd <> '' AND cwd IS NOT recorded_cwd;
DELETE FROM setting WHERE key = 'includeNonRepoFolders';
"#;

/// Keep existing desktop IDs only where the recorded cursor proves the store.
const V99: &str = r#"
CREATE TABLE opencode_legacy_database_key (
    native_id TEXT PRIMARY KEY,
    database_path TEXT NOT NULL,
    file_identity TEXT NOT NULL
) STRICT;

CREATE INDEX opencode_v2_selection_native_id
    ON opencode_v2_selection (substr(session_id, 78))
    WHERE environment_key = 'native' AND agent = 'opencode'
      AND substr(session_id, 1, 12) = 'opencode-db:';

WITH legacy AS (
    SELECT session_id, CASE WHEN json_valid(substr(activity_cursor, 23))
        THEN substr(activity_cursor, 23) END AS binding
    FROM session
    WHERE environment_key = 'native' AND agent = 'opencode' AND wsl_distro IS NULL
      AND source_kind = 'providerDb'
      AND source_label IN ('opencode:' || session_id, 'opencode:' || session_id || ':open_code_v2_sqlite')
      AND substr(activity_cursor, 1, 22) = 'opencode-admission-v2:'
)
INSERT INTO opencode_legacy_database_key
SELECT session_id, json_extract(binding, '$[0]'), json_extract(binding, '$[2]')
FROM legacy
WHERE json_type(binding) = 'array' AND json_array_length(binding) = 4
  AND json_type(binding, '$[0]') = 'text'
  AND json_extract(binding, '$[1]') = session_id
  AND json_type(binding, '$[2]') = 'text'
  AND length(json_extract(binding, '$[2]')) BETWEEN 1 AND 512
  AND json_type(binding, '$[3]') = 'text' AND length(json_extract(binding, '$[3]')) > 0;
"#;

/// Preserve the legacy provider usage policy before fixing session retention.
const V98: &str = r#"
INSERT OR IGNORE INTO setting (key, value)
SELECT 'internal:providerUsageRetentionDays', value
FROM setting WHERE key = 'sessionDataRetentionDays';

UPDATE setting SET value = '30' WHERE key = 'sessionDataRetentionDays';
"#;

const V97: &str = r#"
ALTER TABLE scan_root ADD COLUMN enabled INTEGER NOT NULL DEFAULT 1 CHECK (enabled IN (0, 1));
CREATE TABLE excluded_session_folder (path TEXT PRIMARY KEY) STRICT;
"#;

/// Keep explicit CWD evidence separate from the local project display path.
const V96: &str = r#"
ALTER TABLE session ADD COLUMN recorded_cwd TEXT;
CREATE INDEX session_recorded_cwd ON session(environment_key, recorded_cwd)
    WHERE recorded_cwd IS NOT NULL AND recorded_cwd <> '';
"#;

/// Find the agents with recent sessions using one index range per agent.
const V95: &str = r#"
CREATE INDEX session_agent_activity ON session(agent, COALESCE(updated_at_epoch, 0) DESC);
"#;

// Start collection by default. Keep explicit master and provider opt-outs.
const V94: &str = r#"
UPDATE setting SET value = 'true' WHERE key = 'internal:liveUsageStarted';
"#;

// Preserve legacy preference fallbacks before removing the retired setup flag.
const V93: &str = r#"
INSERT OR IGNORE INTO setting (key, value)
SELECT 'internal:liveUsageStarted', CASE WHEN value = 'true' THEN 'true' ELSE 'false' END
FROM setting WHERE key = 'onboardingCompleted';
INSERT OR IGNORE INTO setting (key, value)
SELECT 'analyticsEnabled', 'false'
FROM setting WHERE key = 'onboardingCompleted' AND value = 'true';
DELETE FROM setting WHERE key = 'onboardingCompleted';
"#;

const V92: &str = r#"
CREATE INDEX native_evidence_publication_correction ON native_tool_result_publication
    (environment_key, agent, session_id, source_format, native_identity, event_kind,
     publication_sequence, session_incarnation, project_cwd)
    WHERE outcome IN ('update', 'removal');
CREATE INDEX burn_check_observation_native_identity ON burn_check_observation
    (session_key_json, source_format, native_identity, event_kind);
CREATE INDEX burn_check_candidate_dependency_native_identity ON burn_check_candidate_dependency
    (session_key_json, source_format,
     CASE WHEN json_valid(dependency_binding_json)
         THEN json_extract(dependency_binding_json, '$.NativeCurrent.identity') END,
     event_kind)
    WHERE CASE WHEN json_valid(dependency_binding_json)
        THEN json_type(dependency_binding_json, '$.NativeCurrent') = 'object' ELSE 0 END;
"#;

const V91: &str = r#"
ALTER TABLE burn_check_decision_usage ADD COLUMN served_model TEXT
    CHECK (served_model IS NULL OR (usage_known = 1
        AND length(served_model) BETWEEN 1 AND 128
        AND instr(served_model, char(0)) = 0
        AND served_model NOT GLOB '*[^A-Za-z0-9._:/-]*'));
"#;

const V90: &str = concat!(
    r#"
ALTER TABLE native_tool_result_publication ADD COLUMN session_selection_json TEXT
    CHECK (session_selection_json IS NULL OR json_valid(session_selection_json));
"#,
    include_str!("schema/compatibility/legacy_soft_gaps.sql")
);

const V89: &str = include_str!("native_tool_results/evidence_schema.sql");

const V88: &str = r#"
ALTER TABLE burn_check_candidate ADD COLUMN started_cooldown_until_epoch INTEGER;
CREATE TABLE burn_check_evaluation_attempt_v85 (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    candidate_id TEXT NOT NULL REFERENCES burn_check_candidate(candidate_id),
    decision_name TEXT,
    attempt_number INTEGER NOT NULL CHECK (attempt_number BETWEEN 1 AND 2),
    state TEXT NOT NULL CHECK (state IN ('prepared', 'dispatch_intent', 'settled')),
    outcome TEXT,
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    updated_at_epoch INTEGER NOT NULL,
    UNIQUE (candidate_id, decision_name, attempt_number),
    CHECK ((state = 'settled' AND outcome IS NOT NULL)
        OR (state <> 'settled' AND outcome IS NULL))
) STRICT;
INSERT INTO burn_check_evaluation_attempt_v85
    (attempt_id, candidate_id, decision_name, attempt_number, state, outcome,
     response_json, updated_at_epoch)
SELECT attempt_id, candidate_id, NULL, attempt_number, state, outcome,
    response_json, updated_at_epoch FROM burn_check_evaluation_attempt;
DROP TABLE burn_check_evaluation_attempt;
ALTER TABLE burn_check_evaluation_attempt_v85 RENAME TO burn_check_evaluation_attempt;

UPDATE burn_check_evaluation_attempt SET state = 'settled', outcome = 'unknown'
WHERE state = 'dispatch_intent';
INSERT INTO burn_check_assessment_history
SELECT 'assessment:' || candidate_id, candidate_id, check_id, activation_scope_key,
    generation, branch_key, trigger_position, 'not_assessed', answer_json,
    '{"detail":"The saved assessment uses an incompatible decision format."}',
    0, updated_at_epoch
FROM burn_check_candidate
WHERE state IN ('pending', 'claimed', 'dispatching', 'answered')
ON CONFLICT(candidate_id) DO NOTHING;
UPDATE burn_check_candidate SET state = 'not_assessed', claim_owner = NULL,
    claim_fence = claim_fence + 1,
    diagnostic_json = '{"code":"invalid_decision","detail":"The saved assessment uses an incompatible decision format."}'
WHERE state IN ('pending', 'claimed', 'dispatching', 'answered');
"#;

const V87: &str = r#"
DELETE FROM remediation_contribution
WHERE detector_id IN ('ignored_instructions', 'skill_opportunities', 'over_exploring', 'scope_creep')
   OR remediation_id IN (
       SELECT remediation_id FROM remediation
       WHERE json_extract(definition_json, '$.detector') IN
           ('ignored_instructions', 'skill_opportunities', 'over_exploring', 'scope_creep'));
DELETE FROM remediation
WHERE json_extract(definition_json, '$.detector') IN
    ('ignored_instructions', 'skill_opportunities', 'over_exploring', 'scope_creep');
DELETE FROM setting WHERE key IN (
    'internal:burnChecksEnabledAtEpochV1',
    'internal:burnCheckEnabledAtEpochV1:ignored_instructions',
    'internal:burnCheckEnabledAtEpochV1:skill_opportunities',
    'internal:burnCheckEnabledAtEpochV1:over_exploring',
    'internal:burnCheckEnabledAtEpochV1:scope_creep',
    'internal:jevBurnCheckHistoryDaysV1',
    'internal:jevBurnCheckHistoryBatchEpochV1',
    'internal:burnCheckSchedulerV1',
    'internal:burnCheckResponseCacheV1');
DROP TABLE burn_check_assessment;
DROP TABLE burn_check_dispatch_attempt;
DROP TABLE burn_check_sampled_pair;
DROP TABLE burn_check_sample_origin;
DROP TABLE burn_check_instruction_epoch;
DROP TABLE burn_check_work_answer;
DROP TABLE burn_check_response_cache;
DROP TABLE burn_check_request_outcome;
DROP TABLE burn_check_usage_reservation;
"#;

const V85: &str = r#"
CREATE INDEX session_relation_related
    ON session_relation(environment_key, agent, related_id, kind);
ALTER TABLE session ADD COLUMN source_format TEXT
    CHECK (source_format IS NULL OR (json_valid(source_format) AND json_type(source_format) = 'text'));
UPDATE session SET source_format = CASE
    WHEN source_kind = 'providerDb' AND source_label = 'opencode:' || session_id
        THEN '"open_code_sqlite_v2"'
    WHEN source_kind = 'providerDb'
        AND source_label = 'opencode:' || session_id || ':open_code_v2_sqlite'
        THEN '"open_code_v2_sqlite"'
    WHEN source_kind = 'inline' AND source_label = 'opencode:' || session_id
        THEN '"open_code_jsonl"'
    END
WHERE environment_key = 'native' AND agent = 'opencode';

ALTER TABLE native_tool_result_publication ADD COLUMN gap_kind TEXT NOT NULL
    DEFAULT 'invalidated' CHECK (gap_kind IN ('invalidated', 'partial', 'segment_reset'));
DROP TRIGGER native_tool_result_publication_no_update;
UPDATE native_tool_result_publication SET gap_kind = CASE
    WHEN gap_reason = 'v2-history-incomplete' THEN 'partial'
    ELSE 'segment_reset' END
WHERE outcome = 'coverage_gap' AND source_format = '"open_code_v2_sqlite"';
CREATE TRIGGER native_tool_result_publication_no_update
BEFORE UPDATE ON native_tool_result_publication
BEGIN
    SELECT RAISE(ABORT, 'native tool-result publications are append-only');
END;
"#;

const V83: &str = r#"
ALTER TABLE opencode_v2_capture ADD COLUMN admitted_source_json TEXT
    CHECK (admitted_source_json IS NULL OR json_valid(admitted_source_json));
ALTER TABLE opencode_v2_capture ADD COLUMN retirement_reason TEXT
    CHECK (retirement_reason IS NULL OR retirement_reason IN
        ('session-moved', 'session-deleted', 'source-scope-changed'));
"#;

const V82: &str = r#"
-- Selection history survives session deletion so retained V1 copies stay hidden.
CREATE TABLE opencode_v2_selection (
    environment_key TEXT NOT NULL CHECK (environment_key = 'native'),
    agent TEXT NOT NULL CHECK (agent = 'opencode'),
    session_id TEXT NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id)
) STRICT;
INSERT INTO opencode_v2_selection (environment_key, agent, session_id)
SELECT environment_key, agent, session_id FROM session
WHERE environment_key = 'native' AND agent = 'opencode' AND source_kind = 'providerDb'
  AND source_label = 'opencode:' || session_id || ':open_code_v2_sqlite';
CREATE TABLE opencode_v2_capture (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL CHECK (agent = 'opencode'),
    session_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    source_generation INTEGER NOT NULL,
    source_label TEXT NOT NULL,
    cwd TEXT NOT NULL,
    capture_epoch TEXT NOT NULL,
    claim_fence INTEGER NOT NULL CHECK (claim_fence > 0),
    baseline_sequence INTEGER,
    last_sequence INTEGER,
    history_gap INTEGER NOT NULL CHECK (history_gap IN (0, 1)),
    lease_expires_at_epoch INTEGER,
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
        REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE,
    CHECK (baseline_sequence IS NULL OR baseline_sequence >= 0),
    CHECK (last_sequence IS NULL OR last_sequence >= 0)
) STRICT;
CREATE INDEX opencode_v2_capture_lease
    ON opencode_v2_capture (lease_expires_at_epoch);
CREATE TABLE opencode_v2_source_status (
    environment_key TEXT NOT NULL CHECK (environment_key = 'native'),
    agent TEXT NOT NULL CHECK (agent = 'opencode'),
    session_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    source_generation INTEGER NOT NULL,
    source_label TEXT NOT NULL,
    cwd TEXT NOT NULL,
    code TEXT NOT NULL CHECK (code IN ('service-unavailable', 'authentication-rejected',
        'source-mismatch', 'version-unsupported', 'capture-gap', 'source-limit', 'live')),
    observed_at_epoch INTEGER NOT NULL CHECK (observed_at_epoch >= 0),
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
        REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
"#;

/// v81 seeks published turns before reading their history payloads.
const V81: &str = r#"
CREATE INDEX IF NOT EXISTS turn_quota_published
    ON turn(environment_key, agent, session_id, claim_fence, ts_ms)
    WHERE ts_ms IS NOT NULL;
"#;

pub(super) const FINGERPRINT_WORK: &str = include_str!("source_fingerprint_work.sql");

const V80: &str = concat!(
    r#"
ALTER TABLE session ADD COLUMN admission_revision TEXT;
ALTER TABLE session ADD COLUMN strict_fingerprint_pending INTEGER NOT NULL DEFAULT 0
    CHECK (strict_fingerprint_pending IN (0, 1));
"#,
    include_str!("source_fingerprint_work.sql")
);

const V86: &str = r#"
CREATE TABLE IF NOT EXISTS burn_check_runtime_definition (
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    generation INTEGER CHECK (generation IS NULL OR generation > 0),
    definition_revision TEXT NOT NULL,
    name TEXT NOT NULL,
    availability TEXT NOT NULL CHECK (availability IN ('available', 'paused', 'invalid', 'unsupported')),
    PRIMARY KEY (check_id, activation_scope_key)
) STRICT;
CREATE TABLE IF NOT EXISTS burn_check_runtime_definition_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    protocol_version INTEGER NOT NULL CHECK (protocol_version = 1),
    initialized INTEGER NOT NULL CHECK (initialized IN (0, 1))
) STRICT;
INSERT OR IGNORE INTO burn_check_runtime_definition_state VALUES (1, 1, 0);
CREATE INDEX IF NOT EXISTS turn_quota_published
    ON turn(environment_key, agent, session_id, claim_fence, ts_ms)
    WHERE ts_ms IS NOT NULL;
"#;

const V79: &str = r#"
CREATE TABLE work_queue_schedule (
    domain TEXT PRIMARY KEY CHECK (domain IN ('evidence', 'native_delivery')),
    next_ticket INTEGER NOT NULL CHECK (next_ticket > 0),
    successful_turns INTEGER NOT NULL DEFAULT 0 CHECK (successful_turns >= 0)
) STRICT;
INSERT INTO work_queue_schedule (domain, next_ticket, successful_turns)
VALUES ('evidence', 1, 0), ('native_delivery', 1, 0);

ALTER TABLE session_evidence ADD COLUMN service_ticket INTEGER;
ALTER TABLE native_file_delivery ADD COLUMN service_ticket INTEGER;
ALTER TABLE opencode_journal_delivery ADD COLUMN service_ticket INTEGER;

WITH ordered AS (
    SELECT e.rowid, ROW_NUMBER() OVER (ORDER BY s.first_seen_at, s.environment_key,
        s.agent, s.session_id) AS ticket
      FROM session_evidence e JOIN session s USING (environment_key, agent, session_id)
     WHERE e.status IN ('pending', 'processing')
)
UPDATE session_evidence
   SET service_ticket = (SELECT ticket FROM ordered WHERE ordered.rowid = session_evidence.rowid)
 WHERE rowid IN (SELECT rowid FROM ordered);
UPDATE work_queue_schedule
   SET next_ticket = COALESCE((SELECT MAX(service_ticket) + 1 FROM session_evidence), 1)
 WHERE domain = 'evidence';

WITH ordered AS (
    SELECT d.rowid, ROW_NUMBER() OVER (ORDER BY s.first_seen_at, s.environment_key,
        s.agent, s.session_id) AS ticket
      FROM native_file_delivery d JOIN session s USING (environment_key, agent, session_id)
     WHERE d.pending = 1 OR d.claim_fence IS NOT NULL
)
UPDATE native_file_delivery
   SET service_ticket = (SELECT ticket FROM ordered WHERE ordered.rowid = native_file_delivery.rowid)
 WHERE rowid IN (SELECT rowid FROM ordered);
WITH ordered AS (
    SELECT d.rowid, COALESCE((SELECT MAX(service_ticket) FROM native_file_delivery), 0)
        + ROW_NUMBER() OVER (ORDER BY s.first_seen_at, s.environment_key,
                             s.agent, s.session_id) AS ticket
      FROM opencode_journal_delivery d JOIN session s USING (environment_key, agent, session_id)
     WHERE d.pending = 1 OR d.lease_expires_at_epoch IS NOT NULL
)
UPDATE opencode_journal_delivery
   SET service_ticket = (SELECT ticket FROM ordered WHERE ordered.rowid = opencode_journal_delivery.rowid)
 WHERE rowid IN (SELECT rowid FROM ordered);
UPDATE work_queue_schedule
   SET next_ticket = MAX(
       COALESCE((SELECT MAX(service_ticket) + 1 FROM native_file_delivery), 1),
       COALESCE((SELECT MAX(service_ticket) + 1 FROM opencode_journal_delivery), 1))
 WHERE domain = 'native_delivery';

CREATE TRIGGER session_evidence_clear_service_ticket
AFTER UPDATE OF status ON session_evidence
WHEN NEW.status IN ('ready', 'unsupported', 'failed')
BEGIN
    UPDATE session_evidence SET service_ticket = NULL
     WHERE environment_key = NEW.environment_key AND agent = NEW.agent
       AND session_id = NEW.session_id;
END;
"#;

const V78: &str = include_str!("native_tool_results/file_delivery_schema.sql");

const V77: &str = r#"
ALTER TABLE burn_check_candidate ADD COLUMN preparation_json TEXT
    CHECK (preparation_json IS NULL OR json_valid(preparation_json));
ALTER TABLE burn_check_candidate ADD COLUMN diagnostic_json TEXT
    CHECK (diagnostic_json IS NULL OR json_valid(diagnostic_json));
"#;

/// v76 stores committed native tool-result publications and durable Burn Check
/// runtime state. The global autoincrement key orders delivery; native
/// identity, position, and revision remain payload facts rather than cursors.
const V76: &str = r#"
CREATE TABLE native_tool_result_publication (
    publication_sequence INTEGER PRIMARY KEY AUTOINCREMENT,
    outcome TEXT NOT NULL CHECK (
        outcome IN ('update', 'removal', 'coverage_gap', 'coverage_complete')),
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    source_format TEXT,
    native_identity TEXT,
    native_position_json TEXT CHECK (
        native_position_json IS NULL OR json_valid(native_position_json)),
    native_revision INTEGER,
    payload_json TEXT CHECK (payload_json IS NULL OR json_valid(payload_json)),
    complete INTEGER NOT NULL CHECK (complete IN (0, 1)),
    source_generation INTEGER NOT NULL,
    claim_fence INTEGER NOT NULL,
    live_eligible INTEGER CHECK (live_eligible IS NULL OR live_eligible IN (0, 1)),
    project_cwd TEXT,
    session_incarnation INTEGER,
    gap_reason TEXT,
    CHECK (
        (outcome IN ('coverage_gap', 'coverage_complete') AND source_format IS NOT NULL
            AND native_identity IS NULL AND native_position_json IS NULL
            AND native_revision IS NULL AND payload_json IS NULL
            AND complete = (outcome = 'coverage_complete'))
        OR (outcome IN ('update', 'removal') AND source_format IS NOT NULL
            AND native_identity IS NOT NULL AND native_position_json IS NOT NULL
            AND native_revision IS NOT NULL AND payload_json IS NOT NULL)
    )
) STRICT;
CREATE INDEX native_tool_result_publication_session
    ON native_tool_result_publication (
        environment_key, agent, session_id, publication_sequence);
CREATE TRIGGER native_tool_result_publication_no_update
BEFORE UPDATE ON native_tool_result_publication
BEGIN
    SELECT RAISE(ABORT, 'native tool-result publications are append-only');
END;
CREATE TRIGGER native_tool_result_publication_no_delete
BEFORE DELETE ON native_tool_result_publication
WHEN EXISTS (
    SELECT 1 FROM session
     WHERE environment_key = OLD.environment_key
       AND agent = OLD.agent
       AND session_id = OLD.session_id
)
BEGIN
    SELECT RAISE(ABORT, 'native tool-result publications are append-only');
END;

CREATE TABLE native_tool_result_current (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    source_format TEXT NOT NULL,
    native_identity TEXT NOT NULL,
    native_position_json TEXT NOT NULL CHECK (json_valid(native_position_json)),
    native_revision INTEGER NOT NULL,
    payload_json TEXT NOT NULL CHECK (json_valid(payload_json)),
    complete INTEGER NOT NULL CHECK (complete IN (0, 1)),
    is_removed INTEGER NOT NULL CHECK (is_removed IN (0, 1)),
    publication_sequence INTEGER NOT NULL REFERENCES
        native_tool_result_publication(publication_sequence),
    source_generation INTEGER NOT NULL,
    claim_fence INTEGER NOT NULL,
    PRIMARY KEY (
        environment_key, agent, session_id, source_format, native_identity)
) STRICT;
CREATE INDEX native_tool_result_current_session
    ON native_tool_result_current (environment_key, agent, session_id, is_removed);

CREATE TABLE opencode_journal_delivery (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL CHECK (agent = 'opencode'),
    session_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    source_label TEXT NOT NULL,
    cwd TEXT,
    parser_revision INTEGER NOT NULL,
    cursor_json TEXT CHECK (cursor_json IS NULL OR json_valid(cursor_json)),
    main_session INTEGER NOT NULL CHECK (main_session IN (0, 1)),
    baseline_sequence INTEGER,
    observed_generation INTEGER NOT NULL DEFAULT -1,
    pending INTEGER NOT NULL DEFAULT 1 CHECK (pending IN (0, 1)),
    blocked INTEGER NOT NULL DEFAULT 0 CHECK (blocked IN (0, 1)),
    history_gap INTEGER NOT NULL DEFAULT 0 CHECK (history_gap IN (0, 1)),
    claim_fence INTEGER,
    lease_expires_at_epoch INTEGER,
    last_attempt_at_epoch INTEGER,
    next_attempt_at_epoch INTEGER,
    retry_count INTEGER NOT NULL DEFAULT 0,
    last_error TEXT,
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
        REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX opencode_journal_delivery_due
    ON opencode_journal_delivery (pending, next_attempt_at_epoch, lease_expires_at_epoch);

CREATE TABLE burn_check_activation (
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    definition_revision TEXT NOT NULL,
    enabled INTEGER NOT NULL CHECK (enabled IN (0, 1)),
    generation INTEGER NOT NULL CHECK (generation > 0),
    bootstrap_sequence INTEGER NOT NULL CHECK (bootstrap_sequence >= 0),
    applied_sequence INTEGER NOT NULL CHECK (
        applied_sequence >= bootstrap_sequence),
    updated_at_epoch INTEGER NOT NULL,
    checkpoint_json TEXT CHECK (checkpoint_json IS NULL OR json_valid(checkpoint_json)),
    lifecycle_json TEXT CHECK (lifecycle_json IS NULL OR json_valid(lifecycle_json)),
    PRIMARY KEY (check_id, activation_scope_key)
) STRICT;

CREATE TABLE burn_check_observation (
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    observation_id TEXT NOT NULL,
    session_key_json TEXT NOT NULL CHECK (json_valid(session_key_json)),
    publication_sequence INTEGER NOT NULL CHECK (publication_sequence > 0),
    source_format TEXT NOT NULL,
    native_identity TEXT NOT NULL,
    native_revision INTEGER NOT NULL,
    evidence_version TEXT NOT NULL,
    removed INTEGER NOT NULL CHECK (removed IN (0, 1)),
    payload_json TEXT NOT NULL CHECK (json_valid(payload_json)),
    PRIMARY KEY (check_id, activation_scope_key, observation_id)
) STRICT;
CREATE INDEX burn_check_observation_publication
    ON burn_check_observation (check_id, activation_scope_key, publication_sequence);

CREATE TABLE burn_check_candidate (
    candidate_id TEXT PRIMARY KEY NOT NULL,
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    branch_key TEXT NOT NULL,
    session_key_json TEXT NOT NULL CHECK (json_valid(session_key_json)),
    trigger_position INTEGER NOT NULL CHECK (trigger_position >= 0),
    selected_publication_head INTEGER NOT NULL CHECK (selected_publication_head >= 0),
    dependencies_json TEXT NOT NULL CHECK (json_valid(dependencies_json)),
    frozen_input_json TEXT NOT NULL CHECK (json_valid(frozen_input_json)),
    answer_json TEXT CHECK (answer_json IS NULL OR json_valid(answer_json)),
    input_fingerprint TEXT NOT NULL,
    state TEXT NOT NULL CHECK (state IN (
        'pending', 'claimed', 'dispatching', 'answered', 'accepted',
        'coalesced', 'not_assessed', 'execution_failed', 'cancelled', 'stale')),
    claim_owner TEXT,
    claim_fence INTEGER NOT NULL DEFAULT 0 CHECK (claim_fence >= 0),
    claim_epoch INTEGER,
    prior_status TEXT CHECK (prior_status IS NULL OR prior_status IN ('success', 'failure')),
    created_at_epoch INTEGER NOT NULL,
    updated_at_epoch INTEGER NOT NULL
) STRICT;
CREATE INDEX burn_check_candidate_due
    ON burn_check_candidate (check_id, activation_scope_key, state, created_at_epoch);
CREATE UNIQUE INDEX burn_check_candidate_branch_position
    ON burn_check_candidate (
        check_id, activation_scope_key, generation, branch_key, trigger_position);
CREATE TABLE burn_check_candidate_dependency (
    candidate_id TEXT NOT NULL REFERENCES burn_check_candidate(candidate_id) ON DELETE CASCADE,
    observation_id TEXT NOT NULL,
    session_key_json TEXT NOT NULL CHECK (json_valid(session_key_json)),
    source_format TEXT NOT NULL,
    native_revision INTEGER NOT NULL,
    evidence_version TEXT NOT NULL,
    removed INTEGER NOT NULL CHECK (removed IN (0, 1)),
    payload_sha256 TEXT NOT NULL,
    PRIMARY KEY (candidate_id, observation_id)
) STRICT;
CREATE INDEX burn_check_candidate_dependency_observation
    ON burn_check_candidate_dependency (observation_id, session_key_json, candidate_id);
CREATE TABLE burn_check_cooldown (
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    branch_key TEXT NOT NULL,
    cooldown_until_epoch INTEGER NOT NULL,
    PRIMARY KEY (check_id, activation_scope_key, generation, branch_key)
) STRICT;

CREATE TABLE burn_check_evaluation_attempt (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    candidate_id TEXT NOT NULL REFERENCES burn_check_candidate(candidate_id),
    attempt_number INTEGER NOT NULL CHECK (attempt_number BETWEEN 1 AND 2),
    state TEXT NOT NULL CHECK (state IN ('prepared', 'dispatch_intent', 'settled')),
    outcome TEXT,
    response_json TEXT CHECK (response_json IS NULL OR json_valid(response_json)),
    updated_at_epoch INTEGER NOT NULL,
    UNIQUE (candidate_id, attempt_number),
    CHECK ((state = 'settled' AND outcome IS NOT NULL)
        OR (state <> 'settled' AND outcome IS NULL))
) STRICT;

CREATE TABLE burn_check_decision_usage (
    attempt_id TEXT PRIMARY KEY NOT NULL,
    usage_known INTEGER NOT NULL CHECK (usage_known IN (0, 1))
) STRICT;

CREATE TABLE burn_check_assessment_history (
    assessment_id TEXT PRIMARY KEY NOT NULL,
    candidate_id TEXT NOT NULL UNIQUE REFERENCES burn_check_candidate(candidate_id),
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    branch_key TEXT NOT NULL,
    trigger_position INTEGER NOT NULL,
    outcome TEXT NOT NULL CHECK (outcome IN (
        'assessed', 'not_assessed', 'execution_failed', 'cancelled', 'stale')),
    answer_json TEXT CHECK (answer_json IS NULL OR json_valid(answer_json)),
    actions_json TEXT NOT NULL CHECK (json_valid(actions_json)),
    evidence_valid INTEGER NOT NULL CHECK (evidence_valid IN (0, 1)),
    accepted_at_epoch INTEGER NOT NULL
) STRICT;
CREATE INDEX burn_check_assessment_history_branch_position
    ON burn_check_assessment_history (check_id, activation_scope_key, branch_key, trigger_position DESC);

CREATE TABLE burn_check_current_status (
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    branch_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    status TEXT NOT NULL CHECK (status IN ('success', 'failure')),
    assessment_id TEXT NOT NULL REFERENCES burn_check_assessment_history(assessment_id),
    position INTEGER NOT NULL,
    evidence_valid INTEGER NOT NULL CHECK (evidence_valid IN (0, 1)),
    updated_at_epoch INTEGER NOT NULL,
    PRIMARY KEY (check_id, activation_scope_key, branch_key)
) STRICT;

CREATE TABLE burn_check_acceptance_watermark (
    check_id TEXT NOT NULL,
    activation_scope_key TEXT NOT NULL,
    branch_key TEXT NOT NULL,
    generation INTEGER NOT NULL,
    position INTEGER NOT NULL,
    PRIMARY KEY (check_id, activation_scope_key, branch_key)
) STRICT;
"#;

const V73: &str = r#"
ALTER TABLE burn_check_assessment ADD COLUMN eligible_targets INTEGER;
ALTER TABLE burn_check_assessment ADD COLUMN reviewed_targets INTEGER NOT NULL DEFAULT 0;
ALTER TABLE burn_check_assessment ADD COLUMN runnable_targets INTEGER NOT NULL DEFAULT 1;
ALTER TABLE burn_check_assessment ADD COLUMN scheduling_revision TEXT;
ALTER TABLE burn_check_assessment ADD COLUMN last_served_turn INTEGER NOT NULL DEFAULT 0;
CREATE TABLE burn_check_dispatch_attempt (
    request_identity TEXT PRIMARY KEY NOT NULL,
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    attempts INTEGER NOT NULL CHECK(attempts BETWEEN 1 AND 3),
    next_attempt_at_epoch INTEGER,
    terminal INTEGER NOT NULL DEFAULT 0 CHECK(terminal IN (0, 1)),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
"#;

const V74: &str = r#"
ALTER TABLE burn_check_dispatch_attempt
    ADD COLUMN last_attempt_at_epoch INTEGER NOT NULL DEFAULT 0;
UPDATE burn_check_dispatch_attempt SET last_attempt_at_epoch = unixepoch();
"#;

const V69: &str = r#"
CREATE TABLE burn_check_sampled_pair (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    check_id TEXT NOT NULL,
    comparison_id TEXT NOT NULL,
    dependency_digest TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    action_id TEXT NOT NULL,
    action_digest TEXT NOT NULL,
    instruction_digest TEXT NOT NULL,
    selector_revision INTEGER NOT NULL,
    round INTEGER NOT NULL,
    assessed INTEGER NOT NULL CHECK (assessed IN (0, 1)),
    PRIMARY KEY (environment_key, agent, session_id, check_id, comparison_id, dependency_digest),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
CREATE TABLE burn_check_sample_origin (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    check_id TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    boundary_positions_json TEXT NOT NULL CHECK (json_valid(boundary_positions_json)),
    boundary_at_epoch INTEGER NOT NULL,
    historical INTEGER NOT NULL CHECK (historical IN (0, 1)),
    PRIMARY KEY (environment_key, agent, session_id, check_id),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
"#;

const V68: &str = r#"
CREATE TABLE burn_check_instruction_epoch (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    instruction_digest TEXT NOT NULL,
    incarnation INTEGER NOT NULL,
    source_generation INTEGER NOT NULL,
    positions_json TEXT NOT NULL CHECK(json_valid(positions_json)),
    observed_at_ms INTEGER NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
"#;

const V67: &str = r#"
CREATE TABLE burn_check_work_answer (
    environment_key TEXT NOT NULL,
    agent TEXT NOT NULL,
    session_id TEXT NOT NULL,
    check_id TEXT NOT NULL,
    reuse_scope TEXT NOT NULL,
    item_marker TEXT NOT NULL,
    result_json TEXT NOT NULL CHECK(json_valid(result_json)),
    updated_at_epoch INTEGER NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id, check_id, reuse_scope, item_marker)
) STRICT;
"#;

const V66: &str = r#"
CREATE TABLE burn_check_usage_reservation (
    id TEXT PRIMARY KEY NOT NULL,
    expires_at_epoch INTEGER NOT NULL,
    session_key TEXT NOT NULL,
    data TEXT NOT NULL
);
CREATE INDEX burn_check_usage_expiry ON burn_check_usage_reservation(expires_at_epoch);
CREATE INDEX burn_check_usage_session ON burn_check_usage_reservation(session_key);
INSERT INTO burn_check_usage_reservation
SELECT json_extract(r.value, '$.id'), json_extract(r.value, '$.expires_at_epoch'),
       json_extract(r.value, '$.session_key'), r.value
FROM setting AS s, json_each(s.value, '$.reservations') AS r
WHERE s.key = 'internal:burnCheckUsageLedgerV1';
UPDATE setting SET value = json_set(value, '$.reservations', json('[]'))
WHERE key = 'internal:burnCheckUsageLedgerV1';
"#;

const V64: &str = r#"
CREATE TABLE burn_check_response_cache (
    provider TEXT NOT NULL,
    request_digest TEXT NOT NULL,
    returned_model TEXT NOT NULL,
    response_json TEXT NOT NULL,
    input_tokens INTEGER NOT NULL,
    output_tokens INTEGER NOT NULL,
    created_at_epoch INTEGER NOT NULL,
    PRIMARY KEY (provider, request_digest)
) STRICT;
CREATE INDEX burn_check_response_cache_age ON burn_check_response_cache(created_at_epoch);
CREATE TABLE burn_check_request_outcome (
    request_identity TEXT PRIMARY KEY,
    reservation_id TEXT NOT NULL,
    created_at_epoch INTEGER NOT NULL
) STRICT;
CREATE INDEX burn_check_request_outcome_reservation ON burn_check_request_outcome(reservation_id);
INSERT OR IGNORE INTO burn_check_response_cache
SELECT json_extract(entry.value, '$.provider'),
       json_extract(entry.value, '$.request_digest'),
       json_extract(entry.value, '$.returned_model'),
       json_extract(entry.value, '$.response_json'),
       json_extract(entry.value, '$.input_tokens'),
       json_extract(entry.value, '$.output_tokens'),
       json_extract(entry.value, '$.created_at_epoch')
FROM setting, json_each(CASE WHEN json_valid(setting.value) THEN setting.value ELSE '{}' END, '$.entries') AS entry
WHERE setting.key = 'internal:burnCheckResponseCacheV1';
DELETE FROM setting WHERE key = 'internal:burnCheckResponseCacheV1';
"#;

/// v1 — sessions, derived analysis, relations, settings, sources.
///
/// # Data policy (schema-level contract)
///
/// This is app-controlled, on-device storage. The schema may retain session
/// content as well as derived values when a visibility or analysis feature
/// needs it. Keeping a local copy never transfers ownership of the source:
/// provider files are not modified or deleted.
///
/// The v1 schema below stores normalized identity, provider-file locations,
/// derived metrics, a session title, and capped skill descriptions. That is its
/// current shape, not a prohibition on future migrations storing messages,
/// tool activity, or file content recorded in a transcript. Any such migration
/// must still be deliberate, bounded, covered by the local-data
/// clear/delete/retention paths. Model-based YAML Checks can send selected
/// evidence to the configured provider after opt-in. See
/// `docs/burn-check/authoring.md`. Never send stored work content through
/// analytics or diagnostic logs.
const V1: &str = r#"
-- App settings, one row per key. Values are JSON scalars so a new preference
-- is additive and needs no migration.
CREATE TABLE setting (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
) STRICT;

-- Extra directories the user pointed the scanner at, beyond the agents' own
-- default stores. Mirrored into the engine's `scan-roots.json` on every edit
-- (the engine owns that file's format; this table owns ordering and removal).
CREATE TABLE scan_root (
    path     TEXT PRIMARY KEY,
    added_at TEXT NOT NULL
) STRICT;

-- One discovered coding session. Identity is (environment, agent, session id):
-- agent session ids are unique only within an agent, and only within one
-- execution environment, because a WSL install may reuse its native twin's ids.
CREATE TABLE session (
    environment_key  TEXT NOT NULL,
    agent            TEXT NOT NULL,
    session_id       TEXT NOT NULL,
    -- Where the provider's source transcript lives.
    source_kind      TEXT NOT NULL,
    source_label     TEXT NOT NULL,
    wsl_distro       TEXT,
    -- The session's own title. A short derived excerpt when `title_source` is
    -- 'firstMessage' (the engine caps it at 200 characters); the vendor's own
    -- string otherwise. See the data policy above.
    title            TEXT,
    title_source     TEXT,
    cwd              TEXT,
    surface          TEXT NOT NULL DEFAULT 'unknown',
    -- Most recent meaningful transcript activity (unix seconds), as the scan
    -- reported it. File mtime is only a fallback for sources without events.
    updated_at_epoch INTEGER,
    subagent_count   INTEGER NOT NULL DEFAULT 0,
    first_seen_at    TEXT NOT NULL,
    last_seen_at     TEXT NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id)
) STRICT;

CREATE INDEX session_recency ON session (updated_at_epoch DESC);

-- Engine-derived analysis for one session. Rebuilt whenever the transcript's
-- fingerprint or the pricing generation changes.
CREATE TABLE session_analysis (
    environment_key    TEXT NOT NULL,
    agent              TEXT NOT NULL,
    session_id         TEXT NOT NULL,
    -- `antiburn_local::analysis::SessionMetrics` as camelCase JSON: derived
    -- counts and distributions, plus each skill's capped one-line description
    -- (see the data policy above).
    metrics_json       TEXT NOT NULL,
    -- `analysis::SessionCost` components, or NULL when nothing priced.
    cost_json          TEXT,
    -- Billable tokens per normalized model key. The map merges the parent
    -- session and every sub-agent it launched. A later pass can re-price
    -- the session from this cache after a catalog update, with no need to
    -- read any transcript again.
    model_breakdown_json TEXT NOT NULL,
    active_secs        INTEGER NOT NULL,
    duration_secs      INTEGER NOT NULL,
    pattern_score      INTEGER NOT NULL,
    -- Transcript fingerprint (`mtime:size`) the analysis was computed from.
    source_fingerprint TEXT NOT NULL,
    pricing_generation INTEGER NOT NULL,
    analyzed_at        TEXT NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id)
) STRICT;

-- Local relationships between sessions: orchestration (a session's sub-agents)
-- and lineage (the session a fork branched from). Labels are the vendor's own
-- short display label.
CREATE TABLE session_relation (
    environment_key TEXT NOT NULL,
    agent           TEXT NOT NULL,
    session_id      TEXT NOT NULL,
    kind            TEXT NOT NULL,           -- 'subagent' | 'forkParent'
    related_id      TEXT NOT NULL,
    label           TEXT,
    PRIMARY KEY (environment_key, agent, session_id, kind, related_id)
) STRICT;

-- Per-agent scan bookkeeping: the cursor a future incremental scan resumes
-- from, and what the last pass saw.
CREATE TABLE scan_state (
    agent             TEXT PRIMARY KEY,
    last_completed_at TEXT,
    cursor_epoch      INTEGER,
    sessions_seen     INTEGER NOT NULL DEFAULT 0
) STRICT;

-- Repositories located on this machine, plus the user's include/ignore choice.
-- Inclusion is opt-out, matching the engine's own selection default.
CREATE TABLE repository (
    key            TEXT PRIMARY KEY,
    repo_name      TEXT NOT NULL,
    full_name      TEXT NOT NULL,
    status         TEXT NOT NULL,
    repo_root      TEXT,
    suspected_path TEXT,
    worktree_count INTEGER NOT NULL DEFAULT 0,
    session_count  INTEGER NOT NULL DEFAULT 0,
    wsl_distro     TEXT,
    enabled        INTEGER NOT NULL DEFAULT 1,
    last_seen_at   TEXT NOT NULL
) STRICT;
"#;

/// v2 — the record of which operating-system-protected directories the user
/// granted access to.
///
/// This is a record of the user's *decisions*, not of the operating system's
/// state: the system is authoritative and can revoke a grant at any time
/// without telling the application. A row here means "the user allowed this and
/// a read succeeded at the time"; a read that later comes back denied drops the
/// row again. The application never probes to fill this table, because probing
/// without a recorded decision is precisely what raises the consent dialog.
///
/// One row per protected directory name (`Documents`, `Desktop`, `Downloads`),
/// not per path: the operating system grants access at that granularity, so
/// storing paths would imply a precision the grant does not have.
const V2: &str = r#"
CREATE TABLE consent_grant (
    dir_name   TEXT PRIMARY KEY,
    granted_at TEXT NOT NULL
) STRICT;
"#;

/// v3 — drop any stored `liveUsageEnabled` row, so every install picks up the
/// flipped default.
///
/// `liveUsageEnabled` used to default to `false`. It does not merely default
/// that way for keys nobody ever touched: [`super::Store::replace_settings`] writes
/// every settings key on every save, so any install that has ever saved
/// settings at all — finishing onboarding is enough — already has an
/// explicit `liveUsageEnabled|false` row from that old default, indistinguishable
/// from a reader who deliberately switched it off. There is no way to tell
/// the two apart from the row alone.
///
/// antiburn has not shipped to a public audience yet, so there is no real
/// installed base whose deliberate opt-out this could be silently
/// overturning. Dropping the row is what lets every existing install fall
/// through to the new default (`true`) the same way a fresh install does,
/// rather than being permanently stuck on the old one. A later default
/// change, after a real public release, would need an actual migration
/// strategy instead of this one.
const V3: &str = r#"
DELETE FROM setting WHERE key = 'liveUsageEnabled';
"#;

/// v4 — activity cursor and timestamp provenance.
///
/// Existing rows are marked as mtime-derived so the next scan gets one chance
/// to replace a stale mtime-derived timestamp with one from transcript content.
const V4: &str = r#"
ALTER TABLE session ADD COLUMN activity_source TEXT NOT NULL DEFAULT 'mtime';
ALTER TABLE session ADD COLUMN activity_cursor TEXT NOT NULL DEFAULT '';
"#;

/// v5 — the anonymised application-event queue.
///
/// Numbered 4 on its own branch until this merge, where the activity migration
/// above had already taken that index on `main`. Renumbering is only safe
/// because no release ever carried the old number; a database built from the
/// branch beforehand is stamped 4 and will abort here rather than diverge,
/// which is the intended outcome and is repaired by rewinding it to 3.
///
/// # Data policy (schema-level contract)
///
/// These two tables are the one exception to the rule that nothing derived
/// from a reader's work leaves this machine. `payload` holds exactly what
/// `analytics::event::Event` serializes and nothing else; a migration
/// that let a path, a repository name, a title, a credential, or an unbucketed
/// count in here would break the governance record that permits the table to
/// exist at all.
///
/// `attempts` bounds the queue by age of failure, as `store::mod` bounds it by
/// row count. Opting out deletes every row in both tables.
const V5: &str = r#"
CREATE TABLE usage_analytics_event (
    id        INTEGER PRIMARY KEY AUTOINCREMENT,
    name      TEXT NOT NULL,
    payload   TEXT NOT NULL,
    queued_at TEXT NOT NULL,
    attempts  INTEGER NOT NULL DEFAULT 0
) STRICT;

-- One row, ever. The identifier is random, is not derived from any machine
-- fact, and is rotated on a schedule so events cannot be joined into a
-- longitudinal profile.
CREATE TABLE usage_analytics_identity (
    id         INTEGER PRIMARY KEY CHECK (id = 1),
    install_id TEXT NOT NULL,
    minted_at  TEXT NOT NULL
) STRICT;
"#;

/// v6: drop every cached session analysis.
///
/// The old `session_analysis.model_breakdown_json` held only the parent
/// session's own billable tokens. The engine analyzed each sub-agent too.
/// The cached cost never included the sub-agent tokens. The activity list,
/// the provider-usage totals, and an export all showed the wrong number.
///
/// The fingerprint check alone marks an old row fresh. It cannot detect
/// this kind of change. Dropping every row forces the next scan to
/// recompute each one under the new merge rule.
const V6: &str = r#"
DELETE FROM session_analysis;
"#;

/// v7 — ordered model runs used by a session and its sub-agents.
///
/// The cost breakdown has no thinking modes or display order. The new list
/// puts parent runs before runs used only by sub-agents.
const V7: &str = r#"
ALTER TABLE session_analysis ADD COLUMN inclusive_models_json TEXT NOT NULL DEFAULT '[]';
DELETE FROM session_analysis;
"#;

/// v8 — retain only analysis cache values that the app reads.
const V8: &str = r#"
CREATE TABLE session_analysis_v8 (
    environment_key      TEXT NOT NULL,
    agent                TEXT NOT NULL,
    session_id           TEXT NOT NULL,
    model_breakdown_json TEXT NOT NULL,
    inclusive_models_json TEXT NOT NULL,
    source_fingerprint   TEXT NOT NULL,
    pricing_generation   INTEGER NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id)
) STRICT;

INSERT INTO session_analysis_v8 (
    environment_key, agent, session_id, model_breakdown_json,
    inclusive_models_json, source_fingerprint, pricing_generation
)
SELECT environment_key, agent, session_id, model_breakdown_json,
       inclusive_models_json, source_fingerprint, pricing_generation
FROM session_analysis;

DROP TABLE session_analysis;
ALTER TABLE session_analysis_v8 RENAME TO session_analysis;
"#;

/// v9 — source generations and analysis projection revisions.
///
/// The source fingerprint is a derived identity value. It contains no
/// transcript content. The head hash contributes to it and is never stored
/// separately.
const V9: &str = r#"
ALTER TABLE session ADD COLUMN source_fingerprint TEXT;
ALTER TABLE session ADD COLUMN source_generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session ADD COLUMN started_at_epoch INTEGER;
ALTER TABLE session_analysis ADD COLUMN analyzed_generation INTEGER NOT NULL DEFAULT 0;
ALTER TABLE session_analysis ADD COLUMN parser_revision INTEGER NOT NULL DEFAULT 1;
ALTER TABLE session_analysis ADD COLUMN analyzer_revision INTEGER NOT NULL DEFAULT 1;
ALTER TABLE session_analysis ADD COLUMN metrics_schema_revision INTEGER NOT NULL DEFAULT 1;
"#;

/// v10 — rename the analytics-event tables for the analytics naming change.
///
/// The code dropped the "usage_" prefix from the Rust module and its
/// identifiers. This migration renames the two tables to match, so an
/// existing database still works with the renamed code.
const V10: &str = r#"
ALTER TABLE usage_analytics_event RENAME TO analytics_event;
ALTER TABLE usage_analytics_identity RENAME TO analytics_identity;
"#;

/// v11 — durable session evidence and its work lifecycle.
///
/// # Data policy (schema-level contract)
///
/// This table stores derived facts and never stores transcript text.
/// Session deletion and clear-local-session-data remove these facts.
/// Transcript file removal does not remove these facts.
const V11: &str = r#"
CREATE TABLE session_evidence (
    environment_key TEXT NOT NULL, agent TEXT NOT NULL, session_id TEXT NOT NULL,
    status TEXT NOT NULL DEFAULT 'pending',
    analyzed_generation INTEGER, processed_fingerprint TEXT,
    parser_revision INTEGER, analyzer_revision INTEGER, evidence_schema_revision INTEGER,
    evidence_json TEXT, diagnostics_json TEXT,
    retry_count INTEGER NOT NULL DEFAULT 0, claim_fence INTEGER NOT NULL DEFAULT 0,
    claimed_at_epoch INTEGER, lease_expires_at_epoch INTEGER,
    next_attempt_at_epoch INTEGER, analyzed_at_epoch INTEGER, last_error TEXT,
    PRIMARY KEY (environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE,
    CHECK (status IN ('pending','processing','ready','unsupported','failed'))
) STRICT;
CREATE INDEX session_evidence_status
    ON session_evidence (status, next_attempt_at_epoch, lease_expires_at_epoch);
"#;

/// v12 — add existing Codex sessions to the durable evidence queue.
///
/// A normal upsert queues future Codex source generations. This migration also
/// queues rows that scans stored before Codex joined the evidence cohort.
const V12: &str = r#"
INSERT INTO session_evidence (environment_key, agent, session_id)
SELECT environment_key, agent, session_id
  FROM session
 WHERE agent = 'codex'
ON CONFLICT(environment_key, agent, session_id) DO NOTHING;
"#;

/// v13 — add existing Pi sessions to the durable evidence queue.
///
/// A normal upsert queues future Pi source generations. This migration also
/// queues rows that scans stored before Pi joined the evidence cohort.
const V13: &str = r#"
INSERT INTO session_evidence (environment_key, agent, session_id)
SELECT environment_key, agent, session_id
  FROM session
 WHERE agent = 'pi'
ON CONFLICT(environment_key, agent, session_id) DO NOTHING;
"#;

/// v14 adds existing OpenCode sessions to the durable evidence queue.
const V14: &str = r#"
INSERT INTO session_evidence (environment_key, agent, session_id)
SELECT environment_key, agent, session_id
  FROM session
 WHERE agent = 'opencode'
ON CONFLICT(environment_key, agent, session_id) DO NOTHING;
"#;

/// v15 — persisted turn rows.
///
/// # Data policy (schema-level contract)
///
/// `turn` stores one row per parsed turn: identity, thread and scope facts,
/// and token accounting derived from a transcript. `turn_content` stores the
/// turn's text: `FencedTurnRowStore::write_turn_rows` writes it for every row
/// with captured content. No production code reads it yet; a later change
/// adds the drilldown's content read.
///
/// Session deletion and clear-local-session-data remove these rows
/// explicitly, the same way [`V11`]'s `session_evidence` does — the FK
/// cascade is a backstop, not the mechanism.
///
/// `antiburn_local::analysis::TURN_SCHEMA_SQL` owns the column list; this is
/// a re-export so [`MIGRATIONS`] stays a plain `&[&str]` of literals. See
/// "Where the row logic lives" in the session-evidence-harness-parity plan:
/// the crate owns the DDL and the read/write functions over a borrowed
/// connection, and never opens this database itself.
const V15: &str = antiburn_local::analysis::TURN_SCHEMA_SQL;

/// v16 adds the three compaction columns `query_turn_facts` reads:
/// `compaction_trigger`, `compaction_pre_tokens`, `compaction_post_tokens`.
///
/// `antiburn_local::analysis::TURN_SCHEMA_V2_SQL` owns the column list, for
/// the same reason [`V15`] re-exports `TURN_SCHEMA_SQL` instead of stating
/// its own DDL.
const V16: &str = antiburn_local::analysis::TURN_SCHEMA_V2_SQL;

/// v17 adds `initial_context_json` to `session_analysis`: the serialized
/// initial-context breakdown a later change (seam R3) reads back. Nullable,
/// with no default, because an existing row's initial context is unknown
/// until the next analysis pass fills it in — unlike [`V7`]'s
/// `inclusive_models_json`, there is no empty-but-valid value to backfill.
const V17: &str = r#"
ALTER TABLE session_analysis ADD COLUMN initial_context_json TEXT;
"#;

/// v18 adds the three chart-signal columns `query_turn_rows` reads:
/// `has_thinking`, `last_tool`, `subagent_launches`.
///
/// `antiburn_local::analysis::TURN_SCHEMA_V3_SQL` owns the column list, for
/// the same reason [`V16`] re-exports `TURN_SCHEMA_V2_SQL` instead of
/// stating its own DDL.
const V18: &str = antiburn_local::analysis::TURN_SCHEMA_V3_SQL;

/// v19 adds `source_summaries_json` to `session_analysis`: each source's own
/// serialized `SessionSummary`, keyed by `source_key`, that seam R3c's
/// drilldown replay reads back to rebuild per-source metrics without a
/// transcript. Nullable, with no default, for the same reason [`V17`]'s
/// `initial_context_json` is: an existing row's per-source summaries are
/// unknown until the next worker pass fills them in. Only a pass with a
/// `turn_row_store` (the durable evidence worker) writes this column; the
/// on-demand and scan-triggered passes leave it `NULL`.
const V19: &str = r#"
ALTER TABLE session_analysis ADD COLUMN source_summaries_json TEXT;
"#;

/// v20 — add existing sessions of the newly widened evidence cohort agents to
/// the durable evidence queue.
///
/// The evidence cohort now covers every [`AgentKind`](antiburn_local::model::AgentKind):
/// Cursor, Copilot, Cline, Kiro, Amp, Antigravity, and Windsurf join Claude,
/// Codex, OpenCode, and Pi. A normal upsert queues future source generations
/// for these agents; this migration also queues rows that scans stored before
/// they joined the cohort, following the same shape as [`V12`]/[`V13`]/[`V14`].
const V20: &str = r#"
INSERT INTO session_evidence (environment_key, agent, session_id)
SELECT environment_key, agent, session_id
  FROM session
 WHERE agent IN ('cursor', 'copilot', 'cline', 'kiro', 'amp-code', 'antigravity', 'windsurf')
ON CONFLICT(environment_key, agent, session_id) DO NOTHING;
"#;

/// v21 — the fence a row set was actually published under, tracked apart
/// from `claim_fence`.
///
/// `claim_fence` moves the moment a session is reclaimed, even before the
/// new pass writes or publishes anything. `published_fence` moves only when
/// [`super::Store::publish_projections`] wins its race, so it always names a
/// complete, still-on-disk row set: a claim in flight, or a requeue back to
/// `pending`, leaves it exactly where the last winning publish put it. The
/// backfill gives every session `publish_projections` has already reached
/// its own last winning fence, the only fence whose rows are still on disk
/// for a `ready` or `unsupported` row.
///
/// Since [`V28`], `published_fence` names a complete `turn` row set and its
/// `session_coverage` record together: [`antiburn_local::analysis::delete_turn_rows_except_fence`]
/// and [`antiburn_local::analysis::delete_turn_rows_for_fence`] delete from
/// both tables under the same fence, so the two are never on disk one
/// without the other.
const V21: &str = r#"
ALTER TABLE session_evidence ADD COLUMN published_fence INTEGER;
UPDATE session_evidence SET published_fence = claim_fence WHERE status IN ('ready','unsupported');
"#;

/// v22 — drop `session_evidence.diagnostics_json`.
///
/// [`V11`] added this column to hold a serialized diagnostics snapshot from
/// each analyzed pass. Every pass wrote it and [`super::model::EvidenceRow`]
/// read it back, but no caller ever used the value: only round-trip test
/// assertions did. Nothing reads it, so this drops it.
const V22: &str = r#"
ALTER TABLE session_evidence DROP COLUMN diagnostics_json;
"#;

/// v23 — an expression index for [`super::Store::recent_sessions`].
///
/// That query wraps the indexed column in `COALESCE(updated_at_epoch, 0)`,
/// in the `WHERE` clause and the `ORDER BY`, so it cannot use [`V1`]'s plain
/// `session_recency` index — SQLite only matches an index to an expression
/// it names verbatim. This index names the same `COALESCE` expression, plus
/// `session_id DESC` as a second key, matching `recent_sessions`'s full
/// `ORDER BY` exactly.
///
/// No other query in this crate orders or filters on a bare
/// `updated_at_epoch`, so `session_recency` now serves no query and this
/// migration drops it too.
const V23: &str = r#"
DROP INDEX session_recency;
CREATE INDEX session_recency_coalesced
    ON session (COALESCE(updated_at_epoch, 0) DESC, session_id DESC);
"#;

/// v24 adds the serialized provider hints from the bounded parent
/// `SessionSummary`. Existing rows stay `NULL` because absence means the
/// provider observation is unknown, not an observed empty list.
const V24: &str = r#"
ALTER TABLE session_analysis ADD COLUMN provider_hints_json TEXT;
"#;

/// v25 removes cached account identifiers created before install-scoped keys.
const V25: &str = r#"
DELETE FROM setting
 WHERE key IN ('internal:liveUsageHistory', 'internal:liveUsageSnapshot');
"#;

/// v26 stores only opaque, append-only account observations for a session.
const V26: &str = r#"
CREATE TABLE session_provider_account (
    environment_key TEXT NOT NULL,
    agent           TEXT NOT NULL,
    session_id      TEXT NOT NULL,
    provider        TEXT NOT NULL,
    account_key     TEXT NOT NULL,
    provenance      TEXT NOT NULL CHECK(provenance IN ('provider_live', 'tool_oauth')),
    confidence      TEXT NOT NULL CHECK(confidence = 'direct'),
    first_seen_at   TEXT NOT NULL,
    PRIMARY KEY (environment_key, agent, session_id, provider, account_key),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session(environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX session_provider_account_lookup
    ON session_provider_account(environment_key, agent, session_id, provider);
CREATE TABLE provider_account_seen (
    agent            TEXT NOT NULL,
    provider         TEXT NOT NULL,
    account_key      TEXT NOT NULL,
    first_seen_epoch INTEGER NOT NULL,
    PRIMARY KEY (agent, provider, account_key)
) STRICT;
INSERT OR IGNORE INTO setting (key, value)
VALUES ('internal:providerAccountRolloutV1', CAST(strftime('%s', 'now') AS TEXT));
"#;

/// v27 records the latest observation so account switches have a time boundary.
const V27: &str = r#"
ALTER TABLE provider_account_seen
ADD COLUMN last_seen_epoch INTEGER NOT NULL DEFAULT 0;
UPDATE provider_account_seen
   SET last_seen_epoch = first_seen_epoch;
"#;

/// v28 adds the `session_coverage` table. Each row holds one serialized
/// `SessionCoverageRecord`, keyed by `(environment_key, agent, session_id,
/// claim_fence)`. A pass writes its record under this key alongside its
/// `turn` rows, under the same fence. The record carries the accumulator
/// fields `evidence_from_facts` needs that never become a `TurnRow`: the
/// tools catalog, skills and MCP sources, subagent spawn observations,
/// diagnostics counters, and coverage and loss reasons.
///
/// `antiburn_local::analysis::SESSION_COVERAGE_SCHEMA_SQL` owns the column
/// list, for the same reason [`V15`] re-exports `TURN_SCHEMA_SQL` instead of
/// stating its own DDL.
const V28: &str = antiburn_local::analysis::SESSION_COVERAGE_SCHEMA_SQL;

/// v29 indexes the timestamp range used by session limit allocations.
const V29: &str = antiburn_local::analysis::TURN_SCHEMA_V4_SQL;

/// v30 adds the `source_resume` table (continuous ingest, phase 3b). Each
/// row holds one source's persisted resume snapshot, keyed by
/// `(environment_key, agent, session_id, source_key)` — the parent
/// transcript's own session id, or a discovered child's own id.
///
/// Unlike `turn` and `session_coverage`, this table carries no
/// `claim_fence`: it names one current snapshot per source, not a row set
/// per pass. [`super::Store::publish_projections`] writes and replaces a
/// row only inside a winning publish transaction, so a losing or
/// in-flight pass never clobbers the snapshot a prior winning pass left
/// behind.
///
/// `published_fence` (`v21`) itself changes meaning as of this migration:
/// a winning publish no longer always stamps it to the pass's own claim
/// fence. When a source resumes, its newly claimed rows are re-stamped
/// onto the session's *existing* `published_fence` instead — the append
/// joins the row set already there — so `published_fence` stays put across
/// a resumed pass and only becomes the claim fence the first time a
/// session ever publishes. A source that reads fully still has its old
/// published rows deleted and its new rows stamped onto that same
/// `published_fence`. Either way, every source's rows for a session share
/// one fence once a pass publishes: [`antiburn_local::analysis::delete_turn_rows_except_fence`]
/// keeps this true, and finds nothing left to delete on a resumed pass.
///
/// During the pass itself, before that publish transaction runs, a
/// resumed source's rows are genuinely split: its new rows sit under
/// `claim_fence` and its old rows stay under `published_fence` until
/// re-stamped. A mid-pass fact read must still see both, so it uses
/// [`antiburn_local::analysis::FenceScope`] to union the claim fence with
/// the published fence, restricted to the sources that resumed this
/// pass — never by re-stamping early, which would break claim-race
/// safety.
///
/// `antiburn_local::analysis::SOURCE_RESUME_SCHEMA_SQL` owns the column
/// list, for the same reason [`V15`] re-exports `TURN_SCHEMA_SQL` instead of
/// stating its own DDL.
const V30: &str = antiburn_local::analysis::SOURCE_RESUME_SCHEMA_SQL;

/// v31 supports the bounded Insights cohort range and recency order.
const V31: &str = r#"
CREATE INDEX session_insights_window
    ON session (environment_key, started_at_epoch DESC, session_id DESC);
"#;

/// v32 indexes only assistant rows used by the Insights token-burn reduction.
const V32: &str = antiburn_local::analysis::TURN_SCHEMA_V5_SQL;

/// v33 indexes turn rows by their vendor `uuid`, serving
/// [`super::Store::sessions_owning_turn_uuids`]'s Claude fork-lineage
/// lookup.
///
/// `antiburn_local::analysis::TURN_SCHEMA_V6_SQL` owns the index, for the
/// same reason [`V15`] re-exports `TURN_SCHEMA_SQL` instead of stating its
/// own DDL.
const V33: &str = antiburn_local::analysis::TURN_SCHEMA_V6_SQL;

/// v34 stores speed-aware pricing keys apart from model identities.
const V34: &str = r#"
ALTER TABLE session_analysis
ADD COLUMN pricing_breakdown_json TEXT NOT NULL DEFAULT '{}';
DELETE FROM session_analysis;
"#;

/// v35 removes queued events for the retired Usage click surface.
const V35: &str = r#"
DELETE FROM analytics_event WHERE name = 'antiburn.usage_viewed';
"#;

/// v36 — durable provider-reported usage observations.
///
/// Observations without a provider-stated period boundary deliberately have no
/// period id. They remain useful history, but cannot support attribution to a
/// guessed allowance period.
const V36: &str = r#"
CREATE TABLE provider_usage_period (
    id                    INTEGER PRIMARY KEY AUTOINCREMENT,
    provider              TEXT NOT NULL,
    account_key           TEXT NOT NULL,
    window_id             TEXT NOT NULL,
    window_kind           TEXT NOT NULL,
    window_role           TEXT NOT NULL,
    scope_key             TEXT NOT NULL,
    scope_label           TEXT NOT NULL,
    duration_seconds      INTEGER,
    starts_at_epoch       INTEGER,
    resets_at_epoch       INTEGER,
    first_observed_epoch  INTEGER NOT NULL,
    last_observed_epoch   INTEGER NOT NULL
) STRICT;

CREATE INDEX provider_usage_period_identity
    ON provider_usage_period (
        provider, account_key, window_id, window_kind, window_role, scope_key,
        last_observed_epoch DESC
    );
CREATE INDEX provider_usage_period_reset_identity
    ON provider_usage_period (
        provider, account_key, window_id, window_kind, window_role, scope_key,
        resets_at_epoch
    );
CREATE INDEX provider_usage_period_start_identity
    ON provider_usage_period (
        provider, account_key, window_id, window_kind, window_role, scope_key,
        starts_at_epoch
    );

CREATE TABLE provider_usage_observation (
    id                        INTEGER PRIMARY KEY,
    period_id                 INTEGER REFERENCES provider_usage_period(id),
    provider                  TEXT NOT NULL,
    account_key               TEXT NOT NULL,
    window_id                 TEXT NOT NULL,
    window_kind               TEXT NOT NULL,
    window_role               TEXT NOT NULL,
    scope_key                 TEXT NOT NULL,
    scope_label               TEXT NOT NULL,
    observed_at_epoch         INTEGER NOT NULL,
    used_percent              REAL,
    is_fresh                  INTEGER NOT NULL CHECK (is_fresh IN (0, 1)),
    is_authoritative          INTEGER NOT NULL CHECK (is_authoritative IN (0, 1)),
    confidence                TEXT NOT NULL,
    source_id                 TEXT NOT NULL,
    reported_starts_at_epoch  INTEGER,
    reported_resets_at_epoch  INTEGER,
    UNIQUE (
        provider, account_key, window_id, window_kind, window_role, scope_key,
        observed_at_epoch
    )
) STRICT;

CREATE INDEX provider_usage_observation_period_time
    ON provider_usage_observation (period_id, observed_at_epoch);
CREATE INDEX provider_usage_observation_time
    ON provider_usage_observation (observed_at_epoch);
"#;

/// v37 keeps compact per-session contributions after raw observations expire.
///
/// The queue separates ingestion from allocation. A provider refresh writes a
/// small set of period ids, while the worker drains a bounded number later.
const V37: &str = r#"
ALTER TABLE provider_usage_period
    ADD COLUMN allocation_frozen INTEGER NOT NULL DEFAULT 0
    CHECK (allocation_frozen IN (0, 1));

CREATE TABLE provider_usage_allocation_dirty (
    period_id          INTEGER PRIMARY KEY REFERENCES provider_usage_period(id),
    requested_at_epoch INTEGER NOT NULL,
    generation         INTEGER NOT NULL DEFAULT 1
) STRICT;

CREATE TABLE provider_usage_allocation_revision (
    id    INTEGER PRIMARY KEY CHECK (id = 1),
    value INTEGER NOT NULL
) STRICT;
INSERT INTO provider_usage_allocation_revision (id, value) VALUES (1, 0);

UPDATE provider_usage_allocation_revision SET value = 1 WHERE id = 1;
INSERT INTO provider_usage_allocation_dirty (period_id, requested_at_epoch, generation)
    SELECT id, last_observed_epoch, 1
      FROM provider_usage_period
     WHERE resets_at_epoch IS NOT NULL;

CREATE TABLE provider_usage_session_allocation (
    period_id        INTEGER NOT NULL REFERENCES provider_usage_period(id),
    environment_key  TEXT NOT NULL,
    agent            TEXT NOT NULL,
    session_id       TEXT NOT NULL,
    metric           TEXT NOT NULL CHECK (metric IN ('weekly', 'fiveHour')),
    percent          REAL NOT NULL,
    basis            TEXT NOT NULL CHECK (basis IN ('price', 'tokens')),
    partial          INTEGER NOT NULL CHECK (partial IN (0, 1)),
    computed_at_epoch INTEGER NOT NULL,
    PRIMARY KEY (period_id, environment_key, agent, session_id),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session(environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX provider_usage_session_allocation_session_metric
    ON provider_usage_session_allocation
       (environment_key, agent, session_id, metric, period_id);
"#;

/// v38 indexes the native watcher lookup by transcript path and full activity
/// identity. The source kind completes the lookup predicate without changing
/// the session identity contract.
const V38: &str = r#"
CREATE INDEX session_source_lookup
    ON session (source_label, environment_key, agent, source_kind);
"#;

/// v39 adds plan tracking to observations, and the tables the learned
/// dollars-per-percent factor lives in.
///
/// A sample and a point outlive the observations that produced them. Sample
/// retention deletes rows older than the session retention setting, capped at
/// 365 days; points are never deleted. `store::provider_limit` nulls a
/// sample's `period_id` before period retention removes the period, so that
/// deletion needs no `ON DELETE` action here. The same step deletes that
/// period's cursor row, so period retention itself needs no change.
///
/// `provider_limit_learn_cursor` marks how far a period's observations have
/// been read into samples, so a pass can find a period whose readings are
/// old — from bootstrap on upgrade or from a backfill — instead of only one
/// observed in the last 15 minutes.
const V39: &str = r#"
ALTER TABLE provider_usage_observation ADD COLUMN plan TEXT;
ALTER TABLE provider_usage_observation ADD COLUMN plan_tier TEXT;

CREATE TABLE provider_limit_factor_sample (
    id                  INTEGER PRIMARY KEY,
    provider            TEXT NOT NULL,
    account_key         TEXT NOT NULL,
    lane                TEXT NOT NULL CHECK (lane IN ('weekly', 'fiveHour')),
    kind                TEXT NOT NULL CHECK (kind IN ('delta', 'window_start', 'unattributed', 'rollout')),
    period_id           INTEGER REFERENCES provider_usage_period(id),
    from_epoch          INTEGER NOT NULL,
    to_epoch            INTEGER NOT NULL,
    from_percent        REAL NOT NULL,
    to_percent          REAL NOT NULL,
    input_usd           REAL NOT NULL,
    output_usd          REAL NOT NULL,
    cache_read_usd      REAL NOT NULL,
    cache_write_usd     REAL NOT NULL,
    turn_count          INTEGER NOT NULL,
    plan                TEXT,
    plan_tier           TEXT,
    source_id           TEXT NOT NULL,
    computed_at_epoch   INTEGER NOT NULL,
    UNIQUE (provider, account_key, lane, from_epoch, to_epoch)
) STRICT;

CREATE INDEX provider_limit_factor_sample_lane_recent
    ON provider_limit_factor_sample (provider, account_key, lane, to_epoch DESC);
CREATE INDEX provider_limit_factor_sample_period
    ON provider_limit_factor_sample (period_id);

CREATE TABLE provider_limit_factor_point (
    id                  INTEGER PRIMARY KEY,
    provider            TEXT NOT NULL,
    account_key         TEXT NOT NULL,
    lane                TEXT NOT NULL CHECK (lane IN ('weekly', 'fiveHour')),
    effective_at_epoch  INTEGER NOT NULL,
    usd_per_percent     REAL NOT NULL,
    method              TEXT NOT NULL CHECK (method IN ('delta', 'window_start')),
    sample_count        INTEGER NOT NULL,
    plan                TEXT,
    plan_tier           TEXT,
    UNIQUE (provider, account_key, lane, effective_at_epoch)
) STRICT;

CREATE INDEX provider_limit_factor_point_lane_recent
    ON provider_limit_factor_point (provider, account_key, lane, effective_at_epoch DESC);

CREATE TABLE provider_limit_residual (
    period_id           INTEGER PRIMARY KEY REFERENCES provider_usage_period(id),
    computed_at_epoch   INTEGER NOT NULL,
    meter_percent       REAL NOT NULL,
    estimated_percent   REAL NOT NULL
) STRICT;

CREATE TABLE provider_limit_learn_cursor (
    period_id            INTEGER PRIMARY KEY REFERENCES provider_usage_period(id),
    learned_through_epoch INTEGER NOT NULL
) STRICT;
"#;

/// v40 removes the durable per-session allocator (phase 2 of the limit-factor
/// plan). The session limit badge now prices straight from
/// `provider_limit_factor_point`, computed at read time from the session's
/// own cost — see `commands::session_limit_allocations`.
///
/// The dirty queue and its generation counter, and the materialized
/// per-session rows, drop first because both reference
/// `provider_usage_period`. `allocation_frozen` drops last, once nothing
/// references it.
const V40: &str = r#"
DROP TABLE provider_usage_allocation_dirty;
DROP TABLE provider_usage_allocation_revision;
DROP TABLE provider_usage_session_allocation;

ALTER TABLE provider_usage_period DROP COLUMN allocation_frozen;
"#;

/// v41 adds the checkpoint the bounded Codex rollout history reader keeps
/// per session, so a large rollout file resumes from its last read byte
/// instead of rereading it every pass. Keyed by session and provider, not
/// by account: the checkpoint tracks how far a file has been read, which
/// does not depend on which account a later pass resolves the session to.
///
/// `FOREIGN KEY ... ON DELETE CASCADE` removes a session's checkpoint row
/// when the session itself is deleted, the same way `session_provider_account`
/// relies on the cascade rather than an explicit delete in
/// `Store::delete_session` or `Store::clear_local_session_data`.
///
/// Readers: `store::codex_rollout_checkpoint`,
/// `provider_usage::codex_rollout_history`.
const V41: &str = r#"
CREATE TABLE provider_usage_rollout_checkpoint (
    environment_key       TEXT NOT NULL,
    agent                 TEXT NOT NULL,
    session_id            TEXT NOT NULL,
    provider              TEXT NOT NULL,
    source_label          TEXT NOT NULL,
    cursor_bytes          INTEGER NOT NULL DEFAULT 0 CHECK (cursor_bytes >= 0),
    source_bytes          INTEGER NOT NULL DEFAULT 0 CHECK (source_bytes >= 0),
    source_modified_epoch INTEGER,
    source_identity       TEXT NOT NULL DEFAULT '',
    status                TEXT NOT NULL CHECK (status IN ('pending', 'retry', 'complete')),
    retry_count           INTEGER NOT NULL DEFAULT 0 CHECK (retry_count >= 0),
    next_attempt_epoch    INTEGER NOT NULL DEFAULT 0,
    updated_at_epoch      INTEGER NOT NULL,
    completed_at_epoch    INTEGER,
    PRIMARY KEY (environment_key, agent, session_id, provider),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session(environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;

CREATE INDEX provider_usage_rollout_checkpoint_ready
    ON provider_usage_rollout_checkpoint (status, next_attempt_epoch, updated_at_epoch);
"#;

/// v42 preserves request routes for compatible cache accounting.
const V42: &str = antiburn_local::analysis::TURN_SCHEMA_V7_SQL;

/// v43 stores the final durable remediation watch lifecycle.
const V43: &str = r#"
ALTER TABLE session_evidence ADD COLUMN effective_model_target_hash TEXT;
ALTER TABLE session_evidence ADD COLUMN effective_model_scope TEXT
    CHECK (effective_model_scope IN ('global', 'project'));
ALTER TABLE session_evidence ADD COLUMN effective_model TEXT;

CREATE TABLE remediation (
    remediation_id TEXT PRIMARY KEY NOT NULL CHECK (length(remediation_id) BETWEEN 1 AND 256),
    target_key TEXT NOT NULL CHECK (length(target_key) BETWEEN 1 AND 256),
    environment_key TEXT NOT NULL CHECK (length(environment_key) BETWEEN 1 AND 256),
    agent TEXT NOT NULL CHECK (length(agent) BETWEEN 1 AND 256),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'project', 'session')),
    scope_key TEXT NOT NULL CHECK (length(scope_key) BETWEEN 1 AND 256),
    state TEXT NOT NULL CHECK (state IN ('reserved', 'writing', 'recoveryNeeded', 'watching', 'fixed', 'recurred')),
    dirty_revision INTEGER NOT NULL DEFAULT 1 CHECK (dirty_revision >= 1),
    evaluated_revision INTEGER NOT NULL DEFAULT 0 CHECK (evaluated_revision BETWEEN 0 AND dirty_revision),
    definition_json TEXT NOT NULL CHECK (
        length(CAST(definition_json AS BLOB)) BETWEEN 1 AND 32768
        AND json_valid(definition_json)
        AND json_type(definition_json, '$.version') IS 'integer'
        AND json_extract(definition_json, '$.version') > 0),
    result_json TEXT NOT NULL CHECK (
        length(CAST(result_json AS BLOB)) BETWEEN 1 AND 32768
        AND json_valid(result_json)
        AND json_type(result_json, '$.version') IS 'integer'
        AND json_extract(result_json, '$.version') > 0),
    created_at_epoch INTEGER NOT NULL CHECK (created_at_epoch >= 0),
    updated_at_epoch INTEGER NOT NULL CHECK (updated_at_epoch >= created_at_epoch),
    effective_boundary_ms INTEGER CHECK (effective_boundary_ms IS NULL OR effective_boundary_ms >= 0),
    verified_at_epoch INTEGER CHECK (verified_at_epoch IS NULL OR verified_at_epoch BETWEEN created_at_epoch AND updated_at_epoch),
    recurred_at_epoch INTEGER CHECK (recurred_at_epoch IS NULL OR recurred_at_epoch BETWEEN verified_at_epoch AND updated_at_epoch),
    CHECK ((state IN ('reserved', 'writing', 'recoveryNeeded') AND effective_boundary_ms IS NULL AND verified_at_epoch IS NULL AND recurred_at_epoch IS NULL)
        OR (state = 'watching' AND verified_at_epoch IS NULL AND recurred_at_epoch IS NULL)
        OR (state = 'fixed' AND verified_at_epoch IS NOT NULL AND recurred_at_epoch IS NULL)
        OR (state = 'recurred' AND verified_at_epoch IS NOT NULL AND recurred_at_epoch IS NOT NULL))
) STRICT;

CREATE INDEX remediation_dirty
    ON remediation (updated_at_epoch, remediation_id)
    WHERE evaluated_revision < dirty_revision AND state IN ('watching', 'fixed');
CREATE INDEX remediation_scope
    ON remediation (environment_key, agent, scope_kind, scope_key, updated_at_epoch);
CREATE UNIQUE INDEX remediation_active_target
    ON remediation (environment_key, agent, target_key)
    WHERE state != 'recurred';
CREATE TRIGGER remediation_state_transition
BEFORE UPDATE OF state ON remediation
WHEN NOT (
    (OLD.state = 'reserved' AND NEW.state IN ('writing', 'watching'))
    OR (OLD.state = 'watching' AND NEW.state = 'reserved')
    OR (OLD.state = 'writing' AND NEW.state IN ('recoveryNeeded', 'watching'))
    OR (OLD.state = 'recoveryNeeded' AND NEW.state IN ('recoveryNeeded', 'watching'))
    OR (OLD.state = 'watching' AND NEW.state IN ('watching', 'fixed'))
    OR (OLD.state = 'fixed' AND NEW.state IN ('fixed', 'recurred'))
)
BEGIN
    SELECT RAISE(ABORT, 'invalid remediation state transition');
END;
"#;

/// v44 stores safe remediation display facts and durable aggregate wins.
///
/// Existing v43 rows stay `NULL`: the migration cannot safely infer display,
/// origin, or exact evidence boundaries from private watch documents. A
/// contribution contains only bounded derived facts. It has no session foreign
/// key, so normal session retention does not erase a confirmed win.
const V44: &str = r#"
ALTER TABLE remediation ADD COLUMN origin TEXT
    CHECK (origin IN ('passive', 'action'));
ALTER TABLE remediation ADD COLUMN display_snapshot_json TEXT CHECK (
    display_snapshot_json IS NULL OR (
        length(CAST(display_snapshot_json AS BLOB)) BETWEEN 1 AND 32768
        AND json_valid(display_snapshot_json)
        AND json_type(display_snapshot_json, '$.version') IS 'integer'
        AND json_extract(display_snapshot_json, '$.version') = 1));
ALTER TABLE remediation ADD COLUMN verified_boundary_ms INTEGER CHECK (
    verified_boundary_ms IS NULL OR (
        verified_boundary_ms >= 0
        AND effective_boundary_ms IS NOT NULL
        AND verified_boundary_ms >= effective_boundary_ms));
ALTER TABLE remediation ADD COLUMN recurred_boundary_ms INTEGER CHECK (
    recurred_boundary_ms IS NULL OR (
        recurred_boundary_ms >= 0
        AND verified_boundary_ms IS NOT NULL
        AND recurred_boundary_ms >= verified_boundary_ms));

CREATE TABLE remediation_contribution (
    owner_key TEXT PRIMARY KEY NOT NULL CHECK (length(owner_key) BETWEEN 1 AND 256),
    remediation_id TEXT NOT NULL CHECK (length(remediation_id) BETWEEN 1 AND 256),
    detector_id TEXT NOT NULL CHECK (length(detector_id) BETWEEN 1 AND 64),
    origin TEXT NOT NULL CHECK (origin IN ('passive', 'action')),
    display_snapshot_json TEXT NOT NULL CHECK (
        length(CAST(display_snapshot_json AS BLOB)) BETWEEN 1 AND 32768
        AND json_valid(display_snapshot_json)
        AND json_type(display_snapshot_json, '$.version') IS 'integer'
        AND json_extract(display_snapshot_json, '$.version') = 1),
    facts_json TEXT NOT NULL CHECK (
        length(CAST(facts_json AS BLOB)) BETWEEN 1 AND 32768
        AND json_valid(facts_json)
        AND json_type(facts_json, '$.version') IS 'integer'
        AND json_extract(facts_json, '$.version') = 1),
    starts_at_ms INTEGER NOT NULL CHECK (starts_at_ms >= 0),
    ends_at_ms INTEGER NOT NULL CHECK (ends_at_ms >= starts_at_ms),
    updated_at_ms INTEGER NOT NULL CHECK (updated_at_ms >= ends_at_ms)
) STRICT;

CREATE INDEX remediation_contribution_recent
    ON remediation_contribution (ends_at_ms DESC, owner_key DESC);
CREATE INDEX remediation_contribution_remediation
    ON remediation_contribution (remediation_id);
"#;

/// v45 marks deliberate actions that join an existing passive attempt.
///
/// The migration does not scan old evidence. Only a later winning publication
/// can create a passive attempt after this schema is installed.
const V45: &str = r#"
ALTER TABLE remediation ADD COLUMN action_joined_at_ms INTEGER CHECK (
    action_joined_at_ms IS NULL OR action_joined_at_ms >= 0);
ALTER TABLE remediation ADD COLUMN joined_boundary_ms INTEGER CHECK (
    joined_boundary_ms IS NULL OR joined_boundary_ms >= 0);
"#;

/// v46 stores exact reasoning-setting attribution without changing shipped model attribution.
const V46: &str = r#"
ALTER TABLE session_evidence ADD COLUMN effective_reasoning_target_hash TEXT;
ALTER TABLE session_evidence ADD COLUMN effective_reasoning_scope TEXT
    CHECK (effective_reasoning_scope IN ('global', 'project'));
ALTER TABLE session_evidence ADD COLUMN effective_reasoning TEXT;
"#;

/// v47 stores the one-hour cache-write premium subset for pricing.
const V47: &str = antiburn_local::analysis::TURN_SCHEMA_V8_SQL;

/// v48 reserves typed remediation attribution fields. Existing publications
/// remain unavailable for these controls because their source data cannot be
/// reconstructed safely.
const V48: &str = r#"
ALTER TABLE session_evidence ADD COLUMN effective_config_path TEXT;
ALTER TABLE session_evidence ADD COLUMN effective_config_selector TEXT;
ALTER TABLE session_evidence ADD COLUMN effective_config_precedence_hash TEXT;
ALTER TABLE session_evidence ADD COLUMN effective_config_resource_name TEXT;
ALTER TABLE session_evidence ADD COLUMN effective_config_value_json TEXT CHECK (
    effective_config_value_json IS NULL OR json_valid(effective_config_value_json));
"#;

/// v49 retains copied prompts until their exact marker appears in a later user turn.
const V49: &str = r#"
DROP TRIGGER remediation_state_transition;
DROP INDEX remediation_dirty;
DROP INDEX remediation_scope;
DROP INDEX remediation_active_target;

CREATE TABLE remediation_v49 (
    remediation_id TEXT PRIMARY KEY NOT NULL CHECK (length(remediation_id) BETWEEN 1 AND 256),
    target_key TEXT NOT NULL CHECK (length(target_key) BETWEEN 1 AND 256),
    environment_key TEXT NOT NULL CHECK (length(environment_key) BETWEEN 1 AND 256),
    agent TEXT NOT NULL CHECK (length(agent) BETWEEN 1 AND 256),
    scope_kind TEXT NOT NULL CHECK (scope_kind IN ('global', 'project', 'session')),
    scope_key TEXT NOT NULL CHECK (length(scope_key) BETWEEN 1 AND 256),
    state TEXT NOT NULL CHECK (state IN ('reserved', 'writing', 'recoveryNeeded', 'waitingForPromptUse', 'watching', 'fixed', 'recurred')),
    dirty_revision INTEGER NOT NULL DEFAULT 1 CHECK (dirty_revision >= 1),
    evaluated_revision INTEGER NOT NULL DEFAULT 0 CHECK (evaluated_revision BETWEEN 0 AND dirty_revision),
    definition_json TEXT NOT NULL CHECK (length(CAST(definition_json AS BLOB)) BETWEEN 1 AND 32768 AND json_valid(definition_json) AND json_type(definition_json, '$.version') IS 'integer' AND json_extract(definition_json, '$.version') > 0),
    result_json TEXT NOT NULL CHECK (length(CAST(result_json AS BLOB)) BETWEEN 1 AND 32768 AND json_valid(result_json) AND json_type(result_json, '$.version') IS 'integer' AND json_extract(result_json, '$.version') > 0),
    created_at_epoch INTEGER NOT NULL CHECK (created_at_epoch >= 0),
    updated_at_epoch INTEGER NOT NULL CHECK (updated_at_epoch >= created_at_epoch),
    effective_boundary_ms INTEGER CHECK (effective_boundary_ms IS NULL OR effective_boundary_ms >= 0),
    verified_at_epoch INTEGER CHECK (verified_at_epoch IS NULL OR verified_at_epoch BETWEEN created_at_epoch AND updated_at_epoch),
    recurred_at_epoch INTEGER CHECK (recurred_at_epoch IS NULL OR recurred_at_epoch BETWEEN verified_at_epoch AND updated_at_epoch),
    origin TEXT CHECK (origin IN ('passive', 'action')),
    display_snapshot_json TEXT CHECK (display_snapshot_json IS NULL OR (length(CAST(display_snapshot_json AS BLOB)) BETWEEN 1 AND 32768 AND json_valid(display_snapshot_json) AND json_type(display_snapshot_json, '$.version') IS 'integer' AND json_extract(display_snapshot_json, '$.version') = 1)),
    verified_boundary_ms INTEGER CHECK (verified_boundary_ms IS NULL OR (verified_boundary_ms >= 0 AND effective_boundary_ms IS NOT NULL AND verified_boundary_ms >= effective_boundary_ms)),
    recurred_boundary_ms INTEGER CHECK (recurred_boundary_ms IS NULL OR (recurred_boundary_ms >= 0 AND verified_boundary_ms IS NOT NULL AND recurred_boundary_ms >= verified_boundary_ms)),
    action_joined_at_ms INTEGER CHECK (action_joined_at_ms IS NULL OR action_joined_at_ms >= 0),
    joined_boundary_ms INTEGER CHECK (joined_boundary_ms IS NULL OR joined_boundary_ms >= 0),
    CHECK ((state IN ('reserved', 'writing', 'recoveryNeeded', 'waitingForPromptUse') AND effective_boundary_ms IS NULL AND verified_at_epoch IS NULL AND recurred_at_epoch IS NULL) OR (state = 'watching' AND verified_at_epoch IS NULL AND recurred_at_epoch IS NULL) OR (state = 'fixed' AND verified_at_epoch IS NOT NULL AND recurred_at_epoch IS NULL) OR (state = 'recurred' AND verified_at_epoch IS NOT NULL AND recurred_at_epoch IS NOT NULL))
) STRICT;

INSERT INTO remediation_v49 SELECT * FROM remediation;
DROP TABLE remediation;
ALTER TABLE remediation_v49 RENAME TO remediation;

CREATE INDEX remediation_dirty ON remediation (updated_at_epoch, remediation_id) WHERE evaluated_revision < dirty_revision AND state IN ('watching', 'fixed');
CREATE INDEX remediation_scope ON remediation (environment_key, agent, scope_kind, scope_key, updated_at_epoch);
CREATE UNIQUE INDEX remediation_active_target ON remediation (environment_key, agent, target_key) WHERE state != 'recurred';
CREATE TRIGGER remediation_state_transition BEFORE UPDATE OF state ON remediation
WHEN NOT ((OLD.state = 'reserved' AND NEW.state IN ('writing', 'waitingForPromptUse', 'watching')) OR (OLD.state = 'waitingForPromptUse' AND NEW.state IN ('reserved', 'watching')) OR (OLD.state = 'watching' AND NEW.state = 'reserved') OR (OLD.state = 'writing' AND NEW.state IN ('recoveryNeeded', 'watching')) OR (OLD.state = 'recoveryNeeded' AND NEW.state IN ('recoveryNeeded', 'watching')) OR (OLD.state = 'watching' AND NEW.state IN ('watching', 'fixed')) OR (OLD.state = 'fixed' AND NEW.state IN ('fixed', 'recurred')))
BEGIN
    SELECT RAISE(ABORT, 'invalid remediation state transition');
END;
"#;

/// v50 drops the forecast cache blob. The pace and runway forecast now reads
/// [`super::Store::provider_usage_samples`], which queries the durable
/// `provider_usage_observation` table directly.
const V50: &str = r#"
DELETE FROM setting WHERE key = 'internal:liveUsageHistoryV2';
"#;

/// v51 gives each session row a persisted incarnation and replaces the
/// recency index with a four-column keyset index.
///
/// `incarnation` is assigned on insert from `session_incarnation_seq`, a
/// counter that only increases. An update keeps the value. A row inserted
/// after a delete of the same key gets a higher value. Rows that predate
/// this migration hold `0`, and the counter starts at `0`, so the first
/// allocation is `1`. Deletes and `clear_local_session_data` never touch the
/// counter.
///
/// `session_recency_keyset` orders rows by the full active-page order:
/// `COALESCE(updated_at_epoch, 0) DESC, session_id DESC, environment_key
/// DESC, agent DESC`. Its first two columns are [`V23`]'s
/// `session_recency_coalesced` prefix, so `recent_sessions` keeps its plan.
/// The old index serves no query after this and is dropped.
const V51: &str = r#"
ALTER TABLE session ADD COLUMN incarnation INTEGER NOT NULL DEFAULT 0;

CREATE TABLE session_incarnation_seq (
    id    INTEGER PRIMARY KEY CHECK (id = 1),
    value INTEGER NOT NULL CHECK (value >= 0)
) STRICT;
INSERT INTO session_incarnation_seq (id, value) VALUES (1, 0);

DROP INDEX session_recency_coalesced;
CREATE INDEX session_recency_keyset
    ON session (COALESCE(updated_at_epoch, 0) DESC, session_id DESC,
                environment_key DESC, agent DESC);
"#;

/// v56 records a provider-stated refusal on the reading that carries it.
///
/// A used figure of 100% is not a refusal. Only the provider saying it
/// refused a request is one. Codex states this on the same `rate_limits`
/// object the reading already comes from, so the observation row is where
/// it belongs.
const V56: &str = r#"
ALTER TABLE provider_usage_observation ADD COLUMN refusal_kind TEXT;

CREATE INDEX provider_usage_observation_refusal
    ON provider_usage_observation (provider, account_key, observed_at_epoch)
    WHERE refusal_kind IS NOT NULL;
"#;

/// v57 removes the allowance rollup after the Limits service replaces it.
const V57: &str = r#"
DROP TABLE IF EXISTS provider_usage_period_rollup;
"#;

/// v52 widens the factor sample and point lanes to admit a model-scoped
/// weekly lane, such as Anthropic's supplemental "Fable" window, spelled
/// `model:<slug>`. SQLite cannot alter a `CHECK` constraint in place, so both
/// tables are rebuilt: a new table with the widened check, a copy of every
/// row, a drop, and a rename, the same pattern `v8` used. Every column, the
/// `UNIQUE` constraint, and both lane indexes carry over unchanged.
///
/// The migration also deletes the learner's saved progress for
/// model-scoped periods. A missing cursor row makes the learner walk the
/// period again from its start, so a model-scoped period that the learner
/// already finished under the old, narrower check gets a fresh pass under
/// the widened one. Sample and point upserts are idempotent, so a re-walk
/// cannot duplicate a row it already wrote.
const V52: &str = r#"
CREATE TABLE provider_limit_factor_sample_v52 (
    id                  INTEGER PRIMARY KEY,
    provider            TEXT NOT NULL,
    account_key         TEXT NOT NULL,
    lane                TEXT NOT NULL CHECK (lane IN ('weekly', 'fiveHour') OR lane LIKE 'model:%'),
    kind                TEXT NOT NULL CHECK (kind IN ('delta', 'window_start', 'unattributed', 'rollout')),
    period_id           INTEGER REFERENCES provider_usage_period(id),
    from_epoch          INTEGER NOT NULL,
    to_epoch            INTEGER NOT NULL,
    from_percent        REAL NOT NULL,
    to_percent          REAL NOT NULL,
    input_usd           REAL NOT NULL,
    output_usd          REAL NOT NULL,
    cache_read_usd      REAL NOT NULL,
    cache_write_usd     REAL NOT NULL,
    turn_count          INTEGER NOT NULL,
    plan                TEXT,
    plan_tier           TEXT,
    source_id           TEXT NOT NULL,
    computed_at_epoch   INTEGER NOT NULL,
    UNIQUE (provider, account_key, lane, from_epoch, to_epoch)
) STRICT;

INSERT INTO provider_limit_factor_sample_v52 (
    id, provider, account_key, lane, kind, period_id, from_epoch, to_epoch,
    from_percent, to_percent, input_usd, output_usd, cache_read_usd,
    cache_write_usd, turn_count, plan, plan_tier, source_id, computed_at_epoch
)
SELECT id, provider, account_key, lane, kind, period_id, from_epoch, to_epoch,
       from_percent, to_percent, input_usd, output_usd, cache_read_usd,
       cache_write_usd, turn_count, plan, plan_tier, source_id, computed_at_epoch
  FROM provider_limit_factor_sample;

DROP TABLE provider_limit_factor_sample;
ALTER TABLE provider_limit_factor_sample_v52 RENAME TO provider_limit_factor_sample;

CREATE INDEX provider_limit_factor_sample_lane_recent
    ON provider_limit_factor_sample (provider, account_key, lane, to_epoch DESC);
CREATE INDEX provider_limit_factor_sample_period
    ON provider_limit_factor_sample (period_id);

CREATE TABLE provider_limit_factor_point_v52 (
    id                  INTEGER PRIMARY KEY,
    provider            TEXT NOT NULL,
    account_key         TEXT NOT NULL,
    lane                TEXT NOT NULL CHECK (lane IN ('weekly', 'fiveHour') OR lane LIKE 'model:%'),
    effective_at_epoch  INTEGER NOT NULL,
    usd_per_percent     REAL NOT NULL,
    method              TEXT NOT NULL CHECK (method IN ('delta', 'window_start')),
    sample_count        INTEGER NOT NULL,
    plan                TEXT,
    plan_tier           TEXT,
    UNIQUE (provider, account_key, lane, effective_at_epoch)
) STRICT;

INSERT INTO provider_limit_factor_point_v52 (
    id, provider, account_key, lane, effective_at_epoch, usd_per_percent,
    method, sample_count, plan, plan_tier
)
SELECT id, provider, account_key, lane, effective_at_epoch, usd_per_percent,
       method, sample_count, plan, plan_tier
  FROM provider_limit_factor_point;

DROP TABLE provider_limit_factor_point;
ALTER TABLE provider_limit_factor_point_v52 RENAME TO provider_limit_factor_point;

CREATE INDEX provider_limit_factor_point_lane_recent
    ON provider_limit_factor_point (provider, account_key, lane, effective_at_epoch DESC);

-- Forget learning progress for a model-scoped period. The old, narrower
-- check rejected every sample and point this app tried to write for such a
-- period, so its cursor row (if any) marks a walk that produced nothing. A
-- missing cursor row makes the next learning pass walk the period again
-- from its start; the widened check above now admits the writes.
DELETE FROM provider_limit_learn_cursor
 WHERE period_id IN (
    SELECT id
      FROM provider_usage_period
     WHERE window_role = 'supplemental'
       AND window_kind = 'weekly'
       AND scope_key LIKE 'model:%'
);
"#;

/// v53 adds the durable marker for `antiburn.quota_window_closed` analytics.
///
/// One row per period that has already reported its closed-window accuracy
/// event, so a period reports at most once, ever, across every future pass.
/// `period_id` is the primary key, so a second insert attempt for the same
/// period is a no-op rather than a duplicate row. The row is deleted with its
/// period, in the same retention pass that already deletes
/// `provider_limit_residual`; see
/// `provider_limit::detach_samples_pending_period_deletion_in`.
const V53: &str = r#"
CREATE TABLE quota_window_reported (
    period_id          INTEGER PRIMARY KEY REFERENCES provider_usage_period(id),
    reported_at_epoch  INTEGER NOT NULL
) STRICT;
"#;

/// v54 allows one independent passive and action attempt for a target.
const V54: &str = r#"
DROP INDEX remediation_active_target;

CREATE UNIQUE INDEX remediation_active_passive_target
    ON remediation (environment_key, agent, target_key)
    WHERE state != 'recurred' AND origin = 'passive';
CREATE UNIQUE INDEX remediation_active_action_target
    ON remediation (environment_key, agent, target_key)
    WHERE state != 'recurred' AND origin = 'action';

ALTER TABLE remediation ADD COLUMN prompt_group_id TEXT CHECK (
    prompt_group_id IS NULL OR length(prompt_group_id) BETWEEN 1 AND 256);
CREATE INDEX remediation_prompt_group
    ON remediation (prompt_group_id)
    WHERE prompt_group_id IS NOT NULL;
"#;

/// v55 scopes active remediation cycles to the complete target identity.
const V55: &str = r#"
DROP INDEX remediation_active_passive_target;
DROP INDEX remediation_active_action_target;

CREATE UNIQUE INDEX remediation_active_passive_target
    ON remediation (environment_key, agent, scope_kind, scope_key, target_key)
    WHERE state != 'recurred' AND origin = 'passive';
CREATE UNIQUE INDEX remediation_active_action_target
    ON remediation (environment_key, agent, scope_kind, scope_key, target_key)
    WHERE state != 'recurred' AND origin = 'action';
"#;

/// v58 preserves authority and native tool identities for private content parts.
const V58: &str = antiburn_local::analysis::TURN_SCHEMA_V9_SQL;

/// v59 stores one generic, revision-bound assessment state per session and
/// Burn Check. It stores derived progress and results, not source content or
/// provider request bodies. Session deletion removes the row by cascade.
const V59: &str = r#"
CREATE TABLE burn_check_assessment (
    environment_key          TEXT NOT NULL,
    agent                    TEXT NOT NULL,
    session_id               TEXT NOT NULL,
    check_id                 TEXT NOT NULL,
    incarnation              INTEGER NOT NULL,
    boundary_generation      INTEGER,
    boundary_activity_cursor TEXT,
    boundary_at_epoch        INTEGER,
    input_revision           TEXT,
    evaluator_revision       TEXT,
    source_generation        INTEGER,
    source_fingerprint       TEXT,
    published_fence          INTEGER,
    status                   TEXT NOT NULL DEFAULT 'idle'
        CHECK (status IN ('idle','queued','running','completed','failed','superseded')),
    progress_json            TEXT NOT NULL DEFAULT '{}' CHECK (json_valid(progress_json)),
    result_json              TEXT CHECK (result_json IS NULL OR json_valid(result_json)),
    result_revision          TEXT,
    request_count            INTEGER NOT NULL DEFAULT 0 CHECK (request_count >= 0),
    created_at_epoch         INTEGER NOT NULL,
    updated_at_epoch         INTEGER NOT NULL,
    next_attempt_at_epoch    INTEGER,
    lease_expires_at_epoch   INTEGER,
    last_error_category      TEXT,
    PRIMARY KEY (environment_key, agent, session_id, check_id),
    FOREIGN KEY (environment_key, agent, session_id)
      REFERENCES session (environment_key, agent, session_id) ON DELETE CASCADE
) STRICT;
CREATE INDEX burn_check_assessment_queue
    ON burn_check_assessment (status, next_attempt_at_epoch, lease_expires_at_epoch, updated_at_epoch);
CREATE INDEX burn_check_assessment_revision
    ON burn_check_assessment (environment_key, agent, session_id, check_id, input_revision);
"#;

/// v60 captures per-source turn positions at enablement independently of time.
const V60: &str = r#"
ALTER TABLE burn_check_assessment ADD COLUMN boundary_positions_json TEXT NOT NULL DEFAULT '{}'
    CHECK (json_valid(boundary_positions_json));
"#;

/// v61 makes the latest cache-hit settlement idempotent for each assessment.
const V61: &str = r#"
ALTER TABLE burn_check_assessment ADD COLUMN last_usage_cache_hit_id TEXT;
"#;

/// v62 tracks the exact explicit historical cohort shown in Settings.
const V62: &str = r#"
ALTER TABLE burn_check_assessment ADD COLUMN history_batch_epoch INTEGER;
UPDATE burn_check_assessment
   SET history_batch_epoch = boundary_at_epoch
 WHERE boundary_generation = -2;
INSERT INTO setting (key, value)
VALUES (
    'internal:jevBurnCheckHistoryBatchEpochV1',
    CAST(COALESCE((
        SELECT max(boundary_at_epoch)
          FROM burn_check_assessment
         WHERE boundary_generation = -2), 0) AS TEXT)
)
ON CONFLICT(key) DO NOTHING;
"#;

/// v63 stores normalized tool-input fields for bounded check projection.
const V63: &str = antiburn_local::analysis::TURN_SCHEMA_V10_SQL;

/// v70 replaces [`V31`]'s Insights window index with one on last activity.
///
/// The Insights cohort, denominator, resource-use, and current-findings
/// queries used to select their report window by `started_at_epoch`. They
/// now select by last activity — `COALESCE(updated_at_epoch,
/// started_at_epoch)`, falling back only when activity is unknown — so the
/// report covers the same sessions discovery does. SQLite only matches an
/// index to an expression named verbatim ([`V23`] established the same
/// pattern), so the query's `WHERE` and `ORDER BY` both name this exact
/// expression, and `session_insights_window` serves no query after this.
const V70: &str = r#"
DROP INDEX session_insights_window;
CREATE INDEX session_insights_window_activity
    ON session (environment_key, COALESCE(updated_at_epoch, started_at_epoch) DESC,
                session_id DESC);
"#;

/// v71 gives every evidence claim a fence from one shared counter.
///
/// A claim used to add one to its own row's `claim_fence`. A session that
/// is deleted or cleared and then discovered again gets a new evidence row
/// that starts at `0`, so its first claim repeated the fence of a pass that
/// started before the delete. That pass could then write turn rows into the
/// new claim's fence, renew the new claim's lease, and delete the new
/// claim's rows when it lost the publish race.
///
/// `evidence_claim_fence_seq` only increases. Deletes and
/// `clear_local_session_data` never touch it. It starts above every fence
/// stored today, so a fence a claim takes from it never matches an earlier
/// pass for any session.
const V71: &str = r#"
CREATE TABLE evidence_claim_fence_seq (
    id    INTEGER PRIMARY KEY CHECK (id = 1),
    value INTEGER NOT NULL CHECK (value >= 0)
) STRICT;
INSERT INTO evidence_claim_fence_seq (id, value)
SELECT 1, MAX(
    COALESCE((SELECT MAX(claim_fence) FROM session_evidence), 0),
    COALESCE((SELECT MAX(published_fence) FROM session_evidence), 0),
    COALESCE((SELECT MAX(claim_fence) FROM turn), 0),
    COALESCE((SELECT MAX(claim_fence) FROM session_coverage), 0),
    COALESCE((SELECT MAX(published_fence) FROM burn_check_assessment), 0)
);
"#;

/// v72 removes the `disabledAgents` entries that the retired first-run
/// onboarding seeded.
///
/// That onboarding switched off every agent with no sessions when it
/// finished. A disabled agent with no stored session hides nothing, so such
/// an entry has no visible effect and no user can have chosen it on purpose.
/// The Agents list now shows "Not found" in place of a switch for an agent
/// with no sessions, so a stale entry would also leave that agent off when
/// it appears later. An entry for an agent that has sessions can be a user's
/// choice, so it stays. The stored value is a comma-separated slug list.
const V72: &str = r#"
WITH RECURSIVE split(slug, rest) AS (
    SELECT '', value || ',' FROM setting WHERE key = 'disabledAgents'
    UNION ALL
    SELECT lower(trim(substr(rest, 1, instr(rest, ',') - 1))),
           substr(rest, instr(rest, ',') + 1)
      FROM split
     WHERE rest <> ''
)
UPDATE setting
   SET value = COALESCE((
        SELECT group_concat(slug, ',')
          FROM (SELECT DISTINCT slug
                  FROM split
                 WHERE slug <> ''
                   AND EXISTS (SELECT 1 FROM session WHERE session.agent = split.slug)
                 ORDER BY slug)
       ), '')
 WHERE key = 'disabledAgents';
"#;

/// v75 makes the next scan describe Claude sessions labelled `cli` again.
/// Earlier scans labelled every session under `~/.claude/projects` as `cli`,
/// including Claude Desktop and VS Code sessions. An empty activity cursor
/// stops the scan from reusing the old record, so the scan reads the
/// transcript head and stores the correct surface.
///
/// Routine scans read only the current window. Older rows change only in the
/// historical pass, so v75 also clears the historical pass's completion
/// marker. This made the automatic historical pass run again once.
const V75: &str = r#"
UPDATE session SET activity_cursor = ''
WHERE agent = 'claude-code' AND surface = 'cli';
UPDATE setting SET value = ''
WHERE key = 'internal:historyDoneForRetentionDays';
"#;

#[cfg(test)]
mod decision_migration_tests {
    use rusqlite::{Connection, params};

    use super::*;

    fn snapshot(connection: &Connection, table: &str) -> Vec<Vec<rusqlite::types::Value>> {
        let mut statement = connection
            .prepare(&format!("SELECT * FROM {table} ORDER BY rowid"))
            .unwrap();
        let columns = statement.column_count();
        statement
            .query_map([], |row| (0..columns).map(|index| row.get(index)).collect())
            .unwrap()
            .collect::<rusqlite::Result<_>>()
            .unwrap()
    }

    #[test]
    fn v88_preserves_accepted_evidence_progress_settings_and_usage() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("migration.sqlite");
        let connection = Connection::open(&path).unwrap();
        connection
            .pragma_update(None, "foreign_keys", true)
            .unwrap();
        for migration in &MIGRATIONS[..87] {
            connection.execute_batch(migration).unwrap();
        }
        connection.execute_batch(r#"
            INSERT INTO setting VALUES ('synthetic-saved-connection', '{"provider":"custom","revision":3,"credential":"synthetic-reference"}');
            INSERT INTO setting VALUES ('internal:burnCheckUsageLedgerV1', '{"synthetic":"preserved"}');
            INSERT INTO burn_check_activation
                (check_id, activation_scope_key, definition_revision, enabled, generation,
                 bootstrap_sequence, applied_sequence, updated_at_epoch, checkpoint_json, lifecycle_json)
                VALUES ('fixture', '{}', 'revision', 1, 1, 3, 8, 91, '{"version":1,"cursor":8}', '{"version":1}');
            INSERT INTO burn_check_observation VALUES
                ('fixture', '{}', 'observation', '["native","fixture","session"]', 8,
                 'fixture', 'native', 2, 'evidence-v2', 0, '{"payload":"exact"}');
        "#).unwrap();
        for state in ["accepted", "pending", "claimed", "dispatching", "answered"] {
            connection.execute("INSERT INTO burn_check_candidate
                (candidate_id, check_id, activation_scope_key, generation, branch_key, session_key_json,
                 trigger_position, selected_publication_head, dependencies_json, frozen_input_json, answer_json,
                 input_fingerprint, state, claim_owner, claim_fence, created_at_epoch, updated_at_epoch, preparation_json)
                VALUES (?1, 'fixture', '{}', 1, ?1, '[\"native\",\"fixture\",\"session\"]', ?2, 8,
                 '{}', '{\"frozen\":true}', '{\"choices\":[]}', 'fingerprint', ?1, 'legacy-owner', 2, 90, 91,
                 '{\"status\":\"ready\",\"profile\":\"legacy-v4\",\"input\":{\"exact\":true}}')",
                params![state, state.len() as i64]).unwrap();
            connection
                .execute(
                    "INSERT INTO burn_check_evaluation_attempt VALUES
                (?1, ?2, 1, ?3, ?4, ?5, 91)",
                    params![
                        format!("{state}:1"),
                        state,
                        if state == "dispatching" {
                            "dispatch_intent"
                        } else {
                            "settled"
                        },
                        if state == "dispatching" {
                            None
                        } else if state == "pending" {
                            Some("safe_transient")
                        } else {
                            Some("answer")
                        },
                        if state == "dispatching" {
                            None
                        } else {
                            Some("{\"legacy\":true}")
                        }
                    ],
                )
                .unwrap();
            connection
                .execute(
                    "INSERT INTO burn_check_decision_usage (attempt_id, usage_known) VALUES (?1, ?2)",
                    params![format!("{state}:1"), state != "dispatching"],
                )
                .unwrap();
        }
        connection.execute_batch(r#"
            INSERT INTO burn_check_candidate_dependency VALUES
                ('accepted', 'observation', '["native","fixture","session"]', 'fixture', 2, 'evidence-v2', 0, 'hash');
            INSERT INTO burn_check_assessment_history VALUES
                ('legacy-assessment', 'accepted', 'fixture', '{}', 1, 'accepted', 1, 'assessed',
                 '{"choices":[]}', '{"outcomes":[{"message":"original"}]}', 1, 92);
            INSERT INTO burn_check_current_status VALUES ('fixture', '{}', 'accepted', 1, 'failure', 'legacy-assessment', 1, 1, 92);
            INSERT INTO burn_check_acceptance_watermark VALUES ('fixture', '{}', 'accepted', 1, 1);
            INSERT INTO burn_check_cooldown VALUES ('fixture', '{}', 1, 'accepted', 150);
        "#).unwrap();
        let tables = [
            "setting",
            "burn_check_activation",
            "burn_check_observation",
            "burn_check_candidate_dependency",
            "burn_check_current_status",
            "burn_check_acceptance_watermark",
            "burn_check_cooldown",
            "burn_check_decision_usage",
        ];
        let before = tables.map(|table| snapshot(&connection, table));
        let accepted = connection.query_row("SELECT json_array(frozen_input_json, preparation_json, answer_json, state, created_at_epoch, updated_at_epoch) FROM burn_check_candidate WHERE candidate_id = 'accepted'", [], |row| row.get::<_, String>(0)).unwrap();
        let history = snapshot(&connection, "burn_check_assessment_history");
        let expected_attempts = connection.prepare("SELECT json_array(attempt_id, candidate_id,
            attempt_number, CASE WHEN state = 'dispatch_intent' THEN 'settled' ELSE state END,
            CASE WHEN state = 'dispatch_intent' THEN 'unknown' ELSE outcome END, response_json, updated_at_epoch)
            FROM burn_check_evaluation_attempt ORDER BY attempt_id").unwrap()
            .query_map([], |row| row.get::<_, String>(0)).unwrap().collect::<rusqlite::Result<Vec<_>>>().unwrap();
        connection.execute_batch(V88).unwrap();
        connection.pragma_update(None, "user_version", 88).unwrap();
        drop(connection);
        let connection = Connection::open(path).unwrap();
        for (table, before) in tables.into_iter().zip(before) {
            assert_eq!(snapshot(&connection, table), before, "{table}");
        }
        assert_eq!(connection.query_row("SELECT json_array(frozen_input_json, preparation_json, answer_json, state, created_at_epoch, updated_at_epoch) FROM burn_check_candidate WHERE candidate_id = 'accepted'", [], |row| row.get::<_, String>(0)).unwrap(), accepted);
        assert_eq!(
            snapshot(&connection, "burn_check_assessment_history")[0],
            history[0]
        );
        let actual_attempts = connection
            .prepare(
                "SELECT json_array(attempt_id, candidate_id,
            attempt_number, state, outcome, response_json, updated_at_epoch)
            FROM burn_check_evaluation_attempt ORDER BY attempt_id",
            )
            .unwrap()
            .query_map([], |row| row.get::<_, String>(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(actual_attempts, expected_attempts);
        let legacy: (i64, String, i64) = connection.query_row("SELECT COUNT(*), MIN(outcome), MIN(updated_at_epoch) FROM burn_check_evaluation_attempt WHERE decision_name IS NULL AND state = 'settled'", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))).unwrap();
        assert_eq!(legacy, (5, "answer".into(), 91));
        assert_eq!(connection.query_row("SELECT outcome FROM burn_check_evaluation_attempt WHERE attempt_id = 'dispatching:1'", [], |row| row.get::<_, String>(0)).unwrap(), "unknown");
        assert_eq!(
            connection
                .query_row(
                    "SELECT COUNT(*) FROM burn_check_candidate WHERE state = 'not_assessed'",
                    [],
                    |row| row.get::<_, i64>(0)
                )
                .unwrap(),
            4
        );
        for decision in ["first", "second"] {
            connection
                .execute(
                    "INSERT INTO burn_check_evaluation_attempt
                (attempt_id, candidate_id, decision_name, attempt_number, state, updated_at_epoch)
                VALUES (?1, 'pending', ?1, 1, 'dispatch_intent', 100)",
                    [decision],
                )
                .unwrap();
        }
        assert!(
            connection
                .execute(
                    "INSERT INTO burn_check_evaluation_attempt
            (attempt_id, candidate_id, decision_name, attempt_number, state, updated_at_epoch)
            VALUES ('duplicate', 'pending', 'first', 1, 'dispatch_intent', 100)",
                    []
                )
                .is_err()
        );
        assert_eq!(
            connection
                .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })
                .unwrap(),
            0
        );
    }
}

#[cfg(test)]
mod retire_setup_tests {
    use super::*;
    #[test]
    fn legacy_preferences_survive_setup_flag_removal() {
        for completed in [None, Some("false"), Some("true")] {
            for explicit in [None, Some("false"), Some("true")] {
                let connection = rusqlite::Connection::open_in_memory().unwrap();
                connection
                    .execute_batch(
                        "CREATE TABLE setting (key TEXT PRIMARY KEY, value TEXT NOT NULL);",
                    )
                    .unwrap();
                if let Some(value) = completed {
                    connection
                        .execute(
                            "INSERT INTO setting VALUES ('onboardingCompleted', ?1)",
                            [value],
                        )
                        .unwrap();
                }
                if let Some(value) = explicit {
                    for key in [
                        "analyticsEnabled",
                        "internal:liveUsageStarted",
                        "launchAtLogin",
                    ] {
                        connection
                            .execute("INSERT INTO setting VALUES (?1, ?2)", [key, value])
                            .unwrap();
                    }
                }
                connection.execute_batch(V93).unwrap();
                let value = |key: &str| -> Option<String> {
                    use rusqlite::OptionalExtension;
                    connection
                        .query_row("SELECT value FROM setting WHERE key = ?1", [key], |row| {
                            row.get(0)
                        })
                        .optional()
                        .unwrap()
                };
                assert_eq!(value("onboardingCompleted"), None);
                assert_eq!(
                    value("analyticsEnabled").as_deref(),
                    explicit.or(if completed == Some("true") {
                        Some("false")
                    } else {
                        None
                    })
                );
                assert_eq!(
                    value("internal:liveUsageStarted").as_deref(),
                    explicit.or(completed)
                );
                assert_eq!(value("launchAtLogin").as_deref(), explicit);
            }
        }
    }
}
