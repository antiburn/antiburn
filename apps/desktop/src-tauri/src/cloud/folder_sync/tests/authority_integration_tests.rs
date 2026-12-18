use super::*;
use antiburn_cloud_sync::policy::route_paths_equal;

#[test]
fn changed_origin_requires_an_independent_current_cwd_grant() {
    use antiburn_cloud_sync::policy::RepositoryId;

    let rules = [
        ApprovalRule::OwnedCwd("folder".into()),
        ApprovalRule::Origin(RepositoryId("github.com/example/project".into())),
    ];
    assert!(lookup_route_allowed(&rules, true, &[]));
    assert!(!lookup_route_allowed(&rules, false, &[]));
    assert!(!lookup_route_allowed(&rules[1..], true, &[]));
}

#[test]
fn surviving_lookup_origin_must_match_a_selected_grant() {
    use antiburn_cloud_sync::policy::{FolderProof, RepositoryId};

    let proof = LiveOriginProof {
        cwd: "project/src".into(),
        checkout: FolderProof {
            path: "project".into(),
            directory_id: "checkout".into(),
            checkout_root: true,
        },
        repository: RepositoryId("github.com/example/project".into()),
    };
    let rules = [
        ApprovalRule::Origin(RepositoryId("github.com/example/other".into())),
        ApprovalRule::Origin(proof.repository.clone()),
    ];
    let origins = [proof];
    assert!(lookup_route_allowed(&rules, false, &origins));
    assert!(!lookup_route_allowed(&rules[..1], true, &origins));
}

#[test]
fn only_owned_cwds_can_supply_checkout_metadata() {
    use antiburn_cloud_capture::{Limits, ProjectSelection, discover_claude};
    use std::{cell::Cell, fs};
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let unborn = root.join("a-unborn");
    let fork = root.join("b-fork");
    let unrelated = root.join("c-unrelated");
    let provider = root.join("provider");
    fs::create_dir(&provider).unwrap();
    let commit = "0123456789abcdef0123456789abcdef01234567";
    for (path, owner) in [
        (&unborn, "first-owner"),
        (&fork, "fork-owner"),
        (&unrelated, "other-owner"),
    ] {
        let git = path.join(".git");
        fs::create_dir_all(git.join("refs")).unwrap();
        fs::create_dir(git.join("objects")).unwrap();
        fs::write(git.join("HEAD"), format!("{commit}\n")).unwrap();
        let user_info = "user:secret";
        fs::write(git.join("config"), format!(
            "[remote \"origin\"]\nurl = https://{user_info}@github.com/{owner}/sample.git\n[remote \"upstream\"]\nurl = https://github.com/example/sample?token=private\n"
        )).unwrap();
    }
    fs::write(unborn.join(".git/HEAD"), "ref: refs/heads/main\n").unwrap();
    let nested = fork.join("src");
    fs::create_dir(&nested).unwrap();
    let mut transcript = String::new();
    for (session, cwd) in [
        ("selected", &unborn),
        ("selected", &nested),
        ("other", &unrelated),
    ] {
        let record = serde_json::json!({
            "type":"user", "sessionId":session, "cwd":cwd,
            "message":{"role":"user","content":"raw command output"}
        });
        transcript.push_str(&format!("{record}\n"));
    }
    fs::write(provider.join("selected.jsonl"), transcript).unwrap();
    let limits = Limits::default();
    let candidates = discover_claude(&provider, &limits).unwrap();
    let selection =
        ProjectSelection::new(vec![unborn.clone(), fork.clone(), unrelated.clone()]).unwrap();
    let (candidate, _) = selection
        .admit_for_routing(&candidates[0], &limits)
        .unwrap()
        .unwrap();
    let approve = |cwd: &Path| {
        assert!(!route_path_is_under(cwd, &unrelated));
        if route_paths_equal(cwd, &unborn) {
            return Ok((unborn.as_path(), 1, Default::default()));
        }
        route_path_is_under(cwd, &fork)
            .then_some((fork.as_path(), 1, Default::default()))
            .ok_or(CheckoutError::Absent)
    };
    let section = checkout_section(&candidate, approve).unwrap();
    assert_eq!(section.data["repository"]["owner"], "fork-owner");
    assert_eq!(section.data["commit"], commit);
    assert!(section.data.get("branch").is_none());
    let encoded = serde_json::to_string(&section).unwrap();
    for excluded in [
        "first-owner",
        "other-owner",
        "secret",
        "private",
        "raw command output",
        root.to_str().unwrap(),
    ] {
        assert!(!encoded.contains(excluded));
    }
    let revoked = Cell::new(false);
    assert!(
        checkout_section(&candidate, |cwd| {
            let approval = approve(cwd)?;
            (!revoked.replace(true))
                .then_some(approval)
                .ok_or(CheckoutError::Absent)
        })
        .is_err()
    );
    fs::write(fork.join(".git/HEAD"), "ref: refs/tags/example\n").unwrap();
    assert_eq!(
        checkout_section(&candidate, approve).unwrap_err(),
        CheckoutError::Absent
    );
    fs::remove_file(fork.join(".git/HEAD")).unwrap();
    assert_eq!(
        checkout_section(&candidate, approve).unwrap_err(),
        CheckoutError::Retry
    );
    fs::create_dir_all(unborn.join(".git/refs/heads")).unwrap();
    fs::write(unborn.join(".git/refs/heads/main"), format!("{commit}\n")).unwrap();
    assert_eq!(
        checkout_section(&candidate, approve).unwrap().data["branch"],
        "main"
    );
}

#[test]
fn local_grant_change_invalidates_request_admission_without_a_cloud_edit() {
    let temporary = tempfile::tempdir().unwrap();
    let store = Store::open(temporary.path()).unwrap();
    PolicyStore::migrate(&mut store.lock()).unwrap();
    store.grant_dir("Documents").unwrap();
    let policy = VerifiedPolicy {
        owner: PolicyOwner {
            account_id: "synthetic-account".into(),
            issuer: "https://example.com".into(),
            resource: "https://example.com".into(),
        },
        cloud_revision: 0,
        local_generation: store.repository_policy_snapshot().unwrap().generation,
    };
    let mut connection =
        rusqlite::Connection::open(crate::store::database_path(temporary.path())).unwrap();
    let mut check = || {
        // An onboarding write can already own this mutex when dispatch
        // obtains the SQLite writer lock on its own connection.
        let _held_store = store.lock();
        let tx = connection
            .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
            .unwrap();
        assert_eq!(PolicyStore::revision(&tx, &policy.owner).unwrap(), 0);
        policy.is_current(&tx).unwrap()
    };
    assert!(check());
    store.revoke_dir_grant("Documents").unwrap();
    assert!(!check());
}
