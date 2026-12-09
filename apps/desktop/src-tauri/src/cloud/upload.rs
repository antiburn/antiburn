//! Bounded session upload HTTP. API proof stays inside the auth engine.
//! Signed upload locations exist only for one request and never enter storage,
//! renderer state, tracing, or errors.

use super::{auth, engine::RequestAuthority, sync::session_sync};
use crate::store::cloud_capture::SourceKind;
use antiburn_cloud_capture::{
    CaptureIdentity, CaptureManifest, Chunk, ChunkKey, Error as CaptureError, Limits,
    ReservationRequest, ServerStatus, Transport, TransportError, UploadAttempt, UploadPlan,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet},
    io::Read,
    time::Duration,
};

const MAX_API_BYTES: u64 = 2 * 1024 * 1024;
/// The Desktop ceiling for all expanded capture streams together.
pub(super) const MAX_DESKTOP_CAPTURE_BYTES: u64 = 1_000_000_000;

/// The engine admits only these fixed capture routes on its pinned resource.
#[derive(Clone, Copy, Debug)]
pub(super) enum Route {
    Capabilities,
    Reserve,
    Manifest,
    Status,
    Parts,
    Finalize,
    Renew,
    Cancel,
}

impl Route {
    fn path(self, capture: &str) -> String {
        match self {
            Self::Capabilities => "/v1/captures/capabilities".into(),
            Self::Reserve => "/v1/captures".into(),
            Self::Manifest => format!("/v1/captures/{capture}/manifest"),
            Self::Status => format!("/v1/captures/{capture}"),
            Self::Parts => format!("/v1/captures/{capture}/part-urls"),
            Self::Finalize => format!("/v1/captures/{capture}/finalize"),
            Self::Renew => format!("/v1/captures/{capture}/renew-lease"),
            Self::Cancel => format!("/v1/captures/{capture}/cancel"),
        }
    }
}

/// Build the exact status target for the frozen plan, both to poll and to
/// check the finalization response. Never use a response URL to send a request.
fn status_target(capture: &str, plan: &str, manifest: &str) -> String {
    let path = Route::Status.path(capture);
    let query = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("plan_id", plan)
        .append_pair("manifest_sha256", manifest)
        .finish();
    format!("{path}?{query}")
}

/// A bounded response without request URLs, headers, or credentials.
pub(super) struct ApiResponse {
    pub status: u16,
    pub body: Vec<u8>,
    pub retry_after: Option<Duration>,
    attempt: Option<UploadAttempt>,
}

/// A service that reports upload attempts must send each header exactly once.
fn upload_attempt(
    headers: &reqwest::header::HeaderMap,
) -> Result<Option<UploadAttempt>, TransportError> {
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

/// Send only to the configured API origin. The caller checks the current grant
/// just before dispatch. No client has cookie storage enabled.
pub(super) fn api_request(
    config: &auth::Config,
    access: &str,
    identity: &CaptureIdentity,
    route: Route,
    body: &impl Serialize,
    before_dispatch: impl FnOnce() -> Result<(), TransportError>,
) -> Result<ApiResponse, TransportError> {
    if !super::capture::valid_capture_id(&identity.capture_id) {
        return Err(TransportError::Rejected);
    }
    let bytes = serde_json::to_vec(body).map_err(|_| TransportError::Rejected)?;
    if bytes.len() as u64 > MAX_API_BYTES {
        return Err(TransportError::Rejected);
    }
    let target = if matches!(route, Route::Status) {
        let context: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|_| TransportError::Rejected)?;
        let plan = context["plan_id"]
            .as_str()
            .ok_or(TransportError::Rejected)?;
        let manifest = context["manifest_sha256"]
            .as_str()
            .ok_or(TransportError::Rejected)?;
        status_target(&identity.capture_id, plan, manifest)
    } else {
        route.path(&identity.capture_id)
    };
    let url = url::Url::parse(&config.resource)
        .and_then(|origin| origin.join(&target))
        .map_err(|_| TransportError::Rejected)?;
    let client = auth::client(&url).map_err(|_| TransportError::Offline)?;
    let request = if matches!(route, Route::Status | Route::Capabilities) {
        client.get(url)
    } else {
        client
            .post(url)
            .header("content-type", "application/json")
            .body(bytes)
    };
    let request = request
        .bearer_auth(access)
        .build()
        .map_err(|_| TransportError::Offline)?;
    before_dispatch()?;
    let response = client
        .execute(request)
        .map_err(|_| TransportError::Offline)?;
    let status = response.status().as_u16();
    let attempt = if response.status().is_success()
        && !matches!(route, Route::Capabilities | Route::Cancel)
    {
        upload_attempt(response.headers()).map_err(|error| {
            if matches!(route, Route::Reserve) {
                // The service may have accepted the saved request before sending this reply.
                TransportError::Offline
            } else {
                error
            }
        })?
    } else {
        None
    };
    let retry_after = response
        .headers()
        .get(reqwest::header::RETRY_AFTER)
        .and_then(|value| value.to_str().ok())
        .and_then(retry_delay);
    let mut body = Vec::new();
    if !matches!(status, 401 | 403) {
        response
            .take(MAX_API_BYTES + 1)
            .read_to_end(&mut body)
            .map_err(|_| TransportError::Offline)?;
        if body.len() as u64 > MAX_API_BYTES {
            return Err(TransportError::Rejected);
        }
    }
    Ok(ApiResponse {
        status,
        body,
        retry_after,
        attempt,
    })
}

/// Bound service-directed waits. Invalid hints leave the caller's normal backoff.
fn retry_delay(value: &str) -> Option<Duration> {
    let seconds = value.parse::<u64>().ok().or_else(|| {
        time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc2822)
            .ok()
            .map(|deadline| {
                deadline
                    .unix_timestamp()
                    .saturating_sub(super::now())
                    .max(1) as u64
            })
    })?;
    Some(Duration::from_secs(seconds.clamp(1, 300)))
}

/// Safe operation outcome, separate from the capture library's closed errors.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Backpressure,
    Offline,
    Unauthorized,
    RouteDenied,
    Conflict,
    SourceSuppressed,
    Unavailable,
    Rejected,
}

/// Verified upload bounds. Missing or disabled service support never selects a
/// local default. The spool counts all streams against the advertised total.
#[derive(Deserialize)]
pub(super) struct Capabilities {
    enabled: bool,
    max_expanded_bytes: u64,
    chunk_expanded_bytes: u64,
    source_formats: Vec<String>,
}

/// Validated service bounds and exact format names.
pub(super) struct UploadCapabilities {
    pub limits: Limits,
    formats: BTreeSet<String>,
}

impl UploadCapabilities {
    /// An advertised format must match a local exporter exactly.
    pub(super) fn supports(&self, kind: SourceKind) -> bool {
        self.formats.contains(kind.upload_names().1)
    }
}

impl Capabilities {
    /// Keep capture below the current service bound without clipping source.
    pub(super) fn validate(self) -> Result<UploadCapabilities, Failure> {
        use antiburn_cloud_capture::{CHUNK_BYTES, MAX_EXPANDED_BYTES, METADATA_BYTES};
        let format_count = self.source_formats.len();
        let formats = self.source_formats.into_iter().collect::<BTreeSet<_>>();
        if !self.enabled
            || self.max_expanded_bytes > MAX_EXPANDED_BYTES
            || self.max_expanded_bytes <= 2 * METADATA_BYTES
            || self.chunk_expanded_bytes != CHUNK_BYTES
            || formats.len() != format_count
            || ![
                SourceKind::ClaudeJsonl,
                SourceKind::OpenCodeSqliteV2,
                SourceKind::CodexJsonl,
                SourceKind::PiJsonl,
                SourceKind::CursorIdeComposer,
                SourceKind::CursorCliAgentJsonl,
            ]
            .iter()
            .any(|kind| formats.contains(kind.upload_names().1))
        {
            return Err(Failure::Unavailable);
        }
        let capture_bytes = self.max_expanded_bytes.min(MAX_DESKTOP_CAPTURE_BYTES);
        Ok(UploadCapabilities {
            limits: Limits {
                source_bytes: capture_bytes,
                capture_bytes,
                ..Limits::default()
            },
            formats,
        })
    }
}

/// Keep a safe capability failure and its service-directed retry delay.
#[derive(Debug)]
pub(super) struct CapabilityFailure {
    pub failure: Failure,
    pub retry_after: Option<Duration>,
}

/// Keep server backoff with capability failures before any capture job exists.
pub(super) fn capabilities(
    engine: &mut impl RequestAuthority,
    account: &str,
    destination: (&str, Option<&str>),
    account_current: &dyn Fn() -> bool,
    current: &dyn Fn() -> bool,
) -> Result<UploadCapabilities, CapabilityFailure> {
    let identity = CaptureIdentity {
        capture_id: "capabilities".into(),
        account_id: account.into(),
        destination_id: destination.0.into(),
        source_id: "capabilities".into(),
    };
    let origin = engine
        .with_engine(|engine| engine.resource_origin().map(str::to_owned))
        .ok()
        .flatten()
        .ok_or(CapabilityFailure {
            failure: Failure::Unavailable,
            retry_after: None,
        })?;
    let mut transport = HttpTransport::new(engine, account_current, current, &origin, None)
        .with_membership_generation(destination.1);
    let response = transport
        .request(&identity, Route::Capabilities, &())
        .map_err(|_| CapabilityFailure {
            failure: transport.failure.unwrap_or(Failure::Rejected),
            retry_after: transport.retry_after,
        })?;
    let value: Capabilities = transport.decode(response).map_err(|_| CapabilityFailure {
        failure: transport.failure.unwrap_or(Failure::Rejected),
        retry_after: transport.retry_after,
    })?;
    value.validate().map_err(|failure| CapabilityFailure {
        failure,
        retry_after: None,
    })
}

/// Candidate-owned public metadata required by reservation before payload reads.
pub(super) struct Source {
    pub agent: &'static str,
    pub source_format: &'static str,
    pub native_session_id: String,
}

impl Source {
    /// Select exact public provider names, not an installed producer version.
    pub(super) fn from_candidate(candidate: &antiburn_cloud_capture::Candidate) -> Self {
        let (agent, source_format) = SourceKind::from(candidate.source_kind()).upload_names();
        Self {
            agent,
            source_format,
            native_session_id: candidate.native_session_id().into(),
        }
    }
}

/// The scheduler owns this limit across turns. The adapter uses it to choose
/// between asking the scheduler to replay and renewing a conflicting lease.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FinalizationRecovery {
    Retry(u8),
    Submitted,
    Exhausted,
}

/// A short-lived adapter uses account authority for one capture or resume step.
/// One sync worker bounds API calls and part uploads.
pub(super) struct HttpTransport<'a, A> {
    engine: &'a mut A,
    account_current: &'a dyn Fn() -> bool,
    current: &'a dyn Fn() -> bool,
    source: Option<Source>,
    resource_origin: String,
    membership_generation: Option<String>,
    latest_attempt: Option<UploadAttempt>,
    known_attempt: Option<UploadAttempt>,
    finalization_intent: bool,
    completion_submitted: bool,
    finalization_recovery: FinalizationRecovery,
    remaining_finalization_replays: Option<&'a Cell<u8>>,
    expected_file_generation: Option<&'a str>,
    reservation_ready: Option<&'a dyn Fn() -> Result<(), TransportError>>,
    source_authority: Option<&'a dyn Fn() -> bool>,
    codex_state: Option<&'a dyn Fn() -> Result<(), CaptureError>>,
    pub(super) codex_failure: Option<CaptureError>,
    pub failure: Option<Failure>,
    pub retry_after: Option<Duration>,
    /// Status and renewal both refused the exact frozen binding with a conflict.
    pub status_renewal_conflict: bool,
    /// A modern status conflict needs a saved finalization replay before renewal.
    pub(super) status_finalization_conflict: bool,
}

impl<'a, A: RequestAuthority> HttpTransport<'a, A> {
    /// Use the engine without exposing its private access proof.
    /// `account_current` excludes content pause. `current` checks both account
    /// and content-policy generations before service or object-storage work.
    pub(super) fn new(
        engine: &'a mut A,
        account_current: &'a dyn Fn() -> bool,
        current: &'a dyn Fn() -> bool,
        resource_origin: &str,
        source: Option<Source>,
    ) -> Self {
        Self {
            engine,
            account_current,
            current,
            source,
            resource_origin: resource_origin.into(),
            membership_generation: None,
            latest_attempt: None,
            known_attempt: None,
            finalization_intent: false,
            completion_submitted: false,
            finalization_recovery: FinalizationRecovery::Retry(0),
            remaining_finalization_replays: None,
            expected_file_generation: None,
            reservation_ready: None,
            source_authority: None,
            codex_state: None,
            codex_failure: None,
            failure: None,
            retry_after: None,
            status_renewal_conflict: false,
            status_finalization_conflict: false,
        }
    }

    /// Pin the Team membership from the saved job or explicit folder approval.
    pub(super) fn with_membership_generation(mut self, generation: Option<&str>) -> Self {
        self.membership_generation = generation.map(str::to_owned);
        self
    }

    /// Use the saved submission and scheduler replay state for this turn.
    /// The replay limit does not prevent renewal or status polling.
    pub(super) fn with_finalization_recovery(
        mut self,
        recovery: FinalizationRecovery,
        completion_submitted: bool,
    ) -> Self {
        self.finalization_recovery = recovery;
        self.completion_submitted = completion_submitted;
        self
    }

    /// Charge each saved finalization request, including a resend after renewal.
    /// The scheduler supplies the budget for the attempt saved by the spool.
    pub(super) fn limit_finalization_replays(
        &mut self,
        remaining: &'a Cell<u8>,
        completion_submitted: bool,
    ) {
        self.remaining_finalization_replays = Some(remaining);
        self.completion_submitted = completion_submitted;
    }

    /// Bind the local job observation to the file handles the spool pins.
    pub(super) fn with_expected_file_generation(mut self, observation: &'a str) -> Self {
        self.expected_file_generation = observation
            .starts_with(antiburn_cloud_capture::FILE_GENERATION_PREFIX)
            .then_some(observation);
        self
    }

    /// Commit the host's dispatch state after the spool publishes the exact
    /// request. An error stops the first request before any network I/O.
    pub(super) fn with_reservation_ready(
        mut self,
        ready: &'a dyn Fn() -> Result<(), TransportError>,
    ) -> Self {
        self.reservation_ready = Some(ready);
        self
    }

    /// Recheck a live repository rule before reading content, sending a PUT, or finalizing.
    pub(super) fn with_source_authority(mut self, check: &'a dyn Fn() -> bool) -> Self {
        self.source_authority = Some(check);
        self
    }

    /// Check mutable Codex state before requests that create or publish a capture.
    pub(super) fn with_codex_state(
        mut self,
        check: &'a dyn Fn() -> Result<(), CaptureError>,
    ) -> Self {
        self.codex_state = Some(check);
        self
    }

    /// Keep a local pause or policy change separate from loss of account access.
    fn check_current_authority(&self) -> Result<(), TransportError> {
        if !(self.account_current)()
            || !self
                .engine
                .with_engine(|engine| engine.session().is_some())
                .unwrap_or(false)
        {
            return Err(TransportError::Unauthorized);
        }
        if !(self.current)() {
            return Err(TransportError::Rejected);
        }
        Ok(())
    }

    fn request(
        &mut self,
        identity: &CaptureIdentity,
        route: Route,
        body: &impl Serialize,
    ) -> Result<ApiResponse, TransportError> {
        self.request_with_spool_check(identity, route, body, &|| Ok(()))
    }

    /// Check ownership before account work and again at the HTTP dispatch.
    /// Keep a spool failure separate from a service rejection or conflict.
    fn request_with_spool_check<E: From<TransportError>>(
        &mut self,
        identity: &CaptureIdentity,
        route: Route,
        body: &impl Serialize,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<ApiResponse, E> {
        self.failure = None;
        check_spool()?;
        if matches!(route, Route::Finalize)
            && let Err(error) = self.check_source_authority()
        {
            self.failure = Some(if error == TransportError::Unauthorized {
                Failure::Unauthorized
            } else {
                Failure::Rejected
            });
            return Err(error.into());
        }
        // An adapter without a candidate replays the saved reservation without reading source.
        let codex_state = if matches!(route, Route::Finalize | Route::Manifest | Route::Parts)
            || (matches!(route, Route::Reserve) && self.source.is_some())
        {
            self.codex_state
        } else {
            None
        };
        let codex_failure = &mut self.codex_failure;
        let remaining_replays = self.remaining_finalization_replays;
        let status_app = if matches!(route, Route::Finalize) {
            self.engine.session_sync_app().cloned()
        } else {
            None
        };
        let account_generation = self.engine.expected_generation();
        let mut _transfer = None;
        let mut spool_failure = None;
        let response = self.engine.capture_request(
            identity,
            (&self.resource_origin, self.membership_generation.as_deref()),
            route,
            body,
            (self.account_current, self.current),
            (
                || check_codex_state(codex_state, codex_failure),
                || {
                    check_spool().map_err(|error| {
                        spool_failure = Some(error);
                        TransportError::Rejected
                    })?;
                    if matches!(route, Route::Finalize)
                        && let Some(remaining) = remaining_replays
                    {
                        let next = remaining
                            .get()
                            .checked_sub(1)
                            .ok_or(TransportError::Backpressure)?;
                        remaining.set(next);
                    }
                    if let Some(app) = &status_app {
                        _transfer = session_sync::begin_transfer(
                            app,
                            identity,
                            &self.resource_origin,
                            account_generation,
                        );
                    }
                    Ok(())
                },
            ),
        );
        if let Some(error) = spool_failure {
            return Err(error);
        }
        match response {
            Ok(response) => {
                self.retry_after = response.retry_after;
                let (failure, error) = match response.status {
                    200..=299 => {
                        self.failure = None;
                        return Ok(response);
                    }
                    401 => (Failure::Unauthorized, TransportError::Unauthorized),
                    403 => (Failure::RouteDenied, TransportError::Rejected),
                    409 if matches!(route, Route::Reserve) && source_suppressed(&response.body) => {
                        (Failure::SourceSuppressed, TransportError::Conflict)
                    }
                    409 => (Failure::Conflict, TransportError::Conflict),
                    429 => (
                        Failure::Backpressure,
                        if !matches!(route, Route::Reserve) || capacity_refused(&response.body) {
                            TransportError::Backpressure
                        } else {
                            // An unknown reserve response cannot permit new source reads.
                            TransportError::Offline
                        },
                    ),
                    404 if matches!(route, Route::Renew)
                        && self.finalization_intent
                        && self.completion_submitted =>
                    {
                        // A missing lease does not disprove a saved submission.
                        (Failure::Backpressure, TransportError::Backpressure)
                    }
                    404 | 405 | 501 => (Failure::Unavailable, TransportError::Rejected),
                    500..=599 => (Failure::Offline, TransportError::Offline),
                    _ => (Failure::Rejected, TransportError::Rejected),
                };
                if failure == Failure::Backpressure {
                    tracing::info!(
                        event = "cloud_capture_api_backpressure",
                        route = ?route,
                        http_status = response.status,
                        failure = ?failure,
                    );
                } else {
                    tracing::warn!(
                        event = "cloud_capture_api_failed",
                        route = ?route,
                        http_status = response.status,
                        failure = ?failure,
                    );
                }
                self.failure = Some(failure);
                Err(error.into())
            }
            Err(error) => {
                self.failure = Some(match error {
                    TransportError::Backpressure => Failure::Backpressure,
                    TransportError::Offline => Failure::Offline,
                    TransportError::Unauthorized => Failure::Unauthorized,
                    TransportError::Conflict => Failure::Conflict,
                    TransportError::Rejected => Failure::Rejected,
                });
                tracing::warn!(
                    event = "cloud_capture_request_failed",
                    route = ?route,
                    failure = ?self.failure,
                );
                Err(error.into())
            }
        }
    }

    /// Reuse the same body and binding. Do not replay if renewal fails.
    fn request_with_renewal<E: From<TransportError>>(
        &mut self,
        identity: &CaptureIdentity,
        route: Route,
        body: &impl Serialize,
        binding: &impl Serialize,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<ApiResponse, E> {
        match self.request_with_spool_check(identity, route, body, check_spool) {
            Err(_) if self.failure == Some(Failure::Conflict) => {
                self.renew_after_conflict(identity, route, binding, check_spool)?;
                self.request_with_spool_check(identity, route, body, check_spool)
            }
            result => result,
        }
    }

    fn renew_after_conflict<E: From<TransportError>>(
        &mut self,
        identity: &CaptureIdentity,
        route: Route,
        binding: &impl Serialize,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        tracing::info!(event = "cloud_capture_renewal_started", route = ?route);
        if let Err(error) = self.request_no_content(identity, Route::Renew, binding, check_spool) {
            self.status_renewal_conflict =
                matches!(route, Route::Status) && self.failure == Some(Failure::Conflict);
            tracing::warn!(
                event = "cloud_capture_renewal_failed",
                route = ?route,
                failure = ?self.failure,
            );
            return Err(error);
        }
        tracing::info!(event = "cloud_capture_renewal_succeeded", route = ?route);
        Ok(())
    }

    /// Save an attempt from a successful renewal before the next status request.
    /// If a renewal reply was lost, confirm a newer ID with the frozen plan first.
    fn read_status<E: From<TransportError>>(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        check_spool: &dyn Fn() -> Result<(), E>,
        mut save_attempt: impl FnMut(UploadAttempt) -> Result<(), E>,
    ) -> Result<ServerStatus, E> {
        let identity = &manifest.identity;
        let binding = Context::new(reservation, plan);
        let status = self.request_with_spool_check(identity, Route::Status, &binding, check_spool);
        let mut response = match status {
            Err(_) if self.failure == Some(Failure::Conflict) => {
                let modern_finalization = self.known_attempt.is_some() && self.finalization_intent;
                if modern_finalization
                    && matches!(self.finalization_recovery, FinalizationRecovery::Retry(_))
                {
                    // The spool must save the replay reply before another submission.
                    self.status_finalization_conflict = true;
                    self.failure = Some(Failure::Backpressure);
                    return Err(TransportError::Backpressure.into());
                }
                let submitted = modern_finalization
                    && self.finalization_recovery == FinalizationRecovery::Submitted;
                let previous_attempt = self.known_attempt.clone();
                if let Err(error) =
                    self.renew_after_conflict(identity, Route::Status, &binding, check_spool)
                {
                    if submitted && self.status_renewal_conflict {
                        self.failure = Some(Failure::Backpressure);
                        return Err(TransportError::Backpressure.into());
                    }
                    return Err(error);
                }
                if let Some(attempt) = &self.latest_attempt {
                    save_attempt(attempt.clone())?;
                }
                match self.request_with_spool_check(identity, Route::Status, &binding, check_spool)
                {
                    Err(_)
                        if self.failure == Some(Failure::Conflict)
                            && submitted
                            && self.known_attempt == previous_attempt =>
                    {
                        // A renewed lease does not prove the submission ended.
                        self.failure = Some(Failure::Backpressure);
                        return Err(TransportError::Backpressure.into());
                    }
                    result => result?,
                }
            }
            result => result?,
        };
        if response.status == 200
            && self.latest_attempt.is_none()
            && let Some((known, reported)) =
                self.known_attempt.as_ref().zip(response.attempt.as_ref())
            && reported.is_newer_than(known)
        {
            // A status reply alone cannot move the saved attempt. Reading the
            // frozen plan checks the reservation even after integrity acceptance.
            let readback = self.request_with_spool_check(
                identity,
                Route::Manifest,
                &serde_json::json!({"reservation_id": reservation, "manifest": manifest}),
                check_spool,
            )?;
            if readback.status != 200
                || !serde_json::from_slice::<UploadPlan>(&readback.body)
                    .is_ok_and(|saved_plan| saved_plan == *plan)
            {
                self.failure = Some(Failure::Rejected);
                return Err(TransportError::Rejected.into());
            }
            if readback.attempt.as_ref() != Some(reported) {
                self.failure = Some(Failure::Offline);
                return Err(TransportError::Offline.into());
            }
            self.record_attempt(readback.attempt)?;
            save_attempt(reported.clone())?;
            response =
                self.request_with_spool_check(identity, Route::Status, &binding, check_spool)?;
        }
        if response.status == 200
            && self.known_attempt.is_some()
            && response.attempt != self.known_attempt
        {
            // An older API task can omit the headers during rollout.
            // Retry without trusting its receipts or acceptance.
            self.failure = Some(Failure::Offline);
            return Err(TransportError::Offline.into());
        }
        Ok(self.decode(response)?)
    }

    /// Cancel only an empty preparation under its exact saved reservation.
    /// The caller saves intent before this call and checks current authority
    /// again before releasing the local entry. A conflict does not renew or
    /// confirm the cancellation.
    pub(super) fn cancel_preparation(
        &mut self,
        identity: &CaptureIdentity,
        reservation_id: &str,
    ) -> Result<(), TransportError> {
        self.request_no_content(
            identity,
            Route::Cancel,
            &serde_json::json!({
                "reservation_id": reservation_id,
                "manifest_sha256": null,
                "plan_id": null,
            }),
            &|| Ok(()),
        )
    }

    fn request_no_content<E: From<TransportError>>(
        &mut self,
        identity: &CaptureIdentity,
        route: Route,
        binding: &impl Serialize,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        let response = self.request_with_spool_check(identity, route, binding, check_spool)?;
        if response.status != 204 || !response.body.is_empty() {
            self.failure = Some(Failure::Rejected);
            return Err(TransportError::Rejected.into());
        }
        Ok(self.record_attempt(response.attempt)?)
    }

    fn decode<T: DeserializeOwned>(&mut self, response: ApiResponse) -> Result<T, TransportError> {
        if response.status != 200 {
            self.failure = Some(Failure::Rejected);
            return Err(TransportError::Rejected);
        }
        let decoded = serde_json::from_slice(&response.body).map_err(|_| {
            self.failure = Some(Failure::Rejected);
            TransportError::Rejected
        })?;
        self.record_attempt(response.attempt)?;
        Ok(decoded)
    }

    fn record_attempt(&mut self, attempt: Option<UploadAttempt>) -> Result<(), TransportError> {
        if let Some(attempt) = attempt {
            if self
                .known_attempt
                .as_ref()
                .is_some_and(|known| known != &attempt && !attempt.is_newer_than(known))
            {
                self.failure = Some(Failure::Rejected);
                return Err(TransportError::Rejected);
            }
            self.known_attempt = Some(attempt.clone());
            self.latest_attempt = Some(attempt);
        }
        Ok(())
    }

    /// Send the saved finalization once. The caller handles conflicts.
    pub(super) fn replay_saved_finalization(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> Result<(), TransportError> {
        let binding = Context::new(reservation, plan);
        let response = self.request(&manifest.identity, Route::Finalize, &binding)?;
        self.check_finalization_response(response, &manifest.identity.capture_id, &binding)
    }

    fn check_finalization_response(
        &mut self,
        response: ApiResponse,
        capture: &str,
        binding: &Context<'_>,
    ) -> Result<(), TransportError> {
        #[derive(Deserialize)]
        struct Finalization {
            status_url: String,
        }

        if response.status == 202
            && let Ok(finalization) = serde_json::from_slice::<Finalization>(&response.body)
            && finalization.status_url
                == status_target(capture, binding.plan_id, binding.manifest_sha256)
        {
            self.record_attempt(response.attempt)?;
            self.completion_submitted = true;
            return Ok(());
        }
        self.failure = Some(Failure::Rejected);
        Err(TransportError::Rejected)
    }

    /// Register the frozen manifest and keep its binding across lease renewal.
    fn register_manifest<E: From<TransportError>>(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<UploadPlan, E> {
        let response = self.request_with_renewal(
            &manifest.identity,
            Route::Manifest,
            &serde_json::json!({
                "reservation_id": reservation, "manifest": manifest,
            }),
            &serde_json::json!({
                "reservation_id": reservation, "manifest_sha256": null, "plan_id": null,
            }),
            check_spool,
        )?;
        Ok(self.decode(response)?)
    }

    /// Request a bound part grant, then send the exact saved body once.
    fn send_part<E: From<TransportError>>(
        &mut self,
        reservation: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        (key, chunk): (&ChunkKey, &Chunk),
        body: &mut dyn Read,
        check_spool: &dyn Fn() -> Result<(), E>,
    ) -> Result<(), E> {
        let binding = Context::new(reservation, plan);
        let response = self.request_with_renewal(
            &manifest.identity,
            Route::Parts,
            &serde_json::json!({
                "reservation_id": reservation, "manifest_sha256": plan.manifest_sha256,
                "plan_id": plan.plan_id, "key": key,
            }),
            &binding,
            check_spool,
        )?;
        let part: Part = self.decode(response)?;
        let (url, headers) = signed_request(part, chunk)?;
        self.check_source_authority()?;
        let mut bytes = Vec::with_capacity(chunk.compressed_bytes as usize);
        body.take(chunk.compressed_bytes + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| TransportError::Offline)?;
        if bytes.len() as u64 != chunk.compressed_bytes {
            return Err(TransportError::Rejected.into());
        }
        // This client has no default bearer or cookie storage.
        let request = auth::client(&url)
            .map_err(|_| TransportError::Rejected)?
            .put(url)
            .headers(headers)
            .body(bytes);
        self.check_source_authority()?;
        check_codex_state(self.codex_state, &mut self.codex_failure)?;
        self.check_current_authority()?;
        check_spool()?;
        let _transfer = self.engine.session_sync_app().and_then(|app| {
            session_sync::begin_transfer(
                app,
                &manifest.identity,
                &self.resource_origin,
                self.engine.expected_generation(),
            )
        });
        let response = request.send().map_err(|_| TransportError::Offline)?;
        self.check_current_authority()?;
        if response.status().is_success() {
            Ok(())
        } else {
            Err(TransportError::Offline.into())
        }
    }
}

/// Only the closed capacity refusal proves that reserve created no reservation.
fn capacity_refused(body: &[u8]) -> bool {
    api_error_is(body, "capture_limit", true)
}

/// Check only a closed API error, not message text from a server or proxy.
fn api_error_is(body: &[u8], code: &str, retryable: bool) -> bool {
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
        .is_ok_and(|value| value.code == code && value.retryable == retryable)
}

/// Accept only the API's closed reserve error, never raw storage/provider text.
fn source_suppressed(body: &[u8]) -> bool {
    api_error_is(body, "source_suppressed", false)
}

#[derive(Serialize)]
struct Context<'a> {
    reservation_id: &'a str,
    manifest_sha256: &'a str,
    plan_id: &'a str,
}

impl<'a> Context<'a> {
    fn new(reservation_id: &'a str, plan: &'a UploadPlan) -> Self {
        Self {
            reservation_id,
            manifest_sha256: &plan.manifest_sha256,
            plan_id: &plan.plan_id,
        }
    }
}

#[derive(Deserialize)]
struct Part {
    url: String,
    headers: BTreeMap<String, String>,
    part_number: u32,
}

/// Validate short-lived signed instructions before reading a saved chunk body.
/// A local service can omit the optional S3 checksum header. Manifest digests and
/// final integrity acceptance remain required.
fn signed_request(
    part: Part,
    chunk: &Chunk,
) -> Result<(url::Url, reqwest::header::HeaderMap), TransportError> {
    if part.part_number != 1
        || part.url.len() > 16_384
        || chunk.compressed_bytes == 0
        || chunk.compressed_bytes > 9 * 1024 * 1024
        || chunk.compressed_sha256.len() != 64
    {
        return Err(TransportError::Rejected);
    }
    let url = url::Url::parse(&part.url).map_err(|_| TransportError::Rejected)?;
    let parts = url
        .query_pairs()
        .filter(|(key, _)| key == "partNumber")
        .collect::<Vec<_>>();
    let uploads = url
        .query_pairs()
        .filter(|(key, _)| key == "uploadId")
        .collect::<Vec<_>>();
    if !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
        || parts.len() != 1
        || parts[0].1 != "1"
        || uploads.len() != 1
        || uploads[0].1.is_empty()
        || uploads[0].1.len() > 1024
    {
        return Err(TransportError::Rejected);
    }
    let mut headers = reqwest::header::HeaderMap::new();
    if part.headers.len() > 16 {
        return Err(TransportError::Rejected);
    }
    for (name, value) in part.headers {
        if name.len() > 128
            || value.len() > 4096
            || !matches!(
                name.to_ascii_lowercase().as_str(),
                "content-type"
                    | "content-length"
                    | "x-amz-checksum-sha256"
                    | "x-amz-content-sha256"
            )
        {
            return Err(TransportError::Rejected);
        }
        let name = reqwest::header::HeaderName::from_bytes(name.as_bytes())
            .map_err(|_| TransportError::Rejected)?;
        let value =
            reqwest::header::HeaderValue::from_str(&value).map_err(|_| TransportError::Rejected)?;
        if headers.insert(name, value).is_some() {
            return Err(TransportError::Rejected);
        }
    }
    use base64::Engine as _;
    let digest = (0..64)
        .step_by(2)
        .map(|index| {
            u8::from_str_radix(
                chunk
                    .compressed_sha256
                    .get(index..index + 2)
                    .ok_or(TransportError::Rejected)?,
                16,
            )
            .map_err(|_| TransportError::Rejected)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let checksum = base64::engine::general_purpose::STANDARD.encode(digest);
    if headers
        .get("content-length")
        .and_then(|value| value.to_str().ok())
        != Some(chunk.compressed_bytes.to_string().as_str())
        || headers
            .get("x-amz-checksum-sha256")
            .is_some_and(|value| value.to_str().ok() != Some(checksum.as_str()))
    {
        return Err(TransportError::Rejected);
    }
    Ok((url, headers))
}

fn check_codex_state(
    check: Option<&dyn Fn() -> Result<(), CaptureError>>,
    failure: &mut Option<CaptureError>,
) -> Result<(), TransportError> {
    if let Some(check) = check
        && let Err(error) = check()
    {
        *failure = Some(error);
        return Err(TransportError::Rejected);
    }
    Ok(())
}

impl<A: RequestAuthority> Transport for HttpTransport<'_, A> {
    fn check_source_authority(&self) -> Result<(), TransportError> {
        self.check_current_authority()?;
        if let Some(check) = self.source_authority {
            let allowed = check();
            self.check_current_authority()?;
            if !allowed {
                return Err(TransportError::Rejected);
            }
        }
        Ok(())
    }

    fn expected_file_generation(&self) -> Option<&str> {
        self.expected_file_generation
    }

    fn reservation_request(
        &self,
        identity: &CaptureIdentity,
        maximum_expanded_bytes: u64,
    ) -> Result<Option<ReservationRequest>, TransportError> {
        let source = self.source.as_ref().ok_or(TransportError::Rejected)?;
        Ok(Some(ReservationRequest {
            identity: identity.clone(),
            maximum_expanded_bytes,
            agent: source.agent.into(),
            source_format: source.source_format.into(),
            native_session_id: source.native_session_id.clone(),
            membership_generation: self.membership_generation.clone(),
        }))
    }

    fn reserve_saved(&mut self, request: &ReservationRequest) -> Result<String, TransportError> {
        #[derive(Deserialize)]
        struct Reservation {
            reservation_id: String,
        }
        if request.membership_generation != self.membership_generation {
            self.failure = Some(Failure::Unauthorized);
            return Err(TransportError::Unauthorized);
        }
        if let Some(ready) = self.reservation_ready.take() {
            ready()?;
        }
        let response = self.request(&request.identity, Route::Reserve, request)?;
        let reservation: Reservation = self.decode(response)?;
        Ok(reservation.reservation_id)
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

    fn take_upload_attempt(&mut self) -> Option<UploadAttempt> {
        self.latest_attempt.take()
    }

    fn set_recovery_context(&mut self, attempt: Option<&UploadAttempt>, finalization_intent: bool) {
        self.known_attempt = attempt.cloned();
        self.latest_attempt = None;
        self.finalization_intent = finalization_intent;
        self.status_renewal_conflict = false;
        self.status_finalization_conflict = false;
    }

    fn renew_transfer(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: Option<&UploadPlan>,
    ) -> Result<(), TransportError> {
        self.request_no_content(
            &manifest.identity,
            Route::Renew,
            &serde_json::json!({
                "reservation_id": reservation_id,
                "manifest_sha256": plan.map(|value| &value.manifest_sha256),
                "plan_id": plan.map(|value| &value.plan_id),
            }),
            &|| Ok(()),
        )
    }

    fn negotiate(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
    ) -> Result<UploadPlan, TransportError> {
        self.register_manifest(reservation_id, manifest, &|| Ok(()))
    }

    fn negotiate_with_spool_check(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<UploadPlan, CaptureError> {
        self.register_manifest(reservation_id, manifest, check_spool)
    }

    fn status(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> Result<ServerStatus, TransportError> {
        self.read_status(reservation_id, manifest, plan, &|| Ok(()), |_| Ok(()))
    }

    fn status_with_checkpoint(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        save_attempt: &mut dyn FnMut(UploadAttempt) -> Result<(), CaptureError>,
    ) -> Result<ServerStatus, CaptureError> {
        self.status_with_spool_check(reservation_id, manifest, plan, &|| Ok(()), save_attempt)
    }

    fn status_with_spool_check(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
        save_attempt: &mut dyn FnMut(UploadAttempt) -> Result<(), CaptureError>,
    ) -> Result<ServerStatus, CaptureError> {
        self.read_status(reservation_id, manifest, plan, check_spool, save_attempt)
    }

    fn upload_part(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        key: &ChunkKey,
        chunk: &Chunk,
        body: &mut dyn Read,
    ) -> Result<(), TransportError> {
        self.send_part(reservation_id, manifest, plan, (key, chunk), body, &|| {
            Ok(())
        })
    }

    fn upload_part_with_spool_check(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
        part: (&ChunkKey, &Chunk),
        body: &mut dyn Read,
        check_spool: &dyn Fn() -> Result<(), CaptureError>,
    ) -> Result<(), CaptureError> {
        self.send_part(reservation_id, manifest, plan, part, body, check_spool)
    }

    fn complete(
        &mut self,
        reservation_id: &str,
        manifest: &CaptureManifest,
        plan: &UploadPlan,
    ) -> Result<(), TransportError> {
        self.replay_saved_finalization(reservation_id, manifest, plan)
    }
}
