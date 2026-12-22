use super::*;
use crate::cloud::folder_sync::source_scan::{matches_open_store, scope_at};
use antiburn_cloud_sync::policy::PolicyOwner;
use std::fs;

fn opencode_store(home: &Path, count: usize) -> (RootScope, rusqlite::Connection) {
    let path = home.join("opencode.db");
    let db = rusqlite::Connection::open(&path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE session_v2(
            id TEXT PRIMARY KEY, directory TEXT, parent_id TEXT, fork_session_id TEXT,
            time_created INTEGER, time_archived INTEGER);
         CREATE TABLE session_message(
            id TEXT PRIMARY KEY, session_id TEXT NOT NULL, type TEXT NOT NULL,
            seq INTEGER NOT NULL, data TEXT NOT NULL, UNIQUE(session_id,seq));",
    )
    .unwrap();
    db.execute(
        "WITH RECURSIVE sessions(n) AS (
            SELECT 0 WHERE ?1 > 0 UNION ALL SELECT n+1 FROM sessions WHERE n+1 < ?1
         )
         INSERT INTO session_v2
         SELECT printf('ses_%06d',n), printf('%s/project-%03d',?2,n%297),
                CASE WHEN n >= 190 THEN printf('ses_%06d',n%190) END,
                CASE WHEN n BETWEEN 1 AND 20 THEN 'ses_000000' END,
                1767225600000+n*1000,
                CASE WHEN n < 21 THEN 1767312000000 END
         FROM sessions",
        rusqlite::params![count, home.to_str().unwrap()],
    )
    .unwrap();
    (
        RootScope {
            path: path.to_str().unwrap().into(),
            source_kind: SourceKind::OpenCodeSqliteV2,
            source_scope_id: "synthetic-store".into(),
        },
        db,
    )
}

#[test]
fn opencode_pages_visit_each_inventoried_session_once() {
    let limits = Limits {
        discovery_sessions: 8,
        ..Limits::default()
    };
    for count in [0, 1, 7, 8, 9, 512, 513, 1025, 5230] {
        let temp = tempfile::tempdir().unwrap();
        let (root, _db) = opencode_store(&file_sources::provider_test_path(temp.path()), count);
        let scan = ProviderScan::new(root).unwrap();
        let ids = scan.opencode_inventory(&limits, &|| true).unwrap();
        let expected: Vec<_> = (0..count).map(|n| format!("ses_{n:06}")).collect();
        assert_eq!(ids, expected);
        let mut visited = Vec::new();
        let mut pages = 0;
        loop {
            let start = visited.len();
            let end = (start + 8).min(ids.len());
            let next = (end < ids.len()).then(|| ids[end - 1].clone());
            let page = scan
                .read_opencode_page(
                    &ids[start..end],
                    next.clone(),
                    &limits,
                    &|| true,
                    &|_, _| false,
                )
                .unwrap();
            pages += 1;
            assert!(!page.partial);
            assert_eq!(page.next_cursor, next);
            assert_eq!(page.visited, end - start);
            assert_eq!(page.sources.len(), page.visited);
            visited.extend(
                page.sources
                    .into_iter()
                    .map(|source| source.locator.native_session_id),
            );
            if page.complete {
                break;
            }
        }
        assert_eq!(visited, expected);
        assert_eq!(pages, count.div_ceil(8).max(1));
    }
}

#[tokio::test]
async fn opencode_reopens_exact_ids_after_replacement_in_a_live_inventory() {
    use crate::cloud::folder_sync::{open_queue, opencode_inventory};
    let temp = tempfile::tempdir().unwrap();
    let (root, writer) = opencode_store(&file_sources::provider_test_path(temp.path()), 16);
    let limits = Limits {
        discovery_sessions: 8,
        ..Limits::default()
    };
    let scan = ProviderScan::new(root.clone()).unwrap();
    let ids = scan.opencode_inventory(&limits, &|| true).unwrap();
    let profile = crate::cloud::tests::desktop_profile(&temp);
    let queue = open_queue(crate::store::database_path(&profile))
        .await
        .unwrap();
    let scope = root.source_scope_id.clone();
    let owner = PolicyOwner {
        issuer: "https://auth.example.test".into(),
        resource: "https://api.example.test".into(),
        account_id: "account".into(),
    };
    let batch = opencode_inventory::publish(&queue, &owner, scope.clone(), 0, 0, ids.clone())
        .await
        .unwrap();
    let legacy =
        discover_opencode_page(Path::new(&root.path), batch.next.as_deref(), &limits).unwrap();
    assert_eq!(batch.next.as_ref(), Some(&ids[7]));
    assert_eq!(legacy.candidates.len(), 8);
    assert!(legacy.next_cursor.is_none());
    let first = scan
        .read_opencode_page(&batch.ids, batch.next, &limits, &|| true, &|_, _| false)
        .unwrap();
    assert_eq!(first.sources.len(), 8);
    writer
        .execute_batch(
            "DELETE FROM session_v2 WHERE id='ses_000010';
         INSERT INTO session_v2(id) VALUES ('ses_000009a');",
        )
        .unwrap();
    let resumed = ProviderScan::new(root).unwrap();
    let next = resumed.opencode_inventory(&limits, &|| true).unwrap();
    assert_eq!(next.len(), ids.len());
    assert_eq!(next.last(), ids.last());
    assert_eq!(next[10], "ses_000009a");
    // A bad later insert must not trigger another full validation on this page.
    writer
        .execute_batch("INSERT INTO session_v2(id) VALUES (NULL)")
        .unwrap();
    let batch = opencode_inventory::resume(&queue, scope, 0, 1, &first.next_cursor.unwrap())
        .await
        .unwrap()
        .unwrap();
    let page = resumed
        .read_opencode_page(&batch.ids, batch.next, &limits, &|| true, &|locator, _| {
            locator.native_session_id == "ses_000011"
        })
        .unwrap();
    assert!(page.complete && page.partial);
    assert_eq!(page.visited, 8);
    assert_eq!(
        page.sources
            .iter()
            .map(|source| source.locator.native_session_id.as_str())
            .collect::<Vec<_>>(),
        [
            "ses_000008",
            "ses_000009",
            "ses_000012",
            "ses_000013",
            "ses_000014",
            "ses_000015"
        ]
    );
    assert!(resumed.opencode_inventory(&limits, &|| true).is_err());
}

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
        .next_page(&BTreeSet::new(), &|| true, &|| true, &mut |source| {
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
