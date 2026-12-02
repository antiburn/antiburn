use super::*;
use rusqlite::Connection;
use serde_json::Value;
use std::{fs, os::unix::fs::DirBuilderExt, process::Command};

#[test]
#[ignore = "Stage a native CLI with scripts/build-cli-sidecar.mjs first"]
fn packaged_debug_skill_finds_and_reads_a_local_session_after_repair() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let data = home.join(DEBUG_IDENTIFIER);
    let profile = home.join("opencode");
    for dir in [&data, &profile] {
        fs::DirBuilder::new().mode(0o700).create(dir).unwrap();
    }
    let cli = antiburn_cli_runtime::Installation {
        root: data.join("cli"),
        terminal: data.join("cli/terminal/antiburn-cli"),
        payload: Some(Path::new(env!("CARGO_MANIFEST_DIR")).join("cli-payload")),
        target: antiburn_cli_runtime::TARGET.into(),
    };
    let tools = Installation { data, profile };
    cli.reconcile_at_startup().unwrap();
    tools.reconcile(&cli.resolve().unwrap()).unwrap();
    let path = tools.skill_directory().join("SKILL.md");
    let skill = fs::read_to_string(&path).unwrap();
    fs::remove_file(cli.resolve().unwrap().executable).unwrap();
    cli.reconcile().unwrap();
    tools.reconcile(&cli.resolve().unwrap()).unwrap();
    assert_eq!(fs::read_to_string(path).unwrap(), skill);

    let source = home.join("example-session.jsonl");
    fs::write(&source, concat!(
        r#"{"type":"user","sessionId":"example-session","uuid":"first","parentUuid":null,"message":{"role":"user","content":"Check the retry test."}}"#,
        "\n",
    )).unwrap();
    let db = Connection::open(tools.data.join("antiburn-debug.sqlite3")).unwrap();
    db.execute_batch(
        "CREATE TABLE session (
            environment_key TEXT, agent TEXT, session_id TEXT, title TEXT, title_source TEXT,
            updated_at_epoch INTEGER, source_kind TEXT, source_label TEXT, source_format TEXT
        )",
    )
    .unwrap();
    db.execute(
        r#"INSERT INTO session VALUES ('native','claude-code','example-session','Invoice retry',
           'explicit',42,'file',?1,'"claude_jsonl"')"#,
        [source.to_str().unwrap()],
    )
    .unwrap();
    drop(db);
    let run = |command: &str, arguments: &[&str]| -> Value {
        let output = Command::new("/bin/sh")
            .args(["-c", command, "installed-skill"])
            .args(arguments)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", "")
            .output()
            .unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        serde_json::from_slice(&output.stdout).unwrap()
    };
    let search = skill
        .lines()
        .find(|line| line.contains(" search 'invoice retry'"))
        .unwrap();
    let results = run(search, &[]);
    let identity = &results["sessions"][0]["local"]["identity"];
    let get = skill
        .lines()
        .find(|line| line.contains(" get '<session_id>'"))
        .unwrap()
        .replace("'<session_id>'", "\"$1\"")
        .replace("'<agent>'", "\"$2\"")
        .replace("'<environment_key>'", "\"$3\"");
    let document = run(
        &get,
        &[
            identity["session_id"].as_str().unwrap(),
            identity["agent"].as_str().unwrap(),
            identity["environment_key"].as_str().unwrap(),
        ],
    );
    assert_eq!(document["session_id"], identity["session_id"]);
    assert_eq!(
        document["document"]["messages"][0]["parts"][0]["text"],
        "Check the retry test."
    );
}
