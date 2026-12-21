//! Locate saved Pi workers without following paths supplied by a transcript.

use super::*;
use crate::analysis::records::parse_ts;
use crate::discovery::{SessionSource, SourceStat, source_fs};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};

const MAX_HEADER: u64 = 64 * 1024;
const MAX_JOURNAL: u64 = 16 * 1024 * 1024;
const MAX_ENTRIES: usize = 65_536;
const MAX_FILES: usize = 1024;

fn run(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 128
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn worker(name: &str) -> bool {
    name.strip_prefix("run-")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// The path comes from a directory entry under a configured Pi sessions root.
pub(super) fn accepts(path: &Path, depth: usize, directory: bool) -> bool {
    if !directory {
        return depth == 1 || (depth > 1 && depth % 3 == 1 && layout(path).is_some());
    }
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    match depth {
        0 => true,
        _ if depth % 3 == 1 => {
            (name == "session"
                || name
                    .rsplit_once('_')
                    .is_some_and(|(prefix, id)| !prefix.is_empty() && !id.is_empty()))
                && source_fs::is_file(path.with_file_name(format!("{name}.jsonl")))
        }
        _ if depth % 3 == 2 => run(name),
        _ if path
            .parent()
            .and_then(Path::file_name)
            .is_some_and(|p| p == "forks") =>
        {
            run(name)
        }
        _ => worker(name) || name == "forks",
    }
}

/// Return the run directory name and whether the child can contain copied history.
pub(super) fn layout(path: &Path) -> Option<(&str, bool)> {
    let dir = path.parent()?;
    let inner = dir.file_name()?.to_str()?;
    let outer = dir.parent()?.file_name()?.to_str()?;
    if outer == "forks" && run(inner) && is_jsonl(path) {
        Some((inner, true))
    } else if inner == "forks" && run(outer) && is_jsonl(path) {
        Some((outer, true))
    } else if run(outer) && worker(inner) && path.file_name()? == "session.jsonl" {
        Some((outer, false))
    } else {
        None
    }
}

fn generation(path: &Path) -> Option<SourceStat> {
    let file = source_fs::open(path).ok()?;
    SourceStat::from_open_std_file(&file).filter(|stat| stat.identity.is_some())
}

fn header(path: &Path) -> Option<Value> {
    let file = source_fs::open(path).ok()?;
    let stat = SourceStat::from_open_std_file(&file)?;
    let mut line = Vec::new();
    BufReader::new(file.take(MAX_HEADER + 1))
        .read_until(b'\n', &mut line)
        .ok()?;
    if line.len() > MAX_HEADER as usize || generation(path)? != stat {
        return None;
    }
    serde_json::from_slice(&line).ok()
}

pub(super) fn matches_parent(path: &Path, id: &str) -> bool {
    header(path)
        .is_some_and(|row| row.get("id").is_none() || (row["type"] == "session" && row["id"] == id))
}

fn identity(row: &Value) -> Option<&str> {
    row["id"]
        .as_str()
        .filter(|id| !id.is_empty() && id.len() <= 128 && id.bytes().all(|b| b.is_ascii_graphic()))
}

pub(super) fn header_id(path: &Path) -> Option<String> {
    layout(path)?;
    let row = header(path)?;
    (row["type"] == "session" && row["version"] == 3).then(|| identity(&row).map(str::to_owned))?
}

/// Read a complete generation. An interrupted final line cannot establish ownership.
fn journal(path: &Path, budget: &mut u64) -> Option<(SourceStat, Vec<Value>)> {
    let file = source_fs::open(path).ok()?;
    let stat = SourceStat::from_open_std_file(&file)?;
    if stat.size > MAX_JOURNAL {
        return None;
    }
    *budget = budget.checked_sub(stat.size)?;
    let mut rows = Vec::new();
    let mut ids = HashSet::new();
    for line in BufReader::new(file.take(stat.size)).lines() {
        let line = line.ok()?;
        let row: Value = serde_json::from_str(&line).ok()?;
        let id = identity(&row)?;
        if rows.is_empty() {
            if row["type"] != "session" || row["version"] != 3 {
                return None;
            }
        } else {
            match row.get("parentId")? {
                Value::Null if ids.is_empty() => {}
                Value::String(parent) if ids.contains(parent) => {}
                _ => return None,
            }
            if row["type"] == "session" || ids.len() == MAX_ENTRIES || !ids.insert(id.to_owned()) {
                return None;
            }
        }
        rows.push(row);
    }
    (!rows.is_empty() && generation(path)? == stat).then_some((stat, rows))
}

/// Retain the launch entry for each result so waits cannot cross branches.
fn launches(rows: &[Value]) -> HashMap<(&str, &str), usize> {
    let mut batches = HashMap::new();
    let mut launches = HashMap::new();
    let mut runs = HashMap::new();
    let mut parents = HashMap::new();
    let mut consumed = HashSet::new();
    for (index, row) in rows.iter().enumerate().skip(1) {
        let Some(id) = identity(row) else {
            return HashMap::new();
        };
        let parent = row["parentId"].as_str();
        parents.insert(id, parent);
        let message = &row["message"];
        let batch = parent.and_then(|p| batches.get(p).copied());
        if row["type"] == "usage" && matches!(row["kind"].as_str(), Some("subagent" | "cache_warm"))
        {
            if let Some(batch) = batch {
                batches.insert(id, batch);
            }
            continue;
        }
        if row["type"] != "message" {
            continue;
        }
        if message["role"] == "assistant" {
            batches.insert(id, index);
            continue;
        }
        if message["role"] != "toolResult" {
            continue;
        }
        let Some(batch) = batch else { continue };
        batches.insert(id, batch);
        let Some(call) = message["toolCallId"].as_str() else {
            continue;
        };
        let Some(name @ ("subagent" | "subagent_wait")) = message["toolName"].as_str() else {
            continue;
        };
        let mut calls = rows[batch]["message"]["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|block| block["type"] == "toolCall" && block["id"] == call);
        if !calls.next().is_some_and(|block| block["name"] == name)
            || calls.next().is_some()
            || !consumed.insert((batch, call))
            || message["isError"] == true
        {
            continue;
        }
        let details = &message["details"];
        let direct = name == "subagent";
        let groups = if direct {
            std::slice::from_ref(details)
        } else {
            details["completions"]
                .as_array()
                .map_or(&[][..], Vec::as_slice)
        };
        for group in groups {
            let Some(run) = group["asyncId"]
                .as_str()
                .or_else(|| group["runId"].as_str())
            else {
                continue;
            };
            let (launch, parallel) = if direct {
                let parallel = group["results"]
                    .as_array()
                    .is_some_and(|results| results.len() > 1);
                runs.insert(run, (id, batch, parallel));
                (batch, parallel)
            } else {
                let Some(&(start, launch, parallel)) = runs.get(run) else {
                    continue;
                };
                let mut cursor = parent;
                while cursor.is_some() && cursor != Some(start) {
                    cursor = cursor.and_then(|p| parents.get(p).copied().flatten());
                }
                if cursor.is_none() {
                    continue;
                }
                (launch, parallel)
            };
            for result in group["results"].as_array().into_iter().flatten() {
                // Parallel workers can each use run-0 under a distinct run directory.
                // The batch ID still binds a wait to its original launch.
                let worker_run = match result.get("runId") {
                    None => run,
                    Some(Value::String(worker)) if worker == run || parallel => worker.as_str(),
                    _ => continue,
                };
                if let Some(file) = result["sessionFile"].as_str()
                    && let Some((dir, fork)) = layout(Path::new(file))
                    && dir == worker_run
                    && result
                        .get("context")
                        .is_none_or(|context| context == if fork { "fork" } else { "fresh" })
                    && (fork
                        || result.get("index").is_none_or(|index| {
                            Path::new(file)
                                .parent()
                                .and_then(Path::file_name)
                                .and_then(|name| name.to_str())
                                .and_then(|name| name.strip_prefix("run-"))
                                .and_then(|n| n.parse::<u64>().ok())
                                .is_some_and(|n| Some(n) == index.as_u64())
                        }))
                {
                    launches.insert((worker_run, file), launch);
                }
            }
        }
    }
    launches
}

/// Require the exact copied branch prefix. Pruned and rewritten copies stay unresolved.
fn owns_suffix(parent: &[Value], child: &[Value], launch: usize, fork: bool) -> bool {
    let Some(start) = parse_ts(&child[0]["timestamp"]) else {
        return false;
    };
    let Some(by_id) = parent
        .iter()
        .skip(1)
        .map(|row| Some((identity(row)?, row)))
        .collect::<Option<HashMap<_, _>>>()
    else {
        return false;
    };
    let mut inherited = 0;
    for row in &child[1..] {
        let Some(original) = identity(row).and_then(|id| by_id.get(id)) else {
            break;
        };
        if !fork
            || *original != row
            || (inherited > 0 && row["parentId"] != child[inherited]["id"])
            || parse_ts(&row["timestamp"]).is_none_or(|ts| ts >= start)
        {
            return false;
        }
        inherited += 1;
    }
    if fork {
        if inherited == 0 {
            return false;
        }
        let last = &child[inherited]["id"];
        let mut cursor = &parent[launch];
        while &cursor["id"] != last {
            let Some(previous) = cursor["parentId"].as_str().and_then(|p| by_id.get(p)) else {
                return false;
            };
            cursor = previous;
        }
    }
    child.len() > inherited + 1
        && (!fork || child[inherited + 1]["parentId"] == child[inherited]["id"])
        && child[inherited + 1..].iter().all(|row| {
            identity(row).is_some_and(|id| !by_id.contains_key(id))
                && parse_ts(&row["timestamp"]).is_some_and(|ts| ts >= start)
        })
}

/// Desktop folds descendants into the top-level session. Verify each edge
/// against the immediate launcher before including a descendant.
pub(super) async fn verified(parent: &Path, descendants: bool) -> BTreeMap<String, PathBuf> {
    let root = parent.with_extension("");
    if !source_fs::asynchronous::try_exists(&root)
        .await
        .unwrap_or(false)
    {
        return BTreeMap::new();
    }
    let pages = FilePages::new(vec![root], 2, if descendants { 23 } else { 2 })
        .with_layout(|path, depth, dir| accepts(path, depth + 2, dir));
    let (send, mut receive) = mpsc::channel::<DiscoveryBatch>(1);
    let collect = async move {
        let mut files = Vec::new();
        while let Some(page) = receive.recv().await {
            if files.len() + page.candidates.len() > MAX_FILES {
                return Vec::new();
            }
            files.extend(page.candidates);
        }
        files
    };
    let (_, files) = tokio::join!(pages.send(AgentKind::Pi, 64, is_jsonl, send), collect);
    if files.is_empty() {
        return BTreeMap::new();
    }
    let parent = parent.to_owned();
    match tokio::task::spawn_blocking(move || verify_tree(parent, files, MAX_JOURNAL * 4)).await {
        Ok(roster) => roster,
        Err(error) => {
            tracing::warn!(%error, "Pi worker verification stopped");
            BTreeMap::new()
        }
    }
}

pub(super) fn verify_tree(
    parent: PathBuf,
    files: Vec<SessionLog>,
    mut budget: u64,
) -> BTreeMap<String, PathBuf> {
    let mut directories = HashMap::<PathBuf, Vec<PathBuf>>::new();
    for log in files {
        if let SessionSource::File(path) = log.source
            && let Some(root) = path.ancestors().nth(3)
        {
            directories.entry(root.to_owned()).or_default().push(path);
        }
    }
    let mut queue = vec![parent];
    let mut all = BTreeMap::new();
    while let Some(parent) = queue.pop() {
        let Some(mut files) = directories.remove(&parent.with_extension("")) else {
            continue;
        };
        files.sort();
        let Some(children) = verify(&parent, files, &mut budget) else {
            continue;
        };
        for (id, path) in children {
            queue.push(path.clone());
            if all.insert(id, path).is_some() {
                return BTreeMap::new();
            }
        }
    }
    all
}

fn verify(
    parent: &Path,
    files: Vec<PathBuf>,
    budget: &mut u64,
) -> Option<BTreeMap<String, PathBuf>> {
    let (stat, rows) = journal(parent, budget)?;
    let id = identity(&rows[0])?;
    if layout(parent).is_none()
        && PiExplorer.recover_session_id_from_path(parent).as_deref() != Some(id)
    {
        return None;
    }
    let launches = launches(&rows);
    let mut found = BTreeMap::new();
    let mut seen = HashSet::new();
    for path in files {
        let Some((run, fork)) = layout(&path) else {
            continue;
        };
        let Some(&launch) = launches.get(&(run, path.to_str()?)) else {
            continue;
        };
        let Some((child_stat, child)) = journal(&path, budget) else {
            continue;
        };
        let child_id = identity(&child[0])?;
        if child_stat.identity == stat.identity
            || child_id == id
            || child[0]["parentSession"].as_str() != parent.to_str()
            || !owns_suffix(&rows, &child, launch, fork)
        {
            continue;
        }
        if seen.insert(child_id.to_owned()) {
            found.insert(child_id.to_owned(), path);
        } else {
            found.remove(child_id);
        }
    }
    (generation(parent)? == stat).then_some(found)
}
