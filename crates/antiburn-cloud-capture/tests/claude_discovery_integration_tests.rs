#![cfg(all(unix, feature = "cloud"))]

//! Bounded discovery and exact reopen for synthetic Claude sources.

use antiburn_cloud_capture::{
    BuiltinProvider, CaptureProvider, CaptureSourceKind, Error, Limits, ProjectSelection,
    Relationship, SourceLocator, activity::ActivityEvidence, discover_claude, discover_claude_page,
    reopen_claude,
};
use serde_json::json;
use std::collections::BTreeSet;
use std::fs;
use std::io::Write;

#[test]
fn exact_reopen_tracks_child_activity_and_companion_changes_independently() {
    let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let children = temp.path().join("root/subagents");
    fs::create_dir_all(&children).unwrap();
    let launch = r#"{"sessionId":"root","agentId":"worker","type":"assistant","uuid":"launch","timestamp":"2026-01-01T00:00:30Z","message":{"content":[{"type":"tool_use","name":"Agent","id":"call"}]}}"#;
    fs::write(children.join("agent-worker.jsonl"), format!("{launch}\n")).unwrap();
    let child = children.join("agent-nested.jsonl");
    fs::write(&child, format!("{launch}\n")).unwrap();
    let companion = children.join("agent-nested.meta.json");
    fs::write(&companion, "{}").unwrap();
    let limits = Limits::default();
    let provider = BuiltinProvider::new(CaptureSourceKind::ClaudeJsonl, None);
    let reopen = |agent: &str| {
        let saved = serde_json::to_vec(&SourceLocator {
            pi_parent_ids: Vec::new(),
            format: CaptureSourceKind::ClaudeJsonl,
            location: temp.path().into(),
            native_session_id: "root".into(),
            native_agent_id: Some(agent.into()),
            source_scope_id: "store".into(),
        })
        .unwrap();
        provider
            .reopen(&serde_json::from_slice(&saved).unwrap(), &limits)
            .unwrap()
    };
    let worker_version = reopen("worker").capture_version(&limits).unwrap();
    let before = reopen("nested");
    assert_eq!(
        before.activity_evidence(&limits).unwrap(),
        ActivityEvidence::Unknown
    );
    let mut file = fs::OpenOptions::new().append(true).open(&child).unwrap();
    let own = json!({"sessionId":"root","agentId":"nested","type":"user","uuid":"own",
        "timestamp":"2026-01-01T00:00:10Z","cwd":temp.path(),"message":{"content":"Check the fixture."}});
    writeln!(file, "{own}").unwrap();
    drop(file);
    let mut nested = reopen("nested");
    assert_eq!(nested.source_id(), "store/root/subagents/agent-nested");
    assert_eq!(nested.native_session_id(), "root");
    assert_eq!(nested.native_agent_id(), Some("nested"));
    let activity = nested.activity_evidence(&limits).unwrap();
    assert!(matches!(
        activity,
        ActivityEvidence::Verified {
            latest_unix_millis: 1_767_225_610_000,
            ..
        }
    ));
    let version = nested.capture_version(&limits).unwrap();
    assert_eq!(
        nested.activity_with_relationship(&limits).unwrap().1,
        Relationship::Child {
            parent_source_id: "store/root".into(),
            proof: "claude-subagents-layout-v1".into(),
        }
    );
    fs::write(&companion, r#"{"toolUseId":"call"}"#).unwrap();
    let mut updated = reopen("nested");
    assert_eq!(updated.source_id(), nested.source_id());
    assert_eq!(updated.activity_evidence(&limits).unwrap(), activity);
    let next = updated.capture_version(&limits).unwrap();
    assert_ne!(next, version);
    let expected = Relationship::Child {
        parent_source_id: "store/root/subagents/agent-worker".into(),
        proof: "claude-subagents-tool-use-v1".into(),
    };
    assert_eq!(
        updated.activity_with_relationship(&limits).unwrap(),
        (activity, expected.clone())
    );
    let admitted = ProjectSelection::new(vec![temp.path().into()])
        .unwrap()
        .admit(&updated)
        .unwrap()
        .unwrap();
    let measured = admitted.measure_lookup(&limits, Some(&next)).unwrap();
    assert_eq!(measured.relationship(), &expected);
    assert_eq!(
        reopen("worker").capture_version(&limits).unwrap(),
        worker_version
    );
    fs::remove_file(children.join("agent-worker.jsonl")).unwrap();
    let changed = admitted.measure_lookup(&limits, Some(&next)).unwrap();
    assert_eq!(changed.relationship(), &Relationship::Unknown);
    let unresolved = changed.relationship_proof().unwrap();
    assert_eq!(unresolved, admitted.activity_with_proof(&limits).unwrap().1);
    assert!(unresolved.digest().is_some());
    fs::write(&companion, r#"{"toolUseId":"next"}"#).unwrap();
    let mut corrected = admitted;
    let generation = corrected.capture_version(&limits).unwrap();
    let (_, proof) = corrected.activity_with_proof(&limits).unwrap();
    assert_eq!(proof.relationship(), &Relationship::Unknown);
    assert_ne!(proof.digest(), unresolved.digest());
    assert_eq!(
        corrected
            .measure_lookup(&limits, Some(&generation))
            .unwrap()
            .relationship_proof()
            .unwrap(),
        proof
    );
    assert_ne!(
        measured.fingerprint(Default::default()).unwrap(),
        changed.fingerprint(Default::default()).unwrap()
    );
}

#[test]
fn saved_child_rechecks_launch_owners_after_its_companion_disappears() {
    let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let children = temp.path().join("root/subagents");
    fs::create_dir_all(&children).unwrap();
    let root = temp.path().join("root.jsonl");
    let sibling = children.join("agent-worker.jsonl");
    let child = children.join("agent-child.jsonl");
    let companion = child.with_extension("meta.json");
    for path in [&root, &sibling, &child] {
        fs::write(path, "{}\n").unwrap();
    }
    fs::write(&companion, r#"{"toolUseId":"call"}"#).unwrap();
    let locator = SourceLocator {
        format: CaptureSourceKind::ClaudeJsonl,
        location: temp.path().into(),
        native_session_id: "root".into(),
        native_agent_id: Some("child".into()),
        pi_parent_ids: Vec::new(),
        source_scope_id: "store".into(),
    };
    let limits = Limits::default();
    locator.check_claude_access(&limits, &|_| true).unwrap();
    fs::remove_file(companion).unwrap();
    locator.check_claude_access(&limits, &|_| true).unwrap();
    for denied in [root, sibling.with_extension("meta.json"), sibling] {
        assert!(matches!(
            locator.check_claude_access(&limits, &|path| path != denied),
            Err(Error::SourceExcluded)
        ));
    }
}

#[test]
fn launch_proof_requires_one_owned_call_and_keeps_forks_separate() {
    let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let children = temp.path().join("root/subagents");
    fs::create_dir_all(&children).unwrap();
    let companion = children.join("agent-child.meta.json");
    let child = children.join("agent-child.jsonl");
    let own = json!({"sessionId":"root","agentId":"child","type":"user","uuid":"u","message":{"content":"work"}});
    fs::write(&child, format!("{own}\n")).unwrap();
    let limits = Limits::default();
    let reopen = || {
        reopen_claude(temp.path(), "root", Some("child"), &limits)
            .unwrap()
            .in_source_scope("store")
            .unwrap()
    };
    let early = reopen();
    fs::write(&companion, r#"{"toolUseId":"call"}"#).unwrap();
    assert!(matches!(
        early.activity_with_relationship(&limits),
        Err(Error::SourceChanged)
    ));
    let edge = || reopen().activity_with_relationship(&limits).unwrap().1;
    let launch = |agent: Option<&str>, name: &str| {
        let line = json!({"sessionId":"root","agentId":agent,"type":"assistant","uuid":"u",
            "message":{"content":[{"type":"tool_use","name":name,"id":"call","input":{"path":"../../outside"}}]}});
        format!("{line}\n")
    };
    let worker = children.join("agent-worker.jsonl");
    let sibling = children.join("agent-other.jsonl");
    let root = temp.path().join("root.jsonl");
    let task = launch(Some("worker"), "Task");
    fs::write(&sibling, &task).unwrap();
    fs::write(&worker, launch(Some("worker"), "Read")).unwrap();
    assert_eq!(edge(), Relationship::Unknown);
    fs::write(&root, launch(None, "Agent")).unwrap();
    assert_eq!(
        edge(),
        Relationship::Child {
            parent_source_id: "store/root".into(),
            proof: "claude-subagents-layout-v1".into()
        }
    );
    fs::write(&worker, &task).unwrap();
    assert_eq!(edge(), Relationship::Unknown);
    fs::remove_file(&root).unwrap();
    assert_eq!(
        edge(),
        Relationship::Child {
            parent_source_id: "store/root/subagents/agent-worker".into(),
            proof: "claude-subagents-tool-use-v1".into()
        }
    );
    fs::write(&sibling, launch(Some("other"), "Agent")).unwrap();
    assert_eq!(edge(), Relationship::Unknown);
    fs::remove_file(&sibling).unwrap();
    fs::write(&worker, task.repeat(2)).unwrap();
    assert_eq!(edge(), Relationship::Unknown);
    fs::write(&worker, &task).unwrap();
    fs::write(&child, launch(Some("child"), "Agent")).unwrap();
    assert_eq!(edge(), Relationship::Unknown);
    fs::write(&child, format!("{own}\n")).unwrap();
    fs::write(
        &companion,
        r#"{"toolUseId":"call","parentAgentId":"other"}"#,
    )
    .unwrap();
    let (_, conflicting) = reopen().activity_with_proof(&limits).unwrap();
    assert_eq!(conflicting.relationship(), &Relationship::Unknown);
    assert!(conflicting.digest().is_some());
    for invalid in [
        r#"{"toolUseId":"other","toolUseId":"call"}"#,
        r#"{"toolUseId":"../../outside"}"#,
        r#"{"toolUseId":false}"#,
        r#"{"toolUseId":"call","isFork":"false"}"#,
        r#"{"toolUseId":"call","parentAgentId":42}"#,
        r#"{"toolUseId":"call","agentId":"other"}"#,
        r#"{"toolUseId":"call","sessionId":"other"}"#,
        r#"{"toolUseId":"call","agentId":null}"#,
        r#"{"toolUseId":"call","sessionId":null}"#,
        r#"{"toolUseId":"call","parentAgentId":null}"#,
        r#"{"toolUseId":null}"#,
        r#"{"toolUseId":"call""#,
        r#"[false,null,"call"]"#,
    ] {
        fs::write(&companion, invalid).unwrap();
        let (_, proof) = reopen().activity_with_proof(&limits).unwrap();
        assert_eq!(proof.relationship(), &Relationship::Unknown);
        assert_eq!(proof.digest(), None);
    }
    fs::write(
        &companion,
        r#"{"toolUseId":"call","isFork":true,"parentAgentId":"other"}"#,
    )
    .unwrap();
    assert_eq!(
        edge(),
        Relationship::Fork {
            parent_source_id: "store/root/subagents/agent-other".into(),
            proof: "claude-native-meta-v1".into()
        }
    );
    fs::write(&companion, r#"{"toolUseId":"call"}"#).unwrap();
    let bounded = Limits {
        discovery_entries: 2,
        ..Limits::default()
    };
    let candidate = reopen_claude(temp.path(), "root", Some("child"), &bounded).unwrap();
    assert!(matches!(
        candidate.activity_with_relationship(&bounded),
        Err(Error::Limit)
    ));
    std::os::unix::fs::symlink(&worker, &sibling).unwrap();
    assert!(reopen().activity_with_relationship(&limits).is_err());
}

#[test]
fn competing_companions_withhold_both_child_links_in_either_arrival_order() {
    for [first, second] in [["a", "z"], ["z", "a"]] {
        let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
        let children = temp.path().join("root/subagents");
        fs::create_dir_all(&children).unwrap();
        let launch = json!({"sessionId":"root","agentId":"worker","type":"assistant",
            "message":{"content":[{"type":"tool_use","name":"Agent","id":"call"}]}});
        fs::write(children.join("agent-worker.jsonl"), format!("{launch}\n")).unwrap();
        let limits = Limits::default();
        let reopen = |agent| {
            reopen_claude(temp.path(), "root", Some(agent), &limits)
                .unwrap()
                .in_source_scope("store")
                .unwrap()
        };
        let companion = |agent: &str| children.join(format!("agent-{agent}.meta.json"));
        let add_child = |agent: &str| {
            let row = json!({"sessionId":"root","agentId":agent,"type":"user","uuid":"u",
                "cwd":temp.path(),"message":{"content":"work"}});
            fs::write(
                children.join(format!("agent-{agent}.jsonl")),
                format!("{row}\n"),
            )
            .unwrap();
            let meta = json!({"sessionId":"root","agentId":agent,"toolUseId":"call"});
            fs::write(companion(agent), meta.to_string()).unwrap();
        };
        add_child(first);
        let mut original = reopen(first);
        let version = original.capture_version(&limits).unwrap();
        let selection = ProjectSelection::new(vec![temp.path().into()]).unwrap();
        let admitted = selection.admit(&original).unwrap().unwrap();
        let measure = || admitted.measure_lookup(&limits, Some(&version)).unwrap();
        let expected = Relationship::Child {
            parent_source_id: "store/root/subagents/agent-worker".into(),
            proof: "claude-subagents-tool-use-v1".into(),
        };
        assert_eq!(measure().relationship(), &expected);
        let unique = measure().relationship_proof().unwrap();
        assert_eq!(unique, admitted.activity_with_proof(&limits).unwrap().1);

        add_child(second);
        for (agent, sibling) in [(second, first), (first, second)] {
            let candidate = reopen(agent);
            let denied = companion(sibling);
            assert!(matches!(
                candidate.check_claude_access(&|path| path != denied),
                Err(Error::SourceExcluded)
            ));
            candidate.check_claude_access(&|_| true).unwrap();
            assert_eq!(
                candidate.activity_with_relationship(&limits).unwrap().1,
                Relationship::Unknown
            );
        }
        let conflict = measure();
        let proof = conflict.relationship_proof().unwrap();
        assert_eq!(proof.relationship(), &Relationship::Unknown);
        assert_eq!(proof, admitted.activity_with_proof(&limits).unwrap().1);
        fs::write(
            companion(second),
            r#"{"toolUseId":"call","toolUseId":"different"}"#,
        )
        .unwrap();
        let malformed = measure();
        assert_eq!(malformed.relationship(), &Relationship::Unknown);
        assert_ne!(
            malformed.relationship_proof().unwrap().digest(),
            proof.digest()
        );
        assert_ne!(
            malformed.fingerprint(Default::default()).unwrap(),
            conflict.fingerprint(Default::default()).unwrap()
        );
        for mut invalid in [
            json!({"agentId":first}),
            json!({"sessionId":"other"}),
            json!({"agentId":null}),
            json!({"sessionId":null}),
            json!({"parentAgentId":null}),
        ] {
            for call in ["call", "different"] {
                invalid["toolUseId"] = json!(call);
                fs::write(companion(second), invalid.to_string()).unwrap();
                let selected = reopen(second).activity_with_proof(&limits).unwrap().1;
                assert_eq!(selected.relationship(), &Relationship::Unknown);
                assert_eq!(selected.digest(), None);
                let sibling = measure();
                assert_eq!(
                    sibling.relationship_proof().unwrap(),
                    malformed.relationship_proof().unwrap()
                );
                assert_eq!(
                    sibling.fingerprint(Default::default()).unwrap(),
                    malformed.fingerprint(Default::default()).unwrap()
                );
            }
        }
        fs::write(companion(second), r#"{"toolUseId":"different"}"#).unwrap();
        assert_eq!(measure().relationship_proof().unwrap(), unique);
        fs::write(
            companion(second),
            r#"{"isFork":true,"parentAgentId":"worker","toolUseId":"call"}"#,
        )
        .unwrap();
        assert_eq!(measure().relationship(), &expected);
        fs::write(
            companion(second),
            vec![b' '; antiburn_cloud_capture::METADATA_BYTES as usize + 1],
        )
        .unwrap();
        assert!(matches!(
            admitted.measure_lookup(&limits, Some(&version)),
            Err(Error::Limit)
        ));
        fs::remove_file(companion(second)).unwrap();
        std::os::unix::fs::symlink(companion(first), companion(second)).unwrap();
        assert!(original.check_claude_access(&|_| true).is_err());
        assert!(original.activity_with_relationship(&limits).is_err());
    }
}

#[test]
fn pages_main_and_child_sources_without_duplicates_or_payload_reads() {
    let temp = tempfile::tempdir_in(std::env::temp_dir().canonicalize().unwrap()).unwrap();
    let root = temp.path();
    for index in (0..600).rev() {
        fs::write(root.join(format!("session-{index:04}.jsonl")), b"not JSON").unwrap();
    }
    fs::create_dir_all(root.join("session-0000/subagents")).unwrap();
    fs::write(
        root.join("session-0000/subagents/agent-child.jsonl"),
        b"not JSON",
    )
    .unwrap();
    let limits = Limits {
        discovery_sessions: 127,
        ..Limits::default()
    };
    assert!(discover_claude(root, &limits).is_err());
    let mut after = None;
    let mut ids = BTreeSet::new();
    let mut pages = 0;
    loop {
        let page = discover_claude_page(root, after.as_deref(), &limits).unwrap();
        assert!(page.candidates.len() <= 127);
        for candidate in page.candidates {
            assert!(
                after
                    .as_deref()
                    .is_none_or(|after| candidate.source_id() > after)
            );
            assert!(ids.insert(candidate.source_id().to_owned()));
        }
        pages += 1;
        after = page.next_cursor;
        if after.is_none() {
            break;
        }
    }
    assert_eq!(pages, 5);
    assert_eq!(ids.len(), 601);
    assert!(ids.contains("session-0000/subagents/agent-child"));
}
