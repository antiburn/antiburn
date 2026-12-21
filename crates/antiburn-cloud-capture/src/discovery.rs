//! Explicit source discovery and provider-bound candidate identities.
//!
//! Callers authorize the source first and schedule blocking discovery on bounded
//! workers. Discovery never searches homes. Codex and Pi admission use only the
//! bounded first record.

use crate::contract::safe_id;
use crate::directory::{Directory, EntryKind};
use crate::header_file::HeaderFileSource;
use crate::{Error, Limits, Relationship, Result};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// The native source contract used by a candidate, not an installed agent version.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, serde::Serialize, serde::Deserialize,
)]
pub enum CaptureSourceKind {
    /// An exact Claude JSONL file with its optional owned child companion.
    ClaudeJsonl,
    /// One exact Codex rollout with a proved first header.
    CodexJsonl,
    /// One exact Pi session file with a proved first header.
    PiJsonl,
    /// Session-owned OpenCode V2 SQLite cells in the typed native stream.
    OpenCodeSqliteV2,
    /// Selected native Cursor IDE composer and bubble rows.
    CursorIdeComposer,
    /// Exact Cursor CLI JSONL with a separately proved project sidecar.
    CursorCliAgentJsonl,
}

impl CaptureSourceKind {
    /// Public reservation names for this source contract.
    pub fn upload_names(self) -> (&'static str, &'static str) {
        match self {
            Self::ClaudeJsonl => ("claude-code", "ClaudeJsonl"),
            Self::CodexJsonl => ("codex", "CodexJsonl"),
            Self::PiJsonl => ("pi", "PiJsonl"),
            Self::OpenCodeSqliteV2 => ("opencode", "OpenCodeSqliteV2"),
            Self::CursorIdeComposer => ("cursor", "CursorIdeComposer"),
            Self::CursorCliAgentJsonl => ("cursor", "CursorCliAgentJsonl"),
        }
    }
}

#[derive(Clone, Debug)]
/// Keep each provider's admission state without mixing file and database inputs.
pub(crate) enum CandidateSource {
    Claude(ClaudeSource),
    Codex(HeaderFileSource, Option<crate::CodexHeaderPolicy>),
    Pi(HeaderFileSource),
    #[cfg(any(unix, windows))]
    OpenCode(crate::opencode::OpenCodeSource),
    #[cfg(any(unix, windows))]
    Cursor(crate::cursor::CursorSource),
}

#[derive(Clone, Debug)]
/// A Claude layout binding with retained directory handles and direct child proof.
pub(crate) struct ClaudeSource {
    pub(crate) path: PathBuf,
    pub(crate) directory: Arc<Directory>,
    pub(crate) project: Arc<Directory>,
    pub(crate) launch_limits: Arc<Limits>,
    pub(crate) filename: String,
    pub(crate) companion: Option<String>,
    pub(crate) native_session_id: String,
    pub(crate) native_agent_id: Option<String>,
    pub(crate) relationship: Relationship,
}

impl ClaudeSource {
    /// A companion can arrive after discovery, before the first capture.
    pub(crate) fn verify_companion(&self) -> Result<()> {
        if let Some(agent) = &self.native_agent_id
            && self.companion.is_none()
        {
            match self.directory.kind(&format!("agent-{agent}.meta.json")) {
                Err(Error::Io(std::io::ErrorKind::NotFound)) => {}
                Err(error) => return Err(error),
                Ok(_) => return Err(Error::SourceChanged),
            }
        }
        Ok(())
    }
}

/// A provider-bound source identity, not an open session body.
///
/// Claude discovery reads directory metadata and retains admitted handles.
/// Codex and Pi admit a bounded first header. OpenCode discovery reads bounded
/// session IDs, not session payload. Capture
/// uses the provider binding; callers must not read payload through a display
/// path. Rediscover when the host needs a new source listing.
#[derive(Clone, Debug)]
pub struct Candidate {
    pub(crate) source: CandidateSource,
    pub(crate) source_id: String,
    pub(crate) source_scope: Option<String>,
    pub(crate) project_paths: Vec<PathBuf>,
    pub(crate) project_selection: Option<crate::ProjectSelection>,
    pub(crate) sqlite_export: Option<(String, u64)>,
}

impl Candidate {
    /// Read the direct edge with the activity that selects a capture. Run on
    /// a blocking worker after authorizing this source and its companions.
    /// For Claude, authorize local launch lookup in the project store first.
    /// A relationship grants no upload permission for another session.
    #[cfg(any(unix, windows))]
    pub fn activity_with_relationship(
        &self,
        limits: &Limits,
    ) -> Result<(crate::activity::ActivityEvidence, Relationship)> {
        let (activity, proof) = self.activity_with_proof(limits)?;
        Ok((activity, proof.relationship().clone()))
    }

    /// Read the activity and all stable relationship facts for queue selection.
    /// Apply the same local access checks as for `activity_with_relationship`.
    #[cfg(any(unix, windows))]
    pub fn activity_with_proof(
        &self,
        limits: &Limits,
    ) -> Result<(crate::activity::ActivityEvidence, crate::RelationshipProof)> {
        use crate::activity::files;
        use std::io::Read;
        limits.validate()?;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
        match &self.source {
            CandidateSource::Claude(source) => {
                let transcript = crate::filesystem::FileGeneration::read(
                    &source.directory.source_file(&source.filename)?,
                )?;
                let mut forks = crate::stream::NativeMetadata::new(
                    &source.native_session_id,
                    source.native_agent_id.as_deref(),
                );
                let activity = files::claude(source, limits, deadline, Some(&mut forks))?;
                let mut companion = Vec::new();
                let mut companion_pin = None;
                if let Some(name) = &source.companion {
                    let file = source.directory.source_file(name)?;
                    #[cfg(windows)]
                    let _read_pin = crate::windows::pin_source_read(&file)?;
                    let pin = crate::filesystem::FileGeneration::read(&file)?;
                    if pin.len() > crate::METADATA_BYTES {
                        return Err(Error::Limit);
                    }
                    (&file).take(pin.len()).read_to_end(&mut companion)?;
                    if companion.len() as u64 != pin.len() || !pin.matches(&file)? {
                        return Err(Error::SourceChanged);
                    }
                    companion_pin = Some((name, pin));
                }
                let (_, proof) = crate::spool::claude_metadata(
                    self,
                    source,
                    forks,
                    &companion,
                    Default::default(),
                )?;
                source.verify_companion()?;
                if !transcript.matches(&source.directory.source_file(&source.filename)?)? {
                    return Err(Error::SourceChanged);
                }
                if let Some((name, pin)) = companion_pin
                    && !pin.matches(&source.directory.source_file(name)?)?
                {
                    return Err(Error::SourceChanged);
                }
                Ok((activity, proof))
            }
            CandidateSource::Codex(source, policy) => {
                let mut edge = Relationship::Unknown;
                let activity = files::codex(source, *policy, limits, deadline, |header| {
                    edge = header.metadata(self, Default::default()).relationship;
                })?;
                Ok((
                    activity,
                    crate::RelationshipProof::from_parts(&edge, &Default::default())?,
                ))
            }
            CandidateSource::OpenCode(source) => {
                let (activity, edge) = source.activity_snapshot(limits, deadline, Some(self))?;
                Ok((
                    activity,
                    crate::RelationshipProof::from_parts(&edge, &Default::default())?,
                ))
            }
            CandidateSource::Pi(source) => {
                let activity = self.activity_evidence(limits)?;
                if source.pi_child.is_none() {
                    return Ok((
                        activity,
                        crate::RelationshipProof::from_parts(
                            &Relationship::Unknown,
                            &Default::default(),
                        )?,
                    ));
                }
                let mut metadata =
                    crate::pi::metadata(source, &source.pin(limits)?.1, Default::default())?;
                crate::spool::scope_file_parent(self, &mut metadata);
                Ok((activity, metadata.relationship_proof()?))
            }
            CandidateSource::Cursor(source) => {
                let activity = source.activity_evidence(limits, deadline)?;
                let mut metadata = source.metadata(Default::default());
                crate::spool::scope_file_parent(self, &mut metadata);
                Ok((activity, metadata.relationship_proof()?))
            }
        }
    }

    /// Only Unix and Windows support verified activity reads.
    #[cfg(not(any(unix, windows)))]
    pub fn activity_with_proof(
        &self,
        _: &Limits,
    ) -> Result<(crate::activity::ActivityEvidence, crate::RelationshipProof)> {
        Err(Error::UnsupportedPlatform)
    }

    /// Only Unix and Windows support verified activity reads.
    #[cfg(not(any(unix, windows)))]
    pub fn activity_with_relationship(
        &self,
        _: &Limits,
    ) -> Result<(crate::activity::ActivityEvidence, Relationship)> {
        Err(Error::UnsupportedPlatform)
    }

    /// Return physical identities from the provider's admitted handles. The
    /// host compares them with the exact store it authorized. For transcripts,
    /// verify the path from the provider root to the admitted directory first.
    /// On Windows, compare each pair with `windows::queue_file_identity`.
    #[cfg(any(unix, windows))]
    pub fn store_identities(&self, root: &Path) -> Result<Vec<(u64, u64)>> {
        match &self.source {
            CandidateSource::Claude(source) => {
                Ok(vec![source.directory.source_root_identity(
                    root,
                    source.path.parent().ok_or(Error::InvalidSource)?,
                )?])
            }
            CandidateSource::Codex(source, _) | CandidateSource::Pi(source) => {
                Ok(vec![source.source_root_identity(root)?])
            }
            CandidateSource::OpenCode(source) => Ok(vec![source.store_identity(root)?]),
            CandidateSource::Cursor(source) => source.store_identities(root),
        }
    }

    /// Bind a queued selection to its current file generation or its measured
    /// SQLite export digest. SQLite requires a previously admitted project.
    /// Capture compares the same generation or digest against its own pins.
    pub fn capture_version(&mut self, limits: &Limits) -> Result<String> {
        use crate::filesystem::FileGeneration;

        let pins = match &self.source {
            CandidateSource::Claude(source) => {
                let file = source.directory.source_file(&source.filename)?;
                let mut pins = vec![FileGeneration::read(&file)?];
                if let Some(name) = &source.companion {
                    pins.push(FileGeneration::read(&source.directory.source_file(name)?)?);
                }
                pins
            }
            CandidateSource::Codex(source, _) | CandidateSource::Pi(source) => {
                vec![source.pin(limits)?.1]
            }
            #[cfg(any(unix, windows))]
            CandidateSource::Cursor(source)
                if source.kind() == CaptureSourceKind::CursorCliAgentJsonl =>
            {
                let pin = source.pin(limits)?.ok_or(Error::InvalidSource)?;
                return FileGeneration::key(std::slice::from_ref(pin.generation()));
            }
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(_) | CandidateSource::Cursor(_) => {
                return self
                    .measure_sqlite_export(limits, None)
                    .map(|(digest, _)| digest);
            }
        };
        FileGeneration::key(&pins)
    }

    /// Return the device-local key to use in [`crate::CaptureIdentity`].
    ///
    /// Hosts must first call [`Self::in_source_scope`] to separate accounts and
    /// authorized source roots that contain the same native filename IDs.
    pub fn source_id(&self) -> &str {
        &self.source_id
    }

    /// Identify the native provider contract without opening its content.
    pub fn source_kind(&self) -> CaptureSourceKind {
        match &self.source {
            CandidateSource::Claude(_) => CaptureSourceKind::ClaudeJsonl,
            CandidateSource::Codex(..) => CaptureSourceKind::CodexJsonl,
            CandidateSource::Pi(_) => CaptureSourceKind::PiJsonl,
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(_) => CaptureSourceKind::OpenCodeSqliteV2,
            #[cfg(any(unix, windows))]
            CandidateSource::Cursor(source) => source.kind(),
        }
    }

    /// Display path for the transcript or source database, not an upload body.
    ///
    /// A database path can appear on many independent session candidates.
    pub fn source_path(&self) -> &Path {
        match &self.source {
            CandidateSource::Claude(source) => &source.path,
            CandidateSource::Codex(source, _) | CandidateSource::Pi(source) => &source.path,
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(source) => source.source_path(),
            #[cfg(any(unix, windows))]
            CandidateSource::Cursor(source) => source.path(),
        }
    }

    /// Return the provider's native session ID without inferring a repository.
    pub fn native_session_id(&self) -> &str {
        match &self.source {
            CandidateSource::Claude(source) => &source.native_session_id,
            CandidateSource::Codex(source, _) | CandidateSource::Pi(source) => {
                &source.native_session_id
            }
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(source) => source.native_session_id(),
            #[cfg(any(unix, windows))]
            CandidateSource::Cursor(source) => source.id(),
        }
    }

    /// Return a Claude child filename ID. Other sources use session IDs only.
    pub fn native_agent_id(&self) -> Option<&str> {
        match &self.source {
            CandidateSource::Claude(source) => source.native_agent_id.as_deref(),
            CandidateSource::Codex(..) | CandidateSource::Pi(_) => None,
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(_) | CandidateSource::Cursor(_) => None,
        }
    }

    /// Hash this OpenCode session's exact bounded native export without saving it.
    ///
    /// The host must check current full-content consent and supply its approved
    /// project selection. The export rechecks the recorded CWD in its read
    /// snapshot before reading session payload. A nonmatching CWD returns
    /// `SourceChanged`. This local read creates no capture, reservation, or upload.
    /// It uses the same ownership, schema, and byte checks as capture. Unrelated
    /// database writes do not change the digest. Never log or publish the digest.
    /// Run on a bounded blocking worker. Other providers return `UnsupportedSource`.
    pub fn opencode_content_digest(
        &self,
        limits: &Limits,
        selection: &crate::ProjectSelection,
    ) -> Result<String> {
        if self.source_kind() != CaptureSourceKind::OpenCodeSqliteV2 {
            return Err(Error::UnsupportedSource);
        }
        self.export_digest(limits, selection)
            .map(|(digest, _)| digest)
    }

    /// Hash the same bounded Cursor native stream capture would save under current folder consent.
    ///
    /// The caller checks current account, source and full-content authority.
    /// The export rechecks folder evidence. This local read creates no capture,
    /// reservation or upload and ignores unrelated database writes. Run it on a
    /// bounded blocking worker. Never log or publish the digest.
    #[cfg(any(unix, windows))]
    pub fn cursor_content_digest(
        &self,
        limits: &Limits,
        selection: &crate::ProjectSelection,
    ) -> Result<String> {
        if !matches!(self.source, CandidateSource::Cursor(_)) {
            return Err(Error::UnsupportedSource);
        }
        self.export_digest(limits, selection)
            .map(|(digest, _)| digest)
    }

    /// Return the SHA-256 digest and expanded byte count of the approved OpenCode
    /// or Cursor IDE export. Keep both on this candidate. The spool uses the
    /// count to reserve space and checks the digest before saving a manifest.
    /// Call only under current full-content consent. Do not log the digest.
    /// Pass the approved folders during discovery. After admission, pass `None`
    /// to recheck the candidate's saved folder policy in the read snapshot.
    /// Without either policy the method returns `InvalidSource`.
    /// Measurement does not grant capture permission. Admit the candidate under
    /// the current folder policy before capture. Capture checks a new snapshot
    /// against the reservation and never clips a growing session.
    pub fn measure_sqlite_export(
        &mut self,
        limits: &Limits,
        selection: Option<&crate::ProjectSelection>,
    ) -> Result<(String, u64)> {
        self.sqlite_export = None;
        if !matches!(
            self.source_kind(),
            CaptureSourceKind::OpenCodeSqliteV2 | CaptureSourceKind::CursorIdeComposer
        ) {
            return Err(Error::UnsupportedSource);
        }
        let selection = selection
            .or(self.project_selection.as_ref())
            .ok_or(Error::InvalidSource)?;
        let (digest, bytes) = self.export_digest(limits, selection)?;
        self.sqlite_export = Some((digest.clone(), bytes));
        Ok((digest, bytes))
    }

    #[cfg(any(unix, windows))]
    fn export_digest(
        &self,
        limits: &Limits,
        selection: &crate::ProjectSelection,
    ) -> Result<(String, u64)> {
        use sha2::{Digest, Sha256};
        limits.validate()?;
        let mut digest = Sha256::new();
        let mut size = 0;
        let emit = |bytes: &[u8]| {
            digest.update(bytes);
            size += bytes.len() as u64;
            Ok(())
        };
        match &self.source {
            CandidateSource::OpenCode(source) => {
                crate::opencode::export_in_project(source, limits, selection, None, emit)?;
            }
            CandidateSource::Cursor(source) => {
                source.export(limits, selection, source.pin(limits)?, None, emit)?
            }
            _ => return Err(Error::UnsupportedSource),
        }
        Ok((crate::contract::hex(&digest.finalize()), size))
    }

    #[cfg(not(any(unix, windows)))]
    fn export_digest(&self, _: &Limits, _: &crate::ProjectSelection) -> Result<(String, u64)> {
        Err(Error::UnsupportedSource)
    }

    /// Bind native keys to one stable account and device-local source root.
    /// Keep this source_scope_id when a directory access grant is replaced.
    ///
    /// The host owns and persists the scope ID. It is not a grant or repository
    /// ID. A candidate can be scoped only once. Invalid or repeated scoping
    /// returns [`Error::InvalidIdentity`] without changing the original candidate.
    pub fn in_source_scope(&self, scope: &str) -> Result<Self> {
        if !safe_id(scope) || self.source_scope.is_some() {
            return Err(Error::InvalidIdentity);
        }
        let mut candidate = self.clone();
        candidate.source_scope = Some(scope.into());
        candidate.source_id = candidate.scoped_key(&candidate.source_id);
        match &mut candidate.source {
            CandidateSource::Claude(source) => {
                if let Relationship::Child {
                    parent_source_id, ..
                } = &mut source.relationship
                {
                    *parent_source_id = format!("{scope}/{parent_source_id}");
                }
            }
            CandidateSource::Codex(..) | CandidateSource::Pi(_) => {}
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(_) | CandidateSource::Cursor(_) => {}
        }
        Ok(candidate)
    }

    pub(crate) fn scoped_key(&self, native_key: &str) -> String {
        match &self.source_scope {
            Some(scope) => format!("{scope}/{native_key}"),
            None => native_key.into(),
        }
    }
}

/// Inspect one explicitly authorized Claude `projects/<project>` directory.
/// Each transcript, including a child or fork, is a separate candidate.
///
/// `project` must be an absolute path with no symlink components. The host must
/// authorize this root first; discovery never locates home or agent directories.
/// Only admitted transcripts and exact same-stem child companions enter capture.
/// Non-UTF-8 filenames are outside that layout but still count toward the bound.
///
/// Bounds apply across root and child entries. Exceeding either bound returns
/// [`Error::Limit`] rather than a partial result. Filesystem failures can also
/// fail discovery. Windows requires a fixed local drive.
pub fn discover_claude(project: &Path, limits: &Limits) -> Result<Vec<Candidate>> {
    limits.validate()?;
    discover_directory(
        project,
        Arc::new(Directory::source(project)?),
        limits,
        None,
        ClaudeDiscoveryMode::Full,
    )
}

/// Sample candidates within the entry budget for a provisional folder preview.
/// Use full discovery to verify the inventory before saving any selection.
pub fn preview_claude(project: &Path, limits: &Limits) -> Result<Vec<Candidate>> {
    limits.validate()?;
    let mut candidates = discover_directory(
        project,
        Arc::new(Directory::source(project)?),
        limits,
        None,
        ClaudeDiscoveryMode::Preview,
    )?;
    candidates.truncate(limits.discovery_sessions);
    Ok(candidates)
}

/// One bounded Claude filename page. A cursor grants no source or project access.
#[derive(Debug)]
pub struct ClaudeDiscoveryPage {
    /// Independent main and child candidates in native source-key order.
    pub candidates: Vec<Candidate>,
    /// Last returned source key when another page exists. Bind it to the same
    /// authorized source and policy. Restart a sweep to find earlier inserts.
    pub next_cursor: Option<String>,
}

/// List at most `Limits::discovery_sessions` Claude candidates after a source key.
///
/// Each call inspects bounded directory metadata through fresh admitted handles,
/// retains at most one page plus one candidate, and reads no transcript bytes.
/// Directory-entry bounds still apply across the root and children. The host
/// authorizes the root and runs discovery on a bounded blocking worker.
pub fn discover_claude_page(
    project: &Path,
    after: Option<&str>,
    limits: &Limits,
) -> Result<ClaudeDiscoveryPage> {
    limits.validate()?;
    if after
        .is_some_and(|key| key.is_empty() || key.len() > 512 || key.chars().any(char::is_control))
    {
        return Err(Error::InvalidIdentity);
    }
    let mut candidates = discover_directory(
        project,
        Arc::new(Directory::source(project)?),
        limits,
        after,
        ClaudeDiscoveryMode::Page,
    )?;
    let next_cursor = if candidates.len() > limits.discovery_sessions {
        candidates.pop();
        candidates
            .last()
            .map(|candidate| candidate.source_id.clone())
    } else {
        None
    };
    Ok(ClaudeDiscoveryPage {
        candidates,
        next_cursor,
    })
}

/// Discover bounded OpenCode V2 session identities in one authorized database.
///
/// The host must authorize this exact source before discovery. Discovery does
/// not read session payload or parent content. Each root, child, and fork gets
/// its own candidate. Scope candidates before assigning capture identities.
/// Unsupported or unsafe source schemas return [`Error::UnsupportedSource`].
/// Platforms other than Unix and Windows return [`Error::UnsupportedPlatform`].
pub fn discover_opencode(database: &Path, limits: &Limits) -> Result<Vec<Candidate>> {
    limits.validate()?;
    #[cfg(any(unix, windows))]
    {
        Ok(crate::opencode::discover(database, limits)?
            .into_iter()
            .map(opencode_candidate)
            .collect())
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = database;
        Err(Error::UnsupportedPlatform)
    }
}

/// Reopen at most `limits.discovery_sessions` exact IDs from a private inventory.
/// Authorize the store again and run on a blocking worker. Results preserve
/// input order but omit missing sessions. A shorter result leaves a coverage gap.
#[cfg(any(unix, windows))]
pub fn reopen_opencode_ids(
    database: &Path,
    ids: &[String],
    limits: &Limits,
) -> Result<Vec<Candidate>> {
    Ok(crate::opencode::reopen_ids(database, ids, limits)?
        .into_iter()
        .map(opencode_candidate)
        .collect())
}

#[cfg(any(unix, windows))]
fn opencode_candidate(source: crate::opencode::OpenCodeSource) -> Candidate {
    Candidate {
        source_id: source.native_key().into(),
        source: CandidateSource::OpenCode(source),
        source_scope: None,
        project_paths: Vec::new(),
        project_selection: None,
        sqlite_export: None,
    }
}

/// One bounded metadata page, not a complete database listing or project grant.
#[derive(Debug)]
pub struct OpenCodeDiscoveryPage {
    /// Independent native identities, limited by `Limits::discovery_sessions`.
    pub candidates: Vec<Candidate>,
    /// Last returned native ID when another page exists. Keep it private and bind
    /// it to the same authorized source, account, destination, and policy.
    pub next_cursor: Option<String>,
}

/// Discover one binary native-ID page from an authorized OpenCode V2 database.
///
/// Pass `None` for the first page, then the returned cursor for the same source.
/// Each call opens a fresh read snapshot and repeats schema, source identity, and
/// deadline checks. It reads no payload and returns at most 512 candidates.
/// A page does not prove that the complete database was listed. Restart a sweep
/// to find inserts or CWD changes behind its cursor. Recheck current recorded CWD
/// evidence and current project permission before capture.
///
/// The host must authorize the exact source, scope candidates, bound retained
/// pages, and run this blocking operation on a bounded worker. Unsupported
/// sources and unsupported platforms fail as in [`discover_opencode`].
pub fn discover_opencode_page(
    database: &Path,
    after: Option<&str>,
    limits: &Limits,
) -> Result<OpenCodeDiscoveryPage> {
    limits.validate()?;
    #[cfg(any(unix, windows))]
    {
        let (sources, next_cursor) = crate::opencode::discover_page(database, after, limits)?;
        Ok(OpenCodeDiscoveryPage {
            candidates: sources.into_iter().map(opencode_candidate).collect(),
            next_cursor,
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (database, after);
        Err(Error::UnsupportedPlatform)
    }
}

/// Re-admit one saved Claude native locator without reading its transcript.
///
/// The host must first authorize the exact source directory again. IDs come
/// from native filenames, not renderer paths. This opens no other session body
/// and does not reuse a previous project permission. Scope and admit the result
/// under current project selections before capture. Run on a blocking worker.
pub fn reopen_claude(
    project: &Path,
    native_session_id: &str,
    native_agent_id: Option<&str>,
    limits: &Limits,
) -> Result<Candidate> {
    limits.validate()?;
    if !safe_id(native_session_id)
        || (native_session_id == "audit" && native_agent_id.is_none())
        || native_agent_id.is_some_and(|id| !safe_id(id) || !safe_id(&format!("agent-{id}")))
    {
        return Err(Error::InvalidIdentity);
    }
    let root = Arc::new(Directory::source(project)?);
    let (directory, filename, path, source_id, relationship) = match native_agent_id {
        None => {
            let filename = format!("{native_session_id}.jsonl");
            (
                root.clone(),
                filename.clone(),
                project.join(&filename),
                native_session_id.to_owned(),
                Relationship::Unknown,
            )
        }
        Some(agent) => {
            let directory = root
                .source_dir(native_session_id)?
                .source_dir("subagents")?;
            let filename = format!("agent-{agent}.jsonl");
            (
                Arc::new(directory),
                filename.clone(),
                project
                    .join(native_session_id)
                    .join("subagents")
                    .join(&filename),
                format!("{native_session_id}/subagents/agent-{agent}"),
                Relationship::Child {
                    parent_source_id: native_session_id.into(),
                    proof: "claude-subagents-layout-v1".into(),
                },
            )
        }
    };
    let file = directory.source_file(&filename)?;
    crate::filesystem::FileGeneration::read(&file)?;
    let companion = if native_agent_id.is_some() {
        let name = filename.replace(".jsonl", ".meta.json");
        match directory.kind(&name) {
            Ok(EntryKind::File) => Some(name),
            Err(Error::Io(std::io::ErrorKind::NotFound)) => None,
            Ok(_) => return Err(Error::InvalidSource),
            Err(error) => return Err(error),
        }
    } else {
        None
    };
    Ok(Candidate {
        source: CandidateSource::Claude(ClaudeSource {
            path,
            directory,
            project: root,
            launch_limits: Arc::new(limits.clone()),
            filename,
            companion,
            native_session_id: native_session_id.into(),
            native_agent_id: native_agent_id.map(str::to_owned),
            relationship,
        }),
        source_id,
        source_scope: None,
        project_paths: Vec::new(),
        project_selection: None,
        sqlite_export: None,
    })
}

/// Re-admit one saved OpenCode V2 identity without enumerating other sessions.
///
/// The host must authorize the exact database again. This reads schema and one
/// bounded native ID, not payload or parent content. Scope and admit the result
/// under current project selections before capture. Run on a blocking worker.
pub fn reopen_opencode(
    database: &Path,
    native_session_id: &str,
    limits: &Limits,
) -> Result<Candidate> {
    limits.validate()?;
    #[cfg(any(unix, windows))]
    {
        let source = crate::opencode::reopen(database, native_session_id, limits)?;
        Ok(opencode_candidate(source))
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (database, native_session_id);
        Err(Error::UnsupportedPlatform)
    }
}

enum ClaudeDiscoveryMode {
    Full,
    Page,
    Preview,
}

fn discover_directory(
    project: &Path,
    root: Arc<Directory>,
    limits: &Limits,
    after: Option<&str>,
    mode: ClaudeDiscoveryMode,
) -> Result<Vec<Candidate>> {
    let paged = !matches!(mode, ClaudeDiscoveryMode::Full);
    let preview = matches!(mode, ClaudeDiscoveryMode::Preview);
    let source_names = if preview {
        Directory::source_names_for_preview
    } else {
        Directory::source_names
    };
    let names = source_names(&root, limits.discovery_entries)?;
    let launch_limits = Arc::new(limits.clone());
    let mut visited = names.len();
    let mut candidates = Vec::new();
    for name in names {
        let Ok(name) = name.into_string() else {
            continue;
        };
        let kind = root.kind(&name)?;
        if kind == EntryKind::File {
            let Some(id) = transcript_id(Path::new(&name)) else {
                continue;
            };
            if id != "audit" {
                push_candidate(
                    &mut candidates,
                    Candidate {
                        source: CandidateSource::Claude(ClaudeSource {
                            path: project.join(&name),
                            directory: root.clone(),
                            project: root.clone(),
                            launch_limits: launch_limits.clone(),
                            filename: name,
                            companion: None,
                            native_session_id: id.clone(),
                            native_agent_id: None,
                            relationship: Relationship::Unknown,
                        }),
                        source_id: id,
                        source_scope: None,
                        project_paths: Vec::new(),
                        project_selection: None,
                        sqlite_export: None,
                    },
                    limits,
                    after,
                    paged,
                )?;
            }
            continue;
        }
        if kind != EntryKind::Directory
            || !safe_id(&name)
            || (preview && visited == limits.discovery_entries)
        {
            continue;
        }
        let id = name.as_str();
        let session_directory = root.source_dir(id)?;
        let children = match session_directory.source_dir("subagents") {
            Ok(directory) => Arc::new(directory),
            Err(Error::Io(std::io::ErrorKind::NotFound)) => continue,
            Err(error) => return Err(error),
        };
        let child_names = source_names(&children, limits.discovery_entries - visited)?;
        visited += child_names.len();
        for child_name in child_names {
            let Ok(child_name) = child_name.into_string() else {
                continue;
            };
            if children.kind(&child_name)? != EntryKind::File {
                continue;
            }
            let Some(agent_id) = transcript_id(Path::new(&child_name)) else {
                continue;
            };
            if !agent_id.starts_with("agent-") || agent_id.len() == "agent-".len() {
                continue;
            }
            let companion = format!("{agent_id}.meta.json");
            let companion = match children.kind(&companion) {
                Ok(EntryKind::File) => Some(companion),
                Ok(_) => return Err(Error::InvalidSource),
                Err(Error::Io(std::io::ErrorKind::NotFound)) => None,
                Err(error) => return Err(error),
            };
            push_candidate(
                &mut candidates,
                Candidate {
                    source: CandidateSource::Claude(ClaudeSource {
                        path: project.join(id).join("subagents").join(&child_name),
                        directory: children.clone(),
                        project: root.clone(),
                        launch_limits: launch_limits.clone(),
                        filename: child_name,
                        companion,
                        native_session_id: id.into(),
                        native_agent_id: Some(agent_id["agent-".len()..].into()),
                        relationship: Relationship::Child {
                            parent_source_id: id.into(),
                            proof: "claude-subagents-layout-v1".into(),
                        },
                    }),
                    source_id: format!("{id}/subagents/{agent_id}"),
                    source_scope: None,
                    project_paths: Vec::new(),
                    project_selection: None,
                    sqlite_export: None,
                },
                limits,
                after,
                paged,
            )?;
        }
    }
    candidates.sort_by(|left, right| left.source_id.cmp(&right.source_id));
    Ok(candidates)
}

fn transcript_id(path: &Path) -> Option<String> {
    if path.extension()?.to_str()? != "jsonl" {
        return None;
    }
    let id = path.file_stem()?.to_str()?;
    safe_id(id).then(|| id.to_owned())
}

fn push_candidate(
    candidates: &mut Vec<Candidate>,
    candidate: Candidate,
    limits: &Limits,
    after: Option<&str>,
    paged: bool,
) -> Result<()> {
    if after.is_some_and(|after| candidate.source_id.as_str() <= after) {
        return Ok(());
    }
    if !paged && candidates.len() >= limits.discovery_sessions {
        return Err(Error::Limit);
    }
    let index = candidates
        .binary_search_by(|saved| saved.source_id.cmp(&candidate.source_id))
        .unwrap_or_else(|index| index);
    candidates.insert(index, candidate);
    if paged && candidates.len() > limits.discovery_sessions + 1 {
        candidates.pop();
    }
    Ok(())
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::fs;
    use std::os::unix::fs::symlink;

    #[test]
    fn claude_preview_samples_a_large_directory_without_relaxing_full_discovery() {
        let temporary = tempfile::tempdir().unwrap();
        let project = temporary.path().canonicalize().unwrap();
        for index in 0..300 {
            fs::write(project.join(format!("session-{index:03}.jsonl")), b"{}\n").unwrap();
        }
        let limits = Limits {
            discovery_entries: 256,
            discovery_sessions: 4,
            ..Limits::default()
        };

        assert_eq!(preview_claude(&project, &limits).unwrap().len(), 4);
        assert!(matches!(
            discover_claude_page(&project, None, &limits),
            Err(Error::Limit)
        ));
        assert!(matches!(
            discover_claude(&project, &limits),
            Err(Error::Limit)
        ));
    }

    #[test]
    fn discovery_enumerates_the_admitted_handle_after_ancestor_replacement() {
        let temporary = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let project = temporary.path().join("project");
        fs::create_dir(&project).unwrap();
        fs::write(project.join("original.jsonl"), b"{}\n").unwrap();
        let admitted = Arc::new(Directory::source(&project).unwrap());
        fs::rename(&project, temporary.path().join("moved")).unwrap();
        let decoy = temporary.path().join("decoy");
        fs::create_dir(&decoy).unwrap();
        fs::write(decoy.join("outside.jsonl"), b"{}\n").unwrap();
        symlink(&decoy, &project).unwrap();
        let candidates = discover_directory(
            &project,
            admitted,
            &Limits::default(),
            None,
            ClaudeDiscoveryMode::Full,
        )
        .unwrap();
        assert_eq!(candidates.len(), 1);
        assert_eq!(candidates[0].source_id(), "original");
    }
}
