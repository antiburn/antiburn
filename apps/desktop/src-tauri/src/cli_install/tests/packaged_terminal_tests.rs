use super::{shell_path, terminal_command};
use antiburn_cli_runtime::Installation;
use std::{path::Path, process::Command};

#[test]
#[ignore = "Stage two distinct native payloads and set ANTIBURN_TEST_PREVIOUS_CLI_PAYLOAD"]
fn new_terminal_uses_the_installed_command_after_upgrade_and_repair() {
    let previous = std::env::var_os("ANTIBURN_TEST_PREVIOUS_CLI_PAYLOAD")
        .expect("Set ANTIBURN_TEST_PREVIOUS_CLI_PAYLOAD to the first native payload directory");
    let current = Path::new(env!("CARGO_MANIFEST_DIR")).join("cli-payload");
    for (debug, identifier) in [
        (false, "ai.antiburn.desktop"),
        (true, crate::local_tools::DEBUG_IDENTIFIER),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let home = temp.path().canonicalize().unwrap();
        let data = home.join(identifier);
        let name = terminal_command(!debug, debug, identifier).unwrap();
        let bin = home.join(".local/bin").join(name);
        let bash = Path::new("/bin/bash");
        std::fs::write(home.join(".bash_profile"), "export PATH=/usr/bin:/bin\n").unwrap();
        let mut cli = Installation {
            root: data.join("cli"),
            terminal: data.join("cli/terminal/antiburn-cli"),
            payload: Some(previous.clone().into()),
            target: antiburn_cli_runtime::TARGET.into(),
        };
        let mut digests = Vec::new();
        for step in 0..3 {
            if step == 1 {
                cli.payload = Some(current.clone());
            }
            let (lock, runtime) = cli.reconcile_for_binding(step == 0, None).unwrap();
            assert_eq!(cli.link_terminal(&bin).unwrap(), step == 0);
            drop(lock);
            assert_eq!(
                shell_path::check_path(&home, bash, None, &bin, true).unwrap(),
                shell_path::PathStatus::Ready
            );
            digests.push(runtime.sha256);
            let output = Command::new(bash)
                .args([
                    "--noprofile",
                    "-ic",
                    r#"test "$(command -v "$1")" = "$2" && /usr/bin/cmp -s "$2" "$3" && exec "$1" capabilities --json"#,
                    "fixture",
                    name,
                ])
                .arg(&bin)
                .arg(cli.payload.as_ref().unwrap().join("antiburn-cli"))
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
            let caps: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
            assert_eq!(caps["version"], runtime.version);
            assert_eq!(
                caps["delivery_protocols"],
                serde_json::json!(["delivery-v1"])
            );
        }
        assert_ne!(digests[0], digests[1]);
        assert_eq!(digests[1], digests[2]);
    }
}
