//! Check receipts after Desktop saves a folder and reads provider evidence.

use super::*;
use crate::cloud::folder_catalog::{FolderAccess, inspect_folder};
use crate::cloud::work::BlockingWork;
use crate::store::cloud_capture::{RootScope, SourceKind};
use antiburn_cloud_capture::{CaptureSourceKind, Limits, Relationship};
use antiburn_cloud_sync::{
    policy::{Coverage, FolderRoutes, route_paths_equal},
    queue::{AcceptedSource, Delivery, SourcePage},
    runtime::{DeliveryActivity, Runtime, SyncObserver},
    transport::HttpTransportFactory,
};
use std::{
    collections::HashSet,
    fs,
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::sync::watch;

#[path = "family_replay.rs"]
mod family_replay;
#[path = "../../../../../../../fixtures/cloud/six-routes/materialize.rs"]
mod fixtures;
#[path = "../../../../../../../crates/antiburn-cloud-sync/tests/support/loopback.rs"]
mod loopback;
#[path = "upload_throughput_integration_tests.rs"]
mod upload_throughput;

const PACKAGE: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/../../../fixtures/cloud/six-routes/"
);
const APPROVED_AT: i64 = 1_767_225_599_000;
const READ_AT: i64 = APPROVED_AT + 10_000;
const CODEX_ROOT_ID: &str = "019b76da-a801-7000-8000-000000000002";
const CODEX_CHILD_ID: &str = "019b76da-a801-7000-8000-000000000003";
const PI_PARENT_ID: &str = "synthetic-pi-parent";
const PI_CHILD_ID: &str = "synthetic-pi-child";
const LEGACY_DRAFT: &str = r#"{"screen":"folders","folderSync":{"roots":[]}}"#;
const LEGACY_REQUEST: &str = r#"{"request_id":"legacy","account_id":"synthetic-account","destination_id":"synthetic-personal","consent_version":"native-full-content-v1","roots":[],"sources":[],"discovery_complete":false,"cancelled":false}"#;

fn seed_legacy_data(database: &Path) {
    let connection = rusqlite::Connection::open(database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE cloud_setup (
                 account_id TEXT NOT NULL, workspace_id TEXT NOT NULL, draft_json TEXT NOT NULL,
                 PRIMARY KEY (account_id, workspace_id)
             );
             CREATE TABLE cloud_capture_request (
                 request_id TEXT PRIMARY KEY, account_id TEXT NOT NULL,
                 destination_id TEXT NOT NULL, created_at INTEGER NOT NULL, record_json TEXT NOT NULL
             );",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO cloud_setup VALUES ('synthetic-account', 'synthetic-personal', ?1)",
            [LEGACY_DRAFT],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO cloud_capture_request VALUES
                ('legacy', 'synthetic-account', 'synthetic-personal', ?1, ?2)",
            (APPROVED_AT, LEGACY_REQUEST),
        )
        .unwrap();
}

#[derive(Clone, Default)]
struct ReceiptLog(Arc<Mutex<Vec<AcceptedSource>>>);

impl SyncObserver for ReceiptLog {
    fn claim(
        &self,
        _: &rusqlite::Transaction<'_>,
        _: &Delivery,
        _: bool,
    ) -> Option<Box<dyn DeliveryActivity>> {
        Some(Box::new(self.clone()))
    }
}

impl DeliveryActivity for ReceiptLog {
    fn accepted(&self, source: AcceptedSource) {
        self.0.lock().unwrap().push(source);
    }
}

fn materialize_sources(root: &Path, project: &Path, owner: &PolicyOwner) -> Vec<RootScope> {
    use CaptureSourceKind::*;
    let package = Path::new(PACKAGE);
    let mut sources: Vec<_> = [
        ("claude", ClaudeJsonl),
        ("codex", CodexJsonl),
        ("pi", PiJsonl),
        ("opencode", OpenCodeSqliteV2),
        ("cursor-ide", CursorIdeComposer),
        ("cursor-cli", CursorCliAgentJsonl),
    ]
    .into_iter()
    .map(|(scope, format)| RootScope {
        path: fixtures::materialize(package, &root.join(scope), project, format)
            .to_str()
            .unwrap()
            .to_owned(),
        source_scope_id: scope.into(),
        source_kind: format.into(),
    })
    .collect();
    sources.push(RootScope {
        path: fixtures::materialize_cursor_desktop(package, root, project)
            .to_str()
            .unwrap()
            .to_owned(),
        source_scope_id: "cursor-desktop".into(),
        source_kind: CursorIdeComposer.into(),
    });
    for source in &mut sources {
        if source.source_kind == SourceKind::CodexJsonl {
            seed_codex_child(Path::new(&source.path), project);
        }
        if source.source_kind == SourceKind::OpenCodeSqliteV2 {
            rusqlite::Connection::open(&source.path)
                .unwrap()
                .execute_batch(
                    "CREATE TABLE codemode_repl_session (
                        session_id TEXT PRIMARY KEY REFERENCES session_v2(id),
                        root_blob BLOB NOT NULL
                     );
                     INSERT INTO codemode_repl_session VALUES ('synthetic-opencode-session', x'01');",
                )
                .unwrap();
        }
        source.source_scope_id =
            source_scan::scope_at(owner, source.source_kind, Path::new(&source.path)).unwrap();
    }
    sources
}

fn seed_codex_child(sessions: &Path, project: &Path) {
    // Codex compares the stored path byte for byte with the directory walk.
    let rollout = sessions.join("2026").join("01").join("01").join(format!(
        "rollout-2026-01-01T00-00-00-{CODEX_CHILD_ID}.jsonl"
    ));
    let header = serde_json::json!({"type": "session_meta", "ordinal": 0, "payload": {
        "id": CODEX_CHILD_ID, "cwd": project, "cli_version": "0.169.1",
        "thread_source": "subagent", "history_mode": "paginated",
        "subagent_history_start_ordinal": 1, "forked_from_id": CODEX_ROOT_ID,
        "source": {"subagent": {"thread_spawn": {
            "parent_thread_id": CODEX_ROOT_ID, "depth": 1, "agent_role": "reviewer"
        }}}
    }});
    let response = serde_json::json!({"type": "response_item", "ordinal": 1,
    "timestamp": "2026-01-01T00:00:04.000Z", "payload": {"type": "message",
        "role": "assistant", "content": [{"type": "output_text", "text": "Reviewed the fixture."}]
    }});
    fs::write(&rollout, format!("{header}\n{response}\n")).unwrap();
    let db = rusqlite::Connection::open(sessions.with_file_name("state_5.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT, thread_source TEXT);
         CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY, parent_thread_id TEXT);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1, ?2, 'subagent')",
        [CODEX_CHILD_ID, rollout.to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_spawn_edges VALUES (?1, ?2)",
        [CODEX_CHILD_ID, CODEX_ROOT_ID],
    )
    .unwrap();
}

// Keep the branched Pi fixture separate from the parent that launches this child.
fn seed_pi_child(sessions: &Path, project: &Path) {
    use serde_json::json;

    let parent = sessions.join(format!("2026-01-01T00-00-01-000Z_{PI_PARENT_ID}.jsonl"));
    let child = parent
        .with_extension("")
        .join("review")
        .join("run-0")
        .join("session.jsonl");
    fs::create_dir_all(child.parent().unwrap()).unwrap();
    let header = json!({"type":"session","version":3,"id":PI_PARENT_ID,"cwd":project});
    let prompt = json!({"type":"message","id":"prompt","parentId":null,
        "timestamp":"2026-01-01T00:00:01Z","message":{"role":"user","content":"Review the fixture."}});
    let call = json!({"type":"message","id":"launch","parentId":"prompt",
        "timestamp":"2026-01-01T00:00:02Z","message":{"role":"assistant","content":[
            {"type":"toolCall","name":"subagent","id":"worker","arguments":{}}]}});
    let result = json!({"type":"message","id":"result","parentId":"launch",
        "timestamp":"2026-01-01T00:00:04Z","message":{"role":"toolResult","toolName":"subagent",
            "toolCallId":"worker","details":{"runId":"review","results":[{"index":0,"sessionFile":child}]}}});
    fs::write(&parent, format!("{header}\n{prompt}\n{call}\n{result}\n")).unwrap();
    let header = json!({"type":"session","version":3,"id":PI_CHILD_ID,
        "cwd":project,"parentSession":parent});
    let task = json!({"type":"message","id":"task","parentId":null,
        "timestamp":"2026-01-01T00:00:03Z","message":{"role":"user","content":"Check the receipt."}});
    fs::write(child, format!("{header}\n{task}\n")).unwrap();
}

fn assert_family_proof(scope: &str, read: &sources::SourceRead) {
    if read.locator.format == CaptureSourceKind::CursorIdeComposer {
        assert_eq!(read.relationship.relationship(), &Relationship::Unknown);
        return;
    }
    let (child, parent, proof) = match (
        read.locator.native_session_id.as_str(),
        read.locator.native_agent_id.as_deref(),
    ) {
        ("synthetic-main-session", Some("synthetic-worker")) => (
            "synthetic-main-session/subagents/agent-synthetic-worker".to_owned(),
            "synthetic-main-session".to_owned(),
            "claude-subagents-layout-v1",
        ),
        (CODEX_CHILD_ID, None) => (
            format!("codex/{CODEX_CHILD_ID}"),
            format!("codex/{CODEX_ROOT_ID}"),
            "codex-session-meta-thread-spawn-v1",
        ),
        (PI_CHILD_ID, None) => {
            assert_eq!(read.locator.pi_parent_ids, [PI_PARENT_ID]);
            (
                format!("pi/{PI_CHILD_ID}"),
                format!("pi/{PI_PARENT_ID}"),
                "pi-subagents-v1",
            )
        }
        _ => return,
    };
    assert_eq!(read.candidate.source_id(), format!("{scope}/{child}"));
    assert_eq!(
        read.relationship.relationship(),
        &Relationship::Child {
            parent_source_id: format!("{scope}/{parent}"),
            proof: proof.into(),
        }
    );
    assert!(read.relationship.digest().is_some());
}

async fn scan_sources(
    queue: &Queue,
    owner: &PolicyOwner,
    sources: Vec<RootScope>,
) -> BTreeMap<String, (String, Option<String>)> {
    scan_with_index(queue, owner, sources, None).await
}

async fn scan_with_index(
    queue: &Queue,
    owner: &PolicyOwner,
    sources: Vec<RootScope>,
    late_index: Option<(&crate::store::Store, bool)>,
) -> BTreeMap<String, (String, Option<String>)> {
    use crate::cloud::session_sync::{indexed_binding, save_observation_binding};

    let (policy, saved) = load(queue, owner).await.unwrap();
    let limits = Limits::default();
    let reads = BlockingWork::default();
    let mut found = BTreeMap::new();
    for root in sources {
        let scope = root.source_scope_id.clone();
        let kind = root.source_kind;
        let mut scan = sources::ProviderScan::new(root).unwrap();
        let mut checkpoint = queue.load_source_cursor(owner, &scope).await.unwrap();
        loop {
            let page = scan
                .read_page(checkpoint.cursor.as_deref(), &limits, &|| true, &|_, _| {
                    false
                })
                .unwrap();
            assert!(!page.partial, "incomplete scan for {kind:?}");
            let mut observations = Vec::new();
            for source in page.sources {
                let fence = queue
                    .begin_observation(owner, source.source_id())
                    .await
                    .unwrap()
                    .unwrap();
                let read = sources::read_source(source, &limits, &|| true).unwrap();
                assert_family_proof(&scope, &read);
                assert!(source_scan::matches_open_store(
                    owner,
                    &read.locator,
                    &read.candidate
                ));
                let binding = late_index.and_then(|(store, _)| {
                    indexed_binding(
                        store,
                        &read.locator,
                        &read.candidate,
                        &read.locator.location,
                    )
                    .unwrap()
                });
                let observation = observe::make_observation(
                    (read, READ_AT, binding.clone()),
                    &saved,
                    &policy,
                    limits.clone(),
                    &reads,
                    fence,
                    queue,
                )
                .await
                .unwrap();
                if let Some((store, bound)) = late_index
                    && observation.locator.native_session_id == "synthetic-opencode-session"
                {
                    let binding = binding.unwrap();
                    assert_eq!(observation.verified_no_work, bound);
                    if !bound {
                        assert!(
                            save_observation_binding(
                                &store.lock(),
                                owner,
                                &binding,
                                &observation.source_id,
                                &observation.source_version,
                            )
                            .unwrap()
                        );
                    }
                }
                if observation.capture_folders.iter().any(|path| {
                    saved
                        .folders
                        .values()
                        .any(|folder| route_paths_equal(path, &folder.path))
                }) {
                    found.insert(
                        observation.source_id.clone(),
                        (
                            observation.locator.native_session_id.clone(),
                            observation.locator.native_agent_id.clone(),
                        ),
                    );
                }
                observations.push(observation);
            }
            let complete = page.complete;
            checkpoint = queue
                .submit_source_page(SourcePage {
                    owner: owner.clone(),
                    revision: policy.revision,
                    root: scope.clone(),
                    expected_sequence: checkpoint.sequence,
                    next_cursor: page.next_cursor,
                    coverage: Coverage {
                        discovering: !complete,
                        gaps: Default::default(),
                    },
                    observations,
                })
                .await
                .unwrap()
                .cursor;
            if complete {
                break;
            }
        }
    }
    found
}

/// Cloud already has a receipt. The first indexed read must still measure
/// the source. Only the next read can use that binding to skip measurement.
async fn assert_late_opencode_index(
    queue: &Queue,
    owner: &PolicyOwner,
    store: &crate::store::Store,
    root: &RootScope,
) {
    use crate::store::selected_source::{OpenCodeDatabaseBinding, opencode_v2_source_label};
    use antiburn_local::discovery::SourceStat;

    let native_id = "synthetic-opencode-session";
    let database = OpenCodeDatabaseBinding {
        database_path: Path::new(&root.path).to_owned(),
        file_identity: SourceStat::opencode_database_identity(&fs::File::open(&root.path).unwrap())
            .unwrap(),
    };
    let key = database.session_key(native_id);
    let cursor = format!(
        "opencode-admission-v2:{}",
        serde_json::json!([
            database.database_path,
            native_id,
            database.file_identity,
            "revision"
        ])
    );
    store
        .lock()
        .execute(
            "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
                              activity_cursor, first_seen_at, last_seen_at, incarnation)
         VALUES ('native', 'opencode', ?1, 'providerDb', ?2, ?3, '', '', 1)",
            rusqlite::params![
                key.session_id,
                opencode_v2_source_label(&key.session_id),
                cursor
            ],
        )
        .unwrap();
    for bound in [false, true] {
        let found = scan_with_index(queue, owner, vec![root.clone()], Some((store, bound))).await;
        assert!(found.values().any(|(id, _)| id == native_id));
        assert_eq!(queue.policy_progress(owner).await.unwrap().uploads_left, 0);
    }
}

#[tokio::test]
async fn reviewed_desktop_folder_reaches_provider_receipts() {
    assert_reviewed_folder_receipts(selection::Mode::Onboarding).await;
    assert_reviewed_folder_receipts(selection::Mode::Settings).await;
}

async fn approve_project(
    queue: &Queue,
    workspace: &Workspace,
    project: &Path,
    sources: &[RootScope],
    onboarding: Option<Binding>,
) {
    let source_scopes: BTreeSet<_> = sources
        .iter()
        .map(|source| source.source_scope_id.clone())
        .collect();
    let row = inspect_folder(project, &HashSet::new()).await;
    assert_eq!(row.access, FolderAccess::Ready);
    let id = row.id.as_str().to_owned();
    let review = FolderReview {
        expected_revision: 0,
        policy_revision: 0,
        selection: Selection {
            roots: vec![selection::Root {
                folder_id: id.clone(),
                workspace_id: workspace.id.clone(),
            }],
            reviewed_ids: [id.clone()].into(),
            ..Selection::default()
        },
        folders: [(id.clone(), SavedFolder { path: row.path })].into(),
        choices: [(
            id.clone(),
            FolderChoice {
                id: id.clone(),
                parent: None,
                decision: FolderDecision::Approved {
                    workspace: workspace.clone(),
                    source_scopes: source_scopes.clone(),
                    inherited: false,
                    routes: FolderRoutes::Full { origin: None },
                },
            },
        )]
        .into(),
        authority: SaveAuthority {
            workspaces: [workspace.clone()].into(),
            folder_scopes: source_scopes
                .into_iter()
                .map(|scope| (id.clone(), scope))
                .collect(),
            ..SaveAuthority::default()
        },
        codex_title_homes: Default::default(),
        onboarding,
    };
    let account = workspace.owner.clone();
    queue
        .write(move |tx| review.commit(tx, &account, APPROVED_AT))
        .await
        .unwrap()
        .unwrap();
}

/// Recreate an old approval that stopped before the last Claude store.
/// The caller checks all receipts and repeats discovery after restart.
async fn approve_large_inventory(
    queue: &Queue,
    store: &crate::store::Store,
    root: &Path,
    project: &Path,
    workspace: &Workspace,
    sources: &[RootScope],
    binding: Binding,
) -> RootScope {
    use crate::store::cloud_capture::SourceSelection;
    use antiburn_cloud_sync::policy::CoverageGap;
    let owner = &workspace.owner;
    let unrelated = root.join("unapproved");
    fs::create_dir(&unrelated).unwrap();
    let neighbor = fixtures::materialize(
        Path::new(PACKAGE),
        &root.join("0-neighbor"),
        &unrelated,
        CaptureSourceKind::ClaudeJsonl,
    );
    let last = sources
        .iter()
        .find(|r| r.source_kind == SourceKind::ClaudeJsonl)
        .unwrap();
    let projects = Path::new(&last.path).parent().unwrap();
    let mut paths = Vec::new();
    for n in 0..511 {
        let path = projects.join(format!("store-{n}"));
        fs::create_dir(&path).unwrap();
        paths.push(path);
    }
    paths.insert(12, projects.join("unreadable"));
    paths.push(neighbor.clone());
    paths.push(PathBuf::from(&last.path));
    let mut discovery = sources::RootDiscovery::synthetic(
        paths
            .into_iter()
            .map(|path| SourceSelection {
                source_kind: SourceKind::ClaudeJsonl,
                path: path.to_str().unwrap().into(),
            })
            .collect(),
    );
    let generation = store.repository_policy_snapshot().unwrap().generation;
    let mut inventory = source_scan::Inventory::new(HashSet::new(), generation);
    let mut ordered = Vec::new();
    while inventory.coverage.discovering {
        // Exhaust the first page budget after one lookup. The last store must
        // still reach the receipt checks without repeating the first lookup.
        let budget = std::cell::Cell::new(true);
        let page = discovery
            .next_page(
                &BTreeSet::new(),
                &|| true,
                &|| budget.get(),
                &mut |selection| {
                    budget.set(!ordered.is_empty());
                    source_scan::scope_at(owner, selection.source_kind, Path::new(&selection.path))
                        .map(Some)
                },
            )
            .unwrap();
        if ordered.is_empty() {
            assert_eq!(page.roots.len(), 1);
            assert!(!page.complete);
        }
        assert!(page.roots.len() <= sources::ROOT_PAGE_SIZE);
        ordered.extend(page.roots.iter().cloned());
        inventory
            .admit_page(store, owner, page, &|| Some(()))
            .unwrap();
    }
    assert_eq!(inventory.roots.len(), 513);
    assert!(inventory.coverage.gaps.remove(&CoverageGap::SourceAccess));
    assert!(inventory.projects.contains(&last.source_scope_id));
    assert_eq!(ordered.pop().as_ref(), Some(last));
    assert_eq!(ordered.len(), 512);
    let neighbor = ordered
        .iter()
        .find(|r| Path::new(&r.path) == neighbor)
        .unwrap()
        .clone();
    let mut other_roots: Vec<_> = sources
        .iter()
        .filter(|r| r.source_kind != SourceKind::ClaudeJsonl)
        .cloned()
        .collect();
    ordered.extend(other_roots.iter().cloned());
    approve_project(queue, workspace, project, &ordered, Some(binding)).await;
    let policy = queue.load_policy(owner).await.unwrap();
    assert!(
        policy
            .approvals
            .iter()
            .all(|grant| grant.source_scope != last.source_scope_id)
    );
    // Until the other approved IDs are accounted for, the new path could
    // belong to a replacement. No store can inherit the old approval.
    let (pending, _) = worker::pending_projects(&policy, &inventory.projects);
    assert!(matches!(
        worker::eligible_projects(&policy, &mut inventory, pending),
        Err(CoverageGap::SourceAccess)
    ));
    let foreign = root.join("new-home/projects/foreign");
    fs::create_dir_all(&foreign).unwrap();
    let rejected = source_scan::scope_at(owner, SourceKind::ClaudeJsonl, &foreign).unwrap();
    other_roots.push(RootScope {
        path: foreign.to_str().unwrap().into(),
        source_kind: SourceKind::ClaudeJsonl,
        source_scope_id: rejected.clone(),
    });
    inventory
        .admit_page(
            store,
            owner,
            sources::RootPage {
                roots: other_roots,
                complete: true,
                partial: false,
            },
            &|| Some(()),
        )
        .unwrap();
    assert!(inventory.coverage.gaps.is_empty());
    let (pending, folders) = worker::pending_projects(&policy, &inventory.projects);
    assert_eq!(
        pending,
        BTreeSet::from([last.source_scope_id.clone(), rejected.clone()])
    );
    let mut groups = worker::eligible_projects(&policy, &mut inventory, pending).unwrap();
    assert!(inventory.coverage.gaps.contains(&CoverageGap::SourceAccess));
    assert_eq!(groups.len(), 1);
    let group = groups.pop().unwrap();
    assert_eq!(Some(group.home), source_scan::project_home(owner, projects));
    let scopes = BTreeSet::from_iter(group.scopes);
    assert_eq!(scopes, BTreeSet::from([last.source_scope_id.clone()]));
    let id = folders.keys().next().unwrap().clone();
    assert_eq!(group.folders, BTreeSet::from([id.clone()]));
    assert_eq!(&folders[&id], workspace);
    let workspace = workspace.clone();
    let scope = last.source_scope_id.clone();
    queue
        .write(move |tx| {
            let mut stale = workspace.clone();
            stale.membership_generation = Some("stale".into());
            let extend = |revision, destination| {
                Queue::extend_folder_scopes_in(
                    tx,
                    &workspace.owner,
                    revision,
                    &BTreeMap::from([(id.clone(), destination)]),
                    &scopes,
                )
            };
            assert!(extend(policy.revision, stale).is_err());
            assert!(extend(policy.revision - 1, workspace.clone()).is_err());
            let updated = extend(policy.revision, workspace.clone())?;
            assert!(updated.revision > policy.revision);
            let (pending, _) = worker::pending_projects(&updated, &inventory.projects);
            assert_eq!(pending, BTreeSet::from([rejected.clone()]));
            assert!(
                worker::eligible_projects(&updated, &mut inventory, pending)
                    .unwrap()
                    .is_empty()
            );
            assert!(
                PolicyStore::load_for_scope(tx, &workspace.owner, &rejected)?
                    .approvals
                    .is_empty()
            );
            let updated = PolicyStore::load_for_scope(tx, &workspace.owner, &scope)?;
            assert!(
                updated
                    .approvals
                    .iter()
                    .any(|grant| grant.source_scope == scope)
            );
            assert!(
                updated
                    .approvals
                    .iter()
                    .all(|grant| grant.approved_at_ms == APPROVED_AT)
            );
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
    neighbor
}

async fn assert_reviewed_folder_receipts(mode: selection::Mode) {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::tests::desktop_profile_with(&temp, seed_legacy_data);
    let project = root.join("empty-project");
    fs::create_dir(&project).unwrap();
    let git = project.join(".git");
    if matches!(mode, selection::Mode::Settings) {
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::create_dir(git.join("refs")).unwrap();
        // Keep the checkout boundary stable until the first commit is available.
        fs::write(git.join("HEAD"), "ref: refs/heads/main\n").unwrap();
    }
    let server = loopback::Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state.part_origin = Some(server.service.resource.replace("127.0.0.1", "localhost"));
        state.attempt_expires_at = Some("2099-01-01T00:00:00Z".into());
    }
    let owner = PolicyOwner {
        issuer: server.service.issuer.clone(),
        resource: server.service.resource.clone(),
        account_id: "synthetic-account".into(),
    };
    let workspace = Workspace {
        owner: owner.clone(),
        id: "synthetic-personal".into(),
        membership_generation: None,
    };
    let database = crate::store::database_path(&root);
    let old_spool = root.join("cloud-capture-v1");
    fs::create_dir(&old_spool).unwrap();
    let old_chunk = old_spool.join("old-chunk.gz");
    fs::write(&old_chunk, b"synthetic prerelease spool").unwrap();
    let store = crate::store::Store::open(&root).unwrap();
    store.initialize_cloud_setup().unwrap();
    store
        .update_cloud_draft(&owner.account_id, &workspace.id, |_| {
            Ok(Some(r#"{"screen":"folders"}"#.into()))
        })
        .unwrap();
    let binding = Binding {
        account_id: owner.account_id.clone(),
        destination_id: workspace.id.clone(),
        grant_id: "synthetic-grant".into(),
        grant_expires_at: APPROVED_AT / 1000 + 1000,
    };
    let onboarding = matches!(mode, selection::Mode::Onboarding);
    let queue = open_queue(database.clone()).await.unwrap();
    let (policy, saved) = load(&queue, &owner).await.unwrap();
    assert!(policy.approvals.is_empty());
    assert!(saved.selection.roots.is_empty());
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    drop(queue);
    let queue = open_queue(database.clone()).await.unwrap();
    let mut sources = materialize_sources(&root, &project, &owner);
    // The selected folder is empty at approval. Add its first Pi session
    // after reopening the queue under the same approved store identity.
    let pi_store = sources
        .iter()
        .find(|source| source.source_kind == SourceKind::PiJsonl)
        .cloned()
        .unwrap();
    let journal =
        Path::new(&pi_store.path).join("2026-01-01T00-00-00-000Z_synthetic-pi-session.jsonl");
    let pending_journal = fs::read(&journal).unwrap();
    fs::remove_file(&journal).unwrap();
    if onboarding {
        let neighbor = approve_large_inventory(
            &queue,
            &store,
            &root,
            &project,
            &workspace,
            &sources,
            binding.clone(),
        )
        .await;
        sources.push(neighbor);
    } else {
        approve_project(&queue, &workspace, &project, &sources, None).await;
    }
    let queue = open_queue(database.clone()).await.unwrap();
    let draft =
        SavedDraft::decode(store.cloud_draft(&owner.account_id, &workspace.id).unwrap()).unwrap();
    let expected_screen = if onboarding {
        Screen::Complete
    } else {
        Screen::Folders
    };
    assert!(draft.screen_for(&binding.draft_grant()) == expected_screen);
    fs::write(journal, pending_journal).unwrap();
    seed_pi_child(Path::new(&pi_store.path), &project);
    let pi_child_source = format!("{}/pi/{PI_CHILD_ID}", pi_store.source_scope_id);
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    let (later, first): (Vec<_>, Vec<_>) = sources
        .iter()
        .cloned()
        .partition(|source| onboarding && source.source_kind == SourceKind::ClaudeJsonl);
    let mut expected = scan_sources(&queue, &owner, first).await;
    let expected_ids = [
        ("synthetic-main-session", None),
        ("synthetic-main-session", Some("synthetic-worker")),
        (CODEX_ROOT_ID, None),
        (CODEX_CHILD_ID, None),
        ("synthetic-pi-session", None),
        (PI_PARENT_ID, None),
        (PI_CHILD_ID, None),
        ("synthetic-opencode-session", None),
        ("synthetic-ide-composer", None),
        (fixtures::CURSOR_DESKTOP_SESSION_ID, None),
        (fixtures::CURSOR_CLI_SESSION_ID, None),
    ];
    let count = expected_ids.len();
    let confirmation_count = u64::try_from(count).unwrap();
    assert_eq!(
        queue.policy_progress(&owner).await.unwrap().uploads_left,
        expected.len()
    );

    let service = server.service.clone();
    let account = owner.account_id.clone();
    let confirmations = || {
        let service = service.clone();
        let account = account.clone();
        queue.read(move |tx| {
            Queue::upload_progress_in(tx, &service, &account)
                .map(|progress| progress.awaiting_confirmation)
        })
    };
    assert_eq!(confirmations().await.unwrap(), 0);
    let receipts = ReceiptLog::default();
    let worker = Runtime::open(
        queue.clone(),
        root.join("current-spool"),
        Limits::default(),
        worker::providers(),
        HttpTransportFactory::new(
            server.service.clone(),
            Arc::new(authority::DesktopAuthority::for_test(
                store.clone(),
                owner.clone(),
                workspace.id.clone(),
            )),
        )
        .unwrap(),
    )
    .await
    .unwrap()
    .with_observer(Arc::new(receipts.clone()));
    let release = server.stall_first_put(loopback::ANY_CAPTURE);
    server.state.lock().unwrap().hold_integrity = true;
    let (stop, stopping) = watch::channel(false);
    let task = tokio::spawn(worker.run(stopping));
    tokio::time::timeout(Duration::from_secs(15), async {
        while server.state.lock().unwrap().put_order.is_empty() {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the worker should send the first part");
    assert!(queue.policy_progress(&owner).await.unwrap().uploads_left > 0);
    // The last project and its unrelated neighbor can finish discovery
    // while another store still has an active upload.
    if onboarding {
        let found = scan_sources(&queue, &owner, later).await;
        assert_eq!(found.len(), 2);
        expected.extend(found);
    }
    assert_eq!(expected.len(), count);
    for (native_id, child) in expected_ids {
        assert!(
            expected
                .values()
                .any(|(id, agent)| id == native_id && agent.as_deref() == child)
        );
    }
    assert_eq!(
        queue.policy_progress(&owner).await.unwrap().uploads_left,
        count
    );
    release.add_permits(1);
    // A slow host can take more than 20 seconds for the batch. Only a
    // new capture ID counts as progress, so retries cannot hide a stall.
    let mut finalized = BTreeSet::new();
    let mut last_progress = tokio::time::Instant::now();
    while finalized.len() < count {
        let previous = finalized.len();
        finalized.extend(server.state.lock().unwrap().finalizations.iter().cloned());
        if finalized.len() > previous {
            last_progress = tokio::time::Instant::now();
            continue;
        }
        assert!(
            last_progress.elapsed() < Duration::from_secs(20),
            "finalization stalled after {previous} of {count} uploads"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(finalized.len(), count);
    let mut changes = queue.subscribe_changes();
    tokio::time::timeout(Duration::from_secs(5), async {
        while confirmations().await.unwrap() != confirmation_count {
            changes.changed().await.unwrap();
        }
    })
    .await
    .expect("the queue should persist all finalization replies");
    assert!(receipts.0.lock().unwrap().is_empty());
    assert_eq!(
        queue.policy_progress(&owner).await.unwrap().uploads_left,
        count
    );
    server.state.lock().unwrap().hold_integrity = false;
    for id in finalized {
        server.accept_integrity(&id);
    }
    tokio::time::timeout(Duration::from_secs(20), async {
        while queue.policy_progress(&owner).await.unwrap().uploads_left > 0 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("all receipts should finish");
    assert_eq!(confirmations().await.unwrap(), 0);
    stop.send(true).unwrap();
    task.await.unwrap().unwrap();
    let proofs = std::mem::take(&mut *receipts.0.lock().unwrap());
    assert_eq!(proofs.len(), count);
    assert_eq!(
        proofs
            .iter()
            .map(|proof| &proof.source_id)
            .collect::<BTreeSet<_>>(),
        expected.keys().collect::<BTreeSet<_>>()
    );
    status::integration_tests::assert_receipts_publish_during_discovery(
        &queue,
        owner.clone(),
        binding,
        proofs,
    )
    .await;
    let reservations = server.state.lock().unwrap().reserves.clone();
    assert_eq!(reservations.len(), count);
    for (request, _) in reservations {
        let (native_id, _) = expected.remove(&request.identity.source_id).unwrap();
        assert_eq!(request.native_session_id, native_id);
        assert_eq!(request.identity.account_id, owner.account_id);
        assert_eq!(request.identity.destination_id, workspace.id);
        let receipt = queue
            .status(&request.identity.capture_id)
            .await
            .unwrap()
            .unwrap()
            .receipt
            .unwrap();
        assert_eq!(receipt.status.identity, request.identity);
        assert!(receipt.status.integrity_accepted);
        if native_id == PI_CHILD_ID {
            assert_eq!(receipt.status.identity.source_id, pi_child_source);
        }
    }
    assert!(expected.is_empty());
    let queue = open_queue(database).await.unwrap();
    scan_sources(&queue, &owner, sources.clone()).await;
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    if onboarding {
        let opencode = sources
            .iter()
            .find(|source| source.source_kind == SourceKind::OpenCodeSqliteV2)
            .unwrap();
        assert_late_opencode_index(&queue, &owner, &store, opencode).await;
    }
    if !onboarding {
        fs::write(git.join("HEAD"), format!("{}\n", "a".repeat(40))).unwrap();
        // Simulate receipts from a host that could not observe this checkout.
        queue
            .write(|tx| {
                tx.execute(
                    "UPDATE sync_delivery_policy SET evidence = CAST(
                    json_set(CAST(evidence AS TEXT), '$.checkout_scan_version', 1) AS BLOB)",
                    [],
                )?;
                Ok::<_, anyhow::Error>(())
            })
            .await
            .unwrap();
        for _ in 0..2 {
            scan_sources(&queue, &owner, sources.clone()).await;
            assert_eq!(
                queue.policy_progress(&owner).await.unwrap().uploads_left,
                count
            );
        }
        let worker = Runtime::open(
            queue.clone(),
            root.join("current-spool"),
            Limits::default(),
            worker::providers(),
            HttpTransportFactory::new(
                server.service.clone(),
                Arc::new(authority::DesktopAuthority::for_test(
                    store.clone(),
                    owner.clone(),
                    workspace.id.clone(),
                )),
            )
            .unwrap(),
        )
        .await
        .unwrap();
        let (stop, stopping) = watch::channel(false);
        let task = tokio::spawn(worker.run(stopping));
        tokio::time::timeout(Duration::from_secs(30), async {
            while queue.policy_progress(&owner).await.unwrap().uploads_left > 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("all checkout updates should finish");
        stop.send(true).unwrap();
        task.await.unwrap().unwrap();
        assert_eq!(server.state.lock().unwrap().reserves.len(), count * 2);
        fs::write(git.join("HEAD"), format!("{}\n", "b".repeat(40))).unwrap();
        scan_sources(&queue, &owner, sources).await;
        assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    }
    assert_eq!(fs::read(old_chunk).unwrap(), b"synthetic prerelease spool");
    let legacy = queue
        .read(|tx| {
            Ok::<_, anyhow::Error>((
                tx.query_row("SELECT draft_json FROM cloud_setup", [], |row| {
                    row.get::<_, String>(0)
                })?,
                tx.query_row("SELECT record_json FROM cloud_capture_request", [], |row| {
                    row.get::<_, String>(0)
                })?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(legacy.0, LEGACY_DRAFT);
    assert_eq!(legacy.1, LEGACY_REQUEST);
}
