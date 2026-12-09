//! Directory and activity evidence for the local session index.

use std::{
    collections::{BTreeMap, BTreeSet},
    io::{BufRead, BufReader, Read},
    path::{Component, Path, PathBuf},
};

use serde_json::Value;
use tokio::sync::Semaphore;

use super::{AgentKind, SourceStat, scanner, source_fs};

const MAX_READ_BYTES: u64 = 16 * 1024 * 1024;
const MAX_RECORD_BYTES: u64 = 1024 * 1024;
const MAX_CHANGES: usize = 256;
const MAX_DIRECTORIES: usize = 128;
static HISTORY_READERS: Semaphore = Semaphore::const_new(2);

/// Directory evidence from one stable version of a native session file.
/// `complete` is false after a read limit, framing gap, or conflicting record.
/// Only accepted activity records supply `activity_epoch`.
#[derive(Debug, Default)]
pub struct FileHistory {
    pub activity_epoch: Option<i64>,
    pub directories: BTreeSet<PathBuf>,
    pub complete: bool,
}

/// Read the version of an admitted source file without reading its content.
pub async fn file_history_stat(path: &Path) -> Option<SourceStat> {
    let file = source_fs::asynchronous::open(path).await.ok()?;
    SourceStat::from_open_file(&file).await
}

/// Read one bounded snapshot of a characterized file format. A changed file
/// or a session ID that cannot be verified supplies no directory evidence.
pub async fn read_file_history(
    path: PathBuf,
    agent: AgentKind,
    session_id: String,
    expected: SourceStat,
) -> Option<FileHistory> {
    let permit = HISTORY_READERS.acquire().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let file = source_fs::open(&path).ok()?;
        if SourceStat::from_open_std_file(&file)? != expected {
            return None;
        }
        let mut reader = BufReader::new((&file).take(MAX_READ_BYTES));
        let mut history = parse_history(&mut reader, agent, &session_id).ok()?;
        history.complete &= expected.size < MAX_READ_BYTES;
        if SourceStat::from_open_std_file(&source_fs::open(&path).ok()?)? != expected {
            return None;
        }
        Some(history)
    })
    .await
    .ok()
    .flatten()
}

fn parse_history(
    mut reader: impl BufRead,
    agent: AgentKind,
    session_id: &str,
) -> std::io::Result<FileHistory> {
    let mut history = FileHistory {
        complete: true,
        ..FileHistory::default()
    };
    let mut line = Vec::new();
    let mut thread = None;
    let mut records = 0_u64;
    loop {
        line.clear();
        let size = reader
            .by_ref()
            .take(MAX_RECORD_BYTES)
            .read_until(b'\n', &mut line)?;
        if size == 0 {
            break;
        }
        if !line.ends_with(b"\n") {
            history.complete = false;
            break;
        }
        let Ok(record) = serde_json::from_slice::<Value>(&line) else {
            history.complete = false;
            break;
        };
        let payload = &record["payload"];
        let explicitly_owned = match agent {
            AgentKind::Claude => record["sessionId"] == session_id,
            AgentKind::Pi => {
                records == 0 && record["type"] == "session" && record["id"] == session_id
            }
            AgentKind::Codex => {
                records == 0 && record["type"] == "session_meta" && payload["id"] == session_id
            }
            _ => false,
        };
        if records == 0 && agent != AgentKind::Claude && !explicitly_owned {
            return Ok(FileHistory::default());
        }
        if explicitly_owned {
            let cwd = if agent == AgentKind::Codex {
                payload["cwd"].as_str()
            } else {
                record["cwd"].as_str()
            };
            if history.directories.is_empty()
                && let Some(cwd) = cwd.and_then(local_absolute_path)
            {
                history.directories.insert(cwd);
            }
            if records == 0 && agent == AgentKind::Codex {
                thread = CodexChanges::from_header(payload);
            }
        }
        if records > 0
            && ((agent == AgentKind::Pi && record["type"] == "session")
                || (agent == AgentKind::Codex && record["type"] == "session_meta"))
        {
            return Ok(FileHistory::default());
        }
        let owned = explicitly_owned
            || agent == AgentKind::Pi
            || (agent == AgentKind::Codex
                && payload["thread_id"]
                    .as_str()
                    .is_none_or(|id| id == session_id));
        if owned && let Ok(text) = std::str::from_utf8(&line) {
            history.activity_epoch = history
                .activity_epoch
                .max(scanner::max_activity_event_epoch(text, agent));
        }
        if agent == AgentKind::Codex
            && owned
            && history.directories.is_empty()
            && record["type"] == "turn_context"
            && let Some(cwd) = payload["cwd"].as_str().and_then(local_absolute_path)
        {
            history.directories.insert(cwd);
        }
        if let Some(changes) = &mut thread {
            changes.observe(&record, session_id, records);
        }
        records += 1;
    }
    if let Some(changes) = thread {
        history.complete &= changes.complete;
        if !changes.discard {
            for change in changes.operations.into_values().flatten() {
                if !change.directories.is_empty() {
                    history.activity_epoch =
                        history.activity_epoch.max(Some(change.activity_epoch));
                }
                for directory in change.directories {
                    if history.directories.len() == MAX_DIRECTORIES {
                        history.complete = false;
                        break;
                    }
                    history.directories.insert(directory);
                }
            }
        }
    }
    history.complete &= records > 0;
    Ok(history)
}

struct CodexChanges {
    turn: Option<(String, Option<PathBuf>)>,
    operations: BTreeMap<String, Option<CodexChange>>,
    complete: bool,
    discard: bool,
}

#[derive(PartialEq, Eq)]
struct CodexChange {
    activity_epoch: i64,
    directories: BTreeSet<PathBuf>,
}

impl CodexChanges {
    fn from_header(payload: &Value) -> Option<Self> {
        (payload["cli_version"] == "0.160.1"
            && payload["thread_source"] == "user"
            && payload["history_mode"] == "paginated"
            && ["forked_from_id", "parent_thread_id", "history_base"]
                .iter()
                .all(|key| payload[*key].is_null()))
        .then(|| Self {
            turn: None,
            operations: BTreeMap::new(),
            complete: true,
            discard: false,
        })
    }

    fn observe(&mut self, record: &Value, session_id: &str, ordinal: u64) {
        let payload = &record["payload"];
        if record["ordinal"].as_u64() != Some(ordinal)
            || matches!(record["type"].as_str(), Some("compacted" | "history_base"))
            || payload["type"] == "thread_rolled_back"
        {
            self.complete = false;
            self.discard = true;
        }
        if self.discard {
            return;
        }
        if record["type"] == "turn_context" {
            self.turn = payload["turn_id"].as_str().map(|id| {
                (
                    id.to_owned(),
                    payload["cwd"].as_str().and_then(local_absolute_path),
                )
            });
        }
        if payload["type"] == "task_complete" {
            self.turn = None;
        }
        let item = &payload["item"];
        if record["type"] != "event_msg"
            || payload["type"] != "item_completed"
            || item["type"] != "FileChange"
            || payload["thread_id"] != session_id
        {
            return;
        }
        let Some((turn, cwd)) = &self.turn else {
            self.complete = false;
            return;
        };
        let Some(id) = item["id"]
            .as_str()
            .filter(|id| !id.is_empty() && id.len() <= 1024)
        else {
            self.complete = false;
            return;
        };
        if payload["turn_id"] != turn.as_str() || self.operations.len() >= MAX_CHANGES {
            self.complete = false;
            return;
        }
        let timestamp = record["timestamp"]
            .as_str()
            .and_then(|stamp| {
                time::OffsetDateTime::parse(stamp, &time::format_description::well_known::Rfc3339)
                    .ok()
            })
            .map(time::OffsetDateTime::unix_timestamp);
        let change = timestamp
            .filter(|_| item["status"] == "completed")
            .and_then(|activity_epoch| {
                let directories = completed_directories(item, cwd.as_deref(), &mut self.complete)?;
                Some(CodexChange {
                    activity_epoch,
                    directories,
                })
            });
        self.operations
            .entry(id.into())
            .and_modify(|old| {
                if *old != change {
                    *old = None;
                    self.complete = false;
                }
            })
            .or_insert(change);
    }
}

fn completed_directories(
    item: &Value,
    cwd: Option<&Path>,
    complete: &mut bool,
) -> Option<BTreeSet<PathBuf>> {
    let Some(changes) = item["changes"]
        .as_object()
        .filter(|changes| changes.len() <= 256)
    else {
        *complete = false;
        return None;
    };
    let mut directories = BTreeSet::new();
    for (path, change) in changes {
        let rename = match change["type"].as_str() {
            Some("add") if change["content"].is_string() => None,
            Some("delete") => None,
            Some("update")
                if change["unified_diff"]
                    .as_str()
                    .is_some_and(|diff| !diff.is_empty())
                    || change["move_path"].is_string() =>
            {
                change["move_path"].as_str()
            }
            _ => {
                *complete = false;
                continue;
            }
        };
        if !change["move_path"].is_null() && rename.is_none() {
            *complete = false;
            continue;
        }
        for path in std::iter::once(path.as_str()).chain(rename) {
            if let Some(directory) = change_parent(path, cwd) {
                directories.insert(directory);
            } else {
                *complete = false;
            }
        }
    }
    Some(directories)
}

fn change_parent(path: &str, cwd: Option<&Path>) -> Option<PathBuf> {
    let path = checked_path(path)?;
    let path = if path.is_absolute() {
        local_absolute_path(path.to_str()?)?
    } else {
        if path.has_root() || matches!(path.components().next(), Some(Component::Prefix(_))) {
            return None;
        }
        cwd?.join(path)
    };
    path.parent().map(Path::to_path_buf)
}

/// Accept native absolute paths without resolving aliases or opening directories.
pub fn local_absolute_path(text: &str) -> Option<PathBuf> {
    let path = checked_path(text)?;
    #[cfg(windows)]
    if !matches!(
        path.components().next(),
        Some(Component::Prefix(prefix)) if matches!(prefix.kind(), std::path::Prefix::Disk(_))
    ) {
        return None;
    }
    path.is_absolute().then(|| path.components().collect())
}

fn checked_path(text: &str) -> Option<&Path> {
    #[cfg(windows)]
    let text = match text.strip_prefix(r"\\?\") {
        Some(disk_path)
            if disk_path.get(1..3) == Some(":\\")
                && disk_path.as_bytes()[0].is_ascii_alphabetic() =>
        {
            disk_path
        }
        Some(_) => return None,
        None => text,
    };
    if text.is_empty()
        || text.len() > 4096
        || text.contains(['\0', '\n'])
        || text.contains("://")
        || text.starts_with("//")
        || text.starts_with("\\\\")
    {
        return None;
    }
    #[cfg(not(windows))]
    if text.contains('\\') {
        return None;
    }
    let path = Path::new(text);
    (!path.components().any(|part| part == Component::ParentDir)).then_some(path)
}

#[cfg(test)]
#[path = "tests/session_history_tests.rs"]
mod tests;
