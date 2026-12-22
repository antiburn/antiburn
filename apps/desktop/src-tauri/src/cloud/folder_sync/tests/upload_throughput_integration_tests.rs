//! Measure synthetic Desktop uploads through committed receipts. Report aggregates only.
use super::*;
use crate::cloud::engine::execution_http_tests::upload_engine;
use std::time::Instant;
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    task::JoinSet,
};

const PERSONAL: &str = "00000000-0000-0000-0000-000000000001";
const TEAM: &str = "00000000-0000-0000-0000-000000000002";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Destination {
    Personal,
    Team,
    RevokeAfterFirstPart,
}

struct Revocation {
    capture: Arc<Mutex<loopback::State>>,
    denied: tokio::sync::Notify,
}

#[derive(Default)]
struct Metrics {
    connections: usize,
    workspace_checks: usize,
    workspace_time: Duration,
    preparation: Duration,
    transfer: Duration,
    accepted: usize,
}

#[derive(Clone)]
struct Observer {
    metrics: Arc<Mutex<Metrics>>,
    completed: watch::Sender<usize>,
}

struct Turn {
    observer: Observer,
    preparing: bool,
    start: Instant,
}

impl SyncObserver for Observer {
    fn claim(
        &self,
        _: &rusqlite::Transaction<'_>,
        _: &Delivery,
        preparing: bool,
    ) -> Option<Box<dyn DeliveryActivity>> {
        Some(Box::new(Turn {
            observer: self.clone(),
            preparing,
            start: Instant::now(),
        }))
    }
}

impl DeliveryActivity for Turn {
    fn accepted(&self, source: AcceptedSource) {
        assert!(source.newly_uploaded && source.settled());
        let mut metrics = self.observer.metrics.lock().unwrap();
        metrics.accepted += 1;
        self.observer.completed.send_replace(metrics.accepted);
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        let mut metrics = self.observer.metrics.lock().unwrap();
        if self.preparing {
            metrics.preparation += self.start.elapsed();
        } else {
            metrics.transfer += self.start.elapsed();
        }
    }
}

fn workspace_response(team: bool) -> String {
    let mut workspaces = vec![serde_json::json!({
        "workspace_id": PERSONAL, "name":"Personal", "type":"personal", "membership_generation":null
    })];
    if team {
        workspaces.push(serde_json::json!({
            "workspace_id": TEAM, "name":"Team", "type":"team", "membership_generation":"current"
        }));
    }
    let body = serde_json::json!({"workspaces": workspaces}).to_string();
    format!(
        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
        body.len()
    )
}

async fn workspace_connection(
    stream: TcpStream,
    metrics: Arc<Mutex<Metrics>>,
    delay: Duration,
    revocation: Option<Arc<Revocation>>,
) {
    metrics.lock().unwrap().connections += 1;
    // Charge one extra round trip for each new workspace connection.
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let mut reader = BufReader::new(stream);
    let eligible = workspace_response(true);
    let personal = workspace_response(false);
    let mut line = String::new();
    loop {
        line.clear();
        if reader.read_line(&mut line).await.unwrap() == 0 {
            return;
        }
        let start = Instant::now();
        assert!(line == "GET /v1/captures/destinations HTTP/1.1\r\n");
        let mut authorized = false;
        loop {
            line.clear();
            assert!(reader.read_line(&mut line).await.unwrap() > 0);
            if line == "\r\n" {
                break;
            }
            if let Some((name, value)) = line.split_once(':')
                && name.eq_ignore_ascii_case("authorization")
            {
                assert!(!authorized && value.trim() == "Bearer synthetic-access");
                authorized = true;
            }
        }
        assert!(authorized);
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        // The first status read precedes the PUT. The next one confirms it.
        let denied = revocation.as_ref().filter(|change| {
            let state = change.capture.lock().unwrap();
            !state.put_order.is_empty() && state.status_reads.len() >= 2
        });
        let response = if denied.is_some() {
            &personal
        } else {
            &eligible
        };
        reader
            .get_mut()
            .write_all(response.as_bytes())
            .await
            .unwrap();
        if let Some(change) = denied {
            change.denied.notify_one();
        }
        let mut counts = metrics.lock().unwrap();
        counts.workspace_checks += 1;
        counts.workspace_time += start.elapsed();
    }
}

async fn settings_remaining(queue: &Queue, owner: &PolicyOwner) -> usize {
    let owner = owner.clone();
    queue
        .read(move |tx| -> anyhow::Result<_> {
            let approved =
                antiburn_cloud_sync::policy::PolicyStore::approved_workspaces(tx, &owner)?;
            Ok(status::progress_with_access(tx, &owner, &approved, None)?.sessions_left)
        })
        .await
        .unwrap()
}

fn pi_sessions(root: &Path, project: &Path, owner: &PolicyOwner, count: usize) -> RootScope {
    let path = fixtures::materialize(
        Path::new(PACKAGE),
        root,
        project,
        CaptureSourceKind::PiJsonl,
    );
    let template = path.join("2026-01-01T00-00-00-000Z_synthetic-pi-session.jsonl");
    let text = fs::read_to_string(&template).unwrap();
    for i in 1..count {
        let id = format!("synthetic-pi-{i}");
        fs::write(
            path.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl")),
            text.replace("synthetic-pi-session", &id),
        )
        .unwrap();
    }
    RootScope {
        source_scope_id: source_scan::scope_at(owner, SourceKind::PiJsonl, &path).unwrap(),
        path: path.to_str().unwrap().into(),
        source_kind: SourceKind::PiJsonl,
    }
}

async fn serve_workspaces(
    listener: TcpListener,
    counters: Arc<Mutex<Metrics>>,
    delay: Duration,
    revocation: Option<Arc<Revocation>>,
) {
    let mut clients = JoinSet::new();
    loop {
        tokio::select! {
            result = listener.accept() => {
                let (stream, _) = result.unwrap();
                clients.spawn(workspace_connection(stream, counters.clone(), delay, revocation.clone()));
            }
            Some(result) = clients.join_next() => result.unwrap(),
        }
    }
}

async fn measure(destination: Destination, count: usize, delay: Duration) {
    let team = destination != Destination::Personal;
    let server = loopback::Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state.round_trip = delay;
        state.attempt = Some((
            "00000000-0000-4000-8000-000000000001",
            "2099-01-01T00:00:00Z",
        ));
    }
    let owner = PolicyOwner {
        issuer: server.service.issuer.clone(),
        resource: server.service.resource.clone(),
        account_id: "synthetic-user".into(),
    };
    let workspace = Workspace {
        owner: owner.clone(),
        id: if team { TEAM } else { PERSONAL }.into(),
        membership_generation: team.then(|| "current".into()),
    };
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::tests::desktop_profile(&temp);
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let store = crate::store::Store::open(&root).unwrap();
    store.initialize_cloud_setup().unwrap();
    let source = pi_sessions(&root, &project, &owner, count);
    let database = crate::store::database_path(&root);
    let queue = open_queue(database.clone()).await.unwrap();
    approve_project(
        &queue,
        &workspace,
        &project,
        std::slice::from_ref(&source),
        None,
    )
    .await;
    let started = Instant::now();
    assert_eq!(
        scan_sources(&queue, &owner, vec![source.clone()])
            .await
            .len(),
        count
    );
    let selection = started.elapsed();
    drop(queue);
    let queue = open_queue(database).await.unwrap();
    assert_eq!(settings_remaining(&queue, &owner).await, count);

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let engine = upload_engine(&root, &owner.resource, listener.local_addr().unwrap());
    let metrics = Arc::new(Mutex::new(Metrics::default()));
    let revocation = (destination == Destination::RevokeAfterFirstPart).then(|| {
        Arc::new(Revocation {
            capture: server.state.clone(),
            denied: tokio::sync::Notify::new(),
        })
    });
    let destinations = tokio::spawn(serve_workspaces(
        listener,
        metrics.clone(),
        delay,
        revocation.clone(),
    ));
    let authority = authority::DesktopAuthority::synthetic(store, engine);
    let factory = HttpTransportFactory::new(server.service.clone(), Arc::new(authority)).unwrap();
    let (completed, mut receipts) = watch::channel(0);
    let runtime = Runtime::open(
        queue.clone(),
        root.join("spool"),
        Limits::default(),
        worker::providers(),
        factory,
    )
    .await
    .unwrap()
    .with_observer(Arc::new(Observer {
        metrics: metrics.clone(),
        completed,
    }));
    let (stop, stopping) = watch::channel(false);
    let worker = tokio::spawn(runtime.run(stopping));
    if let Some(change) = &revocation {
        tokio::time::timeout(Duration::from_secs(30), async {
            change.denied.notified().await;
            // Wait for the worker to save the denial before stopping it. Shutdown
            // must not be the reason the second grant never reaches the server.
            let mut changes = queue.subscribe_changes();
            while !queue
                .read(|tx| -> anyhow::Result<bool> {
                    Ok(tx.query_row(
                        "SELECT EXISTS (SELECT 1 FROM sync_deliveries WHERE state = 'frozen'
                        AND confirmed_bytes > 0 AND confirmed_bytes < required_bytes
                        AND failures > 0 AND receipt IS NULL)",
                        [],
                        |row| row.get(0),
                    )?)
                })
                .await
                .unwrap()
            {
                changes.changed().await.unwrap();
            }
        })
        .await
        .expect("Desktop did not save the denied transfer after part confirmation");
    } else {
        let _ = tokio::time::timeout(
            Duration::from_secs(30 + 6 * count as u64),
            receipts.wait_for(|n| *n >= count),
        )
        .await
        .expect("receipt deadline expired")
        .unwrap();
    }
    let elapsed = started.elapsed();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    destinations.abort();
    assert!(destinations.await.unwrap_err().is_cancelled());
    server.check();
    if revocation.is_some() {
        assert_eq!(settings_remaining(&queue, &owner).await, 1);
        let state = server.state.lock().unwrap();
        assert_eq!(state.part_grants, 1);
        assert_eq!(state.put_body_starts.len(), 1);
        assert!(state.finalizations.is_empty());
        assert_eq!(metrics.lock().unwrap().accepted, 0);
        return;
    }
    assert_eq!(settings_remaining(&queue, &owner).await, 0);
    assert_eq!(
        scan_sources(&queue, &owner, vec![source]).await.len(),
        count
    );
    assert_eq!(settings_remaining(&queue, &owner).await, 0);
    let mut confirmed = 0;
    let captures = family_replay::captures(&queue).await;
    assert_eq!(captures.len(), count);
    for id in captures.keys() {
        let receipt = queue.status(id).await.unwrap().unwrap().receipt.unwrap();
        assert!(receipt.status.integrity_accepted);
        assert_eq!(receipt.required_bytes, receipt.confirmed_bytes);
        confirmed += receipt.confirmed_bytes;
    }
    let stats = metrics.lock().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(stats.accepted, count);
    assert_eq!(state.reserves.len(), count);
    assert_eq!(state.put_body_bytes, confirmed);
    if team {
        assert_eq!(
            stats.workspace_checks,
            state.control_requests + state.put_order.len()
        );
        assert!(stats.connections < stats.workspace_checks);
    } else {
        assert_eq!(stats.workspace_checks, 0);
    }
    println!(
        "team={team} rtt_ms={} accepted={} elapsed_ms={} sources_per_minute={:.1} confirmed_bytes={} bytes_per_second={:.1} selection_ms={} preparation_lane_ms={} transfer_lane_ms={} workspace_ms={} workspace_connections={} workspace_checks={} controls={} capabilities={} reservations={} manifests={} statuses={} grants={} puts={} finalizations={} peak_requests={}",
        delay.as_millis(),
        stats.accepted,
        elapsed.as_millis(),
        count as f64 * 60.0 / elapsed.as_secs_f64(),
        confirmed,
        confirmed as f64 / elapsed.as_secs_f64(),
        selection.as_millis(),
        stats.preparation.as_millis(),
        stats.transfer.as_millis(),
        stats.workspace_time.as_millis(),
        stats.connections,
        stats.workspace_checks,
        state.control_requests,
        state.capabilities,
        state.reserves.len(),
        state.manifests,
        state.status_reads.len(),
        state.part_grants,
        state.put_order.len(),
        state.finalizations.len(),
        state.peak_requests
    );
}

#[tokio::test]
async fn desktop_upload_checks_team_membership_and_commits_receipts() {
    for destination in [Destination::Personal, Destination::Team] {
        measure(destination, 3, Duration::ZERO).await;
    }
}

#[tokio::test]
async fn team_revocation_after_confirmation_prevents_the_second_grant() {
    measure(Destination::RevokeAfterFirstPart, 1, Duration::ZERO).await;
}

#[tokio::test]
#[ignore = "long synthetic Desktop upload measurement"]
async fn desktop_upload_backfill_throughput() {
    for count in [960, 2500] {
        for delay in [20, 100, 200] {
            for destination in [Destination::Personal, Destination::Team] {
                measure(destination, count, Duration::from_millis(delay)).await;
            }
        }
    }
}
