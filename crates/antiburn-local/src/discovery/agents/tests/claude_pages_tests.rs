use super::*;
use crate::discovery::{app_config_dir_in, set_file_mtime};
use tempfile::TempDir;

const NOW: i64 = 1_700_000_000;

fn write(root: &Path, relative: &str, content: &str, mtime: i64) -> PathBuf {
    let path = root.join(relative.replace('/', std::path::MAIN_SEPARATOR_STR));
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(&path, content).unwrap();
    set_file_mtime(&path, mtime);
    path
}

#[test]
fn later_transcripts_are_read_after_the_first_page() {
    let home = TempDir::new().unwrap();
    for id in 0..10 {
        write(home.path(), &format!("project/{id}.jsonl"), "{}", NOW);
    }

    let mut pages = TranscriptPages::new(vec![home.path().to_owned()].into(), NOW - 10);
    let first = pages.read_turn(AgentKind::Claude, 2);
    assert_eq!(first.candidates.len(), 2);
    assert!(!first.complete);

    for id in 0..10 {
        let path = home.path().join(format!("project/{id}.jsonl"));
        set_file_mtime(&path, NOW - 100);
    }
    let rest = pages.read_turn(AgentKind::Claude, 2);
    assert!(rest.candidates.is_empty());
    assert!(rest.complete);
}

#[test]
fn an_append_during_a_child_sweep_emits_the_parent_once() {
    let home = TempDir::new().unwrap();
    for id in 0..VISITS_PER_TURN {
        write(
            home.path(),
            &format!("project/root/subagents/agent-{id}.jsonl"),
            "{}",
            NOW - 5,
        );
    }
    write(
        home.path(),
        "project/root/subagents/agent-newest.jsonl",
        "{}",
        NOW,
    );
    write(
        home.path(),
        "project/root/subagents/agent-newest.meta.json",
        "{}",
        NOW + 10,
    );
    let parent = write(home.path(), "project/root.jsonl", "{}", NOW - 100);
    let mut pages = TranscriptPages::new(vec![home.path().to_owned()].into(), NOW - 10);
    let first = pages.read_turn(AgentKind::Claude, 1);
    assert!(first.candidates.is_empty());
    assert!(!first.complete);
    assert_eq!(pages.parent.as_ref().unwrap().path, parent);

    write(home.path(), "project/root.jsonl", "{}\n{}", NOW + 5);
    let mut candidates = Vec::new();
    loop {
        let page = pages.read_turn(AgentKind::Claude, 1);
        candidates.extend(page.candidates);
        if page.complete {
            break;
        }
    }
    assert_eq!(candidates.len(), 1);
    assert!(matches!(&candidates[0].source, SessionSource::File(path) if path == &parent));
    assert_eq!(candidates[0].updated_at, Some(NOW + 5));
}

#[tokio::test]
async fn a_manifest_resolves_without_indexing_a_large_transcript_history() {
    use crate::discovery::agents::claude_transcript_index::{
        take_tracked_listings, track_listings,
    };

    let home = TempDir::new().unwrap();
    let root = home.path().join(".claude/projects");
    let project = root.join("project");
    for id in 0..=VISITS_PER_TURN {
        write(&project, &format!("history-{id}.jsonl"), "{}", NOW - 100);
    }
    let target = write(&project, "target.jsonl", "{}", NOW - 100);
    let neighbor = write(&project, "target-other.jsonl", "{}", NOW);
    write(
        &app_config_dir_in("Claude", home.path()),
        "claude-code-sessions/workspace/target.json",
        r#"{"cliSessionId":"target"}"#,
        NOW - 1,
    );
    track_listings(&project);

    let (sender, mut receiver) = mpsc::channel::<DiscoveryBatch>(1);
    let receive = async {
        let first = receiver.recv().await.unwrap();
        assert_eq!(first.candidates.len(), 1);
        let mut logs = first.candidates;
        while let Some(page) = receiver.recv().await {
            logs.extend(page.candidates);
        }
        logs
    };
    let (_, mut logs) = tokio::join!(
        send_recent(home.path(), AgentKind::Claude, NOW, 10, 1, sender),
        receive
    );
    assert_eq!(take_tracked_listings(&project), 0);
    logs.sort_by_key(|log| log.updated_at);
    assert_eq!(logs.len(), 2);
    assert!(matches!(&logs[0].source, SessionSource::File(path) if path == &target));
    assert_eq!(logs[0].updated_at, Some(NOW - 1));
    assert!(matches!(&logs[1].source, SessionSource::File(path) if path == &neighbor));
    assert_eq!(logs[1].updated_at, Some(NOW));
}

#[tokio::test]
async fn a_full_channel_pauses_exact_companion_probes() {
    let home = TempDir::new().unwrap();
    let roots = vec![home.path().to_owned()].into();
    let mut lookup = CompanionLookup::new(roots);
    let (sender, mut receiver) = mpsc::channel::<DiscoveryBatch>(1);
    assert!(send(&sender, AgentKind::Claude, Vec::new(), true).await);
    tokio::select! {
        biased;
        _ = lookup.resolve("child", &sender) => panic!("a full channel must pause the probe"),
        _ = tokio::task::yield_now() => {}
    }
    let target = write(home.path(), "project/child.jsonl", "{}", NOW);
    receiver.recv().await.unwrap();
    assert_eq!(lookup.resolve("child", &sender).await, Some(target));
    assert_eq!(lookup.resolved.len(), 1);
}

#[tokio::test]
async fn an_exact_probe_returns_the_spelling_seen_in_transcript_pages() {
    let home = TempDir::new().unwrap();
    let target = write(home.path(), "project/Target.JSONL", "{}", NOW);
    let roots = vec![home.path().to_owned()].into();
    let mut lookup = CompanionLookup::new(roots);
    let (sender, _receiver) = mpsc::channel::<DiscoveryBatch>(1);
    let expected = source_fs::is_file(home.path().join("project/target.jsonl")).then_some(target);
    assert_eq!(lookup.resolve("target", &sender).await, expected);
}

#[tokio::test]
async fn an_old_fork_keeps_its_metadata_if_the_transcript_changes_before_its_page() {
    let home = TempDir::new().unwrap();
    let root = home.path().join(".claude/projects");
    let transcript = write(
        &root,
        "project/fork.jsonl",
        r#"{"type":"ai-title"}"#,
        NOW - 100,
    );
    let cwd = home.path().join("repo");
    write(
        home.path(),
        ".claude/jobs/fork/state.json",
        &serde_json::json!({
            "interactiveLineage": true,
            "forkSessionId": "fork",
            "forkParentSessionId": "original",
            "sessionId": "fork",
            "cwd": cwd,
            "name": "Follow-up"
        })
        .to_string(),
        NOW - 100,
    );
    let roots: Arc<[PathBuf]> = vec![root.clone()].into();
    let (sender, mut receiver) = mpsc::channel::<DiscoveryBatch>(1);
    let companions = recent_companions(home.path(), roots.clone(), NOW, 10, &sender).await;
    let label = transcript.to_string_lossy();
    assert!(companions.forks.contains_key(label.as_ref()));
    let appended = "{\"type\":\"ai-title\"}\n{\"type\":\"user\",\"sessionId\":\"fork\"}\n";
    write(&root, "project/fork.jsonl", appended, NOW - 1);
    let receive = async {
        let first = receiver.recv().await.unwrap();
        assert_eq!(first.candidates.len(), 1);
        let candidate = &first.candidates[0];
        assert_eq!(candidate.updated_at, Some(NOW - 1));
        let SessionSource::Inline {
            label: actual,
            content,
            ..
        } = &candidate.source
        else {
            panic!("expected the fork job to enrich its appended file");
        };
        assert_eq!(actual, label.as_ref());
        let (header, body) = content.split_once('\n').unwrap();
        let header: serde_json::Value = serde_json::from_str(header).unwrap();
        assert_eq!(header["aiTitle"], "Follow-up");
        assert_eq!(header["cwd"].as_str(), cwd.to_str());
        assert_eq!(header["forkedFrom"]["sessionId"], "original");
        assert_eq!(body, appended);
        assert!(receiver.recv().await.unwrap().complete);
        assert!(receiver.recv().await.is_none());
    };
    tokio::join!(
        send_transcript_pages(
            TranscriptPages::new(roots, NOW - 10),
            companions,
            AgentKind::Claude,
            1,
            sender
        ),
        receive
    );
}

#[tokio::test]
async fn dropping_the_receiver_stops_discovery() {
    let home = TempDir::new().unwrap();
    for id in 0..4 {
        write(
            home.path(),
            &format!(".claude/projects/project/{id}.jsonl"),
            "{}",
            NOW,
        );
    }
    let (sender, mut receiver) = mpsc::channel::<DiscoveryBatch>(1);
    let receive_first = async move {
        let first = receiver.recv().await.unwrap();
        assert_eq!(first.candidates.len(), 1);
        assert!(!first.complete);
    };
    tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(
            send_recent(home.path(), AgentKind::Claude, NOW, 10, 1, sender),
            receive_first
        );
    })
    .await
    .expect("discovery stopped after the receiver closed");
}

#[tokio::test]
async fn native_pages_preserve_companion_precedence_and_cowork_sources() {
    let home = TempDir::new().unwrap();
    let cli = home.path().join(".claude/projects");
    let desktop = app_config_dir_in("Claude", home.path());
    let desktop_sessions = desktop.join("claude-code-sessions");
    let cowork = desktop.join("local-agent-mode-sessions/org/acct/agent/local_ditto_x");
    write(
        &cli,
        "project/fork.jsonl",
        r#"{"type":"ai-title"}"#,
        NOW - 3,
    );
    write(&cli, "project/stale.jsonl", "{}", NOW - 100);
    write(&cli, "project/quiet.jsonl", "{}", NOW - 100);
    write(&cli, "project/quiet/subagents/agent-child.jsonl", "{}", NOW);
    set_file_mtime(&cli.join("project/quiet/subagents"), NOW - 100);
    write(
        &desktop_sessions,
        "workspace/session/fork.json",
        r#"{"cliSessionId":"fork"}"#,
        NOW,
    );
    write(
        &desktop_sessions,
        "workspace/session/stale.json",
        r#"{"cliSessionId":"stale"}"#,
        NOW - 4,
    );
    write(
        &desktop_sessions,
        "workspace/session/missing.json",
        r#"{"cliSessionId":"missing"}"#,
        NOW - 2,
    );
    write(
        home.path(),
        ".claude/jobs/fork/state.json",
        &serde_json::json!({
            "interactiveLineage": true,
            "forkSessionId": "fork",
            "forkParentSessionId": "original",
            "sessionId": "fork",
            "cwd": home.path().join("repo"),
            "name": "Follow-up"
        })
        .to_string(),
        NOW - 3,
    );
    write(
        &cowork,
        ".claude/projects/project/root.jsonl",
        "{}",
        NOW - 100,
    );
    write(&cowork, ".claude/projects/project/audit1.jsonl", "{}", NOW);
    write(
        &cowork,
        ".claude/projects/project/root/subagents/agent-child.jsonl",
        "{}",
        NOW - 1,
    );
    write(
        &cli,
        "project/missing-parent/subagents/agent-orphan.jsonl",
        "{}",
        NOW,
    );

    let (sender, mut receiver) = mpsc::channel::<DiscoveryBatch>(1);
    let receive = async {
        let mut logs = Vec::new();
        let mut complete = false;
        while let Some(batch) = receiver.recv().await {
            assert!(!complete);
            assert_eq!(batch.agent, AgentKind::Claude);
            assert!(batch.candidates.len() <= 1);
            complete = batch.complete;
            logs.extend(batch.candidates);
        }
        assert!(complete);
        logs.sort_by_key(SessionLog::source_label);
        logs
    };
    let (_, actual) = tokio::join!(
        send_recent(home.path(), AgentKind::Claude, NOW, 10, 1, sender),
        receive
    );
    let mut expected = super::super::discover_recent_in(home.path(), NOW, 10).await;
    expected.sort_by_key(SessionLog::source_label);
    assert_eq!(actual.len(), 5);
    assert_eq!(actual.len(), expected.len());
    for (actual, expected) in actual.iter().zip(expected) {
        assert_eq!(actual.source_label(), expected.source_label());
        assert_eq!(actual.updated_at, expected.updated_at);
        match (&actual.source, expected.source) {
            (
                SessionSource::Inline { content, .. },
                SessionSource::Inline {
                    content: expected, ..
                },
            ) => assert_eq!(*content, expected),
            (SessionSource::File(path), SessionSource::File(expected)) => {
                assert_eq!(*path, expected);
            }
            _ => panic!("source kind changed for {}", actual.source_label()),
        }
    }
}
