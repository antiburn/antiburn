use super::*;
use crate::discovery::scanner::{self, TitleSource};
use crate::discovery::{SessionSource, recent_files_with_exts};
use std::time::UNIX_EPOCH;
use tempfile::TempDir;

fn pi_sessions_dir(home: &Path) -> PathBuf {
    home.join(".pi").join("agent").join("sessions")
}

#[tokio::test]
#[ignore = "requires ANTIBURN_PI_REPLAY_SESSIONS with isolated Pi sessions"]
async fn replay_saved_pi_rosters_offline() {
    let root = PathBuf::from(std::env::var_os("ANTIBURN_PI_REPLAY_SESSIONS").unwrap());
    assert!(root.ends_with(".pi/agent/sessions"));
    assert!(root.is_absolute() && root.canonicalize().is_ok_and(|path| path == root));
    let logs = store_pages(vec![root])
        .collect(AgentKind::Pi, is_jsonl)
        .await;
    let mut workers = std::collections::BTreeSet::new();
    let mut verified = std::collections::BTreeSet::new();
    let mut parents = 0;
    for log in logs {
        let SessionSource::File(path) = log.source else {
            panic!("expected a recorded file");
        };
        if is_worker_path(&path) {
            workers.insert(path);
        } else {
            parents += 1;
            for worker in PiExplorer.list_subagents(&path).await {
                assert!(verified.insert(worker));
            }
        }
    }
    eprintln!(
        "Pi parents={parents} workers={} verified={}",
        workers.len(),
        verified.len()
    );
    assert!(!workers.is_empty() && workers == verified);
}

async fn find_session_file_by_id(roots: &[PathBuf], id: &str) -> Option<PathBuf> {
    match find_session_source(roots.to_vec(), id).await {
        DirectSessionSource::Found(SessionSource::File(path)) => Some(path),
        DirectSessionSource::Missing => None,
        _ => panic!("expected a Pi file or a missing source"),
    }
}

async fn write_rows(path: &Path, rows: &[serde_json::Value]) {
    tokio::fs::create_dir_all(path.parent().unwrap())
        .await
        .unwrap();
    let content = rows
        .iter()
        .map(|row| format!("{row}\n"))
        .collect::<String>();
    tokio::fs::write(path, content).await.unwrap();
}

#[tokio::test]
async fn saved_workers_recover_after_arrival_and_recheck_replaced_headers() {
    use serde_json::json;
    let home = TempDir::new().unwrap();
    let root = pi_sessions_dir(home.path());
    let roots = std::slice::from_ref(&root);
    let parent = root.join("--missing-worktree--").join("time_parent.jsonl");
    let run = parent.with_extension("").join("run");
    let first = run.join("run-0").join("session.jsonl");
    let second = run.join("run-1").join("session.jsonl");
    let header = |id: &str| json!({"type":"session","version":3,"id":id,"cwd":"/missing-worktree","timestamp":"2026-01-01T00:00:00Z"});
    let call = |id: &str| {
        json!({"type":"message","id":id,"parentId":null,"timestamp":"2026-01-01T00:00:01Z",
        "message":{"role":"assistant","content":[{"type":"toolCall","id":"same","name":"subagent","arguments":{}}]}})
    };
    let result = |file: &Path| {
        json!({"type":"message","id":"result","parentId":"launch","timestamp":"2026-01-01T00:00:04Z",
        "message":{"role":"toolResult","toolCallId":"same","toolName":"subagent","details":{"runId":"run","results":[{"sessionFile":file},{"sessionFile":second}]}}})
    };
    write_rows(&parent, &[header("parent"), call("launch"), result(&first)]).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    let save = async |path: &Path, id: &str, launcher: &Path| {
        let mut child = header(id);
        child["parentSession"] = json!(launcher);
        write_rows(path, &[child, call("owned")]).await;
    };
    save(&first, "one", &parent).await;
    save(&second, "two", &parent).await;
    save(&run.join("logs").join("session.jsonl"), "log", &parent).await;
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        [first.clone(), second.clone()]
    );
    assert_eq!(
        find_session_file_by_id(roots, "one").await,
        Some(first.clone())
    );
    // A same-length rewrite changes ownership without changing the roster paths.
    let original = tokio::fs::read_to_string(&first).await.unwrap();
    let changed = original.replace("time_parent.jsonl", "time_forged.jsonl");
    assert_eq!(original.len(), changed.len());
    tokio::fs::write(&first, changed).await.unwrap();
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        std::slice::from_ref(&second)
    );
    assert_eq!(find_session_file_by_id(roots, "one").await, None);
    tokio::fs::write(&first, original).await.unwrap();
    assert_eq!(PiExplorer.list_subagents(&parent).await.len(), 2);
    #[cfg(unix)]
    {
        let directory = first.parent().unwrap();
        let moved = directory.with_file_name("saved");
        tokio::fs::rename(directory, &moved).await.unwrap();
        tokio::fs::symlink(&moved, directory).await.unwrap();
        assert_eq!(
            PiExplorer.list_subagents(&parent).await,
            std::slice::from_ref(&second)
        );
        assert_eq!(find_session_file_by_id(roots, "one").await, None);
        tokio::fs::remove_file(directory).await.unwrap();
        tokio::fs::rename(moved, directory).await.unwrap();
        let saved = first.with_extension("saved");
        tokio::fs::rename(&first, &saved).await.unwrap();
        tokio::fs::symlink(&saved, &first).await.unwrap();
        assert!(PiExplorer.list_subagents(&parent).await.is_empty());
        assert_eq!(find_session_file_by_id(roots, "two").await, None);
        tokio::fs::remove_file(&first).await.unwrap();
        tokio::fs::rename(saved, &first).await.unwrap();
        assert_eq!(PiExplorer.list_subagents(&parent).await.len(), 2);
    }
    assert_eq!(find_session_file_by_id(roots, "log").await, None);
    let logs = store_pages(roots.to_vec())
        .collect(AgentKind::Pi, is_jsonl)
        .await;
    assert_eq!(logs.len(), 3);
    assert!(!is_worker_path(&parent));
    assert!(is_worker_path(&first));
    let nested_files: Vec<_> = logs
        .iter()
        .filter(|log| matches!(&log.source, SessionSource::File(path) if is_worker_path(path)))
        .cloned()
        .collect();
    let root_file = parent.clone();
    tokio::task::spawn_blocking(move || {
        let parent_bytes = std::fs::metadata(&root_file).unwrap().len();
        assert!(
            children::verify_tree(root_file.clone(), nested_files.clone(), parent_bytes).is_empty()
        );
        assert_eq!(
            children::verify_tree(root_file, nested_files, u64::MAX).len(),
            2
        );
    })
    .await
    .unwrap();
    let log = logs
        .iter()
        .find(|log| matches!(&log.source, SessionSource::File(path) if path == &first))
        .unwrap();
    let before = crate::discovery::session_log_read(log).await.unwrap();
    assert_eq!(before.metadata.session_id.as_deref(), Some("one"));
    tokio::fs::rename(&first, first.with_extension("old"))
        .await
        .unwrap();
    save(&first, "other", &second).await;
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        std::slice::from_ref(&second)
    );
    save(&first, "new", &parent).await;
    let after = crate::discovery::session_log_read(log).await.unwrap();
    assert_ne!(before.stat, after.stat);
    assert_eq!(after.metadata.session_id.as_deref(), Some("new"));
    assert!(find_session_file_by_id(roots, "one").await.is_none());
    assert_eq!(
        PiExplorer.locate_subagent(&parent, "new").await,
        Some(first.clone())
    );
    save(&second, "two", &first).await;
    assert!(PiExplorer.locate_subagent(&parent, "two").await.is_none());
    assert_eq!(find_session_file_by_id(roots, "two").await, None);
    let nested = first
        .with_extension("")
        .join("run")
        .join("run-0")
        .join("session.jsonl");
    let mut child_header = header("new");
    child_header["parentSession"] = json!(parent);
    let mut nested_result = result(&nested);
    nested_result["id"] = json!("nested-result");
    nested_result["parentId"] = json!("nested-launch");
    write_rows(
        &first,
        &[child_header, call("nested-launch"), nested_result],
    )
    .await;
    save(&nested, "grandchild", &first).await;
    assert!(is_worker_path(&nested));
    assert_eq!(
        find_session_file_by_id(roots, "grandchild").await,
        Some(nested.clone())
    );
    assert_eq!(
        PiExplorer.locate_subagent(&first, "grandchild").await,
        Some(nested.clone())
    );
    assert!(
        PiExplorer
            .locate_subagent(&parent, "grandchild")
            .await
            .is_none()
    );
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        [nested, first.clone()]
    );
    write_rows(&parent, &[header("parent")]).await;
    assert_eq!(find_session_file_by_id(roots, "new").await, None);
    assert_eq!(find_session_file_by_id(roots, "grandchild").await, None);
    write_rows(&parent, &[header("parent"), call("launch"), result(&first)]).await;
    tokio::fs::OpenOptions::new()
        .write(true)
        .open(&first)
        .await
        .unwrap()
        .set_len(16 * 1024 * 1024 + 1)
        .await
        .unwrap();
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    tokio::fs::write(&first, "{\"type\":\"session\"")
        .await
        .unwrap();
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
}

#[tokio::test]
async fn parallel_workers_use_their_own_run_and_exact_saved_path() {
    use serde_json::json;
    let home = TempDir::new().unwrap();
    let parent = pi_sessions_dir(home.path())
        .join("--work--")
        .join("time_parent.jsonl");
    let root = parent.with_extension("");
    let first = root.join("alpha").join("run-0").join("session.jsonl");
    let second = root.join("beta").join("run-0").join("session.jsonl");
    let header =
        |id: &str| json!({"type":"session","version":3,"id":id,"timestamp":"2026-01-01T00:00:00Z"});
    for (id, path) in [("one", &first), ("two", &second)] {
        let mut child = header(id);
        child["parentSession"] = json!(parent);
        write_rows(path,
        &[
            child,
            json!({"type":"message","id":"owned","parentId":null,"timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":"task"}}),
        ],).await;
    }
    let mut rows = [
        header("parent"),
        json!({"type":"message","id":"launch","parentId":null,"message":{"role":"assistant","content":[{"type":"toolCall","name":"subagent","id":"call","arguments":{}}]}}),
        json!({"type":"message","id":"result","parentId":"launch","message":{"role":"toolResult","toolName":"subagent","toolCallId":"call","details":{"mode":"single","runId":"batch","results":[
            {"runId":"alpha","index":0,"sessionFile":first},
            {"runId":"beta","index":0,"sessionFile":second}
        ]}}}),
    ];
    write_rows(&parent, &rows).await;
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        [first.clone(), second.clone()]
    );

    rows[2]["message"]["isError"] = json!(true);
    write_rows(&parent, &rows).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    rows[2]["message"]["isError"] = json!(false);
    let mut conflict = rows.clone();
    conflict[2]["message"]["details"]["results"].as_array_mut().unwrap().push(
        json!({"runId":"alpha","index":1,"sessionFile":home.path().join("other/alpha/run-0/session.jsonl")})
    );
    write_rows(&parent, &conflict).await;
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        std::slice::from_ref(&second)
    );
    let mut waited = rows.to_vec();
    let results = waited[2]["message"]["details"]["results"].take();
    waited[2]["message"]["details"] =
        json!({"asyncId":"batch","results":[{"runId":"alpha"},{"runId":"beta"}]});
    waited.extend([
        json!({"type":"message","id":"wait","parentId":"result","message":{"role":"assistant","content":[{"type":"toolCall","id":"collect","name":"subagent_wait"}]}}),
        json!({"type":"message","id":"done","parentId":"wait","message":{"role":"toolResult","toolName":"subagent_wait","toolCallId":"collect","details":{"completions":[{"runId":"batch","results":results}]}}}),
    ]);
    write_rows(&parent, &waited).await;
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        [first.clone(), second]
    );
    for index in [2, 4] {
        let mut mixed = waited.clone();
        let call = &waited[index]["message"]["toolCallId"];
        let previous = &waited[index]["parentId"];
        mixed[index]["parentId"] = json!("interleaved");
        mixed.insert(
            index,
            json!({"type":"message","id":"interleaved","parentId":previous,
            "message":{"role":"toolResult","toolName":"read","toolCallId":call}}),
        );
        write_rows(&parent, &mixed).await;
        assert!(PiExplorer.list_subagents(&parent).await.is_empty());
        mixed[index]["message"]["toolCallId"] = json!("other");
        mixed[index - 1]["message"]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"toolCall","name":"read","id":"other"}));
        write_rows(&parent, &mixed).await;
        assert_eq!(PiExplorer.list_subagents(&parent).await.len(), 2);
        waited[index]["message"]["isError"] = json!(true);
        write_rows(&parent, &waited).await;
        assert!(PiExplorer.list_subagents(&parent).await.is_empty());
        waited[index]["message"]["isError"] = json!(false);
    }
    waited[4]["message"]["details"]["completions"][0]["runId"] = json!("wrong-batch");
    write_rows(&parent, &waited).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());

    rows[2]["message"]["details"]["results"][0]["sessionFile"] = json!(
        home.path()
            .join("elsewhere")
            .join("alpha")
            .join("run-0")
            .join("session.jsonl")
    );
    rows[2]["message"]["details"]["results"][1]["runId"] = json!("alpha");
    write_rows(&parent, &rows).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());

    rows[2]["message"]["details"] = json!({"mode":"parallel","runId":"batch","results":[
        {"runId":"alpha","index":0,"sessionFile":first}
    ]});
    write_rows(&parent, &rows).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
}

#[tokio::test]
async fn nested_launch_must_belong_to_an_owned_branch() {
    use serde_json::json;
    let home = TempDir::new().unwrap();
    let parent = pi_sessions_dir(home.path())
        .join("--work--")
        .join("time_parent.jsonl");
    let fork = parent
        .with_extension("")
        .join("forks")
        .join("run")
        .join("time_child.jsonl");
    let nested = fork
        .with_extension("")
        .join("nested")
        .join("run-0")
        .join("session.jsonl");
    let call = |id: &str, previous: Option<&str>, ts: i64| {
        json!({"type":"message","id":id,"parentId":previous,"timestamp":ts,
        "message":{"role":"assistant","content":[{"type":"toolCall","id":"same","name":"subagent"}]}})
    };
    let result = |id: &str, previous: &str, run: &str, file: &Path, ts: i64| {
        json!({"type":"message","id":id,"parentId":previous,"timestamp":ts,
        "message":{"role":"toolResult","toolName":"subagent","toolCallId":"same","details":{"runId":run,"results":[{"sessionFile":file}]}}})
    };
    let copied = call("copied", None, 1);
    let copied_result = result("old", "copied", "nested", &nested, 2);
    write_rows(
        &parent,
        &[
            json!({"type":"session","version":3,"id":"parent","timestamp":0}),
            copied.clone(),
            copied_result.clone(),
            call("launch", Some("old"), 3),
            result("answer", "launch", "run", &fork, 8),
        ],
    )
    .await;
    let mut rows = vec![
        json!({"type":"session","version":3,"id":"child","parentSession":parent,"timestamp":4}),
        copied,
        copied_result,
        json!({"type":"message","id":"owned","parentId":"old","timestamp":5,"message":{"role":"user"}}),
    ];
    write_rows(&fork, &rows).await;
    write_rows(&nested,
    &[
        json!({"type":"session","version":3,"id":"grandchild","parentSession":fork,"timestamp":7}),
        json!({"type":"message","id":"work","parentId":null,"timestamp":8,"message":{"role":"user"}}),
    ],).await;
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        std::slice::from_ref(&fork)
    );
    rows.extend([
        call("inner", Some("owned"), 6),
        call("sibling", Some("owned"), 6),
        result("done", "inner", "nested", &nested, 9),
    ]);
    write_rows(&fork, &rows).await;
    assert_eq!(PiExplorer.list_subagents(&parent).await, [fork, nested]);
}

#[tokio::test]
async fn delegated_forks_require_a_matching_launch_and_complete_ancestry() {
    use serde_json::json;
    let home = TempDir::new().unwrap();
    let parent = pi_sessions_dir(home.path())
        .join("--work--")
        .join("time_parent.jsonl");
    let path = parent
        .with_extension("")
        .join("forks")
        .join("run")
        .join("time_child.jsonl");
    let prompt = json!({"type":"message","id":"user","parentId":null,"timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":"original"}});
    let copied = json!({"type":"session","id":"child","version":3,"parentSession":parent,"timestamp":"2026-01-01T00:00:03Z"});
    let owned = json!({"type":"message","id":"owned","parentId":"user","timestamp":"2026-01-01T00:00:04Z","message":{"role":"user","content":"task"}});
    write_rows(&path, &[copied.clone(), prompt.clone(), owned.clone()]).await;
    let mut rows = vec![
        json!({"type":"session","version":3,"id":"parent","timestamp":"2026-01-01T00:00:00Z"}),
        prompt.clone(),
    ];
    write_rows(&parent, &rows).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    let roots = [pi_sessions_dir(home.path())];
    assert_eq!(find_session_file_by_id(&roots, "child").await, None);
    rows.extend([
        json!({"type":"message","id":"launch","parentId":"user","message":{"role":"assistant","content":[{"type":"toolCall","id":"call","name":"subagent"}]}}),
        json!({"type":"message","id":"result","parentId":"launch","message":{"role":"toolResult","toolName":"subagent","toolCallId":"call","details":{"asyncId":"run"}}}),
        json!({"type":"message","id":"wait","parentId":"result","message":{"role":"assistant","content":[{"type":"toolCall","id":"collect","name":"subagent_wait"}]}}),
        json!({"type":"message","id":"done","parentId":"wait","message":{"role":"toolResult","toolName":"subagent_wait","toolCallId":"collect","details":{"completions":[{"runId":"run","results":[{"sessionFile":path}]}]}}}),
    ]);
    write_rows(&parent, &rows).await;
    assert_eq!(
        find_session_file_by_id(&roots, "child").await,
        Some(path.clone())
    );
    let forged = path.with_file_name("time_forged.jsonl");
    tokio::fs::copy(&path, &forged).await.unwrap();
    crate::discovery::set_file_mtime(&path, 1_800_000_000);
    crate::discovery::set_file_mtime(&forged, 1_800_000_001);
    assert_eq!(
        find_session_file_by_id(&roots, "child").await,
        Some(path.clone())
    );
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        std::slice::from_ref(&path)
    );
    let mut rewritten = prompt;
    rewritten["message"]["content"] = json!("rewritten");
    let mut child = vec![copied, rewritten, owned];
    for id in ["left", "right"] {
        child.push(json!({"type":"message","id":id,"parentId":"owned","timestamp":"2026-01-01T00:00:05Z","message":{"role":"user","content":id}}));
    }
    write_rows(&path, &child).await;
    assert_eq!(
        find_session_file_by_id(&roots, "child").await,
        Some(path.clone())
    );
    for (index, field, value) in [
        (4, "parentId", "user"),
        (1, "type", "usage"),
        (1, "timestamp", "2026-01-01T00:00:04Z"),
    ] {
        let mut invalid = child.clone();
        invalid[index][field] = json!(value);
        write_rows(&path, &invalid).await;
        assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    }
    write_rows(&path, &child).await;
    let mut sibling = rows[2].clone();
    sibling["id"] = json!("sibling");
    rows.push(sibling);
    rows.push(json!({"type":"message","id":"other","parentId":"sibling","message":{"role":"toolResult","toolName":"subagent","toolCallId":"call","details":{"runId":"other"}}}));
    write_rows(&parent, &rows).await;
    assert_eq!(
        PiExplorer.list_subagents(&parent).await,
        std::slice::from_ref(&path)
    );
    for (index, field, value) in [(4, "parentId", "sibling"), (7, "parentId", "launch")] {
        let mut invalid = rows.clone();
        invalid[index][field] = json!(value);
        write_rows(&parent, &invalid).await;
        assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    }
    rows[7]["message"]["details"] = json!({"runId":"other","results":[{"sessionFile":path}]});
    write_rows(&parent, &rows).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    rows[7]["message"]["details"] = json!({"runId":"run"});
    write_rows(&parent, &rows).await;
    assert!(PiExplorer.list_subagents(&parent).await.is_empty());
    assert_eq!(find_session_file_by_id(&roots, "child").await, None);
}

#[test]
fn session_roots_include_the_default_and_distinct_overrides() {
    let dir = TempDir::new().unwrap();
    let home = dir.path();
    let legacy = home.join("legacy");
    let current = home.join("current");
    assert_eq!(
        session_roots_in(home, Some(&legacy), Some(&current)),
        [
            pi_sessions_dir(home),
            legacy.join("sessions"),
            current.join("sessions")
        ]
    );
    assert_eq!(
        session_roots_in(home, Some(&legacy), Some(&legacy)).len(),
        2
    );
}

/// OMP reads `PI_CODING_AGENT_DIR` too. When one variable points both
/// explorers at the OMP tree, Pi must yield nothing: its reader cannot
/// parse an OMP journal, and the OMP explorer owns those files.
#[tokio::test]
#[serial_test::serial]
async fn a_coding_agent_dir_inside_the_omp_root_yields_no_pi_dirs() {
    let home = TempDir::new().unwrap();
    let omp_agent = home.path().join(".omp").join("agent");
    tokio::fs::create_dir_all(omp_agent.join("sessions").join("--Users-test--"))
        .await
        .unwrap();
    let prev_home = std::env::var_os("HOME");
    let prev_override = std::env::var_os("PI_CODING_AGENT_DIR");
    // SAFETY: serialised via `serial_test::serial`; no other test thread
    // can observe the partial env state.
    unsafe {
        std::env::set_var("HOME", home.path());
        std::env::set_var("PI_CODING_AGENT_DIR", &omp_agent);
    }

    let dirs = log_dirs_in(home.path()).await;

    // SAFETY: restore the environment within the serialised section.
    unsafe {
        match prev_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        match prev_override {
            Some(value) => std::env::set_var("PI_CODING_AGENT_DIR", value),
            None => std::env::remove_var("PI_CODING_AGENT_DIR"),
        }
    }

    assert!(dirs.is_empty(), "Pi must not claim the OMP tree: {dirs:?}");
}

#[tokio::test]
async fn test_log_dirs_finds_subdirs() {
    let home = TempDir::new().unwrap();
    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test-projects-foo--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();

    let dirs = log_dirs_in(home.path()).await;
    assert_eq!(dirs, vec![project_dir]);
}

#[tokio::test]
async fn test_log_dirs_graceful_when_missing() {
    let home = TempDir::new().unwrap();
    let dirs = log_dirs_in(home.path()).await;
    assert!(dirs.is_empty());
}

#[tokio::test]
async fn test_discover_recent_finds_jsonl_files() {
    let home = TempDir::new().unwrap();
    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();

    let session_file =
        project_dir.join("2026-05-26T01-02-03-000Z_019e61cd-aaaa-bbbb-cccc-dddddddddddd.jsonl");
    tokio::fs::write(
        &session_file,
        r#"{"type":"session","cwd":"/Users/test","version":3}"#,
    )
    .await
    .unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;

    let dirs = log_dirs_in(home.path()).await;
    let results = recent_files_with_exts(&dirs, now, 86_400, &["jsonl"]).await;
    assert_eq!(results.len(), 1);
    assert_eq!(results[0].path, session_file);
}

#[tokio::test]
async fn test_find_session_file_by_uuid_suffix() {
    let home = TempDir::new().unwrap();
    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();

    let uuid = "019e61cd-aaaa-bbbb-cccc-dddddddddddd";
    let session_file = project_dir.join(format!("2026-05-26T01-02-03-000Z_{uuid}.jsonl"));
    tokio::fs::write(&session_file, r#"{"type":"session","cwd":"/Users/test"}"#)
        .await
        .unwrap();

    let found = find_session_file_by_id(&[sessions], uuid).await;
    assert_eq!(found, Some(session_file));
}

#[tokio::test]
async fn test_find_session_file_returns_none_when_missing() {
    let home = TempDir::new().unwrap();
    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();

    let found = find_session_file_by_id(&[sessions], "nonexistent-uuid").await;
    assert!(found.is_none());
}

#[tokio::test]
async fn test_find_session_file_does_not_match_dash_separator() {
    let home = TempDir::new().unwrap();
    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();

    let uuid = "019e61cd-aaaa-bbbb-cccc-dddddddddddd";
    let dash_file = project_dir.join(format!("2026-05-26T01-02-03-000Z-{uuid}.jsonl"));
    tokio::fs::write(&dash_file, r#"{"type":"session","cwd":"/Users/test"}"#)
        .await
        .unwrap();

    let found = find_session_file_by_id(&[sessions], uuid).await;
    assert!(found.is_none());
}

#[tokio::test]
async fn test_session_title_returns_first_user_message() {
    let home = TempDir::new().unwrap();
    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();

    let uuid = "019e61cd-aaaa-bbbb-cccc-dddddddddddd";
    let session_file = project_dir.join(format!("2026-05-26T01-02-03-000Z_{uuid}.jsonl"));
    tokio::fs::write(
            &session_file,
            r#"{"type":"session","cwd":"/Users/test","version":3}
{"type":"message","message":{"role":"user","content":[{"type":"text","text":"fix the login bug"}]}}
{"type":"message","message":{"role":"assistant","content":[{"type":"text","text":"I'll look into that."}]}}"#,
        )
        .await
        .unwrap();

    let path = find_session_file_by_id(&[sessions], uuid).await.unwrap();
    let metadata = scanner::parse_session_metadata(&path).await;
    assert_eq!(metadata.title, Some("fix the login bug".to_string()));
}

#[tokio::test]
async fn point_lookup_prefers_the_newer_exact_id_across_stores() {
    let home = TempDir::new().unwrap();
    let roots = [
        pi_sessions_dir(home.path()),
        home.path().join("alternate/sessions"),
    ];
    let id = "019e61cd-aaaa-bbbb-cccc-dddddddddddd";
    let (roots, newer) = tokio::task::spawn_blocking(move || {
        let create_session = |root: &Path, updated_at| {
            let workspace = root.join("--Users-test--");
            std::fs::create_dir_all(&workspace).unwrap();
            let path = workspace.join(format!("2026-05-26T01-02-03-000Z_{id}.jsonl"));
            std::fs::write(&path, "{}").unwrap();
            crate::discovery::set_file_mtime(&path, updated_at);
            path
        };
        create_session(&roots[0], 1_800_000_000);
        let newer = create_session(&roots[1], 1_800_000_001);
        (roots, newer)
    })
    .await
    .unwrap();
    assert_eq!(find_session_file_by_id(&roots, id).await, Some(newer));
}

#[tokio::test]
async fn test_recover_session_id_from_path_extracts_uuid_suffix() {
    let path = Path::new(
        "/Users/foo/.pi/agent/sessions/--Users-foo-bar--/2026-05-26T01-02-03-000Z_019e61cd-aaaa-bbbb-cccc-dddddddddddd.jsonl",
    );
    assert_eq!(
        PiExplorer.recover_session_id_from_path(path),
        Some("019e61cd-aaaa-bbbb-cccc-dddddddddddd".to_string())
    );
}

#[tokio::test]
async fn test_recover_session_id_returns_none_for_filename_without_underscore() {
    // The Pi filename contract is `{timestamp}_{uuid}.jsonl`. A stem with
    // no underscore is malformed for Pi — return `None` rather than
    // promoting the whole stem to a session id.
    let path = Path::new("/Users/foo/.pi/agent/sessions/--proj--/orphan.jsonl");
    assert_eq!(PiExplorer.recover_session_id_from_path(path), None);
}

#[tokio::test]
async fn test_recover_session_id_returns_none_when_uuid_part_empty() {
    let path = Path::new("/Users/foo/.pi/agent/sessions/--proj--/timestamp_.jsonl");
    assert_eq!(PiExplorer.recover_session_id_from_path(path), None);
}

#[tokio::test]
async fn test_owns_path_matches_pi_session_path() {
    // Mirror the production normalisation in `agents::normalize_for_matching`:
    // backslashes → forward slashes, then lowercase. `Path::join` produces
    // backslashes on Windows, so the `\\` → `/` step is load-bearing for
    // cross-platform tests.
    let path = sample_log_path(Path::new("/Users/foo"));
    let path_lower = path
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    assert!(PiExplorer.owns_path(&path_lower));
}

#[tokio::test]
async fn test_owns_path_rejects_unrelated_path() {
    assert!(!PiExplorer.owns_path("/users/foo/.claude/projects/repo/session.jsonl"));
}

#[tokio::test]
async fn test_surface_paths_only_populates_cli() {
    let home = TempDir::new().unwrap();
    let sp = PiExplorer.surface_paths(home.path());
    assert_eq!(sp.cli, vec![pi_sessions_dir(home.path())]);
    assert!(sp.ide_desktop.is_empty());
    assert!(sp.mirror.is_empty());
}

/// End-to-end title extraction: a Pi-shaped JSONL is parsed by the
/// shared scanner and the title comes back tagged as `FirstMessage`. Pi is
/// a `Scan`-kind agent with no durable title index, so this transcript
/// metadata path is how every Pi session's title is resolved at ingest.
#[tokio::test]
async fn test_parse_session_metadata_tags_pi_title_as_first_message() {
    let home = TempDir::new().unwrap();
    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();

    let uuid = "019e61cd-aaaa-bbbb-cccc-dddddddddddd";
    let session_file = project_dir.join(format!("2026-05-26T01-02-03-000Z_{uuid}.jsonl"));
    tokio::fs::write(
            &session_file,
            r#"{"type":"session","cwd":"/Users/test","version":3}
{"type":"message","message":{"role":"user","content":[{"type":"text","text":"deploy the staging build"}]}}"#,
        )
        .await
        .unwrap();

    let metadata = scanner::parse_session_metadata(&session_file).await;
    assert_eq!(metadata.title.as_deref(), Some("deploy the staging build"));
    assert_eq!(metadata.title_source, Some(TitleSource::FirstMessage));
}

/// `discover_recent` must tag every returned `SessionLog` with
/// `AgentKind::Pi`; the rest of the pipeline (scanner, upload, surface
/// classification) keys off that field. Drives the real `PiExplorer.
/// discover_recent` end-to-end with HOME redirected at a tempdir.
///
/// Serialised because it mutates the `HOME` env var.
#[tokio::test]
#[serial_test::serial]
async fn test_discover_recent_tags_session_logs_as_pi() {
    let home = TempDir::new().unwrap();
    let prev_home = std::env::var_os("HOME");
    // SAFETY: serialised via `serial_test::serial`; no other test thread
    // can observe the partial env state.
    unsafe {
        std::env::set_var("HOME", home.path());
    }

    let sessions = pi_sessions_dir(home.path());
    let project_dir = sessions.join("--Users-test--");
    tokio::fs::create_dir_all(&project_dir).await.unwrap();
    let session_file =
        project_dir.join("2026-05-26T01-02-03-000Z_019e61cd-aaaa-bbbb-cccc-dddddddddddd.jsonl");
    tokio::fs::write(
        &session_file,
        r#"{"type":"session","cwd":"/Users/test","version":3}"#,
    )
    .await
    .unwrap();

    let now = std::time::SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_secs() as i64;
    let logs = PiExplorer.discover_recent(now, 86_400).await;

    // SAFETY: restore HOME within the serialised section.
    unsafe {
        match prev_home {
            Some(h) => std::env::set_var("HOME", h),
            None => std::env::remove_var("HOME"),
        }
    }

    assert_eq!(logs.len(), 1, "expected exactly one discovered Pi log");
    assert_eq!(logs[0].agent_type, AgentKind::Pi);
    match &logs[0].source {
        SessionSource::File(p) => assert_eq!(p, &session_file),
        SessionSource::Inline { .. } => panic!("expected File source for Pi"),
        SessionSource::ProviderDb { .. } => panic!("expected File source for Pi"),
    }
}
