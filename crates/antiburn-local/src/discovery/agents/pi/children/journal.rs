//! Keep the facts needed for launch and branch checks while reading one row at a time.

use super::*;

pub(super) struct Journal {
    pub stat: SourceStat,
    pub id: String,
    pub parent_session: Option<String>,
    pub start: Option<i64>,
    pub entries: Vec<Entry>,
    pub by_id: HashMap<String, usize>,
}

pub(super) struct Entry {
    pub id: String,
    pub parent: Option<String>,
    pub timestamp: Option<i64>,
    pub action: Action,
    original: Option<Box<str>>,
}

pub(super) enum Action {
    Assistant(HashMap<String, Option<String>>),
    Result(Value),
    ContinueBatch,
    Other,
}

impl Action {
    fn read(row: &mut Value) -> Self {
        if row["type"] == "usage" && matches!(row["kind"].as_str(), Some("subagent" | "cache_warm"))
        {
            return Self::ContinueBatch;
        }
        if row["type"] != "message" {
            return Self::Other;
        }
        let Some(message) = row.get_mut("message") else {
            return Self::Other;
        };
        match message["role"].as_str() {
            Some("assistant") => {
                let mut calls = HashMap::new();
                for block in message["content"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|block| block["type"] == "toolCall")
                {
                    if let Some(id) = block["id"].as_str() {
                        // A duplicate call ID cannot establish ownership.
                        calls
                            .entry(id.to_owned())
                            .and_modify(|name| *name = None)
                            .or_insert_with(|| block["name"].as_str().map(str::to_owned));
                    }
                }
                Self::Assistant(calls)
            }
            Some("toolResult") => {
                // Other tools can sit between the launch and its result.
                // Keep their position in the batch, but discard their output.
                if !matches!(
                    message["toolName"].as_str(),
                    Some("subagent" | "subagent_wait")
                ) {
                    return Self::ContinueBatch;
                }
                if let Some(fields) = message.as_object_mut() {
                    fields.retain(|key, _| {
                        matches!(
                            key.as_str(),
                            "toolName" | "toolCallId" | "isError" | "details"
                        )
                    });
                }
                if let Some(details) = message.get_mut("details") {
                    if let Some(groups) =
                        details.get_mut("completions").and_then(Value::as_array_mut)
                    {
                        for group in groups {
                            retain_run_fields(group);
                        }
                    }
                    retain_run_fields(details);
                }
                Self::Result(message.take())
            }
            _ => Self::Other,
        }
    }
}

// Results can contain full worker conversations. Ownership needs only the
// run, layout and exact saved path. Keep array positions for parallel runs.
fn retain_run_fields(group: &mut Value) {
    if let Some(fields) = group.as_object_mut() {
        fields.retain(|key, _| {
            matches!(
                key.as_str(),
                "runId" | "asyncId" | "results" | "completions"
            )
        });
    }
    if let Some(results) = group.get_mut("results").and_then(Value::as_array_mut) {
        for result in results {
            if let Some(fields) = result.as_object_mut() {
                fields.retain(|key, _| {
                    matches!(key.as_str(), "runId" | "sessionFile" | "context" | "index")
                });
            }
        }
    }
}

impl Entry {
    /// A fork can serialize an identical object with different key order or spaces.
    pub fn same_record(&self, other: &Self) -> bool {
        let (Some(a), Some(b)) = (&self.original, &other.original) else {
            return false;
        };
        a == b
            || matches!((serde_json::from_str::<Value>(a), serde_json::from_str::<Value>(b)), (Ok(left), Ok(right)) if left == right)
    }
}

/// Retain launch facts for the parent and timestamps for workers. Only forks
/// need the original records to prove the exact copied branch.
pub(super) fn journal(path: &Path, budget: &mut u64, parent: bool, fork: bool) -> Option<Journal> {
    let file = source_fs::open(path).ok()?;
    let stat = SourceStat::from_open_std_file(&file)?;
    if stat.size > MAX_JOURNAL {
        return None;
    }
    *budget = budget.checked_sub(stat.size)?;
    let mut lines = BufReader::new(file.take(stat.size)).lines();
    let header: Value = serde_json::from_str(&lines.next()?.ok()?).ok()?;
    if header["type"] != "session" || header["version"] != 3 {
        return None;
    }
    let mut journal = Journal {
        stat,
        id: identity(&header)?.to_owned(),
        parent_session: header["parentSession"].as_str().map(str::to_owned),
        start: if parent {
            None
        } else {
            parse_ts(&header["timestamp"])
        },
        entries: Vec::new(),
        by_id: HashMap::new(),
    };
    for line in lines {
        let line = line.ok()?;
        let mut row: Value = serde_json::from_str(&line).ok()?;
        let id = identity(&row)?.to_owned();
        let previous = match row.get("parentId")? {
            Value::Null if journal.entries.is_empty() => None,
            Value::String(p) if journal.by_id.contains_key(p) => Some(p.clone()),
            _ => return None,
        };
        if row["type"] == "session"
            || journal.entries.len() == MAX_ENTRIES
            || journal
                .by_id
                .insert(id.clone(), journal.entries.len())
                .is_some()
        {
            return None;
        }
        journal.entries.push(Entry {
            id,
            parent: previous,
            timestamp: if parent {
                None
            } else {
                parse_ts(&row["timestamp"])
            },
            action: if parent {
                Action::read(&mut row)
            } else {
                Action::Other
            },
            original: fork.then(|| line.into_boxed_str()),
        });
    }
    (generation(path)? == journal.stat).then_some(journal)
}
