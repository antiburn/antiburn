//! Bounded recorded-CWD evidence and explicit project folder permissions.
//!
//! Provider storage paths, tool paths, and lineage never grant project access.
//! Run these synchronous source and directory probes on bounded blocking workers.

use crate::discovery::{CandidateSource, ClaudeSource};
use crate::{Candidate, Error, Limits, Result};
use serde::Deserialize;
use serde::de::{IgnoredAny, MapAccess, Visitor};
use sha2::{Digest, Sha256};
use std::collections::BTreeSet;
use std::fmt;
use std::io::Read;
#[cfg(not(windows))]
use std::path::Component;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Per-record bound for local Claude project evidence.
///
/// A full metadata scan streams up to `Limits::source_bytes`, not just this many
/// total bytes. The 8 MiB bound permits large recorded tool results while keeping
/// memory bounded. Reads still use 64 KiB buffers. Larger records deny complete
/// evidence but never change source.
pub const PROJECT_RECORD_BYTES: usize = 8 * 1024 * 1024;
const PROJECT_READ_BYTES: usize = 64 * 1024;
const MAX_PATH_BYTES: usize = 4096;
const MAX_SELECTED_FOLDERS: usize = 100;
const MAX_PROJECT_PATHS: usize = 256;
const PROJECT_SCAN_TIME: Duration = Duration::from_secs(30);

/// Sorted, distinct project/CWD paths recorded by this source's own records.
///
/// Changing CWDs are valid. Claude scans bounded native records without retaining
/// the full transcript. OpenCode reads the exact `session_v2.directory` cell.
/// Incomplete evidence cannot admit capture. This value grants no source access.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectEvidence {
    paths: Vec<PathBuf>,
    initial_path: Option<PathBuf>,
    complete: bool,
    source_digest: Option<String>,
}

impl ProjectEvidence {
    /// Return every proved CWD in stable path order, never provider storage paths.
    ///
    /// Inspect [`Self::scan_complete`] before using the set for capture admission.
    /// The set can still help local discovery when other records are unreadable.
    pub fn project_paths(&self) -> &[PathBuf] {
        &self.paths
    }

    /// Return the first owned recorded CWD in source order for folder suggestions.
    /// OpenCode supplies its recorded session directory without a CWD history.
    pub fn initial_project_path(&self) -> Option<&Path> {
        self.initial_path.as_deref()
    }

    /// Return the first proved CWD only when the metadata scan is complete.
    ///
    /// This single-path helper does not describe every project of a session.
    /// Use [`Self::project_paths`] for project discovery and grouping.
    pub fn project_path(&self) -> Option<&Path> {
        self.complete
            .then(|| self.paths.first().map(PathBuf::as_path))
            .flatten()
    }

    /// Report whether all inspected native records permit a complete CWD check.
    ///
    /// A complete scan can still have no owned recorded CWD. Inherited records
    /// cannot grant permission. Malformed or ambiguous records deny completeness.
    /// This does not prove complete historical CWD history: OpenCode supplies only
    /// its characterized current `session_v2.directory` metadata.
    pub fn scan_complete(&self) -> bool {
        self.complete
    }

    /// Return the full streamed Claude transcript digest, when available.
    ///
    /// This local cache value is not a capture fingerprint, authorization, or a
    /// freshness check. Other sources return `None` because their lookups do
    /// not hash the full source. The host owns cache keys and eviction.
    pub fn source_digest(&self) -> Option<&str> {
        self.source_digest.as_deref()
    }

    /// Build evidence from a provider's proved recorded directory.
    pub(crate) fn recorded(path: &str) -> Self {
        let initial_path = recorded_project_path(path);
        Self {
            paths: initial_path.iter().cloned().collect(),
            initial_path,
            complete: true,
            source_digest: None,
        }
    }

    /// Keep a completed header or row lookup without an owned directory unapproved.
    pub(crate) fn unknown() -> Self {
        Self {
            paths: Vec::new(),
            initial_path: None,
            complete: true,
            source_digest: None,
        }
    }
}

/// An explicit allowlist of project/CWD folders, including their descendants.
///
/// The host must bind this selection to the current account and content consent.
/// Source storage grants remain separate. Paths must be existing absolute
/// directories without aliases or symlink components. Matching uses components,
/// so selecting `/work/app` never includes `/work/app-other`.
///
/// This value performs no Git lookup. A separate worktree outside a selected
/// folder needs its own selection, even when it belongs to the same repository.
#[derive(Clone, Debug)]
pub struct ProjectSelection {
    folders: Vec<PathBuf>,
    frozen_paths: Option<Vec<PathBuf>>,
}

impl ProjectSelection {
    /// Validate at most 100 explicit folders without reading their contents.
    ///
    /// Empty selections permit nothing. Invalid paths and inaccessible or
    /// symlinked directories fail closed. Run on a bounded blocking worker.
    pub fn new(folders: Vec<PathBuf>) -> Result<Self> {
        if folders.len() > MAX_SELECTED_FOLDERS {
            return Err(Error::Limit);
        }
        for folder in &folders {
            verify_project_directory(folder)?;
        }
        Ok(Self {
            folders,
            frozen_paths: None,
        })
    }

    /// Match any owned recorded CWD against selected folder trees.
    ///
    /// Unknown or deleted CWDs do not match. Inaccessible or aliased paths return
    /// an error, not permission. Directory checks read no file content.
    pub fn matches(&self, evidence: &ProjectEvidence) -> Result<bool> {
        if !evidence.complete
            || self
                .frozen_paths
                .as_ref()
                .is_some_and(|paths| paths != &evidence.paths)
        {
            return Ok(false);
        }
        for path in &evidence.paths {
            if self.matches_path(path)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Scan and admit one independent candidate under this folder permission.
    ///
    /// A nonmatching or unknown candidate returns `None`. The returned candidate
    /// keeps its native identity and freezes this approved folder policy. Capture
    /// rechecks the policy after reservation against current full-source evidence.
    /// CWD changes remain valid when any owned CWD matches an approved tree.
    /// Local metadata access is separate from ongoing full-content upload consent.
    pub fn admit(&self, candidate: &Candidate) -> Result<Option<Candidate>> {
        self.admit_with_limits(candidate, &Limits::default())
    }

    /// Apply admission with explicit metadata scan byte and schema bounds.
    pub fn admit_with_limits(
        &self,
        candidate: &Candidate,
        limits: &Limits,
    ) -> Result<Option<Candidate>> {
        if self.folders.is_empty() {
            return Ok(None);
        }
        let evidence = candidate.project_evidence_with_limits(limits)?;
        self.admit_verified(candidate, &evidence)
    }

    /// Freeze every recorded CWD for workspace routing, including unselected paths.
    /// Capture refuses changed evidence, so the host can use these paths on resume
    /// without reopening the original source.
    pub fn admit_for_routing(
        &self,
        candidate: &Candidate,
        limits: &Limits,
    ) -> Result<Option<(Candidate, Vec<PathBuf>)>> {
        self.admit_for_routing_with_paths(candidate, limits, |_| true)
    }

    /// Check every recorded path before probing directories for routing.
    pub fn admit_for_routing_with_paths(
        &self,
        candidate: &Candidate,
        limits: &Limits,
        allows_path: impl Fn(&Path) -> bool,
    ) -> Result<Option<(Candidate, Vec<PathBuf>)>> {
        if self.folders.is_empty() {
            return Ok(None);
        }
        let evidence = candidate.project_evidence_with_limits(limits)?;
        if !evidence.paths.iter().all(|path| allows_path(path)) {
            return Ok(None);
        }
        let mut selection = self.clone();
        selection.frozen_paths = Some(evidence.paths.clone());
        Ok(selection
            .admit_verified(candidate, &evidence)?
            .map(|candidate| (candidate, evidence.paths)))
    }

    fn admit_verified(
        &self,
        candidate: &Candidate,
        evidence: &ProjectEvidence,
    ) -> Result<Option<Candidate>> {
        if !self.matches(evidence)? {
            return Ok(None);
        }
        let mut candidate = candidate.clone();
        candidate.project_paths = Vec::new();
        for path in &evidence.paths {
            if self.matches_path(path)? {
                candidate.project_paths.push(path.clone());
            }
        }
        candidate.project_selection = Some(self.clone());
        Ok(Some(candidate))
    }

    #[cfg(windows)]
    fn matches_path(&self, path: &Path) -> Result<bool> {
        for folder in &self.folders {
            if crate::windows::project_directory_matches(path, folder)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    #[cfg(not(windows))]
    fn matches_path(&self, path: &Path) -> Result<bool> {
        for folder in &self.folders {
            if path.starts_with(folder) {
                verify_project_directory(folder)?;
                match verify_project_directory(path) {
                    Err(Error::Io(std::io::ErrorKind::NotFound)) => continue,
                    result => result?,
                }
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Recheck the frozen approved roots without reading directory contents.
    pub(crate) fn verify_directories(&self) -> Result<()> {
        for folder in &self.folders {
            verify_project_directory(folder)?;
        }
        Ok(())
    }
}

impl Candidate {
    /// Return the first admitted CWD from [`ProjectSelection::admit`].
    ///
    /// Use [`Self::admitted_project_paths`] for every matched CWD. Neither helper
    /// identifies a repository root or grants continuing upload or source access.
    pub fn admitted_project_path(&self) -> Option<&Path> {
        self.project_paths.first().map(PathBuf::as_path)
    }

    /// Return all initially admitted CWDs in stable path order.
    ///
    /// Capture rechecks the approved root policy, not equality with this snapshot.
    /// The host owns project/worktree grouping and cache refresh.
    pub fn admitted_project_paths(&self) -> &[PathBuf] {
        &self.project_paths
    }

    /// Stream bounded local project/CWD evidence with default source limits.
    ///
    /// The host must authorize local source access first. Claude can read all
    /// transcript bytes up to `Limits::source_bytes` (512 MiB by default) through
    /// its admitted handle, retaining only bounded records and CWD paths. These
    /// reads can include session content. Only source-owned top-level `cwd` proves
    /// a path. Encoded directory names, tool paths, and lineage grant nothing.
    /// Codex and Pi use the bounded first header. OpenCode reads only
    /// bounded schema and this session's `directory` cell.
    ///
    /// This synchronous scan does not reserve, spool, upload, or grant ongoing
    /// upload consent. Run it on a bounded blocking worker. The host owns bounded
    /// metadata caching; the library owns no global cache and performs no Git read.
    pub fn project_evidence(&self) -> Result<ProjectEvidence> {
        self.project_evidence_with_limits(&Limits::default())
    }

    /// Stream source-owned CWDs with explicit byte/schema limits and a 30s deadline.
    ///
    /// At most 256 distinct paths of 4,096 UTF-8 bytes are retained. An exceeded
    /// byte, path-count, or time bound returns `Limit`, not a complete-looking set.
    /// Malformed, oversized, unfinished, or unowned ambiguous records make
    /// `scan_complete()` false. Capture cannot admit an incomplete result.
    pub fn project_evidence_with_limits(&self, limits: &Limits) -> Result<ProjectEvidence> {
        limits.validate()?;
        match &self.source {
            CandidateSource::Claude(source) => scan_claude(source, limits),
            CandidateSource::Codex(source, policy) => {
                source.project_evidence(limits, |file, id| {
                    crate::codex::project_evidence(
                        file,
                        id,
                        policy.map(|p| (source.path.as_path(), p)),
                    )
                })
            }
            CandidateSource::Pi(source) => {
                source.project_evidence(limits, crate::pi::project_evidence)
            }
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(source) => source.project_evidence(limits),
            #[cfg(any(unix, windows))]
            CandidateSource::Cursor(source) => source.project_evidence(limits),
        }
    }
}

/// Reject ambiguous lexical paths and normalize ordinary Windows drive syntax.
fn recorded_project_path(value: &str) -> Option<PathBuf> {
    let path = Path::new(value);
    if value.is_empty()
        || value.len() > MAX_PATH_BYTES
        || value.chars().any(char::is_control)
        || !path.is_absolute()
    {
        return None;
    }
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        if !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_))
        ) {
            return None;
        }
        crate::windows::normalized_drive_path(path).ok()
    }

    #[cfg(not(windows))]
    {
        let normalized: PathBuf = path.components().collect();
        (normalized.as_os_str() == path.as_os_str()
            && path
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_))))
        .then_some(normalized)
    }
}

/// Check path structure and each directory component without reading contents.
pub(crate) fn verify_project_directory(path: &Path) -> Result<()> {
    // Windows canonicalizes approved folders to verbatim drive paths. Provider
    // records still require ordinary drive syntax.
    #[cfg(windows)]
    let path = &crate::windows::normalized_drive_path(path).map_err(|_| Error::InvalidSource)?;
    if path.to_str().and_then(recorded_project_path).is_none() {
        return Err(Error::InvalidSource);
    }
    #[cfg(unix)]
    {
        crate::filesystem::open_source(path, true)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        crate::windows::open_source(path, true)?;
        Ok(())
    }
    #[cfg(not(any(unix, windows)))]
    {
        Err(Error::UnsupportedPlatform)
    }
}

/// Stream local CWD evidence without retaining the full source or uploading it.
fn scan_claude(source: &ClaudeSource, limits: &Limits) -> Result<ProjectEvidence> {
    let mut file = source.directory.source_file(&source.filename)?;
    #[cfg(windows)]
    let _read_pin = crate::windows::pin_source_read(&file)?;
    let before = crate::filesystem::FileGeneration::read(&file)?;
    if before.len() > limits.source_bytes {
        return Err(Error::Limit);
    }
    let deadline = Instant::now() + PROJECT_SCAN_TIME;
    let mut scan =
        ClaudeProjectScan::new(&source.native_session_id, source.native_agent_id.as_deref());
    let mut digest = Sha256::new();
    let mut buffer = [0; PROJECT_READ_BYTES];
    let mut remaining = before.len();
    while remaining > 0 {
        if Instant::now() >= deadline {
            return Err(Error::Limit);
        }
        let count = remaining.min(buffer.len() as u64) as usize;
        let count = file.read(&mut buffer[..count])?;
        if count == 0 {
            return Err(Error::SourceChanged);
        }
        digest.update(&buffer[..count]);
        scan.feed(&buffer[..count])?;
        remaining -= count as u64;
    }
    if Instant::now() >= deadline {
        return Err(Error::Limit);
    }
    if !before.matches(&file)? {
        return Err(Error::SourceChanged);
    }
    let mut evidence = scan.evidence();
    evidence.source_digest = Some(crate::contract::hex(&digest.finalize()));
    Ok(evidence)
}

/// Inspect only owned top-level CWD fields while discarding message content.
///
/// Capture can feed the full stream after reservation. A malformed, oversized,
/// or unfinished record denies a complete project check without changing bytes.
pub(crate) struct ClaudeProjectScan {
    session: String,
    agent: Option<String>,
    line: Vec<u8>,
    invalid: bool,
    oversized: bool,
    paths: BTreeSet<PathBuf>,
    initial_path: Option<PathBuf>,
}

impl ClaudeProjectScan {
    pub(crate) fn new(session: &str, agent: Option<&str>) -> Self {
        Self {
            session: session.into(),
            agent: agent.map(str::to_owned),
            line: Vec::new(),
            invalid: false,
            oversized: false,
            paths: BTreeSet::new(),
            initial_path: None,
        }
    }

    pub(crate) fn feed(&mut self, bytes: &[u8]) -> Result<()> {
        for byte in bytes {
            if *byte == b'\n' {
                self.finish_line()?;
            } else if self.line.len() < PROJECT_RECORD_BYTES && !self.oversized {
                self.line.push(*byte);
            } else {
                self.oversized = true;
                self.invalid = true;
            }
        }
        Ok(())
    }

    fn finish_line(&mut self) -> Result<()> {
        if !self.oversized && !self.line.is_empty() {
            match serde_json::from_slice::<CwdRecord>(&self.line) {
                Ok(record) => self.inspect(record)?,
                Err(_) => self.invalid = true,
            }
        }
        self.line.clear();
        self.oversized = false;
        Ok(())
    }

    fn inspect(&mut self, record: CwdRecord) -> Result<()> {
        let owned = record.session.as_deref() == Some(self.session.as_str())
            && record.agent == self.agent
            && (self.agent.is_some() || !record.sidechain);
        if !owned {
            if record.session.is_none() && record.cwd.is_some() {
                self.invalid = true;
            }
            return Ok(());
        }
        if let Some(cwd) = record.cwd {
            if let Some(path) = recorded_project_path(&cwd) {
                self.initial_path.get_or_insert_with(|| path.clone());
                self.paths.insert(path);
                if self.paths.len() > MAX_PROJECT_PATHS {
                    return Err(Error::Limit);
                }
            } else {
                self.invalid = true;
            }
        }
        Ok(())
    }

    fn evidence(&self) -> ProjectEvidence {
        ProjectEvidence {
            paths: self.paths.iter().cloned().collect(),
            initial_path: self.initial_path.clone(),
            complete: !self.invalid && !self.oversized && self.line.is_empty(),
            source_digest: None,
        }
    }

    pub(crate) fn validate_complete(&self, selection: &ProjectSelection) -> Result<()> {
        if !selection.matches(&self.evidence())? {
            return Err(Error::SourceChanged);
        }
        Ok(())
    }
}

#[derive(Default)]
struct CwdRecord {
    session: Option<String>,
    agent: Option<String>,
    sidechain: bool,
    cwd: Option<String>,
}

impl<'de> Deserialize<'de> for CwdRecord {
    fn deserialize<D: serde::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct RecordVisitor;
        impl<'de> Visitor<'de> for RecordVisitor {
            type Value = CwdRecord;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a native record object")
            }

            fn visit_map<M: MapAccess<'de>>(
                self,
                mut map: M,
            ) -> std::result::Result<CwdRecord, M::Error> {
                let mut record = CwdRecord::default();
                let mut fields = [false; 4];
                while let Some(key) = map.next_key::<String>()? {
                    let index = match key.as_str() {
                        "sessionId" => Some(0),
                        "agentId" => Some(1),
                        "isSidechain" => Some(2),
                        "cwd" => Some(3),
                        _ => None,
                    };
                    if let Some(index) = index
                        && std::mem::replace(&mut fields[index], true)
                    {
                        return Err(serde::de::Error::custom("duplicate native evidence"));
                    }
                    match key.as_str() {
                        "sessionId" => record.session = map.next_value()?,
                        "agentId" => record.agent = map.next_value()?,
                        "isSidechain" => record.sidechain = map.next_value()?,
                        "cwd" => record.cwd = map.next_value()?,
                        _ => {
                            map.next_value::<IgnoredAny>()?;
                        }
                    }
                }
                Ok(record)
            }
        }
        deserializer.deserialize_map(RecordVisitor)
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_recorded_paths_share_one_drive_spelling() {
    let expected = Path::new(r"C:\work\repo");
    for path in [r"c:\work\repo", r"C:/work/repo/", r"C:\work\\repo"] {
        let evidence = ProjectEvidence::recorded(path);
        assert_eq!(evidence.initial_project_path(), Some(expected));
    }
    for path in [
        r"\\?\C:\work\repo",
        r"\\host\share\repo",
        r"C:\work\..\repo",
    ] {
        assert!(ProjectEvidence::recorded(path).project_paths().is_empty());
    }
    let mut scan = ClaudeProjectScan::new("selected", None);
    scan.feed(b"{\"sessionId\":\"selected\",\"cwd\":\"c:/work/repo/\"}\n")
        .unwrap();
    scan.feed(b"{\"sessionId\":\"selected\",\"cwd\":\"C:\\\\work\\\\repo\"}\n")
        .unwrap();
    assert_eq!(scan.evidence().project_paths(), &[expected.to_owned()]);
}

#[cfg(all(test, windows))]
#[test]
fn windows_project_selection_matches_case_variants_and_checks_descendants() {
    let root = tempfile::tempdir().unwrap();
    // Expand Windows short directory names so only the project name's case varies.
    let canonical = root.path().canonicalize().unwrap();
    let recorded = crate::windows::normalized_drive_path(&canonical).unwrap();
    let approved = canonical.join("Repo");
    std::fs::create_dir_all(approved.join("Child")).unwrap();
    std::fs::create_dir(canonical.join("Repo-other")).unwrap();
    let selection = ProjectSelection::new(vec![approved]).unwrap();
    for (path, matches) in [
        (r"repo", true),
        (r"repo\child", true),
        (r"repo\missing", false),
        (r"repo-other", false),
    ] {
        let path = recorded.join(path);
        let evidence = ProjectEvidence::recorded(path.to_str().unwrap());
        assert_eq!(selection.matches(&evidence).unwrap(), matches, "{path:?}");
    }
}
