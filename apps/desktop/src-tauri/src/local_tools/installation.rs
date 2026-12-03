//! Receipt-owned debug config and a generated copy of the canonical CLI skill.

use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use tauri::Manager;

use crate::agent_integrations::transaction;
use crate::cli_install::CliRuntime;

use super::{DEBUG_IDENTIFIER, Reason};

const OWNER: &str = "antiburn-debug-local-tools-v1";
pub(super) const SKILL: &str = include_str!("../../../../cli/skills/antiburn/SKILL.md");

type Result<T> = std::result::Result<T, Reason>;

/// Destinations derive from the active debug app and the user's home directory.
pub(super) struct Installation {
    pub data: PathBuf,
    pub profile: PathBuf,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct FileReceipt {
    pub(super) active: Option<Vec<u8>>,
    pub(super) pending: Option<Vec<u8>>,
}

impl FileReceipt {
    /// Keep installed write-ahead bytes authorized through an interrupted upgrade.
    pub(super) fn prepare_replacement(&mut self, current: Option<&[u8]>, proposed: Vec<u8>) {
        if current.is_some() && current == self.pending.as_deref() {
            self.active = current.map(<[u8]>::to_vec);
        }
        self.pending = Some(proposed);
    }
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Receipt {
    schema: u32,
    owner: String,
    profile: PathBuf,
    config: FileReceipt,
    skill: FileReceipt,
}

impl Installation {
    /// Resolve the shared user skills location without selecting an agent.
    pub(super) fn for_app(app: &tauri::AppHandle) -> Result<Self> {
        let data = app
            .path()
            .app_data_dir()
            .map_err(|_| Reason::SetupUnavailable)?;
        let home = app
            .path()
            .home_dir()
            .map_err(|_| Reason::ProfileUnavailable)?
            .canonicalize()
            .map_err(|_| Reason::ProfileUnavailable)?;
        let profile = home.join(".agents");
        Ok(Self { data, profile })
    }

    fn tools(&self) -> PathBuf {
        self.data.join("cli/tools")
    }

    fn skill_directory(&self) -> PathBuf {
        self.profile.join("skills/antiburn-debug")
    }

    fn claude_profile(&self) -> Result<PathBuf> {
        Ok(self
            .profile
            .parent()
            .ok_or(Reason::ProfileUnavailable)?
            .join(".claude"))
    }

    fn claude_receipt(&self) -> PathBuf {
        self.tools().join("claude-receipt.json")
    }

    fn check_binding(&self, runtime: &CliRuntime) -> Result<()> {
        if self.data.file_name().and_then(|name| name.to_str()) != Some(DEBUG_IDENTIFIER)
            || runtime.executable
                != self
                    .data
                    .join("cli/bin")
                    .join(antiburn_cli_runtime::file_name())
        {
            return Err(Reason::SetupUnavailable);
        }
        checked_directory(&self.data).map_err(|_| Reason::SetupUnavailable)?;
        checked_directory(&self.data.join("cli")).map_err(|_| Reason::SetupUnavailable)?;
        if present(&self.profile)? {
            checked_directory(&self.profile)?;
        }
        Ok(())
    }

    fn config(&self) -> Result<Vec<u8>> {
        serde_json::to_vec_pretty(&serde_json::json!({
            "data_root": self.data.parent().ok_or(Reason::SetupUnavailable)?,
            "app_identifier": DEBUG_IDENTIFIER,
            "database_filename": "antiburn-debug.sqlite3",
            "state_file": self.tools().join("state.json"),
            "log_file": self.tools().join("calls.log"),
            "pricing_snapshot_path": self.data.join("model-pricing.json"),
        }))
        .map_err(|_| Reason::SetupUnavailable)
    }

    fn skill(&self, runtime: &CliRuntime) -> Result<Vec<u8>> {
        if !SKILL.starts_with("---\nname: antiburn\n") {
            return Err(Reason::SetupUnavailable);
        }
        render_skill(
            &SKILL.replacen("name: antiburn\n", "name: antiburn-debug\n", 1),
            &runtime.executable,
            Some(&self.tools().join("config.json")),
        )
    }

    fn receipt(&self) -> Result<Option<(Receipt, Vec<u8>)>> {
        let Some(bytes) = read_optional(&self.tools().join("receipt.json"))? else {
            return Ok(None);
        };
        let receipt: Receipt =
            serde_json::from_slice(&bytes).map_err(|_| Reason::OwnershipConflict)?;
        if receipt.schema != 1 || receipt.owner != OWNER {
            return Err(Reason::OwnershipConflict);
        }
        Ok(Some((receipt, bytes)))
    }

    /// Verify exact owned files without repairing removed or modified files.
    pub(super) fn inspect(&self, runtime: &CliRuntime) -> Result<()> {
        self.check_binding(runtime)?;
        let (receipt, _) = self.receipt()?.ok_or(Reason::OwnershipConflict)?;
        if receipt.profile != self.profile {
            return Err(Reason::ProfileChanged);
        }
        let config = self.config()?;
        let skill = self.skill(runtime)?;
        let claude_receipt =
            read_optional(&self.claude_receipt())?.ok_or(Reason::OwnedFileChanged)?;
        let claude_skill: FileReceipt =
            serde_json::from_slice(&claude_receipt).map_err(|_| Reason::OwnershipConflict)?;
        for (path, file, expected) in [
            (
                self.tools().join("config.json"),
                &receipt.config,
                config.as_slice(),
            ),
            (
                self.skill_directory().join("SKILL.md"),
                &receipt.skill,
                skill.as_slice(),
            ),
            (
                self.claude_profile()?
                    .join("skills/antiburn-debug/SKILL.md"),
                &claude_skill,
                skill.as_slice(),
            ),
        ] {
            if file.pending.is_some()
                || file.active.as_deref() != Some(expected)
                || read_optional(&path)?.as_deref() != Some(expected)
            {
                return Err(Reason::OwnedFileChanged);
            }
        }
        Ok(())
    }

    /// Publish absent files and replace only receipt-owned bytes. If reset removed
    /// the receipt, keep an unchanged generated skill in place.
    /// The write-ahead receipt permits retry after interruption.
    /// Success requires the published receipt and files to pass status inspection.
    pub(super) fn reconcile(&self, runtime: &CliRuntime) -> Result<()> {
        self.check_binding(runtime)?;
        let tools = self.tools();
        let _lock = transaction::Lock::acquire(&tools).map_err(|_| Reason::SetupUnavailable)?;
        let config_path = tools.join("config.json");
        let config = self.config()?;
        let skill = self.skill(runtime)?;
        let shared = self.reconcile_shared(&config_path, &config, &skill);
        // A shared skill conflict need not block Claude if the config is ready.
        let claude = if shared.is_ok()
            || (read_optional(&config_path)
                .is_ok_and(|current| current.as_deref() == Some(config.as_slice()))
                && self.receipt().is_ok_and(|saved| {
                    saved.is_some_and(|(receipt, _)| {
                        receipt.config.active.as_deref() == Some(config.as_slice())
                    })
                })) {
            self.reconcile_claude(&skill)
        } else {
            Ok(())
        };
        shared.and(claude)?;
        self.inspect(runtime)
    }

    /// Reconcile the shared skill and its config under the setup lock.
    fn reconcile_shared(&self, config_path: &Path, config: &[u8], skill: &[u8]) -> Result<()> {
        let skill_path = self.skill_directory().join("SKILL.md");
        let skills = self.profile.join("skills");
        if present(&skills)? {
            checked_directory(&skills)?;
        }
        let current_config = read_optional(config_path)?;
        let current_skill = read_optional(&skill_path)?;
        if present(&skills.join("antiburn-debug.md"))? {
            return Err(Reason::OwnershipConflict);
        }
        let saved = self.receipt()?;
        let (mut receipt, mut receipt_bytes) = if let Some((mut receipt, bytes)) = saved {
            if receipt.profile != self.profile {
                if self.profile.file_name().and_then(|name| name.to_str()) != Some(".agents")
                    || current_skill.is_some()
                    || present(&self.skill_directory())?
                {
                    return Err(Reason::ProfileChanged);
                }
                // The previous receipt can still own the CLI config. It cannot
                // own a skill file in the new shared directory.
                receipt.profile = self.profile.clone();
                receipt.skill = FileReceipt {
                    active: None,
                    pending: None,
                };
            }
            (receipt, Some(bytes))
        } else {
            if current_skill.as_deref() == Some(skill) {
                if current_config
                    .as_ref()
                    .is_some_and(|current| current != config)
                    || fs::read_dir(self.skill_directory())
                        .map_err(|_| Reason::ProfileUnavailable)?
                        .any(|entry| !entry.is_ok_and(|entry| entry.file_name() == "SKILL.md"))
                {
                    return Err(Reason::OwnershipConflict);
                }
            } else if current_config.is_some() || present(&self.skill_directory())? {
                return Err(Reason::OwnershipConflict);
            }
            (
                Receipt {
                    schema: 1,
                    owner: OWNER.into(),
                    profile: self.profile.clone(),
                    config: FileReceipt {
                        active: None,
                        pending: current_config.clone(),
                    },
                    skill: FileReceipt {
                        active: None,
                        pending: current_skill.clone(),
                    },
                },
                None,
            )
        };
        check_owned(current_config.as_deref(), &receipt.config)?;
        check_owned(current_skill.as_deref(), &receipt.skill)?;
        let receipt_path = self.tools().join("receipt.json");
        if receipt.config.active.as_deref() != Some(config)
            || receipt.skill.active.as_deref() != Some(skill)
            || receipt.config.pending.is_some()
            || receipt.skill.pending.is_some()
        {
            receipt
                .config
                .prepare_replacement(current_config.as_deref(), config.to_vec());
            receipt
                .skill
                .prepare_replacement(current_skill.as_deref(), skill.to_vec());
            save(&receipt_path, &receipt, &mut receipt_bytes)?;
            ensure_directory(&self.profile)?;
            ensure_directory(&skills)?;
            ensure_directory(&self.skill_directory())?;
            for (path, current, proposed) in [
                (config_path, current_config.as_deref(), config),
                (&skill_path, current_skill.as_deref(), skill),
            ] {
                if current != Some(proposed) {
                    publish(path, current, proposed)?;
                }
                if read_optional(path)?.as_deref() != Some(proposed) {
                    return Err(Reason::OwnedFileChanged);
                }
            }
            receipt.config.active = receipt.config.pending.take();
            receipt.skill.active = receipt.skill.pending.take();
            save(&receipt_path, &receipt, &mut receipt_bytes)?;
        }
        Ok(())
    }

    /// Install the Claude copy after the CLI config is ready.
    fn reconcile_claude(&self, skill: &[u8]) -> Result<()> {
        let claude_profile = self.claude_profile()?;
        let claude_skills = claude_profile.join("skills");
        let claude_directory = claude_skills.join("antiburn-debug");
        let claude_path = claude_directory.join("SKILL.md");
        let current = read_optional(&claude_path)?;
        let receipt_path = self.claude_receipt();
        let mut receipt_bytes = read_optional(&receipt_path)?;
        let mut receipt: FileReceipt = if let Some(bytes) = &receipt_bytes {
            serde_json::from_slice(bytes).map_err(|_| Reason::OwnershipConflict)?
        } else {
            if present(&claude_directory)?
                && (current.as_deref() != Some(skill)
                    || fs::read_dir(&claude_directory)
                        .map_err(|_| Reason::ProfileUnavailable)?
                        .any(|entry| !entry.is_ok_and(|entry| entry.file_name() == "SKILL.md")))
            {
                return Err(Reason::OwnershipConflict);
            }
            FileReceipt {
                active: None,
                pending: current.clone(),
            }
        };
        check_owned(current.as_deref(), &receipt)?;
        if receipt.active.as_deref() == Some(skill) && receipt.pending.is_none() {
            return Ok(());
        }
        receipt.prepare_replacement(current.as_deref(), skill.to_vec());
        save(&receipt_path, &receipt, &mut receipt_bytes)?;
        ensure_directory(&claude_profile)?;
        ensure_directory(&claude_skills)?;
        ensure_directory(&claude_directory)?;
        if current.as_deref() != Some(skill) {
            publish(&claude_path, current.as_deref(), skill)?;
        }
        if read_optional(&claude_path)?.as_deref() != Some(skill) {
            return Err(Reason::OwnedFileChanged);
        }
        receipt.active = receipt.pending.take();
        save(&receipt_path, &receipt, &mut receipt_bytes)
    }
}

pub(super) fn check_owned(current: Option<&[u8]>, receipt: &FileReceipt) -> Result<()> {
    if current == receipt.active.as_deref()
        || receipt
            .pending
            .as_deref()
            .is_some_and(|pending| current == Some(pending))
    {
        Ok(())
    } else {
        Err(Reason::OwnedFileChanged)
    }
}

pub(super) fn read_optional(path: &Path) -> Result<Option<Vec<u8>>> {
    let parent = path.parent().ok_or(Reason::SetupUnavailable)?;
    match fs::symlink_metadata(parent) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(_) => Err(Reason::SetupUnavailable),
        Ok(_) => {
            checked_directory(parent)?;
            if present(path)? {
                antiburn_cli_runtime::validate_owned_file(path)
                    .map_err(|_| Reason::OwnedFileChanged)?;
            }
            transaction::read(path).map_err(|_| Reason::OwnedFileChanged)
        }
    }
}

pub(super) fn ensure_directory(path: &Path) -> Result<()> {
    if present(path)? {
        checked_directory(path)
    } else {
        checked_directory(path.parent().ok_or(Reason::ProfileUnavailable)?)?;
        transaction::private_directory(path).map_err(|_| Reason::ProfileUnavailable)?;
        checked_directory(path)
    }
}

pub(super) fn checked_directory(path: &Path) -> Result<()> {
    transaction::checked_directory(path).map_err(|_| Reason::ProfileUnavailable)?;
    antiburn_cli_runtime::validate_directory_ancestors(path).map_err(|_| Reason::ProfileUnavailable)
}

pub(super) fn present(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(_) => Err(Reason::SetupUnavailable),
    }
}

pub(super) fn save(
    path: &Path,
    receipt: &impl Serialize,
    previous: &mut Option<Vec<u8>>,
) -> Result<()> {
    let bytes = serde_json::to_vec(receipt).map_err(|_| Reason::SetupUnavailable)?;
    if previous.as_deref() != Some(bytes.as_slice()) {
        publish(path, previous.as_deref(), &bytes)?;
        *previous = Some(bytes);
    }
    Ok(())
}

/// Recheck directory and existing-file policy immediately before atomic publication.
pub(super) fn publish(path: &Path, expected: Option<&[u8]>, proposed: &[u8]) -> Result<()> {
    checked_directory(path.parent().ok_or(Reason::SetupUnavailable)?)?;
    if present(path)? {
        antiburn_cli_runtime::validate_owned_file(path).map_err(|_| Reason::OwnedFileChanged)?;
    }
    transaction::publish(path, expected, proposed).map_err(|_| Reason::SetupUnavailable)
}

/// Bind each command in a fenced `sh` block. Put one `antiburn` command per
/// line. Keep executable paths out of inline Markdown and reject multiline
/// paths so they cannot close the fence.
pub(super) fn render_skill(
    source: &str,
    executable: &Path,
    config: Option<&Path>,
) -> Result<Vec<u8>> {
    let mut command = quote(executable)?;
    if let Some(config) = config {
        command.push_str(" --config ");
        command.push_str(&quote(config)?);
    }
    let mut rendered = String::with_capacity(source.len());
    let mut shell = false;
    let mut bound = false;
    for line in source.split_inclusive('\n') {
        match (shell, line.trim_end_matches('\n')) {
            (false, "```sh") => shell = true,
            (true, "```") => shell = false,
            (true, "") => (),
            (true, _) => {
                let args = line
                    .strip_prefix("antiburn ")
                    .ok_or(Reason::SetupUnavailable)?;
                rendered.push_str(&command);
                rendered.push(' ');
                rendered.push_str(args);
                bound = true;
                continue;
            }
            (false, _) => (),
        }
        rendered.push_str(line);
    }
    if shell || !bound {
        return Err(Reason::SetupUnavailable);
    }
    Ok(rendered.into_bytes())
}

fn quote(path: &Path) -> Result<String> {
    let value = path.to_str().ok_or(Reason::SetupUnavailable)?;
    if !path.is_absolute() || value.len() > 8192 || value.chars().any(char::is_control) {
        return Err(Reason::SetupUnavailable);
    }
    Ok(format!("'{}'", value.replace('\'', "'\"'\"'")))
}

#[cfg(all(test, target_os = "macos"))]
#[path = "tests/installation_tests.rs"]
mod tests;

#[cfg(all(test, target_os = "macos"))]
#[path = "tests/packaged_skill_integration_tests.rs"]
mod packaged_skill_integration_tests;
