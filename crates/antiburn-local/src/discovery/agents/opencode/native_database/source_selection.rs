use super::*;

use std::collections::BTreeSet;

#[cfg(test)]
#[path = "source_selection_tests.rs"]
mod tests;

#[derive(Clone, Copy)]
enum SelectionTarget {
    Transcript,
    Metadata,
}

pub(super) fn select_metadata_at_paths(
    paths: &[PathBuf],
    ids: HashSet<String>,
    cancelled: Arc<AtomicBool>,
) -> Result<HashMap<String, Option<SessionLog>>, &'static str> {
    select_direct_sources(
        paths,
        &ids.into_iter().collect(),
        cancelled,
        SelectionTarget::Metadata,
    )
}

pub(super) fn select_at_paths(
    paths: &[PathBuf],
    ids: HashSet<String>,
    cancelled: Arc<AtomicBool>,
) -> Result<HashMap<String, Option<SessionLog>>, &'static str> {
    // The requested ID can select a store. Its parent links only belong to that store.
    select_direct_sources(
        paths,
        &ids.into_iter().collect(),
        cancelled,
        SelectionTarget::Transcript,
    )
}

fn select_direct_sources(
    paths: &[PathBuf],
    ids: &BTreeSet<String>,
    cancelled: Arc<AtomicBool>,
    target: SelectionTarget,
) -> Result<HashMap<String, Option<SessionLog>>, &'static str> {
    let mut selected = HashMap::new();
    let mut unresolved = ids.clone();
    for path in paths {
        if cancelled.load(Ordering::Acquire) {
            return Err("cancelled");
        }
        if unresolved.is_empty() {
            break;
        }
        let (connection, schema) = match open_database(path, cancelled.clone()) {
            Ok(Some(database)) => database,
            Ok(None) => continue,
            Err("cancelled") => return Err("cancelled"),
            Err(stage) => {
                tracing::warn!(event = "opencode_sqlite_source_selection_failed", stage);
                continue;
            }
        };
        let result = select_database(
            &connection,
            path,
            schema,
            &unresolved,
            cancelled.clone(),
            target,
        );
        match result {
            Ok(found) => {
                for (id, source) in found {
                    if source.is_some() {
                        unresolved.remove(&id);
                    }
                    selected.insert(id, source);
                }
            }
            Err("cancelled") => return Err("cancelled"),
            Err(stage) => {
                tracing::warn!(event = "opencode_sqlite_source_selection_failed", stage);
            }
        }
    }
    Ok(selected)
}

fn open_database(
    path: &Path,
    cancelled: Arc<AtomicBool>,
) -> Result<Option<(Connection, OpenCodeSqliteSchema)>, &'static str> {
    let connection = match crate::discovery::source_fs::open_database(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) {
        Ok(connection) => connection,
        Err(_) if crate::discovery::source_fs::try_exists(path).is_ok_and(|exists| !exists) => {
            return Ok(None);
        }
        Err(_) => return Err("source_selection_open"),
    };
    connection
        .busy_timeout(Duration::from_millis(250))
        .map_err(|_| "source_selection_timeout")?;
    connection
        .execute_batch("BEGIN")
        .map_err(|_| "source_selection_snapshot")?;
    let schema = {
        let budget = QueryBudget::new(&connection, cancelled);
        let schema = opencode_sqlite_schema(&connection)
            .map_err(|_| budget.failure("source_selection_schema"))?;
        budget.check()?;
        schema
    };
    if schema == OpenCodeSqliteSchema::Malformed {
        return Err("source_selection_schema");
    }
    Ok(Some((connection, schema)))
}

fn select_database(
    connection: &Connection,
    path: &Path,
    schema: OpenCodeSqliteSchema,
    ids: &BTreeSet<String>,
    cancelled: Arc<AtomicBool>,
    target: SelectionTarget,
) -> Result<HashMap<String, Option<SessionLog>>, &'static str> {
    let mut selected = HashMap::new();
    let ids: Vec<_> = ids.iter().cloned().collect();
    for ids in ids.chunks(256) {
        let budget = QueryBudget::new(connection, cancelled.clone());
        select_from_database(
            connection,
            path,
            ids,
            &mut selected,
            schema,
            &budget,
            target,
        )
        .map_err(|stage| budget.failure(stage))?;
        budget.check()?;
    }
    Ok(selected)
}

fn select_from_database(
    connection: &Connection,
    path: &Path,
    ids: &[String],
    selected: &mut HashMap<String, Option<SessionLog>>,
    schema: OpenCodeSqliteSchema,
    budget: &QueryBudget<'_>,
    target: SelectionTarget,
) -> Result<(), &'static str> {
    budget.check()?;
    let mut query = schema
        .has_v2()
        .then(|| connection.prepare(V2_PARENT_QUERY))
        .transpose()
        .map_err(|_| "source_selection_query")?;
    let mut v1_query = schema
        .has_v1()
        .then(|| {
            let created = if db_table_has_column(connection, "session", "time_created") {
                "time_created"
            } else {
                "NULL"
            };
            let updated = if db_table_has_column(connection, "session", "time_updated") {
                "time_updated"
            } else {
                "NULL"
            };
            connection.prepare(&format!(
                "SELECT {created}, {updated} FROM session WHERE id = ?1"
            ))
        })
        .transpose()
        .map_err(|_| "source_selection_query")?;
    for id in ids {
        budget.check()?;
        let source = if let Some(query) = query.as_mut()
            && valid_opencode_v2_session_id(id)
        {
            select_session_source(query, path, id, budget, target)
        } else {
            Ok(None)
        };
        match source {
            Ok(Some(log)) => {
                selected.insert(id.clone(), Some(log));
            }
            Ok(None) => {
                if let Some(query) = v1_query.as_mut()
                    && let Some((created, updated)) = query
                        .query_row([id], |row| {
                            Ok((row.get::<_, Option<i64>>(0)?, row.get::<_, Option<i64>>(1)?))
                        })
                        .optional()
                        .map_err(|_| "source_selection_row")?
                {
                    selected.insert(
                        id.clone(),
                        Some(SessionLog {
                            environment: Default::default(),
                            agent_type: AgentKind::OpenCode,
                            source: SessionSource::ProviderDb {
                                agent: AgentKind::OpenCode,
                                db_path: path.to_path_buf(),
                                session_id: id.clone(),
                                source_format: Some(
                                    crate::analysis::SourceFormat::OpenCodeSqliteV1,
                                ),
                            },
                            updated_at: normalize_db_epoch(created)
                                .max(normalize_db_epoch(updated)),
                        }),
                    );
                }
            }
            Err(stage) => {
                budget.check()?;
                tracing::warn!(event = "opencode_sqlite_source_binding_failed", stage);
                selected.insert(id.clone(), None);
            }
        }
    }
    Ok(())
}

fn select_session_source(
    query: &mut rusqlite::Statement<'_>,
    path: &Path,
    id: &str,
    budget: &QueryBudget<'_>,
    target: SelectionTarget,
) -> Result<Option<SessionLog>, &'static str> {
    let row = match target {
        SelectionTarget::Transcript => v2_root_session(query, id, budget)?,
        SelectionTarget::Metadata => query
            .query_row([id], |row| row.get::<_, i64>(2))
            .optional()
            .map_err(|_| "source_selection_row")?
            .map(|updated| (id.to_owned(), updated)),
    };
    let Some((session_id, updated)) = row else {
        return Ok(None);
    };
    Ok(Some(SessionLog {
        environment: Default::default(),
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: path.to_path_buf(),
            session_id,
            source_format: Some(crate::analysis::SourceFormat::OpenCodeSqliteV2),
        },
        updated_at: normalize_db_epoch(Some(updated)),
    }))
}
