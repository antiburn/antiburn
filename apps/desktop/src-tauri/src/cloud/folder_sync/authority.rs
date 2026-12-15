//! Provide current device authority to the standalone capture worker.

use super::super::{
    Controller,
    auth::canonical_origin,
    engine::SharedEngine,
    folder_catalog::{verify_delivery_folders, verify_delivery_live_origins},
    is_ignored,
};
use super::source_scan::{matches_open_store, matching_store};
use crate::store::{Store, read_repository_policy_generation};
use antiburn_cloud_capture::{Candidate, CaptureSourceKind, MetadataSections, TransportError};
use antiburn_cloud_sync::{
    policy::{PolicyOwner, PolicyStore},
    queue::{Delivery, LiveOriginProof, Queue, Service},
    transport::{Authority, Operation, RequestAuthorization, RequestFence},
};
use std::{path::Path, sync::atomic::Ordering};
use tauri::{AppHandle, Manager};

/// Only the Desktop shell can open the device credentials. The worker asks
/// for current authority for the exact original delivery before each request.
pub(super) struct DesktopAuthority(pub(super) AppHandle);

struct AccountRequestFence {
    app: AppHandle,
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
        let controller = self.app.state::<Controller>();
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
        let controller = self.app.state::<Controller>();
        if controller.account_generation.load(Ordering::Acquire) != self.generation {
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
        let controller = self.app.state::<Controller>();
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
            &self.app,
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
        if !upload_allowed(&self.0, delivery)? {
            return Err(TransportError::Unauthorized);
        }
        let proofs = current_source(&self.0, delivery)?.ok_or(TransportError::Unauthorized)?;
        if delivery.locator.format == CaptureSourceKind::CodexJsonl {
            // Codex admission reads the native state DB. Verify the full route
            // before that read, even when no upload request will follow.
            tauri::async_runtime::block_on(verify_source_policy(&self.0, delivery, proofs))?;
        }
        Ok(())
    }

    fn check_open_source(
        &self,
        delivery: &Delivery,
        candidate: &Candidate,
    ) -> Result<(), TransportError> {
        if matches_open_store(&owner(delivery), &delivery.locator, candidate) {
            Ok(())
        } else {
            Err(TransportError::Unauthorized)
        }
    }

    fn capture_sections(&self, delivery: &Delivery, candidate: &Candidate) -> MetadataSections {
        #[cfg(unix)]
        {
            let mut sections = MetadataSections::new();
            if let Some(section) = checkout_section(candidate, |cwd| {
                let (root, source) = approved_checkout(&self.0, delivery, cwd)?;
                Some((root, source.local_generation, source.ignored_paths))
            }) {
                sections.insert("antiburn.git-checkout".into(), section);
            }
            if delivery.selected_title_fingerprint().is_some()
                && self.check_source(delivery).is_ok()
            {
                let controller = self.0.state::<Controller>();
                let generation = controller.account_generation.load(Ordering::Acquire);
                let current =
                    || controller.account_generation.load(Ordering::Acquire) == generation;
                let owner = owner(delivery);
                let codex_title_home = saved_title_home(&self.0, &owner, delivery);
                if let Some(section) = super::source_scan::observe_title(
                    &self.0,
                    &owner,
                    &delivery.locator,
                    candidate,
                    || codex_title_home.as_ref(),
                    &antiburn_cloud_capture::Limits::default(),
                    &current,
                ) && self.check_source(delivery).is_ok()
                {
                    sections.insert(antiburn_cloud_capture::title::SECTION_KEY.into(), section);
                }
            }
            sections
        }
        #[cfg(not(unix))]
        {
            let _ = (delivery, candidate);
            MetadataSections::new()
        }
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
        // A saved plan can return its receipt even after local access is lost.
        let needs_source = !reconcile && operation != Operation::Status;
        let app = self.0.clone();
        let selected = delivery.clone();
        let generation = app
            .state::<Controller>()
            .account_generation
            .load(Ordering::Acquire);
        let read = app.state::<Controller>().reads.clone();
        let (bearer, proofs) = read
            .run({
                let app = app.clone();
                move || {
                    let delivery = selected;
                    let controller = app.state::<Controller>();
                    let account_current =
                        || controller.account_generation.load(Ordering::Acquire) == generation;
                    let current = || {
                        account_current()
                            && (reconcile || upload_allowed(&app, &delivery).unwrap_or(false))
                    };
                    let mut engine = SharedEngine::new(&controller.engine, generation)
                        .with_session_sync_app(&app);
                    let bearer = match engine.capture_token(&delivery, &account_current, &current) {
                        Ok(bearer) => bearer,
                        Err(error) => return Ok(Err(error)),
                    };
                    if !needs_source {
                        return Ok(Ok((bearer, None)));
                    }
                    Ok(current_source(&app, &delivery)
                        .and_then(|proofs| proofs.ok_or(TransportError::Unauthorized))
                        .map(|proofs| (bearer, Some(proofs))))
                }
            })
            .await
            .map_err(|_| TransportError::Offline)??;
        let verified_policy = if let Some(proofs) = proofs {
            Some(verify_source_policy(&app, delivery, proofs).await?)
        } else {
            None
        };
        let fence = AccountRequestFence {
            app,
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
            && upload_allowed(&self.0, delivery)?
        {
            Ok(())
        } else {
            Err(TransportError::Unauthorized)
        }
    }
}

#[cfg(unix)]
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
#[cfg(unix)]
fn checkout_section<'a>(
    candidate: &Candidate,
    approve: impl Fn(&Path) -> Option<(&'a Path, u64, std::collections::HashSet<String>)>,
) -> Option<antiburn_cloud_capture::MetadataSection> {
    let mut seen = std::collections::HashSet::new();
    for cwd in candidate.admitted_project_paths() {
        let Some((root, generation, ignored)) = approve(cwd) else {
            continue;
        };
        if seen.insert(root)
            && let Some(section) = tauri::async_runtime::block_on(
                super::super::repository_checkout::capture_section(cwd, root, ignored),
            )
            && approve(cwd)
                .is_some_and(|(current, revision, _)| current == root && revision == generation)
        {
            return Some(section);
        }
    }
    None
}

/// Use the saved physical checkout boundary only if this delivery has a live
/// folder approval that covers it. Approval for a subfolder alone grants no
/// checkout observation.
#[cfg(unix)]
fn approved_checkout<'a>(
    app: &AppHandle,
    delivery: &'a Delivery,
    cwd: &Path,
) -> Option<(&'a Path, SourceProofs)> {
    use antiburn_cloud_sync::policy::ApprovalRule;

    let root = delivery
        .folder_proofs
        .iter()
        .filter(|proof| proof.checkout_root && cwd.starts_with(&proof.path))
        .max_by_key(|proof| proof.path.components().count())?;
    if !upload_allowed(app, delivery).ok()? {
        return None;
    }
    let source = current_source(app, delivery).ok()??;
    if !source.cwd {
        return None;
    }
    let store = app.state::<Store>();
    let owner = owner(delivery);
    let mut connection = store.lock();
    let tx = connection.transaction().ok()?;
    if read_repository_policy_generation(&tx).ok()? != source.local_generation {
        return None;
    }
    let saved = super::read_saved(&tx, &owner).ok()?;
    let policy = PolicyStore::load(&tx, &owner).ok()?;
    let approved = policy.approvals.iter().any(|approval| {
        let ApprovalRule::OwnedCwd(folder_id) = &approval.rule else {
            return false;
        };
        delivery.approval_ids.contains(&approval.id)
            && approval.workspace.owner == owner
            && approval.workspace.id == delivery.identity.destination_id
            && approval.workspace.membership_generation == delivery.membership_generation
            && approval.source_scope == delivery.locator.source_scope_id
            && saved.folders.get(folder_id).is_some_and(|folder| {
                folder.path == root.path
                    && folder
                        .directory_id
                        .as_ref()
                        .is_some_and(|id| id.as_str() == root.directory_id)
            })
    });
    approved.then_some((&root.path, source))
}

fn upload_allowed(app: &AppHandle, delivery: &Delivery) -> Result<bool, TransportError> {
    let owner = owner(delivery);
    let store = app.state::<crate::store::Store>();
    let mut connection = store.lock();
    let transaction = connection
        .transaction()
        .map_err(|_| TransportError::Offline)?;
    if antiburn_cloud_sync::queue::Queue::paused_in(&transaction, &owner)
        .map_err(|_| TransportError::Offline)?
    {
        return Ok(false);
    }
    let policy = PolicyStore::load(&transaction, &owner).map_err(|_| TransportError::Offline)?;
    Ok(policy.approvals.iter().any(|approval| {
        delivery.approval_ids.contains(&approval.id)
            && approval.workspace.owner == owner
            && approval.workspace.id == delivery.identity.destination_id
            && approval.workspace.membership_generation == delivery.membership_generation
            && approval.source_scope == delivery.locator.source_scope_id
    }))
}

struct SourceProofs {
    local_generation: u64,
    #[cfg(unix)]
    ignored_paths: std::collections::HashSet<String>,
    cwd: bool,
    live_origins: Vec<LiveOriginProof>,
}

/// Verify live checkout origins and bind a surviving route to both revisions.
async fn verify_source_policy(
    app: &AppHandle,
    delivery: &Delivery,
    proofs: SourceProofs,
) -> Result<VerifiedPolicy, TransportError> {
    let mut origins = Vec::new();
    let mut route = delivery.clone();
    for proof in proofs.live_origins {
        route.live_origins = vec![proof.clone()];
        if verify_delivery_live_origins(&route).await {
            origins.push(proof);
        }
    }
    let app = app.clone();
    let delivery = delivery.clone();
    let read = app.state::<Controller>().reads.clone();
    read.run(move || {
        let owner = owner(&delivery);
        if matching_store(&owner, &delivery.locator).is_none() {
            return Ok(None);
        }
        let store = app.state::<Store>();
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

fn current_source(
    app: &AppHandle,
    delivery: &Delivery,
) -> Result<Option<SourceProofs>, TransportError> {
    use antiburn_local::discovery::{agents::codex::codex_home_from_rollout, source_path_access};
    let path = &delivery.locator.location;
    let store = app.state::<crate::store::Store>();
    let local = store
        .repository_policy_snapshot()
        .map_err(|_| TransportError::Offline)?;
    let excluded = |path: &Path| is_ignored(path, &local.ignored_paths);
    if !source_path_access(path).is_allowed()
        || excluded(path)
        || (!delivery.approved_folders.is_empty() && delivery.recorded_cwds.is_none())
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
    let proofs = SourceProofs {
        local_generation: local.generation,
        #[cfg(unix)]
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
    let state = home.join("state_5.sqlite").symlink_metadata();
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
