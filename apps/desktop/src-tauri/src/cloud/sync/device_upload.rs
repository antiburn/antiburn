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
        return pause(scheduler, store, expected_pause);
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

/// Save Pause for the current request. Superseded requests leave the new fence
/// alone. A failed write fences uploads until a later Pause or Resume succeeds.
pub(super) fn pause(
    scheduler: &Scheduler,
    store: &Store,
    expected_pause: u64,
) -> Result<(), String> {
    if scheduler.device_pause.load(Ordering::Acquire) != expected_pause {
        return Ok(());
    }
    store.set_cloud_device_upload_enabled(false).map_err(|_| {
        scheduler.fail_device_switch(expected_pause);
        SAVE_FAILED
    })?;
    scheduler.confirm_device_switch(expected_pause);
    Ok(())
}

/// Reject ON while a Pause is pending. A failed write keeps admission closed
/// until a durable retry succeeds. A newer Pause always owns its own fence.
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
        Ok(true) => {
            scheduler.confirm_device_switch(expected_pause);
            Ok(())
        }
        Ok(false) => Err(CHANGED.into()),
        Err(_) => {
            scheduler.fail_device_switch(expected_pause);
            Err(SAVE_FAILED.into())
        }
    }
}
