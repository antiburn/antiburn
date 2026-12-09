//! Provide current device authority to the standalone capture worker.

use super::super::{
    Controller,
    engine::SharedEngine,
    folder_catalog::{verify_delivery_folders, verify_delivery_live_origins},
};
use antiburn_cloud_capture::{CaptureSourceKind, TransportError};
use antiburn_cloud_sync::{
    policy::{PolicyOwner, PolicyStore},
    queue::Delivery,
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
        start();
        Ok(())
    }
}

#[async_trait::async_trait]
impl Authority for DesktopAuthority {
    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError> {
        if !upload_allowed(&self.0, delivery)? || !source_allowed(&self.0, delivery)? {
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
        let app = self.0.clone();
        let selected = delivery.clone();
        let generation = app
            .state::<Controller>()
            .account_generation
            .load(Ordering::Acquire);
        let read = app.state::<Controller>().reads.clone();
        let fence = AccountRequestFence {
            app: app.clone(),
            generation,
        };
        let bearer = read
            .run(move || {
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
                if !reconcile {
                    match source_allowed(&app, &delivery) {
                        Ok(true) => {}
                        Ok(false) => return Ok(Err(TransportError::Unauthorized)),
                        Err(error) => return Ok(Err(error)),
                    }
                }
                Ok(Ok(bearer))
            })
            .await
            .map_err(|_| TransportError::Offline)??;
        if !reconcile && !verify_delivery_live_origins(delivery).await {
            return Err(TransportError::Unauthorized);
        }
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

fn upload_allowed(app: &AppHandle, delivery: &Delivery) -> Result<bool, TransportError> {
    let owner = PolicyOwner {
        resource: delivery.service.resource.clone(),
        issuer: delivery.service.issuer.clone(),
        account_id: delivery.identity.account_id.clone(),
    };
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

fn source_allowed(app: &AppHandle, delivery: &Delivery) -> Result<bool, TransportError> {
    use antiburn_local::discovery::{
        agents::codex::{CodexState, CodexThreadState, codex_thread_state_for_root},
        source_path_access,
    };
    let path = &delivery.locator.location;
    let store = app.state::<crate::store::Store>();
    let local = store
        .repository_policy_snapshot()
        .map_err(|_| TransportError::Offline)?;
    if !source_path_access(path).is_allowed()
        || local.ignored_paths.iter().any(|ignored| {
            let ignored = Path::new(ignored);
            path.starts_with(ignored)
                || delivery
                    .folder_proofs
                    .iter()
                    .any(|folder| folder.path.starts_with(ignored))
                || delivery
                    .pi_origin_cwd
                    .as_ref()
                    .is_some_and(|cwd| cwd.starts_with(ignored))
        })
        || !verify_delivery_folders(delivery, &local.granted_dirs)
    {
        return Ok(false);
    }
    if delivery.locator.format != CaptureSourceKind::CodexJsonl {
        return Ok(true);
    }
    let Some(root) = path
        .ancestors()
        .skip(1)
        .find(|folder| folder.ends_with("sessions"))
    else {
        return Ok(false);
    };
    let thread = codex_thread_state_for_root(root, &delivery.locator.native_session_id)
        .map_err(|_| TransportError::Offline)?;
    let scope = &delivery.locator.source_scope_id;
    let db = store.lock();
    match thread {
        CodexState::Missing => {
            let known: bool = db
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM cloud_codex_state_seen WHERE scope = ?1)",
                    [scope],
                    |row| row.get(0),
                )
                .map_err(|_| TransportError::Offline)?;
            Ok(!known)
        }
        CodexState::Present(thread) => {
            db.execute(
                "INSERT OR IGNORE INTO cloud_codex_state_seen (scope) VALUES (?1)",
                [scope],
            )
            .map_err(|_| TransportError::Offline)?;
            let thread = thread.map_err(|_| TransportError::Offline)?;
            Ok(thread != CodexThreadState::Excluded)
        }
    }
}
