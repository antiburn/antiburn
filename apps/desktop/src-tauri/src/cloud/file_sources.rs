//! Find project-only session sources in the provider roots used by local discovery.
//! The capture library validates native ownership before reading payload.

pub(super) mod tree_scan;

pub(super) use tree_scan::TreeScan;

use crate::store::cloud_capture::{SourceKind, SourceSelection};
use antiburn_cloud_capture::{Candidate, Error, Limits, reopen_codex_with_policy, reopen_pi};
#[cfg(unix)]
use antiburn_cloud_capture::{
    discover_cursor_cli_page, discover_cursor_ide_page, reopen_cursor_cli, reopen_cursor_ide,
};
#[cfg(unix)]
use antiburn_local::discovery::agents::cursor::DISK_CURSOR;
use antiburn_local::discovery::{
    AgentExplorer,
    agents::{
        codex::{
            CodexExplorer, CodexRolloutKind, CodexState, classify_rollout_origin,
            codex_state_exclusions_for_root,
        },
        omp::OmpExplorer,
        pi::PiExplorer,
    },
};
use std::{
    collections::{BTreeMap, HashSet},
    path::{Path, PathBuf},
    time::Instant,
};

/// Reuse local provider root selection, including supported environment overrides.
/// An OMP root cannot be selected as Pi even if both adapters name it.
pub(super) fn standard_roots(home: &Path) -> Vec<SourceSelection> {
    let omp = OmpExplorer
        .watch_roots(home)
        .into_iter()
        .filter_map(|root| root.path.canonicalize().ok())
        .collect::<Vec<_>>();
    [
        (SourceKind::CodexJsonl, CodexExplorer.watch_roots(home)),
        (SourceKind::PiJsonl, PiExplorer.watch_roots(home)),
    ]
    .into_iter()
    .flat_map(|(source_kind, roots)| {
        roots.into_iter().filter_map({
            let omp = &omp;
            move |root| {
                let path = root.path;
                if !path.is_dir()
                    || path.canonicalize().ok().as_deref() != Some(&path)
                    || (source_kind == SourceKind::PiJsonl
                        && omp
                            .iter()
                            .any(|omp| path.starts_with(omp) || omp.starts_with(&path)))
                {
                    return None;
                }
                Some(SourceSelection {
                    source_kind,
                    path: path.to_str()?.into(),
                })
            }
        })
    })
    .collect()
}

fn cursor_parents(home: &Path) -> Vec<(SourceKind, PathBuf)> {
    #[cfg(unix)]
    {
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
    #[cfg(not(unix))]
    {
        let _ = home;
        Vec::new()
    }
}

fn cursor_root(kind: SourceKind, directory: &Path) -> Option<SourceSelection> {
    let path = if kind == SourceKind::CursorCliAgentJsonl {
        directory.join("agent-transcripts")
    } else {
        if !directory.join("workspace.json").is_file() || !directory.join("state.vscdb").is_file() {
            return None;
        }
        directory.to_owned()
    };
    (path.is_dir() && path.canonicalize().ok().as_deref() == Some(&path)).then_some(
        SourceSelection {
            source_kind: kind,
            path: path.to_str()?.into(),
        },
    )
}

/// Check one requested root without listing unrelated Cursor workspaces.
pub(super) fn is_default_root(home: &Path, root: &SourceSelection) -> bool {
    if root.source_kind.is_codex_or_pi() {
        return standard_roots(home).contains(root);
    }
    let path = Path::new(&root.path);
    let directory = if root.source_kind == SourceKind::CursorCliAgentJsonl {
        path.parent()
    } else {
        Some(path)
    };
    directory.is_some_and(|dir| {
        cursor_parents(home).into_iter().any(|(kind, parent)| {
            kind == root.source_kind
                && dir.parent() == Some(&parent)
                && cursor_root(kind, dir).as_ref() == Some(root)
        })
    })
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
                    Some(Ok(entry)) => match entry.file_type() {
                        Ok(t) if t.is_dir() => self.roots.extend(cursor_root(*kind, &entry.path())),
                        Ok(_) => (),
                        Err(_) => self.partial = true,
                    },
                    Some(Err(_)) => self.partial = true,
                    None => self.entries = None,
                }
            } else if let Some((kind, path)) = self.parents.pop_front() {
                match std::fs::read_dir(path) {
                    Ok(entries) => self.entries = Some((kind, entries)),
                    Err(e) => self.partial |= e.kind() != std::io::ErrorKind::NotFound,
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

/// Return one native candidate per unambiguous filename ID, within the directory
/// budget. Do not follow links or guess at a source from a conflicting filename.
fn paths(
    kind: SourceKind,
    root: &Path,
    limits: &Limits,
) -> Result<BTreeMap<String, Option<PathBuf>>, Error> {
    paths_while(kind, root, limits, &|| true)
}

fn paths_while(
    kind: SourceKind,
    root: &Path,
    limits: &Limits,
    current: &dyn Fn() -> bool,
) -> Result<BTreeMap<String, Option<PathBuf>>, Error> {
    if !current() {
        return Err(Error::Busy);
    }
    if !root.is_absolute() || root.canonicalize().ok().as_deref() != Some(root) {
        return Err(Error::InvalidSource);
    }
    let (explorer, max_depth): (&dyn AgentExplorer, usize) = match kind {
        SourceKind::CodexJsonl => (&CodexExplorer, 3),
        SourceKind::PiJsonl => (&PiExplorer, 1),
        _ => return Err(Error::InvalidSource),
    };
    let mut directories = vec![(root.to_owned(), 0)];
    let mut entries = 0;
    let mut files = BTreeMap::new();
    while let Some((directory, depth)) = directories.pop() {
        for entry in std::fs::read_dir(directory).map_err(|_| Error::InvalidSource)? {
            if !current() {
                return Err(Error::Busy);
            }
            if entries >= limits.discovery_entries {
                return Err(Error::Limit);
            }
            entries += 1;
            let entry = entry.map_err(|_| Error::InvalidSource)?;
            let file_type = entry.file_type().map_err(|_| Error::InvalidSource)?;
            let path = entry.path();
            if file_type.is_dir() && depth < max_depth {
                directories.push((path, depth + 1));
            } else if file_type.is_file()
                && path.extension().is_some_and(|ext| ext == "jsonl")
                && let Some(id) = explorer.recover_session_id_from_path(&path)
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

pub(super) fn check_codex_header(payload: &serde_json::Value) -> Result<(), Error> {
    match classify_rollout_origin(payload) {
        CodexRolloutKind::TopLevel => Ok(()),
        CodexRolloutKind::Subagent | CodexRolloutKind::Internal => Err(Error::SourceExcluded),
        CodexRolloutKind::Unverified => Err(Error::EligibilityUnverified),
    }
}

pub(super) fn codex_exclusions(root: &Path) -> Result<HashSet<String>, Error> {
    read_codex_exclusions(root, None)
}

pub(super) fn read_codex_exclusions(
    root: &Path,
    deadline: Option<Instant>,
) -> Result<HashSet<String>, Error> {
    match codex_state_exclusions_for_root(root, deadline).map_err(codex_state_error)? {
        CodexState::Missing => Ok(HashSet::new()),
        CodexState::Present(result) => result.map_err(codex_state_error),
    }
}

pub(super) fn codex_state_error(error: std::io::Error) -> Error {
    match error.kind() {
        std::io::ErrorKind::WouldBlock
        | std::io::ErrorKind::Interrupted
        | std::io::ErrorKind::TimedOut => Error::Busy,
        _ => Error::EligibilityUnverified,
    }
}

fn exclusions(kind: SourceKind, root: &Path) -> Result<HashSet<String>, Error> {
    if kind == SourceKind::CodexJsonl {
        codex_exclusions(root)
    } else {
        Ok(HashSet::new())
    }
}

fn open_listed(
    kind: SourceKind,
    path: Option<&Path>,
    id: &str,
    limits: &Limits,
    excluded: &HashSet<String>,
) -> Result<Candidate, Error> {
    if excluded.contains(id) {
        return Err(Error::SourceExcluded);
    }
    let path = path.ok_or(Error::SourceChanged)?;
    open(kind, path, id, limits)
}

pub(super) fn open_in_root(
    kind: SourceKind,
    root: &Path,
    path: &Path,
    id: &str,
    limits: &Limits,
) -> Result<Candidate, Error> {
    let excluded = exclusions(kind, root)?;
    open_listed(kind, Some(path), id, limits, &excluded)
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

/// Find eligible preview candidates within one bounded walk.
pub(super) fn preview_codex(
    root: &Path,
    limits: &Limits,
    deadline: Instant,
    current: &dyn Fn() -> bool,
) -> Result<Vec<Candidate>, Error> {
    let kind = SourceKind::CodexJsonl;
    let scanning = || current() && Instant::now() < deadline;
    let files = paths_while(kind, root, limits, &scanning)?;
    if !scanning() {
        return Ok(Vec::new());
    }
    let excluded = read_codex_exclusions(root, Some(deadline))?;
    Ok(files
        .into_iter()
        .rev()
        .take_while(|_| scanning())
        .filter_map(|(id, path)| open_listed(kind, path.as_deref(), &id, limits, &excluded).ok())
        .take(limits.discovery_sessions)
        .collect())
}

/// Keep healthy candidates when another file cannot be opened or has a bad header.
/// Report the gap because the unreadable session may belong to a saved folder.
pub(super) fn discover_page(
    kind: SourceKind,
    root: &Path,
    after: Option<&str>,
    limits: &Limits,
) -> Result<Page, Error> {
    #[cfg(unix)]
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
        _ => {}
    }
    let mut candidates = Vec::new();
    let mut cursor = None;
    let mut partial = false;
    let mut visited = 0;
    let files = paths(kind, root, limits)?;
    let excluded = exclusions(kind, root)?;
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
        match open_listed(kind, path.as_deref(), &id, limits, &excluded) {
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

/// Follow Cursor continuations within setup limits. Keep candidates when the
/// listing is incomplete, but never use a partial listing as absence evidence.
#[cfg(all(test, unix))]
pub(super) fn discover_cursor_sources(
    kind: SourceKind,
    root: &Path,
    limits: &Limits,
    current: &dyn Fn() -> bool,
) -> Result<Page, Error> {
    let mut scan = CursorScan::new();
    let mut page = scan.read(kind, root, limits, current)?;
    page.partial |= page.next_cursor.is_some();
    Ok(page)
}

/// Keep the Cursor page and time limits when a folder scan splits its budget.
pub(super) struct CursorScan {
    deadline: std::time::Instant,
    pages_left: usize,
    after: Option<String>,
}

impl CursorScan {
    pub(super) fn new() -> Self {
        Self {
            deadline: std::time::Instant::now() + std::time::Duration::from_secs(30),
            pages_left: 64,
            after: None,
        }
    }

    /// Return the continuation when only this read's entry budget runs out.
    pub(super) fn read(
        &mut self,
        kind: SourceKind,
        root: &Path,
        limits: &Limits,
        current: &dyn Fn() -> bool,
    ) -> Result<Page, Error> {
        let mut result = Page {
            candidates: Vec::new(),
            next_cursor: self.after.take(),
            partial: false,
            visited: 0,
        };
        while result.visited < limits.discovery_sessions {
            if !current() {
                return Err(Error::SourceChanged);
            }
            if self.pages_left == 0 || std::time::Instant::now() >= self.deadline {
                result.next_cursor = None;
                result.partial = true;
                break;
            }
            self.pages_left -= 1;
            let page = discover_page(
                kind,
                root,
                result.next_cursor.as_deref(),
                &Limits {
                    discovery_sessions: limits.discovery_sessions - result.visited,
                    ..limits.clone()
                },
            )?;
            result.partial |= page.partial;
            result.visited += page.visited;
            result.candidates.extend(page.candidates);
            result.next_cursor = page.next_cursor;
            if result.next_cursor.is_none() {
                return Ok(result);
            }
        }
        self.after.clone_from(&result.next_cursor);
        Ok(result)
    }
}

/// Reopen the exact native ID after a proved pre-capture capacity refusal.
/// The scheduler must still compare its frozen generation and project binding.
pub(super) fn reopen(
    kind: SourceKind,
    root: &Path,
    key: &str,
    limits: &Limits,
) -> Result<Candidate, Error> {
    #[cfg(unix)]
    match kind {
        SourceKind::CursorIdeComposer => {
            let id = key
                .strip_prefix("cursor/ide/")
                .ok_or(Error::InvalidIdentity)?;
            return reopen_cursor_ide(root, id, limits);
        }
        SourceKind::CursorCliAgentJsonl => {
            let id = key
                .strip_prefix("cursor/cli/")
                .ok_or(Error::InvalidIdentity)?;
            return reopen_cursor_cli(root, id, limits);
        }
        _ => {}
    }
    let id = key
        .strip_prefix(kind.upload_names().0)
        .and_then(|key| key.strip_prefix('/'))
        .ok_or(Error::InvalidIdentity)?;
    let mut files = paths(kind, root, limits)?;
    let excluded = exclusions(kind, root)?;
    let path = files.remove(id).flatten();
    open_listed(kind, path.as_deref(), id, limits, &excluded)
}
