//! Durable Burn Check runtime state.

mod assessments;
mod candidates;
mod connection_changes;
mod observations;
mod records;
mod retention;
mod runtime;
#[cfg(test)]
pub(crate) mod test_hooks;
#[cfg(test)]
pub(crate) use crate::trace_capture;
pub(crate) mod trace_failure;
pub(crate) mod trace_refs;
mod usage;
pub use runtime::StoreCheckStore;

use sha2::{Digest, Sha256};

// A candidate can survive reconciliation. Keep its history but exclude it from live work.
pub(super) const VISIBLE_CANDIDATE_SQL: &str = "NOT EXISTS (
    SELECT 1 FROM opencode_database_alias hidden
     WHERE json_extract(c.session_key_json, '$[0]') = 'native'
       AND json_extract(c.session_key_json, '$[1]') = 'opencode'
       AND hidden.session_id = json_extract(c.session_key_json, '$[2]')
       AND hidden.session_id <> hidden.canonical_id)";

pub(super) fn payload_sha256(payload_json: &str) -> String {
    let digest = Sha256::digest(payload_json.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

pub use records::{BurnCheckCandidateClaim, BurnCheckCandidateRecord, BurnCheckObservationRecord};
