//! Source types shared by Desktop folder discovery and ongoing capture.

use antiburn_cloud_capture::CaptureSourceKind;
use serde::{Deserialize, Serialize};
use std::path::Path;

#[path = "cloud_projects.rs"]
pub(crate) mod projects;

/// Original provider source format. It does not grant source access.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum SourceKind {
    ClaudeJsonl,
    #[serde(rename = "opencode_sqlite_v2")]
    OpenCodeSqliteV2,
    CodexJsonl,
    PiJsonl,
    CursorIdeComposer,
    #[serde(rename = "cursor_cli_agent_jsonl")]
    CursorCliAgentJsonl,
}

impl SourceKind {
    /// Public API agent and format strings for this source.
    pub(crate) fn upload_names(self) -> (&'static str, &'static str) {
        match self {
            Self::ClaudeJsonl => ("claude-code", "ClaudeJsonl"),
            Self::OpenCodeSqliteV2 => ("opencode", "OpenCodeSqliteV2"),
            Self::CodexJsonl => ("codex", "CodexJsonl"),
            Self::PiJsonl => ("pi", "PiJsonl"),
            Self::CursorIdeComposer => ("cursor", "CursorIdeComposer"),
            Self::CursorCliAgentJsonl => ("cursor", "CursorCliAgentJsonl"),
        }
    }

    /// These providers use bounded transcript tree scans.
    pub(crate) fn is_codex_or_pi(self) -> bool {
        matches!(self, Self::CodexJsonl | Self::PiJsonl)
    }
}

impl From<CaptureSourceKind> for SourceKind {
    fn from(value: CaptureSourceKind) -> Self {
        match value {
            CaptureSourceKind::ClaudeJsonl => Self::ClaudeJsonl,
            CaptureSourceKind::OpenCodeSqliteV2 => Self::OpenCodeSqliteV2,
            CaptureSourceKind::CodexJsonl => Self::CodexJsonl,
            CaptureSourceKind::PiJsonl => Self::PiJsonl,
            CaptureSourceKind::CursorIdeComposer => Self::CursorIdeComposer,
            CaptureSourceKind::CursorCliAgentJsonl => Self::CursorCliAgentJsonl,
        }
    }
}

/// Exact provider and local source path. This pair does not grant upload consent.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SourceSelection {
    pub source_kind: SourceKind,
    pub path: String,
}

/// Stable account/local-root identity, separate from replaceable access grants.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct RootScope {
    pub path: String,
    pub source_scope_id: String,
    pub source_kind: SourceKind,
}

/// Validate a provider root or saved folder without opening project files.
pub(crate) fn valid_project_path(value: &str) -> bool {
    if value.len() > 4096 || value.chars().any(char::is_control) {
        return false;
    }
    #[cfg(windows)]
    {
        antiburn_cloud_sync::policy::valid_windows_route_path(Path::new(value))
    }
    #[cfg(not(windows))]
    {
        use std::path::Component;
        Path::new(value).is_absolute()
            && (value == "/" || !value.ends_with('/'))
            && !value.contains("//")
            && !value.split('/').any(|part| part == "." || part == "..")
            && Path::new(value)
                .components()
                .all(|part| matches!(part, Component::RootDir | Component::Normal(_)))
    }
}

#[cfg(test)]
#[test]
fn cloud_provider_wire_values_match_native_candidate_kinds() {
    for (kind, wire) in [
        (CaptureSourceKind::ClaudeJsonl, "\"claude_jsonl\""),
        (
            CaptureSourceKind::OpenCodeSqliteV2,
            "\"opencode_sqlite_v2\"",
        ),
        (CaptureSourceKind::CodexJsonl, "\"codex_jsonl\""),
        (CaptureSourceKind::PiJsonl, "\"pi_jsonl\""),
        (
            CaptureSourceKind::CursorCliAgentJsonl,
            "\"cursor_cli_agent_jsonl\"",
        ),
        (
            CaptureSourceKind::CursorIdeComposer,
            "\"cursor_ide_composer\"",
        ),
    ] {
        let native = SourceKind::from(kind);
        assert_eq!(serde_json::to_string(&native).unwrap(), wire);
        assert_eq!(serde_json::from_str::<SourceKind>(wire).unwrap(), native);
    }
    assert!(serde_json::from_str::<SourceKind>("\"unknown\"").is_err());
}
