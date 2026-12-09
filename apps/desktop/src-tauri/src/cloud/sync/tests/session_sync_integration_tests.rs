use super::*;
use crate::cloud::tests::session;
use crate::store::cloud_capture::{SourceSelection, sync::ProjectSelection};
use antiburn_cloud_capture::{Limits, discover_claude};
use std::{collections::BTreeMap, fs};

fn add_scope(store: &Store, account: &auth::Session, destination: &str, root: &Path) -> Policy {
    let path = root.to_str().unwrap().to_owned();
    let kind = SourceKind::ClaudeJsonl;
    store
        .save_cloud_sync_policy(
            &account.user.id,
            destination,
            &account.resource,
            &[SourceSelection {
                source_kind: kind,
                path: path.clone(),
            }],
            &[ProjectSelection {
                source_kind: kind,
                source_path: path.clone(),
                project_path: path,
            }],
            &BTreeMap::new(),
        )
        .unwrap()
}

fn accept(db: &Connection, account: &auth::Session, identity: &CaptureIdentity) {
    db.execute(
        "INSERT INTO cloud_sync_source VALUES (?1, ?2, ?3, json_object(
             'resource_origin', ?4, 'observation_key', 'version-1',
             'suppressed', json('false'), 'fingerprint', json_object(
                 'account_id', ?1, 'destination_id', ?2, 'source_id', ?3,
                 'source_fingerprint', ?5)))",
        params![
            identity.account_id,
            identity.destination_id,
            identity.source_id,
            account.resource,
            "a".repeat(64)
        ],
    )
    .unwrap();
    db.execute(
        "INSERT INTO cloud_sync_job VALUES (?1, ?2, ?3, ?4,
            json_object('state', 'accepted', 'issuer_origin', ?5, 'resource_origin', ?6))",
        params![
            identity.capture_id,
            identity.account_id,
            identity.destination_id,
            identity.source_id,
            account.iss,
            account.resource
        ],
    )
    .unwrap();
}

#[test]
fn session_sync_distinguishes_activity_acceptance_and_ambiguous_retained_receipts() {
    let directory = tempfile::tempdir().unwrap();
    let root = directory.path().canonicalize().unwrap().join("sources");
    fs::create_dir(&root).unwrap();
    let id = "12345678-1234-4234-8234-123456789abc";
    let file = root.join(format!("{id}.jsonl"));
    fs::write(&file, b"{}\n").unwrap();
    let candidate = discover_claude(&root, &Limits::default())
        .unwrap()
        .remove(0);
    let account = session();
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    store
        .lock()
        .execute(
            "INSERT INTO session (environment_key, agent, session_id, source_kind, source_label,
                              first_seen_at, last_seen_at, incarnation)
         VALUES ('native', 'claude-code', ?1, 'file', ?2, '', '', 1)",
            params![id, file.to_str().unwrap()],
        )
        .unwrap();
    let personal = add_scope(&store, &account, &account.workspace.id, &root);
    let team = add_scope(&store, &account, "team", &root);
    let for_policy = |policy: &Policy| {
        let scope = policy.roots[0].source_scope_id.clone();
        let candidate = candidate.in_source_scope(&scope).unwrap();
        let identity = CaptureIdentity {
            capture_id: format!("capture-{}", policy.destination_id),
            account_id: account.user.id.clone(),
            destination_id: policy.destination_id.clone(),
            source_id: candidate.source_id().into(),
        };
        (
            Selection {
                candidate,
                scope,
                project: "project".into(),
                observation: "version-1".into(),
                sqlite_generation: None,
                repository_origin: None,
                recorded_paths: vec![],
                folder_group_id: None,
            },
            identity,
        )
    };
    let (personal_selection, personal_capture) = for_policy(&personal);
    let (team_selection, team_capture) = for_policy(&team);
    let mut row = SessionIdentity {
        agent: "claude-code".into(),
        session_id: id.into(),
        wsl_distro: None,
        remote_host_id: None,
        source_revision: None,
    };
    let statuses = |store: &Store,
                    account: &auth::Session,
                    row: &SessionIdentity,
                    active,
                    teams: &TeamAccess| {
        let db = store.lock();
        let scopes = read_scopes(&db, account).unwrap();
        classify(&db, account, &scopes, teams, active, row).unwrap()
    };
    let none = &TeamAccess::Current(TeamWorkspaces::new());
    assert_eq!(
        statuses(&store, &account, &row, None, none).copy,
        CopyStatus::Local
    );
    bind_page(
        &store,
        &personal,
        [&personal_selection].into_iter(),
        &|| true,
    )
    .unwrap();
    assert_eq!(
        statuses(&store, &account, &row, Some(&personal_capture), none),
        SessionStatus {
            copy: CopyStatus::Local,
            uploading: true,
            upload_workspace: Some(SessionWorkspace::Personal),
            synced_workspaces: vec![],
            workspace_check_pending: false,
            workspace_check_required: false
        }
    );
    accept(&store.lock(), &account, &personal_capture);
    assert_eq!(
        statuses(&store, &account, &row, Some(&personal_capture), none),
        SessionStatus {
            copy: CopyStatus::Synced,
            uploading: true,
            upload_workspace: Some(SessionWorkspace::Personal),
            synced_workspaces: vec![SessionWorkspace::Personal],
            workspace_check_pending: false,
            workspace_check_required: false
        }
    );
    let change_fingerprint_source = |source: &str| {
        store
            .lock()
            .execute(
                "UPDATE cloud_sync_source SET record_json =
                     json_set(record_json, '$.fingerprint.source_id', ?1)
                 WHERE source_id = ?2",
                params![source, personal_capture.source_id],
            )
            .unwrap();
    };
    change_fingerprint_source("unrelated");
    assert_eq!(
        statuses(&store, &account, &row, None, none).copy,
        CopyStatus::Unknown
    );
    change_fingerprint_source(&personal_capture.source_id);
    accept(&store.lock(), &account, &team_capture);

    drop(store);
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    assert_eq!(
        statuses(
            &store,
            &account,
            &row,
            None,
            &TeamAccess::Saved(TeamWorkspaces::new())
        )
        .copy,
        CopyStatus::Synced
    );
    store.lock().execute(
        "UPDATE cloud_sync_source SET record_json = json_set(record_json, '$.suppressed', json('true'))
         WHERE source_id = ?1", [&personal_capture.source_id],
    ).unwrap();
    let team_response = Ok(vec![auth::EligibleWorkspace {
        workspace: auth::Workspace {
            id: "team".into(),
            name: "Example Team".into(),
            kind: auth::WorkspaceKind::Team,
        },
        membership_generation: Some("generation".into()),
        github_organization: None,
    }]);
    let verified_teams = team_workspaces(&team_response).unwrap();
    let teams = &TeamAccess::Current(verified_teams.clone());
    let timeout = |store: &Store, account: &auth::Session| {
        classify_workspace_result(store, account, || None, Err(auth::Failure::Offline)).unwrap()
    };
    assert_eq!(
        statuses(&store, &account, &row, None, teams).copy,
        CopyStatus::Unknown
    );
    bind_page(&store, &team, [&team_selection].into_iter(), &|| true).unwrap();
    assert_eq!(
        statuses(&store, &account, &row, None, teams).copy,
        CopyStatus::Synced
    );
    store.lock().execute(
        "UPDATE cloud_sync_source SET record_json = json_set(record_json, '$.suppressed', json('false'))
         WHERE source_id = ?1", [&personal_capture.source_id],
    ).unwrap();
    let multi = statuses(&store, &account, &row, Some(&team_capture), teams);
    assert_eq!(multi.copy, CopyStatus::Synced);
    assert_eq!(
        multi.upload_workspace,
        Some(SessionWorkspace::Team {
            name: Some("Example Team".into())
        })
    );
    assert_eq!(
        multi.synced_workspaces,
        [
            SessionWorkspace::Personal,
            SessionWorkspace::Team {
                name: Some("Example Team".into())
            }
        ]
    );
    store.lock().execute(
        "UPDATE cloud_sync_source SET record_json = json_set(record_json, '$.suppressed', json('true'))
         WHERE source_id = ?1", [&personal_capture.source_id],
    ).unwrap();
    assert!(statuses(&store, &account, &row, None, &TeamAccess::Unchecked).workspace_check_pending);
    let unverified = timeout(&store, &account);
    let unknown = statuses(&store, &account, &row, None, &unverified);
    assert_eq!(unknown.copy, CopyStatus::Unknown);
    assert!(unknown.workspace_check_pending);
    store
        .lock()
        .execute(
            "INSERT INTO cloud_session_workspace_access VALUES (?1, ?2, ?3, ?4, '[\"team\"]')",
            params![
                account.user.id,
                account.iss,
                account.resource,
                account.workspace.id
            ],
        )
        .unwrap();
    let legacy = statuses(&store, &account, &row, None, &timeout(&store, &account));
    assert_eq!(legacy.copy, CopyStatus::Synced);
    assert_eq!(
        legacy.synced_workspaces,
        [SessionWorkspace::Team { name: None }]
    );
    assert!(save_workspaces(&store, &account, &verified_teams, &|| true).unwrap());
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let offline = timeout(&store, &account);
    assert_eq!(
        statuses(&store, &account, &row, Some(&team_capture), &offline),
        SessionStatus {
            copy: CopyStatus::Synced,
            uploading: false,
            upload_workspace: None,
            synced_workspaces: vec![SessionWorkspace::Team {
                name: Some("Example Team".into())
            }],
            workspace_check_pending: false,
            workspace_check_required: true,
        }
    );
    let suppress_team = |suppressed: bool| {
        store
            .lock()
            .execute(
                "UPDATE cloud_sync_source SET record_json =
                json_set(record_json, '$.suppressed', json(?1))
             WHERE source_id = ?2",
                params![suppressed.to_string(), team_capture.source_id],
            )
            .unwrap();
    };
    suppress_team(true);
    assert_eq!(
        statuses(&store, &account, &row, None, &offline).copy,
        CopyStatus::Local
    );
    suppress_team(false);
    let set_job_state = |state: &str| {
        store
            .lock()
            .execute(
                "UPDATE cloud_sync_job SET record_json = json_set(record_json, '$.state', ?1)
             WHERE capture_id = ?2",
                params![state, team_capture.capture_id],
            )
            .unwrap();
    };
    set_job_state("suppressed");
    assert_ne!(
        statuses(&store, &account, &row, None, &offline).copy,
        CopyStatus::Synced
    );
    set_job_state("accepted");
    assert_eq!(
        statuses(&store, &account, &row, None, none),
        SessionStatus {
            copy: CopyStatus::Local,
            uploading: false,
            upload_workspace: None,
            synced_workspaces: vec![],
            workspace_check_pending: false,
            workspace_check_required: true
        }
    );
    let mut other = account.clone();
    other.resource = "https://other.example".into();
    assert_eq!(
        timeout(&store, &other),
        TeamAccess::Saved(TeamWorkspaces::new())
    );
    assert_eq!(
        statuses(&store, &other, &row, None, teams).copy,
        CopyStatus::Local
    );
    other = account.clone();
    other.user.id = "other-account".into();
    assert_eq!(
        timeout(&store, &other),
        TeamAccess::Saved(TeamWorkspaces::new())
    );
    assert_eq!(
        statuses(&store, &other, &row, None, teams).copy,
        CopyStatus::Local
    );
    row.remote_host_id = Some("remote".into());
    assert_eq!(
        statuses(&store, &account, &row, None, teams).copy,
        CopyStatus::Local
    );
    row.remote_host_id = None;

    let cache = std::sync::Mutex::new(None);
    let denied_responses = [Ok(Vec::new()), Err(auth::Failure::Rejected)];
    for denied in denied_responses {
        let older = begin_workspace_check();
        let newer = begin_workspace_check();
        assert!(update_workspace_evidence(
            &store,
            &cache,
            7,
            &account,
            newer,
            team_workspaces(&denied).unwrap(),
            &|| true,
        ));
        assert!(!update_workspace_evidence(
            &store,
            &cache,
            7,
            &account,
            older,
            verified_teams.clone(),
            &|| true,
        ));
        let current = classify_workspace_result(
            &store,
            &account,
            || {
                cache
                    .lock()
                    .unwrap()
                    .as_ref()
                    .map(|evidence| evidence.teams.clone())
            },
            denied.map(|_| ()),
        )
        .unwrap();
        assert_eq!(
            statuses(&store, &account, &row, None, &current).copy,
            CopyStatus::Local
        );
        assert_eq!(
            statuses(&store, &account, &row, None, &timeout(&store, &account)).copy,
            CopyStatus::Unknown,
        );
        update_workspace_evidence(
            &store,
            &cache,
            7,
            &account,
            begin_workspace_check(),
            verified_teams.clone(),
            &|| true,
        );
    }

    row.source_revision = Some(local_source_revision(
        &local_source(&store.lock(), &row.agent, id)
            .unwrap()
            .unwrap(),
        id,
    ));
    let mut replacement = row.clone();
    store
        .lock()
        .execute(
            "UPDATE session SET incarnation = 2 WHERE session_id = ?1",
            [id],
        )
        .unwrap();
    replacement.source_revision = Some(local_source_revision(
        &local_source(&store.lock(), &row.agent, id)
            .unwrap()
            .unwrap(),
        id,
    ));
    assert_ne!(replacement.source_revision, row.source_revision);
    bind_page(&store, &team, [&team_selection].into_iter(), &|| true).unwrap();
    assert_eq!(
        statuses(
            &store,
            &account,
            &replacement,
            None,
            &timeout(&store, &account)
        )
        .copy,
        CopyStatus::Unknown
    );

    let fresh = CaptureIdentity {
        capture_id: "capture-reused-session".into(),
        ..team_capture.clone()
    };
    let binding =
        capture_binding(&store, &team, &team_selection, &team_selection.candidate).unwrap();
    {
        let db = store.lock();
        db.execute(
            "INSERT INTO cloud_sync_job VALUES (?1, ?2, ?3, ?4,
                json_object('state', 'pending', 'issuer_origin', ?5, 'resource_origin', ?6))",
            params![
                fresh.capture_id,
                fresh.account_id,
                fresh.destination_id,
                fresh.source_id,
                account.iss,
                account.resource
            ],
        )
        .unwrap();
        binding.record(&db, &fresh.capture_id).unwrap();
    }
    let active = statuses(&store, &account, &replacement, Some(&fresh), teams);
    assert_eq!(active.copy, CopyStatus::Local);
    assert!(active.uploading);
    {
        let mut db = store.lock();
        let tx = db.transaction().unwrap();
        tx.execute(
            "UPDATE cloud_sync_job SET record_json = json_set(record_json, '$.state', 'accepted')
             WHERE capture_id = ?1",
            [&fresh.capture_id],
        )
        .unwrap();
        tx.execute(
            "UPDATE cloud_sync_source SET record_json = json_set(record_json,
                '$.observation_key', 'version-2', '$.fingerprint.source_fingerprint', ?1)
             WHERE source_id = ?2",
            params!["b".repeat(64), fresh.source_id],
        )
        .unwrap();
        tx.commit().unwrap();
    }
    drop(store);
    let store = Store::open(directory.path()).unwrap();
    store.initialize_cloud_setup().unwrap();
    let offline = timeout(&store, &account);
    assert_eq!(
        statuses(&store, &account, &replacement, None, &offline).copy,
        CopyStatus::Synced
    );
    assert_eq!(
        statuses(&store, &account, &row, None, &offline).copy,
        CopyStatus::Unknown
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
