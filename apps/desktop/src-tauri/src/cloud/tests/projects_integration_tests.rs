use super::*;
use crate::cloud::file_sources;

use std::fs;

const ORIGIN: &str = "https://api.example";

#[test]
fn codex_discovery_continues_after_a_page_with_only_a_failed_header() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let bad_id = "eeeeeeee-1234-1234-1234-123456789abc";
    let good_id = "12345678-1234-1234-1234-123456789abc";
    let path = |id| root.join(format!("rollout-2026-11-19T12-00-00-{id}.jsonl"));
    fs::write(
        path(bad_id),
        format!(
            "invalid header\n{}\n",
            serde_json::json!({
                "type": "session_meta", "payload": {"id": bad_id, "cwd": root}
            })
        ),
    )
    .unwrap();
    fs::write(
        path(good_id),
        format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta", "payload": {"id": good_id, "cwd": root}
            })
        ),
    )
    .unwrap();
    let root = root.to_str().unwrap();
    let first = sync::discover_root_page(SourceKind::CodexJsonl, root, None, 1).unwrap();
    assert_eq!(first.visited, 1);
    assert!(first.candidates.is_empty());
    assert!(first.partial);
    assert_eq!(first.next_cursor.as_deref(), Some(bad_id));

    let next = sync::discover_root_page(
        SourceKind::CodexJsonl,
        root,
        first.next_cursor.as_deref(),
        1,
    )
    .unwrap();
    assert_eq!(next.visited, 1);
    assert!(!next.partial);
    assert!(next.next_cursor.is_none());
    assert_eq!(next.candidates[0].source_id(), format!("codex/{good_id}"));
}

#[test]
fn codex_automatic_discovery_filters_full_pages_hints_and_exact_reopen() {
    let temporary = tempfile::tempdir().unwrap();
    let home = temporary.path().canonicalize().unwrap();
    let root = home.join("sessions");
    fs::create_dir(&root).unwrap();
    let native_id = |n| format!("{n:08x}-1234-1234-1234-123456789abc");
    let parent = native_id(1);
    let fork = native_id(2);
    let internal = native_id(3);
    let child = native_id(4);
    let db_only = native_id(5);
    let unknown = native_id(0);
    let write = |id: &str, mut payload: serde_json::Value| {
        payload["id"] = id.into();
        payload["cwd"] = serde_json::json!(home);
        fs::write(
            root.join(format!("rollout-2026-11-19T12-00-00-{id}.jsonl")),
            format!(
                "{}\n",
                serde_json::json!({"type": "session_meta", "payload": payload})
            ),
        )
        .unwrap();
    };
    write(&parent, serde_json::json!({"source": "vscode"}));
    write(
        &fork,
        serde_json::json!({"source": "cli", "forked_from_id": parent}),
    );
    write(
        &internal,
        serde_json::json!({"source": {"subagent": "guardian"}}),
    );
    write(
        &child,
        serde_json::json!({"source":{"subagent":{"thread_spawn":{"parent_thread_id": parent}}}}),
    );
    write(&db_only, serde_json::json!({"source": "cli"}));
    write(&unknown, serde_json::json!({"source": {"future": {}}}));

    let conn = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    conn.execute_batch("CREATE TABLE threads(id TEXT, title TEXT); CREATE TABLE thread_spawn_edges(child_thread_id TEXT)")
        .unwrap();
    conn.execute("INSERT INTO thread_spawn_edges VALUES (?1)", [&db_only])
        .unwrap();
    drop(conn);

    let kind = SourceKind::CodexJsonl;
    let mut limits = sync::metadata_limits();
    limits.discovery_sessions = 3;
    let first = file_sources::discover_page(kind, &root, None, &limits).unwrap();
    assert_eq!(first.visited, 3);
    assert_eq!(first.next_cursor.as_ref(), Some(&internal));
    assert!(first.candidates.is_empty());
    assert!(!first.partial);

    let ids = |page: file_sources::Page| {
        page.candidates
            .iter()
            .map(|candidate| candidate.native_session_id().to_owned())
            .collect::<Vec<_>>()
    };
    let second =
        file_sources::discover_page(kind, &root, first.next_cursor.as_deref(), &limits).unwrap();
    assert!(second.partial);
    assert_eq!(ids(second), [fork.as_str(), parent.as_str()]);

    let mut tree = file_sources::TreeScan::new(kind, &root).unwrap();
    let turn = tree.turn(512, &limits).unwrap();
    assert!(turn.complete);
    assert_eq!(
        ids(tree.unique_page(None, 12, &limits).unwrap()),
        [fork.as_str(), parent.as_str()]
    );

    for id in [internal, child, db_only] {
        assert!(matches!(
            file_sources::reopen(kind, &root, &format!("codex/{id}"), &limits),
            Err(antiburn_cloud_capture::Error::SourceExcluded)
        ));
    }
    assert_eq!(
        file_sources::reopen(kind, &root, &format!("codex/{parent}"), &limits)
            .unwrap()
            .native_session_id(),
        parent
    );

    fs::write(home.join("state_5.sqlite"), [b'x'; 128]).unwrap();
    assert!(matches!(
        file_sources::discover_page(kind, &root, None, &limits),
        Err(antiburn_cloud_capture::Error::EligibilityUnverified)
    ));
}

#[test]
fn codex_discovery_and_reopen_support_roots_above_the_default_entry_limit() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let day = root.join("2026/11/19");
    fs::create_dir_all(&day).unwrap();
    let limits = antiburn_cloud_capture::Limits::default();
    for index in 0..limits.discovery_entries {
        fs::write(day.join(format!("non-session-{index}.txt")), b"").unwrap();
    }

    let id = "12345678-1234-1234-1234-123456789abc";
    let filename = format!("rollout-2026-11-19T12-00-00-{id}.jsonl");
    let transcript = day.join(&filename);
    fs::write(
        &transcript,
        format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta", "payload": {"id": id, "cwd": root}
            })
        ),
    )
    .unwrap();
    let source_key = format!("codex/{id}");
    assert!(matches!(
        file_sources::reopen(SourceKind::CodexJsonl, &root, &source_key, &limits),
        Err(antiburn_cloud_capture::Error::Limit)
    ));
    let limits = file_sources::root_limits(SourceKind::CodexJsonl, limits);
    let page =
        sync::discover_root_page(SourceKind::CodexJsonl, root.to_str().unwrap(), None, 1).unwrap();
    assert!(!page.partial);
    assert!(page.next_cursor.is_none());
    assert_eq!(page.candidates[0].source_id(), source_key);
    assert_eq!(
        file_sources::reopen(SourceKind::CodexJsonl, &root, &source_key, &limits)
            .unwrap()
            .source_id(),
        source_key
    );

    fs::copy(transcript, root.join(filename)).unwrap();
    let page =
        sync::discover_root_page(SourceKind::CodexJsonl, root.to_str().unwrap(), None, 1).unwrap();
    assert!(page.partial);
    assert!(page.candidates.is_empty());
    assert!(matches!(
        file_sources::reopen(SourceKind::CodexJsonl, &root, &source_key, &limits),
        Err(antiburn_cloud_capture::Error::SourceChanged)
    ));
}

#[test]
fn project_discovery_checks_indexed_codex_ids_before_other_provider_work() {
    let mut fixture = Fixture::new();
    let root = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("codex");
    fs::create_dir(&root).unwrap();
    let id = "12345678-1234-1234-1234-123456789abc";
    let transcript = root.join(format!("rollout-2026-11-19T12-00-00-{id}.jsonl"));
    fs::write(
        &transcript,
        format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta", "payload": {"id": id, "cwd": fixture.project}
            })
        ),
    )
    .unwrap();
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','codex',?1,'file',?2,?3,'synthetic','synthetic',1)",
            rusqlite::params![id, transcript.to_str().unwrap(), fixture.project],
        )
        .unwrap();
    let source = SourceSelection {
        source_kind: SourceKind::CodexJsonl,
        path: root.to_str().unwrap().into(),
    };
    let earlier = SourceSelection {
        source_kind: SourceKind::ClaudeJsonl,
        path: root.to_str().unwrap().into(),
    };
    let authority = fixture.authority();
    let start = tokio::time::Instant::now();
    let deadline = start + PROJECT_LISTING_BUDGET;
    let checks = std::cell::Cell::new(0);
    let now = || {
        let count = checks.get();
        checks.set(count + 1);
        if count < 6 { start } else { deadline }
    };
    let discovery = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        (&authority, 0),
        None,
        (vec![earlier, source.clone()], false),
        &|| true,
        ListingWindow {
            deadline,
            now: &now,
            indexed_only: false,
            more_roots: false,
        },
    )
    .unwrap();
    assert_eq!(discovery.source_roots, vec![source.clone()]);
    assert!(discovery.groups[0].capture_supported);
    assert_eq!(discovery.groups[0].capture_session_count, 1);
    assert_eq!(discovery.groups[0].worktree_count, 0);

    let discovery = fixture.discover(vec![source.clone()]);
    assert_eq!(discovery.groups[0].capture_session_count, 1);
    fs::remove_file(transcript).unwrap();
    let discovery = fixture.discover(vec![source]);
    assert!(!discovery.groups[0].capture_supported);
}

#[test]
fn project_discovery_follows_an_empty_cursor_cli_page_with_a_shared_budget() {
    let temporary = tempfile::tempdir().unwrap();
    let root = temporary.path().canonicalize().unwrap().join(".cursor");
    let transcripts = root.join("projects/synthetic-project/agent-transcripts");
    for index in 0..17 {
        let id = format!("session-{index:02}");
        let directory = transcripts.join(&id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(format!("{id}.jsonl")), b"synthetic").unwrap();
    }
    // The workspace key is the MD5 of "/synthetic-project".
    let sidecar = root.join("chats/33fc6c2a7c8837fa73e8bd8dc4fcee23/session-16");
    fs::create_dir_all(&sidecar).unwrap();
    fs::write(
        sidecar.join("meta.json"),
        r#"{"schemaVersion":1,"hasConversation":true,"cwd":"/synthetic-project"}"#,
    )
    .unwrap();
    let draft = sidecar.with_file_name("session-00");
    fs::create_dir_all(&draft).unwrap();
    fs::write(
        draft.join("meta.json"),
        r#"{"schemaVersion":1,"hasConversation":false,"cwd":"/synthetic-project"}"#,
    )
    .unwrap();
    let selection = SourceSelection {
        source_kind: SourceKind::CursorCliAgentJsonl,
        path: transcripts.to_str().unwrap().into(),
    };
    let mut scans = ProjectScans::new(vec![&selection]);
    scans.remaining = 16;
    let (_, limited) = scans
        .next(&|| true, |_| true, |_| unreachable!(), None)
        .unwrap();
    let limited = limited.unwrap();
    assert_eq!(scans.remaining, 0);
    assert!(scans.root_incomplete(0));
    assert!(limited.candidates.is_empty());

    let mut scans = ProjectScans::new(vec![&selection]);
    scans.remaining = 17;
    let (_, complete) = scans
        .next(&|| true, |_| true, |_| unreachable!(), None)
        .unwrap();
    let complete = complete.unwrap();
    assert_eq!(scans.remaining, 0);
    assert!(!scans.root_incomplete(0));
    assert!(!complete.partial);
    assert_eq!(complete.candidates[0].source_id(), "cursor/cli/session-16");
}

#[test]
fn project_discovery_keeps_a_later_cursor_root_visible_after_512_mirrors() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let mirrors = base.join("a/.cursor");
    let mirror_root = mirrors.join("projects/mirror-project/agent-transcripts");
    fs::create_dir_all(mirrors.join("chats")).unwrap();
    for index in 0..512 {
        let id = format!("mirror-{index:03}");
        let directory = mirror_root.join(&id);
        fs::create_dir_all(&directory).unwrap();
        fs::write(directory.join(format!("{id}.jsonl")), b"synthetic").unwrap();
    }
    let healthy = base.join("b/.cursor");
    let healthy_root = healthy.join("projects/synthetic-project/agent-transcripts");
    let transcript = healthy_root.join("healthy");
    let sidecar = healthy.join("chats/33fc6c2a7c8837fa73e8bd8dc4fcee23/healthy");
    fs::create_dir_all(&transcript).unwrap();
    fs::create_dir_all(&sidecar).unwrap();
    fs::write(transcript.join("healthy.jsonl"), b"synthetic").unwrap();
    fs::write(
        sidecar.join("meta.json"),
        r#"{"schemaVersion":1,"hasConversation":true,"cwd":"/synthetic-project"}"#,
    )
    .unwrap();
    let discovery = fixture.discover(
        [mirror_root, healthy_root]
            .into_iter()
            .map(|path| SourceSelection {
                source_kind: SourceKind::CursorCliAgentJsonl,
                path: path.to_str().unwrap().into(),
            })
            .collect(),
    );
    assert!(!discovery.partial);
    assert_eq!(discovery.source_roots.len(), 2);
}

#[test]
fn git_path_records_accept_line_endings_but_not_embedded_controls() {
    let path = Path::new("checkout with spaces");
    assert_eq!(git_path_record("checkout with spaces\n"), Some(path));
    assert_eq!(git_path_record("checkout with spaces\r\n"), Some(path));
    for invalid in [
        "checkout", "\r\n", "a\rb\n", "a\nb\r\n", "a\tb\r\n", "a\r\r\n",
    ] {
        assert_eq!(git_path_record(invalid), None);
    }
}

#[test]
fn cloud_project_groups_keep_only_registered_worktrees_in_both_git_formats() {
    let temporary = tempfile::Builder::new()
        .prefix("worktree-project-")
        .tempdir()
        .unwrap();
    let root = temporary.path().canonicalize().unwrap();
    let main = root.join("main checkout");
    let linked = root.join("linked checkout");
    let stale = root.join("replaced checkout");
    let missing = root.join("missing checkout");
    let moved = root.join("moved checkout");
    let alias = root.join("alias checkout");
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&main)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("git")
            .current_dir(&main)
            .args([
                "-c",
                "user.name=Synthetic",
                "-c",
                "user.email=synthetic@example.test",
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "initial",
            ])
            .status()
            .unwrap()
            .success()
    );
    for checkout in [&linked, &stale, &missing] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&main)
                .args(["worktree", "add", "--quiet", "--detach"])
                .arg(checkout)
                .status()
                .unwrap()
                .success()
        );
    }
    fs::rename(&missing, &moved).unwrap();
    fs::remove_file(stale.join(".git")).unwrap();
    assert!(
        std::process::Command::new("git")
            .args(["init", "--quiet"])
            .arg(&stale)
            .status()
            .unwrap()
            .success()
    );
    fs::create_dir(&alias).unwrap();
    fs::copy(linked.join(".git"), alias.join(".git")).unwrap();
    let nested = linked.join("src");
    fs::create_dir(&nested).unwrap();
    let expected = [linked.to_str().unwrap(), main.to_str().unwrap()];

    let mut confirmation = ConfirmationContexts::default();
    let primary = confirmation.get(main.to_str().unwrap());
    assert!(Rc::ptr_eq(
        &primary,
        &confirmation.get(linked.to_str().unwrap())
    ));
    assert!(!confirmation.0.contains_key(nested.to_str().unwrap()));
    assert!(!confirmation.0.contains_key(alias.to_str().unwrap()));
    assert!(!Rc::ptr_eq(
        &primary,
        &confirmation.get(nested.to_str().unwrap())
    ));
    assert!(!confirmation.get(alias.to_str().unwrap()).complete);

    for path in [&main, &nested] {
        let grouped = context("native", path.to_str().unwrap());
        assert_eq!(grouped.main, main.to_str().unwrap());
        assert_eq!(grouped.folders, expected);
        assert!(grouped.complete);
    }
    let replaced = context("native", stale.to_str().unwrap());
    assert_eq!(replaced.folders, [stale.to_str().unwrap()]);
    assert!(replaced.complete);
    assert!(
        context("native", alias.to_str().unwrap())
            .folders
            .is_empty()
    );
    assert!(
        context("native", missing.to_str().unwrap())
            .folders
            .is_empty()
    );
    assert!(
        context("wsl:synthetic", nested.to_str().unwrap())
            .folders
            .is_empty()
    );

    {
        let environment = antiburn_local::platform::environment::DiscoveryEnvironment::Native;
        let common = worktree_common_dir(&environment, &linked, None).unwrap();
        let output = tauri::async_runtime::block_on(
            antiburn_local::platform::git::run_git_output_in_environment(
                &environment,
                Some(&linked),
                &["worktree", "list", "--porcelain"],
                &[],
            ),
        )
        .unwrap();
        assert!(output.status.success());
        let list = std::str::from_utf8(&output.stdout).unwrap();
        let grouped = worktree_context(
            list,
            '\n',
            &linked,
            &common,
            None,
            WorktreeScope::Exact,
            &[],
        )
        .unwrap();
        assert!(
            worktree_context(
                list,
                '\n',
                &linked,
                &common,
                Some(tokio::time::Instant::now()),
                WorktreeScope::Exact,
                &[],
            )
            .is_none()
        );
        assert_eq!(grouped.main, main.to_str().unwrap());
        assert_eq!(grouped.folders, expected);
        assert!(grouped.complete);

        let unverified_parent = root.join("unverified parent");
        fs::create_dir(&unverified_parent).unwrap();
        fs::write(
            unverified_parent.join(".git"),
            format!("gitdir: {}\n", common.display()),
        )
        .unwrap();
        let (_, records) = list.split_once('\n').unwrap();
        for field in ["", "bare\n"] {
            let forged = format!("worktree {}\n{field}{records}", unverified_parent.display());
            let fallback = worktree_context(
                &forged,
                '\n',
                &linked,
                &common,
                None,
                WorktreeScope::Exact,
                &[],
            )
            .unwrap();
            assert_eq!(fallback.main, linked.to_str().unwrap());
            assert_eq!(fallback.folders, [linked.to_str().unwrap()]);
            assert!(!fallback.complete);
        }
    }
    assert!(
        std::process::Command::new("git")
            .current_dir(&main)
            .args(["worktree", "prune", "--expire", "now"])
            .status()
            .unwrap()
            .success()
    );
    assert!(
        context("native", moved.to_str().unwrap())
            .folders
            .is_empty()
    );

    let mut fixture = Fixture::new();
    let plain = context("native", &fixture.project);
    assert_eq!(plain.folders, [fixture.project.clone()]);
    assert!(plain.complete);
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=?1",
            [nested.to_str().unwrap()],
        )
        .unwrap();
    let discovery = fixture.discover(Vec::new());
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    assert_eq!(group.path, main.to_str().unwrap());
    assert_eq!(group.folder_paths, expected);
    assert_eq!(group.worktree_count, 1);
    assert!(group.capture_supported);
    assert_eq!(
        group
            .projects
            .iter()
            .map(|project| project.project_path.as_str())
            .collect::<Vec<_>>(),
        expected
    );
    let binding = fixture.binding();
    let choices = BTreeMap::from([(group.id.clone(), true)]);
    let projects = group.projects.iter().cloned().collect();
    confirm_project_choices(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &choices,
        &projects,
        &|| true,
    )
    .unwrap();
    fs::write(linked.join(".git"), "invalid pointer\n").unwrap();
    assert_eq!(
        confirm_project_choices(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &choices,
            &projects,
            &|| true,
        )
        .unwrap_err(),
        PROJECT_DISCOVERY_INCOMPLETE
    );

    let bare = root.join("bare.git");
    let bare_linked = root.join("bare checkout");
    assert!(
        std::process::Command::new("git")
            .args(["clone", "--local", "--quiet", "--bare"])
            .arg(&main)
            .arg(&bare)
            .status()
            .unwrap()
            .success()
    );
    assert!(
        std::process::Command::new("git")
            .current_dir(&bare)
            .args(["worktree", "add", "--quiet", "--detach"])
            .arg(&bare_linked)
            .status()
            .unwrap()
            .success()
    );
    let bare_linked = bare_linked.to_str().unwrap();
    let grouped = context("native", bare_linked);
    assert_eq!(grouped.main, bare.to_str().unwrap());
    assert_eq!(grouped.folders, [bare_linked]);
    assert!(grouped.complete);

    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute("UPDATE session_v2 SET directory=?1", [bare_linked])
        .unwrap();
    let discovery = fixture.discover(Vec::new());
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    assert_eq!(group.path, bare.to_str().unwrap());
    assert_eq!(group.folder_paths, [bare_linked]);
    assert_eq!(group.projects.len(), 1);
    assert_eq!(group.projects[0].project_path, bare_linked);
    assert_eq!(group.worktree_count, 1);
}

fn run_test_git(checkout: &Path, args: &[&str]) {
    assert!(
        std::process::Command::new("git")
            .current_dir(checkout)
            .args(args)
            .status()
            .unwrap()
            .success()
    );
}

#[cfg(unix)]
#[test]
fn repository_group_can_confirm_a_late_anchor_with_more_than_one_hundred_worktrees() {
    let mut fixture = Fixture::new();
    let main = PathBuf::from(&fixture.project);
    let main = main.as_path();
    let root = main.parent().unwrap();
    let remote = "https://github.com/team/large-project";
    run_test_git(main, &["init", "--quiet"]);
    run_test_git(main, &["remote", "add", "origin", remote]);
    run_test_git(
        main,
        &[
            "-c",
            "user.name=Synthetic",
            "-c",
            "user.email=synthetic@example.test",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    let add = |path: &Path| {
        run_test_git(
            main,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                path.to_str().unwrap(),
            ],
        );
    };
    for index in 0..40 {
        let stale = root.join(format!("a-stale-{index:02}"));
        add(&stale);
        fs::remove_dir_all(stale).unwrap();
    }
    for index in 0..99 {
        add(&root.join(format!("b-live-{index:02}")));
    }
    let exact = context("native", &fixture.project);
    assert!(exact.complete);
    assert_eq!(exact.folders.len(), MAX_SYNC_PROJECT_PATHS);
    let late = root.join("z-observed");
    add(&late);
    let late = late.to_str().unwrap();
    assert!(!context("native", &fixture.project).complete);

    let binding = fixture.binding();
    fixture.save_source(&binding.account_id, &binding.destination_id, true);
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute("UPDATE session_v2 SET directory=?1", [late])
        .unwrap();
    let discovery = fixture.discover(Vec::new());
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    let origin = "github.com/team/large-project";
    assert_eq!(group.id, repository_group_id(origin));
    assert!(group.grouping_complete);
    assert!(group.capture_supported);
    assert_eq!(group.folder_paths.len(), 101);
    assert_eq!(group.worktree_count, 100);
    assert_eq!(group.projects.len(), 1);
    assert_eq!(group.projects[0].project_path, late);
    let choices = BTreeMap::from([(group.id.clone(), true)]);
    let projects = group.projects.iter().cloned().collect();
    let (_, anchors) = confirm_project_choices_with_origins(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &choices,
        &projects,
        &|| true,
    )
    .unwrap();
    assert_eq!(anchors, BTreeMap::from([(late.into(), origin.into())]));

    run_test_git(main, &["worktree", "prune", "--expire", "now"]);
    let after_prune = fixture.discover(Vec::new());
    assert_eq!(after_prune.groups[0].folder_paths, group.folder_paths);
}

#[cfg(unix)]
#[test]
fn repository_worktree_display_limit_keeps_an_observed_checkout_past_the_cap() {
    use std::fmt::Write as _;

    let mut fixture = Fixture::new();
    let main = PathBuf::from(&fixture.project);
    let root = main.parent().unwrap();
    let origin = "github.com/team/capped-display";
    run_test_git(&main, &["init", "--quiet"]);
    run_test_git(
        &main,
        &["remote", "add", "origin", &format!("https://{origin}")],
    );
    let common = main.join(".git");
    let registrations = common.join("worktrees");
    fs::create_dir_all(&registrations).unwrap();
    let mut list = format!("worktree {}\0\0", main.display());
    let stale = root.join("stale");
    fs::create_dir(&stale).unwrap();
    write!(list, "worktree {}\0prunable\0\0", stale.display()).unwrap();
    let add = |list: &mut String, index| {
        let name = format!("linked-{index:03}");
        let path = if index == 512 {
            root.join("linked-510").join(&name)
        } else {
            root.join(&name)
        };
        let registration = registrations.join(name);
        fs::create_dir(&path).unwrap();
        fs::create_dir(&registration).unwrap();
        let marker = path.join(".git");
        fs::write(&marker, format!("gitdir: {}\n", registration.display())).unwrap();
        fs::write(
            registration.join("gitdir"),
            format!("{}\n", marker.display()),
        )
        .unwrap();
        fs::write(registration.join("commondir"), "../..\n").unwrap();
        fs::write(registration.join("HEAD"), "ref: refs/heads/synthetic\n").unwrap();
        write!(list, "worktree {}\0\0", path.display()).unwrap();
        path
    };
    for index in 1..511 {
        add(&mut list, index);
    }
    let last = add(&mut list, 511);
    let checked = worktree_context(
        &list,
        '\0',
        &last,
        &common,
        None,
        WorktreeScope::Repository,
        &[],
    )
    .unwrap();
    assert!(checked.complete);
    assert_eq!(checked.folders.len(), 512);
    assert_eq!(checked.anchor, last.to_str().unwrap());
    assert!(
        checked
            .folders
            .iter()
            .all(|folder| Path::new(folder) != stale)
    );

    let overflow = add(&mut list, 512);
    let checked = worktree_context(
        &list,
        '\0',
        &overflow,
        &common,
        None,
        WorktreeScope::Repository,
        &[
            overflow.join("src").to_str().unwrap().to_owned(),
            last.join("src").to_str().unwrap().to_owned(),
        ],
    )
    .unwrap();
    assert!(checked.complete);
    assert_eq!(checked.folders.len(), 512);
    assert!(
        checked
            .folders
            .iter()
            .any(|path| Path::new(path) == overflow)
    );
    assert_eq!(Path::new(&checked.folders[2]), last);
    assert!(
        checked
            .folders
            .iter()
            .all(|path| Path::new(path) != root.join("linked-510"))
    );

    let plain_list = list.split_once("\0\0").unwrap().1;
    let bare_list = format!("worktree {}\0bare\0\0{plain_list}", common.display());
    let first = root.join("linked-001");
    let exact = worktree_context(
        &bare_list,
        '\0',
        &first,
        &common,
        None,
        WorktreeScope::Exact,
        &[],
    )
    .unwrap();
    assert!(!exact.complete);
    assert_eq!(exact.folders.len(), 99);

    let binding = fixture.binding();
    fixture.save_source(&binding.account_id, &binding.destination_id, true);
    let observed = overflow.to_str().unwrap();
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute("UPDATE session_v2 SET directory=?1", [observed])
        .unwrap();
    let check_discovery = |discovery: Discovery, expected_paths| {
        assert_eq!(discovery.groups.len(), 1);
        let group = discovery.groups.into_iter().next().unwrap();
        assert_eq!(group.id, repository_group_id(origin));
        assert!(group.grouping_complete);
        assert!(group.capture_supported);
        assert_eq!(group.folder_paths.len(), expected_paths);
        assert!(group.folder_paths.iter().any(|path| path == observed));
        assert_eq!(group.projects.len(), 1);
        assert_eq!(group.projects[0].project_path, observed);
        group
    };
    check_discovery(fixture.discover(Vec::new()), 512);

    // Large optional Git output forces the listing to use only the proven anchor.
    fs::write(
        registrations.join("linked-001/locked"),
        "x".repeat(512 * 1024),
    )
    .unwrap();
    let group = check_discovery(fixture.discover(Vec::new()), 1);
    assert_eq!(Path::new(&group.path), main);
    let choices = BTreeMap::from([(group.id, true)]);
    let projects = group.projects.into_iter().collect();
    let confirm = |fixture: &mut Fixture| {
        confirm_project_choices_with_origins(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &choices,
            &projects,
            &|| true,
        )
    };
    assert_eq!(
        confirm(&mut fixture).unwrap().1,
        BTreeMap::from([(observed.into(), origin.into())])
    );
    fixture
        .store
        .set_session_folder_enabled(main.to_str().unwrap(), false, &[])
        .unwrap();
    assert!(fixture.discover(Vec::new()).groups.is_empty());
    fixture
        .store
        .set_session_folder_enabled(main.to_str().unwrap(), true, &[])
        .unwrap();
    run_test_git(
        &main,
        &["config", "--local", "core.worktree", root.to_str().unwrap()],
    );
    assert!(matches!(
        RequestOrigins::default().get(observed),
        ProjectOrigin::Repository { main: None, .. }
    ));
    assert!(fixture.discover(Vec::new()).groups.is_empty());
    run_test_git(&main, &["config", "--local", "--unset", "core.worktree"]);

    run_test_git(
        &main,
        &[
            "remote",
            "set-url",
            "origin",
            "https://github.com/other/repo",
        ],
    );
    assert!(confirm(&mut fixture).is_err());
}

#[test]
fn repository_group_display_merge_preserves_approval_anchors() {
    for (worktree_count, path_prefix_bytes) in [(511, 20), (16, 4000)] {
        let origin = "github.com/team/merged-display";
        let mut first = Context::repository_anchor("/first".into(), "/first".into(), origin.into());
        first.folders.extend(
            (0..worktree_count).map(|index| format!("/{}-{index}", "x".repeat(path_prefix_bytes))),
        );
        let second_path = format!("/{}", "y".repeat(path_prefix_bytes));
        let second =
            Context::repository_anchor(second_path.clone(), second_path.clone(), origin.into());
        let mut groups = BTreeMap::new();
        for context in [&first, &second] {
            add_suggestion(
                &mut groups,
                Suggestion {
                    environment: "native".into(),
                    cwd: context.anchor.clone(),
                    activity_epoch: None,
                    agents: Vec::new(),
                    session_count: 0,
                },
                context,
                &[],
            );
        }
        let mut group = groups.into_values().next().unwrap();
        assert!(group.grouping_complete);
        assert!(!group.folder_paths.contains(&second_path));
        group.projects.push(ProjectSelection {
            source_kind: SourceKind::CodexJsonl,
            source_path: "/source".into(),
            project_path: first.anchor.clone(),
        });
        let mut bytes = group.folder_paths.iter().map(String::len).sum();
        assert!(group.include_repository_anchor(&second_path, &mut bytes));
        assert!(group.folder_paths.contains(&first.anchor));
        assert!(group.folder_paths.contains(&second_path));
        assert!(group.folder_paths.len() <= 512);
    }
}

#[test]
fn approval_origin_budget_reuses_checked_paths_but_never_groups_unproved_git() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap();
    let plain = root.join("plain");
    let checkout = root.join("checkout");
    fs::create_dir(&plain).unwrap();
    fs::create_dir(&checkout).unwrap();
    run_test_git(&checkout, &["init", "--quiet"]);

    let checkout = checkout.to_str().unwrap();
    assert!(matches!(
        RequestOrigins::default().get(checkout),
        ProjectOrigin::ExactGit
    ));

    let plain = plain.to_str().unwrap();
    let mut origins = RequestOrigins::default();
    assert!(matches!(origins.get(plain), ProjectOrigin::Plain));
    origins.deadline = tokio::time::Instant::now();
    assert!(matches!(origins.get(checkout), ProjectOrigin::Incomplete));
    assert!(matches!(origins.get(plain), ProjectOrigin::Plain));
    let mut expired = RequestOrigins {
        deadline: tokio::time::Instant::now(),
        ..RequestOrigins::default()
    };
    assert!(matches!(expired.get(plain), ProjectOrigin::Incomplete));
}

#[test]
fn exact_git_listing_does_not_start_after_its_deadline() {
    let directory = tempfile::tempdir().unwrap();
    let checkout = directory.path().canonicalize().unwrap();
    run_test_git(&checkout, &["init", "--quiet"]);
    let path = checkout.to_str().unwrap();
    assert!(context("native", path).complete);
    let mut listing = ListingLookups::new(
        None,
        [0; 32],
        tokio::time::Instant::now() + PROJECT_ORIGIN_LOOKUP_BUDGET,
    );
    assert!(listing.context("native", path).complete);
    let expired = Some(tokio::time::Instant::now());
    let checked = context_for_path(
        path,
        Ok(Some(&checkout)),
        expired,
        None,
        WorktreeScope::Exact,
    );
    assert!(checked.inspection_incomplete);
    assert!(checked.folders.is_empty());
}

#[test]
fn origin_group_uses_one_observed_checkout_per_source_and_requires_explicit_choice() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let main = base.join("main");
    let linked = base.join("linked");
    let unobserved = base.join("unobserved");
    let separate = base.join("separate");
    for (checkout, remote) in [
        (&main, "git@github.com:team/project.git"),
        (&separate, "https://github.com/team/project"),
    ] {
        fs::create_dir(checkout).unwrap();
        run_test_git(checkout, &["init", "--quiet"]);
        run_test_git(checkout, &["remote", "add", "origin", remote]);
    }
    run_test_git(
        &main,
        &[
            "-c",
            "user.name=Synthetic",
            "-c",
            "user.email=synthetic@example.test",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "initial",
        ],
    );
    for checkout in [&linked, &unobserved] {
        run_test_git(
            &main,
            &[
                "worktree",
                "add",
                "--quiet",
                "--detach",
                checkout.to_str().unwrap(),
            ],
        );
    }
    let nested = linked.join("src");
    fs::create_dir(&nested).unwrap();
    let second = SourceSelection {
        source_kind: fixture.source.source_kind,
        path: base.join("second.db").to_str().unwrap().into(),
    };
    fs::copy(&fixture.source.path, &second.path).unwrap();
    for (source, cwd) in [(&fixture.source, &nested), (&second, &separate)] {
        rusqlite::Connection::open(&source.path)
            .unwrap()
            .execute(
                "UPDATE session_v2 SET directory=?1",
                [cwd.to_str().unwrap()],
            )
            .unwrap();
    }
    let binding = fixture.binding();
    fixture
        .store
        .save_cloud_draft(
            &binding.account_id,
            &binding.destination_id,
            &serde_json::to_string(&Draft {
                folders: [&fixture.source, &second]
                    .into_iter()
                    .map(|source| Folder {
                        source_kind: source.source_kind,
                        path: source.path.clone(),
                        selected: true,
                        ..Folder::default()
                    })
                    .collect(),
                ..Draft::default()
            })
            .unwrap(),
        )
        .unwrap();
    for (id, agent, cwd, activity) in [
        ("local", "opencode", &nested, 100),
        ("other", "codex", &separate, 200),
    ] {
        fixture
            .store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                     first_seen_at,last_seen_at,updated_at_epoch)
                 VALUES('native',?1,?2,'providerDb',?2,?3,'synthetic','synthetic',?4)",
                rusqlite::params![agent, id, cwd.to_str().unwrap(), activity],
            )
            .unwrap();
    }

    let discovery = fixture.discover(Vec::new());
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    let origin = "github.com/team/project";
    let linked = linked.to_str().unwrap();
    let separate = separate.to_str().unwrap();
    assert_eq!(group.id, repository_group_id(origin));
    assert_ne!(group.id, group_id("native", linked));
    assert!(group.path == main.to_str().unwrap() || group.path == separate);
    assert_eq!(
        group.folder_paths,
        [
            separate,
            linked,
            main.to_str().unwrap(),
            unobserved.to_str().unwrap(),
        ]
    );
    assert_eq!(group.worktree_count, 2);
    assert_eq!(group.clone_count, 2);
    assert_eq!(group.github_organization.as_deref(), Some("team"));
    assert_eq!(group.repository_wide, Some(true));
    assert!(group.legacy_opt_out_id.is_none());
    assert_eq!(group.agents, ["codex", "opencode"]);
    assert_eq!(group.session_count, 2);
    assert!(group.capture_session_count >= 2);
    assert!(group.capture_supported);
    assert_eq!(group.projects.len(), 2);
    for (source, anchor) in [(&fixture.source, linked), (&second, separate)] {
        assert!(group.projects.iter().any(|project| {
            project.source_path == source.path && project.project_path == anchor
        }));
    }

    let choices = BTreeMap::from([(group.id.clone(), true)]);
    let projects: BTreeSet<_> = group.projects.iter().cloned().collect();
    let (_, confirmed) = confirm_project_choices_with_origins(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &choices,
        &projects,
        &|| true,
    )
    .unwrap();
    assert_eq!(
        confirmed,
        [
            (linked.into(), origin.into()),
            (separate.into(), origin.into())
        ]
        .into()
    );
    assert_eq!(group.id, "0TdUQ5GwwyA2XgOsHZQZHVWat2fPFWEc-zUwgmRv37c");
    let exact = ProjectSelection {
        source_kind: fixture.source.source_kind,
        source_path: fixture.source.path.clone(),
        project_path: fixture.project.clone(),
    };
    let policy = fixture
        .store
        .save_cloud_sync_policy(
            &binding.account_id,
            &binding.destination_id,
            ORIGIN,
            std::slice::from_ref(&fixture.source),
            std::slice::from_ref(&exact),
            &BTreeMap::new(),
        )
        .unwrap();
    let added = fixture
        .store
        .set_cloud_sync_project_with_repositories(
            &policy,
            &group.id,
            true,
            (&projects, &confirmed),
            false,
            || true,
        )
        .unwrap();
    assert_eq!(added.projects.as_slice(), std::slice::from_ref(&exact));
    let rule = added.repository_rule_for_group(&group.id).unwrap();
    assert_eq!(rule.origin, origin);
    let revoked = fixture
        .store
        .revoke_cloud_repository(&added, &group.id, &rule.origin, || true)
        .unwrap();
    assert!(revoked.repository_rules.is_empty());
    assert_eq!(revoked.projects, [exact]);
    assert_eq!(revoked.project_choices.get(&group.id), Some(&false));
    let legacy_project = group
        .projects
        .iter()
        .find(|project| project.project_path == linked)
        .unwrap()
        .clone();
    let (_, confirmed) = confirm_project_choices_with_origins(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &[(group_id("native", main.to_str().unwrap()), true)].into(),
        &[legacy_project.clone()].into(),
        &|| true,
    )
    .unwrap();
    assert!(confirmed.is_empty());

    for path in [nested.as_path(), &unobserved, Path::new(separate)] {
        let mismatched = ProjectSelection {
            project_path: path.to_str().unwrap().into(),
            ..legacy_project.clone()
        };
        assert!(
            confirm_project_choices_with_origins(
                &fixture.store,
                &mut fixture.cache,
                &binding,
                &choices,
                &[mismatched].into(),
                &|| true,
            )
            .is_err()
        );
    }
    run_test_git(
        &main,
        &[
            "remote",
            "set-url",
            "origin",
            "git@github.com:team/changed.git",
        ],
    );
    let rediscovered = fixture.discover(Vec::new());
    let paths = rediscovered
        .groups
        .iter()
        .map(|group| (group.id.clone(), group.path.as_str()))
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        paths,
        [
            (
                repository_group_id("github.com/team/changed"),
                main.to_str().unwrap(),
            ),
            (repository_group_id(origin), separate),
        ]
        .into()
    );
    assert!(
        confirm_project_choices_with_origins(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &choices,
            &projects,
            &|| true,
        )
        .is_err()
    );
}

#[test]
fn generic_endpoint_group_exposes_legacy_choice_without_approving_it() {
    let mut fixture = Fixture::new();
    let checkout = Path::new(&fixture.project);
    run_test_git(checkout, &["init", "--quiet"]);
    run_test_git(
        checkout,
        &[
            "remote",
            "add",
            "origin",
            "https://git.example/Team/Repo.git",
        ],
    );
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let discovery = fixture.discover(Vec::new());
    let group = &discovery.groups[0];
    let current = "endpoint-v2:git.example/Team/Repo.git";
    let legacy_id = repository_group_id("git.example/Team/Repo");
    assert_eq!(group.id, repository_group_id(current));
    assert_eq!(
        serde_json::to_value(group).unwrap()["legacyOptOutId"],
        legacy_id
    );
    let projects = group.projects.iter().cloned().collect();
    let binding = fixture.binding();
    assert!(
        confirm_project_choices_with_origins(
            &fixture.store,
            &mut fixture.cache,
            &binding,
            &[(legacy_id, true)].into(),
            &projects,
            &|| true,
        )
        .is_err()
    );
    let (_, anchors) = confirm_project_choices_with_origins(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &[(group.id.clone(), true)].into(),
        &projects,
        &|| true,
    )
    .unwrap();
    assert_eq!(anchors, [(fixture.project, current.into())].into());
}

#[test]
fn project_discovery_omits_excluded_folders_without_reporting_partial() {
    let mut fixture = Fixture::new();
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let excluded = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("excluded");
    let project = excluded.join("project");
    fs::create_dir_all(&project).unwrap();
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO excluded_session_folder (path) VALUES (?1)",
            [excluded.to_str().unwrap()],
        )
        .unwrap();
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=?1 WHERE id='ses_main'",
            [project.to_str().unwrap()],
        )
        .unwrap();

    let discovery = fixture.discover(Vec::new());
    assert_eq!(discovery.groups.len(), 1);
    assert_eq!(discovery.groups[0].path, fixture.project);
    assert!(discovery.groups[0].capture_supported);
    assert!(!discovery.partial);
}

#[test]
fn project_discovery_reports_git_inspection_failure_without_selecting_the_folder() {
    let mut fixture = Fixture::new();
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let root = fixture.directory.path().canonicalize().unwrap();
    let missing = root.join("missing");
    let plain = context("native", &fixture.project);
    assert!(plain.complete);
    assert!(!plain.inspection_incomplete);
    let missing = missing.to_str().unwrap();
    let missing_context = context("native", missing);
    assert!(!missing_context.complete);
    assert!(!missing_context.inspection_incomplete);
    #[cfg(unix)]
    {
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&fixture.project, &alias).unwrap();
        let alias = context("native", alias.to_str().unwrap());
        assert!(!alias.complete);
        assert!(!alias.inspection_incomplete);
    }
    for error in [
        std::io::Error::from(std::io::ErrorKind::PermissionDenied),
        std::io::Error::from(std::io::ErrorKind::Other),
    ] {
        let checked = context_for_path(
            &fixture.project,
            Err(error),
            None,
            None,
            WorktreeScope::Exact,
        );
        assert!(checked.inspection_incomplete);
        assert!(!checked.complete);
        assert!(checked.folders.is_empty());
    }
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                 first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','opencode','missing','providerDb','missing',?1,
                 'synthetic','synthetic',1)",
            [missing],
        )
        .unwrap();
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute("UPDATE session_v2 SET directory=?1", [missing])
        .unwrap();
    let discovery = fixture.discover(Vec::new());
    assert!(!discovery.partial);
    assert!(discovery.groups.is_empty());
    for marker in ["invalid pointer\n", "gitdir: not-a-repository\n"] {
        let broken = tempfile::Builder::new()
            .prefix("checkout-")
            .tempdir_in(&root)
            .unwrap();
        let broken = broken.path().to_str().unwrap();
        fs::write(Path::new(broken).join(".git"), marker).unwrap();
        let checked = context("native", broken);
        assert!(checked.inspection_incomplete);
        assert!(checked.folders.is_empty());
        let policy = fixture.store.repository_policy_snapshot().unwrap();
        let session_paths = SessionFolderPaths::new(&policy.granted_dirs);
        assert!(session_paths.includes("native", broken), "{broken}");
        assert!(!crate::repositories::project_path_is_ignored(
            &policy.ignored_paths,
            broken
        ));
        let mut lookups = ListingLookups::new(
            None,
            [0; 32],
            tokio::time::Instant::now() + PROJECT_ORIGIN_LOOKUP_BUDGET,
        );
        let listed = lookups.context("native", broken);
        assert!(listed.inspection_incomplete, "{broken}");
        rusqlite::Connection::open(&fixture.source.path)
            .unwrap()
            .execute("UPDATE session_v2 SET directory=?1", [broken])
            .unwrap();
        let discovery = fixture.discover(Vec::new());
        assert!(discovery.partial);
        assert_eq!(discovery.groups.len(), 1);
        let group = &discovery.groups[0];
        assert!(!group.capture_supported);
        assert!(group.projects.is_empty());
    }
}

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
        group_projects_to_remove(&id, &[worktree.into()], &saved).unwrap(),
        saved.iter().cloned().collect()
    );
    assert!(group_projects_to_remove(&id, &[], &saved).is_err());
    let mut overlapping = saved.to_vec();
    overlapping.push(ProjectSelection {
        project_path: "/unavailable".into(),
        ..saved[0].clone()
    });
    assert!(group_projects_to_remove(&id, &[worktree.into()], &overlapping).is_err());
}

struct Fixture {
    directory: tempfile::TempDir,
    store: Store,
    cache: Cache,
    source: SourceSelection,
    project: String,
}

impl Fixture {
    fn new() -> Self {
        let directory = tempfile::Builder::new()
            .prefix("cloud-project-")
            .tempdir()
            .unwrap();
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
        let project = project.to_str().unwrap().to_owned();
        Self {
            directory,
            store,
            cache: Cache::default(),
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

    fn authority(&self) -> ListingAuthority {
        ListingAuthority {
            binding: self.binding(),
            generation: 3,
            expires_at: 100,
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
        let authority = self.authority();
        discover_projects(
            &self.store,
            &mut self.cache,
            (&authority, 0),
            None,
            (known, false),
            &|| true,
            ListingWindow::new(tokio::time::Instant::now() + Duration::from_secs(60)),
        )
        .unwrap()
    }
}

#[test]
fn project_discovery_restarts_at_the_first_page_when_folder_access_changes_during_a_later_page() {
    let mut fixture = Fixture::new();
    let authority = fixture.authority();
    let before = fixture.discover(vec![fixture.source.clone()]);
    assert!(before.policy_generation.is_some());
    let scan_id = fixture
        .cache
        .listing
        .recent_projects
        .as_ref()
        .unwrap()
        .scan_id
        .clone();
    let changed = std::cell::Cell::new(false);
    let now = || {
        if !changed.replace(true) {
            fixture.store.grant_dir("Documents").unwrap();
        }
        tokio::time::Instant::now()
    };
    let page = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        (&authority, 0),
        Some(&Cursor {
            environment: "native".into(),
            cwd: fixture.project.clone(),
            scan_id,
        }),
        (vec![fixture.source.clone()], false),
        &|| true,
        ListingWindow {
            deadline: tokio::time::Instant::now() + Duration::from_secs(60),
            now: &now,
            indexed_only: false,
            more_roots: false,
        },
    )
    .unwrap();
    assert!(changed.get());
    assert!(page.partial && page.policy_generation.is_none());
    assert!(!page.retry_same_page);
    assert!(!page.scan_advanced && page.groups.is_empty() && page.source_roots.is_empty());
    let retry = fixture.discover(vec![fixture.source.clone()]);
    assert!(retry.policy_generation.is_some());
    assert_ne!(before.policy_generation, retry.policy_generation);
    assert!(retry.groups.iter().any(|group| group.capture_supported));
}

#[test]
fn later_settings_page_keeps_its_recent_scope_when_other_windows_scan() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let recent = base.join("z-recent");
    let old = base.join("a-old");
    for (cwd, activity) in [(&recent, 10), (&old, 0)] {
        fs::create_dir(cwd).unwrap();
        fixture
            .store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','pi',?1,'file','synthetic',?1,'synthetic','synthetic',?2)",
                rusqlite::params![cwd.to_str().unwrap(), activity],
            )
            .unwrap();
    }
    let authority = fixture.authority();
    let read_first_page = |cache: &mut Cache| {
        discover_projects(
            &fixture.store,
            cache,
            (&authority, 0),
            None,
            (Vec::new(), false),
            &|| true,
            ListingWindow::new(tokio::time::Instant::now() + Duration::from_secs(60)),
        )
        .unwrap()
    };
    let first = fixture
        .cache
        .with_listing_reader("settings", read_first_page);
    assert_eq!(first.groups.len(), 1);
    assert_eq!(Path::new(&first.groups[0].path), recent);
    let cursor = first.next_cursor.unwrap();
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET updated_at_epoch=20 WHERE cwd=?1",
            [old.to_str().unwrap()],
        )
        .unwrap();
    for label in ["main", "onboarding"] {
        let newer = fixture.cache.with_listing_reader(label, read_first_page);
        assert_eq!(Path::new(&newer.groups[0].path), old);
    }

    let read_next_page = |cache: &mut Cache| {
        discover_projects(
            &fixture.store,
            cache,
            (&authority, 0),
            Some(&cursor),
            (vec![fixture.source.clone()], false),
            &|| true,
            ListingWindow::new(tokio::time::Instant::now() + Duration::from_secs(60)),
        )
        .unwrap()
    };
    assert!(
        fixture
            .cache
            .with_listing_reader("main", read_next_page)
            .policy_generation
            .is_none()
    );
    let page = fixture
        .cache
        .with_listing_reader("settings", read_next_page);
    assert!(page.policy_generation.is_some());
    assert!(page.next_cursor.is_none());
    assert!(
        page.groups
            .iter()
            .any(|group| Path::new(&group.path) == old)
    );
    assert!(
        !page
            .groups
            .iter()
            .any(|group| Path::new(&group.path) == recent)
    );
    assert!(page.groups.iter().any(|group| {
        group.path == fixture.project && group.capture_supported && group.session_count == 0
    }));
}

#[test]
fn incomplete_hidden_folder_does_not_block_index_counts() {
    let fixture = Fixture::new();
    let hidden = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join(".hidden");
    fs::create_dir(&hidden).unwrap();
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','pi','hidden','file','synthetic',?1,'synthetic','synthetic',1)",
            [hidden.to_str().unwrap()],
        )
        .unwrap();
    let deadline = tokio::time::Instant::now();
    let page = discover_projects(
        &fixture.store,
        &mut Cache::default(),
        (&fixture.authority(), 0),
        None,
        (Vec::new(), false),
        &|| true,
        ListingWindow {
            deadline,
            now: &|| deadline - Duration::from_millis(1),
            indexed_only: true,
            more_roots: false,
        },
    )
    .unwrap();
    assert!(page.groups.is_empty());
    assert!(page.indexed_counts_complete);
    assert!(!page.partial);
}

#[test]
fn index_only_pages_keep_onboardings_recent_membership_after_activity_changes() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let recent = base.join("recent");
    let old = base.join("old");
    for (cwd, activity) in [(&recent, 10), (&old, 0)] {
        fs::create_dir(cwd).unwrap();
        fixture
            .store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','pi',?1,'file','synthetic',?1,'synthetic','synthetic',?2)",
                rusqlite::params![cwd.to_str().unwrap(), activity],
            )
            .unwrap();
    }
    let authority = fixture.authority();
    let read = |cache: &mut Cache, cursor: Option<&Cursor>, indexed_only| {
        discover_projects(
            &fixture.store,
            cache,
            (&authority, 0),
            cursor,
            (Vec::new(), false),
            &|| true,
            ListingWindow {
                indexed_only,
                ..ListingWindow::new(tokio::time::Instant::now() + Duration::from_secs(60))
            },
        )
    };
    let first = read(&mut fixture.cache, None, false).unwrap();
    assert_eq!(Path::new(&first.groups[0].path), recent);
    let cursor = first.next_cursor.unwrap();
    fixture
        .store
        .lock()
        .execute(
            "UPDATE session SET updated_at_epoch=20 WHERE cwd=?1",
            [old.to_str().unwrap()],
        )
        .unwrap();
    let historical = fixture
        .cache
        .with_indexed_listing(|cache| read(cache, Some(&cursor), true))
        .unwrap();
    assert!(historical.indexed_counts_complete);
    assert_eq!(historical.groups.len(), 1);
    assert_eq!(Path::new(&historical.groups[0].path), old);
    let reread = fixture
        .cache
        .with_indexed_listing(|cache| read(cache, None, true))
        .unwrap();
    assert_eq!(reread.groups.len(), 1);
    assert_eq!(Path::new(&reread.groups[0].path), recent);
    assert_eq!(reread.next_cursor.unwrap().scan_id, cursor.scan_id);
}

#[test]
#[cfg(target_os = "macos")]
fn discovery_reports_only_ungranted_protected_names_from_sessions() {
    let mut fixture = Fixture::new();
    let home = antiburn_local::paths::home_dir().unwrap();
    let documents = home.join("Documents/synthetic-project");
    let downloads = home.join("Downloads/ignored-project");
    let managed = home.join("Documents/Codex/2026-12-04/synthetic-project");
    let desktop = home.join("Desktop/synthetic-project");
    for (environment, cwd, activity) in [
        ("native", &documents, 10),
        ("native", &downloads, 0),
        ("native", &managed, 0),
        ("wsl:synthetic", &desktop, 0),
    ] {
        fixture
            .store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES(?1,'pi',?2,'file','synthetic',?2,'synthetic','synthetic',?3)",
                rusqlite::params![environment, cwd.to_str().unwrap(), activity],
            )
            .unwrap();
    }
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO excluded_session_folder (path) VALUES (?1)",
            [downloads.to_str().unwrap()],
        )
        .unwrap();
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=?1",
            [desktop.to_str().unwrap()],
        )
        .unwrap();
    let first = fixture.discover(Vec::new());
    assert_eq!(first.deferred_dirs, ["Documents"]);
    assert_eq!(
        serde_json::to_value(&first).unwrap()["deferredDirs"],
        serde_json::json!(["Documents"])
    );
    let cursor = first.next_cursor.unwrap();
    let authority = fixture.authority();
    let later = |fixture: &mut Fixture, roots| {
        discover_projects(
            &fixture.store,
            &mut fixture.cache,
            (&authority, 0),
            Some(&cursor),
            (roots, false),
            &|| true,
            ListingWindow::new(tokio::time::Instant::now() + Duration::from_secs(60)),
        )
        .unwrap()
    };
    assert!(later(&mut fixture, Vec::new()).deferred_dirs.is_empty());
    let source = fixture.source.clone();
    assert_eq!(later(&mut fixture, vec![source]).deferred_dirs, ["Desktop"]);
    fixture.store.grant_dir("Documents").unwrap();
    let reset = later(&mut fixture, Vec::new());
    assert!(reset.policy_generation.is_none());
    assert!(reset.deferred_dirs.is_empty());
    let policy = fixture.store.repository_policy_snapshot().unwrap();
    let paths = SessionFolderPaths::new(&policy.granted_dirs);
    assert_eq!(
        deferred_session_directory(
            &paths,
            &policy.ignored_paths,
            &policy.granted_dirs,
            "native",
            documents.to_str().unwrap()
        ),
        None
    );
}

/// Use the Settings listing and confirmation before the scheduler fixture saves its policy.
pub(in crate::cloud) fn confirm_late_folder(
    store: &Store,
    roots: &[SourceSelection],
    path: &Path,
) -> (Vec<ProjectSelection>, BTreeMap<String, bool>) {
    let authority = ListingAuthority {
        binding: DestinationBinding {
            account_id: "account".into(),
            destination_id: "personal".into(),
        },
        generation: 1,
        expires_at: 100,
    };
    let mut cache = Cache::default();
    for turn in 0..12 {
        let page = discover_projects(
            store,
            &mut cache,
            (&authority, 0),
            None,
            (roots.to_vec(), false),
            &|| true,
            ListingWindow::new(tokio::time::Instant::now() + Duration::from_secs(60)),
        )
        .unwrap();
        if let Some(group) = page.groups.iter().find(|g| {
            Path::new(&g.path) == path && g.capture_supported && g.projects.len() == roots.len()
        }) {
            assert!(turn > 0, "expected the Pi binding on a later turn");
            let choices = BTreeMap::from([(group.id.clone(), true)]);
            confirm_project_choices_in_roots(
                store,
                &mut cache,
                &authority.binding,
                &choices,
                &group.projects.iter().cloned().collect(),
                &|| true,
                roots.to_vec(),
            )
            .unwrap();
            return (group.projects.clone(), choices);
        }
        assert!(page.retry_same_page);
    }
    panic!("Settings did not qualify the late folder");
}

#[test]
fn pi_folder_can_be_confirmed_and_saved_before_the_next_listing_turn() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let root = base.join(".pi/agent/sessions");
    fs::create_dir_all(&root).unwrap();
    // Overwrite two existing files in enumeration order. Creation order and
    // filename order do not determine which header the filesystem returns first.
    for n in 0..16_385 {
        fs::write(root.join(format!("day_{n}.jsonl")), b"").unwrap();
    }
    let names: Vec<_> = fs::read_dir(&root)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    let late = base.join("late-project");
    fs::create_dir(&late).unwrap();
    for (file, cwd) in [
        (names.first().unwrap(), Path::new(&fixture.project)),
        (names.last().unwrap(), late.as_path()),
    ] {
        let id = file
            .file_stem()
            .unwrap()
            .to_str()
            .unwrap()
            .strip_prefix("day_")
            .unwrap();
        fs::write(
            file,
            format!(
                "{}\n",
                serde_json::json!({"type":"session","id":id,"cwd":cwd})
            ),
        )
        .unwrap();
    }
    fixture.source = SourceSelection {
        source_kind: SourceKind::PiJsonl,
        path: root.to_str().unwrap().into(),
    };
    let binding = fixture.binding();
    // The Claude index needs several SQL pages, even though its recorded files are gone.
    fixture.store.lock().execute("WITH RECURSIVE n(i) AS (VALUES(1) UNION ALL SELECT i+1 FROM n WHERE i<1537)
        INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,first_seen_at,last_seen_at,updated_at_epoch)
        SELECT 'native','claude-code','old-'||i,'file',?1||'/missing/'||i||'/session.jsonl','synthetic','synthetic',1 FROM n", [base.to_str().unwrap()]).unwrap();
    let claude_root = base.join("recorded-claude");
    fs::create_dir(&claude_root).unwrap();
    let claude_cwd = base.join("claude-project");
    fs::create_dir(&claude_cwd).unwrap();
    write_indexed_claude(&fixture.store, &claude_root, &claude_cwd, "real-claude");
    let mut authority = fixture.authority();
    authority.expires_at = i64::MAX;
    let listing = |fixture: &mut Fixture| {
        fixture.cache.with_listing_reader("onboarding", |cache| {
            list_project_roots_and_groups(
                &fixture.store,
                cache,
                &authority,
                0,
                None,
                false,
                Some(&base),
                Vec::new(),
                &|| true,
            )
            .unwrap()
        })
    };
    use file_sources::tree_scan::{ENTRY_READS, HEADER_READS};
    ENTRY_READS.set(0);
    HEADER_READS.set(0);
    let first = listing(&mut fixture);
    let (entries, headers) = (ENTRY_READS.get(), HEADER_READS.get());
    assert!(entries > 0 && headers > 0);
    assert!(entries + headers <= PROJECT_SCAN_CANDIDATES);
    assert!(first.retry_same_page);
    let group = first
        .groups
        .iter()
        .find(|g| g.path == fixture.project)
        .unwrap();
    assert!(group.capture_supported);
    assert!(!first.groups.iter().any(|g| Path::new(&g.path) == late));
    let choices = BTreeMap::from([(group.id.clone(), true)]);
    confirm_project_sources(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &choices,
        &group.projects.iter().cloned().collect(),
        &|| true,
        Some(&base),
        &[],
    )
    .unwrap();
    fixture
        .store
        .save_cloud_sync_policy(
            &binding.account_id,
            &binding.destination_id,
            ORIGIN,
            std::slice::from_ref(&fixture.source),
            &group.projects,
            &choices,
        )
        .unwrap();
    let reopened = Store::open(&base).unwrap();
    assert_eq!(
        reopened
            .cloud_sync_policy(&binding.account_id, &binding.destination_id, ORIGIN)
            .unwrap()
            .unwrap()
            .projects,
        group.projects
    );
    assert_eq!((ENTRY_READS.get(), HEADER_READS.get()), (entries, headers));
    fixture.store = reopened;
    fixture.cache = Cache::default();
    assert!(listing(&mut fixture).retry_same_page);
    for _ in 0..48 {
        let page = listing(&mut fixture);
        if !page.retry_same_page {
            assert!(
                page.groups
                    .iter()
                    .any(|group| group.capture_supported && Path::new(&group.path) == claude_cwd)
            );
            let late_group = page
                .groups
                .iter()
                .find(|g| g.capture_supported && Path::new(&g.path) == late)
                .unwrap();
            let choices = BTreeMap::from([(late_group.id.clone(), true)]);
            let projects = late_group.projects.iter().cloned().collect();
            confirm_project_sources(
                &fixture.store,
                &mut fixture.cache,
                &binding,
                &choices,
                &projects,
                &|| true,
                Some(&base),
                &[],
            )
            .unwrap();
            fixture
                .store
                .save_cloud_sync_policy(
                    &binding.account_id,
                    &binding.destination_id,
                    ORIGIN,
                    std::slice::from_ref(&fixture.source),
                    &late_group.projects,
                    &choices,
                )
                .unwrap();
            assert_eq!(
                Store::open(&base)
                    .unwrap()
                    .cloud_sync_policy(&binding.account_id, &binding.destination_id, ORIGIN)
                    .unwrap()
                    .unwrap()
                    .projects,
                late_group.projects
            );
            fs::remove_file(names.last().unwrap()).unwrap();
            assert!(
                confirm_project_sources(
                    &fixture.store,
                    &mut fixture.cache,
                    &binding,
                    &choices,
                    &projects,
                    &|| true,
                    Some(&base),
                    &[],
                )
                .is_err()
            );
            return;
        }
    }
    panic!("Pi listing did not reach the last folder");
}

#[test]
fn onboarding_preview_matches_full_bindings_without_saving_choices() {
    let mut fixture = Fixture::new();
    let binding = fixture.binding();
    let sources = vec![fixture.source.clone()];
    let preview = discover_project_preview(
        &fixture.store,
        &binding,
        sources.clone(),
        tokio::time::Instant::now() + Duration::from_secs(5),
        &|| true,
    )
    .unwrap();
    let full = fixture.discover(sources);
    assert_eq!(preview.groups.len(), 1);
    assert_eq!(preview.groups[0].id, full.groups[0].id);
    assert_eq!(preview.groups[0].projects, full.groups[0].projects);
    assert!(
        fixture
            .store
            .cloud_draft(&binding.account_id, &binding.destination_id)
            .unwrap()
            .is_none()
    );
}

#[test]
fn onboarding_preview_scans_past_excluded_codex_rollouts() {
    let mut fixture = Fixture::new();
    let sessions = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("sessions");
    fs::create_dir(&sessions).unwrap();
    for index in 1..=6 {
        let id = format!("12345678-1234-4234-8234-123456789a{index:02x}");
        let source = if index == 1 {
            serde_json::json!("cli")
        } else {
            serde_json::json!({"subagent": "guardian"})
        };
        fs::write(
            sessions.join(format!("rollout-2026-11-19T12-00-00-{id}.jsonl")),
            format!(
                "{}\n",
                serde_json::json!({
                    "type": "session_meta",
                    "payload": {"id": id, "cwd": fixture.project, "source": source}
                })
            ),
        )
        .unwrap();
    }
    let sources = vec![SourceSelection {
        source_kind: SourceKind::CodexJsonl,
        path: sessions.to_str().unwrap().into(),
    }];
    let preview = discover_project_preview(
        &fixture.store,
        &fixture.binding(),
        sources.clone(),
        tokio::time::Instant::now() + Duration::from_secs(5),
        &|| true,
    )
    .unwrap();
    let full = fixture.discover(sources);
    assert_eq!(preview.groups.len(), 1);
    assert_eq!(full.groups.len(), 1);
    assert_eq!(preview.groups[0].projects, full.groups[0].projects);
}

#[test]
fn onboarding_codex_preview_does_not_wait_for_a_state_lock() {
    let temporary = tempfile::tempdir().unwrap();
    let base = temporary.path().canonicalize().unwrap();
    let sessions = base.join("sessions");
    fs::create_dir(&sessions).unwrap();
    let connection = rusqlite::Connection::open(base.join("state_5.sqlite")).unwrap();
    connection
        .execute_batch("CREATE TABLE threads(id TEXT, thread_source TEXT); BEGIN EXCLUSIVE;")
        .unwrap();

    let start = std::time::Instant::now();
    let deadline = start + Duration::from_millis(250);
    let mut scan = file_sources::TreeScan::new(SourceKind::CodexJsonl, &sessions).unwrap();
    let listing = scan.turn_until(512, &sync::metadata_limits(), Some(deadline), &|| true);
    assert!(matches!(listing, Err(antiburn_cloud_capture::Error::Busy)));
    let result =
        file_sources::preview_codex(&sessions, &sync::metadata_limits(), deadline, &|| true);
    assert!(matches!(result, Err(antiburn_cloud_capture::Error::Busy)));
    assert!(start.elapsed() < Duration::from_millis(850));
}

#[test]
fn discovery_hides_dot_directories_and_keeps_hidden_linked_worktrees() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let hidden = base.join(".claude/audit");
    fs::create_dir_all(&hidden).unwrap();
    let linked = base.join(".worktrees");
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=?1",
            [hidden.to_str().unwrap()],
        )
        .unwrap();
    let binding = fixture.binding();
    let preview = discover_project_preview(
        &fixture.store,
        &binding,
        vec![fixture.source.clone()],
        tokio::time::Instant::now() + Duration::from_secs(5),
        &|| true,
    )
    .unwrap();
    assert!(preview.groups.is_empty());
    let discovery = fixture.discover(vec![fixture.source.clone()]);
    assert!(discovery.groups.is_empty());
    assert!(!discovery.partial);

    for args in [
        vec!["init", "--quiet"],
        vec![
            "-c",
            "user.name=Synthetic",
            "-c",
            "user.email=synthetic@example.test",
            "commit",
            "--quiet",
            "--allow-empty",
            "-m",
            "initial",
        ],
        vec![
            "worktree",
            "add",
            "--quiet",
            "--detach",
            linked.to_str().unwrap(),
        ],
    ] {
        assert!(
            std::process::Command::new("git")
                .current_dir(&fixture.project)
                .args(args)
                .status()
                .unwrap()
                .success()
        );
    }
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=?1",
            [linked.to_str().unwrap()],
        )
        .unwrap();
    fixture.cache = Cache::default();
    let discovery = fixture.discover(vec![fixture.source.clone()]);
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    assert_eq!(group.path, fixture.project);
    assert!(group.capture_supported);
    assert_eq!(group.worktree_count, 1);
    assert!(
        group
            .folder_paths
            .contains(&linked.to_str().unwrap().into())
    );

    fixture
        .store
        .set_session_folder_enabled(linked.to_str().unwrap(), false, &[])
        .unwrap();
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute("UPDATE session_v2 SET directory=?1", [&fixture.project])
        .unwrap();
    fixture.cache = Cache::default();
    let sources = vec![fixture.source.clone()];
    let preview = discover_project_preview(
        &fixture.store,
        &binding,
        sources.clone(),
        tokio::time::Instant::now() + Duration::from_secs(5),
        &|| true,
    )
    .unwrap();
    let discovery = fixture.discover(sources);
    for result in [preview, discovery] {
        assert_eq!(result.groups.len(), 1);
        let group = &result.groups[0];
        assert_eq!(group.path, fixture.project);
        assert_eq!(group.folder_paths, [fixture.project.clone()]);
        assert_eq!(group.worktree_count, 0);
        assert!(group.capture_supported);
        assert_eq!(group.projects.len(), 1);
        assert_eq!(group.projects[0].project_path, fixture.project);
    }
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
            &|| true,
        )
        .is_err()
    );
}

#[test]
fn first_save_checks_more_than_one_page_of_opencode_folders() {
    let mut fixture = Fixture::new();
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let base = fixture.directory.path().canonicalize().unwrap();
    let connection = rusqlite::Connection::open(&fixture.source.path).unwrap();
    let mut choices = BTreeMap::new();
    let mut projects = BTreeSet::new();
    for index in 0..33 {
        let project = base.join(format!("project-{index:02}"));
        fs::create_dir(&project).unwrap();
        let project = project.to_str().unwrap();
        let id = format!("synthetic-project-{index:02}");
        connection
            .execute(
                "INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated)
                 VALUES (?1, 'global', ?1, ?2, '2.3.0', 1, 2)",
                rusqlite::params![id, project],
            )
            .unwrap();
        choices.insert(group_id("native", project), true);
        projects.insert(ProjectSelection {
            source_kind: fixture.source.source_kind,
            source_path: fixture.source.path.clone(),
            project_path: project.into(),
        });
    }
    drop(connection);
    let binding = fixture.binding();
    confirm_project_choices(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &choices,
        &projects,
        &|| true,
    )
    .unwrap();
}

#[test]
fn first_save_accepts_a_folder_with_complete_evidence_from_only_one_source() {
    let mut fixture = Fixture::new();
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let claude = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("claude");
    fs::create_dir(&claude).unwrap();
    let transcript = claude.join("synthetic-claude.jsonl");
    fs::write(
        &transcript,
        format!(
            "{}\nnot-json\n",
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
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','claude-code','synthetic-claude','file',?1,?2,
                'synthetic','synthetic',1)",
            rusqlite::params![transcript.to_str().unwrap(), fixture.project],
        )
        .unwrap();
    let known = known_sources(&fixture.store, Vec::new(), &|| true).unwrap();
    let discovery = fixture.discover(known.0);
    assert!(discovery.partial);
    let group = &discovery.groups[0];
    assert!(group.capture_supported);
    let projects = group.projects.iter().cloned().collect();
    let choices = BTreeMap::from([(group.id.clone(), true)]);
    let binding = fixture.binding();
    confirm_project_choices(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &choices,
        &projects,
        &|| true,
    )
    .unwrap();
    assert_eq!(group.projects.len(), 1);
    assert_eq!(group.projects[0].source_kind, fixture.source.source_kind);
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
    let authority = fixture.authority();
    let known = known_sources(
        &fixture.store,
        [PathBuf::from(&fixture.source.path)],
        &|| true,
    )
    .unwrap();
    let discovery = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        (&authority, 0),
        None,
        known,
        &|| true,
        ListingWindow::new(tokio::time::Instant::now() + PROJECT_LISTING_BUDGET),
    )
    .unwrap();

    assert!(!discovery.partial);
    assert!(!discovery.retry_same_page);
    assert!(
        serde_json::to_value(&discovery)
            .unwrap()
            .get("retrySamePage")
            .is_none()
    );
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
    let authority = fixture.authority();
    assert!(authority.matches(&fixture.binding(), 3, 99));
    assert!(!authority.matches(&wrong, 3, 99));
    assert!(!authority.matches(&fixture.binding(), 4, 99));
    assert!(!authority.matches(&fixture.binding(), 3, 100));
    let other_workspace = DestinationBinding {
        account_id: "synthetic-user".into(),
        destination_id: "another-workspace".into(),
    };
    assert!(!authority.matches(&other_workspace, 3, 99));
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    assert!(
        discover_projects(
            &fixture.store,
            &mut fixture.cache,
            (&authority, 0),
            None,
            (Vec::new(), false),
            &|| false,
            ListingWindow::new(tokio::time::Instant::now() + PROJECT_LISTING_BUDGET),
        )
        .is_err()
    );
}

#[test]
fn cloud_project_discovery_expired_budget_keeps_suggestions_without_claiming_source_proof() {
    let mut fixture = Fixture::new();
    fixture.save_source("synthetic-user", "synthetic-personal", true);
    fixture
        .store
        .lock()
        .execute(
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,
                cwd,first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','opencode','synthetic-id','providerDb','synthetic-source',
                ?1,'synthetic','synthetic',1)",
            [&fixture.project],
        )
        .unwrap();
    let authority = fixture.authority();
    let discovery = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        (&authority, 0),
        None,
        (Vec::new(), false),
        &|| true,
        ListingWindow::new(tokio::time::Instant::now()),
    )
    .unwrap();
    assert!(discovery.partial);
    assert!(!discovery.retry_same_page);
    assert!(discovery.source_roots.is_empty());
    assert_eq!(discovery.groups.len(), 1);
    assert_eq!(discovery.groups[0].path, fixture.project);
    assert!(!discovery.groups[0].capture_supported);
    assert!(discovery.groups[0].projects.is_empty());
    assert!(fixture.cache.evidence.is_empty());
}

#[test]
fn an_empty_first_root_consumed_at_the_deadline_continues_to_a_healthy_root() {
    let mut fixture = Fixture::new();
    let empty = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("a-empty");
    fs::create_dir(&empty).unwrap();
    let roots = vec![
        SourceSelection {
            source_kind: SourceKind::ClaudeJsonl,
            path: empty.to_str().unwrap().into(),
        },
        fixture.source.clone(),
    ];
    let write_session = |id: &str, epoch: i64| {
        fixture
            .store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                  first_seen_at,last_seen_at,updated_at_epoch)
                 VALUES('native','pi',?1,'file',?1,?2,'synthetic','synthetic',?3)",
                rusqlite::params![id, fixture.project, epoch],
            )
            .unwrap();
    };
    write_session("synthetic-first", 1);
    let authority = fixture.authority();
    let start = tokio::time::Instant::now();
    let deadline = start + PROJECT_LISTING_BUDGET;
    let calls = std::cell::Cell::new(0);
    // Admit the empty root, then expire before the second root starts.
    let now = || {
        let n = calls.get();
        calls.set(n + 1);
        if n < 3 { start } else { deadline }
    };
    let first = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        (&authority, 0),
        None,
        (roots.clone(), false),
        &|| true,
        ListingWindow {
            deadline,
            now: &now,
            indexed_only: false,
            more_roots: false,
        },
    )
    .unwrap();
    assert!(first.partial && first.retry_same_page && first.scan_advanced);
    assert!(first.indexed_counts_complete);
    assert_eq!(
        fixture
            .cache
            .listing
            .provider_progress
            .as_ref()
            .unwrap()
            .first,
        1
    );
    write_session("synthetic-second", 2);
    let indexed = discover_projects(
        &fixture.store,
        &mut Cache::default(),
        (&authority, 0),
        None,
        (roots.clone(), true),
        &|| true,
        ListingWindow {
            indexed_only: true,
            ..ListingWindow::new(tokio::time::Instant::now() + PROJECT_LISTING_BUDGET)
        },
    )
    .unwrap();
    assert!(indexed.indexed_counts_complete);
    assert!(!indexed.partial);
    assert!(indexed.source_roots.is_empty());
    assert_eq!(indexed.groups.len(), 1);
    assert_eq!(indexed.groups[0].session_count, 2);
    assert!(!indexed.groups[0].capture_supported);
    calls.set(0);
    let resumed = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        (&authority, 0),
        None,
        (roots.clone(), false),
        &|| true,
        ListingWindow {
            deadline,
            now: &now,
            indexed_only: false,
            more_roots: false,
        },
    )
    .unwrap();
    assert!(resumed.source_roots.contains(&fixture.source));
    assert_eq!(resumed.groups[0].session_count, 2);
    assert_eq!(resumed.groups[0].activity_epoch, Some(2));
    let next = fixture.discover(roots);
    assert!(!next.retry_same_page);
    assert!(next.indexed_counts_complete);
    assert!(
        next.groups
            .iter()
            .any(|g| g.capture_supported && g.path == fixture.project && g.session_count == 2)
    );
}

#[test]
fn provider_deadline_retains_git_progress_for_the_same_listing_page() {
    let mut fixture = Fixture::new();
    let later = Path::new(&fixture.project).join("later-recorded-folder");
    fs::create_dir(&later).unwrap();
    let later = later.to_str().unwrap();
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=?1 WHERE id <> 'ses_child'",
            [later],
        )
        .unwrap();
    let authority = fixture.authority();
    let read_cutoff_page = |cache: &mut Cache| {
        let start = tokio::time::Instant::now();
        let deadline = start + PROJECT_LISTING_BUDGET;
        // The first six budget checks admit the root and its first recorded CWD.
        let checks_left = std::cell::Cell::new(6usize);
        let now = || match checks_left.get() {
            0 => deadline,
            remaining => {
                checks_left.set(remaining - 1);
                start
            }
        };
        discover_projects(
            &fixture.store,
            cache,
            (&authority, 0),
            None,
            (vec![fixture.source.clone()], false),
            &|| true,
            ListingWindow {
                deadline,
                now: &now,
                indexed_only: false,
                more_roots: false,
            },
        )
        .unwrap()
    };

    let first = read_cutoff_page(&mut fixture.cache);
    assert!(first.partial);
    assert_eq!(serde_json::to_value(&first).unwrap()["retrySamePage"], true);
    assert_eq!(first.groups.len(), 1);
    assert!(first.groups[0].capture_supported);
    assert_eq!(first.groups[0].path, fixture.project);

    let repeated = read_cutoff_page(&mut fixture.cache);
    assert!(
        repeated
            .groups
            .iter()
            .any(|group| group.path == fixture.project)
    );
    assert!(repeated.groups.iter().any(|group| group.path == later) || repeated.retry_same_page);

    let finished = fixture.discover(vec![fixture.source.clone()]);
    assert!(!finished.partial);
    assert!(!finished.retry_same_page);
    assert!(finished.groups.iter().any(|group| group.path == later));
}

#[test]
fn cloud_project_discovery_rechecks_scope_before_returning() {
    let mut fixture = Fixture::new();
    let authority = fixture.authority();
    let first_check = std::cell::Cell::new(true);
    let result = discover_projects(
        &fixture.store,
        &mut fixture.cache,
        (&authority, 0),
        None,
        (Vec::new(), false),
        &|| first_check.replace(false),
        ListingWindow::new(tokio::time::Instant::now()),
    );
    assert!(matches!(result, Err(error) if error == "Cloud account changed."));
}

#[test]
fn index_only_discovery_restarts_if_folder_policy_changes_during_the_read() {
    let mut fixture = Fixture::new();
    let authority = fixture.authority();
    fixture.discover(Vec::new());
    let change_policy = std::cell::Cell::new(false);
    let page = fixture
        .cache
        .with_indexed_listing(|cache| {
            discover_projects(
                &fixture.store,
                cache,
                (&authority, 0),
                None,
                (Vec::new(), false),
                &|| {
                    if change_policy.replace(true) {
                        fixture.store.add_scan_root(&fixture.project).unwrap();
                    }
                    true
                },
                ListingWindow {
                    indexed_only: true,
                    ..ListingWindow::new(tokio::time::Instant::now() + PROJECT_LISTING_BUDGET)
                },
            )
        })
        .unwrap();
    assert!(page.policy_generation.is_none());
    assert!(!page.indexed_counts_complete);
    assert!(page.groups.is_empty());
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
fn cloud_project_discovery_keeps_explicit_custom_access_beyond_512_roots() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let mut known = Vec::new();
    for index in 0..512 {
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
    assert!(!partial);
    assert_eq!(roots.len(), 513);
    assert!(roots.iter().any(|root| root.path == path.to_str().unwrap()));
}

#[test]
fn cloud_project_discovery_keeps_codex_when_claude_fills_the_root_budget() {
    let directory = tempfile::tempdir().unwrap();
    let base = directory.path().canonicalize().unwrap();
    let mut known = Vec::new();
    for index in 0..512 {
        let path = base.join(format!("claude-{index:03}"));
        fs::create_dir(&path).unwrap();
        known.push(SourceSelection {
            source_kind: SourceKind::ClaudeJsonl,
            path: path.to_str().unwrap().into(),
        });
    }
    let codex = base.join("codex");
    fs::create_dir(&codex).unwrap();
    let codex = SourceSelection {
        source_kind: SourceKind::CodexJsonl,
        path: codex.to_str().unwrap().into(),
    };
    known.push(codex.clone());

    let (roots, partial) = merge_sources(known.clone(), &[]).unwrap();
    assert!(!partial);
    assert_eq!(roots.len(), 513);
    assert!(roots.contains(&codex));

    let opted_out = Folder {
        source_kind: codex.source_kind,
        path: codex.path.clone(),
        selected: false,
        ..Folder::default()
    };
    let (roots, partial) = merge_sources(known, &[opted_out]).unwrap();
    assert!(!partial);
    assert_eq!(roots.len(), 512);
    assert!(!roots.contains(&codex));
}

#[test]
fn cloud_project_discovery_admits_more_than_100_indexed_provider_roots() {
    let fixture = Fixture::new();
    let directory = fixture.directory.path().canonicalize().unwrap();
    for index in 0..101 {
        let root = directory.join(format!("claude-{index:03}"));
        fs::create_dir(&root).unwrap();
        let transcript = root.join("session.jsonl");
        fixture
            .store
            .lock()
            .execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                    first_seen_at,last_seen_at,updated_at_epoch)
                 VALUES('native','claude-code',?1,'file',?2,?3,'synthetic','synthetic',1)",
                rusqlite::params![
                    index.to_string(),
                    transcript.to_str().unwrap(),
                    fixture.project
                ],
            )
            .unwrap();
    }
    let mut scan = ClaudeSourceRoots::default();
    while !scan.complete {
        let previous = scan.after.clone();
        let remaining = std::cell::Cell::new(7_u8);
        scan.advance(&fixture.store, &|| {
            let n = remaining.get();
            remaining.set(n.saturating_sub(1));
            n > 0
        })
        .unwrap();
        assert!(scan.complete || scan.after > previous);
    }
    let (known, index_partial) = known_database_sources(&scan, Vec::new(), &|| true);
    let (roots, discovery_partial) = merge_sources(known, &[]).unwrap();
    assert_eq!(roots.len(), 101);
    assert!(!index_partial);
    assert!(!discovery_partial);
}

fn write_indexed_claude(store: &Store, root: &Path, cwd: &Path, id: &str) {
    let transcript = root.join(format!("{id}.jsonl"));
    fs::write(&transcript, format!("{}\n", serde_json::json!({"type":"user","sessionId":id,"cwd":cwd,"message":{"role":"user","content":"Synthetic fixture"}}))).unwrap();
    store.lock().execute("INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,first_seen_at,last_seen_at,updated_at_epoch) VALUES('native','claude-code',?1,'file',?2,?3,'synthetic','synthetic',1)", rusqlite::params![id,transcript.to_str().unwrap(),cwd.to_str().unwrap()]).unwrap();
}

#[test]
#[cfg(unix)]
fn confirm_claude_root_accepts_the_recorded_alias_until_it_is_retargeted() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let root = base.join("claude");
    let alias = base.join("recorded");
    fs::create_dir(&root).unwrap();
    std::os::unix::fs::symlink(&root, &alias).unwrap();
    write_indexed_claude(
        &fixture.store,
        &alias,
        Path::new(&fixture.project),
        "alias-session",
    );
    let mut authority = fixture.authority();
    authority.expires_at = i64::MAX;
    let first = list_project_roots_and_groups(
        &fixture.store,
        &mut fixture.cache,
        &authority,
        0,
        None,
        false,
        None,
        Vec::new(),
        &|| true,
    )
    .unwrap();
    assert!(first.retry_same_page);
    let preview = list_project_roots_and_groups(
        &fixture.store,
        &mut fixture.cache,
        &authority,
        0,
        None,
        true,
        None,
        Vec::new(),
        &|| true,
    )
    .unwrap();
    assert!(preview.groups.iter().any(|group| group.capture_supported));
    let inventory = &fixture.cache.listing.root_scan.as_ref().unwrap().inventory;
    assert!(inventory.started);
    assert!(inventory.claude.after.is_empty());
    assert!(!inventory.claude.complete);
    let page = loop {
        let page = list_project_roots_and_groups(
            &fixture.store,
            &mut fixture.cache,
            &authority,
            0,
            None,
            false,
            None,
            Vec::new(),
            &|| true,
        )
        .unwrap();
        if !page.retry_same_page {
            break page;
        }
    };
    let group = page.groups.iter().find(|g| g.capture_supported).unwrap();
    let choices = [(group.id.clone(), true)].into();
    let projects = group.projects.iter().cloned().collect();
    let refreshing = list_project_roots_and_groups(
        &fixture.store,
        &mut fixture.cache,
        &authority,
        0,
        None,
        false,
        None,
        Vec::new(),
        &|| true,
    )
    .unwrap();
    assert!(refreshing.retry_same_page);
    let confirm = |cache: &mut Cache| {
        confirm_project_sources(
            &fixture.store,
            cache,
            &authority.binding,
            &choices,
            &projects,
            &|| true,
            None,
            &[],
        )
    };
    assert!(confirm(&mut fixture.cache).is_ok());
    assert!(confirm(&mut Cache::default()).is_ok());
    fs::remove_file(&alias).unwrap();
    std::os::unix::fs::symlink(&base, &alias).unwrap();
    assert!(confirm(&mut Cache::default()).is_err());
}

#[test]
fn deferred_claude_evidence_advances_and_a_missing_candidate_cannot_skip_the_next_folder() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let root = base.join("claude");
    fs::create_dir(&root).unwrap();
    for id in ["a", "b", "c"] {
        let cwd = base.join(id);
        fs::create_dir(&cwd).unwrap();
        write_indexed_claude(&fixture.store, &root, &cwd, id);
    }
    let roots = vec![SourceSelection {
        source_kind: SourceKind::ClaudeJsonl,
        path: root.to_str().unwrap().into(),
    }];
    fixture.cache.claude_scan_limit = Some(1);
    let first = fixture.discover(roots.clone());
    assert!(first.retry_same_page && first.scan_advanced);
    let pending = fixture
        .cache
        .listing
        .provider_progress
        .as_mut()
        .unwrap()
        .headers
        .as_mut()
        .unwrap();
    assert_eq!(pending.candidates.front().unwrap().native_session_id(), "b");
    // Simulate a deadline after the first CWD of b. Its offset is invalid for c.
    pending.paths_done = 1;
    fs::remove_file(root.join("b.jsonl")).unwrap();
    let next = fixture.discover(roots);
    assert!(next.partial && !next.retry_same_page);
    assert!(
        next.groups
            .iter()
            .any(|g| g.capture_supported && Path::new(&g.path) == base.join("c"))
    );
}

#[test]
fn confirm_project_reads_a_candidate_deferred_by_the_claude_budget() {
    let fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let root = base.join("claude");
    fs::create_dir(&root).unwrap();
    let unrelated = base.join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    write_indexed_claude(&fixture.store, &root, &unrelated, "a");
    write_indexed_claude(&fixture.store, &root, &unrelated, "b");
    write_indexed_claude(&fixture.store, &root, Path::new(&fixture.project), "c");
    let projects = [ProjectSelection {
        source_kind: SourceKind::ClaudeJsonl,
        source_path: root.to_str().unwrap().into(),
        project_path: fixture.project.clone(),
    }]
    .into();
    let mut cache = Cache {
        claude_scan_limit: Some(1),
        ..Cache::default()
    };

    confirm_project_choices(
        &fixture.store,
        &mut cache,
        &fixture.binding(),
        &[(group_id("native", &fixture.project), true)].into(),
        &projects,
        &|| true,
    )
    .unwrap();
    assert_eq!(cache.evidence.len(), 3);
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
            "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','claude-code','synthetic-claude','file',?1,?2,
                'synthetic','synthetic',1)",
            rusqlite::params![transcript.to_str().unwrap(), fixture.project],
        )
        .unwrap();
    fixture.cache = Cache::default();
    let known = known_sources(&fixture.store, Vec::new(), &|| true).unwrap();
    assert!(!known.1);
    assert_eq!(
        known.0,
        vec![SourceSelection {
            source_kind: SourceKind::ClaudeJsonl,
            path: source.to_str().unwrap().into(),
        }]
    );
    let candidate = antiburn_cloud_capture::reopen_claude(
        &source,
        "synthetic-claude",
        None,
        &sync::metadata_limits(),
    )
    .unwrap();
    let size = transcript.metadata().unwrap().len();
    fixture.cache.scan_bytes = CLAUDE_SCAN_BYTES - size + 1;
    assert!(
        fixture
            .cache
            .evidence(
                "synthetic-user",
                "synthetic-personal",
                &known.0[0],
                &candidate,
                &sync::metadata_limits(),
            )
            .unwrap()
            .is_none()
    );
    assert_eq!(fixture.cache.scan_bytes, CLAUDE_SCAN_BYTES - size + 1);

    let discovery = fixture.discover(known.0.clone());
    assert!(!discovery.partial);
    assert_eq!(discovery.groups.len(), 1);
    let group = &discovery.groups[0];
    assert_eq!(group.agents, vec!["claude-code"]);
    assert_eq!(group.session_count, 1);
    assert_eq!(group.capture_session_count, 1);
    assert!(group.capture_supported);

    use std::io::Write;
    let record = format!(
        "{}\n",
        serde_json::json!({
            "type": "assistant",
            "sessionId": "synthetic-claude",
            "message": {"role": "assistant", "content": "x".repeat(1024 * 1024)}
        })
    );
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&transcript)
        .unwrap();
    for _ in 0..129 {
        file.write_all(record.as_bytes()).unwrap();
    }
    let large_size = file.metadata().unwrap().len();
    drop(file);
    assert!(large_size > 128 * 1024 * 1024);
    let discovery = fixture.discover(known.0.clone());
    assert!(!discovery.partial);
    let group = &discovery.groups[0];
    assert!(group.capture_supported);
    assert_eq!(fixture.cache.scan_bytes, large_size);
    let mut approval_cache = Cache::default();
    confirm_project_choices(
        &fixture.store,
        &mut approval_cache,
        &fixture.binding(),
        &BTreeMap::from([(group.id.clone(), true)]),
        &group.projects.iter().cloned().collect(),
        &|| true,
    )
    .unwrap();
    assert_eq!(approval_cache.scan_bytes, large_size);

    let first = format!(
        "{}\n",
        serde_json::json!({
            "type": "user", "sessionId": "a-first", "cwd": fixture.project
        })
    );
    fs::write(source.join("a-first.jsonl"), &first).unwrap();
    fixture.cache = Cache::default();
    let discovery = fixture.discover(known.0.clone());
    assert!(discovery.partial);
    assert!(discovery.retry_same_page);
    assert_eq!(discovery.groups[0].capture_session_count, 1);
    assert_eq!(fixture.cache.scan_bytes, first.len() as u64);

    let discovery = fixture.discover(known.0);
    assert!(!discovery.partial);
    assert!(!discovery.retry_same_page);
    assert_eq!(discovery.groups[0].capture_session_count, 2);
    assert_eq!(fixture.cache.scan_bytes, large_size);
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
    let known = known_sources(
        &fixture.store,
        vec![PathBuf::from(&fixture.source.path)],
        &|| true,
    )
    .unwrap();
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
fn project_scans_resume_after_4096_candidates_to_find_a_late_folder() {
    let mut fixture = Fixture::new();
    let root = fixture.directory.path().canonicalize().unwrap();
    let unrelated = root.join("unrelated");
    fs::create_dir(&unrelated).unwrap();
    let connection = rusqlite::Connection::open(&fixture.source.path).unwrap();
    connection
        .execute(
            "WITH RECURSIVE extra(n) AS (
                VALUES(1) UNION ALL SELECT n+1 FROM extra WHERE n < 4097
             )
             INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated)
             SELECT printf('budget-%04d', n), 'global', printf('budget-%04d', n),
                 CASE WHEN n=513 THEN ?1 ELSE ?2 END, '2.3.0', 1, 2 FROM extra;",
            [&fixture.project, unrelated.to_str().unwrap()],
        )
        .unwrap();
    drop(connection);

    let mut scans = ProjectScans::new(vec![&fixture.source]);
    for page_index in 0..8 {
        let (index, page) = scans
            .next(&|| true, |_| true, |_| Ok(Cow::Borrowed(&[])), None)
            .unwrap();
        assert_eq!(index, 0);
        let page = page.unwrap();
        assert_eq!(page.visited, 512);
        assert_eq!(page.candidates.len(), 512);
        let first = format!("budget-{:04}", page_index * 512 + 1);
        assert_eq!(page.candidates[0].native_session_id(), first);
        let last = format!("budget-{:04}", (page_index + 1) * 512);
        assert_eq!(page.candidates[511].native_session_id(), last);
        assert!(page.next_cursor.is_some());
    }
    assert_eq!(scans.remaining, 0);
    assert!(scans.root_incomplete(0));
    assert!(
        scans
            .next(&|| true, |_| true, |_| Ok(Cow::Borrowed(&[])), None)
            .is_none()
    );

    fixture.save_source("synthetic-user", "synthetic-personal", true);
    let checks = std::cell::Cell::new(0);
    let current = || {
        checks.set(checks.get() + 1);
        true
    };
    confirm_project_choices(
        &fixture.store,
        &mut Cache::default(),
        &fixture.binding(),
        &BTreeMap::from([(group_id("native", &fixture.project), true)]),
        &BTreeSet::from([ProjectSelection {
            source_kind: fixture.source.source_kind,
            source_path: fixture.source.path.clone(),
            project_path: fixture.project.clone(),
        }]),
        &current,
    )
    .unwrap();
    assert!(checks.get() < 600, "approval must stop after finding proof");

    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=CASE WHEN id='budget-4097' THEN ?1 ELSE ?2 END",
            [&fixture.project, unrelated.to_str().unwrap()],
        )
        .unwrap();
    let discovery = fixture.discover(Vec::new());
    assert!(discovery.partial);
    assert!(
        !discovery
            .groups
            .iter()
            .any(|group| group.path == fixture.project && group.capture_supported)
    );
    assert!(discovery.retry_same_page);
    let continued = fixture.discover(Vec::new());
    assert!(!continued.retry_same_page);
    assert!(
        continued
            .groups
            .iter()
            .any(|group| group.path == fixture.project && group.capture_supported)
    );
}

#[test]
fn cloud_project_discovery_and_save_spend_unused_root_budget_on_late_folders() {
    let mut fixture = Fixture::new();
    let base = fixture.directory.path().canonicalize().unwrap();
    let outside = base.join("outside");
    let sibling_folder = base.join("sibling");
    fs::create_dir(&outside).unwrap();
    fs::create_dir(&sibling_folder).unwrap();
    let sibling = SourceSelection {
        source_kind: SourceKind::OpenCodeSqliteV2,
        path: base.join("later.db").to_str().unwrap().into(),
    };
    fs::copy(&fixture.source.path, &sibling.path).unwrap();
    rusqlite::Connection::open(&sibling.path)
        .unwrap()
        .execute(
            "UPDATE session_v2 SET directory=?1",
            [sibling_folder.to_str().unwrap()],
        )
        .unwrap();
    rusqlite::Connection::open(&fixture.source.path)
        .unwrap()
        .execute(
            "WITH RECURSIVE extra(n) AS (
                VALUES(1) UNION ALL SELECT n+1 FROM extra WHERE n < 300
             )
             INSERT INTO session_v2(id,project_id,slug,directory,version,time_created,time_updated)
             SELECT printf('before-%04d',n), 'global', 'synthetic-extra-' || n,
                 ?1, '2.3.0', 1, 2 FROM extra;",
            [outside.to_str().unwrap()],
        )
        .unwrap();
    let roots = vec![fixture.source.clone(), sibling];
    let discovery = fixture.discover(roots.clone());
    assert!(!discovery.partial);
    assert_eq!(discovery.source_roots, roots);
    let mut choices = BTreeMap::new();
    let mut projects = BTreeSet::new();
    for path in [Path::new(&fixture.project), sibling_folder.as_path()] {
        let group = discovery
            .groups
            .iter()
            .find(|group| group.path == path.to_str().unwrap())
            .expect("both the late folder and the sibling must be present");
        assert!(group.capture_supported);
        assert_eq!(group.capture_session_count, 4);
        choices.insert(group.id.clone(), true);
        projects.extend(group.projects.iter().cloned());
    }
    let binding = fixture.binding();
    let draft = Draft {
        folders: roots
            .into_iter()
            .map(|root| Folder {
                source_kind: root.source_kind,
                path: root.path,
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
    confirm_project_choices(
        &fixture.store,
        &mut fixture.cache,
        &binding,
        &choices,
        &projects,
        &|| true,
    )
    .unwrap();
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
                source_format,cwd,first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','opencode','ses_main','providerDb',
                'opencode:ses_main:open_code_v2_sqlite','\"open_code_v2_sqlite\"',?1,
                'synthetic','synthetic',1)",
            [&fixture.project],
        )
        .unwrap();
    let known = known_sources(
        &fixture.store,
        vec![PathBuf::from(&fixture.source.path)],
        &|| true,
    )
    .unwrap();
    let discovery = fixture.discover(known.0.clone());
    let selected = discovery
        .groups
        .iter()
        .find(|group| group.path == fixture.project)
        .unwrap();
    assert!(!discovery.partial);
    assert!(selected.capture_supported);
    assert_eq!(selected.capture_session_count, 4);
    assert_eq!(discovery.source_roots, vec![fixture.source.clone()]);
    assert!(
        discovery
            .groups
            .iter()
            .map(|group| group.capture_session_count)
            .sum::<u32>()
            <= 4096
    );
    let next_source = fixture
        .directory
        .path()
        .canonicalize()
        .unwrap()
        .join("later.db");
    fs::copy(&fixture.source.path, &next_source).unwrap();
    let later = SourceSelection {
        source_kind: SourceKind::OpenCodeSqliteV2,
        path: next_source.to_str().unwrap().into(),
    };
    let bounded = fixture.discover(vec![fixture.source.clone(), later.clone()]);
    assert!(bounded.partial);
    assert_eq!(bounded.source_roots, vec![fixture.source.clone(), later]);
    assert!(
        bounded
            .groups
            .iter()
            .map(|group| group.capture_session_count)
            .sum::<u32>()
            <= 4096
    );

    connection
        .execute(
            "UPDATE session_v2 SET directory=?1",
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
                source_format,cwd,first_seen_at,last_seen_at,updated_at_epoch)
             VALUES('native','opencode','ses_missing','providerDb',
                'opencode:ses_missing:open_code_v2_sqlite','\"open_code_v2_sqlite\"',?1,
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
