//! Provide current device authority to the standalone capture worker.

use super::super::{
    Controller,
    auth::canonical_origin,
    engine::SharedEngine,
    folder_catalog::{verify_delivery_folders, verify_delivery_live_origins},
};
use super::source_scan::{matches_open_store, matching_store};
use crate::store::{Store, read_repository_policy_generation};
use antiburn_cloud_capture::{Candidate, CaptureSourceKind, TransportError};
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
        self.admit_body(start)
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
        let (service, account_id, capture_id) = self.upload.as_ref()?;
        Some(Box::new(super::status::UploadActivity::start(
            &self.app,
            super::status::ActiveUpload {
                generation: self.generation,
                service: service.clone(),
                account_id: account_id.clone(),
                capture_id: capture_id.clone(),
                stage: super::status::UploadStage::Uploading,
            },
        )))
    }
}

#[async_trait::async_trait]
impl Authority for DesktopAuthority {
    fn preparing(&self, delivery: &Delivery) -> Option<Box<dyn Send>> {
        let generation = self
            .0
            .state::<Controller>()
            .account_generation
            .load(Ordering::Acquire);
        Some(Box::new(super::status::UploadActivity::start(
            &self.0,
            super::status::ActiveUpload {
                generation,
                service: delivery.service.clone(),
                account_id: delivery.identity.account_id.clone(),
                capture_id: delivery.identity.capture_id.clone(),
                stage: super::status::UploadStage::Preparing,
            },
        )))
    }

    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError> {
        if !upload_allowed(&self.0, delivery)? || current_source(&self.0, delivery)?.is_none() {
            return Err(TransportError::Unauthorized);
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
                    let current = || {
                        controller.account_generation.load(Ordering::Acquire) == generation
                            && (reconcile || upload_allowed(&app, &delivery).unwrap_or(false))
                    };
                    let mut engine = SharedEngine::new(&controller.engine, generation);
                    let bearer = match engine.capture_token(&delivery, &current) {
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
            Some(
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
                .ok_or(TransportError::Unauthorized)?,
            )
        } else {
            None
        };
        let fence = AccountRequestFence {
            app,
            generation,
            verified_policy,
            upload: (operation == Operation::Put).then(|| {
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
    cwd: bool,
    live_origins: Vec<LiveOriginProof>,
}

fn current_source(
    app: &AppHandle,
    delivery: &Delivery,
) -> Result<Option<SourceProofs>, TransportError> {
    use antiburn_local::discovery::{
        agents::codex::{CodexState, CodexThreadState, codex_thread_state_for_root},
        source_path_access,
    };
    let path = &delivery.locator.location;
    let store = app.state::<crate::store::Store>();
    let local = store
        .repository_policy_snapshot()
        .map_err(|_| TransportError::Offline)?;
    let is_ignored = |path: &Path| {
        local
            .ignored_paths
            .iter()
            .any(|ignored| path.starts_with(Path::new(ignored)))
    };
    if !source_path_access(path).is_allowed()
        || is_ignored(path)
        || (!delivery.approved_folders.is_empty() && delivery.recorded_cwds.is_none())
    {
        return Ok(None);
    }
    let check_folders = |delivery: &Delivery| {
        !local.ignored_paths.iter().any(|ignored| {
            let ignored = Path::new(ignored);
            delivery
                .folder_proofs
                .iter()
                .any(|folder| folder.path.starts_with(ignored))
                || delivery
                    .pi_origin_cwd
                    .as_ref()
                    .is_some_and(|cwd| cwd.starts_with(ignored))
        }) && verify_delivery_folders(delivery, &local.granted_dirs)
    };
    let cwd = check_folders(delivery);
    let live_origins: Vec<_> = delivery
        .live_origins
        .iter()
        .filter(|origin| {
            let mut path_proof = delivery.clone();
            path_proof.approved_folders = vec![origin.cwd.clone()];
            path_proof.folder_proofs.retain(|folder| {
                origin.cwd.starts_with(&folder.path)
                    && folder.path.starts_with(&origin.checkout.path)
            });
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
        cwd,
        live_origins,
    };
    if delivery.locator.format != CaptureSourceKind::CodexJsonl {
        return Ok(Some(proofs));
    }
    let thread = codex_thread_state_for_root(&root, &delivery.locator.native_session_id)
        .map_err(|_| TransportError::Offline)?;
    let scope = &delivery.locator.source_scope_id;
    let db = store.lock();
    let included = match thread {
        CodexState::Missing => {
            let known: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM cloud_codex_state_seen WHERE scope = ?1)",
                    [scope],
                    |row| row.get(0),
                )
                .map_err(|_| TransportError::Offline)?;
            !known
        }
        CodexState::Present(thread) => {
            db.execute(
                "INSERT OR IGNORE INTO cloud_codex_state_seen (scope) VALUES (?1)",
                [scope],
            )
            .map_err(|_| TransportError::Offline)?;
            let thread = thread.map_err(|_| TransportError::Offline)?;
            thread != CodexThreadState::Excluded
        }
    };
    Ok(included.then_some(proofs))
}

#[cfg(test)]
#[path = "tests/authority_integration_tests.rs"]
mod tests;
