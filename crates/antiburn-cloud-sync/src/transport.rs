//! Bounded HTTP for the existing capture protocol. An adapter keeps attempt
//! state for one spool claim and never stores credentials or signed URLs.

use crate::{
    queue::{Delivery, DispatchGuard, Service, encode_bounded},
    runtime::{CaptureObservations, RetryWait, TransportFactory},
};
use antiburn_cloud_capture::{
    CaptureIdentity, CaptureManifest, Chunk, ChunkKey, Error as CaptureError, MetadataSections,
    QueueEntry, ReservationRequest, ServerStatus, Transport, TransportError, UploadAttempt,
    UploadPlan,
};
use async_trait::async_trait;
use reqwest::{Client, Method, Request, Response, StatusCode, Url, header::HeaderMap};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    cell::Cell,
    fs::File,
    future::{Future, poll_fn},
    io::{self, Read},
    pin::{Pin, pin},
    sync::{Arc, Mutex},
    task::{Context, Poll, ready},
    time::{Duration, SystemTime},
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, ReadBuf, Take},
    runtime::Handle,
    sync::watch,
    time::Instant,
};
use tokio_util::io::ReaderStream;

#[cfg(test)]
#[path = "tests/transport_retry_tests.rs"]
mod retry_tests;
#[cfg(test)]
#[path = "tests/transport_saved_part_tests.rs"]
mod saved_part_tests;
mod signed;

const MAX_API_BYTES: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
const PUT_STALL: Duration = Duration::from_secs(15);
const PUT_BUDGET_BYTES_PER_SECOND: u64 = 128 * 1024;
const MAX_CAPTURE_BYTES: u64 = 1_000_000_000;

/// Host authorization purpose. Object storage never receives an API bearer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Capabilities,
    Reserve,
    Manifest,
    Status,
    PartGrant,
    Put,
    Finalize,
    Renew,
    ReconcileReserve,
    ReconcileStatus,
    Cancel,
}

/// Guard admission against changes to the host's account access.
///
/// The HTTP adapter calls admission methods under the queue writer lock for the
/// first request poll and on network workers before reading more PUT content.
/// For admission, use a nonblocking account check. Do not start I/O or acquire a
/// queue transaction. Call `start` exactly once while access is valid and
/// fenced, then return `Ok(())`. If access is invalid or busy, return an error
/// without calling `start`. The callback polls once and never waits for I/O.
pub trait RequestFence: Send + Sync {
    /// Recheck saved host policy in the existing queue transaction before the
    /// first poll. Read only through `tx`. Do not acquire another store lock.
    fn check_dispatch(&self, _: &rusqlite::Transaction<'_>) -> Result<(), TransportError> {
        Ok(())
    }

    /// Admit the first poll against the account that issued this authorization.
    fn admit(&self, start: &mut dyn FnMut()) -> Result<(), TransportError>;

    /// Check the account before polling the body of an admitted PUT. A host
    /// can use an atomic account check here so other authorized work does not
    /// interrupt the admitted request.
    fn admit_body(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
        self.admit(start)
    }

    /// Observe a signed PUT only after its body supplies bytes to HTTP.
    /// The adapter drops the guard when the body ends or the request stops.
    fn part_body_started(&self) -> Option<Box<dyn Send>> {
        None
    }

    /// Observe a 401 from the configured Cloud API on the blocking transport
    /// worker, outside the dispatch transaction. Use the bearer only to
    /// invalidate matching cached access.
    fn bearer_rejected(&self, _: &str) {}
}

/// A bearer and the host fence for the same account access and operation.
pub struct RequestAuthorization {
    bearer: String,
    fence: Arc<dyn RequestFence>,
}

impl RequestAuthorization {
    /// Bind the bearer and fence to the same authorized account state.
    pub fn new(bearer: String, fence: impl RequestFence + 'static) -> Self {
        Self {
            bearer,
            fence: Arc::new(fence),
        }
    }
}

/// Own account access, consent and source permissions outside the runtime.
/// Check the exact saved service, account, membership and approval IDs on each
/// call. Temporary access loss returns a closed transport error.
#[async_trait]
pub trait Authority: Send + Sync {
    /// Check the current source grant and content permission without network I/O.
    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError>;

    /// Check the provider's admitted source against any host store binding.
    /// Use the actual handles or native identity, not just a display path.
    fn check_open_source(
        &self,
        _: &Delivery,
        _: &antiburn_cloud_capture::Candidate,
    ) -> Result<(), TransportError> {
        Ok(())
    }

    /// Observe optional metadata for a new, admitted capture. The host is
    /// responsible for consent for each additional read.
    fn capture_sections(
        &self,
        _: &Delivery,
        _: &antiburn_cloud_capture::Candidate,
    ) -> MetadataSections {
        MetadataSections::new()
    }

    /// Override this instead of `capture_sections` to report temporary Git failures.
    fn observe_capture(
        &self,
        delivery: &Delivery,
        candidate: &antiburn_cloud_capture::Candidate,
    ) -> CaptureObservations {
        CaptureObservations {
            sections: self.capture_sections(delivery, candidate),
            retry_checkout: false,
        }
    }

    /// Supply the bearer and request fence after checking this operation for
    /// the saved delivery. For `Put`, the adapter uses only the fence.
    /// Do not hold a database transaction while refreshing credentials.
    async fn authorize(
        &self,
        delivery: &Delivery,
        operation: Operation,
    ) -> Result<RequestAuthorization, TransportError>;

    /// Allow only the configured object storage origin and path for this
    /// service. The adapter does not pass the signed query or bearer proof.
    fn authorize_upload_target(
        &self,
        delivery: &Delivery,
        origin: &str,
        path: &str,
    ) -> Result<(), TransportError>;

    /// Report a running export for the exact saved delivery.
    fn preparing(&self, _delivery: &Delivery) -> Option<Box<dyn Send>> {
        None
    }
}

/// Connect the scheduler's saved requests to one explicit service binding.
pub struct HttpTransportFactory {
    service: Service,
    resource: Url,
    authority: Arc<dyn Authority>,
    client: Client,
}

impl HttpTransportFactory {
    /// Accept canonical HTTPS origins. Debug builds also accept loopback HTTP.
    /// Reuse one client without redirects, cookies, or automatic retries.
    pub fn new(service: Service, authority: Arc<dyn Authority>) -> Result<Self, TransportError> {
        canonical_origin(&service.issuer)?;
        let resource = canonical_origin(&service.resource)?;
        if rustls::crypto::CryptoProvider::get_default().is_none() {
            let _ = rustls::crypto::ring::default_provider().install_default();
        }
        let client = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .connect_timeout(TIMEOUT)
            .timeout(TIMEOUT)
            .build()
            .map_err(|_| TransportError::Offline)?;
        Ok(Self {
            service,
            resource,
            authority,
            client,
        })
    }
}

impl TransportFactory for HttpTransportFactory {
    type Adapter = HttpTransport;

    fn preparing(&self, delivery: &Delivery) -> Option<Box<dyn Send>> {
        self.authority.preparing(delivery)
    }

    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError> {
        if self.service != delivery.service {
            return Err(TransportError::Unauthorized);
        }
        self.authority.check_source(delivery)
    }

    fn check_open_source(
        &self,
        delivery: &Delivery,
        candidate: &antiburn_cloud_capture::Candidate,
    ) -> Result<(), TransportError> {
        if self.service != delivery.service {
            return Err(TransportError::Unauthorized);
        }
        self.authority.check_open_source(delivery, candidate)
    }

    fn capture_sections(
        &self,
        delivery: &Delivery,
        candidate: &antiburn_cloud_capture::Candidate,
    ) -> MetadataSections {
        self.authority.observe_capture(delivery, candidate).sections
    }

    fn observe_capture(
        &self,
        delivery: &Delivery,
        candidate: &antiburn_cloud_capture::Candidate,
    ) -> CaptureObservations {
        self.authority.observe_capture(delivery, candidate)
    }

    fn connect(
        &self,
        delivery: &Delivery,
        dispatch: DispatchGuard,
    ) -> Result<HttpTransport, TransportError> {
        if self.service != delivery.service {
            return Err(TransportError::Unauthorized);
        }
        Ok(HttpTransport {
            delivery: delivery.clone(),
            resource: self.resource.clone(),
            authority: self.authority.clone(),
            dispatch,
            client: self.client.clone(),
            runtime: Handle::try_current().map_err(|_| TransportError::Offline)?,
            known_attempt: None,
            latest_attempt: None,
            finalization_intent: false,
            lookup_supported: false,
            retry_wait: None,
        })
    }

    fn capture_limit(
        &self,
        delivery: &Delivery,
        transport: &mut HttpTransport,
    ) -> Result<u64, TransportError> {
        #[derive(Deserialize)]
        struct Capabilities {
            enabled: bool,
            lookup_version: Option<u64>,
            max_expanded_bytes: u64,
            chunk_expanded_bytes: u64,
            source_formats: Vec<String>,
        }

        let response = transport.request(Route::Capabilities, &(), &|| Ok(()))?;
        let capabilities: Capabilities = transport.decode(response)?;
        let format = delivery.locator.format.upload_names().1;
        if !capabilities.enabled
            || capabilities.chunk_expanded_bytes != antiburn_cloud_capture::CHUNK_BYTES
            || capabilities.max_expanded_bytes > antiburn_cloud_capture::MAX_EXPANDED_BYTES
            || capabilities.max_expanded_bytes <= 2 * antiburn_cloud_capture::METADATA_BYTES
            || !capabilities
                .source_formats
                .iter()
                .any(|name| name == format)
        {
            return Err(TransportError::Rejected);
        }
        transport.lookup_supported = capabilities.lookup_version == Some(1);
        Ok(capabilities.max_expanded_bytes.min(MAX_CAPTURE_BYTES))
    }

    fn retry_wait(&self, transport: &HttpTransport) -> Option<RetryWait> {
        transport.retry_wait
    }

    fn tracks_manifest_dispatch(&self) -> bool {
        true
    }
}

/// Bridge the capture library's synchronous checkpoint API to Tokio HTTP.
/// One bounded blocking lane owns the capture's descriptors while the network
/// future runs. It does not hold a shared mutex or database transaction.
pub struct HttpTransport {
    lookup_supported: bool,
    delivery: Delivery,
    resource: Url,
    authority: Arc<dyn Authority>,
    dispatch: DispatchGuard,
    client: Client,
    runtime: Handle,
    known_attempt: Option<UploadAttempt>,
    latest_attempt: Option<UploadAttempt>,
    finalization_intent: bool,
    retry_wait: Option<RetryWait>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Route<'a> {
    Capabilities,
    Reserve,
    Manifest,
    Status(&'a UploadPlan),
    PartGrant,
    Finalize,
    Renew,
    Cancel,
}

impl Route<'_> {
    fn operation(self, reconcile: bool) -> Result<Operation, TransportError> {
        if reconcile {
            return match self {
                Self::Reserve => Ok(Operation::ReconcileReserve),
                Self::Status(_) => Ok(Operation::ReconcileStatus),
                Self::Cancel => Ok(Operation::Cancel),
                _ => Err(TransportError::Unauthorized),
            };
        }
        Ok(match self {
            Self::Capabilities => Operation::Capabilities,
            Self::Reserve => Operation::Reserve,
            Self::Manifest => Operation::Manifest,
            Self::Status(_) => Operation::Status,
            Self::PartGrant => Operation::PartGrant,
            Self::Finalize => Operation::Finalize,
            Self::Renew => Operation::Renew,
            Self::Cancel => return Err(TransportError::Unauthorized),
        })
    }

    fn target(self, capture: &str) -> String {
        match self {
            Self::Capabilities => "/v1/captures/capabilities".into(),
            Self::Reserve => "/v1/captures".into(),
            Self::Manifest => format!("/v1/captures/{capture}/manifest"),
            Self::Status(plan) => {
                let query = url::form_urlencoded::Serializer::new(String::new())
                    .append_pair("plan_id", &plan.plan_id)
                    .append_pair("manifest_sha256", &plan.manifest_sha256)
                    .finish();
                format!("/v1/captures/{capture}?{query}")
            }
            Self::PartGrant => format!("/v1/captures/{capture}/part-urls"),
            Self::Finalize => format!("/v1/captures/{capture}/finalize"),
            Self::Renew => format!("/v1/captures/{capture}/renew-lease"),
            Self::Cancel => format!("/v1/captures/{capture}/cancel"),
        }
    }
}

struct ApiResponse {
    status: u16,
    body: Vec<u8>,
    attempt: Option<UploadAttempt>,
}

#[derive(Serialize)]
struct Binding<'a> {
    reservation_id: &'a str,
    manifest_sha256: Option<&'a str>,
    plan_id: Option<&'a str>,
}

impl<'a> Binding<'a> {
    fn new(reservation: &'a str, plan: Option<&'a UploadPlan>) -> Self {
        Self {
            reservation_id: reservation,
            manifest_sha256: plan.map(|plan| plan.manifest_sha256.as_str()),
            plan_id: plan.map(|plan| plan.plan_id.as_str()),
        }
    }
}

impl HttpTransport {
    fn authorize(&self, operation: Operation) -> Result<RequestAuthorization, TransportError> {
        if self.dispatch.is_status_only() && operation != Operation::Status {
            return Err(TransportError::Unauthorized);
        }
        self.runtime.block_on(async {
            tokio::time::timeout(TIMEOUT, self.authority.authorize(&self.delivery, operation))
                .await
                .map_err(|_| TransportError::Offline)?
        })
    }

    fn check_identity(&self, identity: &CaptureIdentity) -> Result<(), TransportError> {
        if *identity != self.delivery.identity {
            return Err(TransportError::Rejected);
        }
        Ok(())
    }

    fn request<E: From<TransportError>>(
        &mut self,
        route: Route<'_>,
        body: &impl Serialize,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<ApiResponse, E> {
        self.retry_wait = None;
        let id = &self.delivery.identity.capture_id;
        if id.is_empty()
            || id.len() > 128
            || !id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        {
            return Err(TransportError::Rejected.into());
        }
        let target = route.target(id);
        let operation = route.operation(self.dispatch.is_reconciliation())?;
        let url = self
            .resource
            .join(&target)
            .map_err(|_| TransportError::Rejected)?;
        let request = if matches!(route, Route::Status(_) | Route::Capabilities) {
            self.client.get(url)
        } else {
            let bytes =
                encode_bounded(body, MAX_API_BYTES).map_err(|_| TransportError::Rejected)?;
            self.client
                .post(url)
                .header("content-type", "application/json")
                .body(bytes)
        };
        // Reconciliation can run after revocation. Only an authorized reserve
        // can send activity. The service keeps the first hint on replay.
        let request = if operation == Operation::Reserve
            && self.lookup_supported
            && let Some(digest) = self.delivery.lookup_digest()
        {
            request.header("Antiburn-Capture-Activity-SHA256", digest)
        } else {
            request
        };
        check_spool()?;
        self.dispatch.check(&self.delivery)?;
        let RequestAuthorization { bearer, fence } = self.authorize(operation)?;
        let request = request
            .bearer_auth(&bearer)
            .build()
            .map_err(|_| TransportError::Offline)?;
        let recovery_operation = match route {
            Route::Renew => Some("renew"),
            Route::Finalize => Some("finalize"),
            _ => None,
        };
        let manifest = route == Route::Manifest;
        if manifest || recovery_operation.is_some() {
            check_spool()?;
        }
        let restore_manifest_if_unsent =
            manifest && self.dispatch.mark_manifest_dispatch(&self.delivery)?;
        let attempt = self
            .known_attempt
            .as_ref()
            .map(|attempt| attempt.id.as_str());
        let recovery = recovery_operation
            .map(|operation| {
                self.dispatch
                    .permit_recovery(&self.delivery, attempt, operation)
                    .map(|charge| (operation, charge))
            })
            .transpose()?;
        let request_started = Cell::new(false);
        let response = self.send(
            request,
            fence.as_ref(),
            check_spool,
            None,
            Some(&request_started),
        );
        if !request_started.get() && (restore_manifest_if_unsent || recovery.is_some()) {
            check_spool()?;
            if restore_manifest_if_unsent {
                self.dispatch.restore_unsent_manifest(&self.delivery)?;
            }
            if let Some((operation, charge)) = recovery {
                self.dispatch
                    .refund_recovery(&self.delivery, attempt, operation, charge)?;
            }
        }
        let response = response?;
        if response.status() == StatusCode::UNAUTHORIZED {
            fence.bearer_rejected(&bearer);
        }
        let response = self
            .runtime
            .block_on(read_api(response, route, &mut self.retry_wait))?;
        self.dispatch.check_owner()?;
        Ok(response)
    }

    /// The first poll runs under the queue and host fences. Later polls of the
    /// response future have no lock. The PUT reader checks the host fence.
    fn send<E: From<TransportError>>(
        &self,
        request: Request,
        fence: &dyn RequestFence,
        check_spool: &dyn Fn() -> Result<(), E>,
        put: Option<(Instant, watch::Receiver<Instant>)>,
        started_flag: Option<&Cell<bool>>,
    ) -> Result<Response, E> {
        self.runtime.block_on(async {
            let mut response = pin!(async move { self.client.execute(request).await });
            let mut started = false;
            let absolute_deadline = put.as_ref().map(|(deadline, _)| *deadline);
            let network = poll_fn(|context| {
                let progress = if started {
                    response.as_mut().poll(context)
                } else {
                    match self.dispatch.admit_with_transaction(&self.delivery, |tx| {
                        check_spool()?;
                        if absolute_deadline.is_some_and(|deadline| deadline <= Instant::now()) {
                            return Err(TransportError::Offline.into());
                        }
                        fence.check_dispatch(tx)?;
                        Ok(poll_admitted(
                            |start| fence.admit(start),
                            || {
                                if let Some(flag) = started_flag {
                                    flag.set(true);
                                }
                                response.as_mut().poll(context)
                            },
                        )?)
                    }) {
                        Ok(progress) => {
                            started = true;
                            progress
                        }
                        Err(error) => return Poll::Ready(Err(error)),
                    }
                };
                progress.map(|response| response.map_err(|_| TransportError::Offline.into()))
            });
            if let Some((deadline, updates)) = put {
                tokio::select! {
                    result = network => result,
                    _ = wait_for_put_timeout(deadline, updates) => Err(TransportError::Offline.into()),
                }
            } else {
                network.await
            }
        })
    }

    fn decode<T: DeserializeOwned>(&mut self, response: ApiResponse) -> Result<T, TransportError> {
        if response.status != 200 {
            return Err(TransportError::Rejected);
        }
        let value = serde_json::from_slice(&response.body).map_err(|_| TransportError::Rejected)?;
        self.record_attempt(response.attempt)?;
        Ok(value)
    }

    fn record_attempt(&mut self, attempt: Option<UploadAttempt>) -> Result<(), TransportError> {
        if let Some(attempt) = attempt {
            if self
                .known_attempt
                .as_ref()
                .is_some_and(|known| known != &attempt && !attempt.is_newer_than(known))
            {
                return Err(TransportError::Rejected);
            }
            self.known_attempt = Some(attempt.clone());
            self.latest_attempt = Some(attempt);
        }
        Ok(())
    }

    fn reserve<E: From<TransportError>>(
        &mut self,
        request: &ReservationRequest,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<String, E> {
        #[derive(Deserialize)]
        struct Reservation {
            reservation_id: String,
        }
        self.check_identity(&request.identity)?;
        if request.membership_generation != self.delivery.membership_generation {
            return Err(TransportError::Unauthorized.into());
        }
        let response = self.request(Route::Reserve, request, check_spool)?;
        let reservation: Reservation = self.decode(response)?;
        Ok(reservation.reservation_id)
    }

    fn renew<E: From<TransportError>>(
        &mut self,
        binding: &Binding<'_>,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        let response = self.request(Route::Renew, binding, check_spool)?;
        if response.status != 204 || !response.body.is_empty() {
            return Err(TransportError::Rejected.into());
        }
        Ok(self.record_attempt(response.attempt)?)
    }

    fn register<E: From<TransportError> + IsConflict>(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<UploadPlan, E> {
        self.check_identity(&manifest.identity)?;
        let body = serde_json::json!({"reservation_id": reservation, "manifest": manifest});
        let response = match self.request(Route::Manifest, &body, check_spool) {
            Err(error) if error.is_conflict() => {
                self.renew(&Binding::new(reservation, None), check_spool)?;
                self.request(Route::Manifest, &body, check_spool)?
            }
            result => result?,
        };
        Ok(self.decode(response)?)
    }

    /// Save a replacement attempt only after a bound renewal or plan readback.
    /// A status conflict with saved finalization intent returns to the spool.
    fn read_status<E: From<TransportError> + IsConflict>(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        check_spool: &dyn Fn() -> Result<(), E>,
        save_attempt: &mut dyn FnMut(UploadAttempt) -> Result<(), E>,
    ) -> Result<ServerStatus, E> {
        self.check_identity(&manifest.identity)?;
        let route = Route::Status(plan);
        let may_repair = !self.dispatch.is_reconciliation() && !self.dispatch.is_status_only();
        let mut response = match self.request(route, &(), check_spool) {
            Err(error) if error.is_conflict() && may_repair && !self.finalization_intent => {
                self.renew(&Binding::new(reservation, Some(plan)), check_spool)?;
                if let Some(attempt) = &self.latest_attempt {
                    save_attempt(attempt.clone())?;
                }
                self.request(route, &(), check_spool)?
            }
            result => result?,
        };
        if may_repair
            && let Some((previous, reported)) =
                self.known_attempt.as_ref().zip(response.attempt.as_ref())
            && reported.is_newer_than(previous)
        {
            let reported = reported.clone();
            let readback = self.request(
                Route::Manifest,
                &serde_json::json!({"reservation_id": reservation, "manifest": manifest}),
                check_spool,
            )?;
            if readback.status != 200
                || !serde_json::from_slice::<UploadPlan>(&readback.body)
                    .is_ok_and(|saved| saved == *plan)
                || readback.attempt.as_ref() != Some(&reported)
            {
                return Err(TransportError::Offline.into());
            }
            self.record_attempt(readback.attempt)?;
            save_attempt(reported)?;
            response = self.request(route, &(), check_spool)?;
        }
        if self.known_attempt.is_some() && response.attempt != self.known_attempt {
            if !may_repair
                && self
                    .known_attempt
                    .as_ref()
                    .zip(response.attempt.as_ref())
                    .is_some_and(|(saved, reported)| reported.is_newer_than(saved))
            {
                // A read-only probe cannot post the manifest to verify a
                // newer attempt. Keep the saved attempt and report a conflict.
                return Err(TransportError::Conflict.into());
            }
            return Err(TransportError::Offline.into());
        }
        Ok(self.decode(response)?)
    }

    fn put<E: From<TransportError> + IsConflict>(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        (key, chunk): (&ChunkKey, &Chunk),
        reader: impl AsyncRead + Send + Unpin + 'static,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        self.check_identity(&manifest.identity)?;
        let grant = serde_json::json!({
            "reservation_id": reservation, "manifest_sha256": plan.manifest_sha256,
            "plan_id": plan.plan_id, "key": key,
        });
        let response = match self.request(Route::PartGrant, &grant, check_spool) {
            Err(error) if error.is_conflict() => {
                let previous_attempt = self.known_attempt.clone();
                self.renew(&Binding::new(reservation, Some(plan)), check_spool)?;
                if self.known_attempt != previous_attempt {
                    // The spool saves the renewal and checks status before another part.
                    return Err(TransportError::Offline.into());
                }
                self.request(Route::PartGrant, &grant, check_spool)?
            }
            result => result?,
        };
        if response.status != 200 {
            return Err(TransportError::Rejected.into());
        }
        // Cloud can omit attempt headers on the signed part grant. A grant
        // cannot replace the attempt that the worker checked through status.
        if response.attempt.is_some() && response.attempt != self.known_attempt {
            return Err(TransportError::Offline.into());
        }
        let part = serde_json::from_slice(&response.body).map_err(|_| TransportError::Rejected)?;
        let (url, headers) = signed::request(part, chunk, self.resource.scheme() == "http")?;
        let expires_at = signed::expires_at(&url)?
            .into_iter()
            .chain(
                self.known_attempt
                    .as_ref()
                    .map(|attempt| attempt.expires_at),
            )
            .min();
        let RequestAuthorization { fence, .. } = self.authorize(Operation::Put)?;
        self.authority.authorize_upload_target(
            &self.delivery,
            &url.origin().ascii_serialization(),
            url.path(),
        )?;
        let budget = put_budget(chunk.compressed_bytes, expires_at, SystemTime::now())?;
        let start = Instant::now();
        let (progress, updates) = watch::channel(start);
        let stream = ReaderStream::with_capacity(
            FencedReader {
                reader,
                fence: fence.clone(),
                progress,
                body_activity: None,
            },
            64 * 1024,
        );
        let request = self
            .client
            .request(Method::PUT, url)
            .headers(headers)
            .timeout(budget)
            .body(reqwest::Body::wrap_stream(stream))
            .build()
            .map_err(|_| TransportError::Offline)?;
        let response = self.send(
            request,
            fence.as_ref(),
            check_spool,
            Some((start + budget, updates)),
            None,
        )?;
        self.dispatch.check_owner()?;
        check_put(response.status(), response.headers(), &mut self.retry_wait)?;
        Ok(())
    }

    fn finalize<E: From<TransportError>>(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        #[derive(Deserialize)]
        struct Finalization {
            status_url: String,
        }
        self.check_identity(&manifest.identity)?;
        let response = self.request(
            Route::Finalize,
            &Binding::new(reservation, Some(plan)),
            check_spool,
        )?;
        let target = Route::Status(plan).target(&manifest.identity.capture_id);
        if response.status != 202
            || !serde_json::from_slice::<Finalization>(&response.body)
                .is_ok_and(|reply| reply.status_url == target)
        {
            return Err(TransportError::Rejected.into());
        }
        Ok(self.record_attempt(response.attempt)?)
    }
}

impl Transport for HttpTransport {
    fn cancel_saved_with_spool_check(
        &mut self,
        entry: &QueueEntry,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        self.check_identity(&entry.identity)?;
        let reservation = entry
            .reservation_id
            .as_deref()
            .ok_or(TransportError::Rejected)?;
        let response = self.request(
            Route::Cancel,
            &Binding::new(reservation, entry.upload_plan.as_ref()),
            check_spool,
        )?;
        if response.status != 204 || !response.body.is_empty() {
            return Err(TransportError::Rejected.into());
        }
        Ok(())
    }

    fn check_source_authority(&self) -> Result<(), TransportError> {
        self.authority.check_source(&self.delivery)?;
        self.dispatch.check(&self.delivery)
    }

    fn reservation_request(
        &self,
        identity: &CaptureIdentity,
        maximum_expanded_bytes: u64,
    ) -> Result<Option<ReservationRequest>, TransportError> {
        self.check_identity(identity)?;
        let (agent, source_format) = self.delivery.locator.format.upload_names();
        Ok(Some(ReservationRequest {
            identity: identity.clone(),
            maximum_expanded_bytes,
            agent: agent.into(),
            source_format: source_format.into(),
            native_session_id: self.delivery.locator.native_session_id.clone(),
            membership_generation: self.delivery.membership_generation.clone(),
        }))
    }

    fn reserve(
        &mut self,
        identity: &CaptureIdentity,
        maximum_expanded_bytes: u64,
    ) -> Result<String, TransportError> {
        let request = self
            .reservation_request(identity, maximum_expanded_bytes)?
            .ok_or(TransportError::Rejected)?;
        self.reserve_saved(&request)
    }

    fn reserve_saved(&mut self, request: &ReservationRequest) -> Result<String, TransportError> {
        self.reserve(request, &|| Ok(()))
    }

    fn reserve_saved_with_spool_check(
        &mut self,
        request: &ReservationRequest,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<String, CaptureError> {
        self.reserve(request, check_spool)
    }

    fn take_upload_attempt(&mut self) -> Option<UploadAttempt> {
        self.latest_attempt.take()
    }

    fn set_recovery_context(&mut self, attempt: Option<&UploadAttempt>, finalization_intent: bool) {
        self.known_attempt = attempt.cloned();
        self.latest_attempt = None;
        self.finalization_intent = finalization_intent;
    }

    fn renew_transfer(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: Option<&UploadPlan>,
    ) -> Result<(), TransportError> {
        self.check_identity(&manifest.identity)?;
        self.renew(&Binding::new(reservation, plan), &|| Ok(()))
    }

    fn renew_transfer_with_spool_check(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: Option<&UploadPlan>,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        self.check_identity(&manifest.identity)?;
        self.renew(&Binding::new(reservation, plan), check_spool)
    }

    fn negotiate(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
    ) -> Result<UploadPlan, TransportError> {
        self.register(reservation, manifest, &|| Ok(()))
    }

    fn negotiate_with_spool_check(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<UploadPlan, CaptureError> {
        self.register(reservation, manifest, check_spool)
    }

    fn status(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> Result<ServerStatus, TransportError> {
        self.read_status(reservation, manifest, plan, &|| Ok(()), &mut |_| Ok(()))
    }

    fn status_with_spool_check(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
        save_attempt: &mut dyn FnMut(UploadAttempt) -> Result<(), CaptureError>,
    ) -> Result<ServerStatus, CaptureError> {
        self.read_status(reservation, manifest, plan, check_spool, save_attempt)
    }

    fn status_with_checkpoint(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        save_attempt: &mut dyn FnMut(UploadAttempt) -> Result<(), CaptureError>,
    ) -> Result<ServerStatus, CaptureError> {
        self.read_status(reservation, manifest, plan, &|| Ok(()), save_attempt)
    }

    fn upload_part(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        key: &ChunkKey,
        chunk: &Chunk,
        body: &mut dyn Read,
    ) -> Result<(), TransportError> {
        self.put(
            reservation,
            manifest,
            plan,
            (key, chunk),
            read_part_body(body, chunk)?,
            &|| Ok(()),
        )
    }

    fn upload_part_with_spool_check(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        part: (&ChunkKey, &Chunk),
        body: &mut dyn Read,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        check_spool()?;
        self.put(
            reservation,
            manifest,
            plan,
            part,
            read_part_body(body, part.1)?,
            check_spool,
        )
    }

    fn upload_saved_part(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        part: (&ChunkKey, &Chunk),
        file: File,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        let file = SavedPartFile::new(file);
        let reader = ExactPartReader::new(file.clone(), part.1.compressed_bytes);
        let result = self.put(reservation, manifest, plan, part, reader, check_spool);
        self.runtime.block_on(file.close());
        result
    }

    fn complete(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> Result<(), TransportError> {
        self.finalize(reservation, manifest, plan, &|| Ok(()))
    }

    fn complete_with_spool_check(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        _after_conflict: bool,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        self.finalize(reservation, manifest, plan, check_spool)
    }
}

/// Let the caller close a saved part even if HTTP keeps the request body alive
/// after a timeout. On Windows, a live chunk handle can block spool cleanup.
#[derive(Clone)]
struct SavedPartFile(Arc<Mutex<Option<tokio::fs::File>>>);

impl SavedPartFile {
    fn new(file: File) -> Self {
        Self(Arc::new(Mutex::new(Some(tokio::fs::File::from_std(file)))))
    }

    /// Stop new reads and close the handle after any pending file read finishes.
    async fn close(self) {
        let file = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .take()
            .expect("the upload owner closes the part once");
        drop(file.into_std().await);
    }
}

impl AsyncRead for SavedPartFile {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let mut file = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        let Some(file) = file.as_mut() else {
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        };
        Pin::new(file).poll_read(context, buffer)
    }
}

/// Stream exactly the saved part length. A local truncation after the hash
/// check must fail the request instead of reporting a complete body.
struct ExactPartReader<R> {
    reader: Take<R>,
}

impl<R: AsyncRead> ExactPartReader<R> {
    fn new(reader: R, length: u64) -> Self {
        Self {
            reader: reader.take(length),
        }
    }
}

impl<R: AsyncRead + Unpin> AsyncRead for ExactPartReader<R> {
    fn poll_read(
        mut self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let before = buffer.filled().len();
        ready!(Pin::new(&mut self.reader).poll_read(context, buffer))?;
        if buffer.filled().len() == before && buffer.remaining() != 0 && self.reader.limit() != 0 {
            return Poll::Ready(Err(io::ErrorKind::UnexpectedEof.into()));
        }
        Poll::Ready(Ok(()))
    }
}

fn read_part_body(
    body: &mut dyn Read,
    chunk: &Chunk,
) -> Result<io::Cursor<Vec<u8>>, TransportError> {
    if chunk.compressed_bytes > signed::MAX_PART_BYTES {
        return Err(TransportError::Rejected);
    }
    let mut bytes = Vec::new();
    body.take(chunk.compressed_bytes + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| TransportError::Offline)?;
    if bytes.len() as u64 != chunk.compressed_bytes {
        return Err(TransportError::Rejected);
    }
    Ok(io::Cursor::new(bytes))
}

/// Poll once while the host holds the fence. A successful fence must call back.
fn poll_admitted<T>(
    admit: impl FnOnce(&mut dyn FnMut()) -> Result<(), TransportError>,
    poll: impl FnOnce() -> T,
) -> Result<T, TransportError> {
    let mut poll = Some(poll);
    let mut progress = None;
    admit(&mut || {
        if let Some(poll) = poll.take() {
            progress = Some(poll());
        }
    })?;
    progress.ok_or(TransportError::Unauthorized)
}

/// Stop supplying new PUT bytes when the saved host access no longer applies.
/// Bytes already handed to HTTP can still be sent after access changes.
struct FencedReader<R> {
    reader: R,
    fence: Arc<dyn RequestFence>,
    progress: watch::Sender<Instant>,
    body_activity: Option<Box<dyn Send>>,
}

impl<R: AsyncRead + Unpin> AsyncRead for FencedReader<R> {
    fn poll_read(
        self: Pin<&mut Self>,
        context: &mut Context<'_>,
        buffer: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let Self {
            reader,
            fence,
            progress,
            body_activity,
        } = self.get_mut();
        let previous = buffer.filled().len();
        match poll_admitted(
            |start| fence.admit_body(start),
            || Pin::new(reader).poll_read(context, buffer),
        ) {
            Ok(Poll::Ready(Ok(()))) if buffer.filled().len() > previous => {
                progress.send_replace(Instant::now());
                if body_activity.is_none() {
                    *body_activity = fence.part_body_started();
                }
                Poll::Ready(Ok(()))
            }
            Ok(read) => read,
            Err(_) => Poll::Ready(Err(io::ErrorKind::PermissionDenied.into())),
        }
    }
}

fn put_budget(
    bytes: u64,
    expiry: Option<SystemTime>,
    now: SystemTime,
) -> Result<Duration, TransportError> {
    let budget = TIMEOUT + Duration::from_secs(bytes.div_ceil(PUT_BUDGET_BYTES_PER_SECOND));
    let Some(expiry) = expiry else {
        return Ok(budget);
    };
    let remaining = expiry
        .duration_since(now)
        .map_err(|_| TransportError::Offline)?;
    if remaining.is_zero() {
        return Err(TransportError::Offline);
    }
    Ok(budget.min(remaining))
}

/// Body reads indicate transport progress only. Cloud status confirms bytes.
async fn wait_for_put_timeout(deadline: Instant, mut progress: watch::Receiver<Instant>) {
    loop {
        let stall = *progress.borrow_and_update() + PUT_STALL;
        match tokio::time::timeout_at(deadline.min(stall), progress.changed()).await {
            Ok(Ok(())) if Instant::now() < deadline => {}
            Ok(Err(_)) => {
                tokio::time::sleep_until(deadline.min(stall)).await;
                return;
            }
            _ => return,
        }
    }
}

/// Keep a spool error from being misinterpreted as a lease conflict.
trait IsConflict {
    fn is_conflict(&self) -> bool;
}

impl IsConflict for TransportError {
    fn is_conflict(&self) -> bool {
        *self == Self::Conflict
    }
}

impl IsConflict for CaptureError {
    fn is_conflict(&self) -> bool {
        matches!(self, Self::Transport(TransportError::Conflict))
    }
}

fn canonical_origin(value: &str) -> Result<Url, TransportError> {
    let url = Url::parse(value).map_err(|_| TransportError::Rejected)?;
    if url.origin().ascii_serialization() != value
        || (url.scheme() != "https" && !debug_loopback_http(&url))
    {
        return Err(TransportError::Rejected);
    }
    Ok(url)
}

fn debug_loopback_http(url: &Url) -> bool {
    cfg!(debug_assertions)
        && url.scheme() == "http"
        && match url.host() {
            Some(url::Host::Domain("localhost")) => true,
            Some(url::Host::Ipv4(address)) => address.is_loopback(),
            Some(url::Host::Ipv6(address)) => address.is_loopback(),
            _ => false,
        }
}

/// A signed URL rejection says nothing about the API bearer. The next turn
/// checks saved status before it requests another URL for a missing part.
fn check_put(
    status: StatusCode,
    headers: &HeaderMap,
    retry_wait: &mut Option<RetryWait>,
) -> Result<(), TransportError> {
    if status.is_success() {
        return Ok(());
    }
    *retry_wait = retry_after(headers).map(RetryWait::Delivery);
    Err(TransportError::Offline)
}

async fn read_api(
    mut response: Response,
    route: Route<'_>,
    retry_wait: &mut Option<RetryWait>,
) -> Result<ApiResponse, TransportError> {
    let status = response.status().as_u16();
    match status {
        401 => {
            *retry_wait = retry_after(response.headers()).map(RetryWait::Delivery);
            return Err(TransportError::Unauthorized);
        }
        403 => {
            let minimum = Duration::from_secs(60);
            let delay = retry_after(response.headers())
                .unwrap_or(minimum)
                .max(minimum);
            *retry_wait = Some(RetryWait::Destination(delay));
            return Err(TransportError::Unauthorized);
        }
        409 => return Err(TransportError::Conflict),
        408 | 429 | 500..=599 => {
            *retry_wait = retry_after(response.headers()).map(RetryWait::Delivery);
            if status != 429 {
                return Err(TransportError::Offline);
            }
        }
        _ => {}
    }
    let body = read_bounded(&mut response).await?;
    if status == 429 {
        return Err(if route != Route::Reserve || capacity_refused(&body) {
            TransportError::Backpressure
        } else {
            TransportError::Offline
        });
    }
    if !response.status().is_success() {
        if status == 400
            && serde_json::from_slice::<ApiError>(&body)
                .is_ok_and(|error| error.code == "invalid_capture" && !error.retryable)
        {
            *retry_wait = match route {
                Route::Status(_) => Some(RetryWait::StatusRejected),
                Route::Cancel => Some(RetryWait::CancellationRejected),
                _ => None,
            };
        }
        return Err(TransportError::Rejected);
    }
    let attempt = if matches!(route, Route::Capabilities | Route::Cancel) {
        None
    } else {
        upload_attempt(response.headers()).map_err(|error| {
            if route == Route::Reserve {
                TransportError::Offline
            } else {
                error
            }
        })?
    };
    Ok(ApiResponse {
        status,
        body,
        attempt,
    })
}

/// Accept one delay or HTTP date. Only local backoff has a five-minute cap.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let mut values = headers.get_all(reqwest::header::RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() {
        return None;
    }
    let now = time::OffsetDateTime::now_utc().unix_timestamp();
    let seconds = if value.bytes().all(|byte| byte.is_ascii_digit()) {
        value.parse::<i64>().ok()?
    } else {
        // Use the server clock when available so a fast local clock cannot
        // shorten the wait. The queue starts this delay after the request.
        let server_time = headers
            .get(reqwest::header::DATE)
            .and_then(|date| http_timestamp(date.to_str().ok()?))
            .unwrap_or(now);
        http_timestamp(value)?.checked_sub(server_time)?
    };
    let seconds = seconds.max(1);
    // The durable deadline must fit in SQLite as Unix milliseconds.
    now.checked_add(seconds)?
        .checked_add(1)?
        .checked_mul(1_000)?;
    Some(Duration::from_secs(seconds as u64))
}

fn http_timestamp(value: &str) -> Option<i64> {
    if value.len() != 29 || !value.ends_with(" GMT") {
        return None;
    }
    let date =
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822).ok()?;
    // The mail date parser ignores the weekday.
    let weekday = ["Mon", "Tue", "Wed", "Thu", "Fri", "Sat", "Sun"]
        [usize::from(date.weekday().number_days_from_monday())];
    value.starts_with(weekday).then(|| date.unix_timestamp())
}

async fn read_bounded(response: &mut Response) -> Result<Vec<u8>, TransportError> {
    let mut bytes = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| TransportError::Offline)?
    {
        if chunk.len() > MAX_API_BYTES - bytes.len() {
            return Err(TransportError::Rejected);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

#[derive(Deserialize)]
struct ApiError {
    code: String,
    retryable: bool,
    #[serde(rename = "message")]
    _message: String,
    #[serde(rename = "request_id")]
    _request_id: String,
}

fn capacity_refused(body: &[u8]) -> bool {
    serde_json::from_slice::<ApiError>(body)
        .is_ok_and(|error| error.code == "capture_limit" && error.retryable)
}

fn upload_attempt(headers: &HeaderMap) -> Result<Option<UploadAttempt>, TransportError> {
    let mut ids = headers.get_all("antiburn-upload-attempt").iter();
    let mut deadlines = headers.get_all("antiburn-upload-expires-at").iter();
    match (ids.next(), deadlines.next()) {
        (None, None) => Ok(None),
        (Some(id), Some(deadline)) if ids.next().is_none() && deadlines.next().is_none() => {
            let id = id.to_str().map_err(|_| TransportError::Rejected)?;
            let deadline = deadline.to_str().map_err(|_| TransportError::Rejected)?;
            if !matches!(deadline.as_bytes().get(10), Some(b'T' | b't')) {
                return Err(TransportError::Rejected);
            }
            let expires_at = time::OffsetDateTime::parse(
                deadline,
                &time::format_description::well_known::Rfc3339,
            )
            .map_err(|_| TransportError::Rejected)?;
            if !expires_at.offset().is_utc() || deadline.ends_with("-00:00") {
                return Err(TransportError::Rejected);
            }
            UploadAttempt::new(id, expires_at.into())
                .map(Some)
                .map_err(|_| TransportError::Rejected)
        }
        _ => Err(TransportError::Rejected),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    };
    use tokio::io::AsyncWriteExt as _;

    struct AccountFence {
        admission: Mutex<()>,
        current: AtomicBool,
    }

    impl RequestFence for AccountFence {
        fn admit(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
            let _admission = self
                .admission
                .try_lock()
                .map_err(|_| TransportError::Backpressure)?;
            self.admit_body(start)
        }

        fn admit_body(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
            if !self.current.load(Ordering::Acquire) {
                return Err(TransportError::Unauthorized);
            }
            start();
            Ok(())
        }
    }

    #[test]
    fn puts_use_the_earliest_fixed_deadline() {
        let url =
            Url::parse("https://example.test/part?X-Amz-Date=20261209T120000Z&X-Amz-Expires=65")
                .unwrap();
        let expiry = signed::expires_at(&url).unwrap().unwrap();
        let start = expiry - Duration::from_secs(65);
        let bytes = 8 * 1024 * 1024;
        let budget = put_budget(bytes, None, start).unwrap();
        assert_eq!(budget, Duration::from_secs(79));
        assert_eq!(
            put_budget(bytes, Some(expiry), start),
            Ok(Duration::from_secs(65))
        );
        assert_eq!(
            put_budget(bytes, Some(expiry), expiry),
            Err(TransportError::Offline)
        );

        let duplicate = Url::parse(
            "https://example.test/part?X-Amz-Date=20261209T120000Z&X-Amz-Expires=65&X-Amz-Expires=90",
        ).unwrap();
        assert_eq!(
            signed::expires_at(&duplicate),
            Err(TransportError::Rejected)
        );
    }

    #[tokio::test]
    async fn put_reader_rechecks_account_access_after_pending() {
        let fence = Arc::new(AccountFence {
            admission: Mutex::new(()),
            current: AtomicBool::new(true),
        });
        let (reader, mut writer) = tokio::io::duplex(8);
        let mut reader = FencedReader {
            reader,
            fence: fence.clone(),
            progress: watch::channel(Instant::now()).0,
            body_activity: None,
        };
        let mut byte = [0];
        writer.write_all(&[1]).await.unwrap();
        let progress = poll_fn(|context| {
            let _held = fence.admission.lock().unwrap();
            let mut buffer = ReadBuf::new(&mut byte);
            assert_eq!(
                fence.admit(&mut || panic!("first poll must wait for admission")),
                Err(TransportError::Backpressure)
            );
            Poll::Ready(Pin::new(&mut reader).poll_read(context, &mut buffer))
        })
        .await;
        assert!(matches!(progress, Poll::Ready(Ok(()))));
        assert_eq!(byte, [1]);

        let progress = poll_fn(|context| {
            let mut buffer = ReadBuf::new(&mut byte);
            Poll::Ready(Pin::new(&mut reader).poll_read(context, &mut buffer))
        })
        .await;
        assert!(progress.is_pending());
        fence.current.store(false, Ordering::Release);
        writer.write_all(&[2]).await.unwrap();
        let error = reader.read_exact(&mut byte).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(byte, [1]);
    }

    #[tokio::test]
    async fn saved_part_reader_rejects_early_eof() {
        let mut bytes = Vec::new();
        let mut reader = ExactPartReader::new(io::Cursor::new(b"part"), 4);
        reader.read_to_end(&mut bytes).await.unwrap();
        assert_eq!(bytes, b"part");

        bytes.clear();
        let mut reader = ExactPartReader::new(io::Cursor::new(b"part"), 5);
        let error = reader.read_to_end(&mut bytes).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::UnexpectedEof);
    }
}
