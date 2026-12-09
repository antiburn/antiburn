//! Receipt-validated CLI status and desktop skill setup.
//!
//! See `docs/cli-installation.md` for profile binding and ownership rules.

mod installation;
#[cfg(target_os = "macos")]
pub(crate) mod release_skill;
mod state;

use std::fs::File;
use std::sync::{Mutex, MutexGuard};

use serde::Serialize;
use tauri::{Emitter, Manager};

use crate::cli_install::{self, TerminalStatus};
use state::Observation;

pub(crate) const DEBUG_IDENTIFIER: &str = "ai.antiburn.desktop.debug";

/// `installed` confirms the private CLI. `ready` also requires its test and skill.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    Pending,
    Installed,
    Ready,
    Unavailable,
    Failed,
}

/// Closed local diagnostics. Paths, process output, and raw errors stay private.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    DevelopmentToolsDisabled,
    UnsupportedPlatform,
    CliUnavailable,
    CliTestFailed,
    ProfileUnavailable,
    ProfileChanged,
    OwnedFileChanged,
    OwnershipConflict,
    SetupUnavailable,
}

/// A passed CLI test and installed skill do not prove host discovery or callbacks.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    /// Monotonic within this app process. Ignore responses below the latest revision.
    pub revision: u64,
    /// `ready` requires both the tested CLI digest and owned generated files.
    pub phase: Phase,
    /// The app resolved a receipt-validated internal runtime.
    pub cli_installed: bool,
    /// The resolved runtime passed its bounded, empty-PATH capability test.
    pub cli_tested: bool,
    /// The generated skill and bound config match their ownership receipts.
    pub skill_installed: bool,
    /// Independent status for the terminal command. Does not affect `phase`.
    pub terminal: Option<TerminalStatus>,
    /// A closed setup failure class, not a raw error or filesystem path.
    pub reason: Option<Reason>,
}

impl Status {
    fn initial(reason: Option<Reason>) -> Self {
        Self {
            revision: 0,
            phase: if reason.is_some() {
                Phase::Unavailable
            } else {
                Phase::Pending
            },
            cli_installed: false,
            cli_tested: false,
            skill_installed: false,
            terminal: None,
            reason,
        }
    }

    fn cli_failure(reason: Reason, cli_installed: bool) -> Self {
        Self {
            revision: 0,
            phase: Phase::Failed,
            cli_installed,
            cli_tested: false,
            skill_installed: false,
            terminal: None,
            reason: Some(reason),
        }
    }

    fn installed() -> Self {
        Self {
            phase: Phase::Installed,
            cli_installed: true,
            ..Self::initial(None)
        }
    }

    fn checked(result: Result<(), Reason>, terminal: Option<TerminalStatus>) -> Self {
        Self {
            revision: 0,
            phase: if result.is_ok() {
                Phase::Ready
            } else {
                Phase::Failed
            },
            cli_installed: true,
            cli_tested: true,
            skill_installed: result.is_ok(),
            terminal,
            reason: result.err(),
        }
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Snapshot {
    status: Status,
    runtime_sha256: Option<String>,
}

struct Controller {
    state: Mutex<state::State>,
    inspection: Mutex<()>,
}

impl Controller {
    fn new() -> Self {
        Self {
            state: Mutex::new(state::State::new()),
            inspection: Mutex::new(()),
        }
    }

    fn lock(&self) -> MutexGuard<'_, state::State> {
        self.state
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// Serialize disk reads through publication on a blocking worker. A newer
    /// confirmed result from startup, Repair, or Test can supersede the read.
    fn inspect(
        &self,
        read: impl FnOnce(&Snapshot) -> Observation,
        publish: impl FnOnce(&Status),
    ) -> Status {
        let _inspection = self
            .inspection
            .lock()
            .unwrap_or_else(|poison| poison.into_inner());
        let snapshot = self.lock().snapshot();
        if snapshot.status.phase == Phase::Pending {
            return snapshot.status;
        }
        let observation = read(&snapshot);
        let (status, changed) = self
            .lock()
            .observe(Some(snapshot.status.revision), observation);
        if changed {
            publish(&status);
        }
        status
    }
}

/// Use the same profile and platform rules for debug skill setup and its Settings controls.
pub(crate) fn debug_skill_unavailable(app: &tauri::AppHandle) -> Option<Reason> {
    if !cfg!(debug_assertions) || app.config().identifier != DEBUG_IDENTIFIER {
        Some(Reason::DevelopmentToolsDisabled)
    } else if !cfg!(target_os = "macos") {
        Some(Reason::UnsupportedPlatform)
    } else {
        None
    }
}

/// Register the status controller before the startup installer can publish a result.
pub(crate) fn start(app: &tauri::AppHandle) {
    app.manage(Controller::new());
}

fn emit(app: &tauri::AppHandle, status: &Status) {
    if debug_skill_unavailable(app).is_some() {
        let _ = app.emit_to(
            crate::onboarding_window::LABEL,
            "local-tools:changed",
            status,
        );
    } else {
        let _ = app.emit("local-tools:changed", status);
    }
}

/// Take the revision before an unlocked observation. Newer confirmed evidence supersedes it.
pub(crate) fn revision(app: &tauri::AppHandle) -> u64 {
    app.state::<Controller>().lock().snapshot().status.revision
}

fn observe(app: &tauri::AppHandle, revision: Option<u64>, observation: Observation) -> Status {
    let (status, changed) = app
        .state::<Controller>()
        .lock()
        .observe(revision, observation);
    if changed {
        emit(app, &status);
    }
    status
}

/// Report bytes validated under the installer's lock, before terminal or skill setup.
pub(crate) fn installed(app: &tauri::AppHandle, runtime: &cli_install::CliRuntime) {
    observe(app, None, Observation::Installed(runtime.sha256.clone()));
}

/// A failed resolver releases its lock before the caller can publish its result.
pub(crate) fn resolution_error(app: &tauri::AppHandle, revision: u64, error: &anyhow::Error) {
    observe(app, Some(revision), Observation::resolution_error(error));
}

/// Publish the Settings test result while the caller still holds the tested runtime lock.
pub(crate) fn tested(
    app: &tauri::AppHandle,
    runtime: &cli_install::CliRuntime,
    result: &anyhow::Result<()>,
) {
    observe(app, None, Observation::probe(runtime, result));
}

/// Keep reads pending until startup or Repair finishes. Dropping the last guard
/// also queues skill setup for a supported debug profile.
pub(crate) struct Staging(tauri::AppHandle);

impl Staging {
    pub(crate) fn begin(app: &tauri::AppHandle) -> Self {
        let status = app.state::<Controller>().lock().begin_staging();
        emit(app, &status);
        Self(app.clone())
    }
}

impl Drop for Staging {
    fn drop(&mut self) {
        let (status, worker) = self
            .0
            .state::<Controller>()
            .lock()
            .finish_staging(debug_skill_unavailable(&self.0).is_none());
        emit(&self.0, &status);
        if let Some(worker) = worker {
            run_setup(&self.0, worker);
        }
    }
}

struct Running<'a> {
    app: &'a tauri::AppHandle,
    controller: &'a Controller,
    worker: u64,
}

impl Drop for Running<'_> {
    fn drop(&mut self) {
        let status = self.controller.lock().abort_setup(self.worker);
        if let Some(status) = status {
            emit(self.app, &status);
        }
    }
}

/// Only supported debug profiles start this worker, after CLI staging releases its lock.
fn run_setup(app: &tauri::AppHandle, worker: u64) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let controller = app.state::<Controller>();
        let _running = Running {
            app: &app,
            controller: &controller,
            worker,
        };
        loop {
            let before = revision(&app);
            let (runtime_lock, observation) = setup(&app).await;
            let (status, rerun) = controller.lock().finish_setup(
                worker,
                runtime_lock.is_none().then_some(before),
                observation,
            );
            drop(runtime_lock);
            tracing::debug!(
                event = "local_tools_setup",
                revision = status.revision,
                phase = ?status.phase,
                reason = ?status.reason,
                cli_installed = status.cli_installed,
                cli_tested = status.cli_tested,
                skill_installed = status.skill_installed,
            );
            emit(&app, &status);
            if !rerun {
                break;
            }
        }
    });
}

async fn setup(app: &tauri::AppHandle) -> (Option<File>, Observation) {
    let worker = app.clone();
    let prepared =
        tauri::async_runtime::spawn_blocking(move || cli_install::runtime_for_test(&worker)).await;
    let (runtime_lock, runtime) = match prepared {
        Ok(Ok(value)) => value,
        Ok(Err(error)) => return (None, Observation::resolution_error(&error)),
        Err(_) => return (None, Observation::Inconclusive),
    };
    installed(app, &runtime);
    let result = cli_install::probe::test(&runtime).await;
    if result.is_err() {
        return (Some(runtime_lock), Observation::probe(&runtime, &result));
    }
    let digest = runtime.sha256.clone();
    let worker = app.clone();
    let (result, terminal) = tauri::async_runtime::spawn_blocking(move || {
        let terminal = cli_install::inspect_terminal(&worker);
        let result =
            installation::Installation::for_app(&worker).and_then(|i| i.reconcile(&runtime));
        (result, terminal)
    })
    .await
    .unwrap_or((Err(Reason::SetupUnavailable), None));
    (
        Some(runtime_lock),
        Observation::Skills {
            sha256: digest,
            result,
            terminal,
        },
    )
}

/// Recheck skill evidence only for the same previously tested runtime.
fn inspect_runtime(
    snapshot: &Snapshot,
    inspected: anyhow::Result<cli_install::CliRuntime>,
    inspect_files: impl FnOnce(&cli_install::CliRuntime) -> (Result<(), Reason>, Option<TerminalStatus>),
) -> Observation {
    let runtime = match inspected {
        Ok(runtime) => runtime,
        Err(error) => return Observation::resolution_error(&error),
    };
    if snapshot.runtime_sha256.as_ref() == Some(&runtime.sha256)
        && snapshot.status.cli_tested
        && matches!(snapshot.status.phase, Phase::Ready | Phase::Failed)
    {
        let (result, terminal) = inspect_files(&runtime);
        Observation::Skills {
            sha256: runtime.sha256,
            result,
            terminal,
        }
    } else {
        Observation::Installed(runtime.sha256)
    }
}

/// Inspect the current receipt-bound runtime without testing or repairing it.
/// Other windows see debug skill status only when that setup is supported.
#[tauri::command]
pub async fn get_local_tools_status(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
) -> Result<Status, String> {
    if window.label() != crate::onboarding_window::LABEL
        && let Some(reason) = debug_skill_unavailable(&app)
    {
        return Ok(Status::initial(Some(reason)));
    }
    let status = app.state::<Controller>().lock().snapshot().status;
    if status.phase == Phase::Pending {
        return Ok(status);
    }
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<Controller>().inspect(
            |snapshot| {
                inspect_runtime(snapshot, cli_install::inspect_cli(&app), |runtime| {
                    let result = match snapshot.status.reason {
                        Some(reason) => Err(reason),
                        None => installation::Installation::for_app(&app)
                            .and_then(|i| i.inspect(runtime)),
                    };
                    (result, cli_install::inspect_terminal(&app))
                })
            },
            |status| emit(&app, status),
        )
    })
    .await
    .map_err(|_| "Local tool status is unavailable.".to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli_install::TerminalAvailability;

    #[test]
    fn status_wire_contract_contains_only_closed_setup_metadata() {
        let status = Status::checked(
            Err(Reason::OwnershipConflict),
            Some(TerminalStatus {
                command: "antiburn-dev",
                availability: TerminalAvailability::PathUnverified,
            }),
        );
        assert_eq!(
            serde_json::to_value(status).unwrap(),
            serde_json::json!({
                "revision": 0, "phase": "failed", "cliInstalled": true, "cliTested": true,
                "skillInstalled": false, "reason": "ownership_conflict",
                "terminal": { "command": "antiburn-dev", "availability": "path_unverified" },
            }),
        );
        let disabled = Status::initial(Some(Reason::DevelopmentToolsDisabled));
        assert_eq!(disabled.phase, Phase::Unavailable);
        assert!(!disabled.cli_installed && !disabled.cli_tested && !disabled.skill_installed);
        assert!(disabled.terminal.is_none());
        assert_eq!(
            serde_json::to_value(Status::installed()).unwrap(),
            serde_json::json!({
                "revision": 0, "phase": "installed", "cliInstalled": true, "cliTested": false,
                "skillInstalled": false, "reason": null, "terminal": null,
            })
        );
    }
}
