#![cfg(all(unix, feature = "cloud", debug_assertions))]

use antiburn_cloud_capture::{
    BuiltinProvider, Candidate, CaptureIdentity, CaptureProvider, CaptureSourceKind, CaptureState,
    Error as CaptureError, Limits, ProjectSelection, QueueEntry, SourceLocator, TransportError,
};
use antiburn_cloud_sync::{
    queue::{Delivery, DeliveryState, Queue, QueueError, Service},
    runtime::{Providers, Runtime, RuntimeError},
    transport::{Authority, HttpTransportFactory, Operation},
};
use async_trait::async_trait;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    sync::{Semaphore, watch},
    task::JoinHandle,
};

#[path = "../../../fixtures/cloud/six-routes/materialize.rs"]
mod fixtures;
#[path = "support/loopback.rs"]
mod loopback;

use loopback::Loopback;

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
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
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
        self.root.join("cloud.sqlite")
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
            HttpTransportFactory::new(service.clone(), Arc::new(TestAuthority { online })).unwrap(),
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
        format,
        location,
        native_session_id: native_id.into(),
        native_agent_id: None,
        source_scope_id: scope.into(),
    }
}

fn provider(format: CaptureSourceKind) -> BuiltinProvider {
    BuiltinProvider::new(format, Some(|_| Ok(())))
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

    async fn authorize(&self, delivery: &Delivery, _: Operation) -> Result<String, TransportError> {
        self.check_source(delivery)?;
        assert_eq!(delivery.identity.account_id, "synthetic-account");
        if delivery.identity.destination_id == "synthetic-team" {
            assert_eq!(delivery.approval_ids, [2, 3].into());
        } else {
            assert_eq!(delivery.approval_ids, [1].into());
        }
        Ok("synthetic-access".into())
    }
}

fn start(
    runtime: Runtime<HttpTransportFactory>,
) -> (watch::Sender<bool>, JoinHandle<Result<(), RuntimeError>>) {
    let (stop, receiver) = watch::channel(false);
    (stop, tokio::spawn(runtime.run(receiver)))
}

async fn until(server: &Loopback, mut ready: impl AsyncFnMut() -> bool) {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            server.check();
            if ready().await {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("worker did not reach the expected state");
}

async fn released(queue: &Queue, id: &str) -> bool {
    queue
        .status(id)
        .await
        .unwrap()
        .is_some_and(|status| status.spool_released)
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
        fs::write(path, source.replace("00:00:04.000Z", "00:00:05.000Z")).unwrap();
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
    until(&server, async || {
        queue.status("original").await.unwrap().unwrap().state == DeliveryState::Stale
    })
    .await;
    assert!(server.state.lock().unwrap().reserves.is_empty());
    assert_eq!(queue.enqueue(vec![original]).await.unwrap(), 0);
    assert_eq!(queue.enqueue(vec![refreshed]).await.unwrap(), 1);
    until(&server, async || released(&queue, "refreshed").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(server.state.lock().unwrap().reserves.len(), 1);
}

#[tokio::test]
async fn renews_a_part_grant_and_replays_pending_finalization_after_restart() {
    let server = Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state.part_grant_requires_renewal = true;
        state.defer_first_finalization = true;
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
    until(&server, async || {
        server.state.lock().unwrap().finalizations == 1
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until(&server, async || released(&queue, "recovery").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let retained_replay = queue
        .read(|transaction| {
            Ok::<_, QueueError>(transaction.query_row(
                "SELECT EXISTS (
                    SELECT 1 FROM sync_finalization_replays WHERE capture_id = 'recovery'
                )",
                [],
                |row| row.get::<_, bool>(0),
            )?)
        })
        .await
        .unwrap();
    assert!(!retained_replay);
    let state = server.state.lock().unwrap();
    assert_eq!(state.renewals, 1);
    assert_eq!(state.finalizations, 2);
    assert_eq!(state.reserves.len(), 1);
}

#[tokio::test]
async fn newest_ready_across_workspaces_and_two_distinct_puts() {
    let tree = Tree::new();
    let server = Loopback::start().await;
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
    until(&server, async || {
        server.state.lock().unwrap().in_flight == 2
    })
    .await;
    until(&server, async || {
        queue.status("oldest").await.unwrap().unwrap().state == DeliveryState::Frozen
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
    until(&server, async || {
        queue.status("later").await.unwrap().unwrap().state == DeliveryState::Frozen
    })
    .await;
    newest.add_permits(1);
    until(&server, async || {
        server.state.lock().unwrap().put_order.len() >= 3
    })
    .await;
    assert_eq!(server.state.lock().unwrap().put_order[2], "later");
    assert_eq!(server.state.lock().unwrap().in_flight, 2);
    hold_later.add_permits(1);
    second.add_permits(1);
    until(&server, async || released(&queue, "oldest").await).await;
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
    until(&server, async || waiting.load(Ordering::Acquire)).await;
    until(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    release_upload.add_permits(1);
    until(&server, async || released(&queue, "upload-first").await).await;
    assert_eq!(
        queue.status("export-waits").await.unwrap().unwrap().state,
        DeliveryState::Selected
    );
    release_export.add_permits(1);
    until(&server, async || released(&queue, "export-waits").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn lost_reservation_replays_exact_request_after_restart() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().lose_first_reservation = true;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "lost-reserve", 2);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(&server, async || {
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
    until(&server, async || released(&queue, "lost-reserve").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 2);
    assert_eq!(state.reserves[0], state.reserves[1]);
    assert_eq!(state.reserves[1].0.identity, delivery.identity);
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
    until(&server, async || released(&queue, "healthy").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let (denied, limited) = queue
        .read(|transaction| {
            transaction
                .query_row(
                    "SELECT retry.ready_at_ms - unixepoch('subsec') * 1000,
                            delivery.ready_at_ms - unixepoch('subsec') * 1000
                     FROM sync_destination_retries AS retry
                     CROSS JOIN sync_deliveries AS delivery
                     WHERE retry.destination_id = 'synthetic-team'
                       AND delivery.capture_id = 'rate-limited'",
                    [],
                    |row| Ok((row.get::<_, f64>(0)?, row.get::<_, f64>(1)?)),
                )
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    assert!((50_000.0..=60_000.0).contains(&denied));
    assert!((290_000.0..=300_000.0).contains(&limited));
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
    until(&server, async || {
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
    until(&server, async || {
        released(&queue, "reserve-checkpoint").await
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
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
        until(&server, async || {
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
        until(&server, async || {
            queue.status("interrupted").await.unwrap().unwrap().state == DeliveryState::Blocked
                && released(&queue, "healthy").await
        })
        .await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        assert!(tokio::fs::try_exists(record).await.unwrap());
        assert!(!released(&queue, "interrupted").await);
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
    queue
        .write(|transaction| {
            transaction
                .execute_batch("DROP TRIGGER reject_test_receipt")
                .map_err(QueueError::from)
        })
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), false)
            .await,
    );
    until(&server, async || released(&queue, "receipt").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let final_status = queue.status("receipt").await.unwrap().unwrap();
    let receipt = final_status.receipt.as_ref().unwrap();
    assert_eq!(receipt.status.identity, delivery.identity);
    assert!(receipt.status.integrity_accepted);
    assert!(receipt.required_bytes > 0);
    assert_eq!(receipt.confirmed_bytes, receipt.required_bytes);
    assert!(!tokio::fs::try_exists(entry_directory).await.unwrap());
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
    until(&server, async || {
        server.state.lock().unwrap().in_flight == 2
    })
    .await;
    fails.add_permits(1);
    let fails_record = tree.spool().join("fails/record.json");
    until(&server, async || {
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
}

#[tokio::test]
async fn all_source_setups_reach_exact_workspace_receipts() {
    let server = Loopback::start().await;
    let service = server.service.clone();
    let (tree, deliveries) = tokio::task::spawn_blocking(move || all_source_deliveries(&service))
        .await
        .unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(deliveries.clone()).await.unwrap();
    let mut providers = providers();
    let synthetic_calls = Arc::new(AtomicUsize::new(0));
    providers.insert(
        CaptureSourceKind::PiJsonl,
        Arc::new(CountProvider {
            calls: synthetic_calls.clone(),
        }),
    );
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers, true)
            .await,
    );
    for delivery in &deliveries {
        let id = &delivery.identity.capture_id;
        until(&server, async || released(&queue, id).await).await;
        let receipt = queue.status(id).await.unwrap().unwrap().receipt.unwrap();
        assert_eq!(receipt.status.identity, delivery.identity);
        assert!(receipt.status.integrity_accepted);
    }
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(synthetic_calls.load(Ordering::Relaxed), 1);
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 8);
    for (request, _) in &state.reserves {
        let selected = deliveries
            .iter()
            .find(|delivery| delivery.identity == request.identity)
            .unwrap();
        assert_eq!(
            request.source_format,
            selected.locator.format.upload_names().1
        );
        assert_eq!(
            request.native_session_id,
            selected.locator.native_session_id
        );
        assert_eq!(
            request.membership_generation,
            selected.membership_generation
        );
    }
}

fn all_source_deliveries(service: &Service) -> (Tree, Vec<Delivery>) {
    use CaptureSourceKind::*;
    let tree = Tree::new();
    let claude = tree.materialize("claude", ClaudeJsonl);
    let claude_root = locator(ClaudeJsonl, claude, "synthetic-main-session", "claude");
    let mut claude_child = claude_root.clone();
    claude_child.native_agent_id = Some("synthetic-worker".into());
    let codex = tree
        .materialize("codex", CodexJsonl)
        .join("2026/01/01/rollout-2026-01-01T00-00-00-019b76da-a801-7000-8000-000000000002.jsonl");
    let cursor_desktop = tree.materialize("cursor-desktop", CursorIdeComposer);
    let desktop_global = cursor_desktop
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("globalStorage/state.vscdb");
    rusqlite::Connection::open(desktop_global)
        .unwrap()
        .execute_batch(include_str!(
            "../../../fixtures/cloud/cursor/ide-chunked.sql"
        ))
        .unwrap();
    let cases = [
        ("claude", claude_root),
        ("claude-child", claude_child),
        (
            "codex",
            locator(
                CodexJsonl,
                codex,
                "019b76da-a801-7000-8000-000000000002",
                "codex",
            ),
        ),
        (
            "opencode",
            locator(
                OpenCodeSqliteV2,
                tree.materialize("opencode", OpenCodeSqliteV2),
                "synthetic-opencode-session",
                "opencode",
            ),
        ),
        (
            "cursor-ide",
            locator(
                CursorIdeComposer,
                tree.materialize("cursor-ide", CursorIdeComposer),
                "synthetic-ide-composer",
                "cursor-ide",
            ),
        ),
        (
            "cursor-desktop",
            locator(
                CursorIdeComposer,
                cursor_desktop,
                "synthetic-chunked",
                "cursor-desktop",
            ),
        ),
        (
            "cursor-cli",
            locator(
                CursorCliAgentJsonl,
                tree.materialize("cursor-cli", CursorCliAgentJsonl),
                fixtures::CURSOR_CLI_SESSION_ID,
                "cursor-cli",
            ),
        ),
    ];
    let mut deliveries = vec![tree.pi(service, "pi", 1)];
    deliveries.extend(
        cases
            .into_iter()
            .enumerate()
            .map(|(index, (id, locator))| tree.delivery(service, id, index as i64 + 2, locator)),
    );
    (tree, deliveries)
}
