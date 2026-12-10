use super::*;
use antiburn_local::repositories::repo_root_identity;
use serde_json::json;
use std::io::Write;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, UNIX_EPOCH};

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

fn pi_session(home: &Path, id: &str, cwd: &Path, event_at: i64, modified_at: i64) -> PathBuf {
    let folder = home.join(".pi/agent/sessions/--fixture--");
    std::fs::create_dir_all(&folder).unwrap();
    let source = folder.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
    let timestamp = time::OffsetDateTime::from_unix_timestamp(event_at)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    std::fs::write(
        &source,
        format!(
            "{}\n{}\n",
            json!({"type": "session", "version": 3, "id": id, "cwd": cwd, "timestamp": timestamp}),
            json!({
                "type": "message", "id": "message", "parentId": null, "timestamp": timestamp,
                "message": {"role": "user", "content": "Inspect the fixture", "timestamp": event_at * 1000},
            })
        ),
    )
    .unwrap();
    let modified = UNIX_EPOCH + Duration::from_secs(modified_at.try_into().unwrap());
    std::fs::File::options()
        .write(true)
        .open(&source)
        .unwrap()
        .set_times(std::fs::FileTimes::new().set_modified(modified))
        .unwrap();
    source
}

async fn discover_pi(now: i64) -> Vec<SessionLog> {
    let (sender, mut receiver) = mpsc::channel(2);
    let discovery = tokio::spawn(async move {
        Explorers::DISK
            .discover_recent_batches_for_agents(
                &[AgentKind::Pi],
                now,
                CURRENT_WINDOW_SECS,
                BATCH_SIZE,
                sender,
            )
            .await;
    });
    let mut logs = Vec::new();
    while let Some(batch) = receiver.recv().await {
        assert_eq!(batch.agent, AgentKind::Pi);
        logs.extend(batch.candidates);
    }
    discovery.await.unwrap();
    logs
}

async fn index(store: &Store, home: &Path, logs: Vec<SessionLog>, now: i64) {
    let (sender, finite) = mpsc::channel(1);
    sender
        .send(DiscoveryBatch {
            agent: logs
                .first()
                .expect("fixture supplies a candidate")
                .agent_type,
            candidates: logs,
            complete: false,
        })
        .await
        .unwrap();
    drop(sender);
    let (_live, live) = mpsc::channel(1);
    let mut writer = writer(store);
    let mut policy = policy(store, home, None);
    policy.cutoff = Some(current_window_cutoff(now));
    run(finite, live, None, &policy, &mut writer).await;
    writer.finish().unwrap();
}

async fn index_watched_pi_append(store: &Store, home: &Path, path: &Path, now: i64) {
    let (burst_tx, mut bursts) = mpsc::channel(8);
    let watcher = crate::scan::watch::spawn_watcher_over(home.into(), move |burst| {
        let _ = burst_tx.try_send(burst);
    })
    .await;
    assert!(watcher.borrow().is_healthy());

    let timestamp = time::OffsetDateTime::from_unix_timestamp(now)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap();
    let mut file = std::fs::OpenOptions::new().append(true).open(path).unwrap();
    writeln!(
        file,
        "{}",
        json!({
            "type": "message", "id": "second-message", "parentId": "message",
            "timestamp": timestamp,
            "message": {"role": "user", "content": "Continue the fixture", "timestamp": now * 1000},
        })
    )
    .unwrap();
    drop(file);

    let source_identity = repo_root_identity(path);
    let log = tokio::time::timeout(Duration::from_secs(15), async {
        loop {
            let burst = bursts.recv().await.expect("watcher stays connected");
            let work = crate::scan::scoped::classify_store_burst(store, home.into(), burst.paths)
                .await
                .unwrap();
            if let Some(session) = work.sessions.iter().find(|session| {
                repo_root_identity(Path::new(&session.source_label)) == source_identity
            }) {
                return crate::scan::scoped::live_file_log(
                    AgentKind::Pi,
                    PathBuf::from(&session.source_label),
                )
                .unwrap();
            }
        }
    })
    .await
    .expect("appending to the Pi journal should produce scoped work");
    index(store, home, vec![log], now).await;
}

fn indexed_pi_ids(store: &Store) -> Vec<String> {
    let connection = store.lock();
    let mut query = connection
        .prepare("SELECT session_id FROM session WHERE agent = 'pi' ORDER BY session_id")
        .unwrap();
    query
        .query_map([], |row| row.get(0))
        .unwrap()
        .collect::<rusqlite::Result<_>>()
        .unwrap()
}

#[tokio::test]
async fn pi_checkout_retries_after_git_can_read_the_recorded_directory() {
    let directory = tempfile::tempdir().unwrap();
    let home = directory.path().canonicalize().unwrap();
    let cwd = home.join("synthetic-project");
    std::fs::create_dir(&cwd).unwrap();
    std::fs::write(cwd.join(".git"), "invalid gitfile").unwrap();
    let now = unix_now();
    let id = "019e61cd-aaaa-7bbb-8ccc-dddddddddddd";
    let path = pi_session(&home, id, &cwd, now, now);
    let log = SessionLog {
        agent_type: AgentKind::Pi,
        source: SessionSource::File(path),
        updated_at: Some(now),
        environment: DiscoveryEnvironment::Native,
    };
    let key = SessionKey::new("native", AgentKind::Pi.slug(), id);
    let store = Store::open_in_memory(&home).unwrap();

    index(&store, &home, vec![log.clone()], now).await;
    assert!(store.session(&key).unwrap().unwrap().project_root.is_none());
    assert!(store.pi_checkout_pending(&key).unwrap());

    std::fs::remove_file(cwd.join(".git")).unwrap();
    git(&cwd, &["init", "-q"]);
    index(&store, &home, vec![log], now).await;
    assert!(store.session(&key).unwrap().unwrap().project_root.is_some());
    assert!(!store.pi_checkout_pending(&key).unwrap());
}

#[tokio::test]
async fn scan_keeps_an_exclusion_proved_after_the_initial_purge() {
    let temp = tempfile::tempdir().unwrap();
    let home = crate::commands::presentable(temp.path().canonicalize().unwrap());
    let main = home.join("main");
    let checkout = home.join("checkout");
    std::fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(
        &main,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            "Initial commit",
        ],
    );
    git(
        &main,
        &["worktree", "add", "--detach", checkout.to_str().unwrap()],
    );

    let git_file = checkout.join(".git");
    let binding = std::fs::read(&git_file).unwrap();
    std::fs::write(&git_file, "invalid gitfile").unwrap();
    let now = unix_now();
    let id = "019e61cd-1a2b-7bbb-8ccc-dddddddddddd";
    let source = pi_session(&home, id, &checkout, now, now);
    let log = SessionLog {
        agent_type: AgentKind::Pi,
        source: SessionSource::File(source.clone()),
        updated_at: Some(now),
        environment: DiscoveryEnvironment::Native,
    };
    let key = SessionKey::new("native", AgentKind::Pi.slug(), id);
    let workspace = checkout.to_str().unwrap().replace(['/', '\\', ':'], "-");
    let claude_dir = home
        .join(".claude/projects")
        .join(format!("-{}", workspace.trim_start_matches('-')));
    std::fs::create_dir_all(&claude_dir).unwrap();
    let claude_source = claude_dir.join(format!("{id}.jsonl"));
    std::fs::write(
        &claude_source,
        format!(
            "{}\n",
            json!({
                "type": "user",
                "sessionId": id,
                "timestamp": crate::store::iso_from_epoch(Some(now)),
                "message": {"role": "user", "content": "Inspect the fixture"},
            })
        ),
    )
    .unwrap();
    let claude = SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::File(claude_source.clone()),
        updated_at: Some(now),
        environment: DiscoveryEnvironment::Native,
    };
    let claude_key = SessionKey::new("native", AgentKind::Claude.slug(), id);
    let store = Store::open_in_memory(&home).unwrap();
    index(&store, &home, vec![log.clone()], now).await;
    assert!(store.pi_checkout_pending(&key).unwrap());
    index(&store, &home, vec![claude.clone()], now).await;
    let ungrouped = store.session(&claude_key).unwrap().unwrap();
    assert!(ungrouped.cwd.is_none());
    assert!(ungrouped.project_root.is_none());
    assert_eq!(ungrouped.recorded_cwd.as_deref(), Some(""));
    let excluded = HashSet::from([main.to_str().unwrap().to_owned()]);
    assert_eq!(store.reconcile_ignored_sessions(&excluded).unwrap(), 0);

    std::fs::write(&git_file, &binding).unwrap();
    index(&store, &home, vec![log.clone()], now).await;
    index(&store, &home, vec![claude.clone()], now).await;
    assert!(store.session(&key).unwrap().is_none());
    assert!(store.session(&claude_key).unwrap().is_none());
    let policy = store.repository_policy_snapshot().unwrap();
    let group = &policy.excluded_session_groups[&claude_key];
    assert_eq!(group.source_kind, "file");
    assert_eq!(group.source_label, claude.source_label());
    assert!(group.cwd.is_none());
    assert_eq!(
        repo_root_identity(Path::new(&group.project_root)),
        repo_root_identity(&main)
    );

    // Older indexes saved the inferred CWD in the exclusion.
    assert_eq!(
        store
            .lock()
            .execute(
                "UPDATE excluded_session_group SET cwd = ?1
                  WHERE environment_key = 'native' AND agent = ?2 AND session_id = ?3",
                [checkout.to_str().unwrap(), AgentKind::Claude.slug(), id],
            )
            .unwrap(),
        1
    );
    std::fs::remove_file(&git_file).unwrap();
    index(&store, &home, vec![claude.clone()], now).await;
    assert!(store.session(&claude_key).unwrap().is_none());
    std::fs::write(&git_file, &binding).unwrap();
    git(
        &main,
        &["worktree", "remove", "--force", checkout.to_str().unwrap()],
    );
    index(&store, &home, vec![log], now).await;
    index(&store, &home, vec![claude], now).await;
    assert!(store.session(&key).unwrap().is_none());
    assert!(store.session(&claude_key).unwrap().is_none());
    assert!(source.is_file());
    assert!(claude_source.is_file());
}

#[tokio::test]
async fn pi_history_preserves_verified_grouping_after_worktree_removal_and_expires() {
    const FIXTURE_HOME: &str = "ANTIBURN_TEST_PI_HISTORY_HOME";
    let Some(home) = std::env::var_os(FIXTURE_HOME).map(PathBuf::from) else {
        let temp = tempfile::Builder::new()
            .prefix("pi-history-")
            .tempdir()
            .unwrap();
        let home = crate::commands::presentable(temp.path().canonicalize().unwrap());
        let output = Command::new(std::env::current_exe().unwrap())
            .args([
                "--exact",
                "scan::owner::tests::local_history::pi_history_preserves_verified_grouping_after_worktree_removal_and_expires",
            ])
            .env(FIXTURE_HOME, &home)
            .env("HOME", &home)
            .env("USERPROFILE", &home)
            .env_remove("PI_AGENT_DIR")
            .env_remove("PI_CODING_AGENT_DIR")
            .env_remove("PI_CONFIG_DIR")
            .output()
            .unwrap();
        assert!(
            output.status.success() && String::from_utf8_lossy(&output.stdout).contains("1 passed"),
            "{output:?}"
        );
        return;
    };
    let main = home.join("main");
    let worktree = if cfg!(target_os = "macos") {
        home.join("Documents/worktree")
    } else {
        home.join("worktree")
    };
    let cwd = worktree.join("src");
    std::fs::create_dir(&main).unwrap();
    git(&main, &["init", "-q"]);
    git(
        &main,
        &[
            "-c",
            "user.name=Test",
            "-c",
            "user.email=test@example.invalid",
            "commit",
            "--allow-empty",
            "--no-gpg-sign",
            "-qm",
            "Initial commit",
        ],
    );
    std::fs::create_dir_all(worktree.parent().unwrap()).unwrap();
    git(
        &main,
        &["worktree", "add", "--detach", worktree.to_str().unwrap()],
    );
    let origin = "https://example.invalid/team/original.git";
    git(&main, &["remote", "add", "origin", origin]);
    git(
        &main,
        &[
            "remote",
            "add",
            "backup",
            "https://example.invalid/team/backup.git",
        ],
    );
    std::fs::create_dir(&cwd).unwrap();

    let data_dir = home.join("store");
    let store = Store::open(&data_dir).unwrap();
    let now = unix_now();
    let boundary = current_window_cutoff(now);
    let observed = "019e61cd-aaaa-7bbb-8ccc-dddddddddddd";
    let cold = "019e61cd-aaaa-7bbb-8ccc-ddddddddddde";
    let expired = "019e61cd-aaaa-7bbb-8ccc-dddddddddddf";
    let excluded = "019e61cd-aaaa-7bbb-8ccc-dddddddddddc";
    let key = |id| SessionKey::new("native", AgentKind::Pi.slug(), id);
    let observed_path = pi_session(&home, observed, &cwd, boundary, now);
    let observed_bytes = std::fs::read(&observed_path).unwrap();
    let excluded_path = pi_session(&home, excluded, &cwd, now - 1, now);
    let discovered = discover_pi(now).await;
    assert_eq!(discovered.len(), 2);
    assert!(discovered.iter().all(|log| log.updated_at == Some(now)));
    index(&store, &home, discovered, now).await;
    assert_eq!(indexed_pi_ids(&store), [excluded, observed]);

    #[cfg(target_os = "macos")]
    let store = {
        let denied = store.session(&key(observed)).unwrap().unwrap();
        assert_eq!(denied.recorded_cwd.as_deref(), cwd.to_str());
        assert!(denied.project_root.is_none());
        assert!(store.pi_checkout_pending(&key(observed)).unwrap());
        assert!(
            store
                .deferred_permission_dirs()
                .unwrap()
                .iter()
                .any(|dir| dir.dir == "Documents")
        );

        store.grant_dir("Documents").unwrap();
        assert!(store.deferred_permission_dirs().unwrap().is_empty());
        drop(store);
        let store = Store::open(&data_dir).unwrap();
        assert!(store.pi_checkout_pending(&key(observed)).unwrap());
        index(&store, &home, discover_pi(now).await, now).await;
        assert!(!store.pi_checkout_pending(&key(observed)).unwrap());
        store
    };

    let row = store.session(&key(observed)).unwrap().unwrap();
    assert_eq!(row.cwd.as_deref(), cwd.to_str());
    assert_eq!(row.recorded_cwd.as_deref(), cwd.to_str());
    let folder_identity = |path: &str| repo_root_identity(Path::new(path));
    let main_identity = repo_root_identity(&main);
    assert_eq!(
        row.project_root.as_deref().map(folder_identity),
        Some(main_identity.clone())
    );
    assert_eq!(row.updated_at_epoch, Some(boundary));
    assert_eq!(row.activity_source, "event");
    assert_eq!(store.apply_session_retention(now).unwrap().0, 0);
    let observe = |store: &Store, id: &str| {
        use rusqlite::OptionalExtension;
        store.lock().query_row(
            "SELECT checkout_root, checkout_identity, main_root, fetch_origin, observed_at_epoch
               FROM session_checkout_observation WHERE agent = 'pi' AND session_id = ?1",
            [id], |row| Ok((
                row.get::<_, String>(0)?, row.get::<_, String>(1)?,
                row.get::<_, String>(2)?, row.get::<_, String>(3)?, row.get::<_, i64>(4)?,
            )),
        ).optional().unwrap()
    };
    let saved_checkout = observe(&store, observed).unwrap();
    assert_eq!(
        folder_identity(&saved_checkout.0),
        repo_root_identity(&worktree)
    );
    assert!(!saved_checkout.1.is_empty());
    assert_eq!(folder_identity(&saved_checkout.2), main_identity);
    assert_eq!(saved_checkout.3, origin);
    assert!(saved_checkout.4 >= now);

    assert_eq!(
        store
            .session(&key(excluded))
            .unwrap()
            .unwrap()
            .updated_at_epoch,
        Some(now - 1)
    );
    index_watched_pi_append(&store, &home, &excluded_path, now).await;
    let appended = store.session(&key(excluded)).unwrap().unwrap();
    assert_eq!(appended.updated_at_epoch, Some(now));
    assert_eq!(appended.recorded_cwd.as_deref(), cwd.to_str());
    assert_eq!(
        appended.project_root.as_deref().map(folder_identity),
        Some(main_identity.clone())
    );

    let moved = worktree.with_file_name("moved-worktree");
    git(
        &main,
        &[
            "worktree",
            "move",
            worktree.to_str().unwrap(),
            moved.to_str().unwrap(),
        ],
    );
    assert!(!cwd.exists());
    assert!(moved.join("src").is_dir());
    index(&store, &home, discover_pi(now).await, now).await;
    assert_eq!(store.session(&key(observed)).unwrap(), Some(row.clone()));
    assert_eq!(observe(&store, observed), Some(saved_checkout.clone()));
    let cold_path = pi_session(&home, cold, &cwd, now, now);
    let cold_bytes = std::fs::read(&cold_path).unwrap();
    git(
        &main,
        &["worktree", "remove", "--force", moved.to_str().unwrap()],
    );
    assert!(!cwd.exists());
    let expired_path = pi_session(&home, expired, &cwd, boundary - 1, now);
    let discovered = discover_pi(now).await;
    assert_eq!(discovered.len(), 4);
    assert!(discovered.iter().any(|log| {
        matches!(&log.source, SessionSource::File(path) if path == &expired_path)
            && log.updated_at == Some(now)
    }));
    let fresh_store = Store::open(&home.join("fresh-store")).unwrap();
    assert!(indexed_pi_ids(&fresh_store).is_empty());
    index(&fresh_store, &home, discovered.clone(), now).await;
    assert_eq!(indexed_pi_ids(&fresh_store), [excluded, observed, cold]);
    let cold_row = fresh_store.session(&key(cold)).unwrap().unwrap();
    assert_eq!(cold_row.recorded_cwd.as_deref(), cwd.to_str());
    assert!(cold_row.project_root.is_none());
    assert!(observe(&fresh_store, cold).is_none());
    drop(fresh_store);

    drop(store);
    let store = Store::open(&data_dir).unwrap();
    index(&store, &home, discovered, now).await;
    index(&store, &home, discover_pi(now).await, now).await;
    assert_eq!(indexed_pi_ids(&store), [excluded, observed, cold]);
    assert_eq!(store.session(&key(observed)).unwrap(), Some(row));
    let row = store.session(&key(cold)).unwrap().unwrap();
    assert_eq!(row.cwd.as_deref(), cwd.to_str());
    assert!(row.project_root.is_none());
    assert!(store.session(&key(expired)).unwrap().is_none());
    assert_eq!(observe(&store, observed), Some(saved_checkout.clone()));
    assert!(observe(&store, cold).is_none());
    assert_eq!(std::fs::read(&observed_path).unwrap(), observed_bytes);
    assert_eq!(std::fs::read(&cold_path).unwrap(), cold_bytes);

    store
        .replace_repositories(&[crate::store::RepositoryRecord {
            key: "main".into(),
            repo_name: "main".into(),
            full_name: "main".into(),
            status: "accessible".into(),
            repo_root: Some(main.to_string_lossy().into_owned()),
            suspected_path: None,
            worktree_count: 1,
            session_count: 0,
            wsl_distro: None,
            enabled: true,
        }])
        .unwrap();
    repositories::refresh_session_counts(&store).unwrap();
    let rows = repositories::list_session_folders(&store).await.unwrap();
    assert_eq!(rows.len(), 2);
    let cwd_identity = repo_root_identity(&cwd);
    assert!(rows.iter().any(|row| {
        row.is_repository
            && row.repo_root.as_deref().map(folder_identity).as_deref()
                == Some(main_identity.as_str())
            && row.session_count == 2
    }));
    assert!(rows.iter().any(|row| {
        !row.is_repository
            && row.repo_root.as_deref().map(folder_identity).as_deref()
                == Some(cwd_identity.as_str())
            && row.session_count == 1
    }));

    std::fs::create_dir_all(&cwd).unwrap();
    git(&worktree, &["init", "-q"]);
    git(
        &worktree,
        &[
            "remote",
            "add",
            "origin",
            "https://example.invalid/team/replacement.git",
        ],
    );
    index(&store, &home, discover_pi(now).await, now).await;
    assert_eq!(observe(&store, observed), Some(saved_checkout));
    assert!(observe(&store, cold).is_none());
    assert!(
        store
            .session(&key(cold))
            .unwrap()
            .unwrap()
            .project_root
            .is_none()
    );

    assert_eq!(store.apply_session_retention(now + 1).unwrap().0, 1);
    assert!(store.session(&key(observed)).unwrap().is_none());
    assert!(store.session(&key(cold)).unwrap().is_some());

    antiburn_local::paths::ignored_paths::ignore_path(
        store.state_dir(),
        IGNORE_SCOPE,
        main.to_str().unwrap(),
    )
    .await
    .unwrap();
    drop(store);
    let store = crate::retention::open_store(data_dir).await.unwrap();
    assert!(store.session(&key(excluded)).unwrap().is_none());
    assert!(excluded_path.is_file());
    let discovered = discover_pi(now + 1).await;
    assert!(
        discovered
            .iter()
            .any(|log| matches!(&log.source, SessionSource::File(path) if path == &excluded_path))
    );
    index(&store, &home, discovered, now + 1).await;
    assert!(store.session(&key(excluded)).unwrap().is_none());
    assert!(store.session(&key(cold)).unwrap().is_some());

    assert!(store.delete_session(&key(excluded)).unwrap().is_none());
    store.clear_local_session_data().unwrap();
    std::fs::remove_dir_all(&worktree).unwrap();
    index(&store, &home, discover_pi(now + 1).await, now + 1).await;
    assert!(store.session(&key(excluded)).unwrap().is_none());
    assert!(store.session(&key(cold)).unwrap().is_some());
}
