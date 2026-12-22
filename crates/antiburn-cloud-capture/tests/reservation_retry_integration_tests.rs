#![cfg(all(feature = "cloud", unix))]

use antiburn_cloud_capture::*;
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::PermissionsExt,
    path::PathBuf,
    result::Result,
    time::{Duration, SystemTime},
};

#[derive(Default)]
struct Reservation {
    refusal: Option<TransportError>,
    identities: Vec<CaptureIdentity>,
    generation: Option<String>,
    deny_authority_at: Option<PathBuf>,
    exact_request_record: Option<PathBuf>,
    requests: Vec<ReservationRequest>,
    attempt: Option<UploadAttempt>,
    before_reply: Option<Box<dyn FnOnce()>>,
}

impl Transport for Reservation {
    fn take_upload_attempt(&mut self) -> Option<UploadAttempt> {
        self.attempt.take()
    }

    fn reservation_request(
        &self,
        identity: &CaptureIdentity,
        maximum_expanded_bytes: u64,
    ) -> Result<Option<ReservationRequest>, TransportError> {
        Ok(self
            .exact_request_record
            .as_ref()
            .map(|_| ReservationRequest {
                identity: identity.clone(),
                agent: "claude-code".into(),
                source_format: "ClaudeJsonl".into(),
                native_session_id: "session".into(),
                maximum_expanded_bytes,
                membership_generation: Some("synthetic-membership".into()),
            }))
    }

    fn reserve_saved(&mut self, request: &ReservationRequest) -> Result<String, TransportError> {
        let path = self.exact_request_record.as_ref().unwrap();
        let record: QueueEntry = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(record.reservation_request.as_ref(), Some(request));
        self.requests.push(request.clone());
        self.reserve(&request.identity, request.maximum_expanded_bytes)
    }

    fn expected_file_generation(&self) -> Option<&str> {
        self.generation.as_deref()
    }

    fn check_source_authority(&self) -> Result<(), TransportError> {
        let Some(path) = &self.deny_authority_at else {
            return Ok(());
        };
        let saved: QueueEntry = serde_json::from_slice(&fs::read(path).unwrap()).unwrap();
        assert_eq!(saved.state, CaptureState::Preparing);
        assert_eq!(saved.reservation_id.as_deref(), Some("reservation"));
        assert!(saved.manifest.is_none());
        Err(TransportError::Unauthorized)
    }

    fn reserve(&mut self, identity: &CaptureIdentity, _: u64) -> Result<String, TransportError> {
        self.identities.push(identity.clone());
        if let Some(before_reply) = self.before_reply.take() {
            before_reply();
        }
        match self.refusal.take() {
            Some(error) => Err(error),
            None => Ok("reservation".into()),
        }
    }

    fn negotiate(&mut self, _: &str, _: &CaptureManifest) -> Result<UploadPlan, TransportError> {
        panic!("capture must not send a manifest")
    }

    fn status(
        &mut self,
        _: &str,
        _: &CaptureManifest,
        _: &UploadPlan,
    ) -> Result<ServerStatus, TransportError> {
        panic!("capture must not request upload status")
    }

    fn upload_part(
        &mut self,
        _: &str,
        _: &CaptureManifest,
        _: &UploadPlan,
        _: &ChunkKey,
        _: &Chunk,
        _: &mut dyn Read,
    ) -> Result<(), TransportError> {
        panic!("capture must not send chunk bytes")
    }

    fn complete(
        &mut self,
        _: &str,
        _: &CaptureManifest,
        _: &UploadPlan,
    ) -> Result<(), TransportError> {
        panic!("capture must not complete an upload")
    }
}

struct Fixture {
    _directory: tempfile::TempDir,
    spool: Spool,
    path: PathBuf,
    candidate: Candidate,
    identity: CaptureIdentity,
    transport: Reservation,
}

impl Fixture {
    fn new(refusal: Option<TransportError>) -> Self {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let source = base.join("source");
        let project = base.join("project");
        fs::create_dir(&source).unwrap();
        fs::create_dir(&project).unwrap();
        fs::write(
            source.join("session.jsonl"),
            format!(
                "{}\n",
                serde_json::json!({
                    "type":"user", "sessionId":"session", "cwd":project,
                    "message":{"role":"user","content":"synthetic"}
                })
            ),
        )
        .unwrap();
        let candidate = discover_claude(&source, &Limits::default())
            .unwrap()
            .remove(0)
            .in_source_scope("scope")
            .unwrap();
        let candidate = ProjectSelection::new(vec![project])
            .unwrap()
            .admit(&candidate)
            .unwrap()
            .unwrap();
        let identity = CaptureIdentity {
            capture_id: "capture".into(),
            account_id: "account".into(),
            destination_id: "personal".into(),
            source_id: candidate.source_id().into(),
        };
        let path = base.join("spool");
        Self {
            spool: Spool::open(&path, Limits::default()).unwrap(),
            path,
            candidate,
            identity,
            transport: Reservation {
                refusal,
                ..Reservation::default()
            },
            _directory: directory,
        }
    }

    fn capture(&mut self) -> antiburn_cloud_capture::Result<QueueEntry> {
        self.spool.capture(
            self.identity.clone(),
            &self.candidate,
            MetadataSections::new(),
            &mut self.transport,
        )
    }

    fn retry(&mut self) -> antiburn_cloud_capture::Result<QueueEntry> {
        self.spool.retry_reservation(
            self.identity.clone(),
            &self.candidate,
            MetadataSections::new(),
            &mut self.transport,
        )
    }

    fn record(&self) -> PathBuf {
        self.path
            .join(&self.identity.capture_id)
            .join("record.json")
    }
}

// Use the spool writer's real initial record and private file modes. Restore
// the names on disk at the point where the process stops before publication.
fn interrupted_publication(file: &str) -> (Fixture, PathBuf) {
    let mut fixture = Fixture::new(Some(TransportError::Backpressure));
    let published = fixture.record();
    fixture.transport.exact_request_record = Some(published.clone());
    assert!(matches!(
        fixture.capture(),
        Err(Error::Transport(TransportError::Backpressure))
    ));
    let marker = fixture.path.join(".new-capture");
    fs::rename(published.parent().unwrap(), &marker).unwrap();
    let record = marker.join(file);
    if file == "record.next" {
        fs::rename(marker.join("record.json"), &record).unwrap();
    }
    (fixture, record)
}

#[test]
fn restart_releases_an_exact_unpublished_record_before_or_after_its_rename() {
    for (file, legacy) in [
        ("record.next", false),
        ("record.json", false),
        ("record.next", true),
    ] {
        let (mut fixture, record) = interrupted_publication(file);
        drop(fixture.spool);
        if legacy {
            let mut fields: serde_json::Map<String, serde_json::Value> =
                serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
            fields.remove("attempt_retired");
            fields.remove("reservation_request");
            fs::write(&record, serde_json::to_vec(&fields).unwrap()).unwrap();
        }
        fixture.spool = Spool::open(&fixture.path, Limits::default()).unwrap();
        assert!(fixture.spool.is_absent(&fixture.identity).unwrap());
        assert!(!record.parent().unwrap().exists());
        let captured = fixture.capture().unwrap();
        assert_eq!(captured.identity, fixture.identity);
        assert_eq!(captured.state, CaptureState::Queued);
        assert_eq!(fixture.spool.entries().unwrap(), vec![captured]);
    }
}

#[test]
fn restart_keeps_damaged_or_ambiguous_unpublished_records() {
    let (mut fixture, record) = interrupted_publication("record.next");
    let bytes = fs::read(&record).unwrap();
    let template: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
    let mut reserved = template.clone();
    reserved["reservation_id"] = "known-reservation".into();
    let mut missing = template.clone();
    missing.as_object_mut().unwrap().remove("reservation_id");
    let mut missing_flag = template.clone();
    missing_flag
        .as_object_mut()
        .unwrap()
        .remove("attempt_retired");
    let mut rebound = template.clone();
    rebound["identity"]["capture_id"] = "other-capture".into();
    let mut unknown = template;
    unknown["reservation_request"]["unknown_field"] = true.into();
    let mut duplicate = br#"{"state":"preparing","#.to_vec();
    duplicate.extend_from_slice(&bytes[1..]);

    for damaged in [
        bytes[..bytes.len() - 1].to_vec(),
        serde_json::to_vec(&reserved).unwrap(),
        serde_json::to_vec(&missing).unwrap(),
        serde_json::to_vec(&missing_flag).unwrap(),
        serde_json::to_vec(&rebound).unwrap(),
        serde_json::to_vec(&unknown).unwrap(),
        duplicate,
    ] {
        drop(fixture.spool);
        fs::write(&record, &damaged).unwrap();
        fixture.spool = Spool::open(&fixture.path, Limits::default()).unwrap();
        assert!(!fixture.spool.is_absent(&fixture.identity).unwrap());
        assert!(matches!(fixture.capture(), Err(Error::CorruptSpool)));
        assert_eq!(fs::read(&record).unwrap(), damaged);
    }
    assert_eq!(fixture.transport.requests.len(), 1);
}

#[test]
fn other_files_or_sibling_directories_keep_an_unpublished_capture_isolated() {
    for extra in [
        ".new-capture/record.json",
        ".new-capture/chunk-transcript-00000.gz",
        "capture/record.json",
        ".delete-capture/record.json",
    ] {
        let (mut fixture, record) = interrupted_publication("record.next");
        let initial = fs::read(&record).unwrap();
        let other = fixture.path.join(extra);
        let parent = other.parent().unwrap();
        fs::create_dir_all(parent).unwrap();
        fs::set_permissions(parent, fs::Permissions::from_mode(0o700)).unwrap();
        fs::write(&other, b"keep these bytes").unwrap();
        fs::set_permissions(&other, fs::Permissions::from_mode(0o600)).unwrap();
        drop(fixture.spool);

        fixture.spool = Spool::open(&fixture.path, Limits::default()).unwrap();
        assert!(fixture.spool.entries().unwrap().is_empty());
        assert!(!fixture.spool.is_absent(&fixture.identity).unwrap());
        assert!(matches!(fixture.capture(), Err(Error::CorruptSpool)));
        fixture.identity.capture_id = "healthy".into();
        fixture.transport.exact_request_record = Some(fixture.record());
        let healthy = fixture.capture().unwrap();
        assert_eq!(healthy.state, CaptureState::Queued);
        assert_eq!(fixture.spool.entries().unwrap(), vec![healthy]);
        assert_eq!(fs::read(&record).unwrap(), initial);
        assert_eq!(fs::read(&other).unwrap(), b"keep these bytes");
    }
}

#[test]
fn changed_claude_launch_during_reservation_cannot_freeze_a_manifest() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let project = base.join("project");
    fs::create_dir(&project).unwrap();
    let store = base.join("source");
    let children = store.join("session/subagents");
    fs::create_dir_all(&children).unwrap();
    let worker = children.join("agent-worker.jsonl");
    let launch = serde_json::json!({"sessionId":"session","agentId":"worker","type":"assistant","uuid":"launch",
        "message":{"content":[{"type":"tool_use","name":"Agent","id":"call"},
                              {"type":"tool_use","name":"Agent","id":"next"}]}});
    fs::write(&worker, format!("{launch}\n")).unwrap();
    let child = serde_json::json!({"sessionId":"session","agentId":"child","type":"user","uuid":"own",
        "timestamp":"2026-01-01T00:00:10Z","cwd":project,"message":{"content":"synthetic"}});
    fs::write(children.join("agent-child.jsonl"), format!("{child}\n")).unwrap();
    fs::write(
        children.join("agent-child.meta.json"),
        r#"{"toolUseId":"call"}"#,
    )
    .unwrap();
    let limits = Limits::default();
    let source = reopen_claude(&store, "session", Some("child"), &limits)
        .unwrap()
        .in_source_scope("store")
        .unwrap();
    let mut candidate = ProjectSelection::new(vec![project])
        .unwrap()
        .admit(&source)
        .unwrap()
        .unwrap();
    let generation = candidate.capture_version(&limits).unwrap();
    let (_, proof) = candidate.activity_with_proof(&limits).unwrap();
    assert!(
        matches!(proof.relationship(), Relationship::Child {parent_source_id, ..} if parent_source_id.ends_with("/agent-worker"))
    );
    let path = base.join("spool");
    let spool = ConcurrentSpool::open(&path, limits.clone()).unwrap();
    let mut claim = spool
        .claim_export(CaptureIdentity {
            capture_id: "capture".into(),
            account_id: "account".into(),
            destination_id: "personal".into(),
            source_id: candidate.source_id().into(),
        })
        .unwrap();
    claim.require_relationship(proof.clone());
    let mut transport = Reservation {
        exact_request_record: Some(path.join("capture/record.json")),
        before_reply: Some(Box::new(move || fs::remove_file(worker).unwrap())),
        ..Default::default()
    };
    assert!(matches!(
        claim.capture(
            &candidate,
            Some(&generation),
            Default::default(),
            &mut transport,
            || Ok(())
        ),
        Err(Error::SourceChanged)
    ));
    assert_eq!(transport.requests.len(), 1);
    assert_eq!(candidate.capture_version(&limits).unwrap(), generation);
    let saved = claim.entry().unwrap().unwrap();
    assert!(saved.manifest.is_none() && saved.upload_plan.is_none());
    assert!(claim.is_empty_preparation(&saved).unwrap());
    assert_eq!(saved.reservation_id.as_deref(), Some("reservation"));

    let worker = children.join("agent-worker.jsonl");
    fs::write(&worker, format!("{launch}\n")).unwrap();
    // Supply the new generation so only the selected launch can reject it.
    let companion = children.join("agent-child.meta.json");
    fs::write(&companion, r#"{"toolUseId":"next"}"#).unwrap();
    let generation = candidate.capture_version(&limits).unwrap();
    let (_, corrected) = candidate.activity_with_proof(&limits).unwrap();
    assert_eq!(corrected.relationship(), proof.relationship());
    assert_ne!(corrected.digest(), proof.digest());
    let measured = candidate
        .measure_lookup(&limits, Some(&generation))
        .unwrap();
    assert_eq!(measured.relationship_proof().unwrap(), corrected);
    assert!(matches!(
        claim.capture(
            &candidate,
            Some(&generation),
            Default::default(),
            &mut transport,
            || Ok(())
        ),
        Err(Error::SourceChanged)
    ));
    let saved = claim.entry().unwrap().unwrap();
    assert!(claim.is_empty_preparation(&saved).unwrap());
    fs::write(&companion, r#"{"toolUseId":"call"}"#).unwrap();
    let generation = candidate.capture_version(&limits).unwrap();
    let frozen = claim
        .capture(
            &candidate,
            Some(&generation),
            Default::default(),
            &mut transport,
            || Ok(()),
        )
        .unwrap();
    assert!(frozen.manifest.is_some());
    assert_eq!(transport.requests[0], transport.requests[1]);
    assert_eq!(transport.requests[0], transport.requests[2]);
    fs::remove_file(worker).unwrap();
    let retry = claim
        .capture(
            &candidate,
            Some(&generation),
            Default::default(),
            &mut transport,
            || panic!("a frozen retry must not reserve"),
        )
        .unwrap();
    assert_eq!(retry, frozen);
    assert_eq!(transport.requests.len(), 3);
}

#[test]
fn source_authority_refusal_keeps_the_reservation_without_spooling_content() {
    let mut fixture = Fixture::new(None);
    let record = fixture.record();
    fixture.transport.deny_authority_at = Some(record.clone());

    assert!(matches!(
        fixture.capture(),
        Err(Error::Transport(TransportError::Unauthorized))
    ));
    assert_eq!(fixture.transport.identities, vec![fixture.identity.clone()]);
    let entries = fixture.spool.entries().unwrap();
    let [entry] = entries.as_slice() else {
        panic!("expected one saved reservation");
    };
    assert_eq!(entry.identity, fixture.identity);
    assert_eq!(entry.state, CaptureState::Preparing);
    assert_eq!(entry.reservation_id.as_deref(), Some("reservation"));
    assert!(entry.manifest.is_none());
    let files: Vec<_> = fs::read_dir(record.parent().unwrap())
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    assert_eq!(files, [record]);
}

#[test]
fn export_claim_rejects_staged_preparation_before_source_access() {
    let mut fixture = Fixture::new(None);
    let record = fixture.record();
    fixture.transport.exact_request_record = Some(record.clone());
    fixture.transport.deny_authority_at = Some(record.clone());
    assert!(matches!(
        fixture.capture(),
        Err(Error::Transport(TransportError::Unauthorized))
    ));
    let chunk = record.with_file_name("chunk-transcript-00000.gz");
    fs::write(&chunk, b"staged").unwrap();
    fs::set_permissions(&chunk, fs::Permissions::from_mode(0o600)).unwrap();
    drop(fixture.spool);

    let spool = ConcurrentSpool::open(&fixture.path, Limits::default()).unwrap();
    let mut export = spool.claim_export(fixture.identity.clone()).unwrap();
    assert!(matches!(export.entry(), Err(Error::InterruptedCapture)));
    drop(export);
    let mut recovery = spool.claim_saved(fixture.identity).unwrap();
    let entry = recovery.entry().unwrap().unwrap();
    assert_eq!(entry.state, CaptureState::Preparing);
    assert_eq!(entry.reservation_id.as_deref(), Some("reservation"));
    assert_eq!(fs::read(chunk).unwrap(), b"staged");
}

#[test]
fn reconciliation_rejects_a_detached_spool_root_before_reading() {
    let mut fixture = Fixture::new(None);
    assert_eq!(fixture.capture().unwrap().state, CaptureState::Queued);
    drop(fixture.spool);
    let spool = ConcurrentSpool::open(&fixture.path, Limits::default()).unwrap();
    let mut claim = spool.claim_saved(fixture.identity).unwrap();

    fs::rename(&fixture.path, fixture.path.with_file_name("moved-spool")).unwrap();

    assert!(claim.entry().is_err());
    assert!(claim.reconcile_only(&mut fixture.transport).is_err());
}

#[test]
fn expiry_preserves_a_staged_preparation_record_during_a_sweep_and_at_restart() {
    for startup in [false, true] {
        let mut fixture = Fixture::new(None);
        let record = fixture.record();
        let next = record.with_file_name("record.next");
        let deadline = SystemTime::now() + Duration::from_secs(3600);
        fixture.transport.attempt =
            Some(UploadAttempt::new("00000000-0000-4000-8000-000000000012", deadline).unwrap());
        fixture.transport.exact_request_record = Some(record.clone());
        fixture.transport.deny_authority_at = Some(record.clone());
        assert!(matches!(
            fixture.capture(),
            Err(Error::Transport(TransportError::Unauthorized))
        ));
        let mut entry = fixture.spool.entries().unwrap().remove(0);
        assert!(fixture.spool.is_empty_preparation(&entry).unwrap());
        if startup {
            // The attempt expired while Desktop was closed.
            entry.upload_attempt.as_mut().unwrap().expires_at = SystemTime::UNIX_EPOCH;
            fs::write(&record, serde_json::to_vec(&entry).unwrap()).unwrap();
        }
        let before = fs::read(&record).unwrap();
        let staged = b"{\"state\":\"queued\",";
        fs::write(&next, staged).unwrap();
        fs::set_permissions(&next, fs::Permissions::from_mode(0o600)).unwrap();
        if startup {
            drop(fixture.spool);
            fixture.spool = Spool::open(&fixture.path, Limits::default()).unwrap();
        } else {
            fixture.spool.retire_expired_attempts(deadline).unwrap();
        }
        assert!(fixture.spool.entries().unwrap().is_empty());
        assert!(!fixture.spool.is_empty_preparation(&entry).unwrap());
        assert!(fixture.spool.cancel_empty_preparation(&entry).is_err());
        assert!(fixture.retry().is_err());
        assert_eq!(fixture.transport.requests.len(), 1);

        let damaged = fixture.identity.clone();
        fixture.identity.capture_id = "healthy".into();
        fixture.transport.deny_authority_at = None;
        fixture.transport.exact_request_record = Some(fixture.record());
        let healthy = fixture.capture().unwrap();
        drop(fixture.spool);
        fixture.spool = Spool::open(&fixture.path, Limits::default()).unwrap();
        assert_eq!(fixture.spool.entries().unwrap(), vec![healthy]);
        assert!(!fixture.spool.is_absent(&damaged).unwrap());
        assert_eq!(fs::read(&record).unwrap(), before);
        assert_eq!(fs::read(&next).unwrap(), staged);
    }
}

#[test]
fn export_does_not_reuse_a_repaired_cancelled_record() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    assert!(fixture.capture().is_err());
    let record = fixture.record();
    let mut cancelled: QueueEntry = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    cancelled.state = CaptureState::Cancelled;
    fs::write(&record, b"incomplete").unwrap();

    drop(fixture.spool);
    let spool = ConcurrentSpool::open(&fixture.path, Limits::default()).unwrap();
    let mut claim = spool.claim_export(fixture.identity.clone()).unwrap();
    assert!(matches!(claim.entry(), Err(Error::CorruptSpool)));
    fs::write(&record, serde_json::to_vec(&cancelled).unwrap()).unwrap();

    assert!(matches!(claim.entry(), Err(Error::InterruptedCapture)));
    assert!(matches!(
        claim.capture(
            &fixture.candidate,
            None,
            MetadataSections::new(),
            &mut fixture.transport,
            || panic!("cancelled capture must not reserve again"),
        ),
        Err(Error::InterruptedCapture)
    ));
    assert_eq!(fixture.transport.identities, [fixture.identity.clone()]);
    drop(claim);

    let mut recovery = spool.claim_saved(fixture.identity).unwrap();
    assert!(!recovery.is_absent().unwrap());
    assert_eq!(recovery.entry().unwrap(), Some(cancelled));
    recovery.acknowledge_cancelled().unwrap();
    assert!(recovery.is_absent().unwrap());
}

#[test]
fn confirmed_cancellation_recovers_an_exact_write_without_a_reservation() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    let record = fixture.record();
    fixture.transport.exact_request_record = Some(record.clone());
    assert!(fixture.capture().is_err());
    let mut cancelled: QueueEntry = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    assert!(cancelled.reservation_id.is_none());
    cancelled.state = CaptureState::Cancelled;
    let next = record.with_file_name("record.next");
    let mut wrong = cancelled.clone();
    wrong.reservation_id = Some("other-reservation".into());
    fs::write(&next, serde_json::to_vec(&wrong).unwrap()).unwrap();
    fs::set_permissions(&next, fs::Permissions::from_mode(0o600)).unwrap();
    drop(fixture.spool);

    let spool = ConcurrentSpool::open(&fixture.path, Limits::default()).unwrap();
    let mut claim = spool.claim_saved(fixture.identity).unwrap();
    assert!(matches!(
        claim.acknowledge_cancelled(),
        Err(Error::CorruptSpool)
    ));
    assert!(record.exists());
    assert!(next.exists());

    fs::write(&next, serde_json::to_vec(&cancelled).unwrap()).unwrap();
    assert!(matches!(claim.entry(), Err(Error::CorruptSpool)));
    claim.acknowledge_cancelled().unwrap();
    assert!(claim.is_absent().unwrap());
}

#[test]
fn unsent_discard_requires_an_empty_preparation_with_the_same_identity() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    let record = fixture.record();
    fixture.transport.exact_request_record = Some(record.clone());
    assert!(fixture.capture().is_err());
    let preparation: QueueEntry = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    drop(fixture.spool);

    let marker = fixture
        .path
        .join(format!(".delete-{}", fixture.identity.capture_id));
    fs::rename(record.parent().unwrap(), &marker).unwrap();
    let record = marker.join("record.json");
    let spool = ConcurrentSpool::open(&fixture.path, Limits::default()).unwrap();
    let mut wrong = fixture.identity.clone();
    wrong.destination_id = "other-destination".into();
    let wrong = spool.claim_saved(wrong).unwrap();
    assert!(matches!(
        wrong.resume_unsent_preparation_discard(),
        Err(Error::IdentityMismatch)
    ));
    drop(wrong);

    let claim = spool.claim_saved(fixture.identity).unwrap();
    let mut reserved = preparation.clone();
    reserved.reservation_id = Some("reservation".into());
    fs::write(&record, serde_json::to_vec(&reserved).unwrap()).unwrap();
    assert!(matches!(
        claim.resume_unsent_preparation_discard(),
        Err(Error::InterruptedCapture)
    ));
    assert!(record.exists());

    fs::write(&record, serde_json::to_vec(&preparation).unwrap()).unwrap();
    claim.resume_unsent_preparation_discard().unwrap();
    assert!(claim.is_absent().unwrap());
}

#[test]
fn suppressed_preparation_recovery_requires_the_exact_identity_and_held_lock() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    let record = fixture.record();
    fixture.transport.exact_request_record = Some(record.clone());
    assert!(fixture.capture().is_err());
    let saved = fs::read(&record).unwrap();
    let mut cancelled: QueueEntry = serde_json::from_slice(&saved).unwrap();
    cancelled.state = CaptureState::Cancelled;
    let next = record.with_file_name("record.next");
    let staged = serde_json::to_vec(&cancelled).unwrap();
    fs::write(&next, &staged).unwrap();
    fs::set_permissions(&next, fs::Permissions::from_mode(0o600)).unwrap();
    let mut other = fixture.identity.clone();
    other.destination_id = "other-destination".into();
    assert!(matches!(
        fixture.spool.finish_suppressed_preparation(&other),
        Err(Error::IdentityMismatch)
    ));

    fs::remove_file(fixture.path.join("queue.lock")).unwrap();
    let _new_owner = Spool::open(&fixture.path, Limits::default()).unwrap();
    assert!(matches!(
        fixture
            .spool
            .finish_suppressed_preparation(&fixture.identity),
        Err(Error::Busy)
    ));
    assert_eq!(fs::read(record).unwrap(), saved);
    assert_eq!(fs::read(next).unwrap(), staged);
}

#[test]
fn restart_rejects_duplicate_reservation_bounds_without_dispatch() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    let record = fixture.record();
    fixture.transport.exact_request_record = Some(record.clone());
    assert!(matches!(
        fixture.capture(),
        Err(Error::Transport(TransportError::Offline))
    ));
    let original = fs::read_to_string(&record).unwrap();
    let bound = fixture.transport.requests[0].maximum_expanded_bytes;
    let duplicate = original.replace(
        &format!(r#""maximum_expanded_bytes":{bound}"#),
        r#""maximum_expanded_bytes":70000,"maximum_expanded_bytes":80000"#,
    );
    assert_ne!(duplicate, original);
    drop(fixture.spool);
    fs::write(&record, &duplicate).unwrap();

    let mut spool = Spool::open(&fixture.path, Limits::default()).unwrap();
    assert!(spool.entries().unwrap().is_empty());
    assert!(!spool.is_absent(&fixture.identity).unwrap());
    assert!(matches!(
        spool.replay_reservation(&fixture.identity, &mut fixture.transport),
        Err(Error::CorruptSpool)
    ));
    assert_eq!(fixture.transport.requests.len(), 1);
    assert_eq!(fs::read_to_string(record).unwrap(), duplicate);
}

#[test]
fn header_file_append_before_pin_does_not_reserve_under_the_old_observation() {
    let id = "019b76da-a800-7123-8abc-0123456789ab";
    for codex in [true, false] {
        let mut fixture = Fixture::new(None);
        let parent = fixture.path.parent().unwrap();
        let project = parent.join("project");
        let (name, header) = if codex {
            (
                format!("rollout-2026-01-01T00-00-00-{id}.jsonl"),
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {"id": id, "cwd": project, "cli_version": "1.2.3"}
                }),
            )
        } else {
            (
                format!("2026-01-01T00-00-00-000Z_{id}.jsonl"),
                serde_json::json!({"type": "session", "id": id, "cwd": project, "version": 3}),
            )
        };
        let path = parent.join(name);
        fs::write(&path, format!("{header}\n")).unwrap();
        let candidate = if codex {
            reopen_codex(&path, id, &Limits::default())
        } else {
            reopen_pi(&path, id, &Limits::default())
        };
        fixture.candidate = candidate.unwrap().in_source_scope("scope").unwrap();
        fixture.identity.source_id = fixture.candidate.source_id().into();
        fixture.transport.generation =
            Some(file_generation_key(&[fs::metadata(&path).unwrap()]).unwrap());
        fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap()
            .write_all(b"{\"type\":\"synthetic\"}\n")
            .unwrap();
        assert!(matches!(
            fixture.capture(),
            Err(Error::FileGenerationChanged)
        ));
        assert!(fixture.transport.identities.is_empty());
        assert!(fixture.spool.entries().unwrap().is_empty());

        fixture.transport.generation =
            Some(file_generation_key(&[fs::metadata(&path).unwrap()]).unwrap());
        assert_eq!(fixture.capture().unwrap().state, CaptureState::Queued);
        assert_eq!(fixture.transport.identities, vec![fixture.identity]);
    }
}

#[test]
fn reservation_retry_keeps_the_identity_and_entry_after_a_proved_capacity_refusal() {
    let mut fixture = Fixture::new(Some(TransportError::Backpressure));
    assert!(matches!(
        fixture.capture(),
        Err(Error::Transport(TransportError::Backpressure))
    ));
    let before = fixture.spool.entries().unwrap().remove(0);
    assert_eq!(before.state, CaptureState::Preparing);
    assert!(before.reservation_id.is_none());
    let queued = fixture.retry().unwrap();
    assert_eq!(queued.state, CaptureState::Queued);
    assert_eq!(queued.identity, before.identity);
    assert_eq!(
        fixture.transport.identities,
        vec![fixture.identity.clone(), fixture.identity.clone()]
    );
    assert_eq!(fixture.spool.entries().unwrap().len(), 1);
}

#[test]
fn reservation_retry_pin_change_keeps_the_proved_empty_entry_without_reserving() {
    let mut fixture = Fixture::new(Some(TransportError::Backpressure));
    let source = fixture.candidate.source_path().to_owned();
    fixture.transport.generation =
        Some(file_generation_key(&[fs::metadata(&source).unwrap()]).unwrap());
    assert!(matches!(
        fixture.capture(),
        Err(Error::Transport(TransportError::Backpressure))
    ));
    let before = fs::read(fixture.record()).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(source)
        .unwrap()
        .write_all(b"{\"type\":\"synthetic\"}\n")
        .unwrap();

    assert!(matches!(fixture.retry(), Err(Error::FileGenerationChanged)));
    assert_eq!(fixture.transport.identities, vec![fixture.identity.clone()]);
    assert_eq!(fs::read(fixture.record()).unwrap(), before);
}

#[test]
fn ordinary_capture_does_not_infer_retry_permission_from_an_old_empty_record() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    assert!(fixture.capture().is_err());
    let record = fs::read(fixture.record()).unwrap();
    assert_eq!(fixture.capture().unwrap().state, CaptureState::Preparing);
    assert_eq!(fixture.transport.identities.len(), 1);
    assert_eq!(fs::read(fixture.record()).unwrap(), record);
    assert!(matches!(
        fixture
            .spool
            .replay_reservation(&fixture.identity, &mut fixture.transport),
        Err(Error::InterruptedCapture)
    ));
}

#[test]
fn lost_reservation_replays_the_durable_request_after_restart_without_the_source() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    fixture.transport.exact_request_record = Some(fixture.record());
    assert!(matches!(
        fixture.capture(),
        Err(Error::Transport(TransportError::Offline))
    ));
    let request = fixture.transport.requests[0].clone();
    assert!(fixture.spool.entries().unwrap()[0].can_replay_reservation());
    fs::rename(
        fixture.candidate.source_path(),
        fixture.path.parent().unwrap().join("moved-session.jsonl"),
    )
    .unwrap();
    drop(fixture.spool);

    let mut spool = Spool::open(&fixture.path, Limits::default()).unwrap();
    let entry = spool
        .replay_reservation(&fixture.identity, &mut fixture.transport)
        .unwrap();
    assert_eq!(
        fixture.transport.requests,
        vec![request.clone(), request.clone()]
    );
    assert_eq!(entry.reservation_id.as_deref(), Some("reservation"));
    assert_eq!(entry.reservation_request, Some(request));
    assert!(!entry.can_replay_reservation());
    assert!(spool.is_empty_preparation(&entry).unwrap());
}

#[test]
fn interrupted_reservation_reply_write_replays_the_durable_request() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    let record = fixture.record();
    fixture.transport.exact_request_record = Some(record.clone());
    assert!(fixture.capture().is_err());
    let request = fixture.transport.requests[0].clone();
    let mut reply: QueueEntry = serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
    reply.reservation_id = Some("reservation".into());
    let mut partial = serde_json::to_vec(&reply).unwrap();
    partial.pop();
    let temporary = record.with_file_name("record.next");
    fs::write(&temporary, partial).unwrap();
    fs::set_permissions(&temporary, fs::Permissions::from_mode(0o600)).unwrap();
    fs::remove_file(fixture.candidate.source_path()).unwrap();
    drop(fixture.spool);

    let spool = ConcurrentSpool::open(&fixture.path, Limits::default()).unwrap();
    let mut export = spool.claim_export(fixture.identity.clone()).unwrap();
    assert!(matches!(export.entry(), Err(Error::InterruptedCapture)));
    drop(export);
    let mut claim = spool.claim_saved(fixture.identity).unwrap();
    let saved = claim.replay_reservation(&mut fixture.transport).unwrap();
    assert_eq!(saved.reservation_id.as_deref(), Some("reservation"));
    assert_eq!(fixture.transport.requests, [request.clone(), request]);
    assert!(claim.is_empty_preparation(&saved).unwrap());
}

#[test]
fn reservation_replay_does_not_dispatch_after_the_lock_is_replaced() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    fixture.transport.exact_request_record = Some(fixture.record());
    assert!(fixture.capture().is_err());
    let before = fs::read(fixture.record()).unwrap();
    fs::remove_file(fixture.path.join("queue.lock")).unwrap();
    let _new_owner = Spool::open(&fixture.path, Limits::default()).unwrap();

    assert!(matches!(
        fixture
            .spool
            .replay_reservation(&fixture.identity, &mut fixture.transport),
        Err(Error::Busy)
    ));
    assert_eq!(fixture.transport.requests.len(), 1);
    assert_eq!(fs::read(fixture.record()).unwrap(), before);
}

#[test]
fn late_reservation_reply_does_not_overwrite_a_queued_capture() {
    for restore_lock in [false, true] {
        let mut fixture = Fixture::new(Some(TransportError::Offline));
        let record = fixture.record();
        fixture.transport.exact_request_record = Some(record.clone());
        assert!(fixture.capture().is_err());
        let identity = fixture.identity.clone();
        let candidate = fixture.candidate.clone();
        let path = fixture.path.clone();
        let before_reply = move || {
            let lock = path.join("queue.lock");
            let old_lock = path.with_file_name("previous-lock");
            fs::rename(&lock, &old_lock).unwrap();
            let mut replacement = Spool::open(&path, Limits::default()).unwrap();
            let mut transport = Reservation {
                exact_request_record: Some(record),
                ..Reservation::default()
            };
            let queued = replacement
                .retry_reservation(
                    identity,
                    &candidate,
                    MetadataSections::new(),
                    &mut transport,
                )
                .unwrap();
            assert_eq!(queued.state, CaptureState::Queued);
            drop(replacement);
            if restore_lock {
                // The inode check alone cannot detect this intervening owner.
                fs::rename(old_lock, lock).unwrap();
            }
        };
        fixture.transport.before_reply = Some(Box::new(before_reply));

        let result = fixture
            .spool
            .replay_reservation(&fixture.identity, &mut fixture.transport);
        if restore_lock {
            assert!(matches!(result, Err(Error::InterruptedCapture)));
        } else {
            assert!(matches!(result, Err(Error::Busy)));
        }
        assert_eq!(
            fixture.transport.requests,
            vec![fixture.transport.requests[0].clone(); 2]
        );
        drop(fixture.spool);
        let queued = Spool::open(&fixture.path, Limits::default())
            .unwrap()
            .entries()
            .unwrap()
            .remove(0);
        assert_eq!(queued.state, CaptureState::Queued);
        assert_eq!(queued.identity, fixture.identity);
        assert_eq!(
            queued.reservation_request.as_ref(),
            fixture.transport.requests.first()
        );
        assert!(queued.manifest.is_some());
    }
}

#[test]
fn unchanged_source_can_finish_an_empty_reserved_capture_after_restart() {
    let mut fixture = Fixture::new(Some(TransportError::Offline));
    fixture.transport.exact_request_record = Some(fixture.record());
    assert!(fixture.capture().is_err());
    let reserved = fixture
        .spool
        .replay_reservation(&fixture.identity, &mut fixture.transport)
        .unwrap();
    assert!(fixture.spool.is_empty_preparation(&reserved).unwrap());
    drop(fixture.spool);
    fixture.spool = Spool::open(&fixture.path, Limits::default()).unwrap();
    let entry = fixture.retry().unwrap();
    assert_eq!(entry.state, CaptureState::Queued);
    assert_eq!(fixture.transport.requests.len(), 3);
    assert!(
        fixture
            .transport
            .requests
            .iter()
            .all(|request| Some(request) == entry.reservation_request.as_ref())
    );
    assert_eq!(entry.reservation_id, reserved.reservation_id);
    assert!(entry.manifest.is_some());
}

#[test]
fn reservation_retry_refuses_reserved_and_partial_entries_without_changing_saved_bytes() {
    let mut fixture = Fixture::new(None);
    fixture.capture().unwrap();
    let record = fs::read(fixture.record()).unwrap();
    assert!(fixture.retry().is_err());
    assert_eq!(fixture.transport.identities.len(), 1);
    assert_eq!(fs::read(fixture.record()).unwrap(), record);

    let mut reserved: serde_json::Value = serde_json::from_slice(&record).unwrap();
    reserved["state"] = "preparing".into();
    reserved["manifest"] = serde_json::Value::Null;
    fs::write(fixture.record(), serde_json::to_vec(&reserved).unwrap()).unwrap();
    let before = fs::read(fixture.record()).unwrap();
    assert!(fixture.retry().is_err());
    assert_eq!(fixture.transport.identities.len(), 1);
    assert_eq!(fs::read(fixture.record()).unwrap(), before);

    let mut empty = Fixture::new(Some(TransportError::Backpressure));
    assert!(empty.capture().is_err());
    let partial = empty.record().with_file_name("chunk-transcript-0.gz");
    fs::write(&partial, b"synthetic retained bytes").unwrap();
    fs::set_permissions(&partial, fs::Permissions::from_mode(0o600)).unwrap();
    let record = fs::read(empty.record()).unwrap();
    assert!(empty.retry().is_err());
    assert_eq!(empty.transport.identities.len(), 1);
    assert_eq!(fs::read(&partial).unwrap(), b"synthetic retained bytes");
    assert_eq!(fs::read(empty.record()).unwrap(), record);
}

#[test]
fn reservation_retry_refuses_missing_quarantined_or_rebound_entries() {
    let mut fixture = Fixture::new(Some(TransportError::Backpressure));
    assert!(fixture.capture().is_err());
    let record = fs::read(fixture.record()).unwrap();
    let mut other = fixture.identity.clone();
    other.account_id = "another-account".into();
    assert!(matches!(
        fixture.spool.retry_reservation(
            other,
            &fixture.candidate,
            MetadataSections::new(),
            &mut fixture.transport,
        ),
        Err(Error::IdentityMismatch)
    ));
    let mut other_source = fixture.identity.clone();
    other_source.source_id = "scope/another-source".into();
    assert!(matches!(
        fixture.spool.retry_reservation(
            other_source,
            &fixture.candidate,
            MetadataSections::new(),
            &mut fixture.transport,
        ),
        Err(Error::IdentityMismatch)
    ));
    let quarantine = fixture.path.with_file_name("quarantine");
    fs::rename(fixture.record().parent().unwrap(), &quarantine).unwrap();
    assert!(fixture.retry().is_err());
    assert!(!fixture.record().exists());
    assert_eq!(fs::read(quarantine.join("record.json")).unwrap(), record);
    assert_eq!(fixture.transport.identities.len(), 1);
}
