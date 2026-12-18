//! Read capture capabilities and matches on the account's Cloud API origin.

pub(super) mod lookup;

use super::{auth, engine::RequestAuthority};
use crate::store::cloud_capture::SourceKind;
use antiburn_cloud_capture::TransportError;
use serde::Deserialize;
use std::{collections::BTreeSet, io::Read};

const MAX_API_BYTES: u64 = 2 * 1024 * 1024;

/// Pin both lookup calls to the grant that owns the folder policy.
pub(super) enum ApiRequest<'a> {
    Capabilities(Option<u64>),
    LookupCapabilities(&'a str),
    Lookup(&'a auth::Session, Vec<u8>),
}

/// A bounded response that lets the engine handle a current 401.
pub(super) struct ApiResponse {
    pub status: u16,
    body: Vec<u8>,
    retry_after: Option<std::time::Duration>,
}

/// Check current authority after building the request and before dispatch.
pub(super) fn api_request(
    config: &auth::Config,
    access: &str,
    operation: ApiRequest<'_>,
    before_dispatch: impl FnOnce() -> Result<(), TransportError>,
) -> Result<ApiResponse, TransportError> {
    let path = match operation {
        ApiRequest::Lookup(..) => "/v1/captures/lookup",
        _ => "/v1/captures/capabilities",
    };
    let url = url::Url::parse(&config.resource)
        .and_then(|origin| origin.join(path))
        .map_err(|_| TransportError::Rejected)?;
    let client = auth::client(&url).map_err(|_| TransportError::Offline)?;
    let request = match operation {
        ApiRequest::Lookup(_, body) => client
            .post(url)
            .header("Content-Type", "application/json")
            .body(body),
        _ => client.get(url),
    }
    .bearer_auth(access)
    .build()
    .map_err(|_| TransportError::Offline)?;
    before_dispatch()?;
    let response = client
        .execute(request)
        .map_err(|_| TransportError::Offline)?;
    let status = response.status().as_u16();
    let retry_after = lookup::retry_after(response.headers());
    let mut body = Vec::new();
    if status == 200 {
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
    })
}

/// Closed failure reasons for the capability check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Failure {
    Backpressure,
    Offline,
    Unauthorized,
    RouteDenied,
    Conflict,
    Unavailable,
    Rejected,
}

impl From<TransportError> for Failure {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Backpressure => Self::Backpressure,
            TransportError::Offline => Self::Offline,
            TransportError::Unauthorized => Self::Unauthorized,
            TransportError::Conflict => Self::Conflict,
            TransportError::Rejected => Self::Rejected,
        }
    }
}

/// The service response before Desktop checks the limits and format names.
#[derive(Deserialize)]
pub(super) struct Capabilities {
    enabled: bool,
    max_expanded_bytes: u64,
    chunk_expanded_bytes: u64,
    source_formats: Vec<String>,
}

impl Capabilities {
    /// Require a supported protocol and at least one format Desktop can send.
    pub(super) fn validate(self) -> Result<(), Failure> {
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
        Ok(())
    }
}

impl ApiResponse {
    fn check_capabilities(self) -> Result<(), Failure> {
        let failure = match self.status {
            200 => {
                return serde_json::from_slice::<Capabilities>(&self.body)
                    .map_err(|_| Failure::Rejected)?
                    .validate();
            }
            401 => Failure::Unauthorized,
            403 => Failure::RouteDenied,
            404 | 405 | 501 => Failure::Unavailable,
            409 => Failure::Conflict,
            429 => Failure::Backpressure,
            500..=599 => Failure::Offline,
            _ => Failure::Rejected,
        };
        Err(failure)
    }
}

/// Read capabilities under the current account, destination, and consent checks.
/// If a workspace check supplies an access revision, use the same bearer.
pub(super) fn capabilities(
    engine: &mut impl RequestAuthority,
    account: &str,
    destination: (&str, Option<&str>),
    account_current: &dyn Fn() -> bool,
    current: &dyn Fn() -> bool,
    expected_revision: Option<u64>,
) -> Result<(), Failure> {
    let origin = engine
        .with_engine(|engine| engine.resource_origin().map(str::to_owned))
        .ok()
        .flatten()
        .ok_or(Failure::Unavailable)?;
    engine
        .capture_request(
            account,
            destination,
            &origin,
            (account_current, current),
            expected_revision,
        )?
        .check_capabilities()
}
