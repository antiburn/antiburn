//! Release empty preparations after an expanded size failure.

use super::{Job, JobState, Runner, Store};
use antiburn_cloud_capture::{CaptureState, Spool};
use std::time::{Duration, Instant};

/// Delay the measured version only. A new version or a new cap can be checked
/// immediately. This hint does not authorize releasing any saved data.
pub(super) struct SizeRejection {
    observation: String,
    pub(super) capture_bytes: u64,
    pub(super) retry_at: Instant,
}

impl Runner {
    /// An expired hint must not stop a scan or affect another source version.
    pub(super) fn size_rejection(
        &self,
        source_id: &str,
        observation: &str,
    ) -> Option<&SizeRejection> {
        self.size_rejections.get(source_id).filter(|rejection| {
            rejection.observation == observation && rejection.retry_at > Instant::now()
        })
    }

    /// Save local cancellation intent after a size failure. The caller can
    /// save this proof after a pause. Sending the cancellation still requires
    /// current upload consent and confirmation before the spool releases a slot.
    pub(super) fn schedule_size_recovery(
        &mut self,
        store: &Store,
        spool: &Spool,
        job: &Job,
        capture_bytes: u64,
    ) -> Result<bool, String> {
        let entries = spool
            .entries()
            .map_err(|_| "Could not read interrupted capture state.")?;
        let Some(entry) = entries.iter().find(|entry| entry.identity == job.identity) else {
            return Ok(false);
        };
        if entry.state != CaptureState::Preparing
            || entry.reservation_id.is_none()
            || !spool.is_empty_preparation(entry).unwrap_or(false)
        {
            return Ok(false);
        }
        store
            .set_cloud_sync_job_state(job, JobState::CancellingPreparation)
            .map_err(|_| "Could not save capture cancellation intent.")?;
        self.size_rejections.insert(
            job.identity.source_id.clone(),
            SizeRejection {
                observation: job.observation_key.clone(),
                capture_bytes,
                retry_at: Instant::now() + Duration::from_secs(60),
            },
        );
        Ok(true)
    }
}
