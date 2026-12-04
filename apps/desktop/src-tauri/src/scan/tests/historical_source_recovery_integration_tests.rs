use super::*;

#[tokio::test]
async fn claude_desktop_manifest_requeues_evidence_when_transcript_returns() {
    use crate::insights_worker::EVIDENCE_ERROR_SOURCE_MISSING;
    use crate::store::{EvidenceFailure, EvidenceStatus};
    use antiburn_local::discovery::agents::claude::discover_recent_in_fixture_home;
    use antiburn_local::discovery::app_config_dir_in;

    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let store = Store::open_in_memory(home).unwrap();
    let session_id = "22222222-2222-4222-8222-222222222222";
    let agent = AgentKind::Claude.slug();
    let key = SessionKey::new("native", agent, session_id);
    let manifest_dir = app_config_dir_in("Claude", home)
        .join("claude-code-sessions")
        .join("workspace")
        .join("window");
    tokio::fs::create_dir_all(&manifest_dir).await.unwrap();
    tokio::fs::write(
        manifest_dir.join("local_session.json"),
        serde_json::json!({
            "sessionId": "local-session",
            "cliSessionId": session_id,
            "cwd": home,
        })
        .to_string(),
    )
    .await
    .unwrap();

    let now = unix_now();
    let logs = discover_recent_in_fixture_home(home, now, CURRENT_WINDOW_SECS).await;
    let scanned = scan_without_watcher(&store, home, None, logs).await;
    let [session] = scanned.records.as_slice() else {
        panic!("expected one Claude Desktop session");
    };
    assert_eq!(session.key, key);
    assert_eq!(session.source_kind, "inline");
    let claim = store
        .claim_next_evidence(&[agent], now, 60)
        .unwrap()
        .unwrap();
    assert_eq!(claim.key, key);
    assert!(
        store
            .fail_evidence(
                &claim,
                EvidenceFailure::Failed {
                    revisions: crate::analysis::projection_revisions(),
                },
                EVIDENCE_ERROR_SOURCE_MISSING,
            )
            .unwrap()
    );

    for _ in 0..2 {
        let logs = discover_recent_in_fixture_home(home, unix_now(), CURRENT_WINDOW_SECS).await;
        scan_without_watcher(&store, home, None, logs).await;
        let evidence = store.evidence(&key).unwrap().unwrap();
        assert_eq!(evidence.status, EvidenceStatus::Failed);
        assert_eq!(
            evidence.last_error.as_deref(),
            Some(EVIDENCE_ERROR_SOURCE_MISSING)
        );
        assert!(
            store
                .claim_next_evidence(&[agent], unix_now(), 60)
                .unwrap()
                .is_none()
        );
    }

    let transcript = fixture_log(home, session_id);
    let logs = discover_recent_in_fixture_home(home, unix_now(), CURRENT_WINDOW_SECS).await;
    scan_without_watcher(&store, home, None, logs).await;
    let sessions = store.session_records().unwrap();
    assert_eq!(sessions.len(), 1);
    let session = sessions.values().next().unwrap();
    assert_eq!(session.key, key);
    assert_eq!(session.source_kind, "file");
    assert_eq!(
        tokio::fs::canonicalize(&session.source_label)
            .await
            .unwrap(),
        tokio::fs::canonicalize(transcript.source_label())
            .await
            .unwrap()
    );
    let retry = store
        .claim_next_evidence(&[agent], unix_now(), 60)
        .unwrap()
        .unwrap();
    assert_eq!(retry.key, key);
}

/// Feed only finite discovery results so the owner receives no watcher hints.
async fn scan_without_watcher(
    store: &Store,
    home: &std::path::Path,
    cutoff: Option<i64>,
    logs: Vec<SessionLog>,
) -> Described {
    let mut scan_policy = policy(store, home, None);
    scan_policy.cutoff = cutoff;
    let mut admission = writer(store);
    let (sender, finite) = mpsc::channel(1);
    let (_live_sender, live) = mpsc::channel(1);
    sender.send(batch(logs)).await.unwrap();
    drop(sender);
    let result = run(finite, live, None, &scan_policy, &mut admission).await;
    admission.finish().unwrap();
    result
}

#[tokio::test]
async fn routine_scan_skips_sessions_older_than_current_window() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path();
    let store = Store::open_in_memory(home).unwrap();
    let now = unix_now();
    let recent = fixture_log(home, "11111111-1111-4111-8111-111111111111");
    let mut older = fixture_log(home, "22222222-2222-4222-8222-222222222222");
    let older_activity = now - 45 * 86_400;
    older.updated_at = Some(older_activity);
    let SessionSource::File(path) = &older.source else {
        unreachable!()
    };
    let mut event: serde_json::Value =
        serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap();
    event["timestamp"] = time::OffsetDateTime::from_unix_timestamp(older_activity)
        .unwrap()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap()
        .into();
    std::fs::write(path, format!("{event}\n")).unwrap();

    let current = scan_without_watcher(
        &store,
        home,
        Some(now - CURRENT_WINDOW_SECS),
        vec![recent.clone(), older],
    )
    .await;
    assert_eq!(current.records.len(), 1);
    assert_eq!(current.records[0].source_label, recent.source_label());
}
