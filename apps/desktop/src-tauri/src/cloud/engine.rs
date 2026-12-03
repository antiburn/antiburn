//! Serialize authorization, rotation, and cleanup under the controller mutex.
//! Closed state survives failure. Neither browser cancellation nor account
//! cleanup owns capture requests or compressed retry bytes.

use super::{
    AccessUpdateStatus, AuthStatus,
    auth::{
        self, AccessUpgrade, Attempt, Callback, Config, Credential, DeviceAction,
        EligibleWorkspace, Failure, ReplacementCredential, Session, TokenRequest, Transport, Vault,
        Workspace, WorkspaceKind,
    },
    loopback::Listener,
    state::{Guard, Phase, Record, StateStore},
};
use std::sync::{Arc, Mutex};
use tokio::sync::Semaphore;

/// A best-effort logout owns only old proofs and their original service.
pub(super) struct RemoteLogout {
    config: Config,
    proofs: Vec<String>,
}

impl RemoteLogout {
    fn new(config: Config, credential: Credential) -> Self {
        Self {
            config,
            proofs: std::iter::once(credential.refresh_token)
                .chain(
                    credential
                        .replacement
                        .map(|replacement| replacement.refresh_token),
                )
                .collect(),
        }
    }

    /// Try every captured proof once. This operation never touches local state.
    pub(super) fn send(self, transport: &dyn Transport) -> bool {
        let mut confirmed = true;
        for proof in self.proofs {
            confirmed &= transport.revoke(&self.config, &proof).is_ok();
        }
        confirmed
    }
}

struct Access {
    token: String,
    expires_at: i64,
    epoch: String,
    session: Session,
}

/// In-flight HTTP authority. Only the engine can accept or invalidate its result.
struct AccessRequest {
    config: Config,
    access: Arc<Access>,
    generation: u64,
}

impl AccessRequest {
    fn workspaces(
        &self,
        transport: &dyn Transport,
        current: &dyn Fn() -> bool,
    ) -> Result<Vec<EligibleWorkspace>, Failure> {
        if !current() {
            return Err(Failure::Cancelled);
        }
        let result = transport.workspaces(&self.config, &self.access.token)?;
        if personal_anchor(&result)?.id != self.access.session.workspace.id {
            return Err(Failure::InvalidResponse);
        }
        Ok(result)
    }

    fn capture(
        &self,
        transport: &dyn Transport,
        identity: &antiburn_cloud_capture::CaptureIdentity,
        membership_generation: Option<&str>,
        route: super::upload::Route,
        body: &impl serde::Serialize,
        current: &dyn Fn() -> bool,
    ) -> Result<super::upload::ApiResponse, antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        if !current() {
            return Err(TransportError::Unauthorized);
        }
        if let Some(generation) = membership_generation {
            let eligible = self
                .workspaces(transport, current)
                .map_err(|error| match error {
                    Failure::Offline | Failure::OfflineBeforeSend => TransportError::Offline,
                    _ => TransportError::Unauthorized,
                })?;
            if !eligible.iter().any(|entry| {
                entry.workspace.kind == WorkspaceKind::Team
                    && entry.workspace.id == identity.destination_id
                    && entry.membership_generation.as_deref() == Some(generation)
            }) {
                return Err(TransportError::Unauthorized);
            }
        } else if self.access.session.workspace.id != identity.destination_id {
            return Err(TransportError::Unauthorized);
        }
        if !current() {
            return Err(TransportError::Unauthorized);
        }
        super::upload::api_request(&self.config, &self.access.token, identity, route, body)
    }
}

/// Authorize sync requests using either an exclusively owned engine or shared
/// account state. Callers must pass their account and content generation checks.
pub(super) trait RequestAuthority {
    fn expected_generation(&self) -> u64;

    fn with_engine<T>(&self, operation: impl FnOnce(&Engine) -> T) -> Result<T, Failure>;
    fn with_engine_mut<T>(
        &mut self,
        operation: impl FnOnce(&mut Engine) -> T,
    ) -> Result<T, Failure>;

    /// Fetch eligible destinations without exposing the bearer. A current 401
    /// closes cached access without revoking the stored grant.
    fn eligible_workspaces(
        &mut self,
        binding: &super::DestinationBinding,
        current: &dyn Fn() -> bool,
    ) -> Result<Vec<EligibleWorkspace>, Failure> {
        let generation = self.expected_generation();
        let (request, transport) = self.with_engine_mut(|engine| {
            if engine.generation != generation {
                return Err(Failure::Cancelled);
            }
            engine.workspace_request(binding, current)
        })??;
        let result = request.workspaces(transport.as_ref(), &|| {
            current()
                && self
                    .with_engine(|engine| engine.request_current(&request))
                    .unwrap_or(false)
        });
        self.with_engine_mut(|engine| engine.finish_workspaces(&request, current, result))?
    }

    /// Auth rotation uses the account fence. The content fence blocks dispatch
    /// without revoking the account. A 403 does not invalidate cached access.
    fn capture_request(
        &mut self,
        identity: &antiburn_cloud_capture::CaptureIdentity,
        binding: (&str, Option<&str>),
        route: super::upload::Route,
        body: &impl serde::Serialize,
        account_current: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
    ) -> Result<super::upload::ApiResponse, antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        let generation = self.expected_generation();
        let (request, transport) = self
            .with_engine_mut(|engine| {
                if engine.generation != generation {
                    return Err(TransportError::Unauthorized);
                }
                engine.capture_access(identity, binding.0, account_current, current)
            })
            .map_err(|_| TransportError::Unauthorized)??;
        let response = request.capture(
            transport.as_ref(),
            identity,
            binding.1,
            route,
            body,
            &|| {
                account_current()
                    && current()
                    && self
                        .with_engine(|engine| engine.request_current(&request))
                        .unwrap_or(false)
            },
        )?;
        self.with_engine_mut(|engine| engine.finish_capture_request(&request, current, response))
            .map_err(|_| TransportError::Unauthorized)?
    }
}

/// Account authority shared between bounded workers. The mutex covers local
/// auth operations and serialized credential rotation.
pub(super) struct SharedEngine<'a> {
    engine: &'a Mutex<Engine>,
    generation: u64,
}

impl<'a> SharedEngine<'a> {
    pub(super) fn new(engine: &'a Mutex<Engine>, generation: u64) -> Self {
        Self { engine, generation }
    }
}

impl RequestAuthority for SharedEngine<'_> {
    fn expected_generation(&self) -> u64 {
        self.generation
    }

    fn with_engine<T>(&self, operation: impl FnOnce(&Engine) -> T) -> Result<T, Failure> {
        let engine = self.engine.lock().map_err(|_| Failure::Unavailable)?;
        Ok(operation(&engine))
    }

    fn with_engine_mut<T>(
        &mut self,
        operation: impl FnOnce(&mut Engine) -> T,
    ) -> Result<T, Failure> {
        let mut engine = self.engine.lock().map_err(|_| Failure::Unavailable)?;
        Ok(operation(&mut engine))
    }
}

impl RequestAuthority for Engine {
    fn expected_generation(&self) -> u64 {
        self.generation
    }

    fn with_engine<T>(&self, operation: impl FnOnce(&Engine) -> T) -> Result<T, Failure> {
        Ok(operation(self))
    }

    fn with_engine_mut<T>(
        &mut self,
        operation: impl FnOnce(&mut Engine) -> T,
    ) -> Result<T, Failure> {
        Ok(operation(self))
    }
}

#[cfg(unix)]
#[path = "device_broker/grant.rs"]
mod device_grant;

#[cfg(all(test, debug_assertions))]
#[path = "tests/execution_http_integration_tests.rs"]
mod execution_http_tests;

/// Synchronous grant state machine used only inside admitted blocking work.
/// The controller serializes every call; filesystem, vault, and short blocking
/// HTTP operations must not execute on UI or Tokio runtime threads.
pub struct Engine {
    pub config: Option<Config>,
    pub vault: Box<dyn Vault>,
    pub transport: Arc<dyn Transport>,
    remote_logout: Arc<Semaphore>,
    pub state: StateStore,
    pub attempt: Option<Attempt>,
    pub(super) access_update: Option<AccessUpdateStatus>,
    access: Option<Arc<Access>>,
    clock: Box<dyn Fn() -> i64 + Send>,
    pub status: AuthStatus,
    pub generation: u64,
    sign_out_marker_failed: bool,
}

impl Engine {
    /// Construct memory-only state. Credential/state restoration waits for `refresh`.
    pub fn new(
        config: Option<Config>,
        vault: Box<dyn Vault>,
        transport: Box<dyn Transport>,
        state: StateStore,
    ) -> Self {
        Self {
            config,
            vault,
            transport: transport.into(),
            remote_logout: Arc::new(Semaphore::new(1)),
            state,
            attempt: None,
            access_update: None,
            access: None,
            clock: Box::new(super::now),
            status: AuthStatus::Idle,
            generation: 0,
            sign_out_marker_failed: false,
        }
    }

    /// Use a deterministic clock for synthetic authority tests.
    #[cfg(test)]
    pub(super) fn with_clock(mut self, clock: impl Fn() -> i64 + Send + 'static) -> Self {
        self.clock = Box::new(clock);
        self
    }

    /// Read unexpired cached identity, not fresh server authority. Refresh before
    /// request actions and enforce the controller's current account generation too.
    pub fn session(&self) -> Option<&Session> {
        self.access
            .as_ref()
            .filter(|access| access.expires_at > (self.clock)())
            .filter(|access| {
                self.config.as_ref().is_some_and(|config| {
                    access.session.resource == config.resource
                        && access.session.iss == config.issuer
                })
            })
            .map(|access| &access.session)
    }

    /// Return the expiry of the cached access proof used for local folder reads.
    pub(super) fn listing_expiry(&self) -> Option<i64> {
        self.session()?;
        self.access.as_ref().map(|access| access.expires_at)
    }

    /// Return the configured canonical API origin, not access authority.
    pub(super) fn resource_origin(&self) -> Option<&str> {
        self.config.as_ref().map(|config| config.resource.as_str())
    }

    fn workspace_request(
        &mut self,
        binding: &super::DestinationBinding,
        current: &dyn Fn() -> bool,
    ) -> Result<(AccessRequest, Arc<dyn Transport>), Failure> {
        if !current() {
            return Err(Failure::Cancelled);
        }
        self.refresh((self.clock)(), current)?;
        let request = self.access_request()?;
        if !current() || !binding.matches(&request.access.session) {
            return Err(Failure::Cancelled);
        }
        Ok((request, self.transport.clone()))
    }

    fn finish_workspaces(
        &mut self,
        request: &AccessRequest,
        current: &dyn Fn() -> bool,
        result: Result<Vec<EligibleWorkspace>, Failure>,
    ) -> Result<Vec<EligibleWorkspace>, Failure> {
        if !current() || !self.request_grant_current(request) {
            return Err(Failure::Cancelled);
        }
        if matches!(result, Err(Failure::ReauthRequired)) {
            if !self.request_current(request) {
                return Err(Failure::Cancelled);
            }
            self.access = None;
            self.status = AuthStatus::ReauthRequired;
        }
        result
    }

    fn access_request(&self) -> Result<AccessRequest, Failure> {
        let config = self.config.clone().ok_or(Failure::Unavailable)?;
        let access = self.access.clone().ok_or(Failure::ReauthRequired)?;
        if self.session().is_none() {
            return Err(Failure::ReauthRequired);
        }
        Ok(AccessRequest {
            config,
            access,
            generation: self.generation,
        })
    }

    fn request_current(&self, request: &AccessRequest) -> bool {
        self.request_grant_current(request)
            && self
                .access
                .as_ref()
                .is_some_and(|active| Arc::ptr_eq(active, &request.access))
    }

    fn request_grant_current(&self, request: &AccessRequest) -> bool {
        self.generation == request.generation
            && self
                .session()
                .is_some_and(|session| session.same_grant(&request.access.session))
    }

    fn capture_access(
        &mut self,
        identity: &antiburn_cloud_capture::CaptureIdentity,
        resource_origin: &str,
        account_current: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
    ) -> Result<(AccessRequest, Arc<dyn Transport>), antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        if !account_current() || !current() || self.resource_origin() != Some(resource_origin) {
            return Err(TransportError::Unauthorized);
        }
        self.refresh((self.clock)(), account_current)
            .map_err(|failure| {
                self.status = failure.into();
                match failure {
                    Failure::Offline | Failure::OfflineBeforeSend => TransportError::Offline,
                    _ => TransportError::Unauthorized,
                }
            })?;
        let request = self
            .access_request()
            .map_err(|_| TransportError::Unauthorized)?;
        let access = &request.access;
        if !current()
            || access.session.user.id != identity.account_id
            || !access.session.allows(DeviceAction::CaptureWrite)
            || access.expires_at <= (self.clock)()
            || access
                .session
                .validate(&request.config, (self.clock)())
                .is_err()
        {
            return Err(TransportError::Unauthorized);
        }
        Ok((request, self.transport.clone()))
    }

    fn finish_capture_request(
        &mut self,
        request: &AccessRequest,
        current: &dyn Fn() -> bool,
        response: super::upload::ApiResponse,
    ) -> Result<super::upload::ApiResponse, antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        if !self.request_grant_current(request) {
            return Err(TransportError::Unauthorized);
        }
        if response.status == 401 && self.request_current(request) {
            self.access = None;
            self.status = AuthStatus::ReauthRequired;
        }
        if !current() || self.session().is_none() {
            return Err(TransportError::Unauthorized);
        }
        Ok(response)
    }

    /// Reject reordered cleanup after a newer account operation owns the generation.
    pub fn allows_account_cleanup(&self, requested: u64, latest: u64) -> bool {
        requested == latest && requested >= self.generation
    }

    /// Clear cached access on state-read failure instead of falling back to memory.
    fn read_state(&mut self) -> Result<(Guard, Record), Failure> {
        let state = self.state.lock().and_then(|mut guard| {
            let record = guard.read()?;
            Ok((guard, record))
        });
        if state.is_err() {
            self.access = None;
        }
        state
    }

    /// Restore an active saved grant when local access is missing. Return no
    /// listener after refresh. Only open browser approval for a new connection.
    pub(super) fn begin_account_sign_in(
        &mut self,
        now: i64,
        generation: u64,
        account_current: impl Fn() -> bool,
    ) -> Result<Option<(String, Listener, Attempt)>, Failure> {
        if !self.sign_out_marker_failed && self.attempt.is_none() && self.session().is_none() {
            let (_, record) = self.read_state()?;
            if record.phase == Phase::Active && self.status != AuthStatus::ReauthRequired {
                self.refresh(now, account_current)?;
                if self.session().is_some() {
                    return Ok(None);
                }
            }
        }
        self.begin(now, generation).map(Some)
    }

    /// Bind a fresh callback before browser launch and persist its pending epoch.
    /// The caller must wait for the returned listener outside the controller lock.
    pub fn begin(
        &mut self,
        now: i64,
        generation: u64,
    ) -> Result<(String, Listener, Attempt), Failure> {
        let config = self.config.clone().ok_or(Failure::Unavailable)?;
        let (mut guard, record) = self.read_state()?;
        if record.phase == Phase::Active
            && !self.sign_out_marker_failed
            && self.status != AuthStatus::ReauthRequired
        {
            return Err(Failure::Unavailable);
        }
        // An explicit sign-in replaces any pending listener, including one lost on restart.
        self.attempt = None;
        self.access_update = None;
        let saved = self.vault.read()?;
        if saved
            .as_ref()
            .is_some_and(|saved| !self.owns_credential(saved))
        {
            return Err(Failure::CredentialFailed);
        }
        let listener = Listener::bind()?;
        let record = guard.replace(Phase::Pending)?;
        if let Some(old) = saved {
            // The new generation cannot use this proof. A successful approval replaces it.
            let _ = self.vault.write(None);
            self.revoke_in_background(RemoteLogout::new(config.clone(), old));
        }
        self.sign_out_marker_failed = false;
        let (url, listener, attempt) =
            Self::browser_attempt(&config, listener, now, record.epoch, generation, None)?;
        self.access = None;
        self.attempt = Some(attempt.clone());
        self.status = AuthStatus::Opening;
        Ok((url, listener, attempt))
    }

    /// Reuse browser approval without changing active credentials or folder settings.
    /// The caller must claim the browser attempt before starting the update.
    /// Browser cancellation cannot cancel refresh of the current account grant.
    pub(super) fn begin_access_update(
        &mut self,
        now: i64,
        generation: u64,
        account_current: impl Fn() -> bool,
    ) -> Result<Option<(String, Listener, Attempt)>, Failure> {
        self.refresh(now, account_current)?;
        let session = self.session().ok_or(Failure::ReauthRequired)?;
        if !session.needs_access_update() {
            return Ok(None);
        }
        let config = self.config.as_ref().ok_or(Failure::Unavailable)?;
        let mut scope = auth::scope_names(&session.scope).ok_or(Failure::InvalidResponse)?;
        scope.extend(auth::REQUIRED_ACTIONS.iter().map(|action| action.name()));
        let upgrade = AccessUpgrade {
            grant_id: session.grant_id.clone(),
            account_id: session.user.id.clone(),
            requested_scope: scope.into_iter().collect::<Vec<_>>().join(" "),
        };
        let epoch = self
            .access
            .as_ref()
            .ok_or(Failure::ReauthRequired)?
            .epoch
            .clone();
        let (url, listener, attempt) = Self::browser_attempt(
            config,
            Listener::bind()?,
            now,
            epoch,
            generation,
            Some(upgrade),
        )?;
        self.attempt = Some(attempt.clone());
        self.access_update = Some(AccessUpdateStatus::Waiting);
        Ok(Some((url, listener, attempt)))
    }

    fn browser_attempt(
        config: &Config,
        listener: Listener,
        now: i64,
        epoch: String,
        generation: u64,
        upgrade: Option<AccessUpgrade>,
    ) -> Result<(String, Listener, Attempt), Failure> {
        let attempt = Attempt {
            state: auth::random()?,
            verifier: auth::random()?,
            callback: listener.callback().to_owned(),
            expires_at: now + 600,
            epoch,
            generation,
            upgrade,
        };
        let mut url = config.authorization.clone();
        let device_name = auth::device_name();
        url.query_pairs_mut().extend_pairs([
            ("redirect_uri", attempt.callback.as_str()),
            ("state", attempt.state.as_str()),
            (
                "code_challenge",
                auth::challenge(&attempt.verifier).as_str(),
            ),
            ("code_challenge_method", "S256"),
            ("device_name", device_name.as_str()),
        ]);
        if let Some(upgrade) = &attempt.upgrade {
            url.query_pairs_mut()
                .append_pair("scope", &upgrade.requested_scope)
                .append_pair("account_id", &upgrade.account_id);
        }
        Ok((url.to_string(), listener, attempt))
    }

    /// Clear only this pending attempt when no browser handoff occurred.
    /// Do not use this for an uncertain launch or a lost callback.
    pub fn abort_browser_launch(&mut self, attempt: &Attempt) -> Result<(), Failure> {
        if self.attempt.as_ref().is_none_or(|pending| {
            pending.epoch != attempt.epoch || pending.generation != attempt.generation
        }) {
            return Ok(());
        }
        if attempt.upgrade.is_some() {
            self.attempt = None;
            self.access_update = None;
            return Ok(());
        }
        let (mut guard, record) = self.read_state()?;
        if record.epoch != attempt.epoch || record.phase != Phase::Pending {
            return Ok(());
        }
        guard.replace(Phase::SignedOut)?;
        self.attempt = None;
        self.status = AuthStatus::BrowserFailed;
        Ok(())
    }

    /// Abandon only the eligible browser attempt; a newer attempt or active grant survives.
    pub fn cancel(&mut self, generation: u64) -> Result<(), Failure> {
        if self
            .attempt
            .as_ref()
            .is_some_and(|attempt| attempt.generation > generation)
        {
            return Ok(());
        }
        if let Some(attempt) = self.attempt.take() {
            if attempt.upgrade.is_some() {
                self.access_update = None;
                return Ok(());
            }
            let (mut guard, record) = self.read_state()?;
            if record.epoch == attempt.epoch && record.phase == Phase::Pending {
                self.abandon_pending(&mut guard)?;
                self.status = AuthStatus::Cancelled;
                return Ok(());
            }
        }
        if self.access.is_none() && generation > 0 {
            self.status = AuthStatus::Cancelled;
        }
        Ok(())
    }

    /// Lost callback proof cannot establish remote revocation, even before exchange.
    fn abandon_pending(&mut self, guard: &mut Guard) -> Result<(), Failure> {
        self.access = None;
        self.attempt = None;
        guard.replace(Phase::SignedOut)?;
        self.status = AuthStatus::SignedOut;
        Ok(())
    }

    /// Exchange only a current pending callback. Validate authority before saving proof.
    /// `started_at` bounds access lifetime before blocking work; recheck the clock
    /// after that work before installing access.
    pub fn callback(
        &mut self,
        attempt: &Attempt,
        callback: Callback,
        started_at: i64,
        current: impl Fn() -> bool,
    ) -> Result<(), Failure> {
        if let Some(upgrade) = &attempt.upgrade {
            return self.complete_access_update(attempt, upgrade, callback, started_at, current);
        }
        let (mut guard, record) = self.read_state()?;
        if !current()
            || started_at >= attempt.expires_at
            || record.phase != Phase::Pending
            || record.epoch != attempt.epoch
            || self.attempt.as_ref().is_none_or(|pending| {
                pending.epoch != attempt.epoch || pending.generation != attempt.generation
            })
        {
            return Err(Failure::Cancelled);
        }
        self.attempt = None;
        let Callback::Code(code) = callback else {
            guard.replace(Phase::SignedOut)?;
            self.status = AuthStatus::Cancelled;
            return Ok(());
        };
        let config = self.config.as_ref().ok_or(Failure::Unavailable)?;
        let tokens = self.transport.exchange(
            config,
            &TokenRequest::AuthorizationCode {
                code: &code,
                code_verifier: &attempt.verifier,
            },
        )?;
        self.accept(&mut guard, record, tokens, None, started_at, current)
    }

    /// Exchange into a separate candidate. The old proof stays active until the
    /// candidate has passed remote checks, a secure write, and an epoch commit.
    fn complete_access_update(
        &mut self,
        attempt: &Attempt,
        upgrade: &AccessUpgrade,
        callback: Callback,
        started_at: i64,
        current: impl Fn() -> bool,
    ) -> Result<(), Failure> {
        if !current()
            || self.attempt.as_ref().is_none_or(|pending| {
                pending.epoch != attempt.epoch || pending.generation != attempt.generation
            })
        {
            return Err(Failure::Cancelled);
        }
        let preflight = self.read_state().and_then(|(guard, record)| {
            if started_at >= attempt.expires_at
                || record.phase != Phase::Active
                || record.epoch != attempt.epoch
            {
                return Err(Failure::Cancelled);
            }
            Ok((guard, record))
        });
        if !current() {
            return Err(Failure::Cancelled);
        }
        // The listener delivered its only callback after browser launch. Leave
        // no pending attempt on failure so the user can start another update.
        self.attempt = None;
        let (mut guard, record) = preflight?;
        let Callback::Code(code) = callback else {
            self.access_update = Some(AccessUpdateStatus::Denied);
            return Ok(());
        };
        // Until Desktop has a distinct proof to revoke, a verified callback
        // can fail locally without proving that Cloud did not create a grant.
        let (config, mut saved, prior_workspace, tokens) = (|| {
            let config = self.config.clone().ok_or(Failure::Unavailable)?;
            let saved = self
                .vault
                .read()?
                .and_then(|credential| credential.for_epoch(&record.epoch))
                .filter(|credential| self.owns_credential(credential))
                .ok_or(Failure::CredentialFailed)?;
            let prior = &saved.session;
            if prior.grant_id != upgrade.grant_id || prior.user.id != upgrade.account_id {
                return Err(Failure::Cancelled);
            }
            let prior_workspace = prior.workspace.id.clone();
            if !current() {
                return Err(Failure::Cancelled);
            }
            let tokens = self.transport.exchange(
                &config,
                &TokenRequest::AuthorizationCode {
                    code: &code,
                    code_verifier: &attempt.verifier,
                },
            )?;
            // A bad response must not make the old grant a cleanup target.
            if tokens.grant_id == upgrade.grant_id || tokens.refresh_token == saved.refresh_token {
                return Err(Failure::InvalidResponse);
            }
            Ok((config, saved, prior_workspace, tokens))
        })()?;
        let result = (|| {
            let (session, expires_at) =
                self.verify_tokens(&config, &tokens, started_at, &current)?;
            if session.user.id != upgrade.account_id
                || session.workspace.id != prior_workspace
                || auth::scope_names(&session.scope) != auth::scope_names(&upgrade.requested_scope)
            {
                return Err(Failure::InvalidResponse);
            }
            let replacement = Record {
                epoch: auth::random()?,
                phase: Phase::Active,
                version: 1,
            };
            saved.replacement = Some(ReplacementCredential {
                epoch: replacement.epoch.clone(),
                refresh_token: tokens.refresh_token.clone(),
                session: session.clone(),
            });
            if !current() || expires_at <= (self.clock)() {
                return Err(Failure::Cancelled);
            }
            // Even if this write reports an error after changing the entry,
            // restart still resolves the unchanged active epoch to the old proof.
            self.vault.write(Some(&saved))?;
            let verified = self
                .vault
                .read()?
                .filter(|credential| {
                    self.owns_credential(credential)
                        && credential.epoch == saved.epoch
                        && credential.refresh_token == saved.refresh_token
                })
                .and_then(|credential| credential.replacement)
                .is_some_and(|candidate| {
                    candidate.epoch == replacement.epoch
                        && candidate.refresh_token == tokens.refresh_token
                        && candidate.session.same_grant(&session)
                });
            if !verified {
                return Err(Failure::CredentialFailed);
            }
            if !current() || expires_at <= (self.clock)() {
                return Err(Failure::Cancelled);
            }
            Ok((session, expires_at, replacement))
        })();
        let (session, expires_at, replacement) = match result {
            Ok(value) => value,
            Err(error) => {
                self.revoke_access_update_grant(&config, &tokens.refresh_token);
                return Err(error);
            }
        };
        let committed = guard.write(&replacement);
        if committed.is_err() || !current() || expires_at <= (self.clock)() {
            // A rename can succeed before a directory sync fails. If rollback
            // also fails, keep both proofs and let refresh resolve the epoch.
            if let Err(error) = guard.write(&record) {
                self.access = None;
                return Err(error);
            }
            self.revoke_access_update_grant(&config, &tokens.refresh_token);
            committed?;
            return Err(Failure::Cancelled);
        }
        self.revoke_access_update_grant(&config, &saved.refresh_token);
        if let Some(committed) = saved.for_epoch(&replacement.epoch) {
            // The staged entry also restores this grant if compaction fails.
            let _ = self.vault.write(Some(&committed));
        }
        self.access = Some(Arc::new(Access {
            token: tokens.access_token,
            expires_at,
            epoch: replacement.epoch,
            session,
        }));
        self.status = AuthStatus::SignedIn;
        self.access_update = None;
        Ok(())
    }

    /// Do not use the detached slot here. Explicit sign-out may need that slot
    /// for the active grant as soon as the access update returns.
    fn revoke_access_update_grant(&self, config: &Config, proof: &str) {
        let _ = self.transport.revoke(config, proof);
    }

    /// Verify token authority with independent grant and Personal destination reads.
    fn verify_tokens(
        &self,
        config: &Config,
        tokens: &auth::Tokens,
        started_at: i64,
        current: &impl Fn() -> bool,
    ) -> Result<(Session, i64), Failure> {
        tokens
            .validate(config, started_at)
            .and_then(|()| {
                if started_at.saturating_add(tokens.expires_in as i64) <= (self.clock)() {
                    return Err(Failure::InvalidResponse);
                }
                self.transport.session(config, &tokens.access_token)
            })
            .and_then(|account| {
                if !tokens.matches_session(&account) {
                    return Err(Failure::InvalidResponse);
                }
                if !current() {
                    return Err(Failure::Cancelled);
                }
                let eligible = self.transport.workspaces(config, &tokens.access_token)?;
                let session = account.with_personal(personal_anchor(&eligible)?.clone())?;
                let checked_at = started_at.max((self.clock)());
                session.validate(config, checked_at)?;
                let expires_at = started_at
                    .saturating_add(tokens.expires_in as i64)
                    .min(session.expires_at)
                    .min(session.access_expires_at);
                if expires_at <= checked_at {
                    return Err(Failure::InvalidResponse);
                }
                Ok((session, expires_at))
            })
    }

    /// Accept only matching fixed grant authority. Fence every vault/state write;
    /// rejected or late tokens must take the logout-only cleanup path.
    fn accept(
        &mut self,
        guard: &mut Guard,
        mut record: Record,
        tokens: auth::Tokens,
        previous: Option<&Credential>,
        started_at: i64,
        current: impl Fn() -> bool,
    ) -> Result<(), Failure> {
        let config = self.config.clone().ok_or(Failure::Unavailable)?;
        let session = self
            .verify_tokens(&config, &tokens, started_at, &current)
            .and_then(|(session, expires_at)| {
                if previous.is_some_and(|previous| {
                    !previous.session.same_grant(&session)
                        || previous.refresh_token == tokens.refresh_token
                }) {
                    Err(Failure::InvalidResponse)
                } else {
                    Ok((session, expires_at))
                }
            });
        if !current() || session.is_err() {
            self.discard_tokens(guard, &config, &tokens, previous)?;
            return Err(if current() {
                Failure::ReauthRequired
            } else {
                Failure::Cancelled
            });
        }
        let (session, expires_at) = session?;
        let credential = Credential {
            version: 1,
            epoch: record.epoch.clone(),
            issuer: config.issuer.clone(),
            resource: config.resource.clone(),
            refresh_token: tokens.refresh_token.clone(),
            session: session.clone(),
            replacement: None,
        };
        if self.vault.write(Some(&credential)).is_err() {
            self.discard_tokens(guard, &config, &tokens, previous)?;
            return Err(Failure::CredentialFailed);
        }
        if !current() {
            self.discard_tokens(guard, &config, &tokens, previous)?;
            return Err(Failure::Cancelled);
        }
        record.phase = Phase::Active;
        let write_result = guard.write(&record);
        // Durable writes can outlast access or overlap account cancellation.
        let cancelled = !current();
        if write_result.is_err() || cancelled || expires_at <= (self.clock)() {
            self.discard_tokens(guard, &config, &tokens, previous)?;
            write_result?;
            return Err(if cancelled {
                Failure::Cancelled
            } else {
                Failure::ReauthRequired
            });
        }
        self.access = Some(Arc::new(Access {
            token: tokens.access_token,
            expires_at,
            epoch: record.epoch,
            session,
        }));
        self.status = AuthStatus::SignedIn;
        Ok(())
    }

    /// Close local access. Keep rejected proofs only in memory for revocation.
    fn discard_tokens(
        &mut self,
        guard: &mut Guard,
        config: &Config,
        tokens: &auth::Tokens,
        previous: Option<&Credential>,
    ) -> Result<(), Failure> {
        self.access = None;
        let mut proofs = Vec::new();
        if let Some(old) = previous.filter(|old| old.refresh_token != tokens.refresh_token) {
            proofs.push(old.refresh_token.clone());
        }
        proofs.push(tokens.refresh_token.clone());
        let closed = guard.replace(Phase::SignedOut);
        let removed = self.vault.write(None);
        self.revoke_in_background(RemoteLogout {
            config: config.clone(),
            proofs,
        });
        closed.map(|_| ()).or(removed)
    }

    /// Send captured proofs without holding the profile lock or changing local state.
    pub(super) fn revoke_in_background(
        &self,
        request: RemoteLogout,
    ) -> tauri::async_runtime::JoinHandle<()> {
        let transport = self.transport.clone();
        let admission = self.remote_logout.clone();
        let send = move |permit| {
            let _permit: tokio::sync::OwnedSemaphorePermit = permit;
            request.send(transport.as_ref());
        };
        if let Ok(permit) = admission.clone().try_acquire_owned() {
            return tauri::async_runtime::spawn_blocking(move || send(permit));
        }
        tauri::async_runtime::spawn(async move {
            if let Ok(permit) = admission.acquire_owned().await {
                let _ = tauri::async_runtime::spawn_blocking(move || send(permit)).await;
            }
        })
    }

    #[cfg(test)]
    pub(super) fn wait_remote_logout(&self) {
        tauri::async_runtime::block_on(async {
            let _permit = self.remote_logout.acquire().await.unwrap();
        });
    }

    fn owns_credential(&self, credential: &Credential) -> bool {
        self.config.as_ref().is_some_and(|config| {
            credential.version == 1
                && credential.issuer == config.issuer
                && credential.resource == config.resource
        })
    }

    /// Restore or rotate one fixed grant inside the worker. Persist uncertainty
    /// before exchange; never retry a predecessor after an uncertain response.
    pub fn refresh(&mut self, started_at: i64, current: impl Fn() -> bool) -> Result<(), Failure> {
        let Some(config) = self.config.clone() else {
            return Ok(());
        };
        if self.sign_out_marker_failed {
            return if self.status == AuthStatus::SignedOut {
                Ok(())
            } else {
                Err(Failure::CredentialFailed)
            };
        }
        let (mut guard, mut record) = self.read_state()?;
        let checked_at = started_at.max((self.clock)());
        if record.phase != Phase::Active {
            self.access = None;
            self.status = match record.phase {
                Phase::SignedOut => AuthStatus::SignedOut,
                Phase::ReauthRequired => AuthStatus::ReauthRequired,
                Phase::Pending
                    if self.attempt.as_ref().is_some_and(|attempt| {
                        attempt.epoch == record.epoch && attempt.expires_at > checked_at
                    }) =>
                {
                    AuthStatus::Waiting
                }
                Phase::Pending => return self.abandon_pending(&mut guard),
                Phase::Active => unreachable!(),
            };
            return Ok(());
        }
        if !current() {
            self.access = None;
            return Err(Failure::Cancelled);
        }
        if self.access.as_ref().is_some_and(|access| {
            access.epoch == record.epoch
                && access.expires_at > checked_at.saturating_add(30)
                && access.session.validate(&config, checked_at).is_ok()
                && !access.token.is_empty()
        }) {
            self.status = AuthStatus::SignedIn;
            return Ok(());
        }
        self.access = None;
        let Some(saved) = self.vault.read()? else {
            guard.replace(Phase::SignedOut)?;
            self.status = AuthStatus::SignedOut;
            return Ok(());
        };
        let credential = saved
            .for_epoch(&record.epoch)
            .ok_or(Failure::ReauthRequired)?;
        if credential.epoch != record.epoch
            || credential.issuer != config.issuer
            || credential.resource != config.resource
            || credential
                .session
                .validate_grant(&config, started_at.max((self.clock)()))
                .is_err()
        {
            return Err(Failure::ReauthRequired);
        }
        // After dispatch, a lost response can mean the refresh proof was consumed.
        record.phase = Phase::ReauthRequired;
        guard.write(&record)?;
        let tokens = match self.transport.exchange(
            &config,
            &TokenRequest::RefreshToken {
                refresh_token: &credential.refresh_token,
            },
        ) {
            Ok(tokens) => tokens,
            Err(Failure::OfflineBeforeSend) if current() => {
                record.phase = Phase::Active;
                guard.write(&record)?;
                // A cancelled generation cannot reopen a grant during the state write.
                if !current() {
                    record.phase = Phase::ReauthRequired;
                    guard.write(&record)?;
                    return Err(Failure::Cancelled);
                }
                return Err(Failure::Offline);
            }
            Err(_) if !current() => return Err(Failure::Cancelled),
            Err(_) => return Err(Failure::ReauthRequired),
        };
        self.accept(
            &mut guard,
            record,
            tokens,
            Some(&credential),
            started_at,
            current,
        )
    }

    /// Close local authority before returning any old proof for optional revocation.
    /// A durable closed marker permits retrying a failed keyring deletion.
    pub(super) fn sign_out(&mut self) -> Result<Option<RemoteLogout>, Failure> {
        self.access = None;
        self.attempt = None;
        self.access_update = None;
        self.sign_out_marker_failed = true;
        self.status = AuthStatus::CredentialFailed;
        let mut guard = self.state.lock()?;
        let previous = guard.read_for_sign_out()?;
        let closed = guard.replace(Phase::SignedOut);
        let mut logout = None;
        let removed = self.vault.read().and_then(|saved| {
            let Some(credential) = saved else {
                return Ok(());
            };
            if !self.owns_credential(&credential) {
                return Err(Failure::CredentialFailed);
            }
            // No other connection can write the slot while this engine holds the lock.
            if credential.epoch == previous.epoch
                || credential
                    .replacement
                    .as_ref()
                    .is_some_and(|candidate| candidate.epoch == previous.epoch)
            {
                logout = self
                    .config
                    .clone()
                    .map(|config| RemoteLogout::new(config, credential));
                self.vault.write(None)
            } else if previous.phase == Phase::SignedOut {
                // A repeated sign-out must never delete an unrelated generation.
                Ok(())
            } else {
                Err(Failure::CredentialFailed)
            }
        });
        self.sign_out_marker_failed = closed.is_err();
        if let Err(error) = closed.map(|_| ()).or(removed) {
            if let Some(proof) = logout {
                self.revoke_in_background(proof);
            }
            return Err(error);
        }
        self.status = AuthStatus::SignedOut;
        Ok(logout)
    }
}

/// The Personal adapter requires exactly one eligible Personal workspace.
fn personal_anchor(eligible: &[EligibleWorkspace]) -> Result<&Workspace, Failure> {
    let mut personal = eligible
        .iter()
        .filter(|entry| entry.workspace.kind == WorkspaceKind::Personal);
    let first = personal.next().ok_or(Failure::InvalidResponse)?;
    if personal.next().is_some() || first.membership_generation.is_some() {
        return Err(Failure::InvalidResponse);
    }
    Ok(&first.workspace)
}
