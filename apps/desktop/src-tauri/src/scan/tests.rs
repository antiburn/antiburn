use super::*;
use antiburn_local::platform::environment::DiscoveryEnvironment;
use std::collections::HashSet;
use std::io::Write;
use std::sync::Mutex;

thread_local! {
    pub(super) static REPORT_LOOKUPS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
    pub(super) static PI_ROSTER_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[path = "tests/opencode_schedule_integration_tests.rs"]
mod opencode_schedule_tests;
#[path = "tests/progress_integration_tests.rs"]
mod progress_tests;

/// A synthetic Claude store: `<home>/.claude/projects/<encoded>/<id>.jsonl`.
/// Every value is fictional; the shapes are what the engine's scanner reads.
fn write_claude_session(home: &std::path::Path, session_id: &str) -> std::path::PathBuf {
    let project = home
        .join(".claude")
        .join("projects")
        .join("-home-avery-code-widgets");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{session_id}.jsonl"));
    std::fs::write(
        &path,
        format!(
            concat!(
                r#"{{"type":"summary","summary":"Wire the tray popover"}}"#,
                "\n",
                r#"{{"session_id":"{id}","cwd":"/home/avery/code/widgets","type":"user","#,
                r#""timestamp":"2026-08-01T10:00:00Z"}}"#,
                "\n",
                r#"{{"type":"assistant","timestamp":"2026-08-01T10:01:00Z","#,
                r#""message":{{"role":"assistant","model":"claude-opus-4-6","#,
                r#""usage":{{"input_tokens":120,"output_tokens":40}}}}}}"#,
                "\n",
            ),
            id = session_id
        ),
    )
    .unwrap();
    path
}

fn create_opencode_provider_schema(connection: &rusqlite::Connection) {
    connection
        .execute_batch(
            "CREATE TABLE session (
                 id TEXT PRIMARY KEY, project_id TEXT NOT NULL, parent_id TEXT,
                 directory TEXT NOT NULL, title TEXT NOT NULL, version TEXT NOT NULL,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
             );
             CREATE TABLE message (
                 id TEXT PRIMARY KEY, session_id TEXT NOT NULL,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
             );
             CREATE TABLE part (
                 id TEXT PRIMARY KEY, message_id TEXT NOT NULL, session_id TEXT NOT NULL,
                 time_created INTEGER NOT NULL, time_updated INTEGER NOT NULL, data TEXT NOT NULL
             );",
        )
        .unwrap();
}

fn write_opencode_provider_db(home: &std::path::Path, session_id: &str) -> std::path::PathBuf {
    let path = home.join("opencode.db");
    let connection = rusqlite::Connection::open(&path).unwrap();
    create_opencode_provider_schema(&connection);
    connection
        .execute(
            "INSERT INTO session VALUES (?1, 'synthetic-project', NULL, '/repo',
                                          'Synthetic session', '1', 100, 120, '{}')",
            [session_id],
        )
        .unwrap();
    path
}

/// A synthetic OpenCode database with a parent session and a fork of it,
/// shaped so `db_fork_parent` (the engine's own database heuristic) finds
/// the relationship: the child's title carries the parent's title plus a
/// `(fork #N)` suffix, and the child's first two visible messages repeat the
/// parent's exactly before continuing with one message of its own.
fn write_opencode_fork_provider_db(
    home: &std::path::Path,
    parent_id: &str,
    child_id: &str,
) -> std::path::PathBuf {
    let path = home.join("opencode.db");
    let connection = rusqlite::Connection::open(&path).unwrap();
    create_opencode_provider_schema(&connection);
    connection
        .execute(
            "INSERT INTO session VALUES (?1, 'synthetic-project', NULL, '/repo',
                                          'Investigate the failing build', '1', 100, 120, '{}')",
            [parent_id],
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session VALUES (?1, 'synthetic-project', NULL, '/repo',
                                          'Investigate the failing build (fork #1)', '1', 200, 220, '{}')",
            [child_id],
        )
        .unwrap();
    let insert_visible = |session_id: &str, suffix: &str, created: i64, role: &str, text: &str| {
        let message_id = format!("msg-{session_id}-{suffix}");
        let part_id = format!("part-{session_id}-{suffix}");
        connection
            .execute(
                "INSERT INTO message VALUES (?1, ?2, ?3, ?3, ?4)",
                rusqlite::params![
                    message_id,
                    session_id,
                    created,
                    format!(r#"{{"role":"{role}"}}"#)
                ],
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO part VALUES (?1, ?2, ?3, ?4, ?4, ?5)",
                rusqlite::params![
                    part_id,
                    message_id,
                    session_id,
                    created,
                    format!(r#"{{"type":"text","text":"{text}"}}"#)
                ],
            )
            .unwrap();
    };
    insert_visible(parent_id, "1", 100, "user", "Investigate the failing build");
    insert_visible(
        parent_id,
        "2",
        110,
        "assistant",
        "Looking into the logs now",
    );
    insert_visible(child_id, "1", 200, "user", "Investigate the failing build");
    insert_visible(child_id, "2", 210, "assistant", "Looking into the logs now");
    insert_visible(child_id, "3", 220, "user", "Also check the flaky test");
    path
}

/// A synthetic Codex rollout: `<home>/.codex/sessions/YYYY/MM/DD/...jsonl`.
fn write_codex_session(home: &std::path::Path, session_id: &str) -> std::path::PathBuf {
    let day = home
        .join(".codex")
        .join("sessions")
        .join("2026")
        .join("08")
        .join("01");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join(format!("rollout-2026-08-01T10-00-00-{session_id}.jsonl"));
    std::fs::write(
        &path,
        format!(
            concat!(
                r#"{{"timestamp":"2026-08-01T10:00:00Z","type":"session_meta","#,
                r#""payload":{{"id":"{id}","cwd":"/home/avery/code/gadgets"}}}}"#,
                "\n",
                r#"{{"type":"response_item","payload":{{"type":"message","role":"user","content":[{{"type":"input_text","text":"Fallback transcript request"}}]}}}}"#,
                "\n",
            ),
            id = session_id
        ),
    )
    .unwrap();
    path
}

fn write_codex_fork_session(
    home: &std::path::Path,
    session_id: &str,
    parent_session_id: &str,
) -> std::path::PathBuf {
    let path = write_codex_session(home, session_id);
    let header = serde_json::json!({
        "timestamp": "2026-08-01T10:00:00Z",
        "type": "session_meta",
        "payload": {
            "id": session_id,
            "forked_from_id": parent_session_id,
            "cwd": "/home/avery/code/gadgets",
            "source": "cli",
            "thread_source": "user",
        }
    });
    std::fs::write(&path, format!("{header}\n")).unwrap();
    path
}

fn log(agent: AgentKind, path: std::path::PathBuf, updated_at: i64) -> SessionLog {
    SessionLog {
        agent_type: agent,
        source: SessionSource::File(path),
        updated_at: Some(updated_at),
        environment: DiscoveryEnvironment::Native,
    }
}

#[test]
fn descriptions_sort_newest_sessions_first_with_stable_ties() {
    let mut logs = vec![
        log(AgentKind::Claude, std::path::PathBuf::from("/old"), 10),
        log(AgentKind::OpenCode, std::path::PathBuf::from("/new"), 20),
        log(AgentKind::Codex, std::path::PathBuf::from("/tie-b"), 20),
        log(AgentKind::Codex, std::path::PathBuf::from("/tie-a"), 20),
    ];

    sort_logs_newest_first(&mut logs);

    assert_eq!(logs[0].source_label(), "/tie-a");
    assert_eq!(logs[1].source_label(), "/tie-b");
    assert_eq!(logs[2].source_label(), "/new");
    assert_eq!(logs[3].source_label(), "/old");
}

#[test]
fn descriptions_keep_unknown_activity_after_known_activity_and_break_ties_by_identity() {
    let mut unknown = log(AgentKind::Claude, std::path::PathBuf::from("/unknown"), 0);
    unknown.updated_at = None;
    let mut logs = vec![
        log(AgentKind::Claude, std::path::PathBuf::from("/known-b"), 20),
        unknown,
        log(AgentKind::Claude, std::path::PathBuf::from("/known-a"), 20),
        log(AgentKind::Claude, std::path::PathBuf::from("/older"), 10),
    ];

    sort_logs_newest_first(&mut logs);

    assert_eq!(
        logs.iter()
            .map(|entry| entry.source_label())
            .collect::<Vec<_>>(),
        vec!["/known-a", "/known-b", "/older", "/unknown"]
    );
}

#[tokio::test]
async fn opencode_probe_coalesces_newer_snapshots_and_keeps_new_sessions_first() {
    let provider_log = |session_id: &str, updated_at| SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: std::path::PathBuf::from("/tmp/opencode.db"),
            session_id: session_id.into(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at,
        environment: DiscoveryEnvironment::Native,
    };
    let first = provider_log("ses_first", Some(10));
    let first_key = SessionActivityKey::new("native", "opencode", first.source_label());
    let mut scheduled = std::collections::HashMap::from([(first_key, Some(10))]);
    let mut pending = prepare_description_logs(vec![first], &std::collections::HashMap::new())
        .await
        .unwrap();

    assert!(!enqueue_opencode_probe_log(
        &mut pending,
        &mut scheduled,
        provider_log("ses_first", Some(20)),
    ));
    assert!(!enqueue_opencode_probe_log(
        &mut pending,
        &mut scheduled,
        provider_log("ses_first", Some(30)),
    ));
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].log.updated_at, Some(30));

    assert!(enqueue_opencode_probe_log(
        &mut pending,
        &mut scheduled,
        provider_log("ses_newer", Some(40)),
    ));
    assert_eq!(pending.len(), 2);
    assert_eq!(pending[0].log.updated_at, Some(40));
}

#[test]
fn opencode_failed_probe_keeps_a_retry_while_history_advances() {
    let mut schedule = OpenCodeSchedule::default();
    let now = tokio::time::Instant::now();
    assert!(schedule.admit_hint(now));
    assert!(!schedule.admit_hint(now + Duration::from_secs(1)));
    assert!(schedule.admit_hint(now + Duration::from_secs(2)));
    let now = now + Duration::from_secs(3);
    schedule.commit(OpenCodeResult::Probe(false), now);
    assert!(!schedule.admit_hint(now + Duration::from_secs(9)));
    assert_eq!(schedule.retry_probe, Some(now + Duration::from_secs(10)));
    let resume = schedule.resume.unwrap();
    assert!(resume < schedule.retry_probe.unwrap());
    schedule.commit(OpenCodeResult::History(Default::default(), None), resume);
    assert_eq!(schedule.resume, None);
    assert_eq!(schedule.retry_probe, Some(now + Duration::from_secs(10)));
    schedule.commit(OpenCodeResult::Probe(true), now + Duration::from_secs(10));
    let due = schedule.resume;
    schedule.commit(OpenCodeResult::Probe(true), now + Duration::from_secs(12));
    assert_eq!(schedule.retry_probe, None);
    assert_eq!(schedule.resume, due);
}

#[test]
fn opencode_probe_passes_a_lookback_duration_to_discovery() {
    let now = 1_800_000_000;

    let (probe_now, since_secs) = opencode_probe_window(now);

    assert_eq!(probe_now, now);
    assert_eq!(since_secs, CURRENT_WINDOW_SECS);
    assert_ne!(since_secs, now - CURRENT_WINDOW_SECS);
}

#[test]
fn only_native_direct_agents_are_eligible_for_indexed_title_lookups() {
    let direct = [AgentKind::Claude, AgentKind::Codex, AgentKind::OpenCode];
    for agent in AgentKind::ALL {
        let native = SessionLog {
            agent_type: *agent,
            source: SessionSource::Inline {
                label: "synthetic".into(),
                content: String::new(),
                source_format: None,
            },
            updated_at: None,
            environment: DiscoveryEnvironment::Native,
        };
        assert_eq!(
            should_lookup_indexed_title(&native),
            direct.contains(agent),
            "unexpected lookup route for {agent}"
        );

        let in_wsl = SessionLog {
            environment: DiscoveryEnvironment::Wsl {
                distribution: "SyntheticLinux".into(),
                user: "avery".into(),
            },
            ..native
        };
        assert!(
            !should_lookup_indexed_title(&in_wsl),
            "WSL {agent} must not query native stores"
        );
    }
}

#[test]
fn opencode_provider_sessions_skip_the_all_titles_inventory_query() {
    let log = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: std::path::PathBuf::from("/tmp/opencode.db"),
            session_id: "ses_recent".into(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at: Some(100),
        environment: DiscoveryEnvironment::Native,
    };

    assert!(should_lookup_indexed_title(&log));
    assert!(!should_batch_indexed_title(&log));
}

#[test]
fn direct_titles_are_authoritative_and_keep_their_source() {
    let first = select_title_pair(
        Some(ResolvedTitle::new(
            "Generated session name",
            TitleSource::AiGenerated,
        )),
        Some("<injected transcript context>".into()),
        Some(TitleSource::FirstMessage),
        &AgentKind::Codex,
        None,
    );
    assert_eq!(
        first,
        (
            Some("Generated session name".into()),
            Some("aiGenerated".into())
        )
    );

    let renamed = select_title_pair(
        Some(ResolvedTitle::new(
            "Reader renamed session",
            TitleSource::UserRename,
        )),
        Some("old transcript fallback".into()),
        Some(TitleSource::FirstMessage),
        &AgentKind::Codex,
        None,
    );
    assert_eq!(
        renamed,
        (
            Some("Reader renamed session".into()),
            Some("userRename".into())
        )
    );

    let transcript_fallback = select_title_pair(
        Some(ResolvedTitle::new(
            "<recommended_plugins> injected context",
            TitleSource::FirstMessage,
        )),
        None,
        None,
        &AgentKind::Claude,
        Some(concat!(
            r#"{"type":"user","message":{"role":"user","content":"<recommended_plugins> injected context"}}"#,
            "\n",
            r#"{"type":"user","message":{"role":"user","content":"Reader's actual request"}}"#,
            "\n",
        )),
    );
    assert_eq!(
        transcript_fallback,
        (
            Some("Reader's actual request".into()),
            Some("firstMessage".into())
        )
    );
}

#[test]
fn a_direct_lookup_miss_keeps_the_transcript_fallback_pair() {
    assert_eq!(
        select_title_pair(
            None,
            Some("First reader request".into()),
            Some(TitleSource::FirstMessage),
            &AgentKind::Codex,
            None,
        ),
        (
            Some("First reader request".into()),
            Some("firstMessage".into())
        )
    );
}

#[tokio::test]
async fn a_claude_desktop_transcript_in_the_shared_tree_is_labelled_desktop() {
    let home = tempfile::TempDir::new().unwrap();
    let cli_path = write_claude_session(home.path(), "cli-session");
    let desktop_path = write_claude_session(home.path(), "desktop-session");
    // The Code tab writes the same tree and marks the user record.
    let content = std::fs::read_to_string(&desktop_path).unwrap().replace(
        r#""type":"user","#,
        r#""type":"user","entrypoint":"claude-desktop","#,
    );
    std::fs::write(&desktop_path, content).unwrap();

    for (path, expected) in [(cli_path, "cli"), (desktop_path, "ide_desktop")] {
        let DescribeOutcome::Session(record) = describe_one(
            log(AgentKind::Claude, path, 1_800_000_000),
            home.path(),
            None,
        )
        .await
        else {
            panic!("Claude session should be described");
        };
        assert_eq!(record.surface, expected);
    }
}

#[tokio::test]
async fn codex_titles_follow_scoped_keys_and_restore_the_transcript_after_a_clear() {
    let home = tempfile::tempdir().unwrap();
    let id = "shared-thread";
    let first = write_codex_session(home.path(), id);
    let other = home.path().join("other");
    let second = write_codex_session(&other, id);
    let raw = SessionKey::new("native", "codex", id);
    let scoped = raw.for_file_store(&other.join(".codex/sessions"));
    let paths = [(&raw, first.as_path()), (&scoped, second.as_path())];
    let index = other.join(".codex/session_index.jsonl");
    std::fs::write(
        home.path().join(".codex/session_index.jsonl"),
        "{\"id\":\"shared-thread\",\"thread_name\":\"First\"}\n",
    )
    .unwrap();
    std::fs::write(
        &index,
        "{\"id\":\"shared-thread\",\"thread_name\":\"Second\"}\n",
    )
    .unwrap();
    let titles = codex_titles::for_rollouts(paths).await;
    assert_eq!(titles[&raw].as_ref().unwrap().text, "First");
    assert_eq!(titles[&scoped].as_ref().unwrap().text, "Second");
    let source = log(AgentKind::Codex, second.clone(), 100);
    let mut description = prepare_description_logs(vec![source], &std::collections::HashMap::new())
        .await
        .unwrap()
        .pop()
        .unwrap();
    description.key = scoped.clone();
    assert_eq!(
        prepare::indexed_title_for_candidate(&mut description, None).await,
        titles[&scoped]
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&index)
        .unwrap()
        .write_all(b"{\"id\":\"shared-thread\",\"thread_name\":null}\n")
        .unwrap();
    let refreshed = codex_titles::for_rollouts(paths).await;
    assert_eq!(refreshed[&raw], titles[&raw]);
    assert_eq!(refreshed[&scoped], None);
    let mut row = record("codex", id, Some(100));
    row.key = scoped;
    row.source_label = second.to_string_lossy().into_owned();
    row.title = Some("Second".into());
    row.title_source = Some("aiGenerated".into());
    assert!(codex_titles::restore_transcript_title(&mut row).await);
    assert_eq!(row.title.as_deref(), Some("Fallback transcript request"));
    assert_eq!(row.title_source.as_deref(), Some("firstMessage"));
}

#[tokio::test]
async fn a_native_codex_title_refreshes_while_wsl_keeps_its_own_fallback() {
    let home = tempfile::TempDir::new().unwrap();
    let session_id = "same-id-in-two-environments";
    let path = write_codex_session(home.path(), session_id);
    let native_log = log(AgentKind::Codex, path.clone(), 1_800_000_000);
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();

    for (title, source) in [
        ("Indexed session name", TitleSource::AiGenerated),
        ("Reader renamed session", TitleSource::UserRename),
    ] {
        let DescribeOutcome::Session(record) = describe_one(
            native_log.clone(),
            home.path(),
            Some(ResolvedTitle::new(title, source)),
        )
        .await
        else {
            panic!("native Codex session should be described");
        };
        store
            .upsert_sessions(&[*record], &agents::evidence_cohort())
            .unwrap();
    }

    let native = store
        .session(&SessionKey::new("native", "codex", session_id))
        .unwrap()
        .expect("native session");
    assert_eq!(native.title.as_deref(), Some("Reader renamed session"));
    assert_eq!(native.title_source.as_deref(), Some("userRename"));

    let wsl_log = SessionLog {
        environment: DiscoveryEnvironment::Wsl {
            distribution: "SyntheticLinux".into(),
            user: "avery".into(),
        },
        ..log(AgentKind::Codex, path, 1_800_000_100)
    };
    let DescribeOutcome::Session(wsl) = describe_one(
        wsl_log,
        home.path(),
        // A same-id native hit is available but must be ignored for WSL.
        Some(ResolvedTitle::new(
            "Native title must not leak",
            TitleSource::UserRename,
        )),
    )
    .await
    else {
        panic!("WSL Codex session should be described");
    };
    assert_eq!(wsl.key.environment_key, "wsl:syntheticlinux");
    assert_eq!(wsl.title.as_deref(), Some("Fallback transcript request"));
    assert_eq!(wsl.title_source.as_deref(), Some("firstMessage"));
}

#[tokio::test]
async fn a_codex_fork_records_its_parent_during_the_scan() {
    let home = tempfile::TempDir::new().unwrap();
    let parent_session_id = "parent-session";
    let child_session_id = "child-session";
    let path = write_codex_fork_session(home.path(), child_session_id, parent_session_id);

    let DescribeOutcome::Session(child) = describe_one(
        log(AgentKind::Codex, path, 1_800_000_000),
        home.path(),
        None,
    )
    .await
    else {
        panic!("Codex fork should be described");
    };
    assert_eq!(
        child.fork_parent_session_id.as_deref(),
        Some(parent_session_id)
    );

    let store = crate::store::Store::open_in_memory(home.path()).unwrap();
    store
        .upsert_sessions(
            &[record("codex", parent_session_id, Some(1_799_999_000))],
            &agents::evidence_cohort(),
        )
        .unwrap();
    store
        .upsert_sessions(std::slice::from_ref(&child), &agents::evidence_cohort())
        .unwrap();

    assert_eq!(
        store
            .fork_children(&SessionKey::new("native", "codex", parent_session_id))
            .unwrap(),
        vec![child_session_id.to_string()]
    );
}

#[tokio::test]
async fn describing_transcripts_recovers_identity_title_and_working_directory() {
    let home = tempfile::TempDir::new().unwrap();
    let claude = write_claude_session(home.path(), "11111111-2222-3333-4444-555555555555");
    let codex = write_codex_session(home.path(), "codex-abc");

    let records = describe(
        vec![
            log(AgentKind::Claude, claude, 1_800_000_000),
            log(AgentKind::Codex, codex, 1_800_000_100),
        ],
        home.path(),
        &HashSet::new(),
    )
    .await;

    assert_eq!(records.records.len(), 2);
    assert!(records.rejected.is_empty());

    let claude = records
        .records
        .iter()
        .find(|record| record.key.agent == "claude-code")
        .expect("a claude record");
    assert_eq!(
        claude.key.session_id,
        "11111111-2222-3333-4444-555555555555"
    );
    assert_eq!(claude.key.environment_key, "native");
    assert_eq!(claude.cwd.as_deref(), Some("/home/avery/code/widgets"));
    assert_eq!(claude.title.as_deref(), Some("Wire the tray popover"));
    assert_eq!(claude.source_kind, "file");
    assert_eq!(claude.subagent_count, 0);
    assert!(
        claude
            .source_fingerprint
            .as_deref()
            .is_some_and(|value| value.starts_with("sv1:"))
    );

    let codex = records
        .records
        .iter()
        .find(|record| record.key.agent == "codex")
        .expect("a codex record");
    assert_eq!(codex.key.session_id, "codex-abc");
    assert_eq!(codex.cwd.as_deref(), Some("/home/avery/code/gadgets"));
    assert!(matches!(
        codex.surface.as_str(),
        "cli" | "ide_desktop" | "unknown"
    ));
}

#[tokio::test]
async fn describing_a_claude_session_reads_the_head_once() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "one-head-read");
    antiburn_local::discovery::track_head_reads(&path);

    let outcome = describe_one(
        log(AgentKind::Claude, path.clone(), 1_800_000_000),
        home.path(),
        None,
    )
    .await;

    assert!(matches!(outcome, DescribeOutcome::Session(_)));
    assert_eq!(antiburn_local::discovery::take_tracked_head_reads(&path), 1);
}

#[tokio::test]
async fn a_second_pass_over_an_unchanged_source_performs_no_head_read() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "unchanged-source");
    antiburn_local::discovery::track_head_reads(&path);
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();

    let first = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(first.records.len(), 1);
    assert_eq!(antiburn_local::discovery::take_tracked_head_reads(&path), 1);
    // `take_tracked_head_reads` deregisters the path, so each phase
    // re-arms tracking for the read count it is about to check.
    antiburn_local::discovery::track_head_reads(&path);
    store
        .upsert_sessions(&first.records, &agents::evidence_cohort())
        .unwrap();

    // Second pass, source unchanged: the stored record is reused verbatim
    // and the transcript is never opened.
    let second = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_100)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(second.records.len(), 1);
    assert_eq!(second.records[0], first.records[0]);
    assert_eq!(antiburn_local::discovery::take_tracked_head_reads(&path), 0);
    antiburn_local::discovery::track_head_reads(&path);
    store
        .upsert_sessions(&second.records, &agents::evidence_cohort())
        .unwrap();

    // A genuine append changes the cursor and forces a real read.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:05:00Z\"}\n")
        .unwrap();
    let third = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_200)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(third.records.len(), 1);
    assert_eq!(antiburn_local::discovery::take_tracked_head_reads(&path), 1);
}

#[tokio::test]
#[ignore = "replay large local transcripts with the scanner performance suite"]
async fn five_second_appends_match_fresh_activity_at_and_beyond_the_preview_limit() {
    let home = tempfile::tempdir().unwrap();
    for agent in [AgentKind::Claude, AgentKind::Codex, AgentKind::Pi] {
        for bytes in [1024, 16 * 1024 * 1024, 80_000_000] {
            let path = home.path().join(format!("{}-{bytes}.jsonl", agent.slug()));
            let header = "{\"type\":\"session\",\"id\":\"fixture\",\"sessionId\":\"fixture\",\"cwd\":\"/synthetic\"}\n";
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            file.write_all(header.as_bytes()).unwrap();
            let mut remaining = bytes - header.len();
            let line = format!("{{}}{}\n", " ".repeat(65533));
            while remaining >= line.len() {
                file.write_all(line.as_bytes()).unwrap();
                remaining -= line.len();
            }
            if remaining > 0 {
                writeln!(file, "{}", " ".repeat(remaining - 1)).unwrap();
            }
            file.flush().unwrap();
            let source = log(agent, path.clone(), 999);
            let mut previous = None;
            for timestamp in [100, 105, 110] {
                let kind = match agent {
                    AgentKind::Claude => r#""type":"user""#,
                    AgentKind::Codex => r#""type":"event_msg","payload":{"type":"task_started"}"#,
                    AgentKind::Pi => r#""type":"message","message":{"role":"user"}"#,
                    _ => unreachable!(),
                };
                writeln!(file, "{{{kind},\"timestamp\":{timestamp}}}").unwrap();
                file.flush().unwrap();
                let started = Instant::now();
                let read = scan_read(&source).await.unwrap();
                let elapsed = started.elapsed();
                let preview = read.source.content.as_deref().unwrap();
                assert_eq!(
                    preview.len(),
                    (file.get_ref().metadata().unwrap().len() as usize).min(16 * 1024 * 1024)
                );
                assert_eq!(
                    read.activity,
                    scanner::max_activity_event_epoch(preview, agent)
                );
                let fresh =
                    scanner::parse_session_metadata_with_agent(&path, preview, Some(agent)).await;
                assert_eq!(read.source.metadata.session_id, fresh.session_id);
                assert_eq!(read.source.metadata.cwd, fresh.cwd);
                assert_eq!(read.source.metadata.title, fresh.title);
                eprintln!(
                    "{agent} size={bytes} event={timestamp} preview_bytes={} elapsed={elapsed:?}",
                    preview.len()
                );
                let DescribeOutcome::Session(row) = describe_one_with_activity(
                    source.clone(),
                    home.path(),
                    None,
                    previous,
                    None,
                    Some(read),
                    None,
                )
                .await
                else {
                    panic!("expected transcript");
                };
                assert_eq!(row.updated_at_epoch, Some(timestamp));
                previous = Some(*row);
            }
        }
    }
}

#[tokio::test]
async fn a_rewrite_after_identity_invalidates_the_cached_window_activity() {
    let home = tempfile::tempdir().unwrap();
    let path = write_claude_session(home.path(), "rewritten");
    let source = log(AgentKind::Claude, path.clone(), 1_800_000_000);
    let DescribeOutcome::Session(first) = describe_one(source.clone(), home.path(), None).await
    else {
        panic!("expected original")
    };
    let known = std::collections::HashMap::from([(
        SessionActivityKey::new("native", first.key.agent.clone(), source.source_label()),
        (*first).clone(),
    )]);
    let mut descriptions = prepare_description_logs(vec![source], &known)
        .await
        .unwrap();
    let description = descriptions.pop().unwrap();
    assert!(description.read.is_none());
    let activity = CandidateActivity {
        updated_at_epoch: first.updated_at_epoch,
        activity_source: first.activity_source.clone(),
        activity_cursor: first.activity_cursor.clone(),
        window_uncertain: false,
    };
    let original = std::fs::read_to_string(&path).unwrap();
    let rewritten = original.replace("10:01:00Z", "10:09:00Z");
    assert_eq!(original.len(), rewritten.len());
    std::fs::write(&path, rewritten).unwrap();
    let expected = first.updated_at_epoch.unwrap() + 480;
    let (_, outcome, changed) = describe_candidate_with_read(
        description,
        home.path().to_owned(),
        Some(*first),
        Some(activity),
        None,
        Instant::now(),
    )
    .await;
    assert!(changed);
    let DescribeOutcome::Session(row) = outcome else {
        panic!("expected rewritten session")
    };
    assert_eq!(row.updated_at_epoch, Some(expected));
}

#[tokio::test]
async fn same_size_replacement_refreshes_identity_title_and_activity_without_a_hint() {
    let home = tempfile::TempDir::new().unwrap();
    let path = home.path().join("session.jsonl");
    let source = log(AgentKind::Claude, path.clone(), 999);
    let content = "{\"type\":\"user\",\"sessionId\":\"one\",\"timestamp\":300}\n{\"type\":\"custom-title\",\"customTitle\":\"old\"}\n";
    std::fs::write(&path, content).unwrap();
    let DescribeOutcome::Session(first) = describe_one(source.clone(), home.path(), None).await
    else {
        panic!("expected source");
    };
    let replacement = path.with_extension("new");
    let changed = content
        .replace("one", "two")
        .replace("old", "new")
        .replace("300", "200");
    assert_eq!(changed.len(), content.len());
    std::fs::write(&replacement, changed).unwrap();
    std::fs::remove_file(&path).unwrap();
    std::fs::rename(replacement, &path).unwrap();
    assert!(
        reuse_unchanged_record(&source, Some(&first), None, None)
            .await
            .is_none()
    );
    let DescribeOutcome::Session(second) =
        describe_one_with_activity(source, home.path(), None, Some(*first), None, None, None).await
    else {
        panic!("expected replacement");
    };
    assert_eq!(second.key.session_id, "two");
    assert_eq!(second.title.as_deref(), Some("new"));
    assert_eq!(second.updated_at_epoch, Some(200));
}

#[tokio::test]
async fn an_unchanged_rollout_accepts_a_fresh_indexed_title_without_a_head_read() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_codex_session(home.path(), "indexed-after-discovery");
    let log = log(AgentKind::Codex, path.clone(), 1_800_000_000);
    let DescribeOutcome::Session(cached) = describe_one(log.clone(), home.path(), None).await
    else {
        panic!("session should be described");
    };
    antiburn_local::discovery::track_head_reads(&path);

    let refreshed = reuse_unchanged_record(
        &log,
        Some(&cached),
        Some(&ResolvedTitle::new(
            "Review scan freshness",
            TitleSource::AiGenerated,
        )),
        None,
    )
    .await
    .expect("unchanged source should be reused");

    assert_eq!(refreshed.title.as_deref(), Some("Review scan freshness"));
    assert_eq!(refreshed.title_source.as_deref(), Some("aiGenerated"));
    assert_eq!(antiburn_local::discovery::take_tracked_head_reads(&path), 0);
}

#[tokio::test]
async fn an_mtime_row_is_described_again_when_only_its_mtime_moved() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "mtime-source");
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();

    let first = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(first.records.len(), 1);
    // Simulate a row whose activity fell back to the file mtime.
    let mut stored = first.records[0].clone();
    stored.activity_source = "mtime".into();
    stored.updated_at_epoch = Some(1_800_000_000);
    store
        .upsert_sessions(&[stored], &agents::evidence_cohort())
        .unwrap();

    // Same size and same mtime: reused without a read.
    antiburn_local::discovery::track_head_reads(&path);
    let same = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(antiburn_local::discovery::take_tracked_head_reads(&path), 0);
    assert_eq!(same.records[0].activity_source, "mtime");

    // Same size but a newer mtime: the pass must describe it again.
    antiburn_local::discovery::track_head_reads(&path);
    let moved = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_100)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(antiburn_local::discovery::take_tracked_head_reads(&path), 1);
    assert_eq!(moved.records[0].activity_source, "event");
}

#[test]
fn the_activity_cursor_format_is_pinned() {
    let parent = std::path::Path::new("/home/avery/.claude/projects/demo/session.jsonl");
    let child_a = std::path::PathBuf::from(
        "/home/avery/.claude/projects/demo/session/subagents/agent-a.jsonl",
    );
    let child_b = std::path::PathBuf::from(
        "/home/avery/.claude/projects/demo/session/subagents/agent-b.jsonl",
    );
    let cursor = activity_cursor(parent, 42, &[(child_a, Some(7)), (child_b, None)]);
    assert_eq!(
        cursor,
        concat!(
            r#"[["child","/home/avery/.claude/projects/demo/session/subagents/agent-a.jsonl","7"],"#,
            r#"["child","/home/avery/.claude/projects/demo/session/subagents/agent-b.jsonl","missing"],"#,
            r#"["parent","/home/avery/.claude/projects/demo/session.jsonl","42"]]"#
        )
    );
}

#[tokio::test]
async fn describing_an_opencode_provider_db_does_not_render_the_transcript() {
    let home = tempfile::TempDir::new().unwrap();
    let session_id = "opencode-provider-db";
    let db_path = write_opencode_provider_db(home.path(), session_id);
    let log = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: db_path.clone(),
            session_id: session_id.to_string(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at: Some(120),
        environment: DiscoveryEnvironment::Native,
    };
    antiburn_local::discovery::track_provider_db_renders(&db_path);

    let outcome = describe_one(log, home.path(), None).await;

    assert!(matches!(outcome, DescribeOutcome::Session(_)));
    assert_eq!(
        antiburn_local::discovery::take_tracked_provider_db_renders(&db_path),
        0
    );
}

#[tokio::test]
async fn describing_an_opencode_fork_finds_its_parent_without_rendering_either_transcript() {
    let home = tempfile::TempDir::new().unwrap();
    let parent_id = "ses-parent";
    let child_id = "ses-child";
    let db_path = write_opencode_fork_provider_db(home.path(), parent_id, child_id);
    let log = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: db_path.clone(),
            session_id: child_id.to_string(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at: Some(220),
        environment: DiscoveryEnvironment::Native,
    };
    antiburn_local::discovery::track_provider_db_renders(&db_path);

    let DescribeOutcome::Session(record) = describe_one(log, home.path(), None).await else {
        panic!("session should be described");
    };

    assert_eq!(record.fork_parent_session_id.as_deref(), Some(parent_id));
    // `db_fork_parent` finds the relationship from the database's own rows —
    // describe never has to render either session's transcript for it.
    assert_eq!(
        antiburn_local::discovery::take_tracked_provider_db_renders(&db_path),
        0
    );
}

#[tokio::test]
async fn a_consumed_provider_db_preview_is_rendered() {
    let home = tempfile::TempDir::new().unwrap();
    let session_id = "consumed-provider-db";
    let db_path = write_opencode_provider_db(home.path(), session_id);
    let log = SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: db_path.clone(),
            session_id: session_id.to_string(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at: Some(120),
        environment: DiscoveryEnvironment::Native,
    };
    antiburn_local::discovery::track_provider_db_renders(&db_path);

    let read = session_log_read(&log).await.expect("source read");

    assert!(read.content.is_some());
    assert_eq!(
        antiburn_local::discovery::take_tracked_provider_db_renders(&db_path),
        1
    );
}

#[tokio::test]
async fn an_inline_claude_subagent_is_rejected_on_the_scan_path() {
    let content = concat!(
        r#"{"type":"user","sessionId":"inline-subagent","isSidechain":true,"agentId":"agent-child","message":{"role":"user","content":"Investigate the failed deployment"}}"#,
        "\n",
    );
    let log = SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::Inline {
            label: "inline-subagent".to_string(),
            content: content.to_string(),
            source_format: None,
        },
        updated_at: Some(1_800_000_000),
        environment: DiscoveryEnvironment::Native,
    };

    assert!(matches!(
        describe_one(log, std::path::Path::new("/tmp"), None).await,
        DescribeOutcome::Subagent(key)
            if key == SessionKey::new("native", "claude-code", "inline-subagent")
    ));
}

#[tokio::test]
async fn a_descriptor_takes_the_metadata_session_id() {
    let home = tempfile::TempDir::new().unwrap();
    let path = home.path().join("recovered-file-name.jsonl");
    std::fs::write(
        &path,
        r#"{"type":"user","sessionId":"metadata-id","cwd":"/repo"}
"#,
    )
    .unwrap();

    let DescribeOutcome::Session(record) =
        describe_one(log(AgentKind::Claude, path, 100), home.path(), None).await
    else {
        panic!("session should be described");
    };

    assert_eq!(record.key.session_id, "metadata-id");
    assert!(record.source_fingerprint.is_some());
}

#[tokio::test]
async fn a_descriptor_falls_back_to_the_recovered_id() {
    let home = tempfile::TempDir::new().unwrap();
    let path = home.path().join("recovered-id.jsonl");
    std::fs::write(&path, "not json\n").unwrap();

    let DescribeOutcome::Session(record) =
        describe_one(log(AgentKind::Pi, path, 100), home.path(), None).await
    else {
        panic!("session should be described");
    };

    assert_eq!(record.key.session_id, "recovered-id");
    assert!(record.source_fingerprint.is_some());
}

#[tokio::test]
async fn an_empty_session_id_is_skipped() {
    let log = SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::Inline {
            label: String::new(),
            content: "{}".to_string(),
            source_format: None,
        },
        updated_at: None,
        environment: DiscoveryEnvironment::Native,
    };

    assert!(matches!(
        describe_one(log, std::path::Path::new("/tmp"), None).await,
        DescribeOutcome::Skip
    ));
}

#[tokio::test]
async fn an_appended_transcript_produces_a_different_fingerprint() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "changing-session");
    let DescribeOutcome::Session(first) =
        describe_one(log(AgentKind::Claude, path.clone(), 100), home.path(), None).await
    else {
        panic!("session should be described");
    };
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"type\":\"assistant\"}\n")
        .unwrap();
    let DescribeOutcome::Session(second) =
        describe_one(log(AgentKind::Claude, path, 101), home.path(), None).await
    else {
        panic!("session should be described");
    };

    assert_ne!(first.source_fingerprint, second.source_fingerprint);
}

#[tokio::test]
async fn a_non_native_codex_title_survives_the_scan_path() {
    let home = tempfile::TempDir::new().unwrap();
    let session_id = "wsl-indexed-title";
    let path = write_codex_session(home.path(), session_id);
    std::fs::write(
        home.path().join(".codex/session_index.jsonl"),
        format!(
            r#"{{"id":"{session_id}","thread_name":"Indexed WSL title"}}
"#
        ),
    )
    .unwrap();
    let log = SessionLog {
        environment: DiscoveryEnvironment::Wsl {
            distribution: "SyntheticLinux".into(),
            user: "avery".into(),
        },
        ..log(AgentKind::Codex, path, 100)
    };

    let DescribeOutcome::Session(record) = describe_one(log, home.path(), None).await else {
        panic!("session should be described");
    };

    assert_eq!(record.title.as_deref(), Some("Indexed WSL title"));
    assert_eq!(record.title_source.as_deref(), Some("aiGenerated"));
}

#[tokio::test]
async fn a_wsl_cwd_is_mapped_to_a_windows_path_in_the_scan_path() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_codex_session(home.path(), "wsl-cwd");
    let log = SessionLog {
        environment: DiscoveryEnvironment::Wsl {
            distribution: "SyntheticLinux".into(),
            user: "avery".into(),
        },
        ..log(AgentKind::Codex, path, 100)
    };

    let DescribeOutcome::Session(record) = describe_one(log, home.path(), None).await else {
        panic!("session should be described");
    };

    assert_eq!(
        record.cwd.as_deref(),
        Some(r"\\wsl.localhost\SyntheticLinux\home\avery\code\gadgets")
    );
}

#[tokio::test]
async fn an_opted_out_working_directory_never_reaches_the_store() {
    let home = tempfile::TempDir::new().unwrap();
    let claude = write_claude_session(home.path(), "aaaa-bbbb");
    let codex = write_codex_session(home.path(), "codex-abc");
    let logs = vec![
        log(AgentKind::Claude, claude, 1_800_000_000),
        log(AgentKind::Codex, codex, 1_800_000_100),
    ];

    // The engine's opt-out gate covers the directory and everything under it.
    let ignored = HashSet::from(["/home/avery/code/widgets".to_string()]);
    let records = describe(logs, home.path(), &ignored).await;

    assert_eq!(records.records.len(), 1);
    assert_eq!(records.records[0].key.agent, "codex");
    assert_eq!(records.gate.ignored, 1);
}

#[tokio::test]
async fn a_described_pass_round_trips_through_the_store_and_is_idempotent() {
    let home = tempfile::TempDir::new().unwrap();
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();
    let claude = write_claude_session(home.path(), "aaaa-bbbb");
    let codex = write_codex_session(home.path(), "codex-abc");

    for _ in 0..2 {
        let records = describe(
            vec![
                log(AgentKind::Claude, claude.clone(), 1_800_000_000),
                log(AgentKind::Codex, codex.clone(), 1_800_000_100),
            ],
            home.path(),
            &HashSet::new(),
        )
        .await;
        store
            .upsert_sessions(&records.records, &agents::evidence_cohort())
            .unwrap();
        for (agent, seen, cursor) in per_agent_totals(&records.records) {
            store.record_agent_scan(&agent, cursor, seen).unwrap();
        }
    }

    // A second pass over the same machine updates rather than duplicates.
    let stored = store.recent_sessions(0, 100).unwrap();
    assert_eq!(stored.len(), 2);
    assert_eq!(
        stored[0].key.session_id, "codex-abc",
        "newest activity first"
    );

    let state = store.scan_state().unwrap();
    assert_eq!(state.len(), 2);
    assert!(
        state
            .iter()
            .all(|(_, completed, seen)| { completed.is_some() && *seen == 1 })
    );
}

#[tokio::test]
async fn an_idle_touched_transcript_heals_mtime_recency_and_then_uses_size_gate() {
    let home = tempfile::TempDir::new().unwrap();
    let path = home
        .path()
        .join(".claude/projects/-home-avery-code-widgets/old.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"user","sessionId":"old","cwd":"/home/avery/code/widgets","timestamp":"2026-06-26T21:20:00Z"}"#,
            "\n",
            r#"{"type":"custom-title","customTitle":"Renamed","timestamp":"2026-08-19T17:07:32Z"}"#,
            "\n",
            r#"{"type":"permission-mode","mode":"default","timestamp":"2026-08-19T17:07:33Z"}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-06-26T21:30:15Z"}"#,
            "\n",
        ),
    )
    .unwrap();
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();

    // Append a housekeeping record larger than the bounded tail. The
    // preview still contains the old activity and should heal this
    // migrated mtime row on its first semantic scan.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(
            format!(
                r#"{{"type":"permission-mode","mode":"default","timestamp":"2026-08-19T17:08:00Z","padding":"{}"}}
"#,
                "x".repeat(300_000)
            )
            .as_bytes(),
        )
        .unwrap();

    // Simulate a row written by the old mtime-based scanner. The semantic
    // pass must replace it with the old meaningful transcript activity.
    let mut stale = record("claude-code", "old", Some(1_787_155_652));
    stale.source_label = path.to_string_lossy().into_owned();
    stale.activity_cursor = "legacy".into();
    stale.activity_source = "mtime".into();
    store
        .upsert_sessions(&[stale], &agents::evidence_cohort())
        .unwrap();

    let states = store.session_records().unwrap();
    let described = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_787_155_652)],
        home.path(),
        &HashSet::new(),
        &states,
    )
    .await;
    let expected = time::OffsetDateTime::parse(
        "2026-06-26T21:30:15Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap()
    .unix_timestamp();
    assert_eq!(described.records[0].updated_at_epoch, Some(expected));
    assert_eq!(described.records[0].activity_source, "event");
    store
        .upsert_sessions(&described.records, &agents::evidence_cohort())
        .unwrap();
    let stored = store
        .session_records()
        .unwrap()
        .remove(&SessionActivityKey::new(
            "native",
            AgentKind::Claude.slug(),
            path.to_string_lossy().into_owned(),
        ))
        .expect("healed activity cursor");
    assert_eq!(stored.updated_at_epoch, Some(expected));
    assert_eq!(stored.activity_source, "event");

    // A harness appends housekeeping only. The changed size invalidates
    // the cursor, but the previous event seed survives the suffix parse
    // and prevents the new mtime from promoting the session.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(
            format!(
                r#"{{"type":"permission-mode","mode":"default","timestamp":"2026-08-19T17:08:00Z","padding":"{}"}}
"#,
                "x".repeat(300_000)
            )
            .as_bytes(),
        )
        .unwrap();
    let states = store.session_records().unwrap();
    let touched = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &states,
    )
    .await;
    assert_eq!(touched.records[0].updated_at_epoch, Some(expected));
    assert_eq!(touched.records[0].activity_source, "event");

    // A later mtime-only touch now hits the unchanged-size cursor gate.
    let states = {
        store
            .upsert_sessions(&touched.records, &agents::evidence_cohort())
            .unwrap();
        store.session_records().unwrap()
    };
    let gated = describe_with_states(
        vec![log(AgentKind::Claude, path, 1_800_000_001)],
        home.path(),
        &HashSet::new(),
        &states,
    )
    .await;
    assert_eq!(gated.records[0].updated_at_epoch, Some(expected));
}

#[tokio::test]
async fn the_current_window_filter_drops_a_housekeeping_touched_old_session() {
    let home = tempfile::TempDir::new().unwrap();
    let path = home
        .path()
        .join(".claude/projects/-home-avery-code-widgets/old.jsonl");
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(
        &path,
        concat!(
            r#"{"type":"user","sessionId":"old","cwd":"/home/avery/code/widgets","timestamp":"2026-06-26T21:20:00Z"}"#,
            "\n",
            r#"{"type":"assistant","timestamp":"2026-06-26T21:30:15Z"}"#,
            "\n",
        ),
    )
    .unwrap();
    // A small housekeeping-only append. The real conversation turn above
    // stays inside the bounded tail, so the filter can still find it.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(
            br#"{"type":"permission-mode","mode":"default","timestamp":"2026-08-19T17:08:00Z"}
"#,
        )
        .unwrap();

    let old_activity = time::OffsetDateTime::parse(
        "2026-06-26T21:30:15Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap()
    .unix_timestamp();
    // The file's mtime looks like right now, inside any current window; only
    // the real event content tells the filter this session is history.
    let now = old_activity + 60 * 86_400;
    let cutoff = now - CURRENT_WINDOW_SECS;
    assert!(old_activity < cutoff, "fixture must predate the cutoff");

    let candidate = log(AgentKind::Claude, path, now);
    let kept =
        filter_current_window(vec![candidate], &std::collections::HashMap::new(), cutoff).await;
    assert!(
        kept.is_empty(),
        "a session whose real last activity predates the cutoff must be dropped"
    );
}

#[tokio::test]
async fn the_current_window_filter_always_keeps_an_unknown_activity_source() {
    // A non-file source never resolves an event timestamp at all, so the
    // filter keeps it regardless of how far in the past the cutoff reaches.
    let candidate = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::Inline {
            label: "inline".into(),
            content: String::new(),
            source_format: None,
        },
        updated_at: Some(1_000),
        environment: DiscoveryEnvironment::Native,
    };
    let kept =
        filter_current_window(vec![candidate], &std::collections::HashMap::new(), i64::MAX).await;
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0].1.activity_source, "unknown");
}

#[tokio::test]
async fn the_found_counts_report_each_agent_once_after_the_current_window_filter() {
    let home = tempfile::TempDir::new().unwrap();
    let activity = time::OffsetDateTime::parse(
        "2026-08-01T10:01:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap()
    .unix_timestamp();
    let now = activity + 60 * 86_400;
    let stale = |id: &str| {
        log(
            AgentKind::Claude,
            write_claude_session(home.path(), id),
            now,
        )
    };
    let inline = |label: &str| SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::Inline {
            label: label.into(),
            content: String::new(),
            source_format: None,
        },
        updated_at: Some(now),
        environment: DiscoveryEnvironment::Native,
    };
    let logs = vec![stale("stale-a"), inline("a"), stale("stale-b"), inline("b")];

    let mut reported = Vec::new();
    let (kept, _) = current_window_candidates_with_progress(
        logs,
        &std::collections::HashMap::new(),
        now,
        &mut |agent, sessions| reported.push((agent, sessions)),
    )
    .await;

    assert_eq!(kept.len(), 2);
    assert_eq!(reported.len(), AgentKind::ALL.len(), "one report per agent");
    for agent in AgentKind::ALL {
        let expected = if *agent == AgentKind::OpenCode { 2 } else { 0 };
        assert_eq!(
            reported
                .iter()
                .filter(|(found, _)| found == agent)
                .collect::<Vec<_>>(),
            [&(*agent, expected)],
            "{agent:?} reports its count after the filter, not before"
        );
    }
}

#[tokio::test]
async fn describe_trusts_precomputed_activity_instead_of_recomputing_it() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "precomputed-activity");
    let candidate_log = log(AgentKind::Claude, path.clone(), 1_800_000_000);
    let activity_key = SessionActivityKey::new(
        candidate_log.environment.key(),
        candidate_log.agent_type.slug(),
        candidate_log.source_label(),
    );
    let mut precomputed = std::collections::HashMap::new();
    precomputed.insert(
        activity_key,
        CandidateActivity {
            updated_at_epoch: Some(424_242),
            activity_source: "event".into(),
            activity_cursor: "sentinel-cursor".into(),
            window_uncertain: false,
        },
    );

    let described = describe_with_gate(
        vec![candidate_log],
        DescribeInputs {
            home: home.path(),
            ignored: &HashSet::new(),
            previous_records: &std::collections::HashMap::new(),
            precomputed: &precomputed,
            probe_app: None,
            incremental: None,
        },
        &mut |_, _, _| {},
    )
    .await;

    assert_eq!(described.records.len(), 1);
    assert_eq!(described.records[0].updated_at_epoch, Some(424_242));
    assert_eq!(described.records[0].activity_cursor, "sentinel-cursor");
}

#[tokio::test]
async fn an_orchestrator_cursor_gates_unchanged_children_and_advances_on_child_growth() {
    let home = tempfile::TempDir::new().unwrap();
    let parent = write_claude_session(home.path(), "orchestrator");
    let child_dir = parent
        .parent()
        .unwrap()
        .join("orchestrator")
        .join("subagents");
    std::fs::create_dir_all(&child_dir).unwrap();
    let child = child_dir.join("agent-child.jsonl");
    std::fs::write(
        &child,
        r#"{"type":"assistant","timestamp":"2026-08-01T10:02:00Z"}
"#,
    )
    .unwrap();
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();

    let first = describe_with_states(
        vec![log(AgentKind::Claude, parent.clone(), 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(first.records[0].subagent_count, 1);
    let first_epoch = first.records[0].updated_at_epoch.unwrap();
    store
        .upsert_sessions(&first.records, &agents::evidence_cohort())
        .unwrap();

    // An mtime-only parent touch with an unchanged parent+child cursor is
    // served from the cached semantic event without reading either tail.
    let gated = describe_with_states(
        vec![log(AgentKind::Claude, parent.clone(), 1_900_000_000)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    assert_eq!(gated.records[0].updated_at_epoch, Some(first_epoch));

    // Appending genuine child work changes the aggregate cursor and
    // promotes the parent to the child's semantic event time.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&child)
        .unwrap()
        .write_all(
            br#"{"type":"assistant","timestamp":"2026-08-01T10:03:00Z"}
"#,
        )
        .unwrap();
    let advanced = describe_with_states(
        vec![log(AgentKind::Claude, parent, 1_900_000_001)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    let expected = time::OffsetDateTime::parse(
        "2026-08-01T10:03:00Z",
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap()
    .unix_timestamp();
    assert_eq!(advanced.records[0].updated_at_epoch, Some(expected));
    assert!(advanced.records[0].updated_at_epoch.unwrap() > first_epoch);
}

#[tokio::test]
async fn legacy_claude_cursor_refreshes_equal_size_worker_once() {
    let home = tempfile::tempdir().unwrap();
    let (home, parent) = tokio::task::spawn_blocking(move || {
        let parent = write_claude_session(home.path(), "legacy");
        (home, parent)
    })
    .await
    .unwrap();
    let dir = parent.parent().unwrap().join("legacy/subagents");
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let child = dir.join("agent-one.jsonl");
    let event = "{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:09:00Z\"}\n";
    tokio::fs::write(&child, event).await.unwrap();
    let source = log(AgentKind::Claude, parent.clone(), 100);
    let DescribeOutcome::Session(mut previous) =
        describe_one(source.clone(), home.path(), None).await
    else {
        panic!("missing parent");
    };
    let sizes = activity_cursor(
        &parent,
        tokio::fs::metadata(&parent).await.unwrap().len(),
        &[(child.clone(), Some(event.len() as u64))],
    );
    previous.activity_cursor = serde_json::to_string(&(sizes, [(&child, "missing")])).unwrap();
    let old_epoch = previous.updated_at_epoch.unwrap();
    tokio::fs::write(&child, event.replace("10:09", "10:05"))
        .await
        .unwrap();
    assert!(
        reuse_unchanged_record(&source, Some(&previous), None, None)
            .await
            .is_none()
    );
    let DescribeOutcome::Session(refreshed) = describe_one_with_activity(
        source.clone(),
        home.path(),
        None,
        Some(*previous),
        None,
        None,
        None,
    )
    .await
    else {
        panic!("missing refreshed parent");
    };
    assert_eq!(refreshed.updated_at_epoch, Some(old_epoch - 240));
    assert!(
        reuse_unchanged_record(&source, Some(&refreshed), None, None)
            .await
            .is_some()
    );
}

#[tokio::test]
async fn claude_cursor_tracks_a_child_that_disappears_after_listing() {
    let home = tempfile::tempdir().unwrap();
    let parent = home.path().join("parent.jsonl");
    let children = [home.path().join("agent-one.jsonl")];
    let cursor = || source_activity_cursor(AgentKind::Claude, &parent, 100, &children);
    let missing = cursor().await.unwrap();
    assert_eq!(cursor().await, Some(missing.clone()));
    tokio::fs::write(&children[0], "").await.unwrap();
    assert_ne!(cursor().await.unwrap(), missing);
}

#[tokio::test]
async fn pi_and_codex_cursors_detect_replaced_workers_with_matching_size_and_mtime() {
    let home = tempfile::tempdir().unwrap();
    let parent = home.path().join("parent.jsonl");
    let child = home.path().join("child.jsonl");
    for agent in [AgentKind::Pi, AgentKind::Codex] {
        let cursor = || source_activity_cursor(agent, &parent, 42, std::slice::from_ref(&child));
        std::fs::write(&child, "old").unwrap();
        let before = cursor().await.unwrap();
        assert_eq!(cursor().await.as_ref(), Some(&before));
        let replacement = home.path().join("new");
        std::fs::write(&replacement, "new").unwrap();
        let modified = std::fs::metadata(&child).unwrap().modified().unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(modified)
            .unwrap();
        std::fs::remove_file(&child).unwrap();
        std::fs::rename(replacement, &child).unwrap();
        assert_ne!(cursor().await.unwrap(), before);
        std::fs::remove_file(&child).unwrap();
        assert!(cursor().await.is_none());
    }
}

#[tokio::test]
async fn wsl_parent_growth_keeps_activity_outside_the_preview_and_tail() {
    use antiburn_local::discovery::FingerprintInputs;
    let home = tempfile::tempdir().unwrap();
    let parent = write_claude_session(home.path(), "wsl-growth");
    let source = SessionLog {
        environment: DiscoveryEnvironment::Wsl {
            distribution: "SyntheticLinux".into(),
            user: "avery".into(),
        },
        ..log(AgentKind::Claude, parent.clone(), 1)
    };
    let mut read = scan_read(&source).await.unwrap();
    let mut previous = record("claude-code", "wsl-growth", Some(200));
    previous.activity_source = "event".into();
    previous.subagent_count = 1;
    previous.source_fingerprint = Some(
        FingerprintInputs {
            stat: read.source.stat.take().unwrap(),
            head_hash: read.source.head_hash,
        }
        .fingerprint(),
    );
    std::fs::OpenOptions::new()
        .append(true)
        .open(&parent)
        .unwrap()
        .write_all(&vec![b' '; 300_000])
        .unwrap();
    let grown = scan_read(&source).await.unwrap();
    read.source.stat = grown.source.stat;
    read.source.content = Some("{}".into());
    read.activity = None;
    let (at, kind, _) = semantic_activity_for_log(&source, Some(&previous), &[], Some(&read)).await;
    assert_eq!((at, kind.as_str()), (Some(200), "event"));
}

#[tokio::test]
async fn oversized_parent_uses_current_events_and_retries_if_the_date_disappears() {
    let home = tempfile::tempdir().unwrap();
    let path = write_claude_session(home.path(), "large");
    let source = log(AgentKind::Claude, path.clone(), 1);
    let file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
    let mut previous = record(
        "claude-code",
        "large",
        scan_read(&source).await.unwrap().activity,
    );
    previous.activity_source = "event".into();
    let saved = previous.updated_at_epoch.unwrap();
    file.set_len(64 * 1024 * 1024).unwrap();
    let read = scan_read(&source).await.unwrap();
    let (at, kind, cursor) =
        semantic_activity_for_log(&source, Some(&previous), &[], Some(&read)).await;
    assert_eq!(at, Some(saved));
    assert_eq!(kind, "event");
    assert_eq!(cursor, activity_cursor(&path, 64 * 1024 * 1024, &[]));

    previous.updated_at_epoch = Some(saved + 60);
    let (at, kind, cursor) =
        semantic_activity_for_log(&source, Some(&previous), &[], Some(&read)).await;
    assert_eq!((at, kind.as_str()), (None, "unknown"));
    assert_eq!(cursor, format!("retry-activity:{}", saved + 60));

    previous.activity_cursor = cursor;
    previous.activity_source = kind;
    previous.updated_at_epoch = at;
    writeln!(
        std::fs::OpenOptions::new()
            .append(true)
            .open(&path)
            .unwrap(),
        "\n{{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:02:00Z\"}}"
    )
    .unwrap();
    file.set_len(65 * 1024 * 1024).unwrap();
    let read = scan_read(&source).await.unwrap();
    let (at, kind, _) = semantic_activity_for_log(&source, Some(&previous), &[], Some(&read)).await;
    assert_eq!((at, kind.as_str()), (Some(saved + 60), "event"));
}

#[tokio::test]
async fn recovery_spends_the_budget_only_after_complete_preview_lines() {
    let home = tempfile::tempdir().unwrap();
    let path = home.path().join("large.jsonl");
    let mut file = std::fs::File::create(&path).unwrap();
    let event = r#"{"type":"assistant","timestamp":"2026-08-01T10:02:00Z"}"#;
    let epoch = scanner::max_activity_event_epoch(event, AgentKind::Claude).unwrap();
    file.write_all(&vec![b' '; 16 * 1024 * 1024 - 10]).unwrap();
    writeln!(file, "\n{event}").unwrap();
    file.set_len(33 * 1024 * 1024).unwrap();
    drop(file);
    let source = log(AgentKind::Claude, path, 1);
    let mut previous = record("claude-code", "large", Some(epoch - 60));
    previous.activity_source = "event".into();
    let read = scan_read(&source).await.unwrap();
    assert_eq!(read.activity, None);
    let (at, kind, _) = semantic_activity_for_log(&source, Some(&previous), &[], Some(&read)).await;
    assert_eq!((at, kind.as_str()), (Some(epoch), "event"));
}

#[tokio::test]
async fn oversized_worker_recovery_leaves_activity_unknown_and_retries() {
    let home = tempfile::tempdir().unwrap();
    let parent = home.path().join("parent.jsonl");
    std::fs::write(&parent, "{}\n").unwrap();
    let source = log(AgentKind::Claude, parent, 1);
    let workers = [home.path().join("worker.jsonl")];
    std::fs::File::create(&workers[0])
        .unwrap()
        .set_len(33 * 1024 * 1024)
        .unwrap();
    let mut previous = record("claude-code", "family", Some(200));
    previous.activity_source = "event".into();
    previous.subagent_count = 1;
    let append = |time| {
        writeln!(
            std::fs::OpenOptions::new()
                .append(true)
                .open(&workers[0])
                .unwrap(),
            "\n{{\"type\":\"assistant\",\"timestamp\":{time}}}"
        )
        .unwrap();
    };
    append(200);
    let (at, kind, cursor) =
        semantic_activity_for_log(&source, Some(&previous), &workers, None).await;
    assert_eq!(at, None);
    assert_eq!(kind, "unknown");
    assert_eq!(cursor, "retry-activity:200");
    previous.activity_source = kind;
    previous.updated_at_epoch = at;
    previous.activity_cursor = cursor;
    let retry = semantic_activity_for_log(&source, Some(&previous), &workers, None).await;
    assert_eq!(
        retry,
        (None, "unknown".into(), previous.activity_cursor.clone())
    );
    append(300);
    let (at, kind, cursor) =
        semantic_activity_for_log(&source, Some(&previous), &workers, None).await;
    assert!(at.is_some());
    assert_eq!(kind, "event");
    assert!(!cursor.is_empty());
}

#[tokio::test]
async fn legacy_codex_family_recovers_current_activity_between_preview_and_tail() {
    use std::io::Write;
    let home = tempfile::tempdir().unwrap();
    let child = home.path().join("worker.jsonl");
    let event = r#"{"type":"event_msg","timestamp":"2026-08-01T10:02:00Z","payload":{"type":"agent_message"}}"#;
    let epoch = scanner::max_activity_event_epoch(event, AgentKind::Codex).unwrap();
    let mut file = std::fs::File::create(&child).unwrap();
    let padding = "x".repeat(300_000);
    for _ in 0..56 {
        writeln!(file, "{{\"type\":\"metadata\",\"data\":\"{padding}\"}}").unwrap();
    }
    writeln!(file, "{event}").unwrap();
    writeln!(file, "{{\"type\":\"metadata\",\"data\":\"{padding}\"}}").unwrap();
    drop(file);
    let other = home.path().join("other.jsonl");
    std::fs::write(&other, "{}\n").unwrap();
    let mut previous = record("codex", "family", Some(epoch - 1));
    previous.subagent_count = 2;
    assert_eq!(
        source_read::recover_family_activity(
            None,
            &[(&other, Some(epoch - 1)), (&child, None)],
            AgentKind::Codex,
            &previous,
            None,
            Some(epoch - 1),
            "",
        )
        .await,
        Ok(Some(epoch))
    );
    for (parent, worker) in [(&other, &child), (&child, &other)] {
        let source = log(AgentKind::Codex, parent.clone(), 1);
        let read = scan_read(&source).await.unwrap();
        let mut previous = record("codex", "family", Some(epoch));
        previous.activity_source = "event".into();
        previous.subagent_count = 1;
        previous.activity_cursor = activity_cursor(
            parent,
            std::fs::metadata(parent).unwrap().len(),
            &[(
                worker.clone(),
                Some(std::fs::metadata(worker).unwrap().len()),
            )],
        );
        for cached in [epoch, epoch + 1] {
            previous.updated_at_epoch = Some(cached);
            let (at, _, _) = semantic_activity_for_log(
                &source,
                Some(&previous),
                std::slice::from_ref(worker),
                Some(&read),
            )
            .await;
            assert_eq!(at, Some(epoch));
        }
    }
}

#[tokio::test]
async fn claude_cursor_detects_equal_size_child_replacement_rename_and_removal() {
    let home = tempfile::tempdir().unwrap();
    let parent = write_claude_session(home.path(), "tracked");
    let dir = parent.parent().unwrap().join("tracked/subagents");
    std::fs::create_dir_all(&dir).unwrap();
    let child = dir.join("agent-one.jsonl");
    std::fs::write(&child, "{\"type\":\"user\",\"timestamp\":100}\n").unwrap();
    let source = log(AgentKind::Claude, parent, 100);
    let DescribeOutcome::Session(first) = describe_one(source.clone(), home.path(), None).await
    else {
        panic!("missing parent");
    };
    let original = first.activity_cursor.clone();
    assert_eq!(
        stat_activity_cursor(&source, &first, None).await,
        Some(original.clone())
    );
    let replacement = home.path().join("replacement");
    std::fs::write(&replacement, "{\"type\":\"user\",\"timestamp\":200}\n").unwrap();
    let modified = std::fs::metadata(&child).unwrap().modified().unwrap();
    std::fs::File::options()
        .write(true)
        .open(&replacement)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    std::fs::remove_file(&child).unwrap();
    std::fs::rename(replacement, &child).unwrap();
    let replaced = stat_activity_cursor(&source, &first, None).await.unwrap();
    assert_ne!(original, replaced);
    let renamed = dir.join("agent-two.jsonl");
    std::fs::rename(&child, &renamed).unwrap();
    let moved = stat_activity_cursor(&source, &first, None).await.unwrap();
    assert_ne!(replaced, moved);
    std::fs::remove_file(renamed).unwrap();
    assert_ne!(
        stat_activity_cursor(&source, &first, None).await.unwrap(),
        moved
    );
}

#[tokio::test]
async fn claude_sidecar_changes_bypass_the_unchanged_source_gate() {
    let home = tempfile::TempDir::new().unwrap();
    let parent = write_claude_session(home.path(), "sidecar-source");
    let child_dir = parent.parent().unwrap().join("sidecar-source/subagents");
    std::fs::create_dir_all(&child_dir).unwrap();
    let child = child_dir.join("agent-child.jsonl");
    std::fs::write(&child, "{}\n").unwrap();
    let sidecar = child.with_extension("meta.json");
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();
    let log = log(AgentKind::Claude, parent.clone(), 1_800_000_000);
    let first = describe_with_states(
        vec![log.clone()],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    let mut previous = first.records[0].clone();
    for content in [
        Some(r#"{"toolUseId":"call-a"}"#),
        Some(r#"{"toolUseId":"call-b"}"#),
        None,
    ] {
        store
            .upsert_sessions(std::slice::from_ref(&previous), &agents::evidence_cohort())
            .unwrap();
        assert!(
            reuse_unchanged_record(&log, Some(&previous), None, None)
                .await
                .is_some()
        );
        match content {
            Some(content) => std::fs::write(&sidecar, content).unwrap(),
            None => std::fs::remove_file(&sidecar).unwrap(),
        }
        assert!(
            reuse_unchanged_record(&log, Some(&previous), None, None)
                .await
                .is_none()
        );
        let next = describe_with_states(
            vec![log.clone()],
            home.path(),
            &HashSet::new(),
            &store.session_records().unwrap(),
        )
        .await;
        assert_ne!(previous.activity_cursor, next.records[0].activity_cursor);
        assert_eq!(
            previous.source_fingerprint,
            next.records[0].source_fingerprint
        );
        assert_eq!(previous.updated_at_epoch, next.records[0].updated_at_epoch);
        previous = next.records[0].clone();
    }
}

/// A synthetic Claude sidechain transcript: `agentId` on every record and
/// `isSidechain: true`, written beside top-level sessions the way current
/// agent versions do.
fn write_claude_sidechain(home: &std::path::Path, agent_id: &str) -> std::path::PathBuf {
    let project = home
        .join(".claude")
        .join("projects")
        .join("-home-avery-code-widgets");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("agent-{agent_id}.jsonl"));
    std::fs::write(
        &path,
        format!(
            concat!(
                r#"{{"type":"user","isSidechain":true,"agentId":"{id}","#,
                r#""sessionId":"{id}","cwd":"/home/avery/code/widgets","#,
                r#""timestamp":"2026-08-01T10:00:00Z","#,
                r#""message":{{"role":"user","content":"subtask"}}}}"#,
                "\n",
            ),
            id = agent_id
        ),
    )
    .unwrap();
    path
}

#[tokio::test]
async fn a_sidechain_transcript_is_rejected_not_listed() {
    let home = tempfile::TempDir::new().unwrap();
    let parent = write_claude_session(home.path(), "11111111-2222-3333-4444-555555555555");
    let sidechain = write_claude_sidechain(home.path(), "aaaa-1111");

    let described = describe(
        vec![
            log(AgentKind::Claude, parent, 1_800_000_000),
            log(AgentKind::Claude, sidechain, 1_800_000_050),
        ],
        home.path(),
        &HashSet::new(),
    )
    .await;

    assert_eq!(described.records.len(), 1, "only the parent is listable");
    assert_eq!(described.rejected.len(), 1);
    assert_eq!(described.rejected[0].session_id, "aaaa-1111");
    assert_eq!(
        described.gate.subagent, 1,
        "a rejected sub-agent is a companion, not a dropped session"
    );
}

#[test]
fn a_codex_fork_ignores_replayed_subagent_metadata() {
    let transcript = concat!(
        r#"{"type":"session_meta","payload":{"id":"fork","source":"cli","forked_from_id":"parent"}}"#,
        "\n",
        r#"{"type":"session_meta","payload":{"id":"parent","source":{"subagent":"review"}}}"#,
        "\n",
    );
    let rollout = log(
        AgentKind::Codex,
        PathBuf::from("/synthetic/rollout-fork.jsonl"),
        1_800_000_000,
    );

    assert!(!is_subagent_transcript(&rollout, "fork", Some(transcript)));
}

#[tokio::test]
async fn a_codex_subagent_thread_is_rejected_not_listed() {
    let home = tempfile::TempDir::new().unwrap();
    let day = home.path().join(".codex/sessions/2026/08/01");
    std::fs::create_dir_all(&day).unwrap();
    let path = day.join("rollout-2026-08-01T10-00-00-child-1.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"timestamp":"2026-08-01T10:00:00Z","type":"session_meta","#,
            r#""payload":{"id":"child-1","cwd":"/home/avery/code/gadgets","#,
            r#""parent_thread_id":"parent-9","thread_source":"subagent"}}"#,
            "\n",
        ),
    )
    .unwrap();

    let described = describe(
        vec![log(AgentKind::Codex, path, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
    )
    .await;

    assert!(described.records.is_empty());
    assert_eq!(described.rejected.len(), 1);
    assert_eq!(described.rejected[0].session_id, "child-1");
    assert_eq!(described.gate.subagent, 1);
}

#[tokio::test]
async fn a_rejected_transcript_evicts_its_stale_row_from_the_store() {
    let home = tempfile::TempDir::new().unwrap();
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();
    // An earlier, ungated version of the app indexed the sidechain.
    store
        .upsert_sessions(
            &[record("claude-code", "aaaa-1111", Some(1_800_000_000))],
            &agents::evidence_cohort(),
        )
        .unwrap();
    assert_eq!(store.recent_sessions(0, 10).unwrap().len(), 1);

    let sidechain = write_claude_sidechain(home.path(), "aaaa-1111");
    let described = describe(
        vec![log(AgentKind::Claude, sidechain, 1_800_000_050)],
        home.path(),
        &HashSet::new(),
    )
    .await;
    for key in &described.rejected {
        store.delete_session(key).unwrap();
    }

    assert!(store.recent_sessions(0, 10).unwrap().is_empty());
}

/// A transcript whose first user message is an injected harness block:
/// the title must come from the first thing the reader actually typed.
#[tokio::test]
async fn an_injected_context_block_never_becomes_the_title() {
    let home = tempfile::TempDir::new().unwrap();
    let project = home
        .path()
        .join(".claude")
        .join("projects")
        .join("-home-avery-code-widgets");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("cccc-dddd.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"sessionId":"cccc-dddd","cwd":"/home/avery/code/widgets","type":"user","#,
            r#""timestamp":"2026-08-01T10:00:00Z","message":{"role":"user","#,
            r#""content":"<recommended_plugins> Here is a list of plugins that are recommended."}}"#,
            "\n",
            r#"{"type":"user","timestamp":"2026-08-01T10:00:10Z","#,
            r#""message":{"role":"user","content":"Fix the tray popover anchoring"}}"#,
            "\n",
        ),
    )
    .unwrap();

    let described = describe(
        vec![log(AgentKind::Claude, path, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
    )
    .await;

    assert_eq!(described.records.len(), 1);
    assert_eq!(
        described.records[0].title.as_deref(),
        Some("Fix the tray popover anchoring")
    );
}

/// A transcript that is nothing but injected context gets no title at all
/// — the row falls back to its path label rather than showing harness
/// text as if the reader wrote it.
#[tokio::test]
async fn a_transcript_with_only_injected_context_gets_no_title() {
    assert_eq!(
        sanitized_title(
            Some("<recommended_plugins> Here is a list".to_string()),
            &AgentKind::Claude,
            Some(concat!(
                r#"{"type":"user","message":{"role":"user","content":"<system-reminder>x</system-reminder>"}}"#,
                "\n",
            )),
        ),
        None
    );
    // Non-injected titles pass through untouched.
    assert_eq!(
        sanitized_title(Some("Fix the bug".to_string()), &AgentKind::Claude, None),
        Some("Fix the bug".to_string())
    );
    // "Caveat:" is the harness's resumed-session preamble, not the reader.
    assert_eq!(
        sanitized_title(
            Some("Caveat: the messages below were generated".to_string()),
            &AgentKind::Claude,
            None
        ),
        None
    );

    let home = tempfile::TempDir::new().unwrap();
    let project = home
        .path()
        .join(".claude/projects/-home-avery-code-widgets");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join("only-context.jsonl");
    std::fs::write(
        &path,
        concat!(
            r#"{"sessionId":"only-context","cwd":"/home/avery/code/widgets","type":"user","message":{"role":"user","content":"<recommended_plugins> list"}}"#,
            "\n",
        ),
    )
    .unwrap();
    let described = describe(
        vec![log(AgentKind::Claude, path, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
    )
    .await;
    assert_eq!(described.records.len(), 1);
    assert_eq!(described.records[0].title, None);
    assert_eq!(described.records[0].title_source, None);
}

#[tokio::test]
async fn a_transcript_with_no_embedded_id_falls_back_to_its_filename() {
    let home = tempfile::TempDir::new().unwrap();
    let path = home.path().join("orphan-session.jsonl");
    std::fs::write(&path, "not json at all\n").unwrap();

    let records = describe(
        vec![log(AgentKind::Pi, path, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
    )
    .await;
    assert_eq!(records.records.len(), 1);
    assert_eq!(records.records[0].key.session_id, "orphan-session");
}

pub(super) fn record(agent: &str, session_id: &str, updated_at: Option<i64>) -> SessionRecord {
    SessionRecord {
        key: SessionKey::new("native", agent, session_id),
        source_kind: "file".into(),
        source_label: format!("/tmp/{session_id}.jsonl"),
        wsl_distro: None,
        title: None,
        title_source: None,
        cwd: None,
        recorded_cwd: Some(String::new()),
        project_root: None,
        surface: "cli".into(),
        updated_at_epoch: updated_at,
        activity_cursor: String::new(),
        activity_source: "mtime".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: None,
    }
}

fn admission_log(record: &SessionRecord) -> SessionLog {
    SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::File(record.source_label.clone().into()),
        updated_at: record.updated_at_epoch,
        environment: DiscoveryEnvironment::Native,
    }
}

#[tokio::test]
async fn initial_duplicate_database_sources_choose_the_same_physical_source_in_any_order() {
    let make_log = |path: &str| SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: path.into(),
            session_id: "same-session".into(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at: Some(1_000),
        environment: DiscoveryEnvironment::Native,
    };
    let first = make_log("/first/opencode.db");
    let second = make_log("/second/opencode.db");
    assert_eq!(first.source_label(), second.source_label());
    let previous = std::collections::HashMap::new();
    let mut forward = prepare_description_logs(vec![first.clone(), second.clone()], &previous)
        .await
        .unwrap();
    let mut reverse = prepare_description_logs(vec![second, first], &previous)
        .await
        .unwrap();
    deduplicate_session_sources(&mut forward);
    deduplicate_session_sources(&mut reverse);
    assert_eq!(forward.len(), 1);
    assert_eq!(reverse.len(), 1);
    assert_eq!(
        physical_source(&forward[0].log),
        physical_source(&reverse[0].log)
    );
    assert!(physical_source(&forward[0].log).contains("/first/opencode.db"));
}

#[test]
fn inline_admission_guard_uses_the_parsed_session_identity() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let log = SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::Inline {
            label: "claude-fork-job:child".into(),
            content: r#"{"sessionId":"child","type":"user","cwd":"/repo","message":{"role":"user","content":"Check the build"}}"#.into(),
            source_format: None,
        },
        updated_at: Some(1_000),
        environment: DiscoveryEnvironment::Native,
    };
    let mut row = record(AgentKind::Claude.slug(), "child", Some(1_000));
    row.source_kind = "inline".into();
    row.source_label = log.source_label();
    let guard = session_write_guard(
        &store,
        &log,
        &row.key,
        store.capture_destructive_write_epoch(),
    )
    .unwrap();
    assert!(matches!(
        store.upsert_session_if_current(&guard, &row, &[]).unwrap(),
        SessionCommitOutcome::Upserted(_)
    ));
    assert_eq!(
        store
            .session_records_for_session_keys(&[row.key])
            .unwrap()
            .len(),
        1
    );
}

#[tokio::test]
async fn description_dispatch_serializes_parsed_identity_across_source_labels() {
    let home = tempfile::tempdir().unwrap();
    let make_log = |label: &str, id: &str| SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::Inline {
            label: label.into(),
            content: format!(r#"{{"sessionId":"{id}","type":"user","cwd":"/repo"}}"#),
            source_format: None,
        },
        updated_at: Some(1_000),
        environment: DiscoveryEnvironment::Native,
    };
    let mut set = JoinSet::new();
    let mut in_flight = std::collections::HashMap::new();
    let previous = std::collections::HashMap::new();
    let mut pending = prepare_description_logs(
        vec![
            make_log("first-source", "same"),
            make_log("second-source", "same"),
            make_log("third-source", "other"),
        ],
        &previous,
    )
    .await
    .unwrap();
    let precomputed = std::collections::HashMap::new();
    let context = DescriptionQueueContext {
        home: home.path(),
        previous_records: &previous,
        precomputed: &precomputed,
        concurrency: 3,
    };
    spawn_pending_descriptions(&mut set, &mut in_flight, &mut pending, &context, None);
    assert_eq!(set.len(), 2);
    assert_eq!(pending.len(), 1);
    assert_eq!(pending[0].log.source_label(), "second-source");
    assert_eq!(in_flight.len(), 2);
    while let Some(result) = set.join_next().await {
        let (key, _, _, _) = result.unwrap();
        in_flight.remove(&key);
    }
    spawn_pending_descriptions(&mut set, &mut in_flight, &mut pending, &context, None);
    assert_eq!(set.len(), 1);
    assert!(pending.is_empty());
    set.join_next().await.unwrap().unwrap();
}

#[test]
fn physical_database_rebind_rejects_an_attempt_from_the_old_database() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let make_log = |path: &str| SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: path.into(),
            session_id: "rebound-session".into(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at: Some(1_000),
        environment: DiscoveryEnvironment::Native,
    };
    let first = make_log("/first/opencode.db");
    let second = make_log("/second/opencode.db");
    let epoch = store.capture_destructive_write_epoch();
    let mut row = record(AgentKind::OpenCode.slug(), "rebound-session", Some(1_000));
    let old = session_write_guard(&store, &first, &row.key, epoch).unwrap();
    let current = session_write_guard(&store, &second, &row.key, epoch).unwrap();
    row.source_kind = "providerDb".into();
    row.source_label = second.source_label();
    assert!(matches!(
        store
            .upsert_session_if_current(&current, &row, &[])
            .unwrap(),
        SessionCommitOutcome::Upserted(_)
    ));
    row.title = Some("stale first database".into());
    assert!(matches!(
        store.upsert_session_if_current(&old, &row, &[]).unwrap(),
        SessionCommitOutcome::Rejected(_)
    ));
    assert_eq!(
        store.session_records_for_session_keys(&[row.key]).unwrap()[0].title,
        None
    );
}

#[test]
fn opencode_format_change_fences_an_attempt_bound_to_v1() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let make_log = |source_format| SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: "/same/opencode.db".into(),
            session_id: "format-switch".into(),
            source_format: Some(source_format),
        },
        updated_at: Some(1_000),
        environment: DiscoveryEnvironment::Native,
    };
    let v1 = make_log(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1);
    let v2 = make_log(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV2);
    let epoch = store.capture_destructive_write_epoch();
    let mut row = record(AgentKind::OpenCode.slug(), "format-switch", Some(1_000));
    let old = session_write_guard(&store, &v1, &row.key, epoch).unwrap();
    let current = session_write_guard(&store, &v2, &row.key, epoch).unwrap();

    row.source_kind = "providerDb".into();
    row.source_label = v2.source_label();
    assert!(matches!(
        store
            .upsert_session_if_current(&current, &row, &[])
            .unwrap(),
        SessionCommitOutcome::Upserted(_)
    ));
    row.title = Some("stale V1 source".into());
    assert!(matches!(
        store.upsert_session_if_current(&old, &row, &[]).unwrap(),
        SessionCommitOutcome::Rejected(_)
    ));
    assert_eq!(
        store.session_records_for_session_keys(&[row.key]).unwrap()[0].title,
        None
    );
}

#[tokio::test]
async fn describe_loop_waits_for_a_probe_after_descriptions_drain() {
    let descriptions = tokio::task::JoinSet::<()>::new();
    let mut probes = tokio::task::JoinSet::<()>::new();
    let (release, wait) = tokio::sync::oneshot::channel();
    probes.spawn(async move {
        let _ = wait.await;
    });
    let pending = Vec::new();

    assert!(describe_loop_has_work(&descriptions, &pending, &probes));
    release.send(()).unwrap();
    probes.join_next().await.unwrap().unwrap();
    assert!(!describe_loop_has_work(&descriptions, &pending, &probes));
}

#[test]
fn a_fresh_indexed_title_updates_a_cached_record() {
    let mut cached = record("codex", "cached-title", Some(1_000));
    cached.title = Some("The first message".into());
    cached.title_source = Some("firstMessage".into());

    let changed = apply_indexed_title(
        &mut cached,
        &AgentKind::Codex,
        ResolvedTitle::new("Review scan freshness", TitleSource::AiGenerated),
    );

    assert!(changed);
    assert_eq!(cached.title.as_deref(), Some("Review scan freshness"));
    assert_eq!(cached.title_source.as_deref(), Some("aiGenerated"));
}

#[test]
fn an_equal_indexed_title_keeps_a_cached_record_unchanged() {
    let mut cached = record("codex", "steady-title", Some(1_000));
    cached.title = Some("Review scan freshness".into());
    cached.title_source = Some("aiGenerated".into());

    let changed = apply_indexed_title(
        &mut cached,
        &AgentKind::Codex,
        ResolvedTitle::new("Review scan freshness", TitleSource::AiGenerated),
    );

    assert!(!changed);
}

#[test]
fn per_agent_totals_count_sessions_and_keep_the_newest_activity() {
    let records = vec![
        record("claude-code", "a", Some(1_000)),
        record("claude-code", "b", Some(3_000)),
        record("codex", "c", Some(2_000)),
        record("codex", "d", None),
    ];
    let totals = per_agent_totals(&records);
    assert_eq!(
        totals,
        vec![
            ("claude-code".to_string(), 2, Some(3_000)),
            ("codex".to_string(), 2, Some(2_000)),
        ]
    );
}

#[test]
fn a_pass_with_nothing_discovered_reports_no_agents() {
    assert!(per_agent_totals(&[]).is_empty());
}

/// `apply_admitted_agent_counts` is the fix for the bug where the Agents
/// step's icon row (discovery's candidate-file count) disagreed with its
/// Coding agents list (a stale `scan_state` total): both must end up reading
/// the same, read-stage-admitted number. Discovery found more candidate
/// files for `claude-code` than the read stage admits here (one was a
/// sub-agent transcript or a gate rejection), and `codex` had candidates but
/// no admitted session at all.
#[test]
fn apply_admitted_agent_counts_replaces_the_candidate_count_with_what_the_read_stage_admits() {
    let mut found_by_agent = vec![
        AgentFoundCount {
            agent: "claude-code".to_string(),
            sessions: 5,
            done: true,
        },
        AgentFoundCount {
            agent: "codex".to_string(),
            sessions: 2,
            done: true,
        },
    ];
    let records = vec![
        record("claude-code", "a", Some(1_000)),
        record("claude-code", "b", Some(2_000)),
        record("claude-code", "c", Some(3_000)),
    ];

    apply_admitted_agent_counts(&mut found_by_agent, &per_agent_totals(&records));

    assert_eq!(found_by_agent[0].agent, "claude-code");
    assert_eq!(
        found_by_agent[0].sessions, 3,
        "the admitted count, not discovery's 5"
    );
    assert!(found_by_agent[0].done);
    assert_eq!(found_by_agent[1].agent, "codex");
    assert_eq!(
        found_by_agent[1].sessions, 0,
        "no admitted session for this agent"
    );
    assert!(found_by_agent[1].done);
}

#[test]
fn apply_admitted_agent_counts_zeroes_every_entry_when_nothing_was_admitted() {
    let mut found_by_agent = vec![AgentFoundCount {
        agent: "cursor".to_string(),
        sessions: 4,
        done: true,
    }];

    apply_admitted_agent_counts(&mut found_by_agent, &[]);

    assert_eq!(found_by_agent[0].sessions, 0);
    assert!(found_by_agent[0].done);
}

/// A scoped pass counts only its named agents, not the whole install, so its
/// count is not comparable to a full pass's count. Only a full pass may
/// report to analytics, on success or on failure.
#[test]
fn only_a_full_pass_reports_a_scan_outcome() {
    let scoped = PassScope::Agents(std::collections::BTreeSet::from([AgentKind::Claude]));

    assert_eq!(
        scan_report(&PassScope::Full, Some(1_000)),
        Some(Some(1_000))
    );
    assert_eq!(scan_report(&PassScope::Full, None), Some(None));
    assert_eq!(scan_report(&scoped, Some(3)), None, "a scoped success");
    assert_eq!(scan_report(&scoped, None), None, "a scoped failure");
}

#[test]
fn source_kinds_are_stable_wire_strings() {
    assert_eq!(
        source_kind(&SessionSource::File("/tmp/x.jsonl".into())),
        "file"
    );
    assert_eq!(
        source_kind(&SessionSource::Inline {
            label: "opencode:x".into(),
            content: String::new(),
            source_format: None,
        }),
        "inline"
    );
    assert_eq!(
        source_kind(&SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: "/tmp/opencode.db".into(),
            session_id: "x".into(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        }),
        "providerDb"
    );
}

#[test]
fn a_provider_database_session_recovers_its_id_from_the_source() {
    let log = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: SessionSource::ProviderDb {
            agent: AgentKind::OpenCode,
            db_path: "/tmp/opencode.db".into(),
            session_id: "ses_123".into(),
            source_format: Some(antiburn_local::analysis::SourceFormat::OpenCodeSqliteV1),
        },
        updated_at: Some(1_000),
        environment: Default::default(),
    };
    assert_eq!(recovered_id(&log).as_deref(), Some("ses_123"));
}

#[test]
fn a_file_session_falls_back_to_its_filename_stem() {
    let log = SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::File("/home/avery/.claude/projects/demo/abc-123.jsonl".into()),
        updated_at: Some(1_000),
        environment: Default::default(),
    };
    assert_eq!(recovered_id(&log).as_deref(), Some("abc-123"));
}

#[test]
fn a_codex_rollout_recovers_its_canonical_uuid_before_title_prefetch() {
    let session_id = "01a01251-9875-7121-ac24-0d99fd8ccbe1";
    let log = SessionLog {
        agent_type: AgentKind::Codex,
        source: SessionSource::File(
            format!(
                "/home/avery/.codex/sessions/2026/08/18/rollout-2026-08-18T10-42-12-{session_id}.jsonl"
            )
            .into(),
        ),
        updated_at: Some(1_000),
        environment: Default::default(),
    };

    assert_eq!(recovered_id(&log).as_deref(), Some(session_id));
}

#[test]
fn an_on_demand_pass_starts_without_the_scheduler_gate() {
    let controller = ScanController::default();
    assert!(on_demand_start(&controller));
    assert!(!on_demand_start(&controller));
    controller.running.store(false, Ordering::SeqCst);
    assert!(on_demand_start(&controller));
}

#[test]
fn a_fresh_controller_reports_a_clean_initial_status() {
    let controller = ScanController::default();

    let status = controller.status();
    assert!(!status.running);
    assert_eq!(status.sessions, 0);
    assert!(status.error.is_none());
    assert!(!status.cancelled);
}

#[tokio::test(start_paused = true)]
async fn a_second_request_before_the_scheduler_wakes_is_coalesced() {
    let controller = ScanController::default();
    controller.request(ScanTrigger::SettingsTransition);
    controller.request(ScanTrigger::FolderAccessGranted);

    {
        let pending = controller
            .pending_trigger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        assert!(
            matches!(pending.as_ref(), Some(ScanTrigger::SettingsTransition)),
            "the first trigger is kept, the second is dropped"
        );
    }

    // The two requests notify only once: this consumes that single permit...
    controller.kick.notified().await;
    // ...and a second wait finds nothing further queued.
    let second = tokio::time::timeout(Duration::from_millis(0), controller.kick.notified()).await;
    assert!(second.is_err(), "only one notify should have been queued");
}

/// A manual rescan coalesces like any other explicit trigger.
#[test]
fn a_manual_rescan_coalesces_like_any_other_trigger() {
    let controller = ScanController::default();
    controller.request(ScanTrigger::SettingsTransition);
    controller.request(ScanTrigger::ManualRescan);

    let pending = controller
        .pending_trigger
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        matches!(pending.as_ref(), Some(ScanTrigger::SettingsTransition)),
        "the first trigger is kept, the second is dropped, same as two automatic triggers"
    );
}

#[test]
fn a_second_automatic_request_is_still_coalesced() {
    let controller = ScanController::default();
    controller.request(ScanTrigger::Launch);
    controller.request(ScanTrigger::SettingsTransition);

    let pending = controller
        .pending_trigger
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    assert!(
        matches!(pending.as_ref(), Some(ScanTrigger::Launch)),
        "two automatic triggers coalesce to the first, as before"
    );
}

#[test]
fn source_refreshes_merge_separately_from_one_shot_triggers() {
    let controller = ScanController::default();
    controller.request_source_refresh(AgentKind::OpenCode);
    controller.request_source_refresh(AgentKind::Claude);
    assert_eq!(
        controller
            .source_refreshes()
            .take_due(tokio::time::Instant::now())
            .into_keys()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([AgentKind::OpenCode, AgentKind::Claude])
    );

    controller.request_source_refresh(AgentKind::OpenCode);
    controller.request(ScanTrigger::ManualRescan);
    assert!(matches!(
        controller.take_pending_trigger(),
        Some(ScanTrigger::ManualRescan)
    ));
    assert_eq!(
        controller
            .source_refreshes()
            .take_due(tokio::time::Instant::now())
            .into_keys()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([AgentKind::OpenCode]),
        "a pending full trigger cannot discard a source refresh"
    );
}

#[test]
fn a_source_refresh_waits_for_its_vendor_deadline() {
    let controller = ScanController::default();
    let now = tokio::time::Instant::now();
    controller.request_source_refresh(AgentKind::Claude);
    assert_eq!(
        controller
            .source_refreshes()
            .take_due(now)
            .into_keys()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([AgentKind::Claude])
    );
    controller
        .source_refreshes()
        .next_allowed
        .insert(AgentKind::Claude, now + TICK);
    for _ in 0..10 {
        controller.request_source_refresh(AgentKind::Claude);
    }
    controller.request_source_refresh(AgentKind::Codex);
    assert_eq!(
        controller
            .source_refreshes()
            .take_due(now)
            .into_keys()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([AgentKind::Codex])
    );
    assert_eq!(
        controller.source_refreshes().next_due(now),
        Some(now + TICK)
    );
    assert!(
        controller
            .source_refreshes()
            .take_due(now + TICK - Duration::from_secs(1))
            .is_empty()
    );
    assert_eq!(
        controller
            .source_refreshes()
            .take_due(now + TICK)
            .into_keys()
            .collect::<BTreeSet<_>>(),
        BTreeSet::from([AgentKind::Claude])
    );
    assert_eq!(controller.source_refreshes().next_due(now + TICK), None);
}

#[test]
fn incomplete_source_refresh_requeues_replay_keys_at_the_agent_deadline() {
    let now = tokio::time::Instant::now();
    let agent = AgentKind::Codex;
    let due = now + TICK;
    let key = SessionKey::new("native", agent.slug(), "deferred");
    let trigger = ScanTrigger::SourceRefresh {
        agents: vec![agent.slug()],
        project_deferral_replays: Arc::new(HashSet::from([key.clone()])),
    };
    let summary = || PassSummary {
        opencode: None,
        sessions: 0,
        list_changed: false,
        re_described: 0,
        superseded_project_deferrals: None,
    };
    for (outcome, cancelled, expected) in [
        (Err(anyhow::anyhow!("transient scan failure")), false, true),
        (Ok(summary()), true, true),
        (Ok(summary()), false, false),
    ] {
        let controller = ScanController::default();
        controller
            .source_refreshes()
            .next_allowed
            .insert(agent, due);
        assert!(!retry_project_deferrals_after_pass(
            &controller,
            &trigger,
            &outcome,
            cancelled,
        ));
        assert!(controller.take_pending_trigger().is_none());
        let mut queue = controller.source_refreshes();
        assert!(queue.take_due(now).is_empty());
        let expected_keys = if expected {
            BTreeMap::from([(agent, HashSet::from([key.clone()]))])
        } else {
            BTreeMap::new()
        };
        assert_eq!(queue.take_due(due), expected_keys, "cancelled={cancelled}");
    }
}

#[test]
fn source_refresh_runs_only_the_requested_agent_scope() {
    assert!(matches!(
        source_refresh_scope(&BTreeSet::from([AgentKind::OpenCode, AgentKind::Claude])),
        PassScope::Agents(agents)
            if agents == BTreeSet::from([AgentKind::OpenCode, AgentKind::Claude])
    ));
    assert!(matches!(
        source_refresh_scope(&BTreeSet::new()),
        PassScope::Agents(agents) if agents.is_empty()
    ));
}

#[test]
fn live_hints_only_repeat_dirty_paths_and_leave_overflow_for_reconciliation() {
    let controller = ScanController::default();
    let hint = |name: &str, overflowed| watch::WatchBurst {
        paths: vec![PathBuf::from(name)],
        events: 1,
        overflowed,
    };
    controller.push_burst(hint("a", false));
    controller.push_burst(hint("b", false));
    assert_eq!(controller.take_live_hints().unwrap().paths.len(), 2);
    assert!(controller.take_live_hints().is_none());
    assert!(controller.has_pending_burst());
    controller.push_burst(hint("b", false));
    controller.push_burst(hint("b", true));
    let snapshot = controller.peek_burst().unwrap();
    assert_eq!(snapshot.events, 4);
    assert_eq!(snapshot.paths.len(), 2);
    assert!(snapshot.overflowed);
    let next = controller.take_live_hints().unwrap();
    assert_eq!(next.paths, vec![PathBuf::from("b")]);
    assert_eq!(next.events, 2);
    let replay = controller.take_burst().unwrap();
    assert_eq!(replay.events, 4);
    assert!(replay.overflowed);
    assert_eq!(replay.paths.len(), 2);
    assert!(!controller.has_pending_burst());
    assert!(controller.take_live_hints().is_none());
}

#[test]
fn a_slow_scheduler_retains_one_bounded_merged_watcher_burst() {
    let controller = ScanController::default();
    for index in 0..10_000 {
        controller.push_burst(watch::WatchBurst {
            paths: vec![std::path::PathBuf::from(format!(
                "/tmp/{index:05}-{}",
                "x".repeat(1024)
            ))],
            events: 1,
            overflowed: false,
        });
    }

    let burst = controller
        .take_burst()
        .expect("one merged burst stays pending");
    assert!(controller.take_live_hints().is_none());
    assert_eq!(burst.events, 10_000);
    assert!(burst.overflowed);
    assert!(burst.paths.len() <= watch::MAX_BURST_PATHS);
    assert!(
        burst
            .paths
            .iter()
            .map(|path| path.as_os_str().as_encoded_bytes().len())
            .sum::<usize>()
            <= watch::MAX_BURST_PATH_BYTES
    );
}

/// R4: the tick and the watcher triggers cannot plausibly have introduced a
/// repository the list has not already seen, so they alone skip the refresh.
#[test]
fn refreshes_repositories_is_false_only_for_the_tick_and_the_watcher_triggers() {
    let cheap = [
        ScanTrigger::Tick,
        ScanTrigger::WatcherAgents {
            agents: vec!["claude-code"],
        },
        ScanTrigger::WatcherOverflow,
    ];
    for trigger in &cheap {
        assert!(
            !trigger.refreshes_repositories(),
            "{} should not refresh repositories",
            trigger.label()
        );
    }

    let refreshing = [
        ScanTrigger::Launch,
        ScanTrigger::SettingsTransition,
        ScanTrigger::FolderAccessGranted,
        ScanTrigger::IndexCleared,
        ScanTrigger::ManualRescan,
    ];
    for trigger in &refreshing {
        assert!(
            trigger.refreshes_repositories(),
            "{} should refresh repositories",
            trigger.label()
        );
    }
}

#[test]
fn a_cancel_request_only_applies_while_a_pass_is_running() {
    let controller = ScanController::default();

    // Nothing is running: a cancel would otherwise be remembered and would
    // kill the *next* pass, which is not what the reader asked for.
    controller.request_cancel();
    assert!(!controller.cancelled());

    controller.running.store(true, Ordering::SeqCst);
    controller.request_cancel();
    assert!(controller.cancelled());
}

#[test]
fn the_scheduler_ticks_at_the_fallback_rate_when_the_watcher_is_not_healthy() {
    assert_eq!(tick_for_health(false), watch::FALLBACK_TICK);
    assert_eq!(tick_for_health(true), TICK);
}

#[tokio::test(start_paused = true)]
async fn watcher_health_transitions_update_the_deadline_without_postponing_it() {
    let last_full_pass = tokio::time::Instant::now();
    let healthy_deadline = last_full_pass + TICK;

    let degraded = deadline_after_health_change(healthy_deadline, last_full_pass, true, false);
    assert_eq!(degraded, last_full_pass + watch::FALLBACK_TICK);
    assert_eq!(
        deadline_after_health_change(degraded, last_full_pass, false, false),
        degraded,
        "identical degraded updates cannot postpone reconciliation"
    );
    assert_eq!(
        deadline_after_health_change(degraded, last_full_pass, false, true),
        healthy_deadline,
        "recovery restores the cadence from the last full pass"
    );
}

#[tokio::test(start_paused = true)]
async fn alternating_health_cannot_move_reconciliation_past_five_minutes() {
    let last_full_pass = tokio::time::Instant::now();
    let hard_deadline = last_full_pass + TICK;
    let mut deadline = hard_deadline;
    let mut healthy = true;

    for _ in 0..100 {
        let next_health = !healthy;
        deadline = deadline_after_health_change(deadline, last_full_pass, healthy, next_health);
        assert!(deadline <= hard_deadline);
        healthy = next_health;
        tokio::time::advance(Duration::from_secs(10)).await;
    }
}

#[tokio::test]
async fn an_unchanged_pass_emits_nothing_and_reports_no_list_change() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "steady");
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();

    let first = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    store
        .upsert_sessions(&first.records, &agents::evidence_cohort())
        .unwrap();

    // Same size, same mtime bucket: the source is reused, so nothing changed.
    let previous = store.session_records().unwrap();
    let second = describe_with_states(
        vec![log(AgentKind::Claude, path, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &previous,
    )
    .await;
    assert!(second.changed.is_empty());
    assert!(!second.list_changed);

    assert!(
        row_change_facets(&second.records, &second.changed, &prior_sessions(&previous)).is_empty(),
        "an unchanged pass reports no row change"
    );
}

#[tokio::test]
async fn a_moved_cursor_reports_exactly_one_row_change_and_no_list_change() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "moving");
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();

    let first = describe_with_states(
        vec![log(AgentKind::Claude, path.clone(), 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &store.session_records().unwrap(),
    )
    .await;
    store
        .upsert_sessions(&first.records, &agents::evidence_cohort())
        .unwrap();
    let previous = store.session_records().unwrap();

    // A genuine append moves the activity cursor: the row is known, but its
    // source changed, so it is re-described rather than reused.
    std::fs::OpenOptions::new()
        .append(true)
        .open(&path)
        .unwrap()
        .write_all(b"{\"type\":\"assistant\",\"timestamp\":\"2026-08-01T10:05:00Z\"}\n")
        .unwrap();
    let second = describe_with_states(
        vec![log(AgentKind::Claude, path, 1_800_000_100)],
        home.path(),
        &HashSet::new(),
        &previous,
    )
    .await;
    assert_eq!(second.changed.len(), 1);
    assert!(!second.list_changed);
    store
        .upsert_sessions(&second.records, &agents::evidence_cohort())
        .unwrap();

    let changes = row_change_facets(&second.records, &second.changed, &prior_sessions(&previous));
    assert_eq!(changes.len(), 1);
    let (session, facets) = &changes[0];
    assert_eq!(session.session_id, "moving");
    assert!(facets.metadata, "an append moves the activity metadata");
    assert!(!facets.title, "the title did not change");
}

#[tokio::test]
async fn a_new_session_reports_no_row_change_and_reports_a_list_change() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "fresh");
    let store = crate::store::Store::open_in_memory(home.path()).unwrap();
    let previous = store.session_records().unwrap();

    let described = describe_with_states(
        vec![log(AgentKind::Claude, path, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &previous,
    )
    .await;
    assert_eq!(described.changed.len(), 1);
    assert!(described.list_changed);

    // A brand-new session has no row on screen to patch; the list's own
    // `list_changed` refetch is what picks it up, not a row fact.
    assert!(
        row_change_facets(
            &described.records,
            &described.changed,
            &prior_sessions(&previous)
        )
        .is_empty()
    );
}

#[test]
fn a_title_only_change_reports_the_title_facet_alone() {
    let previous = record_for_facets("stable", Some("Old title"), 1_000);
    let mut refreshed = previous.clone();
    refreshed.title = Some("New title".into());

    let facets = facets_between(&previous, &refreshed);

    assert!(facets.title);
    assert!(!facets.metadata);
    assert!(!facets.analysis);
}

#[test]
fn a_metadata_change_reports_the_metadata_facet_alone() {
    let previous = record_for_facets("stable", Some("Same title"), 1_000);
    let mut refreshed = previous.clone();
    refreshed.updated_at_epoch = Some(2_000);
    refreshed.activity_cursor = "moved".into();

    let facets = facets_between(&previous, &refreshed);

    assert!(!facets.title);
    assert!(facets.metadata);
}

/// A minimal stored record for the facet diff tests. Synthetic values only.
fn record_for_facets(session_id: &str, title: Option<&str>, at: i64) -> SessionRecord {
    SessionRecord {
        key: SessionKey::new("native", "claude-code", session_id),
        source_kind: "file".into(),
        source_label: format!("/home/avery/.claude/projects/demo/{session_id}.jsonl"),
        wsl_distro: None,
        title: title.map(str::to_string),
        title_source: title.map(|_| "vendor".to_string()),
        cwd: Some("/home/avery/code/widgets".into()),
        recorded_cwd: Some(String::new()),
        project_root: None,
        surface: "cli".into(),
        updated_at_epoch: Some(at),
        activity_cursor: "cursor".into(),
        activity_source: "event".into(),
        subagent_count: 0,
        fork_parent_session_id: None,
        source_fingerprint: None,
    }
}

fn prior_sessions(
    previous: &std::collections::HashMap<SessionActivityKey, SessionRecord>,
) -> PriorSessions {
    previous
        .values()
        .map(|record| (record.key.clone(), record.clone()))
        .collect()
}

#[test]
fn reporting_looks_up_prior_sessions_twice_per_active_upsert() {
    for rows in [1000, 5000, 10000] {
        let mut prior = PriorSessions::new();
        REPORT_LOOKUPS.set(0);
        for index in 0..rows {
            let record = record_for_facets(&format!("row{index}"), None, 1000);
            let reports = discovery_report(
                1001,
                std::slice::from_ref(&record),
                &[(record.key.clone(), crate::store::Incarnation(1))],
                std::slice::from_ref(&record.key),
                &prior,
                crate::store::Revision(1),
            )
            .count();
            assert_eq!(reports, 1);
            prior.insert(record.key.clone(), record);
        }
        assert_eq!(REPORT_LOOKUPS.get(), 2 * rows);
    }
}

#[test]
fn a_reused_source_label_with_a_new_identity_still_reads_as_new() {
    let previous_owner = record_for_facets("first-owner", None, 1_000);
    let activity_key = SessionActivityKey::new(
        previous_owner.key.environment_key.clone(),
        previous_owner.key.agent.clone(),
        previous_owner.source_label.clone(),
    );
    let previous_records =
        std::collections::HashMap::from([(activity_key, previous_owner.clone())]);

    // A new session identity now writes to the same source label.
    let mut reused_label = record_for_facets("second-owner", None, 2_000);
    reused_label.source_label = previous_owner.source_label.clone();

    let sessions = indexed_sessions_for_report(
        2_010,
        std::slice::from_ref(&reused_label),
        &[reused_label.key.clone()],
        &prior_sessions(&previous_records),
        &[(reused_label.key.clone(), crate::store::Incarnation(7))],
    );

    assert_eq!(sessions.len(), 1);
    assert!(
        sessions[0].is_new,
        "a new identity is new even when its source label was known"
    );
    assert_eq!(
        sessions[0].incarnation,
        crate::store::Incarnation(7),
        "the fact carries the upsert's incarnation"
    );

    // A record the upsert returned no incarnation for was not written.
    let sessions = indexed_sessions_for_report(
        2_010,
        std::slice::from_ref(&reused_label),
        &[reused_label.key.clone()],
        &prior_sessions(&previous_records),
        &[],
    );
    assert!(sessions.is_empty());

    // The same identity again is not new, whatever its label.
    let known_key = SessionActivityKey::new("native", "claude-code", "/another/label.jsonl");
    let mut known = previous_owner.clone();
    known.updated_at_epoch = Some(2_000);
    let previous_records = std::collections::HashMap::from([(known_key, previous_owner)]);
    let sessions = indexed_sessions_for_report(
        2_010,
        std::slice::from_ref(&known),
        &[known.key.clone()],
        &prior_sessions(&previous_records),
        &[(known.key.clone(), crate::store::Incarnation(1))],
    );
    assert_eq!(sessions.len(), 1);
    assert!(!sessions[0].is_new);
}

/// The targeted (watcher) refresh path feeds `describe_with_states` a
/// previous map for the same labels. A label whose file now carries a new
/// session identity must read as a membership change, which
/// `refresh_sessions_locked` reports as `IndexChanged { ScanPass }`.
#[tokio::test]
async fn a_reused_source_label_reports_a_list_change_for_the_new_identity() {
    let home = tempfile::TempDir::new().unwrap();
    let path = write_claude_session(home.path(), "second-identity");
    let mut previous = record_for_facets("first-identity", None, 1_799_000_000);
    previous.source_label = path.to_string_lossy().into_owned();
    let previous_map = std::collections::HashMap::from([(
        SessionActivityKey::new("native", "claude-code", &previous.source_label),
        previous,
    )]);

    let described = describe_with_states(
        vec![log(AgentKind::Claude, path, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
        &previous_map,
    )
    .await;

    assert_eq!(described.changed.len(), 1);
    assert_eq!(described.changed[0].session_id, "second-identity");
    assert!(
        described.list_changed,
        "a new identity behind a known label is a membership change"
    );
    // No previously known row to patch: the list refetch is the path.
    assert!(
        row_change_facets(
            &described.records,
            &described.changed,
            &prior_sessions(&previous_map)
        )
        .is_empty()
    );
}

#[tokio::test]
async fn a_rejected_transcript_reports_a_list_change() {
    let home = tempfile::TempDir::new().unwrap();
    let sidechain = write_claude_sidechain(home.path(), "aaaa-1111");

    let described = describe(
        vec![log(AgentKind::Claude, sidechain, 1_800_000_000)],
        home.path(),
        &HashSet::new(),
    )
    .await;

    assert_eq!(described.rejected.len(), 1);
    assert!(described.list_changed);
}

fn activity_key(agent: AgentKind, source_label: &str) -> SessionActivityKey {
    SessionActivityKey::new("native", agent.slug(), source_label)
}

fn agents(kinds: &[AgentKind]) -> BTreeSet<AgentKind> {
    kinds.iter().copied().collect()
}

#[test]
fn anonymous_generations_increase_and_the_ledger_keeps_the_highest_per_agent() {
    let mut ledger = AnonymousLedger::default();

    assert_eq!(ledger.issue(AgentKind::Codex), Some(AnonymousGen(1)));
    assert_eq!(ledger.issue(AgentKind::Claude), Some(AnonymousGen(2)));
    // A same-second second touch of the same agent still gets its own,
    // higher generation: causality, not time, orders it.
    assert_eq!(ledger.issue(AgentKind::Codex), Some(AnonymousGen(3)));

    assert_eq!(
        ledger.outstanding,
        BTreeMap::from([
            (AgentKind::Codex, AnonymousGen(3)),
            (AgentKind::Claude, AnonymousGen(2)),
        ])
    );
}

#[test]
fn an_exhausted_generation_counter_issues_nothing_rather_than_wrapping() {
    let mut ledger = AnonymousLedger {
        opencode_start: None,
        next: u64::MAX,
        outstanding: BTreeMap::new(),
    };
    assert_eq!(ledger.issue(AgentKind::Codex), None);
    assert_eq!(ledger.next, u64::MAX);
    assert!(ledger.outstanding.is_empty());

    // The touch that found the counter exhausted is not reported.
    let work = scoped::ScopedWork {
        agents: agents(&[AgentKind::Codex]),
        ..Default::default()
    };
    assert!(touch_observations(&mut ledger, &work, None, 1_000).is_empty());
}

#[test]
fn a_full_pass_captures_every_outstanding_agent_and_a_scoped_pass_only_its_own() {
    let mut ledger = AnonymousLedger::default();
    ledger.issue(AgentKind::Codex);
    ledger.issue(AgentKind::Claude);
    ledger.issue(AgentKind::Codex);

    assert_eq!(
        ledger.capture(&PassScope::Full),
        vec![
            AnonymousCover {
                agent: AgentKind::Claude,
                through: AnonymousGen(2),
            },
            AnonymousCover {
                agent: AgentKind::Codex,
                through: AnonymousGen(3),
            },
        ]
    );
    assert_eq!(
        ledger.capture(&PassScope::Agents(agents(&[AgentKind::Codex]))),
        vec![AnonymousCover {
            agent: AgentKind::Codex,
            through: AnonymousGen(3),
        }]
    );
    // A scope with nothing outstanding captures nothing, so a successful
    // pass over it sends no cover at all.
    assert!(
        ledger
            .capture(&PassScope::Agents(agents(&[AgentKind::Kiro])))
            .is_empty()
    );
}

#[test]
fn settling_forgets_only_generations_the_cover_reaches() {
    let mut ledger = AnonymousLedger::default();
    ledger.issue(AgentKind::Codex);
    ledger.issue(AgentKind::Claude);
    let captured = ledger.capture(&PassScope::Full);

    // A touch reported while the pass runs outranks the capture.
    ledger.issue(AgentKind::Codex);
    ledger.settle(&captured);

    assert_eq!(
        ledger.outstanding,
        BTreeMap::from([(AgentKind::Codex, AnonymousGen(3))]),
        "Claude settled at 2; Codex moved to 3 after the capture and stays"
    );

    // The next pass captures generation 3 and settles it.
    let captured = ledger.capture(&PassScope::Full);
    ledger.settle(&captured);
    assert!(ledger.outstanding.is_empty());

    // Settling a cover with nothing outstanding changes nothing.
    ledger.settle(&captured);
    assert!(ledger.outstanding.is_empty());
}

#[test]
fn a_failed_or_busy_pass_leaves_the_capture_outstanding() {
    let mut ledger = AnonymousLedger::default();
    ledger.issue(AgentKind::Codex);
    let captured = ledger.capture(&PassScope::Full);
    assert_eq!(captured.len(), 1);

    // Without a settle (the pass failed, was busy, or was cancelled), the
    // generation is still outstanding, and the next capture names it again.
    assert_eq!(ledger.capture(&PassScope::Full), captured);

    assert!(pass_covers_work(true, false, false, true));
    assert!(!pass_covers_work(false, false, false, true));
    assert!(!pass_covers_work(true, true, false, true));
}

#[tokio::test(start_paused = true)]
async fn storage_contention_does_not_postpone_an_existing_full_retry() {
    let controller = ScanController::default();
    controller.schedule_full_retry();
    let due = tokio::time::Instant::now() + STORAGE_RETRY_DELAY;
    tokio::time::advance(Duration::from_secs(5)).await;
    controller.schedule_full_retry();
    assert_eq!(controller.full_retry_due(), Some(due));
}

#[test]
fn queued_scan_retry_keeps_the_previous_scan_time_and_hides_the_error() {
    let previous = "2026-01-01T00:00:00Z";
    let mut status = ScanStatus {
        running: true,
        finished_at: Some(previous.into()),
        ..ScanStatus::default()
    };
    let busy = Err(rusqlite::Error::SqliteFailure(
        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
        None,
    )
    .into());
    finish_scan_status(&mut status, &busy, false, true);
    assert!(!status.running);
    assert_eq!(status.finished_at.as_deref(), Some(previous));
    assert_eq!(status.error, None);

    finish_scan_status(
        &mut status,
        &Err(anyhow::anyhow!("disk full")),
        false,
        false,
    );
    assert_eq!(status.error.as_deref(), Some("The scan did not finish"));
}

#[test]
fn a_burst_reports_keyed_touches_then_one_generation_per_agent_lane() {
    let mut ledger = AnonymousLedger::default();
    let known = activity_key(
        AgentKind::Claude,
        "/home/avery/.claude/projects/p/known.jsonl",
    );
    let deleted = activity_key(
        AgentKind::Claude,
        "/home/avery/.claude/projects/p/gone.jsonl",
    );
    let work = scoped::ScopedWork {
        sessions: BTreeSet::from([known.clone(), deleted]),
        agents: agents(&[AgentKind::Codex]),
        db_agents: agents(&[AgentKind::Cursor]),
        quiet_agents: agents(&[AgentKind::Kiro]),
        title_agents: agents(&[AgentKind::Claude]),
    };
    let identities = std::collections::HashMap::from([(
        known,
        (
            SessionKey::new("native", "claude-code", "known-id"),
            crate::store::Incarnation(4),
        ),
    )]);

    let facts = touch_observations(
        &mut ledger,
        &work,
        Some((identities, crate::store::Revision(9))),
        1_000,
    );

    assert_eq!(
        facts,
        vec![
            session_lifecycle::Observation::Touched {
                session: session_lifecycle::TouchedSession {
                    key: SessionKey::new("native", "claude-code", "known-id"),
                    incarnation: crate::store::Incarnation(4),
                    seen: crate::store::Revision(9),
                },
                agent: AgentKind::Claude,
                at: 1_000,
            },
            session_lifecycle::Observation::Anonymous {
                agent: AgentKind::Codex,
                at: 1_000,
                generation: AnonymousGen(1),
            },
            session_lifecycle::Observation::Anonymous {
                agent: AgentKind::Cursor,
                at: 1_000,
                generation: AnonymousGen(2),
            },
        ],
        "the deleted key has no anonymous substitute; quiet and title lanes report nothing"
    );
    assert_eq!(
        ledger.outstanding,
        BTreeMap::from([
            (AgentKind::Codex, AnonymousGen(1)),
            (AgentKind::Cursor, AnonymousGen(2)),
        ])
    );
}

#[test]
fn a_failed_identity_lookup_reports_no_keyed_touch_and_no_substitute() {
    let mut ledger = AnonymousLedger::default();
    let work = scoped::ScopedWork {
        sessions: BTreeSet::from([activity_key(
            AgentKind::Claude,
            "/home/avery/.claude/x.jsonl",
        )]),
        agents: agents(&[AgentKind::Codex]),
        ..Default::default()
    };

    let facts = touch_observations(&mut ledger, &work, None, 1_000);

    assert_eq!(
        facts,
        vec![session_lifecycle::Observation::Anonymous {
            agent: AgentKind::Codex,
            at: 1_000,
            generation: AnonymousGen(1),
        }]
    );
}

#[test]
fn a_quiet_only_burst_issues_no_generation_and_its_pass_covers_nothing() {
    let mut ledger = AnonymousLedger::default();
    let work = scoped::ScopedWork {
        quiet_agents: agents(&[AgentKind::Claude]),
        ..Default::default()
    };

    assert!(touch_observations(&mut ledger, &work, None, 1_000).is_empty());
    assert!(ledger.outstanding.is_empty());
    assert!(
        ledger
            .capture(&PassScope::Agents(agents(&[AgentKind::Claude])))
            .is_empty()
    );

    // An outstanding generation for the same agent from an earlier
    // anonymous touch is covered by the quiet rediscovery, since that pass
    // discovers everything under the agent's root.
    ledger.issue(AgentKind::Claude);
    assert_eq!(
        ledger.capture(&PassScope::Agents(agents(&[AgentKind::Claude]))),
        vec![AnonymousCover {
            agent: AgentKind::Claude,
            through: AnonymousGen(1),
        }]
    );
}

/// The scheduler wiring cannot run without a Tauri app. Its shape is pinned
/// at the source instead: every scheduler-owned pass captures before it
/// runs, settles and covers only on success, and the cover is the last
/// report of the pass on the waiting path. A pass a command asks for goes
/// through `run_pass`, which owns no ledger and covers nothing.
#[test]
fn only_scheduler_owned_passes_cover_and_only_after_their_indexed_reports() {
    let source = include_str!("mod.rs").replace("\r\n", "\n");
    for checkout in [source.clone(), source.replace('\n', "\r\n")] {
        assert_scheduler_source_contract(&checkout);
    }
}

fn assert_scheduler_source_contract(source: &str) {
    let source = source.replace("\r\n", "\n");
    let production = &source;

    let covered = {
        let start = source.find("async fn run_covered_pass(").unwrap();
        let body = &source[start..];
        &body[..body.find("\n}\n").unwrap()]
    };
    let capture = covered
        .find("ledger.capture(&scope)")
        .expect("captures at start");
    let run = covered
        .find("try_run_pass(app, None, trigger, scope).await?")
        .expect("runs the pass");
    let gate = covered.find("if pass.covered {").expect("gates on success");
    let settle = covered.find("ledger.settle(&covers);").expect("settles");
    let report = covered
        .find("report_covered(app, covers).await;")
        .expect("covers");
    assert!(capture < run && run < gate && gate < settle && settle < report);

    // Complete discovery passes use the covered helper. A retry pass checks
    // selected sessions and cannot cover anonymous agent activity.
    assert_eq!(production.matches("run_covered_pass(").count(), 5);
    let retry_dispatch = production
        .split_once("if !source_refreshes.is_empty() {")
        .unwrap()
        .1
        .split_once("let full_trigger = controller.take_pending_trigger()")
        .unwrap()
        .0;
    assert!(retry_dispatch.contains("try_run_pass("));
    assert!(!retry_dispatch.contains("run_covered_pass("));
    assert_eq!(
        production.matches("report_covered(").count(),
        2,
        "one definition, one call site"
    );
    assert_eq!(
        production.matches("Observation::AnonymousCovered").count(),
        1
    );
    assert!(!include_str!("scoped.rs").contains("AnonymousCovered"));
    assert!(!include_str!("../commands/mod.rs").contains("AnonymousCovered"));

    // Anonymous touches are issued only from the burst path, before any
    // floor or pass, so a generation issued during a pass is above its
    // capture.
    assert_eq!(production.matches("ledger.issue(").count(), 1);
    assert_eq!(production.matches("Observation::Anonymous {").count(), 1);
}

mod producers;

#[test]
fn read_gate_counts_maps_exclusions_and_keeps_kept_separate() {
    let gate = GateCounts {
        ignored: 3,
        subagent: 5,
    };

    let payload = read_gate_counts(&gate, 41);

    assert_eq!(
        payload,
        ReadGateCounts {
            kept: 41,
            excluded: 3,
            child_transcripts: 5,
        },
        "subagent is a companion count, never a gate exclusion reason"
    );
}

#[tokio::test]
async fn the_read_total_shrinks_by_exactly_the_subagent_count_found() {
    let home = tempfile::TempDir::new().unwrap();
    let parent = write_claude_session(home.path(), "11111111-2222-3333-4444-555555555556");
    let sidechain = write_claude_sidechain(home.path(), "aaaa-2222");
    let other = write_codex_session(home.path(), "codex-xyz");
    let logs = vec![
        log(AgentKind::Claude, parent, 1_800_000_000),
        log(AgentKind::Claude, sidechain, 1_800_000_050),
        log(AgentKind::Codex, other, 1_800_000_100),
    ];
    let total_logs = logs.len();

    let mut last_completed = 0;
    let mut last_total = 0;
    let mut forced_calls = 0;
    let described = describe_with_gate(
        logs,
        DescribeInputs {
            home: home.path(),
            ignored: &HashSet::new(),
            previous_records: &std::collections::HashMap::new(),
            precomputed: &std::collections::HashMap::new(),
            probe_app: None,
            incremental: None,
        },
        &mut |completed, total, force| {
            assert!(completed <= total, "completed must never exceed total");
            last_completed = completed;
            last_total = total;
            if force {
                forced_calls += 1;
            }
        },
    )
    .await;

    assert_eq!(described.gate.subagent, 1);
    assert_eq!(
        last_total,
        total_logs - 1,
        "the one sub-agent transcript is excluded from the final total"
    );
    assert_eq!(last_completed, last_total, "every real session was read");
    assert_eq!(
        forced_calls, 1,
        "the last log always forces one final report"
    );
}

/// End to end for the Agents-step bug: discovery's candidate count for
/// Claude includes a sub-agent transcript the read stage then drops, and
/// Cursor has a candidate but ends up with no admitted session. Once the
/// read stage settles, `found_by_agent` must show the admitted counts, not
/// discovery's candidate counts.
#[tokio::test]
async fn a_full_pass_corrects_found_by_agent_to_what_the_read_stage_admits() {
    let home = tempfile::TempDir::new().unwrap();
    let parent = write_claude_session(home.path(), "11111111-2222-3333-4444-555555555556");
    let sidechain = write_claude_sidechain(home.path(), "aaaa-2222");
    let logs = vec![
        log(AgentKind::Claude, parent, 1_800_000_000),
        log(AgentKind::Claude, sidechain, 1_800_000_050),
    ];

    // Discovery's counts, before the read stage has run: two candidate files
    // for Claude, one for Cursor (which has no file on disk at all here —
    // discovery found a candidate that the read stage never admits).
    let mut found_by_agent = vec![
        AgentFoundCount {
            agent: "claude-code".to_string(),
            sessions: 2,
            done: true,
        },
        AgentFoundCount {
            agent: "cursor".to_string(),
            sessions: 1,
            done: true,
        },
    ];

    let described = describe_with_gate(
        logs,
        DescribeInputs {
            home: home.path(),
            ignored: &HashSet::new(),
            previous_records: &std::collections::HashMap::new(),
            precomputed: &std::collections::HashMap::new(),
            probe_app: None,
            incremental: None,
        },
        &mut |_, _, _| {},
    )
    .await;

    apply_admitted_agent_counts(&mut found_by_agent, &per_agent_totals(&described.records));

    assert_eq!(found_by_agent[0].agent, "claude-code");
    assert_eq!(
        found_by_agent[0].sessions, 1,
        "the sub-agent transcript no longer counts as a session"
    );
    assert!(found_by_agent[0].done);
    assert_eq!(found_by_agent[1].agent, "cursor");
    assert_eq!(
        found_by_agent[1].sessions, 0,
        "an agent with no admitted session reads 0, not its stale candidate count"
    );
    assert!(found_by_agent[1].done);
}

#[test]
fn the_current_window_mirrors_the_shared_constant() {
    // `CURRENT_WINDOW_SECS` takes no trigger or retention input, so every
    // routine pass gets the same window by construction. This pins the
    // value itself against silent drift from `CURRENT_WINDOW_DAYS`.
    assert_eq!(
        CURRENT_WINDOW_SECS,
        i64::from(crate::store::model::CURRENT_WINDOW_DAYS) * 86_400,
    );
}
