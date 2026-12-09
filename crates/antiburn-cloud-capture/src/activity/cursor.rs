//! Separate the Cursor CLI and composer activity contracts.

use super::{CursorProvider, CursorSource};
use crate::activity::ActivityEvidence;
use crate::{Limits, Result};
use std::time::Instant;

impl CursorSource {
    /// Read only the exact transcript or composer bound to this candidate.
    pub(crate) fn activity_evidence(
        &self,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<ActivityEvidence> {
        match &self.0 {
            CursorProvider::Cli(source) => source.activity_evidence(limits, deadline),
            CursorProvider::Ide(source) => source.activity_evidence(limits, deadline),
        }
    }
}
