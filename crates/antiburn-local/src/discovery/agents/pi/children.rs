//! Locate saved Pi workers without following paths supplied by a transcript.

use super::*;
use crate::analysis::records::parse_ts;
use crate::discovery::{SessionSource, SourceStat, source_fs};
use serde_json::Value;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};

mod journal;
mod roster;
use journal::{Action, Entry, Journal, journal};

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

/// Retain the launch entry for each result so waits cannot cross branches.
fn launches(rows: &[Entry]) -> Option<HashMap<(&str, &str), usize>> {
    let mut batches = HashMap::<&str, usize>::new();
    let mut launches = HashMap::new();
    let mut runs = HashMap::new();
    let mut parents = HashMap::new();
    let mut consumed = HashSet::new();
    let mut files = HashSet::new();
    let mut slots = HashMap::new();
    let mut ambiguous_runs = HashSet::new();
    let mut ambiguous_files = HashSet::new();
    let mut workers = HashMap::new();
    for (index, row) in rows.iter().enumerate() {
        let id = row.id.as_str();
        let parent = row.parent.as_deref();
        parents.insert(id, parent);
        let batch = parent.and_then(|p| batches.get(p).copied());
        if matches!(row.action, Action::ContinueBatch | Action::OtherResult(_)) {
            if let Action::OtherResult(call) = &row.action {
                let call = call.as_deref()?;
                if let Some(batch) = batch
                    && let Action::Assistant(calls) = &rows[batch].action
                    && matches!(
                        calls.get(call).and_then(Option::as_deref),
                        Some("subagent" | "subagent_wait")
                    )
                    && !consumed.contains(&(batch, call))
                {
                    return None;
                }
            }
            if let Some(batch) = batch {
                batches.insert(id, batch);
            }
            continue;
        }
        if let Action::Assistant(calls) = &row.action {
            if calls.values().any(Option::is_none) {
                return None;
            }
            batches.insert(id, index);
            continue;
        }
        let Action::Result(message) = &row.action else {
            continue;
        };
        let batch = batch?;
        batches.insert(id, batch);
        let call = message["toolCallId"].as_str()?;
        let Some(name @ ("subagent" | "subagent_wait")) = message["toolName"].as_str() else {
            continue;
        };
        let Action::Assistant(calls) = &rows[batch].action else {
            continue;
        };
        if calls.get(call).and_then(Option::as_deref) != Some(name)
            || !consumed.insert((batch, call))
        {
            return None;
        }
        if message["isError"] == true {
            continue;
        }
        let details = &message["details"];
        if details
            .get("toolCallId")
            .is_some_and(|id| !id.is_null() && id != call)
        {
            return None;
        }
        let direct = name == "subagent";
        let groups = if direct {
            std::slice::from_ref(details)
        } else {
            details["completions"]
                .as_array()
                .map_or(&[][..], Vec::as_slice)
        };
        for group in groups {
            let results = group["results"].as_array().map_or(&[][..], Vec::as_slice);
            for file in results
                .iter()
                .filter_map(|result| result["sessionFile"].as_str())
            {
                if !files.insert(file) {
                    ambiguous_files.insert(file);
                }
            }
            let Some(run) = (if direct {
                group["asyncId"].as_str()
            } else {
                None
            })
            .or_else(|| group["runId"].as_str()) else {
                continue;
            };
            let launch = if direct {
                if runs.insert(run, (id, batch)).is_some() || workers.contains_key(run) {
                    ambiguous_runs.insert(run);
                }
                if results.len() > 1 {
                    for worker in results
                        .iter()
                        .filter_map(|r| r["runId"].as_str())
                        .filter(|worker| *worker != run)
                    {
                        if workers
                            .insert(worker, run)
                            .is_some_and(|previous| previous != run)
                            || runs.contains_key(worker)
                        {
                            ambiguous_runs.insert(worker);
                        }
                    }
                }
                batch
            } else {
                let Some(&(start, launch)) = runs.get(run) else {
                    continue;
                };
                let mut cursor = rows[batch].parent.as_deref();
                while cursor.is_some() && cursor != Some(start) {
                    cursor = cursor.and_then(|p| parents.get(p).copied().flatten());
                }
                if cursor.is_none() {
                    continue;
                }
                launch
            };
            for result in results {
                let Some(file) = result["sessionFile"].as_str() else {
                    continue;
                };
                // Parallel workers can each use run-0 under a distinct run directory.
                // The batch ID still binds a wait to its original launch.
                let worker_run = match result.get("runId") {
                    None => run,
                    Some(Value::String(worker))
                        if worker == run || workers.get(worker.as_str()) == Some(&run) =>
                    {
                        worker.as_str()
                    }
                    _ => continue,
                };
                let path = Path::new(file);
                let index = path
                    .parent()
                    .and_then(Path::file_name)
                    .and_then(|name| name.to_str())
                    .and_then(|name| name.strip_prefix("run-"))
                    .and_then(|n| n.parse::<u64>().ok());
                let declared = result["index"].as_u64();
                for slot in [declared, index].into_iter().flatten() {
                    if let Some(previous) = slots.insert((worker_run, slot), file)
                        && previous != file
                    {
                        ambiguous_files.extend([previous, file]);
                    }
                }
                if let Some((dir, fork)) = layout(path)
                    && dir == worker_run
                    && result
                        .get("context")
                        .is_none_or(|context| context == if fork { "fork" } else { "fresh" })
                    && (fork
                        || result
                            .get("index")
                            .is_none_or(|saved| index == saved.as_u64()))
                {
                    launches.insert((worker_run, file), (run, launch));
                }
            }
        }
    }
    Some(
        launches
            .into_iter()
            .filter_map(|((worker, file), (run, launch))| {
                (!ambiguous_runs.contains(run)
                    && !ambiguous_runs.contains(worker)
                    && !ambiguous_files.contains(file))
                .then_some(((worker, file), launch))
            })
            .collect(),
    )
}

/// Check the complete path to the launch predecessor, even if Pi rewrote content.
fn owns_suffix(parent: &Journal, child: &Journal, launch: usize, fork: bool) -> bool {
    let Some(start) = child.start else {
        return false;
    };
    let inherited = child
        .entries
        .iter()
        .take_while(|row| parent.by_id.contains_key(&row.id))
        .count();
    if fork != (inherited > 0) || child.entries.len() <= inherited {
        return false;
    }
    if fork {
        let mut expected = parent.entries[launch].parent.as_ref();
        if child.entries[inherited].parent.as_ref() != expected {
            return false;
        }
        for row in child.entries[..inherited].iter().rev() {
            let original = &parent.entries[parent.by_id[&row.id]];
            if Some(&row.id) != expected
                || original.kind != row.kind
                || original.parent != row.parent
                || row.timestamp.is_none_or(|ts| ts >= start)
            {
                return false;
            }
            expected = original.parent.as_ref();
        }
    }
    child.entries[inherited..]
        .iter()
        .enumerate()
        .all(|(index, row)| {
            !parent.by_id.contains_key(&row.id)
                && row.timestamp.is_some_and(|ts| ts >= start)
                && (index == 0
                    || row
                        .parent
                        .as_ref()
                        .is_some_and(|id| child.by_id[id] >= inherited))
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
            if page.complete {
                return files;
            }
        }
        // An unread directory can contain a second worker with the same ID.
        Vec::new()
    };
    let (_, files) = tokio::join!(pages.send(AgentKind::Pi, 64, is_jsonl, send), collect);
    if files.is_empty() {
        return BTreeMap::new();
    }
    let parent = parent.to_owned();
    match tokio::task::spawn_blocking(move || roster::verified_tree(parent, files)).await {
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
    let rows = journal(parent, budget, true)?;
    let id = rows.id.as_str();
    if layout(parent).is_none()
        && PiExplorer.recover_session_id_from_path(parent).as_deref() != Some(id)
    {
        return None;
    }
    let launches = launches(&rows.entries)?;
    let mut found = BTreeMap::new();
    let mut seen = HashSet::new();
    for path in files {
        let Some((run, fork)) = layout(&path) else {
            continue;
        };
        let Some(&launch) = launches.get(&(run, path.to_str()?)) else {
            continue;
        };
        let Some(child) = journal(&path, budget, false) else {
            continue;
        };
        let child_id = child.id.as_str();
        if child.stat.identity == rows.stat.identity
            || child_id == id
            || child.parent_session.as_deref() != parent.to_str()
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
    (generation(parent)? == rows.stat).then_some(found)
}
