//! Frozen capture descriptors, request bindings, progress, and closed failures.
//!
//! The host owns authorization and transport I/O. These values describe saved
//! work; changing a returned snapshot does not change queue state or consent.

use crate::MetadataSections;
use serde::{Deserialize, Serialize};
use std::fmt;
use std::io::Read;
use std::time::SystemTime;

/// Supported manifest and metadata version, not a native agent runtime version.
pub const CAPTURE_VERSION: u32 = 1;
/// Version of the public synthetic input and wire-reference package.
pub const FIXTURE_VERSION: &str = "claude-native-capture-fixtures-v1";
/// Fixed expanded size of every non-final chunk in each stream.
pub const CHUNK_BYTES: u64 = 8 * 1024 * 1024;
/// Independent expanded limit for companions and generated metadata.
pub const METADATA_BYTES: u64 = 64 * 1024;
/// Maximum serialized queue record size; admission reserves two record slots.
pub const RECORD_BYTES: u64 = 512 * 1024;
/// Maximum queue entries, including unacknowledged accepted receipts.
pub const MAX_QUEUE_ENTRIES: usize = 512;
/// Largest expanded capture supported by the version 1 protocol, including metadata.
pub const MAX_EXPANDED_BYTES: u64 = 1024 * 1024 * 1024;

/// Prefix for local file generation keys. These keys never enter the wire format.
pub const FILE_GENERATION_PREFIX: &str = "file-generation-v1:";

/// Hash metadata for one transcript and its optional companion, in that order.
/// The spool repeats this check on the descriptors it pins before reservation.
/// A key is a local version check, not upload permission or a content digest.
/// This works on Unix only. On Windows use [`file_generation_key_from_handles`].
pub fn file_generation_key(files: &[std::fs::Metadata]) -> Result<String> {
    #[cfg(unix)]
    {
        use crate::filesystem::FileGeneration;

        if files.is_empty() || files.len() > 2 {
            return Err(Error::InvalidSource);
        }
        let pins = files
            .iter()
            .map(FileGeneration::from_metadata)
            .collect::<Result<Vec<_>>>()?;
        FileGeneration::key(&pins)
    }
    #[cfg(not(unix))]
    {
        let _ = files;
        Err(Error::UnsupportedPlatform)
    }
}

/// Hash the current generation of one open transcript and its optional
/// companion, in that order. On Windows, only an open handle supplies the
/// full file identity. The caller must authorize and open each input first.
pub fn file_generation_key_from_handles(files: &[&std::fs::File]) -> Result<String> {
    use crate::filesystem::FileGeneration;

    if files.is_empty() || files.len() > 2 {
        return Err(Error::InvalidSource);
    }
    let pins = files
        .iter()
        .map(|file| FileGeneration::read(file))
        .collect::<Result<Vec<_>>>()?;
    FileGeneration::key(&pins)
}

fn deserialize_version<'de, D: serde::Deserializer<'de>>(
    deserializer: D,
) -> std::result::Result<u32, D::Error> {
    let version = u32::deserialize(deserializer)?;
    if version != CAPTURE_VERSION {
        return Err(serde::de::Error::custom("unsupported capture version"));
    }
    Ok(version)
}

/// Admission and execution bounds.
///
/// Discovery bounds apply to one root, not all roots selected by the host.
/// `source_bytes` and `capture_bytes` limit expanded input. `spool_bytes` bounds
/// compressed files plus two reserved record slots per entry. Lower byte limits
/// do not invalidate a frozen manifest. The host must also bound source roots,
/// selections, and workers. Invalid bounds return [`Error::Limit`].
#[derive(Clone, Debug)]
pub struct Limits {
    /// Maximum directory-tree or SQLite schema entries inspected per source.
    pub discovery_entries: usize,
    /// Maximum returned session candidates; overflow is an error, not truncation.
    pub discovery_sessions: usize,
    /// Expanded bytes per transcript or SQLite stream, including framing.
    pub source_bytes: u64,
    /// Maximum expanded bytes across native and generated metadata streams.
    pub capture_bytes: u64,
    /// Accounted disk bytes, including two reserved record slots per entry.
    pub spool_bytes: u64,
    /// Maximum entries, including accepted receipts awaiting acknowledgment.
    pub queue_entries: usize,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            discovery_entries: 4096,
            discovery_sessions: 512,
            source_bytes: 512 * 1024 * 1024,
            capture_bytes: MAX_EXPANDED_BYTES,
            spool_bytes: 2 * 1024 * 1024 * 1024,
            queue_entries: MAX_QUEUE_ENTRIES,
        }
    }
}

impl Limits {
    pub(crate) fn validate(&self) -> Result<()> {
        if self.discovery_entries == 0
            || self.discovery_entries > 16384
            || self.discovery_sessions == 0
            || self.discovery_sessions > MAX_QUEUE_ENTRIES
            || self.source_bytes == 0
            || self.source_bytes > MAX_EXPANDED_BYTES
            || self.capture_bytes == 0
            || self.capture_bytes > MAX_EXPANDED_BYTES
            || self.spool_bytes == 0
            || self.spool_bytes > 16 * 1024 * 1024 * 1024
            || self.queue_entries == 0
            || self.queue_entries > MAX_QUEUE_ENTRIES
        {
            return Err(Error::Limit);
        }
        Ok(())
    }
}

/// Frozen request bindings. These values cannot change during a saved retry.
///
/// The host generates a globally unique capture ID and never reuses a terminal
/// ID, even after local acknowledgment or cancellation removes its queue entry.
/// IDs other than `source_id` contain at most 128 ASCII letters, digits, hyphens,
/// or underscores. Obtain `source_id` from a scoped [`crate::Candidate`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureIdentity {
    /// Globally unique request ID that the host never reuses after termination.
    pub capture_id: String,
    /// Verified account binding, not a display name or credential.
    pub account_id: String,
    /// A fixed, verified service identifier. This is not a URL.
    pub destination_id: String,
    /// A device-local source key, independent of inferred repository identity.
    pub source_id: String,
}

impl CaptureIdentity {
    pub(crate) fn validate(&self) -> Result<()> {
        if !safe_id(&self.capture_id)
            || !safe_id(&self.account_id)
            || !safe_id(&self.destination_id)
            || self.source_id.is_empty()
            || self.source_id.len() > 512
            || self.source_id.chars().any(char::is_control)
        {
            return Err(Error::InvalidIdentity);
        }
        Ok(())
    }
}

pub(crate) fn safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

/// The complete, non-secret body of a Desktop reservation. Keep it with the
/// capture before the first request. A replay sends these same fields, including
/// the original expanded bound and the explicit null membership for Personal.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReservationRequest {
    /// Fixed account, workspace, source, and capture.
    pub identity: CaptureIdentity,
    /// Maximum expanded capture size, including metadata.
    pub maximum_expanded_bytes: u64,
    /// Provider that owns the selected session.
    pub agent: String,
    /// Provider format that Desktop will capture.
    pub source_format: String,
    /// Provider's session identity at selection.
    pub native_session_id: String,
    /// Saved Team membership generation, or `None` for Personal.
    pub membership_generation: Option<String>,
}

impl ReservationRequest {
    pub(crate) fn valid_for(&self, identity: &CaptureIdentity) -> bool {
        let valid_native_id = match (self.agent.as_str(), self.source_format.as_str()) {
            #[cfg(any(unix, windows))]
            ("opencode", "OpenCodeSqliteV2") => {
                crate::opencode::validate_id(&self.native_session_id).is_ok()
            }
            _ => safe_id(&self.native_session_id),
        };
        &self.identity == identity
            && (METADATA_BYTES..=MAX_EXPANDED_BYTES).contains(&self.maximum_expanded_bytes)
            && safe_id(&self.agent)
            && safe_id(&self.source_format)
            && valid_native_id
            && self.membership_generation.as_ref().is_none_or(|value| {
                !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control)
            })
    }
}

/// A Cloud transfer attempt and its fixed UTC deadline. The capture and plan
/// survive a replacement attempt. A deadline is never an acceptance receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadAttempt {
    /// Cloud's canonical UUID for the attempt.
    pub id: String,
    /// The instant Cloud set when it created this attempt.
    pub expires_at: SystemTime,
}

impl UploadAttempt {
    /// Validate the UUID and preserve the full precision of the service deadline.
    pub fn new(id: &str, expires_at: SystemTime) -> Result<Self> {
        if id.len() != 36
            || !id.bytes().enumerate().all(|(index, byte)| {
                if matches!(index, 8 | 13 | 18 | 23) {
                    byte == b'-'
                } else {
                    byte.is_ascii_hexdigit()
                }
            })
            || expires_at < SystemTime::UNIX_EPOCH
        {
            return Err(Error::InvalidServerStatus);
        }
        Ok(Self {
            id: id.to_ascii_lowercase(),
            expires_at,
        })
    }

    /// Check the order of two attempts after the service proves their binding.
    /// A replacement has a different ID and a later fixed deadline.
    pub fn is_newer_than(&self, saved: &Self) -> bool {
        self.id != saved.id && self.expires_at > saved.expires_at
    }
}

/// A directly proved source edge, not a claim of shared ownership or access.
///
/// A parent may be absent from discovery and need not have its own capture.
/// Unknown or conflicting evidence must not establish a fork.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Relationship {
    /// No accepted direct edge, including absent, conflicting, or self evidence.
    Unknown,
    /// A directly proved child edge that does not grant parent access.
    Child {
        /// Scoped parent key; the parent need not have its own capture.
        parent_source_id: String,
        /// Native evidence rule recorded by capture.
        proof: String,
    },
    /// A directly proved fork edge, separate from inherited version observations.
    Fork {
        /// Scoped source key of the directly proved fork parent.
        parent_source_id: String,
        /// Native evidence rule recorded by capture.
        proof: String,
    },
}

/// Stable metadata saved as its own stream, separate from exact native bytes.
///
/// Runtime version and relationship fields describe source evidence, not the
/// currently installed agent. Optional sections retain their observation times
/// on the wire. They must remain frozen with the native bytes during retries.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureMetadata {
    /// Only integer [`CAPTURE_VERSION`] is supported during decoding.
    #[serde(deserialize_with = "deserialize_version")]
    pub version: u32,
    /// Native provider name, not the currently installed executable.
    pub agent: String,
    /// Native layout name, such as `ClaudeJsonl` or `OpenCodeSqliteV2`.
    pub source_format: String,
    /// Session identity from the native filename, owned rollout header, or selected SQLite row.
    pub native_session_id: String,
    /// Claude child filename ID; OpenCode personas leave this absent.
    pub native_agent_id: Option<String>,
    /// Historical owned runtime version, absent when evidence cannot prove one.
    pub source_agent_version: Option<String>,
    /// Bounded owned or inherited version observations; OpenCode leaves this empty.
    pub version_observations: Vec<VersionObservation>,
    /// Whether the Claude scan avoided partial records and invalid versions.
    pub version_scan_complete: bool,
    /// Complete owned-version evidence; agreement is checked separately.
    pub owned_version_complete: bool,
    /// Direct native relationship evidence, not permission or parent availability.
    pub relationship: Relationship,
    /// Native bytes are retained as found; this is not a whole-history claim.
    pub history_completeness: String,
    /// Namespaced, evidence-bound producer claims frozen with this capture.
    pub sections: MetadataSections,
}

pub(crate) const CLAUDE_LAUNCH_SECTION: &str = "claude.launch_conflict";

/// Missing IDs are valid in older companions. Explicit nulls cannot identify a source.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct ClaudeCompanion {
    #[serde(default, deserialize_with = "present_id")]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "present_id")]
    agent_id: Option<String>,
    #[serde(default)]
    pub(crate) is_fork: bool,
    #[serde(default, deserialize_with = "present_id")]
    pub(crate) parent_agent_id: Option<String>,
    #[serde(default, deserialize_with = "present_id")]
    pub(crate) tool_use_id: Option<String>,
}

fn present_id<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> std::result::Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}

impl ClaudeCompanion {
    /// Check identity against the admitted path before using any launch fields.
    pub(crate) fn parse(bytes: &[u8], session: &str, agent: &str) -> Option<Self> {
        let meta = crate::header_file::parse_object::<Self>(std::str::from_utf8(bytes).ok()?)?;
        (meta.session_id.as_deref().is_none_or(|id| id == session)
            && meta.agent_id.as_deref().is_none_or(|id| id == agent))
        .then_some(meta)
    }
}

/// The scoped edge and its stable lookup digest. Pi also binds the launch,
/// result, run, inherited prefix and saved file to the selected edge. Claude
/// binds the observed claim state and a valid launch ID even when its owner is unknown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RelationshipProof {
    edge: Relationship,
    digest: Option<String>,
}

impl RelationshipProof {
    /// Use the same companion fields as `child_relationship`. A valid call ID
    /// distinguishes two unresolved launches without asserting a parent.
    pub(crate) fn from_claude(metadata: &CaptureMetadata, companion: &[u8]) -> Result<Self> {
        if metadata.sections.contains_key(CLAUDE_LAUNCH_SECTION) {
            return metadata.relationship_proof();
        }
        let edge = &metadata.relationship;
        if !matches!(edge, Relationship::Fork { .. })
            && let Some(agent) = metadata.native_agent_id.as_deref()
            && let Some(launch) =
                ClaudeCompanion::parse(companion, &metadata.native_session_id, agent)
            && !launch.is_fork
            && launch.parent_agent_id.as_deref().is_none_or(safe_id)
            && let Some(id) = launch.tool_use_id
            && safe_id(&id)
        {
            let bytes = encode_bounded(
                &("claude-tool-use-v1", edge, digest(id.as_bytes())),
                METADATA_BYTES,
            )?;
            return Ok(Self {
                edge: edge.clone(),
                digest: Some(digest(&bytes)),
            });
        }
        Self::from_parts(edge, &MetadataSections::new())
    }

    pub(crate) fn from_parts(edge: &Relationship, sections: &MetadataSections) -> Result<Self> {
        let bytes = match edge {
            Relationship::Unknown => None,
            Relationship::Child { proof, .. } if proof == "pi-subagents-v1" => {
                let section = sections
                    .get("pi.subagent")
                    .filter(|section| section.schema == *proof)
                    .ok_or(Error::InvalidMetadata)?;
                let mut data = section.data.clone();
                let fields = data.as_object().ok_or(Error::InvalidMetadata)?;
                if ![
                    "launch_entry_id",
                    "result_entry_id",
                    "run_id",
                    "inherited_entries",
                    "session_file_sha256",
                ]
                .iter()
                .all(|name| fields.contains_key(*name))
                {
                    return Err(Error::InvalidMetadata);
                }
                data.sort_all_objects();
                Some(encode_bounded(&(edge, data), METADATA_BYTES)?)
            }
            _ => Some(encode_bounded(edge, METADATA_BYTES)?),
        };
        Ok(Self {
            edge: edge.clone(),
            digest: bytes.as_deref().map(digest),
        })
    }

    /// Return the provider's direct edge. This grants no source access.
    pub fn relationship(&self) -> &Relationship {
        &self.edge
    }

    /// Keep the original activity key when neither an edge nor a call ID is known.
    pub fn digest(&self) -> Option<&str> {
        self.digest.as_deref()
    }
}

impl CaptureMetadata {
    /// Unresolved Claude launches can have a call ID only in the companion.
    /// Use `Candidate::activity_with_proof` for selection.
    pub fn relationship_proof(&self) -> Result<RelationshipProof> {
        if self.source_format == "ClaudeJsonl"
            && let Some(section) = self.sections.get(CLAUDE_LAUNCH_SECTION)
        {
            let mut data = section.data.clone();
            data.sort_all_objects();
            let bytes =
                encode_bounded(&(&section.schema, &self.relationship, data), METADATA_BYTES)?;
            return Ok(RelationshipProof {
                edge: self.relationship.clone(),
                digest: Some(digest(&bytes)),
            });
        }
        RelationshipProof::from_parts(&self.relationship, &self.sections)
    }

    /// Hash sorted-key metadata after removing only `ObservedAt` envelope times.
    ///
    /// Evidence, unknown fields, and data fields named `unix_millis` remain in the
    /// projection. This computes a comparison key; it does not validate producer
    /// claims or authorize collection. Oversized serialization returns [`Error::Limit`].
    pub fn stable_fingerprint(&self) -> Result<String> {
        let mut value: serde_json::Value =
            crate::metadata::decode_metadata_value(&encode_bounded(self, METADATA_BYTES)?)?;
        let sections = value["sections"]
            .as_object_mut()
            .ok_or(Error::InvalidMetadata)?;
        for section in sections.values_mut() {
            if section["observation"]["kind"] == "observed_at" {
                section["observation"]
                    .as_object_mut()
                    .ok_or(Error::InvalidMetadata)?
                    .remove("unix_millis");
            }
        }
        value.sort_all_objects();
        Ok(digest(&encode_bounded(&value, METADATA_BYTES)?))
    }
}

/// One ordered stream with its own offsets, digest, and independent gzip chunks.
///
/// An empty native stream has no chunks and the digest of the empty byte string.
/// Stream IDs and schemas describe framing; they are never extraction paths.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedStream {
    /// Stable stream slot, never an extraction path.
    pub stream_id: String,
    /// Framing role checked against the complete provider layout.
    pub role: String,
    /// Schema identifier for the native or generated stream framing.
    pub schema: String,
    /// Full expanded stream length in bytes.
    pub expanded_bytes: u64,
    /// Lowercase SHA-256 of the full expanded stream.
    pub expanded_sha256: String,
    /// Consecutive stream-local chunks; empty only for an empty native file.
    pub chunks: Vec<Chunk>,
}

/// Ownership of a Claude versioned record relative to its filename identity.
///
/// `Inherited` means another logical owner, not proof of a fork relationship.
/// `Unknown` cannot establish the captured source's historical runtime version.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionOwnership {
    /// Record ownership matches the captured Claude filename identity.
    Owned,
    /// Record names another logical owner; this does not prove a fork.
    Inherited,
    /// Source fields cannot prove record ownership.
    Unknown,
}

/// A bounded observed version and its ownership, not whole-history evidence.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct VersionObservation {
    /// Recorded source string, not an installed or inferred version.
    pub version: String,
    /// Logical owner classification relative to the captured source.
    pub ownership: VersionOwnership,
}

/// One gzip member. Indices are local to its stream.
///
/// Every non-final chunk expands to [`CHUNK_BYTES`]. Resume uses the saved
/// compressed body and digest; an upgrade must not recompress a pending chunk.
/// After layout validation, its expanded offset is `index * CHUNK_BYTES`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Chunk {
    /// Zero-based index within this stream, not a multipart part number.
    pub index: u32,
    /// Expanded member length; non-final members must equal [`CHUNK_BYTES`].
    pub expanded_bytes: u64,
    /// Lowercase SHA-256 of this member's exact expanded bytes.
    pub expanded_sha256: String,
    /// Saved gzip body length in bytes, used for transfer and reuse totals.
    pub compressed_bytes: u64,
    /// Lowercase SHA-256 of the exact saved gzip body.
    pub compressed_sha256: String,
}

/// Frozen stream descriptors and request identity submitted for one capture.
///
/// The manifest digest binds actual metadata bytes, including observation times.
/// The source fingerprint instead binds native descriptors and stable metadata.
/// A consumer must verify expanded metadata and each wire digest separately.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CaptureManifest {
    /// Only integer [`CAPTURE_VERSION`] is supported during decoding.
    #[serde(deserialize_with = "deserialize_version")]
    pub version: u32,
    /// Frozen request, account, destination, and local source binding.
    pub identity: CaptureIdentity,
    /// Deterministic gzip implementation identifier, not a negotiated codec.
    pub compression: String,
    /// Fixed expanded member size used to derive stream-local offsets.
    pub chunk_expanded_bytes: u64,
    /// Stable metadata digest that excludes only observation-envelope timestamps.
    pub metadata_fingerprint: String,
    /// Native descriptors plus stable metadata, excluding request identity.
    pub source_fingerprint: String,
    /// Complete ordered provider layout, including generated metadata last.
    pub streams: Vec<CapturedStream>,
}

impl CaptureManifest {
    /// Hash compact JSON in declared field order without validating its contents.
    pub fn sha256(&self) -> Result<String> {
        Ok(digest(&encode_bounded(self, RECORD_BYTES)?))
    }

    /// This content key excludes capture, account, and destination identities.
    ///
    /// It includes ordered native stream descriptors and `metadata_fingerprint`,
    /// not compression details or the physical metadata stream descriptor.
    /// Computing this hash does not verify the descriptors against saved bytes.
    pub fn calculate_source_fingerprint(&self) -> Result<String> {
        Self::fingerprint(self.version, &self.metadata_fingerprint, &self.streams)
    }

    pub(crate) fn fingerprint(
        version: u32,
        metadata_fingerprint: &str,
        streams: &[CapturedStream],
    ) -> Result<String> {
        #[derive(Serialize)]
        struct Source<'a> {
            version: u32,
            metadata_fingerprint: &'a str,
            streams: Vec<Stream<'a>>,
        }
        #[derive(Serialize)]
        struct Stream<'a> {
            stream_id: &'a str,
            role: &'a str,
            schema: &'a str,
            expanded_bytes: u64,
            expanded_sha256: &'a str,
        }
        let source = Source {
            version,
            metadata_fingerprint,
            streams: streams
                .iter()
                .filter(|stream| stream.role != "capture_metadata")
                .map(|stream| Stream {
                    stream_id: &stream.stream_id,
                    role: &stream.role,
                    schema: &stream.schema,
                    expanded_bytes: stream.expanded_bytes,
                    expanded_sha256: &stream.expanded_sha256,
                })
                .collect(),
        };
        Ok(digest(&encode_bounded(&source, RECORD_BYTES)?))
    }

    /// Visit chunks in stream order, then in each stream's saved chunk order.
    pub fn chunks(&self) -> impl Iterator<Item = (ChunkKey, &Chunk)> {
        self.streams.iter().flat_map(|stream| {
            stream.chunks.iter().map(move |chunk| {
                (
                    ChunkKey {
                        stream_id: stream.stream_id.clone(),
                        index: chunk.index,
                    },
                    chunk,
                )
            })
        })
    }

    /// Look up a stream-local chunk in a valid, ordered manifest.
    pub fn chunk(&self, key: &ChunkKey) -> Option<&Chunk> {
        self.streams
            .iter()
            .find(|stream| stream.stream_id == key.stream_id)?
            .chunks
            .get(key.index as usize)
    }
}

/// A host-owned unchanged-source key saved only after integrity acceptance.
///
/// Keep this with the terminal request state before acknowledging the queue
/// receipt. A match does not prove current remote availability, current consent,
/// or permission to discard another pending capture.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct AcceptedSourceFingerprint {
    /// Verified account that accepted this source.
    pub account_id: String,
    /// Fixed accepted destination, not a current default.
    pub destination_id: String,
    /// Device-local scoped source key bound by the accepted request.
    pub source_id: String,
    /// Content comparison key from the integrity-accepted manifest.
    pub source_fingerprint: String,
}

impl AcceptedSourceFingerprint {
    /// Comparison never cancels, replaces, or releases an existing queue entry.
    pub fn matches_source(&self, manifest: &CaptureManifest) -> bool {
        self.account_id == manifest.identity.account_id
            && self.destination_id == manifest.identity.destination_id
            && self.source_id == manifest.identity.source_id
            && self.source_fingerprint == manifest.source_fingerprint
    }
}

/// Durable queue states. Accepted bytes stay until the host acknowledges them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CaptureState {
    /// Desktop capture did not finish. Cancel explicitly before using a new ID.
    Preparing,
    /// Saved source is complete. Reconcile and upload from the spool only.
    Queued,
    /// Completion intent is saved. Submission may need its same idempotent retry.
    AwaitingIntegrity,
    /// Keep the receipt and retry bytes until the host commits its terminal state.
    Accepted,
    /// Explicit cancellation is saved. Startup can finish local deletion.
    Cancelled,
}

/// A queue snapshot, not an editable storage interface.
///
/// [`crate::Spool`] owns all record writes. Editing a returned value does not
/// update the queue. The manifest, plan, server status, and completion intent
/// survive process exit; the host retains consent and terminal request state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct QueueEntry {
    /// Immutable bindings shared by reservation, manifest, plan, and status.
    pub identity: CaptureIdentity,
    /// Last durable lifecycle state, not inferred from transfer totals.
    pub state: CaptureState,
    /// Fixed server reservation, absent before reservation succeeds.
    pub reservation_id: Option<String>,
    /// Exact reservation inputs. Older entries and transports can lack this proof.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reservation_request: Option<ReservationRequest>,
    /// Last validated attempt. A server without attempt headers supplies none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_attempt: Option<UploadAttempt>,
    /// This attempt no longer occupies a transfer slot. Keep its finalization
    /// intent so a lost reply can be reconciled before any replacement transfer.
    #[serde(default)]
    pub attempt_retired: bool,
    /// Frozen descriptors, present only after all stream bytes are saved.
    pub manifest: Option<CaptureManifest>,
    /// First validated negotiation, kept unchanged through all later turns.
    pub upload_plan: Option<UploadPlan>,
    /// Last validated status. Provisional parts can expire before acceptance.
    pub server_status: Option<ServerStatus>,
    /// Completion returned success; false can still accompany saved intent.
    pub completion_submitted: bool,
}

impl QueueEntry {
    /// An empty preparation with the exact request can reconcile an unknown
    /// reserve reply. The spool rechecks the directory before it sends anything.
    pub fn can_replay_reservation(&self) -> bool {
        self.state == CaptureState::Preparing
            && self.reservation_request.is_some()
            && self.reservation_id.is_none()
            && self.manifest.is_none()
            && self.upload_plan.is_none()
            && self.server_status.is_none()
            && !self.completion_submitted
    }

    /// Return the bound comparison key only for an integrity-accepted snapshot.
    ///
    /// Persist it with the terminal request before removing the retained receipt
    /// through [`crate::Spool::acknowledge_accepted`].
    pub fn accepted_source_fingerprint(&self) -> Option<AcceptedSourceFingerprint> {
        if self.state != CaptureState::Accepted || !self.server_status.as_ref()?.integrity_accepted
        {
            return None;
        }
        let manifest = self.manifest.as_ref()?;
        Some(AcceptedSourceFingerprint {
            account_id: self.identity.account_id.clone(),
            destination_id: self.identity.destination_id.clone(),
            source_id: self.identity.source_id.clone(),
            source_fingerprint: manifest.source_fingerprint.clone(),
        })
    }

    /// Calculate negotiated totals and server-confirmed uploads, not acceptance.
    pub fn progress(&self) -> Result<TransferProgress> {
        crate::protocol::entry_progress(self)
    }
}

/// A stream-local chunk address, not a filesystem path or multipart part number.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct ChunkKey {
    /// Validated manifest stream slot.
    pub stream_id: String,
    /// Zero-based chunk index local to that stream.
    pub index: u32,
}

/// The frozen transfer decision. A reuse decision never releases local bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ChunkDisposition {
    /// Transfer the saved body and obtain service confirmation of stored transfer.
    Upload,
    /// Use the service's protected base object but keep local retry bytes.
    Reuse,
}

/// A plan decision bound to the manifest chunk's exact compressed digest.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlannedChunk {
    /// Exact stream-local chunk selected by this decision.
    pub key: ChunkKey,
    /// Registered expected saved-body digest; must equal the manifest chunk digest.
    pub compressed_sha256: String,
    /// Frozen transfer or reuse choice, not a confirmation.
    pub disposition: ChunkDisposition,
}

/// An immutable server decision for every manifest chunk, in manifest order.
///
/// Required and reused byte sums count compressed bodies. A reuse decision is
/// not an upload receipt and does not permit early removal of local bytes.
/// Chunk digests bind expected bodies and later receipts to this plan. The plan
/// does not prove storage or byte integrity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct UploadPlan {
    /// Exact request bindings from the manifest.
    pub identity: CaptureIdentity,
    /// Digest of compact manifest JSON in declared field order.
    pub manifest_sha256: String,
    /// Fixed service plan identifier, not an upload URL.
    pub plan_id: String,
    /// One decision per manifest chunk in the same order.
    pub chunks: Vec<PlannedChunk>,
    /// Sum of compressed bytes for `Upload` decisions only.
    pub required_transfer_bytes: u64,
    /// Sum of compressed bytes for `Reuse` decisions only.
    pub reused_bytes: u64,
}

/// Service confirmation of a stored part for an uploaded chunk's bound request.
///
/// The enclosing [`ServerStatus`] supplies the identity, manifest, and plan
/// binding. This receipt confirms transfer, not complete byte integrity, and
/// never permits spool release by itself. Reuse decisions have no upload receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PartReceipt {
    /// Uploaded chunk, never a reuse-only decision.
    pub key: ChunkKey,
    /// Registered expected saved-body digest that identifies the acknowledged chunk.
    ///
    /// This must equal the manifest and frozen plan digest. It is a request
    /// binding, not a claim that storage returned or independently verified SHA-256.
    /// Never substitute an ETag or invent a verified checksum when none exists.
    pub compressed_sha256: String,
}

/// Authoritative status bound to the exact identity, manifest, and frozen plan.
///
/// Provisional receipts can disappear after storage expiry. Retry those chunks
/// from saved bytes under the same plan. Acceptance cannot regress and requires
/// receipts for every `Upload` decision; `Reuse` decisions must not appear here.
/// Receipt digest matches establish expected-request bindings, not full byte
/// integrity. Only `integrity_accepted` confirms complete capture verification.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ServerStatus {
    /// Exact account, destination, source, and capture binding.
    pub identity: CaptureIdentity,
    /// Exact manifest digest accepted by negotiation.
    pub manifest_sha256: String,
    /// Identifier of the unchanged saved plan.
    pub plan_id: String,
    /// Stored-transfer confirmations; duplicates and reuse receipts are invalid.
    pub uploaded_parts: Vec<PartReceipt>,
    /// True only after the service reads and verifies the complete stored capture.
    ///
    /// Verification covers compressed and expanded chunk lengths and digests,
    /// stream lengths and digests, and manifest and metadata bindings, including
    /// reused chunks. Stored-part receipts or optional storage checksum metadata
    /// cannot replace these checks. The host commits this acceptance and transfer
    /// progress before it releases local retry bytes.
    pub integrity_accepted: bool,
}

/// Compressed-byte progress. Sent bytes alone never advance confirmed uploads.
///
/// Before negotiation, only `total_compressed_bytes` is known. These counters do
/// not prove that the service has accepted or published the captured source.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TransferProgress {
    /// Whether the required/reused split is known from a validated plan.
    pub negotiated: bool,
    /// All saved compressed bytes, including reused bodies.
    pub total_compressed_bytes: u64,
    /// Compressed bytes the frozen plan requires transferring.
    pub required_transfer_bytes: u64,
    /// Compressed bytes the frozen plan reuses without upload.
    pub reused_bytes: u64,
    /// Required upload bytes backed by validated service receipts.
    pub confirmed_upload_bytes: u64,
}

/// One scheduler turn and its saved queue snapshot.
///
/// `uploaded_chunk` identifies the one body sent this turn, if any. `None` can
/// mean completion submission or polling, not that the capture is accepted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ResumeStep {
    /// Durable snapshot after this turn, including any retained accepted receipt.
    pub entry: QueueEntry,
    /// Counters derived from this snapshot, not a separate acceptance signal.
    pub progress: TransferProgress,
    /// The one body sent and confirmed this turn, absent for polling/completion.
    pub uploaded_chunk: Option<ChunkKey>,
}

/// Why the host wants to repeat a saved finalization. A conflict probe for a
/// service without attempt headers does not repeat the earlier lease renewal.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FinalizationReplay {
    /// Status still reports pending integrity.
    Pending,
    /// Status or an earlier replay reported a conflict.
    AfterConflict,
}

/// Closed transport failures safe to expose without raw service diagnostics.
///
/// An error does not prove that the remote operation had no effect. Reconcile
/// saved captures under the same identity after restoring current authorization.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportError {
    /// The service asks the caller to retry the same operation later. A reserve
    /// implementation must prove that capacity refusal created no reservation.
    /// A generic HTTP 429 or unknown delivery does not establish this proof.
    Backpressure,
    /// Network, timeout, or body I/O failed; remote success can remain unknown.
    Offline,
    /// Current authentication or consent does not permit the fixed request.
    Unauthorized,
    /// The service fenced the saved request, reservation, or plan.
    Conflict,
    /// The service rejected the fixed request without exposing raw diagnostics.
    Rejected,
}

/// Connect [`crate::Spool`] to host-owned service I/O without adding a network
/// client to capture or giving renderer code control of upload requests.
///
/// The host supplies authentication, current consent checks, endpoint and
/// redirect validation, bounded response decoding, timeouts, and scheduling.
/// Bind every call to its exact account, destination, source, capture,
/// reservation, manifest, plan, and chunk arguments where present. Preserve
/// service upload identifiers across retries; do not derive them from paths.
///
/// Calls are synchronous and ordered within one spool executor. The host must
/// run them off the UI thread and bound concurrent work across other spools.
/// Return closed [`TransportError`] values for service, body-read, or network
/// failures. Never include content, credentials, URLs, or raw errors in
/// diagnostics. Errors can follow remote success, so retry and status must be
/// safe under the same frozen inputs.
pub trait Transport {
    /// Request cancellation under the exact saved reservation and plan, when
    /// present. Return success only for explicit service confirmation.
    fn cancel_saved_with_spool_check(
        &mut self,
        _entry: &QueueEntry,
        _check_spool: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        Err(TransportError::Rejected.into())
    }

    /// Supply the local file generation for a new file capture or capacity retry.
    /// The spool checks it before reservation and never uses it on upload resume.
    fn expected_file_generation(&self) -> Option<&str> {
        None
    }

    /// Recheck host-owned source permission after reservation and before reading
    /// full content. A refusal keeps the saved reservation for normal recovery.
    fn check_source_authority(&self) -> std::result::Result<(), TransportError> {
        Ok(())
    }

    /// Build the complete reservation without I/O. Desktop supplies the exact
    /// request for durable replay. Older transports use `reserve` directly and
    /// cannot automatically replay an unknown reply.
    fn reservation_request(
        &self,
        _identity: &CaptureIdentity,
        _maximum_expanded_bytes: u64,
    ) -> std::result::Result<Option<ReservationRequest>, TransportError> {
        Ok(None)
    }

    /// Send the saved reservation under current account and destination authority.
    /// A transport that supplies a request must use its saved source and membership
    /// fields without consulting a live source or current folder default.
    fn reserve_saved(
        &mut self,
        _request: &ReservationRequest,
    ) -> std::result::Result<String, TransportError> {
        Err(TransportError::Rejected)
    }

    /// Recheck spool ownership at dispatch if obtaining authority can wait.
    fn reserve_saved_with_spool_check(
        &mut self,
        request: &ReservationRequest,
        check_spool: &dyn Fn() -> Result<()>,
    ) -> Result<String> {
        check_spool()?;
        Ok(self.reserve_saved(request)?)
    }

    /// Return the last new attempt metadata received during the call, including
    /// a successful renewal followed by a lost reply. Never return a signed URL.
    fn take_upload_attempt(&mut self) -> Option<UploadAttempt> {
        None
    }

    /// Start reconciliation for this saved capture. If finalization could have
    /// been sent, resolve its status before renewing transfer work.
    fn set_recovery_context(
        &mut self,
        _attempt: Option<&UploadAttempt>,
        _finalization_intent: bool,
    ) {
    }

    /// Renew an unfinished transfer under the same reservation and frozen plan.
    /// The service can renew idle expiry without changing the attempt or fixed
    /// deadline. Return any attempt metadata through `take_upload_attempt`.
    /// A refusal preserves all saved data.
    fn renew_transfer(
        &mut self,
        _reservation_id: &str,
        _manifest: &CaptureManifest,
        _plan: Option<&UploadPlan>,
    ) -> std::result::Result<(), TransportError> {
        Err(TransportError::Conflict)
    }

    /// Renew with a spool-owner check before dispatch.
    fn renew_transfer_with_spool_check(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: Option<&UploadPlan>,
        check_spool: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        check_spool()?;
        Ok(self.renew_transfer(reservation, manifest, plan)?)
    }

    /// Reserve the fixed identity before full desktop capture reads source content.
    ///
    /// A separate, authorized local project-evidence scan can read bounded native
    /// transcript content before reservation. That scan never spools or uploads
    /// content and does not grant ongoing full-content upload consent.
    ///
    /// `maximum_expanded_bytes` includes conservative generated-metadata space.
    /// Use the capture ID for reservation idempotency. Return a reservation ID
    /// with 1 through 128 ASCII letters, digits, hyphens, or underscores.
    /// Failure leaves a `Preparing` entry. An exact saved request permits a
    /// reservation replay after an unknown reply. Without that request, only a
    /// proved capacity refusal permits a retry. Neither permits reading a later
    /// source generation. See [`crate::Spool::retry_reservation`].
    fn reserve(
        &mut self,
        identity: &CaptureIdentity,
        maximum_expanded_bytes: u64,
    ) -> std::result::Result<String, TransportError>;

    /// Return one ordered decision per manifest chunk and exact compressed sums.
    ///
    /// Repeated calls, including after completion submission, must return the
    /// same plan ID, decisions, hashes, and totals. The spool saves and validates
    /// this plan before the first upload. Refreshing credentials must not change
    /// it or move the capture to a new destination.
    fn negotiate(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
    ) -> std::result::Result<UploadPlan, TransportError>;

    /// Register a saved manifest while the spool still owns its lock.
    /// An adapter that makes more than one request must call `check_spool`
    /// before each dispatch, including renewal and retry. Stop on its first error.
    fn negotiate_with_spool_check(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        check_spool: &dyn Fn() -> Result<()>,
    ) -> Result<UploadPlan> {
        check_spool()?;
        Ok(self.negotiate(reservation_id, manifest)?)
    }

    /// Read service-confirmed stored transfers and acceptance for the frozen request.
    ///
    /// Do not infer confirmation from bytes sent or a successful upload response.
    /// Receipts cover only current `Upload` parts and can disappear before
    /// acceptance when incomplete storage expires. Their digests
    /// bind acknowledgments to registered expected chunks; they do not establish
    /// full byte integrity or require storage-provided SHA-256 metadata. Report
    /// integrity acceptance only after reading and verifying all stored bytes,
    /// compressed and expanded chunks, streams, and metadata, including reused
    /// chunks. Never treat an ETag as SHA-256 or report an unverified checksum as
    /// verified.
    fn status(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> std::result::Result<ServerStatus, TransportError>;

    /// Read status for the spool. Save an independently confirmed replacement
    /// before requesting its status. Stop on a save error. Report the status
    /// response's own attempt through `take_upload_attempt`. A saved attempt
    /// must match exactly, even after acceptance. A capture that has never
    /// learned an attempt can use status without one.
    /// Transports that make a single status request can use the default.
    /// Use `status_with_spool_check` to check ownership within retries.
    fn status_with_checkpoint(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        _save_attempt: &mut dyn FnMut(UploadAttempt) -> Result<()>,
    ) -> Result<ServerStatus> {
        Ok(self.status(reservation_id, manifest, plan)?)
    }

    /// Reconcile saved status and checkpoint any confirmed replacement attempt.
    /// Call `check_spool` before each dispatch, including renewal, plan readback,
    /// and follow-up status. Stop on a spool check or checkpoint error.
    fn status_with_spool_check(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        check_spool: &dyn Fn() -> Result<()>,
        save_attempt: &mut dyn FnMut(UploadAttempt) -> Result<()>,
    ) -> Result<ServerStatus> {
        check_spool()?;
        self.status_with_checkpoint(reservation_id, manifest, plan, save_attempt)
    }

    /// Send this exact saved gzip body for the supplied stream-local chunk key.
    ///
    /// Send `chunk.compressed_bytes` bytes without recompression, repair, or
    /// concatenation. Treat a short read or send failure as an error. Bind the
    /// upload location to this reservation, manifest, plan, and key, and validate
    /// service-supplied URLs and redirects before use. A chunk index is not a
    /// multipart part number.
    ///
    /// `Ok(())` does not confirm upload. The spool queries status afterward, and
    /// a lost response must remain safe to reconcile without changing the body.
    fn upload_part(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        key: &ChunkKey,
        chunk: &Chunk,
        body: &mut dyn Read,
    ) -> std::result::Result<(), TransportError>;

    /// Upload a saved part while the spool still owns its lock.
    /// Call `check_spool` before each dispatch, including a part grant, renewal,
    /// retry, or body upload. Stop on its first error.
    fn upload_part_with_spool_check(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        (key, chunk): (&ChunkKey, &Chunk),
        body: &mut dyn Read,
        check_spool: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        check_spool()?;
        Ok(self.upload_part(reservation_id, manifest, plan, key, chunk, body)?)
    }

    /// Send the checked spool file. The descriptor is at byte zero and has
    /// exactly the expected length. An adapter can take ownership to stream it
    /// over async HTTP. The default keeps the bounded synchronous reader.
    fn upload_saved_part(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        part: (&ChunkKey, &Chunk),
        file: std::fs::File,
        check_spool: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        self.upload_part_with_spool_check(
            reservation_id,
            manifest,
            plan,
            part,
            &mut file.take(part.1.compressed_bytes),
            check_spool,
        )
    }

    /// Submit completion only after all required uploads have confirmed receipts.
    ///
    /// The spool saves intent first. A failed or lost response may repeat this
    /// request with the same capture ID, manifest, and plan; make it idempotent.
    /// Return a conflict before renewing so the spool can check for a new attempt.
    /// After `Ok(())`, the spool polls status instead of submitting again.
    /// Submission, including HTTP 202, is not integrity acceptance.
    fn complete(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> std::result::Result<(), TransportError>;

    /// Probe the exact saved finalization after a conflict. The spool owns lease
    /// renewal after this probe. A successful replay does not prove acceptance.
    fn replay_finalization(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> std::result::Result<(), TransportError> {
        self.complete(reservation_id, manifest, plan)
    }

    /// Send finalization while the spool owner still holds its lock.
    fn complete_with_spool_check(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        after_conflict: bool,
        check_spool: &dyn Fn() -> Result<()>,
    ) -> Result<()> {
        check_spool()?;
        if after_conflict {
            Ok(self.replay_finalization(reservation, manifest, plan)?)
        } else {
            Ok(self.complete(reservation, manifest, plan)?)
        }
    }
}

/// Capture failures without native content, paths, or raw provider diagnostics.
///
/// Errors do not cancel entries or authorize recapture. Inspect the saved state:
/// `Preparing` needs an exact saved request, a proved capacity refusal, or
/// explicit cancellation. See [`crate::Spool::retry_reservation`].
/// A queued retry keeps its identity, metadata, plan, and saved bodies. Corruption
/// isolates a damaged entry and never authorizes deletion.
#[derive(Debug)]
pub enum Error {
    /// Filesystem error kind without the original path or error message.
    Io(std::io::ErrorKind),
    /// A request ID or source binding has invalid syntax or size.
    InvalidIdentity,
    /// The source or filesystem admission cannot establish a safe valid input.
    InvalidSource,
    /// The host excludes this source from automatic capture.
    SourceExcluded,
    /// The host cannot establish automatic capture eligibility.
    EligibilityUnverified,
    /// Codex has not made the required state available yet.
    CodexStatePending,
    /// The source database uses unsupported or unsafe schema or ownership rules.
    UnsupportedSource,
    /// A metadata envelope, evidence digest, or source position is invalid.
    InvalidMetadata,
    /// A pinned file generation or admitted database binding changed.
    SourceChanged,
    /// The expected generation did not match the pin before this reservation
    /// call. An earlier request may still have reached Cloud.
    FileGenerationChanged,
    /// A configured byte, count, size, or execution bound was reached.
    Limit,
    /// Queue or disk capacity refused admission before publication or reservation.
    /// A host may retry a new entry under the same ID after checking current
    /// consent and source evidence. This does not authorize partial-capture retry.
    SpoolCapacity,
    /// A saved record, private file, layout, or selected chunk fails validation.
    CorruptSpool,
    /// Another spool executor or a SQLite lock prevents current work.
    Busy,
    /// The saved state does not permit this capture or replay operation.
    InterruptedCapture,
    /// A caller supplied different frozen request bindings.
    IdentityMismatch,
    /// Negotiation or status violates bindings, totals, or receipt rules.
    InvalidServerStatus,
    /// Negotiation differs from the first saved plan.
    PlanChanged,
    /// Acknowledgment requires an integrity-accepted receipt.
    NotAccepted,
    /// Accepted work cannot be cancelled; the host must acknowledge its receipt.
    AlreadyAccepted,
    /// The current host does not support this capture or spooling operation.
    UnsupportedPlatform,
    /// The saved manifest needs its original build; no migration is attempted.
    UnsupportedFormat,
    /// Closed transport failure; saved retry bytes remain local.
    Transport(TransportError),
}

impl fmt::Display for Error {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        if matches!(self, Self::UnsupportedFormat) {
            return formatter.write_str(
                "desktop capture failed: unsupported capture format; use the original build to drain or cancel, or preserve a private copy for recovery",
            );
        }
        write!(formatter, "desktop capture failed: {self:?}")
    }
}

impl std::error::Error for Error {}

impl From<std::io::Error> for Error {
    fn from(error: std::io::Error) -> Self {
        Self::Io(error.kind())
    }
}

impl From<serde_json::Error> for Error {
    fn from(_: serde_json::Error) -> Self {
        Self::CorruptSpool
    }
}

impl From<TransportError> for Error {
    fn from(error: TransportError) -> Self {
        Self::Transport(error)
    }
}

/// A capture result that never carries native content or raw service errors.
pub type Result<T> = std::result::Result<T, Error>;

pub(crate) fn digest(bytes: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex(&Sha256::digest(bytes))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// Serialize compact JSON in declared field order without exceeding its byte cap.
pub(crate) fn encode_bounded(value: &impl Serialize, maximum: u64) -> Result<Vec<u8>> {
    use std::io::Write;
    struct Output {
        bytes: Vec<u8>,
        maximum: u64,
    }
    impl Write for Output {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            if bytes.len() as u64 > self.maximum.saturating_sub(self.bytes.len() as u64) {
                return Err(std::io::Error::from(std::io::ErrorKind::StorageFull));
            }
            self.bytes.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut output = Output {
        bytes: Vec::new(),
        maximum,
    };
    serde_json::to_writer(&mut output, value).map_err(|_| Error::Limit)?;
    Ok(output.bytes)
}
