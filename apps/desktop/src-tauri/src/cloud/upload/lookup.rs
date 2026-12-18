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
/// `None` means the service does not support this lookup version.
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
    let mut engine = SharedEngine::new(&controller.engine, generation).with_session_sync_app(app);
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
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn item(id: &str) -> Item {
        Item {
            source_id: id.into(),
            agent: "claude".into(),
            source_format: "ClaudeJsonl".into(),
            native_session_id: "session".into(),
            activity_sha256: "a".repeat(64),
            source_fingerprint: None,
        }
    }

    fn batch(items: &[Item]) -> Batch<'_> {
        Batch {
            version: 1,
            account_id: "account",
            destination_id: "workspace",
            membership_generation: None,
            items,
        }
    }

    fn accepted() -> Value {
        json!({
            "version": 1, "account_id": "account", "destination_id": "workspace",
            "membership_generation": null,
            "items": [{
                "source_id": "first", "status": "accepted", "capture_id": "cap-1",
                "activity_sha256": "a".repeat(64), "source_fingerprint": "b".repeat(64)
            }]
        })
    }

    #[cfg(debug_assertions)]
    #[test]
    fn lookup_posts_only_the_bounded_batch_with_the_engine_bearer() {
        use crate::cloud::{auth::Config, http_tests};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let config = Config::parse(&origin, &origin).unwrap();
        let worker = std::thread::spawn(move || {
            http_tests::serve_one(&listener, Some((200, accepted().to_string())))
        });
        let items = [item("first")];
        let batch = batch(&items);
        let grant = crate::cloud::tests::session();
        let response = super::super::api_request(
            &config,
            "test-token",
            ApiRequest::Lookup(&grant, batch.encode().unwrap()),
            || Ok(()),
        )
        .unwrap();
        let request = worker.join().unwrap();
        assert_eq!(request.line, "POST /v1/captures/lookup HTTP/1.1");
        assert_eq!(request.header("authorization"), Some("Bearer test-token"));
        let body: Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body.get("membership_generation"), Some(&Value::Null));
        assert!(body["items"][0].get("source_fingerprint").is_none());
        let matches = batch.decode(&response.body).unwrap();
        assert_eq!(matches[0].capture_id.as_deref(), Some("cap-1"));
        assert_eq!(matches[0].source_fingerprint, Some("b".repeat(64)));
    }

    #[test]
    fn lookup_rejects_wrong_scope_and_incomplete_or_conflicting_proof() {
        let mut first = item("first");
        first.source_fingerprint = Some("b".repeat(64));
        let items = [first];
        let batch = batch(&items);
        let decode = |reply: Value| batch.decode(&serde_json::to_vec(&reply).unwrap());
        assert!(decode(accepted()).is_ok());
        for (path, value) in [
            ("/version", json!(2)),
            ("/account_id", json!("other")),
            ("/destination_id", json!("other")),
            ("/membership_generation", json!("team")),
            ("/items", json!([])),
            ("/items/0/source_id", json!("second")),
            ("/items/0/status", json!("future")),
            ("/items/0/capture_id", json!("../cap")),
            ("/items/0/activity_sha256", json!("f".repeat(64))),
            ("/items/0/source_fingerprint", json!("c".repeat(64))),
        ] {
            let mut reply = accepted();
            *reply.pointer_mut(path).unwrap() = value;
            assert_eq!(decode(reply), Err(Failure::Rejected), "{path}");
        }
        let mut reply = accepted();
        reply
            .as_object_mut()
            .unwrap()
            .remove("membership_generation");
        assert_eq!(decode(reply), Err(Failure::Rejected));
        for key in ["capture_id", "source_fingerprint", "activity_sha256"] {
            let mut reply = accepted();
            reply["items"][0].as_object_mut().unwrap().remove(key);
            assert_eq!(decode(reply), Err(Failure::Rejected));
        }
    }

    #[test]
    fn lookup_requires_unique_ordered_sources_and_never_credits_changed_items() {
        let mut items = (0..500).map(|n| item(&n.to_string())).collect::<Vec<_>>();
        assert!(batch(&items).encode().is_ok());
        items.push(item("extra"));
        assert_eq!(batch(&items).encode(), Err(Failure::Rejected));
        assert_eq!(
            batch(&[item("first"), item("first")]).encode(),
            Err(Failure::Rejected)
        );
        let items = [item("first"), item("second")];
        let mut reply = accepted();
        let mut changed = reply["items"][0].clone();
        changed["status"] = json!("changed");
        changed["source_id"] = json!("second");
        reply["items"].as_array_mut().unwrap().push(changed);
        let decode = |reply: &Value| batch(&items).decode(&serde_json::to_vec(reply).unwrap());
        let matches = decode(&reply).unwrap();
        assert_eq!(matches[1].status, Status::Changed);
        assert!(matches[1].capture_id.is_none() && matches[1].source_fingerprint.is_none());
        reply["items"].as_array_mut().unwrap().reverse();
        assert_eq!(decode(&reply), Err(Failure::Rejected));
    }

    #[test]
    fn lookup_distinguishes_old_servers_from_denials_and_backpressure() {
        let response = |status| ApiResponse {
            status,
            body: b"{}".to_vec(),
            retry_after: Some(Duration::from_secs(120)),
        };
        let mut capabilities = response(200);
        assert_eq!(capabilities.supports_lookup(), Ok(false));
        capabilities.body = br#"{"lookup_version":1}"#.to_vec();
        assert_eq!(capabilities.supports_lookup(), Ok(true));
        assert!(matches!(response(404).lookup_response(), Ok(None)));
        assert!(matches!(
            response(403).lookup_response(),
            Err(Failure::Unauthorized)
        ));
        assert_eq!(
            response(429).lookup_response().err(),
            Some(Failure::Retry {
                retry_after: Some(Duration::from_secs(120))
            })
        );
    }

    #[test]
    fn lookup_cache_expires_and_never_crosses_grants_or_services() {
        let mut session = crate::cloud::tests::session();
        let owner = PolicyOwner {
            account_id: session.user.id.clone(),
            issuer: session.iss.clone(),
            resource: session.resource.clone(),
        };
        let mut cached = CachedSupport {
            generation: 3,
            owner: owner.clone(),
            grant_id: session.grant_id.clone(),
            expires_at: session.expires_at,
            checked: Instant::now(),
            supported: false,
        };
        assert_eq!(cached.get(3, &owner, &session), Some(false));
        cached.supported = true;
        assert_eq!(cached.get(3, &owner, &session), Some(true));
        assert_eq!(cached.get(4, &owner, &session), None);
        session.expires_at += 1;
        assert_eq!(cached.get(3, &owner, &session), None);
        session.expires_at -= 1;
        session.grant_id.push('2');
        assert_eq!(cached.get(3, &owner, &session), None);
        session.grant_id.pop();
        session.iss.push('2');
        assert_eq!(cached.get(3, &owner, &session), None);
        session.iss.pop();
        cached.checked -= Duration::from_secs(300);
        assert_eq!(cached.get(3, &owner, &session), None);
    }

    #[test]
    fn lookup_honors_server_time_and_ignores_duplicate_retry_hints() {
        let mut headers = HeaderMap::new();
        headers.insert(DATE, "Wed, 21 Oct 2015 07:28:00 GMT".parse().unwrap());
        headers.insert(
            RETRY_AFTER,
            "Wed, 21 Oct 2015 08:28:00 GMT".parse().unwrap(),
        );
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(3600)));
        headers.append(RETRY_AFTER, "30".parse().unwrap());
        assert_eq!(retry_after(&headers), None);
        headers.insert(RETRY_AFTER, "30".parse().unwrap());
        assert_eq!(retry_after(&headers), Some(Duration::from_secs(30)));
    }
}
