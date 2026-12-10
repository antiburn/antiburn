use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

use antiburn_local::platform::process::{
    BoundedOutputOptions, BoundedOutputPolicy, bounded_headless_output_with_stdin_and_policy,
};
use tauri::{AppHandle, Manager, Runtime};

use super::{FILESYSTEM_SLOTS, STALL_TIME, access::AccessPolicy};

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_GHQ_ROOTS: usize = 32;

fn home_hint() -> Option<PathBuf> {
    let variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
}

/// Local root hints. The catalog checks permissions before visiting each path.
#[derive(Default)]
pub struct FolderRoots {
    pub home: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub ghq_roots: Vec<PathBuf>,
    /// At least one configured root could not be checked or read.
    pub ghq_incomplete: bool,
}

impl FolderRoots {
    /// Resolve the OS home and Documents folders, including XDG user dirs on
    /// Linux. Use `GHQ_ROOT` if set. Otherwise read roots from the user's
    /// local Git config. Skip Git includes and symlinked configs. Report an
    /// incomplete scan because those files can contain more roots. If the
    /// reader times out, keep an absolute home hint from the environment.
    /// On macOS, use its Documents path only when the OS path is unavailable.
    pub async fn from_desktop<R: Runtime>(
        app: &AppHandle<R>,
        granted_dirs: &HashSet<String>,
    ) -> Result<Self, tokio::task::JoinError> {
        let home = home_hint();
        let documents = if cfg!(target_os = "macos") {
            home.as_ref().map(|home| home.join("Documents"))
        } else {
            None
        };
        let fallback = Self {
            home,
            documents,
            ghq_incomplete: true,
            ..Self::default()
        };
        let app = app.clone();
        let granted_dirs = granted_dirs.clone();
        let ghq_override = std::env::var_os("GHQ_ROOT").filter(|value| !value.is_empty());
        let read_config = ghq_override.is_none();
        let deadline = tokio::time::Instant::now() + STALL_TIME;
        let Ok(permit) = tokio::time::timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
            return Ok(fallback);
        };
        let permit = permit.expect("catalog slots stay open");
        let documents_hint = fallback.documents.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let roots = Self {
                home: app.path().home_dir().ok(),
                documents: app.path().document_dir().ok().or(documents_hint),
                ..Self::default()
            };
            let configs = if read_config {
                roots.read_ghq_configs(granted_dirs)
            } else {
                (Vec::new(), false)
            };
            (roots, configs)
        });
        let Ok(roots) = tokio::time::timeout_at(deadline, task).await else {
            return Ok(fallback);
        };
        let (mut roots, (configs, mut incomplete)) = roots?;
        let mut candidates = Vec::new();
        if let Some(paths) = ghq_override {
            let mut paths = std::env::split_paths(&paths);
            candidates.extend(paths.by_ref().take(MAX_GHQ_ROOTS));
            incomplete |= paths.next().is_some();
        } else if let Some(drive_root) = roots
            .home
            .as_deref()
            .and_then(|home| home.ancestors().last())
        {
            for config in configs {
                match configured_ghq_roots(&config, drive_root).await {
                    Some((paths, skipped_includes)) => {
                        candidates.extend(paths);
                        incomplete |= skipped_includes;
                    }
                    None => incomplete = true,
                }
            }
        }
        let mut seen = HashSet::new();
        roots.ghq_roots = candidates
            .into_iter()
            .map(
                |path| match path.strip_prefix("~").ok().zip(roots.home.as_ref()) {
                    Some((suffix, home)) => home.join(suffix),
                    None => path,
                },
            )
            .filter(|path| {
                let valid = super::access::bounded_path(path);
                incomplete |= !valid;
                valid && seen.insert(path.clone())
            })
            .take(MAX_GHQ_ROOTS + 1)
            .collect();
        incomplete |= roots.ghq_roots.len() > MAX_GHQ_ROOTS;
        roots.ghq_roots.truncate(MAX_GHQ_ROOTS);
        roots.ghq_incomplete = incomplete;
        Ok(roots)
    }

    fn read_ghq_configs(&self, granted_dirs: HashSet<String>) -> (Vec<Vec<u8>>, bool) {
        let Some(home) = &self.home else {
            return (Vec::new(), true);
        };
        let policy = AccessPolicy::background(Some(home.clone()), granted_dirs);
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let global_override = std::env::var_os("GIT_CONFIG_GLOBAL").map(PathBuf::from);
        let paths = global_override.map_or_else(
            || vec![xdg.join("git/config"), home.join(".gitconfig")],
            |path| vec![path],
        );
        let mut configs = Vec::new();
        let mut incomplete = false;
        for path in paths {
            match policy.read_regular(&path, MAX_CONFIG_BYTES) {
                Ok(Some(bytes)) => configs.push(bytes),
                Ok(None) => {}
                Err(_) => incomplete = true,
            }
        }
        (configs, incomplete)
    }
}

/// Parse bounded bytes through Git without letting it open another config or
/// run a repository command. Exit 1 means the key is absent.
async fn configured_ghq_roots(config: &[u8], drive_root: &Path) -> Option<(Vec<PathBuf>, bool)> {
    let output = bounded_headless_output_with_stdin_and_policy(
        "git",
        &[
            "config",
            "--file",
            "-",
            "--no-includes",
            "--null",
            "--get-regexp",
            r"^ghq\.(.*\.)?root$|^include\.path$|^includeif\..*\.path$",
        ],
        Some(config),
        BoundedOutputOptions {
            timeout: Duration::from_millis(500),
            max_stdout_bytes: MAX_CONFIG_BYTES,
            max_stderr_bytes: 4096,
            env: &[("LC_ALL", "C"), ("GIT_CONFIG_NOSYSTEM", "1")],
            env_remove: &[],
            current_dir: Some(drive_root),
        },
        BoundedOutputPolicy {
            clear_env: true,
            fail_on_stdout_limit: true,
            kill_descendants_on_exit: true,
        },
    )
    .await;
    let output = output.ok()?;
    if output.status.code() == Some(1) && output.stdout.is_empty() && !output.truncated {
        return Some((Vec::new(), false));
    }
    if !output.status.success() || output.truncated {
        return None;
    }
    let mut incomplete = false;
    let mut roots = Vec::new();
    for bytes in output.stdout.strip_suffix(&[0])?.split(|byte| *byte == 0) {
        match std::str::from_utf8(bytes)
            .ok()
            .and_then(|entry| entry.split_once('\n'))
        {
            Some((key, path)) if key.starts_with("ghq.") && roots.len() < MAX_GHQ_ROOTS => {
                roots.push(PathBuf::from(path));
            }
            _ => incomplete = true,
        }
    }
    Some((roots, incomplete))
}

#[cfg(test)]
#[path = "../tests/folder_catalog_roots_tests.rs"]
mod tests;
