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
    assert_ne!(
        measured.fingerprint(Default::default()).unwrap(),
        changed.fingerprint(Default::default()).unwrap()
    );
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
    for invalid in [
        r#"{"toolUseId":"call","parentAgentId":"other"}"#,
        r#"{"toolUseId":"other","toolUseId":"call"}"#,
        r#"{"toolUseId":"../../outside"}"#,
    ] {
        fs::write(&companion, invalid).unwrap();
        assert_eq!(edge(), Relationship::Unknown);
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
