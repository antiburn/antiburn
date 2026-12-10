//! Separate capture claims under one spool owner lock.

use super::*;

/// Share one process owner across distinct capture claims. At most one claim
/// can write new chunk files, so admission uses the same spool quota as before.
/// Claim I/O holds the owner lock and releases the in-process mutex.
pub struct ConcurrentSpool {
    spool: Spool,
    active: Arc<Mutex<ActiveClaims>>,
}

#[derive(Default)]
struct ActiveClaims {
    capture_ids: BTreeSet<String>,
    exporting: bool,
}

impl ConcurrentSpool {
    /// Take ownership of an opened spool after its startup recovery completes.
    pub fn new(spool: Spool) -> Self {
        Self {
            spool,
            active: Arc::default(),
        }
    }

    /// Check the earliest known attempt deadline without reading the spool.
    pub fn attempt_retirement_due(&self, now: SystemTime) -> Result<bool> {
        self.spool.attempt_retirement_due(now)
    }

    /// Retire due attempts on a blocking worker. Release all claims first.
    /// Hold the claim mutex during the sweep so it cannot race a new claim.
    pub fn retire_expired_attempts(&self, now: SystemTime) -> Result<()> {
        let active = lock_state(&self.active)?;
        if !active.capture_ids.is_empty() {
            return Err(Error::Busy);
        }
        self.spool.retire_expired_attempts(now)
    }

    /// Claim one source export. Release the claim before trying another.
    pub fn claim_export(&self, identity: CaptureIdentity) -> Result<SpoolClaim> {
        self.claim(identity, true)
    }

    /// Claim a saved capture for transfer, reservation reconciliation, or
    /// receipt acknowledgment. A second claim on this capture returns `Busy`.
    pub fn claim_saved(&self, identity: CaptureIdentity) -> Result<SpoolClaim> {
        self.claim(identity, false)
    }

    fn claim(&self, identity: CaptureIdentity, export: bool) -> Result<SpoolClaim> {
        identity.validate()?;
        let mut active = lock_state(&self.active)?;
        if (export && active.exporting) || !active.capture_ids.insert(identity.capture_id.clone()) {
            return Err(Error::Busy);
        }
        active.exporting |= export;
        Ok(SpoolClaim {
            identity,
            export,
            active: self.active.clone(),
            spool: Spool {
                root: self.spool.root.clone(),
                limits: self.spool.limits.clone(),
                _lock: self.spool._lock.clone(),
                next_attempt_deadline: self.spool.next_attempt_deadline.clone(),
                damaged_entries: self.spool.damaged_entries.clone(),
            },
        })
    }
}

/// Exclusive access to one capture record. Run its I/O on a bounded blocking
/// worker. Dropping the claim leaves the spool record and bytes in place.
pub struct SpoolClaim {
    identity: CaptureIdentity,
    export: bool,
    active: Arc<Mutex<ActiveClaims>>,
    spool: Spool,
}

impl SpoolClaim {
    /// Check that this claim has neither a saved record nor a pending marker.
    /// The host must independently rule out any prior reservation dispatch.
    pub fn is_absent(&self) -> Result<bool> {
        self.spool.is_absent(&self.identity)
    }

    /// Read the saved state without reading or opening any native source.
    /// Missing records with a publication or deletion marker return an error.
    /// Export claims reject a cancelled record or nonempty preparation before
    /// the caller reopens the source. Saved claims can inspect them for recovery.
    pub fn entry(&mut self) -> Result<Option<QueueEntry>> {
        self.spool.check_lock()?;
        match self.spool.open_entry(&self.identity.capture_id) {
            Ok((directory, mut entry)) => {
                if entry.identity != self.identity {
                    return Err(Error::IdentityMismatch);
                }
                if self.export && entry.state == CaptureState::Cancelled {
                    return Err(Error::InterruptedCapture);
                }
                if !self.spool.recheck_damaged_entry(&directory, &mut entry)? {
                    return Ok(None);
                }
                if self.export
                    && entry.state == CaptureState::Preparing
                    && !Spool::preparation_is_empty(&entry, &directory)?
                {
                    return Err(Error::InterruptedCapture);
                }
                Ok(Some(entry))
            }
            Err(Error::Io(std::io::ErrorKind::NotFound)) => Ok(None),
            Err(error) => Err(error),
        }
    }

    /// Freeze the selected source or retry its exact empty reservation. The
    /// caller checks live authority and the original source version first.
    /// The transport must supply a complete [`Transport::reservation_request`].
    /// The checkpoint runs after the spool saves the request and before dispatch.
    pub fn capture(
        &mut self,
        candidate: &Candidate,
        file_generation: Option<&str>,
        sections: MetadataSections,
        transport: &mut impl Transport,
        checkpoint: impl FnOnce() -> Result<()>,
    ) -> Result<QueueEntry> {
        if !self.export {
            return Err(Error::Busy);
        }
        let checkpoint = CaptureCheckpoint {
            file_generation,
            require_saved_request: true,
            before_reserve: checkpoint,
        };
        let Some(entry) = self.entry()? else {
            return self.spool.capture_with_checkpoint(
                self.identity.clone(),
                candidate,
                sections,
                transport,
                checkpoint,
            );
        };
        if entry.state != CaptureState::Preparing {
            return Ok(entry);
        }
        if entry.reservation_request.is_none() {
            return Err(Error::InterruptedCapture);
        }
        self.spool.retry_with_checkpoint(
            self.identity.clone(),
            candidate,
            sections,
            transport,
            checkpoint,
        )
    }

    /// Apply a service-advertised whole-capture limit to this export claim. This
    /// never raises the owner's bounds or changes frozen saved data.
    pub fn limit_export(&mut self, maximum: u64) {
        self.spool.limits.source_bytes = self.spool.limits.source_bytes.min(maximum);
        self.spool.limits.capture_bytes = self.spool.limits.capture_bytes.min(maximum);
    }

    /// Resolve an uncertain reserve reply without reading the provider source.
    pub fn replay_reservation(&mut self, transport: &mut impl Transport) -> Result<QueueEntry> {
        self.spool.replay_reservation(&self.identity, transport)
    }

    /// Advance one saved capture under the same immutable reservation and plan.
    pub fn resume_step(&mut self, transport: &mut impl Transport) -> Result<ResumeStep> {
        self.spool.resume_step(&self.identity, transport)
    }

    /// Poll saved finalization intent first. The caller owns the replay budget.
    pub fn resume_step_without_finalization_replay(
        &mut self,
        transport: &mut impl Transport,
    ) -> Result<ResumeStep> {
        self.spool
            .resume_step_without_finalization_replay(&self.identity, transport)
    }

    /// Recheck a saved finalization under the same reservation and plan.
    pub fn replay_finalization(
        &mut self,
        reason: FinalizationReplay,
        transport: &mut impl Transport,
    ) -> Result<ResumeStep> {
        self.spool
            .replay_finalization(&self.identity, reason, transport)
    }

    /// Release an accepted receipt only after the host commits terminal state.
    pub fn acknowledge_accepted(&mut self) -> Result<()> {
        self.spool.resume_accepted_deletion(&self.identity)?;
        if self.spool.is_absent(&self.identity)? {
            return Ok(());
        }
        self.spool.acknowledge_accepted(&self.identity)
    }
}

impl Drop for SpoolClaim {
    fn drop(&mut self) {
        if let Ok(mut active) = lock_state(&self.active) {
            active.capture_ids.remove(&self.identity.capture_id);
            if self.export {
                active.exporting = false;
            }
        }
    }
}
