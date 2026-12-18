//! Compare Cloud source keys with current local bindings and accepted receipts.

use std::{
    collections::{HashMap, HashSet},
    fmt::Write,
    path::Path,
};

use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use rusqlite::{Connection, params};
use sha2::{Digest, Sha256};

use crate::{checks::SessionIdentity, search::SESSION_METADATA_COLUMNS};

/// A match must bind the exact local source, not just its provider ID.
pub(super) struct ReceiptLookup<'a> {
    connection: &'a Connection,
    workspace_id: &'a str,
    origin: &'a str,
    opencode_path: bool,
    scopes: HashMap<String, HashMap<String, Vec<String>>>,
}

impl<'a> ReceiptLookup<'a> {
    /// Older or local-only databases can have no receipts or source paths.
    pub(super) fn new(
        connection: &'a Connection,
        workspace_id: &'a str,
        origin: &'a str,
    ) -> rusqlite::Result<Option<Self>> {
        let (available, opencode_path) = connection.query_row(
            "SELECT
                (SELECT count(*) FROM sqlite_schema WHERE type='table'
                    AND name IN ('cloud_sync_service_scope', 'cloud_sync_source')) = 2
                AND (SELECT count(*) FROM pragma_table_info('session')
                    WHERE name IN ('source_kind', 'source_label','source_format')) = 3,
                (SELECT count(*) FROM pragma_table_info('session')
                    WHERE name IN ('fingerprint_source_path', 'source_format')) = 2",
            [],
            |row| Ok((row.get::<_, bool>(0)?, row.get(1)?)),
        )?;
        if !available {
            return Ok(None);
        }
        // Scope rows describe source roots. Load them once for this workspace, not per session.
        let mut statement = connection.prepare(
            "SELECT source_kind, root_path, source_scope_id FROM cloud_sync_service_scope
             WHERE destination_id=?1 AND resource_origin=?2
               AND source_kind IN ('\"claude_jsonl\"', '\"opencode_sqlite_v2\"')",
        )?;
        let mut scopes = HashMap::<String, HashMap<String, Vec<String>>>::new();
        let mut rows = statement.query(params![workspace_id, origin])?;
        while let Some(row) = rows.next()? {
            scopes
                .entry(row.get(0)?)
                .or_default()
                .entry(row.get(1)?)
                .or_default()
                .push(row.get(2)?);
        }
        Ok((!scopes.is_empty()).then_some(Self {
            connection,
            workspace_id,
            origin,
            opencode_path,
            scopes,
        }))
    }

    /// Read candidate paths with session metadata. Older indexes cannot prove an OpenCode path.
    pub(super) fn candidates(&self) -> rusqlite::Result<rusqlite::Statement<'_>> {
        let opencode = if self.opencode_path {
            "WHEN agent='opencode' AND source_kind='providerDb'
              AND source_format IN ('\"open_code_sqlite_v2\"', '\"open_code_v2_sqlite\"')
             THEN fingerprint_source_path"
        } else {
            ""
        };
        self.connection.prepare(&format!(
            "SELECT * FROM (
                 SELECT {SESSION_METADATA_COLUMNS}, CASE
                     WHEN agent='claude-code' AND source_kind='file'
                       AND source_format='\"claude_jsonl\"' THEN source_label
                     {opencode}
                 END
                 FROM session
             )
             WHERE environment_key='native' AND agent IN ('claude-code','opencode')
               AND (instr(lower(session_id), lower(?1))>0 OR instr(lower(display_title),lower(?1))>0)"
        ))
    }

    /// Check receipts only when the exact local source could match a requested Cloud key.
    pub(super) fn requested_key(
        &self,
        local: &SessionIdentity,
        path: String,
        keys: &HashSet<&str>,
    ) -> rusqlite::Result<Option<String>> {
        let id = local.session_id.as_str();
        let source = match local.agent.as_str() {
            "claude-code" if safe_capture_id(id) => claude_location(&path, id),
            "opencode"
                if !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control) =>
            {
                opencode_location(path, id)
            }
            _ => None,
        };
        let Some(source) = source else {
            return Ok(None);
        };
        let possible_match = self
            .scopes
            .get(source.kind)
            .and_then(|roots| roots.get(&source.root))
            .is_some_and(|scopes| {
                scopes.iter().any(|scope| {
                    let source_id = format!("{scope}/{}", source.native_key);
                    keys.contains(sha256_hex(&source_id).as_str())
                })
            });
        if !possible_match {
            return Ok(None);
        }
        // Check all receipts for this source. A second account can make the binding ambiguous.
        Ok(self
            .accepted_key(source)?
            .filter(|key| keys.contains(key.as_str())))
    }

    fn accepted_key(&self, source: SourceLocation) -> rusqlite::Result<Option<String>> {
        // Desktop keys accepted source identity by resource, not by its current grant.
        let mut query = self.connection.prepare_cached(
            "SELECT receipt.source_id
               FROM cloud_sync_service_scope AS scope
               JOIN cloud_sync_source AS receipt ON receipt.account_id=scope.account_id
                AND receipt.destination_id=scope.destination_id
                AND receipt.source_id=scope.source_scope_id || '/' || ?4
              WHERE scope.destination_id=?1 AND scope.resource_origin=?2
                AND scope.source_kind=?3 AND scope.root_path=?5
                AND json_extract(receipt.record_json, '$.resource_origin')=scope.resource_origin
                AND json_extract(receipt.record_json, '$.fingerprint.account_id')=scope.account_id
                AND json_extract(receipt.record_json, '$.fingerprint.destination_id')=scope.destination_id
                AND json_extract(receipt.record_json, '$.fingerprint.source_id')=receipt.source_id
                AND scope.account_id<>'' AND length(json_extract(receipt.record_json, '$.fingerprint.source_fingerprint'))=64
                AND json_extract(receipt.record_json, '$.fingerprint.source_fingerprint') NOT GLOB '*[^0-9a-f]*'
                AND json_type(receipt.record_json, '$.observation_key')='text'
                AND length(CAST(json_extract(receipt.record_json, '$.observation_key') AS BLOB))
                    BETWEEN 1 AND 4096
                AND json_extract(receipt.record_json, '$.suppressed')=0
              LIMIT 2",
        )?;
        let mut rows = query.query(params![
            self.workspace_id,
            self.origin,
            source.kind,
            source.native_key,
            source.root,
        ])?;
        let Some(row) = rows.next()? else {
            return Ok(None);
        };
        let source_id: String = row.get(0)?;
        if rows.next()?.is_some() {
            return Ok(None);
        }
        Ok(Some(sha256_hex(&source_id)))
    }
}

/// Encode source keys and redacted diagnostic fields in lowercase hex.
pub(super) fn sha256_hex(value: &str) -> String {
    let digest = Sha256::digest(value.as_bytes());
    let mut key = String::with_capacity(digest.len() * 2);
    for byte in digest {
        let _ = write!(key, "{byte:02x}");
    }
    key
}

struct SourceLocation {
    kind: &'static str,
    root: String,
    native_key: String,
}

fn claude_location(label: &str, id: &str) -> Option<SourceLocation> {
    let path = absolute_source_path(label)?;
    if path.file_stem()?.to_str()? != id || path.extension()?.to_str()? != "jsonl" {
        return None;
    }
    let parent = path.parent()?;
    if id == "audit" || parent.file_name()?.to_str()? == "subagents" {
        return None;
    }

    Some(SourceLocation {
        kind: "\"claude_jsonl\"",
        root: parent.to_str()?.into(),
        native_key: id.to_owned(),
    })
}

fn opencode_location(root: String, id: &str) -> Option<SourceLocation> {
    let native_key = opencode_key(&root, id)?;
    Some(SourceLocation {
        kind: "\"opencode_sqlite_v2\"",
        root,
        native_key,
    })
}

/// Match the provider database namespace and exact session ID in a scoped source.
pub(super) fn opencode_key(root: &str, id: &str) -> Option<String> {
    let database = absolute_source_path(root)?.file_name()?.to_str()?;
    if database.len() > 128 {
        return None;
    }
    Some(format!(
        "opencode/{}/{}",
        URL_SAFE_NO_PAD.encode(database),
        URL_SAFE_NO_PAD.encode(id)
    ))
}

fn absolute_source_path(value: &str) -> Option<&Path> {
    let path = Path::new(value);
    (value.len() <= 4096
        && !value.chars().any(char::is_control)
        && path.is_absolute()
        && !value
            .split('/')
            .any(|segment| matches!(segment, "." | "..")))
    .then_some(path)
}

/// Claude IDs and store scopes use the same bounded ASCII alphabet.
pub(super) fn safe_capture_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}
