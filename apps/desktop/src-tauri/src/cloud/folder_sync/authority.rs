//! Provide current device authority to the standalone capture worker.

use super::super::{
    Controller,
    engine::SharedEngine,
    folder_catalog::{verify_delivery_folders, verify_delivery_live_origins},
};
use super::source_scan::matching_store;
use antiburn_cloud_capture::{CaptureSourceKind, TransportError};
use antiburn_cloud_sync::{
    policy::{PolicyOwner, PolicyStore},
    queue::{Delivery, LiveOriginProof, Queue, Service},
    transport::{Authority, Operation, RequestAuthorization, RequestFence},
};
use std::{
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};
use tauri::{AppHandle, Manager};

/// Only the Desktop shell can open the device credentials. The worker asks
/// for current authority for the exact original delivery before each request.
pub(super) struct DesktopAuthority(pub(super) AppHandle);

struct AccountRequestFence {
    app: AppHandle,
    generation: u64,
    verified_policy: Option<(PolicyOwner, i64)>,
    admitted: AtomicBool,
    upload: Option<(Service, String, String)>,
}

impl RequestFence for AccountRequestFence {
    fn admit(&self, start: &mut dyn FnMut()) -> Result<(), TransportError> {
        let controller = self.app.state::<Controller>();
        let _admission = controller
            .account_admission
            .try_lock()
            .map_err(|_| TransportError::Backpressure)?;
        if controller.account_generation.load(Ordering::Acquire) != self.generation {
            return Err(TransportError::Unauthorized);
        }
        // The first poll runs under the queue writer lock. A change to the
        // policy cannot substitute a different route after the host checks it.
        if !self.admitted.load(Ordering::Relaxed)
            && let Some((owner, revision)) = &self.verified_policy
        {
            let store = self.app.state::<crate::store::Store>();
            let mut connection = store.lock();
            let tx = connection
                .transaction()
                .map_err(|_| TransportError::Offline)?;
            if PolicyStore::revision(&tx, owner).map_err(|_| TransportError::Offline)? != *revision
            {
                return Err(TransportError::Backpressure);
            }
        }
        self.admitted.store(true, Ordering::Relaxed);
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
                    let store = app.state::<crate::store::Store>();
                    let mut connection = store.lock();
                    let tx = connection
                        .transaction()
                        .map_err(|_| "Could not check Cloud policy.")?;
                    let revision = Queue::verified_routes_in(&tx, &delivery, proofs.cwd, &origins)
                        .map_err(|_| "Could not check Cloud policy.")?;
                    Ok(revision.map(|revision| (owner, revision)))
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
            admitted: AtomicBool::new(false),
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
        let https = origin.starts_with("https://");
        let local = cfg!(debug_assertions) && origin == delivery.service.resource;
        if path.starts_with('/') && (https || local) && upload_allowed(&self.0, delivery)? {
            Ok(())
        } else {
            Err(TransportError::Unauthorized)
        }
    }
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
    if !source_path_access(path).is_allowed() || is_ignored(path) {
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
    let proofs = SourceProofs { cwd, live_origins };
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
