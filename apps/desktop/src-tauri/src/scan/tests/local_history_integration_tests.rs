use super::*;
use serde_json::json;
use std::path::Path;
use std::process::Command;

fn git(path: &Path, args: &[&str]) {
    let output = Command::new("git")
        .current_dir(path)
        .args(args)
        .output()
        .unwrap();
    assert!(output.status.success(), "{output:?}");
}

fn pi_session(home: &Path, id: &str, cwd: &Path, now: i64) -> SessionLog {
    let folder = home.join(".pi/agent/sessions/--fixture--");
    std::fs::create_dir_all(&folder).unwrap();
    let source = folder.join(format!("2026-01-01T00-00-00-000Z_{id}.jsonl"));
    let timestamp = time::OffsetDateTime::from_unix_timestamp(now)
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
                "message": {"role": "user", "content": "Inspect the fixture", "timestamp": now * 1000},
            })
        ),
    )
    .unwrap();
    SessionLog {
        agent_type: AgentKind::Pi,
        source: SessionSource::File(source),
        updated_at: Some(now),
        environment: DiscoveryEnvironment::Native,
    }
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

#[tokio::test]
async fn pi_history_preserves_verified_grouping_after_worktree_removal_and_expires() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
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

    let store = Store::open_in_memory(&home).unwrap();
    let now = unix_now();
    let boundary = current_window_cutoff(now);
    let observed = "019e61cd-aaaa-bbbb-cccc-dddddddddddd";
    let cold = "019e61cd-aaaa-bbbb-cccc-ddddddddddde";
    let expired = "019e61cd-aaaa-bbbb-cccc-dddddddddddf";
    let key = |id| SessionKey::new("native", AgentKind::Pi.slug(), id);
    let observed_log = pi_session(&home, observed, &cwd, boundary);
    index(&store, &home, vec![observed_log.clone()], now).await;

    let row = store.session(&key(observed)).unwrap().unwrap();
    assert_eq!(row.cwd.as_deref(), cwd.to_str());
    assert_eq!(row.recorded_cwd.as_deref(), cwd.to_str());
    assert_eq!(row.project_root.as_deref(), main.to_str());
    assert_eq!(row.updated_at_epoch, Some(boundary));
    assert_eq!(store.apply_session_retention(now).unwrap().0, 0);

    git(
        &main,
        &["worktree", "remove", "--force", worktree.to_str().unwrap()],
    );
    assert!(!cwd.exists());
    index(
        &store,
        &home,
        vec![
            observed_log,
            pi_session(&home, cold, &cwd, now),
            pi_session(&home, expired, &cwd, boundary - 1),
        ],
        now,
    )
    .await;
    assert_eq!(store.session(&key(observed)).unwrap(), Some(row));
    let row = store.session(&key(cold)).unwrap().unwrap();
    assert_eq!(row.cwd.as_deref(), cwd.to_str());
    assert!(row.project_root.is_none());
    assert!(store.session(&key(expired)).unwrap().is_none());

    assert_eq!(store.apply_session_retention(now + 1).unwrap().0, 1);
    assert!(store.session(&key(observed)).unwrap().is_none());
    assert!(store.session(&key(cold)).unwrap().is_some());
}
