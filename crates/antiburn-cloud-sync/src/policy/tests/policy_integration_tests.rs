use super::*;
use crate::policy::{
    CoverageGap, FolderEvidence, RepositoryId, RetryPermission, RouteEvidence, Routing,
    SourceEvidence, resolve, retry_permission,
};

const DAY: i64 = 86_400 * 1_000;
const START: i64 = 100 * DAY;
const SCOPE: &str = "device/pi/profile-a";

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
        retry_permission(&removed_b, &team, SCOPE, grants, true),
        RetryPermission::Send
    );
    assert_eq!(
        retry_permission(&removed_b, &team, SCOPE, grants, false),
        RetryPermission::Paused
    );
    assert_eq!(
        retry_permission(&removed_b, &team, "other-source", grants, true),
        RetryPermission::Revoked
    );
    let mut other_membership = team.clone();
    other_membership.membership_generation = Some("membership-2".into());
    assert_eq!(
        retry_permission(&removed_b, &other_membership, SCOPE, grants, true),
        RetryPermission::Revoked
    );

    let none = save(&mut db, removed_b.revision, choices([]), START + 3 * DAY);
    let reapproved = save(&mut db, none.revision, choices([a]), START + 4 * DAY);
    assert_eq!(
        retry_permission(&reapproved, &team, SCOPE, grants, true),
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
fn future_activity_stays_unknown_until_the_adapter_proves_new_evidence() {
    let mut db = database();
    let policy = save(&mut db, 0, choices([folder("a", "team", None)]), START);
    let mut source = read(
        START + 1,
        START,
        vec![RouteEvidence::OwnedCwd(path(&["a"], None))],
    );
    let key = "device/pi/profile-a/session";
    let tx = db.transaction().unwrap();
    source.activity =
        Some(PolicyStore::record_activity(&tx, key, "event-1", START + 1, START).unwrap());
    assert_eq!(resolve(&policy, &source), Routing::UnknownActivity);
    tx.commit().unwrap();

    let tx = db.transaction().unwrap();
    source.read_at_ms = START + 2;
    source.activity =
        Some(PolicyStore::record_activity(&tx, key, "event-1", START + 1, START + 2).unwrap());
    assert_eq!(resolve(&policy, &source), Routing::UnknownActivity);
    assert!(matches!(
        PolicyStore::record_activity(&tx, key, "event-1", START, START + 2),
        Err(PolicyError::InvalidActivity)
    ));
    source.activity =
        Some(PolicyStore::record_activity(&tx, key, "event-2", START + 1, START + 2).unwrap());
    assert_eq!(matches(&policy, &source).len(), 1);
    source.routes_complete = false;
    assert_eq!(resolve(&policy, &source), Routing::IncompleteEvidence);
    source.source_scope = "unapproved-scope".into();
    assert!(matches(&policy, &source).is_empty());
}

#[test]
fn coverage_requires_current_results_for_each_approval() {
    let mut db = database();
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
    assert!(
        PolicyStore::coverage(&tx, owner, complete.clone())
            .unwrap()
            .discovering
    );
    for approval in &initial.approvals {
        assert!(
            PolicyStore::record_coverage(&tx, owner, initial.revision, approval.id, &gap).unwrap()
        );
    }
    assert_eq!(
        PolicyStore::coverage(&tx, owner, complete.clone()).unwrap(),
        gap
    );
    for approval in &initial.approvals {
        assert!(
            PolicyStore::record_coverage(&tx, owner, initial.revision, approval.id, &complete)
                .unwrap()
        );
    }
    assert_eq!(
        PolicyStore::coverage(&tx, owner, complete.clone()).unwrap(),
        complete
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
    assert!(
        !PolicyStore::record_coverage(
            &tx,
            owner,
            initial.revision,
            initial.approvals[0].id,
            &complete
        )
        .unwrap()
    );
    assert!(
        PolicyStore::coverage(&tx, owner, complete)
            .unwrap()
            .discovering
    );
}
