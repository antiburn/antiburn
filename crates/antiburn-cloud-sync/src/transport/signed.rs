//! Validate service instructions before sending one checked spool part.

use super::debug_loopback_http;
use antiburn_cloud_capture::{Chunk, TransportError};
use base64::Engine as _;
use reqwest::{
    Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::Deserialize;
use std::{
    collections::BTreeMap,
    time::{Duration, SystemTime},
};

pub(super) const MAX_PART_BYTES: u64 = 9 * 1024 * 1024;

#[derive(Deserialize)]
pub(super) struct Part {
    url: String,
    headers: BTreeMap<String, String>,
    part_number: u32,
}

pub(super) fn request(
    part: Part,
    chunk: &Chunk,
    allow_loopback: bool,
) -> Result<(Url, HeaderMap), TransportError> {
    if part.part_number != 1
        || part.url.len() > 16_384
        || chunk.compressed_bytes == 0
        || chunk.compressed_bytes > MAX_PART_BYTES
        || chunk.compressed_sha256.len() != 64
    {
        return Err(TransportError::Rejected);
    }
    let url = Url::parse(&part.url).map_err(|_| TransportError::Rejected)?;
    let parts = url
        .query_pairs()
        .filter(|(key, _)| key == "partNumber")
        .collect::<Vec<_>>();
    let uploads = url
        .query_pairs()
        .filter(|(key, _)| key == "uploadId")
        .collect::<Vec<_>>();
    if (url.scheme() != "https" && !(allow_loopback && debug_loopback_http(&url)))
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
        || url.host_str().is_none()
        || parts.len() != 1
        || parts[0].1 != "1"
        || uploads.len() != 1
        || uploads[0].1.is_empty()
        || uploads[0].1.len() > 1024
        || part.headers.len() > 16
    {
        return Err(TransportError::Rejected);
    }
    let mut headers = HeaderMap::new();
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
        let name = HeaderName::from_bytes(name.as_bytes()).map_err(|_| TransportError::Rejected)?;
        let value = HeaderValue::from_str(&value).map_err(|_| TransportError::Rejected)?;
        if headers.insert(name, value).is_some() {
            return Err(TransportError::Rejected);
        }
    }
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

/// Read an explicit SigV4 deadline without interpreting opaque upload tokens.
/// Other signed URLs still use the local size and stall bounds.
pub(super) fn expires_at(url: &Url) -> Result<Option<SystemTime>, TransportError> {
    let mut date = None;
    let mut seconds = None;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "X-Amz-Date" if date.is_none() => date = Some(value),
            "X-Amz-Expires" if seconds.is_none() => seconds = Some(value),
            "X-Amz-Date" | "X-Amz-Expires" => return Err(TransportError::Rejected),
            _ => {}
        }
    }
    let (date, seconds) = match (date, seconds) {
        (None, None) => return Ok(None),
        (Some(date), Some(seconds)) => (date, seconds),
        _ => return Err(TransportError::Rejected),
    };
    if !date.is_ascii() || date.len() != 16 || !date.ends_with('Z') || &date[8..9] != "T" {
        return Err(TransportError::Rejected);
    }
    let rfc3339 = format!(
        "{}-{}-{}T{}:{}:{}Z",
        &date[..4],
        &date[4..6],
        &date[6..8],
        &date[9..11],
        &date[11..13],
        &date[13..15]
    );
    let issued: SystemTime =
        time::OffsetDateTime::parse(&rfc3339, &time::format_description::well_known::Rfc3339)
            .map_err(|_| TransportError::Rejected)?
            .into();
    let seconds = seconds
        .parse::<u64>()
        .map_err(|_| TransportError::Rejected)?;
    if !(1..=604_800).contains(&seconds) {
        return Err(TransportError::Rejected);
    }
    issued
        .checked_add(Duration::from_secs(seconds))
        .map(Some)
        .ok_or(TransportError::Rejected)
}
