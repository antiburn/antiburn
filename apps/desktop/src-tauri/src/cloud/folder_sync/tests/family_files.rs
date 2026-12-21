//! Synthetic transcripts and launch evidence for the family replay test.

use super::*;
use serde_json::json;
use std::path::PathBuf;

/// Write each provider's files and return its scan root and expected prompts.
pub(super) fn materialize(root: &Path, project: &Path) -> Vec<(SourceKind, PathBuf, Vec<Marker>)> {
    let claude = root.join("claude-project");
    let codex = root.join("codex").join("sessions");
    let pi = root.join("pi");
    let claude_markers = write_claude(&claude, project);
    let codex_markers = write_codex(&codex, project);
    let pi_markers = write_pi(&pi, project);
    vec![
        (SourceKind::ClaudeJsonl, claude, claude_markers),
        (SourceKind::CodexJsonl, codex, codex_markers),
        (SourceKind::PiJsonl, pi, pi_markers),
    ]
}

fn write_claude(root: &Path, project: &Path) -> Vec<Marker> {
    const SESSION: &str = "synthetic-claude-replay";
    const DIRECT: &str = "direct-reviewer";
    const SECOND: &str = "second-reviewer";
    const NESTED: &str = "nested-reviewer";
    let agents = root.join(SESSION).join("subagents");
    fs::create_dir_all(&agents).unwrap();
    let mut markers = Vec::new();
    for (id, parent, prompt, second, launch) in [
        (
            SESSION,
            None,
            "Review the sample invoice.",
            1,
            Some("start-direct"),
        ),
        (
            DIRECT,
            Some(SESSION),
            "Check the invoice totals.",
            3,
            Some("start-nested"),
        ),
        (NESTED, Some(DIRECT), "Verify the line item tax.", 5, None),
        (SECOND, Some(SESSION), "Check the invoice date.", 6, None),
    ] {
        let user_id = format!("{id}-user");
        let mut user = json!({
            "type":"user", "uuid":user_id, "parentUuid":null, "sessionId":SESSION,
            "isSidechain":parent.is_some(), "version":"2.1.309", "cwd":project,
            "timestamp":format!("2026-01-01T00:00:0{second}Z"),
            "message":{"role":"user","content":prompt}
        });
        let path = if parent.is_some() {
            user["agentId"] = json!(id);
            agents.join(format!("agent-{id}.jsonl"))
        } else {
            root.join(format!("{SESSION}.jsonl"))
        };
        let mut rows = format!("{user}\n");
        if let Some(call) = launch {
            let mut assistant = json!({
                "type":"assistant","uuid":format!("{id}-assistant"),"parentUuid":user_id,
                "sessionId":SESSION,"isSidechain":parent.is_some(),"version":"2.1.309","cwd":project,
                "timestamp":format!("2026-01-01T00:00:0{}Z",second + 1),
                "message":{"role":"assistant","content":[
                    {"type":"tool_use","id":call,"name":"Agent","input":{}}
                ]}
            });
            if parent.is_some() {
                assistant["agentId"] = json!(id);
            } else {
                assistant["message"]["content"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!({"type":"tool_use","id":"start-second","name":"Agent","input":{}}));
            }
            rows.push_str(&format!("{assistant}\n"));
        }
        fs::write(path, rows).unwrap();
        markers.push(Marker::new("claude-code", id, parent, prompt));
    }
    for (id, meta) in [
        (DIRECT, json!({"toolUseId":"start-direct"})),
        (SECOND, json!({"toolUseId":"start-second"})),
        (
            NESTED,
            json!({"toolUseId":"start-nested","parentAgentId":DIRECT}),
        ),
    ] {
        fs::write(
            agents.join(format!("agent-{id}.meta.json")),
            meta.to_string(),
        )
        .unwrap();
    }
    markers
}

fn write_codex(sessions: &Path, project: &Path) -> Vec<Marker> {
    const ROOT: &str = "019b76da-a801-7000-8000-000000000011";
    const CHILD: &str = "019b76da-a801-7000-8000-000000000012";
    let day = sessions.join("2026").join("01").join("01");
    fs::create_dir_all(&day).unwrap();
    let rollout = |id: &str| day.join(format!("rollout-2026-01-01T00-00-01-{id}.jsonl"));
    let mut markers = Vec::new();
    for (id, parent, prompt, timestamp) in [
        (
            ROOT,
            None,
            "Inspect the sample calendar.",
            "2026-01-01T00:00:01Z",
        ),
        (
            CHILD,
            Some(ROOT),
            "Find overlapping meetings.",
            "2026-01-01T00:00:02Z",
        ),
    ] {
        let mut payload = json!({
            "id":id,"timestamp":timestamp,"cwd":project,"cli_version":"0.169.1","source":"cli"
        });
        if let Some(parent) = parent {
            payload["thread_source"] = json!("subagent");
            payload["history_mode"] = json!("paginated");
            payload["subagent_history_start_ordinal"] = json!(1);
            payload["forked_from_id"] = json!(parent);
            payload["source"] = json!({"subagent":{"thread_spawn":{
                "parent_thread_id":parent,"depth":1,"agent_role":"reviewer"
            }}});
        }
        let header =
            json!({"type":"session_meta","ordinal":0,"timestamp":timestamp,"payload":payload});
        let user = json!({"type":"response_item","ordinal":1,"timestamp":timestamp,
            "payload":{"type":"message","role":"user","content":[{"type":"input_text","text":prompt}]}
        });
        fs::write(rollout(id), format!("{header}\n{user}\n")).unwrap();
        markers.push(Marker::new("codex", id, parent, prompt));
    }
    let db = rusqlite::Connection::open(sessions.with_file_name("state_5.sqlite")).unwrap();
    db.execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, rollout_path TEXT, thread_source TEXT);
         CREATE TABLE thread_spawn_edges(child_thread_id TEXT PRIMARY KEY, parent_thread_id TEXT);",
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1, ?2, 'subagent')",
        [CHILD, rollout(CHILD).to_str().unwrap()],
    )
    .unwrap();
    db.execute(
        "INSERT INTO thread_spawn_edges VALUES (?1, ?2)",
        [CHILD, ROOT],
    )
    .unwrap();
    markers
}

fn usage(units: u32) -> serde_json::Value {
    json!({"input":100*units,"cacheRead":10*units,"cacheWrite":4*units,
        "output":20*units,"totalTokens":134*units})
}

fn answer(id: &str, parent: &str, timestamp: &str, units: u32, text: &str) -> serde_json::Value {
    json!({"type":"message","id":id,"parentId":parent,"timestamp":timestamp,
        "message":{"role":"assistant","provider":"anthropic","model":"claude-sonnet-4-6",
            "responseId":id,"usage":usage(units),"content":[{"type":"text","text":text}]}})
}

pub(super) fn append_east(root: &Path) {
    use std::io::Write;
    let path =
        root.join("pi/2026-01-01T00-00-05-000Z_synthetic-pi-replay/east/run-0/session.jsonl");
    let mut file = fs::OpenOptions::new().append(true).open(path).unwrap();
    // The scan uses a fixed READ_AT of 00:00:09 UTC. Later activity is unverified.
    let followup = json!({"type":"message","id":"followup","parentId":"east",
        "timestamp":"2026-01-01T00:00:08Z","message":{"role":"user","content":"Check the last departure."}});
    let reply = answer(
        "late-east",
        "followup",
        "2026-01-01T00:00:09Z",
        4,
        "The last train leaves at nine.",
    );
    writeln!(file, "{followup}\n{reply}").unwrap();
}

fn write_pi(sessions: &Path, project: &Path) -> Vec<Marker> {
    const PARENT: &str = "synthetic-pi-replay";
    const PROMPT: &str = "Review the sample timetable.";
    let parent = sessions.join(format!("2026-01-01T00-00-05-000Z_{PARENT}.jsonl"));
    let mut markers = vec![Marker::new("pi", PARENT, None, PROMPT)];
    let mut results = Vec::new();
    for (run, id, prompt, timestamp) in [
        (
            "east",
            "synthetic-pi-east",
            "Check eastbound departures.",
            "2026-01-01T00:00:06Z",
        ),
        (
            "west",
            "synthetic-pi-west",
            "Check westbound arrivals.",
            "2026-01-01T00:00:07Z",
        ),
    ] {
        let child = parent
            .with_extension("")
            .join(run)
            .join("run-0")
            .join("session.jsonl");
        fs::create_dir_all(child.parent().unwrap()).unwrap();
        let header = json!({"type":"session","version":3,"id":id,"timestamp":timestamp,"cwd":project,"parentSession":parent});
        let task = json!({"type":"message","id":"task","parentId":null,"timestamp":timestamp,
            "message":{"role":"user","content":prompt}});
        let (units, text) = if run == "east" {
            (2, "Two trains depart.")
        } else {
            (3, "Three trains arrive.")
        };
        let reply = answer(run, "task", timestamp, units, text);
        let mut journal = format!("{header}\n{task}\n{reply}\n");
        if run == "east" {
            // The later append continues the answer, not this sibling branch.
            let sibling = json!({"type":"message","id":"alternate","parentId":"task",
                "timestamp":timestamp,"message":{"role":"user","content":"Check platform changes."}});
            journal.push_str(&format!("{sibling}\n"));
        }
        fs::write(&child, journal).unwrap();
        results.push(json!({"runId":run,"index":0,"sessionFile":child,"usage":usage(units)}));
        markers.push(Marker::new("pi", id, Some(PARENT), prompt));
    }
    let header = json!({"type":"session","version":3,"id":PARENT,"cwd":project,"timestamp":"2026-01-01T00:00:05Z"});
    let user = json!({"type":"message","id":"prompt","parentId":null,
        "timestamp":"2026-01-01T00:00:05Z","message":{"role":"user","content":PROMPT}});
    let call = json!({"type":"message","id":"launch","parentId":"prompt",
        "timestamp":"2026-01-01T00:00:05Z","message":{"role":"assistant",
            "provider":"anthropic","model":"claude-sonnet-4-6","responseId":"parent-launch","usage":usage(1),"content":[
            {"type":"toolCall","name":"subagent","id":"workers","arguments":{}}]}});
    let result = json!({"type":"message","id":"result","parentId":"launch",
        "timestamp":"2026-01-01T00:00:08Z","message":{"role":"toolResult","toolName":"subagent",
            "toolCallId":"workers","details":{"runId":"timetable","results":results}}});
    // A second collection can report the same child totals after a restart.
    let report = |id: &str, previous: &str| {
        json!({
            "type":"usage","kind":"subagent","id":id,"parentId":previous,
            "timestamp":"2026-01-01T00:00:09Z","provider":"anthropic",
            "model":"claude-sonnet-4-6","usage":usage(5)
        })
    };
    let first = report("collection", "result");
    let repeat = report("repeat", "collection");
    fs::write(
        parent,
        format!("{header}\n{user}\n{call}\n{result}\n{first}\n{repeat}\n"),
    )
    .unwrap();
    markers
}
