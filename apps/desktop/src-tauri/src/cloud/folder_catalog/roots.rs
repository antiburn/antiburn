use std::{
    collections::HashSet,
    path::{Path, PathBuf},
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

/// Local hints. A catalog still checks every path before it uses a hint.
#[derive(Clone, Default)]
pub struct FolderRoots {
    pub home: Option<PathBuf>,
    pub documents: Option<PathBuf>,
    pub projects: Option<PathBuf>,
    pub ghq_roots: Vec<PathBuf>,
    pub ghq_incomplete: bool,
    /// A timed out config read can be retried without losing OS locations.
    pub retry_config: bool,
    pub protected: Vec<(&'static str, PathBuf)>,
}

impl FolderRoots {
    pub(in crate::cloud) fn saved_access(&self, path: &Path) -> super::FolderAccess {
        let mut policy = AccessPolicy::new(self.home.clone(), HashSet::new());
        policy.protected_roots.clone_from(&self.protected);
        // This runs while rendering a snapshot. The Windows component check
        // needs a blocking worker, as does any attempt to open the folder.
        policy
            .lexical_check(path)
            .err()
            .unwrap_or(super::FolderAccess::Unavailable)
    }

    /// Resolve OS locations and bounded local configuration without running
    /// Git or opening the directories named in configuration.
    /// Skip Git includes and symlinked configs, and report an incomplete scan.
    pub async fn from_desktop<R: Runtime>(app: &AppHandle<R>) -> Self {
        let fallback = Self {
            home: home_hint(),
            protected: protected_locations().to_vec(),
            ghq_incomplete: true,
            retry_config: true,
            ..Self::default()
        };
        let app = app.clone();
        let deadline = tokio::time::Instant::now() + STALL_TIME;
        let Ok(permit) = tokio::time::timeout_at(deadline, FILESYSTEM_SLOTS.acquire()).await else {
            return fallback;
        };
        let permit = permit.expect("catalog slots stay open");
        let mut roots = fallback.clone();
        let task = tokio::task::spawn_blocking(move || {
            let _permit = permit;
            roots.home = app.path().home_dir().ok().or(roots.home);
            if cfg!(windows) {
                roots.documents = app.path().document_dir().ok();
            }
            roots.retry_config = false;
            roots.load_config();
            roots
        });
        match tokio::time::timeout_at(deadline, task).await {
            Ok(Ok(roots)) => roots,
            Ok(Err(_)) | Err(_) => fallback,
        }
    }

    fn load_config(&mut self) {
        let Some(home) = &self.home else {
            return;
        };
        let mut policy = AccessPolicy::new(Some(home.clone()), HashSet::new());
        policy.protected_roots.clone_from(&self.protected);
        let xdg = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        if cfg!(target_os = "linux") {
            let contents = policy
                .read_regular(&xdg.join("user-dirs.dirs"), MAX_CONFIG_BYTES)
                .ok()
                .flatten();
            self.projects = projects_path(home, contents.as_deref());
        }

        let mut configured = Vec::new();
        let mut incomplete = false;
        if let Some(paths) = std::env::var_os("GHQ_ROOT").filter(|value| !value.is_empty()) {
            let mut paths = std::env::split_paths(&paths);
            configured.extend(paths.by_ref().take(MAX_GHQ_ROOTS));
            incomplete |= paths.next().is_some();
        } else {
            let paths = std::env::var_os("GIT_CONFIG_GLOBAL").map_or_else(
                || vec![xdg.join("git/config"), home.join(".gitconfig")],
                |path| vec![PathBuf::from(path)],
            );
            for path in paths {
                match policy.read_regular(&path, MAX_CONFIG_BYTES) {
                    Ok(Some(bytes)) => {
                        let (paths, skipped) = configured_ghq_roots(&bytes);
                        configured.extend(paths);
                        incomplete |= skipped;
                    }
                    Ok(None) => {}
                    Err(_) => incomplete = true,
                }
            }
            if configured.is_empty() {
                configured.push(home.join("ghq"));
            }
        }
        let mut seen = HashSet::new();
        self.ghq_roots = configured
            .into_iter()
            .map(|path| match path.strip_prefix("~") {
                Ok(suffix) => home.join(suffix),
                Err(_) => path,
            })
            .filter(|path| {
                let valid = super::access::bounded_path(path);
                incomplete |= !valid;
                valid && seen.insert(path.clone())
            })
            .take(MAX_GHQ_ROOTS + 1)
            .collect();
        self.ghq_incomplete = incomplete || self.ghq_roots.len() > MAX_GHQ_ROOTS;
        self.ghq_roots.truncate(MAX_GHQ_ROOTS);
    }
}

/// Ask macOS for its user directory paths without opening those directories.
/// Callers also check the standard names under home.
#[cfg(target_os = "macos")]
pub(super) fn protected_locations() -> &'static [(&'static str, PathBuf)] {
    use objc2::rc::autoreleasepool;
    use objc2_foundation::{
        NSSearchPathDirectory, NSSearchPathDomainMask, NSSearchPathForDirectoriesInDomains,
    };
    use std::sync::OnceLock;

    static LOCATIONS: OnceLock<Vec<(&'static str, PathBuf)>> = OnceLock::new();
    LOCATIONS.get_or_init(|| {
        autoreleasepool(|_| {
            [
                ("Documents", NSSearchPathDirectory::DocumentDirectory),
                ("Desktop", NSSearchPathDirectory::DesktopDirectory),
                ("Downloads", NSSearchPathDirectory::DownloadsDirectory),
            ]
            .into_iter()
            .flat_map(|(name, dir)| {
                NSSearchPathForDirectoriesInDomains(
                    dir,
                    NSSearchPathDomainMask::UserDomainMask,
                    true,
                )
                .iter()
                .map(|path| (name, PathBuf::from(path.to_string())))
                .collect::<Vec<_>>()
            })
            .collect()
        })
    })
}

#[cfg(not(target_os = "macos"))]
pub(super) fn protected_locations() -> &'static [(&'static str, PathBuf)] {
    &[]
}

fn projects_path(home: &Path, config: Option<&[u8]>) -> Option<PathBuf> {
    let configured = config
        .and_then(|bytes| std::str::from_utf8(bytes).ok())
        .and_then(|text| {
            text.lines()
                .rev()
                .find_map(|line| line.trim_start().strip_prefix("XDG_PROJECTS_DIR="))
        });
    let path = match configured {
        Some(value) => {
            let value = value.trim().strip_prefix('"')?.strip_suffix('"')?;
            if value.contains(['\\', '"', '`']) {
                return None;
            }
            if value == "$HOME" {
                return None;
            }
            if let Some(suffix) = value.strip_prefix("$HOME/") {
                home.join(suffix)
            } else {
                PathBuf::from(value)
            }
        }
        None => home.join("Projects"),
    };
    (path.is_absolute() && path != home).then_some(path)
}

/// Read only direct ghq roots from a bounded config. Ignore Git includes.
fn configured_ghq_roots(config: &[u8]) -> (Vec<PathBuf>, bool) {
    let Ok(config) = std::str::from_utf8(config) else {
        return (Vec::new(), true);
    };
    let mut ghq = false;
    let mut skipped = false;
    let mut roots = Vec::new();
    for line in config.trim_start_matches('\u{feff}').lines() {
        let mut line = line.trim();
        if let Some(section) = line.strip_prefix('[') {
            let Some((section, rest)) = section.rsplit_once(']') else {
                return (roots, true);
            };
            let section = section
                .split([' ', '\t', '.'])
                .next()
                .unwrap_or_default()
                .to_ascii_lowercase();
            skipped |= matches!(section.as_str(), "include" | "includeif");
            ghq = section == "ghq";
            line = rest.trim_start();
        }
        if !ghq {
            continue;
        }
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        if !key.trim().eq_ignore_ascii_case("root") {
            continue;
        }
        let value = value.trim();
        let value = if let Some(value) = value.strip_prefix('"') {
            value.strip_suffix('"')
        } else {
            value.split(['#', ';']).next().map(str::trim_end)
        };
        match value {
            Some(value)
                if !value.is_empty() && !value.ends_with('\\') && roots.len() < MAX_GHQ_ROOTS =>
            {
                roots.push(PathBuf::from(value));
            }
            _ => skipped = true,
        }
    }
    (roots, skipped)
}

#[cfg(test)]
#[path = "../tests/folder_catalog_roots_tests.rs"]
mod tests;
