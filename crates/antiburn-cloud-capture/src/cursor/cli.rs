//! Exact CLI transcripts admitted by same-session chat metadata.

#[path = "../activity/cursor_cli.rs"]
mod activity;

use super::safe_id;
use crate::directory::{Directory, EntryKind};
use crate::filesystem::FileGeneration;
use crate::opencode::check_deadline;
use crate::{Error, Limits, METADATA_BYTES, ProjectEvidence, ProjectSelection, Result};
use md5::{Digest, Md5};
use serde::Deserialize;
use serde_json::value::RawValue;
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct ChatProof {
    workspace: String,
    project: ProjectEvidence,
    updated_at: Option<i64>,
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

    /// Enumerate bounded exact session directories without opening transcripts.
    pub(super) fn ids(&self, limits: &Limits) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for name in self.transcripts.source_names(limits.discovery_entries)? {
            let Ok(id) = name.into_string() else { continue };
            if !safe_id(&id) {
                continue;
            }
            match self.transcripts.kind(&id) {
                Ok(EntryKind::Directory) => ids.push(id),
                Ok(_) | Err(Error::Io(ErrorKind::NotFound)) => {}
                Err(error) => return Err(error),
            }
        }
        ids.sort_unstable();
        Ok(ids)
    }

    /// Bind one transcript and look up the unique same-ID chat sidecar.
    /// Return `None` when a supported sidecar declares no conversation.
    pub(super) fn reopen(
        self: &Arc<Self>,
        id: &str,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<Option<CliSource>> {
        let directory = self.transcripts.source_dir(id)?;
        if directory.kind(&format!("{id}.jsonl"))? != EntryKind::File {
            return Err(Error::InvalidSource);
        }
        let Some(proof) = self.metadata(id, limits, deadline)? else {
            return Ok(None);
        };
        Ok(Some(CliSource {
            path: self.path.join(id).join(format!("{id}.jsonl")),
            id: id.into(),
            root: self.clone(),
            directory: Arc::new(directory),
            metadata: proof,
        }))
    }

    /// Only an exact metadata filename in one matching session path can prove CWD.
    /// A supported sidecar without a conversation is not an inspection failure.
    fn metadata(&self, id: &str, limits: &Limits, deadline: Instant) -> Result<Option<ChatProof>> {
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
        if metadata.schema_version != 1 {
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
        let project_key = project_key(cwd)?;
        if self.project_key != project_key
            || name != crate::contract::hex(&Md5::digest(&metadata.cwd))
        {
            return Err(Error::SourceChanged);
        }
        self.verify_unique_transcript(id, limits, deadline)?;
        Ok(Some(ChatProof {
            workspace: name,
            project: evidence,
            updated_at: metadata
                .updated_at_ms
                .as_i64()
                .and_then(crate::activity::unix_millis),
        }))
    }

    /// A copied transcript with the same ID in another project cannot inherit its CWD.
    fn verify_unique_transcript(&self, id: &str, limits: &Limits, deadline: Instant) -> Result<()> {
        let file = format!("{id}.jsonl");
        for project in self.projects.source_names(limits.discovery_entries)? {
            check_deadline(deadline)?;
            let Ok(project) = project.into_string() else {
                continue;
            };
            if project == self.project_key {
                continue;
            }
            match self.projects.kind(&project) {
                Ok(EntryKind::Directory) => {}
                Ok(_) | Err(Error::Io(ErrorKind::NotFound)) => continue,
                Err(error) => return Err(error),
            }
            let kind = self
                .projects
                .source_dir(&project)
                .and_then(|directory| directory.source_dir("agent-transcripts"))
                .and_then(|directory| directory.source_dir(id))
                .and_then(|directory| directory.kind(&file));
            match kind {
                Err(Error::Io(ErrorKind::NotFound)) => {}
                Ok(_) => return Err(Error::UnsupportedSource),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }
}

impl CliSource {
    /// Return the transcript directory and paired chat store identities.
    #[cfg(unix)]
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
    #[cfg(unix)]
    pub(super) fn title(
        &self,
        limits: &Limits,
        allowed: &dyn Fn(&Path) -> bool,
        deadline: Instant,
    ) -> Result<Option<serde_json::Value>> {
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
        let title = crate::title::cursor_store_title(
            &path,
            &self.id,
            session.physical_identity()?,
            deadline,
        )?;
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
        let proof = self
            .root
            .metadata(&self.id, limits, deadline)?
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
        .reopen(id, &Limits::default(), Instant::now() + super::SOURCE_TIME)
        .unwrap()
        .unwrap();
    assert_eq!(source.metadata.workspace, workspace);
    assert_eq!(
        source.metadata.project.project_path(),
        Some(Path::new(r"C:\Users\avery\work"))
    );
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
