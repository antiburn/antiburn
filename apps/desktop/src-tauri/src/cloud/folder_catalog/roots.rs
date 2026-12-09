use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    time::Duration,
};

use antiburn_local::platform::process::{
    BoundedOutputOptions, BoundedOutputPolicy, bounded_headless_output_with_stdin_and_policy,
};
use tauri::{AppHandle, Manager, Runtime};

use super::{FILESYSTEM_SLOTS, access::AccessPolicy};

const MAX_CONFIG_BYTES: usize = 64 * 1024;
const MAX_GHQ_ROOTS: usize = 32;

/// Local root hints. The catalog checks permissions before visiting each path.
#[derive(Default)]
pub struct FolderRoots {
    pub home: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub ghq_roots: Vec<PathBuf>,
}

impl FolderRoots {
    /// Resolve the OS home and Documents folders, including XDG user dirs on
    /// Linux. Use `GHQ_ROOT` if set. Otherwise read roots from the user's
    /// local Git config. Skip Git includes that can point to unchecked files.
    pub async fn from_desktop<R: Runtime>(
        app: &AppHandle<R>,
        granted_dirs: &HashSet<String>,
    ) -> Result<Self, tokio::task::JoinError> {
        let app = app.clone();
        let granted_dirs = granted_dirs.clone();
        let ghq_override = std::env::var_os("GHQ_ROOT").filter(|value| !value.is_empty());
        let read_config = ghq_override.is_none();
        let permit = FILESYSTEM_SLOTS
            .acquire()
            .await
            .expect("catalog slots stay open");
        let (mut roots, configs) = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            let roots = Self {
                home: app.path().home_dir().ok(),
                documents: app.path().document_dir().ok(),
                ghq_roots: Vec::new(),
            };
            let configs = if read_config {
                roots.read_ghq_configs(granted_dirs)
            } else {
                Vec::new()
            };
            (roots, configs)
        })
        .await?;
        let mut candidates = Vec::new();
        if let Some(paths) = ghq_override {
            candidates.extend(std::env::split_paths(&paths).take(MAX_GHQ_ROOTS));
        } else if let Some(drive_root) = roots
            .home
            .as_deref()
            .and_then(|home| home.ancestors().last())
        {
            for config in configs {
                candidates.extend(configured_ghq_roots(&config, drive_root).await);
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
            .filter(|path| path.is_absolute() && seen.insert(path.clone()))
            .take(MAX_GHQ_ROOTS)
            .collect();
        Ok(roots)
    }

    fn read_ghq_configs(&self, granted_dirs: HashSet<String>) -> Vec<Vec<u8>> {
        let Some(home) = &self.home else {
            return Vec::new();
        };
        let policy = AccessPolicy {
            home: Some(home.clone()),
            granted_dirs,
        };
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        let global_override = std::env::var_os("GIT_CONFIG_GLOBAL").map(PathBuf::from);
        let paths = global_override.map_or_else(
            || vec![xdg.join("git/config"), home.join(".gitconfig")],
            |path| vec![path],
        );
        paths
            .iter()
            .filter_map(|path| policy.read_regular(path, MAX_CONFIG_BYTES).ok().flatten())
            .collect()
    }
}

/// Parse bounded bytes through Git without letting it open another config or
/// run a repository command. Exit 1 means the key is absent.
async fn configured_ghq_roots(config: &[u8], drive_root: &Path) -> Vec<PathBuf> {
    let output = bounded_headless_output_with_stdin_and_policy(
        "git",
        &[
            "config",
            "--file",
            "-",
            "--no-includes",
            "--null",
            "--get-regexp",
            r"^ghq\.(.*\.)?root$",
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
    let Ok(output) = output else {
        return Vec::new();
    };
    if !output.status.success() || output.truncated {
        return Vec::new();
    }
    output
        .stdout
        .split(|byte| *byte == 0)
        .filter_map(|bytes| std::str::from_utf8(bytes).ok())
        .filter_map(|entry| entry.split_once('\n').map(|(_, path)| path))
        .map(PathBuf::from)
        .take(MAX_GHQ_ROOTS)
        .collect()
}

#[cfg(test)]
#[path = "../tests/folder_catalog_roots_tests.rs"]
mod tests;
