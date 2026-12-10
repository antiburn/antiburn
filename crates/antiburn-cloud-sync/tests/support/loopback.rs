//! Loopback server for the public capture protocol.

use antiburn_cloud_capture::{
    CHUNK_BYTES, CaptureManifest, ChunkDisposition, ChunkKey, PartReceipt, PlannedChunk,
    ReservationRequest, ServerStatus, UploadPlan,
};
use antiburn_cloud_sync::queue::Service;
use serde::Serialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
    io,
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, oneshot},
    task::{JoinHandle, JoinSet},
};

pub struct Loopback {
    pub service: Service,
    pub state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
    failure: Arc<OnceLock<tokio::task::JoinError>>,
}

#[derive(Default)]
pub struct State {
    pub reserves: Vec<(ReservationRequest, Vec<u8>)>,
    pub put_order: Vec<String>,
    pub stalled: BTreeMap<String, Arc<Semaphore>>,
    pub slow_bodies: BTreeSet<String>,
    stalled_bodies: BTreeMap<String, oneshot::Sender<()>>,
    put_attempts: Vec<(String, PutAttempt)>,
    pub in_flight: usize,
    pub peak_puts: usize,
    pub refuse_first_reservation: bool,
    pub lose_first_reservation: bool,
    pub reservation_failures: BTreeMap<String, (&'static str, &'static str)>,
    pub refused_reservations: Vec<String>,
    pub part_grant_requires_renewal: bool,
    pub defer_first_finalization: bool,
    pub renewals: usize,
    pub attempt: Option<(&'static str, &'static str)>,
    pub refuse_cancel: bool,
    pub cancellations: Vec<String>,
    pub confirmed_cancellations: Vec<String>,
    pub stalled_finalizations: BTreeMap<String, Arc<Semaphore>>,
    pub finalizations: Vec<String>,
    pub finalization_requests: Vec<Vec<u8>>,
    pub failed_finalizations: usize,
    pub lose_first_finalization: bool,
    pub hold_integrity: bool,
    pub status_reads: Vec<String>,
    pub attempt_expires_at: Option<String>,
    pub pending_first_finalization: bool,
    pub lose_next_finalization: bool,
    pub refuse_first_part_grant: bool,
    pub part_origin: Option<String>,
    pub manifests: usize,
    pub lose_first_manifest: bool,
    pub stalled_manifest: Option<Arc<Semaphore>>,
    pub limit: Option<u64>,
    pub capabilities: usize,
    requests: BTreeMap<String, Capture>,
}

impl State {
    /// List the capture IDs whose PUT headers reached storage, in arrival order.
    pub fn put_body_starts(&self) -> impl Iterator<Item = &str> {
        self.put_attempts.iter().map(|(id, _)| id.as_str())
    }
}

struct PutAttempt {
    key: ChunkKey,
    expected_bytes: usize,
    complete_block_bytes: usize,
    read_error: Option<io::ErrorKind>,
    stalled: bool,
    response_write: Option<Result<(), io::ErrorKind>>,
}

#[derive(Default)]
struct Capture {
    manifest: Option<CaptureManifest>,
    plan: Option<UploadPlan>,
    parts: BTreeSet<ChunkKey>,
    finalized: bool,
    response_writes: Vec<String>,
}

impl Loopback {
    pub async fn start() -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let service = Service {
            issuer: origin.clone(),
            resource: origin.clone(),
        };
        let state = Arc::new(Mutex::new(State::default()));
        let server_state = state.clone();
        let failure = Arc::new(OnceLock::new());
        let server_failure = failure.clone();
        let task = tokio::spawn(async move {
            let mut connections = JoinSet::new();
            loop {
                tokio::select! {
                    client = listener.accept() => {
                        let (stream, _) = client.unwrap();
                        let state = server_state.clone();
                        let origin = origin.clone();
                        connections.spawn(async move { serve(stream, &origin, state).await });
                    }
                    Some(result) = connections.join_next() => {
                        if let Err(error) = result {
                            server_failure.set(error).unwrap();
                            break;
                        }
                    }
                }
            }
        });
        Self {
            service,
            state,
            task,
            failure,
        }
    }

    pub fn check(&self) {
        if let Some(error) = self.failure.get() {
            panic!("loopback connection failed: {error}");
        }
    }

    /// Report synthetic PUT and API milestones without request bodies or URLs.
    pub fn upload_diagnostics(&self, id: &str) -> String {
        let state = self
            .state
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let mut report = format!(
            "loopback connection failed: {}",
            self.failure.get().is_some()
        );
        for (_, attempt) in state
            .put_attempts
            .iter()
            .filter(|(capture, _)| capture == id)
        {
            write!(
                report,
                "\nPUT {}/{} headers received; body: {} of {} bytes in complete reads; stalled: {}; read error: {:?}; response write: {:?}",
                attempt.key.stream_id,
                attempt.key.index,
                attempt.complete_block_bytes,
                attempt.expected_bytes,
                attempt.stalled,
                attempt.read_error,
                attempt.response_write,
            )
            .unwrap();
        }
        if let Some(capture) = state.requests.get(id) {
            write!(
                report,
                "\nstored parts: {:?}; integrity accepted: {}; API response writes: {:?}",
                capture.parts, capture.finalized, capture.response_writes,
            )
            .unwrap();
        }
        let status_reads = state
            .status_reads
            .iter()
            .filter(|capture| *capture == id)
            .count();
        let finalizations = state
            .finalizations
            .iter()
            .filter(|capture| *capture == id)
            .count();
        write!(
            report,
            "\nstatus reads: {status_reads}; finalizations: {finalizations}"
        )
        .unwrap();
        report
    }

    pub fn stall_first_put(&self, id: &str) -> Arc<Semaphore> {
        let release = Arc::new(Semaphore::new(0));
        self.state
            .lock()
            .unwrap()
            .stalled
            .insert(id.to_owned(), release.clone());
        release
    }

    /// Stop reading the first PUT after its first block. Signal the test
    /// once that block arrives. Server shutdown drops the stalled connection.
    pub fn stall_first_put_body(&self, id: &str) -> oneshot::Receiver<()> {
        let (stalled, wait) = oneshot::channel();
        self.state
            .lock()
            .unwrap()
            .stalled_bodies
            .insert(id.to_owned(), stalled);
        wait
    }

    pub fn accept_integrity(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        let capture = state.requests.get_mut(id).unwrap();
        assert_eq!(
            capture.parts.len(),
            capture.plan.as_ref().unwrap().chunks.len()
        );
        capture.finalized = true;
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.task.abort();
        if !std::thread::panicking() {
            self.check();
        }
    }
}

struct Request {
    method: String,
    target: String,
    body: Vec<u8>,
    put_attempt: Option<usize>,
}

async fn request(stream: &mut TcpStream, shared: &Mutex<State>) -> Option<Request> {
    let mut reader = BufReader::new(stream);
    let mut first = String::new();
    if reader.read_line(&mut first).await.unwrap() == 0 {
        return None;
    }
    let mut fields = first.split_ascii_whitespace();
    let method = fields.next().unwrap().to_owned();
    let target = fields.next().unwrap().to_owned();
    let mut content_length = 0;
    let mut bearer = None;
    loop {
        let mut line = String::new();
        reader.read_line(&mut line).await.unwrap();
        if line == "\r\n" {
            break;
        }
        let (name, value) = line.trim().split_once(':').unwrap();
        if name.eq_ignore_ascii_case("content-length") {
            content_length = value.trim().parse().unwrap();
        }
        if name.eq_ignore_ascii_case("authorization") {
            bearer = Some(value.trim().to_owned());
        }
    }
    if method == "PUT" {
        assert!(bearer.is_none());
    } else {
        assert_eq!(bearer.as_deref(), Some("Bearer synthetic-access"));
    }
    assert!(content_length <= 9 * 1024 * 1024);
    let mut body = vec![0; content_length];
    let put_attempt = if method == "PUT" {
        let (path, query) = target.split_once('?').unwrap();
        let mut fields = path.strip_prefix("/parts/").unwrap().split('/');
        let id = fields.next().unwrap();
        let key = ChunkKey {
            stream_id: fields.next().unwrap().into(),
            index: fields.next().unwrap().parse().unwrap(),
        };
        assert_eq!(query, "partNumber=1&uploadId=synthetic-upload");
        let (attempt, slow, mut stall) = {
            let mut state = shared.lock().unwrap();
            let attempt = state.put_attempts.len();
            state.put_attempts.push((
                id.into(),
                PutAttempt {
                    key,
                    expected_bytes: content_length,
                    complete_block_bytes: 0,
                    read_error: None,
                    stalled: false,
                    response_write: None,
                },
            ));
            (
                attempt,
                state.slow_bodies.contains(id),
                state.stalled_bodies.remove(id),
            )
        };
        let start = tokio::time::Instant::now();
        let mut consumed = 0;
        for block in body.chunks_mut(64 * 1024) {
            consumed += block.len();
            if slow {
                // Pace reads at 2 Mbit/s, including the final partial block.
                tokio::time::sleep_until(start + Duration::from_micros(consumed as u64 * 4)).await;
            }
            let read = reader.read_exact(block).await;
            {
                let mut state = shared.lock().unwrap();
                let progress = &mut state.put_attempts[attempt].1;
                if let Err(error) = read {
                    progress.read_error = Some(error.kind());
                    return None;
                }
                progress.complete_block_bytes = consumed;
                progress.stalled = stall.is_some();
            }
            if let Some(stalled) = stall.take() {
                let _ = stalled.send(());
                return std::future::pending().await;
            }
        }
        Some(attempt)
    } else {
        reader.read_exact(&mut body).await.unwrap();
        None
    };
    Some(Request {
        method,
        target,
        body,
        put_attempt,
    })
}

async fn write_response(
    stream: &mut TcpStream,
    status: &str,
    body: &impl Serialize,
    attempt: Option<(&str, String)>,
    retry_after: Option<&str>,
) -> io::Result<()> {
    let body = if status == "204 No Content" {
        Vec::new()
    } else {
        serde_json::to_vec(body).unwrap()
    };
    let mut headers = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n",
        body.len()
    );
    if let Some((id, expiry)) = attempt {
        write!(
            headers,
            "Antiburn-Upload-Attempt: {id}\r\nAntiburn-Upload-Expires-At: {expiry}\r\n"
        )
        .unwrap();
    }
    if let Some(delay) = retry_after {
        write!(headers, "Retry-After: {delay}\r\n").unwrap();
    }
    headers.push_str("\r\n");
    stream.write_all(headers.as_bytes()).await?;
    stream.write_all(&body).await
}

async fn serve(mut stream: TcpStream, origin: &str, shared: Arc<Mutex<State>>) {
    let Some(request) = request(&mut stream, &shared).await else {
        return;
    };
    if let Some(attempt) = request.put_attempt {
        let (id, key, release) = {
            let mut state = shared.lock().unwrap();
            let (id, put) = &state.put_attempts[attempt];
            let (id, key) = (id.clone(), put.key.clone());
            state.put_order.push(id.clone());
            state.in_flight += 1;
            state.peak_puts = state.peak_puts.max(state.in_flight);
            let release = state.stalled.remove(&id);
            (id, key, release)
        };
        if let Some(release) = release {
            release.acquire().await.unwrap().forget();
        }
        {
            let mut state = shared.lock().unwrap();
            state.in_flight -= 1;
            let capture = state.requests.get_mut(&id).unwrap();
            let chunk = capture.manifest.as_ref().unwrap().chunk(&key).unwrap();
            assert_eq!(request.body.len() as u64, chunk.compressed_bytes);
            let mut digest = String::with_capacity(64);
            for byte in Sha256::digest(request.body) {
                write!(digest, "{byte:02x}").unwrap();
            }
            assert_eq!(digest, chunk.compressed_sha256);
            capture.parts.insert(key);
        }
        let response = write_response(&mut stream, "200 OK", &(), None, None).await;
        shared.lock().unwrap().put_attempts[attempt]
            .1
            .response_write = Some(response.map_err(|error| error.kind()));
    } else {
        if request.method == "POST" && request.target == "/v1/captures" {
            let reservation: ReservationRequest = serde_json::from_slice(&request.body).unwrap();
            let id = reservation.identity.capture_id;
            let refusal = {
                let mut state = shared.lock().unwrap();
                let refusal = state.reservation_failures.get(&id).copied();
                if refusal.is_some() {
                    state.refused_reservations.push(id);
                }
                refusal
            };
            if let Some((status, retry_after)) = refusal {
                let _ = write_response(&mut stream, status, &(), None, Some(retry_after)).await;
                return;
            }
        }
        let capture_response = request
            .target
            .strip_prefix("/v1/captures/")
            .and_then(|target| {
                target
                    .strip_suffix("/finalize")
                    .map(|id| (id, "finalize"))
                    .or_else(|| target.split_once('?').map(|(id, _)| (id, "status")))
            })
            .map(|(id, operation)| (id.to_owned(), operation));
        let (response, release, attempt) = {
            let mut state = shared.lock().unwrap();
            let expiry = if request.target.ends_with("/part-urls")
                || request.target.ends_with("/finalize")
            {
                None
            } else {
                state.attempt_expires_at.clone()
            };
            let release = request
                .target
                .strip_prefix("/v1/captures/")
                .and_then(|target| target.strip_suffix("/finalize"))
                .and_then(|id| state.stalled_finalizations.remove(id))
                .or_else(|| {
                    if request.target.ends_with("/manifest") {
                        state.stalled_manifest.take()
                    } else {
                        None
                    }
                });
            let response = api_request(request, origin, &mut state);
            let attempt = state
                .attempt
                .map(|(id, expiry)| (id, expiry.to_owned()))
                .or_else(|| expiry.map(|expiry| ("00000000-0000-4000-8000-000000000042", expiry)));
            (response, release, attempt)
        };
        if let Some(release) = release {
            release.acquire().await.unwrap().forget();
        }
        if let Some((status, body)) = response {
            let written = write_response(&mut stream, status, &body, attempt, None)
                .await
                .map_err(|error| error.kind());
            if let Some((id, operation)) = capture_response {
                let integrity = body["integrity_accepted"].as_bool();
                let mut state = shared.lock().unwrap();
                let capture = state.requests.get_mut(&id).unwrap();
                capture.response_writes.push(format!(
                    "{operation} {status}: {written:?}; integrity accepted: {integrity:?}",
                ));
            }
        }
    }
}

fn api_request(request: Request, origin: &str, state: &mut State) -> Option<(&'static str, Value)> {
    let target = request.target.as_str();
    let (path, query) = target.split_once('?').unwrap_or((target, ""));
    if path == "/v1/captures/capabilities" {
        state.capabilities += 1;
        assert_eq!(request.method, "GET");
        return Some((
            "200 OK",
            json!({
                "enabled": true,
                "max_expanded_bytes": state.limit.unwrap_or(16 * 1024 * 1024),
                "chunk_expanded_bytes": CHUNK_BYTES,
                "source_formats": [
                    "ClaudeJsonl", "CodexJsonl", "PiJsonl", "OpenCodeSqliteV2",
                    "CursorIdeComposer", "CursorCliAgentJsonl"
                ],
            }),
        ));
    }
    let body = || serde_json::from_slice::<Value>(&request.body).unwrap();
    if path == "/v1/captures" {
        assert_eq!(request.method, "POST");
        let reservation: ReservationRequest = serde_json::from_slice(&request.body).unwrap();
        assert!(reservation.maximum_expanded_bytes <= state.limit.unwrap_or(16 * 1024 * 1024));
        let id = reservation.identity.capture_id.clone();
        state.reserves.push((reservation, request.body));
        if std::mem::take(&mut state.refuse_first_reservation) {
            return Some(("409 Conflict", Value::Null));
        }
        state.requests.entry(id).or_default();
        if state.lose_first_reservation {
            state.lose_first_reservation = false;
            return None;
        }
        return Some(("200 OK", json!({"reservation_id": "synthetic-reservation"})));
    }

    let capture_target = path.strip_prefix("/v1/captures/").unwrap();
    let (id, operation) = capture_target
        .split_once('/')
        .unwrap_or((capture_target, ""));
    let method = if operation.is_empty() { "GET" } else { "POST" };
    assert_eq!(request.method, method, "wrong method for {path}");
    let capture = state.requests.get_mut(id).unwrap();
    if operation == "cancel" {
        let body = body();
        assert_eq!(body["reservation_id"], "synthetic-reservation");
        match capture.plan.as_ref() {
            Some(plan) => {
                assert_eq!(body["plan_id"], plan.plan_id);
                assert_eq!(body["manifest_sha256"], plan.manifest_sha256);
            }
            None => {
                assert!(body["plan_id"].is_null());
                assert!(body["manifest_sha256"].is_null());
            }
        }
        state.cancellations.push(id.into());
        if state.refuse_cancel || capture.finalized {
            return Some(("409 Conflict", Value::Null));
        }
        state.confirmed_cancellations.push(id.into());
        return Some(("204 No Content", Value::Null));
    }
    let plan = match operation {
        "manifest" => {
            let body = body();
            assert_eq!(body["reservation_id"], "synthetic-reservation");
            let manifest: CaptureManifest =
                serde_json::from_value(body["manifest"].clone()).unwrap();
            assert_eq!(manifest.identity.capture_id, id);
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
            let plan = UploadPlan {
                identity: manifest.identity.clone(),
                manifest_sha256: manifest.sha256().unwrap(),
                plan_id: "synthetic-plan".into(),
                chunks,
                required_transfer_bytes,
                reused_bytes: 0,
            };
            capture.manifest = Some(manifest);
            capture.plan = Some(plan.clone());
            state.manifests += 1;
            if std::mem::take(&mut state.lose_first_manifest) {
                return None;
            }
            return Some(("200 OK", json!(plan)));
        }
        _ => capture.plan.as_ref().unwrap(),
    };
    let expected_query = format!(
        "plan_id={}&manifest_sha256={}",
        plan.plan_id, plan.manifest_sha256
    );
    if operation.is_empty() {
        assert_eq!(query, expected_query);
        state.status_reads.push(id.into());
        let result = ServerStatus {
            identity: plan.identity.clone(),
            manifest_sha256: plan.manifest_sha256.clone(),
            plan_id: plan.plan_id.clone(),
            uploaded_parts: capture
                .parts
                .iter()
                .map(|key| PartReceipt {
                    key: key.clone(),
                    compressed_sha256: capture
                        .manifest
                        .as_ref()
                        .unwrap()
                        .chunk(key)
                        .unwrap()
                        .compressed_sha256
                        .clone(),
                })
                .collect(),
            integrity_accepted: capture.finalized,
        };
        return Some(("200 OK", json!(result)));
    }
    let body = body();
    assert_eq!(body["reservation_id"], "synthetic-reservation");
    assert_eq!(body["plan_id"], plan.plan_id);
    assert_eq!(body["manifest_sha256"], plan.manifest_sha256);
    match operation {
        "part-urls" => {
            if std::mem::take(&mut state.refuse_first_part_grant)
                || (state.part_grant_requires_renewal && state.renewals == 0)
            {
                return Some(("409 Conflict", Value::Null));
            }
            let key: ChunkKey = serde_json::from_value(body["key"].clone()).unwrap();
            let chunk = capture.manifest.as_ref().unwrap().chunk(&key).unwrap();
            let origin = state.part_origin.as_deref().unwrap_or(origin);
            let url = format!(
                "{origin}/parts/{id}/{}/{}?partNumber=1&uploadId=synthetic-upload",
                key.stream_id, key.index,
            );
            Some((
                "200 OK",
                json!({
                    "url": url,
                    "headers": {"content-length": chunk.compressed_bytes.to_string()},
                    "part_number": 1,
                }),
            ))
        }
        "finalize" => {
            assert_eq!(capture.parts.len(), plan.chunks.len());
            state.finalizations.push(id.into());
            state.finalization_requests.push(request.body);
            if std::mem::take(&mut state.lose_first_finalization) {
                return None;
            }
            if state.failed_finalizations != 0 {
                state.failed_finalizations -= 1;
                return Some(("503 Unavailable", Value::Null));
            }
            capture.finalized = !state.hold_integrity
                && !std::mem::take(&mut state.pending_first_finalization)
                && (!state.defer_first_finalization || state.finalizations.len() > 1);
            if std::mem::take(&mut state.lose_next_finalization) {
                return None;
            }
            Some((
                "202 Accepted",
                json!({
                    "operation_id": "synthetic-operation",
                    "status_url": format!("/v1/captures/{id}?{expected_query}"),
                }),
            ))
        }
        "renew-lease" => {
            state.renewals += 1;
            Some(("204 No Content", Value::Null))
        }
        _ => panic!("unexpected capture route: {operation}"),
    }
}
