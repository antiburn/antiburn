//! Read capture capabilities on the account's configured Cloud API origin.

use super::{auth, engine::RequestAuthority};
use crate::store::cloud_capture::SourceKind;
use antiburn_cloud_capture::{Limits, TransportError};
use serde::Deserialize;
use std::{collections::BTreeSet, io::Read, time::Duration};

const MAX_API_BYTES: u64 = 2 * 1024 * 1024;
/// The Desktop ceiling for all expanded capture streams together.
pub(super) const MAX_DESKTOP_CAPTURE_BYTES: u64 = 1_000_000_000;

/// A bounded response that lets the engine handle a current 401.
pub(super) struct ApiResponse {
    pub status: u16,
    body: Vec<u8>,
    retry_after: Option<Duration>,
}

/// Send the capability GET. The engine checks current authority before dispatch.
pub(super) fn api_request(
    config: &auth::Config,
    access: &str,
    before_dispatch: impl FnOnce() -> Result<(), TransportError>,
) -> Result<ApiResponse, TransportError> {
    let url = url::Url::parse(&config.resource)
        .and_then(|origin| origin.join("/v1/captures/capabilities"))
        .map_err(|_| TransportError::Rejected)?;
    let client = auth::client(&url).map_err(|_| TransportError::Offline)?;
    let request = client
        .get(url)
        .bearer_auth(access)
        .build()
        .map_err(|_| TransportError::Offline)?;
    before_dispatch()?;
    let response = client
        .execute(request)
        .map_err(|_| TransportError::Offline)?;
    let status = response.status().as_u16();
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

/// Keep the safe failure reason and any service-directed delay.
#[derive(Debug)]
pub(super) struct CapabilityFailure {
    pub failure: Failure,
    pub retry_after: Option<Duration>,
}

impl ApiResponse {
    fn decode_capabilities(self) -> Result<Capabilities, CapabilityFailure> {
        let failure = match self.status {
            200 => {
                return serde_json::from_slice(&self.body).map_err(|_| CapabilityFailure {
                    failure: Failure::Rejected,
                    retry_after: self.retry_after,
                });
            }
            401 => Failure::Unauthorized,
            403 => Failure::RouteDenied,
            404 | 405 | 501 => Failure::Unavailable,
            409 => Failure::Conflict,
            429 => Failure::Backpressure,
            500..=599 => Failure::Offline,
            _ => Failure::Rejected,
        };
        Err(CapabilityFailure {
            failure,
            retry_after: self.retry_after,
        })
    }
}

/// Read capabilities under the current account, destination, and consent checks.
pub(super) fn capabilities(
    engine: &mut impl RequestAuthority,
    account: &str,
    destination: (&str, Option<&str>),
    account_current: &dyn Fn() -> bool,
    current: &dyn Fn() -> bool,
) -> Result<UploadCapabilities, CapabilityFailure> {
    let origin = engine
        .with_engine(|engine| engine.resource_origin().map(str::to_owned))
        .ok()
        .flatten()
        .ok_or(CapabilityFailure {
            failure: Failure::Unavailable,
            retry_after: None,
        })?;
    let response = engine
        .capture_request(account, destination, &origin, (account_current, current))
        .map_err(|error| CapabilityFailure {
            failure: error.into(),
            retry_after: None,
        })?;
    response
        .decode_capabilities()?
        .validate()
        .map_err(|failure| CapabilityFailure {
            failure,
            retry_after: None,
        })
}

#[cfg(test)]
mod tests {
    use super::retry_delay;

    #[test]
    fn cloud_capability_retry_after_accepts_dates_and_bounds_delays() {
        let future = (time::OffsetDateTime::now_utc() + time::Duration::seconds(120))
            .format(&time::format_description::well_known::Rfc2822)
            .unwrap();
        for (value, range) in [
            ("0", Some(1..=1)),
            ("999999", Some(300..=300)),
            (&future, Some(110..=120)),
            ("Sun, 06 Nov 1994 08:49:37 GMT", Some(1..=1)),
            ("not a delay", None),
            ("-20", None),
        ] {
            let delay = retry_delay(value);
            match range {
                Some(range) => assert!(range.contains(&delay.unwrap().as_secs())),
                None => assert!(delay.is_none()),
            }
        }
    }
}
