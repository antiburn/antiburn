//! Exact CLI transcripts admitted by same-session chat metadata.

#[path = "../activity/cursor_cli.rs"]
mod activity;
#[cfg(test)]
#[path = "tests/cli_integration_tests.rs"]
mod tests;

use super::safe_id;
use crate::directory::{Directory, EntryKind};
use crate::filesystem::FileGeneration;
use crate::opencode::check_deadline;
use crate::{Error, Limits, METADATA_BYTES, ProjectEvidence, ProjectSelection, Result};
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::collections::{BTreeMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

/// Bind the transcript and its folder proof to the same authorized Cursor root.
#[derive(Debug)]
pub(super) struct CliRoot {
    path: PathBuf,
    project_key: String,
    projects: Directory,
    transcripts: Directory,
    chats: Directory,
}

/// Keep exact source handles; the resolved metadata workspace cannot change.
#[derive(Clone, Debug)]
pub(super) struct CliSource {
    pub(super) path: PathBuf,
    pub(super) id: String,
    root: Arc<CliRoot>,
    directory: Arc<Directory>,
    metadata: ChatProof,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ChatMetadata {
    schema_version: u32,
    has_conversation: bool,
    cwd: String,
    #[serde(default)]
    updated_at_ms: serde_json::Value,
    agent_id: Option<String>,
    subagent_info: Option<SubagentInfo>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SubagentInfo {
    parent_agent_id: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChatProof {
    workspace: String,
    project: ProjectEvidence,
    updated_at: Option<i64>,
    parent: Option<String>,
}

/// Keep the legacy root locator separate from exact child file locators.
pub(super) fn locator<'a>(path: &'a Path, id: &str) -> Result<(&'a Path, Option<&'a str>)> {
    if path.ends_with("agent-transcripts") {
        return Ok((path, None));
    }
    let children = path.parent().ok_or(Error::InvalidSource)?;
    let parent = children.parent().ok_or(Error::InvalidSource)?;
    let name = parent
        .file_name()
        .and_then(|s| s.to_str())
        .ok_or(Error::InvalidSource)?;
    if !safe_id(name)
        || name == id
        || !children.ends_with("subagents")
        || children.join(format!("{id}.jsonl")) != path
    {
        return Err(Error::IdentityMismatch);
    }
    Ok((parent.parent().ok_or(Error::InvalidSource)?, Some(name)))
}

/// Count mirrors across projects, but return IDs only for the authorized root.
#[derive(Default)]
pub(super) struct TranscriptIndex {
    local: BTreeMap<String, Option<String>>,
    seen: HashSet<String>,
    duplicates: HashSet<String>,
}

impl TranscriptIndex {
    fn record(&mut self, local: bool, id: &str, parent: Option<&str>) {
        if !self.seen.insert(id.into()) {
            self.duplicates.insert(id.into());
        }
        if local {
            self.local.insert(id.into(), parent.map(str::to_owned));
        }
    }

    pub(super) fn ids(&self) -> Vec<String> {
        self.local.keys().cloned().collect()
    }

    pub(super) fn parent(&self, id: &str) -> Result<Option<&str>> {
        if self.duplicates.contains(id) {
            return Err(Error::UnsupportedSource);
        }
        self.local
            .get(id)
            .map(Option::as_deref)
            .ok_or(Error::Io(ErrorKind::NotFound))
    }
}

#[derive(Deserialize)]
struct FirstRecord<'a> {
    role: String,
    #[serde(borrow)]
    message: FirstMessage<'a>,
}

#[derive(Deserialize)]
struct FirstMessage<'a> {
    #[serde(borrow)]
    content: &'a RawValue,
}

/// Hold one transcript generation across reservation without reading its bytes.
pub(super) struct PinnedTranscript {
    file: File,
    before: FileGeneration,
}

impl PinnedTranscript {
    pub(super) fn len(&self) -> u64 {
        self.before.len()
    }

    /// Return the file generation pinned across reservation.
    pub(super) fn generation(&self) -> &FileGeneration {
        &self.before
    }
}

impl CliRoot {
    /// Open the transcript root and chat metadata root relative to one `.cursor`.
    pub(super) fn open(path: &Path) -> Result<Arc<Self>> {
        let project = path.parent().ok_or(Error::InvalidSource)?;
        let projects = project.parent().ok_or(Error::InvalidSource)?;
        let cursor = projects.parent().ok_or(Error::InvalidSource)?;
        if path
            .file_name()
            .is_none_or(|name| name != "agent-transcripts")
            || projects.file_name().is_none_or(|name| name != "projects")
            || cursor.file_name().is_none_or(|name| name != ".cursor")
        {
            return Err(Error::InvalidSource);
        }
        let project = project
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(Error::InvalidSource)?;
        let cursor = Directory::source(cursor)?;
        let projects = cursor.source_dir("projects")?;
        let transcripts = projects
            .source_dir(project)?
            .source_dir("agent-transcripts")?;
        let chats = cursor.source_dir("chats")?;
        Ok(Arc::new(Self {
            path: path.to_owned(),
            project_key: project.into(),
            projects,
            transcripts,
            chats,
        }))
    }

    /// Share one entry budget across all project, session and child names.
    pub(super) fn index(
        &self,
        limits: &Limits,
        deadline: Instant,
        target: Option<&str>,
    ) -> Result<TranscriptIndex> {
        self.transcripts.verify_path(&self.path)?;
        self.projects
            .verify_path(self.path.ancestors().nth(2).ok_or(Error::InvalidSource)?)?;
        let mut index = TranscriptIndex::default();
        let mut remaining = limits.discovery_entries;
        let mut names = |directory: &Directory| -> Result<Vec<String>> {
            check_deadline(deadline)?;
            let entries = directory.source_names(remaining)?;
            remaining -= entries.len();
            Ok(entries
                .into_iter()
                .filter_map(|name| name.into_string().ok())
                .collect())
        };
        for project in names(&self.projects)? {
            check_deadline(deadline)?;
            if self.projects.kind(&project)? != EntryKind::Directory {
                continue;
            }
            let local = project == self.project_key;
            let directory = self.projects.source_dir(&project)?;
            let root = match directory.source_dir("agent-transcripts") {
                Ok(root) => root,
                Err(Error::Io(ErrorKind::NotFound)) => continue,
                Err(error) => return Err(error),
            };
            for id in names(&root)? {
                check_deadline(deadline)?;
                if !safe_id(&id) || root.kind(&id)? != EntryKind::Directory {
                    continue;
                }
                let session = root.source_dir(&id)?;
                if target.is_none_or(|target| target == id) && transcript_exists(&session, &id)? {
                    index.record(local, &id, None);
                }
                let children = match session.source_dir("subagents") {
                    Ok(children) => children,
                    Err(Error::Io(ErrorKind::NotFound)) => continue,
                    Err(error) => return Err(error),
                };
                if let Some(child) = target {
                    if transcript_exists(&children, child)? {
                        index.record(local, child, Some(&id));
                    }
                } else {
                    for file in names(&children)? {
                        if let Some(child) = file.strip_suffix(".jsonl").filter(|id| safe_id(id)) {
                            index.record(local, child, Some(&id));
                        }
                    }
                }
            }
        }
        Ok(index)
    }

    /// Bind one transcript and look up the unique same-ID chat sidecar.
    /// Return `None` when a supported sidecar declares no conversation.
    pub(super) fn reopen(
        self: &Arc<Self>,
        id: &str,
        parent: Option<&str>,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<Option<CliSource>> {
        self.reopen_with_access(id, parent, limits, deadline, &|_| true)
    }

    fn reopen_with_access(
        self: &Arc<Self>,
        id: &str,
        parent: Option<&str>,
        limits: &Limits,
        deadline: Instant,
        allowed: &dyn Fn(&Path) -> bool,
    ) -> Result<Option<CliSource>> {
        let mut directory = self.transcripts.source_dir(parent.unwrap_or(id))?;
        let mut path = self.path.join(parent.unwrap_or(id));
        if parent.is_some() {
            directory = directory.source_dir("subagents")?;
            path.push("subagents");
        }
        path.push(format!("{id}.jsonl"));
        if !allowed(&path) {
            return Err(Error::SourceExcluded);
        }
        if directory.kind(&format!("{id}.jsonl"))? != EntryKind::File {
            return Err(Error::InvalidSource);
        }
        let Some(proof) = self.metadata(id, parent, limits, deadline, allowed)? else {
            return Ok(None);
        };
        Ok(Some(CliSource {
            path,
            id: id.into(),
            root: self.clone(),
            directory: Arc::new(directory),
            metadata: proof,
        }))
    }

    /// Find the unique sidecar by name without reading any chat bytes.
    fn chat_directory(
        &self,
        id: &str,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<(String, Directory, PathBuf)> {
        let chats = self
            .path
            .ancestors()
            .nth(3)
            .ok_or(Error::InvalidSource)?
            .join("chats");
        self.chats.verify_path(&chats)?;
        let mut matched = None;
        for name in self.chats.source_names(limits.discovery_entries)? {
            check_deadline(deadline)?;
            let Ok(name) = name.into_string() else {
                continue;
            };
            match self.chats.kind(&name) {
                Ok(EntryKind::Directory) => {}
                Ok(_) | Err(Error::Io(ErrorKind::NotFound)) => continue,
                Err(error) => return Err(error),
            }
            let session = match self
                .chats
                .source_dir(&name)
                .and_then(|workspace| workspace.source_dir(id))
            {
                Ok(session) => session,
                Err(Error::Io(ErrorKind::NotFound)) => continue,
                Err(error) => return Err(error),
            };
            let kind = match session.kind("meta.json") {
                Ok(kind) => kind,
                Err(Error::Io(ErrorKind::NotFound)) => continue,
                Err(error) => return Err(error),
            };
            if kind != EntryKind::File || matched.is_some() {
                return Err(Error::UnsupportedSource);
            }
            matched = Some((name, session));
        }
        let (name, directory) = matched.ok_or(Error::Io(ErrorKind::NotFound))?;
        let chat = chats.join(&name).join(id);
        Ok((name, directory, chat))
    }

    /// Check the exact proof files before reading the first sidecar byte.
    fn metadata(
        &self,
        id: &str,
        parent: Option<&str>,
        limits: &Limits,
        deadline: Instant,
        allowed: &dyn Fn(&Path) -> bool,
    ) -> Result<Option<ChatProof>> {
        let (name, directory, chat) = self.chat_directory(id, limits, deadline)?;
        if !chat_allowed(&chat, parent, allowed) {
            return Err(Error::SourceExcluded);
        }
        let file = directory.source_file("meta.json")?;
        #[cfg(windows)]
        let _read_pin = crate::windows::pin_source_read(&file)?;
        let before = FileGeneration::read(&file)?;
        let maximum = METADATA_BYTES.min(limits.source_bytes);
        let mut bytes = Vec::new();
        let mut reader = file.take(maximum + 1);
        reader.read_to_end(&mut bytes)?;
        if bytes.len() as u64 > maximum {
            // Only this sidecar is unsupported. Directory and time limits still fail the page.
            return Err(Error::UnsupportedSource);
        }
        if !before.matches(&reader.into_inner())?
            || !before.matches(&directory.source_file("meta.json")?)?
        {
            return Err(Error::SourceChanged);
        }
        let metadata: ChatMetadata =
            serde_json::from_slice(&bytes).map_err(|_| Error::UnsupportedSource)?;
        if metadata.schema_version != 1 || metadata.agent_id.as_deref().is_some_and(|own| own != id)
        {
            return Err(Error::UnsupportedSource);
        }
        if !metadata.has_conversation {
            return Ok(None);
        }
        let evidence = ProjectEvidence::recorded(&metadata.cwd);
        let cwd = evidence
            .project_path()
            .and_then(Path::to_str)
            .ok_or(Error::UnsupportedSource)?;
        if !project_key_matches(&self.project_key, cwd)?
            || name != crate::contract::hex(&Md5::digest(&metadata.cwd))
        {
            return Err(Error::SourceChanged);
        }
        let updated_at = metadata
            .updated_at_ms
            .as_i64()
            .and_then(crate::activity::unix_millis);
        let recorded = metadata.subagent_info.map(|info| info.parent_agent_id);
        if recorded
            .as_deref()
            .is_some_and(|value| Some(value) != parent)
        {
            return Err(Error::IdentityMismatch);
        }
        if let Some(parent) = parent {
            if parent == id || updated_at.is_none() {
                return Err(Error::UnsupportedSource);
            }
            match directory.kind("store.db") {
                Ok(EntryKind::File) => {
                    verify_store_parent(&directory, &chat, id, parent, deadline)?
                }
                Err(Error::Io(ErrorKind::NotFound)) if recorded.is_some() => {}
                Err(Error::Io(ErrorKind::NotFound)) | Ok(_) => {
                    return Err(Error::UnsupportedSource);
                }
                Err(error) => return Err(error),
            }
        }
        Ok(Some(ChatProof {
            workspace: name,
            project: evidence,
            updated_at,
            parent: parent.map(str::to_owned),
        }))
    }
}

fn chat_allowed(chat: &Path, parent: Option<&str>, allowed: &dyn Fn(&Path) -> bool) -> bool {
    allowed(&chat.join("meta.json"))
        && (parent.is_none() || crate::title::database_allowed(&chat.join("store.db"), allowed))
}

impl super::CursorCliDiscoveryPage {
    /// Page the same native IDs as `discover_cursor_cli_page`. Check each
    /// transcript and chat separately so a denied entry cannot hide a sibling.
    pub fn discover_with_access(
        path: &Path,
        after: Option<&str>,
        limits: &Limits,
        allowed: &dyn Fn(&Path) -> bool,
    ) -> Result<Self> {
        limits.validate()?;
        if after.is_some_and(|id| !safe_id(id)) {
            return Err(Error::InvalidIdentity);
        }
        let chats = path
            .ancestors()
            .nth(3)
            .ok_or(Error::InvalidSource)?
            .join("chats");
        if !allowed(path) || !allowed(&chats) {
            return Err(Error::SourceExcluded);
        }
        let root = CliRoot::open(path)?;
        let deadline = Instant::now() + super::SOURCE_TIME;
        let index = root.index(limits, deadline, None)?;
        let mut names = index.ids();
        names.retain(|id| after.is_none_or(|after| id.as_str() > after));
        let size = limits.discovery_sessions.min(super::MAX_CLI_PAGE);
        let mut page = Self {
            next_cursor: (names.len() > size).then(|| names[size - 1].clone()),
            visited: size.min(names.len()),
            candidates: Vec::new(),
            partial: false,
        };
        for id in names.into_iter().take(size) {
            check_deadline(deadline)?;
            let Ok(parent) = index.parent(&id) else {
                page.partial = true;
                continue;
            };
            match root.reopen_with_access(&id, parent, limits, deadline, allowed) {
                Ok(Some(source)) => page
                    .candidates
                    .push(super::CursorSource(super::CursorProvider::Cli(source)).candidate()),
                Ok(None) | Err(Error::SourceExcluded) => {}
                Err(Error::Io(ErrorKind::NotFound)) if parent.is_none() => {}
                Err(Error::Limit) => return Err(Error::Limit),
                Err(_) => page.partial = true,
            }
        }
        Ok(page)
    }
}

impl crate::Candidate {
    /// Recheck the admitted workspace before using a reopened CLI candidate.
    pub fn check_cursor_cli_access(&self, allowed: &dyn Fn(&Path) -> bool) -> Result<()> {
        let crate::discovery::CandidateSource::Cursor(super::CursorSource(
            super::CursorProvider::Cli(source),
        )) = &self.source
        else {
            return Err(Error::InvalidSource);
        };
        if !allowed(&source.path)
            || !chat_allowed(
                &source.chat_path()?,
                source.metadata.parent.as_deref(),
                allowed,
            )
        {
            return Err(Error::SourceExcluded);
        }
        Ok(())
    }
}

impl crate::SourceLocator {
    /// Check the transcript and the chat selected by the recorded CWD. A
    /// replacement chat for the same ID cannot authorize a frozen upload.
    pub fn check_cursor_cli_access(
        &self,
        limits: &Limits,
        recorded_cwd: &Path,
        includes_title: bool,
        allowed: &dyn Fn(&Path) -> bool,
    ) -> Result<()> {
        limits.validate()?;
        let id = &self.native_session_id;
        if self.format != crate::CaptureSourceKind::CursorCliAgentJsonl
            || self.native_agent_id.is_some()
            || !self.pi_parent_ids.is_empty()
            || !safe_id(id)
        {
            return Err(Error::InvalidIdentity);
        }
        let (root, parent) = locator(&self.location, id)?;
        let transcript = if parent.is_some() {
            self.location.clone()
        } else {
            root.join(id).join(format!("{id}.jsonl"))
        };
        let chats = root
            .ancestors()
            .nth(3)
            .ok_or(Error::InvalidSource)?
            .join("chats");
        if !allowed(&transcript) || !allowed(&chats) {
            return Err(Error::SourceExcluded);
        }
        let cwd = recorded_cwd.to_str().ok_or(Error::InvalidSource)?;
        let root = CliRoot::open(root)?;
        if !project_key_matches(&root.project_key, cwd)? {
            return Err(Error::SourceChanged);
        }
        let (current, _, _) =
            root.chat_directory(id, limits, Instant::now() + super::SOURCE_TIME)?;
        let mut matched = false;
        for spelling in chat_cwd_spellings(cwd) {
            let workspace = crate::contract::hex(&Md5::digest(spelling));
            let chat = chats.join(&workspace).join(id);
            if !chat_allowed(&chat, parent, allowed)
                || (includes_title
                    && parent.is_none()
                    && !crate::title::database_allowed(&chat.join("store.db"), allowed))
            {
                return Err(Error::SourceExcluded);
            }
            matched |= current == workspace;
        }
        if !matched {
            return Err(Error::SourceChanged);
        }
        Ok(())
    }
}

/// Windows routing normalizes the drive letter and path separators. Cursor
/// hashes the producer spelling. Check every supported spelling so a moved
/// chat cannot bypass an exclusion on the original directory.
fn chat_cwd_spellings(cwd: &str) -> Vec<String> {
    #[cfg(windows)]
    {
        let mut lower = cwd.to_owned();
        if let Some(drive) = lower.get_mut(..1) {
            drive.make_ascii_lowercase();
        }
        vec![
            cwd.to_owned(),
            cwd.replace('\\', "/"),
            lower.replace('\\', "/"),
            lower,
        ]
    }
    #[cfg(unix)]
    {
        vec![cwd.to_owned()]
    }
}

/// Count even an unusable entry at the exact path as a possible mirror.
fn transcript_exists(directory: &Directory, id: &str) -> Result<bool> {
    match directory.kind(&format!("{id}.jsonl")) {
        Ok(_) => Ok(true),
        Err(Error::Io(ErrorKind::NotFound)) => Ok(false),
        Err(error) => Err(error),
    }
}

/// Check the child's own sessionMeta row. The store can encode JSON as ASCII hex.
fn verify_store_parent(
    directory: &Directory,
    chat: &Path,
    id: &str,
    parent: &str,
    deadline: Instant,
) -> Result<()> {
    #[derive(Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct SessionMetadata {
        agent_id: String,
        subagent_info: SubagentInfo,
    }

    let database = crate::opencode::AdmittedDatabase::open(&chat.join("store.db"))?;
    directory.verify_identity(database.ancestor_handle(chat)?)?;
    let connection = database.connect(deadline)?;
    let rowid = super::sqlite::rowid(&connection, "meta", "key", "value")?;
    let row = super::sqlite::exact_row(&connection, "meta", rowid, "sessionMeta")?;
    let mut bytes = super::sqlite::proof_bytes(&connection, "meta", rowid, row, METADATA_BYTES)
        .map_err(|error| match error {
            Error::Limit => Error::UnsupportedSource,
            other => other,
        })?;
    if bytes.iter().all(u8::is_ascii_hexdigit) && bytes.len().is_multiple_of(2) {
        bytes = bytes
            .chunks_exact(2)
            .map(|pair| {
                let text = std::str::from_utf8(pair).map_err(|_| Error::InvalidSource)?;
                u8::from_str_radix(text, 16).map_err(|_| Error::InvalidSource)
            })
            .collect::<Result<Vec<_>>>()?;
    }
    let record: SessionMetadata =
        serde_json::from_slice(&bytes).map_err(|_| Error::UnsupportedSource)?;
    if record.agent_id != id || record.subagent_info.parent_agent_id != parent {
        return Err(Error::IdentityMismatch);
    }
    database.verify(Some(&connection))
}

impl CliSource {
    fn chat_path(&self) -> Result<PathBuf> {
        Ok(self
            .root
            .path
            .ancestors()
            .nth(3)
            .ok_or(Error::InvalidSource)?
            .join("chats")
            .join(&self.metadata.workspace)
            .join(&self.id))
    }

    /// The spool applies the candidate's source scope to this native key.
    pub(super) fn relationship(&self) -> crate::Relationship {
        match &self.metadata.parent {
            Some(parent) => crate::Relationship::Child {
                parent_source_id: format!("cursor/cli/{parent}"),
                proof: "cursor-subagents-v1".into(),
            },
            None => crate::Relationship::Unknown,
        }
    }

    /// Return the transcript directory and paired chat store identities.
    pub(super) fn store_identities(&self, root: &Path) -> Result<Vec<(u64, u64)>> {
        if self.root.path != root {
            return Err(Error::IdentityMismatch);
        }
        let projects = root.ancestors().nth(2).ok_or(Error::InvalidSource)?;
        self.root.projects.verify_path(projects)?;
        self.directory
            .verify_path(self.path.parent().ok_or(Error::InvalidSource)?)?;
        Ok(vec![
            self.root.transcripts.physical_identity()?,
            self.root.chats.physical_identity()?,
        ])
    }

    /// Look up the title in the same session directory as the verified sidecar.
    pub(super) fn title(
        &self,
        limits: &Limits,
        allowed: &dyn Fn(&Path) -> bool,
        deadline: Instant,
    ) -> Result<Option<serde_json::Value>> {
        if !chat_allowed(&self.chat_path()?, self.metadata.parent.as_deref(), allowed) {
            return Ok(None);
        }
        let proof = self.chat_proof(limits, deadline)?;
        let chats = self
            .root
            .path
            .ancestors()
            .nth(3)
            .ok_or(Error::InvalidSource)?
            .join("chats");
        self.root.chats.verify_path(&chats)?;
        let session = self
            .root
            .chats
            .source_dir(&proof.workspace)?
            .source_dir(&self.id)?;
        let directory = chats.join(&proof.workspace).join(&self.id);
        let path = directory.join("store.db");
        if !crate::title::database_allowed(&path, allowed) {
            return Ok(None);
        }
        let title = crate::title::cursor_store_title(&path, &self.id, &session, deadline)?;
        session.verify_path(&directory)?;
        self.chat_proof(limits, deadline)?;
        Ok(title.filter(|_| crate::title::database_allowed(&path, allowed)))
    }

    /// Check the current exact sidecar without opening the transcript.
    pub(super) fn project_evidence(
        &self,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<ProjectEvidence> {
        Ok(self.chat_proof(limits, deadline)?.project)
    }

    /// Recheck the activity date and project from admission before using them.
    fn chat_proof(&self, limits: &Limits, deadline: Instant) -> Result<ChatProof> {
        self.directory
            .verify_path(self.path.parent().ok_or(Error::InvalidSource)?)?;
        let parent = self.metadata.parent.as_deref();
        if self
            .root
            .index(limits, deadline, Some(&self.id))?
            .parent(&self.id)?
            != parent
        {
            return Err(Error::SourceChanged);
        }
        let chat = self.chat_path()?;
        let proof = self
            .root
            .metadata(&self.id, parent, limits, deadline, &|path| {
                // A replacement in a different workspace has no prior grant.
                path.parent() == Some(chat.as_path())
            })?
            .ok_or(Error::UnsupportedSource)?;
        if proof != self.metadata {
            return Err(Error::SourceChanged);
        }
        Ok(proof)
    }

    /// Open and bound the exact file before reservation. This reads no payload.
    pub(super) fn pin(&self, limits: &Limits) -> Result<PinnedTranscript> {
        let filename = format!("{}.jsonl", self.id);
        let file = self.directory.source_file(&filename)?;
        let before = FileGeneration::read(&file)?;
        if before.len() == 0 {
            return Err(Error::InvalidSource);
        }
        if before.len() > limits.source_bytes {
            return Err(Error::Limit);
        }
        Ok(PinnedTranscript { file, before })
    }

    /// Recheck sidecar proof and stream exact bytes from one pinned transcript.
    pub(super) fn export(
        &self,
        limits: &Limits,
        selection: &ProjectSelection,
        deadline: Instant,
        pinned: PinnedTranscript,
        mut emit: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<()> {
        let proof = self.chat_proof(limits, deadline)?;
        if !selection.matches(&proof.project)? {
            return Err(Error::SourceChanged);
        }
        let PinnedTranscript { mut file, before } = pinned;
        #[cfg(windows)]
        let _read_pin = crate::windows::pin_source_read(&file)?;
        let filename = format!("{}.jsonl", self.id);
        if !before.matches(&file)? || !before.matches(&self.directory.source_file(&filename)?)? {
            return Err(Error::SourceChanged);
        }
        export_records(
            (&mut file).take(before.len()),
            before.len(),
            deadline,
            &mut emit,
        )?;
        if !before.matches(&file)?
            || !before.matches(&self.directory.source_file(&filename)?)?
            || self.chat_proof(limits, deadline)? != proof
        {
            return Err(Error::SourceChanged);
        }
        check_deadline(deadline)
    }
}

/// Unix project names can retain periods or replace all of them with hyphens.
/// Only the project name uses this rule. The chat hash and approval use the CWD.
fn project_key_matches(name: &str, cwd: &str) -> Result<bool> {
    let key = project_key(cwd)?;
    #[cfg(unix)]
    if key.contains('.') && name == key.replace('.', "-") {
        return Ok(true);
    }
    Ok(name == key)
}

/// Cursor uses a drive letter followed by two hyphens for Windows project
/// folders. The separate chat folder hashes the unchanged recorded CWD.
fn project_key(cwd: &str) -> Result<String> {
    #[cfg(windows)]
    {
        let path = crate::windows::normalized_drive_path(Path::new(cwd))
            .map_err(|_| Error::UnsupportedSource)?;
        let text = path.to_str().ok_or(Error::UnsupportedSource)?;
        let (drive, relative) = text.split_once(":\\").ok_or(Error::UnsupportedSource)?;
        if relative.is_empty() {
            return Err(Error::UnsupportedSource);
        }
        Ok(format!("{drive}--{}", relative.replace('\\', "-")))
    }
    #[cfg(unix)]
    {
        Ok(cwd
            .strip_prefix('/')
            .filter(|path| !path.is_empty())
            .ok_or(Error::UnsupportedSource)?
            .replace('/', "-"))
    }
}

#[cfg(all(test, windows))]
#[test]
fn drive_project_key_keeps_the_producer_shape() {
    assert_eq!(
        project_key(r"C:\Users\avery\work").unwrap(),
        "C--Users-avery-work"
    );
    assert_eq!(
        project_key(r"\\?\C:\Users\avery\work").unwrap(),
        "C--Users-avery-work"
    );
    assert!(matches!(
        project_key(r"\\server\share\work"),
        Err(Error::UnsupportedSource)
    ));
}

#[cfg(all(test, windows))]
#[test]
fn recorded_drive_spelling_selects_the_chat_directory() {
    let temporary = tempfile::tempdir().unwrap();
    let cursor = temporary.path().join(".cursor");
    let transcripts = cursor.join("projects/C--Users-avery-work/agent-transcripts");
    let id = "synthetic-cli";
    let transcript = transcripts.join(id).join(format!("{id}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        transcript,
        include_bytes!("../../../../fixtures/cloud/cursor/cli-agent.jsonl"),
    )
    .unwrap();
    let cwd = "c:/Users/avery/work";
    let workspace = crate::contract::hex(&Md5::digest(cwd));
    let chat = cursor.join("chats").join(&workspace).join(id);
    std::fs::create_dir_all(&chat).unwrap();
    let mut metadata: serde_json::Value = serde_json::from_str(include_str!(
        "../../../../fixtures/cloud/cursor/cli-meta.json"
    ))
    .unwrap();
    metadata["cwd"] = serde_json::json!(cwd);
    std::fs::write(chat.join("meta.json"), metadata.to_string()).unwrap();

    let source = CliRoot::open(&transcripts)
        .unwrap()
        .reopen(
            id,
            None,
            &Limits::default(),
            Instant::now() + super::SOURCE_TIME,
        )
        .unwrap()
        .unwrap();
    assert_eq!(source.metadata.workspace, workspace);
    assert_eq!(
        source.metadata.project.project_path(),
        Some(Path::new(r"C:\Users\avery\work"))
    );
    let locator = crate::SourceLocator {
        format: crate::CaptureSourceKind::CursorCliAgentJsonl,
        location: transcripts,
        native_session_id: id.into(),
        native_agent_id: None,
        pi_parent_ids: Vec::new(),
        source_scope_id: "test".into(),
    };
    let recorded = source.metadata.project.project_path().unwrap();
    locator
        .check_cursor_cli_access(&Limits::default(), recorded, false, &|_| true)
        .unwrap();
    assert!(matches!(
        locator.check_cursor_cli_access(&Limits::default(), recorded, false, &|path| !path
            .starts_with(&chat)),
        Err(Error::SourceExcluded)
    ));
}

/// Check the observed first record and every JSONL boundary without changing bytes.
fn export_records(
    file: impl Read,
    mut remaining: u64,
    deadline: Instant,
    mut emit: impl FnMut(&[u8]) -> Result<()>,
) -> Result<()> {
    let record_limit = crate::PROJECT_RECORD_BYTES as u64;
    let mut reader = BufReader::new(file);
    let mut record = Vec::new();
    let mut first = true;
    while remaining > 0 {
        check_deadline(deadline)?;
        record.clear();
        let bytes = (&mut reader)
            .take(record_limit + 1)
            .read_until(b'\n', &mut record)? as u64;
        if bytes == 0 || record.last() != Some(&b'\n') {
            return Err(if bytes > record_limit {
                Error::Limit
            } else {
                Error::InvalidSource
            });
        }
        if bytes > record_limit {
            return Err(Error::Limit);
        }
        let raw: &RawValue = serde_json::from_slice(&record).map_err(|_| Error::InvalidSource)?;
        if !raw.get().starts_with('{') {
            return Err(Error::InvalidSource);
        }
        if first {
            let start: FirstRecord<'_> =
                serde_json::from_str(raw.get()).map_err(|_| Error::InvalidSource)?;
            if start.role != "user" || !start.message.content.get().starts_with('[') {
                return Err(Error::InvalidSource);
            }
            first = false;
        }
        emit(&record)?;
        remaining -= bytes;
    }
    Ok(())
}
