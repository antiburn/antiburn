use super::*;
use antiburn_cloud_capture::{BuiltinProvider, CaptureProvider};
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
                let workspace_key: String = Md5::digest(cwd)
                    .iter()
                    .map(|byte| format!("{byte:02x}"))
                    .collect();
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
            .next_page(&excluded, &|| true, &mut |root| {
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
        .next_page(&excluded, &|| true, &mut |_| Ok(Some(SCOPE.into())))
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
        .next_page(&BTreeSet::new(), &|| true, &mut scope_for)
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
