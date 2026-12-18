use super::{Format, Locator};

fn locator(format: Format, id: &str) -> Locator {
    let root = if cfg!(windows) {
        "C:/synthetic"
    } else {
        "/synthetic"
    };
    Locator {
        format,
        location: format!("{root}/opencode.db"),
        source_scope_id: "store".into(),
        native_session_id: id.into(),
        native_agent_id: None,
    }
}

#[test]
fn matches_the_provider_and_store_for_each_source_key() {
    for (format, agent, source) in [
        (Format::ClaudeJsonl, "claude-code", "store/session"),
        (Format::CodexJsonl, "codex", "store/codex/session"),
        (Format::PiJsonl, "pi", "store/pi/session"),
        (
            Format::CursorIdeComposer,
            "cursor",
            "store/cursor/ide/session",
        ),
        (
            Format::CursorCliAgentJsonl,
            "cursor",
            "store/cursor/cli/session",
        ),
    ] {
        let mut saved = locator(format, "session");
        assert!(saved.matches(agent, source, "session"));
        assert!(!saved.matches("other", source, "session"));
        assert!(!saved.matches(agent, source, "other"));
        saved.source_scope_id = "other".into();
        assert!(!saved.matches(agent, source, "session"));
    }
}

#[test]
fn claude_children_require_the_exact_parent_and_child() {
    let mut saved = locator(Format::ClaudeJsonl, "parent");
    saved.native_agent_id = Some("worker".into());
    let matches = |source| saved.matches("claude-code", source, "parent");
    assert!(matches("store/parent/subagents/agent-worker"));
    assert!(!matches("store/parent"));
    assert!(!matches("store/other/subagents/agent-worker"));
    assert!(!matches("store/parent/subagents/agent-other"));
}

#[test]
fn opencode_keys_include_the_exact_database_filename_and_session_id() {
    let mut saved = locator(Format::OpenCodeSqliteV2, "session.1");
    let source = "store/opencode/b3BlbmNvZGUuZGI/c2Vzc2lvbi4x";
    assert!(saved.matches("opencode", source, "session.1"));
    assert!(!saved.matches(
        "opencode",
        "store/opencode/b3BlbmNvZGUuZGI/c2Vzc2lvbi4y",
        "session.1"
    ));
    saved.location = saved.location.replace("opencode.db", "another.db");
    assert!(!saved.matches("opencode", source, "session.1"));
}
