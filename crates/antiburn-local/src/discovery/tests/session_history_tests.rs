use super::*;
use serde_json::json;

#[cfg(windows)]
#[test]
fn normalizes_a_windows_disk_prefix_without_mapping_network_paths() {
    assert_eq!(
        local_absolute_path(r"\\?\C:\dev\app"),
        local_absolute_path(r"C:\dev\app"),
    );
    assert!(local_absolute_path(r"\\?\UNC\host\share\app").is_none());
    assert!(local_absolute_path(r"\\wsl.localhost\Linux\home\app").is_none());
}

#[test]
fn codex_counts_only_completed_changes_joined_to_the_owned_turn() {
    let root = tempfile::tempdir().unwrap();
    let repository = root.path().join("dev/app");
    let external = root.path().join("other/dest/file.rs");
    let completed = json!({
        "type": "event_msg", "timestamp": "2026-10-07T10:00:02Z",
        "ordinal": 2, "payload": {
            "type": "item_completed", "thread_id": "thread", "turn_id": "turn",
            "item": {"type": "FileChange", "id": "completed", "status": "completed",
                     "changes": {"old/file.rs": {"type": "update", "unified_diff": "",
                                                 "move_path": external}}}
        }
    });
    let mut duplicate = completed.clone();
    duplicate["ordinal"] = json!(3);
    let mut failed = completed.clone();
    failed["ordinal"] = json!(4);
    failed["payload"]["item"]["id"] = json!("failed");
    failed["payload"]["item"]["status"] = json!("failed");
    failed["payload"]["item"]["changes"] = json!({"failed/file.rs": {"type": "delete"}});
    let mut child = completed.clone();
    child["ordinal"] = json!(5);
    child["payload"]["thread_id"] = json!("child");
    child["payload"]["item"]["changes"] = json!({"child/file.rs": {"type": "delete"}});
    let content = [
        json!({"type":"session_meta","ordinal":0,"payload":{"id":"thread","cli_version":"0.160.1",
            "thread_source":"user","history_mode":"paginated","cwd":repository}}),
        json!({"type":"turn_context","ordinal":1,"payload":{"turn_id":"turn","cwd":repository}}),
        completed, duplicate, failed, child,
        json!({"type":"response_item","ordinal":6,"payload":{"type":"function_call","name":"apply_patch",
            "arguments":"proposed/file.rs"}}),
    ].iter().map(|record| format!("{record}\n")).collect::<String>();

    let history = parse_history(content.as_bytes(), AgentKind::Codex, "thread", i64::MAX).unwrap();
    assert_eq!(
        history.directories,
        BTreeSet::from([
            repository.join("old"),
            repository,
            external.parent().unwrap().into()
        ])
    );
    assert_eq!(history.activity_epoch, Some(1_791_367_202));

    let conflict = json!({
        "type":"turn_context","ordinal":7,
        "payload":{"turn_id":"turn","cwd":root.path().join("replacement")},
    });
    let conflicted = parse_history(
        format!("{content}{conflict}\n").as_bytes(),
        AgentKind::Codex,
        "thread",
        i64::MAX,
    )
    .unwrap();
    assert!(!conflicted.complete);
    assert!(
        !conflicted
            .directories
            .contains(&root.path().join("dev/app/old"))
    );
    assert!(conflicted.directories.contains(external.parent().unwrap()));

    let unsupported = content.replace("\"0.160.1\"", "\"0.161.0\"");
    let history =
        parse_history(unsupported.as_bytes(), AgentKind::Codex, "thread", i64::MAX).unwrap();
    assert!(!history.complete);
    assert_eq!(
        history.directories,
        BTreeSet::from([root.path().join("dev/app")])
    );
    assert!(history.activity_epoch.is_none());
}

#[test]
fn pi_history_uses_an_owned_event_instead_of_a_transcript_or_header_date() {
    let content = concat!(
        r#"{"type":"session","id":"pi-session","timestamp":"2026-11-07T10:00:00Z"}"#,
        "\n",
        r#"{"type":"message","timestamp":"2026-10-07T10:00:02Z","message":{"role":"user"}}"#,
        "\n",
        r#"{"type":"session_info","timestamp":"2026-12-07T10:00:00Z"}"#,
        "\n",
    );
    let history = parse_history(content.as_bytes(), AgentKind::Pi, "pi-session", i64::MAX).unwrap();
    assert_eq!(history.activity_epoch, Some(1_791_367_202));
    let wrong_id = parse_history(content.as_bytes(), AgentKind::Pi, "other", i64::MAX).unwrap();
    assert!(wrong_id.activity_epoch.is_none());
}

#[test]
fn claude_ignores_sidechain_paths_and_future_dates_before_selecting_activity() {
    let root = tempfile::tempdir().unwrap();
    let sidechain = root.path().join("sidechain");
    let cwd = root.path().join("root");
    let content = [
        json!({"type":"user","sessionId":"thread","isSidechain":true,
               "cwd":sidechain,"timestamp":"2026-12-08T10:00:00Z"}),
        json!({"type":"user","sessionId":"thread","isSidechain":false,
               "cwd":cwd,"timestamp":"2026-10-07T10:00:02Z"}),
        json!({"type":"assistant","sessionId":"thread","isSidechain":false,
               "cwd":cwd,"timestamp":"2027-01-07T10:00:00Z"}),
    ]
    .iter()
    .map(|record| format!("{record}\n"))
    .collect::<String>();
    let history = parse_history(
        content.as_bytes(),
        AgentKind::Claude,
        "thread",
        1_800_000_000 - 3600 * 24 * 30,
    )
    .unwrap();
    assert_eq!(history.activity_epoch, Some(1_791_367_202));
    assert_eq!(history.directories, BTreeSet::from([cwd]));
}
