use super::*;
use antiburn_local::analysis::SourceFormat;
use antiburn_local::discovery::{SourceStat, source_path_access};
use sha2::{Digest, Sha256};

#[cfg(any(target_os = "macos", test))]
mod macos;

pub(crate) const OPENCODE_DATABASE_CURSOR_PREFIX: &str = "opencode-admission-v2:";
const OPENCODE_DATABASE_KEY_PREFIX: &str = "opencode-db:";
const FILE_STORE_KEY_PREFIX: &str = "file-store:";

/// The database file that discovery admitted for one native OpenCode session.
/// The cursor also binds the provider's raw session ID to that file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct OpenCodeDatabaseBinding {
    pub database_path: PathBuf,
    pub file_identity: String,
}

impl OpenCodeDatabaseBinding {
    /// Read the binding only when the cursor names the expected provider session.
    pub(crate) fn from_activity_cursor(cursor: &str, session_id: &str) -> Option<Self> {
        let cursor = cursor.strip_prefix(OPENCODE_DATABASE_CURSOR_PREFIX)?;
        let (database_path, admitted_session, file_identity, scope): (
            PathBuf,
            String,
            String,
            String,
        ) = serde_json::from_str(cursor).ok()?;
        (database_path.is_absolute()
            && admitted_session == session_id
            && !file_identity.is_empty()
            && file_identity.len() <= 512
            && !scope.is_empty())
        .then_some(Self {
            database_path,
            file_identity,
        })
    }

    /// Check the recorded file identity. Run this check on a blocking worker.
    pub(crate) fn matches_file(&self) -> bool {
        if !source_path_access(&self.database_path).is_allowed() {
            return false;
        }
        std::fs::File::open(&self.database_path)
            .ok()
            .and_then(|file| SourceStat::opencode_database_identity(&file))
            .is_some_and(|identity| identity == self.file_identity)
    }

    /// Build the desktop ID for a session that has no legacy key.
    pub(crate) fn session_key(&self, native_id: &str) -> SessionKey {
        let store = serde_json::to_vec(&(&self.database_path, &self.file_identity))
            .expect("the admitted database path is serializable");
        let scope = sha256_hex(&store);
        SessionKey::new(
            "native",
            "opencode",
            format!("{OPENCODE_DATABASE_KEY_PREFIX}{scope}:{native_id}"),
        )
    }
}

impl SessionKey {
    /// Bind a native Pi or Codex ID to its admitted store root. Use this key
    /// for local indexing and use the raw ID for provider queries.
    pub(crate) fn for_file_store(&self, root: &Path) -> Self {
        let root: PathBuf = root.components().collect();
        let scope = sha256_hex(root.as_os_str().as_encoded_bytes());
        Self::new(
            self.environment_key.clone(),
            self.agent.clone(),
            format!("{FILE_STORE_KEY_PREFIX}{scope}:{}", self.session_id),
        )
    }

    /// Return the raw ID for provider queries. The desktop key still identifies
    /// the row and its dependent records.
    pub(crate) fn provider_session_id(&self) -> &str {
        self.provider_id_for(&self.session_id)
    }

    /// Decode a desktop ID for this agent and environment, including a related session.
    pub(crate) fn provider_id_for<'a>(&self, session_id: &'a str) -> &'a str {
        let prefix = match (self.environment_key.as_str(), self.agent.as_str()) {
            ("native", "opencode") => OPENCODE_DATABASE_KEY_PREFIX,
            ("native", "pi" | "codex") => FILE_STORE_KEY_PREFIX,
            _ => return session_id,
        };
        if let Some((scope, id)) = session_id
            .strip_prefix(prefix)
            .and_then(|key| key.split_once(':'))
            && scope.len() == 64
            && scope.bytes().all(|byte| byte.is_ascii_hexdigit())
            && !id.is_empty()
        {
            return id;
        }
        session_id
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

impl Store {
    /// Keep a raw ID for its exact saved file or exclusion. New profile
    /// records use store keys. An unbound default store keeps the raw ID for
    /// compatibility with native ID lookups.
    pub(crate) fn file_store_session_key(
        &self,
        raw: &SessionKey,
        path: &Path,
        root: &Path,
        default_store: bool,
    ) -> Result<Option<SessionKey>> {
        let connection = self.lock();
        let legacy: Option<(String, String)> = connection
            .query_row(
                "SELECT source_kind, source_label FROM session
                  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                 UNION ALL
                 SELECT source_kind, source_label FROM excluded_session_group
                  WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3
                 LIMIT 1",
                params![raw.environment_key, raw.agent, raw.session_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let scoped = raw.for_file_store(root);
        if let Some((kind, label)) = &legacy
            && kind == "file"
        {
            let saved_path = Path::new(label);
            if saved_path == path {
                return Ok(Some(raw.clone()));
            }
            if saved_path.starts_with(root) {
                // The old row does not prove which file owns this native ID.
                return Ok(None);
            }
        }
        let has_scoped = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM session
                 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3)
             OR EXISTS(SELECT 1 FROM excluded_session_group
                 WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3)",
            params![scoped.environment_key, scoped.agent, scoped.session_id],
            |row| row.get::<_, bool>(0),
        )?;
        if default_store && legacy.is_none() && !has_scoped {
            return Ok(Some(raw.clone()));
        }
        Ok(Some(scoped))
    }
}

#[cfg(test)]
#[path = "tests/file_store_keys_integration_tests.rs"]
mod file_store_tests;

pub(super) fn opencode_database_session_key_in(
    connection: &Connection,
    binding: &OpenCodeDatabaseBinding,
    native_id: &str,
) -> Result<SessionKey> {
    #[cfg(any(target_os = "macos", test))]
    if let Some(key) = macos::canonical_key(connection, binding, native_id)? {
        return Ok(key);
    }
    let legacy = connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_legacy_database_key
          WHERE native_id = ?1 AND database_path = ?2 AND file_identity = ?3)",
        params![
            native_id,
            binding.database_path.to_str(),
            binding.file_identity
        ],
        |row| row.get::<_, bool>(0),
    )?;
    let legacy_key = SessionKey::new("native", "opencode", native_id);
    if legacy {
        return Ok(legacy_key);
    }
    let old = connection
        .query_row(
            "SELECT source_kind, source_label, activity_cursor FROM session
          WHERE environment_key = 'native' AND agent = 'opencode' AND session_id = ?1
            AND wsl_distro IS NULL",
            [native_id],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((kind, label, cursor)) = old
        && native_opencode_sqlite_format(&legacy_key, &kind, &label).is_some()
        && OpenCodeDatabaseBinding::from_activity_cursor(&cursor, native_id).as_ref()
            == Some(binding)
    {
        return Ok(legacy_key);
    }
    Ok(binding.session_key(native_id))
}

pub(crate) const OPENCODE_V1_SOURCE_SQL: &str =
    "s.environment_key = 'native' AND s.agent = 'opencode'
    AND s.source_kind = 'providerDb' AND s.source_format = '\"open_code_sqlite_v2\"'
    AND NOT EXISTS (SELECT 1 FROM opencode_database_alias a
        WHERE a.session_id = s.session_id AND a.session_id <> a.canonical_id)";
pub(crate) const OPENCODE_V2_SOURCE_SQL: &str =
    "s.environment_key = 'native' AND s.agent = 'opencode'
    AND s.source_kind = 'providerDb' AND s.source_format = '\"open_code_v2_sqlite\"'
    AND NOT EXISTS (SELECT 1 FROM opencode_database_alias a
        WHERE a.session_id = s.session_id AND a.session_id <> a.canonical_id)
    AND s.wsl_distro IS NULL AND s.cwd IS NOT NULL AND s.cwd <> ''
    AND NOT EXISTS(SELECT 1 FROM session_relation r
      WHERE r.environment_key = s.environment_key AND r.agent = s.agent
        AND r.session_id = s.session_id AND r.kind = 'forkParent')
    AND NOT EXISTS(SELECT 1 FROM session_relation r
      WHERE r.environment_key = s.environment_key AND r.agent = s.agent
        AND r.related_id = s.session_id AND r.kind = 'subagent')";

pub(crate) const ROOT_SESSION_SQL: &str = "NOT EXISTS(SELECT 1 FROM session_relation r
    WHERE r.environment_key = s.environment_key AND r.agent = s.agent
      AND r.session_id = s.session_id AND r.kind = 'forkParent')
    AND NOT EXISTS(SELECT 1 FROM session_relation r
      WHERE r.environment_key = s.environment_key AND r.agent = s.agent
        AND r.related_id = s.session_id AND r.kind = 'subagent')";

pub(crate) const LIVE_ACTIVATION_SQL: &str = "EXISTS(SELECT 1 FROM burn_check_activation a
    WHERE a.enabled = 1
      AND json_extract(a.activation_scope_key, '$.environment') = s.environment_key
      AND json_extract(a.activation_scope_key, '$.session_cwd') = s.cwd
      AND json_extract(a.activation_scope_key, '$.run') = 'Live')";

pub(crate) fn opencode_v2_source_label(session_id: &str) -> String {
    format!("opencode:{session_id}:open_code_v2_sqlite")
}

pub(crate) fn native_opencode_sqlite_format(
    key: &SessionKey,
    source_kind: &str,
    source_label: &str,
) -> Option<SourceFormat> {
    if key.environment_key != "native" || key.agent != "opencode" || source_kind != "providerDb" {
        return None;
    }
    if source_label == format!("opencode:{}", key.session_id) {
        Some(SourceFormat::OpenCodeSqliteV1)
    } else if source_label == opencode_v2_source_label(&key.session_id) {
        Some(SourceFormat::OpenCodeSqliteV2)
    } else {
        None
    }
}

pub(super) fn stored_native_opencode_format(
    key: &SessionKey,
    source_kind: &str,
    source_label: &str,
) -> Option<SourceFormat> {
    native_opencode_sqlite_format(key, source_kind, source_label).or_else(|| {
        (key.environment_key == "native"
            && key.agent == "opencode"
            && source_kind == "inline"
            && source_label == format!("opencode:{}", key.session_id))
        .then_some(SourceFormat::OpenCodeJsonl)
    })
}

fn source_is_allowed_in(
    connection: &Connection,
    key: &SessionKey,
    source_format: Option<SourceFormat>,
) -> Result<bool> {
    if key.environment_key != "native"
        || key.agent != "opencode"
        || !matches!(
            source_format,
            Some(SourceFormat::OpenCodeSqliteV1 | SourceFormat::OpenCodeJsonl)
        )
    {
        return Ok(true);
    }
    if source_format == Some(SourceFormat::OpenCodeJsonl) {
        // Legacy fragments have no database locator. Do not use an ambiguous
        // fragment as a replacement for a session already bound to a database.
        let has_binding = connection.query_row(
            "SELECT EXISTS(SELECT 1 FROM opencode_legacy_database_key WHERE native_id = ?1)
                OR EXISTS(SELECT 1 FROM opencode_v2_selection
                    WHERE environment_key = 'native' AND agent = 'opencode'
                      AND substr(session_id, 1, 12) = 'opencode-db:'
                      AND substr(session_id, 78) = ?1)",
            [&key.session_id],
            |row| row.get::<_, bool>(0),
        )?;
        if has_binding {
            return Ok(false);
        }
    }
    Ok(!connection.query_row(
        "SELECT EXISTS(SELECT 1 FROM opencode_v2_selection
          WHERE environment_key = ?1 AND agent = ?2 AND session_id = ?3)",
        params![key.environment_key, key.agent, key.session_id],
        |row| row.get::<_, bool>(0),
    )?)
}

pub(super) fn persist_selection_in(connection: &Connection, record: &SessionRecord) -> Result<()> {
    if record.key.environment_key == "native" && record.key.agent == "opencode" {
        let binding = OpenCodeDatabaseBinding::from_activity_cursor(
            &record.activity_cursor,
            record.key.provider_session_id(),
        );
        if record.key.provider_session_id() != record.key.session_id {
            let native_id = record.key.provider_session_id();
            let binding = binding
                .as_ref()
                .context("Missing OpenCode database binding")?;
            anyhow::ensure!(
                opencode_database_session_key_in(connection, binding, native_id)? == record.key,
                "OpenCode session does not match its indexed database",
            );
        } else {
            let legacy = connection
                .query_row(
                    "SELECT database_path, file_identity FROM opencode_legacy_database_key
                  WHERE native_id = ?1",
                    [&record.key.session_id],
                    |row| {
                        Ok(OpenCodeDatabaseBinding {
                            database_path: row.get::<_, String>(0)?.into(),
                            file_identity: row.get(1)?,
                        })
                    },
                )
                .optional()?;
            anyhow::ensure!(
                legacy.is_none() || legacy == binding,
                "OpenCode session does not match its legacy database",
            );
        }
    }
    anyhow::ensure!(
        source_is_allowed_in(
            connection,
            &record.key,
            stored_native_opencode_format(&record.key, &record.source_kind, &record.source_label)
        )?,
        "OpenCode V2 selection excludes the retained V1 source"
    );
    if native_opencode_sqlite_format(&record.key, &record.source_kind, &record.source_label)
        == Some(SourceFormat::OpenCodeSqliteV2)
    {
        connection.execute(
            "INSERT INTO opencode_v2_selection (environment_key, agent, session_id)
             VALUES (?1, ?2, ?3) ON CONFLICT DO NOTHING",
            params![
                record.key.environment_key,
                record.key.agent,
                record.key.session_id
            ],
        )?;
    }
    Ok(())
}

impl Store {
    /// Resolve a native OpenCode ID within its admitted database.
    pub(crate) fn opencode_database_session_key(
        &self,
        binding: &OpenCodeDatabaseBinding,
        native_id: &str,
    ) -> Result<SessionKey> {
        #[cfg(target_os = "macos")]
        macos::reconcile(self, binding, native_id)?;
        opencode_database_session_key_in(&self.lock(), binding, native_id)
    }

    pub(crate) fn session_source_is_allowed(
        &self,
        key: &SessionKey,
        source_format: SourceFormat,
    ) -> Result<bool> {
        source_is_allowed_in(&self.lock(), key, Some(source_format))
    }
}

#[cfg(test)]
#[path = "selected_source_tests.rs"]
mod tests;
