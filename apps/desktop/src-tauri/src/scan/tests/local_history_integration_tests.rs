use super::*;
use serde_json::json;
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
            agent: AgentKind::Pi,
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
async fn pi_history_preserves_verified_grouping_after_worktree_removal_and_expires() {
    const FIXTURE_HOME: &str = "ANTIBURN_TEST_PI_HISTORY_HOME";
    let Some(home) = std::env::var_os(FIXTURE_HOME).map(PathBuf::from) else {
        let temp = tempfile::Builder::new()
            .prefix("pi-history-")
            .tempdir()
            .unwrap();
        let home = temp.path().canonicalize().unwrap();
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
    let worktree = home.join("worktree");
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
    git(
        &main,
        &["worktree", "add", "--detach", worktree.to_str().unwrap()],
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
    let excluded_path = pi_session(&home, excluded, &cwd, now, now);
    let discovered = discover_pi(now).await;
    assert_eq!(discovered.len(), 2);
    assert!(discovered.iter().all(|log| log.updated_at == Some(now)));
    index(&store, &home, discovered, now).await;
    assert_eq!(indexed_pi_ids(&store), [excluded, observed]);

    let row = store.session(&key(observed)).unwrap().unwrap();
    assert_eq!(row.cwd.as_deref(), cwd.to_str());
    assert_eq!(row.recorded_cwd.as_deref(), cwd.to_str());
    assert_eq!(row.project_root.as_deref(), main.to_str());
    assert_eq!(row.updated_at_epoch, Some(boundary));
    assert_eq!(row.activity_source, "event");
    assert_eq!(store.apply_session_retention(now).unwrap().0, 0);

    let cold_path = pi_session(&home, cold, &cwd, now, now);
    let cold_bytes = std::fs::read(&cold_path).unwrap();
    git(
        &main,
        &["worktree", "remove", "--force", worktree.to_str().unwrap()],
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
    assert!(rows.iter().any(|row| {
        row.is_repository && row.repo_root.as_deref() == main.to_str() && row.session_count == 2
    }));
    assert!(rows.iter().any(|row| {
        !row.is_repository && row.repo_root.as_deref() == cwd.to_str() && row.session_count == 1
    }));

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
}
