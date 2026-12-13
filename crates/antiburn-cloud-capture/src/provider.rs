//! Reopen a saved source without a store walk or a network request.

use crate::{Candidate, CaptureSourceKind, CodexHeaderPolicy, Error, Limits, Result, SpoolClaim};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

/// Provider locator and stable source scope. Store it only in local queue state.
/// The location is the project store for Claude, a file for Codex or Pi, a
/// database for OpenCode, the workspace directory for Cursor IDE, or the
/// provider root for Cursor CLI.
#[derive(Clone, Deserialize, Serialize)]
pub struct SourceLocator {
    pub format: CaptureSourceKind,
    pub location: PathBuf,
    pub native_session_id: String,
    pub native_agent_id: Option<String>,
    pub source_scope_id: String,
}

/// Connect a source format to its existing capture reader. The sync worker
/// calls this on its export worker after the host verifies source access.
/// Implementors must prove the exact locator identity, apply the stable source
/// scope, and return a candidate without project or destination authority.
pub trait CaptureProvider: Send + Sync {
    /// Reopen one locator. Do not enumerate other sessions or send network I/O.
    fn reopen(&self, locator: &SourceLocator, limits: &Limits) -> Result<Candidate>;

    /// Recheck source-specific admission before sending saved content. An
    /// origin check must use the frozen bytes. It must not reopen the rollout.
    /// Codex providers must implement this check to admit frozen transfers.
    fn check_frozen(&self, locator: &SourceLocator, _claim: &SpoolClaim) -> Result<()> {
        if locator.format == CaptureSourceKind::CodexJsonl {
            return Err(Error::EligibilityUnverified);
        }
        Ok(())
    }
}

/// Reuse the shipped readers for the registered formats. A Codex registration
/// requires the host's policy for owned headers.
pub struct BuiltinProvider {
    format: CaptureSourceKind,
    codex_header_policy: Option<CodexHeaderPolicy>,
}

impl BuiltinProvider {
    /// Register a reader for one format. Codex requires a header policy.
    pub fn new(format: CaptureSourceKind, codex_header_policy: Option<CodexHeaderPolicy>) -> Self {
        Self {
            format,
            codex_header_policy,
        }
    }
}

impl CaptureProvider for BuiltinProvider {
    fn reopen(&self, locator: &SourceLocator, limits: &Limits) -> Result<Candidate> {
        use CaptureSourceKind::*;
        if locator.format != self.format
            || (locator.native_agent_id.is_some() && locator.format != ClaudeJsonl)
        {
            return Err(Error::IdentityMismatch);
        }
        let id = &locator.native_session_id;
        let path = &locator.location;
        let candidate = match locator.format {
            ClaudeJsonl => {
                crate::reopen_claude(path, id, locator.native_agent_id.as_deref(), limits)
            }
            CodexJsonl => crate::reopen_codex_with_policy(
                path,
                id,
                limits,
                self.codex_header_policy.ok_or(Error::InvalidSource)?,
            ),
            PiJsonl => crate::reopen_pi(path, id, limits),
            OpenCodeSqliteV2 => crate::reopen_opencode(path, id, limits),
            #[cfg(any(unix, windows))]
            CursorIdeComposer => crate::reopen_cursor_ide(path, id, limits),
            #[cfg(any(unix, windows))]
            CursorCliAgentJsonl => crate::reopen_cursor_cli(path, id, limits),
            #[cfg(not(any(unix, windows)))]
            CursorIdeComposer | CursorCliAgentJsonl => Err(Error::UnsupportedPlatform),
        }?;
        candidate.in_source_scope(&locator.source_scope_id)
    }

    fn check_frozen(&self, locator: &SourceLocator, claim: &SpoolClaim) -> Result<()> {
        if self.format == CaptureSourceKind::CodexJsonl {
            claim.check_saved_codex_header(
                locator,
                self.codex_header_policy.ok_or(Error::InvalidSource)?,
            )?;
        }
        Ok(())
    }
}
