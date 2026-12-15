-- Only macOS needs the old device number after a reboot. Attach the trigger
-- to the writer connection so it does not run on other platforms.
CREATE TEMP TRIGGER IF NOT EXISTS opencode_retain_v2_identity
BEFORE DELETE ON main.session
WHEN OLD.environment_key = 'native' AND OLD.agent = 'opencode'
 AND OLD.wsl_distro IS NULL AND OLD.source_kind = 'providerDb'
 AND OLD.source_label = 'opencode:' || OLD.session_id || ':open_code_v2_sqlite'
 AND substr(OLD.activity_cursor, 1, 22) = 'opencode-admission-v2:'
 AND EXISTS (SELECT 1 FROM opencode_v2_selection
              WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = OLD.session_id)
 AND NOT EXISTS (SELECT 1 FROM opencode_database_alias WHERE session_id = OLD.session_id)
BEGIN
    INSERT OR IGNORE INTO opencode_retained_identity
    SELECT OLD.session_id, json_extract(binding, '$[2]'), unixepoch(OLD.first_seen_at)
      FROM (SELECT CASE WHEN json_valid(substr(OLD.activity_cursor, 23))
                        THEN substr(OLD.activity_cursor, 23) END AS binding)
     WHERE json_array_length(binding) = 4
       AND json_extract(binding, '$[1]') = CASE
            WHEN substr(OLD.session_id, 1, 12) = 'opencode-db:' THEN substr(OLD.session_id, 78)
            ELSE OLD.session_id END
       AND json_extract(binding, '$[2]') GLOB '[0-9]*:[0-9]*'
       AND length(json_extract(binding, '$[2]')) <= 41;
END;
