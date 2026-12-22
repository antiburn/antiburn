use super::super::source_scan;
use super::*;
use antiburn_cloud_capture::{BuiltinProvider, CaptureProvider};
use antiburn_cloud_sync::policy::PolicyOwner;
use md5::{Digest, Md5};
use std::fs;

const PACKAGE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../fixtures/cloud/six-routes/"
);
const SCOPE: &str = "saved-root-scope";

struct TestStore {
    _directory: tempfile::TempDir,
    root: PathBuf,
    project: PathBuf,
}

impl TestStore {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path().canonicalize().unwrap();
        let project = root.join("project");
        fs::create_dir(&project).unwrap();
        Self {
            _directory: directory,
            root,
            project,
        }
    }

    fn source(&self, kind: CaptureSourceKind) -> PathBuf {
        use CaptureSourceKind::*;
        match kind {
            ClaudeJsonl => {
                let path = self.root.join("claude-project");
                for file in [
                    "synthetic-main-session.jsonl",
                    "synthetic-main-session/subagents/agent-synthetic-worker.jsonl",
                    "synthetic-main-session/subagents/agent-synthetic-worker.meta.json",
                ] {
                    self.copy_fixture(
                        &format!("claude/projects/synthetic-project/{file}"),
                        &path.join(file),
                    );
                }
                path
            }
            CodexJsonl => {
                let path = self.root.join("codex/sessions");
                let file = "2026/01/01/rollout-2026-01-01T00-00-00-019b76da-a801-7000-8000-000000000002.jsonl";
                self.copy_fixture(&format!("codex/sessions/{file}"), &path.join(file));
                path
            }
            PiJsonl => {
                let path = self.root.join("pi");
                pi_journal(&path, "project", "synthetic-pi", &self.project);
                path
            }
            OpenCodeSqliteV2 => {
                let path = self.root.join("opencode.db");
                self.seed_database("opencode/opencode.sql", &path);
                path
            }
            CursorIdeComposer => {
                let user = self.root.join("Cursor/User");
                let path = user.join("workspaceStorage/synthetic-workspace");
                self.seed_database("cursor-ide/workspace.sql", &path.join("state.vscdb"));
                self.seed_database(
                    "cursor-ide/global.sql",
                    &user.join("globalStorage/state.vscdb"),
                );
                self.copy_fixture("cursor-ide/workspace.json", &path.join("workspace.json"));
                path
            }
            CursorCliAgentJsonl => {
                let cursor = self.root.join(".cursor");
                let cwd = self.project.to_str().unwrap();
                let project_key = cwd.strip_prefix('/').unwrap().replace('/', "-");
                let workspace_key = self.cursor_workspace();
                let path = cursor.join(format!("projects/{project_key}/agent-transcripts"));
                self.copy_fixture(
                    "cursor-cli/synthetic-cli-session.jsonl",
                    &path.join("synthetic-cli-session/synthetic-cli-session.jsonl"),
                );
                self.copy_fixture(
                    "cursor-cli/meta.json",
                    &cursor.join(format!(
                        "chats/{workspace_key}/synthetic-cli-session/meta.json"
                    )),
                );
                path
            }
        }
    }

    fn cursor_workspace(&self) -> String {
        Md5::digest(self.project.to_str().unwrap())
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }

    fn copy_fixture(&self, fixture: &str, destination: &Path) {
        let path = serde_json::to_string(&self.project).unwrap();
        let content = fs::read_to_string(Path::new(PACKAGE).join(fixture)).unwrap();
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        fs::write(
            destination,
            content.replace("__SYNTHETIC_PROJECT__", &path[1..path.len() - 1]),
        )
        .unwrap();
    }

    fn seed_database(&self, fixture: &str, destination: &Path) {
        let path = self.project.to_str().unwrap().replace('\'', "''");
        let sql = fs::read_to_string(Path::new(PACKAGE).join(fixture)).unwrap();
        fs::create_dir_all(destination.parent().unwrap()).unwrap();
        rusqlite::Connection::open(destination)
            .unwrap()
            .execute_batch(&sql.replace("__SYNTHETIC_PROJECT__", &path))
            .unwrap();
    }
}

fn scanner(kind: CaptureSourceKind, root: &Path) -> ProviderScan {
    ProviderScan::new(RootScope {
        path: root.to_str().unwrap().to_owned(),
        source_kind: SourceKind::from(kind),
        source_scope_id: SCOPE.into(),
    })
    .unwrap()
}

fn settled_page(
    scan: &mut ProviderScan,
    after: Option<&str>,
    limits: &Limits,
    excluded: &dyn Fn(&SourceLocator, &str) -> bool,
) -> ProviderPage {
    for _ in 0..100 {
        let page = scan.read_page(after, limits, &|| true, excluded).unwrap();
        if page.complete || !page.sources.is_empty() || page.next_cursor.as_deref() != after {
            return page;
        }
    }
    panic!("source scan did not reach a page");
}

fn project_root(root: &Path, name: &str) -> SourceSelection {
    SourceSelection {
        source_kind: SourceKind::ClaudeJsonl,
        path: root.join(name).to_str().unwrap().to_owned(),
    }
}

#[test]
fn root_listing_advances_through_claude_projects_without_index_rows() {
    let store = TestStore::new();
    let projects = store.root.join(".claude/projects");
    for index in 0..170 {
        fs::create_dir_all(projects.join(format!("project-{index:03}"))).unwrap();
    }
    let skip = project_root(&projects, "project-041");
    let aliases = projects.join("aliased-project");
    std::os::unix::fs::symlink(&store.project, &aliases).unwrap();
    let desktop_projects = store.root.join("claude-desktop/workspace/.claude/projects");
    fs::create_dir_all(desktop_projects.join("nested")).unwrap();
    let mut catalog = RootDiscovery {
        // Use only this test-owned provider tree.
        home: None,
        ready: VecDeque::new(),
        cursor: CursorRoots::default(),
        claude: ClaudeRoots {
            pending: [
                (projects.clone(), ClaudeLayout::Projects),
                (store.root.join("claude-desktop"), ClaudeLayout::Desktop(0)),
            ]
            .into(),
            active: Vec::new(),
        },
        partial: false,
    };
    let mut found = BTreeSet::new();
    let excluded = BTreeSet::from([skip.clone()]);
    let mut complete = false;
    for _ in 0..10 {
        let page = catalog
            .next_page(&excluded, &|| true, &|| true, &mut |root| {
                assert_ne!(root, &skip);
                Ok(Some(SCOPE.into()))
            })
            .unwrap();
        assert!(!page.partial);
        assert!(page.roots.len() <= ROOT_PAGE_SIZE);
        for source in page.roots {
            assert_eq!(source.source_scope_id, SCOPE);
            assert!(found.insert(SourceSelection {
                path: source.path,
                source_kind: source.source_kind,
            }));
        }
        if page.complete {
            complete = true;
            break;
        }
    }
    assert!(complete);
    assert_eq!(found.len(), 170);
    assert!(found.contains(&project_root(&desktop_projects, "nested")));
    assert!(!found.contains(&skip));
    assert!(!found.contains(&project_root(&projects, "aliased-project")));
}

#[test]
fn cursor_roots_use_exact_project_layout_and_source_exclusions() {
    let store = TestStore::new();
    let path = store.source(CaptureSourceKind::CursorCliAgentJsonl);
    let hidden = store
        .root
        .join(".cursor/projects/another/agent-transcripts");
    fs::create_dir_all(&hidden).unwrap();
    let excluded = BTreeSet::from([SourceSelection {
        path: hidden.to_str().unwrap().into(),
        source_kind: SourceKind::CursorCliAgentJsonl,
    }]);
    let mut catalog = RootDiscovery::new(&store.root);
    // The default OpenCode paths are machine-wide. Keep this test on its fixture.
    catalog.home = None;
    let page = catalog
        .next_page(&excluded, &|| true, &|| true, &mut |_| {
            Ok(Some(SCOPE.into()))
        })
        .unwrap();
    assert!(page.complete && !page.partial);
    assert_eq!(
        page.roots,
        [RootScope {
            path: path.to_str().unwrap().into(),
            source_kind: SourceKind::CursorCliAgentJsonl,
            source_scope_id: SCOPE.into(),
        }]
    );
}

#[test]
fn inventory_authorizes_an_empty_root_with_the_saved_id_and_reports_lookup_gaps() {
    let store = TestStore::new();
    let empty = store.root.join("empty-pi");
    fs::create_dir(&empty).unwrap();
    let root = SourceSelection {
        path: empty.to_str().unwrap().into(),
        source_kind: SourceKind::PiJsonl,
    };
    let mut catalog = RootDiscovery {
        home: None,
        ready: [root.clone(), project_root(&store.root, "unavailable")].into(),
        cursor: CursorRoots::default(),
        claude: ClaudeRoots::default(),
        partial: false,
    };
    let mut scope_for = |selection: &SourceSelection| {
        if selection == &root {
            Ok(Some(SCOPE.to_owned()))
        } else {
            Err(Error::Busy)
        }
    };
    let page = catalog
        .next_page(&BTreeSet::new(), &|| true, &|| true, &mut scope_for)
        .unwrap();
    assert!(page.complete && page.partial);
    let [scope]: [RootScope; 1] = page.roots.try_into().unwrap();
    assert_eq!(scope.source_scope_id, SCOPE);
    assert_eq!(scope.path, root.path);
    let mut scan = ProviderScan::new(scope).unwrap();
    let sources = settled_page(&mut scan, None, &Limits::default(), &|_, _| false);
    assert!(sources.sources.is_empty());
    assert!(sources.complete && !sources.partial);
}

#[test]
fn provider_locators_round_trip_all_six_roots_and_keep_child_ids() {
    use CaptureSourceKind::*;
    for kind in [
        ClaudeJsonl,
        CodexJsonl,
        PiJsonl,
        OpenCodeSqliteV2,
        CursorIdeComposer,
        CursorCliAgentJsonl,
    ] {
        let store = TestStore::new();
        let path = store.source(kind);
        let limits = Limits::default();
        let mut scan = scanner(kind, &path);
        let page = settled_page(&mut scan, None, &limits, &|_, _| false);
        assert!(page.complete && !page.partial);
        assert!(page.visited >= page.sources.len());
        assert!(!page.sources.is_empty(), "missing source for {kind:?}");
        let mut saw_child = false;
        for item in page.sources {
            assert_eq!(item.locator.format, kind);
            assert_eq!(item.locator.source_scope_id, SCOPE);
            assert!(item.candidate.source_id().starts_with(&format!("{SCOPE}/")));
            if matches!(kind, CodexJsonl | PiJsonl) {
                assert_eq!(item.locator.location, item.candidate.source_path());
                assert!(item.locator.location.starts_with(&path));
            } else {
                assert_eq!(item.locator.location, path);
            }
            let codex_policy = (kind == CodexJsonl).then_some(
                file_sources::check_codex_header as antiburn_cloud_capture::CodexHeaderPolicy,
            );
            let reopened = BuiltinProvider::new(kind, codex_policy)
                .reopen(&item.locator, &limits)
                .unwrap();
            assert_eq!(reopened.source_id(), item.candidate.source_id());
            if item.locator.native_agent_id.is_some() {
                saw_child = true;
                assert_eq!(
                    item.locator.native_agent_id.as_deref(),
                    Some("synthetic-worker")
                );
            }
            let observed = read_source(item, &limits, &|| true).unwrap();
            assert_eq!(observed.candidate.source_id(), reopened.source_id());
            assert_eq!(
                observed.file_generation.is_none(),
                matches!(kind, OpenCodeSqliteV2 | CursorIdeComposer)
            );
        }
        assert_eq!(saw_child, kind == ClaudeJsonl);
    }
}

fn scoped_scan(kind: CaptureSourceKind, root: &Path) -> (PolicyOwner, ProviderScan) {
    let owner = PolicyOwner {
        account_id: "synthetic-account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    let source_kind = SourceKind::from(kind);
    let scan = ProviderScan::new(RootScope {
        path: root.to_str().unwrap().into(),
        source_kind,
        source_scope_id: source_scan::scope_at(&owner, source_kind, root).unwrap(),
    })
    .unwrap();
    (owner, scan)
}

/// Check the original store, durable locator and native export without a transport.
#[test]
#[ignore = "requires isolated, idle OpenCode and Cursor CLI sources"]
fn recorded_store_exports_offline() {
    use antiburn_cloud_capture::ProjectSelection;
    let original = |key| {
        let path = PathBuf::from(std::env::var_os(key).expect("missing isolated input"));
        assert!(path.is_absolute() && path.canonicalize().is_ok_and(|p| p == path));
        path
    };
    let cursor = original("AB_CURSOR_FILE");
    let limits = Limits::default();
    for (kind, root, project) in [
        (
            CaptureSourceKind::OpenCodeSqliteV2,
            original("ANTIBURN_RECORDED_OPENCODE_DB"),
            original("AB_OPENCODE_PROJECT"),
        ),
        (
            CaptureSourceKind::CursorCliAgentJsonl,
            cursor.ancestors().nth(2).unwrap().to_owned(),
            original("AB_CURSOR_PROJECT"),
        ),
    ] {
        let (owner, mut scan) = scoped_scan(kind, &root);
        let selection = ProjectSelection::new(vec![project]).unwrap();
        let mut seen = std::collections::BTreeSet::new();
        let mut after = None;
        let mut verified = 0;
        let mut bytes = 0;
        let mut excluded = 0;
        loop {
            let page = settled_page(&mut scan, after.as_deref(), &limits, &|_, _| false);
            assert!(!page.partial);
            for item in page.sources {
                assert!(seen.insert(item.source_id().to_owned()));
                let read = read_source(item, &limits, &|| true)
                    .map_err(|(error, _)| error)
                    .unwrap();
                let locator =
                    serde_json::from_slice(&serde_json::to_vec(&read.locator).unwrap()).unwrap();
                let mut current = BuiltinProvider::new(kind, None)
                    .reopen(&locator, &limits)
                    .unwrap();
                assert!(current.source_id() == read.candidate.source_id());
                assert!(source_scan::matches_open_store(&owner, &locator, &current));
                if selection.admit(&current).expect("check project").is_none() {
                    excluded += 1;
                    continue;
                }
                if kind == CaptureSourceKind::OpenCodeSqliteV2 {
                    let (digest, size) = current
                        .measure_sqlite_export(&limits, Some(&selection))
                        .unwrap();
                    assert!(
                        size > 0
                            && current
                                .opencode_content_digest(&limits, &selection)
                                .is_ok_and(|fresh| fresh == digest)
                    );
                    bytes += size;
                } else {
                    if current.source_path() != cursor {
                        continue;
                    }
                    let digest = current.cursor_content_digest(&limits, &selection).unwrap();
                    assert!(
                        read.candidate
                            .cursor_content_digest(&limits, &selection)
                            .is_ok_and(|fresh| fresh == digest)
                    );
                    bytes += fs::metadata(&cursor).unwrap().len();
                }
                verified += 1;
            }
            if page.complete {
                break;
            }
            assert!(page.next_cursor.is_some() && page.next_cursor != after);
            after = page.next_cursor;
        }
        println!(
            "store {kind:?} sources={} excluded={excluded} verified={verified} bytes={bytes}",
            seen.len()
        );
        assert!(verified > 0);
        if kind == CaptureSourceKind::OpenCodeSqliteV2 {
            assert_eq!(verified + excluded, seen.len());
        } else {
            assert_eq!(verified, 1);
        }
    }
}

#[test]
fn nested_pi_locators_reopen_the_exact_child_after_restart() {
    let store = TestStore::new();
    let root = store.root.join("pi");
    let parent = root.join("workspace/time_parent.jsonl");
    let child = parent.with_extension("").join("run/run-0/session.jsonl");
    let nested = child.with_extension("").join("next/run-0/session.jsonl");
    fs::create_dir_all(nested.parent().unwrap()).unwrap();
    for (file, id, previous, run, launched) in [
        (&parent, "parent", None, "run", Some(&child)),
        (&child, "child", Some(&parent), "next", Some(&nested)),
        (&nested, "nested", Some(&child), "", None),
    ] {
        let header = serde_json::json!({"type":"session","id":id,"version":3,
            "cwd":store.project,"parentSession":previous});
        let prompt = serde_json::json!({"type":"message","id":format!("{id}-prompt"),
            "parentId":null,"timestamp":"2026-01-01T00:00:00Z","message":{"role":"user","content":"work"}});
        let mut body = format!("{header}\n{prompt}\n");
        if let Some(launched) = launched {
            let call = serde_json::json!({"type":"message","id":format!("{id}-call"),
                "parentId":prompt["id"],"message":{"role":"assistant","content":[
                    {"type":"toolCall","name":"subagent","id":"worker","arguments":{}}]}});
            let result = serde_json::json!({"type":"message","id":format!("{id}-result"),
                "parentId":call["id"],"message":{"role":"toolResult","toolCallId":"worker",
                    "toolName":"subagent","details":{"runId":run,"results":[{"index":0,"sessionFile":launched}]}}});
            body.push_str(&format!("{call}\n{result}\n"));
        }
        fs::write(file, body).unwrap();
    }
    let kind = CaptureSourceKind::PiJsonl;
    let limits = Limits::default();
    let (owner, mut scan) = scoped_scan(kind, &root);
    let page = settled_page(&mut scan, None, &limits, &|_, _| false);
    drop(scan);
    assert!(page.complete && !page.partial);
    assert_eq!(page.sources.len(), 3);
    let blocked = settled_page(&mut scanner(kind, &root), None, &limits, &|locator, _| {
        locator.location == parent
    });
    assert!(blocked.sources.is_empty());
    let blocked = settled_page(&mut scanner(kind, &root), None, &limits, &|locator, _| {
        locator.location == child
    });
    assert_eq!(blocked.sources.len(), 1);
    assert_eq!(blocked.sources[0].locator.location, parent);
    let source = page
        .sources
        .into_iter()
        .find(|s| s.locator.location == nested)
        .unwrap();
    let id = format!("{}/pi/nested", source.locator.source_scope_id);
    assert_eq!(source.source_id(), id);
    assert!(source.locator.native_agent_id.is_none());
    let saved = serde_json::to_vec(&source.locator).unwrap();
    drop(source);
    let locator: SourceLocator = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        source_scan::matching_store(&owner, &locator).as_deref(),
        Some(root.as_path())
    );
    assert_eq!(locator.pi_parent_ids, ["child", "parent"]);
    assert_eq!(locator.pi_parent_paths().unwrap(), [child.clone(), parent]);
    let provider = BuiltinProvider::new(kind, None);
    let reopened = provider.reopen(&locator, &limits).unwrap();
    assert_eq!(reopened.source_path(), nested);
    assert_eq!(reopened.source_id(), id);
    assert!(source_scan::matches_open_store(&owner, &locator, &reopened));
    for index in 0..locator.pi_parent_ids.len() {
        let mut wrong = locator.clone();
        wrong.pi_parent_ids[index] = "other".into();
        assert!(provider.reopen(&wrong, &limits).is_err());
    }
    let mut wrong = locator.clone();
    wrong.native_session_id = "child".into();
    assert!(provider.reopen(&wrong, &limits).is_err());
    fs::remove_file(child).unwrap();
    assert!(provider.reopen(&locator, &limits).is_err());
}

#[test]
fn claude_checks_the_companion_and_launch_files_before_observation() {
    let store = TestStore::new();
    let kind = CaptureSourceKind::ClaudeJsonl;
    let root = store.source(kind);
    let children = root.join("synthetic-main-session/subagents");
    let sibling = children.join("agent-other.jsonl");
    fs::write(&sibling, "unreadable transcript").unwrap();
    for denied in [
        sibling,
        children.join("agent-synthetic-worker.meta.json"),
        root.join("synthetic-main-session.jsonl"),
    ] {
        let page = settled_page(
            &mut scanner(kind, &root),
            None,
            &Limits::default(),
            &|locator, _| locator.location == denied,
        );
        assert!(page.sources.iter().all(|source| source.locator.native_agent_id.as_deref() != Some("synthetic-worker")));
        let candidate = antiburn_cloud_capture::reopen_claude(
            &root,
            "synthetic-main-session",
            Some("synthetic-worker"),
            &Limits::default(),
        )
        .unwrap();
        assert!(matches!(
            candidate.check_claude_access(&|path| path != denied),
            Err(Error::SourceExcluded)
        ));
    }
}

#[test]
fn cursor_child_keeps_its_exact_file_across_restart_and_exclusions() {
    let store = TestStore::new();
    let kind = CaptureSourceKind::CursorCliAgentJsonl;
    let root = store.source(kind);
    let child = root.join("synthetic-cli-session/subagents/child.jsonl");
    store.copy_fixture("cursor-cli/synthetic-cli-session.jsonl", &child);
    let workspace = store.cursor_workspace();
    let chat = store
        .root
        .join(".cursor/chats")
        .join(workspace)
        .join("child");
    fs::create_dir_all(&chat).unwrap();
    let metadata = serde_json::json!({
        "agentId":"child", "schemaVersion":1, "cwd":store.project,
        "hasConversation":true, "updatedAtMs":1767225601000_i64,
        "subagentInfo":{"parentAgentId":"synthetic-cli-session"}
    });
    fs::write(chat.join("meta.json"), metadata.to_string()).unwrap();

    let limits = Limits::default();
    let (owner, mut scan) = scoped_scan(kind, &root);
    let page = settled_page(&mut scan, None, &limits, &|_, _| false);
    drop(scan);
    assert!(page.complete && !page.partial);
    assert_eq!(page.sources.len(), 2);
    let source = page
        .sources
        .into_iter()
        .find(|s| s.locator.native_session_id == "child")
        .unwrap();
    assert_eq!(source.locator.location, child);
    assert!(source.locator.native_agent_id.is_none());
    let saved = serde_json::to_vec(&source.locator).unwrap();
    let id = format!("{}/cursor/cli/child", source.locator.source_scope_id);
    assert_eq!(source.source_id(), id);
    drop(source);
    let locator: SourceLocator = serde_json::from_slice(&saved).unwrap();
    assert_eq!(
        source_scan::matching_store(&owner, &locator).as_deref(),
        Some(root.as_path())
    );
    let provider = BuiltinProvider::new(kind, None);
    let reopened = provider.reopen(&locator, &limits).unwrap();
    assert_eq!(reopened.source_id(), id);
    assert_eq!(reopened.source_path(), child);
    assert!(source_scan::matches_open_store(&owner, &locator, &reopened));
    let mut wrong = locator.clone();
    wrong.native_session_id = "synthetic-cli-session".into();
    assert!(provider.reopen(&wrong, &limits).is_err());

    let page = settled_page(&mut scanner(kind, &root), None, &limits, &|locator, _| {
        locator.location == child
    });
    assert_eq!(page.sources.len(), 1);
    assert_eq!(page.sources[0].locator.location, root);
    fs::write(chat.join("store.db"), "invalid database").unwrap();
    for name in [
        "meta.json",
        "store.db",
        "store.db-wal",
        "store.db-shm",
        "store.db-journal",
    ] {
        let denied = chat.join(name);
        let page = settled_page(&mut scanner(kind, &root), None, &limits, &|locator, _| {
            locator.location == denied
        });
        assert!(
            !page.partial,
            "must skip the invalid database before opening it"
        );
        assert_eq!(page.sources.len(), 1);
        assert_eq!(page.sources[0].locator.location, root);
        assert!(matches!(
            locator.check_cursor_cli_access(&limits, &store.project, false, &|path| path != denied),
            Err(Error::SourceExcluded)
        ));
        assert!(matches!(
            reopened.check_cursor_cli_access(&|path| path != denied),
            Err(Error::SourceExcluded)
        ));
    }
    fs::remove_file(chat.join("store.db")).unwrap();
    fs::remove_file(root.join("synthetic-cli-session/synthetic-cli-session.jsonl")).unwrap();
    assert_eq!(provider.reopen(&locator, &limits).unwrap().source_id(), id);
    let mut metadata = metadata;
    metadata["subagentInfo"]["parentAgentId"] = "other".into();
    fs::write(chat.join("meta.json"), metadata.to_string()).unwrap();
    assert!(provider.reopen(&locator, &limits).is_err());
    metadata.as_object_mut().unwrap().remove("subagentInfo");
    fs::write(chat.join("meta.json"), metadata.to_string()).unwrap();
    assert!(provider.reopen(&locator, &limits).is_err());
    fs::remove_file(chat.join("meta.json")).unwrap();
    assert!(provider.reopen(&locator, &limits).is_err());
}

fn pi_journal(root: &Path, name: &str, id: &str, cwd: &Path) -> PathBuf {
    let transcript = root
        .join(name)
        .join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
    fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    let header = serde_json::json!({"type":"session", "id":id, "version":3, "cwd":cwd,
        "timestamp":"2026-01-01T00:00:00Z"});
    let call = serde_json::json!({
        "type": "message", "id": "assistant", "parentId": null, "cwd": cwd,
        "timestamp": "2026-01-01T00:00:01Z",
        "message": {"role": "assistant", "content": [
            {"type": "toolCall", "name": "bash", "id": "call", "arguments": {"command": "git remote -v"}}
        ]}
    });
    let result = r#"{"type":"message","id":"result","parentId":"assistant","timestamp":"2026-01-01T00:00:02Z","message":{"role":"toolResult","toolCallId":"call","toolName":"bash","isError":false,"content":[{"type":"text","text":"origin\thttps://github.com/synthetic/project.git (fetch)\n"}]}}"#;
    fs::write(&transcript, format!("{header}\n{call}\n{result}\n")).unwrap();
    transcript
}

#[test]
fn pi_read_keeps_the_saved_scope_and_routes_a_deleted_working_directory() {
    let store = TestStore::new();
    let root = store.root.join("pi");
    let transcript = pi_journal(&root, "project", "session", &store.project);
    let bytes = fs::read(&transcript).unwrap();
    fs::remove_dir(&store.project).unwrap();
    let limits = Limits::default();
    let mut scan = scanner(CaptureSourceKind::PiJsonl, &root);
    let mut page = settled_page(&mut scan, None, &limits, &|_, _| false);
    let read = read_source(page.sources.pop().unwrap(), &limits, &|| true).unwrap();
    assert_eq!(read.locator.location, transcript);
    assert_eq!(read.project.project_path(), Some(store.project.as_path()));
    assert_eq!(read.candidate.source_id(), "saved-root-scope/pi/session");
    assert!(matches!(
        read.activity,
        ActivityEvidence::Verified {
            latest_unix_millis: 1_767_225_602_000,
            ..
        }
    ));
    let routing = read.pi_routing.unwrap();
    assert_eq!(
        routing.git_origin.unwrap().fetch_url,
        "https://github.com/synthetic/project.git"
    );
    assert_eq!(
        read.file_generation.as_deref(),
        Some(routing.file_generation.as_str())
    );
    assert_eq!(fs::read(transcript).unwrap(), bytes);
}

#[test]
fn tree_deduplicates_conflicting_filenames_and_advances_past_exclusions() {
    let store = TestStore::new();
    let root = store.root.join("pi");
    pi_journal(&root, "first", "repeat", &store.project);
    let duplicate = pi_journal(&root, "second", "repeat", &store.project);
    fs::write(duplicate, b"invalid header\n").unwrap();
    pi_journal(&root, "first", "exclude", &store.project);
    let keep = pi_journal(&root, "third", "always", &store.project);
    let limits = Limits {
        discovery_sessions: 1,
        ..Limits::default()
    };
    let mut scan = scanner(CaptureSourceKind::PiJsonl, &root);
    let mut after = None;
    let mut retained = Vec::new();
    let excluded = |_: &SourceLocator, key: &str| key == "saved-root-scope/pi/exclude";
    for _ in 0..10 {
        let page = settled_page(&mut scan, after.as_deref(), &limits, &excluded);
        assert!(page.partial);
        assert!(page.sources.len() <= 1);
        retained.extend(
            page.sources
                .into_iter()
                .map(|source| source.locator.location),
        );
        after = page.next_cursor;
        if page.complete {
            break;
        }
    }
    assert_eq!(retained, [keep]);
}

#[test]
fn a_read_rejects_lost_authority_and_a_changed_file_generation() {
    let store = TestStore::new();
    let root = store.root.join("pi");
    let transcript = pi_journal(&root, "project", "session", &store.project);
    let limits = Limits::default();
    let mut scan = scanner(CaptureSourceKind::PiJsonl, &root);
    assert!(matches!(
        scan.read_page(None, &limits, &|| false, &|_, _| false),
        Err(Error::Busy)
    ));
    let source = settled_page(&mut scan, None, &limits, &|_, _| false)
        .sources
        .pop()
        .unwrap();
    let count = std::cell::Cell::new(0);
    let current = || {
        count.set(count.get() + 1);
        if count.get() == 2 {
            let mut entries = fs::read_to_string(&transcript).unwrap();
            entries.push_str(r#"{"type":"session_info","id":"title","parentId":"result","timestamp":"2026-01-01T00:00:03Z","name":"New title"}"#);
            entries.push('\n');
            fs::write(&transcript, entries).unwrap();
        }
        true
    };
    assert!(matches!(
        read_source(source, &limits, &current),
        Err((
            Error::SourceChanged,
            Some(ActivityEvidence::Verified { .. })
        ))
    ));
}
