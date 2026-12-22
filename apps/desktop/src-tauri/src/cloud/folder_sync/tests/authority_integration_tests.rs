use super::*;
use antiburn_cloud_sync::policy::route_paths_equal;

#[test]
fn content_needs_source_access_but_receipt_and_cancellation_do_not() {
    use Operation::*;
    for operation in [
        Capabilities,
        Reserve,
        Manifest,
        PartGrant,
        Put,
        Finalize,
        Renew,
    ] {
        assert!(requires_source_access(operation), "{operation:?}");
    }
    for operation in [Status, ReconcileReserve, ReconcileStatus, Cancel] {
        assert!(!requires_source_access(operation), "{operation:?}");
    }
}

fn saved_locator(format: CaptureSourceKind, location: &Path) -> SourceLocator {
    SourceLocator {
        format,
        location: location.into(),
        native_session_id: "session".into(),
        native_agent_id: None,
        pi_parent_ids: Vec::new(),
        source_scope_id: "synthetic-scope".into(),
    }
}

#[test]
fn frozen_opencode_rechecks_sqlite_sidecars() {
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::file_sources::provider_test_path(temp.path());
    let locator = saved_locator(
        CaptureSourceKind::OpenCodeSqliteV2,
        &root.join("session.db"),
    );
    assert!(source_files_allowed(
        &locator,
        None,
        false,
        &Default::default()
    ));
    for suffix in ["-wal", "-shm", "-journal"] {
        let path = root.join(format!("session.db{suffix}"));
        let ignored = [path.to_str().unwrap().to_owned()].into();
        assert!(!source_files_allowed(&locator, None, false, &ignored));
    }
}

#[test]
fn frozen_claude_rechecks_exact_files_under_the_saved_project() {
    let temp = tempfile::tempdir().unwrap();
    let project = crate::cloud::file_sources::provider_test_path(temp.path());
    let children = project.join("session/subagents");
    std::fs::create_dir_all(&children).unwrap();
    let root = project.join("session.jsonl");
    let child = children.join("agent-worker.jsonl");
    let companion = child.with_extension("meta.json");
    let sibling = children.join("agent-launcher.jsonl");
    for file in [&root, &child, &companion, &sibling] {
        std::fs::write(file, "{}\n").unwrap();
    }
    let mut locator = saved_locator(CaptureSourceKind::ClaudeJsonl, &project);
    let allowed = |locator: &SourceLocator, path: &Path| {
        let ignored = [path.to_str().unwrap().to_owned()].into();
        source_files_allowed(locator, None, false, &ignored)
    };
    assert!(allowed(&locator, &child));
    assert!(!allowed(&locator, &root));
    locator.native_agent_id = Some("worker".into());
    assert!(allowed(&locator, &project.join("unrelated")));
    for denied in [&root, &children, &child, &companion, &sibling] {
        assert!(!allowed(&locator, denied), "{denied:?}");
    }
}

#[test]
fn frozen_cursor_cli_rechecks_the_original_chat_and_selected_title() {
    use md5::{Digest, Md5};
    let temp = tempfile::tempdir().unwrap();
    let cwd = crate::cloud::file_sources::provider_test_path(temp.path());
    let cursor = cwd.join(".cursor");
    let path = cwd.to_str().unwrap();
    #[cfg(unix)]
    let project = path.strip_prefix('/').unwrap().replace(['/', '.'], "-");
    #[cfg(windows)]
    let project = path.replace([':', '\\'], "-");
    let transcripts = cursor
        .join("projects")
        .join(project)
        .join("agent-transcripts");
    let workspace: String = Md5::digest(cwd.to_str().unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let chat = cursor.join("chats").join(workspace).join("session");
    std::fs::create_dir_all(&chat).unwrap();
    std::fs::create_dir_all(&transcripts).unwrap();
    std::fs::write(chat.join("meta.json"), "{}").unwrap();
    let root = saved_locator(CaptureSourceKind::CursorCliAgentJsonl, &transcripts);
    let child = saved_locator(
        root.format,
        &transcripts.join("parent/subagents/session.jsonl"),
    );
    let allowed = |locator: &SourceLocator, title, denied: &Path| {
        let ignored = [denied.to_str().unwrap().to_owned()].into();
        source_files_allowed(locator, Some(std::slice::from_ref(&cwd)), title, &ignored)
    };
    assert!(allowed(&root, false, &chat.join("store.db")));
    let unrelated = cursor.join("projects/unrelated/agent-transcripts");
    std::fs::create_dir_all(&unrelated).unwrap();
    assert!(!allowed(
        &saved_locator(root.format, &unrelated),
        false,
        &chat.join("store.db")
    ));
    assert!(allowed(&child, false, &chat.join("unrelated")));
    assert!(!allowed(
        &root,
        false,
        &transcripts.join("session/session.jsonl")
    ));
    assert!(!allowed(&child, false, &child.location));
    for file in [
        "meta.json",
        "store.db",
        "store.db-wal",
        "store.db-shm",
        "store.db-journal",
    ] {
        assert!(!allowed(&root, true, &chat.join(file)));
        assert!(!allowed(&child, false, &chat.join(file)));
    }
    assert!(!source_files_allowed(
        &root,
        None,
        false,
        &Default::default()
    ));
    std::fs::rename(chat.parent().unwrap(), cursor.join("chats/other-workspace")).unwrap();
    assert!(!allowed(&root, false, &cwd.join("unrelated")));
}

#[test]
fn frozen_cursor_ide_rechecks_workspace_and_global_database_paths() {
    let temp = tempfile::tempdir().unwrap();
    let user = crate::cloud::file_sources::provider_test_path(temp.path()).join("User");
    let workspace = user.join("workspaceStorage/workspace");
    let locator = saved_locator(CaptureSourceKind::CursorIdeComposer, &workspace);
    assert!(source_files_allowed(
        &locator,
        None,
        false,
        &Default::default()
    ));
    for denied in [
        workspace.join("workspace.json"),
        workspace.join("state.vscdb"),
        workspace.join("state.vscdb-wal"),
        user.join("globalStorage/state.vscdb"),
        user.join("globalStorage/state.vscdb-shm"),
        user.join("globalStorage/state.vscdb-journal"),
    ] {
        let ignored = [denied.to_str().unwrap().to_owned()].into();
        assert!(!source_files_allowed(&locator, None, false, &ignored));
    }
}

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
