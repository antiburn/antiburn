//! Private durable capture and one-chunk upload reconciliation.
//!
//! The host owns consent and scheduling. Run filesystem, SQLite, compression, and
//! transport work on bounded blocking workers, not UI or async runtime threads.

use crate::contract::{encode_bounded, hex, safe_id};
use crate::directory::Directory;
use crate::discovery::{CandidateSource, ClaudeSource};
use crate::filesystem::FileGeneration;
use crate::protocol::{
    stream_spec, validate_manifest, validate_plan, validate_status, validate_status_progress,
};
use crate::stream::{ChunkStream, NativeMetadata, chunk_name};
use crate::*;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fs::File;
use std::io::{Read, Seek};
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::SystemTime;

mod concurrent;
mod inventory;
pub use concurrent::{ConcurrentSpool, SpoolClaim};

const MAX_DIRECTORY_FILES: usize = 132;
const LEGACY_CODEX_EXCLUSIONS: &str = ".codex-excluded";

fn lock_state<T>(state: &Mutex<T>) -> Result<MutexGuard<'_, T>> {
    state.lock().map_err(|_| Error::CorruptSpool)
}

/// Match the job's observation to the same descriptors used for capture.
fn verify_file_generation(expected: Option<&str>, pins: &[FileGeneration]) -> Result<()> {
    if let Some(expected) = expected
        && FileGeneration::key(pins)? != expected
    {
        return Err(Error::FileGenerationChanged);
    }
    Ok(())
}

/// Retain file pins across reservation; SQLite payload opens only afterward.
enum PreparedSource<'a> {
    Claude {
        source: &'a ClaudeSource,
        files: Vec<File>,
        pinned: Vec<FileGeneration>,
    },
    HeaderFile {
        file: File,
        pinned: FileGeneration,
    },
    #[cfg(any(unix, windows))]
    OpenCode(&'a crate::opencode::OpenCodeSource),
    #[cfg(any(unix, windows))]
    Cursor {
        source: &'a crate::cursor::CursorSource,
        selection: &'a ProjectSelection,
        pin: Option<crate::cursor::CursorPin>,
    },
}

type TransferCheck<'a> = &'a dyn Fn(&QueueEntry) -> Result<bool>;

struct CaptureCheckpoint<'a, F> {
    file_generation: Option<&'a str>,
    relationship: Option<RelationshipProof>,
    require_saved_request: bool,
    before_reserve: F,
}

/// Private saved bodies and durable queue records owned by one executor.
///
/// The desktop host owns consent, credentials, request selection, and terminal
/// state. This value owns the exclusive spool lock and all queue file changes.
/// Drop it to stop execution; dropping it never cancels captures or deletes
/// native bytes. Run its blocking methods on a bounded blocking worker, never on
/// UI or async runtime threads. Unsupported platforms return [`Error::UnsupportedPlatform`].
pub struct Spool {
    root: Arc<Directory>,
    root_path: Arc<std::path::PathBuf>,
    require_named_root: bool,
    limits: Limits,
    _lock: Arc<File>,
    next_attempt_deadline: Arc<Mutex<Option<SystemTime>>>,
    // Keep the time of a failed check. A clock change must not undo an observed expiry.
    damaged_entries: Arc<Mutex<BTreeMap<String, SystemTime>>>,
}

impl Spool {
    /// Create or reopen a private spool and acquire its exclusive lock.
    ///
    /// `root` must be an absolute path with no symlink components and an existing
    /// parent. On Unix, directories require mode `0700` and files require
    /// mode `0600`. On Windows, the spool requires a fixed local drive and
    /// protected current-user ACLs. Both require private ownership and one
    /// hard link per file. Another executor returns [`Error::Busy`].
    ///
    /// Opening removes an unpublished directory only when it is empty or holds
    /// just its complete initial record. Conflicting names for one ID stay in
    /// place. Opening also finishes terminal deletion,
    /// recovers a validated accepted status saved with an older pending state,
    /// and retires expired attempts. Accepted receipts and chunks stay until
    /// the host commits progress and acknowledges them. Opening does not read
    /// native sources or contact a transport.
    ///
    /// A damaged or unsupported capture stays in place for recovery and cannot
    /// authorize another capture under its ID. Other valid entries can resume.
    pub fn open(root: &Path, limits: Limits) -> Result<Self> {
        Self::open_owned(root, limits, false)
    }

    fn open_owned(root: &Path, limits: Limits, require_named_root: bool) -> Result<Self> {
        limits.validate()?;
        let root_path = Arc::new(root.to_owned());
        let root = Directory::open(root)?;
        #[cfg(windows)]
        let lock = root.owner_file()?;
        #[cfg(not(windows))]
        let lock = match root.file("queue.lock", true) {
            Ok(file) => file,
            Err(Error::Io(std::io::ErrorKind::AlreadyExists)) => root.file("queue.lock", false)?,
            Err(error) => return Err(error),
        };
        lock.try_lock().map_err(|_| Error::Busy)?;
        let mut spool = Self {
            root: Arc::new(root),
            root_path,
            require_named_root,
            limits,
            _lock: Arc::new(lock),
            next_attempt_deadline: Arc::default(),
            damaged_entries: Arc::default(),
        };
        spool.recover_terminal_entries()?;
        spool.retire_expired_attempts(SystemTime::now())?;
        Ok(spool)
    }

    /// Retire expired provisional transfers without contacting Cloud. Run on
    /// startup, wake, and regular scheduler turns even when uploads are paused.
    ///
    /// A retired attempt keeps its capture ID, reservation, manifest, plan,
    /// finalization intent, and every chunk. Only matching integrity acceptance
    /// or receipts for a replacement attempt can restore transfer credit.
    pub fn retire_expired_attempts(&self, now: SystemTime) -> Result<()> {
        if !self.attempt_retirement_due(now)? {
            return Ok(());
        }
        let entries = self.entries_at(now)?;
        *lock_state(&self.next_attempt_deadline)? = None;
        for mut entry in entries {
            if Self::retire_if_due(&mut entry, now) {
                let result = self
                    .root
                    .open_dir(&entry.identity.capture_id)
                    .and_then(|directory| {
                        self.check_entry_layout(&directory, &entry)?;
                        self.save(&directory, &entry)
                    });
                if result.is_err() {
                    lock_state(&self.damaged_entries)?.insert(entry.identity.capture_id, now);
                }
            } else {
                self.remember_deadline(&entry)?;
            }
        }
        Ok(())
    }

    fn attempt_retirement_due(&self, now: SystemTime) -> Result<bool> {
        Ok(lock_state(&self.next_attempt_deadline)?.is_some_and(|at| at <= now))
    }

    /// The host must obtain consent and bind this source to the destination
    /// before calling. A policy-bearing Codex capture reads its bounded first
    /// header before reserve. Capture saves native payload only after reserve
    /// succeeds. Separately authorized local project-evidence scans can read
    /// bounded transcript content before capture. Those scans upload no content.
    ///
    /// Use a scoped candidate and a fresh, globally unique capture ID. Repeating
    /// an existing identity returns its saved entry without reading new source
    /// bytes or replacing metadata. Different bindings return
    /// [`Error::IdentityMismatch`].
    ///
    /// Admission errors can occur before publication. After a `Preparing` entry
    /// is published, a reservation, read, mutation, or metadata failure leaves it
    /// interrupted. Inspect [`Self::entries`] after failure. Explicitly cancel
    /// that entry before capturing a later generation with a new ID.
    ///
    /// Successful capture freezes exact native streams and typed metadata on
    /// disk. Upload resume never reopens the source.
    pub fn capture(
        &mut self,
        identity: CaptureIdentity,
        candidate: &Candidate,
        sections: MetadataSections,
        transport: &mut impl Transport,
    ) -> Result<QueueEntry> {
        self.capture_with_checkpoint(
            identity,
            candidate,
            sections,
            transport,
            CaptureCheckpoint {
                file_generation: None,
                relationship: None,
                require_saved_request: false,
                before_reserve: || Ok(()),
            },
        )
    }

    fn capture_with_checkpoint(
        &mut self,
        identity: CaptureIdentity,
        candidate: &Candidate,
        sections: MetadataSections,
        transport: &mut impl Transport,
        checkpoint: CaptureCheckpoint<'_, impl FnOnce() -> Result<()>>,
    ) -> Result<QueueEntry> {
        identity.validate()?;
        if identity.source_id != candidate.source_id {
            return Err(Error::IdentityMismatch);
        }
        let name = identity.capture_id.clone();
        self.check_available_id(&name)?;
        match self.root.open_dir(&name) {
            Ok(directory) => {
                let existing = self.read_directory_entry(&directory, &name)?;
                if existing.identity != identity {
                    return Err(Error::IdentityMismatch);
                }
                self.check_entry_layout(&directory, &existing)?;
                // A repeated capture call must not read a newer source generation.
                return Ok(existing);
            }
            Err(Error::Io(std::io::ErrorKind::NotFound)) => {}
            Err(error) => return Err(error),
        }
        self.capture_source(identity, candidate, sections, transport, None, checkpoint)
    }

    /// Retry an empty preparation under its fixed identity and saved request.
    ///
    /// The host must recheck current consent, source identity, observation, and
    /// project admission. If the entry has no exact request, the host must have
    /// recorded a definitive capacity refusal and clear its proof before retry.
    ///
    /// No manifest, plan, status, completion or files beyond `record.json` may
    /// exist. An empty entry with a known reservation and exact request must
    /// receive the same reservation again before reading content.
    pub fn retry_reservation(
        &mut self,
        identity: CaptureIdentity,
        candidate: &Candidate,
        sections: MetadataSections,
        transport: &mut impl Transport,
    ) -> Result<QueueEntry> {
        self.retry_with_checkpoint(
            identity,
            candidate,
            sections,
            transport,
            CaptureCheckpoint {
                file_generation: None,
                relationship: None,
                require_saved_request: false,
                before_reserve: || Ok(()),
            },
        )
    }

    fn retry_with_checkpoint(
        &mut self,
        identity: CaptureIdentity,
        candidate: &Candidate,
        sections: MetadataSections,
        transport: &mut impl Transport,
        checkpoint: CaptureCheckpoint<'_, impl FnOnce() -> Result<()>>,
    ) -> Result<QueueEntry> {
        identity.validate()?;
        if identity.source_id != candidate.source_id {
            return Err(Error::IdentityMismatch);
        }
        self.check_available_id(&identity.capture_id)?;
        let directory = self.root.open_dir(&identity.capture_id)?;
        let entry = self.read_directory_entry(&directory, &identity.capture_id)?;
        if entry.identity != identity {
            return Err(Error::IdentityMismatch);
        }
        if entry.state != CaptureState::Preparing
            || (entry.reservation_id.is_some() && entry.reservation_request.is_none())
            || !Self::preparation_is_empty(&entry, &directory)?
        {
            return Err(Error::InterruptedCapture);
        }
        self.capture_source(
            identity,
            candidate,
            sections,
            transport,
            Some((directory, entry)),
            checkpoint,
        )
    }

    /// Reconcile an unknown reservation reply without opening the provider
    /// source. The host must verify current account, destination, and consent.
    /// Save the returned reservation before allowing cancellation or a later
    /// capture of the same, rechecked source generation. A lost spool lock or a
    /// changed preparation prevents saving the reply.
    pub fn replay_reservation(
        &mut self,
        identity: &CaptureIdentity,
        transport: &mut impl Transport,
    ) -> Result<QueueEntry> {
        identity.validate()?;
        let (directory, mut entry) = self.open_entry(&identity.capture_id)?;
        if entry.identity != *identity {
            return Err(Error::IdentityMismatch);
        }
        if !entry.can_replay_reservation() || !Self::preparation_is_empty(&entry, &directory)? {
            return Err(Error::InterruptedCapture);
        }
        let maximum_expanded = entry
            .reservation_request
            .as_ref()
            .ok_or(Error::CorruptSpool)?
            .maximum_expanded_bytes;
        self.reserve_preparation(&mut entry, maximum_expanded, transport)?;
        Ok(entry)
    }

    /// Prepare bounded source reads and reserve before saving native bytes.
    /// A supplied directory has already passed the empty-reservation retry checks.
    fn capture_source(
        &mut self,
        identity: CaptureIdentity,
        candidate: &Candidate,
        sections: MetadataSections,
        transport: &mut impl Transport,
        existing: Option<(Directory, QueueEntry)>,
        checkpoint: CaptureCheckpoint<'_, impl FnOnce() -> Result<()>>,
    ) -> Result<QueueEntry> {
        if sections.contains_key(crate::contract::CLAUDE_LAUNCH_SECTION) {
            return Err(Error::InvalidMetadata);
        }
        validate_sections(&sections)?;
        if let Some(section) = sections.get(crate::title::SECTION_KEY)
            && (!crate::title::supports(candidate.source_kind())
                || crate::title::fingerprint(section, candidate.native_session_id()).is_none())
        {
            return Err(Error::InvalidMetadata);
        }
        let limits = &self.limits;
        let saved_maximum = existing
            .as_ref()
            .and_then(|(_, entry)| entry.reservation_request.as_ref())
            .map(|request| request.maximum_expanded_bytes);
        // Workspace proof can exceed a small session's export. Apply its measured
        // size to the spool writer, not to the provider's independent proof reads.
        #[cfg(any(unix, windows))]
        let sqlite_bytes = candidate.sqlite_export.as_ref().map_or_else(
            || {
                let maximum = saved_maximum
                    .unwrap_or(limits.capture_bytes)
                    .min(limits.capture_bytes);
                limits.source_bytes.min(maximum.saturating_sub(1))
            },
            |(_, bytes)| *bytes,
        );
        if candidate
            .sqlite_export
            .as_ref()
            .is_some_and(|(_, bytes)| *bytes > limits.source_bytes)
        {
            return Err(Error::Limit);
        }
        if let Some(selection) = &candidate.project_selection {
            selection.verify_directories()?;
        }
        let expected_generation = checkpoint
            .file_generation
            .or_else(|| transport.expected_file_generation());
        let (prepared, native_bytes, native_streams) = match &candidate.source {
            CandidateSource::Claude(source) => {
                let (files, pinned, native_bytes) = pin_claude(source, limits)?;
                verify_file_generation(expected_generation, &pinned)?;
                let count = files.len();
                (
                    PreparedSource::Claude {
                        source,
                        files,
                        pinned,
                    },
                    native_bytes,
                    count,
                )
            }
            CandidateSource::Codex(source, _) | CandidateSource::Pi(source) => {
                let (mut file, pinned) = source.pin(limits)?;
                verify_file_generation(expected_generation, std::slice::from_ref(&pinned))?;
                if let CandidateSource::Codex(_, Some(policy)) = &candidate.source {
                    #[cfg(windows)]
                    let _read_pin = crate::windows::pin_source_read(&file)?;
                    crate::codex::read_header(
                        &mut file,
                        candidate.native_session_id(),
                        Some((&source.path, *policy)),
                    )?;
                    if !pinned.matches(&file)? {
                        return Err(Error::FileGenerationChanged);
                    }
                    file.rewind()?;
                }
                let size = pinned.len();
                (PreparedSource::HeaderFile { file, pinned }, size, 1)
            }
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(source) => {
                (PreparedSource::OpenCode(source), sqlite_bytes, 1)
            }
            #[cfg(any(unix, windows))]
            CandidateSource::Cursor(source) => {
                let selection = candidate
                    .project_selection
                    .as_ref()
                    .ok_or(Error::InvalidSource)?;
                let pin = source.pin(limits)?;
                if let Some(pin) = &pin {
                    verify_file_generation(
                        expected_generation,
                        std::slice::from_ref(pin.generation()),
                    )?;
                }
                let bytes = pin
                    .as_ref()
                    .map_or(sqlite_bytes, crate::cursor::CursorPin::len);
                (
                    PreparedSource::Cursor {
                        source,
                        selection,
                        pin,
                    },
                    bytes,
                    1,
                )
            }
        };
        // Every capture needs a nonempty metadata stream. Reserve up to its
        // upper bound, then check its encoded length before freezing the capture.
        if native_bytes >= limits.capture_bytes {
            return Err(Error::Limit);
        }
        if saved_maximum.is_some_and(|maximum| native_bytes >= maximum) {
            return Err(Error::SourceChanged);
        }
        let maximum_expanded = (native_bytes + METADATA_BYTES)
            .min(limits.capture_bytes)
            .min(saved_maximum.unwrap_or(limits.capture_bytes));
        let (used, count) = self.usage()?;
        let maximum_compressed =
            maximum_expanded + native_bytes / 100 + native_streams as u64 * 1024 + 2048;
        let new_entry = existing.is_none();
        let disk_reservation = maximum_compressed + if new_entry { 2 * RECORD_BYTES } else { 0 };
        if (new_entry && count >= self.limits.queue_entries)
            || disk_reservation > self.limits.spool_bytes.saturating_sub(used)
        {
            return Err(Error::SpoolCapacity);
        }
        let (directory, mut entry) = match existing {
            Some((directory, entry)) => (Some(directory), entry),
            None => (
                None,
                QueueEntry {
                    identity,
                    state: CaptureState::Preparing,
                    reservation_id: None,
                    reservation_request: None,
                    upload_attempt: None,
                    attempt_retired: false,
                    manifest: None,
                    upload_plan: None,
                    server_status: None,
                    completion_submitted: false,
                },
            ),
        };
        if entry.reservation_request.is_none() {
            entry.reservation_request =
                transport.reservation_request(&entry.identity, maximum_expanded)?;
            if let Some(request) = &entry.reservation_request {
                if !request.valid_for(&entry.identity)
                    || request.maximum_expanded_bytes != maximum_expanded
                    || request.native_session_id != candidate.native_session_id()
                {
                    return Err(Error::IdentityMismatch);
                }
                if let Some(directory) = &directory {
                    // Legacy capacity retries must also save the request before dispatch.
                    self.save(directory, &entry)?;
                }
            }
        }
        if checkpoint.require_saved_request {
            let (agent, source_format) = candidate.source_kind().upload_names();
            if !entry.reservation_request.as_ref().is_some_and(|request| {
                request.agent == agent && request.source_format == source_format
            }) {
                return Err(Error::IdentityMismatch);
            }
        }
        if directory.is_none() {
            self.create_entry(&entry.identity.capture_id, &entry)?;
        }
        if entry
            .reservation_request
            .as_ref()
            .is_some_and(|request| request.native_session_id != candidate.native_session_id())
        {
            return Err(Error::SourceChanged);
        }
        (checkpoint.before_reserve)()?;
        let directory = self.reserve_preparation(&mut entry, maximum_expanded, transport)?;
        transport.check_source_authority()?;

        let mut claude_proof = None;
        let (mut streams, mut metadata) = match prepared {
            PreparedSource::Claude {
                source,
                files,
                pinned,
            } => {
                let (streams, metadata, proof) =
                    capture_claude(Some(&directory), candidate, source, files, pinned, sections)?;
                claude_proof = Some(proof);
                (streams, metadata)
            }
            PreparedSource::HeaderFile { file, pinned } => capture_header_file(
                Some(&directory),
                candidate,
                file,
                pinned,
                sections,
                maximum_expanded,
            )?,
            #[cfg(any(unix, windows))]
            PreparedSource::OpenCode(source) => capture_opencode(
                ExportTarget::Save(self, &directory),
                limits,
                candidate,
                source,
                native_bytes,
                sections,
            )?,
            #[cfg(any(unix, windows))]
            PreparedSource::Cursor {
                source,
                selection,
                pin,
            } => capture_cursor(
                ExportTarget::Save(self, &directory),
                limits,
                source,
                selection,
                pin,
                native_bytes,
                sections,
            )?,
        };
        scope_file_parent(candidate, &mut metadata);
        let validate_export = || {
            // A sibling can change the launch proof while reserve is in flight.
            // Compare the exact metadata that will supply the manifest.
            if let Some(expected) = &checkpoint.relationship
                && !claude_proof
                    .map_or_else(|| metadata.relationship_proof(), Ok)
                    .is_ok_and(|actual| &actual == expected)
            {
                return Err(Error::SourceChanged);
            }
            if candidate.sqlite_export.as_ref().is_some_and(|(digest, _)| {
                streams.first().map(|stream| &stream.expanded_sha256) != Some(digest)
            }) {
                return Err(Error::SourceChanged);
            }
            validate_section_bindings(&metadata.sections, &streams)?;
            let fingerprint = metadata.stable_fingerprint()?;
            let metadata = encode_bounded(&metadata, METADATA_BYTES)?;
            let native_size: u64 = streams.iter().map(|stream| stream.expanded_bytes).sum();
            if native_size + metadata.len() as u64 > maximum_expanded {
                return Err(Error::Limit);
            }
            Ok((fingerprint, metadata))
        };
        let (metadata_fingerprint, metadata) = match validate_export() {
            Ok(metadata) => metadata,
            Err(error @ (Error::Limit | Error::SourceChanged)) => {
                // These chunks came from this preparation. Keep the reservation
                // record. No manifest or upload plan exists.
                self.check_lock()?;
                for stream in &streams {
                    for chunk in &stream.chunks {
                        directory.remove(
                            &chunk_name(&ChunkKey {
                                stream_id: stream.stream_id.clone(),
                                index: chunk.index,
                            }),
                            false,
                        )?;
                    }
                }
                directory.sync()?;
                return Err(error);
            }
            Err(error) => return Err(error),
        };
        let stream_count = streams.len() + 1;
        let (id, role, schema) =
            stream_spec(candidate.source_kind(), stream_count - 1, stream_count);
        let mut stream = ChunkStream::new(&directory, id, METADATA_BYTES);
        stream.write(&metadata)?;
        streams.push(stream.finish(role, schema)?);
        let mut manifest = CaptureManifest {
            version: CAPTURE_VERSION,
            identity: entry.identity.clone(),
            compression: "gzip-mtime0-os255-level6".into(),
            chunk_expanded_bytes: CHUNK_BYTES,
            metadata_fingerprint,
            source_fingerprint: String::new(),
            streams,
        };
        manifest.source_fingerprint = manifest.calculate_source_fingerprint()?;
        validate_manifest(&manifest, &self.limits)?;
        entry.manifest = Some(manifest);
        entry.state = CaptureState::Queued;
        self.save(&directory, &entry)?;
        Ok(entry)
    }

    /// Drain saved parts synchronously. Schedulers should use resume_step.
    ///
    /// Return after acceptance, completion submission, a polling turn without
    /// an upload, or one bounded part pass plus a completion turn. This helper
    /// is not a fair scheduler or a loop that waits for
    /// integrity acceptance. Errors retain the same retry identity and bodies.
    pub fn resume(
        &mut self,
        identity: &CaptureIdentity,
        transport: &mut impl Transport,
    ) -> Result<QueueEntry> {
        let mut turns = 0usize;
        loop {
            let step = self.resume_step(identity, transport)?;
            turns += 1;
            let maximum_turns = step
                .entry
                .upload_plan
                .as_ref()
                .map_or(1, |plan| plan.chunks.len().saturating_add(1));
            if step.uploaded_chunk.is_none()
                || turns >= maximum_turns
                || matches!(
                    step.entry.state,
                    CaptureState::Accepted | CaptureState::Cancelled
                )
            {
                return Ok(step.entry);
            }
        }
    }

    /// Apply the host's Codex policy to the first header of the frozen capture.
    ///
    /// Verify the exact saved identity and compressed digest before decoding.
    /// Read no live rollout and make no transfer or state change.
    pub fn check_saved_codex_header(
        &self,
        identity: &CaptureIdentity,
        locator: &SourceLocator,
        policy: CodexHeaderPolicy,
    ) -> Result<()> {
        self.check_lock()?;
        identity.validate()?;
        let native_id = &locator.native_session_id;
        if locator.format != CaptureSourceKind::CodexJsonl
            || locator.native_agent_id.is_some()
            || !safe_id(native_id)
            || identity.source_id != format!("{}/codex/{native_id}", locator.source_scope_id)
        {
            return Err(Error::IdentityMismatch);
        }
        let name = &identity.capture_id;
        let directory = self.root.open_dir(name)?;
        let entry = self.read_directory_entry(&directory, name)?;
        if entry.identity != *identity {
            return Err(Error::IdentityMismatch);
        }
        let stream = entry
            .manifest
            .as_ref()
            .and_then(|manifest| manifest.streams.first())
            .filter(|stream| stream.stream_id == "transcript" && stream.schema == "codex-jsonl")
            .ok_or(Error::CorruptSpool)?;
        let chunk = stream.chunks.first().ok_or(Error::CorruptSpool)?;
        let key = ChunkKey {
            stream_id: stream.stream_id.clone(),
            index: 0,
        };
        let file = self.checked_part(&directory, &key, chunk)?;
        let mut reader = flate2::read::GzDecoder::new(file.take(chunk.compressed_bytes));
        crate::codex::read_header(&mut reader, native_id, Some((&locator.location, policy)))?;
        Ok(())
    }

    /// Reconcile and send at most one independently compressed saved chunk.
    ///
    /// A turn negotiates only when no plan is saved, validates the saved plan,
    /// reconciles authoritative status, and hashes at most the selected saved
    /// chunk before sending it. Completion uses a later turn after all required
    /// upload receipts exist. Poll again while the returned state is
    /// `AwaitingIntegrity`. Unchanged status does not rewrite the queue record.
    ///
    /// The caller must recheck current consent and authorization before each
    /// turn. Errors never authorize a new identity, destination, or body.
    /// `Preparing` returns [`Error::InterruptedCapture`]. Acceptance saves state
    /// and verified status together. Its receipt and chunks remain until the
    /// host commits its progress and calls [`Self::acknowledge_accepted`].
    pub fn resume_step(
        &mut self,
        identity: &CaptureIdentity,
        transport: &mut impl Transport,
    ) -> Result<ResumeStep> {
        self.advance_capture(identity, transport, true, None)
    }

    /// Advance a capture whose host owns the finalization replay budget.
    ///
    /// Poll an existing finalization intent even if its reply was lost. The host
    /// can call [`Self::replay_finalization`] after the poll. That call saves a
    /// successful submission on the attempt before any further work.
    /// Return after saving and checking a replacement so the host can use its
    /// retry state on the next turn. The last verified part can start the first
    /// finalization in this turn. The transport must authorize each request.
    pub fn resume_step_without_finalization_replay(
        &mut self,
        identity: &CaptureIdentity,
        transport: &mut impl Transport,
    ) -> Result<ResumeStep> {
        self.advance_capture(identity, transport, false, None)
    }

    fn advance_capture(
        &self,
        identity: &CaptureIdentity,
        transport: &mut impl Transport,
        replay_finalization: bool,
        mut continue_transfer: Option<TransferCheck<'_>>,
    ) -> Result<ResumeStep> {
        identity.validate()?;
        let name = &identity.capture_id;
        let (directory, mut entry) = self.open_entry(name)?;
        if entry.identity != *identity {
            return Err(Error::IdentityMismatch);
        }
        self.recheck_damaged_entry(&directory, &mut entry)?;
        if entry.state == CaptureState::Preparing {
            return Err(Error::InterruptedCapture);
        }
        if matches!(
            entry.state,
            CaptureState::Accepted | CaptureState::Cancelled
        ) {
            return step_result(entry, None);
        }
        if Self::retire_if_due(&mut entry, SystemTime::now()) {
            self.save(&directory, &entry)?;
        }
        let manifest = entry.manifest.clone().ok_or(Error::CorruptSpool)?;
        let reservation = entry.reservation_id.clone().ok_or(Error::CorruptSpool)?;
        let plan = match entry.upload_plan.clone() {
            Some(plan) => plan,
            None => {
                let plan = self.transfer_call(&directory, &mut entry, transport, |transport| {
                    let plan =
                        transport.negotiate_with_spool_check(&reservation, &manifest, &|| {
                            self.check_lock()
                        })?;
                    validate_plan(&plan, &manifest)?;
                    Ok(plan)
                })?;
                entry.upload_plan = Some(plan.clone());
                self.save(&directory, &entry)?;
                plan
            }
        };
        let attempt = entry.upload_attempt.clone();
        let mut confirmed = self.reconcile_status(
            &directory,
            &mut entry,
            transport,
            &reservation,
            &manifest,
            &plan,
        )?;
        if entry.state == CaptureState::Accepted
            || (!replay_finalization && entry.upload_attempt != attempt)
        {
            return step_result(entry, None);
        }
        if entry.attempt_retired && entry.state != CaptureState::AwaitingIntegrity {
            self.renew_attempt(
                &directory,
                &mut entry,
                transport,
                (&reservation, &manifest, &plan),
            )?;
            return step_result(entry, None);
        }
        let mut uploaded = None;
        while !entry.attempt_retired {
            let Some(planned) = plan.chunks.iter().find(|chunk| {
                chunk.disposition == ChunkDisposition::Upload && !confirmed.contains(&chunk.key)
            }) else {
                break;
            };
            if uploaded.is_some() {
                // Only the immediately preceding confirmation can replace a
                // preflight. Never carry this permission across a return.
                let Some(check) = continue_transfer.take() else {
                    return step_result(entry, uploaded);
                };
                if attempt.is_none() || !check(&entry)? {
                    return step_result(entry, uploaded);
                }
                self.check_lock()?;
                if Self::retire_if_due(&mut entry, SystemTime::now()) {
                    self.save(&directory, &entry)?;
                    return step_result(entry, None);
                }
            }
            let chunk = manifest.chunk(&planned.key).ok_or(Error::CorruptSpool)?;
            let body = self.checked_part(&directory, &planned.key, chunk)?;
            if Self::retire_if_due(&mut entry, SystemTime::now()) {
                self.save(&directory, &entry)?;
                return step_result(entry, None);
            }
            self.transfer_call(&directory, &mut entry, transport, |transport| {
                transport.upload_saved_part(
                    &reservation,
                    &manifest,
                    &plan,
                    (&planned.key, chunk),
                    body,
                    &|| self.check_lock(),
                )
            })?;
            confirmed = self.reconcile_status(
                &directory,
                &mut entry,
                transport,
                &reservation,
                &manifest,
                &plan,
            )?;
            if !confirmed.contains(&planned.key) {
                if entry.attempt_retired {
                    return step_result(entry, None);
                }
                return Err(Error::Transport(crate::TransportError::Offline));
            }
            uploaded = Some(planned.key.clone());
            // Only the host-managed path can use this fresh status for the
            // first submission. Keep the one-part boundary for resume_step.
            if replay_finalization
                || entry.state != CaptureState::Queued
                || entry.upload_attempt != attempt
            {
                return step_result(entry, uploaded);
            }
        }
        if !entry.completion_submitted
            && (replay_finalization || entry.state != CaptureState::AwaitingIntegrity)
        {
            // Save intent before the idempotent completion request.
            entry.state = CaptureState::AwaitingIntegrity;
            self.save(&directory, &entry)?;
            self.submit_finalization(
                &directory,
                &mut entry,
                transport,
                (&reservation, &manifest, &plan),
                false,
            )?;
            if entry.state != CaptureState::AwaitingIntegrity {
                // A replacement observed during submission has no confirmed parts yet.
                return step_result(entry, uploaded);
            }
            self.reconcile_status(
                &directory,
                &mut entry,
                transport,
                &reservation,
                &manifest,
                &plan,
            )?;
        }
        step_result(entry, uploaded)
    }

    /// Replay a saved finalization after a status probe. Call only under current
    /// authority and bounded backoff. A conflict can renew the same lease even
    /// before the fixed deadline. The transport must count each replay it sends,
    /// including a second request after same-attempt renewal. If renewal changes
    /// the attempt, save it and reconcile status before submitting again.
    /// A `202` keeps all chunks.
    pub fn replay_finalization(
        &mut self,
        identity: &CaptureIdentity,
        reason: FinalizationReplay,
        transport: &mut impl Transport,
    ) -> Result<ResumeStep> {
        identity.validate()?;
        let (directory, mut entry) = self.open_entry(&identity.capture_id)?;
        if entry.identity != *identity {
            return Err(Error::IdentityMismatch);
        }
        self.recheck_damaged_entry(&directory, &mut entry)?;
        if entry.state != CaptureState::AwaitingIntegrity {
            return Err(Error::InterruptedCapture);
        }
        let manifest = entry.manifest.clone().ok_or(Error::CorruptSpool)?;
        let plan = entry.upload_plan.clone().ok_or(Error::CorruptSpool)?;
        let reservation = entry.reservation_id.clone().ok_or(Error::CorruptSpool)?;
        self.submit_finalization(
            &directory,
            &mut entry,
            transport,
            (&reservation, &manifest, &plan),
            reason == FinalizationReplay::AfterConflict,
        )?;
        step_result(entry, None)
    }

    fn submit_finalization(
        &self,
        directory: &Directory,
        entry: &mut QueueEntry,
        transport: &mut impl Transport,
        binding: (&str, &CaptureManifest, &UploadPlan),
        after_conflict: bool,
    ) -> Result<()> {
        let (reservation, manifest, plan) = binding;
        let result = self.transfer_call(directory, entry, transport, |transport| {
            transport.complete_with_spool_check(
                reservation,
                manifest,
                plan,
                after_conflict,
                &|| self.check_lock(),
            )
        });
        if matches!(result, Err(Error::Transport(TransportError::Conflict)))
            && (!after_conflict || entry.upload_attempt.is_some())
        {
            let previous_attempt = entry.upload_attempt.clone();
            self.renew_attempt(directory, entry, transport, binding)?;
            if entry.upload_attempt != previous_attempt {
                // Only status for the renewed attempt can confirm its parts.
                return Ok(());
            }
            self.transfer_call(directory, entry, transport, |transport| {
                transport.complete_with_spool_check(reservation, manifest, plan, true, &|| {
                    self.check_lock()
                })
            })?;
        } else {
            result?;
        }
        if entry.state == CaptureState::AwaitingIntegrity && !entry.completion_submitted {
            // An acknowledgment can omit attempt metadata. Keep the saved
            // attempt; only matching status can confirm its receipts.
            self.check_lock()?;
            entry.completion_submitted = true;
            self.save(directory, entry)?;
        }
        Ok(())
    }

    fn renew_attempt(
        &self,
        directory: &Directory,
        entry: &mut QueueEntry,
        transport: &mut impl Transport,
        (reservation, manifest, plan): (&str, &CaptureManifest, &UploadPlan),
    ) -> Result<()> {
        transport.set_recovery_context(
            entry.upload_attempt.as_ref(),
            entry.state == CaptureState::AwaitingIntegrity,
        );
        self.check_lock()?;
        let result =
            transport.renew_transfer_with_spool_check(reservation, manifest, Some(plan), &|| {
                self.check_lock()
            });
        let attempt = transport.take_upload_attempt();
        self.check_lock()?;
        let first_attempt = entry.upload_attempt.is_none() && attempt.is_some();
        if Self::update_attempt(entry, attempt)? {
            if first_attempt {
                // A refused legacy finalization needs a new submission after status.
                entry.completion_submitted = false;
            }
            self.save(directory, entry)?;
        }
        result?;
        if entry.attempt_retired {
            // Cloud can still consider the old attempt live when the local clock is ahead.
            return Err(Error::Transport(TransportError::Offline));
        }
        Ok(())
    }

    /// Commit only receipts that bind to this exact manifest, plan and attempt.
    fn reconcile_status(
        &self,
        directory: &Directory,
        entry: &mut QueueEntry,
        transport: &mut impl Transport,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> Result<BTreeSet<ChunkKey>> {
        transport.set_recovery_context(
            entry.upload_attempt.as_ref(),
            entry.state == CaptureState::AwaitingIntegrity,
        );
        self.check_lock()?;
        let result = transport.status_with_spool_check(
            reservation,
            manifest,
            plan,
            &|| self.check_lock(),
            &mut |attempt| {
                self.check_lock()?;
                if Self::update_attempt(entry, Some(attempt))? {
                    self.save(directory, entry)?;
                }
                Ok(())
            },
        );
        let attempt = transport.take_upload_attempt();
        self.check_lock()?;
        let status = result?;
        if entry.upload_attempt.is_some() && entry.upload_attempt != attempt {
            return Err(Error::InvalidServerStatus);
        }
        let confirmed = validate_status(&status, manifest, plan)?;
        validate_status_progress(entry.server_status.as_ref(), &status)?;
        let attempt_changed = Self::update_attempt(entry, attempt)?;
        if entry.attempt_retired && !status.integrity_accepted {
            // The deadline can pass during the status request. Keep the saved
            // finalization intent, but use no provisional receipts from this attempt.
            if attempt_changed {
                self.save(directory, entry)?;
            }
            return Ok(BTreeSet::new());
        }
        let state = if status.integrity_accepted {
            CaptureState::Accepted
        } else if entry.state == CaptureState::AwaitingIntegrity
            && plan.chunks.iter().any(|chunk| {
                chunk.disposition == ChunkDisposition::Upload && !confirmed.contains(&chunk.key)
            })
        {
            // Expired storage can lose provisional parts. Refill them from the
            // same saved bytes, then resubmit the exact finalization request.
            entry.completion_submitted = false;
            CaptureState::Queued
        } else {
            entry.state
        };
        if attempt_changed || entry.state != state || entry.server_status.as_ref() != Some(&status)
        {
            entry.state = state;
            entry.server_status = Some(status);
            self.save(directory, entry)?;
        }
        Ok(confirmed)
    }

    /// Save the attempt from a validated transfer response. An error can follow
    /// a successful renewal whose attempt still needs to be saved.
    fn transfer_call<T: Transport, R>(
        &self,
        directory: &Directory,
        entry: &mut QueueEntry,
        transport: &mut T,
        call: impl FnOnce(&mut T) -> Result<R>,
    ) -> Result<R> {
        transport.set_recovery_context(
            entry.upload_attempt.as_ref(),
            entry.state == CaptureState::AwaitingIntegrity,
        );
        self.check_lock()?;
        let result = call(transport);
        let attempt = transport.take_upload_attempt();
        self.check_lock()?;
        if matches!(result, Ok(_) | Err(Error::Transport(_)))
            && Self::update_attempt(entry, attempt)?
        {
            self.save(directory, entry)?;
        }
        result
    }

    /// Reserve only while this executor owns the spool. Save the reply only if
    /// the same preparation is still empty and its record has not changed.
    fn reserve_preparation(
        &self,
        entry: &mut QueueEntry,
        maximum_expanded: u64,
        transport: &mut impl Transport,
    ) -> Result<Directory> {
        transport.set_recovery_context(entry.upload_attempt.as_ref(), false);
        self.check_lock()?;
        let reservation = match &entry.reservation_request {
            Some(request) => {
                transport.reserve_saved_with_spool_check(request, &|| self.check_lock())?
            }
            None => transport.reserve(&entry.identity, maximum_expanded)?,
        };
        let attempt = transport.take_upload_attempt();
        self.check_lock()?;
        let (directory, saved) = self.open_entry(&entry.identity.capture_id)?;
        if saved != *entry || !Self::preparation_is_empty(entry, &directory)? {
            return Err(Error::InterruptedCapture);
        }
        if !safe_id(&reservation)
            || entry
                .reservation_id
                .as_ref()
                .is_some_and(|saved| *saved != reservation)
        {
            return Err(Error::InvalidServerStatus);
        }
        entry.reservation_id = Some(reservation);
        Self::update_attempt(entry, attempt)?;
        self.save(&directory, entry)?;
        Ok(directory)
    }

    /// Keep a fixed deadline per ID. The first ID invalidates unbound receipts,
    /// but does not prove that Cloud replaced a pending finalization.
    fn update_attempt(entry: &mut QueueEntry, attempt: Option<UploadAttempt>) -> Result<bool> {
        let mut changed = false;
        if let Some(attempt) = attempt {
            let attempt = UploadAttempt::new(&attempt.id, attempt.expires_at)?;
            if entry.upload_attempt.as_ref() != Some(&attempt) {
                if entry
                    .upload_attempt
                    .as_ref()
                    .is_some_and(|saved| !attempt.is_newer_than(saved))
                {
                    return Err(Error::InvalidServerStatus);
                }
                if !entry
                    .server_status
                    .as_ref()
                    .is_some_and(|status| status.integrity_accepted)
                {
                    entry.server_status = None;
                    if entry.upload_attempt.is_some() {
                        entry.completion_submitted = false;
                        if entry.state == CaptureState::AwaitingIntegrity {
                            entry.state = CaptureState::Queued;
                        }
                    }
                }
                entry.upload_attempt = Some(attempt);
                entry.attempt_retired = false;
                changed = true;
            }
        }
        Ok(Self::retire_if_due(entry, SystemTime::now()) || changed)
    }

    fn remember_deadline(&self, entry: &QueueEntry) -> Result<()> {
        if let Some(deadline) = active_deadline(entry) {
            let mut next = lock_state(&self.next_attempt_deadline)?;
            if next.is_none_or(|at| deadline < at) {
                *next = Some(deadline);
            }
        }
        Ok(())
    }

    fn retire_if_due(entry: &mut QueueEntry, now: SystemTime) -> bool {
        let stale_receipts = entry.attempt_retired
            && entry
                .server_status
                .as_ref()
                .is_some_and(|status| !status.integrity_accepted);
        if stale_receipts || active_deadline(entry).is_some_and(|at| at <= now) {
            entry.attempt_retired = true;
            entry.server_status = None;
            return true;
        }
        false
    }

    /// Check that the same preparation still has only its queue record.
    ///
    /// The host uses this check before saving recovery intent or cancelling a
    /// reservation. The check reads no source or saved bodies. A temporary
    /// record, staged chunk, or any saved upload state prevents recovery.
    pub fn is_empty_preparation(&self, entry: &QueueEntry) -> Result<bool> {
        if !matches!(
            entry.state,
            CaptureState::Preparing | CaptureState::Cancelled
        ) {
            return Ok(false);
        }
        entry.identity.validate()?;
        let name = &entry.identity.capture_id;
        self.check_available_id(name)?;
        let directory = self.root.open_dir(name)?;
        Ok(self.read_directory_entry(&directory, name)? == *entry
            && Self::preparation_is_empty(entry, &directory)?)
    }

    /// Release an exact empty preparation after the host saves recovery intent.
    ///
    /// For a reserved entry the host must also save confirmation of remote
    /// cancellation first. Recheck the record and directory before the atomic
    /// rename that starts local deletion. Preserve accepted and staged bytes.
    pub fn cancel_empty_preparation(&mut self, entry: &QueueEntry) -> Result<()> {
        if entry.can_replay_reservation() || !self.is_empty_preparation(entry)? {
            return Err(Error::InterruptedCapture);
        }
        self.release_entry(&entry.identity.capture_id)
    }

    fn preparation_is_empty(entry: &QueueEntry, directory: &Directory) -> Result<bool> {
        Ok(entry.manifest.is_none()
            && entry.upload_plan.is_none()
            && entry.server_status.is_none()
            && !entry.completion_submitted
            && directory.names(MAX_DIRECTORY_FILES)? == ["record.json"])
    }

    /// Cancel an explicit capture or discard one after the host records its exclusion.
    /// Do not call for logout or executor stop.
    ///
    /// This saves cancellation before removing local bytes and the queue entry.
    /// It does not cancel remote uploads or delete remote content. The host must
    /// keep terminal request state and never reuse the capture ID.
    /// Accepted entries return [`Error::AlreadyAccepted`] and retain their receipt.
    pub fn cancel(&mut self, identity: &CaptureIdentity) -> Result<()> {
        identity.validate()?;
        self.check_lock()?;
        let name = &identity.capture_id;
        self.check_available_id(name)?;
        let directory = self.root.open_dir(name)?;
        let mut entry = self.read_directory_entry(&directory, name)?;
        if entry.identity != *identity {
            return Err(Error::IdentityMismatch);
        }
        if entry.state == CaptureState::Accepted
            || entry
                .server_status
                .as_ref()
                .is_some_and(|status| status.integrity_accepted)
        {
            return Err(Error::AlreadyAccepted);
        }
        self.check_entry_layout(&directory, &entry)?;
        entry.state = CaptureState::Cancelled;
        self.save(&directory, &entry)?;
        self.release_entry(name)
    }

    /// Call only after the host commits the accepted fingerprint, transfer
    /// progress, and terminal request state. This releases the receipt and
    /// all remaining retry chunks, even when an old build released some early.
    ///
    /// The identity must match exactly. Pending entries return
    /// [`Error::NotAccepted`]. An I/O failure may leave deletion in progress;
    /// reopen the spool to finish it and consult the host's saved terminal state.
    pub fn acknowledge_accepted(&mut self, identity: &CaptureIdentity) -> Result<()> {
        identity.validate()?;
        let entry = self.read_entry(&identity.capture_id)?;
        if entry.identity != *identity {
            return Err(Error::IdentityMismatch);
        }
        if entry.state != CaptureState::Accepted {
            return Err(Error::NotAccepted);
        }
        self.release_entry(&identity.capture_id)
    }

    fn create_entry(&self, name: &str, entry: &QueueEntry) -> Result<Directory> {
        self.check_available_id(name)?;
        let pending_name = format!(".new-{}", entry.identity.capture_id);
        let pending = self.root.create_dir(&pending_name)?;
        self.save(&pending, entry)?;
        self.root.rename(&pending_name, name)?;
        Ok(pending)
    }

    fn save(&self, directory: &Directory, entry: &QueueEntry) -> Result<()> {
        let record = encode_bounded(entry, RECORD_BYTES)?;
        self.check_lock()?;
        directory.save_record(&record)?;
        self.remember_deadline(entry)
    }

    fn read_entry(&self, name: &str) -> Result<QueueEntry> {
        self.read_directory_entry(&self.root.open_dir(name)?, name)
    }

    fn read_directory_entry(&self, directory: &Directory, name: &str) -> Result<QueueEntry> {
        let bytes = directory.read_bounded("record.json", RECORD_BYTES)?;
        match serde_json::from_slice(&bytes) {
            Ok(entry) => Self::validate_entry(name, entry),
            Err(_) => {
                // Inspect the version only to identify incompatible formats.
                // Never replay from a JSON object that collapsed duplicate fields.
                let record: serde_json::Value = serde_json::from_slice(&bytes)?;
                if let Some(manifest) = record.get("manifest").filter(|value| !value.is_null())
                    && manifest.get("version").and_then(serde_json::Value::as_u64)
                        != Some(u64::from(CAPTURE_VERSION))
                {
                    return Err(Error::UnsupportedFormat);
                }
                Err(Error::CorruptSpool)
            }
        }
    }

    fn validate_entry(name: &str, entry: QueueEntry) -> Result<QueueEntry> {
        entry.identity.validate().map_err(|_| Error::CorruptSpool)?;
        if name != entry.identity.capture_id {
            return Err(Error::CorruptSpool);
        }
        if let Some(reservation) = &entry.reservation_id
            && !safe_id(reservation)
        {
            return Err(Error::CorruptSpool);
        }
        if entry
            .reservation_request
            .as_ref()
            .is_some_and(|request| !request.valid_for(&entry.identity))
            || (entry.attempt_retired && entry.upload_attempt.is_none())
        {
            return Err(Error::CorruptSpool);
        }
        if let Some(attempt) = &entry.upload_attempt
            && (entry.reservation_id.is_none()
                || UploadAttempt::new(&attempt.id, attempt.expires_at)
                    .as_ref()
                    .ok()
                    != Some(attempt))
        {
            return Err(Error::CorruptSpool);
        }
        if let Some(manifest) = &entry.manifest {
            // Current admission limits apply to new captures. A service limit
            // change cannot invalidate a previously frozen manifest or receipt.
            validate_manifest(
                manifest,
                &Limits {
                    source_bytes: crate::contract::MAX_EXPANDED_BYTES,
                    ..Limits::default()
                },
            )?;
            if manifest.identity != entry.identity {
                return Err(Error::CorruptSpool);
            }
        }
        if matches!(
            entry.state,
            CaptureState::Queued | CaptureState::AwaitingIntegrity
        ) && (entry.manifest.is_none() || entry.reservation_id.is_none())
        {
            return Err(Error::CorruptSpool);
        }
        if entry.manifest.is_none()
            && (entry.upload_plan.is_some()
                || entry.server_status.is_some()
                || entry.completion_submitted)
        {
            return Err(Error::CorruptSpool);
        }
        if entry.completion_submitted
            && !matches!(
                entry.state,
                CaptureState::AwaitingIntegrity | CaptureState::Accepted | CaptureState::Cancelled
            )
        {
            return Err(Error::CorruptSpool);
        }
        let progress = entry.progress().map_err(|_| Error::CorruptSpool)?;
        if entry.state == CaptureState::Accepted
            && (entry.manifest.is_none()
                || entry.reservation_id.is_none()
                || entry.upload_plan.is_none()
                || !entry
                    .server_status
                    .as_ref()
                    .is_some_and(|status| status.integrity_accepted))
        {
            return Err(Error::CorruptSpool);
        }
        if entry.state == CaptureState::AwaitingIntegrity {
            let valid_status = match &entry.server_status {
                Some(_) => progress.confirmed_upload_bytes == progress.required_transfer_bytes,
                // Expiry and the first attempt ID clear receipts but keep the finalization intent.
                None => entry.upload_attempt.is_some(),
            };
            if !progress.negotiated || !valid_status {
                return Err(Error::CorruptSpool);
            }
        }
        Ok(entry)
    }

    fn release_entry(&self, name: &str) -> Result<()> {
        self.check_lock()?;
        self.check_available_id(name)?;
        let directory = self.root.open_dir(name)?;
        let entry = self.read_directory_entry(&directory, name)?;
        self.check_entry_layout(&directory, &entry)?;
        let deleting = format!(".delete-{name}");
        self.root.rename(name, &deleting)?;
        self.remove_entry(&deleting)
    }

    fn deletable_files(directory: &Directory) -> Result<Vec<String>> {
        let mut files = Vec::new();
        for file_name in directory.names(MAX_DIRECTORY_FILES)? {
            if file_name != "record.json"
                && file_name != "record.next"
                && !(file_name.starts_with("chunk-") && file_name.ends_with(".gz"))
            {
                return Err(Error::CorruptSpool);
            }
            directory.file(&file_name, false)?;
            files.push(file_name);
        }
        Ok(files)
    }

    fn remove_entry(&self, name: &str) -> Result<()> {
        let directory = self.root.open_dir(name)?;
        let mut files = Self::deletable_files(&directory)?;
        // Retain the terminal record until every byte file is removed.
        files.sort_by_key(|name| name == "record.json");
        for file in files {
            directory.remove(&file, false)?;
        }
        self.remove_empty_directory(name, &directory)
    }

    fn remove_empty_directory(&self, name: &str, directory: &Directory) -> Result<()> {
        directory.sync()?;
        self.root.remove(name, true)?;
        self.root.sync()?;
        Ok(())
    }

    fn checked_part(&self, directory: &Directory, key: &ChunkKey, chunk: &Chunk) -> Result<File> {
        let mut buffer = [0; 64 * 1024];
        let mut file = match directory.file(&chunk_name(key), false) {
            Err(Error::Io(std::io::ErrorKind::NotFound)) => return Err(Error::CorruptSpool),
            result => result?,
        };
        if file.metadata()?.len() != chunk.compressed_bytes {
            return Err(Error::CorruptSpool);
        }
        let mut hash = Sha256::new();
        let mut remaining = chunk.compressed_bytes;
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            let read = file.read(&mut buffer[..count])?;
            if read == 0 {
                return Err(Error::CorruptSpool);
            }
            hash.update(&buffer[..read]);
            remaining -= read as u64;
        }
        if hex(&hash.finalize()) != chunk.compressed_sha256 {
            return Err(Error::CorruptSpool);
        }
        file.rewind()?;
        Ok(file)
    }
}

fn active_deadline(entry: &QueueEntry) -> Option<SystemTime> {
    if entry.attempt_retired
        || matches!(
            entry.state,
            CaptureState::Accepted | CaptureState::Cancelled
        )
        || entry
            .server_status
            .as_ref()
            .is_some_and(|status| status.integrity_accepted)
    {
        return None;
    }
    entry
        .upload_attempt
        .as_ref()
        .map(|attempt| attempt.expires_at)
}

fn pin_claude(
    source: &ClaudeSource,
    limits: &Limits,
) -> Result<(Vec<File>, Vec<FileGeneration>, u64)> {
    let mut files = vec![source.directory.source_file(&source.filename)?];
    if let Some(companion) = &source.companion {
        files.push(source.directory.source_file(companion)?);
    }
    let mut native_bytes = 0u64;
    let mut pinned = Vec::new();
    for (index, file) in files.iter().enumerate() {
        let metadata = FileGeneration::read(file)?;
        let maximum = if index > 0 {
            METADATA_BYTES
        } else {
            limits.source_bytes
        };
        if metadata.len() > maximum {
            return Err(Error::Limit);
        }
        native_bytes = native_bytes
            .checked_add(metadata.len())
            .ok_or(Error::Limit)?;
        pinned.push(metadata);
    }
    Ok((files, pinned, native_bytes))
}

/// Stream digests for one pinned observation. Keep these only for its lookup
/// batch. Each destination must authorize its own metadata before comparison.
pub struct LookupMeasurement {
    version: String,
    streams: Vec<CapturedStream>,
    metadata: CaptureMetadata,
    claude_proof: Option<RelationshipProof>,
}

impl LookupMeasurement {
    /// Bind a receipt comparison to the same proof as a new export.
    pub fn relationship_proof(&self) -> Result<RelationshipProof> {
        self.claude_proof
            .clone()
            .map_or_else(|| self.metadata.relationship_proof(), Ok)
    }

    /// Check this snapshot's edge before restoring an older receipt by content.
    pub fn relationship(&self) -> &Relationship {
        &self.metadata.relationship
    }

    /// The measured version can also select a delivery when lookup misses.
    pub fn version(&self) -> &str {
        &self.version
    }

    /// Bind the same measured streams to this destination's authorized sections.
    pub fn fingerprint(&self, sections: MetadataSections) -> Result<String> {
        if sections.contains_key(crate::contract::CLAUDE_LAUNCH_SECTION) {
            return Err(Error::InvalidMetadata);
        }
        let mut metadata = self.metadata.clone();
        for (name, section) in sections {
            if metadata.sections.insert(name, section).is_some() {
                return Err(Error::InvalidMetadata);
            }
        }
        crate::validate_sections(&metadata.sections)?;
        validate_section_bindings(&metadata.sections, &self.streams)?;
        CaptureManifest::fingerprint(
            CAPTURE_VERSION,
            &metadata.stable_fingerprint()?,
            &self.streams,
        )
    }
}

impl Candidate {
    /// Rebuild an admitted source fingerprint for a receipt comparison. The
    /// caller must verify full content access and supply the original source
    /// version and any retained sections. No chunks or metadata are saved.
    pub fn source_fingerprint(
        &self,
        limits: &Limits,
        version: &str,
        sections: MetadataSections,
    ) -> Result<String> {
        if self.project_selection.is_none() {
            return Err(Error::InvalidSource);
        }
        self.measure_lookup(limits, Some(version))?
            .fingerprint(sections)
    }

    /// Measure the source once for all lookup destinations. Supply the
    /// pinned generation for files. Only SQLite can omit the version. For Pi
    /// without folder admission, first verify the repository route and pin.
    pub fn measure_lookup(
        &self,
        limits: &Limits,
        version: Option<&str>,
    ) -> Result<LookupMeasurement> {
        self.measure_streams(limits, version, None)
    }

    /// Measure a lookup retry against the activity from discovery. SQLite
    /// checks both values in the export snapshot. Files require the generation
    /// pinned at discovery. A changed source requires a new observation.
    pub fn measure_lookup_activity(
        &self,
        limits: &Limits,
        version: Option<&str>,
        fingerprint: &str,
        latest_unix_millis: i64,
    ) -> Result<LookupMeasurement> {
        let expected = activity::ActivityEvidence::Verified {
            fingerprint: fingerprint.to_owned(),
            latest_unix_millis,
        };
        self.measure_streams(limits, version, Some(&expected))
    }

    fn measure_streams(
        &self,
        limits: &Limits,
        version: Option<&str>,
        expected: Option<&activity::ActivityEvidence>,
    ) -> Result<LookupMeasurement> {
        let sections = MetadataSections::default();
        limits.validate()?;
        let selection = self.project_selection.as_ref();
        if let Some(selection) = selection {
            selection.verify_directories()?;
        } else if self.source_kind() != CaptureSourceKind::PiJsonl {
            return Err(Error::InvalidSource);
        }
        let sqlite = matches!(
            self.source_kind(),
            CaptureSourceKind::OpenCodeSqliteV2 | CaptureSourceKind::CursorIdeComposer
        );
        if !sqlite && version.is_none() {
            return Err(Error::InvalidSource);
        }
        let mut claude_proof = None;
        let (streams, mut metadata) = match &self.source {
            CandidateSource::Claude(source) => {
                let (files, pinned, bytes) = pin_claude(source, limits)?;
                if bytes >= limits.capture_bytes {
                    return Err(Error::Limit);
                }
                verify_file_generation(version, &pinned)?;
                let (streams, metadata, proof) =
                    capture_claude(None, self, source, files, pinned, sections)?;
                claude_proof = Some(proof);
                (streams, metadata)
            }
            CandidateSource::Codex(source, _) | CandidateSource::Pi(source) => {
                let (file, pinned) = source.pin(limits)?;
                verify_file_generation(version, std::slice::from_ref(&pinned))?;
                capture_header_file(None, self, file, pinned, sections, limits.capture_bytes)?
            }
            #[cfg(any(unix, windows))]
            CandidateSource::OpenCode(source) => capture_opencode(
                ExportTarget::Lookup(expected),
                limits,
                self,
                source,
                limits.source_bytes,
                sections,
            )?,
            #[cfg(any(unix, windows))]
            CandidateSource::Cursor(source) => {
                let pin = source.pin(limits)?;
                if let Some(pin) = &pin {
                    verify_file_generation(version, std::slice::from_ref(pin.generation()))?;
                }
                capture_cursor(
                    ExportTarget::Lookup(expected),
                    limits,
                    source,
                    selection.ok_or(Error::InvalidSource)?,
                    pin,
                    limits.source_bytes,
                    sections,
                )?
            }
        };
        scope_file_parent(self, &mut metadata);
        if sqlite && version.is_some_and(|expected| streams[0].expanded_sha256 != expected) {
            return Err(Error::SourceChanged);
        }
        Ok(LookupMeasurement {
            version: version.unwrap_or(&streams[0].expanded_sha256).to_owned(),
            streams,
            metadata,
            claude_proof,
        })
    }
}

/// Pi and Cursor readers return native parent keys. Bind them to the same
/// store before either receipt comparison or upload computes the fingerprint.
pub(crate) fn scope_file_parent(candidate: &Candidate, metadata: &mut CaptureMetadata) {
    if matches!(
        candidate.source_kind(),
        CaptureSourceKind::PiJsonl | CaptureSourceKind::CursorCliAgentJsonl
    ) && let Relationship::Child {
        parent_source_id, ..
    } = &mut metadata.relationship
    {
        *parent_source_id = candidate.scoped_key(parent_source_id);
    }
}

/// Only a reserved capture supplies a spool directory. Receipt comparisons
/// need the same metadata and stream digests but no compressed chunks.
fn capture_claude(
    directory: Option<&Directory>,
    candidate: &Candidate,
    source: &ClaudeSource,
    mut files: Vec<File>,
    pinned: Vec<FileGeneration>,
    sections: MetadataSections,
) -> Result<(Vec<CapturedStream>, CaptureMetadata, RelationshipProof)> {
    #[cfg(windows)]
    let _read_pins = files
        .iter()
        .map(crate::windows::pin_source_read)
        .collect::<Result<Vec<_>>>()?;
    let mut streams = Vec::new();
    let mut scanner =
        NativeMetadata::new(&source.native_session_id, source.native_agent_id.as_deref());
    let mut project_scanner = candidate.project_selection.as_ref().map(|_| {
        crate::project::ClaudeProjectScan::new(
            &source.native_session_id,
            source.native_agent_id.as_deref(),
        )
    });
    let mut companion_bytes = Vec::new();
    let mut buffer = [0u8; 64 * 1024];
    let stream_count = files.len() + 1;
    for (index, file) in files.iter_mut().enumerate() {
        if !pinned[index].matches(file)? {
            return Err(Error::SourceChanged);
        }
        let (id, role, schema) = stream_spec(CaptureSourceKind::ClaudeJsonl, index, stream_count);
        let size = pinned[index].len();
        let mut stream = ChunkStream::for_export(directory, id, size);
        let mut remaining = size;
        while remaining > 0 {
            let count = remaining.min(buffer.len() as u64) as usize;
            let read = file.read(&mut buffer[..count])?;
            if read == 0 {
                return Err(Error::SourceChanged);
            }
            let bytes = &buffer[..read];
            stream.write(bytes)?;
            if index == 0 {
                scanner.feed(bytes);
                if let Some(scan) = &mut project_scanner {
                    scan.feed(bytes)?;
                }
            } else {
                companion_bytes.extend_from_slice(bytes);
            }
            remaining -= read as u64;
        }
        if !pinned[index].matches(file)? {
            return Err(Error::SourceChanged);
        }
        streams.push(stream.finish(role, schema)?);
    }
    scanner.finish();
    if let (Some(scan), Some(selection)) = (project_scanner, &candidate.project_selection) {
        scan.validate_complete(selection)?;
    }
    if scanner.owned_records == 0 && scanner.has_inherited_records {
        return Err(Error::InvalidSource);
    }
    let (metadata, proof) =
        claude_metadata(candidate, source, scanner, &companion_bytes, sections)?;
    source.verify_companion()?;
    // Launch lookup can outlast a replacement of the transcript or companion.
    for (index, name) in std::iter::once(&source.filename)
        .chain(&source.companion)
        .enumerate()
    {
        if !pinned[index].matches(&files[index])?
            || !pinned[index].matches(&source.directory.source_file(name)?)?
        {
            return Err(Error::SourceChanged);
        }
    }
    Ok((streams, metadata, proof))
}

/// Recheck the first owned header before measuring or saving the pinned file.
fn capture_header_file(
    directory: Option<&Directory>,
    candidate: &Candidate,
    mut file: File,
    pinned: FileGeneration,
    sections: MetadataSections,
    maximum_expanded: u64,
) -> Result<(Vec<CapturedStream>, CaptureMetadata)> {
    #[cfg(windows)]
    let _read_pin = crate::windows::pin_source_read(&file)?;
    if !pinned.matches(&file)? {
        return Err(Error::SourceChanged);
    }
    let id = candidate.native_session_id();
    let (project, metadata) = match &candidate.source {
        CandidateSource::Codex(source, policy) => {
            let header = crate::codex::read_header(
                &mut file,
                id,
                policy.map(|policy| (source.path.as_path(), policy)),
            )?;
            (
                header.project_evidence(),
                header.metadata(candidate, sections),
            )
        }
        CandidateSource::Pi(source) => (
            crate::pi::project_evidence(&mut file, id)?,
            crate::pi::metadata(source, &pinned, sections)?,
        ),
        _ => return Err(Error::InvalidSource),
    };
    if let Some(selection) = &candidate.project_selection
        && !selection.matches(&project)?
    {
        return Err(Error::SourceChanged);
    }
    // Header-based formats know their metadata before copying the transcript.
    let size = pinned.len();
    if size + METADATA_BYTES > maximum_expanded
        && size + encode_bounded(&metadata, METADATA_BYTES)?.len() as u64 > maximum_expanded
    {
        return Err(Error::Limit);
    }
    file.rewind()?;
    let (id, role, schema) = stream_spec(candidate.source_kind(), 0, 2);
    let mut stream = ChunkStream::for_export(directory, id, size);
    let mut remaining = size;
    let mut buffer = [0u8; 64 * 1024];
    while remaining > 0 {
        let count = remaining.min(buffer.len() as u64) as usize;
        let read = file.read(&mut buffer[..count])?;
        if read == 0 {
            return Err(Error::SourceChanged);
        }
        stream.write(&buffer[..read])?;
        remaining -= read as u64;
    }
    if !pinned.matches(&file)? {
        return Err(Error::SourceChanged);
    }
    if let Some(selection) = &candidate.project_selection {
        selection.verify_directories()?;
    }
    Ok((vec![stream.finish(role, schema)?], metadata))
}

#[cfg(any(unix, windows))]
enum ExportTarget<'a> {
    Save(&'a Spool, &'a Directory),
    Lookup(Option<&'a activity::ActivityEvidence>),
}

#[cfg(any(unix, windows))]
impl ExportTarget<'_> {
    fn directory(&self) -> Option<&Directory> {
        match self {
            Self::Save(_, directory) => Some(directory),
            Self::Lookup(_) => None,
        }
    }

    fn expected_activity(&self) -> Option<&activity::ActivityEvidence> {
        match self {
            Self::Save(..) => None,
            Self::Lookup(expected) => *expected,
        }
    }
}

#[cfg(any(unix, windows))]
/// Freeze one SQLite snapshot within the source and compressed-spool budgets.
fn capture_opencode(
    target: ExportTarget<'_>,
    limits: &Limits,
    candidate: &Candidate,
    source: &crate::opencode::OpenCodeSource,
    maximum_bytes: u64,
    sections: MetadataSections,
) -> Result<(Vec<CapturedStream>, CaptureMetadata)> {
    let (id, role, schema) = stream_spec(CaptureSourceKind::OpenCodeSqliteV2, 0, 2);
    let mut stream = ChunkStream::for_export(target.directory(), id, maximum_bytes);
    let emit = |bytes: &[u8]| stream.write(bytes);
    let exported = match &candidate.project_selection {
        Some(selection) => crate::opencode::export_in_project(
            source,
            limits,
            selection,
            target.expected_activity(),
            emit,
        ),
        None => crate::opencode::export(source, limits, emit),
    };
    if matches!(exported, Err(Error::Limit)) {
        if let ExportTarget::Save(spool, _) = &target {
            stream.discard(|| spool.check_lock())?;
        }
        return Err(Error::Limit);
    }
    let exported = exported?;
    if let Some(selection) = &candidate.project_selection {
        selection.verify_directories()?;
    }
    let stream = stream.finish(role, schema)?;
    let relationship = opencode_relationship(candidate, source, exported)?;
    let metadata = CaptureMetadata {
        version: CAPTURE_VERSION,
        agent: "opencode".into(),
        source_format: "OpenCodeSqliteV2".into(),
        native_session_id: source.native_session_id().into(),
        native_agent_id: None,
        source_agent_version: None,
        version_observations: Vec::new(),
        version_scan_complete: false,
        owned_version_complete: false,
        relationship,
        history_completeness: "unknown".into(),
        sections,
    };
    Ok((vec![stream], metadata))
}

/// Use the same scoped edge for activity lookup and the captured snapshot.
#[cfg(any(unix, windows))]
pub(crate) fn opencode_relationship(
    candidate: &Candidate,
    source: &crate::opencode::OpenCodeSource,
    exported: crate::opencode::OpenCodeExport,
) -> Result<Relationship> {
    Ok(if let Some(parent) = exported.fork_session_id {
        if parent == source.native_session_id() {
            Relationship::Unknown
        } else {
            Relationship::Fork {
                parent_source_id: candidate.scoped_key(&source.key_for_session(&parent)?),
                proof: "opencode-session-v2-fork".into(),
            }
        }
    } else if let Some(parent) = exported.parent_session_id {
        if parent == source.native_session_id() {
            Relationship::Unknown
        } else {
            Relationship::Child {
                parent_source_id: candidate.scoped_key(&source.key_for_session(&parent)?),
                proof: "opencode-session-v2-parent".into(),
            }
        }
    } else {
        Relationship::Unknown
    })
}

#[cfg(any(unix, windows))]
/// Measure the selected Cursor stream or save it after reservation.
fn capture_cursor(
    target: ExportTarget<'_>,
    limits: &Limits,
    source: &crate::cursor::CursorSource,
    selection: &ProjectSelection,
    pin: Option<crate::cursor::CursorPin>,
    maximum_bytes: u64,
    sections: MetadataSections,
) -> Result<(Vec<CapturedStream>, CaptureMetadata)> {
    let (id, role, schema) = stream_spec(source.kind(), 0, 2);
    let mut stream = ChunkStream::for_export(target.directory(), id, maximum_bytes);
    let sqlite = pin.is_none();
    let exported = source.export(
        limits,
        selection,
        pin,
        target.expected_activity(),
        |bytes| stream.write(bytes),
    );
    if sqlite && matches!(exported, Err(Error::Limit)) {
        if let ExportTarget::Save(spool, _) = &target {
            stream.discard(|| spool.check_lock())?;
        }
        return Err(Error::Limit);
    }
    exported?;
    selection.verify_directories()?;
    Ok((
        vec![stream.finish(role, schema)?],
        source.metadata(sections),
    ))
}

#[path = "claude.rs"]
mod claude;

/// Attribute only owned runtime versions and directly proved native relationships.
pub(crate) fn claude_metadata(
    candidate: &Candidate,
    source: &ClaudeSource,
    scanner: NativeMetadata,
    companion: &[u8],
    mut sections: MetadataSections,
) -> Result<(CaptureMetadata, RelationshipProof)> {
    let mut relationship = source.relationship.clone();
    if scanner.fork_conflict {
        relationship = Relationship::Unknown;
    } else if source.native_agent_id.is_some() {
        relationship = claude::child_relationship(candidate, source, companion, &mut sections)?;
    } else if let Some(parent) = scanner.fork_parent {
        relationship = if parent == source.native_session_id {
            Relationship::Unknown
        } else {
            Relationship::Fork {
                parent_source_id: candidate.scoped_key(&parent),
                proof: "claude-forked-from-v1".into(),
            }
        };
    }
    let owned_version_complete =
        scanner.complete && scanner.owned_version_complete && scanner.owned_records > 0;
    let source_agent_version = if owned_version_complete && scanner.owned_versions.len() == 1 {
        scanner.owned_versions.iter().next().cloned()
    } else {
        None
    };
    let metadata = CaptureMetadata {
        version: CAPTURE_VERSION,
        agent: "claude-code".into(),
        source_format: "ClaudeJsonl".into(),
        native_session_id: source.native_session_id.clone(),
        native_agent_id: source.native_agent_id.clone(),
        source_agent_version,
        version_observations: scanner.observations.into_iter().collect(),
        version_scan_complete: scanner.complete,
        owned_version_complete,
        relationship,
        history_completeness: "unknown".into(),
        sections,
    };
    let proof = RelationshipProof::from_claude(&metadata, companion)?;
    Ok((metadata, proof))
}

fn step_result(entry: QueueEntry, uploaded_chunk: Option<ChunkKey>) -> Result<ResumeStep> {
    let progress = entry.progress()?;
    Ok(ResumeStep {
        entry,
        progress,
        uploaded_chunk,
    })
}
