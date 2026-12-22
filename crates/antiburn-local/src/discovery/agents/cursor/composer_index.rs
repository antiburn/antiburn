//! Read bounded identity and activity pages from the shared GUI composer index.

use std::collections::HashSet;
use std::io::Read;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{
    AgentKind, CursorDiscoveredSession, CursorSourcePriority, DiscoveryBatch,
    DuplicateForkDetector, ForkObservation, MAX_CURSOR_STORE_VALUE_BYTES, ProjectAccessSnapshot,
    SessionLog, SessionSource, WorkspaceComposerHead, app_config_dir_in,
    build_desktop_cursor_session_content, cursor_discovered_key, cursor_duplicate_observation,
    cursor_role_for_value, discover_cursor_cli_and_legacy, extract_cursor_bubble_text,
    is_safe_session_id, merge_cursor_candidate_metadata, normalize_cursor_workspace_path,
    open_sqlite_readonly, sqlite_table_exists, visit_cursor_desktop_sessions,
};
use crate::discovery::agents::opencode::{database_identity_at_path, verify_database_identity};

const MAX_COMPOSER_PAGE: usize = 64;
const MAX_ID_BYTES: usize = 128;

/// Resume a sweep in the same Cursor global database and activity window.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct ComposerCheckpoint {
    path: PathBuf,
    identity: String,
    schema_version: i64,
    cutoff_ms: i64,
    after: Option<i64>,
    upper: i64,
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
/// A fresh sweep includes rows added after the previous row range was set.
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
    let schema_version = snapshot
        .query_row("PRAGMA schema_version", [], |row| row.get(0))
        .map_err(|_| "composer_index_schema")?;
    let mut cursor = match checkpoint {
        Some(cursor)
            if cursor.path == path
                && cursor.identity == identity
                && cursor.schema_version == schema_version
                && cursor.cutoff_ms == cutoff_ms
                && cursor.after.is_some_and(|after| after < cursor.upper) =>
        {
            cursor
        }
        Some(_) => return Err("database_checkpoint_changed"),
        None => {
            let frontier: Option<i64> = snapshot
                .query_row("SELECT max(rowid) FROM composerHeaders", [], |row| {
                    row.get(0)
                })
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
                schema_version,
                cutoff_ms,
                after: None,
                upper,
            }
        }
    };
    // Advance past invalid IDs without retaining them in the checkpoint.
    let seek = if cursor.after.is_some() {
        "AND rowid > ?2"
    } else {
        "AND ?2 IS NULL"
    };
    let mut statement = snapshot
        .prepare(&format!(
            "SELECT rowid, CASE WHEN octet_length(composerId) <= 128 THEN composerId END,
                CASE WHEN octet_length(workspaceId) <= 128 THEN workspaceId END,
                MAX(COALESCE(lastUpdatedAt, 0), COALESCE(createdAt, 0)), isSubagent
           FROM composerHeaders WHERE rowid <= ?1 {seek} ORDER BY rowid LIMIT ?3",
        ))
        .map_err(|_| "composer_index_query")?;
    let limit = limit.clamp(1, MAX_COMPOSER_PAGE);
    let mut rows = statement
        .query(params![cursor.upper, cursor.after, limit])
        .map_err(|_| "composer_index_query")?;
    let mut count = 0;
    let mut locators = Vec::new();
    while let Some(row) = rows.next().map_err(|_| "composer_index_read")? {
        cursor.after = Some(row.get::<_, i64>(0).map_err(|_| "composer_index_key")?);
        count += 1;
        let (Some(composer_id), Some(workspace_id), Ok(last_updated_at_ms)) = (
            row.get::<_, Option<String>>(1).ok().flatten(),
            row.get::<_, Option<String>>(2).ok().flatten(),
            row.get::<_, i64>(3),
        ) else {
            continue;
        };
        if valid_id(&composer_id) && valid_id(&workspace_id) && last_updated_at_ms >= cutoff_ms {
            locators.push(ComposerLocator {
                composer_id,
                workspace_id,
                last_updated_at_ms,
                is_subagent: row.get::<_, Option<bool>>(4).ok().flatten(),
            });
        }
    }
    verify_database_identity(conn, &identity).ok_or("database_identity")?;
    let next = (count == limit && cursor.after.is_some_and(|after| after < cursor.upper))
        .then_some(cursor);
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
    visit: &mut impl FnMut(DesktopComposer<'_>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let Some(identity) = database_identity_at_path(global_path) else {
        return ControlFlow::Continue(());
    };
    if !sqlite_table_exists(global, "composerHeaders") {
        return ControlFlow::Continue(());
    }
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
            visit(DesktopComposer {
                global,
                composer: &composer,
                workspace_id: &locator.workspace_id,
                cwd: cwd.as_deref(),
                peers: None,
            })?;
        }
        next = page.next;
        if next.is_none() {
            break;
        }
    }
    ControlFlow::Continue(())
}

/// One GUI locator and the connection used to prove its ownership when rendered.
pub(super) struct DesktopComposer<'a> {
    pub(super) global: &'a Connection,
    pub(super) composer: &'a WorkspaceComposerHead,
    pub(super) workspace_id: &'a str,
    pub(super) cwd: Option<&'a str>,
    pub(super) peers: Option<&'a [WorkspaceComposerHead]>,
}

impl DesktopComposer<'_> {
    pub(super) fn render(
        &self,
        detector: Option<DuplicateForkDetector>,
    ) -> Option<CursorDiscoveredSession> {
        let fork = detector.zip(self.peers).and_then(|(detect, peers)| {
            cursor_duplicate_observation(detect, self.global, peers, self.composer)
        });
        desktop_composer_candidate(
            self.global,
            self.composer,
            self.workspace_id,
            self.cwd,
            fork.as_ref(),
            self.peers.is_none(),
        )
    }
}

/// Reserve space before loading any GUI payload. A single rendered composer
/// fills one batch so no queue item exceeds the composer byte limit.
pub(super) async fn discover_cursor_batches(
    home: &Path,
    now: i64,
    since_secs: i64,
    access: ProjectAccessSnapshot,
    detector: Option<DuplicateForkDetector>,
    batch: (AgentKind, usize, tokio::sync::mpsc::Sender<DiscoveryBatch>),
) {
    let (agent, batch_size, sender) = batch;
    if !access.is_current() || sender.is_closed() {
        return;
    }
    let (mut remaining, index) = tokio::select! {
        biased;
        _ = sender.closed() => return,
        sessions = discover_cursor_cli_and_legacy(home, now, since_secs, &access) => sessions,
    };
    let user = app_config_dir_in("Cursor", home).join("User");
    let home = home.to_owned();
    let worker_sender = sender.clone();
    let runtime = tokio::runtime::Handle::current();
    let remaining = tokio::task::spawn_blocking(move || {
        let mut emitted = HashSet::new();
        visit_cursor_desktop_sessions(
            &user.join("workspaceStorage"),
            &user.join("globalStorage/state.vscdb"),
            now,
            since_secs,
            |composer| {
                let Ok(permit) = runtime.block_on(worker_sender.reserve()) else {
                    return ControlFlow::Break(());
                };
                if !access.is_current() || worker_sender.is_closed() {
                    return ControlFlow::Break(());
                }
                let Some(mut candidate) = composer.render(detector) else {
                    return ControlFlow::Continue(());
                };
                let key = cursor_discovered_key(&candidate);
                if emitted.insert(key.clone()) {
                    runtime.block_on(index.supplement_composer(
                        &home,
                        &mut candidate,
                        &access,
                        remaining.get(&key),
                    ));
                    if !access.is_current() || worker_sender.is_closed() {
                        return ControlFlow::Break(());
                    }
                    if let Some(other) = remaining.remove(&key) {
                        merge_cursor_candidate_metadata(&mut candidate, &other);
                    }
                    permit.send(DiscoveryBatch {
                        agent,
                        candidates: vec![candidate.log],
                        complete: false,
                    });
                }
                ControlFlow::Continue(())
            },
        )
        .continue_value()?;
        access.is_current().then_some(remaining)
    })
    .await;
    if let Ok(Some(remaining)) = remaining {
        let mut logs = remaining
            .into_values()
            .map(|candidate| candidate.log)
            .collect::<Vec<_>>();
        crate::discovery::send_discovery_batches(agent, &mut logs, batch_size, true, &sender).await;
    }
}

/// Read the workspace and child flag from one unambiguous index row.
pub(super) fn indexed_composer_owner(
    global: &Connection,
    composer_id: &str,
) -> Option<(Option<String>, Option<bool>)> {
    let mut statement = global
        .prepare_cached(
            "SELECT CASE WHEN octet_length(workspaceId) <= 128 THEN workspaceId END,
                    isSubagent
               FROM composerHeaders WHERE composerId = ?1 LIMIT 2",
        )
        .ok()?;
    let mut rows = statement.query([composer_id]).ok()?;
    let row = rows.next().ok()??;
    let owner = (row.get(0).ok()?, row.get(1).ok().flatten());
    rows.next().ok()?.is_none().then_some(owner)
}

fn desktop_composer_candidate(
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
        Some((workspace_id, indexed, composer.is_subagent)),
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

/// Encode one bubble. Keep missing or invalid rows visible to the evidence reader.
pub(super) fn cursor_composer_bubble_line(
    bubble_id: &str,
    bubble_raw: Option<&str>,
    expected_role: Option<u64>,
) -> Option<String> {
    let gap = |reason| Some(json!({"type":reason,"bubbleId":bubble_id}).to_string());
    let Some(bubble) = bubble_raw.and_then(|raw| serde_json::from_str::<Value>(raw).ok()) else {
        return gap("__missing_bubble__");
    };
    let identity_matches = bubble.get("bubbleId").and_then(Value::as_str) == Some(bubble_id);
    if expected_role.is_some_and(|role| {
        !identity_matches || bubble.get("type").and_then(Value::as_u64) != Some(role)
    }) {
        return gap("__missing_bubble__");
    }
    let Some(role) = cursor_role_for_value(&bubble) else {
        return gap("__unknown_bubble_role__");
    };
    let tool = bubble.get("toolFormerData").is_some();
    if role == "assistant" && tool && !identity_matches {
        return gap("__invalid_tool_identity__");
    }
    let content = extract_cursor_bubble_text(&bubble);
    if content.is_none() && (role == "user" || !tool) {
        return if role == "user" {
            gap("__unavailable_user_content__")
        } else {
            None
        };
    }
    Some(
        json!({
            "role": role,
            "content": content.unwrap_or_default(),
            "cursor_tool_result": cursor_native_tool_fields(&bubble),
            "timestamp": bubble.get("createdAt").and_then(Value::as_str),
            "model": bubble.pointer("/modelInfo/modelName").and_then(Value::as_str)
                .filter(|model| model.len() <= crate::analysis::EVIDENCE_STRING_CAP),
            "bubbleId": bubble_id,
        })
        .to_string(),
    )
}

pub(super) fn cursor_native_tool_fields(bubble: &Value) -> Value {
    let Some(tool) = bubble.get("toolFormerData").and_then(Value::as_object) else {
        return Value::Null;
    };
    let mut fields = serde_json::Map::new();
    for key in ["name", "toolCallId", "status", "params", "result"] {
        if let Some(value) = tool.get(key).and_then(Value::as_str)
            && value.len() <= crate::analysis::MAX_CONTENT_PART_BYTES
        {
            fields.insert(key.into(), Value::String(value.into()));
        }
    }
    if let Some(status) = tool
        .get("additionalData")
        .and_then(|value| value.get("status"))
        .and_then(Value::as_str)
        .filter(|status| matches!(*status, "success" | "error"))
    {
        fields.insert("native_status".into(), Value::String(status.into()));
    }
    Value::Object(fields)
}

/// Read the clock from the source row when the workspace list contains only IDs.
pub(super) fn fetch_composer_last_updated_at_ms(
    global: &Connection,
    composer_id: &str,
) -> Option<i64> {
    global
        .prepare_cached(
            "SELECT CASE WHEN octet_length(value) <= ?2 THEN
                CASE WHEN json_valid(CAST(value AS TEXT)) THEN
                    CASE WHEN json_type(CAST(value AS TEXT), '$.lastUpdatedAt') = 'integer'
                        THEN json_extract(CAST(value AS TEXT), '$.lastUpdatedAt')
                        ELSE json_extract(CAST(value AS TEXT), '$.createdAt')
                    END
                END
             END FROM cursorDiskKV WHERE key = ?1",
        )
        .ok()?
        .query_row(
            params![
                format!("composerData:{composer_id}"),
                MAX_CURSOR_STORE_VALUE_BYTES
            ],
            |row| row.get::<_, Option<i64>>(0),
        )
        .ok()?
}

/// Read at most one bounded UTF-8 value from a known Cursor key/value table.
pub(super) fn cursor_kv_text(conn: &Connection, table: &str, key: &str) -> Option<String> {
    let sql = format!(
        "SELECT CASE WHEN octet_length(value) <= ?2 THEN CAST(value AS TEXT) END
           FROM {table} WHERE key = ?1 LIMIT 2"
    );
    let mut statement = conn.prepare_cached(&sql).ok()?;
    let mut rows = statement
        .query(params![key, MAX_CURSOR_STORE_VALUE_BYTES])
        .ok()?;
    let value = rows.next().ok()??.get::<_, Option<String>>(0).ok()??;
    rows.next().ok()?.is_none().then_some(value)
}
