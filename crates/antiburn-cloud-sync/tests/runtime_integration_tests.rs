#![cfg(all(any(unix, windows), feature = "cloud", debug_assertions))]

use antiburn_cloud_capture::{
    BuiltinProvider, Candidate, CaptureIdentity, CaptureProvider, CaptureSourceKind, CaptureState,
    ChunkKey, Error as CaptureError, Limits, ProjectSelection, QueueEntry, SourceLocator,
    SpoolClaim, TransportError,
};
use antiburn_cloud_sync::{
    policy::{PolicyError, PolicyOwner},
    queue::{AcceptedSource, Delivery, DeliveryState, DeliveryStatus, Queue, QueueError, Service},
    runtime::{
        CaptureObservations, DeliveryActivity, Providers, Runtime, RuntimeError, SyncObserver,
    },
    transport::{Authority, HttpTransportFactory, Operation, RequestAuthorization, RequestFence},
};
use async_trait::async_trait;
use std::{
    collections::BTreeSet,
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Notify, Semaphore, watch},
    task::JoinHandle,
};

#[path = "../../../fixtures/cloud/six-routes/materialize.rs"]
mod fixtures;
#[path = "support/loopback.rs"]
mod loopback;
#[cfg(unix)]
#[path = "support/policy_runtime.rs"]
mod policy_runtime;
#[path = "support/upload_recovery.rs"]
mod upload_recovery;

use loopback::{Loopback, Reuse};
use rusqlite::OptionalExtension;

const PACKAGE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/cloud/six-routes/"
);

struct Tree {
    _temp: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
}

impl Tree {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = PathBuf::from(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        #[cfg(windows)]
        antiburn_cloud_capture::windows::PrivateDirectory::open(&root.join("queue")).unwrap();
        Self {
            _temp: temp,
            root,
            project,
        }
    }

    fn materialize(&self, label: &str, format: CaptureSourceKind) -> PathBuf {
        fixtures::materialize(
            Path::new(PACKAGE),
            &self.root.join(label),
            &self.project,
            format,
        )
    }

    fn db_path(&self) -> PathBuf {
        #[cfg(windows)]
        let directory = self.root.join("queue");
        #[cfg(not(windows))]
        let directory = &self.root;
        directory.join("cloud.sqlite")
    }

    fn spool(&self) -> PathBuf {
        self.root.join("spool")
    }

    fn delivery(
        &self,
        service: &Service,
        id: &str,
        order: i64,
        locator: SourceLocator,
    ) -> Delivery {
        let approved_folders = vec![self.project.clone()];
        let limits = Limits::default();
        let candidate = provider(locator.format).reopen(&locator, &limits).unwrap();
        let mut candidate = ProjectSelection::new(approved_folders.clone())
            .unwrap()
            .admit(&candidate)
            .unwrap()
            .unwrap();
        let destination_id = if order % 2 == 0 {
            "synthetic-team"
        } else {
            "synthetic-personal"
        };
        Delivery {
            identity: CaptureIdentity {
                capture_id: id.into(),
                account_id: "synthetic-account".into(),
                destination_id: destination_id.into(),
                source_id: candidate.source_id().into(),
            },
            service: service.clone(),
            membership_generation: (destination_id == "synthetic-team")
                .then(|| "synthetic-membership".into()),
            locator,
            source_version: candidate.capture_version(&limits).unwrap(),
            activity_key: format!("activity-{id}"),
            activity_at_ms: 1_767_225_600_000 + order,
            approval_ids: if destination_id == "synthetic-team" {
                [2, 3].into()
            } else {
                [1].into()
            },
            approved_folders,
            recorded_cwds: None,
            folder_proofs: Vec::new(),
            live_origins: Vec::new(),
            pi_origin_cwd: None,
            pi_origin_revision: None,
        }
    }

    fn pi(&self, service: &Service, id: &str, order: i64) -> Delivery {
        let format = CaptureSourceKind::PiJsonl;
        let directory = self.materialize(id, format);
        self.delivery(
            service,
            id,
            order,
            locator(
                format,
                directory.join("2026-01-01T00-00-00-000Z_synthetic-pi-session.jsonl"),
                "synthetic-pi-session",
                id,
            ),
        )
    }

    async fn open(
        &self,
        queue: Queue,
        service: &Service,
        providers: Providers,
        online: bool,
    ) -> Runtime<HttpTransportFactory> {
        Runtime::open(
            queue,
            self.spool(),
            Limits::default(),
            providers,
            HttpTransportFactory::new(
                service.clone(),
                Arc::new(TestAuthority {
                    online,
                    malformed_manifest_authorized: None,
                }),
            )
            .unwrap(),
        )
        .await
        .unwrap()
    }
}

fn locator(
    format: CaptureSourceKind,
    location: PathBuf,
    native_id: &str,
    scope: &str,
) -> SourceLocator {
    SourceLocator {
        pi_parent_ids: Vec::new(),
        format,
        location,
        native_session_id: native_id.into(),
        native_agent_id: None,
        source_scope_id: scope.into(),
    }
}

fn provider(format: CaptureSourceKind) -> BuiltinProvider {
    BuiltinProvider::new(format, Some(|_, _, _| Ok(())))
}

fn providers() -> Providers {
    use CaptureSourceKind::*;
    [
        ClaudeJsonl,
        CodexJsonl,
        PiJsonl,
        OpenCodeSqliteV2,
        CursorIdeComposer,
        CursorCliAgentJsonl,
    ]
    .into_iter()
    .map(|format| {
        (
            format,
            Arc::new(provider(format)) as Arc<dyn CaptureProvider>,
        )
    })
    .collect()
}

struct TestAuthority {
    online: bool,
    malformed_manifest_authorized: Option<Arc<Notify>>,
}

struct AllowRequest;

impl RequestFence for AllowRequest {
    fn admit(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
        start();
        Ok(())
    }
}

#[async_trait]
impl Authority for TestAuthority {
    fn check_source(&self, _: &Delivery) -> Result<(), TransportError> {
        if self.online {
            Ok(())
        } else {
            Err(TransportError::Unauthorized)
        }
    }

    fn observe_capture(&self, delivery: &Delivery, candidate: &Candidate) -> CaptureObservations {
        CaptureObservations {
            sections: self.capture_sections(delivery, candidate),
            retry_checkout: delivery.identity.capture_id == "review",
        }
    }

    fn capture_sections(
        &self,
        delivery: &Delivery,
        candidate: &Candidate,
    ) -> antiburn_cloud_capture::MetadataSections {
        if delivery.selected_title_fingerprint().is_some() {
            return observed_title(delivery, candidate)
                .map(|section| {
                    [(antiburn_cloud_capture::title::SECTION_KEY.into(), section)].into()
                })
                .unwrap_or_default();
        }
        if delivery.identity.capture_id != "finalize"
            && !delivery.activity_key.contains(":checkout-v")
        {
            return Default::default();
        }
        use serde_json::json;
        use sha2::{Digest, Sha256};

        let Some(commit) = candidate
            .admitted_project_paths()
            .iter()
            .find_map(|cwd| fs::read_to_string(cwd.join("synthetic-head")).ok())
        else {
            return Default::default();
        };
        let data = json!({ "commit": commit, "kind": "checkout" });
        let digest: String = Sha256::digest(serde_json::to_vec(&data).unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();
        [(
            "antiburn.git-checkout".into(),
            serde_json::from_value(json!({
                "schema": "antiburn.git-checkout.v1",
                "producer": { "name": "synthetic-desktop", "version": "1.0.0" },
                "observation": { "kind": "observed_at", "unix_millis": 1767225600000i64 },
                "evidence": [
                    { "kind": "local_observation", "method": "git-checkout", "data_sha256": digest }
                ],
                "data": data
            }))
            .unwrap(),
        )]
        .into()
    }

    async fn authorize(
        &self,
        delivery: &Delivery,
        operation: Operation,
    ) -> Result<RequestAuthorization, TransportError> {
        self.check_source(delivery)?;
        assert_eq!(delivery.identity.account_id, "synthetic-account");
        if delivery.activity_key.starts_with("activity-v1:") {
            assert!(!delivery.approval_ids.is_empty());
        } else if delivery.identity.destination_id == "synthetic-team" {
            assert_eq!(delivery.approval_ids, [2, 3].into());
        } else {
            assert_eq!(delivery.approval_ids, [1].into());
        }
        let bearer = match (operation, &self.malformed_manifest_authorized) {
            (Operation::Manifest, Some(authorized)) => {
                authorized.notify_one();
                "synthetic-access\n"
            }
            _ => "synthetic-access",
        };
        Ok(RequestAuthorization::new(bearer.into(), AllowRequest))
    }

    fn authorize_upload_target(
        &self,
        delivery: &Delivery,
        origin: &str,
        path: &str,
    ) -> Result<(), TransportError> {
        if origin == delivery.service.resource && path.starts_with("/parts/") {
            Ok(())
        } else {
            Err(TransportError::Unauthorized)
        }
    }
}

fn observed_title(
    delivery: &Delivery,
    candidate: &Candidate,
) -> Option<antiburn_cloud_capture::MetadataSection> {
    let (root, home) = match delivery.locator.format {
        CaptureSourceKind::CodexJsonl => {
            let root = delivery
                .locator
                .location
                .ancestors()
                .find(|p| p.ends_with("sessions"))?;
            let identity = *candidate.store_identities(root).ok()?.first()?;
            let home = antiburn_cloud_capture::title::CodexTitleHome::admit(root, identity).ok()?;
            (root, Some(home))
        }
        CaptureSourceKind::CursorCliAgentJsonl => (delivery.locator.location.as_path(), None),
        _ => return None,
    };
    candidate.observe_title(
        root,
        home.as_ref(),
        &Limits::default(),
        &|_| true,
        "1.0.0",
        1_767_225_600_000,
    )
}

#[derive(Clone)]
struct SignOutFence {
    signed_in: Arc<Mutex<bool>>,
    denied: Arc<AtomicBool>,
}

impl RequestFence for SignOutFence {
    fn admit(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
        let signed_in = self
            .signed_in
            .try_lock()
            .map_err(|_| TransportError::Offline)?;
        if !*signed_in {
            self.denied.store(true, Ordering::Release);
            return Err(TransportError::Unauthorized);
        }
        start();
        Ok(())
    }
}

struct SignOutAuthority {
    sign_out_before: Operation,
    fence: SignOutFence,
    authorization_gate: Option<(Arc<Semaphore>, Arc<Semaphore>)>,
}

#[async_trait]
impl Authority for SignOutAuthority {
    fn check_source(&self, _: &Delivery) -> Result<(), TransportError> {
        Ok(())
    }

    async fn authorize(
        &self,
        _: &Delivery,
        operation: Operation,
    ) -> Result<RequestAuthorization, TransportError> {
        if self.sign_out_before == operation
            && let Some((entered, resume)) = &self.authorization_gate
        {
            entered.add_permits(1);
            resume.acquire().await.unwrap().forget();
        }
        let mut signed_in = self.fence.signed_in.lock().unwrap();
        if !*signed_in {
            return Err(TransportError::Unauthorized);
        }
        let authorization =
            RequestAuthorization::new("synthetic-access".into(), self.fence.clone());
        if operation != Operation::Put && self.sign_out_before == operation {
            *signed_in = false;
        }
        Ok(authorization)
    }

    fn authorize_upload_target(
        &self,
        delivery: &Delivery,
        origin: &str,
        path: &str,
    ) -> Result<(), TransportError> {
        TestAuthority {
            online: true,
            malformed_manifest_authorized: None,
        }
        .authorize_upload_target(delivery, origin, path)?;
        if self.sign_out_before == Operation::Put {
            *self.fence.signed_in.lock().unwrap() = false;
        }
        Ok(())
    }
}

fn start(
    runtime: Runtime<HttpTransportFactory>,
) -> (watch::Sender<bool>, JoinHandle<Result<(), RuntimeError>>) {
    let (stop, receiver) = watch::channel(false);
    (stop, tokio::spawn(runtime.run(receiver)))
}

async fn until(mut ready: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(30), async {
        while !ready().await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker did not reach the expected state");
}

async fn until_checked(server: &Loopback, mut ready: impl AsyncFnMut() -> bool) {
    until(async || {
        server.check();
        ready().await
    })
    .await;
}

// Windows can briefly report unavailable storage while a worker uses the queue.
// Retry live reads only. A persistent error must still fail the test.
async fn read_live_queue<T, E: std::fmt::Debug + PartialEq>(
    mut read: impl AsyncFnMut() -> Result<T, E>,
    unavailable: E,
) -> T {
    if cfg!(windows) {
        for _ in 0..3 {
            match read().await {
                Err(error) if error == unavailable => {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
                result => return result.unwrap(),
            }
        }
    }
    read().await.unwrap()
}

async fn live_delivery_status(queue: &Queue, id: &str) -> Option<DeliveryStatus> {
    read_live_queue(async || queue.status(id).await, QueueError::Unavailable).await
}

async fn released(queue: &Queue, id: &str) -> bool {
    live_delivery_status(queue, id)
        .await
        .is_some_and(|status| status.spool_released)
}

/// Compare the durable receipt with the PUT bodies the server actually read.
async fn assert_transfer(queue: &Queue, server: &Loopback, id: &str, uploads: &[ChunkKey]) {
    until_checked(server, async || released(queue, id).await).await;
    let receipt = live_delivery_status(queue, id)
        .await
        .unwrap()
        .receipt
        .unwrap();
    let state = server.state.lock().unwrap();
    let manifest = state.manifest(id);
    assert!(receipt.status.integrity_accepted);
    assert_eq!(receipt.status.identity, manifest.identity);
    assert_eq!(receipt.status.manifest_sha256, manifest.sha256().unwrap());
    let total: u64 = manifest
        .chunks()
        .map(|(_, chunk)| chunk.compressed_bytes)
        .sum();
    let required: u64 = uploads
        .iter()
        .map(|key| manifest.chunk(key).unwrap().compressed_bytes)
        .sum();
    assert_eq!(receipt.required_bytes, required);
    assert_eq!(receipt.confirmed_bytes, required);
    assert_eq!(receipt.reused_bytes, total - required);
    assert_eq!(
        state.put_bytes.get(id).copied().unwrap_or_default(),
        required
    );
    assert_eq!(
        state
            .put_order
            .iter()
            .filter(|capture| *capture == id)
            .count(),
        uploads.len()
    );
    assert_eq!(receipt.status.uploaded_parts.len(), uploads.len());
    for key in uploads {
        assert!(receipt.status.uploaded_parts.iter().any(|part| {
            part.key == *key
                && part.compressed_sha256 == manifest.chunk(key).unwrap().compressed_sha256
        }));
    }
}

fn chunk(stream: &str, index: u32) -> ChunkKey {
    ChunkKey {
        stream_id: stream.into(),
        index,
    }
}

#[tokio::test]
async fn opencode_reuses_matching_chunks_after_append_and_checks_earlier_inserts() {
    use antiburn_cloud_capture::activity::ActivityEvidence;

    let tree = Arc::new(Tree::new());
    let server = Loopback::start().await;
    server.state.lock().unwrap().limit = Some(32 * 1024 * 1024);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    let source = {
        let tree = tree.clone();
        tokio::task::spawn_blocking(move || {
            let format = CaptureSourceKind::OpenCodeSqliteV2;
            let path = tree.materialize("incremental", format);
            let database = rusqlite::Connection::open(&path).unwrap();
            // Leave ordinal 1 open for a later insert before the two full chunks.
            database.execute_batch(
                "PRAGMA journal_mode=WAL;
                 WITH RECURSIVE parts(n) AS (VALUES(2) UNION ALL SELECT n+1 FROM parts WHERE n < 201)
                 INSERT INTO session_part
                 SELECT 'synthetic-msg-2', 'synthetic-opencode-session', n, 'text', NULL,
                        1767225602000, 1767225602000,
                        json_object('type','text','text',printf('%d:%.*c',n,65536,char(65+n%26)))
                 FROM parts;"
            ).unwrap();
            locator(format, path, "synthetic-opencode-session", "incremental")
        }).await.unwrap()
    };
    let rows = |index| chunk("native-rows", index);
    let metadata = chunk("capture-metadata", 0);
    for (id, order, ordinal, base, uploads) in [
        (
            "initial",
            1,
            None,
            None,
            vec![rows(0), rows(1), rows(2), metadata],
        ),
        ("append", 3, Some(202), Some("initial"), vec![rows(2)]),
        (
            "insert",
            5,
            Some(1),
            Some("append"),
            vec![rows(0), rows(1), rows(2)],
        ),
        ("unrelated", 7, None, None, vec![]),
    ] {
        let delivery =
            {
                let tree = tree.clone();
                let source = source.clone();
                let service = server.service.clone();
                tokio::task::spawn_blocking(move || {
                    if id == "unrelated" {
                        let database = rusqlite::Connection::open(&source.location).unwrap();
                        database.execute(
                        "UPDATE session_message SET data = json_object('text','Other session.')
                         WHERE id = 'synthetic-parent-msg'", [],
                    ).unwrap();
                    } else if let Some(ordinal) = ordinal {
                        let database = rusqlite::Connection::open(&source.location).unwrap();
                        database
                            .execute(
                                "INSERT INTO session_part VALUES
                             ('synthetic-msg-2', 'synthetic-opencode-session', ?1, 'text', NULL,
                              ?2, ?2, json_object('type','text','text','Next response.'))",
                                [ordinal, 1_767_225_603_000 + order],
                            )
                            .unwrap();
                    }
                    let mut delivery = tree.delivery(&service, id, order, source);
                    let limits = Limits::default();
                    let candidate = provider(delivery.locator.format)
                        .reopen(&delivery.locator, &limits)
                        .unwrap();
                    let ActivityEvidence::Verified {
                        latest_unix_millis,
                        fingerprint,
                    } = candidate.activity_evidence(&limits).unwrap()
                    else {
                        panic!("expected activity for {id}");
                    };
                    delivery.activity_key = fingerprint;
                    delivery.activity_at_ms = latest_unix_millis;
                    delivery
                })
                .await
                .unwrap()
            };
        if let Some(base) = base {
            server.state.lock().unwrap().reuse.accepted = Some(base.into());
        }
        let inserted = queue.enqueue(vec![delivery]).await.unwrap();
        if id == "unrelated" {
            assert_eq!(inserted, 0);
            assert!(live_delivery_status(&queue, id).await.is_none());
            continue;
        }
        assert_eq!(inserted, 1);
        assert_transfer(&queue, &server, id, &uploads).await;
        let state = server.state.lock().unwrap();
        let manifest = state.manifest(id);
        assert_eq!(manifest.chunks().count(), 4);
        if let Some(base) = base {
            for (key, current) in manifest.chunks() {
                let previous = state.manifest(base).chunk(&key).unwrap();
                let changed = uploads.contains(&key);
                assert_eq!(previous.expanded_sha256 != current.expanded_sha256, changed);
                assert_eq!(
                    previous.compressed_sha256 != current.compressed_sha256,
                    changed
                );
            }
        }
    }
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(server.state.lock().unwrap().reserves.len(), 3);
}

#[tokio::test]
async fn a_receipt_for_a_reused_chunk_blocks_finalization_until_status_is_corrected() {
    let server = Loopback::start().await;
    let (tree, delivery) = test_pi(&server.service, "invalid-receipt", 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    {
        let mut state = server.state.lock().unwrap();
        state.reuse.all = true;
        state.false_receipt = Some(chunk("transcript", 0));
    }
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        read_live_queue(
            async || test_failures(&queue, "invalid-receipt").await,
            QueueError::Unavailable,
        )
        .await
            > 0
    })
    .await;
    let pending = live_delivery_status(&queue, "invalid-receipt")
        .await
        .unwrap();
    assert!(!pending.spool_released && pending.receipt.is_none());
    {
        let mut state = server.state.lock().unwrap();
        assert!(state.finalizations.is_empty());
        state.false_receipt = None;
    }
    assert_transfer(&queue, &server, "invalid-receipt", &[]).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn lost_mixed_plan_replays_and_all_reuse_waits_for_integrity() {
    let server = Loopback::start().await;
    let (tree, first) = test_pi(&server.service, "mixed", 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let transcript = chunk("transcript", 0);
    let metadata = chunk("capture-metadata", 0);
    {
        let mut state = server.state.lock().unwrap();
        state.reuse.keys.insert(metadata.clone());
        state.lose_first_manifest = true;
    }
    queue.enqueue(vec![first.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().manifests == 1
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    server.state.lock().unwrap().reuse.all = true;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    assert_transfer(&queue, &server, "mixed", std::slice::from_ref(&transcript)).await;
    {
        let mut state = server.state.lock().unwrap();
        assert_eq!(state.manifests, 2);
        state.hold_integrity = true;
    }
    let mut next = first.clone();
    next.identity.capture_id = "reused".into();
    next.activity_key = "activity-reused".into();
    next.activity_at_ms += 1;
    queue.enqueue(vec![next]).await.unwrap();
    until_checked(&server, async || {
        server
            .state
            .lock()
            .unwrap()
            .finalizations
            .iter()
            .any(|id| id == "reused")
    })
    .await;
    let pending = live_delivery_status(&queue, "reused").await.unwrap();
    assert!(!pending.spool_released && pending.receipt.is_none());
    server.accept_integrity("reused");
    assert_transfer(&queue, &server, "reused", &[]).await;

    {
        let mut state = server.state.lock().unwrap();
        state.hold_integrity = false;
        state.reuse = Reuse::default();
    }
    let mut forced = first;
    forced.identity.capture_id = "forced".into();
    forced.activity_key = "activity-forced".into();
    forced.activity_at_ms += 2;
    queue.enqueue(vec![forced]).await.unwrap();
    assert_transfer(&queue, &server, "forced", &[transcript, metadata]).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(
        state.manifest("reused").streams,
        state.manifest("forced").streams
    );
}

#[cfg(unix)]
#[tokio::test]
async fn checkout_review_retries_after_restart_and_skips_an_already_observed_checkout() {
    let server = Loopback::start().await;
    let tree = Tree::new();
    let format = CaptureSourceKind::ClaudeJsonl;
    let project = tree.materialize("checkout", format);
    let second = tree.root.join("second");
    fs::create_dir(&second).unwrap();
    let path = project.join("synthetic-main-session.jsonl");
    let data = fs::read_to_string(&path).unwrap();
    fs::write(
        &path,
        data.replacen(tree.project.to_str().unwrap(), second.to_str().unwrap(), 1),
    )
    .unwrap();
    let mut delivery = tree.delivery(
        &server.service,
        "original",
        1,
        locator(format, project, "synthetic-main-session", "checkout"),
    );
    delivery.approved_folders.push(second.clone());
    delivery.recorded_cwds = Some(delivery.approved_folders.clone());
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, "original").await).await;
    let original = queue
        .status("original")
        .await
        .unwrap()
        .unwrap()
        .receipt
        .unwrap();
    delivery.identity.capture_id = "absent".into();
    delivery.activity_key = format!(
        "activity-original:checkout-v1:{}",
        original.fingerprint.source_fingerprint
    );
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    until_checked(&server, async || {
        live_delivery_status(&queue, "absent").await.unwrap().state == DeliveryState::Stale
    })
    .await;
    assert_eq!(test_failures(&queue, "absent").await.unwrap(), 0);
    delivery.identity.capture_id = "review".into();
    delivery.activity_key = format!(
        "activity-original:checkout-v2:{}",
        original.fingerprint.source_fingerprint
    );
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    until_checked(&server, async || {
        queue.read(|tx| Ok::<bool, QueueError>(tx.query_row(
            "SELECT state='selected' AND failures > 0 AND export_started=0 FROM sync_deliveries WHERE capture_id='review'",
            [], |row| row.get(0))?)).await.unwrap()
    }).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    drop(queue);

    fs::write(second.join("synthetic-head"), "a".repeat(40)).unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, "review").await).await;
    let reviewed = queue
        .status("review")
        .await
        .unwrap()
        .unwrap()
        .receipt
        .unwrap();
    assert_ne!(original.fingerprint, reviewed.fingerprint);
    delivery.identity.capture_id = "unchanged".into();
    delivery.activity_key = format!(
        "activity-original:checkout-v1:{}",
        reviewed.fingerprint.source_fingerprint
    );
    queue.enqueue(vec![delivery]).await.unwrap();
    until_checked(&server, async || {
        live_delivery_status(&queue, "unchanged")
            .await
            .unwrap()
            .state
            == DeliveryState::Stale
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(server.state.lock().unwrap().finalizations.len(), 2);
}

async fn revoke_test_delivery(queue: &Queue, id: &'static str) {
    queue
        .write(move |transaction| {
            transaction.execute(
                "UPDATE sync_deliveries SET state = 'revoked', ready_at_ms = 0 WHERE capture_id = ?1",
                [id],
            )?;
            Ok::<_, QueueError>(())
        })
        .await
        .unwrap();
}

async fn test_failures(queue: &Queue, id: &str) -> Result<u32, QueueError> {
    let id = id.to_owned();
    queue
        .read(move |transaction| {
            Ok::<_, QueueError>(transaction.query_row(
                "SELECT failures FROM sync_deliveries WHERE capture_id = ?1",
                [id],
                |row| row.get(0),
            )?)
        })
        .await
}

async fn test_pi(service: &Service, id: &'static str, order: i64) -> (Tree, Delivery) {
    let service = service.clone();
    tokio::task::spawn_blocking(move || {
        let tree = Tree::new();
        let delivery = tree.pi(&service, id, order);
        (tree, delivery)
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn account_sign_out_blocks_reservation_after_bearer_authorization() {
    assert_sign_out_blocks_request(Operation::Reserve).await;
}

#[tokio::test]
async fn account_sign_out_blocks_put_after_storage_target_is_allowed() {
    assert_sign_out_blocks_request(Operation::Put).await;
}

#[tokio::test]
async fn manifest_denial_preserves_only_existing_proof_of_no_dispatch() {
    for lost_reply in [false, true] {
        let server = Loopback::start().await;
        let id = "manifest-denial";
        let (tree, delivery) = test_pi(&server.service, id, 1).await;
        let queue = Queue::open(tree.db_path()).await.unwrap();
        queue.enqueue(vec![delivery]).await.unwrap();
        if lost_reply {
            let reply = Arc::new(Semaphore::new(0));
            {
                let mut state = server.state.lock().unwrap();
                state.lose_first_manifest = true;
                state.stalled_manifest = Some(reply.clone());
            }
            let (stop, worker) = start(
                tree.open(queue.clone(), &server.service, providers(), true)
                    .await,
            );
            until_checked(&server, async || {
                server.state.lock().unwrap().manifests == 1
            })
            .await;
            stop.send(true).unwrap();
            reply.add_permits(1);
            worker.await.unwrap().unwrap();
        }

        let denied = Arc::new(AtomicBool::new(false));
        let authorization_entered = Arc::new(Semaphore::new(0));
        let authorization_resume = Arc::new(Semaphore::new(0));
        let authority = Arc::new(SignOutAuthority {
            sign_out_before: Operation::Manifest,
            authorization_gate: Some((authorization_entered.clone(), authorization_resume.clone())),
            fence: SignOutFence {
                signed_in: Arc::new(Mutex::new(true)),
                denied: denied.clone(),
            },
        });
        let factory = HttpTransportFactory::new(server.service.clone(), authority).unwrap();
        let runtime = Runtime::open(
            queue.clone(),
            tree.spool(),
            Limits::default(),
            providers(),
            factory,
        )
        .await
        .unwrap();
        let (stop, worker) = start(runtime);
        tokio::time::timeout(Duration::from_secs(10), authorization_entered.acquire())
            .await
            .unwrap()
            .unwrap()
            .forget();
        let started = queue
            .read(move |transaction| {
                Ok::<_, QueueError>(transaction.query_row(
                    "SELECT started FROM sync_manifest_dispatch WHERE capture_id = ?1",
                    [id],
                    |row| row.get::<_, bool>(0),
                )?)
            })
            .await
            .unwrap();
        assert_eq!(started, lost_reply);
        authorization_resume.add_permits(1);
        until_checked(&server, async || denied.load(Ordering::Acquire)).await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        assert_eq!(
            server.state.lock().unwrap().manifests,
            usize::from(lost_reply)
        );

        revoke_test_delivery(&queue, id).await;
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, Providers::new(), true)
                .await,
        );
        if lost_reply {
            until_checked(&server, async || {
                let failures = read_live_queue(
                    async || test_failures(&queue, id).await,
                    QueueError::Unavailable,
                )
                .await;
                failures >= 3
            })
            .await;
            assert!(
                tokio::fs::try_exists(tree.spool().join(id).join("chunk-transcript-00000.gz"))
                    .await
                    .unwrap()
            );
            assert!(server.state.lock().unwrap().cancellations.is_empty());
        } else {
            until_checked(&server, async || released(&queue, id).await).await;
            assert_eq!(server.state.lock().unwrap().cancellations, [id]);
        }
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
    }
}

#[tokio::test]
async fn a_malformed_request_does_not_mark_the_manifest_as_sent() {
    let server = Loopback::start().await;
    let id = "invalid-manifest-bearer";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery]).await.unwrap();
    let malformed_manifest_authorized = Arc::new(Notify::new());
    let factory = HttpTransportFactory::new(
        server.service.clone(),
        Arc::new(TestAuthority {
            online: true,
            malformed_manifest_authorized: Some(malformed_manifest_authorized.clone()),
        }),
    )
    .unwrap();
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory,
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    tokio::time::timeout(
        Duration::from_secs(30),
        malformed_manifest_authorized.notified(),
    )
    .await
    .expect("worker did not authorize the manifest request");
    // Stopping drains the active claim. Read its checkpoint after the worker exits.
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    server.check();
    assert!(test_failures(&queue, id).await.unwrap() > 0);
    revoke_test_delivery(&queue, id).await;

    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.manifests, 0);
    assert_eq!(state.confirmed_cancellations, [id]);
}

#[tokio::test]
async fn revocation_can_cancel_a_saved_plan_after_an_unseen_renewal() {
    let server = Loopback::start().await;
    server.state.lock().unwrap().attempt = Some((
        "00000000-0000-4000-8000-000000000001",
        "2030-01-01T00:00:00Z",
    ));
    let id = "revoked-renewal";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery]).await.unwrap();
    let put = server.stall_first_put(id);
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    stop.send(true).unwrap();
    put.add_permits(1);
    worker.await.unwrap().unwrap();

    // The server moved to a new attempt, but no reply reached the worker.
    server.state.lock().unwrap().attempt = Some((
        "00000000-0000-4000-8000-000000000002",
        "2030-01-02T00:00:00Z",
    ));
    revoke_test_delivery(&queue, id).await;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.confirmed_cancellations, [id]);
    assert_eq!(state.manifests, 1);
    assert!(state.finalizations.is_empty());
}

#[tokio::test]
async fn frozen_codex_exclusion_reads_the_original_receipt_or_cancels() {
    for accepted in [false, true] {
        let server = Loopback::start().await;
        server.state.lock().unwrap().hold_integrity = true;
        let tree = Tree::new();
        let id = "synthetic-codex-thread";
        let path = tree.root.join("rollout-synthetic-codex-thread.jsonl");
        let header = |source| {
            serde_json::json!({"type": "session_meta", "payload": {
                "id": id, "cwd": tree.project, "source": source
            }})
        };
        let original = header(serde_json::json!({"subagent": {"other": "guardian"}}));
        fs::write(&path, format!("{original}\n")).unwrap();
        let delivery = tree.delivery(
            &server.service,
            id,
            1,
            locator(
                CaptureSourceKind::CodexJsonl,
                path.clone(),
                id,
                "test-store",
            ),
        );
        let queue = Queue::open(tree.db_path()).await.unwrap();
        queue.enqueue(vec![delivery.clone()]).await.unwrap();
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        until_checked(&server, async || {
            server.state.lock().unwrap().finalizations.len() == 1
        })
        .await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        assert_eq!(
            queue.status(id).await.unwrap().unwrap().state,
            DeliveryState::Frozen
        );
        let original_puts = server.state.lock().unwrap().put_order.clone();
        let replacement = header(serde_json::json!("cli"));
        fs::write(&path, format!("{replacement}\n")).unwrap();
        if accepted {
            server.accept_integrity(id);
        }
        let mut current = providers();
        current.insert(
            CaptureSourceKind::CodexJsonl,
            Arc::new(BuiltinProvider::new(
                CaptureSourceKind::CodexJsonl,
                Some(|_, _, payload| {
                    let payload: serde_json::Value = serde_json::from_str(payload).unwrap();
                    if payload["source"]["subagent"]["other"] == "guardian" {
                        Err(CaptureError::SourceExcluded)
                    } else {
                        Ok(())
                    }
                }),
            )),
        );
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, current, true)
                .await,
        );
        until_checked(&server, async || released(&queue, id).await).await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let status = queue.status(id).await.unwrap().unwrap();
        let state = server.state.lock().unwrap();
        assert_eq!(state.put_order, original_puts);
        assert_eq!(state.finalizations, [id]);
        assert_eq!(state.manifests, 1);
        assert_eq!(state.reserves.len(), 1);
        if accepted {
            assert_eq!(status.state, DeliveryState::Accepted);
            assert_eq!(status.receipt.unwrap().status.identity, delivery.identity);
            assert!(state.cancellations.is_empty());
        } else {
            assert_eq!(status.state, DeliveryState::Cancelled);
            assert_eq!(state.confirmed_cancellations, [id]);
        }
    }
}

#[tokio::test]
async fn frozen_codex_child_reads_receipt_while_source_admission_is_unavailable() {
    let server = Loopback::start().await;
    let original_attempt = (
        "00000000-0000-4000-8000-000000000001",
        "2030-01-01T00:00:00Z",
    );
    {
        let mut state = server.state.lock().unwrap();
        state.hold_integrity = true;
        state.attempt = Some(original_attempt);
    }
    let tree = Tree::new();
    let id = "invented-child";
    let path = tree.root.join("rollout-invented-child.jsonl");
    let header = serde_json::json!({"type": "session_meta", "payload": {
        "id": id, "cwd": tree.project,
        "source": {"subagent": {"thread_spawn": {"parent_thread_id": "invented-parent"}}}
    }});
    fs::write(&path, format!("{header}\n")).unwrap();
    let format = CaptureSourceKind::CodexJsonl;
    let delivery = tree.delivery(
        &server.service,
        id,
        1,
        locator(format, path, id, "invented-store"),
    );
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().finalizations.len() == 1
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let original_puts = {
        let mut state = server.state.lock().unwrap();
        state.attempt = Some((
            "00000000-0000-4000-8000-000000000002",
            "2030-01-02T00:00:00Z",
        ));
        state.status_reads.clear();
        state.put_order.clone()
    };

    let mut current = providers();
    current.insert(
        format,
        Arc::new(BuiltinProvider::new(
            format,
            Some(|_, _, _| Err(CaptureError::EligibilityUnverified)),
        )),
    );
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, current, true)
            .await,
    );
    until_checked(&server, async || {
        !server.state.lock().unwrap().status_reads.is_empty()
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let pending = queue.status(id).await.unwrap().unwrap();
    assert_eq!(pending.state, DeliveryState::Frozen);
    assert!(pending.receipt.is_none());
    {
        let mut state = server.state.lock().unwrap();
        assert_eq!(
            state.manifests, 1,
            "a status probe cannot read back a changed attempt"
        );
        state.attempt = Some(original_attempt);
    }
    server.accept_integrity(id);

    let mut current = providers();
    current.insert(
        format,
        Arc::new(BuiltinProvider::new(
            format,
            Some(|_, _, _| panic!("a denied route must not read the live state DB")),
        )),
    );
    let transport = HttpTransportFactory::new(
        server.service.clone(),
        Arc::new(StatusOnlyAuthority::default()),
    )
    .unwrap();
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        current,
        transport,
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until_checked(&server, async || released(&queue, id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let status = queue.status(id).await.unwrap().unwrap();
    assert_eq!(status.state, DeliveryState::Accepted);
    assert_eq!(status.receipt.unwrap().status.identity, delivery.identity);
    let state = server.state.lock().unwrap();
    assert_eq!(state.put_order, original_puts);
    assert_eq!(state.finalizations, [id]);
    assert_eq!(state.manifests, 1);
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(state.renewals, 0);
    assert!(state.cancellations.is_empty());
}

#[tokio::test]
async fn frozen_files_require_access_before_any_request_except_receipt_recovery() {
    use CaptureSourceKind::*;
    for (format, id, session) in [
        (ClaudeJsonl, "claude-child", "synthetic-main-session"),
        (
            CursorCliAgentJsonl,
            "cursor-cli",
            fixtures::CURSOR_CLI_SESSION_ID,
        ),
        (CursorIdeComposer, "cursor-ide", "synthetic-ide-composer"),
    ] {
        let server = Loopback::start().await;
        server.state.lock().unwrap().hold_integrity = true;
        let tree = Tree::new();
        let mut source = locator(format, tree.materialize(id, format), session, id);
        if format == ClaudeJsonl {
            source.native_agent_id = Some("synthetic-worker".into());
        }
        let delivery = tree.delivery(&server.service, id, 1, source);
        let queue = Queue::open(tree.db_path()).await.unwrap();
        queue.enqueue(vec![delivery.clone()]).await.unwrap();
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        until_checked(&server, async || {
            server.state.lock().unwrap().finalizations.len() == 1
        })
        .await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let puts = server.state.lock().unwrap().put_order.clone();
        assert_eq!(
            queue.status(id).await.unwrap().unwrap().state,
            DeliveryState::Frozen
        );
        server.accept_integrity(id);
        let transport = HttpTransportFactory::new(
            server.service.clone(),
            Arc::new(StatusOnlyAuthority::default()),
        )
        .unwrap();
        let runtime = Runtime::open(
            queue.clone(),
            tree.spool(),
            Limits::default(),
            providers(),
            transport,
        )
        .await
        .unwrap();
        let (stop, worker) = start(runtime);
        until_checked(&server, async || released(&queue, id).await).await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let status = queue.status(id).await.unwrap().unwrap();
        assert_eq!(status.state, DeliveryState::Accepted);
        assert_eq!(status.receipt.unwrap().status.identity, delivery.identity);
        let state = server.state.lock().unwrap();
        assert_eq!(state.put_order, puts);
        assert_eq!(state.finalizations, [id]);
        assert_eq!(state.manifests, 1);
        assert!(state.cancellations.is_empty());
    }
}

#[derive(Default)]
struct StatusOnlyAuthority {
    denied: AtomicBool,
}

#[async_trait]
impl Authority for StatusOnlyAuthority {
    fn check_source(&self, _: &Delivery) -> Result<(), TransportError> {
        self.denied.store(true, Ordering::Release);
        Err(TransportError::Unauthorized)
    }

    async fn authorize(
        &self,
        _: &Delivery,
        operation: Operation,
    ) -> Result<RequestAuthorization, TransportError> {
        assert!(self.denied.load(Ordering::Acquire));
        assert_eq!(operation, Operation::Status);
        Ok(RequestAuthorization::new(
            "synthetic-access".into(),
            AllowRequest,
        ))
    }

    fn authorize_upload_target(
        &self,
        _: &Delivery,
        _: &str,
        _: &str,
    ) -> Result<(), TransportError> {
        panic!("receipt recovery must not request an upload")
    }
}

#[tokio::test]
async fn a_denied_renewal_does_not_spend_the_last_allowance() {
    let server = Loopback::start().await;
    server.state.lock().unwrap().part_grant_requires_renewal = true;
    let id = "renewal-denial";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery]).await.unwrap();
    queue
        .write(move |transaction| {
            transaction.execute(
                "INSERT INTO sync_transfer_replays
                 (capture_id, attempt, operation, sent, last_sent_at_ms)
                 VALUES (?1, 'legacy', 'renew', 7, 101)",
                [id],
            )?;
            Ok::<_, QueueError>(())
        })
        .await
        .unwrap();
    let denied = Arc::new(AtomicBool::new(false));
    let authority = Arc::new(SignOutAuthority {
        sign_out_before: Operation::Renew,
        authorization_gate: None,
        fence: SignOutFence {
            signed_in: Arc::new(Mutex::new(true)),
            denied: denied.clone(),
        },
    });
    let factory = HttpTransportFactory::new(server.service.clone(), authority).unwrap();
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory,
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until_checked(&server, async || denied.load(Ordering::Acquire)).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let renewal = queue
        .read(move |transaction| {
            Ok::<_, QueueError>(transaction.query_row(
                "SELECT sent, last_sent_at_ms FROM sync_transfer_replays WHERE capture_id = ?1",
                [id],
                |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(renewal, (7, 101));
    assert_eq!(server.state.lock().unwrap().renewals, 0);

    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(server.state.lock().unwrap().renewals, 1);
}

#[tokio::test]
async fn revocation_before_the_freeze_checkpoint_keeps_only_proved_unsent_manifests() {
    for legacy in [false, true] {
        let server = Loopback::start().await;
        let id = "freeze-race";
        let (tree, delivery) = test_pi(&server.service, id, 1).await;
        let queue = Queue::open(tree.db_path()).await.unwrap();
        queue.enqueue(vec![delivery]).await.unwrap();
        queue
            .write(|transaction| {
                transaction.execute_batch(
                    "CREATE TRIGGER reject_freeze BEFORE UPDATE OF state ON sync_deliveries
                     WHEN NEW.state = 'frozen'
                     BEGIN SELECT RAISE(ABORT, 'synthetic interruption'); END;",
                )?;
                Ok::<_, QueueError>(())
            })
            .await
            .unwrap();
        let (_stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        assert!(matches!(worker.await.unwrap(), Err(RuntimeError::Queue(_))));
        assert!(
            tokio::fs::try_exists(tree.spool().join(id).join("chunk-transcript-00000.gz"))
                .await
                .unwrap()
        );
        assert_eq!(server.state.lock().unwrap().reserves.len(), 1);

        revoke_test_delivery(&queue, id).await;
        queue
            .write(move |transaction| {
                transaction.execute_batch("DROP TRIGGER reject_freeze")?;
                if legacy {
                    // A legacy revoked row has no durable dispatch history.
                    transaction.execute("DELETE FROM sync_manifest_dispatch", [])?;
                }
                Ok::<_, QueueError>(())
            })
            .await
            .unwrap();
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, Providers::new(), true)
                .await,
        );
        if legacy {
            until_checked(&server, async || {
                let failures = read_live_queue(
                    async || test_failures(&queue, id).await,
                    QueueError::Unavailable,
                )
                .await;
                failures > 0
            })
            .await;
            assert!(tokio::fs::try_exists(tree.spool().join(id)).await.unwrap());
            assert!(server.state.lock().unwrap().cancellations.is_empty());
        } else {
            until_checked(&server, async || released(&queue, id).await).await;
            assert_eq!(server.state.lock().unwrap().cancellations, [id]);
        }
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        assert_eq!(server.state.lock().unwrap().manifests, 0);
    }
}

async fn assert_sign_out_blocks_request(operation: Operation) {
    let server = Loopback::start().await;
    let (tree, delivery) = test_pi(&server.service, "sign-out", 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let denied = Arc::new(AtomicBool::new(false));
    let authority = Arc::new(SignOutAuthority {
        sign_out_before: operation,
        authorization_gate: None,
        fence: SignOutFence {
            signed_in: Arc::new(Mutex::new(true)),
            denied: denied.clone(),
        },
    });
    let factory = HttpTransportFactory::new(server.service.clone(), authority).unwrap();
    queue.enqueue(vec![delivery]).await.unwrap();
    let runtime = Runtime::open(queue, tree.spool(), Limits::default(), providers(), factory)
        .await
        .unwrap();
    let (stop, worker) = start(runtime);
    until(async || denied.load(Ordering::Acquire)).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(
        state.reserves.len(),
        usize::from(operation == Operation::Put)
    );
    assert!(state.put_order.is_empty());
}

#[tokio::test]
async fn part_grant_conflict_and_pending_finalization_recover_under_the_same_id() {
    let server = Loopback::start().await;
    let (tree, delivery) = test_pi(&server.service, "retry-transfer", 1).await;
    {
        let mut state = server.state.lock().unwrap();
        state.refuse_first_part_grant = true;
        state.attempt = Some(upload_recovery::ATTEMPT);
        state.pending_first_finalization = true;
    }
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || released(&queue, "retry-transfer").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(state.renewals, 1);
    assert_eq!(state.finalizations, ["retry-transfer", "retry-transfer"]);
    assert_eq!(state.probes_before_grant, [1, 2, 3]);
    assert_eq!(state.put_order, ["retry-transfer", "retry-transfer"]);
}

#[tokio::test]
async fn counters_count_distinct_sessions_and_deduplicate_activity() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let first = tree.pi(&server.service, "first", 1);
    let mut newer = first.clone();
    newer.identity.capture_id = "newer".into();
    newer.activity_key = "same-timestamp-new-turn".into();
    let mut team = newer.clone();
    team.identity.capture_id = "team".into();
    team.identity.destination_id = "synthetic-team".into();
    team.membership_generation = Some("synthetic-membership".into());
    team.approval_ids = [2, 3].into();
    let mut unchanged = first.clone();
    unchanged.identity.capture_id = "same-activity".into();
    unchanged.source_version = "metadata-only-rewrite".into();
    assert_eq!(
        queue
            .enqueue(vec![first, newer, team, unchanged])
            .await
            .unwrap(),
        3
    );
    let counts = queue
        .read(move |tx| Queue::outstanding_in(tx, &server.service, "synthetic-account"))
        .await
        .unwrap();
    assert_eq!(counts.sessions, 1);
    assert_eq!(counts.uploads, 3);
    assert_eq!(counts.measured_uploads, 0);
}

#[tokio::test]
async fn timestamp_correction_can_replace_a_selection_before_reservation() {
    let server = Loopback::start().await;
    let service = server.service.clone();
    let (tree, original, refreshed) = tokio::task::spawn_blocking(move || {
        let tree = Tree::new();
        let original = tree.pi(&service, "original", 1);
        let path = &original.locator.location;
        let source = fs::read_to_string(path).unwrap();
        let corrected = source.replace("00:00:04.000Z", "00:00:05.000Z");
        assert_ne!(source, corrected);
        let modified = fs::metadata(path).unwrap().modified().unwrap();
        fs::write(path, corrected).unwrap();
        // Windows can give both same-size writes the same timestamp.
        fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_modified(modified + Duration::from_secs(2))
            .unwrap();
        let mut refreshed = tree.delivery(&service, "refreshed", 1, original.locator.clone());
        refreshed.activity_key.clone_from(&original.activity_key);
        assert_ne!(original.source_version, refreshed.source_version);
        (tree, original, refreshed)
    })
    .await
    .unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![original.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        live_delivery_status(&queue, "original")
            .await
            .unwrap()
            .state
            == DeliveryState::Stale
    })
    .await;
    assert!(server.state.lock().unwrap().reserves.is_empty());
    assert_eq!(queue.enqueue(vec![original]).await.unwrap(), 0);
    assert_eq!(queue.enqueue(vec![refreshed]).await.unwrap(), 1);
    until_checked(&server, async || released(&queue, "refreshed").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(server.state.lock().unwrap().reserves.len(), 1);
}

#[tokio::test]
async fn renews_a_part_grant_and_keeps_replay_budget_after_admission_denial() {
    let server = Loopback::start().await;
    let reply = Arc::new(Semaphore::new(0));
    {
        let mut state = server.state.lock().unwrap();
        state.part_grant_requires_renewal = true;
        state.defer_first_finalization = true;
        state
            .stalled_finalizations
            .insert("recovery".into(), reply.clone());
    }
    let service = server.service.clone();
    let (tree, delivery) = tokio::task::spawn_blocking(move || {
        let tree = Tree::new();
        let delivery = tree.pi(&service, "recovery", 1);
        (tree, delivery)
    })
    .await
    .unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().finalizations.len() == 1
    })
    .await;
    stop.send(true).unwrap();
    reply.add_permits(1);
    worker.await.unwrap().unwrap();
    queue
        .write(|transaction| {
            assert_eq!(
                transaction.execute(
                    "UPDATE sync_transfer_replays SET sent = 8, last_sent_at_ms = 0
                     WHERE capture_id = 'recovery' AND operation = 'finalize'",
                    [],
                )?,
                1
            );
            transaction.execute(
                "UPDATE sync_deliveries SET ready_at_ms = 0 WHERE capture_id = 'recovery'",
                [],
            )?;
            Ok::<_, QueueError>(())
        })
        .await
        .unwrap();
    let denied = Arc::new(AtomicBool::new(false));
    let authority = Arc::new(SignOutAuthority {
        sign_out_before: Operation::Finalize,
        authorization_gate: None,
        fence: SignOutFence {
            signed_in: Arc::new(Mutex::new(true)),
            denied: denied.clone(),
        },
    });
    let factory = HttpTransportFactory::new(server.service.clone(), authority).unwrap();
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        Providers::new(),
        factory,
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until_checked(&server, async || denied.load(Ordering::Acquire)).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let replays = async || {
        queue
            .read(|transaction| {
                Ok::<_, QueueError>(transaction.query_row(
                    "SELECT sent, last_sent_at_ms FROM sync_transfer_replays
                     WHERE capture_id = 'recovery' AND operation = 'finalize'",
                    [],
                    |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?)),
                )?)
            })
            .await
            .unwrap()
    };
    assert_eq!(replays().await, (8, 0));
    assert_eq!(server.state.lock().unwrap().finalizations.len(), 1);
    server.state.lock().unwrap().lose_next_finalization = true;

    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, "recovery").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let retained_replays = queue
        .read(|transaction| {
            Ok::<_, QueueError>(transaction.query_row(
                "SELECT count(*) FROM sync_transfer_replays WHERE capture_id = 'recovery'",
                [],
                |row| row.get::<_, u32>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(retained_replays, 0);
    let state = server.state.lock().unwrap();
    assert_eq!(state.renewals, 1);
    assert_eq!(state.finalizations.len(), 2);
    assert_eq!(state.reserves.len(), 1);
}

#[tokio::test]
async fn an_expired_part_lease_loses_byte_credit_but_keeps_finalization_evidence() {
    let tree = Tree::new();
    let service = Service {
        issuer: "http://127.0.0.1:38123".into(),
        resource: "http://127.0.0.1:38123".into(),
    };
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&service, "awaiting-confirmation", 1);
    let capture_id = delivery.identity.capture_id.clone();
    let account = delivery.identity.account_id.clone();
    queue.enqueue(vec![delivery]).await.unwrap();
    queue
        .write(move |tx| {
            tx.execute(
                "UPDATE sync_deliveries SET state = 'frozen', required_bytes = 100,
                   confirmed_bytes = 40, attempt_expires_at_ms = ?2 WHERE capture_id = ?1",
                rusqlite::params![capture_id, i64::MAX],
            )?;
            tx.execute(
                "INSERT INTO sync_pending_integrity (capture_id) VALUES (?1)",
                [&capture_id],
            )?;
            let sending = Queue::outstanding_in(tx, &service, &account)?;
            assert_eq!(sending.measured_bytes, 60);

            tx.execute(
                "UPDATE sync_deliveries SET attempt_expires_at_ms = 0 WHERE capture_id = ?1",
                [&capture_id],
            )?;
            let expired = Queue::outstanding_in(tx, &service, &account)?;
            assert_eq!(expired.measured_bytes, 100);
            let progress = Queue::upload_progress_in(tx, &service, &account)?;
            assert_eq!(progress.awaiting_confirmation, 1);
            Ok::<_, antiburn_cloud_sync::queue::QueueError>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn newest_ready_across_workspaces_and_two_distinct_puts() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().attempt = Some(upload_recovery::ATTEMPT);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let newest = server.stall_first_put("newest");
    let second = server.stall_first_put("second");
    let hold_later = server.stall_first_put("later");
    queue
        .enqueue(vec![
            tree.pi(&server.service, "oldest", 1),
            tree.pi(&server.service, "second", 2),
            tree.pi(&server.service, "newest", 3),
        ])
        .await
        .unwrap();
    let runtime = tree
        .open(queue.clone(), &server.service, providers(), true)
        .await;
    let (stop, worker) = start(runtime);
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 2
    })
    .await;
    until_checked(&server, async || {
        live_delivery_status(&queue, "oldest").await.unwrap().state == DeliveryState::Frozen
    })
    .await;
    {
        let state = server.state.lock().unwrap();
        let reservations = state
            .reserves
            .iter()
            .map(|(request, _)| request.identity.capture_id.as_str())
            .collect::<Vec<_>>();
        assert_eq!(reservations, ["newest", "second", "oldest"]);
        assert_eq!(state.peak_puts, 2);
        assert_ne!(state.put_order[0], state.put_order[1]);
    }
    queue
        .enqueue(vec![tree.pi(&server.service, "later", 4)])
        .await
        .unwrap();
    until_checked(&server, async || {
        live_delivery_status(&queue, "later").await.unwrap().state == DeliveryState::Frozen
    })
    .await;
    newest.add_permits(1);
    until_checked(&server, async || {
        server.state.lock().unwrap().put_order.len() >= 3
    })
    .await;
    assert_eq!(server.state.lock().unwrap().put_order[2], "later");
    assert_eq!(server.state.lock().unwrap().in_flight, 2);
    hold_later.add_permits(1);
    second.add_permits(1);
    until_checked(&server, async || released(&queue, "oldest").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(server.state.lock().unwrap().peak_puts, 2);
}

struct GatedProvider {
    waiting: Arc<AtomicBool>,
    release: Arc<Semaphore>,
}

impl CaptureProvider for GatedProvider {
    fn reopen(&self, locator: &SourceLocator, limits: &Limits) -> Result<Candidate, CaptureError> {
        if locator.source_scope_id == "export-waits" {
            self.waiting.store(true, Ordering::Release);
            tokio::runtime::Handle::current()
                .block_on(async {
                    tokio::time::timeout(Duration::from_secs(12), self.release.acquire()).await
                })
                .map_err(|_| CaptureError::Busy)?
                .map_err(|_| CaptureError::Busy)?
                .forget();
        }
        provider(locator.format).reopen(locator, limits)
    }
}

#[tokio::test]
async fn blocked_export_leaves_saved_uploads_and_status_available() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let release_upload = server.stall_first_put("upload-first");
    let waiting = Arc::new(AtomicBool::new(false));
    let release_export = Arc::new(Semaphore::new(0));
    let mut providers = providers();
    providers.insert(
        CaptureSourceKind::PiJsonl,
        Arc::new(GatedProvider {
            waiting: waiting.clone(),
            release: release_export.clone(),
        }),
    );
    queue
        .enqueue(vec![
            tree.pi(&server.service, "upload-first", 2),
            tree.pi(&server.service, "export-waits", 1),
        ])
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers, true)
            .await,
    );
    until_checked(&server, async || waiting.load(Ordering::Acquire)).await;
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    release_upload.add_permits(1);
    until_checked(&server, async || released(&queue, "upload-first").await).await;
    assert_eq!(
        queue.status("export-waits").await.unwrap().unwrap().state,
        DeliveryState::Selected
    );
    release_export.add_permits(1);
    until_checked(&server, async || released(&queue, "export-waits").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn lost_reservation_replays_exact_request_after_restart() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().lookup_version = Some(1);
    server.state.lock().unwrap().lose_first_reservation = true;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "lost-reserve", 2);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        !server.state.lock().unwrap().reserves.is_empty()
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        queue.status("lost-reserve").await.unwrap().unwrap().state,
        DeliveryState::Selected
    );
    assert!(tree.spool().join("lost-reserve/record.json").exists());
    assert_eq!(server.state.lock().unwrap().reserves.len(), 1);
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, "lost-reserve").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 2);
    assert_eq!(state.reserves[0], state.reserves[1]);
    assert_eq!(state.reserves[1].0.identity, delivery.identity);
    assert_eq!(
        state.reservation_digests,
        vec![delivery.lookup_digest().unwrap(); 2]
    );
}

#[tokio::test]
async fn older_services_receive_a_normal_reservation_without_an_activity_hint() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "legacy-service", 2);
    assert!(delivery.lookup_digest().is_some());
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, "legacy-service").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert!(state.reservation_digests.is_empty());
}

#[tokio::test]
async fn new_capture_retries_when_an_earlier_upload_releases_the_source() {
    #[derive(Clone, Default)]
    struct AcceptanceLog(Arc<Mutex<Vec<AcceptedSource>>>);

    impl SyncObserver for AcceptanceLog {
        fn claim(
            &self,
            _: &rusqlite::Transaction<'_>,
            _: &Delivery,
            _: bool,
        ) -> Option<Box<dyn DeliveryActivity>> {
            Some(Box::new(self.clone()))
        }
    }

    impl DeliveryActivity for AcceptanceLog {
        fn accepted(&self, source: AcceptedSource) {
            self.0.lock().unwrap().push(source);
        }
    }

    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().refuse_first_reservation = true;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "reinstall", 1);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let log = AcceptanceLog::default();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await
            .with_observer(Arc::new(log.clone())),
    );

    until(async || released(&queue, "reinstall").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    let receipt = queue
        .status("reinstall")
        .await
        .unwrap()
        .unwrap()
        .receipt
        .unwrap();
    assert_eq!(receipt.status.identity, delivery.identity);
    assert!(receipt.status.integrity_accepted);
    let acceptance = {
        let mut log = log.0.lock().unwrap();
        assert_eq!(log.len(), 1);
        log.pop().unwrap()
    };
    assert!(acceptance.newly_uploaded && acceptance.settled());
    assert_eq!(acceptance.source_id, delivery.identity.source_id);
    let owner = PolicyOwner {
        issuer: delivery.service.issuer.clone(),
        resource: delivery.service.resource.clone(),
        account_id: delivery.identity.account_id.clone(),
    };
    let mut late = delivery;
    late.identity.capture_id = "late-team".into();
    late.identity.destination_id = "team".into();
    queue
        .write::<_, QueueError>(move |tx| {
            assert!(acceptance.is_current_in(tx, &owner)?);
            assert_eq!(Queue::enqueue_in(tx, vec![late])?, 1);
            let key = serde_json::to_string(&owner).unwrap();
            let page = serde_json::json!({
                "revision": 1,
                "sources": ["different-source", acceptance.source_id],
                "next_source": 1,
            });
            tx.execute(
                "INSERT INTO cloud_policy_account (owner, revision) VALUES (?1, 1)",
                [&key],
            )?;
            tx.execute(
                "INSERT INTO sync_pending_source_pages (owner, root, work) VALUES (?1, 'test', ?2)",
                rusqlite::params![key, page.to_string()],
            )?;
            assert!(acceptance.routing_pending_in(tx, &owner)?);
            tx.execute(
                "UPDATE sync_pending_source_pages SET work = json_set(work, '$.next_source', 2)",
                [],
            )?;
            assert!(!acceptance.routing_pending_in(tx, &owner)?);
            tx.execute(
                "UPDATE sync_deliveries SET state = 'blocked' WHERE capture_id = 'late-team'",
                [],
            )?;
            assert!(!acceptance.is_current_in(tx, &owner)?);
            tx.execute(
                "UPDATE sync_deliveries SET state = 'cancelled' WHERE capture_id = 'late-team'",
                [],
            )?;
            assert!(!acceptance.is_current_in(tx, &owner)?);
            Ok(())
        })
        .await
        .unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 2);
    assert_eq!(state.reserves[0], state.reserves[1]);
}

#[derive(Default)]
struct BearerRejectionAuthority {
    rejected_captures: Arc<Mutex<BTreeSet<String>>>,
}

#[async_trait]
impl Authority for BearerRejectionAuthority {
    fn check_source(&self, _: &Delivery) -> Result<(), TransportError> {
        Ok(())
    }

    async fn authorize(
        &self,
        delivery: &Delivery,
        _: Operation,
    ) -> Result<RequestAuthorization, TransportError> {
        Ok(RequestAuthorization::new(
            "synthetic-access".into(),
            RecordBearerRejection {
                capture_id: delivery.identity.capture_id.clone(),
                rejected_captures: self.rejected_captures.clone(),
            },
        ))
    }

    fn authorize_upload_target(
        &self,
        delivery: &Delivery,
        origin: &str,
        path: &str,
    ) -> Result<(), TransportError> {
        TestAuthority {
            online: true,
            malformed_manifest_authorized: None,
        }
        .authorize_upload_target(delivery, origin, path)
    }
}

struct RecordBearerRejection {
    capture_id: String,
    rejected_captures: Arc<Mutex<BTreeSet<String>>>,
}

impl RequestFence for RecordBearerRejection {
    fn admit(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
        AllowRequest.admit(start)
    }

    fn bearer_rejected(&self, bearer: &str) {
        assert_eq!(bearer, "synthetic-access");
        self.rejected_captures
            .lock()
            .unwrap()
            .insert(self.capture_id.clone());
    }
}

#[tokio::test]
async fn only_an_api_401_reports_a_rejected_bearer() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state.reservation_failures.extend([
            ("api-401".into(), ("401 Unauthorized", "60")),
            ("api-403".into(), ("403 Forbidden", "60")),
        ]);
        state.refuse_put = true;
    }
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .enqueue(vec![
            tree.pi(&server.service, "api-401", 5),
            tree.pi(&server.service, "api-403", 4),
            tree.pi(&server.service, "storage-401", 3),
        ])
        .await
        .unwrap();
    let authority = Arc::new(BearerRejectionAuthority::default());
    let factory = HttpTransportFactory::new(server.service.clone(), authority.clone()).unwrap();
    let runtime = Runtime::open(queue, tree.spool(), Limits::default(), providers(), factory)
        .await
        .unwrap();
    let (stop, worker) = start(runtime);
    until_checked(&server, async || {
        let state = server.state.lock().unwrap();
        state.refused_reservations.iter().any(|id| id == "api-401")
            && state.refused_reservations.iter().any(|id| id == "api-403")
            && state.put_order.iter().any(|id| id == "storage-401")
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    assert_eq!(
        *authority.rejected_captures.lock().unwrap(),
        BTreeSet::from(["api-401".into()])
    );
}

#[tokio::test]
async fn retry_hints_hold_the_delivery_or_its_destination_after_restart() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().reservation_failures.extend([
        ("denied".into(), ("403 Forbidden", "2")),
        ("rate-limited".into(), ("429 Too Many Requests", "3600")),
    ]);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .enqueue(vec![
            tree.pi(&server.service, "denied", 6),
            tree.pi(&server.service, "rate-limited", 5),
            tree.pi(&server.service, "healthy", 3),
        ])
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, "healthy").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let (denied, limited) = queue
        .read(|transaction| {
            transaction
                .query_row(
                    "SELECT retry.ready_at_ms - unixepoch('subsec') * 1000,
                            delivery.ready_at_ms - unixepoch('subsec') * 1000
                     FROM sync_destination_retries AS retry
                     CROSS JOIN sync_delivery_retries AS delivery
                     WHERE retry.destination_id = 'synthetic-team'
                       AND delivery.capture_id = 'rate-limited'",
                    [],
                    |row| Ok((row.get::<_, f64>(0)?, row.get::<_, f64>(1)?)),
                )
                .optional()
                .map_err(QueueError::from)
        })
        .await
        .unwrap()
        .expect("worker did not save both service retry deadlines");
    assert!((50_000.0..=60_000.0).contains(&denied));
    assert!((3_590_000.0..=3_600_000.0).contains(&limited));
    for id in ["denied", "rate-limited"] {
        let record = tokio::fs::read(tree.spool().join(id).join("record.json"))
            .await
            .unwrap();
        let saved: antiburn_cloud_capture::QueueEntry = serde_json::from_slice(&record).unwrap();
        assert!(saved.reservation_request.is_some());
        assert!(saved.reservation_id.is_none());
    }

    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .enqueue(vec![
            tree.pi(&server.service, "another-team-job", 8),
            tree.pi(&server.service, "another-personal-job", 7),
        ])
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        released(&queue, "another-personal-job").await
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.refused_reservations, ["denied", "rate-limited"]);
    assert_eq!(
        state
            .reserves
            .iter()
            .map(|(request, _)| request.identity.capture_id.as_str())
            .collect::<Vec<_>>(),
        ["healthy", "another-personal-job"]
    );
}

#[tokio::test]
async fn api_and_storage_throttles_survive_restart_and_resume_exact_uploads() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state
            .reservation_failures
            .insert("api".into(), ("503 Unavailable", "900"));
        state
            .fail_next_put
            .insert("storage".into(), ("429 Too Many Requests", &["1800"]));
    }
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .enqueue(vec![
            tree.pi(&server.service, "storage", 6),
            tree.pi(&server.service, "api", 5),
            tree.pi(&server.service, "healthy", 3),
        ])
        .await
        .unwrap();
    let authority = Arc::new(BearerRejectionAuthority::default());
    let run = async |queue: &Queue| {
        let factory = HttpTransportFactory::new(server.service.clone(), authority.clone()).unwrap();
        start(
            Runtime::open(
                queue.clone(),
                tree.spool(),
                Limits::default(),
                providers(),
                factory,
            )
            .await
            .unwrap(),
        )
    };
    let (stop, worker) = run(&queue).await;
    until_checked(&server, async || {
        released(&queue, "healthy").await
            && read_live_queue(
                async || test_failures(&queue, "storage").await,
                QueueError::Unavailable,
            )
            .await
                > 0
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .read::<_, QueueError>(|tx| {
            for (id, delay) in [("api", 900_000.0), ("storage", 1_800_000.0)] {
                let remaining: f64 = tx.query_row(
                    "SELECT ready_at_ms - unixepoch('subsec') * 1000
                     FROM sync_delivery_retries WHERE capture_id = ?1",
                    [id],
                    |row| row.get(0),
                )?;
                assert!(
                    (delay - 30_000.0..=delay).contains(&remaining),
                    "{id}: {remaining}"
                );
            }
            Ok(())
        })
        .await
        .unwrap();
    let failed_bytes = {
        let mut state = server.state.lock().unwrap();
        state.reservation_failures.clear();
        state.put_bytes["storage"]
    };
    queue
        .enqueue(vec![tree.pi(&server.service, "after-restart", 8)])
        .await
        .unwrap();
    let (stop, worker) = run(&queue).await;
    until_checked(&server, async || released(&queue, "after-restart").await).await;
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.put_bytes["storage"], failed_bytes);
        assert!(
            !state
                .reserves
                .iter()
                .any(|(request, _)| request.identity.capture_id == "api")
        );
    }
    // Expire both saved deadlines without waiting for wall time.
    queue
        .write::<_, QueueError>(|tx| {
            tx.execute("UPDATE sync_delivery_retries SET ready_at_ms = 0", [])?;
            tx.execute(
                "UPDATE sync_deliveries SET ready_at_ms = 0 WHERE capture_id IN ('storage', 'api')",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    until_checked(&server, async || {
        released(&queue, "storage").await && released(&queue, "api").await
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let receipt = queue
        .status("storage")
        .await
        .unwrap()
        .unwrap()
        .receipt
        .unwrap();
    assert!(receipt.status.integrity_accepted);
    assert_eq!(receipt.required_bytes, receipt.confirmed_bytes);
    let state = server.state.lock().unwrap();
    assert_eq!(
        state.put_bytes["storage"],
        failed_bytes + receipt.required_bytes
    );
    assert_eq!(
        state
            .reserves
            .iter()
            .filter(|(request, _)| request.identity.capture_id == "storage")
            .count(),
        1
    );
    assert!(authority.rejected_captures.lock().unwrap().is_empty());
}

#[tokio::test]
async fn invalid_storage_retry_hints_allow_recovery_with_local_backoff() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state
            .fail_next_put
            .insert("duplicate".into(), ("503 Unavailable", &["600", "900"]));
        state
            .fail_next_put
            .insert("malformed".into(), ("429 Too Many Requests", &["600s"]));
    }
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .enqueue(vec![
            tree.pi(&server.service, "duplicate", 2),
            tree.pi(&server.service, "malformed", 1),
        ])
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        released(&queue, "duplicate").await && released(&queue, "malformed").await
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    for id in ["duplicate", "malformed"] {
        assert_eq!(
            state
                .put_order
                .iter()
                .filter(|capture| *capture == id)
                .count(),
            3
        );
    }
}

#[tokio::test]
async fn failed_reservation_checkpoint_preserves_the_request_without_dispatch() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "reserve-checkpoint", 1);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    queue
        .write(|transaction| {
            transaction
                .execute_batch(
                    "CREATE TRIGGER reject_reservation_intent BEFORE UPDATE OF export_started
                     ON sync_deliveries BEGIN SELECT RAISE(ABORT, 'synthetic interruption'); END;",
                )
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    let (_stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .unwrap()
            .unwrap(),
        Err(RuntimeError::Queue(QueueError::Unavailable))
    ));
    assert!(server.state.lock().unwrap().reserves.is_empty());
    let record = tokio::fs::read(tree.spool().join("reserve-checkpoint/record.json"))
        .await
        .unwrap();
    let saved: antiburn_cloud_capture::QueueEntry = serde_json::from_slice(&record).unwrap();
    assert_eq!(
        saved.reservation_request.as_ref().unwrap().identity,
        delivery.identity
    );
    let deletion = tree.spool().join(".delete-reserve-checkpoint");
    tokio::fs::rename(tree.spool().join("reserve-checkpoint"), &deletion)
        .await
        .unwrap();

    queue
        .write(|transaction| {
            transaction
                .execute_batch("DROP TRIGGER reject_reservation_intent")
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        released(&queue, "reserve-checkpoint").await
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert!(!tokio::fs::try_exists(deletion).await.unwrap());
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(
        Some(&state.reserves[0].0),
        saved.reservation_request.as_ref()
    );
}

#[tokio::test]
async fn interrupted_frozen_records_block_without_stopping_other_deliveries() {
    enum Interruption {
        Cancelled,
        DamagedPart,
        MissingPart,
    }

    for interruption in [
        Interruption::Cancelled,
        Interruption::DamagedPart,
        Interruption::MissingPart,
    ] {
        let server = Loopback::start().await;
        let service = server.service.clone();
        let (tree, interrupted, healthy) = tokio::task::spawn_blocking(move || {
            let tree = Tree::new();
            let interrupted = tree.pi(&service, "interrupted", 2);
            let healthy = tree.pi(&service, "healthy", 1);
            (tree, interrupted, healthy)
        })
        .await
        .unwrap();
        let queue = Queue::open(tree.db_path()).await.unwrap();
        queue.enqueue(vec![interrupted]).await.unwrap();
        let put = server.stall_first_put("interrupted");
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        until_checked(&server, async || {
            server.state.lock().unwrap().in_flight == 1
        })
        .await;
        stop.send(true).unwrap();
        put.add_permits(1);
        worker.await.unwrap().unwrap();

        // Alter the saved data after open to exercise transfer checks.
        let runtime = tree
            .open(queue.clone(), &server.service, providers(), true)
            .await;
        let directory = tree.spool().join("interrupted");
        let record = directory.join("record.json");
        let mut entry: QueueEntry =
            serde_json::from_slice(&tokio::fs::read(&record).await.unwrap()).unwrap();
        if matches!(interruption, Interruption::Cancelled) {
            // Simulate the cancellation record saved before local deletion.
            entry.state = CaptureState::Cancelled;
            tokio::fs::write(&record, serde_json::to_vec(&entry).unwrap())
                .await
                .unwrap();
        } else {
            let confirmed = &entry.server_status.as_ref().unwrap().uploaded_parts;
            let (key, _) = entry
                .manifest
                .as_ref()
                .unwrap()
                .chunks()
                .find(|(key, _)| !confirmed.iter().any(|part| part.key == *key))
                .unwrap();
            let part = directory.join(format!("chunk-{}-{:05}.gz", key.stream_id, key.index));
            if matches!(interruption, Interruption::MissingPart) {
                tokio::fs::remove_file(part).await.unwrap();
            } else {
                let mut bytes = tokio::fs::read(&part).await.unwrap();
                bytes[0] ^= 1;
                tokio::fs::write(part, bytes).await.unwrap();
            }
        }
        queue.enqueue(vec![healthy]).await.unwrap();
        let (stop, worker) = start(runtime);
        until_checked(&server, async || {
            live_delivery_status(&queue, "interrupted")
                .await
                .unwrap()
                .state
                == DeliveryState::Blocked
                && released(&queue, "healthy").await
        })
        .await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        assert!(tokio::fs::try_exists(record).await.unwrap());
        let status = queue.status("interrupted").await.unwrap().unwrap();
        assert!(!status.spool_released);
        let state = server.state.lock().unwrap();
        assert_eq!(
            state
                .put_order
                .iter()
                .filter(|id| *id == "interrupted")
                .count(),
            1
        );
    }
}

#[tokio::test]
async fn verified_receipt_survives_failed_sqlite_commit_and_source_removal() {
    let server = Loopback::start().await;
    let service = server.service.clone();
    let (tree, delivery) = tokio::task::spawn_blocking(move || {
        let tree = Tree::new();
        let delivery = tree.pi(&service, "receipt", 1);
        (tree, delivery)
    })
    .await
    .unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .write(|transaction| {
            transaction
                .execute_batch(
                    "CREATE TRIGGER reject_test_receipt BEFORE UPDATE OF receipt ON sync_deliveries
         WHEN NEW.receipt IS NOT NULL
         BEGIN SELECT RAISE(ABORT, 'synthetic interruption'); END;",
                )
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (_stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .expect("worker did not stop after the receipt checkpoint failed")
            .unwrap(),
        Err(RuntimeError::Queue(_))
    ));
    let local = queue.status("receipt").await.unwrap().unwrap();
    assert_eq!(local.state, DeliveryState::Frozen);
    assert!(local.receipt.is_none());
    let entry_directory = tree.spool().join("receipt");
    assert!(
        tokio::fs::try_exists(entry_directory.join("record.json"))
            .await
            .unwrap()
    );
    assert!(
        tokio::fs::try_exists(entry_directory.join("chunk-transcript-00000.gz"))
            .await
            .unwrap()
    );
    tokio::fs::remove_file(delivery.locator.location)
        .await
        .unwrap();
    let deletion = tree.spool().join(".delete-receipt");
    tokio::fs::rename(&entry_directory, &deletion)
        .await
        .unwrap();
    queue
        .write(|transaction| {
            transaction
                .execute_batch("DROP TRIGGER reject_test_receipt")
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    let runtime = tree
        .open(queue.clone(), &server.service, Providers::new(), false)
        .await;
    assert!(
        tokio::fs::try_exists(deletion.join("record.json"))
            .await
            .unwrap()
    );
    let (stop, worker) = start(runtime);
    until_checked(&server, async || released(&queue, "receipt").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let final_status = queue.status("receipt").await.unwrap().unwrap();
    let receipt = final_status.receipt.as_ref().unwrap();
    assert_eq!(receipt.status.identity, delivery.identity);
    assert!(receipt.status.integrity_accepted);
    assert!(receipt.required_bytes > 0);
    assert_eq!(receipt.confirmed_bytes, receipt.required_bytes);
    assert!(!tokio::fs::try_exists(entry_directory).await.unwrap());
    assert!(!tokio::fs::try_exists(deletion).await.unwrap());
    let reopened = Queue::open(tree.db_path()).await.unwrap();
    assert_eq!(
        reopened.status("receipt").await.unwrap(),
        Some(final_status)
    );
}

#[tokio::test]
async fn a_failed_receipt_checkpoint_drains_the_other_transfer() {
    let server = Loopback::start().await;
    let service = server.service.clone();
    let (tree, deliveries) = tokio::task::spawn_blocking(move || {
        let tree = Tree::new();
        let deliveries = vec![
            tree.pi(&service, "fails", 2),
            tree.pi(&service, "drains", 1),
        ];
        (tree, deliveries)
    })
    .await
    .unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .write(|transaction| {
            transaction
                .execute_batch(
                    "CREATE TRIGGER reject_test_receipt BEFORE UPDATE OF receipt ON sync_deliveries
                 WHEN NEW.capture_id = 'fails' AND NEW.receipt IS NOT NULL
                 BEGIN SELECT RAISE(ABORT, 'synthetic interruption'); END;",
                )
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    let fails = server.stall_first_put("fails");
    let drains = server.stall_first_put("drains");
    queue.enqueue(deliveries).await.unwrap();
    let (_stop, mut worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 2
    })
    .await;
    fails.add_permits(1);
    let fails_record = tree.spool().join("fails/record.json");
    until_checked(&server, async || {
        let bytes = tokio::fs::read(&fails_record).await.unwrap();
        serde_json::from_slice::<serde_json::Value>(&bytes).unwrap()["state"] == "accepted"
    })
    .await;
    assert!(
        tokio::time::timeout(Duration::from_millis(100), &mut worker)
            .await
            .is_err()
    );
    drains.add_permits(1);
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(5), worker)
            .await
            .expect("worker did not stop after draining the other transfer")
            .unwrap(),
        Err(RuntimeError::Queue(_))
    ));
    let confirmed = queue
        .read(|transaction| {
            transaction
                .query_row(
                    "SELECT confirmed_bytes FROM sync_deliveries WHERE capture_id = 'drains'",
                    [],
                    |row| row.get::<_, u64>(0),
                )
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    assert!(confirmed > 0);
}

struct CountProvider {
    calls: Arc<AtomicUsize>,
}

impl CaptureProvider for CountProvider {
    fn reopen(&self, locator: &SourceLocator, limits: &Limits) -> Result<Candidate, CaptureError> {
        self.calls.fetch_add(1, Ordering::Relaxed);
        provider(locator.format).reopen(locator, limits)
    }

    fn check_frozen(
        &self,
        locator: &SourceLocator,
        claim: &SpoolClaim,
    ) -> Result<(), CaptureError> {
        provider(locator.format).check_frozen(locator, claim)
    }
}

#[cfg(windows)]
fn check_store_identities(locator: &SourceLocator, candidate: &Candidate) {
    use CaptureSourceKind::*;
    use antiburn_cloud_capture::windows::{open_source, queue_file_identity};

    let identity = |path: &Path, directory| {
        queue_file_identity(&open_source(path, directory).unwrap()).unwrap()
    };
    let root = match locator.format {
        CodexJsonl => locator
            .location
            .ancestors()
            .find(|p| p.ends_with("sessions"))
            .unwrap(),
        PiJsonl => locator.location.parent().unwrap(),
        _ => &locator.location,
    };
    let mut expected = vec![identity(root, locator.format != OpenCodeSqliteV2)];
    match locator.format {
        CursorIdeComposer => {
            let user = root.ancestors().nth(2).unwrap();
            expected.push(identity(&root.join("state.vscdb"), false));
            expected.push(identity(
                &user.join("globalStorage").join("state.vscdb"),
                false,
            ));
        }
        CursorCliAgentJsonl => {
            let cursor = root.ancestors().nth(3).unwrap();
            expected.push(identity(&cursor.join("chats"), true));
        }
        _ => {}
    }
    assert_eq!(candidate.store_identities(root).unwrap(), expected);
}

#[tokio::test]
async fn all_source_setups_reach_exact_workspace_receipts() {
    use CaptureSourceKind::*;
    use antiburn_cloud_capture::activity::ActivityEvidence;
    use antiburn_cloud_sync::{
        policy::{
            Activity, Coverage, FolderChoice, FolderDecision, FolderEvidence, FolderRoutes,
            PolicyOwner, RouteEvidence, SaveAuthority, SourceEvidence, Workspace,
        },
        queue::{SourceObservation, SourcePage},
    };

    const APPROVED_AT: i64 = 1_767_225_600_000;
    const READ_AT: i64 = APPROVED_AT + 10_000;
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let scopes = [
        "claude",
        "codex",
        "pi",
        "opencode",
        "cursor-ide",
        "cursor-desktop",
        "cursor-cli",
    ];
    let owner = PolicyOwner {
        issuer: server.service.issuer.clone(),
        resource: server.service.resource.clone(),
        account_id: "synthetic-account".into(),
    };
    let workspace = Workspace {
        owner: owner.clone(),
        id: "synthetic-personal".into(),
        membership_generation: None,
    };
    let folder = "synthetic-project";
    let policy = queue
        .save_policy(
            &owner,
            0,
            [(
                folder.into(),
                FolderChoice {
                    id: folder.into(),
                    parent: None,
                    decision: FolderDecision::Approved {
                        workspace: workspace.clone(),
                        source_scopes: scopes.into_iter().map(str::to_owned).collect(),
                        inherited: false,
                        routes: FolderRoutes::Full { origin: None },
                    },
                },
            )]
            .into(),
            SaveAuthority {
                workspaces: [workspace.clone()].into(),
                folder_scopes: scopes
                    .into_iter()
                    .map(|scope| (folder.into(), scope.into()))
                    .collect(),
                ..SaveAuthority::default()
            },
            APPROVED_AT,
        )
        .await
        .unwrap();
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);

    let claude = tree.materialize("claude", ClaudeJsonl);
    let claude_root = locator(ClaudeJsonl, claude, "synthetic-main-session", "claude");
    let mut claude_child = claude_root.clone();
    claude_child.native_agent_id = Some("synthetic-worker".into());
    let codex = tree
        .materialize("codex", CodexJsonl)
        .join("2026/01/01/rollout-2026-01-01T00-00-00-019b76da-a801-7000-8000-000000000002.jsonl");
    let cursor_desktop =
        fixtures::materialize_cursor_desktop(Path::new(PACKAGE), &tree.root, &tree.project);
    let cases = [
        claude_root,
        claude_child,
        locator(
            CodexJsonl,
            codex,
            "019b76da-a801-7000-8000-000000000002",
            "codex",
        ),
        locator(
            OpenCodeSqliteV2,
            tree.materialize("opencode", OpenCodeSqliteV2),
            "synthetic-opencode-session",
            "opencode",
        ),
        locator(
            CursorIdeComposer,
            tree.materialize("cursor-ide", CursorIdeComposer),
            "synthetic-ide-composer",
            "cursor-ide",
        ),
        locator(
            CursorIdeComposer,
            cursor_desktop,
            fixtures::CURSOR_DESKTOP_SESSION_ID,
            "cursor-desktop",
        ),
        locator(
            CursorCliAgentJsonl,
            tree.materialize("cursor-cli", CursorCliAgentJsonl),
            fixtures::CURSOR_CLI_SESSION_ID,
            "cursor-cli",
        ),
    ];
    let limits = Limits::default();
    let pi = tree.pi(&server.service, "pi", 1);
    let approved = tree.project.canonicalize().unwrap();
    let mut scopes = std::collections::BTreeMap::<String, Vec<_>>::new();
    for locator in cases.into_iter().chain([pi.locator]) {
        let mut candidate = ProjectSelection::new(vec![approved.clone()])
            .unwrap()
            .admit(&provider(locator.format).reopen(&locator, &limits).unwrap())
            .unwrap()
            .unwrap();
        #[cfg(windows)]
        check_store_identities(&locator, &candidate);
        let source_id = candidate.source_id().to_owned();
        let (activity, relationship) = candidate.activity_with_proof(&limits).unwrap();
        let ActivityEvidence::Verified {
            latest_unix_millis,
            fingerprint,
        } = activity
        else {
            panic!(
                "expected owned activity for {} in {}",
                locator.native_session_id, locator.source_scope_id
            );
        };
        assert!((APPROVED_AT..=READ_AT).contains(&latest_unix_millis));
        let source_scope = locator.source_scope_id.clone();
        let mut observation = SourceObservation {
            verified_no_work: false,
            fence: queue
                .begin_observation(&owner, &source_id)
                .await
                .unwrap()
                .unwrap(),
            source_id,
            locator,
            source_version: candidate.capture_version(&limits).unwrap(),
            title_fingerprint: None,
            evidence: SourceEvidence {
                source_scope,
                read_at_ms: READ_AT,
                activity: Some(Activity {
                    id: fingerprint,
                    unix_millis: latest_unix_millis,
                    first_read_at_ms: READ_AT,
                }),
                routes: vec![RouteEvidence::OwnedCwd(FolderEvidence {
                    folders: vec![folder.into()],
                    checkout_origin: None,
                })],
                routes_complete: true,
            },
            recorded_cwds: Some(
                candidate
                    .project_evidence()
                    .unwrap()
                    .project_paths()
                    .to_vec(),
            ),
            capture_folders: candidate.admitted_project_paths().to_vec(),
            folder_proofs: Default::default(),
            pi_origin_cwd: None,
        };
        observation.bind_relationship(&relationship).unwrap();
        scopes
            .entry(observation.evidence.source_scope.clone())
            .or_default()
            .push(observation);
    }
    let mut expected: std::collections::BTreeMap<_, _> = scopes
        .values()
        .flatten()
        .map(|source| (source.source_id.clone(), source.locator.clone()))
        .collect();
    for (root, observations) in scopes {
        let expected_deliveries = observations.len();
        let result = queue
            .submit_source_page(SourcePage {
                owner: owner.clone(),
                revision: policy.revision,
                root,
                expected_sequence: 0,
                next_cursor: None,
                coverage: Coverage {
                    discovering: false,
                    gaps: Default::default(),
                },
                observations,
            })
            .await
            .unwrap();
        assert_eq!(result.new_deliveries, expected_deliveries);
    }
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 8);
    let mut providers = providers();
    let synthetic_calls = Arc::new(AtomicUsize::new(0));
    providers.insert(
        PiJsonl,
        Arc::new(CountProvider {
            calls: synthetic_calls.clone(),
        }),
    );
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers, true)
            .await,
    );
    until_checked(&server, async || {
        let progress = read_live_queue(
            async || queue.policy_progress(&owner).await,
            PolicyError::StorageUnavailable,
        )
        .await;
        progress.uploads_left == 0
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(synthetic_calls.load(Ordering::Relaxed), 1);
    drop(queue);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let reservations = server.state.lock().unwrap().reserves.clone();
    assert_eq!(reservations.len(), 8);
    for (request, _) in reservations {
        let locator = expected.remove(&request.identity.source_id).unwrap();
        assert_eq!(request.identity.destination_id, workspace.id);
        assert_eq!(
            request.membership_generation,
            workspace.membership_generation
        );
        assert_eq!(request.source_format, locator.format.upload_names().1);
        assert_eq!(request.native_session_id, locator.native_session_id);
        let id = &request.identity.capture_id;
        let receipt = queue.status(id).await.unwrap().unwrap().receipt.unwrap();
        assert_eq!(receipt.status.identity, request.identity);
        assert!(receipt.status.integrity_accepted);
    }
    assert!(expected.is_empty());
}

#[tokio::test]
async fn desktop_queue_shares_the_open_store_and_never_recreates_it() {
    let tree = Tree::new();
    #[cfg(windows)]
    let parent = tree.root.join("queue");
    #[cfg(unix)]
    let parent = tree.root.clone();
    let profile = parent.join("ai.antiburn.desktop");
    fs::create_dir(&profile).unwrap();
    let database = profile.join("antiburn.sqlite3");
    assert!(Queue::open_desktop(database.clone()).await.is_err());
    assert!(!database.exists());

    let desktop = rusqlite::Connection::open(&database).unwrap();
    desktop
        .execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE session (id TEXT);")
        .unwrap();
    let queue = Queue::open_desktop(database.clone()).await.unwrap();
    queue
        .write::<_, QueueError>(|tx| {
            tx.execute("INSERT INTO session VALUES ('synthetic')", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let count: i64 = desktop
        .query_row(
            "SELECT count(*) FROM session LEFT JOIN sync_deliveries ON source_id = session.id",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(count, 1);
    #[cfg(windows)]
    assert!(Queue::open(database.clone()).await.is_err());
    drop(desktop);
    fs::remove_file(&database).unwrap();
    assert!(queue.status("missing").await.is_err());
    assert!(!database.exists());
}

#[cfg(windows)]
#[tokio::test]
async fn windows_queue_reopens_while_sidecar_handles_outlive_the_last_connection() {
    let tree = Tree::new();
    let database = tree.db_path();
    let queue = Queue::open(database.clone()).await.unwrap();
    let (wal, shm) = queue
        .write::<_, QueueError>(move |tx| {
            tx.execute_batch(
                "CREATE TABLE sidecar_test (value INTEGER NOT NULL);
                 INSERT INTO sidecar_test VALUES (42);",
            )?;
            // File::open allows delete sharing on Windows, as does the queue's
            // sidecar probe. Keep both handles past the last SQLite close.
            let wal = fs::File::open(database.with_file_name("cloud.sqlite-wal")).unwrap();
            let shm = fs::File::open(database.with_file_name("cloud.sqlite-shm")).unwrap();
            Ok((wal, shm))
        })
        .await
        .unwrap();

    let wal = tokio::fs::File::from_std(wal);
    let wal_size_after_close = wal.metadata().await.unwrap().len();
    let value = queue
        .read::<_, QueueError>(|tx| {
            Ok(tx.query_row("SELECT value FROM sidecar_test", [], |row| {
                row.get::<_, i64>(0)
            })?)
        })
        .await
        .unwrap();
    assert_eq!(value, 42);
    assert_eq!(wal_size_after_close, 0);
    drop((wal, shm));
}

#[cfg(windows)]
#[tokio::test]
async fn windows_queue_rejects_linked_database_and_sidecar_before_migration() {
    let tree = Tree::new();
    let database = tree.db_path();
    let original = tree.root.join("do-not-open.sqlite");
    fs::write(&original, b"synthetic untouched database").unwrap();
    fs::hard_link(&original, &database).unwrap();
    assert!(Queue::open(database.clone()).await.is_err());
    assert_eq!(
        fs::read(&original).unwrap(),
        b"synthetic untouched database"
    );
    fs::remove_file(&database).unwrap();

    let sidecar = database.with_file_name("cloud.sqlite-wal");
    fs::hard_link(&original, &sidecar).unwrap();
    assert!(Queue::open(database.clone()).await.is_err());
    assert!(!database.exists());
    assert_eq!(
        fs::read(&original).unwrap(),
        b"synthetic untouched database"
    );
    fs::remove_file(sidecar).unwrap();

    let queue = Queue::open(database).await.unwrap();
    let server = Loopback::start().await;
    let worker = tree
        .open(queue.clone(), &server.service, providers(), true)
        .await;
    let second = Runtime::open(
        queue,
        tree.spool(),
        Limits::default(),
        providers(),
        HttpTransportFactory::new(
            server.service.clone(),
            Arc::new(TestAuthority {
                online: true,
                malformed_manifest_authorized: None,
            }),
        )
        .unwrap(),
    )
    .await;
    assert!(matches!(second, Err(RuntimeError::Queue(_))));
    drop(worker);
}
