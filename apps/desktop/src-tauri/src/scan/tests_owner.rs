use super::super::prepare::{PreparationHooks, PreparationStage};
use super::*;
use std::sync::atomic::{AtomicI64, AtomicUsize};
use tauri::Listener;
use tokio::sync::Semaphore;

#[path = "tests/historical_source_recovery_integration_tests.rs"]
mod historical_source_recovery;
#[path = "tests/live_admission.rs"]
mod live_admission;
#[path = "tests/local_history_integration_tests.rs"]
mod local_history;
#[path = "tests/scan_benchmark_integration_tests.rs"]
mod scan_benchmark;
#[path = "tests/source_refresh_integration_tests.rs"]
mod source_refresh;

#[test]
fn cursor_discovery_snapshot_carries_only_current_grants() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(temp.path()).unwrap();
    store.grant_dir("Documents").unwrap();
    let policy = store.repository_policy_snapshot().unwrap();
    let access = project_access_snapshot(&store, &policy);
    assert!(access.is_current());
    assert!(access.granted_dirs().contains("Documents"));
    store.revoke_dir_grant("Documents").unwrap();
    assert!(!access.is_current());
    let policy = store.repository_policy_snapshot().unwrap();
    let access = project_access_snapshot(&store, &policy);
    assert!(access.is_current());
    assert!(!access.granted_dirs().contains("Documents"));
}

fn fixture_log(home: &std::path::Path, id: &str) -> SessionLog {
    let project = home.join(".claude/projects/synthetic");
    std::fs::create_dir_all(&project).unwrap();
    let path = project.join(format!("{id}.jsonl"));
    std::fs::write(
        &path,
        format!(
            "{}\n",
            serde_json::json!({
                "type": "user", "sessionId": id, "cwd": home,
                "timestamp": time::OffsetDateTime::now_utc()
                    .format(&time::format_description::well_known::Rfc3339)
                    .unwrap(),
                "message": {"role": "user", "content": "Repair the fixture"},
            })
        ),
    )
    .unwrap();
    SessionLog {
        agent_type: AgentKind::Claude,
        source: SessionSource::File(path),
        updated_at: Some(unix_now()),
        environment: DiscoveryEnvironment::Native,
    }
}

fn writer(store: &Store) -> IncrementalAdmission<'_> {
    writer_with_fence(store, store.capture_destructive_write_epoch())
}

fn writer_with_fence(store: &Store, write_fence: u64) -> IncrementalAdmission<'_> {
    IncrementalAdmission {
        io: AdmissionIo::Test {
            cancel: Arc::new(AtomicBool::new(false)),
            reports: Arc::new(Mutex::new(Vec::new())),
            now: Arc::new(AtomicI64::new(unix_now())),
            cancel_after_report: false,
            storage_app: None,
        },
        store,
        previous_records: HashMap::new(),
        evidence_agents: agents::evidence_cohort(),
        write_fence,
        error: None,
        outcomes: HashMap::new(),
        list_changed: false,
        #[cfg(feature = "cloud")]
        folder_counts_dirty: false,
    }
}

#[tokio::test]
async fn missing_file_is_requeued_only_after_verified_return() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(temp.path()).unwrap();
    for environment in ["native", "wsl:ubuntu"] {
        let log = fixture_log(temp.path(), "11111111-1111-4111-8111-111111111111");
        let SessionSource::File(path) = &log.source else {
            unreachable!()
        };
        let outcome = describe_one(log.clone(), temp.path(), None).await;
        let DescribeOutcome::Session(mut record) = outcome else {
            panic!("fixture file was not admitted")
        };
        record.key.environment_key = environment.to_owned();
        store
            .upsert_sessions(std::slice::from_ref(&record), &["claude-code"])
            .unwrap();
        let claim = store
            .claim_next_evidence(&["claude-code"], 100, 60)
            .unwrap()
            .unwrap();
        assert_eq!(claim.key, record.key);
        store
            .fail_evidence(
                &claim,
                crate::store::EvidenceFailure::Failed {
                    revisions: crate::analysis::projection_revisions(),
                },
                crate::insights_worker::EVIDENCE_ERROR_SOURCE_MISSING,
            )
            .unwrap();
        let original = std::fs::read(path).unwrap();
        std::fs::remove_file(path).unwrap();

        let mut admission = writer(&store);
        let guard = Arc::new(
            store
                .begin_session_write(&record.key, &record.source_label)
                .unwrap(),
        );
        assert!(
            admission
                .commit_with_incarnation(&guard, &record, false, Some(&log.source), None)
                .await
                .is_some()
        );
        assert!(
            store
                .claim_next_evidence(&["claude-code"], 101, 60)
                .unwrap()
                .is_none()
        );

        std::fs::write(path, original).unwrap();
        let guard = Arc::new(
            store
                .begin_session_write(&record.key, &record.source_label)
                .unwrap(),
        );
        assert!(
            admission
                .commit_with_incarnation(&guard, &record, false, Some(&log.source), None)
                .await
                .is_some()
        );
        assert_eq!(
            store
                .claim_next_evidence(&["claude-code"], 101, 60)
                .unwrap()
                .unwrap()
                .key,
            record.key
        );
    }
}

#[tokio::test]
async fn missing_inline_source_stays_failed_across_scans() {
    let temp = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(temp.path()).unwrap();
    let log = fixture_log(temp.path(), "22222222-2222-4222-8222-222222222222");
    let SessionSource::File(path) = &log.source else {
        unreachable!()
    };
    let inline = SessionSource::Inline {
        label: "claude-desktop:synthetic.json".into(),
        content: std::fs::read_to_string(path).unwrap(),
        source_format: None,
    };
    let DescribeOutcome::Session(record) = describe_one(log.clone(), temp.path(), None).await
    else {
        panic!("fixture file was not admitted")
    };
    store
        .upsert_sessions(std::slice::from_ref(&record), &["claude-code"])
        .unwrap();
    let claim = store
        .claim_next_evidence(&["claude-code"], 100, 60)
        .unwrap()
        .unwrap();
    store
        .fail_evidence(
            &claim,
            crate::store::EvidenceFailure::Failed {
                revisions: crate::analysis::projection_revisions(),
            },
            crate::insights_worker::EVIDENCE_ERROR_SOURCE_MISSING,
        )
        .unwrap();
    assert!(!source_is_available(&inline, &record).await);
    let cursor_label =
        "cursor-store:/synthetic/chats/ws/22222222-2222-4222-8222-222222222222/store.db";
    assert!(
        !antiburn_local::discovery::agents::claude::is_claude_desktop_manifest_label(cursor_label),
        "the worker must not send a Cursor store claim to the Claude point query"
    );
    let cursor_inline = SessionSource::Inline {
        label: cursor_label.into(),
        content: String::new(),
        source_format: None,
    };
    assert!(
        source_is_available(&cursor_inline, &record).await,
        "a Cursor store source must retry after a source-missing failure"
    );

    let mut admission = writer(&store);
    for now in [101, 102] {
        let guard = Arc::new(
            store
                .begin_session_write(&record.key, &record.source_label)
                .unwrap(),
        );
        assert!(
            admission
                .commit_with_incarnation(&guard, &record, false, Some(&inline), None)
                .await
                .is_some()
        );
        assert!(
            store
                .claim_next_evidence(&["claude-code"], now, 60)
                .unwrap()
                .is_none(),
            "an unchanged inline source must not requeue missing evidence"
        );
    }
}

#[tokio::test]
async fn bundle_recovery_requires_each_required_component() {
    let temp = tempfile::tempdir().unwrap();
    let log = fixture_log(temp.path(), "11111111-1111-4111-8111-111111111111");
    let DescribeOutcome::Session(mut record) = describe_one(log, temp.path(), None).await else {
        panic!("fixture file was not admitted");
    };
    let id = record.key.session_id.clone();
    let dir = temp.path().join(".cline/data/tasks").join(&id);
    std::fs::create_dir_all(&dir).unwrap();
    let manifest = dir.join(format!("{id}.json"));
    let messages = dir.join(format!("{id}.messages.json"));
    std::fs::write(&manifest, "{}").unwrap();
    std::fs::write(&messages, "[]").unwrap();
    let cline = SessionSource::File(manifest);
    record.key.agent = "cline".into();
    assert!(!source_is_available(&cline, &record).await);

    let db = temp.path().join(".cline/data/db/sessions.db");
    std::fs::create_dir_all(db.parent().unwrap()).unwrap();
    let connection = rusqlite::Connection::open(&db).unwrap();
    connection
        .execute_batch("CREATE TABLE sessions (session_id TEXT, is_subagent INTEGER);")
        .unwrap();
    assert!(!source_is_available(&cline, &record).await);
    connection
        .execute("INSERT INTO sessions VALUES (?1, 0)", [&id])
        .unwrap();
    assert!(source_is_available(&cline, &record).await);
    std::fs::remove_file(messages).unwrap();
    assert!(!source_is_available(&cline, &record).await);

    let dir = temp.path().join("session-state").join(&id);
    std::fs::create_dir_all(&dir).unwrap();
    let events = dir.join("events.jsonl");
    std::fs::write(&events, "{}").unwrap();
    record.key.agent = "copilot".into();
    assert!(source_is_available(&SessionSource::File(events), &record).await);

    let dir = temp.path().join(format!("sess_{id}"));
    std::fs::create_dir_all(&dir).unwrap();
    let metadata = dir.join("session.json");
    std::fs::write(&metadata, "{}").unwrap();
    let kiro = SessionSource::File(metadata);
    record.key.agent = "kiro".into();
    assert!(!source_is_available(&kiro, &record).await);
    std::fs::write(dir.join("messages.jsonl"), "{}").unwrap();
    assert!(source_is_available(&kiro, &record).await);
}

fn policy(
    store: &Store,
    home: &std::path::Path,
    hooks: Option<Arc<PreparationHooks>>,
) -> OwnerPolicy {
    OwnerPolicy {
        home: home.to_path_buf(),
        repository_policy: store.repository_policy_snapshot().unwrap(),
        cutoff: Some(0),
        progress: false,
        refresh_repositories: false,
        preparation_profile: PreparationProfile::Standard,
        source_refresh: None,
        hooks,
    }
}

fn batch(logs: Vec<SessionLog>) -> DiscoveryBatch {
    DiscoveryBatch {
        agent: AgentKind::Claude,
        candidates: logs,
        complete: false,
    }
}

#[test]
fn superseded_project_deferrals_retry_the_scan_window_they_belong_to() {
    let current = ScanController::default();
    super::super::retry_project_deferrals(&current, &ScanTrigger::Tick, &HashSet::new());
    assert!(matches!(
        current
            .pending_trigger
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .as_ref(),
        Some(ScanTrigger::WatcherOverflow)
    ));
    assert!(!super::super::pass_covers_work(true, false, true, true));
}

#[cfg(unix)]
#[tokio::test]
async fn deferred_project_indexes_transcript_without_invoking_git() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let log = fixture_log(home.path(), "deferred-project");
    let alias = home.path().join("project-alias");
    let target = home.path().join("real-project");
    std::fs::create_dir(&target).unwrap();
    std::os::unix::fs::symlink(target, &alias).unwrap();
    let SessionSource::File(transcript) = &log.source else {
        unreachable!();
    };
    let mut event: serde_json::Value =
        serde_json::from_slice(&std::fs::read(transcript).unwrap()).unwrap();
    event["cwd"] = serde_json::json!(alias);
    std::fs::write(transcript, format!("{event}\n")).unwrap();
    let policy = policy(&store, home.path(), None);
    let mut writer = writer(&store);
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    sender.send(batch(vec![log])).await.unwrap();
    drop(sender);

    let events = crate::trace_capture::LogCapture::default();
    let _capture = tracing::subscriber::set_default(events.clone());
    let described = run(finite, live, None, &policy, &mut writer).await;
    writer.finish().unwrap();

    assert!(events.events("git_command_started").is_empty());
    assert!(described.rejected.is_empty());
    assert_eq!(described.records.len(), 1);
    let key = SessionKey::new("native", AgentKind::Claude.slug(), "deferred-project");
    let record = store.session(&key).unwrap().unwrap();
    assert_eq!(record.cwd.as_deref(), alias.to_str());
    assert_eq!(
        record.updated_at_epoch,
        described.records[0].updated_at_epoch
    );
    assert!(record.source_fingerprint.is_some());
}

#[tokio::test]
async fn superseded_project_deferral_publication_is_reported_after_policy_changes_mid_pass() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let log = fixture_log(home.path(), "superseded-project-deferral");

    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage: PreparationStage::DeferralPublication,
        blocked: HashSet::from(["superseded-project-deferral".to_owned()]),
        panic: HashSet::new(),
        panic_once: AtomicBool::new(false),
        entered,
        release: Semaphore::new(0),
    });
    let policy = policy(&store, home.path(), Some(hooks.clone()));
    let mut writer = writer(&store);
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    sender.send(batch(vec![log])).await.unwrap();
    drop(sender);

    let change_policy = async {
        arrivals.recv().await.unwrap();
        store.grant_dir("Documents").unwrap();
        hooks.release.add_permits(1);
    };
    let (described, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run(finite, live, None, &policy, &mut writer), change_policy)
    })
    .await
    .unwrap();
    writer.finish().unwrap();

    assert!(described.superseded_project_deferrals.is_some());
}

#[tokio::test]
async fn a_busy_session_write_keeps_folder_updates_for_store_replay() {
    replay_folder_updates_after_contention(PreparationStage::Git).await;
}

#[tokio::test]
async fn a_busy_folder_publication_keeps_folder_updates_for_store_replay() {
    replay_folder_updates_after_contention(PreparationStage::DeferralPublication).await;
}

async fn replay_folder_updates_after_contention(stage: PreparationStage) {
    let id = "folder-update";
    let (home, store, write_fence, first, next) = tokio::task::spawn_blocking(move || {
        let home = tempfile::tempdir().unwrap();
        let store = Store::open(home.path()).unwrap();
        store.lock().busy_timeout(Duration::ZERO).unwrap();
        let first = fixture_log(home.path(), id);
        let next = fixture_log(home.path(), "next-folder-update");
        let write_fence = store.capture_destructive_write_epoch();
        (home, store, write_fence, first, next)
    })
    .await
    .unwrap();
    let controller = ScanController::default();
    let key = SessionKey::new("native", first.agent_type.slug(), id);
    let blocked = if stage == PreparationStage::Git {
        next.source_label()
    } else {
        id.to_owned()
    };
    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage,
        blocked: HashSet::from([blocked.clone()]),
        panic: HashSet::new(),
        panic_once: AtomicBool::new(false),
        entered,
        release: Semaphore::new(0),
    });
    let policy = store_task(&store, {
        let home = home.path().to_path_buf();
        let hooks = Arc::clone(&hooks);
        move |store| Ok(policy(&store, &home, Some(hooks)))
    })
    .await
    .unwrap();
    let generation = policy.repository_policy.generation;
    let mut admission = writer_with_fence(&store, write_fence);
    let app = tauri::test::mock_app();
    let permission_events = Arc::new(AtomicUsize::new(0));
    app.listen(EVENT_FOLDER_PERMISSIONS_CHANGED, {
        let permission_events = Arc::clone(&permission_events);
        move |_| {
            permission_events.fetch_add(1, Ordering::SeqCst);
        }
    });
    let AdmissionIo::Test { storage_app, .. } = &mut admission.io else {
        unreachable!();
    };
    *storage_app = Some(app.handle().clone());
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    let (title_sender, titles) = mpsc::channel(1);
    drop(title_sender);
    sender.send(batch(vec![first.clone()])).await.unwrap();
    let control = async {
        wait_for_row(&store, id).await;
        let incarnation = store_task(&store, {
            let key = key.clone();
            let label = first.source_label();
            let cwd = home.path().join("Documents/project").display().to_string();
            move |store| {
                let incarnation = store
                    .begin_session_write(&key, &label)?
                    .stored_incarnation()
                    .unwrap();
                store.publish_session_project_deferrals(
                    generation,
                    HashMap::from([(
                        key,
                        (
                            incarnation,
                            Some(DeferredProtectedPath {
                                cwd,
                                protected_dir: "Documents".to_owned(),
                            }),
                        ),
                    )]),
                )?;
                Ok(incarnation)
            }
        })
        .await
        .unwrap();
        // The first session accepts its project and prepares to clear this old entry.
        if stage == PreparationStage::Git {
            sender.send(batch(vec![next.clone()])).await.unwrap();
        }
        drop(sender);
        assert_eq!(arrivals.recv().await.as_deref(), Some(blocked.as_str()));
        let database = crate::store::database_path(home.path());
        let blocker = tokio::task::spawn_blocking(move || {
            let blocker = rusqlite::Connection::open(database).unwrap();
            blocker.execute_batch("BEGIN IMMEDIATE").unwrap();
            blocker
        })
        .await
        .unwrap();
        hooks.release.add_permits(1);
        (incarnation, blocker)
    };
    let (described, (incarnation, blocker)) =
        tokio::time::timeout(Duration::from_secs(10), async {
            tokio::join!(
                run_with_titles(
                    finite,
                    live,
                    titles,
                    None,
                    Some(&controller),
                    &policy,
                    &mut admission,
                ),
                control,
            )
        })
        .await
        .unwrap();
    assert_eq!(described.records.len(), 1);
    assert!(sqlite_contention(&admission.finish().unwrap_err()).is_some());
    assert!(controller.project_deferral_retry_due().is_some());
    let retained = {
        let slot = controller.pending_project_deferrals();
        let pending = &slot.as_ref().unwrap().batch;
        assert_eq!(pending.policy_generation, generation);
        assert_eq!(pending.changes.len(), 1);
        assert!(matches!(
            pending.changes.get(&key),
            Some((stored_incarnation, None)) if *stored_incarnation == incarnation
        ));
        Arc::clone(pending)
    };
    store_task(&store, move |store| {
        assert_eq!(store.deferred_permission_dirs()?.len(), 1);
        assert!(store.evidence_source_refresh_reason(&key)?.is_none());
        Ok(())
    })
    .await
    .unwrap();

    if stage == PreparationStage::DeferralPublication {
        let write_fence = store_task(&store, |store| Ok(store.capture_destructive_write_epoch()))
            .await
            .unwrap();
        let mut next_admission = writer_with_fence(&store, write_fence);
        let (sender, finite) = mpsc::channel(1);
        let (_live_sender, live) = mpsc::channel(1);
        let (title_sender, titles) = mpsc::channel(1);
        drop(title_sender);
        sender.send(batch(vec![next])).await.unwrap();
        drop(sender);

        // A later pass cannot admit its ready session while the retained batch still needs replay.
        let described = run_with_titles(
            finite,
            live,
            titles,
            None,
            Some(&controller),
            &policy,
            &mut next_admission,
        )
        .await;
        assert!(sqlite_contention(&next_admission.finish().unwrap_err()).is_some());
        assert!(described.records.is_empty());
        assert!(next_admission.outcomes.is_empty());
        let slot = controller.pending_project_deferrals();
        assert!(Arc::ptr_eq(&slot.as_ref().unwrap().batch, &retained));
    }

    let SessionSource::File(transcript) = first.source else {
        unreachable!();
    };
    tokio::fs::remove_file(transcript).await.unwrap();
    let AdmissionIo::Test { cancel, .. } = &admission.io else {
        unreachable!();
    };
    cancel.store(true, Ordering::SeqCst);
    let now = tokio::time::Instant::now();
    controller.pending_project_deferrals().as_mut().unwrap().due = now;
    replay_pending_project_deferrals(&controller, &store, &admission.io)
        .await
        .unwrap();
    assert!(controller.project_deferral_retry_due().unwrap() > now);
    assert_eq!(permission_events.load(Ordering::SeqCst), 0);
    cancel.store(false, Ordering::SeqCst);
    tokio::task::spawn_blocking(move || blocker.execute_batch("ROLLBACK").unwrap())
        .await
        .unwrap();
    replay_pending_project_deferrals(&controller, &store, &admission.io)
        .await
        .unwrap();

    assert!(controller.project_deferral_retry_due().is_none());
    assert_eq!(permission_events.load(Ordering::SeqCst), 1);
    publish_project_deferrals(None, &store, &admission.io, &retained)
        .await
        .unwrap();
    assert_eq!(permission_events.load(Ordering::SeqCst), 1);
    drop(admission);
    tokio::task::spawn_blocking(move || {
        assert!(store.deferred_permission_dirs().unwrap().is_empty());
        drop(store);
        home.close().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stopping_after_a_session_commits_keeps_its_folder_updates() {
    let id = "stopped-folder-update";
    let (home, store, write_fence, log, policy, mut arrivals, hooks) =
        tokio::task::spawn_blocking(move || {
            let home = tempfile::tempdir().unwrap();
            let store = Store::open_in_memory(home.path()).unwrap();
            let log = fixture_log(home.path(), id);
            let (entered, arrivals) = mpsc::unbounded_channel();
            let hooks = Arc::new(PreparationHooks {
                stage: PreparationStage::DeferralPublication,
                blocked: HashSet::from([id.to_owned()]),
                panic: HashSet::new(),
                panic_once: AtomicBool::new(false),
                entered,
                release: Semaphore::new(0),
            });
            let policy = policy(&store, home.path(), Some(hooks.clone()));
            let write_fence = store.capture_destructive_write_epoch();
            (home, store, write_fence, log, policy, arrivals, hooks)
        })
        .await
        .unwrap();
    let controller = ScanController::default();
    let mut admission = writer_with_fence(&store, write_fence);
    let AdmissionIo::Test { cancel, .. } = &admission.io else {
        unreachable!();
    };
    let cancel = Arc::clone(cancel);
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    let (title_sender, titles) = mpsc::channel(1);
    drop(title_sender);
    sender.send(batch(vec![log])).await.unwrap();
    drop(sender);

    let (described, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(
            run_with_titles(
                finite,
                live,
                titles,
                None,
                Some(&controller),
                &policy,
                &mut admission
            ),
            async {
                assert_eq!(arrivals.recv().await.as_deref(), Some(id));
                assert!(controller.project_deferral_retry_due().is_none());
                cancel.store(true, Ordering::SeqCst);
                hooks.release.add_permits(1);
            },
        )
    })
    .await
    .unwrap();
    assert_eq!(described.records.len(), 1);
    assert!(controller.project_deferral_retry_due().is_some());
    cancel.store(false, Ordering::SeqCst);
    replay_pending_project_deferrals(&controller, &store, &admission.io)
        .await
        .unwrap();
    assert!(controller.project_deferral_retry_due().is_none());
    drop(admission);
    tokio::task::spawn_blocking(move || {
        drop(store);
        home.close().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn a_read_only_folder_replay_reports_storage_health_and_clears_the_retry() {
    let (home, store, write_fence, generation) = tokio::task::spawn_blocking(|| {
        let home = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(home.path()).unwrap();
        let generation = store.repository_policy_snapshot().unwrap().generation;
        store
            .lock()
            .pragma_update(None, "query_only", true)
            .unwrap();
        let write_fence = store.capture_destructive_write_epoch();
        (home, store, write_fence, generation)
    })
    .await
    .unwrap();
    let controller = ScanController::default();
    *controller.pending_project_deferrals() = Some(ProjectDeferralRetry {
        batch: Arc::new(PendingProjectDeferrals {
            policy_generation: generation,
            changes: HashMap::from([(
                SessionKey::new("native", AgentKind::Claude.slug(), "folder-update"),
                (
                    Incarnation(1),
                    Some(DeferredProtectedPath {
                        cwd: home.path().join("Documents/project").display().to_string(),
                        protected_dir: "Documents".to_owned(),
                    }),
                ),
            )]),
            source_refresh: false,
            publication: Mutex::new(()),
        }),
        due: tokio::time::Instant::now(),
    });
    let app = tauri::test::mock_app();
    app.manage(storage_health::StorageHealth::default());
    let health = app.state::<storage_health::StorageHealth>();
    let mut io = writer_with_fence(&store, write_fence).io;
    let AdmissionIo::Test { storage_app, .. } = &mut io else {
        unreachable!();
    };
    *storage_app = Some(app.handle().clone());

    let error = replay_pending_project_deferrals(&controller, &store, &io)
        .await
        .unwrap_err();
    assert_eq!(
        error
            .downcast_ref::<rusqlite::Error>()
            .and_then(rusqlite::Error::sqlite_error_code),
        Some(rusqlite::ErrorCode::ReadOnly)
    );
    assert!(controller.project_deferral_retry_due().is_none());
    let failure = health.status();
    assert_eq!(failure.operation, Some(StorageOperation::FolderPermissions));
    assert!(failure.message.as_deref().unwrap().contains("Check access"));
    io.note_written(StorageOperation::SessionIndex);
    assert_eq!(health.status(), failure);
    tokio::task::spawn_blocking(move || {
        drop(store);
        home.close().unwrap();
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn stale_queued_project_result_skips_git_and_preserves_existing_record() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    store.grant_dir("Documents").unwrap();
    let log = fixture_log(home.path(), "stale-project");
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    sender.send(batch(vec![log.clone()])).await.unwrap();
    drop(sender);
    let initial_policy = policy(&store, home.path(), None);
    let mut initial_writer = writer(&store);
    run(finite, live, None, &initial_policy, &mut initial_writer).await;
    initial_writer.finish().unwrap();
    let key = SessionKey::new("native", AgentKind::Claude.slug(), "stale-project");
    let previous = store.session(&key).unwrap().unwrap();

    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage: PreparationStage::Git,
        blocked: HashSet::from([log.source_label()]),
        panic: HashSet::new(),
        panic_once: AtomicBool::new(false),
        entered,
        release: Semaphore::new(0),
    });
    let policy = policy(&store, home.path(), Some(hooks.clone()));
    let mut writer = writer(&store);
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    sender.send(batch(vec![log])).await.unwrap();
    drop(sender);
    let control = async {
        arrivals.recv().await.unwrap();
        store.revoke_dir_grant("Documents").unwrap();
        hooks.release.add_permits(1);
    };
    let events = crate::trace_capture::LogCapture::default();
    let _capture = tracing::subscriber::set_default(events.clone());
    let (described, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run(finite, live, None, &policy, &mut writer), control)
    })
    .await
    .unwrap();

    assert!(events.events("git_command_started").is_empty());
    assert!(described.records.is_empty());
    assert!(described.rejected.is_empty());
    assert_eq!(store.session(&key).unwrap(), Some(previous));
}

#[tokio::test]
async fn opencode_metadata_and_parser_reset_claim_commit_while_strict_hash_is_blocked() {
    for parser_revision in [62, 0] {
        opencode_admission_barrier(false, true, parser_revision).await;
    }
}

#[tokio::test]
async fn opencode_late_strict_hash_cannot_overwrite_a_new_metadata_generation() {
    for parser_revision in [62, 0] {
        opencode_admission_barrier(true, true, parser_revision).await;
    }
}

#[tokio::test]
async fn opencode_completed_snapshot_rechecks_source_before_store_commit() {
    for parser_revision in [62, 0] {
        opencode_admission_barrier(true, false, parser_revision).await;
    }
}

async fn opencode_admission_barrier(
    replace_before_completion: bool,
    persist_new_revision: bool,
    parser_revision: i64,
) {
    use crate::insights_worker::journal::tests::SyntheticJournal;
    let state = tempfile::tempdir().unwrap();
    let home = tempfile::tempdir().unwrap();
    let cwd = home.path().to_str().unwrap();
    let source = SyntheticJournal::new(16);
    source
        .connection
        .execute_batch(
            "ALTER TABLE session ADD COLUMN directory TEXT;
         ALTER TABLE session ADD COLUMN title TEXT;",
        )
        .unwrap();
    let now = unix_now();
    source
        .connection
        .execute(
            "UPDATE session SET directory = ?1, title = 'Synthetic session', time_updated = ?2",
            rusqlite::params![cwd, now * 1000],
        )
        .unwrap();
    let store = Store::open(state.path()).unwrap();
    SyntheticJournal::enable_live(&store, cwd);
    let log = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: source.source(),
        updated_at: Some(now),
        environment: DiscoveryEnvironment::Native,
    };
    let mut old = source.record(cwd);
    old.updated_at_epoch = Some(now - 420);
    old.activity_source = "unknown".into();
    let revision = fingerprint::admission_revision(&log).await.unwrap();
    let prefix = crate::store::selected_source::OPENCODE_DATABASE_CURSOR_PREFIX;
    let mut binding: serde_json::Value =
        serde_json::from_str(revision.strip_prefix(prefix).unwrap()).unwrap();
    binding[3] = serde_json::json!("previous-snapshot");
    old.activity_cursor = format!("{prefix}{binding}");
    old.source_fingerprint = None;
    let key = old.key.clone();
    store
        .upsert_sessions(&[old], &agents::evidence_cohort())
        .unwrap();
    let pending = store.pending_source_fingerprint(&key).unwrap().unwrap();
    assert!(
        store
            .complete_source_fingerprint(&pending, "old-fingerprint", now, || false)
            .unwrap()
    );
    store
        .claim_next_opencode_journal(now - 420, 60)
        .unwrap()
        .unwrap();
    store
        .lock()
        .execute(
            "UPDATE opencode_journal_delivery SET parser_revision = ?1, pending = 0,
                 observed_generation = (SELECT source_generation FROM session
                     WHERE session.environment_key = opencode_journal_delivery.environment_key
                       AND session.agent = opencode_journal_delivery.agent
                       AND session.session_id = opencode_journal_delivery.session_id),
                 next_attempt_at_epoch = NULL, lease_expires_at_epoch = NULL",
            [parser_revision],
        )
        .unwrap();
    drop(store);
    let store = Store::open(state.path()).unwrap();
    assert!(
        store
            .claim_next_opencode_journal(now, 60)
            .unwrap()
            .is_none()
    );
    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage: if replace_before_completion {
            PreparationStage::FingerprintCommit
        } else {
            PreparationStage::Fingerprint
        },
        blocked: HashSet::from([log.source_label()]),
        panic: HashSet::new(),
        panic_once: AtomicBool::new(false),
        entered,
        release: Semaphore::new(0),
    });
    let policy = policy(&store, home.path(), Some(hooks.clone()));
    let mut writer = writer(&store);
    let (sender, finite) = mpsc::channel(1);
    let (live_sender, live) = mpsc::channel(1);
    sender.send(batch(vec![log.clone()])).await.unwrap();
    drop(sender);
    let control = async {
        tokio::time::timeout(Duration::from_secs(10), arrivals.recv())
            .await
            .unwrap()
            .unwrap();
        let key = SessionKey::new("native", "opencode", "native-session");
        let record = store.session(&key).unwrap().unwrap();
        assert_eq!(record.updated_at_epoch, Some(now));
        assert!(record.source_fingerprint.is_none());
        assert!(store.pending_source_fingerprint(&key).unwrap().is_some());
        assert!(
            store
                .claim_next_evidence(&["opencode"], now + 1, 60)
                .unwrap()
                .is_none()
        );
        let claim = store.claim_next_opencode_journal(now + 1, 60).unwrap();
        if parser_revision == 62 {
            let claim =
                claim.expect("the named predecessor can read before the strict hash finishes");
            assert!(claim.cursor().unwrap().is_none());
            assert!(claim.requires_full_read);
        } else {
            assert!(
                claim.is_none(),
                "metadata cannot authorize an unknown parser"
            );
        }
        assert_eq!(
            store
                .lock()
                .query_row(
                    "SELECT parser_revision FROM opencode_journal_delivery",
                    [],
                    |row| row.get::<_, i64>(0),
                )
                .unwrap(),
            parser_revision,
            "only a successful source-page commit can stamp the current parser"
        );
        live_sender
            .send(batch(vec![fixture_log(
                home.path(),
                "live-during-strict-hash",
            )]))
            .await
            .unwrap();
        wait_for_row(&store, "live-during-strict-hash").await;
        if replace_before_completion {
            source
                .connection
                .execute("UPDATE session SET title = 'Replacement title'", [])
                .unwrap();
            if persist_new_revision {
                let mut newer = record;
                newer.activity_cursor = fingerprint::admission_revision(&log).await.unwrap();
                store
                    .upsert_sessions(&[newer], &agents::evidence_cohort())
                    .unwrap();
            }
        }
        hooks.release.add_permits(2);
    };
    tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(run(finite, live, None, &policy, &mut writer), control)
    })
    .await
    .unwrap();
    writer.finish().unwrap();
    let key = SessionKey::new("native", "opencode", "native-session");
    if replace_before_completion {
        assert!(store.pending_source_fingerprint(&key).unwrap().is_some());
        let retry = store.next_source_fingerprint_attempt().unwrap().unwrap();
        assert_eq!(retry, 0, "a changed revision retries without stale backoff");
        recover_at(&store, home.path(), now).await;
    }
    assert!(store.pending_source_fingerprint(&key).unwrap().is_none());
    let revision = fingerprint::admission_revision(&log).await.unwrap();
    let expected = fingerprint::strict_fingerprint(&log, &revision)
        .await
        .unwrap();
    assert_eq!(
        store
            .session(&key)
            .unwrap()
            .unwrap()
            .source_fingerprint
            .as_deref(),
        Some(expected.as_str())
    );
}

async fn recover_at(store: &Store, home: &std::path::Path, epoch: i64) {
    let mut admission = writer(store);
    let AdmissionIo::Test { now, .. } = &admission.io else {
        unreachable!()
    };
    now.store(epoch, Ordering::Release);
    let policy = policy(store, home, None);
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    drop(sender);
    tokio::time::timeout(
        Duration::from_secs(10),
        run(finite, live, None, &policy, &mut admission),
    )
    .await
    .unwrap();
    admission.finish().unwrap();
}

#[tokio::test]
async fn production_owner_recovers_dropped_hash_after_restart_outside_the_activity_cutoff() {
    use crate::insights_worker::journal::tests::SyntheticJournal;
    let state = tempfile::tempdir().unwrap();
    let source = SyntheticJournal::new(16);
    let log = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: source.source(),
        updated_at: Some(1),
        environment: DiscoveryEnvironment::Native,
    };
    let mut record = source.record("/synthetic");
    record.updated_at_epoch = Some(1);
    record.activity_cursor = fingerprint::admission_revision(&log).await.unwrap();
    record.source_fingerprint = None;
    let key = record.key.clone();
    let store = Store::open(state.path()).unwrap();
    store.upsert_sessions(&[record], &["opencode"]).unwrap();
    assert_eq!(
        store
            .claim_source_fingerprints(1000, &HashSet::new(), 2, 1000, || false)
            .unwrap()
            .len(),
        1
    );
    drop(store);
    let store = Store::open(state.path()).unwrap();
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(0));
    recover_at(&store, state.path(), 1000).await;
    let first = store
        .session(&key)
        .unwrap()
        .unwrap()
        .source_fingerprint
        .unwrap();
    assert!(store.pending_source_fingerprint(&key).unwrap().is_none());
    let old_claim = store
        .claim_next_evidence(&["opencode"], 1000, 60)
        .unwrap()
        .unwrap();
    let admission = fingerprint::admission_revision(&log).await.unwrap();
    source
        .connection
        .execute(
            "UPDATE message SET data = json_set(data, '$.tokens.input', 2)",
            [],
        )
        .unwrap();
    assert_eq!(
        fingerprint::admission_revision(&log).await.unwrap(),
        admission
    );
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(1300));
    recover_at(&store, state.path(), 1299).await;
    assert_eq!(
        store
            .session(&key)
            .unwrap()
            .unwrap()
            .source_fingerprint
            .as_deref(),
        Some(first.as_str())
    );
    recover_at(&store, state.path(), 1300).await;
    assert_ne!(
        store
            .session(&key)
            .unwrap()
            .unwrap()
            .source_fingerprint
            .unwrap(),
        first
    );
    assert!(
        store
            .claim_next_evidence(&["opencode"], 1329, 60)
            .unwrap()
            .is_none()
    );
    let new_claim = store
        .claim_next_evidence(&["opencode"], 1330, 60)
        .unwrap()
        .unwrap();
    assert!(new_claim.source_generation > old_claim.source_generation);
}

#[tokio::test]
async fn production_owner_retries_failed_hash_with_backoff_after_checkpoint() {
    use crate::insights_worker::journal::tests::SyntheticJournal;
    let state = tempfile::tempdir().unwrap();
    let source = SyntheticJournal::new(16);
    let log = SessionLog {
        agent_type: AgentKind::OpenCode,
        source: source.source(),
        updated_at: Some(1),
        environment: DiscoveryEnvironment::Native,
    };
    let mut record = source.record("/synthetic");
    record.updated_at_epoch = Some(1);
    record.activity_cursor = fingerprint::admission_revision(&log).await.unwrap();
    record.source_fingerprint = None;
    let key = record.key.clone();
    let store = Store::open(state.path()).unwrap();
    store.upsert_sessions(&[record], &["opencode"]).unwrap();
    source
        .connection
        .execute_batch("ALTER TABLE message RENAME TO unavailable_message")
        .unwrap();
    recover_at(&store, state.path(), 1000).await;
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(1001));
    assert!(store.pending_source_fingerprint(&key).unwrap().is_some());
    recover_at(&store, state.path(), 1000).await;
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(1001));
    source
        .connection
        .execute_batch(
            "ALTER TABLE unavailable_message RENAME TO message; PRAGMA wal_checkpoint(TRUNCATE);",
        )
        .unwrap();
    recover_at(&store, state.path(), 1001).await;
    assert!(store.pending_source_fingerprint(&key).unwrap().is_none());
}

#[tokio::test]
async fn production_restart_recovers_the_early_v80_pending_source_shape() {
    recover_early_v80_source_at(1000, true).await;
}

#[tokio::test]
async fn production_restart_does_not_readmit_an_expired_source_during_fingerprint_recovery() {
    recover_early_v80_source_at(CURRENT_WINDOW_SECS + 2, false).await;
}

async fn recover_early_v80_source_at(now: i64, recent: bool) {
    use crate::insights_worker::journal::tests::SyntheticJournal;
    let state = tempfile::tempdir().unwrap();
    let source = SyntheticJournal::new(16);
    source.connection.execute_batch(
        "ALTER TABLE session ADD COLUMN directory TEXT; ALTER TABLE session ADD COLUMN title TEXT;"
    ).unwrap();
    source
        .connection
        .execute(
            "UPDATE session SET directory = ?1, title = 'Recovered fixture'",
            [state.path().to_str().unwrap()],
        )
        .unwrap();
    let mut record = source.record(state.path().to_str().unwrap());
    record.updated_at_epoch = Some(1);
    record.source_fingerprint = None;
    record.activity_cursor = format!(
        "opencode-admission-v1:{}",
        serde_json::json!([format!(
            "providerDb:{}:native-session",
            source.path.display()
        )])
    );
    let key = record.key.clone();
    let store = Store::open(state.path()).unwrap();
    store.upsert_sessions(&[record], &["opencode"]).unwrap();
    drop(store);
    let connection = rusqlite::Connection::open(crate::store::database_path(state.path())).unwrap();
    connection
        .execute_batch(
            "DROP INDEX session_fingerprint_due;
         ALTER TABLE session DROP COLUMN fingerprint_source_path;
         ALTER TABLE session DROP COLUMN fingerprint_checked_at_epoch;
         ALTER TABLE session DROP COLUMN fingerprint_next_attempt_at_epoch;
         ALTER TABLE session DROP COLUMN fingerprint_retry_count;
         ALTER TABLE session DROP COLUMN fingerprint_in_flight;",
        )
        .unwrap();
    drop(connection);
    let store = Store::open(state.path()).unwrap();
    assert_eq!(store.next_source_fingerprint_attempt().unwrap(), Some(0));
    recover_at(&store, state.path(), now).await;
    let legacy = store.session(&key).unwrap().unwrap();
    assert!(legacy.activity_cursor.starts_with("opencode-admission-v1:"));
    assert!(legacy.source_fingerprint.is_none());
    let scoped_key = opencode_database_test_key(&source.path, "native-session");
    if !recent {
        assert!(store.session(&scoped_key).unwrap().is_none());
        return;
    }
    let recovered = store.session(&scoped_key).unwrap().unwrap();
    assert!(
        recovered
            .activity_cursor
            .starts_with("opencode-admission-v2:")
    );
    assert!(recovered.source_fingerprint.unwrap().starts_with("sv1:db:"));
}

async fn wait_for_row(store: &Store, id: &str) {
    let key = id.to_owned();
    tokio::time::timeout(Duration::from_secs(10), async {
        while !store_task(store, {
            let key = key.clone();
            move |store| {
                Ok(store
                    .session_records()?
                    .values()
                    .any(|record| record.key.session_id == key))
            }
        })
        .await
        .unwrap()
        {
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the live row commits while background work stays blocked");
}

async fn barrier_live_commit(stage: PreparationStage) {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let background = (0..16)
        .map(|index| fixture_log(home.path(), &format!("background-{index}")))
        .collect::<Vec<_>>();
    let live_log = fixture_log(home.path(), "live");
    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage,
        blocked: background.iter().map(SessionLog::source_label).collect(),
        panic: HashSet::new(),
        panic_once: AtomicBool::new(false),
        entered,
        release: Semaphore::new(0),
    });
    let policy = policy(&store, home.path(), Some(hooks.clone()));
    let mut writer = writer(&store);
    let (finite_sender, finite) = mpsc::channel(2);
    let (live_sender, live) = mpsc::channel(2);
    finite_sender.send(batch(background)).await.unwrap();
    let control = async {
        for _ in 0..15 {
            tokio::time::timeout(Duration::from_secs(10), arrivals.recv())
                .await
                .unwrap()
                .unwrap();
        }
        assert!(
            arrivals.try_recv().is_err(),
            "the sixteenth background slot stays reserved"
        );
        live_sender.send(batch(vec![live_log])).await.unwrap();
        wait_for_row(&store, "live").await;
        assert_eq!(store.session_records().unwrap().len(), 1);
        hooks.release.add_permits(16);
        drop(finite_sender);
    };
    let (described, ()) = tokio::time::timeout(Duration::from_secs(20), async {
        tokio::join!(run(finite, live, None, &policy, &mut writer), control)
    })
    .await
    .unwrap();
    writer.finish().unwrap();
    assert_eq!(
        described.records.len(),
        16,
        "live work does not enter finite coverage"
    );
    assert_eq!(store.session_records().unwrap().len(), 17);
}

#[tokio::test]
async fn live_commits_with_all_background_identity_slots_blocked() {
    barrier_live_commit(PreparationStage::Identity).await;
}

#[tokio::test]
async fn live_commits_with_all_background_filters_blocked() {
    barrier_live_commit(PreparationStage::Filter).await;
}

#[tokio::test]
async fn live_commits_with_all_background_title_lookups_blocked() {
    barrier_live_commit(PreparationStage::Title).await;
}

#[tokio::test]
async fn live_commits_with_all_background_git_lookups_blocked() {
    barrier_live_commit(PreparationStage::Git).await;
}

#[tokio::test]
async fn live_commits_before_discovery_closes_and_outside_the_finite_agent_scope() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let mut writer = writer(&store);
    let policy = policy(&store, home.path(), None);
    let (finite_sender, finite) = mpsc::channel(2);
    let (live_sender, live) = mpsc::channel(2);
    let control = async {
        live_sender
            .send(batch(vec![fixture_log(
                home.path(),
                "live-during-discovery",
            )]))
            .await
            .unwrap();
        wait_for_row(&store, "live-during-discovery").await;
        assert!(
            !finite_sender.is_closed(),
            "finite discovery is still blocked"
        );
        drop(finite_sender);
    };
    let (described, ()) = tokio::join!(run(finite, live, None, &policy, &mut writer), control);
    writer.finish().unwrap();
    assert!(described.records.is_empty());
    let AdmissionIo::Test { reports, .. } = &writer.io else {
        unreachable!()
    };
    let reports = reports.lock().unwrap();
    assert!(reports.iter().any(|report| matches!(report,
        session_lifecycle::Observation::Indexed { sessions, .. } if sessions.iter().any(|session| session.key.session_id == "live-during-discovery")
    )), "unexpected live admission reports: {reports:?}");
}

#[tokio::test]
async fn finite_owner_waits_for_title_producer_handoff() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let mut writer = writer(&store);
    let policy = policy(&store, home.path(), None);
    let (finite_sender, finite) = mpsc::channel(1);
    let (live_sender, live) = mpsc::channel(1);
    let (title_sender, titles) = mpsc::channel(1);
    drop(finite_sender);
    drop(live_sender);

    let owner = run_with_titles(finite, live, titles, None, None, &policy, &mut writer);
    tokio::pin!(owner);
    tokio::select! {
        _ = &mut owner => {
            panic!("finite owner returned before the title producer closed its channel");
        }
        () = tokio::time::sleep(Duration::from_millis(20)) => {}
    }
    drop(title_sender);
    let described = owner.await;
    assert!(described.records.is_empty());
}

#[test]
fn physical_file_identity_tracks_moves_and_replacements_at_the_binding() {
    let home = tempfile::tempdir().unwrap();
    let original = fixture_log(home.path(), "physical-source");
    let mut moved = original.clone();
    let SessionSource::File(path) = &original.source else {
        unreachable!();
    };
    moved.source = SessionSource::File(path.with_file_name("moved.jsonl"));
    let mut replacement = original.clone();
    replacement.updated_at = Some(unix_now() + 1);

    assert_ne!(identity(&original), identity(&moved));
    assert_eq!(identity(&original), identity(&replacement));
}

#[tokio::test]
async fn continuous_equal_and_backward_live_hints_do_not_extend_finite_completion() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let background = fixture_log(home.path(), "finite");
    let mut live_log = fixture_log(home.path(), "continuous-live");
    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage: PreparationStage::Git,
        blocked: HashSet::from([background.source_label()]),
        panic: HashSet::new(),
        panic_once: AtomicBool::new(false),
        entered,
        release: Semaphore::new(0),
    });
    let policy = policy(&store, home.path(), Some(hooks.clone()));
    let mut writer = writer(&store);
    let (finite_sender, finite) = mpsc::channel(2);
    let (live_sender, live) = mpsc::channel(2);
    finite_sender.send(batch(vec![background])).await.unwrap();
    let continuous = async {
        let mut turn = 0;
        loop {
            live_log.updated_at = Some(if turn % 2 == 0 { 100 } else { 99 });
            if live_sender
                .send(batch(vec![live_log.clone()]))
                .await
                .is_err()
            {
                break;
            }
            turn += 1;
            tokio::task::yield_now().await;
        }
        turn
    };
    let control = async {
        arrivals.recv().await.unwrap();
        wait_for_row(&store, "continuous-live").await;
        hooks.release.add_permits(1);
        drop(finite_sender);
    };
    let (described, (), turns) = tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(
            run(finite, live, None, &policy, &mut writer),
            control,
            continuous
        )
    })
    .await
    .unwrap();
    writer.finish().unwrap();
    assert_eq!(described.records.len(), 1);
    assert_eq!(described.records[0].key.session_id, "finite");
    assert!(turns > 1);
}

#[tokio::test]
async fn panic_releases_physical_identity_for_a_pending_dirty_refresh() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let log = fixture_log(home.path(), "panic-then-refresh");
    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage: PreparationStage::Identity,
        blocked: HashSet::from([log.source_label()]),
        panic: HashSet::from([log.source_label()]),
        panic_once: AtomicBool::new(true),
        entered,
        release: Semaphore::new(0),
    });
    let policy = policy(&store, home.path(), Some(hooks.clone()));
    let mut writer = writer(&store);
    let (finite_sender, finite) = mpsc::channel(2);
    let (live_sender, live) = mpsc::channel(2);
    finite_sender.send(batch(vec![log.clone()])).await.unwrap();
    let control = async {
        arrivals.recv().await.unwrap();
        live_sender.send(batch(vec![log])).await.unwrap();
        hooks.release.add_permits(2);
        arrivals.recv().await.unwrap();
        wait_for_row(&store, "panic-then-refresh").await;
        drop(finite_sender);
    };
    tokio::time::timeout(Duration::from_secs(15), async {
        tokio::join!(run(finite, live, None, &policy, &mut writer), control)
    })
    .await
    .unwrap();
    assert!(
        writer.finish().is_err(),
        "the panic remains an explicit failed pass"
    );
}

#[tokio::test]
async fn cancellation_aborts_blocked_preparation_and_fences_late_results() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(home.path()).unwrap();
    let log = fixture_log(home.path(), "cancelled");
    let (entered, mut arrivals) = mpsc::unbounded_channel();
    let hooks = Arc::new(PreparationHooks {
        stage: PreparationStage::Git,
        blocked: HashSet::from([log.source_label()]),
        panic: HashSet::new(),
        panic_once: AtomicBool::new(false),
        entered,
        release: Semaphore::new(0),
    });
    let policy = policy(&store, home.path(), Some(hooks.clone()));
    let mut writer = writer(&store);
    let AdmissionIo::Test { cancel, .. } = &writer.io else {
        unreachable!()
    };
    let cancel = cancel.clone();
    let (finite_sender, finite) = mpsc::channel(2);
    let (_live_sender, live) = mpsc::channel(2);
    finite_sender.send(batch(vec![log])).await.unwrap();
    let control = async {
        arrivals.recv().await.unwrap();
        cancel.store(true, Ordering::SeqCst);
    };
    let (described, ()) = tokio::time::timeout(Duration::from_secs(10), async {
        tokio::join!(run(finite, live, None, &policy, &mut writer), control)
    })
    .await
    .unwrap();
    hooks.release.add_permits(1);
    tokio::task::yield_now().await;
    assert!(described.records.is_empty());
    assert!(store.session_records().unwrap().is_empty());
}
