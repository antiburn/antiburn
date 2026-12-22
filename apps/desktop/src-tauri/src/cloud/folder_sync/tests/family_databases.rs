//! Build OpenCode V2 and Cursor CLI families and a standalone IDE composer.

use super::*;
use serde_json::json;

/// Return each scan root and the user text that belongs to each session.
pub(super) fn materialize(root: &Path, project: &Path) -> Vec<(SourceKind, PathBuf, Vec<Marker>)> {
    let database = fixtures::materialize(
        Path::new(PACKAGE),
        &root.join("opencode"),
        project,
        CaptureSourceKind::OpenCodeSqliteV2,
    );
    let cursor = root.join("cursor-cli");
    let transcripts = fixtures::materialize(
        Path::new(PACKAGE),
        &cursor,
        project,
        CaptureSourceKind::CursorCliAgentJsonl,
    );
    let opencode = opencode_markers(&database, project);
    let cli = cursor_markers(&cursor, &transcripts, project);
    let ide = fixtures::materialize(
        Path::new(PACKAGE),
        &root.join("cursor-ide"),
        project,
        CaptureSourceKind::CursorIdeComposer,
    );
    vec![
        (SourceKind::OpenCodeSqliteV2, database, opencode),
        (SourceKind::CursorCliAgentJsonl, transcripts, cli),
        (
            SourceKind::CursorIdeComposer,
            ide,
            vec![Marker::new(
                "cursor-ide",
                "synthetic-ide-composer",
                None,
                "Synthetic prompt",
            )],
        ),
    ]
}

fn opencode_markers(database: &Path, project: &Path) -> Vec<Marker> {
    let db = rusqlite::Connection::open(database).unwrap();
    let parent = "synthetic-opencode-parent";
    let child = "synthetic-opencode-session";
    let created = 1_767_225_601_000_i64;
    db.execute(
        "UPDATE session_v2 SET directory = ?1, title = 'Synthetic parent',
                time_created = ?2, time_updated = ?2 WHERE id = ?3",
        rusqlite::params![project.to_str().unwrap(), created, parent],
    )
    .unwrap();
    db.execute_batch(
        "UPDATE session_v2 SET time_busy = NULL;
         UPDATE event SET created = 1767225601000 WHERE aggregate_id = 'synthetic-opencode-parent';
         UPDATE session_inbox SET time_created = 1767225602000;
         UPDATE blob SET time_created = 1767225601000;",
    )
    .unwrap();
    [
        (parent, None, "OpenCode parent request"),
        (child, Some(parent), "OpenCode child request"),
    ]
    .into_iter()
    .map(|(id, parent_id, text)| {
        let data = json!({"time": {"created": created}, "text": text});
        let count = db
            .execute(
                "UPDATE session_message SET data = ?1, time_created = ?2, time_updated = ?2
                 WHERE session_id = ?3 AND type = 'user'",
                rusqlite::params![data.to_string(), created, id],
            )
            .unwrap();
        assert_eq!(count, 1);
        Marker::new("opencode", id, parent_id, text)
    })
    .collect()
}

fn cursor_markers(root: &Path, transcripts: &Path, project: &Path) -> Vec<Marker> {
    let parent = fixtures::CURSOR_CLI_SESSION_ID;
    let child = "synthetic-cli-child";
    let chats = fs::read_dir(root.join(".cursor/chats"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    let session = transcripts.join(parent);
    fs::create_dir_all(session.join("subagents")).unwrap();
    let mut markers = Vec::new();
    for (id, parent_id, text, updated) in [
        (
            parent,
            None,
            "Cursor CLI parent request",
            1_767_225_603_000_i64,
        ),
        (
            child,
            Some(parent),
            "Cursor CLI child request",
            1_767_225_604_000_i64,
        ),
    ] {
        let mut meta = json!({
            "schemaVersion": 1, "agentId": id, "cwd": project, "hasConversation": true,
            "createdAtMs": updated, "updatedAtMs": updated
        });
        let directory = if let Some(parent_id) = parent_id {
            meta["subagentInfo"] = json!({"parentAgentId": parent_id});
            session.join("subagents")
        } else {
            session.clone()
        };
        fs::create_dir_all(chats.join(id)).unwrap();
        fs::write(chats.join(id).join("meta.json"), meta.to_string()).unwrap();
        let user = json!({"role":"user","message":{"content":[{"type":"text","text":text}]}});
        fs::write(directory.join(format!("{id}.jsonl")), format!("{user}\n")).unwrap();
        markers.push(Marker::new("cursor-cli", id, parent_id, text));
    }
    markers
}
