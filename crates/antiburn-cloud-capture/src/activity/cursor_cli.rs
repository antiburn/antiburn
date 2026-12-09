//! Activity from a CLI transcript and its exact same-session chat record.

use super::CliSource;
use crate::activity::{ActivityEvidence, ActivityScan, inspect_cursor_cli, scan_file};
use crate::{Error, Limits, Result};
use std::time::Instant;

impl CliSource {
    /// The observed CLI messages have no time. Use the update time only from the
    /// exact chat metadata that also proves ownership of this transcript.
    pub(in crate::cursor) fn activity_evidence(
        &self,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<ActivityEvidence> {
        let proof = self.chat_proof(limits, deadline)?;
        let mut scan = ActivityScan::new("cursor-cli");
        scan_file(
            || self.pin(limits).map(|pin| pin.file),
            limits,
            deadline,
            |first, raw| inspect_cursor_cli(&mut scan, first, raw),
        )?;
        if self.chat_proof(limits, deadline)? != proof {
            return Err(Error::SourceChanged);
        }
        Ok(scan.finish(proof.updated_at))
    }
}
