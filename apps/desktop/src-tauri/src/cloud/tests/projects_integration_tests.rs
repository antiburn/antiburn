use super::*;
use crate::cloud::{
    auth::{
        self, AccountSession, Config, EligibleWorkspace, TokenRequest, Tokens, Transport, Vault,
    },
    engine::Engine,
    state::StateStore,
};
use std::{fs, sync::Arc};

const ORIGIN: &str = "https://api.example";

#[test]
fn settings_project_removes_unavailable_bindings_by_exact_folder_and_group_id() {
    let main = "/unavailable/project";
    let worktree = "/unavailable/worktree";
    let saved = [
        ProjectSelection {
            source_kind: SourceKind::OpenCodeSqliteV2,
            source_path: "/unavailable/opencode.db".into(),
            project_path: main.into(),
        },
        ProjectSelection {
            source_kind: SourceKind::ClaudeJsonl,
            source_path: "/unavailable/claude".into(),
            project_path: worktree.into(),
        },
    ];
    let id = group_id("native", main);
    assert_eq!(
        group_projects_to_remove(&id, &[worktree.into()], &saved, &HashSet::new()).unwrap(),
        saved.iter().cloned().collect()
    );
    assert!(group_projects_to_remove(&id, &[], &saved, &HashSet::new()).is_err());
    let mut overlapping = saved.to_vec();
    overlapping.push(ProjectSelection {
        project_path: "/unavailable".into(),
        ..saved[0].clone()
    });
    assert!(
        group_projects_to_remove(&id, &[worktree.into()], &overlapping, &HashSet::new()).is_err()
    );
}

struct Authority;

impl Transport for Authority {
    fn exchange(&self, _: &Config, _: &TokenRequest<'_>) -> Result<Tokens, auth::Failure> {
        Ok(Tokens {
            access_token: "synthetic-access".into(),
            refresh_token: "synthetic-refresh".into(),
            expires_in: 900,
            token_type: "Bearer".into(),
            grant_id: "synthetic-grant".into(),
            user_id: "synthetic-user".into(),
            legacy_workspace_claim: false,
            grant_expires_at: "1970-01-01T02:46:40Z".into(),
            scope: "capture:write".into(),
            resource: ORIGIN.into(),
            iss: ORIGIN.into(),
        })
    }
    fn session(&self, _: &Config, _: &str) -> Result<AccountSession, auth::Failure> {
        Ok(crate::cloud::tests::session().into())
    }
    fn workspaces(&self, _: &Config, _: &str) -> Result<Vec<EligibleWorkspace>, auth::Failure> {
        Ok(vec![EligibleWorkspace {
            workspace: crate::cloud::tests::session().workspace,
            membership_generation: None,
            github_organization: None,
        }])
    }
    fn revoke(&self, _: &Config, _: &str) -> Result<(), auth::Failure> {
        Ok(())
    }
}

struct Fixture {
    directory: tempfile::TempDir,
    store: Store,
    engine: Engine,
    cache: Cache,
    source: SourceSelection,
    project: String,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let base = directory.path().canonicalize().unwrap();
        let source_parent = base.join("custom-provider");
        let project = base.join("project");
        fs::create_dir(&source_parent).unwrap();
        fs::create_dir(&project).unwrap();
        let database = source_parent.join("custom.db");
        let connection = rusqlite::Connection::open(&database).unwrap();
        connection
            .execute_batch(include_str!(
                "../../../../../../fixtures/cloud/opencode/current.sql"
            ))
            .unwrap();
        connection
            .execute(
                "UPDATE session_v2 SET directory=?1",
                [project.to_str().unwrap()],
            )
            .unwrap();
        drop(connection);
        let store = Store::open(&base).unwrap();
        store.initialize_cloud_setup().unwrap();
        let vault: Box<dyn Vault> = Box::new(Arc::new(crate::cloud::tests::MemoryVault::default()));
        let mut engine = Engine::new(
            Config::parse(ORIGIN, ORIGIN),
            vault,
            Box::new(Authority),
            StateStore::new(&base),
        )
        .with_clock(|| 100);
        let (_, _listener, attempt) = engine.begin(100, 0).unwrap();
        engine
            .callback(
                &attempt,
                auth::Callback::Code("synthetic".into()),
                100,
                || true,
            )
            .unwrap();
        let project = project.to_str().unwrap().to_owned();
        let mut cache = Cache::default();
        cache.contexts.insert(
            ("native".into(), project.clone()),
            (
                Instant::now(),
                Context {
                    is_repository: false,
                    remote: None,
                    main: project.clone(),
                    folders: vec![project.clone()],
                    complete: true,
                },
            ),
        );
        Self {
            directory,
            store,
            engine,
            cache,
            project,
            source: SourceSelection {
                source_kind: SourceKind::OpenCodeSqliteV2,
                path: database.to_str().unwrap().into(),
            },
        }
    }

    fn binding(&self) -> DestinationBinding {
        DestinationBinding {
            account_id: "synthetic-user".into(),
            destination_id: "synthetic-personal".into(),
        }
    }

    fn save_source(&self, account: &str, destination: &str, selected: bool) {
        let draft = Draft {
            folders: vec![Folder {
                source_kind: self.source.source_kind,
                path: self.source.path.clone(),
                selected,
                ..Folder::default()
            }],
            ..Draft::default()
        };
        self.store
            .save_cloud_draft(
                account,
                destination,
                &serde_json::to_string(&draft).unwrap(),
            )
            .unwrap();
    }

    fn discover(&mut self, known: Vec<SourceSelection>) -> Discovery {
        let binding = self.binding();
        discover_projects(
            &self.store,
            &mut self.cache,
            self.engine.session().unwrap(),
            &binding,
            None,
            ((known, false), false),
            &|| true,
        )
        .unwrap()
    }
}

/// Store one retained session with explicit CWD provenance.
fn record_project(fixture: &Fixture, id: &str, cwd: &Path) {
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
            recorded_cwd,first_seen_at,last_seen_at,updated_at_epoch)
         VALUES('native','pi',?1,'file',?1,?2,?2,'synthetic','synthetic',1)",
            rusqlite::params![id, cwd.to_str().unwrap()],
        )
        .unwrap();
}

/// Initialize local Git data without a network operation or user configuration.
fn git_project(path: &Path, args: &[&str]) {
    let output = std::process::Command::new("git")
        .current_dir(path)
        .args([
            "-c",
            "user.name=Synthetic",
            "-c",
            "user.email=synthetic@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.hooksPath=/dev/null",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn onboarding_previews_a_verified_folder_before_the_inventory() {
    let mut fixture = Fixture::new();
    let binding = fixture.binding();
    let known = vec![fixture.source.clone()];
    let session = fixture.engine.session().unwrap();
    let preview = discover_projects_for_surface(
        &fixture.store,
        &mut fixture.cache,
        session,
        &binding,
        None,
        ((known.clone(), false), ("onboarding", true)),
        &|| true,
    )
    .unwrap();
    assert!(preview.preview);
    assert!(!preview.partial);
    let group = &preview.groups[0];
    assert!(group.capture_supported);
    assert!(!group.can_open);
    assert_eq!(group.projects.len(), 1);
    let listing = &fixture.cache.listings[&("onboarding", true)];
    assert!(listing.witnesses.is_empty());
    assert!(listing.members.is_empty());
    assert!(listing.folder_locations.is_empty());
    assert_eq!(listing.position.root, 0);
    assert!(listing.position.after.is_none());

    let wrong = DestinationBinding {
        account_id: "another-account".into(),
        destination_id: binding.destination_id.clone(),
    };
    assert!(
        discover_projects_for_surface(
            &fixture.store,
            &mut fixture.cache,
            session,
            &wrong,
            preview.next_cursor.as_ref(),
            ((Vec::new(), false), ("onboarding", true)),
            &|| true,
        )
        .is_err()
    );
    let final_page = discover_projects_for_surface(
        &fixture.store,
        &mut fixture.cache,
        session,
        &binding,
        preview.next_cursor.as_ref(),
        ((Vec::new(), false), ("onboarding", true)),
        &|| true,
    )
    .unwrap();
    assert!(!final_page.preview);
    assert!(final_page.next_cursor.is_none());
    let final_group = &final_page.groups[0];
    assert_eq!(final_group.id, group.id);
    assert_eq!(final_group.projects, group.projects);
    assert!(final_group.capture_session_count > group.capture_session_count);
    assert!(final_group.can_open);
    assert!(
        discover_projects_for_surface(
            &fixture.store,
            &mut fixture.cache,
            session,
            &binding,
            preview.next_cursor.as_ref(),
            ((Vec::new(), false), ("onboarding", true)),
            &|| true,
        )
        .is_err()
    );
}

#[test]
fn onboarding_preview_cursor_expires_when_folder_policy_changes() {
    let mut fixture = Fixture::new();
    let binding = fixture.binding();
    let session = fixture.engine.session().unwrap();
    let path = fixture.project.as_str();
    fixture.store.add_scan_root(path).unwrap();
    let preview = discover_projects_for_surface(
        &fixture.store,
        &mut fixture.cache,
        session,
        &binding,
        None,
        ((vec![fixture.source.clone()], false), ("onboarding", true)),
        &|| true,
    )
    .unwrap();
    assert!(preview.preview);

    fixture.store.set_scan_root_enabled(path, false).unwrap();
    assert!(
        discover_projects_for_surface(
            &fixture.store,
            &mut fixture.cache,
            session,
            &binding,
            preview.next_cursor.as_ref(),
            ((Vec::new(), false), ("onboarding", true)),
            &|| true,
        )
        .is_err()
    );
}

#[test]
fn onboarding_with_no_preview_candidate_runs_the_full_inventory() {
    let mut fixture = Fixture::new();
    let binding = fixture.binding();
    let page = discover_projects_for_surface(
        &fixture.store,
        &mut fixture.cache,
        fixture.engine.session().unwrap(),
        &binding,
        None,
        ((Vec::new(), false), ("onboarding", true)),
        &|| true,
    )
    .unwrap();
    assert!(!page.preview);
    assert!(!page.partial);
    assert!(page.next_cursor.is_none());
    assert!(page.groups.is_empty());
}

fn write_preview_codex_session(root: &Path, id: &str, header: &str) {
    fs::write(
        root.join(format!("rollout-2026-11-19T12-00-00-{id}.jsonl")),
        format!("{header}\n"),
    )
    .unwrap();
}

#[test]
fn onboarding_preview_counts_invalid_file_opens_against_its_budget() {
    let fixture = Fixture::new();
    let root = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("codex");
    fs::create_dir(&root).unwrap();
    let id = "10000000-1234-1234-1234-123456789abc";
    write_preview_codex_session(
        &root,
        id,
        &serde_json::json!({"type":"session_meta", "payload":{"id":id,"cwd":fixture.project}})
            .to_string(),
    );
    for id in [
        "20000000-1234-1234-1234-123456789abc",
        "30000000-1234-1234-1234-123456789abc",
    ] {
        write_preview_codex_session(&root, id, "{}");
    }
    let root = root.to_str().unwrap();
    let kind = SourceKind::CodexJsonl;
    assert!(
        sync::preview_root_candidates(kind, root, 2, &|| true)
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        sync::preview_root_candidates(kind, root, 3, &|| true)
            .unwrap()
            .len(),
        1
    );
    let full = sync::discover_root_page(kind, root, None, 2).unwrap();
    assert!(full.partial);
    assert_eq!(full.candidates.len(), 1);
}

#[test]
fn onboarding_previews_a_folder_from_a_large_codex_date_tree() {
    let mut fixture = Fixture::new();
    let root = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("codex");
    fs::create_dir(&root).unwrap();
    for index in 0..300 {
        let day = root.join(format!("2026/11/{:02}", index / 30 + 1));
        fs::create_dir_all(&day).unwrap();
        let id = format!("10000000-1234-1234-1234-{index:012x}");
        write_preview_codex_session(
            &day,
            &id,
            &serde_json::json!({"type":"session_meta", "payload":{"id":id,"cwd":fixture.project}})
                .to_string(),
        );
    }
    let binding = fixture.binding();
    let source = SourceSelection {
        source_kind: SourceKind::CodexJsonl,
        path: root.to_str().unwrap().into(),
    };
    let page = discover_projects_for_surface(
        &fixture.store,
        &mut fixture.cache,
        fixture.engine.session().unwrap(),
        &binding,
        None,
        ((vec![source], false), ("onboarding", true)),
        &|| true,
    )
    .unwrap();
    assert!(page.preview);
    assert!(!page.partial);
    assert!(page.next_cursor.is_some());
    assert_eq!(page.groups.len(), 1);
    assert!(page.groups[0].capture_supported);
}

#[test]
fn onboarding_preview_checks_the_initial_path_first_and_limits_secondary_paths() {
    let fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let source_path = base.join("claude");
    let repository = base.join("zz-repository");
    let initial = base.join("zzz-initial");
    for path in [&source_path, &repository, &initial] {
        fs::create_dir(path).unwrap();
    }
    git_project(&repository, &["init", "-q"]);
    git_project(
        &repository,
        &["commit", "--allow-empty", "-qm", "Synthetic"],
    );
    let secondary: Vec<_> = (0..8)
        .map(|index| {
            let path = base.join(format!("a-secondary-{index}"));
            fs::create_dir(&path).unwrap();
            path
        })
        .collect();
    let source = SourceSelection {
        source_kind: SourceKind::ClaudeJsonl,
        path: source_path.to_str().unwrap().into(),
    };
    let binding = fixture.binding();

    for (initial_path, expect_preview) in [(&initial, true), (&base.join("missing"), false)] {
        let transcript: String = std::iter::once(initial_path)
            .chain(secondary.iter())
            .chain(std::iter::once(&repository))
            .map(|cwd| {
                format!(
                    "{}\n",
                    serde_json::json!({"type":"user", "sessionId":"synthetic-claude", "cwd":cwd})
                )
            })
            .collect();
        fs::write(source_path.join("synthetic-claude.jsonl"), transcript).unwrap();
        let discovery = discover_projects_for_surface(
            &fixture.store,
            &mut Cache::default(),
            fixture.engine.session().unwrap(),
            &binding,
            None,
            ((vec![source.clone()], false), ("onboarding", true)),
            &|| true,
        )
        .unwrap();
        assert_eq!(discovery.preview, expect_preview);
        assert!(!discovery.partial);
        assert_eq!(discovery.next_cursor.is_some(), expect_preview);
        assert_eq!(discovery.groups.len(), 1);
        let expected = if expect_preview {
            &initial
        } else {
            &repository
        };
        assert_eq!(Path::new(&discovery.groups[0].path), expected);
        assert!(discovery.groups[0].capture_supported);
    }
}

#[test]
fn onboarding_preview_checks_account_between_empty_provider_roots() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let roots = ["first", "second"].map(|name| {
        let path = base.join(name);
        fs::create_dir(&path).unwrap();
        SourceSelection {
            source_kind: SourceKind::CodexJsonl,
            path: path.to_str().unwrap().into(),
        }
    });
    let binding = fixture.binding();
    let checks = std::cell::Cell::new(0);
    let grants = HashSet::new();
    let paths = ProjectPaths::new(&grants);
    let preview = preview_project_group(&mut fixture.cache, &binding, &roots, &paths, &|| {
        let previous = checks.replace(checks.get() + 1);
        previous == 0
    });
    assert!(preview.is_none());
    assert_eq!(checks.get(), 2);
}

#[test]
fn checkout_common_directory_is_shared_by_siblings_and_refreshed_between_batches() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let main = root.join("main");
    let submodule_source = root.join("module-source");
    for path in [&main, &submodule_source] {
        fs::create_dir(path).unwrap();
        git_project(path, &["init", "-q"]);
        git_project(path, &["commit", "--allow-empty", "-qm", "Synthetic"]);
    }
    git_project(
        &main,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            submodule_source.to_str().unwrap(),
            "module",
        ],
    );
    let linked = root.join("linked");
    git_project(
        &main,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    let sibling_paths = [linked.join("first"), linked.join("second")];
    let nested = linked.join("nested");
    for path in sibling_paths.iter().chain([&nested]) {
        fs::create_dir(path).unwrap();
    }
    git_project(&nested, &["init", "-q"]);
    git_project(&nested, &["commit", "--allow-empty", "-qm", "Synthetic"]);

    let grants = HashSet::new();
    let mut repository_cache = RepositoryCache::default();
    let mut resolve = |path: &Path| {
        context(
            "native",
            path.to_str().unwrap(),
            &grants,
            Some(&mut repository_cache),
            |_| true,
        )
    };
    for path in &sibling_paths {
        let result = resolve(path);
        assert!(result.is_repository);
        assert_eq!(Path::new(&result.main), main);
    }
    assert_eq!(Path::new(&resolve(&nested).main), nested);
    let submodule = main.join("module");
    let submodule_context = resolve(&submodule);
    assert_eq!(Path::new(&submodule_context.main), submodule);
    assert!(!submodule_context.is_repository);
    assert_eq!(repository_cache.common_dir_reads, 2);

    let denied = context(
        "native",
        sibling_paths[0].to_str().unwrap(),
        &grants,
        Some(&mut repository_cache),
        |path| path != main,
    );
    assert!(!denied.is_repository);
    assert!(!denied.complete);
    assert_eq!(repository_cache.common_dir_reads, 2);

    let mut next_batch = RepositoryCache::default();
    let denied_checkout = context(
        "native",
        sibling_paths[0].to_str().unwrap(),
        &grants,
        Some(&mut next_batch),
        |path| path != linked,
    );
    assert!(!denied_checkout.is_repository);
    assert_eq!(next_batch.common_dir_reads, 0);
    let result = context(
        "native",
        sibling_paths[0].to_str().unwrap(),
        &grants,
        Some(&mut next_batch),
        |_| true,
    );
    assert_eq!(Path::new(&result.main), main);
    assert_eq!(next_batch.common_dir_reads, 1);
}

#[test]
fn checkout_common_directory_retries_an_unsuccessful_lookup() {
    let directory = tempfile::tempdir().unwrap();
    let checkout = directory.path().canonicalize().unwrap();
    let mut cache = RepositoryCache::default();
    tauri::async_runtime::block_on(async {
        assert_eq!(
            RepositoryCache::common_dir(Some(&mut cache), &checkout).await,
            None
        );
        assert!(cache.common_dirs.is_empty());
        git_project(&checkout, &["init", "-q"]);
        for _ in 0..2 {
            assert_eq!(
                RepositoryCache::common_dir(Some(&mut cache), &checkout).await,
                Some(checkout.join(".git")),
            );
        }
    });
    assert_eq!(cache.common_dir_reads, 2);
}

#[test]
fn matching_clones_and_worktrees_share_review_and_require_current_exact_members() {
    let mut fixture = Fixture::new();
    fixture.cache = Cache::default();
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let root = fixture.directory.path().canonicalize().unwrap();
    let main = PathBuf::from(&fixture.project);
    let clone = root.join("z-second-clone");
    let fork = root.join("z-fork");
    let worktree = root.join("linked");
    for (path, origin) in [
        (&main, "https://github.com/Example-Org/Studio.git"),
        (&clone, "git@github.com:example-org/studio.git"),
        (&fork, "ssh://git@github.com/different-org/studio.git"),
    ] {
        fs::create_dir_all(path).unwrap();
        git_project(path, &["init", "-q"]);
        git_project(path, &["remote", "add", "origin", origin]);
    }
    git_project(&main, &["commit", "--allow-empty", "-qm", "Synthetic"]);
    git_project(
        &main,
        &["worktree", "add", "--detach", worktree.to_str().unwrap()],
    );
    record_project(&fixture, "clone", &clone);
    record_project(&fixture, "fork", &fork);
    for i in 0..PROJECT_PAGE {
        record_project(
            &fixture,
            &format!("other-{i}"),
            &root.join(format!("q-directory-{i:02}")),
        );
    }
    let discovery = fixture.discover(Vec::new());
    assert!(fixture.cache.repositories.is_none());
    let group = discovery
        .groups
        .iter()
        .find(|group| group.github_organization.as_deref() == Some("example-org"))
        .unwrap();
    assert_eq!(group.clone_count, 2);
    assert_eq!(group.worktree_count, 1);
    assert_eq!(group.legacy_group_ids.len(), 2);
    assert!(group.capture_supported);
    assert_eq!(
        group
            .folder_paths
            .iter()
            .map(PathBuf::from)
            .collect::<BTreeSet<_>>(),
        [main.clone(), clone.clone(), worktree].into(),
    );
    let choices = BTreeMap::from([(group.id.clone(), true)]);
    let full = group.projects.iter().cloned().collect::<BTreeSet<_>>();
    let single = full
        .iter()
        .filter(|project| Path::new(&project.project_path) == main)
        .cloned()
        .collect();
    let binding = fixture.binding();
    let mut confirm = |projects: &BTreeSet<_>, retained: &[_]| {
        confirm_project_choices(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &choices,
            projects,
            retained,
            &|| true,
        )
    };
    assert!(confirm(&single, &[]).is_err());
    assert!(confirm(&full, &[]).is_ok());
    assert!(confirm(&single, &single.iter().cloned().collect::<Vec<_>>()).is_ok());
    git_project(
        &clone,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/different-org/studio",
        ],
    );
    assert!(confirm(&full, &[]).is_err());
}

#[tokio::test]
async fn common_dir_cache_cannot_exhaust_metadata_cache_slots() {
    let fixture = Fixture::new();
    let main = &fixture.project;
    git_project(Path::new(main), &["init", "-q"]);
    let mut cache = RepositoryCache {
        common_dirs: (0..RECORDED_CWD_LIMIT)
            .map(|index| {
                (
                    PathBuf::from(format!("checkout-{index}")),
                    PathBuf::from("common"),
                )
            })
            .collect(),
        common_dir_bytes: CACHE_BYTES / 4,
        ..RepositoryCache::default()
    };

    assert!(
        RepositoryCache::read(Some(&mut cache), main)
            .await
            .is_some()
    );
    assert!(matches!(cache.entries.get(main), Some(Some(_))));
}

#[tokio::test]
async fn repository_metadata_failures_are_shared_only_within_a_pass() {
    let fixture = Fixture::new();
    let main = &fixture.project;
    let mut pass = RepositoryCache::default();
    assert!(RepositoryCache::read(Some(&mut pass), main).await.is_none());

    git_project(Path::new(main), &["init", "-q"]);
    assert!(RepositoryCache::read(Some(&mut pass), main).await.is_none());
    assert!(
        RepositoryCache::read(Some(&mut RepositoryCache::default()), main)
            .await
            .is_some()
    );
}

#[test]
fn repository_metadata_is_shared_per_inventory_pass() {
    let mut fixture = Fixture::new();
    let main = PathBuf::from(&fixture.project);
    let nested = main.join("nested");
    fs::create_dir(&nested).unwrap();
    git_project(&main, &["init", "-q"]);
    git_project(
        &main,
        &[
            "remote",
            "add",
            "origin",
            "https://github.com/example/first",
        ],
    );

    let grants = HashSet::new();
    let paths = ProjectPaths::new(&grants);
    fixture.cache = Cache {
        repositories: Some(RepositoryCache::default()),
        ..Cache::default()
    };
    let first = fixture.cache.context("native", &fixture.project, &paths);
    assert!(first.is_repository);
    let first_id = context_group_id("native", &first);

    git_project(
        &main,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/example/second",
        ],
    );
    let nested = nested.to_str().unwrap();
    let same_pass = fixture.cache.context("native", nested, &paths);
    assert!(same_pass.is_repository);
    assert_eq!(context_group_id("native", &same_pass), first_id);
    assert_eq!(same_pass.folders, first.folders);

    record_project(&fixture, "nested", Path::new(nested));
    let (groups, _, _) =
        index_project_groups(&fixture.store, &mut Cache::default(), &paths, &|| true).unwrap();
    assert_eq!(groups.len(), 1);
    assert_ne!(groups.into_values().next().unwrap().id, first_id);
}

#[test]
fn managed_provider_outputs_are_excluded_by_ancestry_and_regular_outputs_are_eligible() {
    let home = Path::new("/Example/home");
    let roots = managed_project_roots(home);
    let managed = antiburn_local::discovery::app_config_dir_in("Claude", home)
        .join("local-agent-mode-sessions/synthetic/outputs");
    let grants = HashSet::new();
    let paths = ProjectPaths {
        homes: Vec::new(),
        managed_roots: roots,
        grants: &grants,
    };
    assert!(!paths.includes("native", managed.to_str().unwrap()));
    assert!(paths.includes("native", "/Example/project/outputs"));
}

#[cfg(target_os = "macos")]
#[test]
fn cloud_discovery_omits_claude_temp_aliases_and_keeps_ordinary_scratchpads() {
    let mut fixture = Fixture::new();
    // SAFETY: getuid has no arguments and does not modify memory.
    let uid = unsafe { libc::getuid() };
    let recorded = [
        format!("/tmp/claude-{uid}"),
        format!("/tmp/claude-{uid}/synthetic/scratchpad"),
        format!("/private/tmp/claude-{uid}"),
        format!("/private/tmp/claude-{uid}/synthetic/scratchpad"),
    ];
    for (index, path) in recorded.iter().enumerate() {
        record_project(&fixture, &format!("managed-{index}"), Path::new(path));
    }
    let ordinary_root = tempfile::tempdir_in("/private/tmp").unwrap();
    let ordinary = ordinary_root.path().join("scratchpad");
    fs::create_dir(&ordinary).unwrap();
    record_project(&fixture, "ordinary", &ordinary);
    let sibling = format!("/private/tmp/claude-{uid}-project/scratchpad");
    record_project(&fixture, "sibling", Path::new(&sibling));

    let result = fixture.discover(vec![]);
    assert!(
        result
            .groups
            .iter()
            .any(|group| Path::new(&group.path) == ordinary)
    );
    assert!(result.groups.iter().any(|group| group.path == sibling));
    for group in result.groups {
        assert!(!recorded.contains(&group.path));
        assert!(
            group
                .folder_paths
                .iter()
                .all(|path| !recorded.contains(path))
        );
    }
    let retained: usize = fixture
        .store
        .lock()
        .query_row(
            "SELECT COUNT(*) FROM session WHERE session_id LIKE 'managed-%'",
            [],
            |row| row.get(0),
        )
        .unwrap();
    assert_eq!(retained, recorded.len());
}

#[test]
fn managed_session_cwds_do_not_consume_the_project_inventory() {
    let fixture = Fixture::new();
    let managed = PathBuf::from("/Example/agent-managed");
    let ordinary = Path::new("/Example/projects/outputs");
    for index in 0..=RECORDED_CWD_LIMIT {
        record_project(
            &fixture,
            &format!("managed-{index}"),
            &managed.join(index.to_string()).join("outputs"),
        );
    }
    record_project(&fixture, "ordinary", ordinary);
    let grants = HashSet::new();
    let paths = ProjectPaths {
        homes: Vec::new(),
        managed_roots: vec![managed],
        grants: &grants,
    };
    let (suggestions, partial) = recorded_suggestions(&fixture.store, &paths, &|| true).unwrap();
    assert!(!partial);
    assert_eq!(suggestions.len(), 1);
    assert_eq!(Path::new(&suggestions[0].cwd), ordinary);
    assert_eq!(suggestions[0].session_count, 1);
}

#[test]
fn repository_identity_rejects_unverified_aliases_and_preserves_other_host_case() {
    assert!(
        repository_origin("https://github.com/EXAMPLE/Studio.git")
            .unwrap()
            .key
            == repository_origin("git@github.com:example/studio")
                .unwrap()
                .key
    );
    for invalid in [
        "https://reader@github.com/example/repo",
        "https://github.com/example/../other/repo",
        "https://github.com/example%2forg/repo",
        "ssh://git@github.com:2222/example/repo",
        "file:///tmp/example/repo",
    ] {
        assert!(repository_origin(invalid).is_none(), "{invalid}");
    }
    let mut with_password = url::Url::parse("https://github.com/example/repo").unwrap();
    with_password.set_password(Some("example")).unwrap();
    assert!(repository_origin(with_password.as_str()).is_none());
    let other = repository_origin("git@git.example:Example/Studio.git").unwrap();
    assert_eq!(other.key, "git.example/Example/Studio");
    assert_eq!(other.github_organization, None);
}

#[test]
fn first_save_checks_current_group_and_explicit_source() {
    let mut fixture = Fixture::new();
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let discovery = fixture.discover(Vec::new());
    let group = &discovery.groups[0];
    let projects = group.projects.iter().cloned().collect();
    let binding = fixture.binding();
    let choices = BTreeMap::from([(group.id.clone(), true)]);
    let unselected = BTreeMap::from([(group.id.clone(), false)]);
    assert!(
        confirm_project_choices(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &unselected,
            &projects,
            &[],
            &|| true,
        )
        .is_err()
    );
    assert!(
        confirm_project_choices(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &choices,
            &projects,
            &[],
            &|| false,
        )
        .is_err()
    );
    assert!(
        confirm_project_choices(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &choices,
            &projects,
            &[],
            &|| true,
        )
        .is_ok()
    );
    fixture.save_source("synthetic-user", "synthetic-personal", false);
    assert!(
        confirm_project_choices(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &choices,
            &projects,
            &[],
            &|| true,
        )
        .is_err()
    );
}

#[test]
fn cloud_project_discovery_selected_custom_opencode_file_produces_groups_without_upload_consent() {
    let mut fixture = Fixture::new();
    let before = fs::read(&fixture.source.path).unwrap();
    let undiscovered = fixture.discover(Vec::new());
    assert!(undiscovered.groups.is_empty());
    assert!(undiscovered.source_roots.is_empty());
    fixture.save_source("synthetic-user", "synthetic-personal", false);
    assert!(fixture.discover(Vec::new()).source_roots.is_empty());
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let discovery = fixture.discover(Vec::new());
    assert!(!discovery.partial);
    assert_eq!(discovery.source_roots, vec![fixture.source.clone()]);
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    assert_eq!(group.path, fixture.project);
    assert!(group.capture_supported);
    assert_eq!(group.capture_session_count, 4);
    assert_eq!(
        group.projects,
        vec![ProjectSelection {
            source_kind: SourceKind::OpenCodeSqliteV2,
            source_path: fixture.source.path.clone(),
            project_path: fixture.project.clone(),
        }]
    );
    assert!(
        fixture
            .store
            .cloud_sync_policy("synthetic-user", "synthetic-personal", ORIGIN)
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .store
            .cloud_sync_jobs("synthetic-user", "synthetic-personal", ORIGIN)
            .unwrap()
            .is_empty()
    );
    assert!(!fixture.directory.path().join("cloud-capture-v1").exists());
    assert_eq!(fs::read(&fixture.source.path).unwrap(), before);
}

#[test]
fn cloud_project_discovery_uses_default_opencode_source_without_saving_consent() {
    let mut fixture = Fixture::new();
    let binding = fixture.binding();
    let known = known_sources(&fixture.store, [PathBuf::from(&fixture.source.path)]).unwrap();
    let discovery = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        fixture.engine.session().unwrap(),
        &binding,
        None,
        (known, false),
        &|| true,
    )
    .unwrap();

    assert!(!discovery.partial);
    assert_eq!(discovery.source_roots, vec![fixture.source.clone()]);
    assert!(discovery.groups.iter().any(|group| group.capture_supported));
    assert!(
        fixture
            .store
            .cloud_draft("synthetic-user", "synthetic-personal")
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .store
            .cloud_sync_policy("synthetic-user", "synthetic-personal", ORIGIN)
            .unwrap()
            .is_none()
    );
}

#[test]
fn cloud_project_discovery_saved_provider_opt_out_overrides_automatic_roots() {
    let mut fixture = Fixture::new();
    fixture.save_source("synthetic-user", "synthetic-personal", false);
    let discovery = fixture.discover(vec![fixture.source.clone()]);
    assert!(discovery.source_roots.is_empty());
    assert!(!discovery.groups.iter().any(|group| group.capture_supported));
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let discovery = fixture.discover(vec![fixture.source.clone(), fixture.source.clone()]);
    assert_eq!(discovery.source_roots, vec![fixture.source.clone()]);
    assert_eq!(discovery.groups[0].capture_session_count, 4);
}

#[test]
fn cloud_project_discovery_does_not_reuse_another_accounts_saved_provider_access() {
    let mut fixture = Fixture::new();
    fixture.save_source("another-account", "synthetic-personal", true);
    fixture.save_source("synthetic-user", "another-workspace", true);
    assert!(fixture.discover(Vec::new()).source_roots.is_empty());
    let wrong = DestinationBinding {
        account_id: "another-account".into(),
        destination_id: "synthetic-personal".into(),
    };
    assert!(
        discover_projects(
            &fixture.store,
            &mut fixture.cache,
            fixture.engine.session().unwrap(),
            &wrong,
            None,
            ((Vec::new(), false), false),
            &|| true
        )
        .is_err()
    );
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let current = fixture.binding();
    assert!(
        discover_projects(
            &fixture.store,
            &mut fixture.cache,
            fixture.engine.session().unwrap(),
            &current,
            None,
            ((Vec::new(), false), false),
            &|| false
        )
        .is_err()
    );
}

#[test]
fn cloud_project_discovery_merges_by_provider_and_canonical_path_with_opt_out_precedence() {
    let fixture = Fixture::new();
    let alias = Path::new(&fixture.source.path)
        .parent()
        .unwrap()
        .join(".")
        .join("custom.db");
    let selected = Folder {
        path: fixture.source.path.clone(),
        source_kind: SourceKind::OpenCodeSqliteV2,
        selected: true,
        ..Folder::default()
    };
    let excluded = Folder {
        path: alias.to_str().unwrap().into(),
        selected: false,
        ..selected.clone()
    };
    let (roots, partial) =
        merge_sources(vec![fixture.source.clone()], &[selected.clone(), excluded]).unwrap();
    assert!(roots.is_empty());
    assert!(!partial);
    let other_provider = Folder {
        source_kind: SourceKind::ClaudeJsonl,
        selected: false,
        ..selected
    };
    let (roots, _) = merge_sources(vec![fixture.source.clone()], &[other_provider]).unwrap();
    assert_eq!(roots, vec![fixture.source.clone()]);
}

#[test]
fn continued_discovery_verifies_later_source_without_approving_it() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let later_project = base.join("later-project");
    let later_db = base.join("later.db");
    fs::create_dir(&later_project).unwrap();
    fs::copy(&fixture.source.path, &later_db).unwrap();
    let original = rusqlite::Connection::open(&fixture.source.path).unwrap();
    original
        .execute(
            "WITH RECURSIVE extra(n) AS (
             VALUES(1) UNION ALL SELECT n+1 FROM extra WHERE n < 600
         )
         INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated)
         SELECT printf('before-%04d',n), 'global', 'synthetic-extra-' || n,
                ?1, '2.3.0', 1, 2 FROM extra",
            [&fixture.project],
        )
        .unwrap();
    let later = rusqlite::Connection::open(&later_db).unwrap();
    later
        .execute(
            "UPDATE session_v2 SET directory=?1",
            [later_project.to_str().unwrap()],
        )
        .unwrap();

    let binding = fixture.binding();
    let draft = Draft {
        folders: [&fixture.source.path, &later_db.to_str().unwrap().to_owned()]
            .into_iter()
            .map(|path| Folder {
                source_kind: SourceKind::OpenCodeSqliteV2,
                path: path.clone(),
                selected: true,
                ..Folder::default()
            })
            .collect(),
        ..Draft::default()
    };
    fixture
        .store
        .save_cloud_draft(
            &binding.account_id,
            &binding.destination_id,
            &serde_json::to_string(&draft).unwrap(),
        )
        .unwrap();

    let mut cursor = None;
    let mut reviewed = None;
    for attempt in 0..4 {
        let page = discover_projects(
            &fixture.store,
            &mut fixture.cache,
            fixture.engine.session().unwrap(),
            &binding,
            cursor.as_ref(),
            ((vec![], false), true),
            &|| true,
        )
        .unwrap();
        reviewed = page
            .groups
            .into_iter()
            .find(|group| Path::new(&group.path) == later_project);
        if attempt == 0 {
            assert!(reviewed.is_none());
            assert!(page.next_cursor.is_some());
        }
        if reviewed.is_some() {
            break;
        }
        assert_ne!(page.next_cursor, cursor);
        cursor = page.next_cursor;
    }
    let group = reviewed.expect("the saved provider cursor reaches the subsequent source");
    assert!(group.capture_supported);
    let choices = BTreeMap::from([(group.id, true)]);
    let projects = group.projects.into_iter().collect();
    let check = |cache: &mut Cache| {
        confirm_project_choices(
            &fixture.store,
            cache,
            &binding,
            &choices,
            &projects,
            &[],
            &|| true,
        )
    };
    assert!(check(&mut fixture.cache).is_ok());
    later
        .execute("UPDATE session_v2 SET directory=?1", [&fixture.project])
        .unwrap();
    assert!(check(&mut fixture.cache).is_err());
}

#[test]
fn cloud_project_discovery_keeps_explicit_custom_access_within_existing_root_bound() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let mut known = Vec::new();
    for index in 0..PROVIDER_ROOT_LIMIT {
        let path = base.join(format!("default-{index:03}.db"));
        fs::write(&path, b"synthetic path metadata only").unwrap();
        known.push(SourceSelection {
            source_kind: SourceKind::OpenCodeSqliteV2,
            path: path.to_str().unwrap().into(),
        });
    }
    let path = base.join("zzz-custom.db");
    fs::write(&path, b"synthetic path metadata only").unwrap();
    let folder = Folder {
        path: path.to_str().unwrap().into(),
        source_kind: SourceKind::OpenCodeSqliteV2,
        selected: true,
        ..Folder::default()
    };
    let (roots, partial) = merge_sources(known, &[folder]).unwrap();
    assert!(partial);
    assert_eq!(roots.len(), PROVIDER_ROOT_LIMIT);
    assert!(roots.iter().any(|root| root.path == path.to_str().unwrap()));
}

#[test]
fn cloud_project_discovery_uses_recorded_claude_code_sources_at_the_production_boundary() {
    let mut fixture = Fixture::new();
    let source = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("claude");
    fs::create_dir(&source).unwrap();
    let transcript = source.join("synthetic-claude.jsonl");
    fs::write(
        &transcript,
        format!(
            "{}\n",
            serde_json::json!({
                "type": "user",
                "sessionId": "synthetic-claude",
                "cwd": fixture.project,
                "message": {"role": "user", "content": "Synthetic fixture"}
            })
        ),
    )
    .unwrap();
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,recorded_cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','claude-code','synthetic-claude','file',?1,?2,?2,
                'synthetic','synthetic',1)",
            rusqlite::params![transcript.to_str().unwrap(), fixture.project],
        )
        .unwrap();
    fixture.cache = Cache::default();
    let known = known_sources(&fixture.store, Vec::new()).unwrap();
    assert!(!known.1);
    assert_eq!(
        known.0,
        vec![SourceSelection {
            source_kind: SourceKind::ClaudeJsonl,
            path: source.to_str().unwrap().into(),
        }]
    );
    let discovery = fixture.discover(known.0);
    assert!(!discovery.partial);
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    assert_eq!(group.agents, vec!["claude-code"]);
    assert_eq!(group.session_count, 1);
    assert_eq!(group.capture_session_count, 1);
    assert!(group.capture_supported);
}

#[test]
fn onboarding_omits_standalone_cwd_changes_and_keeps_git_worktree_groups() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let source = base.join("claude");
    let shots = base.join("a-shots");
    let repo = base.join("repo");
    let linked = base.join("linked");
    for path in [&source, &shots, &repo] {
        fs::create_dir(path).unwrap();
    }
    git_project(&repo, &["init"]);
    git_project(&repo, &["commit", "--allow-empty", "-m", "Initial commit"]);
    git_project(
        &repo,
        &["worktree", "add", "--detach", linked.to_str().unwrap()],
    );
    record_project(&fixture, "cached-shots", &shots);

    let transcript: String = [Path::new(&fixture.project), &shots, &linked]
        .into_iter()
        .map(|cwd| {
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "user",
                    "sessionId": "synthetic-claude",
                    "cwd": cwd,
                    "message": {"role": "user", "content": "Synthetic fixture"}
                })
            )
        })
        .collect();
    fs::write(source.join("synthetic-claude.jsonl"), transcript).unwrap();
    let binding = fixture.binding();
    let discovery = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        fixture.engine.session().unwrap(),
        &binding,
        None,
        (
            (
                vec![SourceSelection {
                    source_kind: SourceKind::ClaudeJsonl,
                    path: source.to_str().unwrap().into(),
                }],
                false,
            ),
            true,
        ),
        &|| true,
    )
    .unwrap();
    assert_eq!(discovery.groups.len(), 2);
    assert!(
        discovery
            .groups
            .iter()
            .all(|group| Path::new(&group.path) != shots)
    );
    assert!(discovery.groups.iter().any(|group| {
        group.path == fixture.project && group.capture_session_count == 1 && group.capture_supported
    }));
    let group = discovery
        .groups
        .iter()
        .find(|group| Path::new(&group.path) == repo)
        .unwrap();
    assert!(group.capture_supported);
    assert_eq!(group.worktree_count, 1);
    assert!(
        group
            .folder_paths
            .iter()
            .any(|path| Path::new(path) == linked)
    );
}

#[test]
fn cloud_project_discovery_does_not_report_ordinary_opencode_pages_as_inspection_failures() {
    let mut fixture = Fixture::new();
    let connection = rusqlite::Connection::open(&fixture.source.path).unwrap();
    connection
        .execute_batch(
            "WITH RECURSIVE extra(n) AS (
                VALUES(1) UNION ALL SELECT n+1 FROM extra WHERE n < 509
             )
             INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated)
             SELECT 'synthetic-extra-' || n, 'global', 'synthetic-extra-' || n,
                '/Example/other', '2.3.0', 1, 2 FROM extra;",
        )
        .unwrap();
    drop(connection);
    let known = known_sources(&fixture.store, vec![PathBuf::from(&fixture.source.path)]).unwrap();
    let discovery = fixture.discover(known.0);
    assert!(!discovery.partial);
    assert_eq!(discovery.source_roots, vec![fixture.source.clone()]);
    assert!(
        discovery
            .groups
            .iter()
            .any(|group| group.path == fixture.project && group.capture_supported)
    );
}

#[test]
fn cloud_project_discovery_qualifies_cached_opencode_ids_beyond_the_first_large_source_page() {
    let mut fixture = Fixture::new();
    let outside = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("outside");
    fs::create_dir(&outside).unwrap();
    let connection = rusqlite::Connection::open(&fixture.source.path).unwrap();
    connection
        .execute(
            "WITH RECURSIVE extra(n) AS (
                VALUES(1) UNION ALL SELECT n+1 FROM extra WHERE n < 2417
             )
             INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated)
             SELECT printf('before-%04d',n), 'global', 'synthetic-extra-' || n,
                ?1, '2.3.0', 1, 2 FROM extra;",
            [outside.to_str().unwrap()],
        )
        .unwrap();
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,
                source_format,cwd,recorded_cwd,first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','opencode','ses_main','providerDb',
                'opencode:ses_main:open_code_v2_sqlite','\"open_code_v2_sqlite\"',?1,?1,
                'synthetic','synthetic',1)",
            [&fixture.project],
        )
        .unwrap();
    let known = known_sources(&fixture.store, vec![PathBuf::from(&fixture.source.path)]).unwrap();
    let discovery = fixture.discover(known.0.clone());
    let selected = discovery
        .groups
        .iter()
        .find(|group| group.path == fixture.project)
        .unwrap();
    assert!(!discovery.partial);
    assert!(selected.capture_supported);
    assert_eq!(selected.capture_session_count, 1);
    assert_eq!(discovery.source_roots, vec![fixture.source.clone()]);
    assert!(
        discovery
            .groups
            .iter()
            .map(|group| group.capture_session_count)
            .sum::<u32>()
            <= 512
    );
    let next_source = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("later.db");
    fs::copy(&fixture.source.path, &next_source).unwrap();
    let bounded = fixture.discover(vec![
        fixture.source.clone(),
        SourceSelection {
            source_kind: SourceKind::OpenCodeSqliteV2,
            path: next_source.to_str().unwrap().into(),
        },
    ]);
    assert!(bounded.next_cursor.is_some());
    assert_eq!(bounded.source_roots, vec![fixture.source.clone()]);

    connection
        .execute(
            "UPDATE session_v2 SET directory=?1 WHERE id='ses_main'",
            [outside.to_str().unwrap()],
        )
        .unwrap();
    let changed = fixture.discover(known.0.clone());
    assert!(
        !changed
            .groups
            .iter()
            .find(|group| group.path == fixture.project)
            .unwrap()
            .capture_supported
    );
    connection
        .execute_batch(
            "CREATE TABLE session_unknown(session_id TEXT);
             INSERT INTO session_unknown VALUES ('ses_main');",
        )
        .unwrap();
    let unsupported = fixture.discover(known.0);
    assert!(unsupported.partial);
    assert!(unsupported.source_roots.is_empty());
    assert!(
        !unsupported
            .groups
            .iter()
            .any(|group| group.capture_supported)
    );
}

#[test]
fn cloud_project_discovery_missing_cached_ids_are_hints_not_source_inspection_failures() {
    let mut fixture = Fixture::new();
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,
                source_format,cwd,recorded_cwd,first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','opencode','ses_missing','providerDb',
                'opencode:ses_missing:open_code_v2_sqlite','\"open_code_v2_sqlite\"',?1,?1,
                'synthetic','synthetic',1)",
            [&fixture.project],
        )
        .unwrap();
    let discovery = fixture.discover(vec![fixture.source.clone()]);
    assert!(!discovery.partial);
    assert_eq!(discovery.source_roots, vec![fixture.source.clone()]);
    assert!(discovery.groups[0].capture_supported);
    assert_eq!(discovery.groups[0].capture_session_count, 4);
}

#[test]
fn onboarding_omits_folders_without_verified_upload_scope() {
    let mut fixture = Fixture::new();
    let binding = fixture.binding();
    let parent = fixture.directory.path().canonicalize().unwrap();
    let unsupported = parent.join("unsupported");
    let unchecked = parent.join("unchecked");
    let missing = parent.join("missing");
    fs::create_dir(&unsupported).unwrap();
    fs::create_dir(&unchecked).unwrap();
    record_project(&fixture, "unsupported", &unsupported);
    record_project(&fixture, "unchecked", &unchecked);
    record_project(&fixture, "missing", &missing);
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET agent='copilot', source_format='\"copilot_cli_jsonl\"'
         WHERE session_id='unsupported'",
            [],
        )
        .unwrap();
    let result = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        fixture.engine.session().unwrap(),
        &binding,
        None,
        ((vec![fixture.source.clone()], false), true),
        &|| true,
    )
    .unwrap();
    assert_eq!(result.groups.len(), 1);
    assert!(result.groups[0].capture_supported);
    let locations = &fixture.cache.listings[&("onboarding", true)].folder_locations;
    assert_eq!(locations[&result.groups[0].id], result.groups[0].path);
    assert_eq!(locations.len(), 1);
}

#[cfg(target_os = "macos")]
#[test]
fn cloud_project_discovery_excludes_protected_cwds_until_granted() {
    let fixture = Fixture::new();
    let path = antiburn_local::paths::home_dir()
        .unwrap()
        .join("Documents/AntiburnSyntheticCloudProject");
    record_project(&fixture, "protected", &path);

    for grants in [HashSet::new(), HashSet::from(["Documents".to_owned()])] {
        let paths = ProjectPaths::new(&grants);
        let (suggestions, partial) =
            recorded_suggestions(&fixture.store, &paths, &|| true).unwrap();
        assert!(!partial);
        assert_eq!(
            suggestions.iter().any(|item| Path::new(&item.cwd) == path),
            grants.contains("Documents")
        );
    }
}

#[cfg(target_os = "macos")]
#[test]
fn cloud_project_discovery_excludes_generated_codex_folders_even_with_documents_access() {
    let fixture = Fixture::new();
    let profile_home = PathBuf::from("/Example/AppProfile");
    let account_home = PathBuf::from("/Example/Account");
    let codex = account_home.join("Documents/Codex");
    let generated = codex.join("2026-10-28/i/nested");
    let project = codex.join("a-project");
    let date_prefixed_project = codex.join("2026-10-28-notes");
    record_project(&fixture, "generated", &generated);
    record_project(&fixture, "project", &project);
    record_project(&fixture, "date-prefixed-project", &date_prefixed_project);

    for grants in [HashSet::new(), HashSet::from(["Documents".to_owned()])] {
        let paths = ProjectPaths {
            homes: vec![profile_home.clone(), account_home.clone()],
            managed_roots: Vec::new(),
            grants: &grants,
        };
        let (suggestions, partial) =
            recorded_suggestions(&fixture.store, &paths, &|| true).unwrap();
        assert!(!partial);
        assert!(
            suggestions
                .iter()
                .all(|item| Path::new(&item.cwd) != generated)
        );
        for expected in [&project, &date_prefixed_project] {
            assert_eq!(
                suggestions
                    .iter()
                    .any(|item| Path::new(&item.cwd) == expected),
                grants.contains("Documents")
            );
        }
    }
}

#[test]
#[cfg(target_os = "macos")]
fn upload_paths_require_a_protected_binding_and_exclude_dated_codex() {
    let home = PathBuf::from("/Users/example/profile");
    let documents = home.join("Documents");
    let project = documents.join("project");
    let regular = home.join("work/project");
    let dated = home.join("documents/codex/2026-11-27/project");
    let grants = HashSet::from(["Documents".to_owned()]);
    let paths = UploadPaths {
        homes: vec![home.clone()],
        grants: &grants,
    };

    assert!(paths.allows(&regular, std::iter::once(home.as_path())));
    assert!(!paths.allows(&project, std::iter::once(home.as_path())));
    assert!(paths.allows(&project, std::iter::once(project.as_path())));
    assert!(!paths.allows(&dated, std::iter::once(dated.as_path())));
    let no_grants = HashSet::new();
    let paths = UploadPaths {
        grants: &no_grants,
        ..paths
    };
    assert!(!paths.allows(&project, std::iter::once(project.as_path())));
}
