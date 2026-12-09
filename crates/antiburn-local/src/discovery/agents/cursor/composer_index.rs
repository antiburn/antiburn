//! Read bounded identity and activity pages from the shared GUI composer index.

use std::io::Read;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    AgentKind, CursorDiscoveredSession, CursorSourcePriority, ForkObservation,
    MAX_CURSOR_STORE_VALUE_BYTES, SessionLog, SessionSource, WorkspaceComposerHead,
    build_desktop_cursor_session_content, is_safe_session_id, normalize_cursor_workspace_path,
    open_sqlite_readonly, sqlite_table_exists,
};
use crate::discovery::agents::opencode::{database_identity_at_path, verify_database_identity};

const MAX_COMPOSER_PAGE: usize = 64;
const MAX_ID_BYTES: usize = 128;

/// Resume a sweep in the same Cursor global database and activity window.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ComposerCheckpoint {
    path: PathBuf,
    identity: String,
    cutoff_ms: i64,
    after: String,
    upper: String,
}

/// The index names one composer and workspace. Read the workspace and composer
/// source before treating this metadata as a transcript.
#[derive(Debug)]
pub struct ComposerLocator {
    pub composer_id: String,
    pub workspace_id: String,
    pub last_updated_at_ms: i64,
    pub is_subagent: Option<bool>,
}

/// One index page. Empty pages can have a continuation when rows were skipped.
pub struct ComposerIndexPage {
    pub locators: Vec<ComposerLocator>,
    pub next: Option<ComposerCheckpoint>,
}

/// Read one page from a Cursor `User/globalStorage/state.vscdb` database.
/// A fresh sweep includes rows inserted before the saved key.
pub async fn read_composer_index_page(
    path: PathBuf,
    cutoff_ms: i64,
    limit: usize,
    checkpoint: Option<ComposerCheckpoint>,
) -> Result<ComposerIndexPage, &'static str> {
    tokio::task::spawn_blocking(move || {
        let identity = database_identity_at_path(&path).ok_or("database_identity")?;
        let conn = open_sqlite_readonly(&path).map_err(|_| "open")?;
        read(&conn, &path, identity, cutoff_ms, limit, checkpoint)
    })
    .await
    .map_err(|_| "database_worker")?
}

fn read(
    conn: &Connection,
    path: &Path,
    identity: String,
    cutoff_ms: i64,
    limit: usize,
    checkpoint: Option<ComposerCheckpoint>,
) -> Result<ComposerIndexPage, &'static str> {
    verify_database_identity(conn, &identity).ok_or("database_identity")?;
    let snapshot = conn.unchecked_transaction().map_err(|_| "snapshot")?;
    if !has_composer_id_index(&snapshot).map_err(|_| "composer_index_schema")? {
        return Err("composer_index_schema");
    }
    let mut cursor = match checkpoint {
        Some(cursor)
            if cursor.path == path
                && cursor.identity == identity
                && cursor.cutoff_ms == cutoff_ms
                && cursor.after.len() <= MAX_ID_BYTES
                && cursor.upper.len() <= MAX_ID_BYTES
                && cursor.after < cursor.upper =>
        {
            cursor
        }
        Some(_) => return Err("database_checkpoint_changed"),
        None => {
            let frontier: Option<String> = snapshot
                .query_row(
                    "SELECT (SELECT CASE WHEN length(CAST(composerId AS BLOB)) <= 128
                                         THEN composerId END FROM composerHeaders
                              ORDER BY composerId COLLATE BINARY DESC LIMIT 1)",
                    [],
                    |row| row.get(0),
                )
                .map_err(|_| "composer_index_frontier")?;
            let Some(upper) = frontier else {
                return Ok(ComposerIndexPage {
                    locators: Vec::new(),
                    next: None,
                });
            };
            ComposerCheckpoint {
                path: path.to_path_buf(),
                identity: identity.clone(),
                cutoff_ms,
                after: String::new(),
                upper,
            }
        }
    };
    let mut statement = snapshot.prepare(
        "SELECT CASE WHEN length(CAST(composerId AS BLOB)) <= 128 THEN composerId END,
                CASE WHEN length(CAST(workspaceId AS BLOB)) <= 128 THEN workspaceId END,
                MAX(COALESCE(lastUpdatedAt, 0), COALESCE(createdAt, 0)), isSubagent
           FROM composerHeaders WHERE composerId COLLATE BINARY > ?1 AND composerId COLLATE BINARY <= ?2
          ORDER BY composerId COLLATE BINARY LIMIT ?3",
    ).map_err(|_| "composer_index_query")?;
    let limit = limit.clamp(1, MAX_COMPOSER_PAGE);
    let mut rows = statement
        .query(params![cursor.after, cursor.upper, limit])
        .map_err(|_| "composer_index_query")?;
    let mut count = 0;
    let mut locators = Vec::new();
    while let Some(row) = rows.next().map_err(|_| "composer_index_read")? {
        let composer_id = row.get::<_, String>(0).map_err(|_| "composer_index_key")?;
        cursor.after = composer_id.clone();
        count += 1;
        let (Some(workspace_id), Ok(last_updated_at_ms)) = (
            row.get::<_, Option<String>>(1).ok().flatten(),
            row.get::<_, i64>(2),
        ) else {
            continue;
        };
        if valid_id(&composer_id) && valid_id(&workspace_id) && last_updated_at_ms >= cutoff_ms {
            locators.push(ComposerLocator {
                composer_id,
                workspace_id,
                last_updated_at_ms,
                is_subagent: row.get::<_, Option<bool>>(3).ok().flatten(),
            });
        }
    }
    verify_database_identity(conn, &identity).ok_or("database_identity")?;
    let next = (count == limit && cursor.after < cursor.upper).then_some(cursor);
    Ok(ComposerIndexPage { locators, next })
}

fn valid_id(id: &str) -> bool {
    id.len() <= MAX_ID_BYTES && is_safe_session_id(id)
}

fn has_composer_id_index(conn: &Connection) -> rusqlite::Result<bool> {
    conn.query_row(
        "SELECT EXISTS(
             SELECT 1 FROM pragma_index_list('composerHeaders') AS indexes
             WHERE indexes.\"unique\" = 1 AND indexes.partial = 0
               AND (SELECT count(*) FROM pragma_index_xinfo(indexes.name) WHERE key = 1) = 1
               AND EXISTS(SELECT 1 FROM pragma_index_xinfo(indexes.name)
                          WHERE key = 1 AND name = 'composerId' AND coll = 'BINARY')
         )",
        [],
        |row| row.get(0),
    )
}

pub(super) fn parse_workspace_json_path(content: &str) -> Option<String> {
    let value = serde_json::from_str::<Value>(content).ok()?;
    value
        .get("folder")
        .or_else(|| value.get("path"))
        .and_then(Value::as_str)
        .map(normalize_cursor_workspace_path)
}

pub(super) fn cursor_workspace(path: &Path) -> Option<(Connection, Option<String>)> {
    let database = open_sqlite_readonly(&path.join("state.vscdb")).ok()?;
    let file = crate::discovery::source_fs::open(path.join("workspace.json")).ok()?;
    let mut text = String::new();
    const MAX_WORKSPACE_FILE_BYTES: usize = 64 * 1024;
    file.take((MAX_WORKSPACE_FILE_BYTES + 1) as u64)
        .read_to_string(&mut text)
        .ok()?;
    let cwd = (text.len() <= MAX_WORKSPACE_FILE_BYTES)
        .then(|| parse_workspace_json_path(&text))
        .flatten();
    Some((database, cwd))
}

pub(super) fn query_indexed_composers(
    global: &Connection,
    global_path: &Path,
    workspace_root: &Path,
    cutoff_ms: i64,
) -> Vec<CursorDiscoveredSession> {
    let Some(identity) = database_identity_at_path(global_path) else {
        return Vec::new();
    };
    if !sqlite_table_exists(global, "composerHeaders") {
        return Vec::new();
    }
    let mut logs = Vec::new();
    let mut next = None;
    loop {
        let page = match read(
            global,
            global_path,
            identity.clone(),
            cutoff_ms,
            MAX_COMPOSER_PAGE,
            next,
        ) {
            Ok(page) => page,
            Err(stage) => {
                tracing::warn!(event = "cursor_composer_index_failed", stage);
                break;
            }
        };
        for locator in page.locators {
            let workspace = workspace_root.join(&locator.workspace_id);
            let Some((_workspace, cwd)) = cursor_workspace(&workspace) else {
                continue;
            };
            let composer = WorkspaceComposerHead {
                composer_id: locator.composer_id,
                last_updated_at: locator.last_updated_at_ms,
                is_subagent: locator.is_subagent,
            };
            logs.extend(desktop_composer_candidate(
                global,
                &composer,
                &locator.workspace_id,
                cwd.as_deref(),
                None,
                true,
            ));
        }
        next = page.next;
        if next.is_none() {
            break;
        }
    }
    logs
}

/// Keep missing index rows separate from rows that lack a workspace.
pub(super) fn indexed_composer_workspace(
    global: &Connection,
    composer_id: &str,
) -> Option<Option<String>> {
    global
        .prepare_cached(
            "SELECT CASE WHEN length(CAST(workspaceId AS BLOB)) <= 128 THEN workspaceId END
               FROM composerHeaders WHERE composerId = ?1",
        )
        .ok()?
        .query_row([composer_id], |row| row.get(0))
        .ok()
}

pub(super) fn desktop_composer_candidate(
    global: &Connection,
    composer: &WorkspaceComposerHead,
    workspace_id: &str,
    cwd: Option<&str>,
    fork_observation: Option<&ForkObservation>,
    indexed: bool,
) -> Option<CursorDiscoveredSession> {
    let composer_id = &composer.composer_id;
    let content = build_desktop_cursor_session_content(
        global,
        composer_id,
        cwd,
        fork_observation,
        Some((workspace_id, indexed)),
    )?;
    Some(CursorDiscoveredSession {
        canonical_id: Some(composer_id.clone()),
        workspace_hint: cwd.map(str::to_owned),
        content_len: content.len(),
        priority: CursorSourcePriority::DesktopComposer,
        log: SessionLog {
            environment: Default::default(),
            agent_type: AgentKind::Cursor,
            source: SessionSource::Inline {
                label: format!("cursor-desktop:{workspace_id}:{composer_id}"),
                content,
                source_format: None,
            },
            updated_at: Some(composer.last_updated_at / 1000),
        },
    })
}

/// Read the clock from the source row when the workspace list contains only IDs.
pub(super) fn fetch_composer_last_updated_at_ms(
    global: &Connection,
    composer_id: &str,
) -> Option<i64> {
    let raw = cursor_kv_text(
        global,
        "cursorDiskKV",
        &format!("composerData:{composer_id}"),
    )?;
    let value = serde_json::from_str::<Value>(&raw).ok()?;
    value
        .get("lastUpdatedAt")
        .and_then(Value::as_i64)
        .or_else(|| value.get("createdAt").and_then(Value::as_i64))
}

/// Read at most one bounded UTF-8 value from a known Cursor key/value table.
pub(super) fn cursor_kv_text(conn: &Connection, table: &str, key: &str) -> Option<String> {
    let sql = format!(
        "SELECT CASE WHEN length(CAST(value AS BLOB)) <= ?2 THEN CAST(value AS TEXT) END
           FROM {table} WHERE key = ?1 LIMIT 2"
    );
    let mut statement = conn.prepare_cached(&sql).ok()?;
    let mut rows = statement
        .query(params![key, MAX_CURSOR_STORE_VALUE_BYTES])
        .ok()?;
    let value = rows.next().ok()??.get::<_, Option<String>>(0).ok()??;
    rows.next().ok()?.is_none().then_some(value)
}
