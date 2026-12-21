use super::*;
use crate::activity::ActivityEvidence;
use crate::cursor::{discover_cursor_cli_page, reopen_cursor_cli};
use rusqlite::Connection;
use serde_json::json;
use std::fs;

const TRANSCRIPT: &[u8] = include_bytes!("../../../../../fixtures/cloud/cursor/cli-agent.jsonl");

#[cfg(unix)]
#[test]
fn unix_project_keys_accept_only_complete_spellings() {
    let cwd = "/work.dir/app.v2";
    for key in ["work.dir-app.v2", "work-dir-app-v2"] {
        assert!(project_key_matches(key, cwd).unwrap());
    }
    for key in ["work-dir-app.v2", "work.dir-app-v2", "work-dir-app-v20"] {
        assert!(!project_key_matches(key, cwd).unwrap());
    }
    assert!(!project_key_matches("work.dir-app.v2", "/work-dir/app-v2").unwrap());
}

#[cfg(unix)]
#[test]
fn unix_project_key_collision_keeps_exact_cwd_and_chat_hash() {
    let temp = tempfile::tempdir().unwrap();
    let base = temp.path().canonicalize().unwrap();
    let project = base.join("app.v2");
    let other = base.join("app-v2");
    fs::create_dir(&project).unwrap();
    fs::create_dir(&other).unwrap();
    let cwd = project.to_str().unwrap();
    let key = cwd.strip_prefix('/').unwrap().replace(['/', '.'], "-");
    let cursor = base.join(".cursor");
    let root = cursor.join("projects").join(key).join("agent-transcripts");
    let file = root.join("session/session.jsonl");
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(&file, TRANSCRIPT).unwrap();
    let chat = cursor
        .join("chats")
        .join(crate::contract::hex(&Md5::digest(cwd)))
        .join("session");
    fs::create_dir_all(&chat).unwrap();
    let write_metadata = |path: &Path| {
        let record = json!({"schemaVersion":1, "hasConversation":true, "cwd":path});
        fs::write(chat.join("meta.json"), record.to_string()).unwrap();
    };
    write_metadata(&project);
    let limits = Limits::default();
    let page = discover_cursor_cli_page(&root, None, &limits).unwrap();
    assert!(!page.partial);
    assert_eq!(page.candidates.len(), 1);
    assert_eq!(page.candidates[0].source_path(), file);
    let candidate = reopen_cursor_cli(&root, "session", &limits).unwrap();
    let evidence = candidate.project_evidence().unwrap();
    assert_eq!(evidence.project_path(), Some(project.as_path()));
    let approved = ProjectSelection::new(vec![project.clone()]).unwrap();
    let unrelated = ProjectSelection::new(vec![other.clone()]).unwrap();
    assert!(approved.matches(&evidence).unwrap());
    assert!(!unrelated.matches(&evidence).unwrap());
    assert!(reopen_cursor_cli(&file, "session", &limits).is_err());

    let mut locator = crate::SourceLocator {
        format: crate::CaptureSourceKind::CursorCliAgentJsonl,
        location: root.clone(),
        native_session_id: "session".into(),
        native_agent_id: None,
        pi_parent_ids: Vec::new(),
        source_scope_id: "test".into(),
    };
    let check = |saved: &crate::SourceLocator, path: &Path| {
        saved.check_cursor_cli_access(&limits, path, false, &|_| true)
    };
    check(&locator, &project).unwrap();
    assert!(matches!(check(&locator, &other), Err(Error::SourceChanged)));
    locator.native_agent_id = Some("agent".into());
    assert!(check(&locator, &project).is_err());
    locator.native_agent_id = None;
    locator.pi_parent_ids.push("parent".into());
    assert!(check(&locator, &project).is_err());
    locator.pi_parent_ids.clear();
    locator.location = cursor.join("projects/unrelated/agent-transcripts");
    fs::create_dir_all(&locator.location).unwrap();
    assert!(matches!(
        check(&locator, &project),
        Err(Error::SourceChanged)
    ));

    write_metadata(&other);
    assert!(candidate.project_evidence().is_err());
    assert!(matches!(
        reopen_cursor_cli(&root, "session", &limits),
        Err(Error::SourceChanged)
    ));
}

struct Child {
    _temp: tempfile::TempDir,
    root: PathBuf,
    file: PathBuf,
    chat: PathBuf,
    project: PathBuf,
}

impl Child {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        #[cfg(windows)]
        let base = crate::windows::normalized_drive_path(&base).unwrap();
        let project = base.join("project");
        fs::create_dir(&project).unwrap();
        let cwd = project.to_str().unwrap();
        let root = base
            .join(".cursor")
            .join("projects")
            .join(project_key(cwd).unwrap())
            .join("agent-transcripts");
        let file = root.join("parent").join("subagents").join("child.jsonl");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(&file, TRANSCRIPT).unwrap();
        let chat = base
            .join(".cursor")
            .join("chats")
            .join(crate::contract::hex(&Md5::digest(cwd)))
            .join("child");
        fs::create_dir_all(&chat).unwrap();
        let child = Self {
            _temp: temp,
            root,
            file,
            chat,
            project,
        };
        child.sidecar(1767225601000);
        child
    }

    fn sidecar(&self, time: i64) {
        let metadata = json!({
            "schemaVersion": 1, "hasConversation": true, "cwd": self.project,
            "updatedAtMs": time
        });
        fs::write(self.chat.join("meta.json"), metadata.to_string()).unwrap();
    }

    fn store(&self, id: &str, parent: &str) {
        let db = Connection::open(self.chat.join("store.db")).unwrap();
        db.execute_batch("CREATE TABLE IF NOT EXISTS meta(key TEXT PRIMARY KEY, value TEXT)")
            .unwrap();
        let record = json!({"agentId": id, "subagentInfo": {"parentAgentId": parent}});
        db.execute(
            "INSERT OR REPLACE INTO meta VALUES ('sessionMeta', ?1)",
            [crate::contract::hex(record.to_string().as_bytes())],
        )
        .unwrap();
    }
}

#[test]
fn child_pages_and_reopens_without_a_parent_capture() {
    let child = Child::new();
    child.store("child", "parent");
    fs::write(child.root.join("parent/subagents/absent.jsonl"), TRANSCRIPT).unwrap();
    let limits = Limits {
        discovery_sessions: 1,
        ..Limits::default()
    };
    let page = discover_cursor_cli_page(&child.root, None, &limits).unwrap();
    assert!(page.partial && page.candidates.is_empty());
    assert_eq!(page.next_cursor.as_deref(), Some("absent"));
    let page = discover_cursor_cli_page(&child.root, page.next_cursor.as_deref(), &limits).unwrap();
    assert!(!page.partial && page.next_cursor.is_none());
    assert_eq!(page.candidates[0].source_path(), child.file);
    let candidate = reopen_cursor_cli(&child.file, "child", &limits).unwrap();
    assert_eq!(candidate.source_id(), "cursor/cli/child");
    assert!(matches!(
        candidate.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Verified {
            latest_unix_millis: 1767225601000,
            ..
        }
    ));
    assert!(reopen_cursor_cli(&child.root, "child", &limits).is_err());
    assert!(reopen_cursor_cli(&child.file, "other", &limits).is_err());
    let crate::discovery::CandidateSource::Cursor(source) = &candidate.source else {
        panic!()
    };
    assert_eq!(
        source.metadata(crate::MetadataSections::new()).relationship,
        crate::Relationship::Child {
            parent_source_id: "cursor/cli/parent".into(),
            proof: "cursor-subagents-v1".into()
        }
    );
    let selection = ProjectSelection::new(vec![child.project.clone()]).unwrap();
    let mut bytes = Vec::new();
    source
        .export(
            &limits,
            &selection,
            source.pin(&limits).unwrap(),
            None,
            |record| {
                bytes.extend_from_slice(record);
                Ok(())
            },
        )
        .unwrap();
    assert_eq!(bytes, TRANSCRIPT);
    child.sidecar(1767225601001);
    assert!(candidate.activity_evidence(&limits).is_err());
    child.sidecar(1767225601000);
    child.store("child", "other");
    assert!(
        source
            .export(
                &limits,
                &selection,
                source.pin(&limits).unwrap(),
                None,
                |_| Ok(())
            )
            .is_err()
    );
}

#[test]
fn child_requires_own_metadata_activity_and_direct_parent() {
    let child = Child::new();
    let reopen = || reopen_cursor_cli(&child.file, "child", &Limits::default());
    assert!(reopen().is_err());
    child.store("other", "parent");
    assert!(reopen().is_err());
    child.store("child", "child");
    assert!(reopen().is_err());
    child.store("child", "parent");
    assert!(reopen().is_ok());
    child.sidecar(0);
    assert!(reopen().is_err());
    fs::remove_file(child.chat.join("meta.json")).unwrap();
    assert!(reopen().is_err());
}

#[test]
fn direct_sidecar_proof_must_match_the_path_store_and_cwd() {
    let child = Child::new();
    let sidecar = child.chat.join("meta.json");
    let mut record: serde_json::Value =
        serde_json::from_slice(&fs::read(&sidecar).unwrap()).unwrap();
    record["agentId"] = json!("child");
    record["subagentInfo"] = json!({"parentAgentId":"parent"});
    fs::write(&sidecar, record.to_string()).unwrap();
    let reopen = || reopen_cursor_cli(&child.file, "child", &Limits::default());
    assert!(reopen().is_ok());
    child.store("child", "other");
    assert!(reopen().is_err());
    child.store("child", "parent");
    record["cwd"] = json!(child.project.join("other"));
    fs::write(&sidecar, record.to_string()).unwrap();
    assert!(reopen().is_err());
    record["cwd"] = json!(child.project);
    record["subagentInfo"]["parentAgentId"] = json!("other");
    fs::write(&sidecar, record.to_string()).unwrap();
    assert!(reopen().is_err());
}

#[test]
fn child_rejects_top_level_and_nested_mirrors_and_incomplete_searches() {
    let child = Child::new();
    child.store("child", "parent");
    let limits = Limits::default();
    let candidate = reopen_cursor_cli(&child.file, "child", &limits).unwrap();
    for mirror in [
        child.root.join("child/child.jsonl"),
        child.root.join("other/subagents/child.jsonl"),
        child
            .root
            .ancestors()
            .nth(2)
            .unwrap()
            .join("another/agent-transcripts/other/subagents/child.jsonl"),
    ] {
        fs::create_dir_all(mirror.parent().unwrap()).unwrap();
        fs::write(&mirror, TRANSCRIPT).unwrap();
        assert!(reopen_cursor_cli(&child.file, "child", &limits).is_err());
        assert!(candidate.activity_evidence(&limits).is_err());
        let page = discover_cursor_cli_page(&child.root, None, &limits).unwrap();
        assert!(page.partial && page.candidates.is_empty());
        fs::remove_file(mirror).unwrap();
    }
    let limits = Limits {
        discovery_entries: 1,
        ..limits
    };
    assert!(matches!(
        reopen_cursor_cli(&child.file, "child", &limits),
        Err(Error::Limit)
    ));
}
