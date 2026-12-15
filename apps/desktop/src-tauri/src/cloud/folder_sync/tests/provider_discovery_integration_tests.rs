use super::*;
use crate::cloud::folder_sync::source_scan::{matches_open_store, scope_at};
use antiburn_cloud_sync::policy::PolicyOwner;
use std::fs;

#[test]
fn provider_paths_survive_root_discovery_and_scoped_reads() {
    let temp = tempfile::tempdir().unwrap();
    let home = file_sources::provider_test_path(temp.path());
    let projects = home.join(".claude/projects");
    let claude = projects.join("synthetic-project");
    let cursor = home.join(".cursor/projects/example/agent-transcripts");
    fs::create_dir_all(&claude).unwrap();
    fs::create_dir_all(&cursor).unwrap();
    fs::create_dir(home.join(".cursor/chats")).unwrap();
    let session = serde_json::json!({
        "type": "user", "sessionId": "example", "cwd": home,
        "uuid": "synthetic-main-user", "parentUuid": null, "isSidechain": false,
        "version": "2.1.309", "entrypoint": "cli", "timestamp": "2026-01-01T00:00:02.000Z",
        "message": {"role": "user", "content": "Synthetic prompt"}
    });
    fs::write(claude.join("example.jsonl"), format!("{session}\n")).unwrap();
    let owner = PolicyOwner {
        account_id: "account".into(),
        issuer: "https://example.test".into(),
        resource: "https://example.test".into(),
    };
    // Limit the scan to the test home, independent of provider overrides.
    let mut discovery = RootDiscovery {
        home: None,
        ready: VecDeque::new(),
        cursor: CursorRoots::new(Some(&home)),
        claude: ClaudeRoots {
            pending: [(projects, ClaudeLayout::Projects)].into(),
            active: Vec::new(),
        },
        partial: false,
    };
    let page = discovery
        .next_page(&BTreeSet::new(), &|| true, &mut |source| {
            scope_at(&owner, source.source_kind, Path::new(&source.path)).map(Some)
        })
        .unwrap();
    assert!(page.complete && !page.partial);
    assert_eq!(page.roots.len(), 2);
    let limits = Limits::default();
    for root in page.roots {
        let empty = root.source_kind == SourceKind::CursorCliAgentJsonl;
        assert_eq!(Path::new(&root.path), if empty { &cursor } else { &claude });
        let mut scan = ProviderScan::new(root).unwrap();
        let page = scan
            .read_page(None, &limits, &|| true, &|_, _| false)
            .unwrap();
        assert!(page.complete && !page.partial);
        assert!(page.visited >= page.sources.len());
        assert_eq!(page.sources.len(), usize::from(!empty));
        for source in page.sources {
            let read = read_source(source, &limits, &|| true).unwrap();
            assert_eq!(read.locator.native_session_id, "example");
            assert!(matches_open_store(&owner, &read.locator, &read.candidate));
        }
    }
}
