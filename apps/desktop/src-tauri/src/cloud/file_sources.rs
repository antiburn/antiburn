//! List provider roots and page native session sources.
//! The capture library validates native ownership before reading payload.

pub(super) mod tree_scan;

#[cfg(all(test, unix))]
#[path = "file_sources/tests/root_access_tests.rs"]
mod root_access_tests;

#[cfg(test)]
#[path = "file_sources/tests/codex_admission_integration_tests.rs"]
mod codex_admission_tests;

pub(super) use tree_scan::TreeScan;

use crate::store::cloud_capture::{SourceKind, SourceSelection};
use antiburn_cloud_capture::{Candidate, Error, Limits, reopen_codex_with_policy, reopen_pi};
use antiburn_cloud_capture::{discover_cursor_cli_page, discover_cursor_ide_page};
use antiburn_cloud_sync::policy::{route_path_is_under, route_paths_equal};
use antiburn_local::discovery::agents::cursor::DISK_CURSOR;
use antiburn_local::discovery::{
    AgentExplorer,
    agents::{
        codex::{
            CodexExplorer, CodexRolloutKind, CodexState, CodexThreadState, classify_rollout_origin,
            codex_home_from_rollout, codex_thread_state_for_root,
        },
        omp::OmpExplorer,
        pi::PiExplorer,
    },
    source_path_access,
};
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

/// Use the spelling that providers record, even when Windows canonicalization
/// returns a verbatim drive path.
#[cfg(test)]
pub(super) fn provider_test_path(path: &Path) -> PathBuf {
    let canonical = path.canonicalize().unwrap();
    #[cfg(windows)]
    let canonical = PathBuf::from(canonical.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    canonical
}

/// List the local Codex and Pi roots. Report blocked roots separately from roots
/// that do not exist. An OMP root cannot also be selected as Pi.
pub(super) fn standard_roots(home: &Path) -> (Vec<SourceSelection>, bool) {
    let omp = OmpExplorer
        .watch_roots(home)
        .into_iter()
        .filter_map(|root| {
            if source_path_access(&root.path).is_allowed() {
                root.path.canonicalize().ok()
            } else {
                Some(root.path)
            }
        })
        .collect::<Vec<_>>();
    let mut partial = false;
    let roots = [
        (SourceKind::CodexJsonl, CodexExplorer.watch_roots(home)),
        (SourceKind::PiJsonl, PiExplorer.watch_roots(home)),
    ]
    .into_iter()
    .flat_map(|(source_kind, roots)| roots.into_iter().map(move |root| (source_kind, root.path)))
    .filter_map(|(source_kind, path)| {
        match source_metadata(&path) {
            Ok(metadata) if metadata.is_dir() => {}
            Err(error) if error.kind() == ErrorKind::NotFound => return None,
            _ => {
                partial = true;
                return None;
            }
        }
        if !is_canonical_source(&path) {
            partial = true;
            return None;
        }
        if source_kind == SourceKind::PiJsonl
            && omp
                .iter()
                .any(|omp| route_path_is_under(&path, omp) || route_path_is_under(omp, &path))
        {
            return None;
        }
        let Some(path) = path.to_str() else {
            partial = true;
            return None;
        };
        Some(SourceSelection {
            source_kind,
            path: path.into(),
        })
    })
    .collect();
    (roots, partial)
}

/// Windows canonicalization adds a verbatim drive prefix to ordinary paths.
/// Keep the provider's spelling for exclusions and source locators.
pub(super) fn is_canonical_source(path: &Path) -> bool {
    path.canonicalize()
        .is_ok_and(|canonical| route_paths_equal(path, &canonical))
}

fn cursor_parents(home: &Path) -> Vec<(SourceKind, PathBuf)> {
    let paths = DISK_CURSOR.surface_paths(home);
    paths
        .ide_desktop
        .into_iter()
        .map(|p| (SourceKind::CursorIdeComposer, p))
        .chain(
            paths
                .cli
                .into_iter()
                .filter(|p| p.ends_with("projects"))
                .map(|p| (SourceKind::CursorCliAgentJsonl, p)),
        )
        .collect()
}

fn source_metadata(path: &Path) -> io::Result<std::fs::Metadata> {
    if !source_path_access(path).is_allowed() {
        return Err(ErrorKind::PermissionDenied.into());
    }
    path.symlink_metadata()
}

fn cursor_root(kind: SourceKind, directory: &Path) -> io::Result<Option<SourceSelection>> {
    let path = if kind == SourceKind::CursorCliAgentJsonl {
        directory.join("agent-transcripts")
    } else {
        for name in ["workspace.json", "state.vscdb"] {
            if !source_metadata(&directory.join(name))?.is_file() {
                return Ok(None);
            }
        }
        directory.to_owned()
    };
    if !source_metadata(&path)?.is_dir() || !route_paths_equal(&path.canonicalize()?, &path) {
        return Ok(None);
    }
    Ok(path.to_str().map(|path| SourceSelection {
        source_kind: kind,
        path: path.into(),
    }))
}

#[derive(Default)]
pub(super) struct CursorRoots {
    parents: std::collections::VecDeque<(SourceKind, PathBuf)>,
    entries: Option<(SourceKind, std::fs::ReadDir)>,
    pub(super) roots: Vec<SourceSelection>,
    pub(super) partial: bool,
}

impl CursorRoots {
    pub(super) fn new(home: Option<&Path>) -> Self {
        Self {
            parents: home.map(cursor_parents).unwrap_or_default().into(),
            ..Self::default()
        }
    }

    pub(super) fn complete(&self) -> bool {
        self.entries.is_none() && self.parents.is_empty()
    }

    /// Keep the next unread entry between listing turns; a directory error leaves coverage partial.
    pub(super) fn advance(&mut self, scanning: &dyn Fn() -> bool) -> bool {
        let mut advanced = false;
        for _ in 0..128 {
            if self.complete() || !scanning() {
                break;
            }
            advanced = true;
            if let Some((kind, entries)) = &mut self.entries {
                match entries.next() {
                    Some(Ok(entry)) => {
                        let path = entry.path();
                        match source_metadata(&path) {
                            Ok(metadata) if metadata.is_dir() => match cursor_root(*kind, &path) {
                                Ok(root) => self.roots.extend(root),
                                Err(error) => self.partial |= error.kind() != ErrorKind::NotFound,
                            },
                            Ok(_) => (),
                            Err(_) => self.partial = true,
                        }
                    }
                    Some(Err(_)) => self.partial = true,
                    None => self.entries = None,
                }
            } else if let Some((kind, path)) = self.parents.pop_front() {
                if !source_path_access(&path).is_allowed() {
                    self.partial = true;
                    continue;
                }
                match std::fs::read_dir(path) {
                    Ok(entries) => self.entries = Some((kind, entries)),
                    Err(e) => self.partial |= e.kind() != ErrorKind::NotFound,
                }
            }
        }
        advanced
    }
}

pub(super) fn root_limits(kind: SourceKind, mut limits: Limits) -> Limits {
    if kind == SourceKind::CodexJsonl {
        limits.discovery_entries = 16_384;
    }
    limits
}

/// Return one Codex candidate per unambiguous filename ID, within the directory
/// budget. Do not follow links or guess at a source from a conflicting filename.
fn codex_paths(root: &Path, limits: &Limits) -> Result<BTreeMap<String, Option<PathBuf>>, Error> {
    if !root.is_absolute() || !is_canonical_source(root) {
        return Err(Error::InvalidSource);
    }
    let mut directories = vec![(root.to_owned(), 0)];
    let mut entries = 0;
    let mut files = BTreeMap::new();
    while let Some((directory, depth)) = directories.pop() {
        for entry in std::fs::read_dir(directory).map_err(|_| Error::InvalidSource)? {
            if entries >= limits.discovery_entries {
                return Err(Error::Limit);
            }
            entries += 1;
            let entry = entry.map_err(|_| Error::InvalidSource)?;
            let file_type = entry.file_type().map_err(|_| Error::InvalidSource)?;
            let path = entry.path();
            if file_type.is_dir() && depth < 3 {
                directories.push((path, depth + 1));
            } else if file_type.is_file()
                && path.extension().is_some_and(|ext| ext == "jsonl")
                && let Some(id) = CodexExplorer.recover_session_id_from_path(&path)
            {
                files
                    .entry(id)
                    .and_modify(|file| *file = None)
                    .or_insert(Some(path));
            }
        }
    }
    Ok(files)
}

/// Apply the same rule to candidate and frozen headers. A spawned thread needs
/// the matching edge and rollout path from its own native store.
pub(super) fn check_codex_header(path: &Path, id: &str, payload: &str) -> Result<(), Error> {
    let parent = match classify_rollout_origin(payload, id) {
        CodexRolloutKind::TopLevel => None,
        CodexRolloutKind::Spawned(parent) => Some(parent),
        CodexRolloutKind::Guardian | CodexRolloutKind::Internal => {
            return Err(Error::SourceExcluded);
        }
        CodexRolloutKind::ClientLabeled | CodexRolloutKind::Unverified => {
            return Err(Error::EligibilityUnverified);
        }
    };
    let root = codex_home_from_rollout(path)
        .ok_or(Error::EligibilityUnverified)?
        .join("sessions");
    let state = codex_thread_state_for_root(
        &root,
        id,
        path,
        parent.as_deref(),
        Instant::now() + Duration::from_millis(25),
    )
    .map_err(codex_state_error)?;
    match (state, parent) {
        (CodexState::Missing, None) => Ok(()),
        (CodexState::Present(result), parent) => match result.map_err(codex_state_error)? {
            CodexThreadState::Eligible => Ok(()),
            CodexThreadState::Unrecorded if parent.is_none() => Ok(()),
            _ => Err(Error::EligibilityUnverified),
        },
        (CodexState::Missing, Some(_)) => Err(Error::EligibilityUnverified),
    }
}

fn codex_state_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::WouldBlock
        | std::io::ErrorKind::Interrupted
        | std::io::ErrorKind::TimedOut => Error::Busy,
        _ => Error::EligibilityUnverified,
    }
}

fn open_listed(
    kind: SourceKind,
    root: &Path,
    path: Option<&Path>,
    id: &str,
    limits: &Limits,
) -> Result<Candidate, Error> {
    let path = path.ok_or(Error::SourceChanged)?;
    if kind == SourceKind::CodexJsonl
        && !codex_home_from_rollout(path).is_some_and(|home| home.join("sessions") == root)
    {
        return Err(Error::EligibilityUnverified);
    }
    open(kind, path, id, limits)
}

fn open(kind: SourceKind, path: &Path, id: &str, limits: &Limits) -> Result<Candidate, Error> {
    match kind {
        SourceKind::CodexJsonl => reopen_codex_with_policy(path, id, limits, check_codex_header),
        SourceKind::PiJsonl => reopen_pi(path, id, limits),
        _ => Err(Error::InvalidSource),
    }
}

/// One provider page. Unknown project membership prevents a complete count.
pub(super) struct Page {
    pub(super) candidates: Vec<Candidate>,
    pub(super) next_cursor: Option<String>,
    pub(super) partial: bool,
    /// Budget used, including entries that did not produce candidates.
    pub(super) visited: usize,
}

/// Keep healthy candidates when another file cannot be opened or has a bad header.
/// Report the gap because the unreadable session may belong to a saved folder.
pub(super) fn discover_page(
    kind: SourceKind,
    root: &Path,
    after: Option<&str>,
    limits: &Limits,
) -> Result<Page, Error> {
    match kind {
        SourceKind::CursorIdeComposer => {
            let page = discover_cursor_ide_page(root, after, limits)?;
            return Ok(Page {
                // The provider does not report how many IDs it checked.
                visited: limits.discovery_sessions,
                candidates: page.candidates,
                next_cursor: page.next_cursor,
                partial: page.partial,
            });
        }
        SourceKind::CursorCliAgentJsonl => {
            let page = discover_cursor_cli_page(root, after, limits)?;
            return Ok(Page {
                candidates: page.candidates,
                next_cursor: page.next_cursor,
                partial: page.partial,
                visited: page.visited,
            });
        }
        SourceKind::PiJsonl => {
            if !is_canonical_source(root) {
                return Err(Error::InvalidSource);
            }
            let mut scan = TreeScan::new(kind, root)?;
            scan.scan_bounded(limits)?;
            return scan.unique_page(after, limits.discovery_sessions, limits);
        }
        SourceKind::CodexJsonl => {}
        _ => return Err(Error::InvalidSource),
    }
    let mut candidates = Vec::new();
    let mut cursor = None;
    let mut partial = false;
    let mut visited = 0;
    let files = codex_paths(root, limits)?;
    for (id, path) in files.into_iter().rev() {
        if after.is_some_and(|after| id.as_str() >= after) {
            continue;
        }
        if visited == limits.discovery_sessions {
            return Ok(Page {
                visited,
                candidates,
                next_cursor: cursor,
                partial,
            });
        }
        visited += 1;
        match open_listed(kind, root, path.as_deref(), &id, limits) {
            Ok(candidate) => candidates.push(candidate),
            Err(Error::SourceExcluded) => {}
            Err(_) => partial = true,
        }
        cursor = Some(id);
    }
    Ok(Page {
        visited,
        candidates,
        next_cursor: None,
        partial,
    })
}
