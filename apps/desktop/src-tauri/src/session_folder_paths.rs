//! Shared eligibility rules for session folders shown by local and Cloud UI.

#[cfg(feature = "cloud")]
use antiburn_local::paths::protected;
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};

pub(crate) struct SessionFolderPaths<'a> {
    homes: Vec<PathBuf>,
    managed_roots: Vec<PathBuf>,
    #[cfg(feature = "cloud")]
    grants: &'a HashSet<String>,
    #[cfg(not(feature = "cloud"))]
    marker: std::marker::PhantomData<&'a ()>,
}

impl<'a> SessionFolderPaths<'a> {
    pub(crate) fn new(_grants: &'a HashSet<String>) -> Self {
        let homes = native_project_homes();
        let managed_roots: Vec<PathBuf> = homes
            .iter()
            .flat_map(|home| managed_project_roots(home))
            .collect();
        #[cfg(target_os = "macos")]
        let managed_roots = {
            // SAFETY: getuid has no arguments and does not modify memory.
            let uid = unsafe { libc::getuid() };
            let name = format!("claude-{uid}");
            let mut roots = managed_roots;
            roots.extend([
                Path::new("/tmp").join(&name),
                Path::new("/private/tmp").join(name),
            ]);
            roots
        };
        Self {
            homes,
            managed_roots,
            #[cfg(feature = "cloud")]
            grants: _grants,
            #[cfg(not(feature = "cloud"))]
            marker: std::marker::PhantomData,
        }
    }

    pub(crate) fn is_hidden(path: &Path) -> bool {
        path.components().any(|part| {
            matches!(part, Component::Normal(name) if name.as_encoded_bytes().starts_with(b"."))
        })
    }

    #[cfg(feature = "cloud")]
    pub(crate) fn includes(&self, environment: &str, cwd: &str) -> bool {
        if environment != "native" {
            return true;
        }
        crate::store::cloud_capture::sync::valid_project_path(cwd)
            && self.includes_path(Path::new(cwd))
    }

    #[cfg(feature = "cloud")]
    pub(crate) fn includes_path(&self, path: &Path) -> bool {
        path.is_absolute() && self.access_allowed(path) && !self.is_managed(path)
    }

    #[cfg(feature = "cloud")]
    pub(crate) fn access_allowed(&self, path: &Path) -> bool {
        !protected::cwd_resolution_blocked(path, self.grants)
            && !self
                .homes
                .iter()
                .any(|home| protected::cwd_resolution_blocked_in(home, path, self.grants))
    }

    pub(crate) fn is_managed(&self, path: &Path) -> bool {
        self.homes
            .iter()
            .any(|home| codex_generated_project(path, home))
            || self.managed_roots.iter().any(|root| path.starts_with(root))
    }

    #[cfg(feature = "cloud")]
    pub(crate) fn allows_upload<'p>(
        &self,
        path: &Path,
        approved: impl Iterator<Item = &'p Path> + Clone,
    ) -> bool {
        !self.is_managed(path)
            && !protected::cwd_resolution_blocked(path, self.grants)
            && self.homes.iter().all(|home| {
                !protected::cwd_resolution_blocked_in(home, path, self.grants)
                    && protected::protected_dir_name_in(home, path).is_none_or(|dir| {
                        approved.clone().any(|folder| {
                            path.starts_with(folder)
                                && protected::protected_dir_name_in(home, folder).as_ref()
                                    == Some(&dir)
                        })
                    })
            })
    }
}

fn managed_project_roots(home: &Path) -> Vec<PathBuf> {
    use antiburn_local::discovery::{agents::antigravity, app_config_dir_in};
    let claude = app_config_dir_in("Claude", home);
    [
        claude.join("local-agent-mode-sessions"),
        claude.join("claude-code-sessions"),
        claude.join("scratch-workspaces"),
        claude.join("side-session-notes"),
        home.join(".claude/projects"),
        home.join(".codex/sessions"),
        home.join(".codex/archived_sessions"),
    ]
    .into_iter()
    .chain(antigravity::brain_roots_in(home))
    .flat_map(|root| [root.canonicalize().unwrap_or_else(|_| root.clone()), root])
    .collect()
}

#[cfg(target_os = "macos")]
fn account_home() -> Option<&'static Path> {
    use std::{ffi::CStr, os::unix::ffi::OsStrExt, sync::OnceLock};

    static ACCOUNT_HOME: OnceLock<Option<PathBuf>> = OnceLock::new();
    ACCOUNT_HOME
        .get_or_init(|| {
            let mut record = std::mem::MaybeUninit::uninit();
            let mut result = std::ptr::null_mut();
            let mut buffer = vec![0u8; 16 * 1024];
            // SAFETY: The output pointers refer to writable storage for this call.
            let status = unsafe {
                libc::getpwuid_r(
                    libc::getuid(),
                    record.as_mut_ptr(),
                    buffer.as_mut_ptr().cast(),
                    buffer.len(),
                    &mut result,
                )
            };
            if status != 0 || result.is_null() {
                return None;
            }
            // SAFETY: A successful lookup returns a record backed by the live buffer.
            let directory = unsafe { (*result).pw_dir };
            if directory.is_null() {
                return None;
            }
            // SAFETY: The directory is a null-terminated string in the live buffer.
            let directory = unsafe { CStr::from_ptr(directory) };
            let home = PathBuf::from(std::ffi::OsStr::from_bytes(directory.to_bytes()));
            home.is_absolute().then_some(home)
        })
        .as_deref()
}

fn native_project_homes() -> Vec<PathBuf> {
    let profile_home = antiburn_local::paths::home_dir();
    #[cfg(target_os = "macos")]
    let native_home = account_home().filter(|home| Some(*home) != profile_home.as_deref());
    #[cfg(not(target_os = "macos"))]
    let native_home: Option<&Path> = None;
    profile_home
        .into_iter()
        .chain(native_home.map(Path::to_path_buf))
        .collect()
}

fn codex_generated_project(path: &Path, home: &Path) -> bool {
    let generated = home.join("Documents/Codex");
    let mut parts = path.components();
    if !generated.components().all(|expected| {
        parts.next().is_some_and(|actual| {
            actual == expected
                || (cfg!(any(target_os = "macos", windows))
                    && actual
                        .as_os_str()
                        .to_str()
                        .zip(expected.as_os_str().to_str())
                        .is_some_and(|(actual, expected)| actual.eq_ignore_ascii_case(expected)))
        })
    }) {
        return false;
    }
    let Some(date) = parts.next().and_then(|part| part.as_os_str().to_str()) else {
        return false;
    };
    let mut parts = date.split('-');
    let (Some(year), Some(month), Some(day), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    [year, month, day]
        .into_iter()
        .zip([4, 2, 2])
        .all(|(part, width)| part.len() == width && part.bytes().all(|byte| byte.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::{SessionFolderPaths, codex_generated_project, managed_project_roots};
    use std::collections::HashSet;
    use std::path::Path;

    #[test]
    fn excludes_only_date_scoped_codex_generated_projects() {
        let home = Path::new("/tmp/session-folder-paths-home");

        assert!(codex_generated_project(
            &home.join("Documents/Codex/2026-11-30/worktree"),
            home
        ));
        assert!(!codex_generated_project(
            &home.join("Documents/Codex/2026-1-30/worktree"),
            home
        ));
        assert!(!codex_generated_project(
            &home.join("Documents/Codex/project"),
            home
        ));
        assert!(!codex_generated_project(
            &home.join("Documents/Other/2026-11-30/worktree"),
            home
        ));
    }

    #[test]
    fn excludes_provider_managed_roots_and_allows_regular_sibling() {
        let home = Path::new("/tmp/session-folder-paths-home");
        let roots = managed_project_roots(home);

        for suffix in [
            "local-agent-mode-sessions",
            "claude-code-sessions",
            "scratch-workspaces",
            "side-session-notes",
            ".claude/projects",
            ".codex/sessions",
            ".codex/archived_sessions",
            ".gemini/antigravity/brain",
            ".gemini/antigravity-cli/brain",
            ".gemini/antigravity-ide/brain",
        ] {
            assert!(roots.iter().any(|root| root.ends_with(suffix)), "{suffix}");
        }
        assert!(roots.iter().any(|root| {
            Path::new("/tmp/session-folder-paths-home/.claude/projects/session").starts_with(root)
        }));
        assert!(!roots.iter().any(|root| {
            Path::new("/tmp/session-folder-paths-home/work/project").starts_with(root)
        }));
    }

    #[test]
    fn shared_filter_excludes_managed_paths_and_keeps_regular_projects() {
        let homes = antiburn_local::paths::home_dir()
            .into_iter()
            .collect::<Vec<_>>();
        let grants = HashSet::new();
        let paths = SessionFolderPaths::new(&grants);
        let Some(home) = homes.first() else {
            return;
        };

        assert!(paths.is_managed(&home.join("Documents/Codex/2026-11-30/project")));
        assert!(paths.is_managed(&home.join(".claude/projects/session")));
        assert!(paths.is_managed(&home.join(".codex/sessions/session")));
        assert!(paths.is_managed(&home.join(".gemini/antigravity-ide/brain/session")));
        assert!(!paths.is_managed(&home.join(".gemini/regular-project")));
        assert!(!paths.is_managed(&home.join("Projects/regular-project")));
    }
}
