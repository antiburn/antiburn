use super::*;
use crate::policy::{
    Activity, ApprovalId, Coverage, CoverageGap, FolderEvidence, RepositoryId, RetryPermission,
    RouteEvidence, Routing, SourceEvidence, resolve, retry_permission,
};

const DAY: i64 = 86_400 * 1_000;
const START: i64 = 100 * DAY;
const SCOPE: &str = "device/pi/profile-a";

#[test]
fn restart_keeps_an_interrupted_read_as_the_first_possible_observation() {
    let mut db = database();
    let tx = db.transaction().unwrap();
    let interrupted = PolicyStore::begin_observation_at(&tx, "source", START)
        .unwrap()
        .unwrap();
    tx.commit().unwrap();
    let tx = db.transaction().unwrap();
    PolicyStore::recover_observations(&tx).unwrap();
    assert_eq!(
        PolicyStore::record_activity(&tx, &interrupted, "future", START + 1, START + 2),
        Err(PolicyError::StaleObservation)
    );
    let retry = PolicyStore::begin_observation_at(&tx, "source", START + 2)
        .unwrap()
        .unwrap();
    let first = PolicyStore::record_activity(&tx, &retry, "future", START + 1, START + 2).unwrap();
    assert!(!first.verified_at(START + 2));
    PolicyStore::finish_observation(&tx, &retry).unwrap();
    let next = PolicyStore::begin_observation_at(&tx, "source", START + 3)
        .unwrap()
        .unwrap();
    let same = PolicyStore::record_activity(&tx, &next, "future", START + 1, START + 3).unwrap();
    let different =
        PolicyStore::record_activity(&tx, &next, "new-turn", START + 2, START + 3).unwrap();
    assert!(!same.verified_at(START + 3));
    assert!(different.verified_at(START + 3));
}

fn workspace(id: &str) -> Workspace {
    Workspace {
        owner: PolicyOwner {
            resource: "https://capture.example.test".into(),
            issuer: "https://identity.example.test".into(),
            account_id: "account".into(),
        },
        id: id.into(),
        membership_generation: (id == "team").then(|| "membership-1".into()),
    }
}

fn folder(id: &str, dest: &str, origin: Option<&str>) -> FolderChoice {
    FolderChoice {
        id: id.into(),
        parent: None,
        decision: FolderDecision::Approved {
            workspace: workspace(dest),
            source_scopes: [SCOPE.to_owned()].into(),
            inherited: false,
            routes: FolderRoutes::Full {
                origin: origin.map(|repo| RepositoryId(repo.to_owned())),
            },
        },
    }
}

fn choices(folders: impl IntoIterator<Item = FolderChoice>) -> BTreeMap<String, FolderChoice> {
    folders
        .into_iter()
        .map(|folder| (folder.id.clone(), folder))
        .collect()
}

fn access(choices: &BTreeMap<String, FolderChoice>) -> SaveAuthority {
    let mut authority = SaveAuthority::default();
    for choice in choices.values() {
        if let FolderDecision::Approved {
            workspace,
            source_scopes,
            routes,
            ..
        } = &choice.decision
        {
            authority.workspaces.insert(workspace.clone());
            for scope in source_scopes {
                authority
                    .folder_scopes
                    .insert((choice.id.clone(), scope.clone()));
            }
            if let FolderRoutes::Full { origin: Some(repo) } = routes {
                authority.origins.insert(choice.id.clone(), repo.clone());
            }
        }
    }
    authority
}

fn save(
    db: &mut Connection,
    revision: i64,
    proposed: BTreeMap<String, FolderChoice>,
    now: i64,
) -> PolicySnapshot {
    let authority = access(&proposed);
    let tx = db
        .transaction_with_behavior(TransactionBehavior::Immediate)
        .unwrap();
    let policy = PolicyStore::save(
        &tx,
        &workspace("team").owner,
        revision,
        proposed,
        &authority,
        now,
    )
    .unwrap();
    tx.commit().unwrap();
    policy
}

fn database() -> Connection {
    let mut db = Connection::open_in_memory().unwrap();
    PolicyStore::migrate(&mut db).unwrap();
    db
}

fn path(folders: &[&str], origin: Option<&str>) -> FolderEvidence {
    FolderEvidence {
        folders: folders.iter().map(|id| (*id).to_owned()).collect(),
        checkout_origin: origin.map(|repo| RepositoryId(repo.to_owned())),
    }
}

fn read(date: i64, read_at_ms: i64, routes: Vec<RouteEvidence>) -> SourceEvidence {
    SourceEvidence {
        source_scope: SCOPE.into(),
        read_at_ms,
        activity: Some(Activity {
            id: "owned-turn-1".into(),
            unix_millis: date,
            first_read_at_ms: read_at_ms,
        }),
        routes,
        routes_complete: true,
    }
}

fn matches(
    policy: &PolicySnapshot,
    evidence: &SourceEvidence,
) -> BTreeMap<Workspace, BTreeSet<ApprovalId>> {
    let Routing::Matched(found) = resolve(policy, evidence) else {
        panic!("expected complete routing");
    };
    found
}

#[test]
fn applies_each_approval_window_to_the_same_saved_observation() {
    let mut db = database();
    let team = folder("team-folder", "team", None);
    let personal = folder("personal-folder", "personal", None);
    let initial = save(&mut db, 0, choices([team.clone()]), START);
    let later = save(
        &mut db,
        initial.revision,
        choices([team, personal]),
        START + 60 * DAY,
    );
    let routes = vec![
        RouteEvidence::OwnedCwd(path(&["team-folder"], None)),
        RouteEvidence::SuccessfulWrite(path(&["personal-folder"], None)),
    ];

    for (date, expected) in [
        (START - 30 * DAY - 1_000, false),
        (START - 30 * DAY - 1, false),
        (START - 30 * DAY, true),
        (START - 30 * DAY + 1_000, true),
        (START, true),
        (START + DAY, true),
    ] {
        let evidence = read(date, START + 61 * DAY, routes.clone());
        let found = matches(&later, &evidence);
        assert_eq!(found.contains_key(&workspace("team")), expected);
        assert!(!found.contains_key(&workspace("personal")));
        assert_eq!(found, matches(&initial, &evidence));
    }
    let second_window = read(START + 30 * DAY, START + 61 * DAY, routes);
    assert_eq!(matches(&initial, &second_window).len(), 1);
    assert_eq!(matches(&later, &second_window).len(), 2);
}

#[test]
fn uses_exact_folder_boundaries_and_origin_matches() {
    let mut db = database();
    let repository = "https://git.example.test/team/tools/app.git";
    let parent = folder("dev", "personal", None);
    let mut child = folder("app", "team", Some(repository));
    child.parent = Some(parent.id.clone());
    let policy = save(&mut db, 0, choices([parent, child]), START);

    let mut source = read(
        START,
        START,
        vec![RouteEvidence::SuccessfulWrite(path(
            &["app", "dev"],
            Some(repository),
        ))],
    );
    let found = matches(&policy, &source);
    assert_eq!(found.len(), 1);
    assert_eq!(found[&workspace("team")].len(), 2);

    source.routes = vec![RouteEvidence::OwnedCwd(path(
        &["unreviewed-sibling"],
        Some("other"),
    ))];
    assert!(matches(&policy, &source).is_empty());
    source.routes = vec![RouteEvidence::VerifiedCheckoutOrigin(path(
        &["another-checkout"],
        Some(repository),
    ))];
    assert_eq!(matches(&policy, &source)[&workspace("team")].len(), 1);

    source.routes = vec![RouteEvidence::PullRequest(RepositoryId(
        repository.to_owned(),
    ))];
    assert_eq!(matches(&policy, &source)[&workspace("team")].len(), 1);
    source.routes = vec![
        RouteEvidence::RepositoryActivity(RepositoryId(
            "https://git.example.test/team/app.git".into(),
        )),
        RouteEvidence::RepositoryActivity(RepositoryId(
            "https://git.example.test/team/tools/app".into(),
        )),
    ];
    assert!(matches(&policy, &source).is_empty());
}

#[test]
fn origin_support_survives_removal_until_the_last_contributor_is_revoked() {
    let mut db = database();
    let repo = "https://git.example.test/team/app";
    let a = folder("a", "team", Some(repo));
    let b = folder("b", "team", Some(repo));
    let team = workspace("team");
    let initial = save(&mut db, 0, choices([a.clone()]), START);
    let added = save(
        &mut db,
        initial.revision,
        choices([a.clone(), b.clone()]),
        START + DAY,
    );
    let source = read(
        START,
        START + DAY,
        vec![RouteEvidence::OwnedCwd(path(&["b"], Some(repo)))],
    );
    let grants = &matches(&added, &source)[&team];
    assert_eq!(grants.len(), 2);
    let origin = added
        .approvals
        .iter()
        .find(|grant| matches!(grant.rule, ApprovalRule::Origin(_)))
        .unwrap();
    assert_eq!(origin.approved_at_ms, START);
    assert_eq!(origin.folders, ["a".into(), "b".into()].into());

    let removed_b = save(
        &mut db,
        added.revision,
        choices([a.clone()]),
        START + 2 * DAY,
    );
    assert_eq!(matches(&removed_b, &source)[&team], [origin.id].into());
    assert_eq!(
        retry_permission(&removed_b, &team, &source, grants, true),
        RetryPermission::Send
    );
    assert_eq!(
        retry_permission(&removed_b, &team, &source, grants, false),
        RetryPermission::Paused
    );
    let other_source = SourceEvidence {
        source_scope: "other-source".into(),
        ..source.clone()
    };
    assert_eq!(
        retry_permission(&removed_b, &team, &other_source, grants, true),
        RetryPermission::Revoked
    );
    let mut other_membership = team.clone();
    other_membership.membership_generation = Some("membership-2".into());
    assert_eq!(
        retry_permission(&removed_b, &other_membership, &source, grants, true),
        RetryPermission::Revoked
    );

    let none = save(&mut db, removed_b.revision, choices([]), START + 3 * DAY);
    let reapproved = save(&mut db, none.revision, choices([a]), START + 4 * DAY);
    assert_eq!(
        retry_permission(&reapproved, &team, &source, grants, true),
        RetryPermission::Revoked
    );
    let new_grants = &matches(&reapproved, &source)[&team];
    assert!(grants.is_disjoint(new_grants));
    assert!(
        reapproved
            .approvals
            .iter()
            .all(|grant| grant.approved_at_ms == START + 4 * DAY)
    );
}

#[test]
fn child_assignment_blocks_the_enclosing_origin_only_for_the_same_path() {
    let mut db = database();
    let repo = "https://git.example.test/personal/monorepo";
    let root = folder("root", "personal", Some(repo));
    let mut child = folder("child", "team", None);
    child.parent = Some(root.id.clone());
    let policy = save(&mut db, 0, choices([root, child]), START);
    let mut source = read(
        START,
        START,
        vec![RouteEvidence::SuccessfulWrite(path(
            &["child", "root"],
            Some(repo),
        ))],
    );
    assert_eq!(
        matches(&policy, &source).into_keys().collect::<Vec<_>>(),
        [workspace("team")]
    );
    source
        .routes
        .push(RouteEvidence::PullRequest(RepositoryId(repo.into())));
    assert_eq!(matches(&policy, &source).len(), 2);
}

#[test]
fn saved_retry_respects_a_new_child_exclusion_even_with_surviving_grants() {
    let mut db = database();
    let repo = "https://git.example.test/team/monorepo";
    let root = folder("root", "team", Some(repo));
    let initial = save(&mut db, 0, choices([root.clone()]), START);
    let team = workspace("team");
    let source = read(
        START,
        START,
        vec![RouteEvidence::OwnedCwd(path(
            &["child", "root"],
            Some(repo),
        ))],
    );
    let saved = &matches(&initial, &source)[&team];
    assert_eq!(saved.len(), 2);
    let excluded = FolderChoice {
        id: "child".into(),
        parent: Some(root.id.clone()),
        decision: FolderDecision::Excluded,
    };
    let updated = save(
        &mut db,
        initial.revision,
        choices([root, excluded]),
        START + 1,
    );
    assert_eq!(updated.approvals, initial.approvals);
    assert_eq!(
        retry_permission(&updated, &team, &source, saved, true),
        RetryPermission::Revoked
    );
}

#[test]
fn an_unavailable_move_and_a_stale_edit_keep_the_reviewed_child_assignment() {
    let mut db = database();
    let parent = folder("dev", "personal", None);
    let mut child = folder("app", "team", None);
    child.parent = Some(parent.id.clone());
    let initial = save(&mut db, 0, choices([parent.clone(), child]), START);
    let mut moved = folder("app", "personal", None);
    moved.parent = Some(parent.id.clone());
    let proposed = choices([parent, moved]);
    let owner = &workspace("personal").owner;

    let tx = db.transaction().unwrap();
    assert!(matches!(
        PolicyStore::save(
            &tx,
            owner,
            initial.revision,
            proposed.clone(),
            &SaveAuthority::default(),
            START + 1
        ),
        Err(PolicyError::UnavailableChoice)
    ));
    assert!(matches!(
        PolicyStore::save(&tx, owner, 0, proposed.clone(), &access(&proposed), START + 1),
        Err(PolicyError::StaleRevision { current }) if current == initial.revision
    ));
    assert_eq!(PolicyStore::load(&tx, owner).unwrap(), initial);
}

#[test]
fn migration_replays_without_redating_or_widening_legacy_consent() {
    let temp = tempfile::tempdir().unwrap();
    let path_to_db = temp.path().join("runtime.sqlite");
    let mut db = Connection::open(&path_to_db).unwrap();
    let owner = &workspace("team").owner;
    let repo = "https://git.example.test/team/app";
    let other_scope = "device/pi/profile-b";
    let unproved_scope = "device/pi/profile-c";
    let mut proved = folder("proved", "team", Some(repo));
    let FolderDecision::Approved { source_scopes, .. } = &mut proved.decision else {
        unreachable!();
    };
    source_scopes.extend([other_scope.into(), unproved_scope.into()]);
    let rows = [
        LegacyChoice {
            choice: proved,
            proved_cwd_approvals: [(SCOPE.into(), START), (other_scope.into(), START + 1)].into(),
        },
        LegacyChoice {
            choice: folder("unproved", "personal", None),
            proved_cwd_approvals: BTreeMap::new(),
        },
    ];
    PolicyStore::migrate(&mut db).unwrap();
    let tx = db.transaction().unwrap();
    let saved = PolicyStore::import_legacy(&tx, owner, rows.clone()).unwrap();
    assert_eq!(saved.approvals.len(), 2);
    assert_eq!(saved.approvals[0].approved_at_ms, START);
    assert_eq!(saved.approvals[1].approved_at_ms, START + 1);
    assert_eq!(saved.approvals[1].source_scope, other_scope);
    assert!(matches!(
        saved.choices["unproved"].decision,
        FolderDecision::NeedsReview { .. }
    ));
    tx.commit().unwrap();
    drop(db);

    let mut db = Connection::open(&path_to_db).unwrap();
    PolicyStore::migrate(&mut db).unwrap();
    let tx = db.transaction().unwrap();
    assert_eq!(PolicyStore::import_legacy(&tx, owner, rows).unwrap(), saved);
    tx.commit().unwrap();
    let mut source = read(
        START,
        START,
        vec![RouteEvidence::SuccessfulWrite(path(
            &["proved"],
            Some(repo),
        ))],
    );
    assert!(matches(&saved, &source).is_empty());
    source.routes = vec![RouteEvidence::OwnedCwd(path(&["proved"], Some(repo)))];
    assert_eq!(matches(&saved, &source)[&workspace("team")].len(), 1);
    source.source_scope = unproved_scope.into();
    assert!(matches(&saved, &source).is_empty());

    let mut confirmed = saved.choices.clone();
    confirmed.insert("unproved".into(), folder("unproved", "personal", None));
    let updated = save(&mut db, saved.revision, confirmed, START + DAY);
    assert_eq!(updated.approvals[..2], saved.approvals);
    assert!(
        updated.approvals[2..]
            .iter()
            .all(|grant| grant.approved_at_ms == START + DAY)
    );
}

#[test]
fn conflicting_legacy_destinations_keep_only_proved_original_retries() {
    let mut db = database();
    let team = workspace("team");
    let personal = workspace("personal");
    let tx = db.transaction().unwrap();
    let migrated = PolicyStore::import_legacy(
        &tx,
        &team.owner,
        [
            LegacyChoice {
                choice: folder("shared", "team", None),
                proved_cwd_approvals: [(SCOPE.into(), START)].into(),
            },
            LegacyChoice {
                choice: folder("shared", "personal", None),
                proved_cwd_approvals: [(SCOPE.into(), START + DAY)].into(),
            },
            LegacyChoice {
                choice: folder("unrelated", "personal", None),
                proved_cwd_approvals: [(SCOPE.into(), START)].into(),
            },
        ],
    )
    .unwrap();
    tx.commit().unwrap();
    let FolderDecision::LegacyConflict {
        assignments,
        was_excluded: false,
    } = &migrated.choices["shared"].decision
    else {
        panic!("expected conflicting choices to stay visible");
    };
    assert_eq!(
        assignments
            .iter()
            .map(|entry| entry.workspace.clone())
            .collect::<Vec<_>>(),
        [personal.clone(), team.clone()]
    );
    let mut source = read(
        START - 30 * DAY,
        START,
        vec![RouteEvidence::OwnedCwd(path(&["shared"], None))],
    );
    assert!(matches(&migrated, &source).is_empty());
    let mut original = BTreeMap::new();
    for approval in &migrated.approvals {
        if approval.rule == ApprovalRule::OwnedCwd("shared".into()) {
            original.insert(approval.workspace.clone(), approval.id);
        }
    }
    assert_eq!(original.len(), 2);
    let team_grant = [original[&team]].into();
    let personal_grant = [original[&personal]].into();
    assert_eq!(
        retry_permission(&migrated, &team, &source, &team_grant, true),
        RetryPermission::Send
    );
    assert_eq!(
        retry_permission(&migrated, &personal, &source, &personal_grant, true),
        RetryPermission::Revoked
    );
    source.activity.as_mut().unwrap().unix_millis = START;
    assert_eq!(
        retry_permission(&migrated, &personal, &source, &team_grant, true),
        RetryPermission::Revoked
    );
    assert_eq!(
        retry_permission(&migrated, &personal, &source, &personal_grant, true),
        RetryPermission::Send
    );
    source.routes = vec![RouteEvidence::SuccessfulWrite(path(&["shared"], None))];
    assert_eq!(
        retry_permission(&migrated, &team, &source, &team_grant, true),
        RetryPermission::Revoked
    );

    let mut reviewed = migrated.choices.clone();
    reviewed.insert("new".into(), folder("new", "personal", None));
    let updated = save(&mut db, migrated.revision, reviewed, START + DAY);
    source.routes = vec![RouteEvidence::OwnedCwd(path(&["shared"], None))];
    assert_eq!(
        retry_permission(&updated, &team, &source, &team_grant, true),
        RetryPermission::Send
    );
    assert!(matches(&updated, &source).is_empty());
    source.routes = vec![RouteEvidence::OwnedCwd(path(&["unrelated"], None))];
    assert!(matches(&updated, &source).contains_key(&personal));

    let mut reviewed = updated.choices.clone();
    reviewed.insert("shared".into(), folder("shared", "team", None));
    let confirmed = save(&mut db, updated.revision, reviewed, START + 2 * DAY);
    source.routes = vec![RouteEvidence::OwnedCwd(path(&["shared"], None))];
    let destinations = matches(&confirmed, &source);
    assert_eq!(destinations.len(), 1);
    assert!(destinations.contains_key(&team));
    assert_eq!(
        retry_permission(&confirmed, &team, &source, &team_grant, true),
        RetryPermission::Send
    );
    assert_eq!(
        retry_permission(&confirmed, &personal, &source, &personal_grant, true),
        RetryPermission::Revoked
    );
}

#[test]
fn future_activity_stays_unknown_until_the_adapter_proves_new_evidence() {
    let mut db = database();
    let policy = save(&mut db, 0, choices([folder("a", "team", None)]), START);
    let mut source = read(
        START + 1,
        START,
        vec![RouteEvidence::OwnedCwd(path(&["a"], None))],
    );
    let key = "device/pi/profile-a/session";
    let first = begin_observation(&mut db, key);
    let tx = db.transaction().unwrap();
    source.activity =
        Some(PolicyStore::record_activity(&tx, &first, "event-1", START + 1, START).unwrap());
    assert_eq!(resolve(&policy, &source), Routing::UnknownActivity);
    PolicyStore::finish_observation(&tx, &first).unwrap();
    tx.commit().unwrap();

    let reread = begin_observation(&mut db, key);
    let tx = db.transaction().unwrap();
    source.read_at_ms = START + 2;
    source.activity =
        Some(PolicyStore::record_activity(&tx, &reread, "event-1", START + 1, START + 2).unwrap());
    assert_eq!(resolve(&policy, &source), Routing::UnknownActivity);
    assert!(matches!(
        PolicyStore::record_activity(&tx, &reread, "event-1", START, START + 2),
        Err(PolicyError::InvalidActivity)
    ));
    source.activity =
        Some(PolicyStore::record_activity(&tx, &reread, "event-2", START + 1, START + 2).unwrap());
    assert_eq!(matches(&policy, &source).len(), 1);
    source.routes_complete = false;
    assert_eq!(resolve(&policy, &source), Routing::IncompleteEvidence);
    source.source_scope = "unapproved-scope".into();
    assert!(matches(&policy, &source).is_empty());
}

fn begin_observation(db: &mut Connection, key: &str) -> ObservationFence {
    let tx = db.transaction().unwrap();
    let fence = PolicyStore::begin_observation(&tx, key).unwrap().unwrap();
    tx.commit().unwrap();
    fence
}

#[test]
fn observation_token_serializes_readers_and_fences_interrupted_results() {
    let temp = tempfile::tempdir().unwrap();
    let file = temp.path().join("runtime.sqlite");
    let mut first_db = Connection::open(&file).unwrap();
    PolicyStore::migrate(&mut first_db).unwrap();
    let mut second_db = Connection::open(&file).unwrap();
    let key = "device/pi/profile-a/session";
    let first = begin_observation(&mut first_db, key);
    let tx = second_db.transaction().unwrap();
    assert!(PolicyStore::begin_observation(&tx, key).unwrap().is_none());
    tx.commit().unwrap();

    let tx = first_db.transaction().unwrap();
    let future = PolicyStore::record_activity(&tx, &first, "event", START + 1, START).unwrap();
    assert!(!future.verified_at(START));
    PolicyStore::finish_observation(&tx, &first).unwrap();
    tx.commit().unwrap();

    let interrupted = begin_observation(&mut second_db, key);
    drop(second_db);
    let tx = first_db.transaction().unwrap();
    PolicyStore::recover_observations(&tx).unwrap();
    tx.commit().unwrap();

    let current = begin_observation(&mut first_db, key);
    let tx = first_db.transaction().unwrap();
    assert_eq!(
        PolicyStore::finish_observation(&tx, &interrupted),
        Err(PolicyError::StaleObservation)
    );
    assert!(matches!(
        PolicyStore::record_activity(&tx, &interrupted, "event", START + 1, START + 2),
        Err(PolicyError::StaleObservation)
    ));
    let reread =
        PolicyStore::record_activity(&tx, &current, "event", START + 1, START + 2).unwrap();
    assert_eq!(reread, future);
    assert!(!reread.verified_at(START + 2));
}

#[test]
fn coverage_requires_current_results_for_each_approval() {
    let mut db = Connection::open_in_memory().unwrap();
    db.execute_batch(
        "CREATE TABLE cloud_policy_coverage (
             approval_id INTEGER PRIMARY KEY NOT NULL,
             revision INTEGER NOT NULL,
             coverage TEXT NOT NULL
         );",
    )
    .unwrap();
    PolicyStore::migrate(&mut db).unwrap();
    PolicyStore::migrate(&mut db).unwrap();
    let owner = &workspace("team").owner;
    let initial = save(&mut db, 0, choices([folder("a", "team", None)]), START);
    let complete = Coverage {
        discovering: false,
        gaps: BTreeSet::new(),
    };
    let gap = Coverage {
        discovering: false,
        gaps: [CoverageGap::UnknownActivity].into(),
    };

    let tx = db.transaction().unwrap();
    for approval in &initial.approvals {
        tx.execute(
            "INSERT INTO cloud_policy_coverage (approval_id, revision, coverage) VALUES (?1, ?2, ?3)",
            params![approval.id, initial.revision, encode(&complete).unwrap()],
        )
        .unwrap();
    }
    assert!(
        PolicyStore::coverage(&tx, owner, complete.clone())
            .unwrap()
            .discovering
    );
    let scans: Vec<_> = initial
        .approvals
        .iter()
        .map(|approval| {
            PolicyStore::begin_coverage_scan(&tx, owner, initial.revision, approval.id)
                .unwrap()
                .unwrap()
        })
        .collect();
    for scan in &scans {
        assert!(PolicyStore::record_coverage(&tx, scan, &gap).unwrap());
    }
    assert_eq!(
        PolicyStore::coverage(&tx, owner, complete.clone()).unwrap(),
        gap
    );
    for scan in &scans {
        assert!(PolicyStore::record_coverage(&tx, scan, &complete).unwrap());
    }
    assert_eq!(
        PolicyStore::coverage(&tx, owner, complete.clone()).unwrap(),
        complete
    );
    let newer =
        PolicyStore::begin_coverage_scan(&tx, owner, initial.revision, initial.approvals[0].id)
            .unwrap()
            .unwrap();
    assert!(PolicyStore::record_coverage(&tx, &newer, &gap).unwrap());
    assert!(!PolicyStore::record_coverage(&tx, &scans[0], &complete).unwrap());
    assert_eq!(
        PolicyStore::coverage(&tx, owner, complete.clone()).unwrap(),
        gap
    );
    tx.commit().unwrap();

    let added = save(
        &mut db,
        initial.revision,
        choices([folder("a", "team", None), folder("b", "personal", None)]),
        START + 1,
    );
    let tx = db.transaction().unwrap();
    assert_ne!(added.revision, initial.revision);
    assert!(!PolicyStore::record_coverage(&tx, &newer, &complete).unwrap());
    assert!(
        PolicyStore::coverage(&tx, owner, complete)
            .unwrap()
            .discovering
    );
}
