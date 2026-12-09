use super::*;
use crate::discovery::{app_config_dir_in, set_file_mtime};
use tempfile::TempDir;

const NOW: i64 = 1_700_000_000;

fn write(root: &Path, relative: &str, content: &str, mtime: i64) -> PathBuf {
    let path = root.join(relative);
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

    let mut pages = TranscriptPages::new(vec![home.path().to_owned()], NOW - 10);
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
fn one_parent_can_resume_its_child_sweep_across_turns() {
    let home = TempDir::new().unwrap();
    let parent = write(home.path(), "project/root.jsonl", "{}", NOW - 100);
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
    let mut pages = TranscriptPages::new(vec![home.path().to_owned()], NOW - 10);
    let first = pages.read_turn(AgentKind::Claude, 1);
    assert!(first.candidates.is_empty());
    assert!(!first.complete);

    let second = pages.read_turn(AgentKind::Claude, 1);
    assert_eq!(second.candidates.len(), 1);
    assert!(matches!(&second.candidates[0].source, SessionSource::File(path) if path == &parent));
    assert_eq!(second.candidates[0].updated_at, Some(NOW));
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
        r#"{"interactiveLineage":true,"forkSessionId":"fork","forkParentSessionId":"original","sessionId":"fork","cwd":"/repo","name":"Follow-up"}"#,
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
    assert_eq!(actual.len(), 4);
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
