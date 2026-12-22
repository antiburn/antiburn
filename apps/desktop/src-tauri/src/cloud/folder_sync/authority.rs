//! Provide current device authority to the standalone capture worker.

use super::super::repository_checkout::CheckoutError;
use super::super::{
    Controller,
    auth::canonical_origin,
    engine::SharedEngine,
    folder_catalog::{verify_delivery_folders, verify_delivery_live_origins},
    is_ignored,
};
use super::source_scan::{matches_open_store, matching_store};
use crate::cloud::work::BlockingWork;
use crate::store::{Store, read_repository_policy_generation};
use antiburn_cloud_capture::{Candidate, CaptureSourceKind, Limits, SourceLocator, TransportError};
use antiburn_cloud_sync::{
    policy::{ApprovalRule, PolicyOwner, PolicyStore, route_path_is_under},
    queue::{Delivery, LiveOriginProof, Queue, Service},
    runtime::CaptureObservations,
    transport::{Authority, Operation, RequestAuthorization, RequestFence},
};
use std::{path::Path, sync::atomic::Ordering};
use tauri::{AppHandle, Manager};

/// Only the Desktop shell can open the device credentials. The worker asks
/// for current authority for the exact original delivery before each request.
#[derive(Clone)]
pub(super) struct DesktopAuthority {
    store: Store,
    reads: BlockingWork,
    account: Account,
}

#[derive(Clone)]
enum Account {
    Desktop(AppHandle),
    #[cfg(test)]
    Loopback(PolicyOwner, String, String),
    #[cfg(all(test, debug_assertions))]
    Synthetic(std::sync::Arc<std::sync::Mutex<crate::cloud::engine::Engine>>),
}

impl Account {
    fn app(&self) -> Option<&AppHandle> {
        match self {
            Self::Desktop(app) => Some(app),
            #[cfg(test)]
            Self::Loopback(..) => None,
            #[cfg(all(test, debug_assertions))]
            Self::Synthetic(_) => None,
        }
    }

    fn bearer(
        &self,
        store: &Store,
        generation: u64,
        delivery: &Delivery,
        reconcile: bool,
    ) -> Result<String, TransportError> {
        let authorized = || reconcile || upload_allowed(store, delivery).unwrap_or(false);
        match self {
            Self::Desktop(app) => {
                let controller = app.state::<Controller>();
                let current =
                    || controller.account_generation.load(Ordering::Acquire) == generation;
                SharedEngine::new(&controller.engine, generation)
                    .with_session_sync_app(app)
                    .with_background_auth_notifications()
                    .capture_token(delivery, &current, &|| current() && authorized())
            }
            #[cfg(test)]
            Self::Loopback(expected, destination, token) => {
                if owner(delivery) != *expected
                    || delivery.identity.destination_id != *destination
                    || !authorized()
                {
                    return Err(TransportError::Unauthorized);
                }
                Ok(token.clone())
            }
            #[cfg(all(test, debug_assertions))]
            Self::Synthetic(engine) => {
                SharedEngine::new(engine, generation).capture_token(delivery, &|| true, &authorized)
            }
        }
    }
}

impl DesktopAuthority {
    #[cfg(all(test, debug_assertions))]
    pub(super) fn synthetic(store: Store, engine: crate::cloud::engine::Engine) -> Self {
        Self {
            store,
            reads: BlockingWork::new(4),
            account: Account::Synthetic(std::sync::Arc::new(std::sync::Mutex::new(engine))),
        }
    }

    pub(super) fn new(app: AppHandle) -> Self {
        Self {
            store: app.state::<Store>().inner().clone(),
            reads: app.state::<Controller>().reads.clone(),
            account: Account::Desktop(app),
        }
    }

    /// Replace only the shell account and UI notifications. Keep the same
    /// source checks, queue policy, checkout reads and dispatch fence.
    #[cfg(test)]
    pub(super) fn for_test(store: Store, owner: PolicyOwner, destination: String) -> Self {
        Self::loopback(store, owner, destination, "synthetic-access".into())
    }

    #[cfg(test)]
    pub(super) fn loopback(
        store: Store,
        owner: PolicyOwner,
        destination: String,
        token: String,
    ) -> Self {
        assert!(
            owner
                .resource
                .strip_prefix("http://127.0.0.1:")
                .is_some_and(|port| port.parse::<u16>().is_ok_and(|p| p > 0))
        );
        assert_eq!(owner.resource, owner.issuer);
        Self {
            store,
            reads: BlockingWork::new(4),
            account: Account::Loopback(owner, destination, token),
        }
    }

    /// Lookups have no queued capture ID. Recheck their approved route instead
    /// of looking for the policy row that only a reserved delivery can have.
    pub(super) fn lookup_metadata(
        &self,
        delivery: &Delivery,
        candidate: &Candidate,
    ) -> Option<CaptureObservations> {
        let app = self.account.app()?;
        let generation = lookup_generation(app, delivery)?;
        let current = || lookup_generation(app, delivery) == Some(generation);
        let metadata = self.metadata(delivery, candidate, current);
        current().then_some(metadata)
    }

    fn metadata(
        &self,
        delivery: &Delivery,
        candidate: &Candidate,
        authorized: impl Fn() -> bool,
    ) -> CaptureObservations {
        let mut observed = CaptureObservations::default();
        match checkout_section(candidate, |cwd| {
            let (root, source) = approved_checkout(&self.store, delivery, cwd)?;
            Ok((root, source.local_generation, source.ignored_paths))
        }) {
            Ok(section) => {
                observed
                    .sections
                    .insert("antiburn.git-checkout".into(), section);
            }
            Err(CheckoutError::Retry) => observed.retry_checkout = true,
            Err(CheckoutError::Absent) => {}
        }
        if delivery.selected_title_fingerprint().is_some()
            && authorized()
            && let Some(app) = self.account.app()
        {
            let controller = app.state::<Controller>();
            let generation = controller.account_generation.load(Ordering::Acquire);
            let current = || controller.account_generation.load(Ordering::Acquire) == generation;
            let owner = owner(delivery);
            let codex_title_home = saved_title_home(app, &owner, delivery);
            if let Some(section) = super::source_scan::observe_title(
                app,
                &owner,
                &delivery.locator,
                candidate,
                || codex_title_home.as_ref(),
                &antiburn_cloud_capture::Limits::default(),
                &current,
            ) && authorized()
            {
                observed
                    .sections
                    .insert(antiburn_cloud_capture::title::SECTION_KEY.into(), section);
            }
        }
        observed
    }
}

struct AccountRequestFence {
    account: Account,
    generation: u64,
    verified_policy: Option<VerifiedPolicy>,
    upload: Option<(Service, String, String)>,
    finalization: std::sync::Mutex<Option<super::status::UploadActivity>>,
    finalizing: bool,
}

struct VerifiedPolicy {
    owner: PolicyOwner,
    cloud_revision: i64,
    local_generation: u64,
}

impl VerifiedPolicy {
    /// Check both policy revisions in one SQLite snapshot.
    fn is_current(&self, tx: &rusqlite::Transaction<'_>) -> Result<bool, TransportError> {
        Ok(
            read_repository_policy_generation(tx).map_err(|_| TransportError::Offline)?
                == self.local_generation
                && PolicyStore::revision(tx, &self.owner).map_err(|_| TransportError::Offline)?
                    == self.cloud_revision,
        )
    }
}

impl RequestFence for AccountRequestFence {
    fn check_dispatch(&self, tx: &rusqlite::Transaction<'_>) -> Result<(), TransportError> {
        if let Some(policy) = &self.verified_policy
            && !policy.is_current(tx)?
        {
            return Err(TransportError::Backpressure);
        }
        Ok(())
    }

    fn admit(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
        let Some(app) = self.account.app() else {
            return self.admit_body(start);
        };
        let controller = app.state::<Controller>();
        let _admission = controller
            .account_admission
            .try_lock()
            .map_err(|_| TransportError::Backpressure)?;
        self.admit_body(&mut || {
            start();
            if self.finalizing
                && let Some(upload) = self.activity(true)
            {
                *self
                    .finalization
                    .lock()
                    .unwrap_or_else(|error| error.into_inner()) = Some(upload);
            }
        })
    }

    fn admit_body(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
        if let Some(app) = self.account.app()
            && app
                .state::<Controller>()
                .account_generation
                .load(Ordering::Acquire)
                != self.generation
        {
            return Err(TransportError::Unauthorized);
        }
        start();
        Ok(())
    }

    fn part_body_started(&self) -> Option<Box<dyn Send>> {
        self.activity(false)
            .map(|guard| Box::new(guard) as Box<dyn Send>)
    }

    fn bearer_rejected(&self, bearer: &str) {
        let Some(app) = self.account.app() else {
            return;
        };
        let controller = app.state::<Controller>();
        let current = || controller.account_generation.load(Ordering::Acquire) == self.generation;
        if current()
            && let Ok(mut engine) = controller.engine.lock()
            && current()
        {
            engine.reject_bearer(self.generation, bearer);
        }
    }
}

impl AccountRequestFence {
    /// Track requests after their worker admission or first PUT body bytes.
    fn activity(&self, finalizing: bool) -> Option<super::status::UploadActivity> {
        let (service, account_id, capture_id) = self.upload.as_ref()?;
        Some(super::status::UploadActivity::start(
            self.account.app()?,
            super::status::ActiveUpload {
                generation: self.generation,
                service: service.clone(),
                account_id: account_id.clone(),
                capture_id: capture_id.clone(),
                finalizing,
            },
        ))
    }
}

#[async_trait::async_trait]
impl Authority for DesktopAuthority {
    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError> {
        if !upload_allowed(&self.store, delivery)? {
            return Err(TransportError::Unauthorized);
        }
        let proofs = current_source(&self.store, delivery)?.ok_or(TransportError::Unauthorized)?;
        if delivery.locator.format == CaptureSourceKind::CodexJsonl {
            // Codex admission reads the native state DB. Verify the full route
            // before that read, even when no upload request will follow.
            tauri::async_runtime::block_on(verify_source_policy(self, delivery, proofs))?;
        }
        Ok(())
    }

    fn check_open_source(
        &self,
        delivery: &Delivery,
        candidate: &Candidate,
    ) -> Result<(), TransportError> {
        if !matches_open_store(&owner(delivery), &delivery.locator, candidate) {
            return Err(TransportError::Unauthorized);
        }
        let local = self
            .store
            .repository_policy_snapshot()
            .map_err(|_| TransportError::Offline)?;
        let allowed = |path: &Path| source_allowed(path, &local.ignored_paths);
        if candidate.source_kind() == CaptureSourceKind::ClaudeJsonl {
            candidate
                .check_claude_access(&allowed)
                .map_err(|_| TransportError::Unauthorized)?;
        } else if candidate.source_kind() == CaptureSourceKind::CursorCliAgentJsonl {
            candidate
                .check_cursor_cli_access(&allowed)
                .map_err(|_| TransportError::Unauthorized)?;
        } else if !allowed(candidate.source_path()) {
            return Err(TransportError::Unauthorized);
        }
        Ok(())
    }

    fn observe_capture(&self, delivery: &Delivery, candidate: &Candidate) -> CaptureObservations {
        self.metadata(delivery, candidate, || self.check_source(delivery).is_ok())
    }

    async fn authorize(
        &self,
        delivery: &Delivery,
        operation: Operation,
    ) -> Result<RequestAuthorization, TransportError> {
        let reconcile = matches!(
            operation,
            Operation::ReconcileReserve | Operation::ReconcileStatus | Operation::Cancel
        );
        let needs_source = requires_source_access(operation);
        let host = self.clone();
        let selected = delivery.clone();
        let generation = self.account.app().map_or(0, |app| {
            app.state::<Controller>()
                .account_generation
                .load(Ordering::Acquire)
        });
        let (bearer, proofs) = self
            .reads
            .run({
                move || {
                    let delivery = selected;
                    let bearer =
                        match host
                            .account
                            .bearer(&host.store, generation, &delivery, reconcile)
                        {
                            Ok(bearer) => bearer,
                            Err(error) => return Ok(Err(error)),
                        };
                    if !needs_source {
                        return Ok(Ok((bearer, None)));
                    }
                    Ok(current_source(&host.store, &delivery)
                        .and_then(|proofs| proofs.ok_or(TransportError::Unauthorized))
                        .map(|proofs| (bearer, Some(proofs))))
                }
            })
            .await
            .map_err(|_| TransportError::Offline)??;
        let verified_policy = if let Some(proofs) = proofs {
            Some(verify_source_policy(self, delivery, proofs).await?)
        } else {
            None
        };
        let fence = AccountRequestFence {
            account: self.account.clone(),
            generation,
            verified_policy,
            finalization: std::sync::Mutex::default(),
            finalizing: operation == Operation::Finalize,
            upload: matches!(operation, Operation::Put | Operation::Finalize).then(|| {
                (
                    delivery.service.clone(),
                    delivery.identity.account_id.clone(),
                    delivery.identity.capture_id.clone(),
                )
            }),
        };
        Ok(RequestAuthorization::new(bearer, fence))
    }

    fn authorize_upload_target(
        &self,
        delivery: &Delivery,
        origin: &str,
        path: &str,
    ) -> Result<(), TransportError> {
        // Only an authenticated response from the configured API can supply
        // this signed target. The transport checks the full request binding.
        if path.starts_with('/')
            && upload_origin_allowed(&delivery.service.resource, origin)
            && upload_allowed(&self.store, delivery)?
        {
            Ok(())
        } else {
            Err(TransportError::Unauthorized)
        }
    }
}

fn saved_title_home(
    app: &AppHandle,
    owner: &PolicyOwner,
    delivery: &Delivery,
) -> Option<antiburn_cloud_capture::title::CodexTitleHome> {
    if delivery.locator.format != CaptureSourceKind::CodexJsonl {
        return None;
    }
    let store = app.state::<Store>();
    let mut connection = store.lock();
    let tx = connection.transaction().ok()?;
    super::read_saved(&tx, owner)
        .ok()?
        .codex_title_homes
        .remove(&delivery.locator.source_scope_id)
}

/// A debug loopback API can sign parts for a separate loopback storage service.
/// Other API origins must use HTTPS for parts.
pub(super) fn upload_origin_allowed(resource: &str, target: &str) -> bool {
    canonical_origin(target).is_some_and(|target| {
        target.scheme() == "https"
            || canonical_origin(resource).is_some_and(|resource| resource.scheme() == "http")
    })
}

#[test]
fn signed_storage_can_use_a_separate_loopback_origin_in_debug() {
    let api = "http://localhost:3000";
    let storage = "http://127.0.0.1:9000";
    assert_eq!(upload_origin_allowed(api, storage), cfg!(debug_assertions));
    assert!(!upload_origin_allowed(
        "https://cloud.example.test",
        storage
    ));
    assert!(!upload_origin_allowed(
        api,
        "http://storage.example.test:9000"
    ));
    assert!(upload_origin_allowed(api, "https://storage.example.test"));
}

fn owner(delivery: &Delivery) -> PolicyOwner {
    PolicyOwner {
        resource: delivery.service.resource.clone(),
        issuer: delivery.service.issuer.clone(),
        account_id: delivery.identity.account_id.clone(),
    }
}

/// Only owned directories can nominate a checkout. The v1 section has room
/// for one snapshot. Try distinct roots in recorded path order until one
/// survives both the Git snapshot check and the live permission check.
fn checkout_section<'a>(
    candidate: &Candidate,
    approve: impl Fn(&Path) -> Result<(&'a Path, u64, std::collections::HashSet<String>), CheckoutError>,
) -> Result<antiburn_cloud_capture::MetadataSection, CheckoutError> {
    let mut seen = std::collections::HashSet::new();
    let mut failure = CheckoutError::Absent;
    for cwd in candidate.admitted_project_paths() {
        let (root, generation, ignored) = match approve(cwd) {
            Ok(approval) => approval,
            Err(CheckoutError::Absent) => continue,
            Err(CheckoutError::Retry) => {
                failure = CheckoutError::Retry;
                continue;
            }
        };
        if !seen.insert(root) {
            continue;
        }
        let snapshot = tauri::async_runtime::block_on(
            super::super::repository_checkout::capture_section(cwd, root, ignored),
        );
        if !approve(cwd)
            .is_ok_and(|(current, revision, _)| current == root && revision == generation)
        {
            failure = CheckoutError::Retry;
            continue;
        }
        match snapshot {
            Ok(section) => return Ok(section),
            Err(CheckoutError::Retry) => failure = CheckoutError::Retry,
            Err(CheckoutError::Absent) => {}
        }
    }
    Err(failure)
}

/// Use the checkout boundary only if this delivery has a live
/// folder approval that covers it. Approval for a subfolder alone grants no
/// checkout observation.
fn approved_checkout<'a>(
    store: &Store,
    delivery: &'a Delivery,
    cwd: &Path,
) -> Result<(&'a Path, SourceProofs), CheckoutError> {
    use CheckoutError::{Absent, Retry};

    let root = delivery
        .folder_proofs
        .iter()
        .filter(|proof| proof.checkout_root && route_path_is_under(cwd, &proof.path))
        .max_by_key(|proof| proof.path.components().count())
        .ok_or(Absent)?;
    let source = current_source(store, delivery)
        .map_err(|_| Retry)?
        .ok_or(Retry)?;
    if !source.cwd {
        return Err(Absent);
    }
    let owner = owner(delivery);
    let mut connection = store.lock();
    let tx = connection.transaction().map_err(|_| Retry)?;
    if read_repository_policy_generation(&tx).map_err(|_| Retry)? != source.local_generation {
        return Err(Retry);
    }
    let (rules, root_id) =
        selected_rules_in(&tx, &owner, delivery, Some(&root.path)).map_err(|_| Retry)?;
    if rules.is_empty() {
        return Err(Retry);
    }
    checkout_approved(&rules, root_id.as_deref())
        .then_some((root.path.as_path(), source))
        .ok_or(Absent)
}

fn checkout_approved(rules: &[ApprovalRule], root_id: Option<&str>) -> bool {
    rules.iter().any(
        |rule| matches!(rule, ApprovalRule::OwnedCwd(folder) if Some(folder.as_str()) == root_id),
    )
}

#[test]
fn only_a_direct_root_grant_permits_checkout_metadata() {
    use antiburn_cloud_sync::policy::RepositoryId;
    let origin = ApprovalRule::Origin(RepositoryId("github.com/example/project".into()));
    let child = ApprovalRule::OwnedCwd("root/src".into());
    let root = ApprovalRule::OwnedCwd("root".into());
    assert!(!checkout_approved(
        std::slice::from_ref(&origin),
        Some("root")
    ));
    assert!(!checkout_approved(&[origin, child], Some("root")));
    assert!(!checkout_approved(std::slice::from_ref(&root), None));
    assert!(checkout_approved(&[root], Some("root")));
}

fn upload_allowed(store: &Store, delivery: &Delivery) -> Result<bool, TransportError> {
    Ok(!selected_rules(store, delivery)?.is_empty())
}

/// Keep only active grants that the queue selected for this exact destination.
fn selected_rules(store: &Store, delivery: &Delivery) -> Result<Vec<ApprovalRule>, TransportError> {
    let owner = owner(delivery);
    let mut connection = store.lock();
    let transaction = connection
        .transaction()
        .map_err(|_| TransportError::Offline)?;
    Ok(selected_rules_in(&transaction, &owner, delivery, None)?.0)
}

/// Read pause, grants and the optional checkout choice in one snapshot.
fn selected_rules_in(
    tx: &rusqlite::Transaction<'_>,
    owner: &PolicyOwner,
    delivery: &Delivery,
    checkout: Option<&Path>,
) -> Result<(Vec<ApprovalRule>, Option<String>), TransportError> {
    if Queue::paused_in(tx, owner).map_err(|_| TransportError::Offline)? {
        return Ok((Vec::new(), None));
    }
    let saved = super::read_saved(tx, owner).map_err(|_| TransportError::Offline)?;
    // The oldest approval across all scopes breaks ties for duplicate paths.
    let duplicate = checkout.is_some_and(|root| {
        saved
            .folders
            .values()
            .filter(|folder| antiburn_cloud_sync::policy::route_paths_equal(root, &folder.path))
            .nth(1)
            .is_some()
    });
    let policy = if duplicate {
        PolicyStore::load(tx, owner)
    } else {
        PolicyStore::load_for_scope(tx, owner, &delivery.locator.source_scope_id)
    }
    .map_err(|_| TransportError::Offline)?;
    if delivery
        .folder_proofs
        .iter()
        .any(|proof| super::selection::choice_at(&saved, &policy, &proof.path).is_err())
    {
        return Ok((Vec::new(), None));
    }
    let root_id = checkout.and_then(|path| {
        super::selection::choice_at(&saved, &policy, path)
            .ok()
            .flatten()
            .map(|choice| choice.id.clone())
    });
    let rules = policy
        .approvals
        .into_iter()
        .filter(|approval| {
            delivery.approval_ids.contains(&approval.id)
                && &approval.workspace.owner == owner
                && approval.workspace.id == delivery.identity.destination_id
                && approval.workspace.membership_generation == delivery.membership_generation
                && approval.source_scope == delivery.locator.source_scope_id
        })
        .map(|approval| approval.rule)
        .collect();
    Ok((rules, root_id))
}

struct SourceProofs {
    local_generation: u64,
    ignored_paths: std::collections::HashSet<String>,
    cwd: bool,
    live_origins: Vec<LiveOriginProof>,
}

/// Recheck an unqueued lookup selection against the same local permissions
/// as an upload. The caller checks the policy revisions again at dispatch.
pub(super) fn lookup_generation(app: &AppHandle, delivery: &Delivery) -> Option<u64> {
    let store = app.state::<Store>();
    let rules = selected_rules(&store, delivery).ok()?;
    if rules.is_empty() {
        return None;
    }
    let proofs = current_source(&store, delivery).ok()??;
    if !delivery.live_origins.is_empty() {
        let origins =
            tauri::async_runtime::block_on(verified_origins(delivery, proofs.live_origins));
        if !lookup_route_allowed(&rules, proofs.cwd, &origins) {
            return None;
        }
    } else if !proofs.cwd {
        return None;
    }
    Some(proofs.local_generation)
}

/// An origin-only selection also has a physical CWD. Only a selected CWD
/// grant can authorize that path independently of its Git origin.
fn lookup_route_allowed(rules: &[ApprovalRule], cwd: bool, origins: &[LiveOriginProof]) -> bool {
    rules.iter().any(|rule| match rule {
        ApprovalRule::OwnedCwd(_) => cwd,
        ApprovalRule::Origin(repository) => {
            origins.iter().any(|proof| &proof.repository == repository)
        }
        ApprovalRule::SuccessfulWrite(_) => false,
    })
}

/// Check each origin separately so one changed checkout cannot veto another.
async fn verified_origins(
    delivery: &Delivery,
    proofs: Vec<LiveOriginProof>,
) -> Vec<LiveOriginProof> {
    let mut origins = Vec::new();
    let mut route = delivery.clone();
    for proof in proofs {
        route.live_origins = vec![proof.clone()];
        if verify_delivery_live_origins(&route).await {
            origins.push(proof);
        }
    }
    origins
}

/// Verify live checkout origins and bind a surviving route to both revisions.
async fn verify_source_policy(
    host: &DesktopAuthority,
    delivery: &Delivery,
    proofs: SourceProofs,
) -> Result<VerifiedPolicy, TransportError> {
    let origins = verified_origins(delivery, proofs.live_origins).await;
    let store = host.store.clone();
    let delivery = delivery.clone();
    host.reads
        .run(move || {
            let owner = owner(&delivery);
            if matching_store(&owner, &delivery.locator).is_none() {
                return Ok(None);
            }
            let mut connection = store.lock();
            let tx = connection
                .transaction()
                .map_err(|_| "Could not check Cloud policy.")?;
            let local_generation = read_repository_policy_generation(&tx)
                .map_err(|_| "Could not check local source policy.")?;
            if local_generation != proofs.local_generation {
                return Ok(None);
            }
            let revision = Queue::verified_routes_in(&tx, &delivery, proofs.cwd, &origins)
                .map_err(|_| "Could not check Cloud policy.")?;
            Ok(revision.map(|cloud_revision| VerifiedPolicy {
                owner,
                cloud_revision,
                local_generation,
            }))
        })
        .await
        .map_err(|_| TransportError::Offline)?
        .ok_or(TransportError::Unauthorized)
}

fn source_allowed(path: &Path, ignored: &std::collections::HashSet<String>) -> bool {
    !is_ignored(path, ignored) && antiburn_local::discovery::source_path_access(path).is_allowed()
}

/// A saved plan can return its receipt or be cancelled after local access is lost.
fn requires_source_access(operation: Operation) -> bool {
    !matches!(
        operation,
        Operation::Status
            | Operation::ReconcileReserve
            | Operation::ReconcileStatus
            | Operation::Cancel
    )
}

/// Check the files behind a saved locator, including locators that name only
/// a store. Reopen and each content request use the same local policy snapshot
/// for the exact files and their route proofs.
fn source_files_allowed(
    locator: &SourceLocator,
    recorded_cwds: Option<&[std::path::PathBuf]>,
    includes_title: bool,
    ignored: &std::collections::HashSet<String>,
) -> bool {
    let allowed = |path: &Path| source_allowed(path, ignored);
    if !allowed(&locator.location) {
        return false;
    }
    match locator.format {
        CaptureSourceKind::ClaudeJsonl => locator
            .check_claude_access(&Limits::default(), &allowed)
            .is_ok(),
        CaptureSourceKind::CursorCliAgentJsonl => {
            let Some([cwd]) = recorded_cwds else {
                return false;
            };
            locator
                .check_cursor_cli_access(&Limits::default(), cwd, includes_title, &allowed)
                .is_ok()
        }
        CaptureSourceKind::CursorIdeComposer => {
            antiburn_cloud_capture::CursorIdeDiscoveryPage::check_workspace_access(
                &locator.location,
                &allowed,
            )
            .is_ok()
        }
        CaptureSourceKind::OpenCodeSqliteV2 => {
            antiburn_cloud_capture::title::database_allowed(&locator.location, &allowed)
        }
        CaptureSourceKind::PiJsonl | CaptureSourceKind::CodexJsonl => true,
    }
}

fn current_source(
    store: &Store,
    delivery: &Delivery,
) -> Result<Option<SourceProofs>, TransportError> {
    use antiburn_local::discovery::{agents::codex::codex_home_from_rollout, source_path_access};
    let path = &delivery.locator.location;
    let local = store
        .repository_policy_snapshot()
        .map_err(|_| TransportError::Offline)?;
    let excluded = |path: &Path| is_ignored(path, &local.ignored_paths);
    if (!delivery.approved_folders.is_empty() && delivery.recorded_cwds.is_none())
        || !source_allowed(path, &local.ignored_paths)
    {
        return Ok(None);
    }
    let check_folders = |delivery: &Delivery| {
        !delivery
            .folder_proofs
            .iter()
            .any(|folder| excluded(&folder.path))
            && !delivery.pi_origin_cwd.as_deref().is_some_and(excluded)
            && verify_delivery_folders(delivery, &local.granted_dirs)
    };
    let cwd = check_folders(delivery);
    let live_origins: Vec<_> = delivery
        .live_origins
        .iter()
        .filter(|origin| {
            let mut path_proof = delivery.clone();
            path_proof.approved_folders = vec![origin.cwd.clone()];
            path_proof
                .folder_proofs
                .retain(|folder| origin.includes_path(&folder.path));
            check_folders(&path_proof)
        })
        .cloned()
        .collect();
    if !cwd && live_origins.is_empty() {
        return Ok(None);
    }
    let Some(root) = matching_store(&owner(delivery), &delivery.locator) else {
        return Ok(None);
    };
    if !source_files_allowed(
        &delivery.locator,
        delivery.recorded_cwds.as_deref(),
        delivery.selected_title_fingerprint().is_some(),
        &local.ignored_paths,
    ) {
        return Ok(None);
    }
    let parents = delivery
        .locator
        .pi_parent_paths()
        .map_err(|_| TransportError::Unauthorized)?;
    if parents.iter().any(|path| {
        !path.starts_with(&root) || excluded(path) || !source_path_access(path).is_allowed()
    }) {
        return Ok(None);
    }
    let proofs = SourceProofs {
        local_generation: local.generation,
        ignored_paths: local.ignored_paths,
        cwd,
        live_origins,
    };
    if delivery.locator.format != CaptureSourceKind::CodexJsonl {
        return Ok(Some(proofs));
    }
    let Some(home) = codex_home_from_rollout(path).filter(|home| home.join("sessions") == root)
    else {
        return Ok(None);
    };
    // The capture policy verifies the live or frozen header against this store.
    // Keep the existing fence for a previously observed state DB that disappears.
    let state_path = home.join("state_5.sqlite");
    if !antiburn_cloud_capture::title::database_allowed(&state_path, &|path| {
        source_allowed(path, &proofs.ignored_paths)
    }) {
        return Ok(None);
    }
    let state = state_path.symlink_metadata();
    let scope = &delivery.locator.source_scope_id;
    let db = store.lock();
    let included = match state {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let known: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM cloud_codex_state_seen WHERE scope = ?1)",
                    [scope],
                    |row| row.get(0),
                )
                .map_err(|_| TransportError::Offline)?;
            !known
        }
        Ok(metadata) if metadata.is_file() => {
            db.execute(
                "INSERT OR IGNORE INTO cloud_codex_state_seen (scope) VALUES (?1)",
                [scope],
            )
            .map_err(|_| TransportError::Offline)?;
            true
        }
        _ => return Err(TransportError::Offline),
    };
    Ok(included.then_some(proofs))
}

#[cfg(test)]
#[path = "tests/authority_integration_tests.rs"]
mod tests;
