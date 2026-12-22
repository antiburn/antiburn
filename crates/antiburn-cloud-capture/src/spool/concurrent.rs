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
    /// Open the spool under its owner lock. Acknowledge each saved deletion
    /// only after finding the matching terminal proof in the host database.
    pub fn open(path: &Path, limits: Limits) -> Result<Self> {
        Ok(Self {
            spool: Spool::open_owned(path, limits, true)?,
            active: Arc::default(),
        })
    }

    /// Physical directory identity for the database's spool binding.
    pub fn physical_identity(&self) -> Result<(u64, u64)> {
        self.spool.check_lock()?;
        self.spool.root.physical_identity()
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

    /// Return the published or staged IDs to check for recovery when the entry
    /// quota is full. Other names still count against the quota. Run on a
    /// blocking worker when the export lane is free.
    pub fn full_entry_ids(&self) -> Result<Option<Vec<String>>> {
        let names = self.spool.directories()?;
        if names.len() < self.spool.limits.queue_entries {
            return Ok(None);
        }
        Ok(Some(
            names
                .iter()
                .filter_map(|name| {
                    let name = name.to_str()?;
                    let id = name
                        .strip_prefix(".new-")
                        .or_else(|| name.strip_prefix(".delete-"))
                        .unwrap_or(name);
                    safe_id(id).then(|| id.to_owned())
                })
                .collect(),
        ))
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
        self.spool.check_lock()?;
        let mut active = lock_state(&self.active)?;
        if (export && active.exporting) || !active.capture_ids.insert(identity.capture_id.clone()) {
            return Err(Error::Busy);
        }
        active.exporting |= export;
        Ok(SpoolClaim {
            identity,
            export,
            relationship: None,
            active: self.active.clone(),
            spool: Spool {
                root: self.spool.root.clone(),
                root_path: self.spool.root_path.clone(),
                require_named_root: true,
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
    relationship: Option<RelationshipProof>,
    active: Arc<Mutex<ActiveClaims>>,
    spool: Spool,
}

impl SpoolClaim {
    /// Reject a new manifest if the final metadata differs from the selected
    /// proof. This includes a selection with no known parent. Frozen retries
    /// never read a new proof.
    pub fn require_relationship(&mut self, proof: RelationshipProof) {
        self.relationship = Some(proof);
    }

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
                if entry.state == CaptureState::Preparing
                    && directory
                        .names(MAX_DIRECTORY_FILES)?
                        .iter()
                        .any(|name| name == "record.next")
                {
                    if self.export {
                        return Err(Error::InterruptedCapture);
                    }
                    self.spool
                        .check_preparation_write(&directory, &entry, false)?;
                    return Ok(Some(entry));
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
            Err(Error::CorruptSpool) => self.accepted_deletion(),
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
            relationship: self.relationship.clone(),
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
        self.spool.check_lock()?;
        let (directory, entry) = self.spool.open_entry(&self.identity.capture_id)?;
        if entry.identity != self.identity {
            return Err(Error::IdentityMismatch);
        }
        if entry.can_replay_reservation() {
            let names = directory.names(MAX_DIRECTORY_FILES)?;
            if names.len() == 2
                && names
                    .iter()
                    .all(|name| matches!(name.as_str(), "record.json" | "record.next"))
            {
                // The old record has the exact request. With no staged bytes,
                // another exact replay can replace an interrupted reply write.
                self.spool
                    .check_preparation_write(&directory, &entry, false)?;
                self.remove_preparation_write(&directory)?;
            }
        }
        self.spool.replay_reservation(&self.identity, transport)
    }

    /// Whether a preparation has no staged bytes or uncertain writes.
    pub fn is_empty_preparation(&self, entry: &QueueEntry) -> Result<bool> {
        if entry.identity != self.identity {
            return Err(Error::IdentityMismatch);
        }
        self.spool.is_empty_preparation(entry)
    }

    /// Discard an unpublished source version only after durable host state
    /// proves that no reservation for this capture could have reached Cloud.
    pub fn discard_unsent_preparation(&mut self, entry: &QueueEntry) -> Result<()> {
        if !self.export
            || entry.state != CaptureState::Preparing
            || entry.reservation_id.is_some()
            || !self.is_empty_preparation(entry)?
        {
            return Err(Error::InterruptedCapture);
        }
        self.spool.release_entry(&self.identity.capture_id)
    }

    /// Finish an interrupted discard after the host proves that the exact
    /// selection never started a reservation. Leave terminal records for their
    /// own acknowledgment paths.
    pub fn resume_unsent_preparation_discard(&self) -> Result<()> {
        self.spool.check_lock()?;
        let id = &self.identity.capture_id;
        let marker = format!(".delete-{id}");
        let directory = match self.spool.root.open_dir(&marker) {
            Ok(directory) => directory,
            Err(Error::Io(std::io::ErrorKind::NotFound)) => return Ok(()),
            Err(error) => return Err(error),
        };
        for sibling in [id, &format!(".new-{id}")] {
            if !matches!(
                self.spool.root.kind(sibling),
                Err(Error::Io(std::io::ErrorKind::NotFound))
            ) {
                return Err(Error::CorruptSpool);
            }
        }
        if !directory.names(MAX_DIRECTORY_FILES)?.is_empty() {
            let entry = self.spool.read_directory_entry(&directory, id)?;
            if entry.state != CaptureState::Preparing {
                return Ok(());
            }
            if entry.identity != self.identity {
                return Err(Error::IdentityMismatch);
            }
            if entry.reservation_id.is_some() || !Spool::preparation_is_empty(&entry, &directory)? {
                return Err(Error::InterruptedCapture);
            }
        }
        self.spool.check_lock()?;
        self.spool.remove_entry(&marker)
    }

    /// Check integrity status without negotiating a new plan, sending content,
    /// or submitting finalization. Keep unproved receipts and bytes in place.
    pub fn reconcile_only(&mut self, transport: &mut impl Transport) -> Result<QueueEntry> {
        self.spool.check_lock()?;
        let (directory, mut entry) = self.spool.open_entry(&self.identity.capture_id)?;
        if entry.identity != self.identity {
            return Err(Error::IdentityMismatch);
        }
        if entry.state == CaptureState::Accepted {
            return Ok(entry);
        }
        if let Some(((reservation, manifest), plan)) = entry
            .reservation_id
            .clone()
            .zip(entry.manifest.clone())
            .zip(entry.upload_plan.clone())
        {
            self.spool.reconcile_status(
                &directory,
                &mut entry,
                transport,
                &reservation,
                &manifest,
                &plan,
            )?;
        }
        Ok(entry)
    }

    /// Check both the named spool root and the owner lock while dispatching a
    /// request that is outside the normal transfer protocol, such as cancel.
    pub fn check_owner(&self) -> Result<()> {
        self.spool.check_lock()
    }

    /// Apply the host policy to the digest-verified first frozen Codex header.
    pub fn check_saved_codex_header(
        &self,
        locator: &SourceLocator,
        policy: CodexHeaderPolicy,
    ) -> Result<()> {
        self.spool
            .check_saved_codex_header(&self.identity, locator, policy)
    }

    /// Advance one saved capture under the same immutable reservation and plan.
    pub fn resume_step(&mut self, transport: &mut impl Transport) -> Result<ResumeStep> {
        self.spool.resume_step(&self.identity, transport)
    }

    /// Advance the saved capture and check status before any finalization
    /// replay. The caller owns the replay schedule and budget.
    pub fn resume_step_without_finalization_replay(
        &mut self,
        transport: &mut impl Transport,
    ) -> Result<ResumeStep> {
        self.spool
            .resume_step_without_finalization_replay(&self.identity, transport)
    }

    /// Run up to two steps under this claim, without finalization replay.
    /// Return the last step. Before the second part, the host must checkpoint
    /// the first confirmation and recheck priority and source authority.
    /// Return false to yield. The transport must authorize each request.
    pub fn resume_transfer_turn(
        &mut self,
        transport: &mut impl Transport,
        continue_transfer: impl Fn(&Self, &QueueEntry) -> Result<bool>,
    ) -> Result<ResumeStep> {
        self.spool.advance_capture(
            &self.identity,
            transport,
            false,
            Some(&|entry| continue_transfer(self, entry)),
        )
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

    /// Release bytes after the host saves a confirmed terminal cancellation.
    pub fn acknowledge_cancelled(&mut self) -> Result<()> {
        if self.spool.is_absent(&self.identity)? || self.finish_deletion(CaptureState::Cancelled)? {
            return Ok(());
        }
        let (directory, entry) = self.spool.open_entry(&self.identity.capture_id)?;
        if entry.identity != self.identity {
            return Err(Error::IdentityMismatch);
        }
        if entry.state == CaptureState::Preparing
            && directory
                .names(MAX_DIRECTORY_FILES)?
                .iter()
                .any(|name| name == "record.next")
        {
            self.spool
                .check_preparation_write(&directory, &entry, true)?;
            self.remove_preparation_write(&directory)?;
        }
        self.spool.cancel(&self.identity)
    }

    fn remove_preparation_write(&self, directory: &Directory) -> Result<()> {
        self.spool.check_lock()?;
        directory.remove("record.next", false)?;
        directory.sync()
    }

    fn finish_deletion(&self, state: CaptureState) -> Result<bool> {
        let id = &self.identity.capture_id;
        let marker = format!(".delete-{id}");
        let directory = match self.spool.root.open_dir(&marker) {
            Ok(directory) => directory,
            Err(Error::Io(std::io::ErrorKind::NotFound)) => return Ok(false),
            Err(error) => return Err(error),
        };
        if !directory.names(MAX_DIRECTORY_FILES)?.is_empty() {
            let entry = self.spool.read_directory_entry(&directory, id)?;
            if entry.identity != self.identity || entry.state != state {
                return Err(Error::IdentityMismatch);
            }
        }
        self.spool.recover_marker(&marker, id, false, None)?;
        self.spool.is_absent(&self.identity)
    }

    /// A validated receipt can survive an interrupted deletion. Recover it
    /// under its original ID before the host authorizes local cleanup.
    fn accepted_deletion(&self) -> Result<Option<QueueEntry>> {
        let id = &self.identity.capture_id;
        if ![id.clone(), format!(".new-{id}")].iter().all(|name| {
            matches!(
                self.spool.root.kind(name),
                Err(Error::Io(std::io::ErrorKind::NotFound))
            )
        }) {
            return Err(Error::CorruptSpool);
        }
        let directory = self.spool.root.open_dir(&format!(".delete-{id}"))?;
        let entry = self.spool.read_directory_entry(&directory, id)?;
        if entry.identity != self.identity || entry.state != CaptureState::Accepted {
            return Err(Error::CorruptSpool);
        }
        self.spool.check_entry_layout(&directory, &entry)?;
        Ok(Some(entry))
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
