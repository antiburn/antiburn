//! Newest-first execution of approved deliveries under one private spool lock.

use crate::queue::{Delivery, DeliveryState, Lane, Queue, QueueError, Work};
use antiburn_cloud_capture::{
    Candidate, CaptureProvider, CaptureSourceKind, CaptureState, ConcurrentSpool,
    Error as CaptureError, FinalizationReplay, Limits, ProjectSelection, QueueEntry, Spool,
    SpoolClaim, Transport, TransportError,
};
use std::{
    collections::BTreeMap,
    fmt,
    path::PathBuf,
    sync::Arc,
    time::{Duration, SystemTime},
};
use tokio::{sync::watch, task::JoinSet};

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
    fn connect(&self, delivery: &Delivery) -> Result<Self::Adapter, TransportError>;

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

/// Own the private spool and run one export plus two distinct saved transfers.
/// Each lane takes only a ready row and releases it before claiming another.
pub struct Runtime<T> {
    queue: Queue,
    worker: Arc<Worker<T>>,
}

struct Worker<T> {
    queue: Queue,
    spool: ConcurrentSpool,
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
    Stale,
    Blocked,
    QueueFailed(QueueError),
    Retry,
}

type LaneResult = (String, Outcome, u32, Option<RetryWait>);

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
        let open_limits = limits.clone();
        let open_path = spool_path.clone();
        let spool = tokio::task::spawn_blocking(move || Spool::open(&open_path, open_limits))
            .await
            .map_err(|_| RuntimeError::WorkerStopped)?
            .map_err(RuntimeError::Spool)?;
        queue.bind_spool(&spool_path).await?;
        Ok(Self {
            queue: queue.clone(),
            worker: Arc::new(Worker {
                queue,
                spool: ConcurrentSpool::new(spool),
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
        let mut transfer_ids = Vec::with_capacity(TRANSFER_SLOTS);
        let mut result = async {
            while !stopped(&stop) {
                self.fill_lanes(&mut exports, &mut transfers, &mut transfer_ids, &stop)
                    .await?;
                tokio::select! {
                    biased;
                    _ = stop.changed() => {}
                    Some(result) = exports.join_next() => {
                        self.checkpoint(result.map_err(|_| RuntimeError::WorkerStopped)?).await?;
                    }
                    Some(result) = transfers.join_next() => {
                        let result = result.map_err(|_| RuntimeError::WorkerStopped)?;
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
                    Ok(outcome) => self.checkpoint(outcome).await,
                    Err(_) => Err(RuntimeError::WorkerStopped),
                };
                result = result.and(checkpoint);
            }
        }
        result
    }

    async fn fill_lanes(
        &self,
        exports: &mut JoinSet<LaneResult>,
        transfers: &mut JoinSet<LaneResult>,
        transfer_ids: &mut Vec<String>,
        stop: &watch::Receiver<bool>,
    ) -> Result<(), RuntimeError> {
        let now = SystemTime::now();
        if self
            .worker
            .spool
            .attempt_retirement_due(now)
            .map_err(RuntimeError::Spool)?
        {
            if !exports.is_empty() || !transfers.is_empty() {
                // Let active claims finish so retirement can update the spool.
                return Ok(());
            }
            let worker = self.worker.clone();
            tokio::task::spawn_blocking(move || worker.spool.retire_expired_attempts(now))
                .await
                .map_err(|_| RuntimeError::WorkerStopped)?
                .map_err(RuntimeError::Spool)?;
        }
        if !stopped(stop)
            && exports.is_empty()
            && let Some(work) = self.queue.next(Lane::Export, Default::default()).await?
            && !stopped(stop)
        {
            let worker = self.worker.clone();
            exports.spawn_blocking(move || worker.step(work));
        }
        while !stopped(stop) && transfers.len() < TRANSFER_SLOTS {
            let active =
                std::array::from_fn(|index| transfer_ids.get(index).cloned().unwrap_or_default());
            let Some(work) = self.queue.next(Lane::Transfer, active).await? else {
                break;
            };
            if stopped(stop) {
                break;
            }
            transfer_ids.push(work.delivery.identity.capture_id.clone());
            let worker = self.worker.clone();
            transfers.spawn_blocking(move || worker.step(work));
        }
        Ok(())
    }

    async fn checkpoint(
        &self,
        (id, outcome, failures, wait): LaneResult,
    ) -> Result<(), RuntimeError> {
        let delay_hint = match wait {
            Some(RetryWait::Destination(delay)) => {
                self.queue.defer_destination(&id, delay).await?;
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
                self.queue.save_entry(*entry, delay, failed).await?;
            }
            Outcome::Released => self.queue.release(&id).await?,
            Outcome::Stale => self.queue.mark_stale(&id).await?,
            Outcome::Blocked => self.queue.mark_blocked(&id).await?,
            Outcome::QueueFailed(error) => return Err(error.into()),
            Outcome::Retry => {
                self.queue
                    .defer(&id, retry_delay(failures).max(delay_hint))
                    .await?
            }
        }
        Ok(())
    }
}

impl<T: TransportFactory> Worker<T> {
    fn step(&self, work: Work) -> LaneResult {
        let mut wait = None;
        let result = match work.state {
            DeliveryState::Selected => self.capture(&work.delivery, work.export_started, &mut wait),
            DeliveryState::Frozen => self.transfer(&work.delivery, &mut wait),
            DeliveryState::Accepted => self.release(&work.delivery),
            DeliveryState::Stale | DeliveryState::Blocked => {
                unreachable!("queue returned an inactive delivery")
            }
        };
        let outcome = match result {
            Ok(outcome) => outcome,
            Err(CaptureError::InterruptedCapture | CaptureError::CorruptSpool)
                if work.state != DeliveryState::Accepted =>
            {
                Outcome::Blocked
            }
            Err(_) => Outcome::Retry,
        };
        (
            work.delivery.identity.capture_id,
            outcome,
            work.failures,
            wait,
        )
    }

    /// Reuse a complete spool record after a crash between spool and SQLite
    /// writes. An absent spool after possible dispatch cannot authorize capture.
    fn capture(
        &self,
        delivery: &Delivery,
        export_started: bool,
        wait: &mut Option<RetryWait>,
    ) -> Result<Outcome, CaptureError> {
        let mut claim = self.spool.claim_export(delivery.identity.clone())?;
        let saved = claim.entry()?;
        if let Some(entry) = &saved {
            if entry.state != CaptureState::Preparing {
                return Ok(saved_outcome(entry.clone(), Duration::ZERO));
            }
        } else if export_started {
            return Err(CaptureError::InterruptedCapture);
        }
        let mut transport = self.transport.connect(delivery)?;
        let result =
            self.capture_source(delivery, export_started, saved, &mut claim, &mut transport);
        *wait = self.transport.retry_wait(&transport);
        result
    }

    /// Keep reservation replay and export on the same adapter and saved binding.
    fn capture_source(
        &self,
        delivery: &Delivery,
        export_started: bool,
        saved: Option<QueueEntry>,
        claim: &mut SpoolClaim,
        transport: &mut T::Adapter,
    ) -> Result<Outcome, CaptureError> {
        let candidate = match self.prepare(delivery, claim, transport) {
            Ok(candidate) => candidate,
            Err(error) => {
                if self.transport.retry_wait(transport).is_none()
                    && saved.is_some_and(|entry| entry.can_replay_reservation())
                {
                    if let Err(error) = self
                        .queue
                        .mark_reservation_intent(&delivery.identity.capture_id)
                    {
                        return Ok(Outcome::QueueFailed(error));
                    }
                    claim.replay_reservation(transport)?;
                }
                if matches!(error, CaptureError::SourceChanged)
                    && !export_started
                    && claim.is_absent()?
                {
                    return Ok(Outcome::Stale);
                }
                return Err(error);
            }
        };
        let expected_generation = delivery
            .source_version
            .starts_with(antiburn_cloud_capture::FILE_GENERATION_PREFIX)
            .then_some(delivery.source_version.as_str());
        let mut checkpoint_error = None;
        let entry = claim.capture(
            &candidate,
            expected_generation,
            Default::default(),
            transport,
            || {
                self.queue
                    .mark_reservation_intent(&delivery.identity.capture_id)
                    .map_err(|error| {
                        checkpoint_error = Some(error);
                        CaptureError::Busy
                    })
            },
        );
        if let Some(error) = checkpoint_error {
            return Ok(Outcome::QueueFailed(error));
        }
        if matches!(
            entry,
            Err(CaptureError::SourceChanged | CaptureError::FileGenerationChanged)
        ) && !export_started
            && claim.is_absent()?
        {
            return Ok(Outcome::Stale);
        }
        let entry = entry?;
        Ok(saved_outcome(entry, Duration::ZERO))
    }

    fn prepare(
        &self,
        delivery: &Delivery,
        claim: &mut SpoolClaim,
        transport: &mut T::Adapter,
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
        let folders = ProjectSelection::new(delivery.approved_folders.clone())?;
        let mut candidate = folders
            .admit_with_limits(&candidate, &limits)?
            .ok_or(CaptureError::SourceChanged)?;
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
        let mut claim = self.spool.claim_saved(delivery.identity.clone())?;
        let saved = claim.entry()?.ok_or(CaptureError::InterruptedCapture)?;
        match saved.state {
            CaptureState::Accepted => return Ok(saved_outcome(saved, Duration::ZERO)),
            CaptureState::Cancelled => return Err(CaptureError::InterruptedCapture),
            _ => {}
        }
        let mut transport = self.transport.connect(delivery)?;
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
            match self
                .queue
                .claim_finalization_replay(&delivery.identity.capture_id, FINALIZATION_REPLAY_LIMIT)
            {
                Ok(true) => {
                    result = claim.replay_finalization(reason, &mut transport);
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

    /// The scheduler reaches this lane only after the receipt and byte counts
    /// commit. A crash after file release and before SQLite update is idempotent.
    fn release(&self, delivery: &Delivery) -> Result<Outcome, CaptureError> {
        self.spool
            .claim_saved(delivery.identity.clone())?
            .acknowledge_accepted()?;
        Ok(Outcome::Released)
    }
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
