//! Check one approved batch against Cloud before reading full source bytes.

use super::{ApiRequest, ApiResponse, RequestAuthority, TransportError};
use crate::cloud::{Controller, auth::Session, engine::SharedEngine};
use antiburn_cloud_sync::policy::{PolicyOwner, Workspace};
use reqwest::header::{DATE, HeaderMap, RETRY_AFTER};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    sync::{Mutex, atomic::Ordering},
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

/// Source identity and local evidence for one approved destination.
#[derive(Clone, Serialize)]
pub struct Item {
    pub source_id: String,
    pub agent: String,
    pub source_format: String,
    pub native_session_id: String,
    pub activity_sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_fingerprint: Option<String>,
}

/// Only `Accepted` proves that Cloud has the requested activity.
#[derive(Clone, Copy, Debug, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Accepted,
    Changed,
    Missing,
    Ambiguous,
    Unknown,
}

/// A validated reply in request order. Only accepted items carry a receipt.
#[derive(Debug, Eq, PartialEq)]
pub struct Match {
    pub source_id: String,
    pub status: Status,
    pub capture_id: Option<String>,
    pub source_fingerprint: Option<String>,
}

/// The worker schedules the next attempt and must honor any server delay.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Failure {
    Retry { retry_after: Option<Duration> },
    InvalidBatch,
    Unauthorized,
    Rejected,
}

impl From<TransportError> for Failure {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Offline | TransportError::Backpressure => {
                Self::Retry { retry_after: None }
            }
            TransportError::Unauthorized => Self::Unauthorized,
            TransportError::Rejected | TransportError::Conflict => Self::Rejected,
        }
    }
}

#[derive(Serialize)]
struct Batch<'a> {
    version: u8,
    account_id: &'a str,
    destination_id: &'a str,
    membership_generation: Option<&'a str>,
    items: &'a [Item],
}

#[derive(Deserialize)]
struct Reply {
    version: u8,
    account_id: String,
    destination_id: String,
    // Personal must include an explicit null.
    #[serde(deserialize_with = "Option::deserialize")]
    membership_generation: Option<String>,
    items: Vec<ReplyItem>,
}

#[derive(Deserialize)]
struct ReplyItem {
    source_id: String,
    status: Status,
    capture_id: Option<String>,
    source_fingerprint: Option<String>,
    activity_sha256: Option<String>,
}

fn digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

fn wire_id(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}

fn bounded(value: &str, limit: usize) -> bool {
    (1..=limit).contains(&value.len()) && !value.chars().any(char::is_control)
}

impl Batch<'_> {
    fn encode(&self) -> Result<Vec<u8>, Failure> {
        let mut ids = BTreeSet::new();
        if !(1..=500).contains(&self.items.len())
            || !wire_id(self.account_id)
            || !wire_id(self.destination_id)
            || self
                .membership_generation
                .is_some_and(|id| !bounded(id, 256))
            || self.items.iter().any(|item| {
                !bounded(&item.source_id, 512)
                    || !ids.insert(&item.source_id)
                    || !wire_id(&item.agent)
                    || !wire_id(&item.source_format)
                    || !bounded(&item.native_session_id, 128)
                    || !digest(&item.activity_sha256)
                    || item
                        .source_fingerprint
                        .as_deref()
                        .is_some_and(|s| !digest(s))
            })
        {
            return Err(Failure::Rejected);
        }
        serde_json::to_vec(self).map_err(|_| Failure::Rejected)
    }

    /// Reject the entire reply if any row has the wrong scope, order, or proof.
    fn decode(&self, body: &[u8]) -> Result<Vec<Match>, Failure> {
        let reply: Reply = serde_json::from_slice(body).map_err(|_| Failure::Rejected)?;
        if reply.version != self.version
            || reply.account_id != self.account_id
            || reply.destination_id != self.destination_id
            || reply.membership_generation.as_deref() != self.membership_generation
            || reply.items.len() != self.items.len()
        {
            return Err(Failure::Rejected);
        }
        reply
            .items
            .into_iter()
            .zip(self.items)
            .map(|(row, item)| row.validate(item))
            .collect()
    }
}

impl ReplyItem {
    fn validate(self, item: &Item) -> Result<Match, Failure> {
        let accepted = self.status == Status::Accepted;
        if self.source_id != item.source_id
            || self.capture_id.as_deref().is_some_and(|id| !wire_id(id))
            || self
                .source_fingerprint
                .as_deref()
                .is_some_and(|s| !digest(s))
            || self.activity_sha256.as_deref().is_some_and(|s| !digest(s))
            || (accepted
                && (self.capture_id.is_none()
                    || self.source_fingerprint.is_none()
                    || self.activity_sha256.as_ref() != Some(&item.activity_sha256)
                    || (item.source_fingerprint.is_some()
                        && self.source_fingerprint != item.source_fingerprint)))
        {
            return Err(Failure::Rejected);
        }
        Ok(Match {
            source_id: self.source_id,
            status: self.status,
            capture_id: self.capture_id.filter(|_| accepted),
            source_fingerprint: self.source_fingerprint.filter(|_| accepted),
        })
    }
}

/// A hint for the one active account. The engine still authorizes every POST.
struct CachedSupport {
    generation: u64,
    owner: PolicyOwner,
    grant_id: String,
    expires_at: i64,
    checked: Instant,
    supported: bool,
}

static SUPPORT: Mutex<Option<CachedSupport>> = Mutex::new(None);

impl CachedSupport {
    fn get(&self, generation: u64, owner: &PolicyOwner, session: &Session) -> Option<bool> {
        (self.generation == generation
            && &self.owner == owner
            && owner.account_id == session.user.id
            && owner.resource == session.resource
            && owner.issuer == session.iss
            && session.matches_grant_identity(&self.grant_id, self.expires_at)
            && self.checked.elapsed() < Duration::from_secs(300))
        .then_some(self.supported)
    }

    fn save(generation: u64, owner: &PolicyOwner, grant: &Session, supported: bool) {
        if let Ok(mut cache) = SUPPORT.lock() {
            *cache = Some(Self {
                generation,
                owner: owner.clone(),
                grant_id: grant.grant_id.clone(),
                expires_at: grant.expires_at,
                checked: Instant::now(),
                supported,
            });
        }
    }
}

/// Run on a blocking worker without a store lock or SQLite write transaction.
/// `current` can read policy in a short transaction outside the engine mutex.
/// `None` selects normal capture when the service cannot use this batch.
pub fn lookup(
    app: &AppHandle,
    generation: u64,
    workspace: &Workspace,
    items: &[Item],
    current: &dyn Fn() -> bool,
) -> Result<Option<Vec<Match>>, Failure> {
    let controller = app.state::<Controller>();
    let account_current = || controller.account_generation.load(Ordering::Acquire) == generation;
    let live = || account_current() && current();
    let mut engine = SharedEngine::new(&controller.engine, generation)
        .with_session_sync_app(app)
        .with_background_auth_notifications();
    let owner = &workspace.owner;
    let batch = Batch {
        version: 1,
        account_id: &owner.account_id,
        destination_id: &workspace.id,
        membership_generation: workspace.membership_generation.as_deref(),
        items,
    };
    let body = batch.encode()?;
    if !live() {
        return Err(Failure::Unauthorized);
    }
    let cached = engine
        .with_engine(|engine| {
            if engine.generation != generation {
                return None;
            }
            let session = engine.session()?;
            let supported = SUPPORT
                .lock()
                .ok()?
                .as_ref()?
                .get(generation, owner, session)?;
            Some((supported, session.clone()))
        })
        .map_err(|_| Failure::Unauthorized)?;
    let mut send = |operation: ApiRequest<'_>| {
        engine.send_capture_request(
            batch.account_id,
            (batch.destination_id, batch.membership_generation),
            &owner.resource,
            (&account_current, &live),
            operation,
        )
    };
    let (supported, grant) = if let Some(cached) = cached {
        cached
    } else {
        let (response, grant) = send(ApiRequest::LookupCapabilities(&owner.issuer))?;
        let supported = match response.lookup_response()? {
            Some(capabilities) => capabilities.supports_lookup()?,
            None => false,
        };
        CachedSupport::save(generation, owner, &grant, supported);
        (supported, grant)
    };
    if !live() {
        return Err(Failure::Unauthorized);
    }
    if !supported {
        return Ok(None);
    }
    let (response, _) = send(ApiRequest::Lookup(&grant, body))?;
    let result = match response.lookup_response()? {
        Some(response) => Some(batch.decode(&response.body)?),
        None => {
            CachedSupport::save(generation, owner, &grant, false);
            None
        }
    };
    if !live() {
        return Err(Failure::Unauthorized);
    }
    Ok(result)
}

impl ApiResponse {
    fn lookup_response(self) -> Result<Option<Self>, Failure> {
        match self.status {
            200 => Ok(Some(self)),
            400 => Err(Failure::InvalidBatch),
            404 | 405 | 501 => Ok(None),
            401 | 403 => Err(Failure::Unauthorized),
            408 | 429 | 500..=599 => Err(Failure::Retry {
                retry_after: self.retry_after,
            }),
            _ => Err(Failure::Rejected),
        }
    }

    fn supports_lookup(&self) -> Result<bool, Failure> {
        #[derive(Deserialize)]
        struct Support {
            lookup_version: Option<u64>,
            enabled: Option<bool>,
        }
        let support: Support = serde_json::from_slice(&self.body).map_err(|_| Failure::Rejected)?;
        Ok(support.enabled != Some(false) && support.lookup_version == Some(1))
    }
}

/// Use the server clock for HTTP dates. Reject duplicate or overflowing delays.
pub(super) fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    fn timestamp(value: &str) -> Option<i64> {
        use time::{OffsetDateTime, format_description::well_known::Rfc2822};
        let date = OffsetDateTime::parse(value, &Rfc2822).ok()?;
        (date.format(&Rfc2822).ok()?.strip_suffix(" +0000")? == value.strip_suffix(" GMT")?)
            .then(|| date.unix_timestamp())
    }
    let mut values = headers.get_all(RETRY_AFTER).iter();
    let value = values.next()?.to_str().ok()?.trim();
    if values.next().is_some() {
        return None;
    }
    let now = crate::cloud::now();
    let seconds = if value.bytes().all(|b| b.is_ascii_digit()) {
        value.parse::<i64>().ok()?
    } else {
        let server = headers
            .get(DATE)
            .and_then(|v| timestamp(v.to_str().ok()?))
            .unwrap_or(now);
        timestamp(value)?.checked_sub(server)?
    }
    .max(1);
    now.checked_add(seconds)?
        .checked_add(1)?
        .checked_mul(1000)?;
    Some(Duration::from_secs(seconds as u64))
}

#[cfg(test)]
#[path = "tests/lookup_tests.rs"]
mod tests;
