//! Newest-first execution of approved deliveries under one private spool lock.

use crate::{
    policy::PolicyError,
    queue::{
        AcceptedSource, Delivery, DeliveryState, DispatchGuard, Queue, QueueError, Schedule, Work,
        WorkerOwner, now_ms,
    },
};
use antiburn_cloud_capture::{
    Candidate, CaptureProvider, CaptureSourceKind, CaptureState, ConcurrentSpool,
    Error as CaptureError, FinalizationReplay, Limits, MetadataSections, ProjectSelection,
    QueueEntry, SpoolClaim, Transport, TransportError,
};
use rusqlite::Transaction;
use std::{
    cell::Cell,
    collections::BTreeMap,
    fmt,
    hash::{BuildHasher, RandomState},
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{oneshot, watch},
    task::JoinSet,
    time::Instant,
};

const TRANSFER_SLOTS: usize = 2;
const FIRST_PENDING_RECHECK: Duration = Duration::from_millis(250);
const QUEUE_RECHECK: Duration = Duration::from_secs(60);

/// Register a provider for each supported source format. An optional
/// replacement adapter still has to prove the native identity and source scope.
pub type Providers = BTreeMap<CaptureSourceKind, Arc<dyn CaptureProvider>>;

/// Observe actual delivery claims in the same queue snapshot used to admit them.
/// The callback must be short and must not open another queue transaction.
pub trait SyncObserver: Send + Sync + 'static {
    /// Start activity for a due delivery before its worker lane runs.
    fn claim(
        &self,
        tx: &Transaction<'_>,
        delivery: &Delivery,
        preparing: bool,
    ) -> Option<Box<dyn DeliveryActivity>>;
}

/// Track one owed delivery until its worker turn and checkpoint finish.
pub trait DeliveryActivity: Send + Sync {
    /// Report verified acceptance and whether the source still owes another delivery.
    fn accepted(&self, source: AcceptedSource);
}

/// Local observations for one capture. Only the sections go on the wire.
#[derive(Default)]
pub struct CaptureObservations {
    /// Verified metadata for the admitted candidate.
    pub sections: MetadataSections,
    /// A temporary failure prevented a checkout observation. Only a review
    /// needs to wait for it. New activity can upload without Git metadata.
    pub retry_checkout: bool,
}

/// Supply current host access and one short-lived protocol adapter per claim.
/// Methods run on a bounded blocking worker. Implementors must recheck live
/// consent and route membership before each request, including signed PUTs.
pub trait TransportFactory: Send + Sync + 'static {
    type Adapter: Transport;

    /// Verify source access and full-content consent before the worker reopens
    /// a locator or resumes a frozen upload. A saved plan can still return a
    /// receipt when this check fails.
    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError>;

    /// Recheck the opened candidate when the host binds consent to a store.
    fn check_open_source(&self, _: &Delivery, _: &Candidate) -> Result<(), TransportError> {
        Ok(())
    }

    /// Read optional observations for a new capture on its blocking worker.
    /// The candidate already passed source and project admission. Check that
    /// any additional reads are allowed for this delivery. Frozen retries never
    /// call this method.
    fn capture_sections(&self, _: &Delivery, _: &Candidate) -> MetadataSections {
        MetadataSections::new()
    }

    /// Override this instead of `capture_sections` to report temporary Git failures.
    fn observe_capture(&self, delivery: &Delivery, candidate: &Candidate) -> CaptureObservations {
        CaptureObservations {
            sections: self.capture_sections(delivery, candidate),
            retry_checkout: false,
        }
    }

    /// Build an adapter from the saved delivery. Do not substitute a current
    /// default workspace or restart the session under another reservation ID.
    /// The adapter must supply the exact replayable reservation request.
    /// Check `dispatch` before every request, including after host refresh.
    /// When `dispatch.is_status_only()` is true, allow only exact plan status
    /// reads. This also forbids renewal and manifest readback after conflicts.
    fn connect(
        &self,
        delivery: &Delivery,
        dispatch: DispatchGuard,
    ) -> Result<Self::Adapter, TransportError>;

    /// Verify the currently advertised source format and whole-capture limit.
    fn capture_limit(
        &self,
        delivery: &Delivery,
        transport: &mut Self::Adapter,
    ) -> Result<u64, TransportError>;

    /// Observe preparation of a capture after the worker checks its saved consent.
    /// The guard ends with preparation, including when export fails.
    fn preparing(&self, _delivery: &Delivery) -> Option<Box<dyn Send>> {
        None
    }

    /// Report a service-directed wait for the most recent failed request.
    /// The worker saves this wait without changing the capture identity.
    fn retry_wait(&self, _transport: &Self::Adapter) -> Option<RetryWait> {
        None
    }

    /// Return true if the adapter records manifest dispatch before its first
    /// request poll. Otherwise the worker saves possible dispatch before calling it.
    fn tracks_manifest_dispatch(&self) -> bool {
        false
    }
}

/// The queue applies this wait separately from local backoff and attempt expiry.
#[derive(Clone, Copy)]
pub enum RetryWait {
    /// Defer only the current delivery, including any failed storage PUT.
    Delivery(Duration),
    /// Defer requests to the same service, account, and destination.
    Destination(Duration),
    /// The service refused the status request. The capture can still be accepted.
    StatusRejected,
    /// The service refused cancellation or could not resolve a cancellation conflict.
    CancellationRejected,
}

/// Worker startup or durable state failure. Per-delivery failures keep the
/// existing queue row and use bounded backoff.
#[derive(Debug)]
pub enum RuntimeError {
    Queue(QueueError),
    Policy(PolicyError),
    Spool(CaptureError),
    WorkerStopped,
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "Cloud sync worker: {self:?}")
    }
}

impl std::error::Error for RuntimeError {}

impl From<QueueError> for RuntimeError {
    fn from(error: QueueError) -> Self {
        Self::Queue(error)
    }
}

impl From<PolicyError> for RuntimeError {
    fn from(error: PolicyError) -> Self {
        Self::Policy(error)
    }
}

/// Own the private spool and run one export plus two distinct saved transfers.
/// Each lane takes only a ready row and releases it before claiming another.
pub struct Runtime<T> {
    queue: Queue,
    worker: Arc<Worker<T>>,
    observer: Option<Arc<dyn SyncObserver>>,
}

struct Worker<T> {
    queue: Queue,
    // Only the scheduler changes this list. Copy IDs before any queue I/O.
    transfer_ids: tokio::sync::Mutex<Vec<String>>,
    owner: WorkerOwner,
    limits: Limits,
    providers: Providers,
    transport: T,
}

enum Outcome {
    Saved {
        entry: Box<QueueEntry>,
        backoff: bool,
        observed_acceptance: bool,
    },
    Released,
    Stale(Box<Delivery>),
    Blocked,
    QueueFailed(QueueError),
    ConfirmCancelled,
    RecoveryRequired,
    Retry(DeliveryState),
}

type LaneResult = (String, Outcome, u32, Option<RetryWait>);
type ObservedLaneResult = (
    Result<LaneResult, RuntimeError>,
    Option<Box<dyn DeliveryActivity>>,
);
type LaneJobs = JoinSet<ObservedLaneResult>;

impl<T: TransportFactory> Runtime<T> {
    /// Take the existing exclusive spool lock before starting the worker. The
    /// spool and its parent must meet the capture library's private path rules.
    pub async fn open(
        queue: Queue,
        spool_path: PathBuf,
        limits: Limits,
        providers: Providers,
        transport: T,
    ) -> Result<Self, RuntimeError> {
        let owner_queue = queue.clone();
        let owner = tokio::task::spawn_blocking(move || owner_queue.acquire_owner())
            .await
            .map_err(|_| RuntimeError::WorkerStopped)??;
        queue.check_spool_binding(&spool_path).await?;
        let open_limits = limits.clone();
        let open_path = spool_path.clone();
        let (spool, physical_id) = tokio::task::spawn_blocking(move || {
            let spool = ConcurrentSpool::open(&open_path, open_limits)?;
            let identity = spool.physical_identity()?;
            Ok((spool, identity))
        })
        .await
        .map_err(|_| RuntimeError::WorkerStopped)?
        .map_err(RuntimeError::Spool)?;
        queue.bind_spool(&spool_path, physical_id).await?;
        queue.recover_observations().await?;
        Ok(Self {
            queue: queue.clone(),
            observer: None,
            worker: Arc::new(Worker {
                queue,
                transfer_ids: tokio::sync::Mutex::new(Vec::with_capacity(TRANSFER_SLOTS)),
                owner: WorkerOwner {
                    database: Arc::new(owner),
                    spool: Arc::new(spool),
                },
                limits,
                providers,
                transport,
            }),
        })
    }

    /// Attach an observer before the worker starts.
    pub fn with_observer(mut self, observer: Arc<dyn SyncObserver>) -> Self {
        self.observer = Some(observer);
        self
    }

    /// Dispatch while the stop signal is false. Closing or setting the signal
    /// stops new claims. Wait for current claims and try each checkpoint even
    /// if an earlier checkpoint fails. Return the first scheduler error.
    pub async fn run(self, mut stop: watch::Receiver<bool>) -> Result<(), RuntimeError> {
        let mut exports = JoinSet::new();
        let mut transfers = JoinSet::new();
        let mut export_id = String::new();
        let transfer_ids = &self.worker.transfer_ids;
        let mut check_policy = true;
        let mut check_capacity = true;
        let mut full_spool = None;
        let mut fallback = Instant::now() + QUEUE_RECHECK;
        let mut expiry: Option<i64> = None;
        let mut expiry_notified_through_ms = now_ms();
        let mut previous_activity = None;
        let mut result = async {
            while !stopped(&stop) {
                if Instant::now() >= fallback {
                    fallback = Instant::now() + QUEUE_RECHECK;
                    check_policy = true;
                    check_capacity = true;
                }
                if expiry.is_some_and(|deadline| deadline <= now_ms()) {
                    self.queue.publish_change();
                    expiry_notified_through_ms = expiry_notified_through_ms.max(now_ms());
                }
                if check_policy {
                    check_policy = self
                        .queue
                        .reevaluate_owned_page(self.worker.owner.clone())
                        .await?;
                }
                if stopped(&stop) {
                    break;
                }
                let retiring = self
                    .retire_due_attempts(exports.is_empty() && transfers.is_empty())
                    .await?;
                if !retiring && exports.is_empty() && check_capacity {
                    full_spool = self.full_spool().await?;
                    check_capacity = false;
                }
                let schedule = if retiring {
                    // Keep receipt deadlines active while the spool waits for its claims.
                    Schedule {
                        expires_at_ms: self
                            .queue
                            .next_receipt_expiry(expiry_notified_through_ms)
                            .await?,
                        ..Schedule::default()
                    }
                } else {
                    let active = {
                        let ids = transfer_ids.lock().await;
                        [
                            ids.first().cloned().unwrap_or_default(),
                            ids.get(1).cloned().unwrap_or_default(),
                            export_id.clone(),
                        ]
                    };
                    self.queue
                        .schedule(
                            exports.is_empty(),
                            full_spool.clone(),
                            active,
                            expiry_notified_through_ms,
                            self.worker.owner.clone(),
                            self.observer.clone(),
                        )
                        .await?
                };
                if stopped(&stop) {
                    break;
                }
                if let Some(work) = schedule.export {
                    export_id.clone_from(&work.delivery.identity.capture_id);
                    self.spawn_lane(&mut exports, work, stop.clone())?;
                }
                for work in schedule.transfers {
                    if stopped(&stop) {
                        break;
                    }
                    transfer_ids
                        .lock()
                        .await
                        .push(work.delivery.identity.capture_id.clone());
                    self.spawn_lane(&mut transfers, work, stop.clone())?;
                }
                // Keep activity across immediately ready turns of the same delivery.
                previous_activity.take();
                expiry = schedule.expires_at_ms;
                let now = now_ms();
                let expiry_due = expiry.is_some_and(|deadline| deadline <= now);
                if expiry_due {
                    self.queue.publish_change();
                    expiry_notified_through_ms = expiry_notified_through_ms.max(now);
                    expiry = None;
                }
                let deadline = if expiry_due {
                    Instant::now()
                } else {
                    schedule
                        .ready_at_ms
                        .into_iter()
                        .chain(expiry)
                        .min()
                        .map_or(fallback, |due| {
                            let wait = Duration::from_millis(due.saturating_sub(now).max(0) as u64);
                            fallback.min(Instant::now() + wait.min(QUEUE_RECHECK))
                        })
                };
                tokio::select! {
                    biased;
                    _ = stop.changed() => {}
                    Some(result) = exports.join_next() => {
                        export_id.clear();
                        check_capacity = true;
                        let (result, activity) = result.map_err(|_| RuntimeError::WorkerStopped)?;
                        self.checkpoint(result?, activity.as_deref()).await?;
                        previous_activity = activity;
                    }
                    Some(result) = transfers.join_next() => {
                        let (result, activity) = result.map_err(|_| RuntimeError::WorkerStopped)?;
                        let result = result?;
                        transfer_ids.lock().await.retain(|id| id != &result.0);
                        check_capacity |= matches!(result.1, Outcome::Released);
                        self.checkpoint(result, activity.as_deref()).await?;
                        previous_activity = activity;
                    }
                    _ = self.queue.wake.notified() => { check_policy = true; }
                    _ = tokio::time::sleep_until(deadline) => {}
                    _ = std::future::ready(()), if check_policy => {}
                }
            }
            Ok(())
        }
        .await;
        for lane in [&mut exports, &mut transfers] {
            while let Some(joined) = lane.join_next().await {
                let checkpoint = match joined {
                    Ok((Ok(outcome), activity)) => {
                        self.checkpoint(outcome, activity.as_deref()).await
                    }
                    Ok((Err(error), _)) => Err(error),
                    Err(_) => Err(RuntimeError::WorkerStopped),
                };
                result = result.and(checkpoint);
            }
        }
        result
    }

    /// Return true when active claims must finish before the spool can retire attempts.
    async fn retire_due_attempts(&self, lanes_idle: bool) -> Result<bool, RuntimeError> {
        let now = SystemTime::now();
        if self
            .worker
            .owner
            .spool
            .attempt_retirement_due(now)
            .map_err(RuntimeError::Spool)?
        {
            if !lanes_idle {
                // Let active claims finish so retirement can update the spool.
                return Ok(true);
            }
            let owner = self.worker.owner.clone();
            tokio::task::spawn_blocking(move || {
                owner.check()?;
                owner
                    .spool
                    .retire_expired_attempts(now)
                    .map_err(RuntimeError::Spool)
            })
            .await
            .map_err(|_| RuntimeError::WorkerStopped)??;
        }
        Ok(false)
    }

    async fn full_spool(&self) -> Result<Option<Vec<String>>, RuntimeError> {
        let owner = self.worker.owner.clone();
        tokio::task::spawn_blocking(move || {
            owner.check()?;
            owner.spool.full_entry_ids().map_err(RuntimeError::Spool)
        })
        .await
        .map_err(|_| RuntimeError::WorkerStopped)?
    }

    /// Keep filesystem checks and protocol checkpoints off the Tokio pool
    /// used by its streamed file bodies. The caller already owns a lane slot.
    fn spawn_lane(
        &self,
        lane: &mut LaneJobs,
        mut work: Work,
        stop: watch::Receiver<bool>,
    ) -> Result<(), RuntimeError> {
        let worker = self.worker.clone();
        let activity = work.activity.take();
        let handle = tokio::runtime::Handle::current();
        let (send, receive) = oneshot::channel();
        std::thread::Builder::new()
            .name("cloud-sync".into())
            .spawn(move || {
                let _enter = handle.enter();
                let result = worker.step(work, &stop);
                // Release the lane's owner reference before shutdown can finish.
                drop(worker);
                let _ = send.send(result);
            })
            .map_err(|_| RuntimeError::WorkerStopped)?;
        lane.spawn(async move {
            (
                receive.await.unwrap_or(Err(RuntimeError::WorkerStopped)),
                activity,
            )
        });
        Ok(())
    }

    async fn checkpoint(
        &self,
        (id, outcome, failures, wait): LaneResult,
        activity: Option<&dyn DeliveryActivity>,
    ) -> Result<(), RuntimeError> {
        let owner = self.worker.owner.clone();
        let service_wait = match wait {
            Some(RetryWait::Destination(delay)) => {
                self.queue
                    .defer_destination(&id, delay, owner.clone())
                    .await?;
                None
            }
            Some(RetryWait::Delivery(delay)) => Some(delay),
            Some(reason @ (RetryWait::StatusRejected | RetryWait::CancellationRejected)) => {
                self.queue
                    .hold_request(
                        &id,
                        matches!(reason, RetryWait::CancellationRejected),
                        owner.clone(),
                    )
                    .await?;
                if matches!(outcome, Outcome::Retry(_)) {
                    return Ok(());
                }
                None
            }
            None => None,
        };
        match outcome {
            Outcome::Saved {
                entry,
                backoff,
                observed_acceptance,
            } => {
                let delay = if backoff {
                    retry_delay(failures)
                } else if entry.state == CaptureState::AwaitingIntegrity
                    && entry.completion_submitted
                {
                    // The first status check still reports pending integrity.
                    // Give the slot to other work before the next probe.
                    FIRST_PENDING_RECHECK
                } else {
                    Duration::ZERO
                };
                let completed = self
                    .queue
                    .save_entry(
                        *entry,
                        delay,
                        service_wait,
                        backoff,
                        owner,
                        activity.map(|_| observed_acceptance),
                    )
                    .await?;
                if let (Some(activity), Some(source)) = (activity, completed) {
                    activity.accepted(source);
                }
            }
            Outcome::Stale(delivery) => self.queue.mark_stale(*delivery, owner).await?,
            Outcome::Blocked => self.queue.mark_blocked(&id, owner).await?,
            Outcome::QueueFailed(error) => return Err(error.into()),
            Outcome::Released => self.queue.release(&id, owner).await?,
            Outcome::ConfirmCancelled => self.queue.confirm_cancelled(&id, owner).await?,
            Outcome::RecoveryRequired => self.queue.require_recovery(&id, owner).await?,
            Outcome::Retry(state) => {
                self.queue
                    .defer(&id, state, retry_delay(failures), service_wait, owner)
                    .await?;
            }
        }
        Ok(())
    }
}

impl<T: TransportFactory> Worker<T> {
    fn step(&self, work: Work, stop: &watch::Receiver<bool>) -> Result<LaneResult, RuntimeError> {
        self.owner.check()?;
        let failures = Cell::new(work.failures);
        let mut wait = None;
        let result = match work.state {
            DeliveryState::Selected => self.capture(
                &work.delivery,
                work.export_started,
                work.evidence.is_some(),
                &mut wait,
            ),
            DeliveryState::Frozen => self.transfer(&work.delivery, &mut wait, stop, &failures),
            DeliveryState::Revoked | DeliveryState::RecoveryRequired => {
                self.reconcile(&work, &mut wait)
            }
            DeliveryState::Accepted | DeliveryState::Cancelled => self.release(&work),
            DeliveryState::Stale | DeliveryState::Blocked => {
                unreachable!("queue returned an inactive delivery")
            }
        };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(CaptureError::SourceExcluded)
                if work.state == DeliveryState::Frozen
                    || (work.state == DeliveryState::Selected && work.export_started) =>
            {
                // Only the recovery lane may contact the service now. It can
                // read the exact receipt or cancel, but cannot send content.
                Outcome::RecoveryRequired
            }
            Err(CaptureError::SourceExcluded) if work.state == DeliveryState::Selected => {
                Outcome::Blocked
            }
            Err(CaptureError::InterruptedCapture | CaptureError::CorruptSpool)
                if matches!(work.state, DeliveryState::Selected | DeliveryState::Frozen) =>
            {
                if work.evidence.is_some() {
                    Outcome::RecoveryRequired
                } else {
                    Outcome::Blocked
                }
            }
            Err(_) => Outcome::Retry(work.state),
        };
        Ok((
            work.delivery.identity.capture_id,
            outcome,
            failures.get(),
            wait,
        ))
    }

    /// Reuse a complete spool record after a crash between spool and SQLite
    /// writes. An absent spool after possible dispatch cannot authorize capture.
    fn capture(
        &self,
        delivery: &Delivery,
        export_started: bool,
        check_activity: bool,
        wait: &mut Option<RetryWait>,
    ) -> Result<Outcome, CaptureError> {
        let mut claim = self.owner.spool.claim_export(delivery.identity.clone())?;
        self.resume_unsent_discard(delivery, &claim, export_started)?;
        let mut saved = match claim.entry() {
            Err(CaptureError::InterruptedCapture) if export_started => {
                // Only a saved claim can inspect a staged reply for reconciliation.
                return Ok(Outcome::RecoveryRequired);
            }
            result => result?,
        };
        if let Some(entry) = &saved {
            if entry.state != CaptureState::Preparing {
                return Ok(saved_outcome(entry.clone(), false));
            }
            if !claim.is_empty_preparation(entry)? {
                return Ok(Outcome::RecoveryRequired);
            }
        } else if export_started {
            return Ok(Outcome::RecoveryRequired);
        }
        let guard = self
            .queue
            .dispatch_guard(self.owner.database.clone(), false);
        guard.check(delivery)?;
        if let Some(entry) = &saved
            && !export_started
        {
            self.queue
                .with_unstarted_preparation(delivery, &self.owner, || {
                    claim.discard_unsent_preparation(entry)
                })
                .map_err(|_| CaptureError::Transport(TransportError::Offline))??;
            saved = None;
        }
        let mut transport = self.transport.connect(delivery, guard.clone())?;
        let _preparing = self.transport.preparing(delivery);
        let result = (|| {
            let (candidate, sections) = match self
                .prepare(delivery, &mut claim, &mut transport, check_activity, &guard)
                .and_then(|(candidate, limits)| {
                    let sections = self.observe_sections(
                        delivery,
                        &candidate,
                        &limits,
                        &guard,
                        export_started,
                    )?;
                    Ok((candidate, sections))
                }) {
                Ok(prepared) => prepared,
                Err(error) => {
                    if self.transport.retry_wait(&transport).is_none()
                        && saved.is_some_and(|entry| entry.can_replay_reservation())
                    {
                        match self
                            .queue
                            .mark_reservation_intent(delivery, false, &self.owner)
                        {
                            Ok(()) => {}
                            Err(QueueError::InvalidState) => return Err(CaptureError::Busy),
                            Err(error) => return Ok(Outcome::QueueFailed(error)),
                        }
                        claim.replay_reservation(&mut transport)?;
                    }
                    return changed_source_outcome(error, delivery, &claim, export_started);
                }
            };
            let expected_generation = delivery
                .source_version
                .starts_with(antiburn_cloud_capture::FILE_GENERATION_PREFIX)
                .then_some(delivery.source_version.as_str());
            let reservation_started = Cell::new(export_started);
            let mut checkpoint_error = None;
            let entry = claim.capture(
                &candidate,
                expected_generation,
                sections,
                &mut transport,
                || {
                    self.queue
                        .mark_reservation_intent(delivery, false, &self.owner)
                        .map_err(|error| {
                            checkpoint_error = Some(error);
                            CaptureError::Busy
                        })?;
                    reservation_started.set(true);
                    Ok(())
                },
            );
            match checkpoint_error {
                Some(QueueError::InvalidState) => return Err(CaptureError::Busy),
                Some(error) => return Ok(Outcome::QueueFailed(error)),
                None => {}
            }
            match entry {
                Ok(entry) => Ok(saved_outcome(entry, false)),
                Err(error) => {
                    changed_source_outcome(error, delivery, &claim, reservation_started.get())
                }
            }
        })();
        *wait = self.transport.retry_wait(&transport);
        result
    }

    /// Verify selected metadata before reserve. A new scan can replace unstarted
    /// work. A preparation with a possible reservation must reconcile first.
    fn observe_sections(
        &self,
        delivery: &Delivery,
        candidate: &Candidate,
        limits: &Limits,
        guard: &DispatchGuard,
        export_started: bool,
    ) -> Result<MetadataSections, CaptureError> {
        use antiburn_cloud_capture::title;

        guard.check(delivery)?;
        let CaptureObservations {
            mut sections,
            retry_checkout,
        } = self.transport.observe_capture(delivery, candidate);
        guard.check(delivery)?;
        if let Some(expected) = delivery.selected_title_fingerprint() {
            let observed = sections
                .get(title::SECTION_KEY)
                .and_then(|section| title::fingerprint(section, candidate.native_session_id()));
            match observed {
                Some(observed) if observed == expected => {}
                Some(_) if export_started => return Err(CaptureError::SourceChanged),
                _ => return Err(CaptureError::Busy),
            }
        } else {
            sections.remove(title::SECTION_KEY);
        }
        if let Some((_, accepted)) = delivery.checkout_review() {
            // Only an exact match without Git proves the old capture lacked
            // a checkout. Today's HEAD cannot invalidate an earlier snapshot.
            let checkout = sections.remove("antiburn.git-checkout");
            if candidate.source_fingerprint(limits, &delivery.source_version, sections.clone())?
                != accepted
            {
                return Err(CaptureError::SourceChanged);
            }
            guard.check(delivery)?;
            // Retire only this review key. New activity, title selection or
            // reader version can select work again. A prior reservation needs
            // the same recovery as any other changed source.
            let Some(checkout) = checkout else {
                return Err(if retry_checkout {
                    CaptureError::Busy
                } else {
                    CaptureError::SourceChanged
                });
            };
            sections.insert("antiburn.git-checkout".into(), checkout);
        }
        Ok(sections)
    }

    fn prepare(
        &self,
        delivery: &Delivery,
        claim: &mut SpoolClaim,
        transport: &mut T::Adapter,
        check_activity: bool,
        guard: &DispatchGuard,
    ) -> Result<(Candidate, Limits), CaptureError> {
        self.transport.check_source(delivery)?;
        let provider = self
            .providers
            .get(&delivery.locator.format)
            .ok_or(CaptureError::UnsupportedSource)?;
        let limit = self.transport.capture_limit(delivery, transport)?;
        claim.limit_export(limit);
        let mut limits = self.limits.clone();
        limits.source_bytes = limits.source_bytes.min(limit);
        limits.capture_bytes = limits.capture_bytes.min(limit);
        self.transport.check_source(delivery)?;
        let candidate = provider.reopen(&delivery.locator, &limits)?;
        if candidate.source_kind() != delivery.locator.format
            || candidate.source_id() != delivery.identity.source_id
            || candidate.native_session_id() != delivery.locator.native_session_id
            || candidate.native_agent_id() != delivery.locator.native_agent_id.as_deref()
        {
            return Err(CaptureError::IdentityMismatch);
        }
        self.transport.check_open_source(delivery, &candidate)?;
        let mut candidate = if delivery.approved_folders.is_empty() {
            let read = candidate
                .routing_evidence(&limits)?
                .ok_or(CaptureError::SourceChanged)?;
            if read.file_generation != delivery.source_version {
                return Err(CaptureError::SourceChanged);
            }
            guard.verify_pi_route(delivery, &read)?;
            candidate
        } else {
            let folders = ProjectSelection::new(delivery.approved_folders.clone())?;
            let (candidate, paths) = folders
                .admit_for_routing(&candidate, &limits)?
                .ok_or(CaptureError::SourceChanged)?;
            if delivery
                .recorded_cwds
                .as_ref()
                .is_some_and(|saved| *saved != paths)
            {
                return Err(CaptureError::SourceChanged);
            }
            candidate
        };
        if check_activity {
            guard.check(delivery)?;
            let mut selected = None;
            self.queue.verify_activity(delivery, &self.owner, || {
                let (activity, proof) = candidate.activity_with_proof(&limits)?;
                if delivery.matches_relationship(&proof) {
                    selected = Some(proof);
                }
                Ok(activity)
            })?;
            claim.require_relationship(selected.ok_or(CaptureError::SourceChanged)?);
        }
        if candidate.capture_version(&limits)? != delivery.source_version {
            return Err(CaptureError::SourceChanged);
        }
        Ok((candidate, limits))
    }

    fn transfer(
        &self,
        delivery: &Delivery,
        wait: &mut Option<RetryWait>,
        stop: &watch::Receiver<bool>,
        failures: &Cell<u32>,
    ) -> Result<Outcome, CaptureError> {
        let mut claim = self.owner.spool.claim_saved(delivery.identity.clone())?;
        let saved = claim.entry()?.ok_or(CaptureError::InterruptedCapture)?;
        match saved.state {
            CaptureState::Accepted => return Ok(saved_outcome(saved, false)),
            CaptureState::Cancelled => return Err(CaptureError::InterruptedCapture),
            _ => {}
        }
        let guard = self
            .queue
            .dispatch_guard(self.owner.database.clone(), false);
        guard.check(delivery)?;
        let admission = |claim: &SpoolClaim| {
            self.transport.check_source(delivery)?;
            if delivery.locator.format == CaptureSourceKind::CodexJsonl {
                self.providers
                    .get(&delivery.locator.format)
                    .ok_or(CaptureError::UnsupportedSource)?
                    .check_frozen(&delivery.locator, claim)?;
            }
            Ok(())
        };
        match admission(&claim) {
            Ok(()) => {}
            Err(
                error @ (CaptureError::SourceExcluded
                | CaptureError::CorruptSpool
                | CaptureError::InterruptedCapture),
            ) => return Err(error),
            Err(_) if saved.upload_plan.is_some() => {
                // A temporary loss of source proof must not cancel the plan
                // or strand a finalization that already reached the service.
                let mut transport = self.transport.connect(delivery, guard.for_saved_status())?;
                let entry = claim.reconcile_only(&mut transport);
                *wait = self.transport.retry_wait(&transport);
                let entry = entry?;
                let accepted = entry.state == CaptureState::Accepted;
                return Ok(Outcome::Saved {
                    entry: Box::new(entry),
                    backoff: !accepted,
                    observed_acceptance: accepted && saved.state == CaptureState::AwaitingIntegrity,
                });
            }
            Err(error) => return Err(error),
        }
        let mut transport = self.transport.connect(delivery, guard.clone())?;
        if saved.upload_plan.is_none() && !self.transport.tracks_manifest_dispatch() {
            claim.check_owner()?;
            guard.mark_manifest_dispatch(delivery)?;
        }
        let mut result = claim.resume_transfer_turn(&mut transport, |claim, entry| {
            // Preserve the first receipt in Settings even if the next PUT stalls.
            // Any failed check ends this turn. The next claim starts with status.
            let other = self
                .transfer_ids
                .blocking_lock()
                .iter()
                .find(|id| **id != delivery.identity.capture_id)
                .cloned();
            if stopped(stop) || !guard.still_first(delivery, other)? {
                return Ok(false);
            }
            tokio::runtime::Handle::current()
                .block_on(self.queue.save_entry(
                    entry.clone(),
                    Duration::ZERO,
                    None,
                    false,
                    self.owner.clone(),
                    None,
                ))
                .map_err(|_| TransportError::Offline)?;
            // The committed checkpoint resets the queue's retry count.
            // A failure on the next part starts a new backoff sequence.
            failures.set(0);
            admission(claim)?;
            Ok(!stopped(stop))
        });
        let replay = match &result {
            Err(CaptureError::Transport(TransportError::Conflict))
                if saved.state == CaptureState::AwaitingIntegrity =>
            {
                Some(FinalizationReplay::AfterConflict)
            }
            Ok(step)
                if saved.state == CaptureState::AwaitingIntegrity
                    && step.entry.state == CaptureState::AwaitingIntegrity
                    && step.uploaded_chunk.is_none()
                    && !transfer_progressed(&saved, &step.entry)
                    && (!step.entry.attempt_retired || !step.entry.completion_submitted) =>
            {
                // Keep polling an expired attempt after a confirmed submission.
                Some(FinalizationReplay::Pending)
            }
            _ => None,
        };
        if let Some(reason) = replay {
            result = claim.replay_finalization(reason, &mut transport);
        }
        *wait = self.transport.retry_wait(&transport);
        let step = match result {
            Ok(step) => step,
            Err(
                error @ (CaptureError::InterruptedCapture
                | CaptureError::CorruptSpool
                | CaptureError::SourceExcluded),
            ) => {
                return Err(error);
            }
            Err(_) => {
                // Negotiation and a replacement attempt can commit before a
                // later request fails. Read the current spool progress again.
                let entry = claim.entry()?.ok_or(CaptureError::InterruptedCapture)?;
                let backoff = entry.upload_attempt == saved.upload_attempt;
                return Ok(saved_outcome(entry, backoff));
            }
        };
        let progress = step.uploaded_chunk.is_some() || transfer_progressed(&saved, &step.entry);
        // A fresh receipt can cover reused bytes. A plan that already reports
        // acceptance before our finalization has no new upload to credit.
        let observed_acceptance = step.entry.state == CaptureState::Accepted
            && (step.entry.completion_submitted || saved.state == CaptureState::AwaitingIntegrity);
        Ok(Outcome::Saved {
            entry: Box::new(step.entry),
            backoff: !progress,
            observed_acceptance,
        })
    }

    /// Probe only the original request. Keep uncertain bytes until a verified
    /// receipt or explicit cancellation commits in SQLite.
    fn reconcile(
        &self,
        work: &Work,
        wait: &mut Option<RetryWait>,
    ) -> Result<Outcome, CaptureError> {
        let delivery = &work.delivery;
        let mut claim = self.owner.spool.claim_saved(delivery.identity.clone())?;
        self.resume_unsent_discard(delivery, &claim, work.export_started)?;
        let Some(mut entry) = claim.entry()? else {
            return if work.export_started {
                Err(CaptureError::InterruptedCapture)
            } else {
                Ok(Outcome::ConfirmCancelled)
            };
        };
        if entry.state == CaptureState::Accepted {
            return Ok(saved_outcome(entry, false));
        }
        if !work.export_started && entry.reservation_id.is_none() {
            return Ok(Outcome::ConfirmCancelled);
        }
        let guard = self.queue.dispatch_guard(self.owner.database.clone(), true);
        guard.check(delivery)?;
        let mut transport = self.transport.connect(delivery, guard)?;
        let result = (|| {
            if entry.can_replay_reservation() {
                match self
                    .queue
                    .mark_reservation_intent(delivery, true, &self.owner)
                {
                    Ok(()) => {}
                    Err(QueueError::InvalidState) => return Err(CaptureError::Busy),
                    Err(error) => return Ok(Outcome::QueueFailed(error)),
                }
                entry = claim.replay_reservation(&mut transport)?;
            }
            if entry.upload_plan.is_some() && !work.status_rejected {
                match claim.reconcile_only(&mut transport) {
                    Ok(status) if status.state == CaptureState::Accepted => {
                        return Ok(saved_outcome(status, false));
                    }
                    Ok(status) => entry = status,
                    // A status conflict leaves only the original reservation
                    // and plan available for cancellation.
                    Err(CaptureError::Transport(TransportError::Conflict)) => {}
                    Err(error) => return Err(error),
                }
            } else if entry.upload_plan.is_none()
                && entry.manifest.is_some()
                && !self
                    .queue
                    .manifest_never_dispatched(delivery, &self.owner)
                    .map_err(|_| CaptureError::Transport(TransportError::Offline))?
            {
                // The public status route needs the exact plan ID. Registration
                // can create a plan, so a revoked job cannot use it as readback.
                return Err(CaptureError::InterruptedCapture);
            }
            let cancellation =
                transport.cancel_saved_with_spool_check(&entry, &|| claim.check_owner());
            if work.status_rejected
                && matches!(
                    cancellation,
                    Err(CaptureError::Transport(TransportError::Conflict))
                )
            {
                // Acceptance may have won the race. This conflict is new evidence
                // for one receipt check under the original plan.
                let status = claim.reconcile_only(&mut transport)?;
                if status.state == CaptureState::Accepted {
                    return Ok(saved_outcome(status, false));
                }
            }
            cancellation?;
            Ok(Outcome::ConfirmCancelled)
        })();
        *wait = self.transport.retry_wait(&transport);
        if work.status_rejected && matches!(wait, Some(RetryWait::StatusRejected)) {
            *wait = Some(RetryWait::CancellationRejected);
        }
        result
    }

    /// Run only after a verified receipt or cancellation commits in SQLite.
    fn release(&self, work: &Work) -> Result<Outcome, CaptureError> {
        let mut claim = self
            .owner
            .spool
            .claim_saved(work.delivery.identity.clone())?;
        self.owner.check().map_err(|_| CaptureError::Busy)?;
        if work.state == DeliveryState::Accepted {
            claim.acknowledge_accepted()?;
        } else {
            self.resume_unsent_discard(&work.delivery, &claim, work.export_started)?;
            claim.acknowledge_cancelled()?;
        }
        Ok(Outcome::Released)
    }

    fn resume_unsent_discard(
        &self,
        delivery: &Delivery,
        claim: &SpoolClaim,
        export_started: bool,
    ) -> Result<(), CaptureError> {
        if !export_started {
            self.queue
                .with_unstarted_preparation(delivery, &self.owner, || {
                    claim.resume_unsent_preparation_discard()
                })
                .map_err(|_| CaptureError::Transport(TransportError::Offline))??;
        }
        Ok(())
    }
}

fn changed_source_outcome(
    error: CaptureError,
    delivery: &Delivery,
    claim: &SpoolClaim,
    reservation_started: bool,
) -> Result<Outcome, CaptureError> {
    if matches!(error, CaptureError::SourceExcluded) && reservation_started {
        return Ok(Outcome::RecoveryRequired);
    }
    if matches!(
        error,
        CaptureError::SourceChanged | CaptureError::FileGenerationChanged
    ) {
        if reservation_started {
            return Ok(Outcome::RecoveryRequired);
        }
        if claim.is_absent()? {
            return Ok(Outcome::Stale(Box::new(delivery.clone())));
        }
    }
    Err(error)
}

/// A status reply can list the same receipts in a different order. Only a
/// change in the attempt, receipts, or protocol state resets the poll delay.
fn transfer_progressed(before: &QueueEntry, after: &QueueEntry) -> bool {
    if before.state != after.state
        || before.completion_submitted != after.completion_submitted
        || before.upload_attempt != after.upload_attempt
        || before.attempt_retired != after.attempt_retired
        || before.upload_plan.is_some() != after.upload_plan.is_some()
    {
        return true;
    }
    if before.server_status == after.server_status {
        return false;
    }
    fn keys(entry: &QueueEntry) -> std::collections::BTreeSet<&antiburn_cloud_capture::ChunkKey> {
        entry
            .server_status
            .iter()
            .flat_map(|status| &status.uploaded_parts)
            .map(|part| &part.key)
            .collect()
    }
    keys(before) != keys(after)
}

fn saved_outcome(entry: QueueEntry, backoff: bool) -> Outcome {
    Outcome::Saved {
        entry: Box::new(entry),
        backoff,
        observed_acceptance: false,
    }
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

fn retry_delay(failures: u32) -> Duration {
    // A fresh hash seed spreads retries even when several lanes fail together.
    jittered_delay(failures, RandomState::new().hash_one(failures))
}

fn jittered_delay(failures: u32, sample: u64) -> Duration {
    let ceiling_ms = (2_000_u64 << failures.min(8)).min(300_000);
    let half = ceiling_ms / 2;
    Duration::from_millis(half + sample % (half + 1))
}

#[cfg(test)]
#[path = "tests/runtime_retry_tests.rs"]
mod retry_tests;

#[cfg(all(test, unix, debug_assertions))]
#[path = "tests/idle_runtime_integration_tests.rs"]
mod tests;
