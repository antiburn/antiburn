use super::*;
use serde_json::{Value, json};

fn item(id: &str) -> Item {
    Item {
        source_id: id.into(),
        agent: "claude-code".into(),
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
    capabilities.body = br#"{"lookup_version":null}"#.to_vec();
    assert_eq!(capabilities.supports_lookup(), Ok(false));
    capabilities.body = br#"{"lookup_version":1}"#.to_vec();
    assert_eq!(capabilities.supports_lookup(), Ok(true));
    assert!(matches!(response(404).lookup_response(), Ok(None)));
    assert_eq!(
        response(400).lookup_response().err(),
        Some(Failure::InvalidBatch)
    );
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
