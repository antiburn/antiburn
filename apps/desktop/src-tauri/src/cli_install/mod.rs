pub(crate) mod probe;
#[cfg(any(target_os = "macos", target_os = "linux"))]
mod shell_path;

use crate::analytics::{self, event::CliOperation};
pub use antiburn_cli_runtime::{CliInstallState, CliRuntime};
use antiburn_cli_runtime::{Installation, RuntimeDigestCache, file_name};
use std::path::PathBuf;
use std::sync::Mutex;
use tauri::{Emitter, Manager};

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
    if cfg!(debug_assertions) && tauri::is_dev() {
        // Tauri copies development resources beside the executable, but its
        // resource lookup rejects symlinked Cargo target directories on macOS.
        let executable = std::env::current_exe()
            .map_err(|e| format!("Cannot locate the development CLI payload: {e}"))?;
        let payload = executable
            .parent()
            .ok_or("Cannot locate the development app directory")?
            .join("cli-payload");
        if !payload.is_dir() {
            return Err("Development CLI payload is missing. Launch with `pnpm --filter @antiburn/desktop dev` to prepare it.".into());
        }
        return Ok(payload);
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

/// Inspect cached receipt-bound bytes while retaining typed lock-contention errors.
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
) -> Result<(std::fs::File, CliRuntime), String> {
    installation(app)?
        .runtime_for_test()
        .map_err(|e| e.to_string())
}

/// Run on the CLI worker. Release skill writes hold the same lock as staging.
fn reconcile(app: &tauri::AppHandle, startup: bool) -> Result<(CliInstallState, bool), String> {
    let mut installation = installation(app)?;
    let Some(sealed_digest) = option_env!("ANTIBURN_CLI_PAYLOAD_SHA256") else {
        return Ok((
            installation.state(Some("This Desktop build has no bundled CLI payload. Use `pnpm --filter @antiburn/desktop dev` for a development build.".into())),
            false,
        ));
    };
    installation.payload = match payload_directory(app) {
        Ok(directory) => Some(directory),
        Err(error) => return Ok((installation.state(Some(error)), false)),
    };
    let (_lock, runtime) = match installation.reconcile_for_binding(startup, Some(sealed_digest)) {
        Ok(ready) => ready,
        Err(error) => return Ok((installation.state(Some(format!("{error:#}"))), false)),
    };
    #[cfg(target_os = "macos")]
    if crate::local_tools::release_skill::enabled(app) {
        crate::local_tools::release_skill::install(app, &runtime);
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let (diagnostic, terminal_created) = match link_terminal(app, &installation) {
        Ok(created) => (None, created),
        Err(error) => (Some(error), false),
    };
    #[cfg(not(any(target_os = "macos", target_os = "linux")))]
    let (diagnostic, terminal_created) = (None, false);
    Ok((
        CliInstallState {
            runtime: Some(runtime),
            diagnostic,
        },
        terminal_created,
    ))
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
fn link_terminal(app: &tauri::AppHandle, installation: &Installation) -> Result<bool, String> {
    let Some(name) = terminal_command(
        cfg!(feature = "distribution"),
        cfg!(debug_assertions),
        &app.config().identifier,
    ) else {
        return Ok(false);
    };
    let path = app
        .path()
        .home_dir()
        .map_err(|e| format!("Cannot locate the home directory for the CLI: {e}"))?
        .join(".local/bin")
        .join(name);
    installation
        .link_terminal(&path)
        .map_err(|e| format!("{e:#}"))
}

async fn reconcile_in_background(
    app: &tauri::AppHandle,
    startup: bool,
) -> Result<CliInstallState, String> {
    let worker_app = app.clone();
    let (state, _terminal_created) =
        tauri::async_runtime::spawn_blocking(move || reconcile(&worker_app, startup))
            .await
            .map_err(|e| e.to_string())??;
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    let state = {
        let mut state = state;
        if healthy(&state)
            && (_terminal_created || !startup)
            && terminal_command(
                cfg!(feature = "distribution"),
                cfg!(debug_assertions),
                &app.config().identifier,
            )
            .is_some()
            && let Err(error) = configure_shell_path(app).await
        {
            state.diagnostic = Some(format!("{error:#}"));
        }
        state
    };
    Ok(state)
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
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let result = reconcile_in_background(&app, true).await;
        let result = complete(result, healthy, |succeeded| {
            analytics::record_cli_operation(&app, CliOperation::Startup, succeeded)
        });
        match result {
            Ok(state) => {
                if let Some(error) = &state.diagnostic {
                    tracing::warn!(event = "cli_installation_unavailable", error = %error);
                }
                let _ = app.emit_to("settings", "cli-install:state", state);
                crate::local_tools::request_setup(&app);
            }
            Err(error) => {
                tracing::warn!(event = "cli_installation_unavailable", error = %error);
                crate::local_tools::request_setup(&app);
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

#[cfg(any(target_os = "macos", target_os = "linux"))]
async fn configure_shell_path(app: &tauri::AppHandle) -> anyhow::Result<()> {
    let home = app.path().home_dir()?;
    tauri::async_runtime::spawn_blocking(move || {
        let shell = std::env::var_os("SHELL")
            .filter(|path| !path.is_empty())
            .map(PathBuf::from)
            .or_else(shell_path::account_shell)
            .ok_or_else(|| anyhow::anyhow!("Cannot identify the shell"))?;
        let config = match shell.file_name().and_then(std::ffi::OsStr::to_str) {
            Some("zsh") => std::env::var_os("ZDOTDIR"),
            Some("fish") => std::env::var_os("XDG_CONFIG_HOME"),
            _ => None,
        }
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
        shell_path::ensure_path(&home, &shell, config.as_deref())
    })
    .await?
    .map_err(|error| error.context("Check your shell startup files or add ~/.local/bin to PATH"))
}

fn healthy(state: &CliInstallState) -> bool {
    state.runtime.is_some() && state.diagnostic.is_none()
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
pub async fn get_cli_install_state(app: tauri::AppHandle) -> Result<CliInstallState, String> {
    tauri::async_runtime::spawn_blocking(move || Ok(installation(&app)?.state(None)))
        .await
        .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn test_cli_installation(app: tauri::AppHandle) -> Result<CliRuntime, String> {
    let worker_app = app.clone();
    let result = async {
        let (_lock, runtime) =
            tauri::async_runtime::spawn_blocking(move || runtime_for_test(&worker_app))
                .await
                .map_err(|e| e.to_string())??;
        probe::test(&runtime).await.map_err(|e| e.to_string())?;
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
pub async fn repair_cli_installation(app: tauri::AppHandle) -> Result<CliInstallState, String> {
    let result = async {
        let state = reconcile_in_background(&app, false).await?;
        let _ = app.emit_to("settings", "cli-install:state", &state);
        crate::local_tools::request_setup(&app);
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
