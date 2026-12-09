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
        exports: &mut JoinSet<(String, Outcome, u32)>,
        transfers: &mut JoinSet<(String, Outcome, u32)>,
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
        (id, outcome, failures): (String, Outcome, u32),
    ) -> Result<(), RuntimeError> {
        match outcome {
            Outcome::Saved {
                entry,
                delay,
                failed,
            } => {
                let delay = if failed { retry_delay(failures) } else { delay };
                self.queue.save_entry(*entry, delay, failed).await?;
            }
            Outcome::Released => self.queue.release(&id).await?,
            Outcome::Stale => self.queue.mark_stale(&id).await?,
            Outcome::Blocked => self.queue.mark_blocked(&id).await?,
            Outcome::QueueFailed(error) => return Err(error.into()),
            Outcome::Retry => self.queue.defer(&id, retry_delay(failures)).await?,
        }
        Ok(())
    }
}

impl<T: TransportFactory> Worker<T> {
    fn step(&self, work: Work) -> (String, Outcome, u32) {
        let result = match work.state {
            DeliveryState::Selected => self.capture(&work.delivery, work.export_started),
            DeliveryState::Frozen => self.transfer(&work.delivery),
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
        (work.delivery.identity.capture_id, outcome, work.failures)
    }

    /// Reuse a complete spool record after a crash between spool and SQLite
    /// writes. An absent spool after possible dispatch cannot authorize capture.
    fn capture(&self, delivery: &Delivery, export_started: bool) -> Result<Outcome, CaptureError> {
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
        let candidate = match self.prepare(delivery, &mut claim, &mut transport) {
            Ok(candidate) => candidate,
            Err(error) => {
                if saved.is_some_and(|entry| entry.can_replay_reservation()) {
                    self.mark_reservation_intent(delivery)?;
                    claim.replay_reservation(&mut transport)?;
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
        let entry = claim.capture(
            &candidate,
            expected_generation,
            Default::default(),
            &mut transport,
            || self.mark_reservation_intent(delivery),
        );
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

    fn mark_reservation_intent(&self, delivery: &Delivery) -> antiburn_cloud_capture::Result<()> {
        self.queue
            .mark_reservation_intent(&delivery.identity.capture_id)
            .map_err(|_| CaptureError::Transport(TransportError::Rejected))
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

    fn transfer(&self, delivery: &Delivery) -> Result<Outcome, CaptureError> {
        let mut claim = self.spool.claim_saved(delivery.identity.clone())?;
        let saved = claim.entry()?.ok_or(CaptureError::InterruptedCapture)?;
        if saved.state == CaptureState::Accepted {
            return Ok(saved_outcome(saved, Duration::ZERO));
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
                Ok(false) => {}
                Err(error) => return Ok(Outcome::QueueFailed(error)),
            }
        }
        let step = match result {
            Ok(step) => step,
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
