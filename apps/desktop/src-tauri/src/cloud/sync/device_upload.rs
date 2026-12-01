//! Device upload preference writes under the sync worker permit.

use super::{Controller, DestinationBinding, Engine, Ordering, Scheduler, Store};

const CHANGED: &str = "Cloud account or upload controls changed. Try again.";
const SAVE_FAILED: &str = "Could not save Cloud upload controls.";

/// Keep OFF independent of account access. Release the engine lock before the
/// caller reads status, which also needs that lock.
pub(super) fn save_switch(
    controller: &Controller,
    store: &Store,
    enabled: bool,
    binding: Option<&DestinationBinding>,
    expected_pause: u64,
    account_generation: u64,
) -> Result<(), String> {
    let scheduler = &controller.sync;
    if !enabled {
        if scheduler.device_pause.load(Ordering::Acquire) != expected_pause {
            return Ok(());
        }
        store
            .set_cloud_device_upload_enabled(false)
            .map_err(|_| SAVE_FAILED)?;
        // A newer OFF still owns its fence. This write already saved OFF.
        let _ = scheduler.confirm_device_pause(expected_pause);
        return Ok(());
    }

    let binding = binding.ok_or("Connect to your Personal workspace to turn on Cloud uploads.")?;
    let engine = controller
        .engine
        .lock()
        .map_err(|_| "Cloud is unavailable.")?;
    resume(
        scheduler,
        store,
        &engine,
        binding,
        expected_pause,
        account_generation,
        || controller.account_generation.load(Ordering::Acquire) == account_generation,
    )
}

/// Accept ON only after the latest OFF is saved. A newer OFF fences uploads
/// even if it arrives just after ON is accepted inside the transaction.
pub(super) fn resume(
    scheduler: &Scheduler,
    store: &Store,
    engine: &Engine,
    binding: &DestinationBinding,
    expected_pause: u64,
    account_generation: u64,
    account_current: impl Fn() -> bool,
) -> Result<(), String> {
    let current = || {
        engine.generation == account_generation
            && engine
                .session()
                .is_some_and(|session| binding.matches(session))
            && scheduler.allows_device_resume(expected_pause)
            && account_current()
    };
    if !current() {
        return Err(CHANGED.into());
    }
    match store.resume_cloud_device_uploads(current, || {
        scheduler.allows_device_resume(expected_pause) && account_current()
    }) {
        Ok(true) => Ok(()),
        Ok(false) => Err(CHANGED.into()),
        Err(_) => {
            // Keep admission closed if the store cannot confirm the commit.
            scheduler.device_pause.fetch_or(1, Ordering::AcqRel);
            Err(SAVE_FAILED.into())
        }
    }
}
