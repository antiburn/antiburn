#![cfg(all(any(unix, windows), feature = "cloud"))]

//! Folder-selected capture through the capture spool for six public routes.
//!
//! Each test rebuilds a synthetic native source tree or database in a private
//! temporary directory from `fixtures/cloud/six-routes`, selects the recorded
//! project folder, captures through `Spool::capture`, drives `Spool::resume_step`
//! until the synthetic transport confirms integrity, and acknowledges the receipt.

use antiburn_cloud_capture::*;
use base64::{Engine, engine::general_purpose::STANDARD};
use flate2::read::GzDecoder;
use std::collections::BTreeSet;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

#[path = "../../../fixtures/cloud/six-routes/materialize.rs"]
mod fixtures;
#[path = "../src/sqlite_native/test_decode.rs"]
mod test_decode;
use fixtures::{CURSOR_CLI_SESSION_ID, CURSOR_DESKTOP_SESSION_ID, PROJECT_TOKEN};
use test_decode::{NativeCell, decode, observable_columns};

const PACKAGE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/cloud/six-routes/"
);
const SCOPE: &str = "synthetic-scope";

/// Private canonical temporary root plus an existing canonical project folder.
struct SyntheticTree {
    _temporary: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
}

impl SyntheticTree {
    fn new() -> Self {
        let temporary = tempfile::tempdir().unwrap();
        let root = temporary.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        Self {
            _temporary: temporary,
            root,
            project,
        }
    }

    fn selection(&self) -> ProjectSelection {
        ProjectSelection::new(vec![self.project.clone()]).unwrap()
    }

    fn materialize(&self, kind: CaptureSourceKind) -> PathBuf {
        fixtures::materialize(Path::new(PACKAGE), &self.root, &self.project, kind)
    }

    /// An unrelated approved folder that no fixture CWD matches.
    fn unrelated_selection(&self) -> ProjectSelection {
        let other = self.root.join("unrelated-project");
        fs::create_dir_all(&other).unwrap();
        ProjectSelection::new(vec![other]).unwrap()
    }
}

/// Synthetic transport that confirms every uploaded part, then accepts integrity.
#[derive(Default)]
struct SyntheticTransport {
    confirmed: BTreeSet<ChunkKey>,
    uploaded: Vec<(ChunkKey, Vec<u8>)>,
    reserves: usize,
    completions: usize,
    completed: bool,
}

impl Transport for SyntheticTransport {
    fn reserve(
        &mut self,
        _: &CaptureIdentity,
        _: u64,
    ) -> std::result::Result<String, TransportError> {
        self.reserves += 1;
        Ok("synthetic-reservation".into())
    }

    fn negotiate(
        &mut self,
        _: &str,
        manifest: &CaptureManifest,
    ) -> std::result::Result<UploadPlan, TransportError> {
        let mut required_transfer_bytes = 0;
        let chunks = manifest
            .chunks()
            .map(|(key, chunk)| {
                required_transfer_bytes += chunk.compressed_bytes;
                PlannedChunk {
                    key,
                    disposition: ChunkDisposition::Upload,
                    compressed_sha256: chunk.compressed_sha256.clone(),
                }
            })
            .collect();
        Ok(UploadPlan {
            identity: manifest.identity.clone(),
            manifest_sha256: manifest.sha256().map_err(|_| TransportError::Rejected)?,
            plan_id: "synthetic-plan".into(),
            chunks,
            required_transfer_bytes,
            reused_bytes: 0,
        })
    }

    fn status(
        &mut self,
        _: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> std::result::Result<ServerStatus, TransportError> {
        let uploaded_parts = self
            .confirmed
            .iter()
            .map(|key| PartReceipt {
                key: key.clone(),
                compressed_sha256: manifest
                    .chunk(key)
                    .expect("confirmed key from manifest")
                    .compressed_sha256
                    .clone(),
            })
            .collect();
        Ok(ServerStatus {
            identity: manifest.identity.clone(),
            manifest_sha256: manifest.sha256().map_err(|_| TransportError::Rejected)?,
            plan_id: plan.plan_id.clone(),
            uploaded_parts,
            integrity_accepted: self.completed,
        })
    }

    fn upload_part(
        &mut self,
        _: &str,
        _: &CaptureManifest,
        _: &UploadPlan,
        key: &ChunkKey,
        _: &Chunk,
        body: &mut dyn Read,
    ) -> std::result::Result<(), TransportError> {
        let mut bytes = Vec::new();
        body.read_to_end(&mut bytes)
            .map_err(|_| TransportError::Offline)?;
        self.uploaded.push((key.clone(), bytes));
        self.confirmed.insert(key.clone());
        Ok(())
    }

    fn complete(
        &mut self,
        _: &str,
        _: &CaptureManifest,
        _: &UploadPlan,
    ) -> std::result::Result<(), TransportError> {
        self.completions += 1;
        self.completed = true;
        Ok(())
    }
}

/// Drive the capture spool: bounded `resume_step` turns until acceptance.
fn resume_until_accepted(
    spool: &mut Spool,
    identity: &CaptureIdentity,
    transport: &mut SyntheticTransport,
) -> QueueEntry {
    let mut turns = 0usize;
    loop {
        turns += 1;
        assert!(turns <= 10_000, "spool did not reach acceptance");
        let step = spool.resume_step(identity, transport).unwrap();
        if step.entry.state == CaptureState::Accepted {
            return step.entry;
        }
    }
}

struct RouteOutcome {
    metadata: serde_json::Value,
    manifest: CaptureManifest,
    native_streams: Vec<u8>,
}

/// Folder-selected capture through the capture spool for one admitted candidate.
fn run_route(
    tree: &SyntheticTree,
    candidate: Candidate,
    source_kind: CaptureSourceKind,
    capture_id: &str,
) -> RouteOutcome {
    let candidate = candidate.in_source_scope(SCOPE).unwrap();
    assert_eq!(candidate.source_kind(), source_kind);

    // Folder selection admits only recorded matching CWDs.
    let selection = tree.selection();
    let admitted = selection
        .admit(&candidate)
        .unwrap()
        .expect("folder-admitted");
    assert!(!admitted.admitted_project_paths().is_empty());
    assert!(
        tree.unrelated_selection()
            .admit(&candidate)
            .unwrap()
            .is_none(),
        "an unrelated approved folder must not admit the source"
    );

    let source_id = admitted.source_id().to_string();
    let identity = CaptureIdentity {
        capture_id: capture_id.into(),
        account_id: "synthetic-account".into(),
        destination_id: "synthetic-destination".into(),
        source_id,
    };
    let spool_path = tree.root.join(format!("spool-{capture_id}"));
    let mut spool = Spool::open(&spool_path, Limits::default()).unwrap();
    let mut transport = SyntheticTransport::default();
    let queued = spool
        .capture(
            identity.clone(),
            &admitted,
            MetadataSections::new(),
            &mut transport,
        )
        .unwrap();
    assert_eq!(queued.state, CaptureState::Queued);
    let manifest = queued.manifest.clone().unwrap();

    // Read the metadata stream before acknowledging the capture.
    let metadata_bytes = expanded(
        &spool_path.join(&identity.capture_id),
        &manifest,
        "capture-metadata",
    );
    let metadata: serde_json::Value = serde_json::from_slice(&metadata_bytes).unwrap();

    // Native stream bytes retained before acceptance.
    let mut native_streams = Vec::new();
    for stream in &manifest.streams {
        if stream.stream_id == "capture-metadata" {
            continue;
        }
        native_streams.extend(expanded(
            &spool_path.join(&identity.capture_id),
            &manifest,
            &stream.stream_id,
        ));
    }

    let accepted = resume_until_accepted(&mut spool, &identity, &mut transport);
    assert_eq!(accepted.state, CaptureState::Accepted);
    assert!(accepted.accepted_source_fingerprint().is_some());
    assert!(accepted.server_status.as_ref().unwrap().integrity_accepted);
    assert!(transport.completions >= 1);
    assert!(!transport.uploaded.is_empty());

    // Scheduler is idempotent on an accepted entry.
    let again = spool.resume_step(&identity, &mut transport).unwrap();
    assert_eq!(again.entry.state, CaptureState::Accepted);

    spool.acknowledge_accepted(&identity).unwrap();
    assert!(spool.entries().unwrap().is_empty());

    RouteOutcome {
        metadata,
        manifest,
        native_streams,
    }
}

fn expanded(spool_capture: &Path, manifest: &CaptureManifest, stream_id: &str) -> Vec<u8> {
    let stream = manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == stream_id)
        .unwrap_or_else(|| panic!("missing stream {stream_id}"));
    let mut bytes = Vec::new();
    for chunk in &stream.chunks {
        let file = fs::File::open(
            spool_capture.join(format!("chunk-{}-{:05}.gz", stream.stream_id, chunk.index)),
        )
        .unwrap();
        GzDecoder::new(file).read_to_end(&mut bytes).unwrap();
    }
    bytes
}

fn native_contains(haystack: &[u8], needle: impl AsRef<[u8]>) -> bool {
    let needle = needle.as_ref();
    !needle.is_empty()
        && haystack
            .windows(needle.len())
            .any(|window| window == needle)
}

/// Typed SQLite native cells encode text and blobs as base64.
fn native_contains_sqlite(haystack: &[u8], needle: &str) -> bool {
    native_contains(haystack, STANDARD.encode(needle))
}

/// Scan decoded SQLite cell payloads inside `antiburn-sqlite-native` records.
fn native_sqlite_cell_contains(haystack: &[u8], needle: &str) -> bool {
    let text = String::from_utf8_lossy(haystack);
    text.lines().any(|line| {
        let Ok(record) = serde_json::from_str::<serde_json::Value>(line) else {
            return false;
        };
        record
            .get("base64")
            .and_then(|value| value.as_str())
            .and_then(|encoded| STANDARD.decode(encoded).ok())
            .is_some_and(|decoded| native_contains(&decoded, needle.as_bytes()))
    })
}

/// Shared assertions: no native title is promoted; no title proves ownership.
fn check_metadata(
    outcome: &RouteOutcome,
    agent: &str,
    source_format: &str,
    native_session_id: &str,
    relationship_kind: &str,
) {
    let metadata = &outcome.metadata;
    assert_eq!(metadata["version"], 1);
    assert_eq!(metadata["agent"], agent);
    assert_eq!(metadata["source_format"], source_format);
    assert_eq!(metadata["native_session_id"], native_session_id);
    assert!(metadata["native_agent_id"].is_null());
    assert_eq!(metadata["history_completeness"], "unknown");
    assert_eq!(metadata["relationship"]["kind"], relationship_kind);
    assert_eq!(metadata["sections"], serde_json::json!({}));

    // Native titles stay in native source bytes; CaptureMetadata has no title.
    let object = metadata.as_object().unwrap();
    for key in [
        "title",
        "native_title",
        "name",
        "summary",
        "slug",
        "label",
        "display_name",
    ] {
        assert!(!object.contains_key(key), "unexpected metadata key {key}");
    }

    // Generated metadata stream is last; ordered independent native streams first.
    let streams = &outcome.manifest.streams;
    assert_eq!(streams.last().unwrap().stream_id, "capture-metadata");
    assert_eq!(streams.last().unwrap().role, "capture_metadata");
    assert_eq!(
        streams.last().unwrap().schema,
        "antiburn-capture-metadata-v1"
    );
}

// ---------------------------------------------------------------------------
// Route 1: Claude JSONL
// ---------------------------------------------------------------------------

#[test]
fn claude_jsonl_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let claude_root = tree.materialize(CaptureSourceKind::ClaudeJsonl);
    let candidates = discover_claude(&claude_root, &Limits::default()).unwrap();
    let root = candidates
        .iter()
        .find(|candidate| candidate.native_session_id() == "synthetic-main-session")
        .expect("root session discovered")
        .clone();
    assert_eq!(root.source_kind(), CaptureSourceKind::ClaudeJsonl);
    // Native title record never proves ownership; recorded CWD does folder selection.
    assert_eq!(
        root.project_evidence().unwrap().project_path(),
        Some(tree.project.as_path())
    );

    let outcome = run_route(
        &tree,
        root,
        CaptureSourceKind::ClaudeJsonl,
        "capture-claude",
    );
    check_metadata(
        &outcome,
        "claude-code",
        "ClaudeJsonl",
        "synthetic-main-session",
        "unknown",
    );
    assert!(
        outcome.metadata["owned_version_complete"]
            .as_bool()
            .unwrap()
    );
    assert!(outcome.metadata["version_scan_complete"].as_bool().unwrap());
    assert_eq!(outcome.metadata["source_agent_version"], "2.1.309");

    let transcript = outcome
        .manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == "transcript")
        .unwrap();
    assert_eq!(transcript.role, "native_transcript");
    assert_eq!(transcript.schema, "claude-jsonl");
    assert_eq!(
        outcome.native_streams,
        fs::read(claude_root.join("synthetic-main-session.jsonl")).unwrap()
    );
    // Native `summary` title record retained in exact native bytes.
    assert!(native_contains(
        &outcome.native_streams,
        "Synthetic native session title"
    ));
    // `__SYNTHETIC_PROJECT__` token fully substituted; no placeholder leaks.
    assert!(!native_contains(&outcome.native_streams, PROJECT_TOKEN));
}

#[test]
fn claude_child_transcript_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let claude_root = tree.materialize(CaptureSourceKind::ClaudeJsonl);
    let candidates = discover_claude(&claude_root, &Limits::default()).unwrap();
    let child = candidates
        .iter()
        .find(|candidate| candidate.native_agent_id() == Some("synthetic-worker"))
        .expect("independent child discovered")
        .clone();
    assert_eq!(child.source_kind(), CaptureSourceKind::ClaudeJsonl);
    assert_eq!(child.native_session_id(), "synthetic-main-session");

    let candidate = child.in_source_scope(SCOPE).unwrap();
    let admitted = tree.selection().admit(&candidate).unwrap().unwrap();
    let identity = CaptureIdentity {
        capture_id: "capture-claude-child".into(),
        account_id: "synthetic-account".into(),
        destination_id: "synthetic-destination".into(),
        source_id: admitted.source_id().into(),
    };
    let spool_path = tree.root.join("spool-claude-child");
    let mut spool = Spool::open(&spool_path, Limits::default()).unwrap();
    let mut transport = SyntheticTransport::default();
    let queued = spool
        .capture(
            identity.clone(),
            &admitted,
            MetadataSections::new(),
            &mut transport,
        )
        .unwrap();
    let manifest = queued.manifest.clone().unwrap();

    let metadata_bytes = expanded(
        &spool_path.join(&identity.capture_id),
        &manifest,
        "capture-metadata",
    );
    let metadata: serde_json::Value = serde_json::from_slice(&metadata_bytes).unwrap();
    assert_eq!(metadata["agent"], "claude-code");
    assert_eq!(metadata["source_format"], "ClaudeJsonl");
    assert_eq!(metadata["native_session_id"], "synthetic-main-session");
    assert_eq!(metadata["native_agent_id"], "synthetic-worker");
    // Child is independent; no title or companion proves lineage beyond `child`.
    assert_eq!(metadata["relationship"]["kind"], "child");
    assert_eq!(
        metadata["relationship"]["proof"],
        "claude-subagents-layout-v1"
    );
    assert!(!metadata.as_object().unwrap().contains_key("title"));

    // Same-stem companion is captured as its own native stream.
    let companion = manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == "native-companion")
        .expect("owned companion stream");
    assert_eq!(companion.role, "native_companion");
    assert_eq!(companion.schema, "claude-agent-meta-json");
    let companion_bytes = expanded(
        &spool_path.join(&identity.capture_id),
        &manifest,
        "native-companion",
    );
    assert!(native_contains(&companion_bytes, "syntheticExtension"));

    let accepted = resume_until_accepted(&mut spool, &identity, &mut transport);
    assert_eq!(accepted.state, CaptureState::Accepted);
    spool.acknowledge_accepted(&identity).unwrap();
}

// ---------------------------------------------------------------------------
// Route 2: Codex rollout JSONL
// ---------------------------------------------------------------------------

#[test]
fn codex_jsonl_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let sessions = tree.materialize(CaptureSourceKind::CodexJsonl);
    let rollout = sessions
        .join("2026/01/01/rollout-2026-01-01T00-00-00-019b76da-a801-7000-8000-000000000002.jsonl");
    assert!(rollout.is_file());
    let candidate = reopen_codex(
        &rollout,
        "019b76da-a801-7000-8000-000000000002",
        &Limits::default(),
    )
    .unwrap();
    assert_eq!(candidate.source_kind(), CaptureSourceKind::CodexJsonl);

    let outcome = run_route(
        &tree,
        candidate,
        CaptureSourceKind::CodexJsonl,
        "capture-codex",
    );
    check_metadata(
        &outcome,
        "codex",
        "CodexJsonl",
        "019b76da-a801-7000-8000-000000000002",
        "unknown",
    );

    let transcript = outcome
        .manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == "transcript")
        .unwrap();
    assert_eq!(transcript.role, "native_transcript");
    assert_eq!(transcript.schema, "codex-jsonl");
    assert_eq!(outcome.native_streams, fs::read(rollout).unwrap());
    assert_eq!(
        outcome.manifest.streams.len(),
        2,
        "transcript + metadata only"
    );
    // Codex reports owned `cli_version` observation but leaves source version null.
    assert_eq!(outcome.metadata["version_scan_complete"], false);
    assert_eq!(outcome.metadata["owned_version_complete"], false);
    let observations = outcome.metadata["version_observations"].as_array().unwrap();
    assert_eq!(observations.len(), 1);
    assert_eq!(observations[0]["version"], "0.0.0-synthetic");
    assert_eq!(observations[0]["ownership"], "owned");
    // Codex has no native rollout title; no title is promoted to metadata.
}

// ---------------------------------------------------------------------------
// Route 3: Pi session JSONL
// ---------------------------------------------------------------------------

#[test]
fn pi_jsonl_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let pi_dir = tree.materialize(CaptureSourceKind::PiJsonl);
    let session = pi_dir.join("2026-01-01T00-00-00-000Z_synthetic-pi-session.jsonl");
    assert!(session.is_file());
    let candidate = reopen_pi(&session, "synthetic-pi-session", &Limits::default()).unwrap();
    assert_eq!(candidate.source_kind(), CaptureSourceKind::PiJsonl);

    let outcome = run_route(&tree, candidate, CaptureSourceKind::PiJsonl, "capture-pi");
    check_metadata(&outcome, "pi", "PiJsonl", "synthetic-pi-session", "unknown");

    let transcript = outcome
        .manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == "transcript")
        .unwrap();
    assert_eq!(transcript.role, "native_transcript");
    assert_eq!(transcript.schema, "pi-jsonl");
    assert_eq!(outcome.native_streams, fs::read(session).unwrap());
    assert_eq!(
        outcome.manifest.streams.len(),
        2,
        "transcript + metadata only"
    );
    assert_eq!(outcome.metadata["version_scan_complete"], false);
    assert_eq!(outcome.metadata["owned_version_complete"], false);
    assert_eq!(
        outcome.metadata["version_observations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // Native `session_info.name` title retained in native bytes; not promoted.
    assert!(native_contains(
        &outcome.native_streams,
        "Synthetic native title"
    ));
    // Recorded `parentSession`-style references never assign workers or lineage.
    assert!(!native_contains(&outcome.native_streams, PROJECT_TOKEN));
}

#[test]
fn pi_parallel_worker_reaches_a_receipt_before_its_parent() {
    use serde_json::json;
    use sha2::{Digest, Sha256};
    let tree = SyntheticTree::new();
    let parent = tree.root.join("time_parent.jsonl");
    let child = parent.with_extension("").join("run/run-0/session.jsonl");
    fs::create_dir_all(child.parent().unwrap()).unwrap();
    let header = json!({"type":"session","version":3,"id":"parent","cwd":tree.project});
    let launch = json!({"type":"message","id":"launch","parentId":null,
        "message":{"role":"assistant","content":[{"type":"toolCall","id":"call","name":"subagent"}]}});
    let result = json!({"type":"message","id":"result","parentId":"launch",
    "message":{"role":"toolResult","toolName":"subagent","toolCallId":"call",
    "details":{"runId":"batch","results":[
        {"runId":"other","index":0,"sessionFile":"sibling"},
        {"runId":"run","index":0,"sessionFile":child}
    ]}}});
    fs::write(&parent, format!("{header}\n{launch}\n{result}\n")).unwrap();
    let worker = json!({"type":"session","version":3,"id":"child","cwd":tree.project,"parentSession":parent});
    let owned = json!({"type":"message","id":"owned","parentId":null,"timestamp":"2026-01-01T00:00:00Z",
        "message":{"role":"user","content":"child"}});
    fs::write(&child, format!("{worker}\n{owned}\n")).unwrap();
    let limits = Limits::default();
    let root = reopen_pi(&parent, "parent", &limits).unwrap();
    let source = Candidate::reopen_pi_child(&child, "child", &root, &limits).unwrap();
    let outcome = run_route(&tree, source, CaptureSourceKind::PiJsonl, "capture-worker");
    assert_eq!(outcome.native_streams, fs::read(&child).unwrap());
    assert_eq!(
        outcome.metadata["relationship"],
        json!({
            "kind":"child","parent_source_id":format!("{SCOPE}/pi/parent"),"proof":"pi-subagents-v1"
        })
    );
    let sha256 = |bytes: &[u8]| {
        Sha256::digest(bytes)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>()
    };
    let digest = sha256(child.to_str().unwrap().as_bytes());
    assert_eq!(
        outcome.metadata["sections"]["pi.subagent"]["data"],
        json!({
            "launch_entry_id":"launch","result_entry_id":"result","run_id":"run",
            "inherited_entries":0,"session_file_sha256":digest
        })
    );
    // An append keeps the delegation but binds new evidence to the full file.
    let mut previous = outcome;
    for (id, predecessor) in [("second", "owned"), ("third", "second")] {
        let entry = json!({"type":"message","id":id,"parentId":predecessor,
            "timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":id}});
        let mut expected = previous.native_streams.clone();
        let appended = format!("{entry}\r\n");
        expected.extend_from_slice(appended.as_bytes());
        use std::io::Write;
        fs::OpenOptions::new()
            .append(true)
            .open(&child)
            .unwrap()
            .write_all(appended.as_bytes())
            .unwrap();
        let source = Candidate::reopen_pi_child(&child, "child", &root, &limits).unwrap();
        let next = run_route(
            &tree,
            source,
            CaptureSourceKind::PiJsonl,
            &format!("capture-{id}"),
        );
        assert_eq!(next.native_streams, expected);
        assert_eq!(fs::read(&child).unwrap(), expected);
        assert_eq!(
            next.manifest.identity.source_id,
            previous.manifest.identity.source_id
        );
        assert_eq!(
            next.metadata["relationship"],
            previous.metadata["relationship"]
        );
        let before = &previous.metadata["sections"]["pi.subagent"];
        let after = &next.metadata["sections"]["pi.subagent"];
        assert_eq!(before["data"], after["data"]);
        assert_eq!(before["observation"], after["observation"]);
        assert_ne!(before["evidence"], after["evidence"]);
        assert_eq!(after["evidence"][0]["expanded_sha256"], sha256(&expected));
        assert_ne!(
            next.manifest.metadata_fingerprint,
            previous.manifest.metadata_fingerprint
        );
        previous = next;
    }
}

// ---------------------------------------------------------------------------
// Route 4: OpenCode SQLite V2
// ---------------------------------------------------------------------------

#[test]
fn opencode_sqlite_v2_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let database = tree.materialize(CaptureSourceKind::OpenCodeSqliteV2);
    fs::create_dir(tree.root.join("project-other")).unwrap();

    let candidates = discover_opencode(&database, &Limits::default()).unwrap();
    let parent = candidates
        .iter()
        .find(|candidate| candidate.native_session_id() == "synthetic-opencode-parent")
        .expect("the parent is a separate source");
    assert!(tree.selection().admit(parent).unwrap().is_none());
    let scoped_parent = parent.clone().in_source_scope(SCOPE).unwrap();
    let candidate = candidates
        .iter()
        .find(|candidate| candidate.native_session_id() == "synthetic-opencode-session")
        .expect("session discovered")
        .clone();
    assert_eq!(candidate.source_kind(), CaptureSourceKind::OpenCodeSqliteV2);

    let outcome = run_route(
        &tree,
        candidate,
        CaptureSourceKind::OpenCodeSqliteV2,
        "capture-opencode",
    );
    check_metadata(
        &outcome,
        "opencode",
        "OpenCodeSqliteV2",
        "synthetic-opencode-session",
        "child",
    );
    assert_eq!(
        outcome.metadata["relationship"],
        serde_json::json!({
            "kind": "child",
            "parent_source_id": scoped_parent.source_id(),
            "proof": "opencode-session-v2-parent",
        })
    );

    let rows = outcome
        .manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == "native-rows")
        .unwrap();
    assert_eq!(rows.role, "native_rows");
    assert_eq!(rows.schema, "antiburn-sqlite-native");
    assert_eq!(
        outcome.manifest.streams.len(),
        2,
        "native rows + metadata only"
    );
    assert_eq!(outcome.metadata["version_scan_complete"], false);
    assert_eq!(outcome.metadata["owned_version_complete"], false);
    assert_eq!(
        outcome.metadata["version_observations"]
            .as_array()
            .unwrap()
            .len(),
        0
    );
    // Native `session_v2.title` cell retained in typed native rows; not metadata.
    assert!(native_contains_sqlite(
        &outcome.native_streams,
        "Synthetic native title"
    ));
    // Persona in `session_v2.agent` is not native agent identity.
    assert!(native_contains_sqlite(
        &outcome.native_streams,
        "synthetic-persona"
    ));
    let (encoding, tables) = decode(&outcome.native_streams).unwrap();
    assert_eq!(encoding, "UTF-8");
    assert_eq!(
        tables
            .iter()
            .map(|table| table.name.as_str())
            .collect::<Vec<_>>(),
        [
            "session_v2",
            "session_message",
            "session_part",
            "event_sequence",
            "event",
            "session_inbox",
            "blob_ref",
            "blob"
        ]
    );
    let [
        session,
        messages,
        parts,
        sequences,
        events,
        inbox,
        blob_ref,
        blob,
    ] = tables.as_slice()
    else {
        panic!("capture did not contain the selected tables");
    };
    assert_eq!(session.rows.len(), 1);
    assert_eq!(messages.rows.len(), 2);
    assert!(!native_sqlite_cell_contains(
        &outcome.native_streams,
        "Unapproved parent content."
    ));
    let connection = rusqlite::Connection::open(&database).unwrap();
    for (column, count) in [("tokens_input", 19), ("tokens_cache_write", 0)] {
        let index = session
            .columns
            .iter()
            .position(|c| c.name == column)
            .unwrap();
        assert_eq!(session.rows[0][index], NativeCell::Integer(count));
    }
    assert_eq!(parts.rows.len(), 1);
    assert_eq!(sequences.rows.len(), 1);
    assert_eq!(events.rows.len(), 2);
    for (row, query) in [
        (
            &messages.rows[1],
            "SELECT data FROM session_message WHERE id='synthetic-msg-2'",
        ),
        (
            &parts.rows[0],
            "SELECT data FROM session_part WHERE message_id='synthetic-msg-2'",
        ),
        (
            &events.rows[0],
            "SELECT data FROM event WHERE id='synthetic-step'",
        ),
        (
            &events.rows[1],
            "SELECT data FROM event WHERE id='synthetic-generation'",
        ),
    ] {
        let data: String = connection.query_row(query, [], |row| row.get(0)).unwrap();
        assert_eq!(row.last(), Some(&NativeCell::Text(data.into_bytes())));
    }
    assert_eq!(
        session.columns,
        observable_columns(&connection, "session_v2")
    );
    assert_eq!(session.columns.last().unwrap().name, "time_busy");
    assert_eq!(session.rows[0].last(), Some(&NativeCell::Integer(43)));
    assert_eq!(
        inbox.columns,
        observable_columns(&connection, "session_inbox")
    );
    assert_eq!(inbox.columns.last().unwrap().name, "wake_on_restart");
    assert_eq!(inbox.rows.len(), 2);
    assert_eq!(inbox.rows[0].last(), Some(&NativeCell::Integer(0)));
    assert_eq!(inbox.rows[1].last(), Some(&NativeCell::Integer(1)));
    assert_eq!(blob_ref.rows.len(), 1);
    assert_eq!(
        blob_ref.rows[0][1],
        NativeCell::Text(b"synthetic-msg-1".to_vec())
    );
    assert_eq!(blob.rows.len(), 1);
    assert_eq!(blob.rows[0][5], NativeCell::Blob(b"abc".to_vec()));
}

// ---------------------------------------------------------------------------
// Route 5: Cursor IDE composer
// ---------------------------------------------------------------------------

#[test]
fn cursor_ide_composer_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let workspace = tree.materialize(CaptureSourceKind::CursorIdeComposer);

    let page = discover_cursor_ide_page(&workspace, None, &Limits::default()).unwrap();
    let candidate = page
        .candidates
        .iter()
        .find(|candidate| candidate.native_session_id() == "synthetic-ide-composer")
        .expect("composer discovered")
        .clone();
    assert_eq!(
        candidate.source_kind(),
        CaptureSourceKind::CursorIdeComposer
    );

    let outcome = run_route(
        &tree,
        candidate,
        CaptureSourceKind::CursorIdeComposer,
        "capture-cursor-ide",
    );
    check_metadata(
        &outcome,
        "cursor",
        "CursorIdeComposer",
        "synthetic-ide-composer",
        "unknown",
    );

    let rows = outcome
        .manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == "cursor-ide-rows")
        .unwrap();
    assert_eq!(rows.role, "native_rows");
    assert_eq!(rows.schema, "antiburn-sqlite-native");
    assert_eq!(
        outcome.manifest.streams.len(),
        2,
        "native rows + metadata only"
    );
    assert_eq!(outcome.metadata["version_scan_complete"], false);
    assert_eq!(outcome.metadata["owned_version_complete"], false);
    // Native composer `name` retained in native rows; not metadata; no lineage.
    for model in ["synthetic-selection", "synthetic-reply-model"] {
        assert!(native_sqlite_cell_contains(&outcome.native_streams, model));
    }
    assert!(native_sqlite_cell_contains(
        &outcome.native_streams,
        "Synthetic native title"
    ));
    assert!(!native_sqlite_cell_contains(
        &outcome.native_streams,
        "do not capture"
    ));
}

#[test]
fn cursor_desktop_chunked_composer_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let workspace =
        fixtures::materialize_cursor_desktop(Path::new(PACKAGE), &tree.root, &tree.project);
    let page = discover_cursor_ide_page(&workspace, None, &Limits::default()).unwrap();
    let [candidate] = page.candidates.as_slice() else {
        panic!("expected one Cursor Desktop composer");
    };
    assert_eq!(candidate.native_session_id(), CURSOR_DESKTOP_SESSION_ID);
    let outcome = run_route(
        &tree,
        candidate.clone(),
        CaptureSourceKind::CursorIdeComposer,
        "capture-cursor-desktop",
    );
    check_metadata(
        &outcome,
        "cursor",
        "CursorIdeComposer",
        CURSOR_DESKTOP_SESSION_ID,
        "unknown",
    );
    assert!(native_sqlite_cell_contains(
        &outcome.native_streams,
        "Synthetic Desktop reply"
    ));
    assert!(!native_sqlite_cell_contains(
        &outcome.native_streams,
        "do not capture"
    ));
}

// ---------------------------------------------------------------------------
// Route 6: Cursor CLI transcript
// ---------------------------------------------------------------------------

#[test]
fn cursor_cli_agent_jsonl_folder_selected_through_spool() {
    let tree = SyntheticTree::new();
    let transcripts = tree.materialize(CaptureSourceKind::CursorCliAgentJsonl);
    let page = discover_cursor_cli_page(&transcripts, None, &Limits::default()).unwrap();
    let candidate = page
        .candidates
        .iter()
        .find(|candidate| candidate.native_session_id() == CURSOR_CLI_SESSION_ID)
        .expect("CLI session discovered")
        .clone();
    assert_eq!(
        candidate.source_kind(),
        CaptureSourceKind::CursorCliAgentJsonl
    );

    let outcome = run_route(
        &tree,
        candidate,
        CaptureSourceKind::CursorCliAgentJsonl,
        "capture-cursor-cli",
    );
    check_metadata(
        &outcome,
        "cursor",
        "CursorCliAgentJsonl",
        CURSOR_CLI_SESSION_ID,
        "unknown",
    );

    let transcript = outcome
        .manifest
        .streams
        .iter()
        .find(|stream| stream.stream_id == "transcript")
        .unwrap();
    assert_eq!(transcript.role, "native_transcript");
    assert_eq!(transcript.schema, "cursor-cli-jsonl");
    assert_eq!(
        outcome.manifest.streams.len(),
        2,
        "transcript + metadata only"
    );
    assert_eq!(outcome.metadata["version_scan_complete"], false);
    assert_eq!(outcome.metadata["owned_version_complete"], false);
    assert_eq!(
        outcome.native_streams,
        fs::read(Path::new(PACKAGE).join("cursor-cli/synthetic-cli-session.jsonl")).unwrap()
    );
}
