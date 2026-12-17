include!("src/app_commands.rs");

use std::env;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use sha2::{Digest, Sha256};

macro_rules! command_names {
    ($( $(#[$meta:meta])* $handler:path => $name:literal, )*) => {
        &[
            $($(#[$meta])* $name,)*
        ]
    };
}

const APP_COMMANDS: &[&str] = with_app_commands!(command_names);

fn command_permission_sources() -> Vec<String> {
    ["capabilities", "permissions", "cloud-capabilities"]
        .into_iter()
        .flat_map(|directory| {
            fs::read_dir(directory)
                .unwrap_or_else(|error| panic!("failed to read {directory}: {error}"))
        })
        .filter_map(|entry| {
            let path = entry
                .expect("failed to read a permission source path")
                .path();
            path.is_file().then_some(path)
        })
        .map(|path| {
            fs::read_to_string(&path)
                .unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
        })
        .collect()
}

fn contains_quoted_value(source: &str, expected: &str) -> bool {
    source
        .lines()
        .map(str::trim)
        .filter(|line| !line.starts_with('#'))
        .any(|line| {
            line.split('"')
                .skip(1)
                .step_by(2)
                .any(|value| value == expected)
        })
}

fn validate_command_permissions() {
    let sources = command_permission_sources();
    let missing = APP_COMMANDS
        .iter()
        .filter_map(|command| {
            let permission = format!("allow-{}", command.replace('_', "-"));
            (!sources
                .iter()
                .any(|source| contains_quoted_value(source, &permission)))
            .then_some(*command)
        })
        .collect::<Vec<_>>();

    assert!(
        missing.is_empty(),
        "registered Tauri commands have no manual permission set: {}",
        missing.join(", ")
    );
}

fn configure_windows_common_controls() {
    let is_windows_msvc = env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc");
    if is_windows_msvc {
        // Tauri manifests the app binary, but Cargo test binaries also need Common-Controls v6.
        println!(
            "cargo:rustc-link-arg=/MANIFESTDEPENDENCY:type='win32' name='Microsoft.Windows.Common-Controls' version='6.0.0.0' processorArchitecture='*' publicKeyToken='6595b64144ccf1df' language='*'"
        );
    }
}

fn configure_cli_payload(target: &str) {
    const PACKAGER: &str = "../../../scripts/build-cli-sidecar.mjs";
    println!("cargo:rerun-if-env-changed=ANTIBURN_STAGE_CLI");
    let config: serde_json::Value = env::var("TAURI_CONFIG")
        .ok()
        .map(|config| serde_json::from_str(&config).expect("invalid Tauri configuration"))
        .unwrap_or_default();
    let resources = &config["bundle"]["resources"];
    let runtime_directory = Path::new("cli-payload");
    let cli_sources = resources
        .as_object()
        .into_iter()
        .flatten()
        .filter_map(|(source, destination)| {
            let destination = Path::new(destination.as_str()?);
            if !destination.starts_with(runtime_directory) {
                return None;
            }
            assert_eq!(
                destination, runtime_directory,
                "Map the complete CLI payload directory"
            );
            Some(PathBuf::from(source))
        })
        .chain(
            resources
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .map(Path::new)
                .filter(|source| source.starts_with(runtime_directory))
                .map(|source| {
                    assert_eq!(
                        source, runtime_directory,
                        "Map the complete CLI payload directory"
                    );
                    source.to_owned()
                }),
        )
        .collect::<Vec<_>>();
    let stage = env::var_os("ANTIBURN_STAGE_CLI").map(PathBuf::from);
    let Some(payload) = cli_sources.first() else {
        assert!(stage.is_none(), "Tauri did not map the staged CLI payload");
        return;
    };
    assert_eq!(
        cli_sources.len(),
        1,
        "Tauri must map exactly one CLI payload"
    );
    let profile = env::var("PROFILE").expect("Cargo profile");
    let output = PathBuf::from(env::var_os("OUT_DIR").expect("Cargo build output directory"));
    let profile_directory = output
        .ancestors()
        .find(|path| path.file_name().is_some_and(|name| name == "build"))
        .and_then(Path::parent)
        .and_then(Path::file_name);
    assert_eq!(
        profile_directory,
        Some(std::ffi::OsStr::new(&profile)),
        "CLI payload builds require the standard debug or release Cargo profile"
    );
    if let Some(stage) = stage {
        assert_eq!(stage, *payload, "Tauri mapped a different CLI payload");
        assert_eq!(
            env::var("HOST").as_deref(),
            Ok(target),
            "CLI setup requires the host target"
        );
        for path in [
            PACKAGER,
            "../../cli/Cargo.toml",
            "../../../Cargo.toml",
            "../../../Cargo.lock",
            "../../cli/src",
            "../../../crates/antiburn-local/Cargo.toml",
            "../../../crates/antiburn-local/build.rs",
            "../../../crates/antiburn-local/src",
            "../../../crates/antiburn-local/tests/fixtures/tool_catalog.json",
            "../../../crates/antiburn-local/vendor/libsqlite3-sys",
            "../../../crates/antiburn-checks-store/Cargo.toml",
            "../../../crates/antiburn-checks-store/src",
        ] {
            println!("cargo:rerun-if-changed={path}");
        }
        let mut packager = Command::new("node");
        packager
            .args([PACKAGER, "--target", target, "--output"])
            .arg(payload);
        if profile == "debug" {
            packager.arg("--debug");
        }
        if cfg!(feature = "cloud") {
            packager.arg("--cloud");
        }
        let status = packager.status().expect("could not start the CLI packager");
        assert!(status.success(), "CLI packager failed: {status}");
    }
    let audit: serde_json::Value = serde_json::from_slice(
        &fs::read(payload.join("native-dependencies.json"))
            .expect("CLI payload metadata is missing; build it or pass --with-cli"),
    )
    .expect("invalid CLI payload metadata");
    assert_eq!(
        audit["target"].as_str(),
        Some(target),
        "CLI payload has a different target from Desktop; rebuild it or pass --with-cli"
    );
    assert_eq!(
        audit["cloud"].as_bool(),
        Some(cfg!(feature = "cloud")),
        "CLI payload has a different Cloud feature from Desktop; rebuild it or pass --with-cli"
    );
    assert_eq!(
        audit["profile"].as_str(),
        Some(profile.as_str()),
        "CLI payload has a different Cargo profile from Desktop; rebuild it or pass --with-cli"
    );
    let manifest: serde_json::Value = serde_json::from_slice(
        &fs::read(payload.join("manifest.json")).expect("missing CLI manifest"),
    )
    .expect("invalid CLI manifest");
    let executable = if target.contains("windows") {
        "antiburn-cli.exe"
    } else {
        "antiburn-cli"
    };
    assert_eq!(
        manifest["executable"].as_str(),
        Some(executable),
        "invalid CLI executable name"
    );
    let bytes = fs::read(payload.join(executable)).expect("missing CLI payload");
    let digest: String = Sha256::digest(&bytes)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    assert_eq!(
        manifest["sha256"].as_str(),
        Some(digest.as_str()),
        "CLI manifest digest does not match the executable"
    );
    assert_eq!(
        audit["sha256"].as_str(),
        Some(digest.as_str()),
        "CLI build metadata does not match the executable"
    );
    println!("cargo:rustc-env=ANTIBURN_CLI_PAYLOAD_SHA256={digest}");
    if tauri_build::is_dev() {
        let source =
            fs::canonicalize(payload).expect("cannot locate the validated dev CLI payload");
        println!(
            "cargo:rustc-env=ANTIBURN_DEV_CLI_PAYLOAD={}",
            source.to_str().expect("dev CLI payload path must be UTF-8")
        );
    }
}

fn main() {
    let target = env::var("TARGET").expect("Cargo target");
    println!("cargo:rustc-env=ANTIBURN_CLI_TARGET={target}");
    // `analytics::config` reads these with `option_env!`, which is
    // resolved at compile time. Cargo does not track an environment variable
    // as an input unless it is told to, so without these two lines changing
    // the endpoint would leave a stale binary behind and the change would
    // look like it had no effect — the worst kind of build bug, because it
    // reads as a code problem.
    println!("cargo:rerun-if-env-changed=ANTIBURN_ANALYTICS_URL");
    println!("cargo:rerun-if-env-changed=ANTIBURN_ANALYTICS_OPERATOR");
    println!("cargo:rerun-if-env-changed=ANTIBURN_ANALYTICS_ENABLED");
    println!("cargo:rerun-if-env-changed=GOOGLE_ANTIGRAVITY_2_IDE_AGY_OAUTH_CLIENT_ID");
    println!("cargo:rerun-if-env-changed=GOOGLE_ANTIGRAVITY_2_IDE_AGY_OAUTH_CLIENT_SECRET");
    for name in ["ISSUER", "RESOURCE", "DASHBOARD"] {
        println!("cargo:rerun-if-env-changed=ANTIBURN_CLOUD_{name}");
    }
    println!("cargo:rerun-if-changed=capabilities");
    println!("cargo:rerun-if-changed=permissions");
    validate_command_permissions();
    configure_windows_common_controls();
    configure_cli_payload(&target);
    let attributes = tauri_build::Attributes::new()
        .app_manifest(tauri_build::AppManifest::new().commands(APP_COMMANDS));
    tauri_build::try_build(attributes).expect("failed to build the Tauri application");
}
