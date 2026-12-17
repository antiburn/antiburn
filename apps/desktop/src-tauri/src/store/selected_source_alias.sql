-- Keep the original session keys and their dependent history. A stable
-- database key selects one of the old keys for future writes.
CREATE TABLE IF NOT EXISTS opencode_database_alias (
    session_id TEXT PRIMARY KEY,
    stable_id TEXT NOT NULL,
    canonical_id TEXT NOT NULL
) STRICT;
CREATE UNIQUE INDEX IF NOT EXISTS opencode_database_canonical
    ON opencode_database_alias(stable_id) WHERE session_id = canonical_id;

-- Only a live canonical V2 row can prove its previous locator and incarnation.
CREATE TABLE IF NOT EXISTS opencode_previous_locator (
    session_id TEXT PRIMARY KEY REFERENCES opencode_database_alias(session_id) ON DELETE CASCADE,
    incarnation INTEGER NOT NULL,
    file_identity TEXT NOT NULL
) STRICT;

CREATE INDEX IF NOT EXISTS opencode_session_native_id
    ON session(substr(session_id, 78))
    WHERE environment_key = 'native' AND agent = 'opencode'
      AND substr(session_id, 1, 12) = 'opencode-db:';

-- Retention can run before the first scan after upgrade. The V2 selection
-- already keeps its key. Keep only the file proof needed to verify that key.
CREATE TABLE IF NOT EXISTS opencode_retained_identity (
    session_id TEXT PRIMARY KEY,
    file_identity TEXT NOT NULL,
    first_seen_epoch INTEGER NOT NULL
) STRICT;

CREATE VIEW IF NOT EXISTS current_session AS
SELECT s.* FROM session s
 WHERE s.environment_key <> 'native' OR s.agent <> 'opencode'
    OR NOT EXISTS (
        SELECT 1 FROM opencode_database_alias a
         WHERE a.session_id = s.session_id AND a.session_id <> a.canonical_id
    );
