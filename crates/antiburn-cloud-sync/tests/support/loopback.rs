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
    sync::{Arc, Mutex, OnceLock},
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{Semaphore, oneshot},
    task::{JoinHandle, JoinSet},
};

/// Match the first PUT across captures, regardless of worker scheduling.
pub const ANY_CAPTURE: &str = "*";

pub struct Loopback {
    pub service: Service,
    pub state: Arc<Mutex<State>>,
    task: JoinHandle<()>,
    failure: Arc<OnceLock<tokio::task::JoinError>>,
}

#[derive(Default)]
pub struct State {
    pub keep_alive: bool,
    pub connections: usize,
    pub request_delay: Duration,
    pub confirmation_delay: Duration,
    pub request_count: usize,
    pub round_trip: Duration,
    pub control_requests: usize,
    pub control_body_bytes: u64,
    pub response_body_bytes: u64,
    /// Include blocks read before a PUT stalls or disconnects.
    pub put_body_bytes: u64,
    active_requests: usize,
    pub peak_requests: usize,
    pub part_grants: usize,
    pub probes_before_grant: Vec<usize>,
    pub lose_put_reply: bool,
    pub reserves: Vec<(ReservationRequest, Vec<u8>)>,
    pub reservation_digests: Vec<String>,
    pub lookup_version: Option<u64>,
    pub put_order: Vec<String>,
    pub put_bytes: BTreeMap<String, u64>,
    pub fail_next_put: BTreeMap<String, (&'static str, &'static [&'static str])>,
    pub reuse: Reuse,
    pub false_receipt: Option<ChunkKey>,
    pub stalled: BTreeMap<String, Arc<Semaphore>>,
    pub slow_bodies: BTreeSet<String>,
    /// Signal the test after the first PUT block, then stop reading until shutdown.
    pub(super) stalled_bodies: BTreeMap<String, oneshot::Sender<()>>,
    pub put_body_starts: Vec<String>,
    pub in_flight: usize,
    pub peak_puts: usize,
    pub refuse_first_reservation: bool,
    pub lose_first_reservation: bool,
    pub reservation_failures: BTreeMap<String, (&'static str, &'static str)>,
    pub refused_reservations: Vec<String>,
    pub part_grant_requires_renewal: bool,
    pub refuse_put: bool,
    pub defer_first_finalization: bool,
    pub renewals: usize,
    pub attempt: Option<(&'static str, &'static str)>,
    pub refuse_cancel: bool,
    pub reject_cancel: bool,
    pub lose_first_cancel: bool,
    pub pending_first_cancel: bool,
    pub cancellations: Vec<String>,
    pub confirmed_cancellations: Vec<String>,
    pub stalled_finalizations: BTreeMap<String, Arc<Semaphore>>,
    pub finalizations: Vec<String>,
    pub finalization_requests: Vec<Vec<u8>>,
    pub failed_finalizations: usize,
    pub lose_first_finalization: bool,
    pub hold_integrity: bool,
    pub status_reads: Vec<String>,
    pub pending_probes: Vec<tokio::time::Instant>,
    pub reject_status: BTreeSet<String>,
    pub reject_after_finalize: bool,
    pub malformed_first_status: bool,
    pub attempt_expires_at: Option<String>,
    pub pending_first_finalization: bool,
    pub lose_next_finalization: bool,
    pub refuse_first_part_grant: bool,
    pub part_origin: Option<String>,
    pub manifests: usize,
    pub lose_first_manifest: bool,
    pub stalled_manifest: Option<Arc<Semaphore>>,
    pub stalled_part_grant: Option<Arc<Semaphore>>,
    pub limit: Option<u64>,
    pub capabilities: usize,
    requests: BTreeMap<String, Capture>,
}

/// The first negotiation freezes this choice for that capture.
#[derive(Default)]
pub struct Reuse {
    pub all: bool,
    pub keys: BTreeSet<ChunkKey>,
    pub accepted: Option<String>,
}

impl State {
    pub fn manifest(&self, id: &str) -> &CaptureManifest {
        self.requests[id].manifest.as_ref().unwrap()
    }

    fn plan(&self, manifest: &CaptureManifest) -> UploadPlan {
        let mut required_transfer_bytes = 0;
        let mut reused_bytes = 0;
        let chunks = manifest
            .chunks()
            .map(|(key, chunk)| {
                let reuse = self.reuse.all
                    || self.reuse.keys.contains(&key)
                    || self.reuse.accepted.as_ref().is_some_and(|id| {
                        let prior = self.manifest(id);
                        self.requests[id].finalized
                            && prior.identity.account_id == manifest.identity.account_id
                            && prior.identity.destination_id == manifest.identity.destination_id
                            && prior.identity.source_id == manifest.identity.source_id
                            && prior.chunk(&key) == Some(chunk)
                    });
                let disposition = if reuse {
                    reused_bytes += chunk.compressed_bytes;
                    ChunkDisposition::Reuse
                } else {
                    required_transfer_bytes += chunk.compressed_bytes;
                    ChunkDisposition::Upload
                };
                PlannedChunk {
                    key,
                    disposition,
                    compressed_sha256: chunk.compressed_sha256.clone(),
                }
            })
            .collect();
        UploadPlan {
            identity: manifest.identity.clone(),
            manifest_sha256: manifest.sha256().unwrap(),
            plan_id: "synthetic-plan".into(),
            chunks,
            required_transfer_bytes,
            reused_bytes,
        }
    }
}

#[derive(Default)]
struct Capture {
    manifest: Option<CaptureManifest>,
    plan: Option<UploadPlan>,
    parts: BTreeSet<ChunkKey>,
    finalized: bool,
}

impl Capture {
    fn uploads(&self) -> impl Iterator<Item = &ChunkKey> {
        self.plan
            .as_ref()
            .unwrap()
            .chunks
            .iter()
            .filter(|chunk| chunk.disposition == ChunkDisposition::Upload)
            .map(|chunk| &chunk.key)
    }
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

    /// Pass a capture ID or `ANY_CAPTURE`. A specific ID takes priority.
    pub fn stall_first_put(&self, id: &str) -> Arc<Semaphore> {
        let release = Arc::new(Semaphore::new(0));
        self.state
            .lock()
            .unwrap()
            .stalled
            .insert(id.to_owned(), release.clone());
        release
    }

    pub fn accept_integrity(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        let capture = state.requests.get_mut(id).unwrap();
        assert_eq!(capture.parts.len(), capture.uploads().count());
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
}

/// Count from the request line through the response, including stalled bodies.
struct ActiveRequest<'a>(&'a Mutex<State>);

impl Drop for ActiveRequest<'_> {
    fn drop(&mut self) {
        // A failed protocol assertion can poison the lock during unwinding.
        if let Ok(mut state) = self.0.lock() {
            state.active_requests -= 1;
        }
    }
}

async fn request(
    reader: &mut BufReader<TcpStream>,
    first: &str,
    shared: &Mutex<State>,
) -> Option<Request> {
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
        if name.eq_ignore_ascii_case("Antiburn-Capture-Activity-SHA256") {
            assert!(target.ends_with("/v1/captures"));
            shared
                .lock()
                .unwrap()
                .reservation_digests
                .push(value.trim().to_owned());
        }
    }
    if method == "PUT" {
        assert!(bearer.is_none());
    } else {
        assert_eq!(bearer.as_deref(), Some("Bearer synthetic-access"));
    }
    assert!(content_length <= 9 * 1024 * 1024);
    let mut body = vec![0; content_length];
    if method == "PUT" {
        let id = target
            .strip_prefix("/parts/")
            .unwrap()
            .split('/')
            .next()
            .unwrap();
        let (slow, mut stall) = {
            let mut state = shared.lock().unwrap();
            state.put_body_starts.push(id.into());
            (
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
            reader.read_exact(block).await.ok()?;
            shared.lock().unwrap().put_body_bytes += block.len() as u64;
            if let Some(stalled) = stall.take() {
                let _ = stalled.send(());
                return std::future::pending().await;
            }
        }
    } else {
        reader.read_exact(&mut body).await.unwrap();
        let mut state = shared.lock().unwrap();
        state.control_requests += 1;
        state.control_body_bytes += body.len() as u64;
    }
    Some(Request {
        method,
        target,
        body,
    })
}

async fn write_response(
    stream: &mut TcpStream,
    shared: &Mutex<State>,
    status: &str,
    body: &impl Serialize,
    attempt: Option<(&str, String)>,
    retry_after: &[&str],
) {
    let body = if status == "204 No Content" {
        Vec::new()
    } else {
        serde_json::to_vec(body).unwrap()
    };
    let mut headers = format!(
        "HTTP/1.1 {status}\r\nContent-Length: {}\r\nContent-Type: application/json\r\n",
        body.len()
    );
    if !shared.lock().unwrap().keep_alive {
        headers.push_str("Connection: close\r\n");
    }
    if let Some((id, expiry)) = attempt {
        write!(
            headers,
            "Antiburn-Upload-Attempt: {id}\r\nAntiburn-Upload-Expires-At: {expiry}\r\n"
        )
        .unwrap();
    }
    for delay in retry_after {
        write!(headers, "Retry-After: {delay}\r\n").unwrap();
    }
    headers.push_str("\r\n");
    if stream.write_all(headers.as_bytes()).await.is_ok() && stream.write_all(&body).await.is_ok() {
        shared.lock().unwrap().response_body_bytes += body.len() as u64;
    }
}

async fn serve(stream: TcpStream, origin: &str, shared: Arc<Mutex<State>>) {
    shared.lock().unwrap().connections += 1;
    stream.set_nodelay(true).unwrap();
    let mut reader = BufReader::new(stream);
    loop {
        let mut first = String::new();
        if reader.read_line(&mut first).await.unwrap() == 0 {
            return;
        }
        if !serve_request(&mut reader, &first, origin, &shared).await
            || !shared.lock().unwrap().keep_alive
        {
            return;
        }
    }
}

async fn serve_request(
    reader: &mut BufReader<TcpStream>,
    first: &str,
    origin: &str,
    shared: &Mutex<State>,
) -> bool {
    {
        let mut state = shared.lock().unwrap();
        state.active_requests += 1;
        state.peak_requests = state.peak_requests.max(state.active_requests);
    }
    let _active = ActiveRequest(shared);
    let Some(request) = request(reader, first, shared).await else {
        return false;
    };
    let stream = reader.get_mut();
    let delay = {
        let mut state = shared.lock().unwrap();
        state.request_count += 1;
        let confirmation = request.method == "GET"
            && request.target.starts_with("/v1/captures/")
            && request.target.contains('?');
        if confirmation {
            state.request_delay + state.confirmation_delay + state.round_trip
        } else {
            state.request_delay + state.round_trip
        }
    };
    if request.method == "PUT" {
        let (path, query) = request.target.split_once('?').unwrap();
        let mut fields = path.strip_prefix("/parts/").unwrap().split('/');
        let id = fields.next().unwrap();
        let key = ChunkKey {
            stream_id: fields.next().unwrap().into(),
            index: fields.next().unwrap().parse().unwrap(),
        };
        assert_eq!(query, "partNumber=1&uploadId=synthetic-upload");
        let release = {
            let mut state = shared.lock().unwrap();
            let capture = &state.requests[id];
            assert!(capture.uploads().any(|upload| upload == &key));
            let chunk = state.manifest(id).chunk(&key).unwrap();
            assert_eq!(request.body.len() as u64, chunk.compressed_bytes);
            let mut digest = String::with_capacity(64);
            for byte in Sha256::digest(&request.body) {
                write!(digest, "{byte:02x}").unwrap();
            }
            assert_eq!(digest, chunk.compressed_sha256);
            *state.put_bytes.entry(id.into()).or_default() += request.body.len() as u64;
            state.put_order.push(id.into());
            state.in_flight += 1;
            state.peak_puts = state.peak_puts.max(state.in_flight);
            state
                .stalled
                .remove(id)
                .or_else(|| state.stalled.remove(ANY_CAPTURE))
        };
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
        if let Some(release) = release {
            release.acquire().await.unwrap().forget();
        }
        let (status, hints) = {
            let mut state = shared.lock().unwrap();
            state.in_flight -= 1;
            if let Some(failure) = state.fail_next_put.remove(id) {
                failure
            } else if state.refuse_put {
                ("401 Unauthorized", &[][..])
            } else {
                state.requests.get_mut(id).unwrap().parts.insert(key);
                if std::mem::take(&mut state.lose_put_reply) {
                    return false;
                }
                ("200 OK", &[][..])
            }
        };
        write_response(stream, shared, status, &(), None, hints).await;
    } else {
        if !delay.is_zero() {
            tokio::time::sleep(delay).await;
        }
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
                write_response(stream, shared, status, &(), None, &[retry_after]).await;
                return true;
            }
        }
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
                    } else if request.target.ends_with("/part-urls") {
                        state.stalled_part_grant.take()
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
            write_response(stream, shared, status, &body, attempt, &[]).await;
        } else {
            return false;
        }
    }
    true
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
                "lookup_version": state.lookup_version,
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
        if state.reject_cancel {
            return Some((
                "400 Bad Request",
                json!({
                    "code": "invalid_capture", "message": "Invalid capture",
                    "request_id": "synthetic", "retryable": false
                }),
            ));
        }
        if state.refuse_cancel || capture.finalized {
            return Some(("409 Conflict", Value::Null));
        }
        if std::mem::take(&mut state.pending_first_cancel) {
            return Some(("202 Accepted", Value::Null));
        }
        state.confirmed_cancellations.push(id.into());
        if std::mem::take(&mut state.lose_first_cancel) {
            return None;
        }
        return Some(("204 No Content", Value::Null));
    }
    let plan = match operation {
        "manifest" => {
            let body = body();
            assert_eq!(body["reservation_id"], "synthetic-reservation");
            let manifest: CaptureManifest =
                serde_json::from_value(body["manifest"].clone()).unwrap();
            assert_eq!(manifest.identity.capture_id, id);
            let plan = if let Some(saved) = &capture.plan {
                assert_eq!(capture.manifest.as_ref(), Some(&manifest));
                saved.clone()
            } else {
                let plan = state.plan(&manifest);
                let capture = state.requests.get_mut(id).unwrap();
                capture.manifest = Some(manifest);
                capture.plan = Some(plan.clone());
                plan
            };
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
        if state.finalizations.iter().any(|saved| saved == id) && !capture.finalized {
            state.pending_probes.push(tokio::time::Instant::now());
        }
        if std::mem::take(&mut state.malformed_first_status) {
            return Some(("200 OK", Value::Null));
        }
        if state.reject_status.contains(id)
            || (state.reject_after_finalize && state.finalizations.iter().any(|saved| saved == id))
        {
            return Some((
                "400 Bad Request",
                json!({
                    "code": "invalid_capture", "message": "Invalid capture",
                    "request_id": "synthetic", "retryable": false
                }),
            ));
        }
        let mut result = ServerStatus {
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
        if let Some(key) = &state.false_receipt {
            let chunk = capture.manifest.as_ref().unwrap().chunk(key).unwrap();
            result.uploaded_parts.push(PartReceipt {
                key: key.clone(),
                compressed_sha256: chunk.compressed_sha256.clone(),
            });
        }
        return Some(("200 OK", json!(result)));
    }
    let body = body();
    assert_eq!(body["reservation_id"], "synthetic-reservation");
    assert_eq!(body["plan_id"], plan.plan_id);
    assert_eq!(body["manifest_sha256"], plan.manifest_sha256);
    match operation {
        "part-urls" => {
            state.part_grants += 1;
            state.probes_before_grant.push(state.status_reads.len());
            if std::mem::take(&mut state.refuse_first_part_grant)
                || (state.part_grant_requires_renewal && state.renewals == 0)
            {
                return Some(("409 Conflict", Value::Null));
            }
            let key: ChunkKey = serde_json::from_value(body["key"].clone()).unwrap();
            assert!(capture.uploads().any(|upload| upload == &key));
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
            assert_eq!(capture.parts.len(), capture.uploads().count());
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
