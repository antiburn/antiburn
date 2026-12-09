//! Read count evidence independently of the timestamps used by session lists.

use antiburn_local::{
    analysis::SourceFormat,
    discovery::{
        SessionSource, open_native_companion_database, scanner::AgentKind, session_history,
    },
};

use crate::store::{
    Store, folder_session_evidence::FolderSessionEvidence, model::SessionRecord,
    selected_source::OpenCodeDatabaseBinding,
};

/// Read new or changed native evidence only. The caller holds the scan's
/// write guard across this read and commits the evidence with the index row.
pub(super) async fn read(
    store: &Store,
    record: &SessionRecord,
    source: &SessionSource,
    now: i64,
) -> anyhow::Result<Option<FolderSessionEvidence>> {
    if record.key.environment_key != "native" {
        return Ok(None);
    }
    if let SessionSource::ProviderDb {
        agent: AgentKind::OpenCode,
        source_format:
            Some(format @ (SourceFormat::OpenCodeSqliteV1 | SourceFormat::OpenCodeSqliteV2)),
        session_id,
        db_path,
    } = source
        && let Some(binding) =
            OpenCodeDatabaseBinding::from_activity_cursor(&record.activity_cursor, session_id)
        && binding.database_path == *db_path
    {
        let store = store.clone();
        let record = record.clone();
        let format = *format;
        return tokio::task::spawn_blocking(move || {
            read_opencode(&store, &record, &binding, format, now)
        })
        .await?;
    }
    let SessionSource::File(path) = source else {
        return Ok(None);
    };
    let Some(agent @ (AgentKind::Claude | AgentKind::Codex | AgentKind::Pi)) =
        AgentKind::from_slug(&record.key.agent)
    else {
        return Ok(None);
    };
    let stat = session_history::file_history_stat(path).await;
    let version = stat.as_ref().map_or_else(String::new, |stat| {
        format!("file-history-v1:{path:?}:{stat:?}")
    });
    if !version.is_empty() {
        let store = store.clone();
        let key = record.key.clone();
        let version = version.clone();
        if tokio::task::spawn_blocking(move || {
            store.folder_session_evidence_checked(&key, &version)
        })
        .await??
        {
            return Ok(None);
        }
    }
    let history = match stat {
        Some(stat) => {
            session_history::read_file_history(
                path.clone(),
                agent,
                record.key.provider_session_id().to_owned(),
                stat,
            )
            .await
        }
        None => None,
    };
    let evidence = match history {
        Some(history) => FolderSessionEvidence {
            source_version: version,
            activity_epoch: history.activity_epoch.filter(|&at| at <= now),
            directories: history.directories.into_iter().collect(),
            complete: history.complete && history.activity_epoch.is_some(),
        },
        None => unavailable(),
    };
    Ok(Some(evidence))
}

/// Use the reviewed session's own header clock. The scanner's display date
/// can include descendants, so it cannot stand in for this field.
fn read_opencode(
    store: &Store,
    record: &SessionRecord,
    binding: &OpenCodeDatabaseBinding,
    format: SourceFormat,
    now: i64,
) -> anyhow::Result<Option<FolderSessionEvidence>> {
    let version = format!("database-history-v1:{}", record.activity_cursor);
    if store.folder_session_evidence_checked(&record.key, &version)? {
        return Ok(None);
    }
    let read = || {
        if !binding.matches_file() {
            return None;
        }
        let db = open_native_companion_database(&binding.database_path).ok()?;
        let query = match format {
            SourceFormat::OpenCodeSqliteV1 => {
                "SELECT directory, time_updated FROM session WHERE id = ?1"
            }
            SourceFormat::OpenCodeSqliteV2 => {
                "SELECT directory, time_updated FROM session_v2 WHERE id = ?1"
            }
            _ => return None,
        };
        let (cwd, updated): (Option<String>, Option<i64>) = db
            .query_row(query, [record.key.provider_session_id()], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .ok()?;
        if !binding.matches_file() || cwd != record.recorded_cwd {
            return None;
        }
        let directories = cwd
            .as_deref()
            .and_then(session_history::local_absolute_path)
            .into_iter()
            .collect();
        let activity_epoch = updated
            .map(|at| at / 1000)
            .filter(|&at| (1..=now).contains(&at));
        Some(FolderSessionEvidence {
            source_version: version,
            activity_epoch,
            directories,
            complete: activity_epoch.is_some(),
        })
    };
    Ok(Some(read().unwrap_or_else(unavailable)))
}

fn unavailable() -> FolderSessionEvidence {
    FolderSessionEvidence {
        source_version: String::new(),
        activity_epoch: None,
        directories: Vec::new(),
        complete: false,
    }
}
