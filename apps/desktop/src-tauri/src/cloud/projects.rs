//! Cached project suggestions and current local worktree grouping.
//! Grouping does not prove historical ownership or permit upload. Desktop capture
//! must obtain fresh recorded-CWD admission under separate saved consent.

use super::{
    Controller, DestinationBinding, Draft, Folder, now,
    repository_checkout::{CheckoutOrigin, CheckoutOriginCache},
    repository_origin::legacy_repository_origin_for_off_choice,
    sync,
    upload::MAX_DESKTOP_CAPTURE_BYTES,
};
use crate::session_folder_paths::SessionFolderPaths;
use crate::store::{
    Store,
    cloud_capture::{
        SourceKind, SourceSelection,
        projects::{Cursor, Suggestion},
        sync::{MAX_SYNC_PROJECT_PATHS, ProjectSelection},
    },
};
use antiburn_local::platform::process::{
    BoundedOutput, BoundedOutputOptions, BoundedOutputPolicy,
    bounded_headless_output_with_stdin_and_policy,
};
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};
use std::{
    borrow::Cow,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

pub(super) use crate::store::cloud_capture::sync::repository_group_id;

#[path = "project_listing.rs"]
mod listing;
use listing::{ListingLookups, ListingProgress};

#[path = "project_activity.rs"]
mod project_activity;
use project_activity::rank_worktrees;

const CACHE_BYTES: usize = 4 * 1024 * 1024;
const REQUEST_CONTEXT_ENTRIES: usize = 512;
const PROJECT_ORIGIN_LOOKUP_BUDGET: Duration = Duration::from_secs(2);
const PROJECT_LISTING_BUDGET: Duration = Duration::from_secs(3);
const PROJECT_PREVIEW_BUDGET: Duration = Duration::from_millis(250);
/// Repository consent uses observed anchors. This bound is for display checks.
const REPOSITORY_WORKTREE_LIMIT: usize = 512;
const PROJECT_PAGE_SIZE: usize = 32;
const WORKTREE_PATH_BYTES: usize = 64 * 1024;
const PROJECT_DISCOVERY_INCOMPLETE: &str =
    "Project discovery is incomplete. Restore access or choose fewer sources and retry.";
const PROJECT_SCAN_CANDIDATES: usize = 4096;
const PROJECT_SCAN_PAGE_CANDIDATES: usize = 512;
const CLAUDE_SCAN_BYTES: u64 = 64 * 1024 * 1024;
static NEXT_PROJECT_SCAN_ID: AtomicU64 = AtomicU64::new(1);

/// Read-only scope copied from the current Cloud snapshot. It cannot grant consent.
pub(super) struct ListingAuthority {
    pub(super) binding: DestinationBinding,
    pub(super) generation: u64,
    pub(super) expires_at: i64,
}

impl Clone for ListingAuthority {
    fn clone(&self) -> Self {
        Self {
            binding: DestinationBinding {
                account_id: self.binding.account_id.clone(),
                destination_id: self.binding.destination_id.clone(),
            },
            generation: self.generation,
            expires_at: self.expires_at,
        }
    }
}

impl ListingAuthority {
    fn matches(&self, binding: &DestinationBinding, generation: u64, checked_at: i64) -> bool {
        self.generation == generation
            && self.expires_at > checked_at
            && self.binding.account_id == binding.account_id
            && self.binding.destination_id == binding.destination_id
    }
}

struct CachedEvidence {
    observation: String,
    evidence: antiburn_cloud_capture::ProjectEvidence,
    bytes: usize,
    observed_at: Instant,
}

/// Bounded local metadata only. Cached evidence can suggest a capture, but new
/// captures still perform fresh admission and a full source check after reserve.
#[derive(Default)]
pub(super) struct Cache {
    evidence: BTreeMap<String, CachedEvidence>,
    listing: ListingState,
    settings_listing: ListingState,
    onboarding_listing: ListingState,
    indexed_listing: ListingState,
    // Keep the last complete alias inventory while Settings refreshes the same scope.
    claude_aliases: BTreeMap<String, BTreeSet<String>>,
    alias_scope: Option<(ListingAuthority, u64)>,
    #[cfg(test)]
    claude_scan_limit: Option<u64>,
    folder_files: BTreeMap<ProjectSelection, (PathBuf, String)>,
    bytes: usize,
    scan_bytes: u64,
}

#[derive(Default)]
struct ListingState {
    listing_progress: Option<ListingProgress>,
    provider_progress: Option<ProviderProgress>,
    root_scan: Option<ScopedRootInventory>,
    recent_projects: Option<RecentProjects>,
}

pub(super) struct OnboardingLocations {
    authority: ListingAuthority,
    sync_generation: u64,
    folders: BTreeMap<String, String>,
}

impl Cache {
    /// Page state belongs to one reader. Source locators remain available to
    /// confirmation from each window, where they must pass fresh checks.
    fn with_listing_reader<T>(&mut self, label: &str, read: impl FnOnce(&mut Self) -> T) -> T {
        let swap_listing = |cache: &mut Self| {
            let alternate = match label {
                "settings" => &mut cache.settings_listing,
                "onboarding" => &mut cache.onboarding_listing,
                _ => return,
            };
            std::mem::swap(&mut cache.listing, alternate);
        };
        swap_listing(self);
        let result = read(self);
        swap_listing(self);
        result
    }

    /// Use the active reader's recent membership with separate index-only progress.
    fn with_indexed_listing(
        &mut self,
        read: impl FnOnce(&mut Self) -> Result<Discovery, String>,
    ) -> Result<Discovery, String> {
        let Some(recent) = self.listing.recent_projects.as_ref() else {
            return Ok(Discovery::restart());
        };
        if self
            .indexed_listing
            .recent_projects
            .as_ref()
            .map(|plan| &plan.scan_id)
            != Some(&recent.scan_id)
        {
            self.indexed_listing = ListingState {
                recent_projects: Some(RecentProjects {
                    retry_first_page: true,
                    ..recent.clone()
                }),
                ..ListingState::default()
            };
        }
        std::mem::swap(&mut self.listing, &mut self.indexed_listing);
        let result = read(self);
        std::mem::swap(&mut self.listing, &mut self.indexed_listing);
        result
    }

    pub(super) fn begin_scan(&mut self) {
        self.scan_bytes = 0;
    }

    /// An uncached Claude source must fit the Desktop upload ceiling.
    /// The first transcript can exceed the shared scan budget. Later reads
    /// must fit what remains of that budget.
    pub(super) fn evidence(
        &mut self,
        account: &str,
        destination: &str,
        root: &SourceSelection,
        candidate: &antiburn_cloud_capture::Candidate,
        limits: &antiburn_cloud_capture::Limits,
    ) -> Result<Option<antiburn_cloud_capture::ProjectEvidence>, String> {
        use antiburn_cloud_capture::CaptureSourceKind::{CursorCliAgentJsonl, CursorIdeComposer};
        if matches!(
            candidate.source_kind(),
            CursorCliAgentJsonl | CursorIdeComposer
        ) {
            // Cursor binds proof across files. One file's generation cannot
            // prove that its companion or workspace metadata is unchanged.
            return candidate
                .project_evidence_with_limits(limits)
                .map(Some)
                .map_err(|_| "Could not read recorded project metadata.".into());
        }
        let key = group_id(
            account,
            &serde_json::json!([destination, root, candidate.source_id()]).to_string(),
        );
        let observation = sync::source_observation(candidate)?;
        if let Some(saved) = self.evidence.get(&key)
            && saved.observation == observation
            && saved.observed_at.elapsed() < Duration::from_secs(3600)
        {
            return Ok(Some(saved.evidence.clone()));
        }
        let claude_limits;
        let limits =
            if candidate.source_kind() == antiburn_cloud_capture::CaptureSourceKind::ClaudeJsonl {
                let transcript_bytes = candidate
                    .source_path()
                    .symlink_metadata()
                    .map_err(|_| "Session source metadata is unavailable.")?
                    .len();
                let companion_bytes = if candidate.native_agent_id().is_some() {
                    match candidate
                        .source_path()
                        .with_extension("meta.json")
                        .symlink_metadata()
                    {
                        Ok(metadata) if metadata.is_file() => metadata.len(),
                        Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
                        _ => return Err("Session source metadata is unavailable.".into()),
                    }
                } else {
                    0
                };
                let bytes = transcript_bytes.max(1);
                // Every capture needs a nonempty metadata stream.
                if bytes > limits.source_bytes
                    || companion_bytes > antiburn_cloud_capture::METADATA_BYTES
                    || transcript_bytes.saturating_add(companion_bytes) >= MAX_DESKTOP_CAPTURE_BYTES
                {
                    return Err("Could not read recorded project metadata.".into());
                }
                let budget = CLAUDE_SCAN_BYTES;
                #[cfg(test)]
                let budget = self.claude_scan_limit.unwrap_or(budget);
                if self.scan_bytes != 0 && bytes > budget.saturating_sub(self.scan_bytes) {
                    return Ok(None);
                }
                self.scan_bytes += bytes;
                // The reader checks the opened file size before streaming. If the
                // file grows, it cannot read more than this reservation.
                claude_limits = antiburn_cloud_capture::Limits {
                    source_bytes: bytes,
                    ..limits.clone()
                };
                &claude_limits
            } else {
                limits
            };
        let evidence = candidate
            .project_evidence_with_limits(limits)
            .map_err(|_| "Could not read recorded project metadata.")?;
        if sync::source_observation(candidate)? != observation {
            return Err("Session source changed during project discovery.".into());
        }
        if let Some(previous) = self.evidence.remove(&key) {
            self.bytes -= previous.bytes;
        }
        let bytes = evidence
            .project_paths()
            .iter()
            .map(|path| path.as_os_str().len())
            .sum::<usize>()
            + std::mem::size_of_val(evidence.project_paths())
            + evidence
                .initial_project_path()
                .map_or(0, |path| path.as_os_str().len())
            + key.len()
            + observation.len()
            + 256;
        while !self.evidence.is_empty()
            && (self.evidence.len() >= 512 || self.bytes + bytes > CACHE_BYTES)
        {
            let key = self
                .evidence
                .first_key_value()
                .expect("nonempty metadata cache")
                .0
                .clone();
            self.bytes -= self
                .evidence
                .remove(&key)
                .expect("known metadata key")
                .bytes;
        }
        if bytes <= CACHE_BYTES {
            self.bytes += bytes;
            self.evidence.insert(
                key,
                CachedEvidence {
                    observation,
                    evidence: evidence.clone(),
                    bytes,
                    observed_at: Instant::now(),
                },
            );
        }
        Ok(Some(evidence))
    }

    #[cfg(test)]
    pub(super) fn expire_evidence(&mut self) {
        for entry in self.evidence.values_mut() {
            entry.observed_at = Instant::now() - Duration::from_secs(3601);
        }
    }
}

/// An exact folder group or a repository group with local anchor folders.
/// Discovery does not store selected state.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Group {
    id: String,
    /// A previous choice can keep this group off. This ID never grants access.
    #[serde(skip_serializing_if = "Option::is_none")]
    legacy_opt_out_id: Option<String>,
    environment: String,
    path: String,
    label: String,
    folder_paths: Vec<String>,
    worktree_count: u32,
    is_repository: bool,
    clone_count: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    github_organization: Option<String>,
    /// Repository groups list observed anchors, not every checkout.
    #[serde(skip_serializing_if = "Option::is_none")]
    repository_wide: Option<bool>,
    agents: Vec<String>,
    session_count: u64,
    capture_session_count: u32,
    capture_supported: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    can_open: bool,
    /// True when grouping evidence is ready. Repository rows can omit optional paths.
    grouping_complete: bool,
    #[serde(skip)]
    checkout_roots: BTreeSet<String>,
    #[serde(skip)]
    activity_epoch: Option<i64>,
    projects: Vec<ProjectSelection>,
}

/// A bounded page over all retained project suggestions plus qualified native
/// source choices. An incomplete native listing never becomes upload consent.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Discovery {
    /// All pages must use this policy generation. None discards the scan and restarts at page one.
    policy_generation: Option<String>,
    groups: Vec<Group>,
    source_roots: Vec<SourceSelection>,
    /// Protected directory names seen in session evidence under this policy.
    deferred_dirs: Vec<String>,
    next_cursor: Option<Cursor>,
    /// All indexed folders on this page were grouped or excluded.
    indexed_counts_complete: bool,
    /// An inspection failed or exceeded a supported source, selection, or origin bound.
    partial: bool,
    /// Retry this cursor to continue discovery under the same folder policy.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    retry_same_page: bool,
    /// This call advanced a scan and saved its next position.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    scan_advanced: bool,
}

#[derive(Clone)]
struct Context {
    main: String,
    anchor: String,
    folders: Vec<String>,
    origin: Option<String>,
    is_repository: bool,
    complete: bool,
    inspection_incomplete: bool,
}

enum WorktreeScope {
    Exact,
    Repository,
}

impl Context {
    fn plain(path: &str) -> Self {
        Self {
            main: path.into(),
            anchor: path.into(),
            folders: vec![path.into()],
            origin: None,
            is_repository: false,
            complete: true,
            inspection_incomplete: false,
        }
    }

    fn unavailable(path: &str, inspection_incomplete: bool) -> Self {
        Self {
            main: path.into(),
            anchor: path.into(),
            folders: Vec::new(),
            origin: None,
            is_repository: false,
            complete: false,
            inspection_incomplete,
        }
    }

    /// A verified origin needs only its observed checkout to suggest approval.
    fn repository_anchor(checkout: String, main: String, origin: String) -> Self {
        Self {
            main,
            anchor: checkout.clone(),
            folders: vec![checkout],
            origin: Some(origin),
            is_repository: true,
            complete: true,
            inspection_incomplete: false,
        }
    }

    fn retain_allowed_folders(&mut self, allowed: impl Fn(&str) -> bool) -> bool {
        if !allowed(&self.main) || !allowed(&self.anchor) {
            return false;
        }
        self.folders.retain(|folder| allowed(folder));
        true
    }

    fn group_key(&self, environment: &str) -> (String, bool, String) {
        match &self.origin {
            Some(origin) => (environment.into(), true, origin.clone()),
            None => (environment.into(), false, self.main.clone()),
        }
    }
}

/// Use fresh Git proof for each confirmation. A complete context proves each
/// exact member path, but does not prove any descendant or unlisted path.
#[derive(Default)]
struct ConfirmationContexts(BTreeMap<String, Rc<Context>>);

impl ConfirmationContexts {
    fn get(&mut self, path: &str) -> Rc<Context> {
        if let Some(saved) = self.0.get(path) {
            return Rc::clone(saved);
        }
        let checked = Rc::new(context("native", path));
        if self.0.len() < REQUEST_CONTEXT_ENTRIES {
            self.0.insert(path.into(), Rc::clone(&checked));
        }
        if checked.complete {
            for folder in &checked.folders {
                if self.0.len() == REQUEST_CONTEXT_ENTRIES {
                    break;
                }
                self.0
                    .entry(folder.clone())
                    .or_insert_with(|| Rc::clone(&checked));
            }
        }
        checked
    }
}

type WorktreeList = (Arc<str>, char);

#[derive(Default)]
pub(super) struct ListingWorktrees {
    common_dirs: Mutex<(BTreeMap<PathBuf, PathBuf>, usize)>,
    worktree_lists: Mutex<(BTreeMap<PathBuf, WorktreeList>, usize)>,
    recent_cwds: Arc<[String]>,
}

fn cache_worktree_value<T: Clone>(
    cache: &Mutex<(BTreeMap<PathBuf, T>, usize)>,
    key: &Path,
    bytes: usize,
    value: &T,
) {
    let mut cache = cache.lock().expect("worktree metadata lock");
    let bytes = bytes + key.as_os_str().len() + 128;
    if cache.0.len() < REQUEST_CONTEXT_ENTRIES
        && bytes <= (CACHE_BYTES / 4).saturating_sub(cache.1)
        && !cache.0.contains_key(key)
    {
        cache.0.insert(key.to_owned(), value.clone());
        cache.1 += bytes;
    }
}

impl ListingWorktrees {
    fn common_dir(
        &self,
        environment: &antiburn_local::platform::environment::DiscoveryEnvironment,
        checkout: &Path,
        deadline: Option<tokio::time::Instant>,
    ) -> Option<PathBuf> {
        if let Some(saved) = self
            .common_dirs
            .lock()
            .expect("worktree metadata lock")
            .0
            .get(checkout)
        {
            return Some(saved.clone());
        }
        let common = worktree_common_dir(environment, checkout, deadline)?;
        cache_worktree_value(
            &self.common_dirs,
            checkout,
            common.as_os_str().len(),
            &common,
        );
        Some(common)
    }

    fn list(
        &self,
        environment: &antiburn_local::platform::environment::DiscoveryEnvironment,
        checkout: &Path,
        common: &Path,
        deadline: Option<tokio::time::Instant>,
    ) -> Option<WorktreeList> {
        if let Some(saved) = self
            .worktree_lists
            .lock()
            .expect("worktree metadata lock")
            .0
            .get(common)
        {
            return Some(saved.clone());
        }
        let list =
            tauri::async_runtime::block_on(read_worktree_list(environment, checkout, deadline))?;
        cache_worktree_value(&self.worktree_lists, common, list.0.len(), &list);
        Some(list)
    }
}

async fn read_worktree_list(
    environment: &antiburn_local::platform::environment::DiscoveryEnvironment,
    checkout: &Path,
    deadline: Option<tokio::time::Instant>,
) -> Option<WorktreeList> {
    let mut output = exact_git(
        environment,
        checkout,
        &["worktree", "list", "--porcelain", "-z"],
        deadline,
    )
    .await?;
    let mut separator = '\0';
    if output.status.code() == Some(129) {
        // Older Git versions do not accept the -z option.
        output = exact_git(
            environment,
            checkout,
            &["worktree", "list", "--porcelain"],
            deadline,
        )
        .await?;
        separator = '\n';
    }
    if !output.status.success() {
        return None;
    }
    Some((std::str::from_utf8(&output.stdout).ok()?.into(), separator))
}

/// Read the shared Git directory on the listing or approval worker.
fn worktree_common_dir(
    environment: &antiburn_local::platform::environment::DiscoveryEnvironment,
    checkout: &Path,
    deadline: Option<tokio::time::Instant>,
) -> Option<PathBuf> {
    let output = tauri::async_runtime::block_on(exact_git(
        environment,
        checkout,
        &["rev-parse", "--git-common-dir"],
        deadline,
    ))?;
    if !output.status.success() {
        return None;
    }
    require_worktree_time(deadline).ok()?;
    checkout
        .join(git_path_record(std::str::from_utf8(&output.stdout).ok()?)?)
        .canonicalize()
        .ok()
}

/// Browse commands share the origin deadline. Approval keeps its existing Git path.
async fn exact_git(
    environment: &antiburn_local::platform::environment::DiscoveryEnvironment,
    checkout: &Path,
    args: &[&str],
    deadline: Option<tokio::time::Instant>,
) -> Option<BoundedOutput> {
    let Some(deadline) = deadline else {
        let output = antiburn_local::platform::git::run_git_output_in_environment(
            environment,
            Some(checkout),
            args,
            &[],
        )
        .await
        .ok()?;
        return Some(BoundedOutput {
            status: output.status,
            stdout: output.stdout,
            truncated: false,
            stdout_truncated: false,
            stderr_truncated: false,
        });
    };
    let timeout = deadline
        .checked_duration_since(tokio::time::Instant::now())
        .filter(|remaining| !remaining.is_zero())?;
    let output = bounded_headless_output_with_stdin_and_policy(
        "git",
        args,
        None,
        BoundedOutputOptions {
            timeout,
            max_stdout_bytes: 512 * 1024,
            max_stderr_bytes: 4096,
            env: &[
                ("LC_ALL", "C"),
                ("GIT_CONFIG_NOSYSTEM", "1"),
                (
                    "GIT_CONFIG_GLOBAL",
                    if cfg!(windows) { "NUL" } else { "/dev/null" },
                ),
            ],
            env_remove: &[
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_COMMON_DIR",
                "GIT_OBJECT_DIRECTORY",
                "GIT_ALTERNATE_OBJECT_DIRECTORIES",
                "GIT_CONFIG",
                "GIT_CONFIG_COUNT",
                "GIT_CONFIG_PARAMETERS",
            ],
            current_dir: Some(checkout),
        },
        BoundedOutputPolicy {
            fail_on_stdout_limit: true,
            kill_descendants_on_exit: true,
            ..BoundedOutputPolicy::default()
        },
    )
    .await
    .ok()?;
    (!output.truncated).then_some(output)
}

fn git_path_record(text: &str) -> Option<&Path> {
    let path = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))?;
    (!path.is_empty() && !path.chars().any(char::is_control)).then(|| Path::new(path))
}

/// Stop between filesystem calls. The listing worker keeps its permit while
/// an already started filesystem call is in progress.
fn require_worktree_time(deadline: Option<tokio::time::Instant>) -> std::io::Result<()> {
    if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
        return Err(std::io::ErrorKind::TimedOut.into());
    }
    Ok(())
}

/// Bound reads of Git's worktree pointer files and reject special files.
fn read_worktree_pointer(path: &Path, deadline: Option<tokio::time::Instant>) -> Option<String> {
    use std::io::Read;
    require_worktree_time(deadline).ok()?;
    if !path.symlink_metadata().ok()?.is_file() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    require_worktree_time(deadline).ok()?;
    let mut file = options.open(path).ok()?;
    require_worktree_time(deadline).ok()?;
    if !file.metadata().ok()?.is_file() {
        return None;
    }
    let mut bytes = [0; 8192];
    let mut read = 0;
    while read < bytes.len() {
        require_worktree_time(deadline).ok()?;
        match file.read(&mut bytes[read..]) {
            Ok(0) => return std::str::from_utf8(&bytes[..read]).ok().map(str::to_owned),
            Ok(count) => read += count,
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => {}
            Err(_) => return None,
        }
    }
    None
}

/// A Git list entry can outlive its checkout. Check both pointers for linked
/// worktrees so a different repo at the same path cannot become a group member.
fn registered_linked_checkout(
    checkout: &Path,
    common: &Path,
    deadline: Option<tokio::time::Instant>,
) -> Option<()> {
    let dot_git = checkout.join(".git");
    let pointer = read_worktree_pointer(&dot_git, deadline)?;
    require_worktree_time(deadline).ok()?;
    let git_dir = checkout
        .join(git_path_record(pointer.strip_prefix("gitdir: ")?)?)
        .canonicalize()
        .ok()?;
    if git_dir.parent()? != common.join("worktrees") {
        return None;
    }
    let registration = read_worktree_pointer(&git_dir.join("gitdir"), deadline)?;
    require_worktree_time(deadline).ok()?;
    (git_dir
        .join(git_path_record(&registration)?)
        .canonicalize()
        .ok()?
        == dot_git)
        .then_some(())
}

/// Missing directories and aliases cannot qualify. Other I/O errors prevent
/// the caller from deciding whether an existing directory can qualify.
fn existing_project_path(
    path: &str,
    deadline: Option<tokio::time::Instant>,
) -> std::io::Result<Option<&Path>> {
    if !crate::store::cloud_capture::sync::valid_project_path(path) {
        return Ok(None);
    }
    let path = Path::new(path);
    let inspected = || -> std::io::Result<_> {
        require_worktree_time(deadline)?;
        if !path.symlink_metadata()?.is_dir() {
            return Ok(None);
        }
        require_worktree_time(deadline)?;
        Ok((path.canonicalize()? == path).then_some(path))
    };
    match inspected() {
        Err(error)
            if matches!(
                error.kind(),
                std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
            ) =>
        {
            Ok(None)
        }
        #[cfg(unix)]
        Err(error) if error.raw_os_error() == Some(libc::ELOOP) => Ok(None),
        result => result,
    }
}

/// An unreadable marker also prevents the path from qualifying as plain.
fn has_git_marker(path: &Path) -> bool {
    path.ancestors().any(|ancestor| {
        !matches!(
            ancestor.join(".git").symlink_metadata(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound
        )
    })
}

/// Parse Git's porcelain records, then check the registered checkouts on disk.
/// Old Git can put raw newlines in paths. Parsed paths alone do not prove membership.
fn worktree_context(
    list: &str,
    separator: char,
    repo: &Path,
    common: &Path,
    deadline: Option<tokio::time::Instant>,
    scope: WorktreeScope,
    recent_cwds: &[String],
) -> Option<Context> {
    require_worktree_time(deadline).ok()?;
    let delimiter = if separator == '\0' { "\0\0" } else { "\n\n" };
    let mut entries = list.split(delimiter).map(|entry| {
        let mut fields = entry.split(separator);
        let root = fields.next()?.strip_prefix("worktree ")?;
        let (mut bare, mut prunable) = (false, false);
        for field in fields {
            bare |= field == "bare";
            prunable |= field == "prunable" || field.starts_with("prunable ");
        }
        Some((root, bare, prunable))
    });
    // Git lists the parent repo first, even when run in a linked checkout.
    let (main, bare, prunable) = entries.next()??;
    let verified_main = !prunable
        && existing_project_path(main, deadline)
            .ok()
            .flatten()
            .is_some_and(|path| {
                if bare {
                    return path == common;
                }
                // A copied .git pointer can refer to the parent without proving its path.
                let dot_git = path.join(".git");
                dot_git == common
                    && require_worktree_time(deadline).is_ok()
                    && dot_git.symlink_metadata().is_ok_and(|meta| meta.is_dir())
            });
    let mut complete = true;
    let mut folders = Vec::new();
    if verified_main && !bare {
        folders.push(main.to_owned());
    }
    // Prunable entries cannot qualify. Spend the filesystem budget on live candidates.
    let linked = entries
        .flatten()
        .filter_map(|(root, bare, prunable)| (!bare && !prunable).then_some(root));
    let repository = matches!(scope, WorktreeScope::Repository);
    let anchor = repo.to_str()?;
    if repository && anchor != main {
        // Keep the verified checkout even if its activity falls outside the display budget.
        if !linked.clone().any(|path| path == anchor) {
            return None;
        }
        let path = existing_project_path(anchor, deadline).ok()??;
        registered_linked_checkout(path, common, deadline)?;
        folders.push(anchor.to_owned());
    }
    let linked_limit = if repository {
        REPOSITORY_WORKTREE_LIMIT - folders.len()
    } else {
        // Exact-folder removal can also send the primary path for a bare repo.
        MAX_SYNC_PROJECT_PATHS - 1
    };
    let mut folder_bytes = folders.iter().map(String::len).sum::<usize>();
    let mut linked: Vec<_> = linked
        .filter(|&root| !repository || root != anchor)
        .collect();
    if repository {
        linked.extend([anchor, main]);
        rank_worktrees(&mut linked, recent_cwds);
        linked.retain(|&path| path != anchor && path != main);
    }
    for (index, root) in linked.into_iter().enumerate() {
        if index == linked_limit {
            complete &= repository;
            break;
        }
        require_worktree_time(deadline).ok()?;
        match existing_project_path(root, deadline) {
            Ok(Some(path)) if registered_linked_checkout(path, common, deadline).is_some() => {
                if repository && folder_bytes + root.len() > WORKTREE_PATH_BYTES {
                    continue;
                }
                folders.push(root.to_owned());
                folder_bytes += root.len();
            }
            Err(_) => complete = false,
            _ => {}
        }
    }
    require_worktree_time(deadline).ok()?;
    if !folders.iter().any(|folder| Path::new(folder) == repo) {
        return None;
    }
    if !verified_main {
        let current = repo.to_str()?.to_owned();
        return Some(Context {
            main: current.clone(),
            anchor: current.clone(),
            folders: vec![current],
            origin: None,
            is_repository: true,
            complete: false,
            inspection_incomplete: true,
        });
    }
    if !repository {
        folders.sort();
    }
    let mut seen = BTreeSet::new();
    folders.retain(|path| seen.insert(path.clone()));
    if folder_bytes > WORKTREE_PATH_BYTES {
        folders.clear();
        complete = false;
    }
    Some(Context {
        main: main.into(),
        anchor: repo.to_str()?.to_owned(),
        folders,
        origin: None,
        is_repository: true,
        complete,
        inspection_incomplete: !complete,
    })
}

/// Use current local Git context only. Foreign environment paths are never
/// probed through the local filesystem, even when their strings match.
fn context(environment: &str, cwd: &str) -> Context {
    context_before(environment, cwd, None, None, WorktreeScope::Exact)
}

fn context_before(
    environment: &str,
    cwd: &str,
    deadline: Option<tokio::time::Instant>,
    worktrees: Option<&ListingWorktrees>,
    scope: WorktreeScope,
) -> Context {
    if environment != "native" {
        return Context::unavailable(cwd, false);
    }
    if deadline.is_some_and(|deadline| tokio::time::Instant::now() >= deadline) {
        return Context::unavailable(cwd, true);
    }
    context_for_path(
        cwd,
        existing_project_path(cwd, deadline),
        deadline,
        worktrees,
        scope,
    )
}

fn context_for_path(
    cwd: &str,
    path: std::io::Result<Option<&Path>>,
    deadline: Option<tokio::time::Instant>,
    worktrees: Option<&ListingWorktrees>,
    scope: WorktreeScope,
) -> Context {
    let inspection_failed = || Context::unavailable(cwd, true);
    let path = match path {
        Ok(Some(path)) => path,
        Ok(None) => return Context::unavailable(cwd, false),
        Err(_) => return inspection_failed(),
    };
    use antiburn_local::platform::git;
    let environment = antiburn_local::platform::environment::DiscoveryEnvironment::Native;
    let root = if deadline.is_some() {
        let Some(output) = tauri::async_runtime::block_on(exact_git(
            &environment,
            path,
            &["rev-parse", "--show-toplevel"],
            deadline,
        )) else {
            return inspection_failed();
        };
        // Only the legacy proof path may classify a path as plain using Git's stderr.
        if !output.status.success() {
            return inspection_failed();
        }
        let Ok(repo) = std::str::from_utf8(&output.stdout) else {
            return inspection_failed();
        };
        Ok(Some(PathBuf::from(repo.trim())))
    } else {
        tauri::async_runtime::block_on(git::repo_root_if_any_at(path))
    };
    match root {
        Ok(Some(repo)) => {
            let common = match worktrees {
                Some(cache) => cache.common_dir(&environment, &repo, deadline),
                None => worktree_common_dir(&environment, &repo, deadline),
            };
            let Some(common) = common else {
                return inspection_failed();
            };
            let list = match worktrees {
                Some(cache) => cache.list(&environment, &repo, &common, deadline),
                None => tauri::async_runtime::block_on(read_worktree_list(
                    &environment,
                    &repo,
                    deadline,
                )),
            };
            let Some((list, separator)) = list else {
                return inspection_failed();
            };
            let recent_cwds = worktrees.map_or(&[][..], |listing| listing.recent_cwds.as_ref());
            let checked = worktree_context(
                &list,
                separator,
                &repo,
                &common,
                deadline,
                scope,
                recent_cwds,
            );
            if require_worktree_time(deadline).is_err() {
                return inspection_failed();
            }
            checked.unwrap_or_else(inspection_failed)
        }
        Ok(None) => {
            // Git can report no repository when a .git marker is damaged.
            if has_git_marker(path) {
                return inspection_failed();
            }
            Context::plain(cwd)
        }
        Err(_) => inspection_failed(),
    }
}

/// Derive provider roots from existing local metadata and the provider adapter.
/// This does not enumerate a second copy of provider directory layouts.
#[derive(Default)]
struct ClaudeSourceRoots {
    aliases: BTreeMap<String, BTreeSet<String>>,
    after: String,
    roots: BTreeSet<SourceSelection>,
    complete: bool,
}

impl ClaudeSourceRoots {
    /// Advance only past examined paths. A deadline can interrupt a database page.
    fn advance(&mut self, store: &Store, scanning: &dyn Fn() -> bool) -> Result<(), String> {
        let paths = store
            .cloud_claude_source_paths_page(&self.after, 512)
            .map_err(|_| "Could not read cached session source metadata.")?;
        let last_page = paths.len() < 512;
        let mut claude_parents = BTreeSet::new();
        for (index, path) in paths.into_iter().enumerate() {
            if index != 0 && !scanning() {
                return Ok(());
            }
            self.after.clone_from(&path);
            let path = PathBuf::from(path);
            let root = if path
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
                == Some("subagents")
            {
                path.parent().and_then(Path::parent).and_then(Path::parent)
            } else {
                path.parent()
            };
            let Some(root) = root else {
                continue;
            };
            if claude_parents.len() >= PROJECT_SCAN_PAGE_CANDIDATES {
                claude_parents.clear();
            }
            if !claude_parents.insert(root.to_path_buf()) || !root.is_dir() {
                continue;
            }
            if let Some(path) = root
                .canonicalize()
                .ok()
                .and_then(|path| path.to_str().map(str::to_owned))
            {
                if let Some(recorded) = root.to_str()
                    && recorded != path
                {
                    self.aliases
                        .entry(path.clone())
                        .or_default()
                        .insert(recorded.to_owned());
                }
                self.roots.insert(SourceSelection {
                    source_kind: SourceKind::ClaudeJsonl,
                    path,
                });
            }
        }
        self.complete = last_page;
        Ok(())
    }
}

#[cfg(test)]
fn known_sources(
    store: &Store,
    opencode_databases: impl IntoIterator<Item = PathBuf>,
    scanning: &dyn Fn() -> bool,
) -> Result<(Vec<SourceSelection>, bool), String> {
    let mut scan = ClaudeSourceRoots::default();
    while !scan.complete && scanning() {
        scan.advance(store, scanning)?;
    }
    Ok(known_database_sources(&scan, opencode_databases, scanning))
}

fn known_database_sources(
    scan: &ClaudeSourceRoots,
    opencode_databases: impl IntoIterator<Item = PathBuf>,
    scanning: &dyn Fn() -> bool,
) -> (Vec<SourceSelection>, bool) {
    let mut roots = scan.roots.clone();
    let mut partial = !scan.complete;
    for path in opencode_databases {
        if !scanning() {
            partial = true;
            break;
        }
        if path.is_file()
            && let Some(path) = path
                .canonicalize()
                .ok()
                .and_then(|path| path.to_str().map(str::to_owned))
        {
            roots.insert(SourceSelection {
                source_kind: SourceKind::OpenCodeSqliteV2,
                path,
            });
        }
    }
    (roots.into_iter().collect(), partial)
}

/// Saved provider opt-outs override discovery defaults. Explicit selections get
/// room first; paths and providers stay distinct and still need source admission.
fn merge_sources(
    known: Vec<SourceSelection>,
    folders: &[Folder],
) -> Result<(Vec<SourceSelection>, bool), String> {
    if folders.len() > 100 {
        return Err("Saved provider sources exceed the source limit.".into());
    }
    let valid_path = |value: &str| {
        !value.is_empty()
            && value.len() <= 4096
            && !value.chars().any(char::is_control)
            && Path::new(value).is_absolute()
    };
    let canonical = |kind, value: &str| {
        if !valid_path(value) {
            return None;
        }
        let path = Path::new(value);
        path.canonicalize().ok().and_then(|path| {
            path.to_str().map(|path| SourceSelection {
                source_kind: kind,
                path: path.into(),
            })
        })
    };
    let mut partial = false;
    let mut excluded = BTreeSet::new();
    let mut selected = BTreeSet::new();
    for folder in folders {
        let key = canonical(folder.source_kind, &folder.path);
        if !folder.selected {
            excluded.insert(key.unwrap_or_else(|| SourceSelection {
                source_kind: folder.source_kind,
                path: folder.path.clone(),
            }));
        } else if let Some(key) = key {
            selected.insert(key);
        } else {
            partial = true;
        }
    }
    selected.retain(|source| !excluded.contains(source));
    let mut defaults = BTreeSet::new();
    for source in known {
        // Discovery already canonicalized each default when it admitted the root.
        if valid_path(&source.path) {
            if !excluded.contains(&source) && !selected.contains(&source) {
                defaults.insert(source);
            }
        } else {
            partial = true;
        }
    }
    Ok((selected.into_iter().chain(defaults).collect(), partial))
}

pub(super) fn group_id(environment: &str, path: &str) -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(&(environment, path)).expect("string tuple serialization");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

#[derive(Clone)]
enum ProjectOrigin {
    Repository {
        checkout: String,
        main: Option<String>,
        origin: String,
    },
    ExactGit,
    Plain,
    Unavailable,
    Incomplete,
}

struct RequestOrigins {
    checkouts: CheckoutOriginCache,
    paths: BTreeMap<String, ProjectOrigin>,
    deadline: tokio::time::Instant,
}

impl Default for RequestOrigins {
    fn default() -> Self {
        Self::before(tokio::time::Instant::now() + PROJECT_ORIGIN_LOOKUP_BUDGET)
    }
}

impl RequestOrigins {
    fn before(deadline: tokio::time::Instant) -> Self {
        Self {
            checkouts: CheckoutOriginCache::default(),
            paths: BTreeMap::new(),
            deadline,
        }
    }

    /// Use one deadline for all Git lookups in this request. Reuse completed
    /// proof for the same path, but never treat skipped Git as an exact folder.
    fn get(&mut self, path: &str) -> ProjectOrigin {
        if let Some(saved) = self.paths.get(path) {
            return saved.clone();
        }
        let checked = inspect_origin(&mut self.checkouts, path, self.deadline, false, || {
            let probe = Path::new(path).canonicalize();
            classify_unverified_path(
                path,
                (tokio::time::Instant::now() < self.deadline).then_some(probe),
            )
        });
        if self.paths.len() < REQUEST_CONTEXT_ENTRIES {
            self.paths.insert(path.into(), checked.clone());
        }
        checked
    }
}

/// Resolve checkout evidence before the caller's deadline. Only display
/// lookups need the primary path. The caller owns filesystem admission for
/// the fallback that distinguishes missing paths.
fn inspect_origin(
    checkouts: &mut CheckoutOriginCache,
    path: &str,
    deadline: tokio::time::Instant,
    include_primary: bool,
    probe_unverified: impl FnOnce() -> ProjectOrigin,
) -> ProjectOrigin {
    if cfg!(not(unix)) {
        return ProjectOrigin::ExactGit;
    }
    let checked = tauri::async_runtime::block_on(async {
        if tokio::time::Instant::now() >= deadline {
            return None;
        }
        if include_primary {
            Some(
                checkouts
                    .lookup_with_primary(Path::new(path), deadline)
                    .await,
            )
        } else {
            let origin = tokio::time::timeout_at(deadline, checkouts.lookup(Path::new(path)))
                .await
                .ok()?;
            Some((origin, None))
        }
    });
    match checked {
        Some((CheckoutOrigin::Plain, _)) => ProjectOrigin::Plain,
        Some((CheckoutOrigin::Verified { origin: None, .. }, _)) => ProjectOrigin::ExactGit,
        Some((
            CheckoutOrigin::Verified {
                checkout,
                origin: Some(origin),
            },
            main,
        )) => match checkout.to_str() {
            Some(checkout) => ProjectOrigin::Repository {
                checkout: checkout.into(),
                main: main.and_then(|path| path.into_os_string().into_string().ok()),
                origin: origin.as_label().into(),
            },
            _ => ProjectOrigin::Incomplete,
        },
        Some((CheckoutOrigin::UnverifiedGit, _)) if tokio::time::Instant::now() < deadline => {
            probe_unverified()
        }
        _ => ProjectOrigin::Incomplete,
    }
}

fn classify_unverified_path(path: &str, probe: Option<std::io::Result<PathBuf>>) -> ProjectOrigin {
    match probe {
        Some(Err(error)) if error.kind() == std::io::ErrorKind::NotFound => {
            ProjectOrigin::Unavailable
        }
        Some(Ok(canonical)) if canonical != Path::new(path) => ProjectOrigin::Unavailable,
        _ => ProjectOrigin::Incomplete,
    }
}

#[derive(Default)]
struct ConfirmationTargets {
    paths: BTreeSet<String>,
    exact_groups: BTreeSet<String>,
    repository_anchors: BTreeMap<String, String>,
}

impl ConfirmationTargets {
    fn is_confirmed(&self) -> bool {
        self.exact_groups.is_empty() && self.repository_anchors.is_empty()
    }
}

/// Confirm choices for a caller that only needs the allowed source roots.
#[cfg(test)]
pub(super) fn confirm_project_choices(
    store: &Store,
    cache: &mut Cache,
    binding: &DestinationBinding,
    choices: &BTreeMap<String, bool>,
    projects: &BTreeSet<ProjectSelection>,
    current: &dyn Fn() -> bool,
) -> Result<Vec<SourceSelection>, String> {
    confirm_project_choices_with_origins(store, cache, binding, choices, projects, current)
        .map(|(roots, _)| roots)
}

/// Confirm each source and group against current session evidence. Return the
/// allowed sources and the exact checkout roots explicitly approved by origin.
pub(super) fn confirm_project_choices_with_origins(
    store: &Store,
    cache: &mut Cache,
    binding: &DestinationBinding,
    choices: &BTreeMap<String, bool>,
    projects: &BTreeSet<ProjectSelection>,
    current: &dyn Fn() -> bool,
) -> Result<(Vec<SourceSelection>, BTreeMap<String, String>), String> {
    confirm_project_sources(
        store,
        cache,
        binding,
        choices,
        projects,
        current,
        antiburn_local::discovery::home_dir().as_deref(),
        &[],
    )
}

#[allow(clippy::too_many_arguments)]
pub(super) fn confirm_project_sources(
    store: &Store,
    cache: &mut Cache,
    binding: &DestinationBinding,
    choices: &BTreeMap<String, bool>,
    projects: &BTreeSet<ProjectSelection>,
    current: &dyn Fn() -> bool,
    home: Option<&Path>,
    restore: &[crate::store::cloud_capture::RootScope],
) -> Result<(Vec<SourceSelection>, BTreeMap<String, String>), String> {
    let saved = store
        .cloud_draft(&binding.account_id, &binding.destination_id)
        .map_err(|_| "Could not read saved provider sources.")?
        .map(|raw| serde_json::from_str::<Draft>(&raw))
        .transpose()
        .map_err(|_| "Could not read saved provider sources.")?
        .unwrap_or_default();
    let requested = projects
        .iter()
        .map(|project| SourceSelection {
            source_kind: project.source_kind,
            path: project.source_path.clone(),
        })
        .chain(restore.iter().map(|root| SourceSelection {
            source_kind: root.source_kind,
            path: root.path.clone(),
        }))
        .collect::<BTreeSet<_>>();
    let mut known = Vec::new();
    for root in requested {
        if !current() {
            return Err("Cloud account or upload controls changed.".into());
        }
        let verified = match root.source_kind {
            SourceKind::ClaudeJsonl => {
                // After restart, confirmation can run before listing rebuilds
                // the alias cache. The saved hint belongs to the device's
                // local index and survives account changes. Each use checks
                // the current canonical path and index entry.
                let mut verified = false;
                let alias_key = format!("internal:cloud-claude-root:{}", root.path);
                let saved_alias = store.internal_value(&alias_key);
                for recorded in std::iter::once(&root.path)
                    .chain(saved_alias.as_ref())
                    .chain(cache.claude_aliases.get(&root.path).into_iter().flatten())
                    .chain(
                        [
                            &cache.listing,
                            &cache.settings_listing,
                            &cache.onboarding_listing,
                        ]
                        .into_iter()
                        .filter_map(|listing| {
                            listing
                                .root_scan
                                .as_ref()?
                                .inventory
                                .claude
                                .aliases
                                .get(&root.path)
                        })
                        .flatten(),
                    )
                {
                    if Path::new(recorded).canonicalize().ok().as_deref()
                        == Some(Path::new(&root.path))
                        && store
                            .cloud_has_claude_source_root(recorded)
                            .map_err(|_| "Could not read cached session source metadata.")?
                    {
                        if recorded != &root.path && saved_alias.as_ref() != Some(recorded) {
                            store
                                .set_internal_value_checked(&alias_key, recorded)
                                .map_err(|_| "Could not save the confirmed session source.")?;
                        }
                        verified = true;
                        break;
                    }
                }
                verified
            }
            SourceKind::OpenCodeSqliteV2 => {
                antiburn_local::discovery::agents::opencode::native_database_paths()
                    .into_iter()
                    .any(|p| p.canonicalize().ok().as_deref() == Some(Path::new(&root.path)))
            }
            _ => home.is_some_and(|home| super::file_sources::is_default_root(home, &root)),
        };
        if verified
            && Path::new(&root.path).canonicalize().ok().as_deref() == Some(Path::new(&root.path))
        {
            known.push(root);
        }
    }
    let (roots, _) = merge_sources(known, &saved.folders)?;
    confirm_project_choices_in_roots(store, cache, binding, choices, projects, current, roots)
}

fn confirm_project_choices_in_roots(
    store: &Store,
    cache: &mut Cache,
    binding: &DestinationBinding,
    choices: &BTreeMap<String, bool>,
    projects: &BTreeSet<ProjectSelection>,
    current: &dyn Fn() -> bool,
    roots: Vec<SourceSelection>,
) -> Result<(Vec<SourceSelection>, BTreeMap<String, String>), String> {
    let mut by_source = BTreeMap::<&SourceSelection, ConfirmationTargets>::new();
    let mut contexts = ConfirmationContexts::default();
    let mut origins = RequestOrigins::default();
    let mut approved_origins = BTreeMap::new();
    for project in projects {
        if !current() {
            return Err("Cloud account or upload controls changed.".into());
        }
        let root = roots
            .iter()
            .find(|root| {
                root.source_kind == project.source_kind && root.path == project.source_path
            })
            .ok_or("A session source changed. Reload projects and confirm again.")?;
        let targets = by_source.entry(root).or_default();
        targets.paths.insert(project.project_path.clone());
        let group = match origins.get(&project.project_path) {
            ProjectOrigin::Repository {
                checkout, origin, ..
            } if checkout == project.project_path
                && choices.get(&repository_group_id(&origin)) == Some(&true) =>
            {
                targets
                    .repository_anchors
                    .insert(checkout.clone(), origin.clone());
                approved_origins.insert(checkout, origin);
                continue;
            }
            ProjectOrigin::Repository { .. } | ProjectOrigin::ExactGit => {
                let member = contexts.get(&project.project_path);
                if !member.complete || !member.folders.contains(&project.project_path) {
                    return Err(
                        "The project folders changed. Reload projects and confirm again.".into(),
                    );
                }
                group_id("native", &member.main)
            }
            ProjectOrigin::Plain => group_id("native", &project.project_path),
            ProjectOrigin::Unavailable => {
                return Err(
                    "The project folders changed. Reload projects and confirm again.".into(),
                );
            }
            ProjectOrigin::Incomplete => return Err(PROJECT_DISCOVERY_INCOMPLETE.into()),
        };
        if choices.get(&group) != Some(&true) {
            return Err("The project folders changed. Reload projects and confirm again.".into());
        }
        targets.exact_groups.insert(group);
    }
    cache.begin_scan();
    let (selected_roots, mut targets): (Vec<_>, Vec<_>) = by_source.into_iter().unzip();
    // Reopen the file seen by Settings. The header must still prove the chosen
    // folder. This locator cannot prove that a session ID is unique for upload.
    let mut located = Vec::new();
    for (index, root) in selected_roots.iter().enumerate() {
        for project in projects.iter().filter(|project| {
            project.source_kind == root.source_kind && project.source_path == root.path
        }) {
            if !current() {
                return Err("Cloud account or upload controls changed.".into());
            }
            if let Some((path, id)) = cache.folder_files.get(project)
                && let Ok(candidate) = super::file_sources::open_in_root(
                    root.source_kind,
                    Path::new(&root.path),
                    path,
                    id,
                    &sync::metadata_limits(),
                )
            {
                located.push((
                    index,
                    Ok(super::file_sources::Page {
                        candidates: vec![candidate],
                        visited: 1,
                        partial: false,
                        next_cursor: None,
                    }),
                ));
            }
        }
    }
    let mut scans = ProjectScans::new(selected_roots.clone());
    let mut partial = vec![false; selected_roots.len()];
    let limits = sync::metadata_limits();
    // Leave room for another bounded turn after the largest allowed transcript.
    let mut claude_bytes_left = limits.source_bytes + CLAUDE_SCAN_BYTES;
    while targets.iter().any(|target| !target.is_confirmed()) {
        let Some((index, listing)) = located.pop().or_else(|| {
            scans.next(
                current,
                |index| !targets[index].is_confirmed(),
                |index| {
                    let paths = targets[index].paths.iter().cloned().collect::<Vec<_>>();
                    store
                        .cloud_opencode_session_ids(&paths, PROJECT_SCAN_PAGE_CANDIDATES)
                        .map(Cow::Owned)
                        .map_err(|_| "Could not read cached session identities.".into())
                },
                None,
            )
        }) else {
            break;
        };
        let root = selected_roots[index];
        let target = &mut targets[index];
        let listing = listing?;
        partial[index] |= listing.partial;
        for candidate in listing.candidates {
            let evidence = loop {
                if !current() {
                    return Err("Cloud account or upload controls changed.".into());
                }
                let claude_limits;
                let candidate_limits = if root.source_kind == SourceKind::ClaudeJsonl {
                    claude_limits = antiburn_cloud_capture::Limits {
                        source_bytes: limits
                            .source_bytes
                            .min(claude_bytes_left.saturating_sub(cache.scan_bytes)),
                        ..limits.clone()
                    };
                    &claude_limits
                } else {
                    &limits
                };
                let result = cache.evidence(
                    &binding.account_id,
                    &binding.destination_id,
                    root,
                    &candidate,
                    candidate_limits,
                );
                if !matches!(result, Ok(None)) {
                    break result;
                }
                claude_bytes_left = claude_bytes_left.saturating_sub(cache.scan_bytes);
                cache.begin_scan();
            };
            let evidence = match evidence {
                Ok(Some(evidence)) if evidence.scan_complete() => evidence,
                _ => {
                    partial[index] = true;
                    continue;
                }
            };
            for path in evidence
                .project_paths()
                .iter()
                .filter_map(|path| path.to_str())
            {
                let proof = origins.get(path);
                if let ProjectOrigin::Repository {
                    checkout, origin, ..
                } = &proof
                    && target.repository_anchors.get(checkout) == Some(origin)
                {
                    target.repository_anchors.remove(checkout);
                }
                if matches!(proof, ProjectOrigin::Incomplete) {
                    partial[index] = true;
                } else if !target.exact_groups.is_empty() {
                    match proof {
                        ProjectOrigin::Plain => {
                            target.exact_groups.remove(&group_id("native", path));
                        }
                        ProjectOrigin::ExactGit | ProjectOrigin::Repository { .. } => {
                            let member = contexts.get(path);
                            if member.complete {
                                target
                                    .exact_groups
                                    .remove(&group_id("native", &member.main));
                            } else {
                                partial[index] |= member.inspection_incomplete;
                            }
                        }
                        ProjectOrigin::Unavailable | ProjectOrigin::Incomplete => {}
                    }
                }
                if target.is_confirmed() {
                    break;
                }
            }
            if target.is_confirmed() {
                break;
            }
        }
    }
    for (index, target) in targets.into_iter().enumerate() {
        if !target.is_confirmed() {
            if partial[index] || scans.root_incomplete(index) {
                return Err(PROJECT_DISCOVERY_INCOMPLETE.into());
            }
            return Err("Could not confirm a supported session for this project. Reload projects and try again.".into());
        }
    }
    Ok((roots, approved_origins))
}

/// Find grants for the group even when current provider discovery cannot list them.
/// If a remaining grant can still cover the group, do not report that it is off.
pub(super) fn group_projects_to_remove(
    id: &str,
    folder_paths: &[String],
    saved: &[ProjectSelection],
) -> Result<BTreeSet<ProjectSelection>, String> {
    let mut folders: BTreeSet<_> = folder_paths.iter().cloned().collect();
    let contexts: BTreeMap<_, _> = saved
        .iter()
        .map(|project| &project.project_path)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|path| (path, context("native", path)))
        .collect();
    for (path, member) in &contexts {
        if group_id("native", path) == id || group_id("native", &member.main) == id {
            folders.insert((*path).clone());
            folders.insert(member.main.clone());
            folders.extend(member.folders.iter().cloned());
        }
    }
    let mut removed = BTreeSet::new();
    for project in saved {
        if folders.contains(&project.project_path) {
            removed.insert(project.clone());
            continue;
        }
        let path = Path::new(&project.project_path);
        if folders
            .iter()
            .any(|folder| Path::new(folder).starts_with(path) || path.starts_with(folder))
        {
            return Err(
                "Another saved project overlaps these folders. Pause uploads to stop syncing them."
                    .into(),
            );
        }
        if !contexts[&project.project_path].complete {
            return Err(
                "Could not verify all saved project folders. Pause uploads to stop syncing them."
                    .into(),
            );
        }
    }
    Ok(removed)
}

impl Group {
    /// Keep proposed repository anchors in the bounded display list. A display
    /// path that is not an anchor can make room for a newly observed checkout.
    fn include_repository_anchor(&mut self, anchor: &str, bytes: &mut usize) -> bool {
        if self.folder_paths.iter().any(|path| path == anchor) {
            return true;
        }
        if self.folder_paths.len() == REPOSITORY_WORKTREE_LIMIT {
            let Some(index) = self.folder_paths.iter().rposition(|path| {
                self.projects
                    .iter()
                    .all(|project| project.project_path != *path)
            }) else {
                return false;
            };
            *bytes -= self.folder_paths.remove(index).len();
        }
        // Required anchors are bounded by the project binding cap. The
        // discovery byte budget applies to optional display paths.
        self.folder_paths.push(anchor.to_owned());
        *bytes += anchor.len();
        self.update_worktree_count();
        true
    }

    fn update_worktree_count(&mut self) {
        self.worktree_count = if self.is_repository {
            self.folder_paths
                .iter()
                .filter(|path| !self.checkout_roots.contains(*path))
                .count() as u32
        } else {
            0
        };
    }
}

fn add_suggestion(
    groups: &mut BTreeMap<(String, bool, String), Group>,
    suggestion: Suggestion,
    context: &Context,
    recent_cwds: &[String],
) {
    let group = groups
        .entry(context.group_key(&suggestion.environment))
        .or_insert_with(|| Group {
            id: context.origin.as_deref().map_or_else(
                || group_id(&suggestion.environment, &context.main),
                repository_group_id,
            ),
            legacy_opt_out_id: context
                .origin
                .as_deref()
                .and_then(legacy_repository_origin_for_off_choice)
                .map(|origin| repository_group_id(&origin)),
            environment: suggestion.environment.clone(),
            path: context.main.clone(),
            label: Path::new(&context.main)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&context.main)
                .into(),
            worktree_count: context
                .folders
                .iter()
                .filter(|folder| *folder != &context.main)
                .count() as u32,
            is_repository: context.is_repository,
            clone_count: u32::from(context.is_repository),
            github_organization: context
                .origin
                .as_deref()
                .and_then(|origin| origin.strip_prefix("github.com/"))
                .and_then(|path| path.split_once('/'))
                .and_then(|(owner, _)| super::auth::github_organization_slug(owner)),
            repository_wide: context.origin.as_ref().map(|_| true),
            folder_paths: context.folders.clone(),
            agents: Vec::new(),
            session_count: 0,
            capture_session_count: 0,
            capture_supported: false,
            can_open: false,
            grouping_complete: context.complete,
            checkout_roots: if context.is_repository {
                BTreeSet::from([context.main.clone()])
            } else {
                BTreeSet::new()
            },
            activity_epoch: None,
            projects: Vec::new(),
        });
    if context.main < group.path {
        group.path = context.main.clone();
        group.label = Path::new(&group.path)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&group.path)
            .into();
    }
    group.is_repository |= context.is_repository;
    if context.is_repository && group.checkout_roots.insert(context.main.clone()) {
        group.clone_count = group.checkout_roots.len() as u32;
    }
    if context.origin.is_some() {
        let mut seen: BTreeSet<_> = group.folder_paths.iter().cloned().collect();
        group.folder_paths.extend(
            context
                .folders
                .iter()
                .filter(|path| seen.insert((*path).clone()))
                .cloned(),
        );
        rank_worktrees(&mut group.folder_paths, recent_cwds);
        let mut remaining = WORKTREE_PATH_BYTES;
        group.folder_paths.retain(|path| {
            if let Some(next) = remaining.checked_sub(path.len()) {
                remaining = next;
                true
            } else {
                false
            }
        });
        group.folder_paths.truncate(REPOSITORY_WORKTREE_LIMIT);
    } else {
        let mut folder_bytes = group.folder_paths.iter().map(String::len).sum::<usize>();
        for folder in &context.folders {
            if group.folder_paths.contains(folder) {
                continue;
            }
            if folder_bytes + folder.len() > WORKTREE_PATH_BYTES {
                group.grouping_complete = false;
                continue;
            }
            group.folder_paths.push(folder.clone());
            folder_bytes += folder.len();
        }
        group.folder_paths.sort();
    }
    group.update_worktree_count();
    group.grouping_complete &= context.complete;
    group.activity_epoch = group.activity_epoch.max(suggestion.activity_epoch);
    group.session_count += suggestion.session_count;
    group.agents.extend(suggestion.agents);
    group.agents.sort();
    group.agents.dedup();
}

/// Owned by the native listing cache. A restart or a changed listing key drops the scan.
struct PendingHeaders {
    preview: bool,
    root: usize,
    candidates: VecDeque<antiburn_cloud_capture::Candidate>,
    paths_done: usize,
    paths_digest: Option<[u8; 32]>,
    matched: BTreeSet<String>,
}

struct ProviderProgress {
    headers: Option<PendingHeaders>,
    key: [u8; 32],
    roots: Vec<SourceSelection>,
    indexed_groups_key: [u8; 32],
    first: usize,
    pending: VecDeque<(usize, ProjectRootScan)>,
    groups: BTreeMap<(String, bool, String), Group>,
    qualified: Vec<bool>,
    deferred_dirs: BTreeSet<String>,
    partial: bool,
}

impl ProviderProgress {
    fn has_pending_work(&self) -> bool {
        self.headers.is_some() || self.first < self.roots.len() || !self.pending.is_empty()
    }
}

/// Give each root a first turn
/// before spending the rest of the same budget on continuations.
struct ProjectScans<'a> {
    roots: Vec<&'a SourceSelection>,
    first: usize,
    pending: VecDeque<(usize, ProjectRootScan)>,
    remaining: usize,
}

impl<'a> ProjectScans<'a> {
    fn new(roots: Vec<&'a SourceSelection>) -> Self {
        Self {
            roots,
            first: 0,
            pending: VecDeque::new(),
            remaining: PROJECT_SCAN_CANDIDATES,
        }
    }

    /// Charge a failed read its full share. Only the first read uses cached IDs.
    fn next<'h>(
        &mut self,
        current: &dyn Fn() -> bool,
        needs_more: impl Fn(usize) -> bool,
        hints: impl FnOnce(usize) -> Result<Cow<'h, [String]>, String>,
        deadline: Option<std::time::Instant>,
    ) -> Option<(usize, Result<super::file_sources::Page, String>)> {
        if self.remaining == 0 {
            return None;
        }
        let (index, mut scan, mut share, first) = if self.first < self.roots.len() {
            let index = self.first;
            let share = (self.remaining / (self.roots.len() - index))
                .clamp(1, PROJECT_SCAN_PAGE_CANDIDATES);
            self.first += 1;
            let scan = ProjectRootScan::new(self.roots[index]);
            (index, scan, share, true)
        } else {
            let (index, scan) = loop {
                let (index, scan) = self.pending.pop_front()?;
                if needs_more(index) {
                    break (index, scan);
                }
            };
            (
                index,
                scan,
                self.remaining.min(PROJECT_SCAN_PAGE_CANDIDATES),
                false,
            )
        };
        self.remaining -= share;
        let result = (|| {
            if !current() {
                return Err("Cloud account changed.".into());
            }
            let ids: Cow<'_, [String]> =
                if first && self.roots[index].source_kind == SourceKind::OpenCodeSqliteV2 {
                    hints(index)?
                } else {
                    Cow::Borrowed(&[])
                };
            let page = scan.read(self.roots[index], &ids, &mut share, current, deadline)?;
            if page.next_cursor.is_some() && (page.visited == 0 || page.next_cursor == scan.after) {
                return Err("Session discovery did not advance.".into());
            }
            scan.after.clone_from(&page.next_cursor);
            Ok(page)
        })();
        if let Ok(page) = &result {
            self.remaining += share;
            if page.next_cursor.is_some() {
                self.pending.push_back((index, scan));
            }
        }
        Some((index, result))
    }

    fn root_incomplete(&self, index: usize) -> bool {
        self.pending.iter().any(|(pending, _)| *pending == index)
    }

    fn has_remaining(&self) -> bool {
        self.remaining > 0 && (self.first < self.roots.len() || !self.pending.is_empty())
    }
}

struct ProjectRootScan {
    tree: Option<super::file_sources::TreeScan>,
    tree_turn: usize,
    after: Option<String>,
    cursor: Option<super::file_sources::CursorScan>,
    hinted_ids: BTreeSet<String>,
}

impl ProjectRootScan {
    fn new(root: &SourceSelection) -> Self {
        Self {
            tree: None,
            tree_turn: 0,
            after: None,
            cursor: matches!(
                root.source_kind,
                SourceKind::CursorCliAgentJsonl | SourceKind::CursorIdeComposer
            )
            .then(super::file_sources::CursorScan::new),
            hinted_ids: BTreeSet::new(),
        }
    }

    /// Reopen cached IDs to prove source membership. A failed source proof does
    /// not select a fallback reader. Provider pages can repeat successful hints.
    fn read(
        &mut self,
        root: &SourceSelection,
        cached_opencode_ids: &[String],
        remaining: &mut usize,
        current: &dyn Fn() -> bool,
        deadline: Option<std::time::Instant>,
    ) -> Result<super::file_sources::Page, String> {
        if root.source_kind.is_codex_or_pi() {
            if self.tree.is_none() {
                self.tree = Some(
                    super::file_sources::TreeScan::new(root.source_kind, Path::new(&root.path))
                        .map_err(|_| "Could not inspect the selected session folder.")?,
                );
            }
            let scan = self.tree.as_mut().expect("initialized above");
            let turn = scan
                .turn_until(*remaining, &sync::metadata_limits(), deadline, current)
                .map_err(|_| "Could not inspect the selected session folder.")?;
            *remaining -= turn.visited;
            self.tree_turn += 1;
            return Ok(super::file_sources::Page {
                candidates: turn.preview,
                visited: turn.visited,
                next_cursor: (!turn.complete).then(|| self.tree_turn.to_string()),
                partial: turn.partial,
            });
        }
        if let Some(cursor) = &mut self.cursor {
            let page = cursor
                .read(
                    root.source_kind,
                    Path::new(&root.path),
                    &antiburn_cloud_capture::Limits {
                        discovery_sessions: *remaining,
                        ..sync::metadata_limits()
                    },
                    current,
                )
                .map_err(|_| "Could not qualify the selected Cursor source.")?;
            *remaining = remaining
                .checked_sub(page.visited)
                .ok_or("Session discovery exceeded its page limit.")?;
            return Ok(page);
        }
        let mut candidates = Vec::new();
        for id in cached_opencode_ids {
            if !current() {
                return Err("Cloud account changed.".into());
            }
            // Keep room for fresh page admission, even when every hint is stale.
            if *remaining <= 1 {
                break;
            }
            *remaining -= 1;
            match antiburn_cloud_capture::reopen_opencode(
                Path::new(&root.path),
                id,
                &sync::metadata_limits(),
            ) {
                Ok(candidate) => {
                    if self.hinted_ids.insert(candidate.source_id().to_owned()) {
                        candidates.push(candidate);
                    }
                }
                Err(antiburn_cloud_capture::Error::SourceChanged) => {
                    // A missing cached ID can belong to another database.
                    // Fresh source-page admission below must still succeed.
                }
                Err(_) => return Err("Could not qualify the selected session source.".into()),
            }
        }
        if !current() {
            return Err("Cloud account changed.".into());
        }
        let mut page = sync::discover_root_page(
            root.source_kind,
            &root.path,
            self.after.as_deref(),
            *remaining,
        )?;
        *remaining = remaining
            .checked_sub(page.visited)
            .ok_or("Session discovery exceeded its page limit.")?;
        candidates.extend(
            std::mem::take(&mut page.candidates)
                .into_iter()
                .filter(|candidate| !self.hinted_ids.remove(candidate.source_id())),
        );
        page.candidates = candidates;
        Ok(page)
    }
}

struct ListingWindow<'a> {
    deadline: tokio::time::Instant,
    now: &'a dyn Fn() -> tokio::time::Instant,
    indexed_only: bool,
    more_roots: bool,
}

impl ListingWindow<'_> {
    fn new(deadline: tokio::time::Instant) -> Self {
        Self {
            deadline,
            now: &tokio::time::Instant::now,
            indexed_only: false,
            more_roots: false,
        }
    }
}

#[derive(Clone)]
struct RecentProjects {
    scope: [u8; 32],
    scan_id: String,
    suggestions: Vec<Suggestion>,
    retry_first_page: bool,
}

impl RecentProjects {
    /// Freeze the recent page's membership for this listing. Historical pages
    /// skip its CWDs so an activity change cannot count a session twice.
    fn page(
        &self,
        store: &Store,
        after: Option<&Cursor>,
    ) -> Result<(Vec<Suggestion>, Option<Cursor>), String> {
        let mut history = store
            .cloud_project_suggestions_page(after, PROJECT_PAGE_SIZE + self.suggestions.len() + 1)
            .map_err(|_| "Could not read cached project metadata.")?;
        let recent: BTreeSet<_> = self
            .suggestions
            .iter()
            .map(|row| (row.environment.as_str(), row.cwd.as_str()))
            .collect();
        history.retain(|row| !recent.contains(&(row.environment.as_str(), row.cwd.as_str())));
        if after.is_none() && !recent.is_empty() {
            // The empty key is the lower bound for the first historical page.
            let next = (!history.is_empty()).then(|| Cursor {
                environment: String::new(),
                cwd: String::new(),
                scan_id: self.scan_id.clone(),
            });
            let suggestions = if self.retry_first_page {
                store
                    .cloud_refresh_project_suggestions(&self.suggestions)
                    .map_err(|_| "Could not refresh recent project counts.")?
            } else {
                self.suggestions.clone()
            };
            return Ok((suggestions, next));
        }
        let next = (history.len() > PROJECT_PAGE_SIZE).then(|| {
            let last = &history[PROJECT_PAGE_SIZE - 1];
            Cursor {
                environment: last.environment.clone(),
                cwd: last.cwd.clone(),
                scan_id: self.scan_id.clone(),
            }
        });
        history.truncate(PROJECT_PAGE_SIZE);
        history.sort_by_key(|row| Reverse(row.activity_epoch));
        Ok((history, next))
    }
}

/// Add the repository policy to the account, destination, and source scope.
fn project_listing_key(
    authority: &ListingAuthority,
    sync_generation: u64,
    after: Option<&Cursor>,
    folders: &[Folder],
    policy_generation: u64,
) -> [u8; 32] {
    let mut digest = Sha256::new();
    digest.update(ListingProgress::key(
        authority,
        sync_generation,
        after,
        folders,
        &[],
    ));
    digest.update(policy_generation.to_le_bytes());
    digest.finalize().into()
}

impl Discovery {
    fn restart() -> Self {
        Self {
            policy_generation: None,
            groups: Vec::new(),
            source_roots: Vec::new(),
            deferred_dirs: Vec::new(),
            next_cursor: None,
            indexed_counts_complete: false,
            partial: true,
            retry_same_page: false,
            scan_advanced: false,
        }
    }
}

/// Only a session CWD can request a category. The policy check does not
/// inspect the path or its ancestors.
fn deferred_session_directory(
    paths: &SessionFolderPaths<'_>,
    ignored_paths: &HashSet<String>,
    granted_dirs: &HashSet<String>,
    environment: &str,
    cwd: &str,
) -> Option<String> {
    let path = Path::new(cwd);
    if environment != "native"
        || !crate::store::cloud_capture::sync::valid_project_path(cwd)
        || SessionFolderPaths::is_hidden(path)
        || paths.is_managed(path)
        || crate::repositories::project_path_is_ignored(ignored_paths, cwd)
    {
        return None;
    }
    use antiburn_local::paths::protected::{ProjectAccessDecision, project_access_decision};
    match project_access_decision(path, granted_dirs) {
        ProjectAccessDecision::DeferredProtected(name) => Some(name),
        _ => None,
    }
}

fn project_listing_sources(
    store: &Store,
    binding: &DestinationBinding,
    known: Vec<SourceSelection>,
) -> Result<(Draft, Vec<SourceSelection>, bool), String> {
    let saved = store
        .cloud_draft(&binding.account_id, &binding.destination_id)
        .map_err(|_| "Could not read saved provider sources.")?
        .map(|raw| serde_json::from_str::<Draft>(&raw))
        .transpose()
        .map_err(|_| "Could not read saved provider sources.")?
        .unwrap_or_default();
    let (roots, partial) = merge_sources(known, &saved.folders)?;
    Ok((saved, roots, partial))
}

/// Find one selectable group without adding it to the full listing or its cache.
fn discover_project_preview(
    store: &Store,
    binding: &DestinationBinding,
    known: Vec<SourceSelection>,
    deadline: tokio::time::Instant,
    current: &dyn Fn() -> bool,
) -> Result<Discovery, String> {
    let (_, roots, _) = project_listing_sources(store, binding, known)?;
    let policy = store
        .repository_policy_snapshot()
        .map_err(|_| "Could not check folder access.")?;
    let session_paths = SessionFolderPaths::new(&policy.granted_dirs);
    let limits = antiburn_cloud_capture::Limits {
        discovery_entries: 256,
        discovery_sessions: 4,
        ..sync::metadata_limits()
    };
    let mut cache = Cache::default();
    let mut lookups = ListingLookups::new(None, [0; 32], deadline).limit_path_deadline(deadline);
    let mut paths_left = 8;
    let mut preview = Discovery {
        policy_generation: Some(policy.generation.to_string()),
        groups: Vec::new(),
        source_roots: Vec::new(),
        deferred_dirs: Vec::new(),
        next_cursor: None,
        indexed_counts_complete: false,
        partial: false,
        retry_same_page: false,
        scan_advanced: false,
    };
    let mut deferred_dirs = BTreeSet::new();
    for row in store
        .cloud_recent_project_suggestions(PROJECT_PAGE_SIZE)
        .map_err(|_| "Could not read recent project metadata.")?
    {
        deferred_dirs.extend(deferred_session_directory(
            &session_paths,
            &policy.ignored_paths,
            &policy.granted_dirs,
            &row.environment,
            &row.cwd,
        ));
    }
    'sources: for root in roots.into_iter().take(2) {
        if !current() {
            break;
        }
        let source = Path::new(&root.path);
        let candidates = match root.source_kind {
            SourceKind::ClaudeJsonl => antiburn_cloud_capture::preview_claude(source, &limits),
            SourceKind::CodexJsonl => {
                super::file_sources::preview_codex(source, &limits, deadline.into_std(), current)
            }
            SourceKind::OpenCodeSqliteV2 => {
                antiburn_cloud_capture::discover_opencode_page(source, None, &limits)
                    .map(|page| page.candidates)
            }
            kind if kind.is_codex_or_pi() => super::file_sources::TreeScan::new(kind, source)
                .and_then(|mut scan| {
                    scan.turn_until(
                        limits.discovery_entries,
                        &limits,
                        Some(deadline.into_std()),
                        current,
                    )
                    .map(|turn| turn.preview)
                }),
            _ => super::file_sources::discover_page(root.source_kind, source, None, &limits)
                .map(|page| page.candidates),
        };
        let Ok(candidates) = candidates else { continue };
        for candidate in candidates {
            if !current() {
                break 'sources;
            }
            let Ok(Some(evidence)) = cache.evidence(
                &binding.account_id,
                &binding.destination_id,
                &root,
                &candidate,
                &limits,
            ) else {
                continue;
            };
            if !evidence.scan_complete() {
                continue;
            }
            let initial = evidence.initial_project_path();
            let paths = evidence.project_paths().iter().map(PathBuf::as_path);
            for path in initial
                .into_iter()
                .chain(paths.filter(|path| Some(*path) != initial))
            {
                if !current() || paths_left == 0 {
                    break 'sources;
                }
                paths_left -= 1;
                let Some(path_str) = path
                    .to_str()
                    .filter(|path| crate::store::cloud_capture::sync::valid_project_path(path))
                else {
                    continue;
                };
                let allowed = |path: &str| {
                    !crate::repositories::project_path_is_ignored(&policy.ignored_paths, path)
                        && session_paths.includes_path(Path::new(path))
                };
                if !allowed(path_str) {
                    deferred_dirs.extend(deferred_session_directory(
                        &session_paths,
                        &policy.ignored_paths,
                        &policy.granted_dirs,
                        "native",
                        path_str,
                    ));
                    continue;
                }
                let mut context = lookups.context("native", path_str);
                if !context.complete
                    || SessionFolderPaths::is_hidden(Path::new(&context.main))
                    || !context.retain_allowed_folders(allowed)
                    || context.folders.is_empty()
                    || context.folders.len() > 512
                    || (Some(path) != initial && context.origin.is_none())
                {
                    continue;
                }
                let mut groups = BTreeMap::new();
                add_suggestion(
                    &mut groups,
                    Suggestion {
                        environment: "native".into(),
                        cwd: path_str.into(),
                        activity_epoch: None,
                        agents: vec![root.source_kind.upload_names().0.into()],
                        session_count: 0,
                    },
                    &context,
                    &[],
                );
                let mut group = groups.into_values().next().expect("one preview group");
                group.capture_session_count = 1;
                group.capture_supported = true;
                // Origin groups use the same first anchor as the full listing.
                let folders = if context.origin.is_some() {
                    std::slice::from_ref(&context.anchor)
                } else {
                    context.folders.as_slice()
                };
                group.projects = folders
                    .iter()
                    .map(|folder| ProjectSelection {
                        source_kind: root.source_kind,
                        source_path: root.path.clone(),
                        project_path: folder.clone(),
                    })
                    .collect();
                preview.groups.push(group);
                preview.source_roots.push(root);
                break 'sources;
            }
        }
    }
    if !store
        .repository_policy_is_current(policy.generation)
        .unwrap_or(false)
    {
        return Ok(Discovery::restart());
    }
    preview.deferred_dirs = deferred_dirs.into_iter().collect();
    Ok(preview)
}

/// Build one discovery page using only the current account's saved provider
/// preferences. Suggestions and source access never create upload consent.
fn discover_projects(
    store: &Store,
    cache: &mut Cache,
    scope: (&ListingAuthority, u64),
    after: Option<&Cursor>,
    known: (Vec<SourceSelection>, bool),
    current: &dyn Fn() -> bool,
    window: ListingWindow<'_>,
) -> Result<Discovery, String> {
    if !current() {
        return Err("Cloud account changed.".into());
    }
    let (authority, sync_generation) = scope;
    let binding = &authority.binding;
    let policy = store
        .repository_policy_snapshot()
        .map_err(|_| "Could not check folder access.")?;
    let paths = SessionFolderPaths::new(&policy.granted_dirs);
    let path_allowed = |environment: &str, path: &str| {
        !crate::repositories::project_path_is_ignored(&policy.ignored_paths, path)
            && paths.includes(environment, path)
    };
    let within_budget = || (window.now)() < window.deadline;
    let scanning = || current() && within_budget();
    let (saved, mut roots, saved_partial) = project_listing_sources(store, binding, known.0)?;
    if window.indexed_only {
        roots.clear();
    }
    let mut indexed_counts_complete = true;
    let listing_scope = project_listing_key(
        authority,
        sync_generation,
        None,
        &saved.folders,
        policy.generation,
    );
    if let Some(after) = after
        && cache
            .listing
            .recent_projects
            .as_ref()
            .is_none_or(|plan| plan.scope != listing_scope || plan.scan_id != after.scan_id)
    {
        return Ok(Discovery::restart());
    }
    let mut recent = match cache.listing.recent_projects.take() {
        Some(recent)
            if recent.scope == listing_scope && (after.is_some() || recent.retry_first_page) =>
        {
            recent
        }
        _ => RecentProjects {
            scope: listing_scope,
            scan_id: NEXT_PROJECT_SCAN_ID
                .fetch_add(1, Ordering::Relaxed)
                .to_string(),
            suggestions: store
                .cloud_recent_project_suggestions(PROJECT_PAGE_SIZE)
                .map_err(|_| "Could not read recent project metadata.")?,
            retry_first_page: false,
        },
    };
    let mut partial = !window.indexed_only && (known.1 || saved_partial);
    let (suggestions, next_cursor) = recent.page(store, after)?;
    // Activity only sets discovery order. Each checkout still needs Git proof.
    let page_cwds = suggestions
        .iter()
        .filter(|suggestion| {
            suggestion.environment == "native" && suggestion.activity_epoch.is_some()
        })
        .map(|suggestion| suggestion.cwd.clone());
    let mut seen = BTreeSet::new();
    let recent_cwds: Arc<[String]> = store
        .cloud_recent_worktree_cwds()
        .unwrap_or_default()
        .into_iter()
        .chain(page_cwds)
        .filter(|path| path_allowed("native", path) && seen.insert(path.clone()))
        .collect();
    if suggestions
        .iter()
        .any(|row| row.agents.iter().any(|agent| agent == "codex"))
    {
        roots.sort_by_key(|root| root.source_kind != SourceKind::CodexJsonl);
    }
    let mut groups = BTreeMap::new();
    let progress_key = project_listing_key(
        authority,
        sync_generation,
        after,
        &saved.folders,
        policy.generation,
    );
    let previous_providers = cache.listing.provider_progress.take().filter(|previous| {
        let available: BTreeSet<_> = roots.iter().collect();
        previous.key == progress_key && previous.roots.iter().all(|root| available.contains(root))
    });
    let mut lookups = ListingLookups::new(
        cache.listing.listing_progress.take(),
        progress_key,
        window.deadline,
    )
    .with_recent_cwds(Arc::clone(&recent_cwds));
    let mut suggested_native_paths = Vec::new();
    let mut deferred_dirs = BTreeSet::new();
    cache.begin_scan();
    for suggestion in suggestions {
        if !current() {
            return Err("Cloud account changed.".into());
        }
        if suggestion.environment == "native" && !path_allowed("native", &suggestion.cwd) {
            deferred_dirs.extend(deferred_session_directory(
                &paths,
                &policy.ignored_paths,
                &policy.granted_dirs,
                &suggestion.environment,
                &suggestion.cwd,
            ));
            continue;
        }
        let mut context = lookups.context(&suggestion.environment, &suggestion.cwd);
        if suggestion.environment == "native"
            && SessionFolderPaths::is_hidden(Path::new(&context.main))
        {
            continue;
        }
        indexed_counts_complete &= !context.inspection_incomplete;
        if suggestion.environment == "native" {
            suggested_native_paths.push(suggestion.cwd.clone());
        }
        if suggestion.environment == "native"
            && !context.retain_allowed_folders(|folder| path_allowed("native", folder))
        {
            continue;
        }
        if suggestion.environment == "native" && !context.complete && !context.inspection_incomplete
        {
            continue;
        }
        add_suggestion(&mut groups, suggestion, &context, &recent_cwds);
    }
    partial |= !indexed_counts_complete;
    let indexed_groups_key: [u8; 32] = Sha256::digest(
        serde_json::to_vec(&(
            indexed_counts_complete,
            groups
                .iter()
                .map(|(key, group)| {
                    let mut paths: Vec<_> = group.folder_paths.iter().collect();
                    paths.sort_unstable();
                    (key, paths, &group.checkout_roots, group.grouping_complete)
                })
                .collect::<Vec<_>>(),
        ))
        .map_err(|_| "Could not check indexed folder groups.")?,
    )
    .into();
    let previous_providers =
        previous_providers.filter(|saved| saved.indexed_groups_key == indexed_groups_key);
    if let Some(previous) = &previous_providers {
        // Pending candidates and cursors use the previous root indices.
        let started: BTreeSet<_> = previous.roots.iter().collect();
        roots.retain(|root| !started.contains(root));
        roots.splice(..0, previous.roots.iter().cloned());
    }
    let cached_opencode_ids = if scanning()
        && roots
            .iter()
            .any(|root| root.source_kind == SourceKind::OpenCodeSqliteV2)
    {
        store
            .cloud_opencode_session_ids(&suggested_native_paths, PROJECT_SCAN_PAGE_CANDIDATES)
            .map_err(|_| "Could not read cached session identities.")?
    } else {
        Vec::new()
    };
    let mut scans = ProjectScans::new(roots.iter().collect());
    let mut qualified = vec![false; roots.len()];
    let mut headers = None;
    let resumed = previous_providers.is_some();
    if let Some(mut saved) = previous_providers {
        headers = saved.headers;
        // Live counts and activity do not invalidate provider work for the same folders.
        for (key, indexed) in groups {
            if let Some(group) = saved.groups.get_mut(&key) {
                group.session_count = indexed.session_count;
                group.activity_epoch = indexed.activity_epoch;
                group.agents = indexed.agents;
            }
        }
        groups = saved.groups;
        qualified[..saved.qualified.len()].copy_from_slice(&saved.qualified);
        deferred_dirs.extend(saved.deferred_dirs);
        partial |= saved.partial;
        scans.first = saved.first;
        scans.pending = saved.pending;
    }
    let mut folder_path_bytes = groups
        .values()
        .flat_map(|group| &group.folder_paths)
        .map(String::len)
        .sum::<usize>();
    let mut project_choices: usize = groups.values().map(|group| group.projects.len()).sum();
    let mut deferred_evidence = false;
    let mut remaining_preview_candidates = 8;
    let mut scan_advanced = false;
    'providers: while scanning() {
        let mut paths_done = 0;
        let mut prior_paths_digest = None;
        let mut prior_matches = BTreeSet::new();
        let (index, candidates, preview) = if let Some(saved) = headers.take() {
            paths_done = saved.paths_done;
            prior_paths_digest = saved.paths_digest;
            prior_matches = saved.matched;
            (saved.root, saved.candidates, saved.preview)
        } else {
            // A bounded page already in flight can finish after the deadline. Never
            // consume a provider cursor for a page we did not read.
            if !within_budget() {
                break;
            }
            let first_before = scans.first;
            let Some((index, listing)) = scans.next(
                current,
                |_| true,
                |_| Ok(Cow::Borrowed(&cached_opencode_ids)),
                Some(window.deadline.into_std()),
            ) else {
                break;
            };
            scan_advanced |= scans.first > first_before;
            let root = &roots[index];
            let (candidates, preview) = match listing {
                Ok(page) => {
                    scan_advanced |= page.visited > 0;
                    partial |= page.partial;
                    qualified[index] = true;
                    (page.candidates, false)
                }
                Err(_) => {
                    partial = true;
                    if !within_budget() {
                        lookups.defer_provider_work();
                        break;
                    }
                    if root.source_kind != SourceKind::ClaudeJsonl
                        || remaining_preview_candidates == 0
                    {
                        continue;
                    }
                    // An oversized history can still suggest a folder. The preview
                    // cannot qualify a source or supply upload selections.
                    let share = remaining_preview_candidates.min(4);
                    remaining_preview_candidates -= share;
                    let limits = antiburn_cloud_capture::Limits {
                        discovery_entries: 256,
                        discovery_sessions: share,
                        ..sync::metadata_limits()
                    };
                    let Ok(candidates) =
                        antiburn_cloud_capture::preview_claude(Path::new(&root.path), &limits)
                    else {
                        continue;
                    };
                    (candidates, true)
                }
            };
            (index, VecDeque::from(candidates), preview)
        };
        let root = &roots[index];
        let mut candidates = candidates;
        while let Some(candidate) = candidates.pop_front() {
            // A saved offset and match set belong only to this candidate.
            let mut offset = std::mem::take(&mut paths_done);
            let saved_digest = prior_paths_digest.take();
            let mut matched = std::mem::take(&mut prior_matches);
            if !current() {
                break 'providers;
            }
            if !within_budget() {
                candidates.push_front(candidate);
                headers = Some(PendingHeaders {
                    preview,
                    root: index,
                    candidates,
                    paths_done: offset,
                    paths_digest: saved_digest,
                    matched,
                });
                lookups.defer_provider_work();
                break 'providers;
            }
            let scan_bytes_before = cache.scan_bytes;
            let evidence = match cache.evidence(
                &binding.account_id,
                &binding.destination_id,
                root,
                &candidate,
                &sync::metadata_limits(),
            ) {
                Ok(Some(evidence)) => {
                    scan_advanced |= cache.scan_bytes > scan_bytes_before;
                    evidence
                }
                Ok(None) => {
                    deferred_evidence = true;
                    candidates.push_front(candidate);
                    headers = Some(PendingHeaders {
                        preview,
                        root: index,
                        candidates,
                        paths_done: offset,
                        paths_digest: saved_digest,
                        matched,
                    });
                    break 'providers;
                }
                Err(_) => {
                    partial = true;
                    continue;
                }
            };
            partial |= !evidence.scan_complete();
            let project_paths = evidence
                .project_paths()
                .iter()
                .map(PathBuf::as_path)
                .filter(|path| !preview || Some(*path) == evidence.initial_project_path());
            let digest = || {
                let mut digest = Sha256::new();
                for path in project_paths.clone() {
                    digest.update(path.as_os_str().as_encoded_bytes());
                    digest.update([0]);
                }
                <[u8; 32]>::from(digest.finalize())
            };
            if saved_digest.is_some_and(|saved| saved != digest()) {
                // The same source can change its recorded paths between turns.
                offset = 0;
            }
            for (offset, path) in project_paths.clone().enumerate().skip(offset) {
                if !current() {
                    break 'providers;
                }
                let Some(project) = path.to_str() else {
                    partial = true;
                    continue;
                };
                if !path_allowed("native", project) {
                    deferred_dirs.extend(deferred_session_directory(
                        &paths,
                        &policy.ignored_paths,
                        &policy.granted_dirs,
                        "native",
                        project,
                    ));
                    continue;
                }
                if !within_budget() {
                    candidates.push_front(candidate.clone());
                    headers = Some(PendingHeaders {
                        preview,
                        root: index,
                        candidates,
                        paths_done: offset,
                        paths_digest: Some(digest()),
                        matched,
                    });
                    lookups.defer_provider_work();
                    break 'providers;
                }
                scan_advanced = true;
                let mut context = lookups.context("native", project);
                if SessionFolderPaths::is_hidden(Path::new(&context.main)) {
                    continue;
                }
                partial |= context.inspection_incomplete;
                if !context.complete && !context.inspection_incomplete {
                    continue;
                }
                if !context.retain_allowed_folders(|folder| path_allowed("native", folder)) {
                    continue;
                }
                let key = context.group_key("native");
                if !groups.contains_key(&key) {
                    if groups.len() >= 256 {
                        partial = true;
                        continue;
                    }
                    let mut added_bytes = context.folders.iter().map(String::len).sum::<usize>();
                    if folder_path_bytes + added_bytes > CACHE_BYTES {
                        if context.origin.is_none() {
                            partial = true;
                            continue;
                        }
                        context.folders.retain(|folder| folder == &context.anchor);
                        added_bytes = context.anchor.len();
                    }
                    folder_path_bytes += added_bytes;
                    add_suggestion(
                        &mut groups,
                        Suggestion {
                            environment: "native".into(),
                            cwd: project.to_owned(),
                            activity_epoch: None,
                            agents: vec![root.source_kind.upload_names().0.into()],
                            session_count: 0,
                        },
                        &context,
                        &recent_cwds,
                    );
                }
                if let Some(group) = groups.get_mut(&key) {
                    if matched.insert(group.id.clone()) {
                        group.capture_session_count += 1;
                    }
                    if preview
                        || !evidence.scan_complete()
                        || !context.complete
                        || !group.grouping_complete
                        || group.folder_paths.is_empty()
                    {
                        continue;
                    }
                    group.capture_supported = true;
                    let (folders, repository) = if context.origin.is_some() {
                        (std::slice::from_ref(&context.anchor), true)
                    } else {
                        (group.folder_paths.as_slice(), false)
                    };
                    let mut added_anchor = false;
                    for folder in folders {
                        if group.projects.iter().any(|project| {
                            project.source_kind == root.source_kind
                                && project.source_path == root.path
                                && (repository || project.project_path == *folder)
                        }) {
                            continue;
                        }
                        if project_choices >= 512 {
                            partial = true;
                            if !repository {
                                group.capture_supported = false;
                            }
                            continue;
                        }
                        let selection = ProjectSelection {
                            source_kind: root.source_kind,
                            source_path: root.path.clone(),
                            project_path: folder.clone(),
                        };
                        if root.source_kind.is_codex_or_pi() {
                            if cache.folder_files.len() >= 512 {
                                cache.folder_files.pop_first();
                            }
                            cache.folder_files.insert(
                                selection.clone(),
                                (
                                    candidate.source_path().to_owned(),
                                    candidate.native_session_id().to_owned(),
                                ),
                            );
                        }
                        group.projects.push(selection);
                        project_choices += 1;
                        added_anchor |= repository;
                    }
                    if added_anchor
                        && !group.include_repository_anchor(&context.anchor, &mut folder_path_bytes)
                    {
                        group.projects.pop();
                        project_choices -= 1;
                        partial = true;
                    }
                    if repository {
                        group.capture_supported = !group.projects.is_empty();
                    }
                    group.projects.sort();
                    group.projects.dedup();
                }
            }
        }
    }
    if !current() {
        return Err("Cloud account changed.".into());
    }
    let expired = !within_budget();
    if expired && scans.has_remaining() {
        lookups.defer_provider_work();
    }
    let provider_incomplete =
        headers.is_some() || !scans.pending.is_empty() || scans.first < roots.len();
    let provider_retry = provider_incomplete
        && (deferred_evidence || scans.remaining == 0 || (expired && (scan_advanced || resumed)));
    if !store
        .repository_policy_is_current(policy.generation)
        .unwrap_or(false)
    {
        // Earlier pages can also contain paths that the new policy excludes.
        cache.listing.provider_progress = None;
        cache.listing.listing_progress = None;
        return Ok(Discovery::restart());
    }
    if provider_retry || window.more_roots {
        lookups.defer_provider_work();
        cache.listing.provider_progress = Some(ProviderProgress {
            headers,
            key: progress_key,
            roots: roots.clone(),
            indexed_groups_key,
            first: scans.first,
            pending: scans.pending,
            groups: groups.clone(),
            qualified: qualified.clone(),
            deferred_dirs: deferred_dirs.clone(),
            partial,
        });
    }
    partial |= provider_incomplete || expired;
    let (progress, retry_same_page) = lookups.finish();
    cache.listing.listing_progress = progress;
    recent.retry_first_page =
        window.indexed_only || (after.is_none() && (provider_retry || retry_same_page));
    cache.listing.recent_projects = Some(recent);
    let mut groups: Vec<_> = groups.into_values().collect();
    groups.sort_by_key(|group| Reverse(group.activity_epoch));
    for group in &mut groups {
        if group.repository_wide == Some(true) {
            rank_worktrees(&mut group.folder_paths, &recent_cwds);
        }
    }
    Ok(Discovery {
        policy_generation: Some(policy.generation.to_string()),
        groups,
        source_roots: roots
            .into_iter()
            .zip(qualified)
            .filter_map(|(root, qualified)| qualified.then_some(root))
            .collect(),
        deferred_dirs: deferred_dirs.into_iter().collect(),
        next_cursor,
        indexed_counts_complete,
        partial: partial || deferred_evidence,
        retry_same_page: provider_retry || retry_same_page,
        scan_advanced: (provider_retry && scan_advanced) || retry_same_page,
    })
}

struct RootInventory {
    claude: ClaudeSourceRoots,
    cursor: super::file_sources::CursorRoots,
    started: bool,
}

struct ScopedRootInventory {
    authority: ListingAuthority,
    sync_generation: u64,
    policy_generation: u64,
    inventory: RootInventory,
}

/// Start full listings with the standard Pi and Codex roots. Later turns page
/// through Claude and Cursor. The preview checks both in its own short budget
/// and leaves the full listing's inventory and progress untouched.
#[allow(clippy::too_many_arguments)]
fn list_project_roots_and_groups(
    store: &Store,
    cache: &mut Cache,
    authority: &ListingAuthority,
    sync_generation: u64,
    after: Option<&Cursor>,
    preview: bool,
    home: Option<&Path>,
    opencode: impl IntoIterator<Item = PathBuf>,
    current: &dyn Fn() -> bool,
) -> Result<Discovery, String> {
    if let Some(after) = after
        && cache
            .listing
            .recent_projects
            .as_ref()
            .is_none_or(|recent| recent.scan_id != after.scan_id)
    {
        return Ok(Discovery::restart());
    }
    let preview_deadline = tokio::time::Instant::now() + PROJECT_PREVIEW_BUDGET;
    let preview_current = || current() && tokio::time::Instant::now() < preview_deadline;
    let current: &dyn Fn() -> bool = if preview { &preview_current } else { current };
    let policy_generation = store
        .repository_policy_snapshot()
        .map_err(|_| "Could not check folder access.")?
        .generation;
    let continue_listing = after.is_some()
        || cache
            .listing
            .recent_projects
            .as_ref()
            .is_some_and(|recent| recent.retry_first_page);
    let mut inventory = (!preview)
        .then(|| cache.listing.root_scan.take())
        .flatten()
        .filter(|saved| {
            continue_listing
                && saved
                    .authority
                    .matches(&authority.binding, authority.generation, now())
                && saved.sync_generation == sync_generation
                && saved.policy_generation == policy_generation
        })
        .map(|saved| saved.inventory)
        .unwrap_or_else(|| RootInventory {
            claude: ClaudeSourceRoots::default(),
            cursor: super::file_sources::CursorRoots::new(home),
            started: false,
        });
    if !preview
        && !cache.alias_scope.as_ref().is_some_and(|(previous, sync)| {
            previous.matches(&authority.binding, authority.generation, now())
                && *sync == sync_generation
        })
    {
        cache.claude_aliases.clear();
        cache.alias_scope = Some((authority.clone(), sync_generation));
    }
    let mut advanced = !inventory.started;
    let resume_provider = inventory.started
        && cache
            .listing
            .provider_progress
            .as_ref()
            .is_some_and(ProviderProgress::has_pending_work);
    if preview || (inventory.started && !resume_provider) {
        // Leave part of the preview budget for checking candidate folders.
        let slice_budget = if preview {
            PROJECT_PREVIEW_BUDGET / 4
        } else {
            PROJECT_LISTING_BUDGET / 8
        };
        let cursor_deadline = tokio::time::Instant::now() + slice_budget;
        advanced |= inventory
            .cursor
            .advance(&|| current() && tokio::time::Instant::now() < cursor_deadline);
        let previous = inventory.claude.after.clone();
        if !inventory.claude.complete && current() {
            let deadline = tokio::time::Instant::now() + slice_budget;
            inventory.claude.advance(store, &|| {
                current() && tokio::time::Instant::now() < deadline
            })?;
            if !preview && inventory.claude.complete {
                cache.claude_aliases = std::mem::take(&mut inventory.claude.aliases);
            }
            advanced |= previous != inventory.claude.after;
        }
    }
    inventory.started = true;
    let (mut known, _) = known_database_sources(&inventory.claude, opencode, current);
    known.extend(
        home.into_iter()
            .flat_map(super::file_sources::standard_roots),
    );
    known.extend(inventory.cursor.roots.iter().cloned());
    if preview {
        return discover_project_preview(
            store,
            &authority.binding,
            known,
            preview_deadline,
            current,
        );
    }
    let deadline = tokio::time::Instant::now() + PROJECT_LISTING_BUDGET;
    let more_roots = !inventory.claude.complete || !inventory.cursor.complete();
    let mut page = discover_projects(
        store,
        cache,
        (authority, sync_generation),
        after,
        (known, inventory.cursor.partial),
        current,
        ListingWindow {
            more_roots,
            ..ListingWindow::new(deadline)
        },
    )?;
    if page.policy_generation.is_none() {
        return Ok(page);
    }
    if !store
        .repository_policy_is_current(policy_generation)
        .unwrap_or(false)
    {
        cache.listing = ListingState::default();
        return Ok(Discovery::restart());
    }
    if more_roots {
        let provider_finished = cache
            .listing
            .provider_progress
            .as_ref()
            .is_none_or(|progress| !progress.has_pending_work());
        let continue_roots = advanced || (resume_provider && provider_finished);
        page.partial = true;
        page.retry_same_page |= continue_roots;
        page.scan_advanced |= continue_roots;
    }
    if after.is_none()
        && let Some(recent) = cache.listing.recent_projects.as_mut()
    {
        recent.retry_first_page = page.retry_same_page;
    }
    if page.retry_same_page || page.next_cursor.is_some() {
        cache.listing.root_scan = Some(ScopedRootInventory {
            authority: authority.clone(),
            sync_generation,
            policy_generation,
            inventory,
        });
    }
    if !page.retry_same_page {
        cache.listing.provider_progress = None;
    }
    Ok(page)
}

/// Page cached suggestions without saving initial ON rows or changing consent.
/// Only native exporter evidence can qualify a folder for capture.
#[tauri::command]
pub(crate) async fn cloud_project_groups(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    binding: DestinationBinding,
    after: Option<Cursor>,
    preview: Option<bool>,
    indexed_only: Option<bool>,
) -> Result<Discovery, String> {
    let controller = app.state::<Controller>();
    let work = controller.project_listing.clone();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let sync_generation = controller.sync.generation.load(Ordering::Acquire);
    let later_page = after.is_some();
    let window_label = window.label().to_owned();
    let onboarding = window_label == "onboarding";
    let indexed_only = onboarding && indexed_only == Some(true);
    let preview = preview == Some(true) && !later_page;
    let page_kind = if preview {
        "preview"
    } else if later_page {
        "next"
    } else {
        "first"
    };
    macro_rules! log_page {
        ($($fields:tt)*) => {
            if onboarding {
                tracing::info!($($fields)*);
            } else {
                tracing::debug!($($fields)*);
            }
        };
    }
    let queued_at = Instant::now();
    log_page!(page_kind, "Cloud folder page queued");
    let read_page = move || {
        let controller = app.state::<Controller>();
        let authority = controller
            .project_listing_authority
            .lock()
            .map_err(|_| "Cloud is unavailable.")?
            .clone()
            .filter(|authority| authority.matches(&binding, generation, now()))
            .ok_or("Cloud account changed.")?;
        let account_current = || {
            controller.account_generation.load(Ordering::Acquire) == generation
                && authority.expires_at > now()
        };
        let scope_current =
            || controller.sync.generation.load(Ordering::Acquire) == sync_generation;
        let current = || account_current() && scope_current();
        if !account_current() {
            return Err("Cloud account changed.".into());
        }
        if !scope_current() {
            return Err("Cloud folder settings changed.".into());
        }
        if !controller.setup_ready.load(Ordering::Acquire) {
            return Err("Cloud folder settings are unavailable.".into());
        }
        let store = app
            .state::<Store>()
            .open_reader(Duration::from_millis(100))
            .map_err(|_| "Could not read cached folder metadata.")?;
        let mut cache = controller
            .project_listing_cache
            .lock()
            .map_err(|_| "Project discovery is unavailable.")?;
        let discovery = cache.with_listing_reader(&window_label, |cache| {
            if !indexed_only {
                return list_project_roots_and_groups(
                    &store,
                    cache,
                    &authority,
                    sync_generation,
                    after.as_ref(),
                    preview,
                    antiburn_local::discovery::home_dir().as_deref(),
                    antiburn_local::discovery::agents::opencode::native_database_paths(),
                    &current,
                );
            }
            cache.with_indexed_listing(|cache| {
                discover_projects(
                    &store,
                    cache,
                    (&authority, sync_generation),
                    after.as_ref(),
                    (Vec::new(), false),
                    &current,
                    ListingWindow {
                        indexed_only: true,
                        ..ListingWindow::new(tokio::time::Instant::now() + PROJECT_LISTING_BUDGET)
                    },
                )
            })
        })?;
        let active = controller
            .project_listing_authority
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        if !account_current()
            || !active
                .as_ref()
                .is_some_and(|authority| authority.matches(&binding, generation, now()))
        {
            return Err("Cloud account changed.".into());
        }
        if !scope_current() {
            return Err("Cloud folder settings changed.".into());
        }
        let mut discovery = discovery;
        if onboarding && !indexed_only {
            let mut locations = controller
                .onboarding_locations
                .lock()
                .map_err(|_| "Project discovery is unavailable.")?;
            let same_scope = locations.as_ref().is_some_and(|listing| {
                listing.authority.matches(&binding, generation, now())
                    && listing.sync_generation == sync_generation
            });
            if !later_page || !same_scope {
                *locations = Some(OnboardingLocations {
                    authority,
                    sync_generation,
                    folders: BTreeMap::new(),
                });
            }
            if let Some(listing) = locations.as_mut() {
                for group in &mut discovery.groups {
                    if !group.capture_supported
                        || group.environment != "native"
                        || group.path.len() > 4096
                    {
                        continue;
                    }
                    if listing.folders.len() < REQUEST_CONTEXT_ENTRIES {
                        listing
                            .folders
                            .entry(group.id.clone())
                            .or_insert_with(|| group.path.clone());
                    }
                    group.can_open = listing.folders.contains_key(&group.id);
                }
            }
        }
        Ok(discovery)
    };
    let started_at = Arc::new(OnceLock::new());
    let work_start = Arc::clone(&started_at);
    let run_page = move || {
        let started_at = Instant::now();
        let _ = work_start.set(started_at);
        log_page!(
            page_kind,
            queue_ms = started_at.duration_since(queued_at).as_millis() as u64,
            "Cloud folder page work started"
        );
        read_page()
    };
    let result = work.run(run_page).await;
    let elapsed_ms = queued_at.elapsed().as_millis() as u64;
    let work_ms = started_at
        .get()
        .map(|start| start.elapsed().as_millis() as u64);
    match &result {
        Ok(page) => log_page!(
            page_kind,
            elapsed_ms,
            work_ms = ?work_ms,
            groups = page.groups.len(),
            source_roots = page.source_roots.len(),
            deferred_dirs = page.deferred_dirs.len(),
            partial = page.partial,
            retry_same_page = page.retry_same_page,
            scan_advanced = page.scan_advanced,
            has_next_page = page.next_cursor.is_some(),
            restart_required = page.policy_generation.is_none(),
            "Cloud folder page returned"
        ),
        Err(_) => log_page!(
            page_kind,
            elapsed_ms,
            work_ms = ?work_ms,
            "Cloud folder page failed"
        ),
    }
    result
}

#[cfg(all(test, unix))]
#[path = "tests/projects_integration_tests.rs"]
pub(super) mod tests;

/// Open a folder from the current onboarding listing.
#[tauri::command]
pub(crate) async fn cloud_open_project_folder(
    window: tauri::WebviewWindow,
    binding: DestinationBinding,
    group_id: String,
) -> Result<(), String> {
    if window.label() != "onboarding" {
        return Err("This folder can only be opened from onboarding.".into());
    }
    let app = window.app_handle().clone();
    let controller = app.state::<Controller>();
    let work = controller.reads.clone();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let sync_generation = controller.sync.generation.load(Ordering::Acquire);
    work.run(move || {
        let controller = app.state::<Controller>();
        let current = || {
            controller.account_generation.load(Ordering::Acquire) == generation
                && controller.sync.generation.load(Ordering::Acquire) == sync_generation
        };
        let check_account = || -> Result<(), String> {
            let active = controller
                .project_listing_authority
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            if !active
                .as_ref()
                .is_some_and(|authority| authority.matches(&binding, generation, now()))
            {
                return Err("Cloud account changed.".into());
            }
            Ok(())
        };
        check_account()?;
        let path = controller
            .onboarding_locations
            .lock()
            .map_err(|_| "Project discovery is unavailable.")?
            .as_ref()
            .filter(|listing| {
                listing.authority.matches(&binding, generation, now())
                    && listing.sync_generation == sync_generation
            })
            .and_then(|listing| listing.folders.get(&group_id))
            .cloned()
            .ok_or("The folder is no longer available.")?;
        let folder = crate::commands::authorized_project_directory(&app.state::<Store>(), &path)?;
        crate::commands::reject_remote_cache_path(&app, &folder)?;
        if !current() {
            return Err("Cloud folder settings changed.".into());
        }
        check_account()?;
        let folder = folder
            .to_str()
            .ok_or("The folder path is not valid Unicode.")?;
        app.opener()
            .open_path(folder, None::<&str>)
            .map_err(|_| "Couldn’t open the folder.".into())
    })
    .await
}
