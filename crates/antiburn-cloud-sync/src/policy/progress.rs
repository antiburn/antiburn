//! The status counters shared by the worker and the folder editor.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// A reason discovery or routing cannot establish a complete status.
#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
pub enum CoverageGap {
    SourceAccess,
    WorkspaceAccess,
    UnknownActivity,
    IncompleteEvidence,
    UnsupportedSource,
    StorageUnavailable,
}

/// Discovery and route coverage for current approvals, from durable state.
#[derive(Clone, Debug, Deserialize, Eq, PartialEq, Serialize)]
pub struct Coverage {
    /// True when at least one current root or approval still needs evaluation.
    pub discovering: bool,
    pub gaps: BTreeSet<CoverageGap>,
}

impl Coverage {
    /// True only when enumeration and routing decisions are current.
    pub fn is_complete(&self) -> bool {
        !self.discovering && self.gaps.is_empty()
    }
}

impl Default for Coverage {
    fn default() -> Self {
        Self {
            discovering: true,
            gaps: BTreeSet::new(),
        }
    }
}

/// Required compressed bytes and current confirmed parts of the same plan.
///
/// The queue supplies counts after validating the manifest, plan, status, and
/// upload attempt. Do not count reused chunks, HTTP PUT success, or expired
/// acknowledgments. On expiry, report zero confirmed bytes for the same plan.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct TransferBytes {
    remaining: u64,
}

impl TransferBytes {
    /// Return no measurement if the service-confirmed count exceeds the plan.
    pub fn new(required: u64, confirmed: u64) -> Option<Self> {
        required
            .checked_sub(confirmed)
            .map(|remaining| Self { remaining })
    }
}

/// One still-owed delivery. Exclude verified receipts, cancellations, exclusions,
/// revoked jobs, and any pending requests kept only to reconcile their old ID.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DeliveryProgress<'a> {
    /// Exact session key including environment, provider, store, and child identity.
    pub session_key: &'a str,
    /// None until a current plan establishes the compressed transfer size.
    pub transfer: Option<TransferBytes>,
}

/// Remaining compressed bytes for all outstanding deliveries or a measured subset.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BytesLeft {
    Exact(u64),
    Measured(u64),
    Unknown,
}

/// Current counts for a status line. The counts are lower bounds until coverage
/// is complete. A zero-byte delivery can still await integrity acceptance.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct SyncProgress {
    pub coverage: Coverage,
    /// Saved source pages or policy changes still need routing decisions.
    pub routing_pending: bool,
    pub sessions_left: usize,
    pub uploads_left: usize,
    pub bytes_left: BytesLeft,
}

impl SyncProgress {
    /// Count one row per owed version and destination, including frozen jobs.
    /// Read coverage and deliveries in one SQLite snapshot and return the
    /// rows in session-key order. Retries must not produce new rows; the queue
    /// keeps older frozen versions separate.
    pub fn from_outstanding<'a>(
        coverage: Coverage,
        deliveries: impl IntoIterator<Item = DeliveryProgress<'a>>,
    ) -> Self {
        let mut previous_session = None;
        let mut sessions_left = 0;
        let mut uploads_left = 0;
        let mut measured = 0;
        let mut bytes = Some(0_u64);
        for delivery in deliveries {
            if previous_session != Some(delivery.session_key) {
                previous_session = Some(delivery.session_key);
                sessions_left += 1;
            }
            uploads_left += 1;
            if let Some(transfer) = delivery.transfer {
                measured += 1;
                bytes = bytes.and_then(|bytes| bytes.checked_add(transfer.remaining));
            }
        }
        let bytes_left = match bytes {
            Some(bytes) if coverage.is_complete() && measured == uploads_left => {
                BytesLeft::Exact(bytes)
            }
            Some(bytes) if measured > 0 => BytesLeft::Measured(bytes),
            _ => BytesLeft::Unknown,
        };
        Self {
            coverage,
            routing_pending: false,
            sessions_left,
            uploads_left,
            bytes_left,
        }
    }

    /// `Up to date` requires complete coverage and no owed deliveries.
    pub fn is_up_to_date(&self) -> bool {
        self.coverage.is_complete() && self.uploads_left == 0
    }
}

#[cfg(test)]
#[path = "tests/progress_tests.rs"]
mod tests;
