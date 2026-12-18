#![cfg(all(unix, feature = "cloud"))]

use antiburn_cloud_capture::{
    Candidate, CaptureSourceKind, Error, Limits, PROJECT_RECORD_BYTES, ProjectSelection,
    activity::ActivityEvidence, reopen_claude, reopen_codex, reopen_cursor_cli, reopen_cursor_ide,
    reopen_opencode, reopen_pi,
};
use rusqlite::Connection;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

#[path = "../../../fixtures/cloud/six-routes/materialize.rs"]
mod fixtures;

const PACKAGE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../fixtures/cloud/six-routes/"
);
const JANUARY_FIRST: i64 = 1_767_225_600_000;

fn verified(candidate: &Candidate) -> (i64, String) {
    match candidate.activity_evidence(&Limits::default()).unwrap() {
        ActivityEvidence::Verified {
            latest_unix_millis,
            fingerprint,
        } => (latest_unix_millis, fingerprint),
        ActivityEvidence::Unknown => panic!("missing activity time"),
    }
}

fn append(path: &Path, content: &str) {
    fs::OpenOptions::new()
        .append(true)
        .open(path)
        .unwrap()
        .write_all(content.as_bytes())
        .unwrap();
}

fn materialize(kind: CaptureSourceKind) -> (tempfile::TempDir, PathBuf) {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let source = fixtures::materialize(Path::new(PACKAGE), &root, &project, kind);
    (directory, source)
}

#[test]
fn claude_owns_root_and_child_events_independently() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().canonicalize().unwrap();
    let child_dir = project.join("root/subagents");
    fs::create_dir_all(&child_dir).unwrap();
    let root_file = project.join("root.jsonl");
    let child_file = child_dir.join("agent-worker.jsonl");
    let first = r#"{"sessionId":"root","type":"user","uuid":"one","timestamp":"2026-01-01T00:00:01Z","message":{"content":"request"}}"#;
    let worker = r#"{"sessionId":"root","agentId":"worker","isSidechain":true,"type":"assistant","uuid":"work","timestamp":"2026-01-01T00:00:09Z","message":{"content":"child"}}"#;
    fs::write(&root_file, format!("{first}\n{worker}\n")).unwrap();
    fs::write(&child_file, format!("{worker}\n")).unwrap();
    fs::write(
        child_dir.join("agent-worker.meta.json"),
        r#"{"timestamp":"2026-01-01T00:00:51Z"}"#,
    )
    .unwrap();
    let limits = Limits::default();
    let root = reopen_claude(&project, "root", None, &limits).unwrap();
    let child = reopen_claude(&project, "root", Some("worker"), &limits).unwrap();
    let first_activity = verified(&root);
    assert_eq!(first_activity.0, JANUARY_FIRST + 1_000);
    assert_eq!(verified(&child).0, JANUARY_FIRST + 9_000);

    let replay = first
        .replace("\"root\"", "\"another-session\"")
        .replace("01Z", "49Z");
    fs::write(
        &root_file,
        format!(
            "{}\n{worker}\n{replay}\n",
            first.replace(
                r#""content":"request""#,
                r#""usage":14, "content":"request""#
            )
        ),
    )
    .unwrap();
    assert_eq!(verified(&root), first_activity);
    let second = first.replace("\"one\"", "\"two\"");
    append(&root_file, &format!("{second}\n"));
    let next_activity = verified(&root);
    assert_eq!(next_activity.0, first_activity.0);
    assert_ne!(next_activity.1, first_activity.1);
}

#[test]
fn claude_does_not_use_partial_or_undated_records_as_recent_activity() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().canonicalize().unwrap();
    let path = project.join("root.jsonl");
    fs::write(
        &path,
        "{\"sessionId\":\"root\",\"type\":\"user\",\"uuid\":\"one\",\"message\":{\"content\":\"untimed\"}}\n",
    )
    .unwrap();
    let root = reopen_claude(&project, "root", None, &Limits::default()).unwrap();
    assert_eq!(
        root.activity_evidence(&Limits::default()).unwrap(),
        ActivityEvidence::Unknown
    );
    let small = Limits {
        source_bytes: 32,
        ..Limits::default()
    };
    assert!(matches!(root.activity_evidence(&small), Err(Error::Limit)));
    append(&path, "{\"sessionId\":\"root\"");
    assert!(matches!(
        root.activity_evidence(&Limits::default()),
        Err(Error::InvalidSource)
    ));
}

#[test]
fn codex_uses_owned_rollout_items_and_pi_uses_branch_messages() {
    let limits = Limits::default();
    let (_codex, root) = materialize(CaptureSourceKind::CodexJsonl);
    let id = "019b76da-a801-7000-8000-000000000002";
    let path = root.join(format!("2026/01/01/rollout-2026-01-01T00-00-00-{id}.jsonl"));
    let codex = reopen_codex(&path, id, &limits).unwrap();
    let first = verified(&codex);
    assert_eq!(first.0, JANUARY_FIRST + 2_000);
    append(
        &path,
        concat!(
            "{\"type\":\"session_meta\",\"timestamp\":\"2026-01-01T01:00:00Z\",\"payload\":{\"id\":\"parent\"}}\n",
            "{\"type\":\"event_msg\",\"timestamp\":\"2026-01-01T01:00:01Z\",\"payload\":{\"type\":\"token_count\"}}\n",
        ),
    );
    assert_eq!(verified(&codex), first);

    let (_pi, root) = materialize(CaptureSourceKind::PiJsonl);
    let path = root.join("2026-01-01T00-00-00-000Z_synthetic-pi-session.jsonl");
    let pi = reopen_pi(&path, "synthetic-pi-session", &limits).unwrap();
    let first = verified(&pi);
    assert_eq!(first.0, JANUARY_FIRST + 4_000);
    append(
        &path,
        "{\"type\":\"session_info\",\"timestamp\":\"2026-01-01T00:59:00Z\",\"id\":\"new-title\",\"name\":\"Metadata update\"}\n",
    );
    assert_eq!(verified(&pi), first);

    let journal = fs::read_to_string(&path).unwrap();
    fs::write(
        path,
        journal.replacen(
            r#""version":3"#,
            r#""version":3,"parentSession":"parent.jsonl""#,
            1,
        ),
    )
    .unwrap();
    assert_eq!(
        pi.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );
}

#[test]
fn codex_attached_fork_without_a_proved_bootstrap_has_no_activity() {
    let (_directory, root) = materialize(CaptureSourceKind::CodexJsonl);
    let path = root.join("rollout-invented-side-chat.jsonl");
    fs::write(&path, concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"invented-side-chat\",\"source\":\"cli\",\"thread_source\":\"tui_side_chat\",\"forked_from_id\":\"invented-parent\",\"attached_thread\":true}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"turn_started\"}}\n",
        "{\"type\":\"response_item\",\"timestamp\":\"2026-01-01T00:01:00Z\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"An invented request\"}]}}\n",
    )).unwrap();
    let limits = Limits::default();
    let side_chat = reopen_codex(&path, "invented-side-chat", &limits).unwrap();
    assert_eq!(
        side_chat.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );
}

#[test]
fn codex_child_activity_requires_continuous_ordinals_from_header_zero() {
    use serde_json::json;

    let directory = tempfile::tempdir().unwrap();
    let path = directory
        .path()
        .canonicalize()
        .unwrap()
        .join("rollout-synthetic-child.jsonl");
    let limits = Limits::default();
    let id = "synthetic-child";
    let header = json!({"type": "session_meta", "ordinal": 0, "payload": {
        "id": id, "thread_source": "subagent", "history_mode": "paginated",
        "subagent_history_start_ordinal": 2,
        "source": {"subagent": {"thread_spawn": {"parent_thread_id": "synthetic-parent"}}}
    }});
    let copied = json!({"type": "session_meta", "ordinal": 1, "payload": {
        "id": "synthetic-parent"
    }});
    let response = |ordinal, timestamp| {
        json!({"type": "response_item", "ordinal": ordinal, "timestamp": timestamp,
            "payload": {"type": "message", "role": "assistant",
                "content": [{"type": "output_text", "text": "Review a fixture"}]}})
    };
    let recent = "2026-01-01T00:00:10Z";
    fs::write(
        &path,
        format!("{header}\n{copied}\n{}\n", response(3, recent)),
    )
    .unwrap();
    let child = reopen_codex(&path, id, &limits).unwrap();
    assert_eq!(
        child.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );

    fs::write(&path, format!("{header}\n{}\n", response(2, recent))).unwrap();
    assert_eq!(
        child.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );

    let older = response(2, "2026-01-01T00:00:02Z");
    fs::write(&path, format!("{header}\n{copied}\n{older}\n")).unwrap();
    let proved = verified(&child);
    assert_eq!(proved.0, JANUARY_FIRST + 2_000);
    append(
        &path,
        &format!("{}\n{}\n", response(4, recent), response(3, recent)),
    );
    assert_eq!(verified(&child), proved);

    let mut wrong_header = header.clone();
    wrong_header["ordinal"] = json!(1);
    fs::write(&path, format!("{wrong_header}\n{copied}\n{older}\n")).unwrap();
    assert_eq!(
        child.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );

    for (field, value) in [
        ("thread_source", json!("user")),
        ("subagent_history_start_ordinal", json!(null)),
    ] {
        let mut wrong_header = header.clone();
        wrong_header["payload"][field] = value;
        fs::write(&path, format!("{wrong_header}\n{copied}\n{older}\n")).unwrap();
        assert_eq!(
            child.activity_evidence(&limits).unwrap(),
            ActivityEvidence::Unknown,
            "invalid {field}"
        );
    }
}

#[test]
fn opencode_activity_uses_message_owner_and_ignores_wal_and_extras() {
    let (_directory, path) = materialize(CaptureSourceKind::OpenCodeSqliteV2);
    let db = Connection::open(&path).unwrap();
    db.execute_batch("PRAGMA journal_mode = WAL; CREATE TABLE global_state (note TEXT);")
        .unwrap();
    let limits = Limits::default();
    let candidate = reopen_opencode(&path, "synthetic-opencode-session", &limits).unwrap();
    let first = verified(&candidate);
    assert_eq!(first.0, JANUARY_FIRST + 2_000);
    db.execute_batch(
        "UPDATE session_v2 SET time_updated = 1767225667000, title = 'changed';
         UPDATE session_message SET time_updated = 1767225668000 WHERE session_id = 'synthetic-opencode-parent';
         UPDATE session_message SET data = json_set(data, '$.time.completed', 1767225668000, '$.metadata.new', 1)
           WHERE id = 'synthetic-msg-2';
         UPDATE session_inbox SET time_created = 1767225669000;
         UPDATE blob_v2 SET time_updated = 1767225670000;
         INSERT INTO global_state VALUES ('unrelated new WAL frame');",
    )
    .unwrap();
    assert_eq!(verified(&candidate), first);
    db.execute(
        "INSERT INTO session_message VALUES
           ('synthetic-msg-3', 'synthetic-opencode-session', 'user', 3, ?1, ?1, '{\"text\":\"next\"}');",
        [first.0],
    )
    .unwrap();
    let next = verified(&candidate);
    assert_eq!(next.0, first.0);
    assert_ne!(next.1, first.1);
}

#[test]
fn sqlite_lookup_rejects_activity_changes_even_at_the_same_time() {
    let limits = Limits::default();
    for (kind, update) in [
        (
            CaptureSourceKind::OpenCodeSqliteV2,
            "UPDATE session_message SET data = json_set(data, '$.text', 'edited')
             WHERE id = 'synthetic-msg-1'",
        ),
        (
            CaptureSourceKind::CursorIdeComposer,
            "UPDATE cursorDiskKV SET value = json_set(value, '$.text', 'edited')
             WHERE key = 'bubbleId:synthetic-ide-composer:synthetic-user'",
        ),
    ] {
        let (directory, path) = materialize(kind);
        let candidate = match kind {
            CaptureSourceKind::OpenCodeSqliteV2 => {
                reopen_opencode(&path, "synthetic-opencode-session", &limits)
            }
            CaptureSourceKind::CursorIdeComposer => {
                reopen_cursor_ide(&path, "synthetic-ide-composer", &limits)
            }
            _ => unreachable!(),
        }
        .unwrap();
        let project = directory.path().canonicalize().unwrap().join("project");
        let admitted = ProjectSelection::new(vec![project])
            .unwrap()
            .admit(&candidate)
            .unwrap()
            .unwrap();
        let (time, id) = verified(&candidate);
        let lookup = |id: &str, time| admitted.measure_lookup_activity(&limits, None, id, time);
        let original = lookup(&id, time).unwrap();
        assert!(matches!(lookup(&id, time + 1), Err(Error::SourceChanged)));
        let db = Connection::open(candidate.source_path()).unwrap();
        assert_eq!(db.execute(update, []).unwrap(), 1);
        let (next_time, next_id) = verified(&candidate);
        assert_eq!(next_time, time);
        assert_ne!(next_id, id);
        assert!(matches!(lookup(&id, time), Err(Error::SourceChanged)));
        let current = lookup(&next_id, next_time).unwrap();
        assert_ne!(original.version(), current.version());
        assert_eq!(
            current.fingerprint(Default::default()).unwrap(),
            admitted
                .source_fingerprint(&limits, current.version(), Default::default())
                .unwrap()
        );
    }
}

#[test]
fn opencode_large_parent_message_proves_activity_and_remains_exportable() {
    let (directory, path) = materialize(CaptureSourceKind::OpenCodeSqliteV2);
    let project = directory.path().canonicalize().unwrap().join("project");
    let db = Connection::open(&path).unwrap();
    let limits = Limits::default();
    let parent = reopen_opencode(&path, "synthetic-opencode-parent", &limits).unwrap();
    let child = reopen_opencode(&path, "synthetic-opencode-session", &limits).unwrap();
    let child_activity = verified(&child);
    let selection = ProjectSelection::new(vec![project.clone()]).unwrap();
    assert!(selection.admit(&parent).unwrap().is_none());
    db.execute(
        "UPDATE session_v2 SET directory = ?1 WHERE id = 'synthetic-opencode-parent'",
        [project.to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "UPDATE session_message
         SET data = json_object('text', 'request'), time_created = ?1, time_updated = ?1
         WHERE id = 'synthetic-parent-msg'",
        [JANUARY_FIRST],
    )
    .unwrap();
    let observed = verified(&parent);
    db.execute(
        "UPDATE session_message
         SET data = json_set(data, '$.metadata.ignored', printf('%.*c', ?1, 'x'))
         WHERE id = 'synthetic-parent-msg'",
        [18 * 1024 * 1024],
    )
    .unwrap();
    assert_eq!(verified(&parent), observed);
    db.execute_batch(
        "UPDATE session_message SET data = char(10) || json_set(data, '$.time.updated', 1)
         WHERE id = 'synthetic-parent-msg';",
    )
    .unwrap();
    assert_eq!(verified(&parent), observed);
    assert_eq!(verified(&child), child_activity);
    assert!(parent.opencode_content_digest(&limits, &selection).is_ok());

    let small_limits = Limits {
        source_bytes: PROJECT_RECORD_BYTES as u64,
        ..limits.clone()
    };
    assert!(matches!(
        parent.activity_evidence(&small_limits),
        Err(Error::Limit)
    ));
    db.execute_batch(
        "UPDATE session_message SET time_updated = time_updated + 1
         WHERE id = 'synthetic-parent-msg';",
    )
    .unwrap();
    assert_eq!(verified(&parent), (JANUARY_FIRST + 1, observed.1.clone()));
    db.execute_batch(
        "UPDATE session_message SET data = json_set(data, '$.text', 'new request')
         WHERE id = 'synthetic-parent-msg';",
    )
    .unwrap();
    assert_ne!(verified(&parent).1, observed.1);
    db.execute_batch(
        r#"UPDATE session_message SET data = replace(data, '"new request"', '"\uD800"')
         WHERE id = 'synthetic-parent-msg';"#,
    )
    .unwrap();
    assert!(matches!(
        parent.activity_evidence(&limits),
        Err(Error::InvalidSource)
    ));
    db.execute(
        r#"UPDATE session_message
           SET data = '{"text":"' || CAST(x'ff' AS TEXT) || printf('%.*c', ?1, 'x') || '"}'
           WHERE id = 'synthetic-parent-msg'"#,
        [PROJECT_RECORD_BYTES],
    )
    .unwrap();
    assert!(matches!(
        parent.activity_evidence(&limits),
        Err(Error::InvalidSource)
    ));
    db.execute(
        "UPDATE session_message
         SET data = json_object('text', printf('%.*c', ?1, 'x'))
         WHERE id = 'synthetic-parent-msg'",
        [21 * 1024 * 1024],
    )
    .unwrap();
    assert!(matches!(
        parent.activity_evidence(&limits),
        Err(Error::Limit)
    ));
    db.execute(
        r#"UPDATE session_message
           SET data = '{"metadata":[' || replace(printf('%.*c', 32769, 'x'), 'x', '0,') ||
                      '0],"text":"' || printf('%.*c', ?1, 'x') || '"}'
           WHERE id = 'synthetic-parent-msg'"#,
        [PROJECT_RECORD_BYTES],
    )
    .unwrap();
    assert!(matches!(
        parent.activity_evidence(&limits),
        Err(Error::Limit)
    ));
}

#[test]
fn opencode_split_parts_need_both_exact_owners() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("opencode.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(include_str!("../../../fixtures/cloud/opencode/current.sql"))
        .unwrap();
    let candidate = reopen_opencode(&path, "ses_main", &Limits::default()).unwrap();
    let first = verified(&candidate);
    assert_eq!(first.0, 142);
    db.execute_batch(
        "INSERT INTO session_part
           VALUES ('msg_child', 'ses_main', 0, 'text', NULL, 777, 777, '{\"text\":\"not owned\"}');
         UPDATE session_message SET data = json_set(data, '$.content[1].time.completed', 33)
           WHERE id = 'msg_inline';",
    )
    .unwrap();
    assert_eq!(verified(&candidate), first);
    db.execute_batch(
        "UPDATE session_part SET time_updated = 200, data = json_set(data, '$.text', 'updated')
           WHERE message_id = 'msg_split' AND ordinal = 0;",
    )
    .unwrap();
    let next = verified(&candidate);
    assert_eq!(next.0, 200);
    assert_ne!(next.1, first.1);
}

#[test]
fn opencode_inline_tool_changes_count_as_activity() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().canonicalize().unwrap().join("opencode.db");
    let db = Connection::open(&path).unwrap();
    db.execute_batch(include_str!("../../../fixtures/cloud/opencode/current.sql"))
        .unwrap();
    let candidate = reopen_opencode(&path, "ses_main", &Limits::default()).unwrap();
    let mut previous = verified(&candidate);
    for (field, value) in [
        ("input", r#"{"time":"tool input"}"#),
        ("content", r#"[{"type":"text","text":"new output"}]"#),
        ("status", r#""failed""#),
    ] {
        db.execute(
            "UPDATE session_message SET data = json_set(data, ?1, json(?2)) WHERE id = 'msg_inline'",
            [format!("$.content[1].state.{field}").as_str(), value],
        )
        .unwrap();
        let current = verified(&candidate);
        assert_eq!(current.0, previous.0);
        assert_ne!(current.1, previous.1);
        previous = current;
    }
}

#[test]
fn cursor_cli_uses_the_bound_sidecar_date_and_conversation_fingerprint() {
    let (_directory, root) = materialize(CaptureSourceKind::CursorCliAgentJsonl);
    let id = fixtures::CURSOR_CLI_SESSION_ID;
    let cli = reopen_cursor_cli(&root, id, &Limits::default()).unwrap();
    let first = verified(&cli);
    assert_eq!(first.0, JANUARY_FIRST + 1_000);
    append(
        cli.source_path(),
        "{\"type\":\"status\",\"status\":\"idle\",\"timestamp\":\"2026-01-01T01:00:00Z\"}\n",
    );
    assert_eq!(verified(&cli), first);
    append(
        cli.source_path(),
        "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Same time\"}]}}\n",
    );
    let next = verified(&cli);
    assert_eq!(next.0, first.0);
    assert_ne!(next.1, first.1);

    let chats = root.ancestors().nth(3).unwrap().join("chats");
    let workspace = fs::read_dir(chats).unwrap().next().unwrap().unwrap().path();
    let sidecar = workspace.join(id).join("meta.json");
    let content = fs::read_to_string(&sidecar).unwrap();
    fs::write(
        &sidecar,
        content.replace("\"updatedAtMs\":1767225601000", "\"updatedAtMs\":null"),
    )
    .unwrap();
    let limits = Limits::default();
    assert!(matches!(
        cli.activity_evidence(&limits),
        Err(antiburn_cloud_capture::Error::SourceChanged)
    ));
    let updated = reopen_cursor_cli(&root, id, &limits).unwrap();
    assert_eq!(
        updated.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );
}

#[test]
fn cursor_ide_fingerprints_referenced_bubbles_and_checks_their_identity() {
    let (_directory, root) = materialize(CaptureSourceKind::CursorIdeComposer);
    let limits = Limits::default();
    let composer = reopen_cursor_ide(&root, "synthetic-ide-composer", &limits).unwrap();
    let db = Connection::open(composer.source_path()).unwrap();
    db.execute_batch(
        "UPDATE cursorDiskKV SET value = json_remove(value, '$.createdAt')
           WHERE key IN ('bubbleId:synthetic-ide-composer:synthetic-user',
                         'bubbleId:synthetic-ide-composer:synthetic-assistant');",
    )
    .unwrap();
    assert_eq!(
        composer.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );
    db.execute_batch(
        "UPDATE cursorDiskKV
           SET value = json_set(value, '$.lastUpdatedAt', 1767225605000)
           WHERE key = 'composerData:synthetic-ide-composer';",
    )
    .unwrap();
    let first = verified(&composer);
    assert_eq!(first.0, JANUARY_FIRST + 5_000);
    db.execute_batch(
        "UPDATE cursorDiskKV SET value = json_set(value, '$.name', 'new title')
           WHERE key = 'composerData:synthetic-ide-composer';
         UPDATE cursorDiskKV SET value = 'new unreferenced content'
           WHERE key = 'bubbleId:synthetic-ide-composer:unreferenced';
         UPDATE cursorDiskKV SET value = json_set(value, '$.metadata', json_object('count', 3))
           WHERE key = 'bubbleId:synthetic-ide-composer:synthetic-user';",
    )
    .unwrap();
    assert_eq!(verified(&composer), first);
    db.execute_batch(
        "UPDATE cursorDiskKV SET value = json_set(value, '$.text', 'new activity')
           WHERE key = 'bubbleId:synthetic-ide-composer:synthetic-user';",
    )
    .unwrap();
    assert_ne!(verified(&composer).1, first.1);
    db.execute_batch(
        "UPDATE cursorDiskKV SET value = json_set(value, '$.bubbleId', 'another-bubble')
           WHERE key = 'bubbleId:synthetic-ide-composer:synthetic-user';",
    )
    .unwrap();
    assert!(composer.activity_evidence(&limits).is_err());
}

#[test]
fn cursor_desktop_uses_exact_chunked_headers() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let project = root.join("project");
    fs::create_dir(&project).unwrap();
    let workspace = fixtures::materialize_cursor_desktop(Path::new(PACKAGE), &root, &project);
    let composer = reopen_cursor_ide(
        &workspace,
        fixtures::CURSOR_DESKTOP_SESSION_ID,
        &Limits::default(),
    )
    .unwrap();
    let db = Connection::open(composer.source_path()).unwrap();
    db.execute_batch(
        "UPDATE cursorDiskKV SET value = json_set(value, '$.createdAt', '2026-01-01t00:00:13.12345678901z')
           WHERE key IN (
             'bubbleId:synthetic-desktop-composer:desktop-user',
             'bubbleId:synthetic-desktop-composer:desktop-reply'
           );",
    )
    .unwrap();
    let first = verified(&composer);
    assert_eq!(first.0, JANUARY_FIRST + 13_123);
    db.execute_batch(
        "UPDATE cursorDiskKV SET value = json_set(value, '$.headerLog.generation', 'later-generation')
           WHERE key = 'composerData:synthetic-desktop-composer';",
    )
    .unwrap();
    assert_eq!(verified(&composer), first);
    db.execute_batch(
        "DELETE FROM cursorDiskKV
           WHERE key = 'composerConvHeaders:synthetic-desktop-composer:000000';",
    )
    .unwrap();
    assert!(composer.activity_evidence(&Limits::default()).is_err());
}

#[test]
fn cursor_proofs_bound_the_utf8_length_of_utf16_text() {
    let (_directory, root) = materialize(CaptureSourceKind::CursorIdeComposer);
    let global = root
        .ancestors()
        .nth(2)
        .unwrap()
        .join("globalStorage/state.vscdb");
    fs::remove_file(&global).unwrap();
    let db = Connection::open(global).unwrap();
    db.execute_batch("PRAGMA encoding = 'UTF-16le'; CREATE TABLE cursorDiskKV (key TEXT, value);")
        .unwrap();
    db.execute_batch(include_str!(
        "../../../fixtures/cloud/cursor/ide-chunked.sql"
    ))
    .unwrap();
    db.execute(
        "UPDATE cursorDiskKV SET value = json_set(value, '$.text', ?1)
         WHERE key = 'bubbleId:synthetic-chunked:z-user'",
        ["界".repeat(1_000)],
    )
    .unwrap();
    let composer = reopen_cursor_ide(&root, "synthetic-chunked", &Limits::default()).unwrap();
    assert!(composer.activity_evidence(&Limits::default()).is_ok());
    let limits = Limits {
        source_bytes: 2_500,
        ..Limits::default()
    };
    assert!(matches!(
        composer.activity_evidence(&limits),
        Err(Error::Limit)
    ));
}
