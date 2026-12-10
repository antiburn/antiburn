//! Bounded HTTP for the existing capture protocol. An adapter keeps attempt
//! state for one spool claim and never stores credentials or signed URLs.

use crate::{
    queue::{Delivery, Service},
    runtime::{RetryWait, TransportFactory},
};
use antiburn_cloud_capture::{
    CaptureIdentity, CaptureManifest, Chunk, ChunkKey, Error as CaptureError, ReservationRequest,
    ServerStatus, Transport, TransportError, UploadAttempt, UploadPlan,
};
use async_trait::async_trait;
use reqwest::{Client, Method, RequestBuilder, Response, Url, header::HeaderMap};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    fs::File,
    io::{self, Read},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll, ready},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, ReadBuf, Take},
    runtime::Handle,
};
use tokio_util::io::ReaderStream;

mod signed;

const MAX_API_BYTES: usize = 2 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(15);
const PART_BYTES_PER_SECOND: u64 = 64 * 1024;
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
}

/// Own account access, consent and source permissions outside the runtime.
/// Check the exact saved service, account, membership and approval IDs on each
/// call. Temporary access loss returns a closed transport error.
#[async_trait]
pub trait Authority: Send + Sync {
    /// Check the current source grant and content permission without network I/O.
    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError>;

    /// Supply current API proof after checking this operation for the saved
    /// delivery. For `Put`, the adapter discards the bearer. Implementations
    /// must not hold a database transaction while refreshing credentials.
    async fn authorize(
        &self,
        delivery: &Delivery,
        operation: Operation,
    ) -> Result<String, TransportError>;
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

    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError> {
        if self.service != delivery.service {
            return Err(TransportError::Unauthorized);
        }
        self.authority.check_source(delivery)
    }

    fn connect(&self, delivery: &Delivery) -> Result<HttpTransport, TransportError> {
        if self.service != delivery.service {
            return Err(TransportError::Unauthorized);
        }
        Ok(HttpTransport {
            delivery: delivery.clone(),
            resource: self.resource.clone(),
            authority: self.authority.clone(),
            client: self.client.clone(),
            runtime: Handle::try_current().map_err(|_| TransportError::Offline)?,
            known_attempt: None,
            latest_attempt: None,
            finalization_intent: false,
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
        Ok(capabilities.max_expanded_bytes.min(MAX_CAPTURE_BYTES))
    }

    fn retry_wait(&self, transport: &HttpTransport) -> Option<RetryWait> {
        transport.retry_wait
    }
}

/// Bridge the capture library's synchronous checkpoint API to Tokio HTTP.
/// One bounded blocking lane owns the capture's descriptors while the network
/// future runs. It does not hold a shared mutex or database transaction.
pub struct HttpTransport {
    delivery: Delivery,
    resource: Url,
    authority: Arc<dyn Authority>,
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
}

impl Route<'_> {
    fn operation(self) -> Operation {
        match self {
            Self::Capabilities => Operation::Capabilities,
            Self::Reserve => Operation::Reserve,
            Self::Manifest => Operation::Manifest,
            Self::Status(_) => Operation::Status,
            Self::PartGrant => Operation::PartGrant,
            Self::Finalize => Operation::Finalize,
            Self::Renew => Operation::Renew,
        }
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
    fn bearer(&self, operation: Operation) -> Result<String, TransportError> {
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
        let url = self
            .resource
            .join(&target)
            .map_err(|_| TransportError::Rejected)?;
        let mut request = if matches!(route, Route::Status(_) | Route::Capabilities) {
            self.client.get(url)
        } else {
            let bytes = serde_json::to_vec(body).map_err(|_| TransportError::Rejected)?;
            if bytes.len() > MAX_API_BYTES {
                return Err(TransportError::Rejected.into());
            }
            self.client
                .post(url)
                .header("content-type", "application/json")
                .body(bytes)
        };
        check_spool()?;
        request = request.bearer_auth(self.bearer(route.operation())?);
        check_spool()?;
        Ok(self
            .runtime
            .block_on(send_api(request, route, &mut self.retry_wait))?)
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
        let mut response = match self.request(route, &(), check_spool) {
            Err(error) if error.is_conflict() && !self.finalization_intent => {
                self.renew(&Binding::new(reservation, Some(plan)), check_spool)?;
                if let Some(attempt) = &self.latest_attempt {
                    save_attempt(attempt.clone())?;
                }
                self.request(route, &(), check_spool)?
            }
            result => result?,
        };
        if let Some((previous, reported)) =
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
        body: reqwest::Body,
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
        if response.attempt != self.known_attempt {
            return Err(TransportError::Offline.into());
        }
        let part = serde_json::from_slice(&response.body).map_err(|_| TransportError::Rejected)?;
        let (url, headers) = signed::request(part, chunk, self.resource.scheme() == "http")?;
        drop(self.bearer(Operation::Put)?);
        check_spool()?;
        let request = self
            .client
            .request(Method::PUT, url)
            .timeout(
                TIMEOUT
                    + Duration::from_secs(chunk.compressed_bytes.div_ceil(PART_BYTES_PER_SECOND)),
            )
            .headers(headers)
            .body(body);
        let response = self
            .runtime
            .block_on(request.send())
            .map_err(|_| TransportError::Offline)?;
        if !response.status().is_success() {
            return Err(TransportError::Offline.into());
        }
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
    fn check_source_authority(&self) -> Result<(), TransportError> {
        self.authority.check_source(&self.delivery)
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
        let file = ExactPartReader::new(tokio::fs::File::from_std(file), part.1.compressed_bytes);
        let stream = ReaderStream::with_capacity(file, 64 * 1024);
        self.put(
            reservation,
            manifest,
            plan,
            part,
            reqwest::Body::wrap_stream(stream),
            check_spool,
        )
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

fn read_part_body(body: &mut dyn Read, chunk: &Chunk) -> Result<reqwest::Body, TransportError> {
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
    Ok(bytes.into())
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

async fn send_api(
    request: RequestBuilder,
    route: Route<'_>,
    retry_wait: &mut Option<RetryWait>,
) -> Result<ApiResponse, TransportError> {
    let mut response = request.send().await.map_err(|_| TransportError::Offline)?;
    let status = response.status().as_u16();
    match status {
        401 => return Err(TransportError::Unauthorized),
        403 => {
            let minimum = Duration::from_secs(60);
            let delay = retry_after(response.headers())
                .unwrap_or(minimum)
                .max(minimum);
            *retry_wait = Some(RetryWait::Destination(delay));
            return Err(TransportError::Unauthorized);
        }
        409 => return Err(TransportError::Conflict),
        429 | 500..=599 => {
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
        return Err(TransportError::Rejected);
    }
    let attempt = if route == Route::Capabilities {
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

/// Accept one delay or HTTP date and bound the service-directed wait.
fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let mut values = headers.get_all(reqwest::header::RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?;
    if values.next().is_some() {
        return None;
    }
    let seconds = value.parse::<u64>().ok().or_else(|| {
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822)
            .ok()
            .map(|deadline| {
                deadline
                    .unix_timestamp()
                    .saturating_sub(time::OffsetDateTime::now_utc().unix_timestamp())
                    .max(1) as u64
            })
    })?;
    Some(Duration::from_secs(seconds.clamp(1, 300)))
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

fn capacity_refused(body: &[u8]) -> bool {
    #[derive(Deserialize)]
    struct ApiError {
        code: String,
        retryable: bool,
        #[serde(rename = "message")]
        _message: String,
        #[serde(rename = "request_id")]
        _request_id: String,
    }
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
