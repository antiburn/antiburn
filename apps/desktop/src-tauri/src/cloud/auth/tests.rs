use super::{
    AccountSession, Config, Credential, EligibleWorkspace, Failure, HttpTransport, Session,
    TokenRequest, Tokens, Transport, Vault, Workspace, WorkspaceKind, WorkspaceResponse,
    canonical_origin, short_hostname,
};
use crate::cloud::{engine::Engine, state::StateStore};
use std::{
    ffi::OsStr,
    sync::{Arc, Mutex},
};
use url::Url;

#[derive(Default)]
struct MemoryVault(Mutex<Option<Credential>>);

impl Vault for MemoryVault {
    fn read(&self) -> Result<Option<Credential>, Failure> {
        Ok(self.0.lock().unwrap().clone())
    }
    fn write(&self, value: Option<&Credential>) -> Result<(), Failure> {
        *self.0.lock().unwrap() = value.cloned();
        Ok(())
    }
}

#[test]
fn cloud_device_label_uses_only_a_safe_short_hostname() {
    assert_eq!(
        short_hostname(OsStr::new("Studio-Mac.local.internal")),
        Some("Studio-Mac")
    );
    for unsuitable in [
        "",
        ".missing",
        "localhost.localdomain",
        "127.0.0.1",
        "fe80::a",
        "home office",
        "München",
        "<desktop>",
        "-desktop",
        "desktop-",
        "desk\ntop",
        "desk\u{202e}top",
        &"a".repeat(64),
    ] {
        assert_eq!(short_hostname(OsStr::new(unsuitable)), None);
    }
}

#[test]
fn cloud_auth_build_origins_default_only_when_both_are_absent() {
    let config = Config::from_origins(None, None).unwrap();
    let origin = if cfg!(debug_assertions) {
        "http://localhost:3000"
    } else {
        "https://api.antiburn.com"
    };
    assert_eq!(config.issuer, origin);
    assert_eq!(config.resource, origin);
    assert!(config.dashboard.is_none());
    for (url, path) in [
        (config.authorization, "/devices/authorize/account"),
        (config.token, "/v1/devices/token"),
        (config.session, "/v1/devices/grants/current"),
        (config.revocation, "/v1/devices/grants/current/revoke"),
        (config.workspaces, "/v1/captures/destinations"),
    ] {
        assert_eq!(url.as_str(), format!("{origin}{path}"));
    }

    for (issuer, resource) in [
        (Some("https://issuer.example"), None),
        (None, Some("https://resource.example")),
        (Some(""), Some("")),
        (Some("invalid"), Some("https://resource.example")),
        (
            Some("https://issuer.example"),
            Some("http://remote.example"),
        ),
    ] {
        assert!(Config::from_origins(issuer, resource).is_none());
    }
    let explicit = Config::from_origins(
        Some("https://issuer.example"),
        Some("https://resource.example"),
    )
    .unwrap();
    assert_eq!(explicit.issuer, "https://issuer.example");
    assert_eq!(explicit.resource, "https://resource.example");
    assert_eq!(
        explicit.token.as_str(),
        "https://resource.example/v1/devices/token"
    );
}

#[test]
fn cloud_auth_dashboard_uses_only_a_canonical_browser_origin() {
    assert_eq!(
        canonical_origin("https://dashboard.example")
            .unwrap()
            .as_str(),
        "https://dashboard.example/"
    );
    assert_eq!(
        canonical_origin("http://127.0.0.1:4174").is_some(),
        cfg!(debug_assertions)
    );
    for value in [
        "http://dashboard.example",
        "https://user:proof@dashboard.example",
        "https://dashboard.example/join",
        "https://dashboard.example?code=proof",
        "https://dashboard.example#invite",
    ] {
        assert!(canonical_origin(value).is_none(), "{value}");
    }
}

#[test]
fn cloud_account_wire_accepts_added_fields_but_requires_current_authority() {
    let origin = "https://api.example";
    let config = Config::parse(origin, origin).unwrap();
    let mut token = serde_json::json!({
        "access_token": "synthetic-access", "refresh_token": "synthetic-refresh",
        "expires_in": 60, "token_type": "Bearer",
        "grant_id": "synthetic-grant", "user_id": "synthetic-user",
        "grant_expires_at": "1970-01-01T02:46:40Z",
        "scope": "capture:write", "resource": origin, "iss": origin,
        "future_token_data": {"version": 2},
    });
    let decoded = serde_json::from_value::<Tokens>(token.clone()).unwrap();
    decoded.validate(&config, 100).unwrap();
    let mut missing_grant = token.clone();
    missing_grant.as_object_mut().unwrap().remove("grant_id");
    assert!(serde_json::from_value::<Tokens>(missing_grant).is_err());
    for key in ["workspace_id", "workspace"] {
        for claim in [serde_json::json!({"id": "legacy"}), serde_json::Value::Null] {
            token[key] = claim;
            let decoded = serde_json::from_value::<Tokens>(token.clone()).unwrap();
            assert_eq!(
                decoded.validate(&config, 100),
                Err(Failure::InvalidResponse)
            );
            assert_eq!(decoded.refresh_token, "synthetic-refresh");
        }
        token.as_object_mut().unwrap().remove(key);
    }

    let mut session = serde_json::json!({
        "user_id": "synthetic-user", "display_name": null,
        "grant_id": "synthetic-grant", "device_name": "Example desktop",
        "grant_expires_at": "1970-01-01T02:46:40Z",
        "access_expires_at": "1970-01-01T00:02:40Z",
        "scope": "capture:write", "resource": origin, "iss": origin,
        "future_session_data": {"version": 2},
    });
    assert!(serde_json::from_value::<AccountSession>(session.clone()).is_ok());
    for key in ["workspace_id", "workspace"] {
        for claim in [serde_json::json!("legacy"), serde_json::Value::Null] {
            session[key] = claim;
            assert!(serde_json::from_value::<AccountSession>(session.clone()).is_err());
        }
        session.as_object_mut().unwrap().remove(key);
    }
    session.as_object_mut().unwrap().remove("grant_id");
    assert!(serde_json::from_value::<AccountSession>(session).is_err());

    fn list(value: serde_json::Value) -> Result<Vec<EligibleWorkspace>, Failure> {
        serde_json::from_value::<WorkspaceResponse>(value)
            .map_err(|_| Failure::InvalidResponse)?
            .try_into()
    }
    let mut value = serde_json::json!({"future_list_data": {}, "workspaces": [
        {
            "workspace_id": "00000000-0000-0000-0000-000000000001",
            "name": "Personal", "type": "personal", "membership_generation": null
        },
        {
            "workspace_id": "00000000-0000-0000-0000-000000000002",
            "name": "Team", "type": "team", "membership_generation": "opaque-generation",
            "future_workspace_data": {"version": 2}
        }
    ]});
    let eligible = list(value.clone()).unwrap();
    assert_eq!(eligible[0].membership_generation, None);
    assert_eq!(
        eligible[1].membership_generation.as_deref(),
        Some("opaque-generation")
    );
    let absent = value["workspaces"][0]
        .as_object_mut()
        .unwrap()
        .remove("membership_generation")
        .unwrap();
    assert_eq!(list(value.clone()), Err(Failure::InvalidResponse));
    value["workspaces"][0]["membership_generation"] = absent;
    value["workspaces"][1]["membership_generation"] = serde_json::Value::Null;
    assert_eq!(list(value), Err(Failure::InvalidResponse));
}

#[test]
fn cloud_avatar_origin_and_path_match_desktop_csp() {
    let config: serde_json::Value =
        serde_json::from_str(include_str!("../../../tauri.conf.json")).unwrap();
    let csp = config["app"]["security"]["csp"].as_str().unwrap();
    let img_src = csp
        .split(';')
        .filter_map(|directive| directive.trim().strip_prefix("img-src "))
        .next()
        .unwrap();
    let remote_sources = img_src
        .split_whitespace()
        .filter(|source| !matches!(*source, "'self'" | "asset:" | "data:"))
        .collect::<Vec<_>>();
    assert_eq!(
        remote_sources,
        [format!(
            "{}://{}{}",
            super::AVATAR_SCHEME,
            super::AVATAR_HOST,
            super::AVATAR_PATH_PREFIX,
        )],
    );
}

/// Synthetic proof: a legacy keyring session without any new fields still
/// parses, no new field is emitted, and unknown scope names on downgrade do
/// not invalidate an otherwise valid connection. `members:read` is a scope
/// string, never a strict keyring field, and an unknown scope never enables a
/// known action. This test checks the stored payload, not legacy keyring names.
#[test]
fn cloud_old_shape_keyring_and_unknown_scope_preserve_valid_session() {
    let origin = "https://api.example";
    let config = Config::parse(origin, origin).unwrap();
    let session_json = |scope: &str| {
        serde_json::json!({
            "user": { "id": "synthetic-user", "display_name": "Example account" },
            "grant_id": "synthetic-grant", "device_name": "Example desktop",
            "workspace": { "id": "synthetic-workspace", "name": "Personal", "kind": "personal" },
            "resource": origin, "scope": scope, "iss": origin,
            "expires_at": 10000, "access_expires_at": 160
        })
    };

    // Legacy shape with no `members:read`, no `role`, no extra fields.
    let legacy = serde_json::from_value::<Session>(session_json("capture:write")).unwrap();
    assert!(legacy.validate_grant(&config, 100).is_ok());
    let serialized = serde_json::to_value(&legacy).unwrap();
    assert!(serialized.get("role").is_none());
    assert!(serialized["workspace"].get("role").is_none());
    assert!(serialized["workspace"].get("members").is_none());
    let roundtrip = serde_json::from_value::<Session>(serialized).unwrap();
    assert!(legacy.same_grant(&roundtrip));

    // Expanded grant plus an unknown scope on downgrade stays valid.
    let expanded_scope = "capture:write sessions:list sessions:read members:read future:read";
    let expanded = serde_json::from_value::<Session>(session_json(expanded_scope)).unwrap();
    assert!(expanded.validate_grant(&config, 100).is_ok());
    assert!(expanded.allows(crate::cloud::auth::DeviceAction::MembersRead));
    // An unknown scope never enables a known action and never drops proof.
    let expanded_roundtrip =
        serde_json::from_value::<Session>(serde_json::to_value(&expanded).unwrap()).unwrap();
    assert!(expanded.same_grant(&expanded_roundtrip));
    // Unknown scope names are preserved, not normalized away.
    assert!(
        crate::cloud::auth::scope_names(expanded_scope)
            .is_some_and(|names| names.contains("future:read") && names.contains("members:read"))
    );
}

#[test]
fn cloud_account_approval_requires_one_personal_anchor_and_rotation_cannot_change_it() {
    use super::{CAPTURE_SCOPE, Callback};
    use std::sync::atomic::{AtomicUsize, Ordering};

    struct Script {
        eligible: Mutex<Result<Vec<EligibleWorkspace>, Failure>>,
        exchanges: AtomicUsize,
        revoked: Mutex<Vec<String>>,
    }
    impl Transport for Arc<Script> {
        fn exchange(&self, config: &Config, _: &TokenRequest<'_>) -> Result<Tokens, Failure> {
            let exchange = self.exchanges.fetch_add(1, Ordering::Relaxed);
            Ok(Tokens {
                access_token: format!("synthetic-access-{exchange}"),
                refresh_token: format!("synthetic-refresh-{exchange}"),
                expires_in: 60,
                token_type: "Bearer".into(),
                grant_id: "synthetic-grant".into(),
                user_id: "synthetic-user".into(),
                legacy_workspace_id: false,
                legacy_workspace: false,
                grant_expires_at: "1970-01-01T02:46:40Z".into(),
                scope: CAPTURE_SCOPE.into(),
                resource: config.resource.clone(),
                iss: config.issuer.clone(),
            })
        }
        fn session(&self, config: &Config, _: &str) -> Result<AccountSession, Failure> {
            Ok(AccountSession {
                user_id: "synthetic-user".into(),
                display_name: None,
                #[cfg(feature = "analytics")]
                profile: Default::default(),
                avatar_url: None,
                _legacy_workspace_id: (),
                _legacy_workspace: (),
                grant_id: "synthetic-grant".into(),
                device_name: "Example desktop".into(),
                scope: CAPTURE_SCOPE.into(),
                resource: config.resource.clone(),
                grant_expires_at: "1970-01-01T02:46:40Z".into(),
                access_expires_at: "1970-01-01T00:03:20Z".into(),
                iss: config.issuer.clone(),
            })
        }
        fn workspaces(&self, _: &Config, _: &str) -> Result<Vec<EligibleWorkspace>, Failure> {
            self.eligible.lock().unwrap().clone()
        }
        fn revoke(&self, _: &Config, refresh: &str) -> Result<(), Failure> {
            self.revoked.lock().unwrap().push(refresh.into());
            Ok(())
        }
    }

    fn personal(id: &str) -> EligibleWorkspace {
        EligibleWorkspace {
            workspace: Workspace {
                id: id.into(),
                name: "Personal".into(),
                kind: WorkspaceKind::Personal,
            },
            membership_generation: None,
            github_organization: None,
        }
    }
    let config = Config::parse("https://api.example", "https://api.example").unwrap();
    let initial = personal("00000000-0000-0000-0000-000000000001");
    let changed = personal("00000000-0000-0000-0000-000000000002");
    for (eligible, accepted) in [
        (Err(Failure::Unavailable), false),
        (Ok(vec![]), false),
        (Ok(vec![initial.clone(), changed.clone()]), false),
        (Ok(vec![initial.clone()]), true),
    ] {
        let directory = tempfile::tempdir().unwrap();
        let script = Arc::new(Script {
            eligible: Mutex::new(eligible),
            exchanges: AtomicUsize::new(0),
            revoked: Mutex::new(Vec::new()),
        });
        let mut engine = Engine::new(
            Some(config.clone()),
            Box::new(MemoryVault::default()),
            Box::new(script.clone()),
            StateStore::new(directory.path()),
        )
        .with_clock(|| 100);
        let (url, _listener, attempt) = engine.begin(100, 0).unwrap();
        let url = Url::parse(&url).unwrap();
        assert_eq!(url.path(), "/devices/authorize/account");
        assert_eq!(
            url.query_pairs()
                .map(|(key, _)| key.into_owned())
                .collect::<Vec<_>>(),
            [
                "redirect_uri",
                "state",
                "code_challenge",
                "code_challenge_method",
                "device_name",
            ]
        );
        let callback = engine.callback(
            &attempt,
            Callback::Code("synthetic-code".into()),
            100,
            || true,
        );
        if accepted {
            callback.unwrap();
            assert_eq!(engine.session().unwrap().workspace, initial.workspace);
            assert_eq!(engine.vault.read().unwrap().unwrap().version, 1);
            *script.eligible.lock().unwrap() = Ok(vec![changed.clone()]);
            engine = engine.with_refresh_tokens(|| Ok("synthetic-refresh-1".into()));
            assert_eq!(engine.refresh(131, || true), Err(Failure::ReauthRequired));
            engine.wait_remote_logout();
            assert_eq!(*script.revoked.lock().unwrap(), ["synthetic-refresh-1"]);
        } else {
            assert_eq!(callback, Err(Failure::ReauthRequired));
            engine.wait_remote_logout();
            assert_eq!(*script.revoked.lock().unwrap(), ["synthetic-refresh-0"]);
        }
        assert!(engine.session().is_none());
        assert!(engine.vault.read().unwrap().is_none());
    }
}

#[test]
fn cloud_auth_http_requires_debug_and_exact_loopback_origins() {
    for origin in [
        "http://localhost:3000",
        "http://127.0.0.1:3000",
        "http://[::1]:3000",
    ] {
        assert_eq!(
            Config::parse(origin, origin).is_some(),
            cfg!(debug_assertions),
            "{origin}"
        );
        if cfg!(debug_assertions) {
            let config = Config::from_origins(Some(origin), Some(origin)).unwrap();
            assert_eq!(config.issuer, origin);
            assert_eq!(config.resource, origin);
        }
    }
}

#[test]
fn cloud_auth_rejects_origin_aliases_and_localhost_lookalikes() {
    for origin in [
        "http://remote.example:3000",
        "http://localhost.example:3000",
        "http://localhost.:3000",
        "http://localhоst:3000",
        "http://127.0.0.2:3000",
        "http://127.1:3000",
        "http://2130706433:3000",
        "http://0177.0.0.1:3000",
        "http://[0:0:0:0:0:0:0:1]:3000",
        "http://[::ffff:127.0.0.1]:3000",
        "http://LOCALHOST:3000",
        "http://localhost:80",
        "http://localhost:03000",
        "http://localhost:3000/",
        "http://localhost:3000/path",
        "http://localhost:3000?query",
        "http://localhost:3000#fragment",
        "http://user@localhost:3000",
        "http://user:password@localhost:3000",
        "http://localhost:3000@remote.example",
        "https://localhost:3000/",
        "https://LOCALHOST:3000",
        "https://localhost:443",
        "https://user@localhost:3000",
        "https://localhost:3000/path",
        "https://localhost:3000?query",
        "https://localhost:3000#fragment",
    ] {
        assert!(
            Config::parse(origin, "https://api.example").is_none(),
            "{origin}"
        );
        assert!(
            Config::parse("https://api.example", origin).is_none(),
            "{origin}"
        );
    }
}

#[test]
fn cloud_auth_transport_checks_every_url_before_sending_proof() {
    for target in [
        "http://remote.example/v1/devices/token",
        "http://localhost.example/v1/devices/token",
        "http://127.0.0.2/v1/devices/token",
        "http://user:password@localhost/v1/devices/token",
        "https://user:password@api.example/v1/devices/token",
        "ftp://localhost/v1/devices/token",
    ] {
        let mut config = Config::parse("https://api.example", "https://api.example").unwrap();
        config.token = Url::parse(target).unwrap();
        config.session = config.token.clone();
        config.revocation = config.token.clone();
        assert!(matches!(
            HttpTransport.exchange(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic-refresh",
                    next_refresh_token: "synthetic-next",
                }
            ),
            Err(Failure::Unavailable)
        ));
        assert!(matches!(
            HttpTransport.session(&config, "synthetic-access"),
            Err(Failure::Unavailable)
        ));
        assert_eq!(
            HttpTransport.revoke(&config, "synthetic-refresh"),
            Err(Failure::Unavailable)
        );
    }
}

#[cfg(not(debug_assertions))]
#[test]
fn cloud_auth_release_disables_loopback_http_transport() {
    for origin in [
        "http://localhost:3000",
        "http://127.0.0.1:3000",
        "http://[::1]:3000",
    ] {
        assert!(Config::parse(origin, "https://api.example").is_none());
        assert!(Config::parse("https://api.example", origin).is_none());
        let mut config = Config::parse("https://api.example", "https://api.example").unwrap();
        let url = Url::parse(origin).unwrap();
        config.token = url.join("v1/devices/token").unwrap();
        config.session = url.join("v1/devices/grants/current").unwrap();
        config.revocation = url.join("v1/devices/grants/current/revoke").unwrap();
        assert!(matches!(
            HttpTransport.exchange(
                &config,
                &TokenRequest::RefreshToken {
                    refresh_token: "synthetic-refresh",
                    next_refresh_token: "synthetic-next",
                }
            ),
            Err(Failure::Unavailable)
        ));
        assert!(matches!(
            HttpTransport.session(&config, "synthetic-access"),
            Err(Failure::Unavailable)
        ));
        assert_eq!(
            HttpTransport.revoke(&config, "synthetic-refresh"),
            Err(Failure::Unavailable)
        );
    }
}

#[cfg(debug_assertions)]
mod debug_http {
    use super::*;
    use std::{
        io::{Read, Write},
        net::TcpListener,
        thread::JoinHandle,
        time::{Duration, Instant},
    };

    #[test]
    fn cloud_exchange_timeout_keeps_delivery_uncertain() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/token", listener.local_addr().unwrap());
        let (release, wait) = std::sync::mpsc::channel();
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut received = Vec::new();
            let proof = b"synthetic-refresh";
            while !received.windows(proof.len()).any(|bytes| bytes == proof) {
                let mut bytes = [0; 1024];
                let count = stream.read(&mut bytes).unwrap();
                assert!(count > 0 && received.len() < 16_384);
                received.extend_from_slice(&bytes[..count]);
            }
            wait.recv_timeout(Duration::from_secs(3)).unwrap();
        });
        let _ = rustls::crypto::ring::default_provider().install_default();
        let error = reqwest::blocking::Client::builder()
            .no_proxy()
            .retry(reqwest::retry::never())
            .timeout(Duration::from_millis(300))
            .build()
            .unwrap()
            .post(url)
            .body("synthetic-refresh")
            .send()
            .unwrap_err();
        assert!(error.is_timeout());
        assert_eq!(super::super::exchange_failure(error), Failure::Offline);
        release.send(()).unwrap();
        worker.join().unwrap();
    }

    #[test]
    fn cloud_exchange_tls_failure_precedes_http_proof() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("https://{}/token", listener.local_addr().unwrap());
        let worker = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut bytes = [0; 16_384];
            let count = stream.read(&mut bytes).unwrap();
            assert!(count > 0);
            assert_eq!(bytes[0], 0x16);
            stream.write_all(b"not a TLS response").unwrap();
        });
        let _ = rustls::crypto::ring::default_provider().install_default();
        let error = reqwest::blocking::Client::builder()
            .no_proxy()
            .https_only(true)
            .retry(reqwest::retry::never())
            .timeout(Duration::from_secs(3))
            .build()
            .unwrap()
            .post(url)
            .body("synthetic-refresh")
            .send()
            .unwrap_err();
        assert!(error.is_connect());
        assert_eq!(
            super::super::exchange_failure(error),
            Failure::OfflineBeforeSend
        );
        worker.join().unwrap();
    }

    #[test]
    fn cloud_debug_default_never_sends_saved_https_refresh_or_logout_proof() {
        use super::super::{Session, User};
        use crate::cloud::{
            engine::Engine,
            state::{Phase, StateStore},
        };

        struct SavedVault(Credential);
        impl Vault for SavedVault {
            fn read(&self) -> Result<Option<Credential>, Failure> {
                Ok(Some(self.0.clone()))
            }
            fn write(&self, _: Option<&Credential>) -> Result<(), Failure> {
                panic!("an origin change must not rewrite the stored credential");
            }
        }

        struct NoRequests;
        impl Transport for NoRequests {
            fn exchange(&self, _: &Config, _: &TokenRequest<'_>) -> Result<Tokens, Failure> {
                panic!("an old refresh proof must not reach the new service");
            }
            fn session(&self, _: &Config, _: &str) -> Result<AccountSession, Failure> {
                panic!("an old connection must not restore access");
            }
            fn workspaces(&self, _: &Config, _: &str) -> Result<Vec<EligibleWorkspace>, Failure> {
                panic!("an old connection must not read workspaces");
            }
            fn revoke(&self, _: &Config, _: &str) -> Result<(), Failure> {
                panic!("old logout proofs must not reach the new service");
            }
        }

        let directory = tempfile::tempdir().unwrap();
        let state = StateStore::new(directory.path());
        let record = state.lock().unwrap().replace(Phase::Active).unwrap();
        let old = Config::parse("https://api.example", "https://api.example").unwrap();
        let session = Session {
            user: User {
                id: "synthetic-user".into(),
                display_name: "Example user".into(),
                avatar_url: None,
            },
            grant_id: "synthetic-grant".into(),
            device_name: "Example desktop".into(),
            workspace: Workspace {
                id: "synthetic-workspace".into(),
                name: "Example workspace".into(),
                kind: WorkspaceKind::Personal,
            },
            resource: old.resource.clone(),
            scope: super::super::CAPTURE_SCOPE.into(),
            iss: old.issuer.clone(),
            expires_at: 10_000,
            access_expires_at: 160,
        };
        session.validate(&old, 100).unwrap();
        let credential = Credential {
            version: 1,
            epoch: record.epoch,
            issuer: old.issuer.clone(),
            resource: old.resource.clone(),
            refresh_token: "synthetic-refresh".into(),
            next_refresh_token: None,
            session,
            replacement: None,
            logout_only: false,
        };
        let mut engine = Engine::new(
            Config::from_origins(None, None),
            Box::new(SavedVault(credential)),
            Box::new(NoRequests),
            state,
        );
        assert_eq!(engine.refresh(100, || true), Err(Failure::ReauthRequired));
        assert!(engine.sign_out().unwrap().is_none());
        assert!(engine.session().is_none());
        let retained = engine.vault.read().unwrap().unwrap();
        assert_eq!(retained.issuer, old.issuer);
        assert_eq!(retained.resource, old.resource);
        assert_eq!(retained.refresh_token, "synthetic-refresh");
    }

    struct Request {
        line: String,
        headers: Vec<(String, String)>,
        body: serde_json::Value,
    }

    impl Request {
        fn header(&self, name: &str) -> Option<&str> {
            self.headers
                .iter()
                .find(|(key, _)| key == name)
                .map(|(_, value)| value.as_str())
        }

        fn native_only(&self) {
            assert!(self.header("cookie").is_none());
            assert!(self.header("origin").is_none());
        }
    }

    /// Serve one bounded synthetic request through a parsed local configuration.
    fn server(
        status: u16,
        body: impl FnOnce(&str) -> String,
        location: Option<&str>,
    ) -> (Config, JoinHandle<Request>) {
        serve(
            TcpListener::bind("127.0.0.1:0").unwrap(),
            status,
            body,
            location,
        )
    }

    fn serve(
        listener: TcpListener,
        status: u16,
        body: impl FnOnce(&str) -> String,
        location: Option<&str>,
    ) -> (Config, JoinHandle<Request>) {
        listener.set_nonblocking(true).unwrap();
        let origin = format!("http://localhost:{}", listener.local_addr().unwrap().port());
        let config = Config::parse(&origin, &origin).unwrap();
        let body = body(&origin);
        let location = location
            .map(|value| format!("Location: {value}\r\n"))
            .unwrap_or_default();
        let worker = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(5);
            let mut stream = loop {
                match listener.accept() {
                    Ok((stream, _)) => break stream,
                    Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                        assert!(Instant::now() < deadline, "no synthetic request arrived");
                        std::thread::sleep(Duration::from_millis(5));
                    }
                    Err(error) => panic!("synthetic accept failed: {error}"),
                }
            };
            // Windows inherits the listener's nonblocking mode on accept.
            stream.set_nonblocking(false).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            stream
                .set_write_timeout(Some(Duration::from_secs(3)))
                .unwrap();
            let mut bytes = Vec::new();
            while !bytes.ends_with(b"\r\n\r\n") {
                assert!(bytes.len() < 16_384);
                let mut byte = [0];
                stream.read_exact(&mut byte).unwrap();
                bytes.push(byte[0]);
            }
            let text = String::from_utf8(bytes).unwrap();
            let mut lines = text.split("\r\n");
            let line = lines.next().unwrap().to_owned();
            let headers = lines
                .filter(|line| !line.is_empty())
                .map(|line| {
                    let (key, value) = line.split_once(':').unwrap();
                    (key.to_ascii_lowercase(), value.trim().to_owned())
                })
                .collect::<Vec<_>>();
            let length = headers
                .iter()
                .find(|(key, _)| key == "content-length")
                .map_or(0, |(_, value)| value.parse::<usize>().unwrap());
            assert!(length < 16_384);
            let mut bytes = vec![0; length];
            stream.read_exact(&mut bytes).unwrap();
            let request_body = if bytes.is_empty() {
                serde_json::Value::Null
            } else {
                serde_json::from_slice(&bytes).unwrap()
            };
            write!(
                stream,
                "HTTP/1.1 {status} Synthetic\r\n{location}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            )
            .unwrap();
            Request {
                line,
                headers,
                body: request_body,
            }
        });
        (config, worker)
    }

    #[test]
    fn cloud_debug_loopback_transport_binds_authority() {
        // Token, session, and logout belong to the same synthetic origin.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let (config, worker) = serve(
            listener.try_clone().unwrap(),
            200,
            |origin| {
                serde_json::json!({
                    "access_token": "synthetic-access",
                    "refresh_token": "synthetic-refresh",
                    "expires_in": 60, "token_type": "Bearer",
                    "grant_id": "synthetic-grant", "user_id": "synthetic-user",
                    "grant_expires_at": "1970-01-01T02:46:40Z",
                    "scope": "capture:write", "resource": origin, "iss": origin,
                })
                .to_string()
            },
            None,
        );
        let tokens = HttpTransport
            .exchange(
                &config,
                &TokenRequest::AuthorizationCode {
                    code: "synthetic-code",
                    code_verifier: "synthetic-verifier",
                },
            )
            .unwrap();
        tokens.validate(&config, 100).unwrap();
        let request = worker.join().unwrap();
        request.native_only();
        assert_eq!(request.line, "POST /v1/devices/token HTTP/1.1");
        assert!(request.header("authorization").is_none());
        assert_eq!(
            request.body,
            serde_json::json!({
                "grant_type": "authorization_code",
                "code": "synthetic-code", "code_verifier": "synthetic-verifier",
            })
        );
        let (config, worker) = serve(
            listener.try_clone().unwrap(),
            200,
            |origin| {
                serde_json::json!({
                    "user_id": "synthetic-user", "display_name": null,
                    "grant_id": "synthetic-grant", "device_name": "Example desktop",
                    "grant_expires_at": "1970-01-01T02:46:40Z",
                    "access_expires_at": "1970-01-01T00:02:40Z",
                    "scope": "capture:write", "resource": origin, "iss": origin,
                })
                .to_string()
            },
            None,
        );
        let session = HttpTransport
            .session(&config, &tokens.access_token)
            .unwrap();
        assert!(tokens.matches_session(&session));
        let request = worker.join().unwrap();
        request.native_only();
        assert_eq!(request.line, "GET /v1/devices/grants/current HTTP/1.1");
        assert_eq!(
            request.header("authorization"),
            Some("Bearer synthetic-access")
        );
        assert_eq!(request.body, serde_json::Value::Null);

        let (config, worker) = serve(listener, 204, |_| String::new(), None);
        HttpTransport.revoke(&config, "synthetic-refresh").unwrap();
        let request = worker.join().unwrap();
        request.native_only();
        assert_eq!(
            request.line,
            "POST /v1/devices/grants/current/revoke HTTP/1.1"
        );
        assert!(request.header("authorization").is_none());
        assert_eq!(
            request.body,
            serde_json::json!({ "refresh_token": "synthetic-refresh" })
        );
    }

    #[test]
    fn cloud_debug_loopback_does_not_follow_redirects() {
        let destination = TcpListener::bind("127.0.0.1:0").unwrap();
        destination.set_nonblocking(true).unwrap();
        let location = format!("http://{}/redirected", destination.local_addr().unwrap());
        for route in ["token", "session", "revocation"] {
            let (config, worker) = server(307, |_| "{}".into(), Some(&location));
            let result = match route {
                "token" => HttpTransport
                    .exchange(
                        &config,
                        &TokenRequest::RefreshToken {
                            refresh_token: "synthetic-refresh",
                            next_refresh_token: "synthetic-next",
                        },
                    )
                    .map(|_| ()),
                "session" => HttpTransport
                    .session(&config, "synthetic-access")
                    .map(|_| ()),
                "revocation" => HttpTransport.revoke(&config, "synthetic-refresh"),
                _ => unreachable!(),
            };
            assert_eq!(result, Err(Failure::Offline));
            worker.join().unwrap().native_only();
            assert_eq!(
                destination.accept().unwrap_err().kind(),
                std::io::ErrorKind::WouldBlock
            );
        }
    }

    #[test]
    fn cloud_debug_loopback_bypasses_environment_proxies() {
        let proxy = TcpListener::bind("127.0.0.1:0").unwrap();
        proxy.set_nonblocking(true).unwrap();
        let address = format!("http://{}", proxy.local_addr().unwrap());
        let mut command = std::process::Command::new(std::env::current_exe().unwrap());
        command.args([
            "--exact",
            "cloud::auth::tests::debug_http::cloud_debug_loopback_transport_binds_authority",
            "--nocapture",
        ]);
        for name in [
            "HTTP_PROXY",
            "http_proxy",
            "HTTPS_PROXY",
            "https_proxy",
            "ALL_PROXY",
            "all_proxy",
        ] {
            command.env(name, &address);
        }
        command.env("NO_PROXY", "").env("no_proxy", "");
        let output = command.output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stdout)
        );
        assert!(String::from_utf8_lossy(&output.stdout).contains("1 passed"));
        assert_eq!(
            proxy.accept().unwrap_err().kind(),
            std::io::ErrorKind::WouldBlock
        );
    }
}

#[test]
fn retry_after_checks_the_http_date_and_rejects_invalid_delays() {
    let now = 784_111_717;
    for (value, delay) in [
        (" 3600 ", Some(3600)),
        ("Sun, 06 Nov 1994 08:49:37 GMT", Some(60)),
        ("Sun, 06 Nov 1994 08:47:37 GMT", Some(0)),
        ("Mon, 06 Nov 1994 08:49:37 GMT", None),
        ("Sun, 31 Nov 1994 08:49:37 GMT", None),
        ("+3", None),
        ("-30", None),
        ("9000000000000000000000", None),
    ] {
        assert_eq!(super::retry_after(value, now), delay, "{value}");
    }
}

#[test]
fn refresh_diagnostic_timeout_takes_priority_over_connect() {
    for (timeout, connect, expected) in [
        (true, true, super::ExchangeCause::Timeout),
        (true, false, super::ExchangeCause::Timeout),
        (false, true, super::ExchangeCause::Connect),
        (false, false, super::ExchangeCause::Transport),
    ] {
        assert_eq!(super::exchange_cause(timeout, connect), expected);
    }
}

#[cfg(debug_assertions)]
#[test]
fn refresh_response_body_timeout_keeps_received_status_and_uncertain_delivery() {
    use std::{
        io::{Read, Write},
        net::TcpListener,
        time::Duration,
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}/token", listener.local_addr().unwrap());
    let (release, wait) = std::sync::mpsc::channel();
    let worker = std::thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(3)))
            .unwrap();
        let mut request = [0; 4096];
        assert!(stream.read(&mut request).unwrap() > 0);
        stream
            .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 100\r\n\r\n{")
            .unwrap();
        wait.recv_timeout(Duration::from_secs(3)).unwrap();
    });
    let _ = rustls::crypto::ring::default_provider().install_default();
    let response = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(Duration::from_millis(300))
        .build()
        .unwrap()
        .get(url)
        .send()
        .unwrap();
    assert_eq!(response.status().as_u16(), 200);
    assert_eq!(
        super::decode_diagnosed::<serde_json::Value>(response).unwrap_err(),
        (Failure::Offline, super::ExchangeCause::Timeout)
    );
    release.send(()).unwrap();
    worker.join().unwrap();
}
