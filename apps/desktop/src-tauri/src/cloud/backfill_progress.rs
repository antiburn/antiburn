//! Report durable discovery and transfer results for one destination and scan.

use super::{Job, Policy, Selection, State, Status, Store};
use crate::store::cloud_capture::sync::progress::{CaptureTransfer, Counts, Observation, Scan};
use antiburn_cloud_capture::QueueEntry;
use serde::Serialize;
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

const READ_FAILED: &str = "Could not read saved upload progress.";
const WRITE_FAILED: &str = "Could not save upload progress.";

#[cfg(test)]
#[path = "tests/backfill_progress_integration_tests.rs"]
mod tests;

/// `uploaded` counts matching integrity receipts. `found` is a lower bound
/// while discovery runs or has gaps. Folder counts never grant access.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct UploadProgress {
    uploaded: usize,
    total: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    found: Option<usize>,
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    folder_found: BTreeMap<String, usize>,
    blocked: usize,
    unsupported: usize,
    scan_incomplete: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    transfer: Option<ScanTransfer>,
}

/// Compressed bytes confirmed by Cloud and required by the scan's plans.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct ScanTransfer {
    sent_bytes: u64,
    total_bytes: Option<u64>,
}

impl From<Counts> for UploadProgress {
    fn from(counts: Counts) -> Self {
        let total = (counts.finished && !counts.incomplete).then_some(counts.found);
        Self {
            uploaded: counts.accepted,
            total,
            found: (total.is_none() && counts.found > 0).then_some(counts.found),
            folder_found: counts.folders,
            blocked: counts.blocked,
            unsupported: counts.unsupported,
            scan_incomplete: counts.incomplete,
            transfer: counts.bytes_measured.then_some(ScanTransfer {
                sent_bytes: counts.confirmed_bytes,
                total_bytes: counts.total_bytes,
            }),
        }
    }
}

/// SQLite owns source versions, receipts, and scan identity. Keep only the last
/// aggregate here so publishing status does not need a second storage read.
pub(super) struct BackfillProgress {
    store: Store,
    policy: Policy,
    grant_id: String,
    scan: Scan,
    progress: UploadProgress,
    has_provisional: bool,
    decisions: BTreeMap<&'static str, usize>,
    last_report: Option<Instant>,
    reported_complete: bool,
}

/// Why a discovered source cannot upload on its current turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SourceProblem {
    Blocked,
    Unsupported,
}

impl BackfillProgress {
    pub(super) fn start(
        store: &Store,
        policy: &Policy,
        grant_id: &str,
        background: bool,
        entries: &[QueueEntry],
    ) -> Result<Self, &'static str> {
        let scan =
            Scan::start(store, policy, grant_id, background, entries).map_err(|_| WRITE_FAILED)?;
        Self::load(store, policy, grant_id, scan)
    }

    pub(super) fn load(
        store: &Store,
        policy: &Policy,
        grant_id: &str,
        scan: Scan,
    ) -> Result<Self, &'static str> {
        let counts = scan.counts(store).map_err(|_| READ_FAILED)?;
        Ok(Self {
            store: store.clone(),
            policy: policy.clone(),
            grant_id: grant_id.into(),
            scan,
            has_provisional: counts.has_provisional,
            progress: counts.into(),
            decisions: BTreeMap::new(),
            last_report: None,
            reported_complete: false,
        })
    }

    pub(super) fn matches(&self, policy: &Policy) -> bool {
        self.policy.account_id == policy.account_id
            && self.policy.destination_id == policy.destination_id
            && self.policy.resource_origin == policy.resource_origin
            && self.policy.issuer_origin == policy.issuer_origin
            && self.policy.revision == policy.revision
            && self.policy.membership_generation == policy.membership_generation
    }

    pub(super) fn matches_grant(&self, grant_id: &str) -> bool {
        self.grant_id == grant_id
    }

    pub(super) fn matches_job(&self, job: &Job) -> bool {
        job.matches_membership(&self.policy)
    }

    pub(super) fn observe_page(
        &mut self,
        candidates: &[Selection],
        refresh_only: bool,
    ) -> Result<(), &'static str> {
        self.scan
            .observe(
                &self.store,
                &self.policy,
                candidates.iter().map(|seen| Observation {
                    source_id: seen.candidate.source_id(),
                    version: &seen.observation,
                    folder_id: seen.folder_group_id.as_deref(),
                }),
                refresh_only,
            )
            .map_err(|_| WRITE_FAILED)
    }

    /// Only current receipts on allowed captures count. The acceptance
    /// transaction already saved each terminal transfer before spool removal.
    pub(super) fn observe_transfers(
        &mut self,
        plans: &[CaptureTransfer<'_>],
    ) -> Result<(), &'static str> {
        if !self.scan.settled || self.has_provisional {
            self.scan
                .replace_transfers(&self.store, plans)
                .map_err(|_| WRITE_FAILED)?;
            self.refresh_counts()?;
        }
        Ok(())
    }

    pub(super) fn record_decision(&mut self, reason: &'static str) {
        *self.decisions.entry(reason).or_default() += 1;
    }

    pub(super) fn refresh_changed_source(&mut self, source_id: &str) -> Result<bool, &'static str> {
        let needs_refresh = self
            .scan
            .refresh(&self.store, source_id)
            .map_err(|_| WRITE_FAILED)?;
        if needs_refresh {
            self.record_decision("file_changed_before_reservation");
        }
        Ok(needs_refresh)
    }

    /// Deferred sources do not keep verification active.
    pub(super) fn needs_refresh(&self) -> Result<bool, &'static str> {
        self.scan
            .has_active_refresh(&self.store)
            .map_err(|_| READ_FAILED)
    }

    pub(super) fn begin_refresh(&self) -> Result<(), &'static str> {
        self.scan
            .begin_refresh(&self.store)
            .map_err(|_| WRITE_FAILED)
    }

    /// Update status after a complete pass marks unchecked sources missing.
    pub(super) fn finish_refresh(&mut self) -> Result<(), &'static str> {
        self.scan
            .finish_refresh(&self.store)
            .map_err(|_| WRITE_FAILED)?;
        self.refresh_counts()
    }

    /// End verification after a pass with gaps. Keep observations checked on
    /// earlier pages and leave unchecked sources for a later pass.
    pub(super) fn defer_refresh(&mut self) -> Result<(), &'static str> {
        self.scan
            .defer_refresh(&self.store)
            .map_err(|_| WRITE_FAILED)?;
        self.refresh_counts()
    }

    pub(super) fn observe_problem(
        &mut self,
        source_id: &str,
        problem: Option<SourceProblem>,
    ) -> Result<(), &'static str> {
        let reason = problem.map(|problem| match problem {
            SourceProblem::Blocked => "blocked",
            SourceProblem::Unsupported => "unsupported",
        });
        self.scan
            .problem(&self.store, source_id, reason)
            .map_err(|_| WRITE_FAILED)
    }

    pub(super) fn observe_exclusion(&mut self, source_id: &str) -> Result<(), &'static str> {
        self.scan
            .exclude(&self.store, source_id)
            .map_err(|_| WRITE_FAILED)?;
        self.refresh_counts()
    }

    pub(super) fn mark_incomplete(&mut self) -> Result<(), &'static str> {
        self.scan.incomplete(&self.store).map_err(|_| WRITE_FAILED)
    }

    pub(super) fn finish(&mut self) -> Result<(), &'static str> {
        self.scan.finish(&self.store).map_err(|_| WRITE_FAILED)?;
        self.refresh_counts()?;
        self.log_scan_outcome("finished");
        Ok(())
    }

    pub(super) fn abort(&mut self, reason: &'static str) -> Result<(), &'static str> {
        if self.scan.finished && !self.needs_refresh()? {
            return Ok(());
        }
        self.mark_incomplete()?;
        self.scan.finish(&self.store).map_err(|_| WRITE_FAILED)?;
        self.defer_refresh()?;
        self.log_scan_outcome(reason);
        Ok(())
    }

    pub(super) fn settled(&self) -> bool {
        self.scan.settled
    }

    pub(super) fn finished(&self) -> bool {
        self.scan.finished
    }

    pub(super) fn settle(&mut self) -> Result<(), &'static str> {
        if !self.scan.settled && self.scan.finished {
            self.scan.settle(&self.store).map_err(|_| WRITE_FAILED)?;
        }
        Ok(())
    }

    fn refresh_counts(&mut self) -> Result<(), &'static str> {
        let counts = self.scan.counts(&self.store).map_err(|_| READ_FAILED)?;
        self.has_provisional = counts.has_provisional;
        self.progress = counts.into();
        Ok(())
    }

    pub(super) fn log_progress(&mut self) {
        let uploaded = self.progress.uploaded;
        if uploaded > 0 && self.progress.total == Some(uploaded) {
            if !self.reported_complete {
                self.reported_complete = true;
                self.log_scan_outcome("all_accepted");
            }
        } else if !self.scan.settled
            && self
                .last_report
                .is_none_or(|last| last.elapsed() >= Duration::from_secs(60))
        {
            self.last_report = Some(Instant::now());
            self.log_scan_outcome("in_progress");
        }
    }

    fn log_scan_outcome(&self, outcome: &'static str) {
        tracing::info!(
            event = "cloud_backfill_scan_summary",
            background = self.scan.background,
            outcome,
            discovered = self.progress.total.or(self.progress.found).unwrap_or(0),
            uploaded = self.progress.uploaded,
            blocked = self.progress.blocked,
            unsupported = self.progress.unsupported,
            incomplete = self.progress.scan_incomplete,
            decisions = ?self.decisions,
        );
    }

    pub(super) fn status(&self, status: &Status) -> Option<UploadProgress> {
        (status.storage_known
            && !status.paused
            && !matches!(status.status, State::ReauthRequired | State::Offline)
            && status.account_id.as_ref() == Some(&self.policy.account_id)
            && status.destination_id.as_ref() == Some(&self.policy.destination_id)
            && status.policy_revision.as_ref() == Some(&self.policy.revision))
        .then(|| self.progress.clone())
    }
}
