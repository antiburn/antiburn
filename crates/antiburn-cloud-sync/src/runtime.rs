//! Newest-first execution of approved deliveries under one private spool lock.

use crate::{
    policy::PolicyError,
    queue::{Delivery, DeliveryState, DispatchGuard, Lane, Queue, QueueError, Work, WorkerOwner},
};
use antiburn_cloud_capture::{
    Candidate, CaptureProvider, CaptureSourceKind, CaptureState, ConcurrentSpool,
    Error as CaptureError, FinalizationReplay, Limits, ProjectSelection, QueueEntry, SpoolClaim,
    Transport, TransportError,
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{
    sync::{oneshot, watch},
    task::JoinSet,
};

const TRANSFER_SLOTS: usize = 2;
const QUEUE_POLL: Duration = Duration::from_secs(2);
const FINALIZATION_REPLAY_LIMIT: u32 = 3;

/// Register a provider for each supported source format. An optional
/// replacement adapter still has to prove the native identity and source scope.
pub type Providers = BTreeMap<CaptureSourceKind, Arc<dyn CaptureProvider>>;

/// Supply current host access and one short-lived protocol adapter per claim.
/// Methods run on a bounded blocking worker. Implementors must recheck live
/// consent and route membership before each request, including signed PUTs.
pub trait TransportFactory: Send + Sync + 'static {
    type Adapter: Transport;

    /// Verify source read access and current full-content consent before the
    /// worker reopens the provider's stored locator.
    fn check_source(&self, delivery: &Delivery) -> Result<(), TransportError>;

    /// Build an adapter from the saved delivery. Do not substitute a current
    /// default workspace or restart the session under another reservation ID.
    /// The adapter must supply the exact replayable reservation request.
    /// Check `dispatch` before every request, including after host refresh.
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

    /// Return true only if the adapter proves it never started finalization.
    /// A denial after starting, a lost reply, or missing proof returns false.
    fn finalization_never_started(&self, _transport: &Self::Adapter) -> bool {
        false
    }
}

/// Retry scope for a failed capture API request.
#[derive(Clone, Copy)]
pub enum RetryWait {
    /// Defer only the current delivery.
    Delivery(Duration),
    /// Defer requests to the same service, account, and destination.
    Destination(Duration),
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
}

struct Worker<T> {
    queue: Queue,
    owner: WorkerOwner,
    limits: Limits,
    providers: Providers,
    transport: T,
}

enum Outcome {
    Saved {
        entry: Box<QueueEntry>,
        delay: Duration,
        failed: bool,
    },
    Released,
    Stale(Box<Delivery>),
    Blocked,
    QueueFailed(QueueError),
    ConfirmCancelled,
    RecoveryRequired,
    Retry,
}

type LaneResult = (String, Outcome, u32, Option<RetryWait>);
type LaneJobs = JoinSet<Result<LaneResult, RuntimeError>>;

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
            worker: Arc::new(Worker {
                queue,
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

    /// Dispatch while the stop signal is false. Closing or setting the signal
    /// stops new claims. Wait for current claims and try each checkpoint even
    /// if an earlier checkpoint fails. Return the first scheduler error.
    pub async fn run(self, mut stop: watch::Receiver<bool>) -> Result<(), RuntimeError> {
        let mut exports = JoinSet::new();
        let mut transfers = JoinSet::new();
        let mut export_id = None;
        let mut transfer_ids = Vec::with_capacity(TRANSFER_SLOTS);
        let mut result = async {
            while !stopped(&stop) {
                self.queue
                    .reevaluate_owned_page(self.worker.owner.clone())
                    .await?;
                if stopped(&stop) {
                    break;
                }
                self.fill_lanes(
                    &mut exports,
                    &mut transfers,
                    &mut export_id,
                    &mut transfer_ids,
                    &stop,
                )
                .await?;
                tokio::select! {
                    biased;
                    _ = stop.changed() => {}
                    Some(result) = exports.join_next() => {
                        export_id = None;
                        self.checkpoint(result.map_err(|_| RuntimeError::WorkerStopped)??).await?;
                    }
                    Some(result) = transfers.join_next() => {
                        let result = result.map_err(|_| RuntimeError::WorkerStopped)??;
                        transfer_ids.retain(|id| id != &result.0);
                        self.checkpoint(result).await?;
                    }
                    _ = self.queue.wake.notified() => {}
                    _ = tokio::time::sleep(QUEUE_POLL) => {}
                }
            }
            Ok(())
        }
        .await;
        for lane in [&mut exports, &mut transfers] {
            while let Some(joined) = lane.join_next().await {
                let checkpoint = match joined {
                    Ok(Ok(outcome)) => self.checkpoint(outcome).await,
                    Ok(Err(error)) => Err(error),
                    Err(_) => Err(RuntimeError::WorkerStopped),
                };
                result = result.and(checkpoint);
            }
        }
        result
    }

    async fn fill_lanes(
        &self,
        exports: &mut LaneJobs,
        transfers: &mut LaneJobs,
        export_id: &mut Option<String>,
        transfer_ids: &mut Vec<String>,
        stop: &watch::Receiver<bool>,
    ) -> Result<(), RuntimeError> {
        let now = SystemTime::now();
        if self
            .worker
            .owner
            .spool
            .attempt_retirement_due(now)
            .map_err(RuntimeError::Spool)?
        {
            if !exports.is_empty() || !transfers.is_empty() {
                // Let active claims finish so retirement can update the spool.
                return Ok(());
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
        if !stopped(stop)
            && exports.is_empty()
            && let Some(work) = self
                .queue
                .next(Lane::Export, Default::default(), self.worker.owner.clone())
                .await?
            && !stopped(stop)
        {
            *export_id = Some(work.delivery.identity.capture_id.clone());
            self.spawn_lane(exports, work)?;
        }
        while !stopped(stop) && transfers.len() < TRANSFER_SLOTS {
            let active = [
                transfer_ids.first().cloned().unwrap_or_default(),
                transfer_ids.get(1).cloned().unwrap_or_default(),
                export_id.clone().unwrap_or_default(),
            ];
            let Some(work) = self
                .queue
                .next(Lane::Transfer, active, self.worker.owner.clone())
                .await?
            else {
                break;
            };
            if stopped(stop) {
                break;
            }
            transfer_ids.push(work.delivery.identity.capture_id.clone());
            self.spawn_lane(transfers, work)?;
        }
        Ok(())
    }

    /// Keep filesystem checks and protocol checkpoints off the Tokio pool
    /// used by its streamed file bodies. The caller already owns a lane slot.
    fn spawn_lane(&self, lane: &mut LaneJobs, work: Work) -> Result<(), RuntimeError> {
        let worker = self.worker.clone();
        let handle = tokio::runtime::Handle::current();
        let (send, receive) = oneshot::channel();
        std::thread::Builder::new()
            .name("cloud-sync".into())
            .spawn(move || {
                let _enter = handle.enter();
                let result = worker.step(work);
                let _ = send.send(result);
            })
            .map_err(|_| RuntimeError::WorkerStopped)?;
        lane.spawn(async move { receive.await.map_err(|_| RuntimeError::WorkerStopped)? });
        Ok(())
    }

    async fn checkpoint(
        &self,
        (id, outcome, failures, wait): LaneResult,
    ) -> Result<(), RuntimeError> {
        let owner = self.worker.owner.clone();
        let delay_hint = match wait {
            Some(RetryWait::Destination(delay)) => {
                self.queue
                    .defer_destination(&id, delay, owner.clone())
                    .await?;
                Duration::ZERO
            }
            Some(RetryWait::Delivery(delay)) => delay,
            None => Duration::ZERO,
        };
        match outcome {
            Outcome::Saved {
                entry,
                delay,
                failed,
            } => {
                let delay = if failed {
                    retry_delay(failures).max(delay_hint)
                } else {
                    delay
                };
                self.queue.save_entry(*entry, delay, failed, owner).await?;
            }
            Outcome::Stale(delivery) => self.queue.mark_stale(*delivery, owner).await?,
            Outcome::Blocked => self.queue.mark_blocked(&id, owner).await?,
            Outcome::QueueFailed(error) => return Err(error.into()),
            Outcome::Released => self.queue.release(&id, owner).await?,
            Outcome::ConfirmCancelled => self.queue.confirm_cancelled(&id, owner).await?,
            Outcome::RecoveryRequired => self.queue.require_recovery(&id, owner).await?,
            Outcome::Retry => {
                self.queue
                    .defer(&id, retry_delay(failures).max(delay_hint), owner)
                    .await?;
            }
        }
        Ok(())
    }
}

impl<T: TransportFactory> Worker<T> {
    fn step(&self, work: Work) -> Result<LaneResult, RuntimeError> {
        self.owner.check()?;
        let mut wait = None;
        let result = match work.state {
            DeliveryState::Selected => self.capture(
                &work.delivery,
                work.export_started,
                work.evidence.is_some(),
                &mut wait,
            ),
            DeliveryState::Frozen => self.transfer(&work.delivery, &mut wait),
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
            Err(CaptureError::InterruptedCapture | CaptureError::CorruptSpool)
                if matches!(work.state, DeliveryState::Selected | DeliveryState::Frozen) =>
            {
                if work.evidence.is_some() {
                    Outcome::RecoveryRequired
                } else {
                    Outcome::Blocked
                }
            }
            Err(_) => Outcome::Retry,
        };
        Ok((
            work.delivery.identity.capture_id,
            outcome,
            work.failures,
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
                return Ok(saved_outcome(entry.clone(), Duration::ZERO));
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
        let result = (|| {
            let candidate =
                match self.prepare(delivery, &mut claim, &mut transport, check_activity, &guard) {
                    Ok(candidate) => candidate,
                    Err(error) => {
                        if self.transport.retry_wait(&transport).is_none()
                            && saved.is_some_and(|entry| entry.can_replay_reservation())
                        {
                            match self
                                .queue
                                .mark_reservation_intent(delivery, false, &self.owner)
                            {
                                Ok(()) => {}
                                Err(QueueError::InvalidState) => return Ok(Outcome::Retry),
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
                Default::default(),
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
                Some(QueueError::InvalidState) => return Ok(Outcome::Retry),
                Some(error) => return Ok(Outcome::QueueFailed(error)),
                None => {}
            }
            match entry {
                Ok(entry) => Ok(saved_outcome(entry, Duration::ZERO)),
                Err(error) => {
                    changed_source_outcome(error, delivery, &claim, reservation_started.get())
                }
            }
        })();
        *wait = self.transport.retry_wait(&transport);
        result
    }

    fn prepare(
        &self,
        delivery: &Delivery,
        claim: &mut SpoolClaim,
        transport: &mut T::Adapter,
        check_activity: bool,
        guard: &DispatchGuard,
    ) -> Result<Candidate, CaptureError> {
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
            folders
                .admit_for_routing(&candidate, &limits)?
                .map(|(candidate, _)| candidate)
                .ok_or(CaptureError::SourceChanged)?
        };
        if check_activity {
            guard.check(delivery)?;
            self.queue.verify_activity(delivery, &self.owner, || {
                candidate.activity_evidence(&limits)
            })?;
        }
        if candidate.capture_version(&limits)? != delivery.source_version {
            return Err(CaptureError::SourceChanged);
        }
        Ok(candidate)
    }

    fn transfer(
        &self,
        delivery: &Delivery,
        wait: &mut Option<RetryWait>,
    ) -> Result<Outcome, CaptureError> {
        let mut claim = self.owner.spool.claim_saved(delivery.identity.clone())?;
        let saved = claim.entry()?.ok_or(CaptureError::InterruptedCapture)?;
        match saved.state {
            CaptureState::Accepted => return Ok(saved_outcome(saved, Duration::ZERO)),
            CaptureState::Cancelled => return Err(CaptureError::InterruptedCapture),
            _ => {}
        }
        let guard = self
            .queue
            .dispatch_guard(self.owner.database.clone(), false);
        guard.check(delivery)?;
        let mut transport = self.transport.connect(delivery, guard.clone())?;
        if saved.upload_plan.is_none() && !self.transport.tracks_manifest_dispatch() {
            claim.check_owner()?;
            guard.mark_manifest_dispatch(delivery)?;
        }
        let mut result = claim.resume_step_without_finalization_replay(&mut transport);
        let replay = match &result {
            Err(CaptureError::Transport(TransportError::Conflict))
                if saved.state == CaptureState::AwaitingIntegrity =>
            {
                Some(FinalizationReplay::AfterConflict)
            }
            Ok(step)
                if saved.state == CaptureState::AwaitingIntegrity
                    && step.entry.state == CaptureState::AwaitingIntegrity
                    && step.entry.upload_attempt == saved.upload_attempt
                    && step.uploaded_chunk.is_none() =>
            {
                Some(FinalizationReplay::Pending)
            }
            _ => None,
        };
        if let Some(reason) = replay {
            match self.queue.claim_finalization_replay(
                &delivery.identity.capture_id,
                FINALIZATION_REPLAY_LIMIT,
                &self.owner,
            ) {
                Ok(true) => {
                    result = claim.replay_finalization(reason, &mut transport);
                    if self.transport.finalization_never_started(&transport)
                        && let Err(error) = self
                            .queue
                            .refund_finalization_replay(&delivery.identity.capture_id, &self.owner)
                    {
                        return Ok(Outcome::QueueFailed(error));
                    }
                }
                // Cloud can finish a prior submission without another replay.
                Ok(false) => {}
                Err(error) => return Ok(Outcome::QueueFailed(error)),
            }
        }
        *wait = self.transport.retry_wait(&transport);
        let step = match result {
            Ok(step) => step,
            Err(error @ (CaptureError::InterruptedCapture | CaptureError::CorruptSpool)) => {
                return Err(error);
            }
            Err(_) => {
                // Negotiation and a replacement attempt can commit before a
                // later request fails. Read the current spool progress again.
                let entry = claim.entry()?.ok_or(CaptureError::InterruptedCapture)?;
                return Ok(Outcome::Saved {
                    entry: Box::new(entry),
                    delay: Duration::ZERO,
                    failed: true,
                });
            }
        };
        let delay = if step.uploaded_chunk.is_some() || step.entry.state == CaptureState::Accepted {
            Duration::ZERO
        } else {
            QUEUE_POLL
        };
        Ok(Outcome::Saved {
            entry: Box::new(step.entry),
            delay,
            failed: replay.is_some(),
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
            return Ok(saved_outcome(entry, Duration::ZERO));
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
                    Err(QueueError::InvalidState) => return Ok(Outcome::Retry),
                    Err(error) => return Ok(Outcome::QueueFailed(error)),
                }
                entry = claim.replay_reservation(&mut transport)?;
            }
            if entry.upload_plan.is_some() {
                match claim.reconcile_only(&mut transport) {
                    Ok(status) if status.state == CaptureState::Accepted => {
                        return Ok(saved_outcome(status, Duration::ZERO));
                    }
                    // Cancellation uses the saved reservation and plan, not
                    // an unverified attempt or status receipt.
                    Ok(_) | Err(CaptureError::Transport(TransportError::Conflict)) => {}
                    Err(error) => return Err(error),
                }
            } else if entry.manifest.is_some()
                && !self
                    .queue
                    .manifest_never_dispatched(delivery, &self.owner)
                    .map_err(|_| CaptureError::Transport(TransportError::Offline))?
            {
                // The public status route needs the exact plan ID. Registration
                // can create a plan, so a revoked job cannot use it as readback.
                return Err(CaptureError::InterruptedCapture);
            }
            transport.cancel_saved_with_spool_check(&entry, &|| claim.check_owner())?;
            Ok(Outcome::ConfirmCancelled)
        })();
        *wait = self.transport.retry_wait(&transport);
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

fn saved_outcome(entry: QueueEntry, delay: Duration) -> Outcome {
    Outcome::Saved {
        entry: Box::new(entry),
        delay,
        failed: false,
    }
}

fn stopped(stop: &watch::Receiver<bool>) -> bool {
    *stop.borrow() || stop.has_changed().is_err()
}

fn retry_delay(failures: u32) -> Duration {
    Duration::from_secs(2_u64.pow(failures.min(8) + 1).min(300))
}
