//! The background live-usage and milestone monitor.
//!
//! The milestone engine ([`crate::provider_usage::live::milestones`])
//! evaluates whatever the registered sources report — and those now report
//! something: the Usage surface shows a provider's own limits, asked for
//! directly with the reader's own credentials.
//!
//! `AppSettings::live_usage_active` gates provider requests and milestone
//! notifications. It requires both the Usage switch and an explicit start
//! from setup or Settings. Setup can start live usage before it finishes.

use std::future;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tauri::{AppHandle, Emitter, Manager};

use crate::dto::{LiveUsageFreshness, LiveUsageSummary};
use crate::provider_usage;
use crate::provider_usage::codex_rollout_history::{self, RolloutImportBatch};
use crate::provider_usage::live::working_week::WorkingClock;
use crate::store::Store;

/// Emitted after a provider refresh replaces the cached live-usage snapshot.
pub const EVENT_CHANGED: &str = "live-usage:changed";

/// Where the last complete view payload survives an application restart.
const SNAPSHOT_KEY: &str = "internal:liveUsageSnapshotV2";

/// The last webview-reported UTC offset used to derive local-day metrics.
const UTC_OFFSET_KEY: &str = "internal:liveUsageUtcOffsetMinutes";

/// How often the monitor refreshes its snapshot and checks milestones.
const TICK: Duration = Duration::from_secs(300);

/// Let the first scans land before judging anything.
const STARTUP_DELAY: Duration = Duration::from_secs(120);

/// How fresh a reading the background pass asks each source's cooldown for.
///
/// Match the monitor tick so each pass can fetch when no newer foreground
/// reading exists. The shared source cooldown still caps background traffic
/// at one provider request per tick. See
/// `crate::commands::POPOVER_LIVE_USAGE_MAX_AGE` for the visible refresh budget.
const BACKGROUND_MAX_AGE: Duration = TICK;

/// Delay a continued rollout-history batch so other local work runs first.
const ROLLOUT_CONTINUATION_DELAY: Duration = Duration::from_millis(250);

/// Spawn the monitor loop; the handle joins the shell's scheduler registry.
///
/// Each tick runs one Codex rollout-history import batch ahead of the usual
/// pass. A large or newly discovered rollout file rarely finishes in one
/// batch; when it reports more work, the loop wakes again after
/// [`ROLLOUT_CONTINUATION_DELAY`] (or at its own retry time) instead of
/// waiting for the next full tick, so a big backlog drains in a handful of
/// seconds rather than a handful of `TICK`s.
pub fn spawn_scheduler(app: &AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let mut interval =
            tokio::time::interval_at(tokio::time::Instant::now() + STARTUP_DELAY, TICK);
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut rollout_due = None;
        let mut imported = false;
        loop {
            let batch = tokio::select! {
                _ = interval.tick() => {
                    rollout_due = None;
                    let worker = app.clone();
                    let batch = blocking::run(move |blocking| run_pass(&worker, blocking)).await;
                    if batch.is_some() && app.try_state::<Store>()
                        .is_some_and(|store| store.settings_snapshot().live_usage_active())
                    {
                        refresh_automatically(app.clone(), BACKGROUND_MAX_AGE).await;
                    }
                    batch
                }
                _ = wait_for_rollout_continuation(rollout_due) => {
                    rollout_due = None;
                    let app = app.clone();
                    blocking::run(move |blocking| run_rollout_import(&app, blocking)).await
                }
            };
            let Some(batch) = batch else {
                continue;
            };
            imported |= batch.imported_observations > 0;
            // Learn once the import has nothing more to read at once, so the
            // Overview gets the new estimates without a wait for the next tick.
            if !batch.continue_soon && imported {
                imported = false;
                learn_after_usage_change(&app, true);
            }
            schedule_rollout_continuation(&mut rollout_due, batch);
        }
    })
}

async fn wait_for_rollout_continuation(due: Option<tokio::time::Instant>) {
    match due {
        Some(due) => tokio::time::sleep_until(due).await,
        None => future::pending::<()>().await,
    }
}

/// Note when the scheduler should wake early for another rollout-history
/// batch: sooner when the last one asked to continue, or at its own next
/// retry time when it deferred a source. Leaves `due` untouched otherwise.
fn schedule_rollout_continuation(
    due: &mut Option<tokio::time::Instant>,
    batch: RolloutImportBatch,
) {
    let now_epoch = crate::scan::unix_now();
    let delay = if batch.continue_soon {
        Some(ROLLOUT_CONTINUATION_DELAY)
    } else {
        batch.next_retry_epoch.map(|retry_epoch| {
            Duration::from_secs(retry_epoch.saturating_sub(now_epoch).max(1) as u64)
        })
    };
    let Some(next) = delay.map(|delay| tokio::time::Instant::now() + delay) else {
        return;
    };
    *due = Some(due.map_or(next, |current| current.min(next)));
}

/// The hop off the async runtime, and the proof that it happened.
///
/// A pass is blocking work end to end: it reads the store, and — through
/// [`provider_usage::live::sources`] — it asks a provider's endpoint with
/// `reqwest::blocking`. The second of those is not merely impolite on a
/// runtime worker, it is a panic: a blocking `reqwest` call builds and drops
/// a `tokio` runtime on the calling thread, and dropping a runtime from
/// inside an asynchronous context aborts with "Cannot drop a runtime in a
/// context where blocking is not allowed". Called inline, that panic unwound
/// the spawned task itself, so one tick took the whole milestone monitor
/// down for the rest of the process while the app carried on looking healthy.
///
/// So the hop is what makes a pass *correct*, not just what keeps a
/// fifteen-second request from stalling a worker — which is why it is a type
/// and not a convention. [`blocking::Thread`] has a private field and this
/// module is the only place that fills it, so [`run_pass`] cannot be reached
/// from the scheduler's task without going through [`blocking::run`] first.
/// A later refactor that drops the hop does not reintroduce the panic
/// quietly; it stops the crate compiling.
mod blocking {
    /// Proof that the holder is running where blocking is allowed.
    pub struct Thread(());

    /// Run `pass` on a blocking thread, and survive it failing.
    ///
    /// Awaiting the handle keeps ticks serialized the way calling the pass
    /// inline did, and folding the join error away means a pass that panics
    /// anyway costs one pass rather than every pass after it — `None` then,
    /// rather than the pass's own result.
    pub async fn run<F, T>(pass: F) -> Option<T>
    where
        F: FnOnce(Thread) -> T + Send + 'static,
        T: Send + 'static,
    {
        match tauri::async_runtime::spawn_blocking(move || pass(Thread(()))).await {
            Ok(value) => Some(value),
            Err(error) => {
                ::tracing::error!(event = "usage_alert_pass_failed", error = %error);
                None
            }
        }
    }
}

/// The registered live usage sources and the milestone engine's ledger.
///
/// Held as app state so both the milestone pass below and
/// [`crate::commands::refresh_live_usage`] read the same registry — one place
/// that knows what this build can prove.
pub struct LiveUsage {
    pub sources: Vec<Box<dyn provider_usage::live::LiveUsageSource>>,
    ledger: std::sync::Mutex<provider_usage::live::MilestoneLedger>,
    automatic: Arc<tokio::sync::Mutex<()>>,
    learning: std::sync::Mutex<LearningQueue>,
    summarizing: std::sync::Mutex<Option<CompletedRefresh>>,
    snapshot: std::sync::Mutex<LiveUsageSummary>,
    last_detection: std::sync::Mutex<provider_usage::live::DetectionMap>,
    utc_offset_minutes: std::sync::Mutex<i32>,
}

impl LiveUsage {
    pub fn new() -> LiveUsage {
        LiveUsage {
            sources: provider_usage::live::sources::registered(),
            ledger: std::sync::Mutex::default(),
            automatic: Arc::default(),
            learning: std::sync::Mutex::default(),
            summarizing: std::sync::Mutex::default(),
            snapshot: std::sync::Mutex::default(),
            last_detection: std::sync::Mutex::default(),
            utc_offset_minutes: std::sync::Mutex::default(),
        }
    }

    /// Start with the last snapshot that the local store can read.
    pub fn from_store(store: &Store) -> LiveUsage {
        let live = LiveUsage::new();
        let mut snapshot: LiveUsageSummary = store
            .internal_value(SNAPSHOT_KEY)
            .and_then(|raw| serde_json::from_str(&raw).ok())
            .unwrap_or_default();
        for provider in &mut snapshot.providers {
            provider.freshness = LiveUsageFreshness::Stale;
        }
        let now = time::OffsetDateTime::now_utc();
        if !snapshot.providers.is_empty() {
            snapshot.generated_at = crate::store::iso_from_epoch(Some(now.unix_timestamp()));
        }
        provider_usage::live::clear_expired_window_figures(&mut snapshot, now);
        live.replace_snapshot(snapshot, None);
        *live
            .utc_offset_minutes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = store
            .internal_value(UTC_OFFSET_KEY)
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
        live
    }

    /// Return the cached snapshot without reading a provider.
    pub fn snapshot(&self) -> LiveUsageSummary {
        self.snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Return cached detection without reading provider metadata.
    pub fn detection_snapshot(&self) -> provider_usage::live::DetectionMap {
        self.last_detection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    pub fn store_detection(&self, map: provider_usage::live::DetectionMap) {
        *self
            .last_detection
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = map;
    }

    /// Replace and persist the snapshot produced by one complete refresh.
    pub fn replace_snapshot(&self, snapshot: LiveUsageSummary, store: Option<&Store>) {
        *self
            .snapshot
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.clone();
        if let Some(store) = store
            && let Ok(raw) = serde_json::to_string(&snapshot)
        {
            store.set_internal_value(SNAPSHOT_KEY, &raw);
        }
    }

    /// Return the last offset reported by a webview.
    pub fn utc_offset_minutes(&self) -> i32 {
        *self
            .utc_offset_minutes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Remember the offset that local-day metrics must use.
    pub fn set_utc_offset_minutes(&self, value: i32, store: Option<&Store>) {
        let mut current = self
            .utc_offset_minutes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *current == value {
            return;
        }
        *current = value;
        if let Some(store) = store {
            store.set_internal_value(UTC_OFFSET_KEY, &value.to_string());
        }
    }
}

impl Default for LiveUsage {
    fn default() -> LiveUsage {
        LiveUsage::new()
    }
}

fn run_pass(app: &AppHandle, _blocking: blocking::Thread) -> RolloutImportBatch {
    let batch = run_rollout_import_inner(app);
    let Some(store) = app.try_state::<Store>() else {
        return batch;
    };
    // Pricing updates can reopen old periods without a scan or a live reading.
    // Exclude the recent recompute window when checking for unfinished work.
    if !batch.continue_soon && batch.imported_observations == 0 {
        let pending = match store.provider_limit_candidate_periods(i64::MAX) {
            Ok(periods) => !periods.is_empty(),
            Err(error) => {
                ::tracing::warn!(event = "limit_factor_pending_lookup_failed", error = %error);
                return batch;
            }
        };
        learn_after_usage_change(app, pending);
        #[cfg(feature = "analytics")]
        if !pending && crate::analytics::allowed(app) {
            report_quiet_quota_windows(app, &store);
        }
    }
    batch
}

/// A reset can close an observed window without a new reading or a turn.
/// Keep the same evidence and consent gates as the learning pass.
#[cfg(feature = "analytics")]
fn report_quiet_quota_windows(app: &AppHandle, store: &Store) {
    let live = app.state::<LiveUsage>();
    {
        let queue = live.learning.lock().unwrap_or_else(|e| e.into_inner());
        if queue.active || queue.dirty {
            return;
        }
    }
    let scan = app.state::<crate::scan::ScanController>();
    let worker = app.state::<crate::insights_worker::WorkerHandle>();
    let generation = worker.index_generation();
    let now = crate::scan::unix_now();
    let lanes = match provider_usage::factor::recent_quota_lanes(store, now) {
        Ok(lanes) => lanes,
        Err(error) => {
            ::tracing::warn!(event = "quota_window_lookup_failed", error = %error);
            return;
        }
    };
    if !lanes.is_empty()
        && evidence_ready_for_learning(&scan, &worker, store)
        && worker.index_generation() == generation
    {
        crate::analytics::record_quota_window_closed(app, store, &lanes, now);
    }
}

/// The event that tells each webview that the limit estimates changed.
/// Mirrors `LIMIT_ESTIMATES_CHANGED_EVENT` in `src/lib/ipc.ts`.
pub(crate) const LIMIT_ESTIMATES_CHANGED_EVENT: &str = "limit-estimates:changed";

/// One worker owns all requests for this app. A new generation needs a first
/// pass even if discovery reused every session.
#[derive(Default)]
struct LearningQueue {
    generation: Option<u64>,
    dirty: bool,
    active: bool,
    wake: bool,
}

impl LearningQueue {
    fn request(&mut self, generation: u64, changed: bool) -> bool {
        self.dirty |= changed || self.generation != Some(generation);
        self.generation = Some(generation);
        if self.active {
            self.wake = true;
            return false;
        }
        self.active = self.dirty;
        self.active
    }

    fn begin(&mut self) -> Option<u64> {
        self.dirty = false;
        self.wake = false;
        self.generation
    }

    /// Retry a blocked pass on the next wake. Inputs that arrived during
    /// the pass already supplied that wake, so keep the worker for them.
    fn finish(&mut self, complete: bool) -> bool {
        self.dirty |= !complete;
        self.active = self.dirty && self.wake;
        self.active
    }
}

/// Run on a blocking thread. Only a committed point change invalidates estimates.
fn learn_limit_factors(app: &AppHandle, generation: u64) -> bool {
    let (Some(scan), Some(worker), Some(store)) = (
        app.try_state::<crate::scan::ScanController>(),
        app.try_state::<crate::insights_worker::WorkerHandle>(),
        app.try_state::<Store>(),
    ) else {
        return false;
    };
    if worker.index_generation() != generation
        || !evidence_ready_for_learning(&scan, &worker, &store)
    {
        return false;
    }
    let now = crate::scan::unix_now();
    let pass = provider_usage::factor::learn(&store, now);
    if worker.index_generation() != generation {
        return false;
    }
    if pass.changed {
        let _ = app.emit(LIMIT_ESTIMATES_CHANGED_EVENT, ());
    }
    crate::analytics::record_limit_factor_observed(app, &pass.learned);
    crate::analytics::record_quota_window_closed(app, &store, &pass.touched, now);
    pass.complete
}

fn evidence_ready_for_learning(
    scan: &crate::scan::ScanController,
    worker: &crate::insights_worker::WorkerHandle,
    store: &Store,
) -> bool {
    scan.first_current_pass_done()
        && !worker.backlog_active()
        && store
            .pending_evidence_count(&crate::agents::evidence_cohort())
            .is_ok_and(|pending| pending == 0)
}

/// Retry pending work even if a provider returned its cached reading.
pub(crate) fn learn_after_usage_change(app: &AppHandle, changed: bool) {
    if let Some(worker) = app.try_state::<crate::insights_worker::WorkerHandle>() {
        learn_after_scan(app, worker.index_generation(), changed);
    }
}

/// Published turns can change a recent estimate without a new meter reading.
pub(crate) fn learn_after_data_settles(app: &AppHandle, generation: u64) {
    learn_after_scan(app, generation, true);
}

/// Coalesce scan, publication and usage requests before any database work.
pub(crate) fn learn_after_scan(app: &AppHandle, generation: u64, changed: bool) {
    let Some(live) = app.try_state::<LiveUsage>() else {
        return;
    };
    {
        let mut queue = live.learning.lock().unwrap_or_else(|e| e.into_inner());
        if app
            .state::<crate::insights_worker::WorkerHandle>()
            .index_generation()
            != generation
            || !queue.request(generation, changed)
        {
            return;
        }
    }
    let app = app.clone();
    drop(tauri::async_runtime::spawn(async move {
        let live = app.state::<LiveUsage>();
        loop {
            let worker = app.clone();
            let complete = blocking::run(move |_| {
                let live = worker.state::<LiveUsage>();
                let generation = live
                    .learning
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .begin();
                generation.is_some_and(|generation| learn_limit_factors(&worker, generation))
            })
            .await
            .unwrap_or(false);
            if !live
                .learning
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .finish(complete)
            {
                break;
            }
        }
    }));
}

/// Run one Codex rollout-history import batch on its own, for the
/// scheduler's continuation wake-up between full ticks.
fn run_rollout_import(app: &AppHandle, _blocking: blocking::Thread) -> RolloutImportBatch {
    run_rollout_import_inner(app)
}

fn run_rollout_import_inner(app: &AppHandle) -> RolloutImportBatch {
    let Some(store) = app.try_state::<Store>() else {
        return RolloutImportBatch::default();
    };
    let now = crate::scan::unix_now();
    match codex_rollout_history::import_rollout_batch(store.inner(), now) {
        Ok(batch) => batch,
        Err(_) => {
            ::tracing::warn!(event = "codex_rollout_history_import_failed");
            RolloutImportBatch::default()
        }
    }
}

/// Admit one automatic job to the blocking pool. Take the shared collection
/// lock only inside the worker, since foreground workers can wait for it.
async fn refresh_automatically(app: AppHandle, max_age: Duration) {
    let requested = Instant::now();
    let Some(live) = app.try_state::<LiveUsage>() else {
        return;
    };
    let permit = live.automatic.clone().lock_owned().await;
    blocking::run(move |_| {
        let _permit = permit;
        let live = app.state::<LiveUsage>();
        collect_and_publish(&app, &live, requested, max_age, None);
    })
    .await;
}

/// How stale a reading a preference repaint accepts.
///
/// A preference changes the arithmetic, not the readings. Accept any reading
/// the sources already hold, so the repaint reuses them instead of asking a
/// provider again. A source that has not polled since launch holds no reading
/// to reuse and does fetch once. The cooldown then makes the next scheduled
/// pass skip that source, so the request count stays the same.
const REPAINT_MAX_AGE: Duration = Duration::from_secs(86_400);

/// Publish the held readings again after a preference changed their arithmetic.
///
/// The working week moves the pace marker, the pace verdict, and the runway on
/// every weekly window. The shell computes all three, so the tray and each
/// webview keep the previous figures until the next collection. This repaints
/// them at once instead.
///
/// The settings transition runs on the main thread. Queue the repaint there
/// and read the latest preferences after any active collection finishes.
pub(crate) fn republish_after_settings_change(app: &AppHandle) {
    drop(tauri::async_runtime::spawn(refresh_automatically(
        app.clone(),
        REPAINT_MAX_AGE,
    )));
}

/// Keep the previous reading of a provider whose check failed for a reason
/// that passes by itself.
///
/// A source keeps its last good reading in memory through a failure. After a
/// restart that memory is empty, so the first failed pass has no reading, and
/// the reading restored from the store would be replaced by nothing. This
/// function keeps the previous reading, marked stale, next to the error. It
/// does not keep a reading when the reader must sign in again or turned the
/// meter off: those states have a sign-in error or no error at all.
fn carry_forward_readings(summary: &mut LiveUsageSummary, previous: &LiveUsageSummary) {
    let carried: Vec<_> = summary
        .errors
        .iter()
        .filter(|error| provider_usage::live::failure_is_recoverable(error))
        .filter(|error| {
            !summary
                .providers
                .iter()
                .any(|provider| provider.provider == error.provider)
        })
        .filter_map(|error| {
            previous
                .providers
                .iter()
                .find(|provider| provider.provider == error.provider)
        })
        .map(|provider| crate::dto::LiveProviderUsage {
            freshness: LiveUsageFreshness::Stale,
            ..provider.clone()
        })
        .collect();
    summary.providers.extend(carried);
    if let Ok(at) = time::OffsetDateTime::parse(
        &summary.generated_at,
        &time::format_description::well_known::Rfc3339,
    ) {
        provider_usage::live::clear_expired_window_figures(summary, at);
    }
}

/// Only concurrent requests can share a publication. A repaint can accept
/// older readings than a foreground poll, but cannot satisfy that poll.
struct CompletedRefresh {
    finished: Instant,
    max_age: Duration,
    offset: i32,
    settings: crate::store::AppSettings,
}

impl CompletedRefresh {
    fn covers(
        &self,
        requested: Instant,
        max_age: Duration,
        offset: i32,
        settings: &crate::store::AppSettings,
    ) -> bool {
        self.finished >= requested
            && self.max_age <= max_age
            && self.offset == offset
            && &self.settings == settings
    }
}

/// Collect, publish, and evaluate one live-usage reading on a blocking thread.
///
/// Every app-level refresh uses this path. This keeps milestone evaluation at
/// the collection boundary, including when the visible popover finds a crossing
/// between background ticks.
pub(crate) fn refresh_publish_and_evaluate(
    app: &AppHandle,
    max_age: Duration,
    utc_offset_minutes: Option<i32>,
) -> LiveUsageSummary {
    let Some(live) = app.try_state::<LiveUsage>() else {
        let now = crate::scan::unix_now();
        return LiveUsageSummary {
            generated_at: crate::store::iso_from_epoch(Some(now)),
            ..LiveUsageSummary::default()
        };
    };
    collect_and_publish(app, &live, Instant::now(), max_age, utc_offset_minutes)
}

/// Serialize provider access through publication. A queued caller can use
/// the last result only if its freshness and local settings still match.
fn collect_and_publish(
    app: &AppHandle,
    live: &LiveUsage,
    requested: Instant,
    max_age: Duration,
    utc_offset_minutes: Option<i32>,
) -> LiveUsageSummary {
    let mut completed = live
        .summarizing
        .lock()
        .unwrap_or_else(|error| error.into_inner());
    // Read after the lock because another collection can hold it through a request.
    let now = crate::scan::unix_now();
    let store = app.try_state::<Store>();
    if let Some(offset) = utc_offset_minutes {
        live.set_utc_offset_minutes(offset, store.as_deref());
    }
    let offset_minutes = live.utc_offset_minutes();
    if let (Some(last), Some(store)) = (completed.as_ref(), store.as_deref())
        && last.covers(
            requested,
            max_age,
            offset_minutes,
            &store.settings_snapshot(),
        )
    {
        let summary = live.snapshot();
        #[cfg(debug_assertions)]
        let summary = crate::tray::simulate_codex_only(app, summary);
        return summary;
    }
    *completed = None;
    let settings = store.as_deref().and_then(|store| store.settings().ok());
    let online = settings
        .as_ref()
        .is_some_and(|settings| settings.live_usage_active());
    let hidden = settings
        .as_ref()
        .map(|settings| &settings.live_usage_hidden_providers)
        .cloned()
        .unwrap_or_default();
    let detection = provider_usage::live::detect_all(&live.sources, online);
    live.store_detection(detection.clone());
    let collected = provider_usage::live::sources::collect(&live.sources, online, &hidden, max_age);
    // Take the outcomes on every pass, so that none waits for consent.
    #[cfg(feature = "analytics")]
    for source in &live.sources {
        crate::analytics::record_claude_login_observations(app, &source.take_login_observations());
    }
    // An unreadable preference counts every day, which is the behaviour before
    // this setting existed.
    let week = settings
        .as_ref()
        .map(|settings| settings.working_week)
        .unwrap_or_default();
    let offset = provider_usage::live::working_week::offset_from_minutes(offset_minutes);
    let snapshots: Vec<provider_usage::live::milestones::LiveUsageSnapshot> = collected
        .snapshots
        .iter()
        .map(|snapshot| milestone_snapshot(snapshot, week, offset))
        .collect();
    // Every provider this pass actually published a snapshot for, not only
    // Claude — `collected.snapshots` already excludes a hidden or offline
    // provider (see `sources::collect`), and a provider that failed this
    // pass has no entry here at all.
    crate::analytics::record_usage_observed(app, &collected.snapshots);
    let mut summary = provider_usage::live::summarize_collected(
        collected,
        provider_usage::live::roster(&live.sources, &hidden, &detection),
        store.as_deref(),
        Some(app),
        now,
        offset_minutes,
    );
    carry_forward_readings(&mut summary, &live.snapshot());
    live.replace_snapshot(summary.clone(), store.as_deref());
    crate::tray::sync_usage(
        app,
        &summary,
        settings
            .as_ref()
            .is_some_and(|settings| settings.live_usage_active()),
        false,
    );
    // The cache and the alerts keep every provider. Only the copy the views
    // read carries the simulation.
    #[cfg(debug_assertions)]
    let summary = crate::tray::simulate_codex_only(app, summary);
    let _ = app.emit(EVENT_CHANGED, &summary);
    if let Some(settings) = settings.as_ref() {
        evaluate_milestones(app, live, settings, &snapshots, now);
    }
    #[cfg(feature = "analytics")]
    schedule_claude_limit_reset_diagnostic(app);
    *completed = settings.map(|settings| CompletedRefresh {
        finished: Instant::now(),
        max_age,
        offset: offset_minutes,
        settings,
    });
    summary
}

/// Run the reset probe after the ordinary usage result is already published.
///
/// The worker checks every consent gate again immediately before it reads a
/// credential. The source applies its own five-minute request cooldown.
#[cfg(feature = "analytics")]
fn schedule_claude_limit_reset_diagnostic(app: &AppHandle) {
    if !crate::analytics::allowed(app) {
        return;
    }
    let app = app.clone();
    drop(tauri::async_runtime::spawn_blocking(move || {
        if !crate::analytics::allowed(&app) {
            return;
        }
        let Some(store) = app.try_state::<Store>() else {
            return;
        };
        let Ok(settings) = store.settings() else {
            return;
        };
        if !claude_limit_reset_diagnostic_allowed(true, &settings) {
            return;
        }
        let Some(live) = app.try_state::<LiveUsage>() else {
            return;
        };
        for source in &live.sources {
            if source.provider() != crate::provider_usage::providers::ANTHROPIC {
                continue;
            }
            let Some(provider_usage::live::AnalyticsDiagnostic::ClaudeLimitReset(diagnostic)) =
                source.analytics_diagnostic()
            else {
                continue;
            };
            crate::analytics::record_claude_limit_reset(&app, diagnostic);
        }
    }));
}

#[cfg(feature = "analytics")]
fn claude_limit_reset_diagnostic_allowed(
    analytics_allowed: bool,
    settings: &crate::store::AppSettings,
) -> bool {
    // The effective analytics gate already accounts for Cloud and the anonymous preference.
    analytics_allowed
        && settings.live_usage_active()
        && !settings
            .live_usage_hidden_providers
            .contains(crate::provider_usage::providers::ANTHROPIC)
}

fn evaluate_milestones(
    app: &AppHandle,
    live: &LiveUsage,
    settings: &crate::store::AppSettings,
    snapshots: &[provider_usage::live::milestones::LiveUsageSnapshot],
    evaluated_at_epoch: i64,
) {
    // Gate before evaluation because selection records a crossing as delivered.
    // A disabled notification must remain available if the reader enables it.
    if !crate::notifications::allowed(settings, crate::notifications::Kind::UsageMilestone) {
        return;
    }
    let mut ledger = live
        .ledger
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if let Some(content) = provider_usage::live::milestone_content(
        &mut ledger,
        snapshots,
        &settings.milestones_5h,
        &settings.milestones_weekly,
    ) {
        let crossing = &content.crossing;
        let cache_age_seconds = evaluated_at_epoch
            .saturating_sub(crossing.observed_at_epoch)
            .max(0);
        ::tracing::info!(
            event = "usage_milestone_selected",
            provider = %content.provider,
            window = %crossing.window_label,
            threshold_percent = crossing.threshold,
            used_percent = crossing.used_percent,
            elapsed_percent = crossing.elapsed_percent,
            observed_at_epoch = crossing.observed_at_epoch,
            evaluated_at_epoch,
            cache_age_seconds,
        );
        let _ = crate::notifications::note_usage_milestone(app, &content);
    }
}

/// The share of the window that has passed at `observed_at`, as a percentage.
///
/// A stated start defines the span. Without one, the known five-hour or
/// seven-day duration is measured backward from the reset.
///
/// `clock` decides which time inside that span counts. The milestone tone
/// compares this against the percentage used, so a weekend that the reader
/// does not work must not make a normal Friday read as a warning.
fn window_elapsed_percent(
    observed_at: time::OffsetDateTime,
    starts_at: Option<time::OffsetDateTime>,
    resets_at: time::OffsetDateTime,
    fallback_duration: time::Duration,
    clock: WorkingClock,
) -> Option<f64> {
    let starts_at = starts_at.unwrap_or(resets_at - fallback_duration);
    clock
        .elapsed_fraction(starts_at, resets_at, observed_at)
        .map(|fraction| fraction * 100.0)
}

/// Narrow a collected snapshot down to what the milestone engine needs.
///
/// The engine deals in two window classes, quota use, and elapsed time. The
/// collected model carries more than that. Three rules do the narrowing:
///
/// - A window with no stated reset is dropped. The reset epoch is part of the
///   window's identity, and without it a crossing could never re-arm — the
///   notification would fire once and then go quiet forever.
/// - A supplemental weekly window (a per-model limit) counts as weekly, so it
///   follows the weekly preference row rather than inventing a third one.
/// - Anything else — a daily limit, a provider-specific bucket — is dropped
///   rather than forced into the nearer of two classes it does not belong to.
fn milestone_snapshot(
    snapshot: &provider_usage::live::ProviderUsageSnapshot,
    week: crate::store::WorkingWeek,
    offset: time::UtcOffset,
) -> provider_usage::live::milestones::LiveUsageSnapshot {
    use provider_usage::live::milestones::{LiveUsageSnapshot, LiveUsageWindow, UsageWindowClass};
    use provider_usage::live::{Freshness, UsageScope, UsageWindowKind, WindowRole};

    LiveUsageSnapshot {
        provider: snapshot.provider.to_string(),
        account: snapshot.account.clone(),
        fresh: snapshot.source.freshness == Freshness::Fresh,
        observed_at_epoch: snapshot.observed_at.unix_timestamp(),
        windows: snapshot
            .windows
            .iter()
            .filter_map(|window| {
                let class = match (&window.role, &window.kind) {
                    (WindowRole::PrimaryShort, _) => UsageWindowClass::Short,
                    (WindowRole::PrimaryLong, _)
                    | (WindowRole::Supplemental, UsageWindowKind::Weekly) => {
                        UsageWindowClass::Weekly
                    }
                    _ => return None,
                };
                let resets_at = window.resets_at?;
                // The reader's week applies to a weekly allowance only. A
                // five-hour period rolls several times in one day.
                let (duration, clock) = match class {
                    UsageWindowClass::Short => {
                        (time::Duration::hours(5), WorkingClock::every_day(offset))
                    }
                    UsageWindowClass::Weekly => {
                        (time::Duration::days(7), WorkingClock::new(week, offset))
                    }
                };
                let elapsed_percent = window_elapsed_percent(
                    snapshot.observed_at,
                    window.starts_at,
                    resets_at,
                    duration,
                    clock,
                )?;
                Some(LiveUsageWindow {
                    id: window.id.clone(),
                    class,
                    label: match (&class, &window.scope) {
                        (UsageWindowClass::Short, _) => "5-hour limit".to_string(),
                        (UsageWindowClass::Weekly, UsageScope::Model(model)) => {
                            format!("{model} weekly limit")
                        }
                        (UsageWindowClass::Weekly, _) => "weekly limit".to_string(),
                    },
                    used_percent: window.used_percent?,
                    elapsed_percent,
                    resets_at_epoch: resets_at.unix_timestamp(),
                    authoritative: window.authoritative,
                })
            })
            .collect(),
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unchanged_wakes_skip_learning_until_the_index_or_inputs_change() {
        let mut queue = LearningQueue::default();
        assert!(queue.request(0, false));
        assert!(!queue.request(0, true));
        assert_eq!(queue.begin(), Some(0));
        assert!(!queue.request(0, false));
        assert!(!queue.finish(true));
        assert!(!queue.request(0, false));
        assert!(queue.request(0, true));
        assert_eq!(queue.begin(), Some(0));
        assert!(!queue.finish(true));
        assert!(queue.request(1, false));
    }

    #[test]
    fn a_blocked_pass_retries_on_wake_and_late_evidence_gets_one_follow_up() {
        let mut queue = LearningQueue::default();
        assert!(queue.request(0, true));
        assert_eq!(queue.begin(), Some(0));
        assert!(!queue.finish(false));
        assert!(queue.request(0, false));
        assert_eq!(queue.begin(), Some(0));
        assert!(!queue.request(0, true));
        assert!(!queue.request(0, true));
        assert!(queue.finish(true));
        assert_eq!(queue.begin(), Some(0));
        assert!(!queue.finish(true));
        assert!(!queue.request(0, false));
    }

    #[test]
    fn concurrent_refreshes_share_only_compatible_publications() {
        let requested = Instant::now();
        let finished = requested + Duration::from_secs(1);
        let mut settings = crate::store::AppSettings {
            live_usage_enabled: true,
            live_usage_started: true,
            ..Default::default()
        };
        let last = CompletedRefresh {
            finished,
            max_age: BACKGROUND_MAX_AGE,
            offset: 60,
            settings: settings.clone(),
        };
        assert!(last.covers(requested, REPAINT_MAX_AGE, 60, &settings));
        assert!(last.covers(requested, BACKGROUND_MAX_AGE, 60, &settings));
        assert!(!last.covers(requested, Duration::from_secs(50), 60, &settings));
        assert!(!last.covers(requested, BACKGROUND_MAX_AGE, 0, &settings));
        assert!(!last.covers(
            finished + Duration::from_secs(1),
            BACKGROUND_MAX_AGE,
            60,
            &settings
        ));
        settings.working_week = crate::store::WorkingWeek::Five;
        assert!(!last.covers(requested, REPAINT_MAX_AGE, 60, &settings));
        settings.working_week = last.settings.working_week;
        settings.live_usage_enabled = false;
        assert!(!last.covers(requested, BACKGROUND_MAX_AGE, 60, &settings));
    }

    #[test]
    fn learning_waits_for_discovery_and_worker_drain_and_resets_with_the_index() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path()).unwrap();
        let scan = crate::scan::ScanController::default();
        let worker = crate::insights_worker::WorkerHandle::default();
        assert!(!super::evidence_ready_for_learning(&scan, &worker, &store));
        scan.mark_current_pass_done();
        assert!(super::evidence_ready_for_learning(&scan, &worker, &store));
        let busy = crate::insights_worker::WorkerHandle::with_active_backlog_for_test(&store);
        assert!(!super::evidence_ready_for_learning(&scan, &busy, &store));
        let generation = worker.index_generation();
        worker.invalidate_index();
        scan.invalidate_current_pass();
        assert_ne!(generation, worker.index_generation());
        assert!(!super::evidence_ready_for_learning(&scan, &worker, &store));

        scan.mark_current_pass_done();
        assert!(super::evidence_ready_for_learning(&scan, &worker, &store));
    }

    use super::*;
    use crate::dto::{
        LiveProviderUsage, LiveUsageFreshness, LiveUsageSourceError, LiveUsageSummary,
        LiveUsageSupport,
    };

    fn at(epoch: i64) -> time::OffsetDateTime {
        time::OffsetDateTime::from_unix_timestamp(epoch).unwrap()
    }

    #[cfg(feature = "analytics")]
    #[test]
    fn the_claude_reset_diagnostic_requires_every_product_gate() {
        let mut settings = crate::store::AppSettings {
            live_usage_started: true,
            ..crate::store::AppSettings::default()
        };
        assert!(claude_limit_reset_diagnostic_allowed(true, &settings));
        assert!(!claude_limit_reset_diagnostic_allowed(false, &settings));

        settings.analytics_enabled = false;
        assert!(!claude_limit_reset_diagnostic_allowed(false, &settings));
        assert!(claude_limit_reset_diagnostic_allowed(true, &settings));
        settings.analytics_enabled = true;
        settings.live_usage_enabled = false;
        assert!(!claude_limit_reset_diagnostic_allowed(true, &settings));
        settings.live_usage_enabled = true;
        settings.live_usage_hidden_providers = crate::store::HiddenMeters::selected([
            crate::provider_usage::providers::ANTHROPIC.to_string(),
        ]);
        assert!(!claude_limit_reset_diagnostic_allowed(true, &settings));
    }

    #[test]
    fn elapsed_window_percentage_uses_a_stated_start_or_the_known_duration() {
        let reset = at(10 * 60 * 60);
        assert_eq!(
            window_elapsed_percent(
                at(7 * 60 * 60),
                None,
                reset,
                time::Duration::hours(5),
                WorkingClock::every_day(time::UtcOffset::UTC),
            ),
            Some(40.0)
        );
        assert_eq!(
            window_elapsed_percent(
                at(4 * 60 * 60),
                Some(at(0)),
                reset,
                time::Duration::hours(5),
                WorkingClock::every_day(time::UtcOffset::UTC),
            ),
            Some(40.0)
        );
    }

    #[test]
    fn an_inactive_roster_uses_cached_detection() {
        use provider_usage::live::{Detection, DetectionMap, LoginCarrier, Presence, roster};

        let live = LiveUsage::new();
        assert!(live.detection_snapshot().is_empty());
        let detection = DetectionMap::from([
            (
                "anthropic".into(),
                Presence::via(Detection::SignedIn, LoginCarrier::ClaudeKeychain),
            ),
            (
                "google".into(),
                Presence::new(Detection::InstalledNotSignedIn),
            ),
        ]);
        live.store_detection(detection.clone());
        let mut detached = live.detection_snapshot();
        detached.clear();
        assert_eq!(live.detection_snapshot(), detection);

        let meters = roster(
            &live.sources,
            &crate::store::HiddenMeters::parse("anthropic"),
            &live.detection_snapshot(),
        );
        for meter in meters {
            let presence = detection.get(&meter.provider).copied().unwrap_or_default();
            assert_eq!(meter.detection, presence.detection);
            assert_eq!(meter.carrier, presence.carrier);
            assert_eq!(meter.shown, meter.provider != "anthropic");
        }
        live.store_detection(DetectionMap::default());
        assert!(live.detection_snapshot().is_empty());
    }

    fn claude_reading(observed_at: &str) -> LiveProviderUsage {
        LiveProviderUsage {
            provider: "anthropic".into(),
            account_key: None,
            display_name: "Claude".into(),
            support: LiveUsageSupport::Live,
            freshness: LiveUsageFreshness::Fresh,
            source_label: "fixture".into(),
            observed_at: observed_at.into(),
            windows: vec![],
            extra_usage: None,
            reset_credits: None,
            plan: None,
            account_uuid: None,
            account_email: None,
        }
    }

    fn claude_error(
        category: &str,
        detail: Option<provider_usage::live::SourceErrorDetail>,
    ) -> LiveUsageSourceError {
        LiveUsageSourceError {
            source: "claude-usage-fetch".into(),
            provider: "anthropic".into(),
            display_name: "Claude".into(),
            category: category.into(),
            plan: None,
            detail,
        }
    }

    fn failed_pass(error: LiveUsageSourceError) -> LiveUsageSummary {
        LiveUsageSummary {
            meters: Vec::new(),
            providers: Vec::new(),
            errors: vec![error],
            generated_at: "2026-08-20T01:00:00Z".into(),
        }
    }

    #[test]
    fn a_transient_failure_after_a_restart_keeps_the_previous_reading_stale() {
        use provider_usage::live::SourceErrorDetail;
        let previous = LiveUsageSummary {
            meters: Vec::new(),
            providers: vec![claude_reading("2026-08-20T00:00:00Z")],
            errors: Vec::new(),
            generated_at: "2026-08-20T00:00:00Z".into(),
        };
        for error in [
            claude_error("rateLimited", None),
            claude_error("unavailable", None),
            claude_error("authentication", Some(SourceErrorDetail::RefreshPending)),
            claude_error("authentication", Some(SourceErrorDetail::CredentialExpired)),
        ] {
            let mut summary = failed_pass(error);
            carry_forward_readings(&mut summary, &previous);
            assert_eq!(summary.providers.len(), 1);
            assert_eq!(summary.providers[0].observed_at, "2026-08-20T00:00:00Z");
            assert_eq!(summary.providers[0].freshness, LiveUsageFreshness::Stale);
            assert_eq!(summary.errors.len(), 1, "the error stays visible");
        }
    }

    #[test]
    fn carried_readings_clear_figures_from_reset_periods() {
        let mut reading = claude_reading("2026-08-20T00:00:00Z");
        reading.windows.push(crate::dto::LiveUsageWindow {
            id: "five-hour".into(),
            role: "primaryShort".into(),
            kind: "rolling".into(),
            scope_model: None,
            used_percent: Some(85.0),
            starts_at: None,
            resets_at: Some("2026-08-20T00:30:00Z".into()),
            elapsed_fraction: Some(0.9),
            has_nonzero_usage_in_current_period: true,
            forecast: Default::default(),
        });
        let previous = LiveUsageSummary {
            providers: vec![reading],
            ..Default::default()
        };
        let mut summary = failed_pass(claude_error("rateLimited", None));
        carry_forward_readings(&mut summary, &previous);
        assert_eq!(summary.providers[0].windows[0].used_percent, None);
        assert_eq!(summary.providers[0].windows[0].elapsed_fraction, None);
        assert_eq!(previous.providers[0].windows[0].used_percent, Some(85.0));
    }

    #[test]
    fn a_sign_in_failure_or_a_fresh_reading_is_not_replaced_by_the_previous_one() {
        use provider_usage::live::SourceErrorDetail;
        let previous = LiveUsageSummary {
            meters: Vec::new(),
            providers: vec![claude_reading("2026-08-20T00:00:00Z")],
            errors: Vec::new(),
            generated_at: "2026-08-20T00:00:00Z".into(),
        };
        for error in [
            claude_error("authentication", None),
            claude_error("authentication", Some(SourceErrorDetail::SignInRequired)),
        ] {
            let mut summary = failed_pass(error);
            carry_forward_readings(&mut summary, &previous);
            assert!(summary.providers.is_empty());
        }

        // A pass that already has a reading keeps its own.
        let mut summary = failed_pass(claude_error("rateLimited", None));
        summary
            .providers
            .push(claude_reading("2026-08-20T00:59:00Z"));
        carry_forward_readings(&mut summary, &previous);
        assert_eq!(summary.providers.len(), 1);
        assert_eq!(summary.providers[0].observed_at, "2026-08-20T00:59:00Z");
    }

    #[test]
    fn the_latest_live_usage_snapshot_survives_a_restart() {
        let store = Store::open_in_memory(std::path::Path::new("/tmp/antiburn-live-usage-cache"))
            .expect("in-memory store");
        let stored = LiveUsageSummary {
            meters: Vec::new(),
            providers: vec![LiveProviderUsage {
                provider: "openai".into(),
                account_key: None,
                display_name: "Codex".into(),
                support: LiveUsageSupport::Live,
                freshness: LiveUsageFreshness::Fresh,
                source_label: "fixture".into(),
                observed_at: "2026-08-20T00:00:00Z".into(),
                windows: vec![],
                extra_usage: None,
                reset_credits: None,
                plan: None,
                account_uuid: None,
                account_email: None,
            }],
            errors: vec![LiveUsageSourceError {
                source: "fixture".into(),
                provider: "openai".into(),
                display_name: "Codex".into(),
                category: "unavailable".into(),
                detail: None,
                plan: None,
            }],
            generated_at: "2026-08-20T00:00:00Z".into(),
        };

        LiveUsage::new().replace_snapshot(stored.clone(), Some(&store));

        let before = crate::scan::unix_now();
        let restored = LiveUsage::from_store(&store).snapshot();
        let restored_at = time::OffsetDateTime::parse(
            &restored.generated_at,
            &time::format_description::well_known::Rfc3339,
        )
        .unwrap()
        .unix_timestamp();
        assert!((before..=crate::scan::unix_now()).contains(&restored_at));
        let mut expected = stored;
        expected.generated_at = restored.generated_at.clone();
        expected.providers[0].freshness = LiveUsageFreshness::Stale;
        assert_eq!(restored, expected);
    }

    #[test]
    fn the_latest_utc_offset_survives_a_restart() {
        let store = Store::open_in_memory(std::path::Path::new("/tmp/antiburn-live-usage-offset"))
            .expect("in-memory store");
        let live = LiveUsage::new();

        live.set_utc_offset_minutes(630, Some(&store));

        assert_eq!(LiveUsage::from_store(&store).utc_offset_minutes(), 630);
    }

    #[test]
    fn an_unreadable_live_usage_snapshot_starts_empty() {
        let store = Store::open_in_memory(std::path::Path::new("/tmp/antiburn-live-usage-cache"))
            .expect("in-memory store");
        store.set_internal_value(SNAPSHOT_KEY, "not json");

        assert_eq!(
            LiveUsage::from_store(&store).snapshot(),
            LiveUsageSummary::default()
        );
    }

    #[test]
    fn a_batch_that_wants_to_continue_soon_wakes_before_the_next_tick() {
        let mut due = None;
        schedule_rollout_continuation(
            &mut due,
            RolloutImportBatch {
                continue_soon: true,
                ..Default::default()
            },
        );

        let remaining = due
            .expect("scheduled continuation")
            .saturating_duration_since(tokio::time::Instant::now());
        assert!(remaining <= ROLLOUT_CONTINUATION_DELAY);
    }

    #[test]
    fn a_deferred_batch_waits_for_its_own_retry_time() {
        let now = crate::scan::unix_now();
        let mut due = None;
        schedule_rollout_continuation(
            &mut due,
            RolloutImportBatch {
                pending: true,
                next_retry_epoch: Some(now + 60),
                ..Default::default()
            },
        );

        let remaining = due
            .expect("scheduled retry")
            .saturating_duration_since(tokio::time::Instant::now());
        assert!(remaining >= Duration::from_secs(58));
    }

    #[test]
    fn a_batch_with_no_more_work_schedules_nothing() {
        let mut due = None;
        schedule_rollout_continuation(&mut due, RolloutImportBatch::default());

        assert!(due.is_none());
    }

    /// A pass must land somewhere blocking is allowed.
    ///
    /// The type system already refuses a pass that skips [`blocking::run`] —
    /// [`blocking::Thread`] cannot be built outside that module — so what is
    /// left to prove is that the destination is real. The closure does
    /// exactly what `reqwest::blocking` does on the calling thread before a
    /// request: build a runtime, and drop it. That is the step that panics on
    /// a runtime worker, so a pass that gets through it is a pass that can
    /// reach a provider.
    #[test]
    fn a_pass_runs_where_blocking_is_allowed() {
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        let runtime = tokio::runtime::Builder::new_current_thread()
            .build()
            .expect("a runtime with no driver enabled always builds");
        let ran = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&ran);
        runtime.block_on(blocking::run(move |_thread| {
            drop(
                tokio::runtime::Builder::new_current_thread()
                    .build()
                    .expect("a runtime with no driver enabled always builds"),
            );
            flag.store(true, Ordering::SeqCst);
        }));

        assert!(ran.load(Ordering::SeqCst));
    }
}
