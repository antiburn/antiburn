//! Session reader registry for native source dispatch.
//!
//! [`reader_for`] maps a vendor label to its [`SessionReader`]. Every label,
//! known or not, resolves to *some* reader (generic JSONL by default), so no
//! vendor is ever silently dropped from analysis.

mod amp;
mod antigravity;
pub mod claude;
mod cline;
pub(crate) mod codex;
mod copilot;
mod cursor;
mod devin;
mod generic_jsonl;
mod kiro;
pub(crate) mod omp;
pub(crate) mod opencode;
pub(crate) mod opencode_v2_reader;
pub(crate) use opencode_v2_reader::opencode_v2_tool_category;
pub mod opencode_v2_snapshot;
mod passive;
pub(crate) mod pi;

use crate::analysis::interface::{RawSource, SessionReader};

static CLAUDE: claude::ClaudeSessionReader = claude::ClaudeSessionReader;
static GENERIC: generic_jsonl::GenericJsonlSessionReader = generic_jsonl::GenericJsonlSessionReader;
static CODEX: codex::CodexSessionReader = codex::CodexSessionReader;
static CURSOR: cursor::CursorSessionReader = cursor::CursorSessionReader;
static OPENCODE: opencode::OpenCodeSessionReader = opencode::OpenCodeSessionReader;
static OPENCODE_V2: opencode_v2_reader::OpenCodeV2SessionReader =
    opencode_v2_reader::OpenCodeV2SessionReader;
static PI: pi::PiSessionReader = pi::PiSessionReader;
static OMP: omp::OmpSessionReader = omp::OmpSessionReader;
static ANTIGRAVITY: antigravity::AntigravitySessionReader = antigravity::AntigravitySessionReader;
static COPILOT: copilot::CopilotSessionReader = copilot::CopilotSessionReader;
static CLINE: cline::ClineSessionReader = cline::ClineSessionReader;
static KIRO: kiro::KiroSessionReader = kiro::KiroSessionReader;
static AMP: amp::AmpSessionReader = amp::AmpSessionReader;
static WINDSURF: passive::PassiveSessionReader = passive::PassiveSessionReader {
    agent: "windsurf",
    format: crate::analysis::SourceFormat::WindsurfWorkspaceJson,
};
static DEVIN: devin::DevinLocalSessionReader = devin::DevinLocalSessionReader;

/// Resolve the reader for the indexed agent label and source format.
pub fn reader_for_input(input: &crate::analysis::SessionInput) -> &'static dyn SessionReader {
    match (
        input.agent.to_ascii_lowercase().as_str(),
        input.source_format,
    ) {
        (
            "opencode",
            crate::analysis::SourceFormat::OpenCodeSqliteV2
            | crate::analysis::SourceFormat::OpenCodeV2SessionExport,
        ) => &OPENCODE_V2,
        ("claude-code", crate::analysis::SourceFormat::ClaudeJsonl) => &CLAUDE,
        (_, crate::analysis::SourceFormat::DevinLocalSqlite) => &DEVIN,
        _ => reader_for(&input.agent),
    }
}

/// Resolve the reader for an agent label, without case sensitivity.
pub fn reader_for(agent: &str) -> &'static dyn SessionReader {
    match agent.to_ascii_lowercase().as_str() {
        "claude" => &CLAUDE,
        "codex" => &CODEX,
        "cursor" => &CURSOR,
        "copilot" => &COPILOT,
        "cline" => &CLINE,
        "opencode" => &OPENCODE,
        "kiro" => &KIRO,
        "amp-code" => &AMP,
        "omp" => &OMP,
        "pi" => &PI,
        "antigravity" => &ANTIGRAVITY,
        "windsurf" => &WINDSURF,
        _ => &GENERIC,
    }
}

/// Whether an agent label has a dedicated session parser for analysis.
///
/// Passive readers register source formats but do not provide usable session analysis.
pub fn has_dedicated_reader(agent: &str) -> bool {
    matches!(
        reader_for(agent).agent(),
        "claude"
            | "codex"
            | "cursor"
            | "opencode"
            | "omp"
            | "pi"
            | "antigravity"
            | "copilot"
            | "cline"
            | "amp-code"
            | "kiro"
    )
}

/// Read a non-SQLite source into a string. SQLite sources are handled directly
/// by the SQLite reader and must not be routed here.
pub(crate) fn read_source(source: &RawSource) -> anyhow::Result<std::borrow::Cow<'_, str>> {
    match source {
        RawSource::Jsonl(content) => Ok(std::borrow::Cow::Borrowed(content)),
        RawSource::File(path) => Ok(std::borrow::Cow::Owned(std::fs::read_to_string(path)?)),
        RawSource::Sqlite(path) => {
            anyhow::bail!(
                "sqlite source must be handled by the sqlite adapter: {}",
                path.display()
            )
        }
        RawSource::ClineBundle { .. } => {
            anyhow::bail!("Cline bundle must be handled by the Cline adapter")
        }
        RawSource::KiroCliV2Bundle { .. } => {
            anyhow::bail!("Kiro CLI V2 bundle must be handled by the Kiro adapter")
        }
        RawSource::KiroCliV3Bundle { .. } => {
            anyhow::bail!("Kiro CLI V3 bundle must be handled by the Kiro adapter")
        }
        RawSource::CopilotCliBundle { .. } => {
            anyhow::bail!("Copilot bundle must be handled by the Copilot adapter")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn in_memory_source_is_borrowed_without_copying() {
        let source = RawSource::Jsonl("large session body".to_string());
        assert!(matches!(
            read_source(&source).unwrap(),
            std::borrow::Cow::Borrowed("large session body")
        ));
    }

    #[test]
    fn dedicated_session_parsers_are_recognized_case_insensitively() {
        for agent in [
            "claude",
            "codex",
            "cursor",
            "opencode",
            "omp",
            "pi",
            "antigravity",
            "copilot",
            "cline",
            "kiro",
            "amp-code",
        ] {
            assert!(has_dedicated_reader(agent));
            assert!(has_dedicated_reader(&agent.to_uppercase()));
        }
    }

    #[test]
    fn unknown_agents_have_no_dedicated_reader() {
        for agent in ["", "totally-unknown"] {
            assert!(!has_dedicated_reader(agent));
        }
    }

    #[test]
    fn claude_code_uses_the_claude_reader_for_claude_jsonl() {
        use crate::analysis::{SourceCapabilities, model::Role};

        let mut input = crate::analysis::SessionInput {
            agent: "claude-code".to_owned(),
            session_id: "test".to_owned(),
            source: RawSource::Jsonl(
                r#"{"type":"assistant","uuid":"synthetic-record","timestamp":"2026-01-01T00:00:00Z","message":{"id":"synthetic-message","role":"assistant","model":"claude-sonnet-4-6","usage":{"input_tokens":10,"output_tokens":5},"content":[{"type":"text","text":"Synthetic reply"}]}}"#
                    .to_owned(),
            ),
            source_format: crate::analysis::SourceFormat::ClaudeJsonl,
            fork_parent_session_id: None,
        };
        let reader = reader_for_input(&input);
        assert_eq!(reader.agent(), "claude");
        assert_eq!(reader.capabilities(&input), SourceCapabilities::claude());
        let session = reader.normalize(&input).unwrap();
        assert_eq!(session.events.len(), 1);
        assert_eq!(session.events[0].role, Role::Assistant);
        assert_eq!(session.events[0].usage.output_tokens, 5);

        input.source_format = crate::analysis::SourceFormat::PiV3Jsonl;
        assert_eq!(reader_for_input(&input).agent(), GENERIC.agent());
    }

    #[test]
    fn passive_readers_keep_agent_specific_source_formats() {
        let cases = [(
            "windsurf",
            crate::analysis::SourceFormat::WindsurfWorkspaceJson,
        )];
        for (agent, expected) in cases {
            assert_eq!(reader_for(agent).agent(), agent);
            assert_eq!(reader_for(&agent.to_uppercase()).agent(), agent);
            assert!(!has_dedicated_reader(agent));
            assert!(!has_dedicated_reader(&agent.to_uppercase()));
            let input = crate::analysis::SessionInput {
                agent: agent.to_owned(),
                session_id: "test".to_owned(),
                source: RawSource::Jsonl(String::new()),
                source_format: expected,
                fork_parent_session_id: None,
            };
            let capabilities = reader_for(agent).capabilities(&input);
            assert_eq!(capabilities.source_format, expected, "{agent}");
            assert_eq!(
                capabilities,
                crate::analysis::SourceCapabilities::uncharacterized(expected),
                "{agent} must fail closed"
            );
        }
    }

    #[test]
    fn devin_sqlite_uses_the_dedicated_reader() {
        let input = crate::analysis::SessionInput {
            agent: "windsurf".to_owned(),
            session_id: "test".to_owned(),
            source: RawSource::Sqlite(std::path::PathBuf::from("/tmp/sessions.db")),
            source_format: crate::analysis::SourceFormat::DevinLocalSqlite,
            fork_parent_session_id: None,
        };
        assert!(
            reader_for_input(&input)
                .capabilities(&input)
                .tool_invocations
        );
    }
}
