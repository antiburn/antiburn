//! Keep desktop keys when macOS assigns a different device number at boot.

use super::*;

pub(super) fn canonical_key(
    connection: &Connection,
    binding: &OpenCodeDatabaseBinding,
    native_id: &str,
) -> Result<Option<SessionKey>> {
    if !binding.file_identity.starts_with("mac-volume:") {
        return Ok(None);
    }
    let stable = binding.session_key(native_id);
    Ok(connection
        .query_row(
            "SELECT canonical_id FROM opencode_database_alias
              WHERE stable_id = ?1 AND session_id = canonical_id",
            [stable.session_id],
            |row| {
                Ok(SessionKey::new(
                    "native",
                    "opencode",
                    row.get::<_, String>(0)?,
                ))
            },
        )
        .optional()?)
}

// SQLite otherwise prefers the primary key prefix and scans all OpenCode
// sessions for every admission, including keys that never needed an alias.
const HAS_HISTORY: &str = "SELECT NOT EXISTS (SELECT 1 FROM opencode_database_alias
          WHERE stable_id = ?2 AND session_id = canonical_id)
          AND (EXISTS (SELECT 1 FROM session
                 WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?1)
            OR EXISTS (SELECT 1 FROM session INDEXED BY opencode_session_native_id
                 WHERE environment_key = 'native' AND agent = 'opencode'
                   AND substr(session_id, 1, 12) = 'opencode-db:'
                   AND substr(session_id, 78) = ?1 AND session_id <> ?2)
            OR EXISTS (SELECT 1 FROM opencode_v2_selection
                 WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?1)
            OR EXISTS (SELECT 1 FROM opencode_v2_selection INDEXED BY opencode_v2_selection_native_id
                 WHERE environment_key = 'native' AND agent = 'opencode'
                   AND substr(session_id, 1, 12) = 'opencode-db:'
                   AND substr(session_id, 78) = ?1 AND session_id <> ?2))";

/// Legacy cursors contain no volume UUID. Only accept a changed device on the
/// startup data volume. A removable volume can take another volume's mount path.
#[cfg(target_os = "macos")]
pub(super) fn reconcile(
    store: &Store,
    binding: &OpenCodeDatabaseBinding,
    native_id: &str,
) -> Result<()> {
    use std::os::unix::fs::MetadataExt;
    if !binding.file_identity.starts_with("mac-volume:") {
        return Ok(());
    }
    let has_history: bool = store.lock().prepare_cached(HAS_HISTORY)?.query_row(
        params![native_id, binding.session_key(native_id).session_id],
        |row| row.get(0),
    )?;
    if !has_history || !source_path_access(&binding.database_path).is_allowed() {
        return Ok(());
    }
    let file = std::fs::File::open(&binding.database_path)?;
    anyhow::ensure!(
        SourceStat::opencode_database_identity(&file).as_ref() == Some(&binding.file_identity),
        "OpenCode database changed during admission"
    );
    let metadata = file.metadata()?;
    let Ok(created) = metadata.created() else {
        return Ok(());
    };
    let Ok(created) = created.duration_since(std::time::UNIX_EPOCH) else {
        return Ok(());
    };
    let startup =
        std::fs::metadata("/System/Volumes/Data").is_ok_and(|data| data.dev() == metadata.dev());
    let file = LegacyFile {
        device: metadata.dev(),
        inode: metadata.ino(),
        created: created.as_secs(),
        startup,
    };
    let mut connection = store.lock();
    let tx = connection.transaction()?;
    bind_history(&tx, binding, native_id, file)?;
    tx.commit()?;
    Ok(())
}

struct LegacyFile {
    device: u64,
    inode: u64,
    created: u64,
    startup: bool,
}

impl LegacyFile {
    fn matches(&self, identity: &str) -> bool {
        let Some((device, inode)) = identity.split_once(':') else {
            return false;
        };
        let Ok(device) = device.parse::<u64>() else {
            return false;
        };
        (device == self.device || self.startup) && inode.parse::<u64>() == Ok(self.inode)
    }
}

/// A selection from before this migration has only its key. Verify it with
/// the exact current device and inode unless retention saved an older proof.
fn retained_selections(
    connection: &Connection,
    binding: &OpenCodeDatabaseBinding,
    native_id: &str,
    file: &LegacyFile,
) -> Result<Vec<String>> {
    let mut query = connection.prepare_cached(
        "WITH ids(id) AS (
            SELECT session_id FROM opencode_v2_selection
             WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?1
            UNION ALL
            SELECT session_id FROM opencode_v2_selection INDEXED BY opencode_v2_selection_native_id
             WHERE environment_key = 'native' AND agent = 'opencode'
               AND substr(session_id, 1, 12) = 'opencode-db:' AND substr(session_id, 78) = ?1
         )
         SELECT id, r.file_identity, r.first_seen_epoch
           FROM ids LEFT JOIN opencode_retained_identity r ON r.session_id = id
          WHERE NOT EXISTS (SELECT 1 FROM session
            WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = id)
            AND NOT EXISTS (SELECT 1 FROM opencode_database_alias WHERE session_id = id)
          ORDER BY id",
    )?;
    let mut rows = query.query([native_id])?;
    let mut retained = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let identity = match row.get::<_, Option<String>>(1)? {
            Some(identity) if file.matches(&identity) && row.get::<_, u64>(2)? >= file.created => {
                identity
            }
            Some(_) => continue,
            None => format!("{}:{}", file.device, file.inode),
        };
        let old = OpenCodeDatabaseBinding {
            database_path: binding.database_path.clone(),
            file_identity: identity,
        };
        let matches = if id == native_id {
            connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM opencode_legacy_database_key
                  WHERE native_id = ?1 AND database_path = ?2 AND file_identity = ?3)",
                params![native_id, old.database_path.to_str(), old.file_identity],
                |row| row.get::<_, bool>(0),
            )?
        } else {
            old.session_key(native_id).session_id == id
        };
        if matches {
            retained.push(id);
        }
    }
    Ok(retained)
}

/// Check both the cursor and its key before accepting an old session.
fn live_candidates(
    connection: &Connection,
    binding: &OpenCodeDatabaseBinding,
    native_id: &str,
    file: &LegacyFile,
    stable: &SessionKey,
) -> Result<Vec<String>> {
    let mut statement = connection.prepare_cached(
        "WITH ids(id) AS (
            SELECT ?1 UNION ALL
            SELECT session_id FROM session INDEXED BY opencode_session_native_id
             WHERE environment_key = 'native' AND agent = 'opencode'
               AND substr(session_id, 1, 12) = 'opencode-db:'
               AND substr(session_id, 78) = ?1
         )
         SELECT s.session_id, s.source_label, s.activity_cursor
           FROM ids CROSS JOIN session s ON s.session_id = ids.id
          WHERE s.environment_key = 'native' AND s.agent = 'opencode'
            AND s.wsl_distro IS NULL AND s.source_kind = 'providerDb'
            AND unixepoch(s.first_seen_at) >= ?2
            AND NOT EXISTS (SELECT 1 FROM opencode_database_alias a WHERE a.session_id = s.session_id)
          ORDER BY s.source_label = 'opencode:' || s.session_id || ':open_code_v2_sqlite' DESC,
                   s.session_id = ?3 DESC,
                   s.updated_at_epoch DESC, s.last_seen_at DESC, s.session_id",
    )?;
    let mut rows = statement.query(params![native_id, file.created, stable.session_id])?;
    let mut candidates = Vec::new();
    while let Some(row) = rows.next()? {
        let key = SessionKey::new("native", "opencode", row.get::<_, String>(0)?);
        let label: String = row.get(1)?;
        let cursor: String = row.get(2)?;
        let Some(old) = OpenCodeDatabaseBinding::from_activity_cursor(&cursor, native_id) else {
            continue;
        };
        if native_opencode_sqlite_format(&key, "providerDb", &label).is_none()
            || old.database_path != binding.database_path
            || (old != *binding && !file.matches(&old.file_identity))
        {
            continue;
        }
        if key.session_id == native_id {
            let conflict = connection.query_row(
                "SELECT EXISTS(SELECT 1 FROM opencode_legacy_database_key
                  WHERE native_id = ?1 AND (database_path <> ?2 OR file_identity <> ?3))",
                params![native_id, old.database_path.to_str(), old.file_identity],
                |row| row.get::<_, bool>(0),
            )?;
            if conflict {
                continue;
            }
        } else if old.session_key(native_id) != key {
            continue;
        }
        candidates.push(key.session_id);
    }
    Ok(candidates)
}

/// Record aliases in one transaction. Prefer an existing V2 row. Each prior
/// key retains its own evidence and checks.
fn bind_history(
    connection: &Connection,
    binding: &OpenCodeDatabaseBinding,
    native_id: &str,
    file: LegacyFile,
) -> Result<()> {
    if canonical_key(connection, binding, native_id)?.is_some() {
        return Ok(());
    }
    let stable = binding.session_key(native_id);
    let mut candidates = live_candidates(connection, binding, native_id, &file, &stable)?;
    candidates.extend(retained_selections(connection, binding, native_id, &file)?);
    let Some(canonical) = candidates.first() else {
        return Ok(());
    };
    if candidates.len() == 1 && canonical == &stable.session_id {
        return Ok(());
    }
    if canonical == native_id {
        connection.execute(
            "INSERT INTO opencode_legacy_database_key VALUES (?1, ?2, ?3)
             ON CONFLICT(native_id) DO UPDATE SET file_identity = excluded.file_identity",
            params![
                native_id,
                binding.database_path.to_str(),
                binding.file_identity
            ],
        )?;
    }
    for id in &candidates {
        connection.execute(
            "INSERT INTO opencode_database_alias VALUES (?1, ?2, ?3)",
            params![id, stable.session_id, canonical],
        )?;
        connection.execute(
            "INSERT OR IGNORE INTO opencode_v2_selection
             SELECT 'native', 'opencode', ?1 FROM opencode_v2_selection
              WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?2",
            params![canonical, id],
        )?;
        connection.execute(
            "DELETE FROM opencode_retained_identity WHERE session_id = ?1",
            [id],
        )?;
    }
    // Read the verified row before the next scan replaces its cursor. A retained
    // selection without a live session cannot prove a receipt's incarnation.
    connection.execute(
        "INSERT INTO opencode_previous_locator (session_id, incarnation, file_identity)
         SELECT session_id, incarnation, json_extract(substr(activity_cursor, 23), '$[2]')
           FROM session
          WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?1
            AND source_kind = 'providerDb' AND source_label = ?2 AND wsl_distro IS NULL
            AND json_extract(substr(activity_cursor, 23), '$[2]') <> ?3",
        params![
            canonical,
            opencode_v2_source_label(canonical),
            binding.file_identity
        ],
    )?;
    // A parent can arrive before its child. Its relation then names the new
    // stable key even when the child already has an older desktop key.
    for id in candidates.iter().chain([&stable.session_id]) {
        if id != canonical {
            redirect_relations(connection, binding, &file, id, canonical)?;
        }
    }
    Ok(())
}

/// Move only edges owned by the same database. If the parent already points
/// to the canonical row, keep that edge and remove the redundant one.
fn redirect_relations(
    connection: &Connection,
    binding: &OpenCodeDatabaseBinding,
    file: &LegacyFile,
    old_id: &str,
    canonical: &str,
) -> Result<()> {
    let mut query = connection.prepare_cached(
        "SELECT DISTINCT s.session_id, s.activity_cursor, s.source_label, unixepoch(s.first_seen_at)
           FROM session_relation r INDEXED BY session_relation_related
           CROSS JOIN session s USING(environment_key, agent, session_id)
          WHERE r.environment_key = 'native' AND r.agent = 'opencode' AND r.related_id = ?1
            AND s.source_kind = 'providerDb' AND s.wsl_distro IS NULL",
    )?;
    let parents = query
        .query_map([old_id], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, Option<i64>>(3)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for (id, cursor, label, first_seen) in parents {
        let parent = SessionKey::new("native", "opencode", id);
        let native_id = parent.provider_session_id();
        let Some(owner) = OpenCodeDatabaseBinding::from_activity_cursor(&cursor, native_id) else {
            continue;
        };
        if native_opencode_sqlite_format(&parent, "providerDb", &label).is_none()
            || owner.database_path != binding.database_path
            || (owner != *binding
                && !(file.matches(&owner.file_identity)
                    && first_seen
                        .and_then(|t| u64::try_from(t).ok())
                        .is_some_and(|t| t >= file.created)))
            || opencode_database_session_key_in(connection, &owner, native_id)? != parent
        {
            continue;
        }
        connection.execute(
            "UPDATE OR IGNORE session_relation SET related_id = ?1
              WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?2 AND related_id = ?3",
            params![canonical, parent.session_id, old_id],
        )?;
        connection.execute(
            "DELETE FROM session_relation AS r
              WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?2 AND related_id = ?3
                AND EXISTS (SELECT 1 FROM session_relation c WHERE c.environment_key = r.environment_key
                  AND c.agent = r.agent AND c.session_id = r.session_id AND c.kind = r.kind AND c.related_id = ?1)",
            params![canonical, parent.session_id, old_id],
        )?;
    }
    Ok(())
}

#[cfg(test)]
#[path = "../tests/opencode_alias_integration_tests.rs"]
mod tests;
