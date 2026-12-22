use super::*;
use crate::cloud::tests::session;
use antiburn_cloud_sync::queue::Queue;

const ID: &str = "12345678-1234-4234-8234-123456789abc";

async fn fixture() -> (tempfile::TempDir, Store, auth::Session) {
    let directory = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&directory);
    let store = Store::open(&profile).unwrap();
    store.initialize_cloud_setup().unwrap();
    Queue::open_desktop(crate::store::database_path(&profile))
        .await
        .unwrap();
    (directory, store, session())
}

fn row(store: &Store, agent: &str, label: &str, kind: &str) -> SessionIdentity {
    let db = store.lock();
    db.execute(
        "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
                              first_seen_at, last_seen_at, incarnation)
         VALUES ('native', ?1, ?2, ?3, ?4, '', '', 1)",
        params![agent, ID, kind, label],
    )
    .unwrap();
    let local = local_source(&db, agent, ID).unwrap().unwrap();
    SessionIdentity {
        agent: agent.into(),
        session_id: ID.into(),
        wsl_distro: None,
        remote_host_id: None,
        source_revision: Some(local_source_revision(&local, ID)),
    }
}

fn delivery(store: &Store, account: &auth::Session, capture: &str, workspace: &str, version: &str) {
    store
        .lock()
        .execute(
            "INSERT INTO sync_deliveries (
             capture_id, issuer, resource, account_id, destination_id, source_id,
             activity_key, activity_at_ms, selection, state, receipt
         ) VALUES (?1, ?2, ?3, ?4, ?5, 'verified-source', ?6, 1,
             CAST(json_object('source_version', ?6, 'locator',
                 json_object('format', 'ClaudeJsonl', 'native_session_id', ?7)) AS BLOB),
             'frozen', NULL)",
            params![
                capture,
                account.iss,
                account.resource,
                account.user.id,
                workspace,
                version,
                ID
            ],
        )
        .unwrap();
}

fn accept(store: &Store, capture: &str) {
    store.lock().execute(
        "UPDATE sync_deliveries SET state = 'accepted', receipt = CAST('{}' AS BLOB) WHERE capture_id = ?1",
        [capture],
    ).unwrap();
}

fn bind(store: &Store, account: &auth::Session, row: &SessionIdentity, version: &str) {
    store
        .lock()
        .execute(
            "INSERT INTO cloud_session_observation_binding VALUES
           (?1, ?2, ?3, 'verified-source', ?4, ?5, ?6, ?7)",
            params![
                account.iss,
                account.resource,
                account.user.id,
                version,
                row.agent,
                row.session_id,
                row.source_revision
            ],
        )
        .unwrap();
}

fn classify(
    db: &Connection,
    account: &auth::Session,
    teams: &TeamAccess,
    transfers: &BTreeSet<String>,
    session: &SessionIdentity,
) -> anyhow::Result<SessionStatus> {
    let tx = db.unchecked_transaction()?;
    let revision = lookup_revision(&tx, &receipt_owner(account))?;
    Ok(super::classify(
        &tx, account, teams, transfers, session, revision,
    )?)
}

fn verified_team(generation: &str) -> TeamWorkspaces {
    TeamWorkspaces::from([(
        "team".into(),
        TeamProof::Verified {
            name: "Design Studio".into(),
            generation: generation.into(),
        },
    )])
}

fn personal_lookup(store: &Store, account: &auth::Session) {
    store
        .lock()
        .execute(
            "INSERT INTO sync_lookup_receipts
         (issuer, resource, account_id, destination_id, membership_generation, source_id,
          activity_sha256, capture_id, source_fingerprint, revision)
         VALUES (?1, ?2, ?3, ?4, NULL, 'verified-source', 'activity', 'lookup', 'fingerprint', 0)",
            params![
                account.iss,
                account.resource,
                account.user.id,
                account.workspace.id
            ],
        )
        .unwrap();
}

#[tokio::test]
async fn lookup_rebinds_after_reindex_only_when_fresh_discovery_succeeds() {
    let (_directory, store, account) = fixture().await;
    let mut session = row(&store, "claude-code", "/tmp/claude/session.jsonl", "file");
    personal_lookup(&store, &account);
    let owner = receipt_owner(&account);
    let old = IndexedBinding {
        key: SessionKey::new("native", "claude-code", ID),
        revision: session.source_revision.clone().unwrap(),
    };
    let save = |binding: &IndexedBinding| {
        save_observation_binding(
            &store.lock(),
            &owner,
            binding,
            "verified-source",
            "lookup-v1:activity",
        )
    };
    assert!(save(&old).unwrap());
    store
        .lock()
        .execute("UPDATE session SET incarnation = 2", [])
        .unwrap();
    let local = local_source(&store.lock(), "claude-code", ID)
        .unwrap()
        .unwrap();
    let current = IndexedBinding {
        key: old.key.clone(),
        revision: local_source_revision(&local, ID),
    };
    session.source_revision = Some(current.revision.clone());
    let status = || {
        classify(
            &store.lock(),
            &account,
            &TeamAccess::Unchecked,
            &BTreeSet::new(),
            &session,
        )
        .unwrap()
        .copy
    };
    assert_eq!(status(), CopyStatus::Local);
    store
        .lock()
        .execute_batch(
            "CREATE TEMP TRIGGER fail_binding BEFORE UPDATE ON cloud_session_observation_binding
         BEGIN SELECT RAISE(ABORT, 'binding unavailable'); END;",
        )
        .unwrap();
    assert!(save(&current).is_err());
    assert_eq!(status(), CopyStatus::Local);
    store
        .lock()
        .execute_batch("DROP TRIGGER fail_binding")
        .unwrap();
    assert!(save(&current).unwrap());
    assert!(!save(&current).unwrap());
    assert!(save(&old).is_err());
    assert_eq!(status(), CopyStatus::Synced);
}

#[tokio::test]
async fn lookup_keeps_the_prior_copy_visible_during_a_title_update() {
    let (_directory, store, account) = fixture().await;
    let session = row(&store, "claude-code", "/tmp/claude/session.jsonl", "file");
    personal_lookup(&store, &account);
    bind(&store, &account, &session, "lookup-v1:activity");
    delivery(
        &store,
        &account,
        "update",
        &account.workspace.id,
        "new-title",
    );
    bind(&store, &account, &session, "new-title");
    let status = classify(
        &store.lock(),
        &account,
        &TeamAccess::Unchecked,
        &BTreeSet::from(["update".into()]),
        &session,
    )
    .unwrap();
    assert!(status.uploading);
    assert_eq!(status.copy, CopyStatus::Synced);
    assert_eq!(status.synced_workspaces, [SessionWorkspace::Personal]);
}

#[tokio::test]
async fn lookup_requires_current_policy_owner_activity_and_index_binding() {
    let (_directory, store, account) = fixture().await;
    let session = row(&store, "claude-code", "/tmp/claude/session.jsonl", "file");
    let read = |account: &auth::Session, teams: &TeamAccess| {
        classify(&store.lock(), account, teams, &BTreeSet::new(), &session).unwrap()
    };
    personal_lookup(&store, &account);
    let personal = || read(&account, &TeamAccess::Unchecked);
    bind(&store, &account, &session, "lookup-v1:other");
    assert_eq!(personal().copy, CopyStatus::Local);
    bind(&store, &account, &session, "lookup-v1:activity");
    assert_eq!(personal().synced_workspaces, [SessionWorkspace::Personal]);
    assert!(!personal().uploading);
    let mut other = account.clone();
    other.user.id.push('x');
    assert_eq!(read(&other, &TeamAccess::Unchecked).copy, CopyStatus::Local);
    store
        .lock()
        .execute("UPDATE sync_lookup_receipts SET revision = 1", [])
        .unwrap();
    assert_eq!(personal().copy, CopyStatus::Local);
    store.lock().execute(
        "UPDATE sync_lookup_receipts SET revision = 0, destination_id = 'team', membership_generation = 'current'", []
    ).unwrap();
    assert!(personal().workspace_check_pending);
    assert_eq!(personal().copy, CopyStatus::Unknown);
    for teams in [TeamWorkspaces::new(), verified_team("old")] {
        assert_eq!(
            read(&account, &TeamAccess::Current(teams)).copy,
            CopyStatus::Local
        );
    }
    let teams = verified_team("current");
    assert_eq!(
        read(&account, &TeamAccess::Current(teams.clone())).copy,
        CopyStatus::Synced
    );
    persist_workspaces(&store, &account, &teams, &|| true).unwrap();
    let saved = TeamAccess::Saved(saved_workspaces(&store, &account).unwrap());
    assert_eq!(read(&account, &saved).copy, CopyStatus::Synced);
    store
        .lock()
        .execute(
            "UPDATE cloud_session_observation_binding SET source_revision = 'old'",
            [],
        )
        .unwrap();
    assert_eq!(read(&account, &saved).copy, CopyStatus::Local);
    store
        .lock()
        .execute("DROP TABLE sync_lookup_receipts", [])
        .unwrap();
    delivery(&store, &account, "local", &account.workspace.id, "one");
    bind(&store, &account, &session, "one");
    accept(&store, "local");
    assert_eq!(personal().copy, CopyStatus::Synced);
}

#[tokio::test]
async fn visible_priority_is_stable_and_scoped_to_recent_native_rows() {
    let (_directory, store, account) = fixture().await;
    let mut session = row(&store, "opencode", "database", "providerDb");
    let owner = receipt_owner(&account);
    let now = Instant::now();
    let mut visible = VisibleSessions::default();
    visible.scope(1, &owner, now);
    for id in ["a", "b", "remote"] {
        session.session_id = OpenCodeDatabaseBinding {
            database_path: PathBuf::from("/test/opencode.db"),
            file_identity: "identity".into(),
        }
        .session_key(id)
        .session_id;
        session.remote_host_id = (id == "remote").then(|| "host".into());
        visible.record(std::slice::from_ref(&session), now);
    }
    let mut ids = ["remote", "b", "c", "a"].map(String::from);
    visible.prioritize(&mut ids);
    assert_eq!(ids, ["b", "a", "remote", "c"]);
    for (generation, owner, at) in [
        (2, owner.clone(), now),
        (
            1,
            PolicyOwner {
                account_id: "other".into(),
                ..owner.clone()
            },
            now,
        ),
        (1, owner.clone(), now + Duration::from_secs(61)),
    ] {
        visible.scope(1, &receipt_owner(&account), now);
        session.remote_host_id = None;
        visible.record(std::slice::from_ref(&session), now);
        visible.scope(generation, &owner, at);
        assert!(visible.requested.is_empty());
    }
}

#[tokio::test]
async fn first_transfer_stays_local_and_later_transfer_keeps_the_personal_receipt() {
    let (_directory, store, account) = fixture().await;
    let row = row(&store, "claude-code", "/tmp/claude/session.jsonl", "file");
    let read = |transfers: BTreeSet<String>| {
        classify(
            &store.lock(),
            &account,
            &TeamAccess::Unchecked,
            &transfers,
            &row,
        )
        .unwrap()
    };
    delivery(&store, &account, "first", &account.workspace.id, "one");
    bind(&store, &account, &row, "one");
    let active = read(BTreeSet::from(["first".into()]));
    assert_eq!(active.copy, CopyStatus::Local);
    assert_eq!(active.upload_workspace, Some(SessionWorkspace::Personal));
    assert!(!read(BTreeSet::new()).uploading);

    accept(&store, "first");
    delivery(&store, &account, "later", &account.workspace.id, "two");
    bind(&store, &account, &row, "two");
    let active = read(BTreeSet::from(["later".into()]));
    assert_eq!(active.copy, CopyStatus::Synced);
    assert!(active.uploading);
    let settled = read(BTreeSet::new());
    assert_eq!(settled.synced_workspaces, vec![SessionWorkspace::Personal]);
    assert!(!settled.uploading);

    store
        .lock()
        .execute(
            "UPDATE sync_deliveries SET state = 'cancelled' WHERE capture_id = 'first'",
            [],
        )
        .unwrap();
    assert_eq!(read(BTreeSet::new()).copy, CopyStatus::Local);
}

#[tokio::test]
async fn first_team_transfer_stays_local_during_workspace_timeout() {
    let (_directory, store, account) = fixture().await;
    let row = row(&store, "claude-code", "/tmp/claude/session.jsonl", "file");
    delivery(&store, &account, "first", "team", "one");
    bind(&store, &account, &row, "one");
    let read = |teams: &TeamAccess, active: &str| {
        classify(
            &store.lock(),
            &account,
            teams,
            &BTreeSet::from([active.into()]),
            &row,
        )
        .unwrap()
    };
    let timed_out =
        classify_workspace_result(&store, &account, || None, Err(auth::Failure::Offline)).unwrap();
    for access in [&TeamAccess::Unchecked, &timed_out] {
        let status = read(access, "first");
        assert_eq!(status.copy, CopyStatus::Local);
        assert!(status.workspace_check_pending);
        assert!(!status.uploading);
        assert_eq!(status.upload_workspace, None);
    }

    let current = TeamAccess::Current(verified_team("current"));
    let status = read(&current, "first");
    assert_eq!(status.copy, CopyStatus::Local);
    assert!(status.uploading);

    accept(&store, "first");
    delivery(&store, &account, "later", "team", "two");
    bind(&store, &account, &row, "two");
    assert_eq!(read(&timed_out, "later").copy, CopyStatus::Unknown);
    let status = read(&current, "later");
    assert_eq!(status.copy, CopyStatus::Synced);
    assert!(status.uploading);
}

#[tokio::test]
async fn retained_receipt_needs_the_same_indexed_source_snapshot_and_service() {
    let (_directory, store, account) = fixture().await;
    let mut row = row(&store, "claude-code", "/tmp/claude/session.jsonl", "file");
    let read = |account: &auth::Session, row: &SessionIdentity| {
        classify(
            &store.lock(),
            account,
            &TeamAccess::Unchecked,
            &BTreeSet::new(),
            row,
        )
        .unwrap()
        .copy
    };
    let key = crate::store::SessionKey::new("native", "claude-code", ID);
    let [(old_row, old_incarnation)] = store
        .activity_records_for_session_keys(std::slice::from_ref(&key))
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(
        activity_source_revision(&old_row, old_incarnation),
        row.source_revision
    );

    delivery(&store, &account, "retained", &account.workspace.id, "one");
    accept(&store, "retained");
    assert_eq!(read(&account, &row), CopyStatus::Unknown);
    let owner = PolicyOwner {
        issuer: account.iss.clone(),
        resource: account.resource.clone(),
        account_id: account.user.id.clone(),
    };
    let mut indexed = IndexedBinding {
        key: key.clone(),
        revision: row.source_revision.clone().unwrap(),
    };
    let matches = |binding: &IndexedBinding, version: &str| {
        binding
            .matches_version(&store.lock(), &owner, "verified-source", version)
            .unwrap()
    };
    assert!(!matches(&indexed, "one"));
    assert!(
        save_observation_binding(&store.lock(), &owner, &indexed, "verified-source", "one")
            .unwrap()
    );
    assert!(matches(&indexed, "one"));
    assert!(!matches(&indexed, "two"));
    assert_eq!(read(&account, &row), CopyStatus::Synced);
    let mut different_service = account.clone();
    different_service.resource = "https://other.example.test".into();
    assert_eq!(read(&different_service, &row), CopyStatus::Local);

    store
        .lock()
        .execute(
            "UPDATE session SET incarnation = 2 WHERE session_id = ?1",
            [ID],
        )
        .unwrap();
    assert_eq!(read(&account, &row), CopyStatus::Unknown);
    let [(new_row, new_incarnation)] = store
        .activity_records_for_session_keys(&[key])
        .unwrap()
        .try_into()
        .unwrap();
    row.source_revision = activity_source_revision(&new_row, new_incarnation);
    indexed.revision = row.source_revision.clone().unwrap();
    assert!(
        !save_observation_binding(&store.lock(), &owner, &indexed, "verified-source", "one")
            .unwrap()
    );
    assert!(!matches(&indexed, "one"));
    assert_ne!(
        row.source_revision,
        activity_source_revision(&old_row, old_incarnation)
    );
    assert_eq!(read(&account, &row), CopyStatus::Unknown);
    row.source_revision = None;
    assert_eq!(read(&account, &row), CopyStatus::Unknown);
    row.wsl_distro = Some("Ubuntu".into());
    assert_eq!(read(&account, &row), CopyStatus::Local);
}

#[tokio::test]
async fn opencode_receipt_repair_requires_the_original_key_and_incarnation() {
    let (directory, store, account) = fixture().await;
    let mut session = row(
        &store,
        "opencode",
        &opencode_v2_source_label(ID),
        "providerDb",
    );
    let set_locator = |identity: &str| {
        let cursor = format!(
            "opencode-admission-v2:{}",
            serde_json::json!([
                directory.path().join("opencode.db"),
                ID,
                identity,
                "revision"
            ])
        );
        let db = store.lock();
        db.execute(
            "UPDATE session SET activity_cursor = ?1 WHERE session_id = ?2",
            params![cursor, ID],
        )
        .unwrap();
        local_source(&db, "opencode", ID).unwrap().unwrap()
    };
    let old = set_locator("1:42");
    session.source_revision = Some(local_source_revision(&old, ID));
    delivery(&store, &account, "accepted", &account.workspace.id, "one");
    store
        .lock()
        .execute(
            "UPDATE sync_deliveries SET selection = CAST(json_set(CAST(selection AS TEXT),
             '$.locator.format', 'OpenCodeSqliteV2') AS BLOB) WHERE capture_id = 'accepted'",
            [],
        )
        .unwrap();
    bind(&store, &account, &session, "one");
    let current = set_locator("mac-volume:synthetic:42");
    session.source_revision = Some(local_source_revision(&current, ID));
    let status = |account: &auth::Session, session: &SessionIdentity| {
        classify(
            &store.lock(),
            account,
            &TeamAccess::Unchecked,
            &BTreeSet::from(["accepted".into()]),
            session,
        )
        .unwrap()
    };
    let stable = OpenCodeDatabaseBinding::from_activity_cursor(&current.cursor, ID)
        .unwrap()
        .session_key(ID);
    store
        .lock()
        .execute(
            "INSERT INTO opencode_database_alias VALUES (?1, ?2, ?1)",
            params![ID, stable.session_id],
        )
        .unwrap();
    store
        .lock()
        .execute(
            "INSERT INTO opencode_previous_locator VALUES (?1, 1, '1:42')",
            [ID],
        )
        .unwrap();
    assert!(!status(&account, &session).uploading);
    accept(&store, "accepted");
    assert_eq!(status(&account, &session).copy, CopyStatus::Synced);
    let mut other = account.clone();
    other.user.id = "different-account".into();
    assert_eq!(status(&other, &session).copy, CopyStatus::Local);
    for identity in ["mac-volume:other:42", "mac-volume:synthetic:43"] {
        session.source_revision = Some(local_source_revision(&set_locator(identity), ID));
        assert_eq!(status(&account, &session).copy, CopyStatus::Unknown);
    }
    store
        .lock()
        .execute("UPDATE session SET incarnation = 2", [])
        .unwrap();
    session.source_revision = Some(local_source_revision(
        &set_locator("mac-volume:synthetic:42"),
        ID,
    ));
    assert_eq!(status(&account, &session).copy, CopyStatus::Unknown);
}

#[tokio::test]
async fn team_timeout_preserves_last_verified_proof_but_denial_survives_a_failed_write() {
    let (_directory, store, account) = fixture().await;
    let row = row(&store, "claude-code", "/tmp/claude/session.jsonl", "file");
    let teams = verified_team("current");
    let cache = Mutex::new(None);
    assert!(update_workspace_evidence(
        &store,
        &cache,
        1,
        &account,
        1,
        teams.clone(),
        &|| true
    ));
    delivery(&store, &account, "team-capture", "team", "one");
    bind(&store, &account, &row, "one");
    accept(&store, "team-capture");
    let reopen = Store::open(store.state_dir()).unwrap();
    let saved =
        classify_workspace_result(&reopen, &account, || None, Err(auth::Failure::Offline)).unwrap();
    let classify_row = |store: &Store, teams: &TeamAccess| {
        classify(&store.lock(), &account, teams, &BTreeSet::new(), &row).unwrap()
    };
    assert_eq!(
        classify_row(&reopen, &saved).synced_workspaces,
        vec![SessionWorkspace::Team {
            name: Some("Design Studio".into())
        },]
    );

    // The restarted reader used SQLite without populating the workspace cache.
    let cache = Mutex::new(None);
    store
        .lock()
        .execute_batch(
            "CREATE TRIGGER fail_workspace_write BEFORE INSERT ON cloud_session_workspace_access
         BEGIN SELECT RAISE(ABORT, 'simulated disk write failure'); END;",
        )
        .unwrap();
    assert!(update_workspace_evidence(
        &store,
        &cache,
        1,
        &account,
        2,
        TeamWorkspaces::new(),
        &|| true
    ));
    let active = TeamAccess::Current(cache.lock().unwrap().as_ref().unwrap().teams.clone());
    assert_eq!(classify_row(&store, &active).copy, CopyStatus::Local);
    drop(store);
    let saved =
        classify_workspace_result(&reopen, &account, || None, Err(auth::Failure::Offline)).unwrap();
    assert_eq!(classify_row(&reopen, &saved).copy, CopyStatus::Unknown);
}

#[tokio::test]
async fn session_sync_workspace_notifications_resume_when_identical_evidence_expires() {
    let (_directory, store, account) = fixture().await;
    let teams = verified_team("current");
    let cache = Mutex::new(None);
    let record = |check| {
        update_workspace_evidence(&store, &cache, 1, &account, check, teams.clone(), &|| true)
    };
    assert!(record(1));
    assert!(!record(2));
    cache.lock().unwrap().as_mut().unwrap().checked_at = Instant::now() - WORKSPACE_EVIDENCE_TTL;
    assert!(record(3));
    assert!(!record(4));
}

#[tokio::test]
async fn cursor_cli_requires_the_exact_inline_transcript() {
    use antiburn_cloud_capture::{CaptureSourceKind, Limits};
    let (directory, store, _) = fixture().await;
    let root = crate::cloud::file_sources::provider_test_path(directory.path());
    let cursor = root.join(".cursor");
    let cwd = root.join("work");
    #[cfg(windows)]
    let project_key = cwd.to_str().unwrap().replace([':', '\\'], "-");
    #[cfg(unix)]
    let project_key = cwd
        .to_str()
        .unwrap()
        .trim_start_matches('/')
        .replace('/', "-");
    let transcripts = cursor
        .join("projects")
        .join(project_key)
        .join("agent-transcripts");
    let transcript = transcripts.join(ID).join(format!("{ID}.jsonl"));
    std::fs::create_dir_all(transcript.parent().unwrap()).unwrap();
    std::fs::write(
        &transcript,
        b"{\"role\":\"user\",\"message\":{\"content\":\"Synthetic session\"}}\n",
    )
    .unwrap();
    let workspace = md5::Md5::digest(cwd.to_str().unwrap().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let chat = cursor.join("chats").join(workspace).join(ID);
    std::fs::create_dir_all(&chat).unwrap();
    let metadata = serde_json::json!({
        "schemaVersion": 1,
        "hasConversation": true,
        "cwd": cwd,
    });
    std::fs::write(chat.join("meta.json"), metadata.to_string()).unwrap();
    let candidate =
        antiburn_cloud_capture::reopen_cursor_cli(&transcripts, ID, &Limits::default()).unwrap();
    let locator = SourceLocator {
        pi_parent_ids: Vec::new(),
        format: CaptureSourceKind::CursorCliAgentJsonl,
        location: transcripts,
        native_session_id: ID.into(),
        native_agent_id: None,
        source_scope_id: "cursor".into(),
    };
    row(
        &store,
        "cursor",
        transcript.canonicalize().unwrap().to_str().unwrap(),
        "inline",
    );
    assert!(
        indexed_binding(&store, &locator, &candidate, &locator.location)
            .unwrap()
            .is_some()
    );
    store
        .lock()
        .execute(
            "UPDATE session SET source_label = '/tmp/another.jsonl' WHERE session_id = ?1",
            [ID],
        )
        .unwrap();
    assert!(
        indexed_binding(&store, &locator, &candidate, &locator.location)
            .unwrap()
            .is_none()
    );
}
#[test]
fn session_sync_shares_one_timeout_across_adjacent_batches_for_the_same_grant() {
    use std::{cell::Cell, sync::Mutex};

    let principal = session();
    let time = Cell::new(Instant::now());
    let started = time.get();
    let timeout = Mutex::new(None);
    let calls = Cell::new(0);
    let fail = || {
        calls.set(calls.get() + 1);
        time.set(time.get() + Duration::from_secs(15));
        Err(auth::Failure::Offline)
    };
    for _ in 0..3 {
        assert!(matches!(
            workspace_lookup(&timeout, 7, &principal, || time.get(), fail),
            Err(auth::Failure::Offline)
        ));
    }
    assert_eq!(calls.get(), 1);
    assert_eq!(time.get() - started, Duration::from_secs(15));
    let mut another = principal.clone();
    another.resource = "https://other.example".into();
    assert!(workspace_lookup(&timeout, 7, &another, || time.get(), || Ok(())).is_ok());
    assert!(workspace_lookup(&timeout, 8, &principal, || time.get(), || Ok(())).is_ok());
    time.set(time.get() + WORKSPACE_EVIDENCE_TTL);
    assert!(workspace_lookup(&timeout, 7, &principal, || time.get(), || Ok(())).is_ok());
}

#[test]
fn session_sync_workspace_evidence_expires_and_stays_with_its_grant() {
    let principal = session();
    let now = Instant::now();
    let evidence = WorkspaceEvidence {
        generation: 7,
        principal: principal.clone(),
        checked_at: now,
        check: 1,
        teams: TeamWorkspaces::new(),
        saved: true,
    };
    assert!(evidence.matches(7, &principal));
    assert!(!evidence.matches(8, &principal));
    assert!(evidence.fresh(now));
    assert!(!evidence.fresh(now + WORKSPACE_EVIDENCE_TTL));
    let mut another = principal;
    another.resource = "https://other.example".into();
    assert!(!evidence.matches(7, &another));
}

#[tokio::test]
async fn codex_binding_resolves_the_desktop_key_for_the_exact_store() {
    use antiburn_cloud_capture::{CaptureSourceKind, Limits};
    let (directory, store, _) = fixture().await;
    let root = crate::cloud::file_sources::provider_test_path(directory.path());
    let profile = root.join("profile");
    std::fs::create_dir(&profile).unwrap();
    let file = profile.join(format!("rollout-{ID}.jsonl"));
    std::fs::write(
        &file,
        format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta",
                "payload": { "id": ID, "cwd": profile, "originator": "synthetic", "source": "cli" }
            })
        ),
    )
    .unwrap();
    let candidate = antiburn_cloud_capture::reopen_codex(&file, ID, &Limits::default()).unwrap();
    let raw = SessionKey::new("native", "codex", ID);
    let scoped = raw.for_file_store(&profile);
    row(
        &store,
        "codex",
        root.join("another/file.jsonl").to_str().unwrap(),
        "file",
    );
    store
        .lock()
        .execute(
            "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
                              first_seen_at, last_seen_at, incarnation)
         VALUES ('native', 'codex', ?1, 'file', ?2, '', '', 2)",
            params![scoped.session_id, file.to_str().unwrap()],
        )
        .unwrap();
    let locator = SourceLocator {
        pi_parent_ids: Vec::new(),
        format: CaptureSourceKind::CodexJsonl,
        location: file.clone(),
        native_session_id: ID.into(),
        native_agent_id: None,
        source_scope_id: "codex".into(),
    };
    let binding = indexed_binding(&store, &locator, &candidate, &profile)
        .unwrap()
        .unwrap();
    assert_eq!(binding.key, scoped);
    assert_ne!(binding.key, raw);
}
