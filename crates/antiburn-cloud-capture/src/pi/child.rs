//! Prove a saved Pi delegation using two independently admitted files.

use super::{
    Candidate, CandidateSource, Error, FileGeneration, HeaderFileSource, Limits, MetadataSections,
    Relationship, Result, candidate, parse_object,
};
use crate::activity::scan_file;
use crate::contract::{hex, safe_id};
use crate::{MetadataEvidence, MetadataObservation, MetadataProducer, MetadataSection};
use serde::Deserialize;
use serde_json::{json, value::RawValue};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::Arc;
use std::time::{Duration, Instant};

const PROOF: &str = "pi-subagents-v1";
const SECTION: &str = "pi.subagent";

/// Keep both file generations until the spool freezes the native bytes.
pub(crate) struct ChildProof {
    pub(crate) parent: HeaderFileSource,
    parent_generation: FileGeneration,
    generation: FileGeneration,
    limits: Limits,
    pub(crate) inherited: usize,
    section: MetadataSection,
}

impl std::fmt::Debug for ChildProof {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChildProof").finish_non_exhaustive()
    }
}

impl ChildProof {
    /// Reopen the directories by name. A retained handle alone can still
    /// read the old tree after a move or a link replacement.
    pub(crate) fn verify(
        &self,
        source: &HeaderFileSource,
        generation: &FileGeneration,
    ) -> Result<()> {
        for file in [source, &self.parent] {
            file.source_root_identity(file.path.parent().ok_or(Error::InvalidSource)?)?;
        }
        if generation != &self.generation
            || source.pin(&self.limits)?.1 != self.generation
            || self.parent.pin(&self.limits)?.1 != self.parent_generation
        {
            return Err(Error::SourceChanged);
        }
        if let Some(proof) = &self.parent.pi_child {
            proof.verify(&self.parent, &self.parent_generation)?;
        }
        Ok(())
    }

    pub(super) fn metadata(
        &self,
        source: &HeaderFileSource,
        generation: &FileGeneration,
        mut sections: MetadataSections,
    ) -> Result<(Relationship, MetadataSections)> {
        self.verify(source, generation)?;
        if sections
            .insert(SECTION.into(), self.section.clone())
            .is_some()
        {
            return Err(Error::InvalidMetadata);
        }
        crate::validate_sections(&sections)?;
        Ok((
            Relationship::Child {
                parent_source_id: format!("pi/{}", self.parent.native_session_id),
                proof: PROOF.into(),
            },
            sections,
        ))
    }
}

struct Layout<'a> {
    run: &'a str,
    index: Option<u32>,
    file: &'a str,
}

impl<'a> Layout<'a> {
    fn read(path: &'a Path, id: &str, parent: &Path, configured: Option<&Path>) -> Option<Self> {
        let file = path.to_str()?;
        let dir = path.parent()?;
        let outer = dir.parent()?;
        let root = outer.parent()?;
        let (run, index) = if outer.file_name()? == "forks" {
            let (prefix, suffix) = path
                .file_name()?
                .to_str()?
                .strip_suffix(".jsonl")?
                .rsplit_once('_')?;
            if prefix.is_empty() || suffix != id {
                return None;
            }
            (dir.file_name()?.to_str()?, None)
        } else {
            let number = dir.file_name()?.to_str()?.strip_prefix("run-")?;
            let index = number.parse::<u32>().ok()?;
            if path.file_name()? != "session.jsonl" || number != index.to_string() {
                return None;
            }
            (outer.file_name()?.to_str()?, Some(index))
        };
        match configured {
            None if root != parent.with_extension("") => return None,
            Some(base) if index.is_none() && root != base.join(run) => return None,
            Some(base) if index.is_some() && root != base => return None,
            _ => {}
        }
        safe_id(run).then_some(Self { run, index, file })
    }
}

impl Candidate {
    /// Verify a fresh or forked Pi child against its independently authorized
    /// unscoped parent. Authorize both files for local reads before this call.
    /// Scope and admit the returned child separately. Run on a blocking worker.
    pub fn reopen_pi_child(
        path: &Path,
        expected_id: &str,
        parent: &Self,
        limits: &Limits,
    ) -> Result<Self> {
        Self::verify_pi_child(path, expected_id, parent, None, limits)
    }

    /// Check a child in a separately authorized Pi session directory. The
    /// caller must verify that both files belong to the same source scope.
    /// Never take `directory` from a transcript or a tool result.
    /// Use this for direct capture only. A saved `SourceLocator` can reopen
    /// only children stored under the parent's session stem.
    pub fn reopen_configured_pi_child(
        path: &Path,
        expected_id: &str,
        parent: &Self,
        directory: &Path,
        limits: &Limits,
    ) -> Result<Self> {
        Self::verify_pi_child(path, expected_id, parent, Some(directory), limits)
    }

    fn verify_pi_child(
        path: &Path,
        expected_id: &str,
        parent: &Self,
        configured: Option<&Path>,
        limits: &Limits,
    ) -> Result<Self> {
        limits.validate()?;
        if parent.source_scope.is_some() {
            return Err(Error::InvalidIdentity);
        }
        let CandidateSource::Pi(parent) = &parent.source else {
            return Err(Error::InvalidSource);
        };
        let mut ancestor = Some(parent);
        for _ in 0..8 {
            let Some(source) = ancestor else { break };
            if source.native_session_id == expected_id {
                return Err(Error::InvalidIdentity);
            }
            ancestor = source.pi_child.as_ref().map(|proof| &proof.parent);
        }
        if ancestor.is_some() {
            return Err(Error::Limit);
        }
        let layout = Layout::read(path, expected_id, &parent.path, configured)
            .ok_or(Error::InvalidSource)?;
        let mut child = HeaderFileSource::new(path, expected_id, |_| true)?;
        if let Some(root) = configured {
            child.source_root_identity(root)?;
        } else {
            let root = parent.path.parent().ok_or(Error::InvalidSource)?;
            if parent.source_root_identity(root)? != child.source_root_identity(root)? {
                return Err(Error::SourceChanged);
            }
        }
        let deadline = Instant::now() + Duration::from_secs(30);
        let mut launch = Launch::default();
        let mut history = Chain::default();
        let skip = parent.pi_child.as_ref().map_or(0, |proof| proof.inherited);
        let parent_generation = scan_file(
            || parent.pin(limits).map(|pair| pair.0),
            limits,
            deadline,
            |first, raw| {
                if first {
                    return header(
                        raw,
                        &parent.native_session_id,
                        parent
                            .pi_child
                            .as_ref()
                            .map(|proof| proof.parent.path.as_path()),
                    );
                }
                let entry = history.append(raw)?;
                if history.ids.len() > skip && entry.kind == "message" {
                    let message = entry.message.ok_or(Error::InvalidSource)?;
                    let position = history.ids.len() - 1;
                    launch.inspect(
                        message,
                        &entry.id,
                        position,
                        &mut history.entries[position].branch,
                        &layout,
                    )?;
                }
                Ok(())
            },
        )?;
        let (launch_id, position) = launch.call.ok_or(Error::InvalidSource)?;
        let result_id = launch.result.ok_or(Error::InvalidSource)?;
        let mut prefix = Vec::new();
        if layout.index.is_none() {
            let mut parent = history.entries[position].parent;
            while let Some(index) = parent {
                prefix.push(index);
                parent = history.entries[index].parent;
            }
            if prefix.is_empty() {
                return Err(Error::InvalidSource);
            }
            prefix.reverse();
        }
        let inherited = prefix.len();
        let mut chain = Chain::default();
        let mut hash = Sha256::new();
        let mut offset = 0;
        let generation = scan_file(
            || child.pin(limits).map(|pair| pair.0),
            limits,
            deadline,
            |first, raw| {
                hash.update(raw);
                if first {
                    offset += raw.len() as u64;
                    return header(raw, expected_id, Some(&parent.path));
                }
                let position = chain.ids.len();
                let entry = chain.append(raw)?;
                let previous = chain.entries[position].parent;
                // The first owned entry anchors every branch after the copied chain.
                if position <= inherited && previous != position.checked_sub(1)
                    || position > inherited && previous.is_none_or(|index| index < inherited)
                {
                    return Err(Error::InvalidSource);
                }
                if position < inherited {
                    // Pruning can rewrite content. The original entry IDs, types
                    // and full ancestry must still reach the launch predecessor.
                    if history.ids.get(&entry.id) != Some(&(prefix[position], entry.kind)) {
                        return Err(Error::InvalidSource);
                    }
                    offset += raw.len() as u64;
                } else if history.ids.contains_key(&entry.id) {
                    return Err(Error::InvalidSource);
                }
                Ok(())
            },
        )?;
        if chain.ids.len() <= inherited {
            return Err(Error::InvalidSource);
        }
        let section = MetadataSection {
            schema: PROOF.into(),
            producer: MetadataProducer {
                name: "antiburn-cloud-capture".into(),
                version: env!("CARGO_PKG_VERSION").into(),
                unknown_fields: Default::default(),
            },
            observation: MetadataObservation::SourcePosition {
                stream_id: "transcript".into(),
                expanded_offset: offset,
                unknown_fields: Default::default(),
            },
            evidence: vec![MetadataEvidence::NativeStream {
                stream_id: "transcript".into(),
                expanded_sha256: hex(&hash.finalize()),
                unknown_fields: Default::default(),
            }],
            data: json!({
                "launch_entry_id": launch_id,
                "result_entry_id": result_id,
                "run_id": layout.run,
                "inherited_entries": inherited,
                "session_file_sha256": hex(&Sha256::digest(layout.file.as_bytes())),
            }),
            unknown_fields: Default::default(),
        };
        let proof = ChildProof {
            parent: parent.clone(),
            parent_generation,
            generation,
            limits: limits.clone(),
            inherited,
            section,
        };
        proof.verify(&child, &proof.generation)?;
        child.pi_child = Some(Arc::new(proof));
        Ok(candidate(child))
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Header {
    #[serde(rename = "type")]
    kind: String,
    version: u32,
    id: String,
    parent_session: Option<String>,
}

fn header(raw: &[u8], id: &str, parent: Option<&Path>) -> Result<()> {
    if raw.len() > 64 * 1024 {
        return Err(Error::Limit);
    }
    let header: Header = object(raw)?;
    if header.kind != "session"
        || header.version != 3
        || header.id != id
        || header
            .parent_session
            .as_deref()
            .map(Path::new)
            .map(Path::as_os_str)
            != parent.map(Path::as_os_str)
    {
        return Err(Error::InvalidSource);
    }
    Ok(())
}

fn object<'a, T: Deserialize<'a>>(raw: &'a [u8]) -> Result<T> {
    parse_object(std::str::from_utf8(raw).map_err(|_| Error::InvalidSource)?)
        .ok_or(Error::InvalidSource)
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Entry<'a> {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(borrow)]
    parent_id: &'a RawValue,
    #[serde(borrow)]
    message: Option<&'a RawValue>,
}

#[derive(Default)]
struct Chain {
    ids: HashMap<String, (usize, String)>,
    entries: Vec<Ancestor>,
}

struct Ancestor {
    parent: Option<usize>,
    branch: Branch,
}

#[derive(Clone, Copy, Default)]
struct Branch {
    batch: Option<usize>,
    launched: bool,
    launched_before_batch: bool,
}

impl Chain {
    /// Inherit proof state only through an earlier parent in the same file.
    fn append<'a>(&mut self, raw: &'a [u8]) -> Result<Entry<'a>> {
        if self.ids.len() >= 65_536 {
            return Err(Error::Limit);
        }
        let entry: Entry = object(raw)?;
        let parent: Option<String> =
            serde_json::from_str(entry.parent_id.get()).map_err(|_| Error::InvalidSource)?;
        if !safe_id(&entry.id)
            || !matches!(
                entry.kind.as_str(),
                "message"
                    | "usage"
                    | "model_change"
                    | "thinking_level_change"
                    | "compaction"
                    | "branch_summary"
                    | "custom"
                    | "custom_message"
                    | "label"
                    | "session_info"
                    | "context_edit"
            )
        {
            return Err(Error::InvalidSource);
        }
        let parent = match parent {
            Some(id) => Some(self.ids.get(&id).ok_or(Error::InvalidSource)?.0),
            None if self.entries.is_empty() => None,
            None => return Err(Error::InvalidSource),
        };
        if self
            .ids
            .insert(entry.id.clone(), (self.entries.len(), entry.kind.clone()))
            .is_some()
        {
            return Err(Error::InvalidSource);
        }
        let branch = parent
            .map(|index| self.entries[index].branch)
            .unwrap_or_default();
        self.entries.push(Ancestor { parent, branch });
        Ok(entry)
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Message<'a> {
    role: String,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
    tool_name: Option<String>,
    tool_call_id: Option<String>,
    #[serde(borrow)]
    is_error: Option<&'a RawValue>,
    #[serde(borrow)]
    details: Option<&'a RawValue>,
}

#[derive(Deserialize)]
struct Block {
    #[serde(rename = "type")]
    kind: String,
    name: Option<String>,
    id: Option<String>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Details {
    tool_call_id: Option<String>,
    run_id: Option<String>,
    async_id: Option<String>,
    #[serde(default)]
    results: Vec<Saved>,
    #[serde(default)]
    completions: Vec<Completion>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Completion {
    run_id: String,
    #[serde(default)]
    results: Vec<Saved>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Saved {
    index: Option<u32>,
    run_id: Option<String>,
    session_file: Option<String>,
    context: Option<String>,
}

#[derive(Default)]
struct Launch {
    pending: HashMap<(usize, String), (String, String)>,
    calls: usize,
    call: Option<(String, usize)>,
    run: Option<String>,
    batches: HashSet<String>,
    result: Option<String>,
}

impl Launch {
    fn inspect(
        &mut self,
        raw: &RawValue,
        entry: &str,
        position: usize,
        branch: &mut Branch,
        layout: &Layout<'_>,
    ) -> Result<()> {
        let message: Message = object(raw.get().as_bytes())?;
        if message.role != "toolResult" {
            branch.batch = None;
        }
        if message.role == "assistant" {
            branch.batch = Some(position);
            branch.launched_before_batch = branch.launched;
            let mut seen = HashSet::new();
            let content = message.content.ok_or(Error::InvalidSource)?;
            let blocks: Vec<Block> =
                serde_json::from_str(content.get()).map_err(|_| Error::InvalidSource)?;
            for block in blocks {
                if block.kind != "toolCall" {
                    continue;
                }
                let name = block.name.ok_or(Error::InvalidSource)?;
                let id = block.id.ok_or(Error::InvalidSource)?;
                self.calls += 1;
                if self.calls > 4096 || id.is_empty() || id.len() > 512 || !seen.insert(id.clone())
                {
                    return Err(Error::InvalidSource);
                }
                if matches!(name.as_str(), "subagent" | "subagent_wait") {
                    self.pending.insert((position, id), (name, entry.into()));
                }
            }
        } else if message.role == "toolResult" {
            let id = message.tool_call_id.ok_or(Error::InvalidSource)?;
            // Two results for one call leave its outcome ambiguous, even on sibling branches.
            let pending = branch.batch.and_then(|batch| {
                self.pending
                    .remove(&(batch, id.clone()))
                    .map(|(name, call)| (name, call, batch))
            });
            let Some((name, call, before)) = pending else {
                if matches!(
                    message.tool_name.as_deref(),
                    Some("subagent" | "subagent_wait")
                ) {
                    return Err(Error::InvalidSource);
                }
                return Ok(());
            };
            if Some(&name) != message.tool_name.as_ref() {
                return Err(Error::InvalidSource);
            }
            if message.is_error.is_some_and(|flag| flag.get() == "true") {
                return Ok(());
            }
            let Some(raw) = message.details else {
                return Ok(());
            };
            let details: Details = object(raw.get().as_bytes())?;
            if details
                .tool_call_id
                .as_ref()
                .is_some_and(|saved| saved != &id)
            {
                return Err(Error::InvalidSource);
            }
            if name == "subagent" {
                let run = details.async_id.or(details.run_id);
                let parallel = details.results.len() > 1;
                // An async batch can list its workers before it saves their files.
                let worker = parallel
                    && details
                        .results
                        .iter()
                        .any(|saved| saved.run_id.as_deref() == Some(layout.run));
                if let Some(id) = &run
                    && !self.batches.insert(id.clone())
                    && (worker || self.run.as_ref() == Some(id))
                {
                    return Err(Error::InvalidSource);
                }
                if run.as_deref() != Some(layout.run) && !worker {
                    if details
                        .results
                        .iter()
                        .any(|saved| saved.session_file.as_deref() == Some(layout.file))
                    {
                        return Err(Error::InvalidSource);
                    }
                    return Ok(());
                }
                if self.call.replace((call, before)).is_some() {
                    return Err(Error::InvalidSource);
                }
                self.run = Some(run.ok_or(Error::InvalidSource)?);
                branch.launched = true;
                self.match_results(&details.results, layout, entry)?;
            } else if name == "subagent_wait" {
                for completion in details.completions {
                    if branch.launched_before_batch && Some(&completion.run_id) == self.run.as_ref()
                    {
                        self.match_results(&completion.results, layout, entry)?;
                    } else if completion
                        .results
                        .iter()
                        .any(|saved| saved.session_file.as_deref() == Some(layout.file))
                    {
                        return Err(Error::InvalidSource);
                    }
                }
            }
        }
        Ok(())
    }

    fn match_results(&mut self, results: &[Saved], layout: &Layout<'_>, entry: &str) -> Result<()> {
        for saved in results {
            let run = saved.run_id.as_deref().or(self.run.as_deref());
            if saved.session_file.as_deref() != Some(layout.file) {
                if run != Some(layout.run) {
                    continue;
                }
                if let Some(file) = &saved.session_file
                    && let Some(index) = layout.index
                    && (saved.index == Some(index)
                        || Path::new(file).ends_with(format!("run-{index}/session.jsonl")))
                {
                    return Err(Error::InvalidSource);
                }
                continue;
            }
            let context = if layout.index.is_some() {
                "fresh"
            } else {
                "fork"
            };
            if self.result.is_some()
                || run != Some(layout.run)
                || saved
                    .context
                    .as_deref()
                    .is_some_and(|value| value != context)
                || (layout.index.is_some() && saved.index.is_some() && saved.index != layout.index)
            {
                return Err(Error::InvalidSource);
            }
            self.result = Some(entry.into());
        }
        Ok(())
    }
}
