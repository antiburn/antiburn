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
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use tokio::sync::Semaphore;

/// A best-effort logout owns only old proofs and their original service.
pub(super) struct RemoteLogout {
    config: Config,
    proofs: Vec<String>,
}

impl RemoteLogout {
    fn new(config: Config, credential: &Credential) -> Self {
        Self {
            config,
            proofs: credential
                .replacement
                .as_ref()
                .filter(|other| is_obsolete(credential, other))
                .map(|other| other.refresh_token.clone())
                .into_iter()
                .chain(std::iter::once(credential.refresh_token.clone()))
                .collect(),
        }
    }

    /// Try every captured proof once. Return true only when Cloud confirms all.
    fn send(self, transport: &dyn Transport) -> bool {
        let mut confirmed = true;
        for proof in self.proofs {
            confirmed &= transport.revoke(&self.config, &proof).is_ok();
        }
        confirmed
    }
}

struct ClosedLogout {
    epoch: String,
    replacement_epoch: Option<String>,
    work: Option<tauri::async_runtime::JoinHandle<()>>,
}

impl ClosedLogout {
    fn matches(&self, saved: &Credential) -> bool {
        self.epoch == saved.epoch
            && self.replacement_epoch.as_deref()
                == saved.replacement.as_ref().map(|other| other.epoch.as_str())
    }
}

struct Access {
    token: String,
    expires_at: i64,
    epoch: String,
    session: Session,
}

/// Keep a bounded retry delay and reuse the rotated access proof while it is fresh.
/// The vault already holds the successor. This state never grants request authority.
struct RefreshRetry {
    epoch: String,
    at: i64,
    delay: i64,
    verification: Option<RefreshVerification>,
}

const MAX_REFRESH_RETRY_SECONDS: i64 = 30;

struct RefreshVerification {
    tokens: auth::Tokens,
    lifetime: AccessLifetime,
}

/// Track the earliest known bearer deadline even if a later read fails.
struct AccessLifetime {
    started_at: i64,
    expires_at: i64,
}

impl AccessLifetime {
    fn new(started_at: i64, tokens: &auth::Tokens) -> Self {
        Self {
            started_at,
            expires_at: started_at.saturating_add_unsigned(tokens.expires_in),
        }
    }
}

/// In-flight HTTP authority. Only the engine can accept or invalidate its result.
pub(super) struct AccessRequest {
    config: Config,
    access: Arc<Access>,
    generation: u64,
    revision: u64,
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

    /// Recheck the exact destination and Team membership for this access proof.
    fn verify_capture_workspace(
        &self,
        read_workspaces: impl FnOnce() -> Result<Vec<EligibleWorkspace>, Failure>,
        destination_id: &str,
        membership_generation: Option<&str>,
    ) -> Result<(), antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        if let Some(generation) = membership_generation {
            let eligible = read_workspaces().map_err(|error| match error {
                Failure::Offline | Failure::OfflineBeforeSend => TransportError::Offline,
                _ => TransportError::Unauthorized,
            })?;
            if !eligible.iter().any(|entry| {
                entry.workspace.kind == WorkspaceKind::Team
                    && entry.workspace.id == destination_id
                    && entry.membership_generation.as_deref() == Some(generation)
            }) {
                return Err(TransportError::Unauthorized);
            }
        } else if self.access.session.workspace.id != destination_id {
            return Err(TransportError::Unauthorized);
        }
        Ok(())
    }
}

/// Authorize sync requests using either an exclusively owned engine or shared
/// account state. Callers must pass their account and content generation checks.
pub(super) trait RequestAuthority {
    fn expected_generation(&self) -> u64;

    /// Supply the app for passive workspace and transfer observations.
    fn session_sync_app(&self) -> Option<&tauri::AppHandle> {
        None
    }

    fn with_engine<T>(&self, operation: impl FnOnce(&Engine) -> T) -> Result<T, Failure>;
    fn with_engine_mut<T>(
        &mut self,
        operation: impl FnOnce(&mut Engine) -> T,
    ) -> Result<T, Failure>;

    /// Fetch eligible destinations without exposing the bearer. A current 401
    /// clears cached access and leaves the saved grant available for refresh.
    fn eligible_workspaces(
        &mut self,
        binding: &super::DestinationBinding,
        account_current: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
    ) -> Result<Vec<EligibleWorkspace>, Failure> {
        self.eligible_workspaces_with_revision(binding, account_current, current)
            .map(|(workspaces, _)| workspaces)
    }

    /// Return the access revision that verified the list. An editor can then
    /// reject results from a bearer that changed before it publishes the list.
    fn eligible_workspaces_with_revision(
        &mut self,
        binding: &super::DestinationBinding,
        account_current: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
    ) -> Result<(Vec<EligibleWorkspace>, u64), Failure> {
        let generation = self.expected_generation();
        let (request, transport) = self.with_engine_mut(|engine| {
            if engine.generation != generation {
                return Err(Failure::Cancelled);
            }
            engine.workspace_request(binding, account_current, current)
        })??;
        let observation = super::session_sync::begin_workspace_check();
        let result = request.workspaces(transport.as_ref(), &|| {
            current()
                && self
                    .with_engine(|engine| engine.request_current(&request))
                    .unwrap_or(false)
        });
        let result =
            self.with_engine_mut(|engine| engine.finish_workspaces(&request, current, result))?;
        self.observe_workspaces(&request.access.session, observation, &result, current);
        result.map(|workspaces| (workspaces, request.revision))
    }

    /// Retain validated workspace-list evidence for local display.
    fn observe_workspaces(
        &self,
        principal: &Session,
        check: u64,
        result: &Result<Vec<EligibleWorkspace>, Failure>,
        current: &dyn Fn() -> bool,
    ) {
        if let Some(app) = self.session_sync_app() {
            super::session_sync::record_workspace_access(
                app,
                self.expected_generation(),
                principal,
                check,
                result,
                current,
            );
        }
    }

    /// Retain the validated Team list used for the worker's authority check.
    fn capture_workspaces(
        &mut self,
        request: &AccessRequest,
        transport: &dyn Transport,
        current: &dyn Fn() -> bool,
    ) -> Result<Vec<EligibleWorkspace>, Failure> {
        let check = super::session_sync::begin_workspace_check();
        let result = request.workspaces(transport, &|| {
            current()
                && self
                    .with_engine(|engine| engine.request_current(request))
                    .unwrap_or(false)
        });
        if current() {
            self.observe_workspaces(&request.access.session, check, &result, current);
            if matches!(result, Err(Failure::ReauthRequired)) {
                self.with_engine_mut(|engine| {
                    if current() {
                        engine.reject_bearer(request.generation, &request.access.token);
                    }
                })?;
            }
        }
        result
    }

    /// Check upload capability for the exact account and destination.
    /// A 403 does not invalidate cached account access.
    fn capture_request(
        &mut self,
        account_id: &str,
        destination: (&str, Option<&str>),
        resource_origin: &str,
        authority: (&dyn Fn() -> bool, &dyn Fn() -> bool),
        expected_revision: Option<u64>,
    ) -> Result<super::upload::ApiResponse, antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        let (account_current, current) = authority;
        let generation = self.expected_generation();
        let (request, transport) = self
            .with_engine_mut(|engine| {
                if engine.generation != generation {
                    return Err(TransportError::Unauthorized);
                }
                engine.capture_access(
                    account_id,
                    resource_origin,
                    account_current,
                    current,
                    expected_revision,
                )
            })
            .map_err(|_| TransportError::Unauthorized)??;
        request.verify_capture_workspace(
            || {
                self.capture_workspaces(&request, transport.as_ref(), &|| {
                    account_current() && current()
                })
            },
            destination.0,
            destination.1,
        )?;
        let live = || {
            account_current()
                && current()
                && self
                    .with_engine(|engine| engine.request_current(&request))
                    .unwrap_or(false)
        };
        let response = super::upload::api_request(&request.config, &request.access.token, || {
            if live() {
                Ok(())
            } else {
                Err(TransportError::Unauthorized)
            }
        })?;
        self.with_engine_mut(|engine| engine.finish_capture_request(&request, current, response))
            .map_err(|_| TransportError::Unauthorized)?
    }
}

/// Account authority shared between bounded workers. The mutex covers local
/// auth operations and serialized credential rotation.
pub(super) struct SharedEngine<'a> {
    engine: &'a Mutex<Engine>,
    generation: u64,
    session_sync_app: Option<&'a tauri::AppHandle>,
}

impl<'a> SharedEngine<'a> {
    pub(super) fn new(engine: &'a Mutex<Engine>, generation: u64) -> Self {
        Self {
            engine,
            generation,
            session_sync_app: None,
        }
    }

    /// Connect passive workspace and transfer evidence to Sessions.
    pub(super) fn with_session_sync_app(mut self, app: &'a tauri::AppHandle) -> Self {
        self.session_sync_app = Some(app);
        self
    }

    /// Lend the standalone worker a token for the original account and
    /// workspace. Do not hold the engine lock during the Team lookup.
    pub(super) fn capture_token(
        &mut self,
        delivery: &antiburn_cloud_sync::queue::Delivery,
        account_current: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
    ) -> Result<String, antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        let generation = self.generation;
        let (request, transport) = self
            .with_engine_mut(|engine| {
                if engine.generation != generation
                    || engine.config.as_ref().map(|config| config.issuer.as_str())
                        != Some(delivery.service.issuer.as_str())
                {
                    return Err(TransportError::Unauthorized);
                }
                engine.capture_access(
                    &delivery.identity.account_id,
                    &delivery.service.resource,
                    account_current,
                    current,
                    None,
                )
            })
            .map_err(|_| TransportError::Unauthorized)??;
        request.verify_capture_workspace(
            || self.capture_workspaces(&request, transport.as_ref(), current),
            &delivery.identity.destination_id,
            delivery.membership_generation.as_deref(),
        )?;
        let live = || {
            current()
                && self
                    .with_engine(|engine| engine.request_current(&request))
                    .unwrap_or(false)
        };
        if !live() {
            return Err(TransportError::Unauthorized);
        }
        Ok(request.access.token.clone())
    }
}

impl RequestAuthority for SharedEngine<'_> {
    fn expected_generation(&self) -> u64 {
        self.generation
    }

    fn session_sync_app(&self) -> Option<&tauri::AppHandle> {
        self.session_sync_app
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

#[cfg(any(unix, windows))]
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
    auth_requests: Arc<Semaphore>,
    obsolete_revocation: Option<(String, Arc<AtomicBool>)>,
    pub state: StateStore,
    pub attempt: Option<Attempt>,
    pub(super) access_update: Option<AccessUpdateStatus>,
    access: Option<Arc<Access>>,
    access_revision: u64,
    access_observer: Option<Box<dyn Fn() + Send>>,
    refresh_retry: Option<RefreshRetry>,
    offline_receipt_principal: Option<(u64, Session)>,
    clock: Box<dyn Fn() -> i64 + Send>,
    pub status: AuthStatus,
    pub generation: u64,
    sign_out_marker_failed: bool,
    reclaimed_epoch: Option<String>,
    closed_logout: Option<ClosedLogout>,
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
            obsolete_revocation: None,
            auth_requests: Arc::new(Semaphore::new(4)),
            remote_logout: Arc::new(Semaphore::new(1)),
            state,
            attempt: None,
            access_update: None,
            access: None,
            access_revision: 0,
            access_observer: None,
            refresh_retry: None,
            offline_receipt_principal: None,
            clock: Box::new(super::now),
            status: AuthStatus::Idle,
            generation: 0,
            sign_out_marker_failed: false,
            reclaimed_epoch: None,
            closed_logout: None,
        }
    }

    /// Notify the desktop when verified access changes. The observer must not
    /// acquire the engine lock or wait for another Cloud request.
    pub(super) fn with_access_observer(mut self, observe: impl Fn() + Send + 'static) -> Self {
        self.access_observer = Some(Box::new(observe));
        self
    }

    /// Identify the verified access token without exposing it.
    pub(super) fn access_revision(&self) -> u64 {
        self.access_revision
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

    /// Identify a saved connection that can reconnect without browser approval.
    pub(super) fn reconnecting(&self) -> bool {
        self.refresh_retry.is_some()
            || (self.status == AuthStatus::SignedIn && self.session().is_none())
    }

    /// Restore on startup and retry temporary storage or connection failures.
    pub(super) fn needs_refresh(&self) -> bool {
        !self.sign_out_marker_failed
            && (self.reconnecting()
                || matches!(
                    self.status,
                    AuthStatus::Idle | AuthStatus::CredentialFailed | AuthStatus::Unavailable
                ))
    }

    /// Invalidate only the bearer that received a Cloud API 401. A late reply
    /// cannot clear a newer access token or revoke the stored grant.
    pub(super) fn reject_bearer(&mut self, generation: u64, bearer: &str) {
        if self.generation == generation
            && self
                .access
                .as_ref()
                .is_some_and(|access| access.token == bearer)
        {
            self.access = None;
        }
    }

    /// Identify a current sign-in for receipt display. A retry-safe offline
    /// refresh can establish this binding even when no token is available.
    pub(super) fn session_receipt_principal(&self) -> Option<&Session> {
        if self.status == AuthStatus::SignedIn
            && let Some(session) = self.session()
        {
            return Some(session);
        }
        let (generation, session) = self.offline_receipt_principal.as_ref()?;
        let config = self.config.as_ref()?;
        (*generation == self.generation
            && matches!(self.status, AuthStatus::Offline | AuthStatus::SignedIn)
            && session.validate_grant(config, (self.clock)()).is_ok())
        .then_some(session)
    }

    /// Return the configured canonical API origin, not access authority.
    pub(super) fn resource_origin(&self) -> Option<&str> {
        self.config.as_ref().map(|config| config.resource.as_str())
    }

    fn workspace_request(
        &mut self,
        binding: &super::DestinationBinding,
        account_current: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
    ) -> Result<(AccessRequest, Arc<dyn Transport>), Failure> {
        if !current() {
            return Err(Failure::Cancelled);
        }
        self.refresh((self.clock)(), account_current)?;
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
            revision: self.access_revision,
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
        account_id: &str,
        resource_origin: &str,
        account_current: &dyn Fn() -> bool,
        current: &dyn Fn() -> bool,
        expected_revision: Option<u64>,
    ) -> Result<(AccessRequest, Arc<dyn Transport>), antiburn_cloud_capture::TransportError> {
        use antiburn_cloud_capture::TransportError;
        if !account_current() || !current() || self.resource_origin() != Some(resource_origin) {
            return Err(TransportError::Unauthorized);
        }
        if let Some(revision) = expected_revision {
            // A compound check must use the bearer that verified its workspace list.
            if revision != self.access_revision {
                return Err(TransportError::Unauthorized);
            }
        } else {
            // A later delivery policy change stops the upload without cancelling
            // the account's rotation.
            self.refresh((self.clock)(), account_current)
                .map_err(|failure| match failure {
                    Failure::Offline | Failure::OfflineBeforeSend => TransportError::Offline,
                    _ => TransportError::Unauthorized,
                })?;
        }
        let request = self
            .access_request()
            .map_err(|_| TransportError::Unauthorized)?;
        let access = &request.access;
        if !current()
            || access.session.user.id != account_id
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
            self.refresh_retry = None;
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
        self.refresh_retry = None;
        let mut saved = self.vault.read()?;
        if saved
            .as_ref()
            .is_some_and(|saved| !self.owns_credential(saved))
        {
            return Err(Failure::CredentialFailed);
        }
        let listener = Listener::bind()?;
        if let Some(old) = saved.as_mut().filter(|old| old.replacement.is_some()) {
            select_logout_credential(&record, old);
            if !old.logout_only {
                old.logout_only = true;
                self.vault.write(Some(old))?;
            }
            self.schedule_saved_logout(old, &config);
        }
        let record = guard.replace(Phase::Pending)?;
        if let Some(old) = saved.filter(|old| !old.logout_only) {
            // The new generation cannot use this proof. A successful approval replaces it.
            let _ = self.vault.write(None);
            self.revoke_in_background(RemoteLogout::new(config.clone(), &old));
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
        let requested_scope = scope.into_iter().collect::<Vec<_>>().join(" ");
        auth::scope_names(&requested_scope).ok_or(Failure::InvalidResponse)?;
        let upgrade = AccessUpgrade {
            grant_id: session.grant_id.clone(),
            account_id: session.user.id.clone(),
            requested_scope,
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
        self.abandon_pending(&mut guard, &record)?;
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
                self.abandon_pending(&mut guard, &record)?;
                self.status = AuthStatus::Cancelled;
                return Ok(());
            }
        }
        if self.access.is_none() && generation > 0 {
            self.status = AuthStatus::Cancelled;
        }
        Ok(())
    }

    /// A crash after the vault write can leave a proof for this pending generation.
    fn abandon_pending(&mut self, guard: &mut Guard, pending: &Record) -> Result<(), Failure> {
        self.access = None;
        self.attempt = None;
        let closed = pending.closed()?;
        guard.write(&closed)?;
        self.reclaim_closed(closed);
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
            self.abandon_pending(&mut guard, &record)?;
            self.status = AuthStatus::Cancelled;
            return Ok(());
        };
        let config = self.config.as_ref().ok_or(Failure::Unavailable)?;
        let saved = self
            .vault
            .read()?
            .filter(|old| old.logout_only && self.owns_credential(old));
        let tokens = self.exchange_code(config, code, attempt.verifier.clone(), None, &current)?;
        self.accept(
            &mut guard,
            record,
            tokens,
            saved.as_ref(),
            started_at,
            current,
        )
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
            // The slot can hold only one other proof. An unsuccessful cleanup
            // must leave that proof available for retry.
            if let Some(other) = saved.replacement.as_ref()
                && is_obsolete(&saved, other)
                && !self
                    .obsolete_revocation
                    .as_ref()
                    .is_some_and(|(epoch, confirmed)| {
                        epoch == &other.epoch && confirmed.load(Ordering::Acquire)
                    })
            {
                let origin = config.clone();
                let proof = other.refresh_token.clone();
                self.auth_request(
                    &current,
                    move |transport| transport.revoke(&origin, &proof),
                    |_, ()| {},
                )?;
                self.obsolete_revocation =
                    Some((other.epoch.clone(), Arc::new(AtomicBool::new(true))));
            }
            let tokens = self.exchange_code(
                &config,
                code,
                attempt.verifier.clone(),
                Some((&upgrade.grant_id, &saved.refresh_token)),
                &current,
            )?;
            // A bad response must not make the old grant a cleanup target.
            if tokens.grant_id == upgrade.grant_id || tokens.refresh_token == saved.refresh_token {
                return Err(Failure::InvalidResponse);
            }
            Ok((config, saved, prior_workspace, tokens))
        })()?;
        let result = (|| {
            let (session, expires_at) = self.verify_tokens(
                &config,
                &tokens,
                &mut AccessLifetime::new(started_at, &tokens),
                &current,
            )?;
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
        self.track_obsolete_grant(&config, &saved.epoch, &saved.refresh_token);
        self.install_access(tokens.access_token, expires_at, replacement.epoch, session);
        self.access_update = None;
        Ok(())
    }

    fn revoke_access_update_grant(
        &self,
        config: &Config,
        proof: &str,
    ) -> tauri::async_runtime::JoinHandle<()> {
        self.revoke_in_background(RemoteLogout {
            config: config.clone(),
            proofs: vec![proof.into()],
        })
    }

    /// Keep the proof through rotation until Cloud confirms revocation.
    /// A restart or a new access update can retry unsuccessful cleanup.
    fn track_obsolete_grant(&mut self, config: &Config, epoch: &str, proof: &str) -> bool {
        if let Some((previous, confirmed)) = &self.obsolete_revocation
            && previous == epoch
        {
            return confirmed.load(Ordering::Acquire);
        }
        let confirmed = Arc::new(AtomicBool::new(false));
        self.submit_logout(
            RemoteLogout {
                config: config.clone(),
                proofs: vec![proof.into()],
            },
            Some(Arc::clone(&confirmed)),
        );
        self.obsolete_revocation = Some((epoch.to_owned(), confirmed));
        false
    }

    /// Wait for the reply only while the caller still owns its generation. A late
    /// exchange transfers its proof directly to the request worker for revocation.
    fn auth_request<T: Send + 'static>(
        &self,
        current: &impl Fn() -> bool,
        request: impl FnOnce(&dyn Transport) -> Result<T, Failure> + Send + 'static,
        abandoned: impl FnOnce(&dyn Transport, T) + Send + 'static,
    ) -> Result<T, Failure> {
        use std::sync::mpsc::{RecvTimeoutError, sync_channel};
        let permit = self
            .auth_requests
            .clone()
            .try_acquire_owned()
            .map_err(|_| Failure::OfflineBeforeSend)?;
        let transport = self.transport.clone();
        if !current() {
            return Err(Failure::Cancelled);
        }
        let (sender, receiver) = sync_channel(0);
        tauri::async_runtime::spawn_blocking(move || {
            let result = request(transport.as_ref());
            if let Err(std::sync::mpsc::SendError((Ok(value), _permit))) =
                sender.send((result, permit))
            {
                abandoned(transport.as_ref(), value);
            }
        });
        loop {
            match receiver.recv_timeout(std::time::Duration::from_millis(25)) {
                // Release the exchange permit before the next verification request.
                Ok((result, _permit)) => return result,
                Err(RecvTimeoutError::Timeout) if current() => (),
                Err(RecvTimeoutError::Timeout) => return Err(Failure::Cancelled),
                Err(RecvTimeoutError::Disconnected) => return Err(Failure::Unavailable),
            }
        }
    }

    fn exchange_code(
        &self,
        config: &Config,
        code: String,
        verifier: String,
        prior: Option<(&str, &str)>,
        current: &impl Fn() -> bool,
    ) -> Result<auth::Tokens, Failure> {
        self.exchange(
            config,
            move |transport, origin| {
                transport.exchange(
                    origin,
                    &TokenRequest::AuthorizationCode {
                        code: &code,
                        code_verifier: &verifier,
                    },
                )
            },
            prior,
            current,
        )
    }

    fn exchange(
        &self,
        config: &Config,
        request: impl FnOnce(&dyn Transport, &Config) -> Result<auth::Tokens, Failure> + Send + 'static,
        prior: Option<(&str, &str)>,
        current: &impl Fn() -> bool,
    ) -> Result<auth::Tokens, Failure> {
        let origin = config.clone();
        let cleanup = config.clone();
        let prior = prior.map(|(id, proof)| (id.to_owned(), proof.to_owned()));
        self.auth_request(
            current,
            move |transport| request(transport, &origin),
            move |transport, tokens| {
                if !prior.is_some_and(|(id, proof)| {
                    id == tokens.grant_id || proof == tokens.refresh_token
                }) {
                    let _ = transport.revoke(&cleanup, &tokens.refresh_token);
                }
            },
        )
    }

    /// Verify token authority with independent grant and Personal destination reads.
    fn verify_tokens(
        &self,
        config: &Config,
        tokens: &auth::Tokens,
        lifetime: &mut AccessLifetime,
        current: &impl Fn() -> bool,
    ) -> Result<(Session, i64), Failure> {
        tokens
            .validate(config, lifetime.started_at)
            .and_then(|()| {
                lifetime.expires_at = lifetime.expires_at.min(tokens.grant_deadline()?);
                if lifetime.expires_at <= (self.clock)() {
                    return Err(Failure::Offline);
                }
                if !current() {
                    return Err(Failure::Cancelled);
                }
                let config = config.clone();
                let access = tokens.access_token.clone();
                self.auth_request(
                    current,
                    move |transport| transport.session(&config, &access),
                    |_, _| {},
                )
                .inspect_err(|failure| {
                    tracing::debug!(
                        stage = "account_session",
                        ?failure,
                        "Cloud verification failed"
                    );
                })
            })
            .and_then(|account| {
                if !tokens.matches_session(&account) {
                    return Err(Failure::InvalidResponse);
                }
                lifetime.expires_at = lifetime
                    .expires_at
                    .min(account.bearer_deadline(lifetime.started_at)?);
                if !current() {
                    return Err(Failure::Cancelled);
                }
                if lifetime.expires_at <= (self.clock)() {
                    return Err(Failure::Offline);
                }
                let origin = config.clone();
                let access = tokens.access_token.clone();
                let eligible = self
                    .auth_request(
                        current,
                        move |transport| transport.workspaces(&origin, &access),
                        |_, _| {},
                    )
                    .inspect_err(|failure| {
                        tracing::debug!(
                            stage = "workspaces",
                            ?failure,
                            "Cloud verification failed"
                        );
                    })?;
                let session = account.with_personal(personal_anchor(&eligible)?.clone())?;
                let checked_at = lifetime.started_at.max((self.clock)());
                session.validate_grant(config, checked_at)?;
                if lifetime.expires_at <= checked_at {
                    return Err(Failure::Offline);
                }
                Ok((session, lifetime.expires_at))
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
        let session = self.verify_tokens(
            &config,
            &tokens,
            &mut AccessLifetime::new(started_at, &tokens),
            &current,
        );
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
            replacement: previous
                .filter(|old| !old.logout_only || !self.saved_logout_finished(old))
                .and_then(|old| old.replacement.clone()),
            logout_only: false,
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
        self.install_access(tokens.access_token, expires_at, record.epoch, session);
        Ok(())
    }

    fn install_access(&mut self, token: String, expires_at: i64, epoch: String, session: Session) {
        self.access_revision += 1;
        self.access = Some(Arc::new(Access {
            token,
            expires_at,
            epoch,
            session,
        }));
        self.refresh_retry = None;
        self.status = AuthStatus::SignedIn;
        if let Some(observe) = &self.access_observer {
            observe();
        }
    }

    /// Close local access without waiting for the network. A saved pair stays
    /// in the vault until the logout worker has tried the staged proof.
    fn discard_tokens(
        &mut self,
        guard: &mut Guard,
        config: &Config,
        tokens: &auth::Tokens,
        previous: Option<&Credential>,
    ) -> Result<(), Failure> {
        self.access = None;
        self.refresh_retry = None;
        let mut proofs = Vec::new();
        if let Some(old) = previous.filter(|old| old.refresh_token != tokens.refresh_token) {
            proofs.push(old.refresh_token.clone());
        }
        proofs.push(tokens.refresh_token.clone());
        let closed = guard
            .read_for_sign_out()
            .and_then(|record| record.closed())
            .and_then(|closed| guard.write(&closed));
        if let Some(old) = previous.filter(|old| old.replacement.is_some()) {
            let closed = closed.or_else(|_| self.save_logout_only(old));
            self.schedule_saved_logout(old, config);
            proofs.retain(|proof| {
                proof != &old.refresh_token
                    && old
                        .replacement
                        .as_ref()
                        .is_none_or(|other| &other.refresh_token != proof)
            });
            if !proofs.is_empty() {
                self.revoke_in_background(RemoteLogout {
                    config: config.clone(),
                    proofs,
                });
            }
            return closed;
        }
        let removed = self.vault.write(None);
        self.revoke_in_background(RemoteLogout {
            config: config.clone(),
            proofs,
        });
        closed.or(removed)
    }

    /// Send captured proofs without holding the profile lock or changing local state.
    pub(super) fn revoke_in_background(
        &self,
        request: RemoteLogout,
    ) -> tauri::async_runtime::JoinHandle<()> {
        self.submit_logout(request, None)
    }

    fn submit_logout(
        &self,
        request: RemoteLogout,
        confirmation: Option<Arc<AtomicBool>>,
    ) -> tauri::async_runtime::JoinHandle<()> {
        let transport = self.transport.clone();
        let admission = self.remote_logout.clone();
        let send = move |permit| {
            let _permit: tokio::sync::OwnedSemaphorePermit = permit;
            let confirmed = request.send(transport.as_ref());
            if let Some(confirmation) = confirmation {
                confirmation.store(confirmed, Ordering::Release);
            }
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

    #[cfg(test)]
    pub(super) fn pause_remote_logout(&self) -> tokio::sync::OwnedSemaphorePermit {
        self.remote_logout.clone().try_acquire_owned().unwrap()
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
        let result = self.refresh_grant(started_at, &current);
        if matches!(result, Err(Failure::ReauthRequired | Failure::Cancelled)) {
            self.refresh_retry = None;
        }
        if let Err(failure) = result
            && current()
        {
            self.status = failure.into();
        }
        result
    }

    /// An explicit status check can retry now, subject to the same credential
    /// and account checks as an automatic refresh.
    pub(super) fn retry_refresh(
        &mut self,
        started_at: i64,
        current: impl Fn() -> bool,
    ) -> Result<(), Failure> {
        if current()
            && let Some(retry) = &mut self.refresh_retry
        {
            retry.at = started_at;
        }
        self.refresh(started_at, current)
    }

    fn refresh_grant(
        &mut self,
        started_at: i64,
        current: &impl Fn() -> bool,
    ) -> Result<(), Failure> {
        self.offline_receipt_principal = None;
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
        let (mut guard, record) = self.read_state()?;
        let checked_at = started_at.max((self.clock)());
        if record.phase != Phase::Active {
            self.access = None;
            self.refresh_retry = None;
            self.status = match record.phase {
                Phase::SignedOut => {
                    self.reclaim_closed(record);
                    AuthStatus::SignedOut
                }
                Phase::ReauthRequired => {
                    if let Ok(Some(saved)) = self.vault.read()
                        && self.owns_credential(&saved)
                    {
                        if saved.logout_only {
                            return self.finish_logout_only(&mut guard, &record, &saved, &config);
                        }
                        // A crash can interrupt refresh before the queued
                        // cleanup starts. The committed proof stays fenced.
                        if let Some(saved) = saved.for_epoch(&record.epoch)
                            && let Some(other) = &saved.replacement
                            && is_obsolete(&saved, other)
                        {
                            self.track_obsolete_grant(&config, &other.epoch, &other.refresh_token);
                        }
                    }
                    AuthStatus::ReauthRequired
                }
                Phase::Pending
                    if self.attempt.as_ref().is_some_and(|attempt| {
                        attempt.epoch == record.epoch && attempt.expires_at > checked_at
                    }) =>
                {
                    AuthStatus::Waiting
                }
                Phase::Pending => return self.abandon_pending(&mut guard, &record),
                Phase::Active => unreachable!(),
            };
            return Ok(());
        }
        if !current() {
            self.access = None;
            self.refresh_retry = None;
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
            self.refresh_retry = None;
            self.status = AuthStatus::SignedOut;
            return Ok(());
        };
        if !self.owns_credential(&saved) {
            return Err(Failure::ReauthRequired);
        }
        if saved.logout_only {
            return self.finish_logout_only(&mut guard, &record, &saved, &config);
        }
        let mut credential = saved
            .for_epoch(&record.epoch)
            .ok_or(Failure::ReauthRequired)?;
        credential.replacement = credential.replacement.take().filter(|other| {
            is_obsolete(&credential, other)
                && !self.track_obsolete_grant(&config, &other.epoch, &other.refresh_token)
        });
        if credential
            .session
            .validate_grant(&config, started_at.max((self.clock)()))
            .is_err()
        {
            return Err(Failure::ReauthRequired);
        }
        if let Some(retry) = &mut self.refresh_retry {
            if retry.epoch != record.epoch {
                self.refresh_retry = None;
            } else if retry.at > checked_at
                && retry.at <= checked_at.saturating_add(MAX_REFRESH_RETRY_SECONDS)
            {
                self.offline_receipt_principal = Some((self.generation, credential.session));
                return Err(Failure::Offline);
            } else if let Some(verification) = retry.verification.take()
                && verification.lifetime.expires_at > checked_at
                && verification.tokens.refresh_token == credential.refresh_token
            {
                return self.verify_refresh(
                    &mut guard,
                    &config,
                    &credential,
                    verification,
                    checked_at,
                    current,
                );
            }
        }
        let started_at = started_at.max((self.clock)());
        self.rotate_refresh(
            &mut guard,
            record,
            &config,
            &credential,
            started_at,
            current,
        )
    }

    /// Commit a matching successor before the independent reads. A restart can
    /// restore the saved grant only through another verified rotation.
    fn rotate_refresh(
        &mut self,
        guard: &mut Guard,
        mut record: Record,
        config: &Config,
        credential: &Credential,
        started_at: i64,
        current: &impl Fn() -> bool,
    ) -> Result<(), Failure> {
        // After dispatch, a lost response can mean the refresh proof was consumed.
        record.phase = Phase::ReauthRequired;
        guard.write(&record)?;
        let refresh = credential.refresh_token.clone();
        let tokens = match self.exchange(
            config,
            move |transport, origin| {
                transport.exchange(
                    origin,
                    &TokenRequest::RefreshToken {
                        refresh_token: &refresh,
                    },
                )
            },
            None,
            current,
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
                tracing::debug!(
                    stage = "token_exchange",
                    failure = "before_send",
                    "Cloud refresh deferred"
                );
                return Err(self.defer_refresh(credential, None, started_at));
            }
            Err(_) if !current() => return Err(Failure::Cancelled),
            Err(failure) => {
                tracing::warn!(
                    stage = "token_exchange",
                    ?failure,
                    "Cloud refresh requires sign-in"
                );
                return Err(Failure::ReauthRequired);
            }
        };
        let verification = RefreshVerification {
            lifetime: AccessLifetime::new(started_at, &tokens),
            tokens,
        };
        let tokens = &verification.tokens;
        let now = started_at.max((self.clock)());
        if !current()
            || tokens.validate(config, now).is_err()
            || !tokens.matches_grant(&credential.session)
            || tokens.refresh_token == credential.refresh_token
        {
            return self.reject_refresh(guard, config, tokens, credential, current);
        }

        // Save the successor with the last verified binding before the read-only
        // checks. Restart can rotate the successor, but cannot use unverified access.
        let successor = Credential {
            refresh_token: tokens.refresh_token.clone(),
            ..credential.clone()
        };
        if self.vault.write(Some(&successor)).is_err() {
            tracing::warn!(
                stage = "save_credential",
                "Cloud refresh could not save the credential"
            );
            self.discard_tokens(guard, config, tokens, Some(credential))?;
            return Err(Failure::CredentialFailed);
        }
        record.phase = Phase::Active;
        if !current() {
            return self.reject_refresh(guard, config, tokens, credential, current);
        }
        if let Err(failure) = guard.write(&record) {
            tracing::warn!(
                stage = "save_state",
                ?failure,
                "Cloud refresh could not save auth state"
            );
            self.discard_tokens(guard, config, tokens, Some(credential))?;
            return Err(failure);
        }
        self.verify_refresh(guard, config, &successor, verification, started_at, current)
    }

    /// Retry read-only checks on demand. Bound the request rate without holding a
    /// worker or the engine lock between attempts.
    fn defer_refresh(
        &mut self,
        credential: &Credential,
        verification: Option<RefreshVerification>,
        checked_at: i64,
    ) -> Failure {
        let delay = self
            .refresh_retry
            .as_ref()
            .map_or(1, |retry| (retry.delay * 2).min(MAX_REFRESH_RETRY_SECONDS));
        self.refresh_retry = Some(RefreshRetry {
            epoch: credential.epoch.clone(),
            at: checked_at.max((self.clock)()).saturating_add(delay),
            delay,
            verification,
        });
        self.offline_receipt_principal = Some((self.generation, credential.session.clone()));
        Failure::Offline
    }

    fn verify_refresh(
        &mut self,
        guard: &mut Guard,
        config: &Config,
        successor: &Credential,
        mut verification: RefreshVerification,
        checked_at: i64,
        current: &impl Fn() -> bool,
    ) -> Result<(), Failure> {
        let tokens = &verification.tokens;
        if !current() {
            return self.reject_refresh(guard, config, tokens, successor, current);
        }
        let verified = self.verify_tokens(config, tokens, &mut verification.lifetime, current);
        let expired_bearer = verification.lifetime.expires_at <= (self.clock)();
        match verified {
            Ok((session, expires_at)) if current() && successor.session.same_grant(&session) => {
                self.install_access(
                    verification.tokens.access_token,
                    expires_at,
                    successor.epoch.clone(),
                    session,
                );
                Ok(())
            }
            Err(Failure::Offline | Failure::OfflineBeforeSend) if current() => {
                Err(self.defer_refresh(successor, Some(verification), checked_at))
            }
            Err(Failure::ReauthRequired) if current() && expired_bearer => {
                Err(self.defer_refresh(successor, None, checked_at))
            }
            _ => self.reject_refresh(guard, config, tokens, successor, current),
        }
    }

    fn reject_refresh(
        &mut self,
        guard: &mut Guard,
        config: &Config,
        tokens: &auth::Tokens,
        previous: &Credential,
        current: &impl Fn() -> bool,
    ) -> Result<(), Failure> {
        self.discard_tokens(guard, config, tokens, Some(previous))?;
        if current() {
            tracing::warn!(
                stage = "verify_rotation",
                "Cloud refresh rejected the credential"
            );
            Err(Failure::ReauthRequired)
        } else {
            Err(Failure::Cancelled)
        }
    }

    fn finish_logout_only(
        &mut self,
        guard: &mut Guard,
        record: &Record,
        saved: &Credential,
        config: &Config,
    ) -> Result<(), Failure> {
        self.schedule_saved_logout(saved, config);
        self.refresh_retry = None;
        let closed = record.closed()?;
        guard.write(&closed)?;
        self.reclaim_closed(closed);
        self.status = AuthStatus::SignedOut;
        Ok(())
    }

    fn reclaim_closed(&mut self, closed: Record) {
        if self.reclaimed_epoch.as_ref() == Some(&closed.epoch) {
            return;
        }
        let Ok(saved) = self.vault.read() else {
            return;
        };
        if let Some(mut saved) = saved.filter(|saved| self.closes_credential(&closed, saved))
            && let Some(config) = self.config.clone()
        {
            select_logout_credential(&closed, &mut saved);
            self.schedule_saved_logout(&saved, &config);
            if (saved.replacement.is_some() && !self.saved_logout_finished(&saved))
                || self.vault.write(None).is_err()
            {
                return;
            }
        }
        self.reclaimed_epoch = Some(closed.epoch);
    }

    fn closes_credential(&self, record: &Record, credential: &Credential) -> bool {
        self.owns_credential(credential)
            && (credential.logout_only
                || record.closes(&credential.epoch)
                || credential
                    .replacement
                    .as_ref()
                    .is_some_and(|other| record.closes(&other.epoch)))
    }

    fn save_logout_only(&self, credential: &Credential) -> Result<(), Failure> {
        // A cancelled callback might have replaced the saved entry already.
        let mut closed = credential.clone();
        closed.logout_only = true;
        self.vault.write(Some(&closed))
    }

    fn schedule_saved_logout(&mut self, saved: &Credential, config: &Config) {
        if self
            .closed_logout
            .as_ref()
            .is_none_or(|logout| !logout.matches(saved))
        {
            let work = self.revoke_in_background(RemoteLogout::new(config.clone(), saved));
            self.closed_logout = Some(ClosedLogout {
                epoch: saved.epoch.clone(),
                replacement_epoch: saved.replacement.as_ref().map(|other| other.epoch.clone()),
                work: Some(work),
            });
        }
    }

    fn saved_logout_finished(&self, saved: &Credential) -> bool {
        self.closed_logout.as_ref().is_some_and(|logout| {
            logout.matches(saved)
                && logout
                    .work
                    .as_ref()
                    .is_none_or(|work| work.inner().is_finished())
        })
    }

    /// Close local authority before returning any old proof for optional revocation.
    /// A durable closed marker permits retrying a failed keyring deletion.
    pub(super) fn sign_out(&mut self) -> Result<Option<RemoteLogout>, Failure> {
        self.access = None;
        self.refresh_retry = None;
        self.attempt = None;
        self.access_update = None;
        self.sign_out_marker_failed = true;
        self.status = AuthStatus::CredentialFailed;
        let mut guard = self.state.lock()?;
        let mut previous = guard.read_for_sign_out()?;
        let saved = self.vault.read();
        let unknown_credential = previous.phase == Phase::SignedOut
            && !previous.epoch.starts_with("closed-")
            && saved.is_err();
        // After state loss, bind cleanup to the credential under the profile lock.
        // A repeated sign-out must keep an existing closed generation's fence.
        let saved = saved.map(|saved| {
            saved.map(|mut saved| {
                select_logout_credential(&previous, &mut saved);
                if !previous.epoch.starts_with("closed-") && self.owns_credential(&saved) {
                    previous.epoch.clone_from(&saved.epoch);
                    previous.phase = Phase::Active;
                }
                saved
            })
        });
        let closure = previous.closed()?;
        let closed = guard.write(&closure);
        let mut logout = None;
        let removed = saved.and_then(|saved| {
            if let Some(saved) = saved.filter(|saved| self.closes_credential(&closure, saved))
                && let Some(config) = self.config.clone()
            {
                if saved.replacement.is_some() {
                    self.schedule_saved_logout(&saved, &config);
                    if !self.saved_logout_finished(&saved) {
                        // On a marker failure, fence both epochs in the vault.
                        return if closed.is_err() {
                            self.save_logout_only(&saved).map(|()| false)
                        } else {
                            Ok(false)
                        };
                    }
                } else if !self.saved_logout_finished(&saved) {
                    logout = Some(RemoteLogout::new(config, &saved));
                    self.closed_logout = Some(ClosedLogout {
                        epoch: saved.epoch,
                        replacement_epoch: None,
                        work: None,
                    });
                }
                self.vault.write(None)?;
            }
            Ok(true)
        });
        if matches!(removed, Ok(true)) {
            self.reclaimed_epoch = Some(closure.epoch);
        }
        self.sign_out_marker_failed = closed.is_err();
        if unknown_credential {
            return Err(Failure::CredentialFailed);
        }
        if let Err(error) = closed.or(removed.map(|_| ())) {
            if let Some(proof) = logout {
                self.revoke_in_background(proof);
            }
            return Err(error);
        }
        self.status = AuthStatus::SignedOut;
        Ok(logout)
    }
}

fn select_logout_credential(record: &Record, saved: &mut Credential) {
    if !saved.logout_only && saved.epoch != record.epoch && !record.closes(&saved.epoch) {
        saved.select_replacement(|epoch| record.epoch == epoch || record.closes(epoch));
    }
}

fn is_obsolete(active: &Credential, other: &ReplacementCredential) -> bool {
    other.session.grant_id != active.session.grant_id && other.refresh_token != active.refresh_token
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
