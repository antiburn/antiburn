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
    observed_at: i64,
) -> Option<FileHistory> {
    let permit = HISTORY_READERS.acquire().await.ok()?;
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        let file = source_fs::open(&path).ok()?;
        if SourceStat::from_open_std_file(&file)? != expected {
            return None;
        }
        let mut reader = BufReader::new((&file).take(MAX_READ_BYTES));
        let mut history = parse_history(&mut reader, agent, &session_id, observed_at).ok()?;
        history.complete &= expected.size <= MAX_READ_BYTES;
        if SourceStat::from_open_std_file(&source_fs::open(&path).ok()?)? != expected {
            return None;
        }
        Some(history)
    })
    .await
    .ok()
    .flatten()
}

/// Read owned Codex activity from a metadata preview. A bounded preview can
/// prove a recent event. Only a complete file can prove there is no later event.
pub fn codex_preview_history(
    preview: &str,
    complete_file: bool,
    session_id: &str,
    observed_at: i64,
) -> Option<FileHistory> {
    let mut history = parse_history(
        preview.as_bytes(),
        AgentKind::Codex,
        session_id,
        observed_at,
    )
    .ok()?;
    history.complete &= complete_file;
    Some(history)
}

/// Return Pi activity only when the caller supplied the complete, owned file.
pub fn verified_pi_activity(content: &str, session_id: &str, observed_at: i64) -> Option<i64> {
    let parsed = parse_history(content.as_bytes(), AgentKind::Pi, session_id, observed_at).ok()?;
    if parsed.complete {
        parsed.activity_epoch
    } else {
        None
    }
}

fn parse_history(
    mut reader: impl BufRead,
    agent: AgentKind,
    session_id: &str,
    observed_at: i64,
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
            AgentKind::Claude => record["sessionId"] == session_id && record["isSidechain"] != true,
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
            history.activity_epoch = history.activity_epoch.max(
                scanner::max_activity_event_epoch(text, agent).filter(|&at| at <= observed_at),
            );
        }
        if let Some(changes) = &mut thread {
            changes.observe(&record, session_id, records, observed_at);
        } else if agent == AgentKind::Codex
            && record["type"] == "event_msg"
            && payload["type"] == "item_completed"
            && payload["thread_id"] == session_id
            && payload["item"]["type"] == "FileChange"
        {
            // An unsupported rollout can still contain owned edits. Their
            // dates cannot prove activity or expiry without verified framing.
            history.complete = false;
        }
        records += 1;
    }
    if let Some(changes) = thread {
        history.complete &= changes.complete;
        if !changes.discard {
            if history.directories.is_empty()
                && let Some(cwd) = changes
                    .first_turn
                    .as_ref()
                    .and_then(|turn| changes.cwd_by_turn.get(turn))
                    .and_then(Option::as_ref)
            {
                history.directories.insert(cwd.clone());
            }
            for change in changes.operations.into_values().flatten() {
                let cwd = changes
                    .cwd_by_turn
                    .get(&change.turn)
                    .and_then(|cwd| cwd.as_deref());
                for path in change.paths {
                    let Some(directory) = change_parent(&path, cwd) else {
                        history.complete = false;
                        continue;
                    };
                    history.activity_epoch =
                        history.activity_epoch.max(Some(change.activity_epoch));
                    if history.directories.len() == MAX_DIRECTORIES
                        && !history.directories.contains(&directory)
                    {
                        history.complete = false;
                        continue;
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
    current_turn: Option<String>,
    first_turn: Option<String>,
    cwd_by_turn: BTreeMap<String, Option<PathBuf>>,
    operations: BTreeMap<String, Option<CodexChange>>,
    complete: bool,
    discard: bool,
}

#[derive(PartialEq, Eq)]
struct CodexChange {
    activity_epoch: i64,
    turn: String,
    paths: Vec<String>,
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
            current_turn: None,
            first_turn: None,
            cwd_by_turn: BTreeMap::new(),
            operations: BTreeMap::new(),
            complete: true,
            discard: false,
        })
    }

    fn observe(&mut self, record: &Value, session_id: &str, ordinal: u64, observed_at: i64) {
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
            self.current_turn = payload["turn_id"]
                .as_str()
                .filter(|id| !id.is_empty() && id.len() <= 1024)
                .filter(|_| {
                    payload["thread_id"]
                        .as_str()
                        .is_none_or(|id| id == session_id)
                })
                .map(str::to_owned);
            if let Some(turn) = &self.current_turn {
                if self.cwd_by_turn.len() >= MAX_CHANGES && !self.cwd_by_turn.contains_key(turn) {
                    self.complete = false;
                    self.current_turn = None;
                    return;
                }
                self.first_turn.get_or_insert_with(|| turn.clone());
                let cwd = payload["cwd"].as_str().and_then(local_absolute_path);
                self.cwd_by_turn
                    .entry(turn.clone())
                    .and_modify(|previous| {
                        if *previous != cwd {
                            *previous = None;
                            self.complete = false;
                        }
                    })
                    .or_insert(cwd);
            }
        }
        if payload["type"] == "task_complete" {
            self.current_turn = None;
        }
        let item = &payload["item"];
        if record["type"] != "event_msg"
            || payload["type"] != "item_completed"
            || item["type"] != "FileChange"
            || payload["thread_id"] != session_id
        {
            return;
        }
        let Some(turn) = &self.current_turn else {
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
            .filter(|&at| at <= observed_at && item["status"] == "completed")
            .and_then(|activity_epoch| {
                let paths = completed_paths(item, &mut self.complete)?;
                Some(CodexChange {
                    activity_epoch,
                    turn: turn.clone(),
                    paths,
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

fn completed_paths(item: &Value, complete: &mut bool) -> Option<Vec<String>> {
    let Some(changes) = item["changes"]
        .as_object()
        .filter(|changes| changes.len() <= 256)
    else {
        *complete = false;
        return None;
    };
    let mut paths = Vec::new();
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
        paths.extend(
            std::iter::once(path.as_str())
                .chain(rename)
                .map(str::to_owned),
        );
    }
    Some(paths)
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
