//! Validate service instructions before sending one checked spool part.

use super::debug_loopback_http;
use antiburn_cloud_capture::{Chunk, TransportError};
use base64::Engine as _;
use reqwest::{
    Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::Deserialize;
use std::collections::BTreeMap;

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
