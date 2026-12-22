//! Local activity evidence from one authorized capture source.
//!
//! Claude uses exact root or child conversation records. Codex uses selected
//! rollout responses, and Pi uses branch messages. Codex and Pi forks with
//! unscoped replay records have no activity proof. OpenCode uses user and
//! assistant messages and their owned split parts. Cursor uses inline or v18
//! composer bubbles and the exact composer's update time. Cursor CLI dates
//! conversation records with their bound chat metadata. Its sidecar and
//! transcript do not share an atomic snapshot.

#[cfg(any(unix, windows))]
pub(crate) mod files;
#[cfg(any(unix, windows))]
mod timestamp;

#[cfg(any(unix, windows))]
use crate::discovery::CandidateSource;
use crate::{Candidate, Limits, Result};
#[cfg(any(unix, windows))]
use sha2::{Digest, Sha256};

/// Whether the inspected source proves a time for its recorded activity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivityEvidence {
    /// The source has no supported, unambiguous activity time.
    Unknown,
    /// The inspected source contains session-owned activity evidence.
    /// This verifies provenance. The host must check the time against its clock
    /// and consent, including when it first saw future-dated evidence.
    Verified {
        /// Latest supported activity time, in Unix milliseconds.
        latest_unix_millis: i64,
        /// Versioned fingerprint of the supported logical events in source order.
        ///
        /// Compare only within the same scoped source. Keep this value local.
        /// It does not replace the capture source fingerprint.
        fingerprint: String,
    },
}

impl Candidate {
    /// Inspect the exact bound session for recorded activity.
    ///
    /// The caller must authorize local access and run this on a bounded blocking
    /// worker. This read can inspect session content. It grants no project or
    /// upload permission and creates no capture. File scans check one pinned
    /// generation. SQLite reads use the selected session's committed snapshot.
    /// A failed or limited read returns an error instead of partial evidence.
    pub fn activity_evidence(&self, limits: &Limits) -> Result<ActivityEvidence> {
        #[cfg(any(unix, windows))]
        {
            limits.validate()?;
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(30);
            match &self.source {
                CandidateSource::Claude(source) => files::claude(source, limits, deadline, None),
                CandidateSource::Codex(source, policy) => {
                    files::codex(source, *policy, limits, deadline, |_| {})
                }
                CandidateSource::Pi(source) => files::pi(source, limits, deadline),
                CandidateSource::OpenCode(source) => source.activity_evidence(limits, deadline),
                CandidateSource::Cursor(source) => source.activity_evidence(limits, deadline),
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = limits;
            Err(crate::Error::UnsupportedPlatform)
        }
    }
}

#[cfg(any(unix, windows))]
pub(crate) use files::{inspect_cursor_cli, scan_file};
#[cfg(any(unix, windows))]
pub(crate) use timestamp::{parse_timestamp, unix_millis};

/// Hash length-delimited logical events without retaining the source.
#[cfg(any(unix, windows))]
pub(crate) struct ActivityScan {
    latest: Option<i64>,
    has_events: bool,
    missing_time: bool,
    fingerprint: Sha256,
}

#[cfg(any(unix, windows))]
impl ActivityScan {
    /// Keep event fingerprints for different provider contracts distinct.
    pub(crate) fn new(format: &str) -> Self {
        let mut scan = Self {
            latest: None,
            has_events: false,
            missing_time: false,
            fingerprint: Sha256::new(),
        };
        scan.field(format.as_bytes());
        scan
    }

    /// Hash one event and track its time separately. A timestamp correction
    /// changes the date evidence without creating a new event fingerprint.
    pub(crate) fn event(&mut self, timestamp: Option<i64>, fields: &[&[u8]]) {
        self.start_event(timestamp, fields.len());
        for field in fields {
            self.field(field);
        }
    }

    /// Hash the same logical JSON fields as `event_fields`, without allocating
    /// a serialized payload. Count its bytes first for the existing hash format.
    pub(crate) fn event_with_json_fields(
        &mut self,
        timestamp: Option<i64>,
        fields: &[&[u8]],
        value: &serde_json::Value,
        names: &[&str],
    ) -> Result<()> {
        let values = selected_fields(value, names)?;
        let mut length = 0_u64;
        serde_json::to_writer(
            PayloadWriter(|bytes: &[u8]| length += bytes.len() as u64),
            &values,
        )
        .map_err(|_| crate::Error::InvalidSource)?;
        self.start_event(timestamp, fields.len() + 1);
        for field in fields {
            self.field(field);
        }
        self.fingerprint.update(length.to_le_bytes());
        serde_json::to_writer(
            PayloadWriter(|bytes: &[u8]| self.fingerprint.update(bytes)),
            &values,
        )
        .map_err(|_| crate::Error::InvalidSource)
    }

    fn start_event(&mut self, timestamp: Option<i64>, field_count: usize) {
        self.has_events = true;
        self.missing_time |= timestamp.is_none();
        self.latest = self.latest.max(timestamp);
        self.field(&(field_count as u64).to_le_bytes());
    }

    fn field(&mut self, value: &[u8]) {
        self.fingerprint.update((value.len() as u64).to_le_bytes());
        self.fingerprint.update(value);
    }

    /// Use an exact session-level activity time to cover untimed events when the
    /// provider's source contract supports it. An empty session has no activity.
    pub(crate) fn finish(self, session_time: Option<i64>) -> ActivityEvidence {
        if self.missing_time && session_time.is_none() {
            return ActivityEvidence::Unknown;
        }
        let latest = self.latest.max(session_time);
        match (self.has_events, latest) {
            (true, Some(latest_unix_millis)) => ActivityEvidence::Verified {
                latest_unix_millis,
                fingerprint: format!(
                    "activity-v1:{}",
                    crate::contract::hex(&self.fingerprint.finalize())
                ),
            },
            _ => ActivityEvidence::Unknown,
        }
    }
}

/// Encode the selected JSON fields in a fixed order. Fields outside the
/// provider's event contract do not contribute to the fingerprint.
#[cfg(any(unix, windows))]
pub(crate) fn event_fields(value: &serde_json::Value, fields: &[&str]) -> Result<Vec<u8>> {
    serde_json::to_vec(&selected_fields(value, fields)?).map_err(|_| crate::Error::InvalidSource)
}

#[cfg(any(unix, windows))]
fn selected_fields<'a>(
    value: &'a serde_json::Value,
    fields: &[&str],
) -> Result<Vec<Option<&'a serde_json::Value>>> {
    let value = value.as_object().ok_or(crate::Error::InvalidSource)?;
    Ok(fields.iter().map(|field| value.get(*field)).collect())
}

#[cfg(any(unix, windows))]
struct PayloadWriter<F>(F);

#[cfg(any(unix, windows))]
impl<F: FnMut(&[u8])> std::io::Write for PayloadWriter<F> {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        (self.0)(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
