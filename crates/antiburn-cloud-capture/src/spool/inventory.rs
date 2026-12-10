//! Bounded inventory of private capture directories.

use super::*;
use std::ffi::OsString;
use std::io::ErrorKind;

impl Spool {
    /// List validated snapshots by capture ID without reading chunk bodies.
    /// Recheck damaged entries and retry validated terminal deletions before listing.
    /// Return an error if the root inventory cannot establish which IDs exist.
    pub fn entries(&self) -> Result<Vec<QueueEntry>> {
        self.entries_at(SystemTime::now())
    }

    /// Keep the sweep time even for a record that cannot be read until later.
    pub(super) fn entries_at(&self, now: SystemTime) -> Result<Vec<QueueEntry>> {
        let mut entries = Vec::new();
        for name in self.directories()? {
            let Some(name) = name.to_str() else { continue };
            if let Some(id) = name.strip_prefix(".delete-").filter(|id| safe_id(id)) {
                if !self.require_named_root {
                    // If deletion is still blocked, leave the marker for the next inventory.
                    let _ = self.recover_marker(name, id, false, None);
                }
                continue;
            }
            if !safe_id(name) {
                continue;
            }
            match self.inventory_entry(name) {
                Ok(Some(entry)) => entries.push(entry),
                Ok(None) => {}
                Err(_) => {
                    let mut damaged = lock_state(&self.damaged_entries)?;
                    let checked_at = damaged.entry(name.into()).or_insert(now);
                    *checked_at = (*checked_at).max(now);
                }
            }
        }
        entries.sort_by(|left, right| left.identity.capture_id.cmp(&right.identity.capture_id));
        Ok(entries)
    }

    /// Confirm that neither the published directory nor a publication or deletion
    /// marker remains. A damaged capture omitted by `entries` is still present.
    /// The host needs this proof before finishing an interrupted local deletion.
    /// Absence alone says nothing about delivery of a network request.
    pub fn is_absent(&self, identity: &CaptureIdentity) -> Result<bool> {
        identity.validate()?;
        self.check_lock()?;
        let id = &identity.capture_id;
        for name in [id.clone(), format!(".new-{id}"), format!(".delete-{id}")] {
            match self.root.kind(&name) {
                Ok(_) => return Ok(false),
                Err(Error::Io(ErrorKind::NotFound)) => {}
                Err(error) => return Err(error),
            }
        }
        Ok(true)
    }

    /// List IDs present in the spool but omitted because validation failed.
    /// The host uses them to look up terminal proof. They cannot authorize work.
    pub fn damaged_capture_ids(&self) -> Result<Vec<String>> {
        if lock_state(&self.damaged_entries)?.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.directories()?;
        let damaged = lock_state(&self.damaged_entries)?;
        Ok(names
            .into_iter()
            .filter_map(|name| name.into_string().ok())
            .filter(|id| damaged.contains_key(id))
            .collect())
    }

    /// Finish a cancelled record write for an empty preparation. The host must
    /// first verify the exact capture's durable Cloud suppression. A temporary
    /// file must include the cancelled record's identity and state. Every
    /// written byte must match. Preserve other layouts and temporary files.
    pub fn finish_suppressed_preparation(&mut self, identity: &CaptureIdentity) -> Result<()> {
        identity.validate()?;
        self.check_lock()?;
        let id = &identity.capture_id;
        let (directory, mut entry) = self.open_entry(id)?;
        if entry.identity != *identity {
            return Err(Error::IdentityMismatch);
        }
        if entry.state != CaptureState::Preparing || entry.manifest.is_some() {
            return Ok(());
        }
        let mut names = directory.names(MAX_DIRECTORY_FILES)?;
        names.sort_unstable();
        if names != ["record.json", "record.next"] {
            return Ok(());
        }

        entry.state = CaptureState::Cancelled;
        let expected = encode_bounded(&entry, RECORD_BYTES)?;
        let encoded_identity = encode_bounded(identity, RECORD_BYTES)?;
        let prefix = [
            br#"{"identity":"#.as_slice(),
            &encoded_identity,
            br#","state":"cancelled""#,
        ]
        .concat();
        if !expected.starts_with(&prefix) {
            return Err(Error::CorruptSpool);
        }
        self.check_lock()?;
        if directory.finish_record_write(&expected, prefix.len())? {
            self.release_entry(id)?;
            lock_state(&self.damaged_entries)?.remove(id);
        }
        Ok(())
    }

    /// Check publication and record bindings. Keep the directory handle for layout checks and writes.
    pub(super) fn open_entry(&self, id: &str) -> Result<(Directory, QueueEntry)> {
        self.check_available_id(id)?;
        let directory = self.root.open_dir(id)?;
        let entry = self.read_directory_entry(&directory, id)?;
        Ok((directory, entry))
    }

    fn inventory_entry(&self, id: &str) -> Result<Option<QueueEntry>> {
        let (directory, mut entry) = self.open_entry(id)?;
        if !self.recheck_damaged_entry(&directory, &mut entry)? || pending_acceptance(&entry) {
            return Ok(None);
        }
        if matches!(
            entry.state,
            CaptureState::Preparing | CaptureState::Accepted
        ) {
            // Recovery or acknowledgment can release these entries.
            self.check_entry_layout(&directory, &entry)?;
        }
        Ok(Some(entry))
    }

    /// A retained marker reserves the ID even when no published record exists.
    pub(super) fn check_available_id(&self, id: &str) -> Result<()> {
        for marker in [format!(".new-{id}"), format!(".delete-{id}")] {
            match self.root.kind(&marker) {
                Err(Error::Io(ErrorKind::NotFound)) => {}
                Ok(_) => return Err(Error::CorruptSpool),
                Err(error) => return Err(error),
            }
        }
        Ok(())
    }

    pub(super) fn check_lock(&self) -> Result<()> {
        if self.require_named_root {
            self.root.verify_path(&self.root_path)?;
        }
        // The path must still name the private file whose lock we hold.
        let lock = self.root.file("queue.lock", false)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            let actual = lock.metadata()?;
            let held = self._lock.metadata()?;
            if (actual.dev(), actual.ino()) != (held.dev(), held.ino()) {
                return Err(Error::Busy);
            }
        }
        #[cfg(windows)]
        if !crate::windows::same_file(&lock, &self._lock)? {
            return Err(Error::Busy);
        }
        drop(lock);
        Ok(())
    }

    pub(super) fn directories(&self) -> Result<Vec<OsString>> {
        self.check_lock()?;
        let mut names = self.root.source_names(self.limits.queue_entries + 2)?;
        names.retain(|name| name != "queue.lock" && name != LEGACY_CODEX_EXCLUSIONS);
        if names.len() > self.limits.queue_entries {
            return Err(Error::Limit);
        }
        Ok(names)
    }

    /// Charge both record slots and every other file, including unknown files.
    /// Refuse admission if private handles cannot measure the complete spool.
    pub(super) fn usage(&self) -> Result<(u64, usize)> {
        let names = self.directories()?;
        match self.measure_usage(&names) {
            // A transfer can rename a directory or replace a record during this scan.
            Err(Error::Io(ErrorKind::NotFound)) => self.measure_usage(&self.directories()?),
            result => result,
        }
        .map_err(|_| Error::SpoolCapacity)
    }

    fn measure_usage(&self, names: &[OsString]) -> Result<(u64, usize)> {
        let mut used = 0u64;
        for name in names {
            let name = name.to_str().ok_or(Error::SpoolCapacity)?;
            let size = self
                .root
                .open_dir(name)
                .and_then(|directory| entry_bytes(&directory))?;
            used = used.checked_add(size).ok_or(Error::SpoolCapacity)?;
        }
        Ok((used, names.len()))
    }

    /// Check each record before scheduling or deleting it. Older accepted
    /// receipts can lack chunks that a previous version already released.
    pub(super) fn check_entry_layout(
        &self,
        directory: &Directory,
        entry: &QueueEntry,
    ) -> Result<()> {
        check_files(
            directory,
            entry,
            entry.state == CaptureState::Accepted || pending_acceptance(entry),
            false,
        )
    }

    /// Check a published preparation with a temporary record. It can only
    /// reconcile or release after confirmed cancellation, never export again.
    /// Only terminal acknowledgment can accept an exact cancelled record
    /// written before a reservation was known.
    pub(super) fn check_preparation_write(
        &self,
        directory: &Directory,
        entry: &QueueEntry,
        confirmed_cancelled: bool,
    ) -> Result<()> {
        if entry.state != CaptureState::Preparing {
            return Err(Error::InterruptedCapture);
        }
        let bytes = directory.read_bounded("record.next", RECORD_BYTES)?;
        let identity = encode_bounded(&entry.identity, RECORD_BYTES)?;
        let prefix = [br#"{"identity":"#.as_slice(), &identity, br#","state":"#].concat();
        if !bytes.starts_with(&prefix) && !prefix.starts_with(&bytes) {
            return Err(Error::CorruptSpool);
        }
        match serde_json::from_slice::<QueueEntry>(&bytes) {
            Ok(next) if confirmed_cancelled && next.state == CaptureState::Cancelled => {
                let mut cancelled = entry.clone();
                cancelled.state = CaptureState::Cancelled;
                if bytes != encode_bounded(&cancelled, RECORD_BYTES)? {
                    return Err(Error::CorruptSpool);
                }
            }
            Ok(next)
                if next.identity == entry.identity
                    && next.reservation_request == entry.reservation_request
                    && entry
                        .reservation_id
                        .as_ref()
                        .is_none_or(|id| next.reservation_id.as_ref() == Some(id))
                    && (entry.reservation_id.is_some()
                        || next.state == CaptureState::Preparing)
                    && matches!(
                        next.state,
                        CaptureState::Preparing | CaptureState::Queued | CaptureState::Cancelled
                    )
                    && next.server_status.is_none() => {}
            Err(error) if error.is_eof() => {}
            _ => return Err(Error::CorruptSpool),
        }
        check_files(directory, entry, false, true)
    }

    pub(super) fn recover_terminal_entries(&mut self) -> Result<()> {
        let now = SystemTime::now();
        for name in self.directories()? {
            let Some(name) = name.to_str() else { continue };
            let (id, result) = if let Some(id) = name.strip_prefix(".new-").filter(|id| safe_id(id))
            {
                (id, self.recover_marker(name, id, true, None))
            } else if let Some(id) = name.strip_prefix(".delete-").filter(|id| safe_id(id)) {
                if self.require_named_root {
                    continue;
                }
                (id, self.recover_marker(name, id, false, None))
            } else if safe_id(name) {
                (
                    name,
                    self.open_entry(name).and_then(|(directory, mut entry)| {
                        self.recover_entry(&directory, &mut entry, now)
                    }),
                )
            } else {
                continue;
            };
            if result.is_err() {
                lock_state(&self.damaged_entries)?.insert(id.into(), now);
            }
        }
        Ok(())
    }

    /// Use the startup checks after a repair. Return false if recovery finished
    /// a saved cancellation. A failed check keeps this capture isolated.
    pub(super) fn recheck_damaged_entry(
        &self,
        directory: &Directory,
        entry: &mut QueueEntry,
    ) -> Result<bool> {
        let checked_at = lock_state(&self.damaged_entries)?
            .get(&entry.identity.capture_id)
            .copied();
        let Some(checked_at) = checked_at else {
            return Ok(true);
        };
        self.recover_entry(directory, entry, checked_at.max(SystemTime::now()))?;
        lock_state(&self.damaged_entries)?.remove(&entry.identity.capture_id);
        Ok(self.require_named_root || entry.state != CaptureState::Cancelled)
    }

    fn recover_entry(
        &self,
        directory: &Directory,
        entry: &mut QueueEntry,
        now: SystemTime,
    ) -> Result<()> {
        self.check_entry_layout(directory, entry)?;
        if entry.state == CaptureState::Cancelled {
            if self.require_named_root {
                return Ok(());
            }
            return self.release_entry(&entry.identity.capture_id);
        }
        if pending_acceptance(entry) {
            entry.state = CaptureState::Accepted;
        } else if !Self::retire_if_due(entry, now) {
            return self.remember_deadline(entry);
        }
        self.save(directory, entry)
    }

    pub(super) fn resume_accepted_deletion(&self, identity: &CaptureIdentity) -> Result<()> {
        let id = &identity.capture_id;
        let name = format!(".delete-{id}");
        match self.root.kind(&name) {
            Ok(_) => self.recover_marker(&name, id, false, Some(identity)),
            Err(Error::Io(ErrorKind::NotFound)) => Ok(()),
            Err(error) => Err(error),
        }
    }

    pub(super) fn recover_marker(
        &self,
        name: &str,
        id: &str,
        unpublished: bool,
        accepted_identity: Option<&CaptureIdentity>,
    ) -> Result<()> {
        self.check_lock()?;
        // Publication and deletion use atomic renames. Two names for one ID
        // cannot result from an interrupted rename.
        let other = if unpublished {
            format!(".delete-{id}")
        } else {
            format!(".new-{id}")
        };
        for sibling in [id, &other] {
            if !matches!(self.root.kind(sibling), Err(Error::Io(ErrorKind::NotFound))) {
                return Ok(());
            }
        }
        let directory = self.root.open_dir(name)?;
        let files = directory.names(MAX_DIRECTORY_FILES)?;
        if unpublished {
            // Reserve runs only after the spool renames this directory.
            match files.as_slice() {
                [] => {}
                [file] if matches!(file.as_str(), "record.next" | "record.json") => {
                    if !unpublished_preparation(&directory, file, id)? {
                        return Ok(());
                    }
                    directory.remove(file, false)?;
                }
                _ => return Ok(()),
            }
            return self.remove_empty_directory(name, &directory);
        }
        if !files.is_empty() {
            let entry = self.read_directory_entry(&directory, id)?;
            if let Some(identity) = accepted_identity {
                if entry.identity != *identity {
                    return Err(Error::IdentityMismatch);
                }
                if entry.state != CaptureState::Accepted {
                    return Err(Error::NotAccepted);
                }
            }
            let empty_preparation = entry.state == CaptureState::Preparing
                && !entry.can_replay_reservation()
                && entry.manifest.is_none()
                && files == ["record.json"];
            if !(empty_preparation
                || matches!(
                    entry.state,
                    CaptureState::Accepted | CaptureState::Cancelled
                ))
            {
                return Ok(());
            }
            check_files(&directory, &entry, true, false)?;
        }
        self.remove_entry(name)
    }
}

/// Require the complete initial record before unlinking it. Decoding the
/// struct detects duplicate fields. Comparing the stored object also detects
/// unknown or missing fields that the normal queue reader would ignore.
fn unpublished_preparation(directory: &Directory, file: &str, id: &str) -> Result<bool> {
    let bytes = directory.read_bounded(file, RECORD_BYTES)?;
    let entry: QueueEntry = serde_json::from_slice(&bytes)?;
    if entry.state != CaptureState::Preparing
        || entry.reservation_id.is_some()
        || entry.manifest.is_some()
    {
        return Ok(false);
    }
    let entry = Spool::validate_entry(id, entry)?;
    let mut fields: serde_json::Map<String, serde_json::Value> = serde_json::from_slice(&bytes)?;
    // The legacy writer stored neither an exact request nor an attempt flag.
    if !fields.contains_key("reservation_request") {
        fields.entry("attempt_retired").or_insert(false.into());
    }
    Ok(serde_json::Value::Object(fields) == serde_json::to_value(entry)?)
}

fn pending_acceptance(entry: &QueueEntry) -> bool {
    matches!(
        entry.state,
        CaptureState::Queued | CaptureState::AwaitingIntegrity
    ) && entry
        .server_status
        .as_ref()
        .is_some_and(|status| status.integrity_accepted)
}

fn check_files(
    directory: &Directory,
    entry: &QueueEntry,
    allow_missing: bool,
    allow_preparation_write: bool,
) -> Result<()> {
    if entry.manifest.is_some()
        && (entry.reservation_id.is_none() || entry.state == CaptureState::Preparing)
        || entry.state == CaptureState::Cancelled
            && entry
                .server_status
                .as_ref()
                .is_some_and(|status| status.integrity_accepted)
    {
        return Err(Error::CorruptSpool);
    }
    let mut expected = BTreeMap::new();
    if let Some(manifest) = &entry.manifest {
        for (key, chunk) in manifest.chunks() {
            expected.insert(chunk_name(&key), chunk.compressed_bytes);
        }
    }
    for name in directory.names(MAX_DIRECTORY_FILES)? {
        // Rewriting a preparation would unlink this possible next record and
        // make an interrupted capture appear safe to retry from the source.
        if name == "record.next"
            && entry.state == CaptureState::Preparing
            && !allow_preparation_write
        {
            return Err(Error::CorruptSpool);
        }
        let size = directory.file(&name, false)?.metadata()?.len();
        if name == "record.json" || name == "record.next" {
            if size > RECORD_BYTES {
                return Err(Error::CorruptSpool);
            }
        } else if entry.manifest.is_some() {
            if expected.remove(&name) != Some(size) {
                return Err(Error::CorruptSpool);
            }
        } else if entry.reservation_id.is_none() || !staged_chunk(&name) {
            return Err(Error::CorruptSpool);
        }
    }
    if !allow_missing && !expected.is_empty() {
        return Err(Error::CorruptSpool);
    }
    Ok(())
}

fn staged_chunk(name: &str) -> bool {
    let Some((stream, index)) = name
        .strip_prefix("chunk-")
        .and_then(|name| name.strip_suffix(".gz"))
        .and_then(|name| name.rsplit_once('-'))
    else {
        return false;
    };
    matches!(
        stream,
        "transcript" | "native-companion" | "native-rows" | "cursor-ide-rows" | "capture-metadata"
    ) && index.len() == 5
        && index.bytes().all(|byte| byte.is_ascii_digit())
}

fn entry_bytes(directory: &Directory) -> Result<u64> {
    let mut used = 2 * RECORD_BYTES;
    for name in directory.names(MAX_DIRECTORY_FILES)? {
        let size = directory.file(&name, false)?.metadata()?.len();
        let extra = if name == "record.json" || name == "record.next" {
            size.saturating_sub(RECORD_BYTES)
        } else {
            size
        };
        used = used.checked_add(extra).ok_or(Error::Limit)?;
    }
    Ok(used)
}
