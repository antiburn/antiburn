//! Routing evidence read from one authorized provider source.
//!
//! These values describe tool activity recorded by the provider. They grant no
//! access and do not change [`crate::ProjectSelection`] or capture admission.

#[cfg(any(unix, windows))]
mod git;
#[cfg(any(unix, windows))]
mod pi;

use crate::{Candidate, Limits, Result};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// The exact native entries that bind a completed call to its result.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct ToolRecordBinding {
    /// Native ID of the entry containing the call.
    pub call_entry_id: String,
    /// Native tool call ID named by both entries.
    pub call_id: String,
    /// Native ID of the result entry.
    pub result_entry_id: String,
}

/// One fetch URL printed for `origin` by a successful `git remote -v`.
///
/// This is the endpoint Git reported at that time. Git can apply URL rewrites.
/// It does not prove the current checkout configuration or remote ownership.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct RecordedGitOrigin {
    /// Exact credential-free fetch URL reported by Git.
    pub fetch_url: String,
    /// Call and result in the source whose recorded CWD was used.
    pub tool: ToolRecordBinding,
    /// CWD recorded with the call. Older bindings without it cannot prove origin.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_cwd: Option<PathBuf>,
}

/// One file target of a successful built-in write.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub struct SuccessfulWrite {
    /// Absolute lexical path using the call batch's CWD for relative paths.
    /// This does not resolve symlinks, prove a live file, or grant folder access.
    pub path: PathBuf,
    /// Call and result that name the write.
    pub tool: ToolRecordBinding,
    /// Exact tool argument. Older bindings without it cannot prove how the
    /// reader resolved the path.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recorded_target: Option<String>,
}

/// An explicit repository target named in a successful tool invocation.
#[derive(Clone, Debug, Deserialize, PartialEq, Eq, Serialize)]
pub enum RepositoryActionTarget {
    /// A direct `git fetch` with an explicit URL. The URL is the requested
    /// target. Git can apply rewrites. This is never proof of checkout origin.
    GitFetch {
        /// Exact credential-free URL supplied to Git.
        url: String,
        /// Call and result that prove the recorded invocation.
        tool: ToolRecordBinding,
    },
    /// A `gh pr view` call whose result confirms the requested GitHub PR URL.
    PullRequest {
        /// Exact PR URL from both the call and its result.
        url: String,
        /// Call and result that prove the recorded lookup.
        tool: ToolRecordBinding,
    },
}

impl RepositoryActionTarget {
    /// Return the repository endpoint or an HTTPS endpoint derived from the PR URL.
    /// This endpoint is a routing target, not proof of the checkout's origin.
    pub fn repository_url(&self) -> &str {
        match self {
            Self::GitFetch { url, .. } => url,
            Self::PullRequest { url, .. } => {
                url.rsplit_once("/pull/").map_or(url, |(repo, _)| repo)
            }
        }
    }
}

/// Routing observations for one session and file generation.
///
/// The host must keep these values local and bind them to the candidate's
/// source scope. Compare the file generation again before using saved proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RoutingEvidence {
    /// Exact directory in the owned session header. It can be deleted now.
    pub recorded_cwd: PathBuf,
    /// File generation checked by the bounded scan.
    pub file_generation: String,
    /// One proved fetch origin, if the complete observed results agree.
    pub git_origin: Option<RecordedGitOrigin>,
    /// Proved writes in result order. Repeated writes are kept as separate calls.
    pub successful_writes: Vec<SuccessfulWrite>,
    /// Proved repository actions in result order.
    pub repository_actions: Vec<RepositoryActionTarget>,
}

impl Candidate {
    /// Read routing evidence from one supported, unchanged session file.
    ///
    /// The caller must authorize local source access and run this on a bounded
    /// blocking worker. This reads bounded session content. It opens no working
    /// directory, executes no tool and makes no network request. `Ok(None)`
    /// means the provider or session shape cannot prove routing. A supported
    /// scan can return empty observations. Read failures and limits are errors.
    ///
    /// Supports Pi's linear V3 journal and the recorded shapes of its built-in
    /// `bash`, `write` and `edit` tools. The journal cannot authenticate an extension or
    /// shell implementation. Hosts must keep routing and consent checks separate.
    pub fn routing_evidence(&self, limits: &Limits) -> Result<Option<RoutingEvidence>> {
        limits.validate()?;
        #[cfg(any(unix, windows))]
        if let crate::discovery::CandidateSource::Pi(source) = &self.source {
            return pi::read(source, limits);
        }
        Ok(None)
    }
}
