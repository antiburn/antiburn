use super::*;
use crate::MetadataObservation;
use crate::activity::ActivityEvidence;
use serde_json::{Value, json};
use std::fs;
use std::path::PathBuf;

fn write(path: &Path, rows: &[Value]) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let data: String = rows.iter().map(|row| format!("{row}\n")).collect();
    fs::write(path, data).unwrap();
}

fn message(id: &str, previous: Option<&str>, message: Value) -> Value {
    json!({"type":"message","id":id,"parentId":previous,"timestamp":"2025-01-01T00:00:00Z","message":message})
}

fn call(id: &str, previous: &str, name: &str) -> Value {
    message(
        id,
        Some(previous),
        json!({"role":"assistant","content":[{"type":"toolCall","name":name,"id":id,"arguments":{}}]}),
    )
}

fn result(id: &str, previous: &str, name: &str, call: &str, details: Value) -> Value {
    message(
        id,
        Some(previous),
        json!({"role":"toolResult","toolName":name,"toolCallId":call,"details":details}),
    )
}

struct Pair {
    _temp: tempfile::TempDir,
    parent: PathBuf,
    child: PathBuf,
    launch: Vec<Value>,
    rows: Vec<Value>,
}

impl Pair {
    fn new(fork: bool) -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = temp.path().canonicalize().unwrap();
        let parent = base.join("time_parent.jsonl");
        let child = base.join(if fork {
            "time_parent/forks/run/time_child.jsonl"
        } else {
            "time_parent/run/run-0/session.jsonl"
        });
        let mut prompt = message("prompt", None, json!({"role":"user","content":"parent"}));
        prompt["timestamp"] = json!("2026-01-01T00:00:00Z");
        let launch = vec![
            json!({"type":"session","version":3,"id":"parent","cwd":base}),
            prompt.clone(),
            call("launch", "prompt", "subagent"),
            json!({"type":"usage","parentId":"launch","id":"cost"}),
            result(
                "answer",
                "cost",
                "subagent",
                "launch",
                json!({"runId":"run","results":[{"sessionFile":child,"index":0}]}),
            ),
        ];
        let mut rows = vec![
            json!({"type":"session","version":3,"id":"child","parentSession":parent,"cwd":base.join("other")}),
        ];
        if fork {
            prompt["message"]["content"] = json!("shortened");
            rows.push(prompt);
        }
        rows.push(message(
            "owned",
            fork.then_some("prompt"),
            json!({"role":"user","content":"child"}),
        ));
        Self {
            _temp: temp,
            parent,
            child,
            launch,
            rows,
        }
    }

    fn open(&self) -> Result<Candidate> {
        write(&self.parent, &self.launch);
        write(&self.child, &self.rows);
        let limits = Limits::default();
        let parent = reopen_pi(&self.parent, "parent", &limits)?;
        Candidate::reopen_pi_child(&self.child, "child", &parent, &limits)
    }
}

fn capture_metadata(child: &Candidate) -> Result<CaptureMetadata> {
    let CandidateSource::Pi(source) = &child.source else {
        panic!()
    };
    let (_, generation) = source.pin(&Limits::default())?;
    metadata(source, &generation, MetadataSections::new())
}

#[test]
fn fresh_and_delegated_forks_have_only_owned_activity() {
    let limits = Limits::default();
    for fork in [false, true] {
        let pair = Pair::new(fork);
        let child = pair.open().unwrap();
        assert!(reopen_pi(&pair.child, "child", &limits).is_err());
        assert_eq!(child.source_id(), "pi/child");
        assert!(matches!(
            child.activity_evidence(&limits).unwrap(),
            ActivityEvidence::Verified {
                latest_unix_millis: 1735689600000,
                ..
            }
        ));
        let meta = capture_metadata(&child).unwrap();
        assert_eq!(
            meta.relationship,
            Relationship::Child {
                parent_source_id: "pi/parent".into(),
                proof: "pi-subagents-v1".into()
            }
        );
        assert_eq!(meta.native_agent_id, None);
        let section = &meta.sections["pi.subagent"];
        assert_eq!(section.data["inherited_entries"], usize::from(fork));
        assert_eq!(
            section.data["session_file_sha256"],
            crate::contract::digest(pair.child.to_str().unwrap().as_bytes())
        );
        assert!(!section.data.to_string().contains("jsonl"));
        let MetadataObservation::SourcePosition {
            expanded_offset, ..
        } = section.observation
        else {
            panic!()
        };
        let bytes = fs::read(&pair.child).unwrap();
        assert_eq!(
            serde_json::from_slice::<Value>(&bytes[expanded_offset as usize..]).unwrap()["id"],
            "owned"
        );
        if fork {
            let plain_path = pair.parent.with_file_name("time_child.jsonl");
            fs::copy(&pair.child, &plain_path).unwrap();
            let plain = reopen_pi(&plain_path, "child", &limits).unwrap();
            assert_eq!(
                plain.activity_evidence(&limits).unwrap(),
                ActivityEvidence::Unknown
            );
            assert_eq!(
                capture_metadata(&plain).unwrap().relationship,
                Relationship::Unknown
            );
        }
    }
}

#[test]
fn owned_siblings_keep_the_activity_boundary() {
    for fork in [false, true] {
        let mut pair = Pair::new(fork);
        let mut left = message(
            "left",
            Some("owned"),
            json!({"role":"user","content":"left"}),
        );
        left["timestamp"] = json!("2025-01-01T00:00:01Z");
        pair.rows.extend([
            left,
            message(
                "right",
                Some("owned"),
                json!({"role":"user","content":"right"}),
            ),
        ]);
        let child = pair.open().unwrap();
        assert!(matches!(
            child.activity_evidence(&Limits::default()).unwrap(),
            ActivityEvidence::Verified {
                latest_unix_millis: 1735689601000,
                ..
            }
        ));
        assert_eq!(
            capture_metadata(&child).unwrap().sections["pi.subagent"].data["inherited_entries"],
            usize::from(fork)
        );
        pair.rows.last_mut().unwrap()["parentId"] =
            if fork { json!("prompt") } else { Value::Null };
        assert!(pair.open().is_err());
    }
}

#[test]
fn conflicting_launch_and_saved_file_cannot_prove_a_worker() {
    let mut pair = Pair::new(false);
    pair.launch.extend([
        call("other", "prompt", "subagent"),
        result(
            "other-result",
            "other",
            "subagent",
            "other",
            json!({"runId":"different","results":[{"sessionFile":pair.child}]}),
        ),
    ]);
    assert!(pair.open().is_err());
    pair.launch[6]["message"]["details"] = json!({"runId":"run"});
    assert!(pair.open().is_err());
    pair.launch[6]["message"]["details"] = json!({"asyncId":"different"});
    pair.launch.extend([
        call("wait", "other-result", "subagent_wait"),
        result(
            "done",
            "wait",
            "subagent_wait",
            "wait",
            json!({"completions":[{"runId":"different","results":[{"sessionFile":pair.child}]}]}),
        ),
    ]);
    assert!(pair.open().is_err());
}

#[test]
fn parallel_wait_uses_the_launch_batch_and_worker_run() {
    let mut pair = Pair::new(false);
    pair.launch[4]["message"]["details"] =
        json!({"asyncId":"batch","results":[{"runId":"run"},{"runId":"other"}]});
    pair.launch.extend([
        call("wait","answer","subagent_wait"),
        result("done","wait","subagent_wait","wait", json!({"completions":[{"runId":"batch","results":[{"runId":"run","sessionFile":pair.child}]}]}))
    ]);
    pair.open().unwrap();
    pair.launch[6]["message"]["details"]["completions"][0]["runId"] = json!("run");
    assert!(pair.open().is_err());
}

#[test]
fn sibling_branches_can_reuse_tool_ids_without_changing_the_fork_prefix() {
    for fork in [false, true] {
        let mut pair = Pair::new(fork);
        let mut sibling = call("sibling", "prompt", "subagent");
        sibling["message"]["content"][0]["id"] = json!("launch");
        pair.launch.insert(2, sibling);
        pair.launch.insert(
            5,
            result(
                "other",
                "sibling",
                "subagent",
                "launch",
                json!({"runId":"elsewhere"}),
            ),
        );
        pair.launch.push(message(
            "later",
            Some("prompt"),
            json!({"role":"user","content":"other"}),
        ));
        let child = pair.open().unwrap();
        let meta = capture_metadata(&child).unwrap();
        let data = &meta.sections["pi.subagent"].data;
        assert_eq!(data["launch_entry_id"], "launch");
        assert_eq!(data["result_entry_id"], "answer");
        assert_eq!(data["inherited_entries"], usize::from(fork));
        assert!(matches!(
            child.activity_evidence(&Limits::default()).unwrap(),
            ActivityEvidence::Verified {
                latest_unix_millis: 1735689600000,
                ..
            }
        ));
        pair.launch[5]["message"]["details"]["runId"] = json!("run");
        assert!(pair.open().is_err());
        pair.launch[5]["message"]["details"]["runId"] = json!("elsewhere");
        if fork {
            pair.rows[2]["id"] = json!("sibling");
            assert!(pair.open().is_err());
            pair.rows.insert(2, pair.launch[2].clone());
            pair.rows[3]["id"] = json!("owned");
            pair.rows[3]["parentId"] = json!("sibling");
            assert!(pair.open().is_err());
        }
    }
}

#[test]
fn a_result_needs_one_matching_call_in_its_own_batch() {
    let mut pair = Pair::new(false);
    let block = pair.launch[2]["message"]["content"][0].clone();
    pair.launch[2]["message"]["content"] = json!([block, block]);
    assert!(pair.open().is_err());
    pair.launch[2]["message"]["content"] = json!([block]);
    pair.launch.insert(4, call("other", "cost", "subagent"));
    pair.launch[5]["parentId"] = json!("other");
    assert!(pair.open().is_err());
    pair.launch[4]["message"]["content"][0]["id"] = json!("launch");
    let meta = capture_metadata(&pair.open().unwrap()).unwrap();
    assert_eq!(
        meta.sections["pi.subagent"].data["launch_entry_id"],
        "other"
    );
}

#[test]
fn failed_launch_cannot_prove_a_saved_child() {
    let mut pair = Pair::new(false);
    pair.launch[4]["message"]["isError"] = json!(true);
    assert!(matches!(pair.open(), Err(Error::InvalidSource)));
    pair.launch[4]["message"]["isError"] = json!(false);
    pair.open().unwrap();
}

#[test]
fn another_tool_cannot_claim_a_launch_or_wait_call_id() {
    for wait in [false, true] {
        let mut pair = Pair::new(false);
        if wait {
            pair.launch[4]["message"]["details"] = json!({"asyncId":"run"});
            pair.launch.extend([
                call("wait", "answer", "subagent_wait"),
                result(
                    "done",
                    "wait",
                    "subagent_wait",
                    "wait",
                    json!({"completions":[{"runId":"run","results":[{"sessionFile":pair.child}]}]}),
                ),
            ]);
        }
        let mut valid = pair.launch.pop().unwrap();
        let mut other = result(
            "other",
            valid["parentId"].as_str().unwrap(),
            "read",
            valid["message"]["toolCallId"].as_str().unwrap(),
            json!({}),
        );
        valid["parentId"] = json!("other");
        pair.launch.extend([other.clone(), valid]);
        assert!(matches!(pair.open(), Err(Error::InvalidSource)));
        other["message"]["toolCallId"] = json!("read");
        pair.launch[if wait { 5 } else { 2 }]["message"]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"toolCall","id":"read","name":"read"}));
        pair.launch[if wait { 6 } else { 4 }] = other;
        pair.open().unwrap();
    }
}

#[test]
fn sibling_results_for_the_same_call_are_ambiguous() {
    let mut pair = Pair::new(false);
    let mut failed = result("failed", "launch", "subagent", "launch", json!({}));
    failed["message"]["isError"] = json!(true);
    pair.launch.insert(4, failed);
    assert!(pair.open().is_err());
}

#[test]
fn a_wait_in_the_launch_batch_cannot_prove_completion() {
    let mut pair = Pair::new(false);
    pair.launch[4]["message"]["details"] = json!({"asyncId":"run"});
    pair.launch[2]["message"]["content"]
        .as_array_mut()
        .unwrap()
        .push(json!({"type":"toolCall","name":"subagent_wait","id":"wait","arguments":{}}));
    pair.launch.push(result(
        "done",
        "answer",
        "subagent_wait",
        "wait",
        json!({"completions":[{"runId":"run","results":[{"sessionFile":pair.child}]}]}),
    ));
    assert!(pair.open().is_err());
}

#[test]
fn background_wait_needs_an_owned_launch_and_the_exact_saved_file() {
    let mut pair = Pair::new(false);
    pair.launch[4]["message"]["details"] = json!({"asyncId":"run","results":[]});
    assert!(pair.open().is_err());
    pair.launch.push(call("wait", "answer", "subagent_wait"));
    pair.launch.push(result(
        "done",
        "wait",
        "subagent_wait",
        "wait",
        json!({"completions":[{"runId":"run","results":[{"sessionFile":pair.child}]}]}),
    ));
    for index in [4, 6] {
        pair.launch[index]["message"]["isError"] = json!(true);
        assert!(matches!(pair.open(), Err(Error::InvalidSource)));
        pair.launch[index]["message"]["isError"] = json!(false);
    }
    let meta = capture_metadata(&pair.open().unwrap()).unwrap();
    assert_eq!(meta.sections["pi.subagent"].data["result_entry_id"], "done");
    pair.launch[5]["parentId"] = json!("cost");
    assert!(pair.open().is_err());
    pair.launch[5]["parentId"] = json!("answer");
    pair.launch[6]["message"]["isError"] = json!(true);
    pair.launch.push(call("retry", "done", "subagent_wait"));
    pair.launch.push(result(
        "retried",
        "retry",
        "subagent_wait",
        "retry",
        pair.launch[6]["message"]["details"].clone(),
    ));
    let meta = capture_metadata(&pair.open().unwrap()).unwrap();
    assert_eq!(
        meta.sections["pi.subagent"].data["result_entry_id"],
        "retried"
    );
    pair.launch[4]["message"]["details"]["asyncId"] = json!("other");
    assert!(pair.open().is_err());
}

#[test]
fn parallel_results_do_not_identify_a_child_by_array_position() {
    let mut pair = Pair::new(false);
    pair.launch[4]["message"]["details"]["results"] =
        json!([{"sessionFile":"another","index":1},{"sessionFile":pair.child,"index":0}]);
    pair.open().unwrap();
    pair.launch[4]["message"]["details"]["results"][0]["index"] = json!(0);
    assert!(pair.open().is_err());
    pair.launch[4]["message"]["details"] = json!({
        "runId":"batch",
        "results":[
            {"runId":"sibling","sessionFile":"another","index":0},
            {"runId":"run","sessionFile":pair.child,"index":0}
        ]
    });
    pair.open().unwrap();
    pair.launch[4]["message"]["details"]["results"][1]["runId"] = json!("wrong");
    assert!(pair.open().is_err());
}

#[test]
fn selection_binds_each_pi_field_and_ignores_producer_version() {
    let pair = Pair::new(false);
    let child = pair.open().unwrap();
    let metadata = capture_metadata(&child).unwrap();
    let selected = metadata.relationship_proof().unwrap();
    assert_eq!(
        child.activity_with_proof(&Limits::default()).unwrap().1,
        selected
    );
    for (field, replacement) in [
        ("launch_entry_id", json!("other-launch")),
        ("result_entry_id", json!("other-result")),
        ("run_id", json!("other-run")),
        ("inherited_entries", json!(1)),
        ("session_file_sha256", json!("b".repeat(64))),
    ] {
        let mut changed = metadata.clone();
        changed.sections.get_mut("pi.subagent").unwrap().data[field] = replacement;
        assert_ne!(
            changed.relationship_proof().unwrap().digest(),
            selected.digest(),
            "{field}"
        );
    }
    let mut upgraded = metadata;
    upgraded
        .sections
        .get_mut("pi.subagent")
        .unwrap()
        .producer
        .version = "other".into();
    assert_eq!(upgraded.relationship_proof().unwrap(), selected);
}

#[test]
fn receipt_comparison_keeps_the_launch_evidence() {
    let mut pair = Pair::new(false);
    let fingerprint = |pair: &Pair| {
        let limits = Limits::default();
        let mut child = pair.open().unwrap().in_source_scope("store").unwrap();
        let version = child.capture_version(&limits).unwrap();
        let measured = child.measure_lookup(&limits, Some(&version)).unwrap();
        measured.fingerprint(MetadataSections::new()).unwrap()
    };
    let first = fingerprint(&pair);
    assert_eq!(first, fingerprint(&pair));
    pair.launch[4]["id"] = json!("corrected");
    assert_ne!(first, fingerprint(&pair));
}

#[test]
fn rejects_wrong_identity_branch_and_inherited_tail() {
    let mut pair = Pair::new(true);
    let original = pair.rows.clone();
    for (row, field) in [(0, "parentSession"), (0, "id"), (1, "id"), (2, "parentId")] {
        pair.rows[row][field] = json!("other");
        assert!(pair.open().is_err());
        pair.rows.clone_from(&original);
    }
    pair.rows[2]["id"] = json!("launch");
    assert!(pair.open().is_err());
    pair.rows = original;
    pair.launch[4]["parentId"] = json!("prompt");
    assert!(pair.open().is_err());
    pair.launch[4]["parentId"] = json!("cost");
    pair.launch[4]["message"]["toolCallId"] = json!("another");
    assert!(pair.open().is_err());
}

#[test]
fn changing_either_file_invalidates_activity_and_metadata() {
    let mut pair = Pair::new(false);
    let child = pair.open().unwrap();
    pair.rows.push(message(
        "later",
        Some("owned"),
        json!({"role":"user","content":"more"}),
    ));
    write(&pair.child, &pair.rows);
    assert!(matches!(
        capture_metadata(&child),
        Err(Error::SourceChanged)
    ));
    assert!(matches!(
        child.activity_evidence(&Limits::default()),
        Err(Error::SourceChanged)
    ));
    let child = pair.open().unwrap();
    pair.launch.pop();
    write(&pair.parent, &pair.launch);
    assert!(matches!(
        capture_metadata(&child),
        Err(Error::SourceChanged)
    ));
    assert!(matches!(
        child.activity_evidence(&Limits::default()),
        Err(Error::SourceChanged)
    ));
}

#[test]
fn nested_child_names_the_immediate_parent() {
    let mut pair = Pair::new(true);
    let path = pair
        .child
        .with_extension("")
        .join("nested/run-0/session.jsonl");
    pair.rows.push(call("inner", "owned", "subagent"));
    pair.rows.push(call("sibling", "owned", "subagent"));
    pair.rows.push(result(
        "answer2",
        "inner",
        "subagent",
        "inner",
        json!({"runId":"nested","results":[{"sessionFile":path}]}),
    ));
    let parent = pair.open().unwrap();
    write(
        &path,
        &[
            json!({"type":"session","version":3,"id":"grandchild","parentSession":pair.child}),
            message("work", None, json!({"role":"user","content":"nested"})),
        ],
    );
    let child =
        Candidate::reopen_pi_child(&path, "grandchild", &parent, &Limits::default()).unwrap();
    assert!(
        matches!(capture_metadata(&child).unwrap().relationship, Relationship::Child { parent_source_id, .. } if parent_source_id == "pi/child")
    );
}

#[test]
fn configured_directory_requires_an_explicit_root() {
    let mut pair = Pair::new(false);
    let base = pair.parent.with_file_name("configured");
    pair.child = base.join("run/run-0/session.jsonl");
    pair.launch[4]["message"]["details"]["results"][0]["sessionFile"] = json!(pair.child);
    assert!(pair.open().is_err());
    let limits = Limits::default();
    let parent = reopen_pi(&pair.parent, "parent", &limits).unwrap();
    Candidate::reopen_configured_pi_child(&pair.child, "child", &parent, &base, &limits).unwrap();
}

#[cfg(unix)]
#[test]
fn a_moved_subtree_cannot_reuse_the_retained_directory_handle() {
    let pair = Pair::new(false);
    let child = pair.open().unwrap();
    let original = pair.parent.with_extension("");
    let moved = pair.parent.with_file_name("moved");
    fs::rename(&original, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, &original).unwrap();
    assert!(capture_metadata(&child).is_err());
    assert!(child.activity_evidence(&Limits::default()).is_err());
    let limits = Limits::default();
    let parent = reopen_pi(&pair.parent, "parent", &limits).unwrap();
    assert!(Candidate::reopen_pi_child(&pair.child, "child", &parent, &limits).is_err());
}
