//! Pi agent log discovery.
//!
//! Pi stores session transcripts at `~/.pi/agent/sessions/`. Each
//! subdirectory encodes the working directory in its name (double-dash
//! bookends, hyphen between components, e.g. `--Users-foo-projects-bar--`)
//! and contains JSONL session files named `{ISO-timestamp}_{UUIDv7}.jsonl`.
//!
//! CWD is read directly from the `{"type":"session","cwd":"..."}` record on
//! the first line of each transcript rather than decoded from the folder
//! name. The in-content `cwd` is unambiguous; the folder name is not (a
//! repo name containing `-` is indistinguishable from a path separator).
//! No `path_codec` entry is needed for Pi.

use std::path::{Path, PathBuf};

use crate::discovery::file_pages::{FilePages, is_jsonl};
use crate::discovery::scanner::AgentKind;
use crate::discovery::{
    AgentExplorer, DirectSessionSource, DiscoveryBatch, SessionLog, SessionSource, SurfacePaths,
    WatchRoot, env_path_when_real_home, home_dir,
};
use async_trait::async_trait;
use tokio::sync::mpsc;

mod children;

pub struct PiExplorer;

/// Reserve transcripts in Pi worker directories for the verified roster.
/// This check cannot prove a relationship or authorize a file read.
pub fn is_worker_path(path: &Path) -> bool {
    children::layout(path).is_some()
        && path
            .ancestors()
            .nth(3)
            .and_then(Path::file_name)
            .and_then(|name| name.to_str())
            .is_some_and(|stem| {
                stem == "session"
                    || stem
                        .rsplit_once('_')
                        .is_some_and(|(prefix, id)| !prefix.is_empty() && !id.is_empty())
            })
}

#[async_trait]
impl AgentExplorer for PiExplorer {
    async fn discover_recent(&self, _now: i64, _since_secs: i64) -> Vec<SessionLog> {
        session_pages().collect(AgentKind::Pi, is_jsonl).await
    }

    async fn discover_recent_batches(
        &self,
        agent: AgentKind,
        _now: i64,
        _since_secs: i64,
        batch_size: usize,
        sender: mpsc::Sender<DiscoveryBatch>,
    ) {
        session_pages()
            .send(agent, batch_size, is_jsonl, sender)
            .await;
    }

    /// Find the newest file with the exact native ID across the Pi stores.
    async fn direct_session_source(&self, session_id: &str) -> DirectSessionSource {
        find_session_source(configured_roots(), session_id).await
    }

    fn supports_subagents(&self) -> bool {
        true
    }

    async fn list_subagents(&self, parent: &Path) -> Vec<PathBuf> {
        children::verified(parent, true)
            .await
            .into_values()
            .collect()
    }

    async fn locate_subagent(&self, parent: &Path, id: &str) -> Option<PathBuf> {
        children::verified(parent, false).await.remove(id)
    }

    /// Read the current header on a blocking thread. The ID alone cannot
    /// prove that the file still belongs to a previously listed parent.
    fn subagent_id(&self, path: &Path) -> Option<String> {
        children::header_id(path)
    }

    /// Owns the Pi agent sessions tree at `~/.pi/agent/sessions/**`. Single
    /// substring covers macOS / Linux; Windows Pi support is unverified but
    /// would still match if the path were normalised to forward slashes
    /// under `%USERPROFILE%/.pi/agent/`.
    ///
    /// Substring → `surface_paths` bucket:
    /// - `/.pi/agent/`  → `cli` (Pi is a CLI-only agent)
    fn owns_path(&self, path_lower: &str) -> bool {
        path_lower.contains("/.pi/agent/")
    }

    fn unmatched_surface(&self) -> &'static str {
        "cli"
    }

    /// CLI-only: `~/.pi/agent/sessions/`. Pi has no IDE companion today.
    fn surface_paths(&self, home: &Path) -> SurfacePaths {
        SurfacePaths {
            cli: session_roots(home),
            ide_desktop: Vec::new(),
            mirror: Vec::new(),
        }
    }

    /// The same sessions root discovery walks, `PI_AGENT_DIR` included.
    fn watch_roots(&self, home: &Path) -> Vec<WatchRoot> {
        self.surface_paths(home)
            .cli
            .into_iter()
            .map(WatchRoot::recursive)
            .collect()
    }

    /// Pi filenames are `{ISO-timestamp}_{UUIDv7}.jsonl`. The header also has
    /// an ID, but the filename remains the stable discovery identity source.
    /// Recover the UUID suffix so the scanner can populate `session_id`.
    ///
    /// Requires a `_` separator: a stem with no underscore is not a valid Pi
    /// session filename and returns `None` rather than guessing.
    fn recover_session_id_from_path(&self, file: &Path) -> Option<String> {
        if is_worker_path(file) {
            return None;
        }
        file.file_stem()
            .and_then(|s| s.to_str())
            .and_then(|stem| stem.rsplit_once('_'))
            .map(|(_, uuid)| uuid)
            .filter(|s| !s.is_empty())
            .map(String::from)
    }
}

/// Derive the parent from the store layout. A worker can forge `parentSession`
/// or launch a real descendant without a launch in the top-level session.
fn top_level_parent(path: &Path, roots: &[PathBuf]) -> Option<PathBuf> {
    let stem = path.ancestors().skip(3).step_by(3).find(|stem| {
        stem.parent()
            .and_then(Path::parent)
            .is_some_and(|store| roots.iter().any(|root| root == store))
    })?;
    let mut parent = stem.as_os_str().to_owned();
    parent.push(".jsonl");
    Some(parent.into())
}

async fn find_session_source(roots: Vec<PathBuf>, session_id: &str) -> DirectSessionSource {
    let pages = store_pages(roots.clone());
    let (send, mut receive) = mpsc::channel::<DiscoveryBatch>(1);
    let id = session_id.to_owned();
    let matches = move |path: &Path| {
        if !is_jsonl(path) {
            return false;
        }
        if children::layout(path).is_some() {
            return children::header_id(path).as_deref() == Some(&id);
        }
        PiExplorer.recover_session_id_from_path(path).as_deref() == Some(&id)
            && children::matches_parent(path, &id)
    };
    let select = async {
        let mut selected: Option<SessionLog> = None;
        let mut last_parent = None;
        let mut verified_path = None;
        while let Some(batch) = receive.recv().await {
            for candidate in batch.candidates {
                let SessionSource::File(path) = &candidate.source else {
                    continue;
                };
                if children::layout(path).is_some() {
                    let Some(parent) = top_level_parent(path, &roots) else {
                        continue;
                    };
                    // FilePages walks each tree depth first. Verify it once per lookup.
                    if last_parent.as_ref() != Some(&parent) {
                        verified_path = children::verified(&parent, true).await.remove(session_id);
                        last_parent = Some(parent);
                    }
                    if verified_path.as_ref() != Some(path) {
                        continue;
                    }
                }
                if selected.as_ref().is_none_or(|current| {
                    candidate.updated_at > current.updated_at
                        || (candidate.updated_at == current.updated_at
                            && candidate.source_label() < current.source_label())
                }) {
                    selected = Some(candidate);
                }
            }
        }
        selected
    };
    let (_, selected) = tokio::join!(pages.send(AgentKind::Pi, 64, matches, send), select);
    selected.map_or(DirectSessionSource::Missing, |log| {
        DirectSessionSource::Found(log.source)
    })
}

#[cfg(test)]
pub(crate) fn sample_log_path(home: &Path) -> PathBuf {
    home.join(".pi")
        .join("agent")
        .join("sessions")
        .join("--Users-test-projects-foo--")
        .join("2026-05-26T01-02-03-000Z_019e61cd-aaaa-bbbb-cccc-dddddddddddd.jsonl")
}

fn session_pages() -> FilePages {
    store_pages(configured_roots())
}

fn configured_roots() -> Vec<PathBuf> {
    home_dir().map_or_else(Vec::new, |home| session_roots(&home))
}

fn store_pages(roots: Vec<PathBuf>) -> FilePages {
    // Each delegation adds the parent stem, run and worker directories.
    FilePages::new(roots, 1, 1 + 3 * 8).with_layout(children::accepts)
}

fn session_roots(home: &Path) -> Vec<PathBuf> {
    session_roots_in(
        home,
        env_path_when_real_home(home, "PI_AGENT_DIR").as_deref(),
        env_path_when_real_home(home, "PI_CODING_AGENT_DIR").as_deref(),
    )
}

fn session_roots_in(
    home: &Path,
    legacy_override: Option<&Path>,
    current_override: Option<&Path>,
) -> Vec<PathBuf> {
    let default = home.join(".pi").join("agent");
    let omp_root = super::omp::config_root_in(home);
    let mut roots = Vec::new();
    for agent_dir in [Some(default.as_path()), legacy_override, current_override]
        .into_iter()
        .flatten()
    {
        // The OMP reader owns journals under its configuration root.
        if !agent_dir.starts_with(&omp_root) {
            let sessions = agent_dir.join("sessions");
            if sessions.is_absolute() && !roots.contains(&sessions) {
                roots.push(sessions);
            }
        }
    }
    roots
}

#[cfg(test)]
async fn log_dirs_in(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();
    for root in session_roots(home) {
        let mut entries = match crate::discovery::source_fs::asynchronous::read_dir(root).await {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            if entry.file_type().await.is_ok_and(|kind| kind.is_dir()) {
                dirs.push(entry.path());
            }
        }
    }
    dirs
}

#[cfg(test)]
#[path = "tests/pi_tests.rs"]
mod tests;
