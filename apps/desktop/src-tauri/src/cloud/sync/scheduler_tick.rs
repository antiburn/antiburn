//! Schedule Cloud turns without holding the sync worker between turns.

use super::{Policy, Runner, State, emit_status, turn_team_workspace};
use crate::{
    cloud::{
        Controller, emit_snapshot,
        engine::{RequestAuthority, SharedEngine},
        ensure_cloud_setup, snapshot,
    },
    store::Store,
};
use std::{sync::atomic::Ordering, time::Duration};
use tauri::{AppHandle, Manager};
use tokio::{sync::Notify, time::Instant};

const CONTINUATION_DELAY: Duration = Duration::from_millis(50);
const SYNC_TICK_DELAY: Duration = Duration::from_secs(2);

impl Runner {
    /// A successful chunk or a bounded source scan can request a short turn.
    /// The next turn checks the current grant, device switch and policy again.
    pub(super) fn discovery_continuation_due(&self) -> bool {
        (self.continue_upload
            || (self.continue_discovery
                && (self.waiting_inventory.is_some()
                    || (self.discovery_cursor.is_some() && self.candidates.is_empty()))))
            && self.state != State::StorageUnavailable
    }

    /// Recount saved jobs on the regular tick and when discovery or transfer advances.
    pub(super) fn should_report_turn(&self, regular_tick: bool, failed: bool) -> bool {
        regular_tick || failed || !self.saved_job_page_only || self.last_status.is_none()
    }
}

/// Short turns rotate among ready continuations without moving the regular cursor.
#[derive(Default)]
pub(super) struct TeamTurnCursors {
    regular: Option<String>,
    short: Option<String>,
}

impl TeamTurnCursors {
    /// Destinations arrive in ID order. Wrap only within the current turn's list.
    pub(super) fn next<'a>(
        &mut self,
        destinations: &[&'a Policy],
        regular_tick: bool,
    ) -> Option<&'a Policy> {
        let cursor = if regular_tick {
            &mut self.regular
        } else {
            &mut self.short
        };
        let policy = destinations
            .iter()
            .copied()
            .find(|policy| {
                cursor
                    .as_ref()
                    .is_none_or(|previous| &policy.destination_id > previous)
            })
            .or_else(|| destinations.first().copied())?;
        *cursor = Some(policy.destination_id.clone());
        Some(policy)
    }
}

/// Start once from Cloud initialization, regardless of renderer lifetime.
/// Wait for the previous turn before requesting another.
pub(in crate::cloud) fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        let mut next_tick = Instant::now() + SYNC_TICK_DELAY;
        let mut continue_work = false;
        loop {
            let controller = app.state::<Controller>();
            let regular_tick =
                wait_for_sync_tick(&controller.sync.wake, next_tick, continue_work).await;
            let content_generation = controller.sync.generation.load(Ordering::Acquire);
            let worker_app = app.clone();
            continue_work = controller
                .sync_work
                .run(move || run_tick(&worker_app, regular_tick, content_generation))
                .await
                .unwrap_or(false);
            if regular_tick {
                next_tick = Instant::now() + SYNC_TICK_DELAY;
            }
        }
    });
}

/// Controls and the regular deadline take priority over short upload and discovery turns.
async fn wait_for_sync_tick(wake: &Notify, next_tick: Instant, continue_work: bool) -> bool {
    tokio::select! {
        biased;
        _ = wake.notified() => true,
        _ = tokio::time::sleep_until(next_tick) => true,
        _ = tokio::time::sleep(CONTINUATION_DELAY), if continue_work => false,
    }
}

/// Short ticks serve only runners that yielded after a chunk or a discovery slice.
fn run_tick(app: &AppHandle, regular_tick: bool, content_generation: u64) -> Result<bool, String> {
    let controller = app.state::<Controller>();
    let account_generation = controller.account_generation.load(Ordering::Acquire);
    let mut engine =
        SharedEngine::new(&controller.engine, account_generation).with_session_sync_app(app);
    let mut runner = controller
        .sync
        .runner
        .lock()
        .map_err(|_| "Cloud sync is unavailable.")?;
    let store = app.state::<Store>();
    let setup_failed = ensure_cloud_setup(&controller.setup_ready, &store).is_err();
    let engine_generation = engine
        .with_engine(|engine| engine.generation)
        .map_err(|_| "Cloud is unavailable.")?;
    let current = || {
        controller.account_generation.load(Ordering::Acquire) == account_generation
            && controller.sync.generation.load(Ordering::Acquire) == content_generation
    };
    let account_current = || {
        engine_generation == account_generation
            && controller.account_generation.load(Ordering::Acquire) == account_generation
    };
    let upload_current = || controller.sync.device_admission_open() && current();
    let device_enabled = if setup_failed {
        Err("Could not read Cloud upload controls.".into())
    } else {
        controller.sync.device_upload_enabled(&store)
    };
    let mut host = controller
        .capture
        .lock()
        .map_err(|_| "Session capture is unavailable.")?;
    let mut project_cache = controller
        .project_cache
        .lock()
        .map_err(|_| "Project discovery is unavailable.")?;
    let mut personal_continues = false;
    if regular_tick || runner.discovery_continuation_due() {
        let failed = device_enabled.is_err()
            || runner
                .turn(
                    &store,
                    &mut host,
                    &mut engine,
                    &upload_current,
                    (&account_current, None),
                    &mut project_cache,
                )
                .is_err();
        if current() && runner.should_report_turn(regular_tick, failed) {
            let value =
                runner.report_status(&store, &mut host, &engine, failed, &account_current, |_| {});
            engine
                .with_engine(|engine| {
                    if !current() {
                        return;
                    }
                    emit_status(
                        app,
                        account_generation,
                        value.with_device_upload_enabled(matches!(device_enabled, Ok(true))),
                    );
                    emit_snapshot(app, snapshot(app, engine));
                })
                .map_err(|_| "Cloud is unavailable.")?;
        }
        personal_continues = !failed && runner.discovery_continuation_due();
    }
    if !matches!(device_enabled, Ok(true)) || !upload_current() || !account_current() {
        return Ok(false);
    }
    let team_continues = turn_team_workspace(
        app,
        &store,
        &mut engine,
        &mut host,
        &mut project_cache,
        (&upload_current, &account_current),
        regular_tick,
    )?;
    Ok(upload_current() && account_current() && (personal_continues || team_continues))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test(flavor = "current_thread", start_paused = true)]
    async fn cloud_scheduler_short_ticks_do_not_delay_regular_ticks_or_control_changes() {
        let wake = Notify::new();
        let started = Instant::now();
        let next_tick = started + SYNC_TICK_DELAY;

        for _ in 0..2 {
            assert!(!wait_for_sync_tick(&wake, next_tick, true).await);
            assert!(Instant::now() < next_tick);
        }
        let before_wake = Instant::now();
        assert!(before_wake - started >= 2 * CONTINUATION_DELAY);
        wake.notify_one();
        assert!(wait_for_sync_tick(&wake, next_tick, true).await);
        assert_eq!(Instant::now(), before_wake);

        assert!(wait_for_sync_tick(&wake, next_tick, false).await);
        assert!(Instant::now() >= next_tick);
        assert!(wait_for_sync_tick(&wake, next_tick, true).await);
    }
}
