use super::*;
use rusqlite::Connection;
use serde_json::Value;
use std::{
    fs,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    process::Command,
};

#[tokio::test]
#[ignore = "Stage a native CLI with scripts/build-cli-sidecar.mjs first"]
async fn packaged_debug_skill_finds_and_reads_a_local_session_after_reset() {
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
    let payload = cli.payload.as_ref().unwrap();
    let manifest: antiburn_cli_runtime::Manifest =
        serde_json::from_slice(&fs::read(payload.join("manifest.json")).unwrap()).unwrap();
    let terminal = home.join(".local/bin/antiburn-dev");
    let launch = || async {
        let (_lock, runtime) = cli
            .reconcile_for_binding(true, Some(&manifest.sha256))
            .unwrap();
        cli.link_terminal(&terminal).unwrap();
        crate::cli_install::probe::test(&runtime).await.unwrap();
        tools.reconcile(&runtime).unwrap();
        tools.inspect(&runtime).unwrap();
    };
    launch().await;
    let path = tools.skill_directory().join("SKILL.md");
    let original = fs::metadata(&path).unwrap();
    let skill = fs::read_to_string(&path).unwrap();

    // Model Desktop reset in this temporary home. The OpenCode profile and
    // terminal link are outside app data and survive.
    fs::remove_dir_all(&tools.data).unwrap();
    assert!(!terminal.exists());
    assert!(fs::symlink_metadata(&terminal).unwrap().is_symlink());
    launch().await;
    assert_eq!(fs::read_to_string(&path).unwrap(), skill);
    assert_eq!(fs::metadata(&path).unwrap().ino(), original.ino());
    assert_eq!(
        fs::metadata(&path).unwrap().modified().unwrap(),
        original.modified().unwrap()
    );
    let output = Command::new("/bin/zsh")
        .args([
            "-fc",
            r#"test "$(command -v antiburn-dev)" = "$1" && exec antiburn-dev capabilities --json"#,
            "fixture",
        ])
        .arg(&terminal)
        .env_clear()
        .env("HOME", &home)
        .env("ZDOTDIR", &home)
        .env("PATH", terminal.parent().unwrap())
        .output()
        .unwrap();
    assert!(output.status.success());
    let capabilities: Value = serde_json::from_slice(&output.stdout).unwrap();
    assert_eq!(capabilities["version"], manifest.version);
    assert_eq!(
        capabilities["delivery_protocols"],
        serde_json::json!(manifest.delivery_protocols)
    );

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
    let fallback = skill
        .lines()
        .find(|line| line.contains(" --config "))
        .unwrap();
    let run = |command: &str, arguments: &[&str], path: &Path| -> Value {
        let output = Command::new("/bin/sh")
            .args(["-c", command, "installed-skill"])
            .args(arguments)
            .env_clear()
            .env("HOME", &home)
            .env("PATH", path)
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
    let results = run(search, &[], terminal.parent().unwrap());
    let direct = run(
        &search.replacen("antiburn-dev", fallback, 1),
        &[],
        Path::new(""),
    );
    assert_eq!(results["items"], direct["items"]);
    assert_eq!(results["source"], "local");
    let identity = &results["items"][0]["identity"];
    let get = skill
        .lines()
        .find(|line| line.contains(" get '<session_id>'"))
        .unwrap()
        .replace("'<session_id>'", "\"$1\"")
        .replace("'<agent>'", "\"$2\"")
        .replace("'<environment_key>'", "\"$3\"");
    let document = run(
        &get.replacen("antiburn-dev", fallback, 1),
        &[
            identity["session_id"].as_str().unwrap(),
            identity["agent"].as_str().unwrap(),
            identity["environment_key"].as_str().unwrap(),
        ],
        Path::new(""),
    );
    assert_eq!(document["source"], "local");
    assert_eq!(document["session_id"], identity["session_id"]);
    assert_eq!(
        document["document"]["messages"][0]["parts"][0]["text"],
        "Check the retry test."
    );
}
