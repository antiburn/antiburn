//! Read count evidence independently of the timestamps used by session lists.

use antiburn_local::{
    analysis::SourceFormat,
    discovery::{
        SessionSource, SourceStat, open_native_companion_database, scanner::AgentKind,
        session_history,
    },
};
use std::path::Path;

use crate::store::{
    Store,
    folder_session_evidence::FolderSessionEvidence,
    model::{SessionKey, SessionRecord},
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
    let version = file_version(agent, path, stat.as_ref());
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
                now,
            )
            .await
        }
        None => None,
    };
    let evidence = match history {
        Some(history) => FolderSessionEvidence {
            source_version: version,
            activity_epoch: history.activity_epoch,
            directories: history.directories.into_iter().collect(),
            complete: history.complete && history.activity_epoch.is_some(),
        },
        None => unavailable(),
    };
    Ok(Some(evidence))
}

fn file_version(agent: AgentKind, path: &Path, stat: Option<&SourceStat>) -> String {
    stat.map_or_else(String::new, |stat| {
        let revision = if agent == AgentKind::Codex { 3 } else { 2 };
        format!("file-history-v{revision}:{path:?}:{stat:?}")
    })
}

/// Read the best available Codex activity and whether the date is final.
/// An incomplete result can prove recent activity but cannot prove expiry.
pub(super) async fn codex_window_activity(
    store: &Store,
    description: &super::DescriptionLog,
    observed_at: i64,
) -> Option<(Option<i64>, bool)> {
    let log = &description.log;
    if log.agent_type != AgentKind::Codex || !log.environment.is_native() {
        return None;
    }
    let SessionSource::File(path) = &log.source else {
        return None;
    };
    let raw_id = description.key.provider_session_id().to_owned();
    if let Some(read) = description.read.as_ref().map(|read| &read.source)
        && let Some(content) = read.content.clone()
    {
        let complete_file = read
            .stat
            .as_ref()
            .is_some_and(|stat| stat.size == content.len() as u64)
            && session_history::file_history_stat(path).await == read.stat;
        return tokio::task::spawn_blocking(move || {
            session_history::codex_preview_history(&content, complete_file, &raw_id, observed_at)
                .map(|history| (history.activity_epoch, history.complete))
        })
        .await
        .ok()
        .flatten();
    }
    let stat = session_history::file_history_stat(path).await?;
    let version = file_version(AgentKind::Codex, path, Some(&stat));
    let stored = super::store_task(store, {
        let key = description.key.clone();
        move |store| Ok(store.folder_session_activity_for_version(&key, &version)?)
    })
    .await
    .ok()
    .flatten();
    if let Some((activity, complete)) = stored {
        return Some((activity.filter(|&at| at <= observed_at), complete));
    }
    let history = session_history::read_file_history(
        path.clone(),
        AgentKind::Codex,
        raw_id,
        stat,
        observed_at,
    )
    .await?;
    Some((history.activity_epoch, history.complete))
}

/// An outside-window file must not keep the count from its previous bytes.
pub(super) async fn discard_outside_window(
    store: &Store,
    log: &super::SessionLog,
    key: &SessionKey,
    guard: std::sync::Arc<crate::store::SessionWriteGuard>,
) -> anyhow::Result<bool> {
    let SessionSource::File(path) = &log.source else {
        return Ok(false);
    };
    if !log.environment.is_native()
        || !matches!(
            log.agent_type,
            AgentKind::Claude | AgentKind::Codex | AgentKind::Pi
        )
        || guard.stored_incarnation().is_none()
        || key.environment_key != "native"
    {
        return Ok(false);
    }
    let stat = session_history::file_history_stat(path).await;
    let version = file_version(log.agent_type, path, stat.as_ref());
    super::store_task(store, move |store| {
        store.discard_stale_folder_evidence(&guard, &version)
    })
    .await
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
        // A checked header with no folder uses an empty recorded CWD in the index.
        if !binding.matches_file()
            || record.recorded_cwd.as_deref() != Some(cwd.as_deref().unwrap_or_default())
        {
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
    if let Some(evidence) = read() {
        return Ok(Some(evidence));
    }
    // Retry the read, but only clear old evidence once while the source is unavailable.
    if store.folder_session_evidence_checked(&record.key, "")? {
        return Ok(None);
    }
    Ok(Some(unavailable()))
}

fn unavailable() -> FolderSessionEvidence {
    FolderSessionEvidence {
        source_version: String::new(),
        activity_epoch: None,
        directories: Vec::new(),
        complete: false,
    }
}
