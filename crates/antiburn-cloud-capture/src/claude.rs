//! Claude child relationships from the admitted project and subagents directories.

use crate::contract::{CLAUDE_LAUNCH_SECTION, ClaudeCompanion, digest, safe_id};
use crate::discovery::ClaudeSource;
use crate::header_file::parse_object;
use crate::{
    Candidate, Error, MetadataEvidence, MetadataObservation, MetadataProducer, MetadataSection,
    MetadataSections, Relationship, Result,
};
use serde::Deserialize;

#[cfg(any(unix, windows))]
impl crate::SourceLocator {
    /// Validate saved names before constructing paths. Recheck launch owners
    /// at reservation because the family can change after the initial reopen.
    pub fn check_claude_access(
        &self,
        limits: &crate::Limits,
        allowed: &dyn Fn(&std::path::Path) -> bool,
    ) -> Result<()> {
        let session = &self.native_session_id;
        if self.format != crate::CaptureSourceKind::ClaudeJsonl || !safe_id(session) {
            return Err(Error::InvalidIdentity);
        }
        let Some(agent) = &self.native_agent_id else {
            return if allowed(&self.location.join(format!("{session}.jsonl"))) {
                Ok(())
            } else {
                Err(Error::SourceExcluded)
            };
        };
        if !safe_id(agent) || !safe_id(&format!("agent-{agent}")) {
            return Err(Error::InvalidIdentity);
        }
        let path = self
            .location
            .join(session)
            .join("subagents")
            .join(format!("agent-{agent}.jsonl"));
        if !allowed(&path) || !allowed(&path.with_extension("meta.json")) {
            return Err(Error::SourceExcluded);
        }
        crate::reopen_claude(&self.location, session, Some(agent), limits)?
            .check_claude_access(allowed)
    }
}

#[cfg(any(unix, windows))]
impl Candidate {
    /// Authorize the transcript, possible launch owners and competing child
    /// companions before reading content. A denied sibling prevents a unique proof.
    pub fn check_claude_access(&self, allowed: &dyn Fn(&std::path::Path) -> bool) -> Result<()> {
        let crate::discovery::CandidateSource::Claude(source) = &self.source else {
            return Err(Error::InvalidSource);
        };
        if !allowed(&source.path) {
            return Err(Error::SourceExcluded);
        }
        if source.native_agent_id.is_some() {
            if !allowed(&source.path.with_extension("meta.json")) {
                return Err(Error::SourceExcluded);
            }
            // A frozen capture can retain launch evidence after the companion disappears.
            launches::check_access(source, allowed)?;
        }
        Ok(())
    }
}

/// Bind only the selected child's companion to the local family observation.
fn launch_section(bytes: &[u8], call: &str, state: &str) -> MetadataSection {
    MetadataSection {
        schema: "claude-launch-conflict-v1".into(),
        producer: MetadataProducer {
            name: "antiburn-cloud-capture".into(),
            version: env!("CARGO_PKG_VERSION").into(),
            unknown_fields: Default::default(),
        },
        observation: MetadataObservation::SourcePosition {
            stream_id: "native-companion".into(),
            expanded_offset: 0,
            unknown_fields: Default::default(),
        },
        evidence: vec![MetadataEvidence::NativeStream {
            stream_id: "native-companion".into(),
            expanded_sha256: digest(bytes),
            unknown_fields: Default::default(),
        }],
        data: serde_json::json!({"state": state, "tool_use_id_sha256": digest(call.as_bytes())}),
        unknown_fields: Default::default(),
    }
}

/// A fork companion identifies copied history independently of a tool launch.
/// Without a tool ID, trust the layout only if the companion names no parent agent.
pub(super) fn child_relationship(
    candidate: &Candidate,
    source: &ClaudeSource,
    bytes: &[u8],
    sections: &mut MetadataSections,
) -> Result<Relationship> {
    if bytes.is_empty() {
        return Ok(source.relationship.clone());
    }
    let agent = source
        .native_agent_id
        .as_deref()
        .ok_or(Error::InvalidSource)?;
    let Some(meta) = ClaudeCompanion::parse(bytes, &source.native_session_id, agent) else {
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
        return Ok(if meta.parent_agent_id.is_some() {
            Relationship::Unknown
        } else {
            source.relationship.clone()
        });
    };
    if !safe_id(&call) {
        return Ok(Relationship::Unknown);
    }
    #[cfg(any(unix, windows))]
    {
        let parent = match launches::resolve(source, &call)? {
            launches::Launch::Conflict => {
                sections.insert(
                    CLAUDE_LAUNCH_SECTION.into(),
                    launch_section(bytes, &call, "conflict"),
                );
                return Ok(Relationship::Unknown);
            }
            launches::Launch::Unknown => return Ok(Relationship::Unknown),
            launches::Launch::Unique(owner) => owner,
        };
        let relationship = match parent {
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
            _ => return Ok(Relationship::Unknown),
        };
        sections.insert(
            CLAUDE_LAUNCH_SECTION.into(),
            launch_section(bytes, &call, "unique"),
        );
        Ok(relationship)
    }
    #[cfg(not(any(unix, windows)))]
    Err(Error::UnsupportedPlatform)
}

#[cfg(any(unix, windows))]
mod launches {
    use super::*;
    use crate::activity::files::scan_file;
    use crate::directory::EntryKind;
    use crate::filesystem::FileGeneration;
    use serde_json::value::RawValue;
    use std::io::Read;
    use std::time::{Duration, Instant};

    const MAX_FAMILY_BYTES: u64 = 32 * 1024 * 1024;
    const MAX_TRANSCRIPTS: usize = 128;

    /// The owner comes from the directory entry and matching native records.
    #[derive(Clone, PartialEq, Eq, PartialOrd, Ord)]
    pub(super) enum Owner {
        Root,
        Agent(String),
    }

    pub(super) enum Launch {
        Conflict,
        Unknown,
        Unique(Owner),
    }

    enum Claim {
        Competing,
        Unreadable,
        Other,
    }

    #[derive(PartialEq, Eq)]
    struct Family {
        owners: Vec<Owner>,
        sibling_companions: Vec<String>,
    }

    pub(super) fn check_access(
        source: &ClaudeSource,
        allowed: &dyn Fn(&std::path::Path) -> bool,
    ) -> Result<()> {
        let project = source.path.ancestors().nth(3).ok_or(Error::InvalidSource)?;
        for owner in family(source)?.owners {
            let path = match owner {
                Owner::Root => project.join(format!("{}.jsonl", source.native_session_id)),
                Owner::Agent(id) => {
                    let path = source.path.with_file_name(format!("agent-{id}.jsonl"));
                    // The companion can appear after the access check.
                    if !allowed(&path.with_extension("meta.json")) {
                        return Err(Error::SourceExcluded);
                    }
                    path
                }
            };
            if !allowed(&path) {
                return Err(Error::SourceExcluded);
            }
        }
        Ok(())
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
    fn family(source: &ClaudeSource) -> Result<Family> {
        let current = source
            .project
            .source_dir(&source.native_session_id)?
            .source_dir("subagents")?;
        if current.physical_identity()? != source.directory.physical_identity()? {
            return Err(Error::SourceChanged);
        }
        let mut names = Vec::new();
        let mut sibling_companions = Vec::new();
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
                if Some(agent) != source.native_agent_id.as_deref() {
                    let companion = format!("{stem}.meta.json");
                    match source.directory.kind(&companion) {
                        Ok(EntryKind::File) => sibling_companions.push(companion),
                        Err(Error::Io(std::io::ErrorKind::NotFound)) => {}
                        Err(error) => return Err(error),
                        Ok(_) => return Err(Error::InvalidSource),
                    }
                }
            }
        }
        names.sort_unstable();
        sibling_companions.sort_unstable();
        Ok(Family {
            owners: names,
            sibling_companions,
        })
    }

    /// A malformed companion blocks uniqueness but cannot establish a conflict.
    fn check_sibling(
        source: &ClaudeSource,
        name: &str,
        call: &str,
        remaining: u64,
    ) -> Result<(FileGeneration, Claim)> {
        let file = source.directory.source_file(name)?;
        #[cfg(windows)]
        let _read_pin = crate::windows::pin_source_read(&file)?;
        let pin = FileGeneration::read(&file)?;
        if pin.len() > crate::METADATA_BYTES.min(remaining) {
            return Err(Error::Limit);
        }
        let mut bytes = Vec::new();
        (&file).take(pin.len()).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != pin.len() || !pin.matches(&file)? {
            return Err(Error::SourceChanged);
        }
        let agent = name
            .strip_prefix("agent-")
            .and_then(|stem| stem.strip_suffix(".meta.json"))
            .ok_or(Error::InvalidSource)?;
        let Some(meta) = ClaudeCompanion::parse(&bytes, &source.native_session_id, agent) else {
            return Ok((pin, Claim::Unreadable));
        };
        if !meta.is_fork && meta.tool_use_id.as_deref() == Some(call) {
            return Ok((pin, Claim::Competing));
        }
        Ok((pin, Claim::Other))
    }

    /// Require one owned launch and one claimant across the entire family.
    /// The order of the files and the order of capture cannot break a tie.
    pub(super) fn resolve(source: &ClaudeSource, call: &str) -> Result<Launch> {
        let deadline = Instant::now() + Duration::from_secs(5);
        let names = family(source)?;
        let mut remaining = MAX_FAMILY_BYTES;
        let mut pins = Vec::new();
        let mut owner = None;
        let mut child_owned = false;
        let mut conflict = false;
        let mut incomplete = false;
        for name in &names.sibling_companions {
            crate::opencode::check_deadline(deadline)?;
            let (pin, claim) = check_sibling(source, name, call, remaining)?;
            conflict |= matches!(claim, Claim::Competing);
            incomplete |= matches!(claim, Claim::Unreadable);
            remaining -= pin.len();
            pins.push((&source.directory, name.clone(), pin));
            if conflict {
                break;
            }
        }
        // A competing claimant proves conflict even if the launch is missing.
        for member in names.owners.iter().filter(|_| !conflict && !incomplete) {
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
                    owner = None;
                    break;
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
        Ok(if conflict {
            Launch::Conflict
        } else if let Some(owner) = owner.filter(|_| child_owned) {
            Launch::Unique(owner)
        } else {
            Launch::Unknown
        })
    }
}
