//! Blocking provider discovery and source reads for folder sync.
//!
//! The host owns source grants, exclusions and scope IDs. Root listings are
//! provider metadata only. A listing does not approve a root or any project.

use crate::{
    cloud::file_sources::{self, CursorRoots, TreeScan},
    store::cloud_capture::{RootScope, SourceKind, SourceSelection, valid_project_path},
};
use antiburn_cloud_capture::{
    Candidate, CaptureSourceKind, EntryKind, Error, Limits, ProjectEvidence,
    SourceDirectoryEntries, SourceDirectoryGeneration, SourceLocator, activity::ActivityEvidence,
    discover_claude_page, discover_opencode_page, opencode_inventory, reopen_opencode_ids,
    routing::RoutingEvidence,
};
use antiburn_local::discovery::{
    AgentExplorer,
    agents::{claude::ClaudeExplorer, opencode::native_database_paths_with_failures},
};
use std::{
    collections::{BTreeSet, VecDeque},
    io::ErrorKind,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

pub(super) const ROOT_PAGE_SIZE: usize = 64;
const CLAUDE_ROOT_VISITS: usize = 128;
const CLAUDE_DESKTOP_DEPTH: u8 = 4;
const SOURCE_PAGE_SIZE: usize = 64;
const MAX_LOCATOR_BYTES: usize = 16 * 1024;
const TREE_VISITS: usize = 256;
const TREE_TURN_TIME: Duration = Duration::from_millis(250);

/// An in-memory cursor over the built-in provider layouts. It never queries the
/// desktop analysis index. Use a new discovery pass to find later inserts.
pub(super) struct RootDiscovery {
    home: Option<PathBuf>,
    ready: VecDeque<SourceSelection>,
    cursor: CursorRoots,
    claude: ClaudeRoots,
    partial: bool,
}

/// One bounded group of exact provider roots. The host assigns their scopes
/// from its saved root registry and grants access before it opens a source.
pub(super) struct RootPage {
    pub(super) roots: Vec<RootScope>,
    /// The built-in root listing has no more entries in this pass.
    pub(super) complete: bool,
    /// A root or directory error left a gap in this pass.
    pub(super) partial: bool,
}

impl RootDiscovery {
    #[cfg(test)]
    pub(super) fn synthetic(ready: VecDeque<SourceSelection>) -> Self {
        Self {
            home: None,
            ready,
            cursor: CursorRoots::default(),
            claude: ClaudeRoots::default(),
            partial: false,
        }
    }

    /// Prepare a root listing. The caller must authorize metadata inspection of
    /// the configured provider locations, including their environment overrides.
    pub(super) fn new(home: &Path) -> Self {
        let claude = ClaudeExplorer.surface_paths(home);
        Self {
            home: Some(home.to_owned()),
            ready: VecDeque::new(),
            cursor: CursorRoots::new(Some(home)),
            claude: ClaudeRoots {
                pending: claude
                    .cli
                    .into_iter()
                    .map(|path| (path, ClaudeLayout::Projects))
                    .chain(
                        claude
                            .ide_desktop
                            .into_iter()
                            .map(|path| (path, ClaudeLayout::Desktop(0))),
                    )
                    .collect(),
                ..ClaudeRoots::default()
            },
            partial: false,
        }
    }

    /// List a bounded page and apply exact provider/path exclusions. `scope_for`
    /// supplies the saved ID for an authorized root, including an empty store.
    /// `None` excludes the root. A lookup error leaves a gap. Native save and
    /// sync must use the same registry. Discard this cursor when authority or
    /// its exclusion set changes. When the page budget expires, keep unread
    /// entries for the next turn. Only a change in authority cancels the pass.
    pub(super) fn next_page(
        &mut self,
        excluded: &BTreeSet<SourceSelection>,
        current: &dyn Fn() -> bool,
        within_budget: &dyn Fn() -> bool,
        scope_for: &mut dyn FnMut(&SourceSelection) -> Result<Option<String>, Error>,
    ) -> Result<RootPage, Error> {
        require_current(current)?;
        if let Some(home) = self.home.take() {
            let (roots, partial) = file_sources::standard_roots(&home);
            self.ready.extend(roots);
            self.partial |= partial;
            require_current(current)?;
            let (paths, partial) = native_database_paths_with_failures();
            self.partial |= partial;
            for path in paths {
                if !antiburn_local::discovery::source_path_access(&path).is_allowed() {
                    self.partial = true;
                } else if let Some(root) = database_root(&path) {
                    self.ready.push_back(root);
                }
            }
        }
        if self.ready.is_empty() {
            if !self.cursor.complete() {
                require_current(current)?;
                self.cursor.advance(&|| current() && within_budget());
                self.ready.extend(std::mem::take(&mut self.cursor.roots));
                self.partial |= self.cursor.partial;
            }
            let (roots, partial) = self.claude.advance(&|| current() && within_budget());
            self.ready.extend(roots);
            self.partial |= partial;
        }
        require_current(current)?;
        let count = self.ready.len().min(ROOT_PAGE_SIZE);
        let mut selections = BTreeSet::new();
        for root in self.ready.drain(..count) {
            if !valid_project_path(&root.path) {
                self.partial = true;
            } else if !excluded.contains(&root) {
                selections.insert(root);
            }
        }
        let mut roots = Vec::new();
        while let Some(selection) = selections.pop_first() {
            require_current(current)?;
            if !within_budget() {
                for pending in selections.into_iter().rev() {
                    self.ready.push_front(pending);
                }
                self.ready.push_front(selection);
                break;
            }
            match scope_for(&selection) {
                Ok(Some(source_scope_id)) if valid_scope_id(&source_scope_id) => {
                    roots.push(RootScope {
                        path: selection.path,
                        source_kind: selection.source_kind,
                        source_scope_id,
                    });
                }
                Ok(None) => {}
                _ => self.partial = true,
            }
        }
        require_current(current)?;
        Ok(RootPage {
            roots,
            complete: self.ready.is_empty() && self.cursor.complete() && self.claude.complete(),
            partial: self.partial,
        })
    }
}

fn database_root(path: &Path) -> Option<SourceSelection> {
    let root = path.to_str().filter(|path| valid_project_path(path))?;
    if !file_sources::is_canonical_source(path) {
        return None;
    }
    let metadata = path.symlink_metadata().ok()?;
    metadata.is_file().then(|| SourceSelection {
        source_kind: SourceKind::OpenCodeSqliteV2,
        path: root.into(),
    })
}

#[derive(Clone, Copy)]
enum ClaudeLayout {
    Projects,
    Desktop(u8),
}

struct ClaudeDirectory {
    path: PathBuf,
    layout: ClaudeLayout,
    entries: SourceDirectoryEntries,
    generation: SourceDirectoryGeneration,
}

#[derive(Default)]
struct ClaudeRoots {
    pending: VecDeque<(PathBuf, ClaudeLayout)>,
    active: Vec<ClaudeDirectory>,
}

impl ClaudeRoots {
    fn complete(&self) -> bool {
        self.pending.is_empty() && self.active.is_empty()
    }

    /// Visit exact project children and nested Desktop project directories.
    /// Keep a stack bounded by the provider layout's maximum depth.
    fn advance(&mut self, scanning: &dyn Fn() -> bool) -> (Vec<SourceSelection>, bool) {
        let mut roots = Vec::new();
        let mut partial = false;
        for _ in 0..CLAUDE_ROOT_VISITS {
            if !scanning() {
                break;
            }
            if let Some((path, layout)) = self.pending.pop_front() {
                match SourceDirectoryEntries::open(&path)
                    .and_then(|entries| Ok((entries.generation()?, entries)))
                {
                    Ok((generation, entries)) => self.active.push(ClaudeDirectory {
                        path,
                        layout,
                        entries,
                        generation,
                    }),
                    Err(Error::Io(ErrorKind::NotFound)) => {}
                    Err(_) => partial = true,
                }
                continue;
            }
            let Some(directory) = self.active.last_mut() else {
                break;
            };
            let entry = match directory.entries.next_entry() {
                Ok(Some(entry)) => entry,
                result => {
                    partial |= result.is_err()
                        || !directory
                            .generation
                            .matches_path(&directory.path)
                            .unwrap_or(false);
                    self.active.pop();
                    continue;
                }
            };
            match entry.kind {
                Ok(EntryKind::Directory) => {}
                Ok(_) => continue,
                Err(_) => {
                    partial = true;
                    continue;
                }
            }
            let path = directory.path.join(&entry.name);
            match directory.layout {
                ClaudeLayout::Projects => {
                    if let Some(path) = path.to_str().filter(|path| valid_project_path(path)) {
                        roots.push(SourceSelection {
                            source_kind: SourceKind::ClaudeJsonl,
                            path: path.into(),
                        });
                    } else {
                        partial = true;
                    }
                }
                ClaudeLayout::Desktop(_) if entry.name == ".claude" => {
                    self.pending
                        .push_back((path.join("projects"), ClaudeLayout::Projects));
                }
                ClaudeLayout::Desktop(depth) if depth < CLAUDE_DESKTOP_DEPTH => {
                    self.pending
                        .push_back((path, ClaudeLayout::Desktop(depth + 1)));
                }
                ClaudeLayout::Desktop(_) => {}
            }
        }
        (roots, partial)
    }
}

/// One exact, granted root sweep. Pi and Codex retain a bounded local inventory
/// so duplicate filenames cannot qualify before the entire tree is checked.
pub(super) struct ProviderScan {
    root: RootScope,
    tree: Option<TreeScan>,
    tree_complete: bool,
}

/// An admitted locator and its scoped candidate. The candidate's provider
/// handles stay in memory and must not be stored with the locator.
pub(super) struct ListedSource {
    pub(super) locator: SourceLocator,
    pub(super) candidate: Candidate,
}

impl ListedSource {
    /// Use this scoped key to acquire the durable observation fence.
    pub(super) fn source_id(&self) -> &str {
        self.candidate.source_id()
    }
}

/// A page safe to retry at the same input cursor. Save page results before
/// advancing `next_cursor`. An unfinished tree can return no new cursor.
pub(super) struct ProviderPage {
    pub(super) sources: Vec<ListedSource>,
    pub(super) next_cursor: Option<String>,
    pub(super) complete: bool,
    pub(super) partial: bool,
    /// Count all visited entries, including missing and excluded IDs.
    pub(super) visited: usize,
}

impl ProviderScan {
    /// Bind a host-supplied root and its original scope ID. This checks the
    /// locator form without opening files or creating a source grant.
    pub(super) fn new(root: RootScope) -> Result<Self, Error> {
        if !valid_project_path(&root.path) || !valid_scope_id(&root.source_scope_id) {
            return Err(Error::InvalidIdentity);
        }
        Ok(Self {
            root,
            tree: None,
            tree_complete: false,
        })
    }

    /// Read the complete ID set once before the queue starts a new sweep.
    /// Resume a published inventory from the queue instead of reading it again.
    pub(super) fn opencode_inventory(
        &self,
        limits: &Limits,
        current: &dyn Fn() -> bool,
    ) -> Result<Vec<String>, Error> {
        if self.root.source_kind != SourceKind::OpenCodeSqliteV2 {
            return Err(Error::InvalidSource);
        }
        opencode_inventory(Path::new(&self.root.path), limits, current)
    }

    /// Reopen the next committed slice under the current grant. Only the
    /// queue's inventory determines the opaque cursor and the end of the sweep.
    pub(super) fn read_opencode_page(
        &self,
        ids: &[String],
        next_cursor: Option<String>,
        limits: &Limits,
        current: &dyn Fn() -> bool,
        excluded: &dyn Fn(&SourceLocator, &str) -> bool,
    ) -> Result<ProviderPage, Error> {
        require_current(current)?;
        if ids.len() > limits.discovery_sessions.min(SOURCE_PAGE_SIZE) {
            return Err(Error::Limit);
        }
        if self.root.source_kind != SourceKind::OpenCodeSqliteV2
            || (next_cursor.is_some() && ids.is_empty())
            || ids.windows(2).any(|pair| pair[0] >= pair[1])
        {
            return Err(Error::InvalidSource);
        }
        let candidates = reopen_opencode_ids(Path::new(&self.root.path), ids, limits)?;
        self.list_page(
            file_sources::Page {
                visited: ids.len(),
                partial: candidates.len() != ids.len(),
                candidates,
                next_cursor,
            },
            current,
            excluded,
        )
    }

    /// Read a page under the current exact root grant. The grant must include
    /// Cursor's paired stores when applicable. Pass the last committed cursor
    /// for this root and sweep. Before admission the exclusion callback receives
    /// a path and empty IDs. After admission it receives the full scoped key.
    pub(super) fn read_page(
        &mut self,
        after: Option<&str>,
        limits: &Limits,
        current: &dyn Fn() -> bool,
        excluded: &dyn Fn(&SourceLocator, &str) -> bool,
    ) -> Result<ProviderPage, Error> {
        require_current(current)?;
        let size = limits.discovery_sessions.min(SOURCE_PAGE_SIZE);
        if size == 0 {
            return Err(Error::Limit);
        }
        let kind = self.root.source_kind;
        let allowed = |path: &Path| {
            let format = match kind {
                SourceKind::PiJsonl => CaptureSourceKind::PiJsonl,
                SourceKind::CodexJsonl => CaptureSourceKind::CodexJsonl,
                SourceKind::CursorCliAgentJsonl => CaptureSourceKind::CursorCliAgentJsonl,
                SourceKind::ClaudeJsonl => CaptureSourceKind::ClaudeJsonl,
                SourceKind::CursorIdeComposer => CaptureSourceKind::CursorIdeComposer,
                SourceKind::OpenCodeSqliteV2 => CaptureSourceKind::OpenCodeSqliteV2,
            };
            let probe = SourceLocator {
                format,
                location: path.into(),
                native_session_id: String::new(),
                native_agent_id: None,
                pi_parent_ids: Vec::new(),
                source_scope_id: self.root.source_scope_id.clone(),
            };
            current()
                && !excluded(&probe, "")
                && antiburn_local::discovery::source_path_access(path).is_allowed()
        };
        if !allowed(Path::new(&self.root.path)) {
            return Err(Error::SourceExcluded);
        }
        let page = if kind.is_codex_or_pi() {
            let mut tree_limits = file_sources::root_limits(kind, limits.clone());
            tree_limits.discovery_sessions = size;
            let tree = match &mut self.tree {
                Some(tree) => tree,
                slot @ None => slot.insert(TreeScan::new(kind, Path::new(&self.root.path))?),
            };
            if !self.tree_complete {
                let turn = tree.turn_with_access(
                    TREE_VISITS,
                    &tree_limits,
                    Some(Instant::now() + TREE_TURN_TIME),
                    current,
                    &allowed,
                )?;
                require_current(current)?;
                self.tree_complete = turn.complete;
                return Ok(ProviderPage {
                    sources: Vec::new(),
                    next_cursor: after.map(str::to_owned),
                    complete: false,
                    partial: turn.partial,
                    // Tree work counts filesystem operations. Count sessions
                    // only when unique_page visits the settled inventory.
                    visited: 0,
                });
            }
            tree.page_with_access(after, size, &tree_limits, &allowed)?
        } else {
            let limits = Limits {
                discovery_sessions: size,
                ..limits.clone()
            };
            read_root_page(kind, Path::new(&self.root.path), after, &limits, &allowed)?
        };
        self.list_page(page, current, excluded)
    }

    fn list_page(
        &self,
        page: file_sources::Page,
        current: &dyn Fn() -> bool,
        excluded: &dyn Fn(&SourceLocator, &str) -> bool,
    ) -> Result<ProviderPage, Error> {
        require_current(current)?;
        let mut partial = page.partial;
        let mut sources = Vec::new();
        for candidate in page.candidates {
            require_current(current)?;
            match listed_source(&self.root, candidate) {
                Ok(source) => {
                    if !excluded(&source.locator, source.candidate.source_id()) {
                        sources.push(source);
                    }
                }
                Err(_) => partial = true,
            }
        }
        require_current(current)?;
        Ok(ProviderPage {
            sources,
            complete: page.next_cursor.is_none(),
            next_cursor: page.next_cursor,
            partial,
            visited: page.visited,
        })
    }
}

/// Read one page from the provider's own file or database key order.
fn read_root_page(
    kind: SourceKind,
    path: &Path,
    after: Option<&str>,
    limits: &Limits,
    allowed: &dyn Fn(&Path) -> bool,
) -> Result<file_sources::Page, Error> {
    match kind {
        SourceKind::ClaudeJsonl => {
            let page = discover_claude_page(path, after, limits)?;
            let mut result = file_sources::Page {
                visited: page.candidates.len(),
                candidates: Vec::new(),
                next_cursor: page.next_cursor,
                partial: false,
            };
            for candidate in page.candidates {
                match candidate.check_claude_access(allowed) {
                    Ok(()) => result.candidates.push(candidate),
                    Err(Error::SourceExcluded) => {}
                    Err(_) => result.partial = true,
                }
            }
            Ok(result)
        }
        SourceKind::CursorCliAgentJsonl => {
            let page = antiburn_cloud_capture::CursorCliDiscoveryPage::discover_with_access(
                path, after, limits, allowed,
            )?;
            Ok(file_sources::Page {
                visited: page.visited,
                candidates: page.candidates,
                next_cursor: page.next_cursor,
                partial: page.partial,
            })
        }
        SourceKind::OpenCodeSqliteV2 => {
            let page = discover_opencode_page(path, after, limits)?;
            Ok(file_sources::Page {
                visited: page.candidates.len(),
                candidates: page.candidates,
                next_cursor: page.next_cursor,
                partial: false,
            })
        }
        SourceKind::CursorIdeComposer => {
            antiburn_cloud_capture::CursorIdeDiscoveryPage::check_workspace_access(path, allowed)?;
            file_sources::discover_page(kind, path, after, limits)
        }
        _ => file_sources::discover_page(
            kind,
            path,
            after,
            &file_sources::root_limits(kind, limits.clone()),
        ),
    }
}

fn valid_scope_id(scope: &str) -> bool {
    !scope.is_empty()
        && scope.len() <= 128
        && scope
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
}

/// Keep the existing Cursor CLI root locator for ordinary sessions. A child
/// needs its exact file because its ID does not identify the parent directory.
fn listed_source(root: &RootScope, candidate: Candidate) -> Result<ListedSource, Error> {
    let format = candidate.source_kind();
    if SourceKind::from(format) != root.source_kind {
        return Err(Error::IdentityMismatch);
    }
    let root_path = Path::new(&root.path);
    let actual = candidate.source_path();
    let location = match format {
        CaptureSourceKind::CursorCliAgentJsonl => {
            let relative = actual
                .strip_prefix(root_path)
                .map_err(|_| Error::IdentityMismatch)?;
            let id = candidate.native_session_id();
            if relative.file_stem().is_none_or(|stem| stem != id)
                || relative.extension().is_none_or(|ext| ext != "jsonl")
            {
                return Err(Error::IdentityMismatch);
            }
            let directory = relative.parent().ok_or(Error::IdentityMismatch)?;
            match directory.components().count() {
                1 if directory == Path::new(id) => root_path.to_owned(),
                2 if directory.ends_with("subagents") => actual.to_owned(),
                _ => return Err(Error::IdentityMismatch),
            }
        }
        CaptureSourceKind::CodexJsonl | CaptureSourceKind::PiJsonl => {
            if !actual.starts_with(root_path) || actual == root_path {
                return Err(Error::IdentityMismatch);
            }
            actual.to_owned()
        }
        _ => root_path.to_owned(),
    };
    let locator = SourceLocator {
        pi_parent_ids: candidate.pi_parent_ids(),
        format,
        location,
        native_session_id: candidate.native_session_id().into(),
        native_agent_id: candidate.native_agent_id().map(str::to_owned),
        source_scope_id: root.source_scope_id.clone(),
    };
    if serde_json::to_vec(&locator)
        .map_err(|_| Error::InvalidSource)?
        .len()
        > MAX_LOCATOR_BYTES
    {
        return Err(Error::Limit);
    }
    Ok(ListedSource {
        locator,
        candidate: candidate.in_source_scope(&root.source_scope_id)?,
    })
}

/// Provider facts for one source read. The host owns the read time and converts
/// paths to approved folder identities. These facts do not admit capture.
pub(super) struct SourceRead {
    pub(super) locator: SourceLocator,
    pub(super) candidate: Candidate,
    pub(super) project: ProjectEvidence,
    pub(super) activity: ActivityEvidence,
    pub(super) relationship: antiburn_cloud_capture::RelationshipProof,
    pub(super) pi_routing: Option<RoutingEvidence>,
    /// Capture's file generation format. SQLite sources use their scoped
    /// evidence and need a fresh capture snapshot.
    pub(super) file_generation: Option<String>,
    pub(super) title_fingerprint: Option<String>,
}

/// Read the bounded facts for one listed source. `current` must check the
/// source grant and any exclusion changes before and after each blocking read.
/// File metadata detects mutation only. It never dates activity. The provider
/// helpers open their own read snapshots. This does not pin a SQLite capture
/// snapshot across routing or export. An error after activity was read returns
/// that activity so the host can preserve its first-read boundary.
pub(super) fn read_source(
    source: ListedSource,
    limits: &Limits,
    current: &dyn Fn() -> bool,
) -> Result<SourceRead, (Error, Option<ActivityEvidence>)> {
    let unread = |error| (error, None);
    require_current(current).map_err(unread)?;
    let ListedSource { candidate, locator } = source;
    let file_generation = transcript_generation(&candidate).map_err(unread)?;
    let project = candidate
        .project_evidence_with_limits(limits)
        .map_err(unread)?;
    require_current(current).map_err(unread)?;
    let (activity, relationship) = candidate.activity_with_proof(limits).map_err(unread)?;
    let routed = || -> Result<Option<RoutingEvidence>, Error> {
        require_current(current)?;
        let pi_routing = if locator.format == CaptureSourceKind::PiJsonl {
            candidate.routing_evidence(limits)?
        } else {
            None
        };
        require_current(current)?;
        if file_generation != transcript_generation(&candidate)?
            || pi_routing.as_ref().is_some_and(|evidence| {
                file_generation.as_ref() != Some(&evidence.file_generation)
                    || project.project_path() != Some(evidence.recorded_cwd.as_path())
            })
            || (file_generation.is_none()
                && candidate.project_evidence_with_limits(limits)? != project)
        {
            return Err(Error::SourceChanged);
        }
        require_current(current)?;
        Ok(pi_routing)
    };
    let pi_routing = match routed() {
        Ok(routing) => routing,
        Err(error) => return Err((error, Some(activity))),
    };
    Ok(SourceRead {
        locator,
        candidate,
        project,
        activity,
        relationship,
        pi_routing,
        file_generation,
        title_fingerprint: None,
    })
}

fn require_current(current: &dyn Fn() -> bool) -> Result<(), Error> {
    if current() { Ok(()) } else { Err(Error::Busy) }
}

/// Use the same file order as capture. A companion can change the capture
/// version but supplies no activity time.
fn transcript_generation(candidate: &Candidate) -> Result<Option<String>, Error> {
    use CaptureSourceKind::*;
    if matches!(
        candidate.source_kind(),
        OpenCodeSqliteV2 | CursorIdeComposer
    ) {
        return Ok(None);
    }
    #[cfg(unix)]
    let inspect = Path::symlink_metadata;
    #[cfg(windows)]
    let inspect = |path: &Path| antiburn_cloud_capture::windows::open_source(path, false);
    let mut files = vec![inspect(candidate.source_path())?];
    if candidate.source_kind() == ClaudeJsonl && candidate.native_agent_id().is_some() {
        match inspect(&candidate.source_path().with_extension("meta.json")) {
            Ok(file) => files.push(file),
            Err(error) if error.kind() == ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    #[cfg(unix)]
    let key = antiburn_cloud_capture::file_generation_key(&files);
    #[cfg(windows)]
    let key =
        antiburn_cloud_capture::file_generation_key_from_handles(&files.iter().collect::<Vec<_>>());
    key.map(Some)
}

#[cfg(all(test, unix))]
#[path = "tests/sources_integration_tests.rs"]
mod tests;

#[cfg(test)]
#[path = "tests/provider_discovery_integration_tests.rs"]
mod provider_discovery_tests;
