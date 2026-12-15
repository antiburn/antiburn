#![cfg(all(any(unix, windows), feature = "cloud"))]

use antiburn_cloud_capture::{
    Candidate, Error, Limits, ProjectSelection, reopen_pi, routing::RepositoryActionTarget,
};
use serde_json::{Value, json};
use std::fs;
use std::path::{Path, PathBuf};

const FETCH: &str = "git@github.com:example/project.git";
const REMOTES: &str = concat!(
    "upstream\thttps://github.com/other/project.git (fetch)\n",
    "local\t/synthetic/other checkout (fetch)\n",
    "origin\tgit@github.com:example/project.git (fetch)\n",
    "origin\tgit@github.com:personal/project.git (push)\n",
    "upstream\thttps://github.com/other/project.git (push)\n",
);

struct Journal {
    _directory: tempfile::TempDir,
    path: PathBuf,
    cwd: PathBuf,
    entries: Vec<Value>,
}

impl Journal {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        #[cfg(windows)]
        let root = Path::new(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
        let cwd = root.join("checkout");
        fs::create_dir(&cwd).unwrap();
        Self {
            _directory: directory,
            path: root.join("2026-01-01T00-00-00-000Z_session.jsonl"),
            entries: vec![json!({
                "type": "session", "id": "session", "version": 3,
                "timestamp": "2026-01-01T00:00:00Z", "cwd": cwd
            })],
            cwd,
        }
    }

    fn message(&mut self, message: Value) {
        let id = self.entries.len().to_string();
        let parent_id = if self.entries.len() == 1 {
            Value::Null
        } else {
            self.entries.last().unwrap()["id"].clone()
        };
        self.entries.push(json!({
            "type": "message", "id": id, "parentId": parent_id,
            "timestamp": "2026-01-01T00:00:01Z", "message": message
        }));
    }

    fn calls(&mut self, calls: Vec<Value>) {
        self.message(json!({ "role": "assistant", "content": calls }));
    }

    fn calls_with_cwd(&mut self, calls: Vec<Value>) {
        self.calls(calls);
        self.entries.last_mut().unwrap()["cwd"] = json!(self.cwd);
    }

    fn result(&mut self, name: &str, id: &str, success: bool, text: &str, details: Value) {
        self.message(json!({
            "role": "toolResult", "toolName": name, "toolCallId": id, "isError": !success,
            "content": [{"type": "text", "text": text}], "details": details
        }));
    }

    fn write(&self) -> Candidate {
        let lines = self
            .entries
            .iter()
            .map(|entry| format!("{entry}\n"))
            .collect::<String>();
        fs::write(&self.path, &lines).unwrap();
        reopen_pi(&self.path, "session", &Limits::default())
            .unwrap()
            .in_source_scope("test-scope")
            .unwrap()
    }

    fn remotes(&mut self, id: &str, output: &str) {
        self.calls_with_cwd(vec![bash(id, "git remote -v")]);
        self.result("bash", id, true, output, json!({}));
    }
}

fn call(name: &str, id: &str, args: Value) -> Value {
    json!({ "type": "toolCall", "name": name, "id": id, "arguments": args })
}

fn bash(id: &str, command: &str) -> Value {
    call("bash", id, json!({ "command": command }))
}

#[test]
fn records_origin_for_deleted_checkout_without_changing_source_or_identity() {
    let mut journal = Journal::new();
    journal.remotes("remote:1", REMOTES);
    let candidate = journal.write();
    let exact_bytes = fs::read(&journal.path).unwrap();
    let first = candidate
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    let origin = first.git_origin.as_ref().unwrap();
    assert_eq!(origin.fetch_url, FETCH);
    assert_eq!(origin.tool.call_entry_id, "1");
    assert_eq!(origin.tool.call_id, "remote:1");
    assert_eq!(origin.tool.result_entry_id, "2");
    assert_eq!(first.recorded_cwd, journal.cwd);
    let file = fs::File::open(&journal.path).unwrap();
    assert_eq!(
        first.file_generation,
        antiburn_cloud_capture::file_generation_key_from_handles(&[&file]).unwrap()
    );
    drop(file);
    fs::remove_dir(&journal.cwd).unwrap();
    let recovered = reopen_pi(&journal.path, "session", &Limits::default())
        .unwrap()
        .in_source_scope("test-scope")
        .unwrap();
    assert_eq!(recovered.source_id(), candidate.source_id());
    assert_eq!(recovered.native_session_id(), "session");
    assert_eq!(
        recovered.routing_evidence(&Limits::default()).unwrap(),
        Some(first.clone())
    );
    assert_eq!(fs::read(&journal.path).unwrap(), exact_bytes);
    journal.message(json!({"role": "user", "content": "Another turn"}));
    let changed = journal
        .write()
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(changed.git_origin, first.git_origin);
    assert_ne!(changed.file_generation, first.file_generation);
}

#[test]
fn rejects_duplicate_missing_and_conflicting_origin_outputs() {
    for (second, details) in [
        (format!("{REMOTES}origin\t{FETCH} (fetch)\n"), json!({})),
        (
            "upstream\thttps://github.com/example/project.git (fetch)\n".into(),
            json!({}),
        ),
        (
            "origin\thttps://github.com/other/project.git (fetch)\n".into(),
            json!({}),
        ),
        (
            REMOTES.into(),
            json!({"truncation": {"truncated": true}, "fullOutputPath": "/synthetic/output"}),
        ),
        (
            "origin\thttps://secret@example.test/owner/repo.git (fetch)\n".into(),
            json!({}),
        ),
    ] {
        let mut journal = Journal::new();
        journal.remotes("first", REMOTES);
        journal.calls_with_cwd(vec![bash("second", "git remote -v")]);
        journal.result("bash", "second", true, &second, details);
        let evidence = journal
            .write()
            .routing_evidence(&Limits::default())
            .unwrap()
            .unwrap();
        assert_eq!(evidence.git_origin, None);
    }
}

#[test]
fn text_fetch_aliases_and_unproved_results_do_not_route() {
    let mut journal = Journal::new();
    journal.message(json!({
        "role": "user",
        "content": format!("Git config: {REMOTES} See https://github.com/example/project/pull/42")
    }));
    journal.message(json!({
        "role": "bashExecution", "command": "git remote -v", "output": REMOTES,
        "exitCode": 0, "cancelled": false, "truncated": false
    }));
    journal.calls(vec![
        bash("override", "git -C /another remote -v"),
        bash("compound", "git remote -v; true"),
        bash("redirect", "echo 'git remote -v'"),
        bash("fetch-name", "git fetch upstream"),
        bash("failed", "git remote -v"),
        bash("different-tool", "git remote -v"),
        bash("missing-status", "git remote -v"),
        call(
            "bash",
            "changed-cwd",
            json!({"command": "git remote -v", "cwd": "/another"}),
        ),
        call("read", "package", json!({"path": "package.json"})),
    ]);
    for id in [
        "override",
        "compound",
        "redirect",
        "fetch-name",
        "changed-cwd",
    ] {
        journal.result("bash", id, true, REMOTES, Value::Null);
    }
    journal.result("bash", "failed", false, REMOTES, Value::Null);
    journal.result("read", "different-tool", true, REMOTES, Value::Null);
    journal.message(json!({
        "role": "toolResult", "toolName": "bash", "toolCallId": "missing-status",
        "content": [{"type": "text", "text": REMOTES}]
    }));
    journal.result(
        "read",
        "package",
        true,
        r#"{"repository":"git@github.com:example/project.git"}"#,
        Value::Null,
    );
    journal.result("bash", "no-call", true, REMOTES, Value::Null);
    let evidence = journal
        .write()
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(evidence.git_origin, None);
    assert!(evidence.repository_actions.is_empty());
    assert!(evidence.successful_writes.is_empty());
}

#[test]
fn explicit_fetch_is_a_repository_action_without_checkout_origin_proof() {
    let mut journal = Journal::new();
    let url = "https://github.com/example/project.git";
    journal.calls(vec![bash("fetch", &format!("git fetch {url}"))]);
    journal.result(
        "bash",
        "fetch",
        true,
        "From https://github.com/example/project",
        json!({}),
    );
    let evidence = journal
        .write()
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(evidence.git_origin, None);
    assert!(matches!(
        evidence.repository_actions.as_slice(),
        [RepositoryActionTarget::GitFetch { url: actual, tool }]
            if actual == url && tool.call_id == "fetch"
    ));
}

#[test]
fn explicit_pull_request_requires_the_same_url_in_the_result() {
    let mut journal = Journal::new();
    let url = "https://github.com/pull/project/pull/42";
    journal.calls(vec![
        bash("match", &format!("gh pr view {url} --json url")),
        bash("different", &format!("gh pr view {url} --json url")),
        bash("query", &format!("gh pr view {url}?foo=bar --json url")),
        bash("number", "gh pr view 42 --json url"),
    ]);
    let output = json!({"url": url}).to_string();
    for id in ["match", "query", "number"] {
        journal.result("bash", id, true, &output, Value::Null);
    }
    let different = json!({"url": "https://github.com/example/other/pull/42"}).to_string();
    journal.result("bash", "different", true, &different, Value::Null);
    let evidence = journal
        .write()
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(evidence.git_origin, None);
    assert!(matches!(
        evidence.repository_actions.as_slice(),
        [RepositoryActionTarget::PullRequest { url: actual, tool }]
            if actual == url && tool.call_id == "match"
    ));
    assert_eq!(
        evidence.repository_actions[0].repository_url(),
        "https://github.com/pull/project"
    );
}

#[test]
fn write_and_edit_require_an_exact_success_and_keep_consent_separate() {
    let mut journal = Journal::new();
    let other = journal.cwd.parent().unwrap().join("other");
    fs::create_dir(&other).unwrap();
    let absolute = other.join("edited.rs");
    journal.calls_with_cwd(vec![
        call(
            "write",
            "write",
            json!({"path": "./src/lib.rs", "content": "é😀"}),
        ),
        call(
            "edit",
            "edit",
            json!({"path": absolute, "edits": [{"oldText": "a", "newText": "b"}]}),
        ),
        call(
            "write",
            "escape",
            json!({"path": "../escape.rs", "content": "a"}),
        ),
        call(
            "write",
            "rooted-write",
            json!({"path": ".//child/write.rs", "content": "a"}),
        ),
        call(
            "edit",
            "rooted-edit",
            json!({"path": ".//child/edit.rs", "edits": [{"oldText": "a", "newText": "b"}]}),
        ),
        call(
            "write",
            "home",
            json!({"path": "~/home.rs", "content": "a"}),
        ),
        call(
            "write",
            "wrong-path",
            json!({"path": "other.rs", "content": "a"}),
        ),
        call(
            "write",
            "failed",
            json!({"path": "failed.rs", "content": "a"}),
        ),
    ]);
    journal.result(
        "write",
        "write",
        true,
        "Successfully wrote 3 bytes to ./src/lib.rs",
        Value::Null,
    );
    journal.result(
        "edit",
        "edit",
        true,
        &format!(
            "Successfully replaced 1 block(s) in {}.",
            absolute.display()
        ),
        json!({"diff": "synthetic"}),
    );
    journal.result(
        "write",
        "escape",
        true,
        "Successfully wrote 1 bytes to ../escape.rs",
        Value::Null,
    );
    journal.result(
        "write",
        "rooted-write",
        true,
        "Successfully wrote 1 bytes to .//child/write.rs",
        Value::Null,
    );
    journal.result(
        "edit",
        "rooted-edit",
        true,
        "Successfully replaced 1 block(s) in .//child/edit.rs.",
        json!({"diff": "synthetic"}),
    );
    journal.result(
        "write",
        "home",
        true,
        "Successfully wrote 1 bytes to ~/home.rs",
        Value::Null,
    );
    journal.result(
        "write",
        "wrong-path",
        true,
        "Successfully wrote 1 bytes to different.rs",
        Value::Null,
    );
    journal.result(
        "write",
        "failed",
        false,
        "Successfully wrote 1 bytes to failed.rs",
        Value::Null,
    );
    let candidate = journal.write();
    let evidence = candidate
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    let paths: Vec<&Path> = evidence
        .successful_writes
        .iter()
        .map(|write| write.path.as_path())
        .collect();
    assert_eq!(paths, [journal.cwd.join("src/lib.rs"), absolute]);
    assert!(
        ProjectSelection::new(vec![other])
            .unwrap()
            .admit(&candidate)
            .unwrap()
            .is_none()
    );
}

#[test]
fn a_header_cwd_does_not_establish_the_tool_directory() {
    let mut journal = Journal::new();
    let target = journal.cwd.join("absolute.rs");
    journal.calls(vec![
        bash("origin", "git remote -v"),
        call(
            "write",
            "relative",
            json!({"path": "relative.rs", "content": "a"}),
        ),
        call("write", "absolute", json!({"path": target, "content": "a"})),
    ]);
    journal.result("bash", "origin", true, REMOTES, json!({}));
    journal.result(
        "write",
        "relative",
        true,
        "Successfully wrote 1 bytes to relative.rs",
        Value::Null,
    );
    journal.result(
        "write",
        "absolute",
        true,
        &format!("Successfully wrote 1 bytes to {}", target.display()),
        Value::Null,
    );
    let evidence = journal
        .write()
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    assert!(evidence.git_origin.is_none());
    assert_eq!(evidence.successful_writes.len(), 1);
    assert_eq!(evidence.successful_writes[0].path, target);
}

#[cfg(windows)]
#[test]
fn windows_writes_require_a_drive_path_or_a_relative_target_with_a_matching_cwd() {
    let mut journal = Journal::new();
    journal.entries[0]["cwd"] = json!(r"c:\Work Tree");
    journal.cwd = PathBuf::from("C:/Work Tree");
    for (index, target) in [
        r".\src\file.rs",
        "d:/Other/file.rs",
        r"C:relative.rs",
        r"\rooted.rs",
        "/rooted.rs",
        r".\D:\other.rs",
        r".\\rooted.rs",
        r"\\server\share\file.rs",
        r"\\?\C:\work\file.rs",
        r"\\.\C:\work\file.rs",
        r"src\..\escape.rs",
        r"C:\work\file.rs:stream",
        r"src\CON.txt",
        r"src\name. ",
        "directory/",
    ]
    .into_iter()
    .enumerate()
    {
        let id = index.to_string();
        journal.calls_with_cwd(vec![call(
            "write",
            &id,
            json!({"path":target,"content":"a"}),
        )]);
        journal.result(
            "write",
            &id,
            true,
            &format!("Successfully wrote 1 bytes to {target}"),
            Value::Null,
        );
    }
    let evidence = journal
        .write()
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(evidence.successful_writes.len(), 2);
    let first = &evidence.successful_writes[0];
    assert_eq!(first.path, Path::new(r"C:\Work Tree\src\file.rs"));
    assert_eq!(first.recorded_target.as_deref(), Some(r".\src\file.rs"));
    assert_eq!(
        evidence.successful_writes[1].path,
        Path::new(r"D:\Other\file.rs")
    );

    journal.entries[1]["cwd"] = json!(r"C:\work tree");
    assert!(
        journal
            .write()
            .routing_evidence(&Limits::default())
            .unwrap()
            .is_none()
    );
}

#[test]
fn incomplete_or_ambiguous_journals_do_not_prove_routing() {
    let mut journal = Journal::new();
    journal.remotes("call", REMOTES);
    let limited = Limits {
        source_bytes: 100,
        ..Limits::default()
    };
    assert!(matches!(
        journal.write().routing_evidence(&limited),
        Err(Error::Limit)
    ));
    journal.entries[2]["parentId"] = json!("another-branch");
    assert_eq!(
        journal
            .write()
            .routing_evidence(&Limits::default())
            .unwrap(),
        None
    );
    journal.entries[2]["parentId"] = json!("1");
    journal.remotes("call", REMOTES);
    assert!(matches!(
        journal.write().routing_evidence(&Limits::default()),
        Err(Error::InvalidSource)
    ));
    journal.entries[0]["parentSession"] = json!("/synthetic/parent.jsonl");
    assert_eq!(
        journal
            .write()
            .routing_evidence(&Limits::default())
            .unwrap(),
        None
    );
}

#[test]
fn a_delayed_result_cannot_cross_an_assistant_batch() {
    let mut journal = Journal::new();
    journal.calls_with_cwd(vec![bash("old-call", "git remote -v")]);
    journal.calls(vec![call(
        "read",
        "new-call",
        json!({"path": "readme.txt"}),
    )]);
    journal.result("bash", "old-call", true, REMOTES, Value::Null);
    let evidence = journal
        .write()
        .routing_evidence(&Limits::default())
        .unwrap()
        .unwrap();
    assert_eq!(evidence.git_origin, None);
}
