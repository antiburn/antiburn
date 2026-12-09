//! Provide current device authority to the standalone capture worker.

use super::super::{Controller, engine::SharedEngine};
use antiburn_cloud_capture::TransportError;
use antiburn_cloud_sync::{
    policy::{PolicyOwner, PolicyStore},
    queue::Delivery,
    transport::{Authority, Operation},
};
use std::sync::atomic::Ordering;
use tauri::{AppHandle, Manager};

/// Only the Desktop shell can open the device credentials. The worker asks
/// for current authority for the exact original delivery before each request.
pub(super) struct DesktopAuthority(pub(super) AppHandle);

#[async_trait::async_trait]
impl Authority for DesktopAuthority {
    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError> {
        if !antiburn_local::discovery::source_path_access(&delivery.locator.location).is_allowed()
            || !upload_allowed(&self.0, delivery)?
        {
            return Err(TransportError::Unauthorized);
        }
        Ok(())
    }

    async fn authorize(
        &self,
        delivery: &Delivery,
        operation: Operation,
    ) -> Result<String, TransportError> {
        let app = self.0.clone();
        let delivery = delivery.clone();
        let generation = app
            .state::<Controller>()
            .account_generation
            .load(Ordering::Acquire);
        let read = app.state::<Controller>().reads.clone();
        read.run(move || {
            let controller = app.state::<Controller>();
            let reconcile = matches!(
                operation,
                Operation::ReconcileReserve | Operation::ReconcileStatus | Operation::Cancel
            );
            let current = || {
                controller.account_generation.load(Ordering::Acquire) == generation
                    && (reconcile || upload_allowed(&app, &delivery).unwrap_or(false))
            };
            let mut engine = SharedEngine::new(&controller.engine, generation);
            Ok(engine.capture_token(&delivery, &current))
        })
        .await
        .map_err(|_| TransportError::Offline)?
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
    let saved = super::read_saved(&transaction, &owner).map_err(|_| TransportError::Offline)?;
    if saved.paused {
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
