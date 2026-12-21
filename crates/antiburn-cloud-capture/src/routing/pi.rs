//! Routing observations from the Pi V3 retained linear journal.

use super::{
    RecordedGitOrigin, RepositoryActionTarget, RoutingEvidence, SuccessfulWrite, ToolRecordBinding,
    git::{self, GitAction},
};
use crate::activity::scan_file;
use crate::filesystem::FileGeneration;
use crate::header_file::{HeaderFileSource, parse_object};
use crate::{Error, Limits, ProjectEvidence, Result};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

const MAX_HEADER_BYTES: usize = 64 * 1024;
const MAX_ENTRIES: usize = 65_536;
const MAX_TOOL_RECORDS: usize = 4096;
const MAX_RETAINED_BYTES: usize = 8 * 1024 * 1024;
const MAX_OBSERVATIONS: usize = 256;
const MAX_ID_BYTES: usize = 128;
const MAX_PATH_BYTES: usize = 4096;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    #[serde(default, deserialize_with = "present_parent")]
    parent_id: Option<Option<String>>,
    #[serde(borrow)]
    parent_session: Option<&'a RawValue>,
    version: Option<u32>,
    cwd: Option<String>,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message<'a> {
    role: String,
    tool_call_id: Option<String>,
    tool_name: Option<String>,
    is_error: Option<bool>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    #[serde(borrow)]
    details: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Block<'a> {
    #[serde(rename = "type")]
    kind: String,
    id: Option<String>,
    name: Option<String>,
    #[serde(borrow)]
    arguments: Option<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct BashInput {
    command: String,
    #[serde(rename = "timeout")]
    _timeout: Option<f64>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct WriteInput {
    path: String,
    content: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditInput<'a> {
    path: String,
    #[serde(borrow)]
    edits: Vec<&'a RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Replacement {
    #[serde(rename = "oldText")]
    _old_text: String,
    #[serde(rename = "newText")]
    _new_text: String,
}

#[derive(Deserialize)]
struct Text {
    #[serde(rename = "type")]
    kind: String,
    text: String,
}

enum Action {
    Git(GitAction),
    PullRequest(String),
    Write {
        path: PathBuf,
        target: String,
        success: String,
    },
}

struct Call {
    entry_id: String,
    name: String,
    action: Option<Action>,
}

struct Journal {
    cwd: PathBuf,
    previous: Option<String>,
    entries: BTreeSet<String>,
    call_batch: Option<String>,
    calls: BTreeMap<String, Call>,
    results: BTreeSet<String>,
    bytes_left: usize,
    origin: Option<RecordedGitOrigin>,
    origin_unproved: bool,
    successful_writes: Vec<SuccessfulWrite>,
    repository_actions: Vec<RepositoryActionTarget>,
}

/// Read a pinned file and bind any observations to that generation.
pub(super) fn read(source: &HeaderFileSource, limits: &Limits) -> Result<Option<RoutingEvidence>> {
    let mut journal = None;
    let deadline = Instant::now() + Duration::from_secs(30);
    let generation = scan_file(
        || source.pin(limits).map(|(file, _)| file),
        limits,
        deadline,
        |first, raw| {
            if first {
                journal = header(raw, &source.native_session_id)?.map(Journal::new);
            } else if let Some(state) = &mut journal {
                let entry = json_object::<Entry>(raw)?;
                if !state.accepts_entry(&entry) {
                    journal = None;
                } else {
                    state.inspect(entry, raw)?;
                }
            }
            Ok(())
        },
    )?;
    journal
        .map(|journal| {
            Ok(RoutingEvidence {
                recorded_cwd: journal.cwd,
                file_generation: FileGeneration::key(&[generation])?,
                git_origin: journal.origin.filter(|_| !journal.origin_unproved),
                successful_writes: journal.successful_writes,
                repository_actions: journal.repository_actions,
            })
        })
        .transpose()
}

fn header(raw: &[u8], id: &str) -> Result<Option<PathBuf>> {
    if raw.len() > MAX_HEADER_BYTES {
        return Err(Error::Limit);
    }
    let entry = json_object::<Entry>(raw)?;
    if entry.kind != "session" || entry.id.as_deref() != Some(id) {
        return Err(Error::SourceChanged);
    }
    if entry.version != Some(3) || entry.parent_session.is_some() || entry.parent_id.is_some() {
        return Ok(None);
    }
    Ok(entry.cwd.and_then(|cwd| recorded_path(&cwd)))
}

fn json_object<'a, T: Deserialize<'a>>(raw: &'a [u8]) -> Result<T> {
    let json = std::str::from_utf8(raw).map_err(|_| Error::InvalidSource)?;
    parse_object(json).ok_or(Error::InvalidSource)
}

fn present_parent<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<Option<Option<String>>, D::Error> {
    Option::<String>::deserialize(deserializer).map(Some)
}

fn recorded_path(path: &str) -> Option<PathBuf> {
    if path.chars().any(|char| char.is_whitespace() && char != ' ')
        || (cfg!(unix) && path.contains('\\'))
    {
        return None;
    }
    ProjectEvidence::recorded(path)
        .project_path()
        .map(Path::to_owned)
}

fn write_path(cwd: Option<&Path>, path: &str) -> Option<PathBuf> {
    if path.is_empty()
        || path.len() > MAX_PATH_BYTES
        || path.starts_with(['@', '~'])
        || (cfg!(unix) && path.contains(':'))
    {
        return None;
    }
    #[cfg(windows)]
    if path.ends_with(['/', '\\']) {
        return None;
    }
    let full = if Path::new(path).is_absolute() {
        PathBuf::from(path)
    } else {
        #[cfg(windows)]
        let path = path
            .strip_prefix(".\\")
            .or_else(|| path.strip_prefix("./"))
            .unwrap_or(path);
        #[cfg(unix)]
        let path = path.strip_prefix("./").unwrap_or(path);
        // A rooted or drive-relative target can replace the recorded CWD on join.
        if path.is_empty() || path.contains(':') || Path::new(path).has_root() {
            return None;
        }
        cwd?.join(path)
    };
    recorded_path(full.to_str()?).filter(|path| path.file_name().is_some())
}

fn valid_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= MAX_ID_BYTES && id.bytes().all(|byte| byte.is_ascii_graphic())
}

/// Accounting rows carry no action. Reject extra fields that could hide a message.
fn accounting_row(raw: &[u8]) -> bool {
    let Ok(row) = serde_json::from_slice::<serde_json::Value>(raw) else {
        return false;
    };
    let usage = &row["usage"];
    matches!(row["kind"].as_str(), Some("subagent" | "cache_warm"))
        && row["timestamp"]
            .as_str()
            .and_then(crate::activity::parse_timestamp)
            .is_some()
        && ["model", "provider"]
            .iter()
            .all(|key| row[key].as_str().is_some_and(valid_id))
        && row.get("note").is_none_or(serde_json::Value::is_string)
        && row.as_object().is_some_and(|fields| {
            fields.keys().all(|key| {
                matches!(
                    key.as_str(),
                    "id" | "type"
                        | "parentId"
                        | "timestamp"
                        | "kind"
                        | "model"
                        | "provider"
                        | "note"
                        | "usage"
                )
            })
        })
        && ["input", "output", "cacheRead", "cacheWrite"]
            .iter()
            .all(|key| usage[key].is_u64())
        && usage.as_object().is_some_and(|fields| {
            fields.iter().all(|(key, value)| match key.as_str() {
                "input" | "output" | "cacheRead" | "cacheWrite" | "totalTokens" => value.is_u64(),
                "cost" => value.as_object().is_some_and(|cost| {
                    cost.iter().all(|(key, amount)| {
                        matches!(
                            key.as_str(),
                            "input" | "output" | "cacheRead" | "cacheWrite" | "total"
                        ) && amount.as_f64().is_some_and(|v| v >= 0.0)
                    })
                }),
                _ => false,
            })
        })
}

impl Journal {
    fn new(cwd: PathBuf) -> Self {
        Self {
            cwd,
            previous: None,
            entries: BTreeSet::new(),
            call_batch: None,
            calls: BTreeMap::new(),
            results: BTreeSet::new(),
            bytes_left: MAX_RETAINED_BYTES,
            origin: None,
            origin_unproved: false,
            successful_writes: Vec::new(),
            repository_actions: Vec::new(),
        }
    }

    /// Require a linear retained chain. Reject branches, copied headers and
    /// records that report a different working directory.
    fn accepts_entry(&self, entry: &Entry<'_>) -> bool {
        entry.kind != "session"
            && entry
                .cwd
                .as_ref()
                .is_none_or(|cwd| recorded_path(cwd).as_ref() == Some(&self.cwd))
            && entry.parent_id.as_ref() == Some(&self.previous)
            && entry.id.as_deref().is_some_and(valid_id)
    }

    fn inspect(&mut self, entry: Entry<'_>, raw: &[u8]) -> Result<()> {
        let id = entry.id.ok_or(Error::InvalidSource)?;
        self.spend(id.len())?;
        if self.entries.len() == MAX_ENTRIES {
            return Err(Error::Limit);
        }
        if !self.entries.insert(id.clone()) {
            return Err(Error::InvalidSource);
        }
        self.previous = Some(id.clone());
        if entry.kind == "usage" && accounting_row(raw) {
            return Ok(());
        }
        if entry.kind != "message" {
            self.call_batch = None;
            return Ok(());
        }
        let message = entry.message.ok_or(Error::InvalidSource)?;
        let message: Message<'_> = parse_object(message.get()).ok_or(Error::InvalidSource)?;
        match message.role.as_str() {
            "assistant" => {
                // A resumed session can use a new directory without rewriting
                // its header. Use only a CWD recorded with this call batch.
                let cwd = entry.cwd.as_deref().map(Path::new);
                self.inspect_calls(&id, cwd, message.content)?;
                self.call_batch = Some(id);
            }
            "toolResult" => self.inspect_result(id, message)?,
            _ => self.call_batch = None,
        }
        Ok(())
    }

    fn spend(&mut self, bytes: usize) -> Result<()> {
        self.bytes_left = self.bytes_left.checked_sub(bytes).ok_or(Error::Limit)?;
        Ok(())
    }

    /// Retain all call IDs so a second call cannot borrow another call's result.
    fn inspect_calls(
        &mut self,
        entry_id: &str,
        cwd: Option<&Path>,
        content: Option<&RawValue>,
    ) -> Result<()> {
        let content = content.ok_or(Error::InvalidSource)?;
        let blocks: Vec<Block<'_>> =
            serde_json::from_str(content.get()).map_err(|_| Error::InvalidSource)?;
        for block in blocks {
            if block.kind != "toolCall" {
                continue;
            }
            let id = block
                .id
                .filter(|id| valid_id(id))
                .ok_or(Error::InvalidSource)?;
            let name = block
                .name
                .filter(|name| valid_id(name))
                .ok_or(Error::InvalidSource)?;
            if self.calls.len() == MAX_TOOL_RECORDS {
                return Err(Error::Limit);
            }
            if self.calls.contains_key(&id) || self.results.contains(&id) {
                return Err(Error::InvalidSource);
            }
            let action = block
                .arguments
                .and_then(|args| parse_action(cwd, &name, args));
            let action_bytes = match &action {
                Some(Action::Write {
                    path,
                    target,
                    success,
                }) => path.as_os_str().len() + target.len() + success.len(),
                Some(Action::Git(GitAction::Fetch(url)) | Action::PullRequest(url)) => url.len(),
                _ => 0,
            };
            self.spend(entry_id.len() + name.len() + id.len() + action_bytes)?;
            self.calls.insert(
                id,
                Call {
                    entry_id: entry_id.to_owned(),
                    name,
                    action,
                },
            );
        }
        Ok(())
    }

    fn inspect_result(&mut self, result_entry_id: String, result: Message<'_>) -> Result<()> {
        let id = result
            .tool_call_id
            .filter(|id| valid_id(id))
            .ok_or(Error::InvalidSource)?;
        self.spend(id.len())?;
        if self.results.len() == MAX_TOOL_RECORDS {
            return Err(Error::Limit);
        }
        if !self.results.insert(id.clone()) {
            return Err(Error::InvalidSource);
        }
        let Some(call) = self.calls.get_mut(&id) else {
            return Ok(());
        };
        if self.call_batch.as_deref() != Some(call.entry_id.as_str())
            || result.is_error != Some(false)
            || result.tool_name.as_deref() != Some(call.name.as_str())
        {
            return Ok(());
        }
        let Some(action) = call.action.take() else {
            return Ok(());
        };
        let tool = ToolRecordBinding {
            call_entry_id: call.entry_id.clone(),
            call_id: id,
            result_entry_id,
        };
        match action {
            Action::Git(GitAction::ReadRemotes) => {
                self.observe_origin(result.details, result.content, tool);
            }
            Action::Git(GitAction::Fetch(url))
                if core_bash_details(result.details) && text(result.content).is_some() =>
            {
                self.repository_actions
                    .push(RepositoryActionTarget::GitFetch { url, tool });
            }
            Action::PullRequest(url)
                if core_bash_details(result.details)
                    && text(result.content)
                        .as_deref()
                        .and_then(parse_object::<PullRequestResult>)
                        .is_some_and(|result| result.url == url) =>
            {
                self.repository_actions
                    .push(RepositoryActionTarget::PullRequest { url, tool });
            }
            Action::Write {
                path,
                target,
                success,
            } if text(result.content).as_deref() == Some(&success) => {
                self.successful_writes.push(SuccessfulWrite {
                    path,
                    tool,
                    recorded_target: Some(target),
                });
            }
            _ => {}
        }
        if self.repository_actions.len() + self.successful_writes.len() > MAX_OBSERVATIONS {
            return Err(Error::Limit);
        }
        Ok(())
    }

    /// A second successful lookup must confirm the same exact URL. An empty,
    /// clipped, malformed or conflicting result leaves origin unresolved.
    fn observe_origin(
        &mut self,
        details: Option<&RawValue>,
        content: Option<&RawValue>,
        tool: ToolRecordBinding,
    ) {
        let output = text(content);
        let proof = output.as_deref().and_then(git::fetch_origin);
        match proof {
            Some(url) if core_bash_details(details) && !self.origin_unproved => {
                if let Some(known) = &self.origin {
                    self.origin_unproved = known.fetch_url != url;
                } else {
                    self.origin = Some(RecordedGitOrigin {
                        fetch_url: url.to_owned(),
                        tool,
                        recorded_cwd: Some(self.cwd.clone()),
                    });
                }
            }
            _ => self.origin_unproved = true,
        }
    }
}

fn parse_action(cwd: Option<&Path>, name: &str, args: &RawValue) -> Option<Action> {
    match name {
        "bash" => {
            let args: BashInput = parse_object(args.get())?;
            match git::action(&args.command) {
                Some(GitAction::ReadRemotes) if cwd.is_none() => None,
                Some(action) => Some(Action::Git(action)),
                None => pull_request_url(&args.command).map(|url| Action::PullRequest(url.into())),
            }
        }
        "write" => {
            let args: WriteInput = parse_object(args.get())?;
            let path = write_path(cwd, &args.path)?;
            // Pi reports the JavaScript string length, which counts UTF-16 units.
            let success = format!(
                "Successfully wrote {} bytes to {}",
                args.content.encode_utf16().count(),
                args.path
            );
            Some(Action::Write {
                path,
                target: args.path,
                success,
            })
        }
        "edit" => {
            let args: EditInput<'_> = parse_object(args.get())?;
            let path = write_path(cwd, &args.path)?;
            if args.edits.is_empty()
                || !args
                    .edits
                    .iter()
                    .all(|edit| parse_object::<Replacement>(edit.get()).is_some())
            {
                return None;
            }
            let success = format!(
                "Successfully replaced {} block(s) in {}.",
                args.edits.len(),
                args.path
            );
            Some(Action::Write {
                path,
                target: args.path,
                success,
            })
        }
        _ => None,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct PullRequestResult {
    url: String,
}

fn pull_request_url(command: &str) -> Option<&str> {
    let url = command
        .strip_prefix("gh pr view ")?
        .strip_suffix(" --json url")?;
    if url.len() > MAX_PATH_BYTES {
        return None;
    }
    let path = url.strip_prefix("https://github.com/")?;
    let mut components = path.split('/');
    let owner = components.next()?;
    let repository = components.next()?;
    let kind = components.next()?;
    let number = components.next()?;
    if owner.is_empty()
        || !owner
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-')
        || repository.is_empty()
        || matches!(repository, "." | "..")
        || repository.ends_with(".git")
        || !repository
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
        || kind != "pull"
        || number.starts_with('0')
        || !number.bytes().all(|byte| byte.is_ascii_digit())
        || number.parse::<u64>().ok()? == 0
        || components.next().is_some()
    {
        return None;
    }
    Some(url)
}

fn text(body: Option<&RawValue>) -> Option<String> {
    let [text] = serde_json::from_str::<[Text; 1]>(body?.get()).ok()?;
    (text.kind == "text").then_some(text.text)
}

/// Pinned core Bash emits no detail fields for an unclipped result.
fn core_bash_details(details: Option<&RawValue>) -> bool {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Empty {}
    details.is_none_or(|details| parse_object::<Empty>(details.get()).is_some())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn only_known_accounting_rows_preserve_a_write_binding() {
        for (kind, count) in [("cache_warm", 1), ("subagent", 1), ("unknown", 0)] {
            let cwd = std::env::temp_dir().join("synthetic-project");
            let mut state = Journal::new(cwd.clone());
            let rows = [
                json!({"type":"message","id":"call","parentId":null,"cwd":cwd,"message":{"role":"assistant","content":[{"type":"toolCall","name":"write","id":"w","arguments":{"path":"a","content":"x"}}]}}),
                json!({"type":"usage","id":"usage","parentId":"call","kind":kind,"timestamp":"2026-01-01T00:00:01Z","model":"m","provider":"p","usage":{"input":1,"output":2,"cacheWrite":0,"cacheRead":0}}),
                json!({"type":"message","id":"result","parentId":"usage","message":{"role":"toolResult","toolCallId":"w","toolName":"write","isError":false,"content":[{"type":"text","text":"Successfully wrote 1 bytes to a"}]}}),
            ];
            for row in rows {
                let raw = serde_json::to_vec(&row).unwrap();
                let entry = json_object::<Entry>(&raw).unwrap();
                assert!(state.accepts_entry(&entry));
                state.inspect(entry, &raw).unwrap();
            }
            assert_eq!(state.successful_writes.len(), count);
        }
    }
}
