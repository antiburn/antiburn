//! Claude child relationships from the admitted project and subagents directories.

use crate::contract::safe_id;
use crate::discovery::ClaudeSource;
use crate::header_file::parse_object;
use crate::{Candidate, Error, Relationship, Result};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Companion {
    #[serde(default)]
    is_fork: bool,
    parent_agent_id: Option<String>,
    tool_use_id: Option<String>,
}

/// A fork companion identifies copied history independently of a tool launch.
/// Only the original layout can supply a direct child without a tool ID.
pub(super) fn child_relationship(
    candidate: &Candidate,
    source: &ClaudeSource,
    bytes: &[u8],
) -> Result<Relationship> {
    if bytes.is_empty() {
        return Ok(source.relationship.clone());
    }
    let Some(meta) = std::str::from_utf8(bytes)
        .ok()
        .and_then(parse_object::<Companion>)
    else {
        return Ok(Relationship::Unknown);
    };
    let agent_key = |agent: &str| {
        candidate.scoped_key(&format!(
            "{}/subagents/agent-{agent}",
            source.native_session_id
        ))
    };
    if meta.is_fork {
        return Ok(match meta.parent_agent_id.as_deref() {
            Some(parent)
                if safe_id(parent)
                    && !parent.starts_with("agent-")
                    && Some(parent) != source.native_agent_id.as_deref() =>
            {
                Relationship::Fork {
                    parent_source_id: agent_key(parent),
                    proof: "claude-native-meta-v1".into(),
                }
            }
            _ => Relationship::Unknown,
        });
    }
    let Some(call) = meta.tool_use_id else {
        return Ok(source.relationship.clone());
    };
    if !safe_id(&call) {
        return Ok(Relationship::Unknown);
    }
    #[cfg(any(unix, windows))]
    {
        let Some(parent) = launches::unique_owner(source, &call)? else {
            return Ok(Relationship::Unknown);
        };
        Ok(match parent {
            launches::Owner::Root if meta.parent_agent_id.is_none() => source.relationship.clone(),
            launches::Owner::Agent(id)
                if meta
                    .parent_agent_id
                    .as_ref()
                    .is_none_or(|value| value == &id) =>
            {
                Relationship::Child {
                    parent_source_id: agent_key(&id),
                    proof: "claude-subagents-tool-use-v1".into(),
                }
            }
            _ => Relationship::Unknown,
        })
    }
    #[cfg(not(any(unix, windows)))]
    Err(Error::UnsupportedPlatform)
}

#[cfg(any(unix, windows))]
mod launches {
    use super::*;
    use crate::activity::files::scan_file;
    use crate::directory::EntryKind;
    use serde_json::value::RawValue;
    use std::time::{Duration, Instant};

    const MAX_FAMILY_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_TRANSCRIPTS: usize = 128;

    /// The owner comes from the directory entry and matching native records.
    #[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
    pub(super) enum Owner {
        Root,
        Agent(String),
    }

    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Record<'a> {
        session_id: Option<String>,
        agent_id: Option<String>,
        #[serde(default)]
        is_sidechain: bool,
        #[serde(rename = "type")]
        kind: Option<String>,
        #[serde(borrow)]
        message: Option<&'a RawValue>,
    }

    #[derive(Deserialize)]
    struct Message<'a> {
        role: Option<String>,
        #[serde(borrow)]
        content: Option<&'a RawValue>,
    }

    #[derive(Deserialize)]
    struct Part {
        #[serde(rename = "type")]
        kind: Option<String>,
        name: Option<String>,
        id: Option<String>,
    }

    /// Count only top-level assistant tool calls owned by this exact transcript.
    fn count_calls(record: &Record<'_>, call: &str) -> Result<usize> {
        if record.kind.as_deref() != Some("assistant") {
            return Ok(0);
        }
        let message = record
            .message
            .and_then(|raw| parse_object::<Message>(raw.get()))
            .ok_or(Error::InvalidSource)?;
        if message
            .role
            .as_deref()
            .is_some_and(|role| role != "assistant")
        {
            return Ok(0);
        }
        let Some(content) = message.content.filter(|raw| raw.get().starts_with('[')) else {
            return Ok(0);
        };
        let parts: Vec<&RawValue> =
            serde_json::from_str(content.get()).map_err(|_| Error::InvalidSource)?;
        let mut count = 0;
        for raw in parts {
            let part = parse_object::<Part>(raw.get()).ok_or(Error::InvalidSource)?;
            if part.kind.as_deref() == Some("tool_use")
                && matches!(part.name.as_deref(), Some("Agent" | "Task"))
                && part.id.as_deref() == Some(call)
            {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Enumerate only the root and exact agent transcripts. No companion value
    /// or tool argument can select a file. Repeat the inventory after scanning.
    fn family(source: &ClaudeSource) -> Result<Vec<Owner>> {
        let current = source
            .project
            .source_dir(&source.native_session_id)?
            .source_dir("subagents")?;
        if current.physical_identity()? != source.directory.physical_identity()? {
            return Err(Error::SourceChanged);
        }
        let mut names = Vec::new();
        let root = format!("{}.jsonl", source.native_session_id);
        if source.native_session_id != "audit" {
            match source.project.kind(&root) {
                Ok(EntryKind::File) => names.push(Owner::Root),
                Err(Error::Io(std::io::ErrorKind::NotFound)) => {}
                Err(error) => return Err(error),
                Ok(_) => return Err(Error::InvalidSource),
            }
        }
        for name in source
            .directory
            .source_names(source.launch_limits.discovery_entries)?
        {
            let Ok(name) = name.into_string() else {
                continue;
            };
            if let Some(stem) = name.strip_suffix(".jsonl")
                && safe_id(stem)
                && let Some(agent) = stem.strip_prefix("agent-")
                && !agent.is_empty()
            {
                if source.directory.kind(&name)? != EntryKind::File {
                    return Err(Error::InvalidSource);
                }
                names.push(Owner::Agent(agent.into()));
                if names.len() > MAX_TRANSCRIPTS {
                    return Err(Error::Limit);
                }
            }
        }
        names.sort_unstable();
        Ok(names)
    }

    /// Require one owned launch across the entire family. A copied launch
    /// cannot break a tie or identify a sibling as the parent.
    pub(super) fn unique_owner(source: &ClaudeSource, call: &str) -> Result<Option<Owner>> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let names = family(source)?;
        let mut remaining = MAX_FAMILY_BYTES;
        let mut pins = Vec::new();
        let mut owner = None;
        let mut child_owned = false;
        for member in &names {
            let (directory, name, agent) = match member {
                Owner::Root => (
                    &source.project,
                    format!("{}.jsonl", source.native_session_id),
                    None,
                ),
                Owner::Agent(id) => (
                    &source.directory,
                    format!("agent-{id}.jsonl"),
                    Some(id.as_str()),
                ),
            };
            let mut limits = (*source.launch_limits).clone();
            limits.source_bytes = limits.source_bytes.min(remaining);
            let mut calls = 0;
            let pin = scan_file(
                || directory.source_file(&name),
                &limits,
                deadline,
                |_, bytes| {
                    let record = std::str::from_utf8(bytes)
                        .ok()
                        .and_then(parse_object::<Record>)
                        .ok_or(Error::InvalidSource)?;
                    if record.session_id.as_ref() != Some(&source.native_session_id)
                        || record.agent_id.as_deref() != agent
                        || (agent.is_none() && record.is_sidechain)
                    {
                        return Ok(());
                    }
                    if agent == source.native_agent_id.as_deref()
                        && matches!(record.kind.as_deref(), Some("assistant" | "user"))
                    {
                        child_owned = true;
                    }
                    calls += count_calls(&record, call)?;
                    Ok(())
                },
            )?;
            remaining -= pin.len();
            pins.push((directory, name, pin));
            if calls > 0 {
                if calls > 1 || owner.is_some() || agent == source.native_agent_id.as_deref() {
                    return Ok(None);
                }
                owner = Some(member.clone());
            }
        }
        if family(source)? != names {
            return Err(Error::SourceChanged);
        }
        for (directory, name, pin) in pins {
            if !pin.matches(&directory.source_file(&name)?)? {
                return Err(Error::SourceChanged);
            }
        }
        crate::opencode::check_deadline(deadline)?;
        Ok(if child_owned { owner } else { None })
    }
}
