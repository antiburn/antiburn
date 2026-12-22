use super::*;
use antiburn_cloud_capture::{BuiltinProvider, CaptureProvider, CaptureSourceKind, SourceLocator};
use rusqlite::{Connection, params};
use serde_json::json;
use std::fs;

const CHILD: &str = "019e0000-0000-7000-8000-000000000001";
const REVIEWER: &str = "019e0000-0000-7000-8000-000000000002";
const PARENT: &str = "019e0000-0000-7000-8000-000000000003";
const OTHER: &str = "019e0000-0000-7000-8000-000000000004";

#[test]
fn codex_scan_and_saved_path_require_the_same_native_child_proof() {
    let temp = tempfile::tempdir().unwrap();
    let home = provider_test_path(temp.path());
    let root = home.join("sessions");
    fs::create_dir(&root).unwrap();
    let path = |id| root.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
    let write = |id, payload| {
        let record = json!({"type": "session_meta", "payload": payload});
        fs::write(path(id), format!("{record}\n")).unwrap();
    };
    write(
        CHILD,
        json!({"id": CHILD, "cwd": home, "thread_source": "subagent",
        "source": {"subagent": {"thread_spawn": {"parent_thread_id": PARENT, "depth": 1, "agent_role": "reviewer"}}}}),
    );
    write(
        REVIEWER,
        json!({"id": REVIEWER, "cwd": home, "cli_version": "0.169.1",
        "thread_source": "guardian_review", "source": {"subagent": {"other": "guardian"}}}),
    );
    write(
        PARENT,
        json!({"id": PARENT, "cwd": home, "source": "cli", "title": "/review"}),
    );
    write(
        OTHER,
        json!({"id": OTHER, "cwd": home, "source": "vscode",
        "thread_source": "agent_created_thread", "title": "Ordinary thread"}),
    );

    let reopen = |id| {
        let reader = BuiltinProvider::new(CaptureSourceKind::CodexJsonl, Some(check_codex_header));
        reader.reopen(
            &SourceLocator {
                pi_parent_ids: Vec::new(),
                format: CaptureSourceKind::CodexJsonl,
                location: path(id),
                native_session_id: id.into(),
                native_agent_id: None,
                source_scope_id: "test-store".into(),
            },
            &Limits::default(),
        )
    };
    assert!(reopen(PARENT).is_ok());
    assert!(matches!(reopen(CHILD), Err(Error::EligibilityUnverified)));
    assert!(matches!(reopen(REVIEWER), Err(Error::SourceExcluded)));
    assert!(matches!(reopen(OTHER), Err(Error::EligibilityUnverified)));

    let database = home.join("state_5.sqlite");
    fs::write(&database, "invalid SQLite file").unwrap();
    assert!(matches!(reopen(CHILD), Err(Error::EligibilityUnverified)));
    assert!(matches!(reopen(REVIEWER), Err(Error::SourceExcluded)));
    fs::remove_file(&database).unwrap();
    let db = Connection::open(&database).unwrap();
    db.execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT, thread_source TEXT);
         CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY, parent_thread_id TEXT);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1, ?2, 'subagent')",
        params![CHILD, path(OTHER).to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_spawn_edges VALUES (?1, ?2)",
        params![CHILD, PARENT],
    )
    .unwrap();
    assert!(matches!(reopen(CHILD), Err(Error::EligibilityUnverified)));
    db.execute(
        "UPDATE threads SET rollout_path = ?1",
        [path(CHILD).to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "UPDATE thread_spawn_edges SET parent_thread_id = ?1",
        [OTHER],
    )
    .unwrap();
    assert!(matches!(reopen(CHILD), Err(Error::EligibilityUnverified)));
    db.execute(
        "UPDATE thread_spawn_edges SET parent_thread_id = ?1",
        [PARENT],
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1, ?2, 'subagent')",
        params![REVIEWER, path(REVIEWER).to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_spawn_edges VALUES (?1, ?2)",
        params![REVIEWER, PARENT],
    )
    .unwrap();
    assert!(reopen(CHILD).is_ok());
    assert!(matches!(reopen(REVIEWER), Err(Error::SourceExcluded)));

    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::CodexJsonl, &root).unwrap();
    assert!(
        scan.turn_until(100, &limits, None, &|| true)
            .unwrap()
            .complete
    );
    let page = scan.unique_page(None, 10, &limits).unwrap();
    let mut ids: Vec<_> = page
        .candidates
        .iter()
        .map(|candidate| candidate.native_session_id())
        .collect();
    ids.sort_unstable();
    assert_eq!(ids, [CHILD, PARENT]);
    assert!(page.partial, "the client label is not proof of origin");
}
