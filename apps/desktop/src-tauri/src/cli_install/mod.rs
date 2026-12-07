pub(crate) mod probe;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod shell_path;

use crate::analytics::{self, event::CliOperation};
use crate::local_tools;
pub use antiburn_cli_runtime::{CliInstallState, CliRuntime};
use antiburn_cli_runtime::{Installation, RuntimeDigestCache, file_name};
use serde::Serialize;
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{Emitter, Manager};

/// The terminal command is separate from the private CLI used by Desktop.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct TerminalStatus {
    pub command: &'static str,
    pub availability: TerminalAvailability,
}

/// Closed results from link and shell PATH inspection. No shell scripts run.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum TerminalAvailability {
    Ready,
    LinkUnavailable,
    LinkConflict,
    PathMissing,
    PathUnverified,
    CommandShadowed,
}

/// Settings reads runtime and terminal status independently.
#[derive(Serialize)]
pub struct SettingsStatus {
    #[serde(flatten)]
    install: CliInstallState,
    terminal: Option<TerminalStatus>,
}

impl SettingsStatus {
    fn with_terminal(
        app: &tauri::AppHandle,
        installation: &Installation,
        install: CliInstallState,
    ) -> Self {
        let terminal = install
            .runtime
            .as_ref()
            .and_then(|_| terminal_status(app, installation, TerminalCheck::Inspect));
        Self { install, terminal }
    }

    /// An upgrade diagnostic can coexist with a working, receipt-validated CLI.
    fn after_reconcile_error(
        app: &tauri::AppHandle,
        installation: &Installation,
        diagnostic: String,
    ) -> Self {
        let revision = local_tools::revision(app);
        let runtime = match installation.runtime_for_test() {
            Ok((_lock, runtime)) => {
                local_tools::installed(app, &runtime);
                Some(runtime)
            }
            Err(error) => {
                local_tools::resolution_error(app, revision, &error);
                None
            }
        };
        Self::with_terminal(
            app,
            installation,
            CliInstallState {
                runtime,
                diagnostic: Some(diagnostic),
            },
        )
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum TerminalCheck {
    Inspect,
    Startup,
    Repair,
}

fn installation(app: &tauri::AppHandle) -> Result<Installation, String> {
    let data = app
        .path()
        .app_data_dir()
        .map_err(|e| format!("Cannot locate the app data directory for the CLI: {e}"))?;
    let terminal = if cfg!(debug_assertions) || !cfg!(feature = "distribution") {
        data.join("cli").join("terminal").join(file_name())
    } else if cfg!(windows) {
        app.path()
            .local_data_dir()
            .map_err(|e| e.to_string())?
            .join("antiburn")
            .join("bin")
            .join(file_name())
    } else {
        app.path()
            .home_dir()
            .map_err(|e| format!("Cannot locate the home directory for the CLI: {e}"))?
            .join(".local")
            .join("bin")
            .join(file_name())
    };
    Ok(Installation {
        root: data.join("cli"),
        terminal,
        payload: None,
        target: env!("ANTIBURN_CLI_TARGET").into(),
    })
}

/// Only startup and Repair need a payload. Read and Test use the installed runtime.
fn payload_directory(app: &tauri::AppHandle) -> Result<PathBuf, String> {
    if tauri::is_dev() {
        // Concurrent launchers can replace Tauri's copy in a shared target directory.
        return option_env!("ANTIBURN_DEV_CLI_PAYLOAD")
            .map(PathBuf::from)
            .filter(|path| path.is_dir())
            .ok_or_else(|| "Development CLI payload is missing. Launch with `pnpm --filter @antiburn/desktop dev` to prepare it.".into());
    }
    app.path()
        .resource_dir()
        .map(|directory| directory.join("cli-payload"))
        .map_err(|e| {
            format!("Cannot locate bundled CLI resources: {e}. Quit and reopen Desktop. If the problem continues, reinstall it.")
        })
}

/// Resolve only the durable runtime whose bytes match its installation receipt.
pub fn resolve_cli(app: &tauri::AppHandle) -> Result<CliRuntime, String> {
    installation(app)?.resolve().map_err(|e| e.to_string())
}

/// Recheck the receipt and file identity. Preserve evidence about a missing or unusable runtime.
pub fn inspect_cli(app: &tauri::AppHandle) -> anyhow::Result<CliRuntime> {
    let cache = app.state::<Mutex<RuntimeDigestCache>>();
    let mut cache = cache
        .lock()
        .map_err(|_| anyhow::anyhow!("CLI cache is unavailable"))?;
    installation(app)
        .map_err(anyhow::Error::msg)?
        .resolve_cached(&mut cache)
}

/// Keep this lock alive while probing or binding the returned runtime.
/// This prevents another managed installer from replacing the tested executable.
pub(crate) fn runtime_for_test(
    app: &tauri::AppHandle,
) -> anyhow::Result<(std::fs::File, CliRuntime)> {
    installation(app)
        .map_err(anyhow::Error::msg)?
        .runtime_for_test()
}

/// Run on the CLI worker. Terminal and release skill writes hold the runtime lock.
fn reconcile(app: &tauri::AppHandle, startup: bool) -> Result<SettingsStatus, String> {
    let mut installation = installation(app)?;
    let Some(sealed_digest) = option_env!("ANTIBURN_CLI_PAYLOAD_SHA256") else {
        return Ok(SettingsStatus::after_reconcile_error(
            app,
            &installation,
            "This Desktop build has no bundled CLI payload. Use `pnpm --filter @antiburn/desktop dev` for a development build.".into(),
        ));
    };
    let payload = match payload_directory(app) {
        Ok(directory) => directory,
        Err(error) => {
            return Ok(SettingsStatus::after_reconcile_error(
                app,
                &installation,
                error,
            ));
        }
    };
    installation.payload = Some(payload);
    let (_lock, runtime) = match installation.reconcile_for_binding(startup, Some(sealed_digest)) {
        Ok(ready) => ready,
        Err(error) => {
            return Ok(SettingsStatus::after_reconcile_error(
                app,
                &installation,
                format!("{error:#}"),
            ));
        }
    };
    local_tools::installed(app, &runtime);
    #[cfg(target_os = "macos")]
    if crate::local_tools::release_skill::enabled(app) {
        crate::local_tools::release_skill::install(app, &runtime);
    }
    let mode = if startup {
        TerminalCheck::Startup
    } else {
        TerminalCheck::Repair
    };
    let terminal = terminal_status(app, &installation, mode);
    Ok(SettingsStatus {
        install: CliInstallState {
            runtime: Some(runtime),
            diagnostic: None,
        },
        terminal,
    })
}

async fn reconcile_in_background(
    app: &tauri::AppHandle,
    startup: bool,
    staging: local_tools::Staging,
) -> Result<SettingsStatus, String> {
    let app = app.clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _staging = staging;
        reconcile(&app, startup)
    })
    .await
    .map_err(|e| e.to_string())?
}

pub fn start(app: &tauri::AppHandle) {
    app.manage(Mutex::new(RuntimeDigestCache::default()));
    if !automatic_installation(
        cfg!(feature = "distribution"),
        cfg!(debug_assertions),
        &app.config().identifier,
    ) {
        return;
    }
    let staging = local_tools::Staging::begin(app);
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = reconcile_in_background(&app, true, staging).await;
        let result = complete(result, healthy, |succeeded| {
            analytics::record_cli_operation(&app, CliOperation::Startup, succeeded)
        });
        match result {
            Ok(state) => {
                if let Some(error) = &state.install.diagnostic {
                    tracing::warn!(event = "cli_installation_unavailable", error = %error);
                }
                let _ = app.emit_to("settings", "cli-install:state", &state);
            }
            Err(error) => {
                tracing::warn!(event = "cli_installation_unavailable", error = %error);
            }
        }
    });
}

fn automatic_installation(distribution: bool, debug: bool, identifier: &str) -> bool {
    (distribution && !debug) || (debug && identifier == crate::local_tools::DEBUG_IDENTIFIER)
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn terminal_command(distribution: bool, debug: bool, identifier: &str) -> Option<&'static str> {
    automatic_installation(distribution, debug, identifier).then_some(if debug {
        "antiburn-dev"
    } else {
        "antiburn"
    })
}

/// Read the terminal status on a worker after validating the private runtime.
pub(crate) fn inspect_terminal(app: &tauri::AppHandle) -> Option<TerminalStatus> {
    terminal_status(app, &installation(app).ok()?, TerminalCheck::Inspect)
}

fn terminal_status(
    app: &tauri::AppHandle,
    installation: &Installation,
    mode: TerminalCheck,
) -> Option<TerminalStatus> {
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        let command = terminal_command(
            cfg!(feature = "distribution"),
            cfg!(debug_assertions),
            &app.config().identifier,
        )?;
        let availability = match app.path().home_dir() {
            Ok(home) => check_terminal(&home, command, installation, mode),
            Err(_) => TerminalAvailability::LinkUnavailable,
        };
        Some(TerminalStatus {
            command,
            availability,
        })
    }
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    {
        let _ = (app, installation, mode);
        None
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn check_terminal(
    home: &std::path::Path,
    name: &str,
    installation: &Installation,
    mode: TerminalCheck,
) -> TerminalAvailability {
    use antiburn_cli_runtime::TerminalLink;
    use shell_path::PathStatus;

    let command = home.join(".local/bin").join(name);
    let created = mode != TerminalCheck::Inspect
        && installation
            .link_terminal(&command)
            .is_ok_and(|created| created);
    match installation.terminal_link(&command) {
        Ok(TerminalLink::Managed) => {}
        Ok(TerminalLink::Conflict) => return TerminalAvailability::LinkConflict,
        Ok(TerminalLink::Missing) | Err(_) => return TerminalAvailability::LinkUnavailable,
    }
    let Some(shell) = std::env::var_os("SHELL")
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
        .or_else(shell_path::account_shell)
    else {
        return TerminalAvailability::PathUnverified;
    };
    let config = match shell.file_name().and_then(std::ffi::OsStr::to_str) {
        Some("zsh") => std::env::var_os("ZDOTDIR"),
        Some("fish") => std::env::var_os("XDG_CONFIG_HOME"),
        _ => None,
    }
    .map(PathBuf::from)
    .filter(|path| path.is_absolute());
    match shell_path::check_path(
        home,
        &shell,
        config.as_deref(),
        &command,
        created || mode == TerminalCheck::Repair,
    ) {
        Ok(PathStatus::Ready) => TerminalAvailability::Ready,
        Ok(PathStatus::Missing) => TerminalAvailability::PathMissing,
        Ok(PathStatus::Shadowed) => TerminalAvailability::CommandShadowed,
        Err(_) => TerminalAvailability::PathUnverified,
    }
}

fn healthy(state: &SettingsStatus) -> bool {
    state.install.runtime.is_some() && state.install.diagnostic.is_none()
}

fn complete<T>(
    result: Result<T, String>,
    successful: impl FnOnce(&T) -> bool,
    record: impl FnOnce(bool),
) -> Result<T, String> {
    record(result.as_ref().is_ok_and(successful));
    result
}

#[tauri::command]
pub async fn get_cli_install_state(app: tauri::AppHandle) -> Result<SettingsStatus, String> {
    tauri::async_runtime::spawn_blocking(move || {
        let installation = installation(&app)?;
        Ok(SettingsStatus::with_terminal(
            &app,
            &installation,
            installation.state(None),
        ))
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn test_cli_installation(app: tauri::AppHandle) -> Result<CliRuntime, String> {
    let worker_app = app.clone();
    let result = async {
        let revision = local_tools::revision(&app);
        let (_lock, runtime) =
            tauri::async_runtime::spawn_blocking(move || runtime_for_test(&worker_app))
                .await
                .map_err(|e| e.to_string())?
                .map_err(|error| {
                    local_tools::resolution_error(&app, revision, &error);
                    error.to_string()
                })?;
        let result = probe::test(&runtime).await;
        local_tools::tested(&app, &runtime, &result);
        result.map_err(|error| error.to_string())?;
        Ok(runtime)
    }
    .await;
    complete(
        result,
        |_| true,
        |succeeded| analytics::record_cli_operation(&app, CliOperation::Test, succeeded),
    )
}

#[tauri::command]
pub async fn repair_cli_installation(app: tauri::AppHandle) -> Result<SettingsStatus, String> {
    let result = async {
        let staging = local_tools::Staging::begin(&app);
        let state = reconcile_in_background(&app, false, staging).await?;
        let _ = app.emit_to("settings", "cli-install:state", &state);
        Ok(state)
    }
    .await;
    complete(result, healthy, |succeeded| {
        analytics::record_cli_operation(&app, CliOperation::Repair, succeeded)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn automatic_setup_keeps_debug_and_release_profiles_separate() {
        assert!(automatic_installation(
            false,
            true,
            crate::local_tools::DEBUG_IDENTIFIER
        ));
        assert!(automatic_installation(true, false, "ai.antiburn.desktop"));
        assert!(!automatic_installation(false, true, "ai.antiburn.desktop"));
        assert!(!automatic_installation(
            false,
            false,
            crate::local_tools::DEBUG_IDENTIFIER
        ));
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn terminal_commands_keep_debug_and_release_profiles_separate() {
        assert_eq!(
            terminal_command(false, true, crate::local_tools::DEBUG_IDENTIFIER),
            Some("antiburn-dev")
        );
        assert_eq!(
            terminal_command(true, false, "ai.antiburn.desktop"),
            Some("antiburn")
        );
        assert_eq!(terminal_command(false, false, "ai.antiburn.desktop"), None);
        assert_eq!(terminal_command(false, true, "ai.antiburn.desktop"), None);
    }

    #[test]
    fn completion_records_one_outcome_and_preserves_the_result() {
        for result in [Ok(true), Ok(false), Err("worker failed".to_owned())] {
            let expected = result.clone();
            let mut outcomes = Vec::new();
            let output = complete(result, |value| *value, |outcome| outcomes.push(outcome));
            assert_eq!(output, expected);
            assert_eq!(outcomes, vec![expected.is_ok_and(|value| value)]);
        }
    }
}

#[cfg(all(test, any(target_os = "macos", target_os = "linux")))]
#[path = "tests/packaged_terminal_tests.rs"]
mod packaged_terminal_tests;
