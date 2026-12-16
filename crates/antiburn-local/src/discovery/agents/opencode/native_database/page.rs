//! Bounded metadata pages for one native OpenCode database.

use super::super::{
    OpenCodeExplorer, data_roots, discover_recent_in_impl, existing_database_paths,
};
use super::*;
use crate::analysis::SourceFormat;
use crate::discovery::{DiscoveryBatch, dedupe_environment_sessions, send_discovery_batches};
use serde::{Deserialize, Serialize};

#[cfg(test)]
#[path = "tests/page_integration_tests.rs"]
mod tests;

const MAX_PAGE_ROWS: usize = 256;
const MAX_KEY_BYTES: usize = 1024;

/// The checkpoint covers one database file and a fixed range of rows in each table.
/// A new sweep starts with fresh ranges so edits and inserts can be found.
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct Checkpoint {
    path: PathBuf,
    identity: String,
    schema_version: i64,
    cutoff: i64,
    upper: [Option<i64>; 5],
    table: usize,
    after: Option<i64>,
}

#[derive(Clone, Copy)]
struct Table {
    name: &'static str,
    format: SourceFormat,
    owner: &'static str,
}

const TABLES: [Table; 5] = [
    Table {
        name: "session_v2",
        format: SourceFormat::OpenCodeSqliteV2,
        owner: "id",
    },
    Table {
        name: "session",
        format: SourceFormat::OpenCodeSqliteV1,
        owner: "id",
    },
    Table {
        name: "session_message",
        format: SourceFormat::OpenCodeSqliteV2,
        owner: "session_id",
    },
    Table {
        name: "message",
        format: SourceFormat::OpenCodeSqliteV1,
        owner: "session_id",
    },
    Table {
        name: "part",
        format: SourceFormat::OpenCodeSqliteV1,
        owner: "session_id",
    },
];

/// A bounded set of locators and the position after the SQLite rows it visited.
/// A page can be empty when the visited rows do not qualify.
/// Session headers and record activity can report the same root on separate pages.
pub struct Page {
    pub logs: Vec<SessionLog>,
    pub next: Option<Checkpoint>,
}

impl OpenCodeExplorer {
    /// Probe the newest physical page of each table for live activity. A full
    /// sweep still checks older rows. Pass `None` for the legacy window when
    /// another task already reads JSON. Return false if any store needs a retry.
    pub async fn probe_recent_batches(
        &self,
        now: i64,
        since_secs: i64,
        legacy_since_secs: Option<i64>,
        batch_size: usize,
        sender: tokio::sync::mpsc::Sender<DiscoveryBatch>,
    ) -> bool {
        let paths = tokio::task::spawn_blocking(|| {
            data_roots()
                .into_iter()
                .map(|root| {
                    let paths = existing_database_paths(&root);
                    (root, paths)
                })
                .collect::<Vec<_>>()
        })
        .await;
        let Ok(paths) = paths else {
            tracing::warn!(event = "opencode_sqlite_discovery_worker_failed");
            return false;
        };
        let cutoff = now.saturating_sub(since_secs.max(0));
        let mut legacy = Vec::new();
        let mut complete = true;
        for (root, result) in paths {
            let paths = match result {
                Ok(paths) => paths,
                Err(stage) => {
                    tracing::warn!(event = "opencode_sqlite_paths_failed", stage);
                    complete = false;
                    continue;
                }
            };
            if paths.is_empty() {
                legacy.push(root);
            }
            for path in paths {
                let result = tokio::select! {
                    _ = sender.closed() => return false,
                    result = probe_database(&path, cutoff) => result,
                };
                match result {
                    Ok(mut logs) => {
                        if !logs.is_empty()
                            && !send_discovery_batches(
                                AgentKind::OpenCode,
                                &mut logs,
                                batch_size,
                                false,
                                &sender,
                            )
                            .await
                        {
                            return false;
                        }
                    }
                    Err(stage) => {
                        tracing::warn!(event = "opencode_sqlite_probe_failed", stage);
                        complete = false;
                    }
                }
            }
        }
        if !legacy.is_empty()
            && let Some(legacy_since_secs) = legacy_since_secs
        {
            let mut logs = tokio::select! {
                _ = sender.closed() => return false,
                logs = discover_recent_in_impl(&legacy, now, legacy_since_secs, false) => logs,
            };
            dedupe_environment_sessions(&mut logs);
            if !send_discovery_batches(AgentKind::OpenCode, &mut logs, batch_size, false, &sender)
                .await
            {
                return false;
            }
        }
        complete
    }
}

/// A full page normally resumes in the same table. A live probe advances
/// to the next table so a large header table cannot hide new messages.
async fn probe_database(path: &Path, cutoff: i64) -> Result<Vec<SessionLog>, &'static str> {
    let mut checkpoint: Option<Checkpoint> = None;
    let mut logs = Vec::new();
    let mut retried = false;
    loop {
        let page =
            match read_database_page(path.to_owned(), cutoff, MAX_PAGE_ROWS, checkpoint.clone())
                .await
            {
                Err("open" | "schema" | "snapshot" | "frontier" | "page" | "schema_version")
                    if !retried =>
                {
                    retried = true;
                    tokio::time::sleep(Duration::from_millis(250)).await;
                    continue;
                }
                result => result?,
            };
        logs.extend(page.logs);
        let Some(mut next) = page.next else { break };
        if next.after.take().is_some() {
            next.table += 1;
        }
        if !next.upper[next.table..].iter().any(Option::is_some) {
            break;
        }
        checkpoint = Some(next);
    }
    logs.sort_by_key(|log: &SessionLog| std::cmp::Reverse(log.updated_at));
    dedupe_environment_sessions(&mut logs);
    Ok(logs)
}

/// Read one page in a read-only snapshot. Abort if the caller stops waiting.
/// The path must come from store discovery. A checkpoint never supplies it.
pub async fn read_database_page(
    path: PathBuf,
    cutoff: i64,
    limit: usize,
    checkpoint: Option<Checkpoint>,
) -> Result<Page, &'static str> {
    let guard = CancelOnDrop(Arc::new(AtomicBool::new(false)));
    let cancelled = guard.0.clone();
    tokio::task::spawn_blocking(move || read(&path, cutoff, limit, checkpoint, cancelled))
        .await
        .map_err(|_| "database_worker")?
}

/// Read at most `limit` physical rows before applying the cutoff or resolving owners.
pub(super) fn read(
    path: &Path,
    cutoff: i64,
    limit: usize,
    checkpoint: Option<Checkpoint>,
    cancelled: Arc<AtomicBool>,
) -> Result<Page, &'static str> {
    if cancelled.load(Ordering::Acquire) {
        return Err("cancelled");
    }
    let identity = database_identity_at_path(path).ok_or("database_identity")?;
    let connection = crate::discovery::source_fs::open_database(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|_| "open")?;
    connection
        .busy_timeout(Duration::from_millis(250))
        .map_err(|_| "busy_timeout")?;
    verify_database_identity(&connection, &identity).ok_or("database_identity")?;
    let budget = QueryBudget::new(&connection, cancelled);
    let snapshot = connection.unchecked_transaction().map_err(|_| "snapshot")?;
    let schema_result = opencode_sqlite_schema(&snapshot).map_err(|_| budget.failure("schema"))?;
    if !schema_result.has_v1() && !schema_result.has_v2() {
        return Err("schema");
    }
    let schema_version = snapshot
        .query_row("PRAGMA schema_version", [], |row| row.get(0))
        .map_err(|_| budget.failure("schema_version"))?;
    let checkpoint = match checkpoint {
        Some(checkpoint)
            if checkpoint.path == path
                && checkpoint.identity == identity
                && checkpoint.schema_version == schema_version
                && checkpoint.cutoff == cutoff
                && checkpoint.table < TABLES.len() =>
        {
            checkpoint
        }
        Some(_) => return Err("database_checkpoint_changed"),
        None => new_checkpoint(
            &snapshot,
            path,
            identity.clone(),
            schema_version,
            cutoff,
            schema_result,
        )
        .map_err(|_| budget.failure("frontier"))?,
    };
    let result = query(
        &snapshot,
        path,
        cutoff,
        limit.clamp(1, MAX_PAGE_ROWS),
        checkpoint,
        schema_result,
        &budget,
    )
    .map_err(|_| budget.failure("page"))?;
    budget.check()?;
    verify_database_identity(&connection, &identity).ok_or("database_identity")?;
    Ok(result)
}

fn new_checkpoint(
    connection: &Connection,
    path: &Path,
    identity: String,
    schema_version: i64,
    cutoff: i64,
    schema: OpenCodeSqliteSchema,
) -> rusqlite::Result<Checkpoint> {
    let mut upper = [None; TABLES.len()];
    for (slot, table) in upper.iter_mut().zip(TABLES) {
        let supported = match table.format {
            SourceFormat::OpenCodeSqliteV2 => schema.has_v2(),
            _ => schema.has_v1(),
        };
        if supported && db_table_has_column(connection, table.name, table.owner) {
            *slot = connection
                .query_row(
                    &format!(
                        "SELECT rowid FROM {} ORDER BY rowid DESC LIMIT 1",
                        table.name
                    ),
                    [],
                    |row| row.get(0),
                )
                .optional()?;
        }
    }
    Ok(Checkpoint {
        path: path.to_path_buf(),
        identity,
        schema_version,
        cutoff,
        upper,
        table: 0,
        after: None,
    })
}

fn query(
    connection: &Connection,
    path: &Path,
    cutoff: i64,
    limit: usize,
    mut checkpoint: Checkpoint,
    schema: OpenCodeSqliteSchema,
    budget: &QueryBudget<'_>,
) -> rusqlite::Result<Page> {
    let Some((index, upper)) = checkpoint
        .upper
        .iter()
        .enumerate()
        .skip(checkpoint.table)
        .find_map(|(index, upper)| upper.map(|upper| (index, upper)))
    else {
        return Ok(Page {
            logs: Vec::new(),
            next: None,
        });
    };
    checkpoint.table = index;
    let table = TABLES[index];
    let mut statement =
        connection.prepare(&page_sql(connection, table, checkpoint.after.is_some()))?;
    let mut rows = statement.query(params![checkpoint.after.unwrap_or(upper), limit as i64])?;
    let mut by_owner = BTreeMap::<String, i64>::new();
    let mut count = 0;
    while let Some(row) = rows.next()? {
        budget.checkpoint()?;
        let position = row.get::<_, i64>(0)?;
        checkpoint.after = Some(position);
        count += 1;
        let (Some(id), Some(activity), true) = (
            row.get::<_, Option<String>>(1).unwrap_or(None),
            row.get::<_, Option<i64>>(2).unwrap_or(None),
            row.get::<_, bool>(3)?,
        ) else {
            continue;
        };
        let updated = normalize_db_epoch(Some(activity)).unwrap_or_default();
        if activity < cutoff.saturating_mul(1000) || updated <= 0 {
            continue;
        }
        by_owner
            .entry(id)
            .and_modify(|value| *value = (*value).max(updated))
            .or_insert(updated);
    }
    if count < limit {
        checkpoint.table += 1;
        checkpoint.after = None;
    }
    let next = checkpoint.upper[checkpoint.table..]
        .iter()
        .any(Option::is_some)
        .then_some(checkpoint);
    if by_owner.is_empty() {
        return Ok(Page {
            logs: Vec::new(),
            next,
        });
    }
    // All rows in this page share one snapshot. Resolve each owner only once.
    let mut by_root = BTreeMap::<String, i64>::new();
    let mut root_query = connection.prepare(&root_sql(connection, table.format, schema))?;
    for (id, updated) in by_owner {
        let Some((root, root_activity)) = resolve_root(&mut root_query, table.format, &id, budget)?
        else {
            continue;
        };
        let updated = updated.max(root_activity);
        by_root
            .entry(root)
            .and_modify(|value| *value = (*value).max(updated))
            .or_insert(updated);
    }
    let logs = by_root
        .into_iter()
        .map(|(session_id, updated)| SessionLog {
            environment: Default::default(),
            agent_type: AgentKind::OpenCode,
            source: SessionSource::ProviderDb {
                agent: AgentKind::OpenCode,
                db_path: path.to_path_buf(),
                session_id,
                source_format: Some(table.format),
            },
            updated_at: Some(updated),
        })
        .collect();
    Ok(Page { logs, next })
}

fn page_sql(connection: &Connection, table: Table, resume: bool) -> String {
    let activity = activity_sql(connection, table.name);
    // Apply the cutoff after visiting this range. Filtering before LIMIT could read the whole table.
    // Two upper bounds let SQLite seek to the initial row and scan past
    // every previous page. The last row already lies within that bound.
    let seek = if resume { "<" } else { "<=" };
    let relationship = match table.name {
        "part"
            if db_table_has_column(connection, "part", "message_id")
                && db_table_has_column(connection, "message", "id")
                && db_table_has_column(connection, "message", "session_id") =>
        {
            "EXISTS (SELECT 1 FROM message WHERE id = s.message_id AND session_id = s.session_id)"
        }
        "part" => "0",
        _ => "1",
    };
    let owner = bounded_key(table.owner);
    format!(
        "SELECT s.rowid, {owner}, {activity}, {relationship}
           FROM {} AS s WHERE s.rowid {seek} ?1 ORDER BY s.rowid DESC LIMIT ?2",
        table.name
    )
}

fn activity_sql(connection: &Connection, table: &str) -> String {
    let mut clocks = ["time_created", "time_updated"]
        .into_iter()
        .filter(|column| db_table_has_column(connection, table, column))
        .map(|column| format!("COALESCE(s.{column}, 0)"))
        .collect::<Vec<_>>();
    clocks.push("0".to_owned());
    if clocks.len() == 1 {
        return "0".to_owned();
    }
    format!("MAX({})", clocks.join(", "))
}

fn bounded_key(column: &str) -> String {
    format!(
        "CASE WHEN typeof(s.{column}) = 'text'
                   AND length(CAST(s.{column} AS BLOB)) <= {MAX_KEY_BYTES} THEN s.{column} END"
    )
}

fn root_sql(connection: &Connection, format: SourceFormat, schema: OpenCodeSqliteSchema) -> String {
    let table = if format == SourceFormat::OpenCodeSqliteV2 {
        "session_v2"
    } else {
        "session"
    };
    let (parent, oversized) = if db_table_has_column(connection, table, "parent_id") {
        (
            bounded_key("parent_id"),
            format!("s.parent_id IS NOT NULL AND
                     (typeof(s.parent_id) != 'text' OR length(CAST(s.parent_id AS BLOB)) > {MAX_KEY_BYTES})"),
        )
    } else {
        ("NULL".to_owned(), "0".to_owned())
    };
    let exclusion = if format == SourceFormat::OpenCodeSqliteV1 && schema.has_v2() {
        "AND NOT EXISTS(SELECT 1 FROM session_v2 WHERE session_v2.id = s.id)"
    } else {
        ""
    };
    let activity = activity_sql(connection, table);
    format!(
        "SELECT {parent}, {oversized}, {activity} FROM {table} AS s WHERE s.id = ?1 {exclusion}"
    )
}

fn resolve_root(
    query: &mut rusqlite::Statement<'_>,
    format: SourceFormat,
    id: &str,
    budget: &QueryBudget<'_>,
) -> rusqlite::Result<Option<(String, i64)>> {
    let v2 = format == SourceFormat::OpenCodeSqliteV2;
    let mut current = id.to_owned();
    let mut seen = HashSet::new();
    let mut previous = None;
    for _ in 0..=MAX_V2_PARENT_DEPTH {
        budget.checkpoint()?;
        if (v2 && !valid_opencode_v2_session_id(&current)) || !seen.insert(current.clone()) {
            return Ok(None);
        }
        let entry = query
            .query_row([&current], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, i64>(2).ok(),
                ))
            })
            .optional()?;
        let Some((parent, oversized, activity)) = entry else {
            return Ok(if v2 { None } else { previous });
        };
        if oversized {
            return Ok(None);
        }
        let activity = normalize_db_epoch(activity).unwrap_or_default();
        if let Some(parent) = parent {
            previous = Some((current, activity));
            current = parent;
        } else {
            return Ok(Some((current, activity)));
        }
    }
    Ok(None)
}
