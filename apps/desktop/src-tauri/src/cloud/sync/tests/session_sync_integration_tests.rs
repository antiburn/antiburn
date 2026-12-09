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
    };
    let statuses =
        |store: &Store, account: &auth::Session, row: &SessionIdentity, active, teams| {
            let db = store.lock();
            let scopes = read_scopes(&db, account).unwrap();
            classify(&db, account, &scopes, teams, active, row).unwrap()
        };
    let none = Some([].as_slice());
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
        statuses(&store, &account, &row, None, none).copy,
        CopyStatus::Synced
    );
    store.lock().execute(
        "UPDATE cloud_sync_source SET record_json = json_set(record_json, '$.suppressed', json('true'))
         WHERE source_id = ?1", [&personal_capture.source_id],
    ).unwrap();
    let teams = [auth::EligibleWorkspace {
        workspace: auth::Workspace {
            id: "team".into(),
            name: "Example Team".into(),
            kind: auth::WorkspaceKind::Team,
        },
        membership_generation: Some("generation".into()),
        github_organization: None,
    }];
    assert_eq!(
        statuses(&store, &account, &row, None, Some(&teams)).copy,
        CopyStatus::Unknown
    );
    bind_page(&store, &team, [&team_selection].into_iter(), &|| true).unwrap();
    assert_eq!(
        statuses(&store, &account, &row, None, Some(&teams)).copy,
        CopyStatus::Synced
    );
    assert!(statuses(&store, &account, &row, None, None).workspace_check_pending);
    assert_eq!(
        statuses(&store, &account, &row, None, none),
        SessionStatus {
            copy: CopyStatus::Local,
            uploading: false,
            workspace_check_pending: false,
            workspace_check_required: true
        }
    );
    let mut other = account.clone();
    other.resource = "https://other.example".into();
    assert_eq!(
        statuses(&store, &other, &row, None, Some(&teams)).copy,
        CopyStatus::Local
    );
    other = account.clone();
    other.user.id = "other-account".into();
    assert_eq!(
        statuses(&store, &other, &row, None, Some(&teams)).copy,
        CopyStatus::Local
    );
    row.remote_host_id = Some("remote".into());
    assert_eq!(
        statuses(&store, &account, &row, None, Some(&teams)).copy,
        CopyStatus::Local
    );
    row.remote_host_id = None;
    store
        .lock()
        .execute(
            "UPDATE session SET incarnation = 2 WHERE session_id = ?1",
            [id],
        )
        .unwrap();
    bind_page(&store, &team, [&team_selection].into_iter(), &|| true).unwrap();
    assert_eq!(
        statuses(&store, &account, &row, None, Some(&teams)).copy,
        CopyStatus::Unknown
    );
}

#[test]
fn session_sync_workspace_evidence_expires_and_stays_with_its_grant() {
    let principal = session();
    let now = Instant::now();
    let evidence = WorkspaceEvidence {
        generation: 7,
        principal: principal.clone(),
        checked_at: now,
        workspaces: vec![],
    };
    assert!(evidence.for_grant(7, &principal, now).is_some());
    assert!(evidence.for_grant(8, &principal, now).is_none());
    assert!(
        evidence
            .for_grant(7, &principal, now + WORKSPACE_EVIDENCE_TTL)
            .is_none()
    );
    let mut another = principal;
    another.resource = "https://other.example".into();
    assert!(evidence.for_grant(7, &another, now).is_none());
}
