//! Admission and capture metadata for one Pi JSONL session.

use crate::discovery::CandidateSource;
use crate::filesystem::FileGeneration;
use crate::header_file::{HeaderFileSource, parse_object, read_first_line};
use crate::{
    CAPTURE_VERSION, Candidate, CaptureMetadata, Error, Limits, MetadataSections, ProjectEvidence,
    Relationship, Result,
};
use serde::Deserialize;
use serde_json::value::RawValue;
use std::fs::File;
use std::path::Path;

#[cfg(any(unix, windows))]
mod child;
#[cfg(any(unix, windows))]
pub(crate) use child::ChildProof;

#[cfg(all(test, any(unix, windows)))]
#[path = "pi/tests/child_tests.rs"]
mod tests;

/// Re-admit one authorized Pi session by its exact path and expected session ID.
///
/// The absolute filename must end in `_<id>.jsonl`, with the ID equal to the
/// full part after the last underscore. The first physical line must be a
/// bounded `type: "session"` object with the same `id`. This does not search
/// for sessions, distinguish compatible producers, or grant project permission.
/// Scope and admit the result before capture. Run on a bounded blocking worker.
/// Use `Candidate::reopen_pi_child` for nested files. A file locator alone
/// does not authorize a read of another transcript.
/// Windows requires a fixed local drive.
pub fn reopen_pi(path: &Path, native_session_id: &str, limits: &Limits) -> Result<Candidate> {
    limits.validate()?;
    if path
        .ancestors()
        .nth(2)
        .and_then(Path::file_name)
        .is_some_and(|name| name == "forks")
        && path
            .ancestors()
            .nth(3)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|name| {
                name == "session"
                    || name.rsplit_once('_').is_some_and(|(prefix, id)| {
                        !prefix.is_empty() && crate::contract::safe_id(id)
                    })
            })
    {
        return Err(Error::EligibilityUnverified);
    }
    let source = HeaderFileSource::new(path, native_session_id, |filename| {
        filename
            .strip_suffix(".jsonl")
            .and_then(|stem| stem.rsplit_once('_'))
            .is_some_and(|(prefix, id)| !prefix.is_empty() && id == native_session_id)
    })?;
    source.project_evidence(limits, project_evidence)?;
    Ok(candidate(source))
}

fn candidate(source: HeaderFileSource) -> Candidate {
    Candidate {
        source_id: format!("pi/{}", source.native_session_id),
        source: CandidateSource::Pi(source),
        source_scope: None,
        project_paths: Vec::new(),
        project_selection: None,
        sqlite_export: None,
    }
}

#[derive(Deserialize)]
struct SessionHeader<'a> {
    #[serde(rename = "type")]
    kind: String,
    id: String,
    #[serde(borrow)]
    cwd: Option<&'a RawValue>,
}

/// Prove the ID and read CWD from the same header. Later lines have no authority.
pub(crate) fn project_evidence(file: &mut File, id: &str) -> Result<ProjectEvidence> {
    let line = read_first_line(file)?;
    let header: SessionHeader<'_> = parse_object(&line).ok_or(Error::InvalidSource)?;
    if header.kind != "session" || header.id != id {
        return Err(Error::InvalidSource);
    }
    let cwd = header
        .cwd
        .and_then(|value| serde_json::from_str::<String>(value.get()).ok());
    Ok(match cwd.as_deref() {
        Some(path) => ProjectEvidence::recorded(path),
        None => ProjectEvidence::unknown(),
    })
}

/// Return the unscoped edge. The spool applies the child's source scope.
pub(crate) fn metadata(
    source: &HeaderFileSource,
    pinned: &FileGeneration,
    sections: MetadataSections,
) -> Result<CaptureMetadata> {
    #[cfg(any(unix, windows))]
    let (relationship, sections) = match &source.pi_child {
        Some(proof) => proof.metadata(source, pinned, sections)?,
        None => (Relationship::Unknown, sections),
    };
    #[cfg(not(any(unix, windows)))]
    let relationship = {
        let _ = pinned;
        Relationship::Unknown
    };
    Ok(CaptureMetadata {
        version: CAPTURE_VERSION,
        agent: "pi".into(),
        source_format: "PiJsonl".into(),
        native_session_id: source.native_session_id.clone(),
        native_agent_id: None,
        source_agent_version: None,
        version_observations: Vec::new(),
        version_scan_complete: false,
        owned_version_complete: false,
        relationship,
        history_completeness: "unknown".into(),
        sections,
    })
}
