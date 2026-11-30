//! Recorded project suggestions and current local repository grouping.
//! Grouping does not prove historical ownership or permit upload. Desktop capture
//! must obtain fresh recorded-CWD admission under separate saved consent.

use super::{
    Controller, DestinationBinding, Draft, Folder, auth::Session, ensure_cloud_setup, now, sync,
    work::Priority,
};
use crate::store::{
    Store,
    cloud_capture::{
        SourceKind, SourceSelection,
        projects::{Cursor, Suggestion},
        sync::{MAX_SYNC_PROJECT_BINDINGS, ProjectSelection},
    },
};
use antiburn_local::paths::protected;
use serde::{Deserialize, Serialize};
use std::time::{Duration, Instant};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::atomic::Ordering,
};
use tauri::Manager;
use tauri_plugin_opener::OpenerExt;

const CACHE_BYTES: usize = 4 * 1024 * 1024;
const PROJECT_PAGE: usize = 32;
const RECORDED_CWD_LIMIT: usize = 512;
const PROVIDER_ROOT_LIMIT: usize = 512;
const REVIEW_WITNESS_LIMIT: usize = 2048;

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
    contexts: BTreeMap<(String, String), (Instant, Context)>,
    bytes: usize,
    scan_bytes: u64,
    context_bytes: usize,
    repositories: Option<RepositoryCache>,
    context_policy_generation: Option<u64>,
    listings: BTreeMap<(&'static str, bool), Listing>,
    listing_revision: u64,
}

impl Cache {
    pub(super) fn begin_scan(&mut self) {
        self.scan_bytes = 0;
    }

    pub(super) fn evidence(
        &mut self,
        account: &str,
        destination: &str,
        root: &SourceSelection,
        candidate: &antiburn_cloud_capture::Candidate,
        limits: &antiburn_cloud_capture::Limits,
    ) -> Result<Option<antiburn_cloud_capture::ProjectEvidence>, String> {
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
        if candidate.source_kind() == antiburn_cloud_capture::CaptureSourceKind::ClaudeJsonl {
            let bytes = std::fs::symlink_metadata(candidate.source_path())
                .map_err(|_| "Session source metadata is unavailable.")?
                .len();
            if self.scan_bytes >= 64 * 1024 * 1024 {
                return Ok(None);
            }
            self.scan_bytes = self
                .scan_bytes
                .saturating_add(bytes.min(limits.source_bytes));
        }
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

    fn use_context_policy(&mut self, generation: u64) {
        if self
            .context_policy_generation
            .is_some_and(|old| old != generation)
        {
            self.contexts.clear();
            self.context_bytes = 0;
        }
        self.context_policy_generation = Some(generation);
    }

    fn context(&mut self, environment: &str, cwd: &str, paths: &ProjectPaths<'_>) -> Context {
        let key = (environment.to_owned(), cwd.to_owned());
        if let Some((observed, context)) = self.contexts.get(&key)
            && observed.elapsed() < Duration::from_secs(60)
        {
            return context.clone();
        }
        let value = context(
            environment,
            cwd,
            paths.grants,
            self.repositories.as_mut(),
            |path| paths.includes_path(path),
        );
        let bytes = value.main.len()
            + value.folders.iter().map(String::len).sum::<usize>()
            + value.folders.len() * std::mem::size_of::<String>()
            + value.remote.as_ref().map_or(0, |remote| remote.key.len())
            + key.0.len()
            + key.1.len()
            + 128;
        if self.contexts.len() >= RECORDED_CWD_LIMIT * 2 || self.context_bytes + bytes > CACHE_BYTES
        {
            self.contexts.clear();
            self.context_bytes = 0;
        }
        self.context_bytes += bytes;
        self.contexts.insert(key, (Instant::now(), value.clone()));
        value
    }
}

/// Opaque, single-use position in the local discovery listing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct ProjectCursor {
    revision: u64,
}

#[derive(Default)]
struct SourcePosition {
    root: usize,
    after: Option<String>,
}

#[derive(Clone)]
struct ReviewWitness {
    key: String,
    session: String,
    agent: Option<String>,
    cwd: String,
}

type ReviewWitnesses = BTreeMap<(String, SourceSelection), ReviewWitness>;

/// Per-surface discovery and exact native evidence for the current account.
struct Listing {
    account: String,
    destination: String,
    revision: Option<ProjectCursor>,
    folder_policy_generation: u64,
    selectable_only: bool,
    awaiting_inventory: bool,
    roots: Vec<SourceSelection>,
    position: SourcePosition,
    queued: VecDeque<Group>,
    folder_locations: BTreeMap<String, String>,
    witnesses: ReviewWitnesses,
    members: BTreeSet<(SourceSelection, String)>,
    partial: bool,
}

impl Listing {
    fn matches(&self, binding: &DestinationBinding) -> bool {
        self.account == binding.account_id && self.destination == binding.destination_id
    }
}

/// One project and its currently verified local worktree folders. Initial
/// selected state belongs to the renderer and is not stored by discovery.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Group {
    id: String,
    environment: String,
    path: String,
    label: String,
    folder_paths: Vec<String>,
    worktree_count: u32,
    clone_count: u32,
    is_repository: bool,
    legacy_group_ids: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    github_organization: Option<String>,
    agents: Vec<String>,
    session_count: u64,
    capture_session_count: u32,
    capture_supported: bool,
    can_open: bool,
    grouping_complete: bool,
    projects: Vec<ProjectSelection>,
    #[serde(skip)]
    checkout_roots: BTreeSet<String>,
}

/// A bounded page over all retained project suggestions plus qualified native
/// source choices. An incomplete native listing never becomes upload consent.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Discovery {
    groups: Vec<Group>,
    source_roots: Vec<SourceSelection>,
    next_cursor: Option<ProjectCursor>,
    replace_groups: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    preview: bool,
    /// An inspection failed or exceeded a supported source/selection bound.
    /// Normal provider pages and per-request scan budgets do not set this flag.
    partial: bool,
}

#[derive(Clone)]
struct Context {
    main: String,
    folders: Vec<String>,
    complete: bool,
    is_repository: bool,
    remote: Option<RepositoryOrigin>,
}

#[derive(Default)]
struct RepositoryCache {
    common_dirs: BTreeMap<PathBuf, PathBuf>,
    common_dir_bytes: usize,
    #[cfg(test)]
    common_dir_reads: usize,
    entries: BTreeMap<String, Option<RepositoryMetadata>>,
    bytes: usize,
}

#[derive(Clone)]
struct RepositoryMetadata {
    roots: Vec<PathBuf>,
    complete: bool,
    remote: Option<RepositoryOrigin>,
}

impl RepositoryMetadata {
    fn bytes(&self) -> usize {
        self.roots
            .iter()
            .map(|root| root.as_os_str().len() + size_of::<PathBuf>())
            .sum::<usize>()
            + self.remote.as_ref().map_or(0, |remote| {
                remote.key.len() + remote.github_organization.as_ref().map_or(0, String::len)
            })
    }
}

impl RepositoryCache {
    async fn common_dir(cache: Option<&mut Self>, checkout: &Path) -> Option<PathBuf> {
        use antiburn_local::platform::git;
        let Some(cache) = cache else {
            return git::git_common_dir_at(checkout).await.ok().flatten();
        };
        if let Some(common_dir) = cache.common_dirs.get(checkout) {
            return Some(common_dir.clone());
        }
        #[cfg(test)]
        {
            cache.common_dir_reads += 1;
        }
        let common_dir = git::git_common_dir_at(checkout).await.ok().flatten()?;
        let bytes = checkout.as_os_str().len() + common_dir.as_os_str().len() + 128;
        if cache.common_dirs.len() < RECORDED_CWD_LIMIT
            && bytes <= (CACHE_BYTES / 4).saturating_sub(cache.common_dir_bytes)
            && bytes <= CACHE_BYTES.saturating_sub(cache.bytes + cache.common_dir_bytes)
        {
            cache
                .common_dirs
                .insert(checkout.to_owned(), common_dir.clone());
            cache.common_dir_bytes += bytes;
        }
        Some(common_dir)
    }

    /// Share Git results within one inventory pass. Check member access for each context.
    async fn read(cache: Option<&mut Self>, main: &str) -> Option<RepositoryMetadata> {
        if let Some(metadata) = cache.as_ref().and_then(|cache| cache.entries.get(main)) {
            return metadata.clone();
        }
        use antiburn_local::platform::git;
        let path = Path::new(main);
        let metadata = if let Ok(roots) = git::registered_worktree_paths_at(path).await {
            let origin = git::unique_origin_url_at(path).await;
            Some(RepositoryMetadata {
                complete: roots.len() <= 100 && origin.is_ok(),
                roots: roots.into_iter().take(100).collect(),
                remote: origin.ok().flatten().as_deref().and_then(repository_origin),
            })
        } else {
            None
        };
        let bytes = main.len() + 128 + metadata.as_ref().map_or(0, RepositoryMetadata::bytes);
        if let Some(cache) = cache
            && cache.entries.len() < RECORDED_CWD_LIMIT
            && bytes <= CACHE_BYTES.saturating_sub(cache.bytes + cache.common_dir_bytes)
        {
            cache.entries.insert(main.to_owned(), metadata.clone());
            cache.bytes += bytes;
        }
        metadata
    }
}

#[derive(Clone)]
struct RepositoryOrigin {
    key: String,
    github_organization: Option<String>,
}

/// Normalize an unambiguous remote without retaining credentials or transport
/// aliases. Only GitHub paths are case-insensitive.
fn repository_origin(value: &str) -> Option<RepositoryOrigin> {
    if value.len() > 4096
        || value.contains(['%', '\\'])
        || value
            .bytes()
            .any(|byte| byte.is_ascii_whitespace() || byte.is_ascii_control())
        || value.split('/').any(|part| matches!(part, "." | ".."))
    {
        return None;
    }
    let (host, path) = if value.contains("://") {
        let url = url::Url::parse(value).ok()?;
        if url.query().is_some()
            || url.fragment().is_some()
            || url.password().is_some()
            || url
                .port()
                .is_some_and(|port| url.scheme() != "ssh" || port != 22)
            || !matches!(
                (url.scheme(), url.username()),
                ("https", "") | ("ssh", "git" | "")
            )
        {
            return None;
        }
        (
            url.host_str()?.to_ascii_lowercase(),
            url.path().strip_prefix('/')?.to_owned(),
        )
    } else {
        let (host, path) = value.strip_prefix("git@")?.split_once(':')?;
        (host.to_ascii_lowercase(), path.to_owned())
    };
    if host.is_empty()
        || !host
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.'))
    {
        return None;
    }
    let path = path.trim_end_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let segments = path.split('/').collect::<Vec<_>>();
    if !(2..=16).contains(&segments.len())
        || segments.iter().any(|part| {
            part.is_empty()
                || matches!(*part, "." | "..")
                || !part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
        })
    {
        return None;
    }
    let (path, github_organization) = if host == "github.com" {
        if segments.len() != 2 {
            return None;
        }
        (
            path.to_ascii_lowercase(),
            Some(super::auth::github_organization_slug(segments[0])?),
        )
    } else {
        (path.to_owned(), None)
    };
    Some(RepositoryOrigin {
        key: format!("{host}/{path}"),
        github_organization,
    })
}

/// Use a stable repository ID for independent clones and the existing local
/// path ID when no unambiguous remote is available.
fn context_group_id(environment: &str, context: &Context) -> String {
    match &context.remote {
        Some(remote) => group_id("native-git-origin", &remote.key),
        None => group_id(environment, &context.main),
    }
}

/// Use current local Git context only. Foreign environment paths are never
/// probed through the local filesystem, even when their strings match.
fn context(
    environment: &str,
    cwd: &str,
    grants: &HashSet<String>,
    mut repositories: Option<&mut RepositoryCache>,
    can_resolve: impl Fn(&Path) -> bool + Sync,
) -> Context {
    let fallback = || Context {
        main: cwd.into(),
        folders: Vec::new(),
        complete: false,
        is_repository: false,
        remote: None,
    };
    if environment != "native" || !crate::store::cloud_capture::sync::valid_project_path(cwd) {
        return fallback();
    }
    let path = Path::new(cwd);
    if !can_resolve(path)
        || !protected::git_project_access(path, grants).is_allowed()
        || !path.is_dir()
        || path.canonicalize().ok().as_deref() != Some(path)
    {
        return fallback();
    }
    let ungrouped = || Context {
        main: cwd.into(),
        folders: vec![cwd.into()],
        complete: false,
        is_repository: false,
        remote: None,
    };
    use antiburn_local::platform::git;
    tauri::async_runtime::block_on(async {
        match git::repo_root_if_any_at(path).await {
            Ok(Some(repo)) => {
                let Some(main) = git::canonical_main_repo_root_with_lookup(
                    &repo,
                    &|path| {
                        can_resolve(path)
                            && protected::git_project_access(path, grants).is_allowed()
                    },
                    async || RepositoryCache::common_dir(repositories.as_deref_mut(), &repo).await,
                )
                .await
                else {
                    return ungrouped();
                };
                let Some(main) = main.to_str().map(str::to_owned) else {
                    return ungrouped();
                };
                let Some(RepositoryMetadata {
                    roots,
                    mut complete,
                    remote,
                }) = RepositoryCache::read(repositories, &main).await
                else {
                    return ungrouped();
                };
                let mut folders: Vec<String> = roots
                    .into_iter()
                    .filter(|path| {
                        can_resolve(path)
                            && protected::project_path_access(path, grants).is_allowed()
                            && path.is_dir()
                            && path.canonicalize().ok().as_ref() == Some(path)
                    })
                    .filter_map(|path| path.into_os_string().into_string().ok())
                    .collect();
                if folders.iter().map(String::len).sum::<usize>() > 64 * 1024 {
                    folders.clear();
                    complete = false;
                }
                Context {
                    main,
                    folders,
                    complete,
                    is_repository: true,
                    remote,
                }
            }
            Ok(None) => Context {
                main: cwd.into(),
                folders: vec![cwd.into()],
                complete: true,
                is_repository: false,
                remote: None,
            },
            Err(_) => ungrouped(),
        }
    })
}

/// Derive provider roots from existing local metadata and the provider adapter.
/// This does not enumerate a second copy of provider directory layouts.
fn known_sources(
    store: &Store,
    opencode_databases: impl IntoIterator<Item = PathBuf>,
) -> Result<(Vec<SourceSelection>, bool), String> {
    let mut roots = BTreeSet::new();
    let mut after = String::new();
    let mut partial = false;
    loop {
        let paths = store
            .cloud_claude_source_paths_page(&after, 512)
            .map_err(|_| "Could not read cached session source metadata.")?;
        if paths.is_empty() {
            break;
        }
        after = paths.last().cloned().unwrap_or_default();
        for path in paths {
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
            let Some(root) = root.filter(|root| root.is_dir()) else {
                continue;
            };
            if let Some(path) = root
                .canonicalize()
                .ok()
                .and_then(|path| path.to_str().map(str::to_owned))
            {
                roots.insert(SourceSelection {
                    source_kind: SourceKind::ClaudeJsonl,
                    path,
                });
            }
            if roots.len() > PROVIDER_ROOT_LIMIT {
                partial = true;
                break;
            }
        }
        if partial {
            break;
        }
    }
    for path in opencode_databases {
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
    if roots.len() > PROVIDER_ROOT_LIMIT {
        partial = true;
    }
    Ok((
        roots.into_iter().take(PROVIDER_ROOT_LIMIT).collect(),
        partial,
    ))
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
    let canonical = |kind, value: &str| {
        let path = Path::new(value);
        if value.is_empty()
            || value.len() > 4096
            || value.chars().any(char::is_control)
            || !path.is_absolute()
        {
            return None;
        }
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
        if let Some(source) = canonical(source.source_kind, &source.path) {
            if !excluded.contains(&source) && !selected.contains(&source) {
                defaults.insert(source);
            }
        } else {
            partial = true;
        }
    }
    partial |= selected.len() + defaults.len() > PROVIDER_ROOT_LIMIT;
    // Header-based file sources get a chance before large Claude transcripts.
    // Explicit provider preferences still come first.
    let mut defaults = defaults.into_iter().collect::<Vec<_>>();
    defaults.sort_by_key(|source| !source.source_kind.is_codex_or_pi());
    Ok((
        selected
            .into_iter()
            .chain(defaults)
            .take(PROVIDER_ROOT_LIMIT)
            .collect(),
        partial,
    ))
}

pub(super) fn group_id(environment: &str, path: &str) -> String {
    use base64::Engine as _;
    use sha2::{Digest, Sha256};
    let bytes = serde_json::to_vec(&(environment, path)).expect("string tuple serialization");
    base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(Sha256::digest(bytes))
}

/// Confirm the selected folders against current source choices and group evidence.
/// Return the allowed roots so a caller can check bindings held after source changes.
pub(super) fn confirm_project_choices(
    store: &Store,
    cache: &mut Cache,
    binding: &DestinationBinding,
    choices: &BTreeMap<String, bool>,
    projects: &BTreeSet<ProjectSelection>,
    retained: &[ProjectSelection],
    current: &dyn Fn() -> bool,
) -> Result<Vec<SourceSelection>, String> {
    let saved = store
        .cloud_draft(&binding.account_id, &binding.destination_id)
        .map_err(|_| "Could not read saved provider sources.")?
        .map(|raw| serde_json::from_str::<Draft>(&raw))
        .transpose()
        .map_err(|_| "Could not read saved provider sources.")?
        .unwrap_or_default();
    let (mut known, _) = known_sources(
        store,
        antiburn_local::discovery::agents::opencode::native_database_paths(),
    )?;
    known.extend(super::file_sources::roots());
    let (roots, _) = merge_sources(known, &saved.folders)?;
    // Refresh Git identity and membership for approval. Cached transcript
    // evidence still needs the current observation stamp.
    cache.contexts.clear();
    cache.context_bytes = 0;
    let policy = store
        .repository_policy_snapshot()
        .map_err(|_| "Could not check folder access.")?;
    let paths = ProjectPaths::new(&policy.granted_dirs);
    cache.use_context_policy(policy.generation);
    let (mut groups, _, inventory_partial) = index_project_groups(store, cache, &paths, current)?;
    let mut witnesses = BTreeMap::new();
    let mut members = BTreeSet::new();
    for listing in cache
        .listings
        .values()
        .filter(|listing| listing.matches(binding))
    {
        witnesses.extend(
            listing
                .witnesses
                .iter()
                .filter(|(key, _)| roots.contains(&key.1))
                .map(|(key, witness)| (key.clone(), witness.clone())),
        );
        members.extend(
            listing
                .members
                .iter()
                .filter(|(root, _)| roots.contains(root))
                .cloned(),
        );
    }
    for (root, path) in &members {
        if paths.includes("native", path) {
            record_evidence_path(cache, &mut groups, root, path, &paths);
        }
    }
    cache.begin_scan();
    let mut expected = BTreeSet::new();
    let changed =
        "The project folders or session sources changed. Reload projects and confirm again.";
    for mut group in groups
        .into_values()
        .filter(|group| choices.get(&group.id) == Some(&true))
    {
        finalize_members(&mut group, &paths, inventory_partial);
        if !group.grouping_complete {
            continue;
        }
        for root in &roots {
            let Some(witness) = witnesses.get(&(group.id.clone(), root.clone())) else {
                continue;
            };
            if !projects.iter().any(|project| {
                project.source_kind == root.source_kind
                    && project.source_path == root.path
                    && group.folder_paths.contains(&project.project_path)
            }) {
                continue;
            }
            if !current() {
                return Err("Cloud account changed.".into());
            }
            let candidate = reopen_review_witness(root, witness).map_err(|_| changed)?;
            let evidence = cache
                .evidence(
                    &binding.account_id,
                    &binding.destination_id,
                    root,
                    &candidate,
                    &sync::metadata_limits(),
                )?
                .ok_or(changed)?;
            if !evidence.scan_complete()
                || !evidence
                    .project_paths()
                    .iter()
                    .any(|path| path == Path::new(&witness.cwd))
                || context_group_id("native", &cache.context("native", &witness.cwd, &paths))
                    != group.id
            {
                return Err(changed.into());
            }
            let scoped: BTreeSet<_> = group
                .folder_paths
                .iter()
                .map(|path| ProjectSelection {
                    source_kind: root.source_kind,
                    source_path: root.path.clone(),
                    project_path: path.clone(),
                })
                .collect();
            if !scoped.is_subset(projects)
                && !projects
                    .iter()
                    .filter(|p| scoped.contains(p))
                    .all(|p| retained.contains(p))
            {
                return Err(changed.into());
            }
            expected.extend(scoped.intersection(projects).cloned());
        }
    }
    if expected != *projects
        || !current()
        || !store
            .repository_policy_is_current(policy.generation)
            .unwrap_or(false)
    {
        return Err(changed.into());
    }
    Ok(roots)
}

fn reopen_review_witness(
    root: &SourceSelection,
    witness: &ReviewWitness,
) -> antiburn_cloud_capture::Result<antiburn_cloud_capture::Candidate> {
    let path = Path::new(&root.path);
    let limits = sync::metadata_limits();
    let candidate = match root.source_kind {
        SourceKind::ClaudeJsonl => antiburn_cloud_capture::reopen_claude(
            path,
            &witness.session,
            witness.agent.as_deref(),
            &limits,
        ),
        SourceKind::OpenCodeSqliteV2 => {
            antiburn_cloud_capture::reopen_opencode(path, &witness.session, &limits)
        }
        SourceKind::CodexJsonl | SourceKind::PiJsonl => {
            super::file_sources::reopen(root.source_kind, path, &witness.key, &limits)
        }
    }?;
    if candidate.source_id() == witness.key {
        Ok(candidate)
    } else {
        Err(antiburn_cloud_capture::Error::SourceChanged)
    }
}

/// Find grants for the group even when current provider discovery cannot list them.
/// If a remaining grant can still cover the group, do not report that it is off.
pub(super) fn group_projects_to_remove(
    id: &str,
    folder_paths: &[String],
    saved: &[ProjectSelection],
    grants: &HashSet<String>,
) -> Result<BTreeSet<ProjectSelection>, String> {
    let mut folders: BTreeSet<_> = folder_paths.iter().cloned().collect();
    let paths = ProjectPaths::new(grants);
    let contexts: BTreeMap<_, _> = saved
        .iter()
        .map(|project| &project.project_path)
        .collect::<BTreeSet<_>>()
        .into_iter()
        .map(|path| {
            (
                path,
                context("native", path, grants, None, |p| paths.access_allowed(p)),
            )
        })
        .collect();
    for (path, member) in &contexts {
        if group_id("native", path) == id
            || context_group_id("native", member) == id
            || group_id("native", &member.main) == id
        {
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

type ProjectGroups = BTreeMap<(String, String), Group>;

/// The provider owns these trees. They are not selectable workspace folders
/// even when a session records one as its CWD.
fn managed_project_roots(home: &Path) -> Vec<PathBuf> {
    use antiburn_local::discovery::app_config_dir_in;
    let claude = app_config_dir_in("Claude", home);
    [
        claude.join("local-agent-mode-sessions"),
        claude.join("claude-code-sessions"),
        claude.join("scratch-workspaces"),
        home.join(".claude/projects"),
        home.join(".codex/sessions"),
        home.join(".codex/archived_sessions"),
    ]
    .into_iter()
    .flat_map(|root| [root.canonicalize().unwrap_or_else(|_| root.clone()), root])
    .collect()
}

/// Resolve the account home when HOME points to a separate app profile.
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

pub(super) struct UploadPaths<'a> {
    homes: Vec<PathBuf>,
    grants: &'a HashSet<String>,
}

impl<'a> UploadPaths<'a> {
    pub(super) fn new(grants: &'a HashSet<String>) -> Self {
        Self {
            homes: native_project_homes(),
            grants,
        }
    }

    pub(super) fn allows<'p>(
        &self,
        path: &Path,
        approved: impl Iterator<Item = &'p Path> + Clone,
    ) -> bool {
        !protected::cwd_resolution_blocked(path, self.grants)
            && self.homes.iter().all(|home| {
                !codex_generated_project(path, home)
                    && !protected::cwd_resolution_blocked_in(home, path, self.grants)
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

struct ProjectPaths<'a> {
    homes: Vec<PathBuf>,
    managed_roots: Vec<PathBuf>,
    grants: &'a HashSet<String>,
}

impl<'a> ProjectPaths<'a> {
    fn new(grants: &'a HashSet<String>) -> Self {
        let homes = native_project_homes();
        Self {
            managed_roots: managed_roots(&homes),
            homes,
            grants,
        }
    }

    fn includes(&self, environment: &str, cwd: &str) -> bool {
        if environment != "native" {
            return true;
        }
        crate::store::cloud_capture::sync::valid_project_path(cwd)
            && self.includes_path(Path::new(cwd))
    }

    fn includes_path(&self, path: &Path) -> bool {
        self.access_allowed(path)
            && !self
                .homes
                .iter()
                .any(|home| codex_generated_project(path, home))
            && !self.managed_roots.iter().any(|root| path.starts_with(root))
    }

    fn access_allowed(&self, path: &Path) -> bool {
        !protected::cwd_resolution_blocked(path, self.grants)
            && !self
                .homes
                .iter()
                .any(|home| protected::cwd_resolution_blocked_in(home, path, self.grants))
    }
}

fn path_label(path: &str) -> String {
    Path::new(path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(path)
        .to_owned()
}

fn add_suggestion(
    groups: &mut ProjectGroups,
    suggestion: Suggestion,
    context: Context,
) -> &mut Group {
    let id = context_group_id(&suggestion.environment, &context);
    let key = (suggestion.environment.clone(), id.clone());
    let group = groups.entry(key).or_insert_with(|| Group {
        id,
        environment: suggestion.environment.clone(),
        path: context.main.clone(),
        label: path_label(&context.main),
        worktree_count: 0,
        clone_count: 0,
        is_repository: context.is_repository,
        legacy_group_ids: Vec::new(),
        github_organization: context
            .remote
            .as_ref()
            .and_then(|remote| remote.github_organization.clone()),
        folder_paths: Vec::new(),
        agents: Vec::new(),
        session_count: 0,
        capture_session_count: 0,
        capture_supported: false,
        can_open: false,
        grouping_complete: true,
        projects: Vec::new(),
        checkout_roots: BTreeSet::new(),
    });
    if context.main < group.path {
        group.path = context.main.clone();
        group.label = path_label(&group.path);
    }
    group.grouping_complete &= context.complete;
    group.is_repository |= context.is_repository;
    if group.checkout_roots.insert(context.main) {
        group.folder_paths.extend(context.folders);
        group.folder_paths.sort();
        group.folder_paths.dedup();
    }
    group.session_count += suggestion.session_count;
    group.agents.extend(suggestion.agents);
    group.agents.sort();
    group.agents.dedup();
    group
}

/// Spend one shared discovery budget on cached ID hints and one provider page.
/// Reopening proves the source independently of the cached project association.
/// A failed source proof does not select a fallback reader.
fn project_candidates(
    root: &SourceSelection,
    after: Option<&str>,
    cached_opencode_ids: &[String],
    remaining: &mut usize,
    current: &dyn Fn() -> bool,
) -> Result<
    (
        super::file_sources::Page,
        Vec<antiburn_cloud_capture::Candidate>,
    ),
    String,
> {
    let mut hints = Vec::new();
    if after.is_none() && root.source_kind == SourceKind::OpenCodeSqliteV2 {
        for id in cached_opencode_ids.iter().take(remaining.saturating_sub(1)) {
            *remaining -= 1;
            if !current() {
                return Err("Cloud account changed.".into());
            }
            match antiburn_cloud_capture::reopen_opencode(
                Path::new(&root.path),
                id,
                &sync::metadata_limits(),
            ) {
                Ok(candidate) => hints.push(candidate),
                Err(antiburn_cloud_capture::Error::SourceChanged) => {}
                Err(_) => return Err("Could not qualify the selected session source.".into()),
            }
        }
    }
    let page = sync::discover_root_page(root.source_kind, &root.path, after, *remaining)?;
    *remaining -= page.candidates.len();
    Ok((page, hints))
}

/// Read the bounded inventory before grouping. Page the result by project so a
/// sibling clone from a later CWD page never changes a selectable row.
fn recorded_suggestions(
    store: &Store,
    paths: &ProjectPaths<'_>,
    current: &dyn Fn() -> bool,
) -> Result<(Vec<Suggestion>, bool), String> {
    let mut suggestions = Vec::new();
    let mut cursor = None;
    while suggestions.len() <= RECORDED_CWD_LIMIT {
        if !current() {
            return Err("Cloud account changed.".into());
        }
        let page = store
            .cloud_project_suggestions_page(cursor.as_ref(), PROJECT_PAGE)
            .map_err(|_| "Could not read recorded project metadata.")?;
        let full = page.len() == PROJECT_PAGE;
        cursor = page.last().map(|item| Cursor {
            environment: item.environment.clone(),
            cwd: item.cwd.clone(),
        });
        suggestions.extend(
            page.into_iter()
                .filter(|item| paths.includes(&item.environment, &item.cwd)),
        );
        if !full {
            break;
        }
    }
    let partial = suggestions.len() > RECORDED_CWD_LIMIT;
    suggestions.truncate(RECORDED_CWD_LIMIT);
    Ok((suggestions, partial))
}

/// Build the complete bounded repository membership before inspecting sources.
fn index_project_groups(
    store: &Store,
    cache: &mut Cache,
    paths: &ProjectPaths<'_>,
    current: &dyn Fn() -> bool,
) -> Result<(ProjectGroups, Vec<String>, bool), String> {
    let (suggestions, partial) = recorded_suggestions(store, paths, current)?;
    let mut groups = BTreeMap::new();
    let mut opencode_paths = Vec::new();
    for suggestion in suggestions {
        if !current() {
            return Err("Cloud account changed.".into());
        }
        if suggestion.environment == "native"
            && suggestion.agents.iter().any(|agent| agent == "opencode")
            && opencode_paths.len() < 128
        {
            opencode_paths.push(suggestion.cwd.clone());
        }
        let context = cache.context(&suggestion.environment, &suggestion.cwd, paths);
        add_suggestion(&mut groups, suggestion, context);
    }
    Ok((groups, opencode_paths, partial))
}

fn record_evidence_path<'a>(
    cache: &mut Cache,
    groups: &'a mut ProjectGroups,
    root: &SourceSelection,
    path: &str,
    paths: &ProjectPaths<'_>,
) -> Option<&'a mut Group> {
    let context = cache.context("native", path, paths);
    let key = ("native".to_owned(), context_group_id("native", &context));
    // Keep evidence-derived rows bounded alongside the cached CWD inventory.
    if groups.len() >= RECORDED_CWD_LIMIT * 2 && !groups.contains_key(&key) {
        return None;
    }
    Some(add_suggestion(
        groups,
        Suggestion {
            environment: key.0,
            cwd: path.to_owned(),
            agents: vec![root.source_kind.upload_names().0.into()],
            session_count: 0,
        },
        context,
    ))
}

fn managed_roots(homes: &[PathBuf]) -> Vec<PathBuf> {
    let roots: Vec<_> = homes
        .iter()
        .flat_map(|home| managed_project_roots(home))
        .collect();
    #[cfg(target_os = "macos")]
    let roots = {
        // SAFETY: getuid has no arguments and does not modify memory.
        let uid = unsafe { libc::getuid() };
        let name = format!("claude-{uid}");
        let mut roots = roots;
        roots.extend([
            Path::new("/tmp").join(&name),
            Path::new("/private/tmp").join(name),
        ]);
        roots
    };
    roots
}

fn finalize_members(group: &mut Group, paths: &ProjectPaths<'_>, inventory_partial: bool) {
    group
        .folder_paths
        .retain(|path| paths.includes(&group.environment, path));
    group.worktree_count = group
        .folder_paths
        .iter()
        .filter(|path| !group.checkout_roots.contains(*path))
        .count() as u32;
    group.clone_count = group.checkout_roots.len() as u32;
    group.legacy_group_ids = group
        .checkout_roots
        .iter()
        .map(|path| group_id(&group.environment, path))
        .filter(|id| *id != group.id)
        .collect();
    group.grouping_complete &= !(inventory_partial && !group.legacy_group_ids.is_empty())
        && group.folder_paths.iter().map(String::len).sum::<usize>() <= 64 * 1024;
}

/// Publish one verified group before reading the recorded directory inventory.
fn preview_project_group(
    cache: &mut Cache,
    binding: &DestinationBinding,
    roots: &[SourceSelection],
    paths: &ProjectPaths<'_>,
    current: &dyn Fn() -> bool,
) -> Option<(Group, SourceSelection)> {
    const CANDIDATE_LIMIT: usize = 8;
    const ROOT_LIMIT: usize = 2;
    const PATH_LIMIT: usize = 8;
    let mut paths_left = PATH_LIMIT;
    let roots = &roots[..roots.len().min(ROOT_LIMIT)];
    let limit = CANDIDATE_LIMIT / roots.len().max(1);
    let mut preview_cache = Cache {
        repositories: Some(RepositoryCache::default()),
        ..Cache::default()
    };
    cache.begin_scan();
    for root in roots {
        if !current() {
            return None;
        }
        let Ok(candidates) =
            sync::preview_root_candidates(root.source_kind, &root.path, limit, current)
        else {
            continue;
        };
        for candidate in candidates {
            if !current() {
                return None;
            }
            let Ok(Some(evidence)) = cache.evidence(
                &binding.account_id,
                &binding.destination_id,
                root,
                &candidate,
                &sync::metadata_limits(),
            ) else {
                continue;
            };
            if !evidence.scan_complete() {
                continue;
            }
            let initial = evidence.initial_project_path();
            let secondary = evidence
                .project_paths()
                .iter()
                .map(PathBuf::as_path)
                .filter(|path| Some(*path) != initial);
            for project_path in initial.into_iter().chain(secondary) {
                paths_left = paths_left.checked_sub(1)?;
                if !current() {
                    return None;
                }
                let Some(path) = project_path.to_str() else {
                    continue;
                };
                if !paths.includes("native", path) {
                    continue;
                }
                let mut groups = BTreeMap::new();
                let Some(group) =
                    record_evidence_path(&mut preview_cache, &mut groups, root, path, paths)
                else {
                    continue;
                };
                if initial != Some(project_path) && !group.is_repository {
                    continue;
                }
                finalize_members(group, paths, false);
                if group.grouping_complete
                    && !group.folder_paths.is_empty()
                    && group.folder_paths.len() <= MAX_SYNC_PROJECT_BINDINGS
                {
                    group.capture_session_count = 1;
                    bind_group(group, &[root]);
                    return groups
                        .into_values()
                        .next()
                        .map(|group| (group, root.clone()));
                }
            }
            if paths_left == 0 {
                return None;
            }
        }
    }
    None
}

fn bind_group(group: &mut Group, sources: &[&SourceSelection]) {
    group.projects = sources
        .iter()
        .flat_map(|source| {
            group.folder_paths.iter().map(|path| ProjectSelection {
                source_kind: source.source_kind,
                source_path: source.path.clone(),
                project_path: path.clone(),
            })
        })
        .collect();
    group.projects.sort();
    group.capture_supported = true;
}

/// Read one bounded batch and advance the native provider position. Retain a
/// small, account-bound locator per group and source for approval-time checks.
fn collect_project_groups(
    store: &Store,
    cache: &mut Cache,
    binding: &DestinationBinding,
    listing: &mut Listing,
    first: bool,
    paths: &ProjectPaths<'_>,
    current: &dyn Fn() -> bool,
) -> Result<(Vec<Group>, Vec<SourceSelection>), String> {
    let (mut groups, opencode_paths, inventory_partial) =
        index_project_groups(store, cache, paths, current)?;
    let hints = store
        .cloud_opencode_session_ids(&opencode_paths, 128)
        .map_err(|_| "Could not read cached session identities.")?;
    listing.partial |= inventory_partial;

    // Each batch starts with current indexed membership and the exact working
    // directories proved in earlier batches of this listing.
    for (root, path) in &listing.members {
        if paths.includes("native", path) {
            record_evidence_path(cache, &mut groups, root, path, paths);
        }
    }
    let mut source_counts = BTreeMap::<String, usize>::new();
    for (id, _) in listing.witnesses.keys() {
        *source_counts.entry(id.clone()).or_default() += 1;
    }
    let mut qualified = Vec::new();
    let mut updated = BTreeSet::new();
    let mut remaining = 512usize;
    cache.begin_scan();
    while remaining > 0 && listing.position.root < listing.roots.len() {
        if !current() {
            return Err("Cloud account changed.".into());
        }
        let root = &listing.roots[listing.position.root];
        let (page, hints) = match project_candidates(
            root,
            listing.position.after.as_deref(),
            &hints,
            &mut remaining,
            current,
        ) {
            Ok(result) => result,
            Err(_) => {
                listing.partial = true;
                remaining -= 1;
                listing.position.root += 1;
                listing.position.after = None;
                continue;
            }
        };
        // A sparse provider page can still require another source read.
        remaining = remaining.saturating_sub(1);
        listing.partial |= page.partial;
        qualified.push(root.clone());
        let mut seen = BTreeSet::new();
        let mut paused = false;
        for (candidate, from_page) in hints
            .into_iter()
            .map(|c| (c, false))
            .chain(page.candidates.into_iter().map(|c| (c, true)))
        {
            if !current() {
                return Err("Cloud account changed.".into());
            }
            if seen.insert(candidate.source_id().to_owned()) {
                let evidence = match cache.evidence(
                    &binding.account_id,
                    &binding.destination_id,
                    root,
                    &candidate,
                    &sync::metadata_limits(),
                ) {
                    Ok(Some(evidence)) => Some(evidence),
                    Ok(None) => {
                        paused = true;
                        break;
                    }
                    Err(_) => {
                        listing.partial = true;
                        None
                    }
                };
                if let Some(evidence) = evidence {
                    listing.partial |= !evidence.scan_complete();
                    let mut matched = BTreeSet::new();
                    for path in evidence
                        .project_paths()
                        .iter()
                        .filter_map(|path| path.to_str())
                    {
                        if !paths.includes("native", path) {
                            continue;
                        }
                        if listing.selectable_only
                            && evidence.initial_project_path() != Some(Path::new(path))
                            && !cache.context("native", path, paths).is_repository
                        {
                            continue;
                        }
                        let Some(group) =
                            record_evidence_path(cache, &mut groups, root, path, paths)
                        else {
                            listing.partial = true;
                            continue;
                        };
                        if matched.insert(group.id.clone()) {
                            group.capture_session_count += 1;
                        }
                        if evidence.scan_complete() {
                            updated.insert(group.id.clone());
                            let member = (root.clone(), path.to_owned());
                            if listing.members.len() >= REVIEW_WITNESS_LIMIT
                                && !listing.members.contains(&member)
                            {
                                listing.partial = true;
                                group.grouping_complete = false;
                                continue;
                            }
                            listing.members.insert(member);
                            let key = (group.id.clone(), root.clone());
                            if !listing.witnesses.contains_key(&key) {
                                let count = source_counts.entry(group.id.clone()).or_default();
                                if listing.witnesses.len() >= REVIEW_WITNESS_LIMIT
                                    || group.folder_paths.len() * (*count + 1)
                                        > MAX_SYNC_PROJECT_BINDINGS
                                {
                                    listing.partial = true;
                                    continue;
                                }
                                *count += 1;
                                listing.witnesses.insert(
                                    key,
                                    ReviewWitness {
                                        key: candidate.source_id().to_owned(),
                                        session: candidate.native_session_id().to_owned(),
                                        agent: candidate.native_agent_id().map(str::to_owned),
                                        cwd: path.to_owned(),
                                    },
                                );
                            }
                        }
                    }
                }
            }
            if from_page {
                listing.position.after = Some(candidate.source_id().to_owned());
            }
        }
        if paused {
            break;
        }
        if let Some(after) = page.next_cursor {
            listing.position.after = Some(after);
            break;
        }
        listing.position.root += 1;
        listing.position.after = None;
    }
    let mut by_group = BTreeMap::<&str, Vec<&SourceSelection>>::new();
    for (id, root) in listing.witnesses.keys() {
        by_group.entry(id).or_default().push(root);
    }
    let mut result = Vec::new();
    for mut group in groups.into_values() {
        if !first && !updated.contains(&group.id) {
            continue;
        }
        finalize_members(&mut group, &paths, inventory_partial);
        if let Some(sources) = by_group.get(group.id.as_str()) {
            let exceeds_limit =
                group.folder_paths.len() * sources.len() > MAX_SYNC_PROJECT_BINDINGS;
            listing.partial |= exceeds_limit;
            group.grouping_complete &= !exceeds_limit;
            if group.grouping_complete && !group.folder_paths.is_empty() {
                bind_group(&mut group, sources);
            }
        }
        result.push(group);
    }
    result.sort_by(|a, b| (&a.environment, &a.path).cmp(&(&b.environment, &b.path)));
    Ok((result, qualified))
}

/// Advance the local listing without deriving any approval from discovery.
#[cfg(test)]
fn discover_projects(
    store: &Store,
    cache: &mut Cache,
    session: &Session,
    binding: &DestinationBinding,
    after: Option<&ProjectCursor>,
    options: ((Vec<SourceSelection>, bool), bool),
    current: &dyn Fn() -> bool,
) -> Result<Discovery, String> {
    let surface = if options.1 { "onboarding" } else { "settings" };
    let page = discover_projects_for_surface(
        store,
        cache,
        session,
        binding,
        after,
        (options.0, (surface, options.1)),
        current,
    )?;
    if page.preview {
        return discover_projects_for_surface(
            store,
            cache,
            session,
            binding,
            page.next_cursor.as_ref(),
            ((Vec::new(), false), (surface, options.1)),
            current,
        );
    }
    Ok(page)
}

fn discover_projects_for_surface(
    store: &Store,
    cache: &mut Cache,
    session: &Session,
    binding: &DestinationBinding,
    after: Option<&ProjectCursor>,
    options: ((Vec<SourceSelection>, bool), (&'static str, bool)),
    current: &dyn Fn() -> bool,
) -> Result<Discovery, String> {
    let ((known, known_partial), listing_key @ (_, selectable_only)) = options;
    if !current() || !binding.matches(session) {
        return Err("Cloud account changed.".into());
    }
    let policy = store
        .repository_policy_snapshot()
        .map_err(|_| "Could not check folder access.")?;
    let paths = ProjectPaths::new(&policy.granted_dirs);
    cache.use_context_policy(policy.generation);
    let mut listing = if let Some(after) = after {
        let stored = cache.listings.get(&listing_key).filter(|listing| {
            listing.matches(binding)
                && listing.revision.as_ref() == Some(after)
                && listing.folder_policy_generation == policy.generation
        });
        if stored.is_none() {
            return Err("Folder discovery changed. Refresh folders to check again.".into());
        }
        cache
            .listings
            .remove(&listing_key)
            .expect("verified listing")
    } else {
        let saved = store
            .cloud_draft(&session.user.id, &session.workspace.id)
            .map_err(|_| "Could not read saved provider sources.")?
            .map(|raw| serde_json::from_str::<Draft>(&raw))
            .transpose()
            .map_err(|_| "Could not read saved provider sources.")?
            .unwrap_or_default();
        let (roots, partial) = merge_sources(known, &saved.folders)?;
        Listing {
            account: binding.account_id.clone(),
            destination: binding.destination_id.clone(),
            revision: None,
            folder_policy_generation: policy.generation,
            selectable_only,
            awaiting_inventory: false,
            roots,
            position: SourcePosition::default(),
            queued: VecDeque::new(),
            folder_locations: BTreeMap::new(),
            witnesses: BTreeMap::new(),
            members: BTreeSet::new(),
            partial: known_partial || partial,
        }
    };
    let preview_group = if listing_key == ("onboarding", true) && after.is_none() {
        preview_project_group(cache, binding, &listing.roots, &paths, current)
    } else {
        None
    };
    let preview = preview_group.is_some();
    let first_inventory = after.is_none() || std::mem::take(&mut listing.awaiting_inventory);
    let mut source_roots = Vec::new();
    if let Some((group, root)) = preview_group {
        listing.awaiting_inventory = true;
        listing.queued.push_back(group);
        source_roots.push(root);
    } else if listing.queued.is_empty() {
        cache.repositories = Some(RepositoryCache::default());
        let batch = collect_project_groups(
            store,
            cache,
            binding,
            &mut listing,
            first_inventory,
            &paths,
            current,
        );
        cache.repositories = None;
        let (groups, sources) = batch?;
        listing.queued.extend(
            groups
                .into_iter()
                .filter(|group| !selectable_only || !first_inventory || group.capture_supported),
        );
        source_roots = sources;
    }
    let mut bindings = 0;
    let count = listing
        .queued
        .iter()
        .take(PROJECT_PAGE)
        .take_while(|group| {
            bindings += group.projects.len();
            bindings <= MAX_SYNC_PROJECT_BINDINGS
        })
        .count();
    let mut groups: Vec<_> = listing.queued.drain(..count).collect();
    if selectable_only && !preview {
        for group in &mut groups {
            let path = Path::new(&group.path);
            group.can_open = group.capture_supported
                && group.environment == "native"
                && paths.includes_path(path)
                && protected::project_path_access(path, paths.grants).is_allowed()
                && path.is_dir();
            if group.can_open {
                listing
                    .folder_locations
                    .insert(group.id.clone(), group.path.clone());
            } else {
                listing.folder_locations.remove(&group.id);
            }
        }
    }
    cache.listing_revision = cache
        .listing_revision
        .checked_add(1)
        .ok_or("Folder discovery is unavailable.")?;
    listing.revision = (!listing.queued.is_empty() || listing.position.root < listing.roots.len())
        .then_some(ProjectCursor {
            revision: cache.listing_revision,
        });
    if !store
        .repository_policy_is_current(policy.generation)
        .unwrap_or(false)
    {
        return Err("Folder access changed. Refresh folders to check again.".into());
    }
    if !current() {
        return Err("Cloud account changed.".into());
    }
    let next_cursor = listing.revision;
    let partial = listing.partial;
    cache.listings.insert(listing_key, listing);
    Ok(Discovery {
        groups,
        source_roots,
        next_cursor,
        replace_groups: true,
        preview,
        partial: !preview && partial,
    })
}

/// Open an existing local folder from the current onboarding listing.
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
    let work = app.state::<Controller>().blocking.clone();
    work.run(Priority::Normal, move || {
        let controller = app.state::<Controller>();
        let generation = controller.account_generation.load(Ordering::Acquire);
        let engine = controller
            .engine
            .lock()
            .map_err(|_| "Cloud is unavailable.")?;
        if engine.generation != generation
            || !engine
                .session()
                .is_some_and(|session| binding.matches(session))
        {
            return Err("Cloud account changed.".into());
        }
        let path = controller
            .project_listing_cache
            .try_lock()
            .map_err(|_| "Couldn’t open the folder while discovery is running.")?
            .listings
            .get(&("onboarding", true))
            .filter(|listing| listing.matches(&binding))
            .and_then(|listing| listing.folder_locations.get(&group_id))
            .cloned()
            .ok_or("The folder is no longer available.")?;
        let folder = crate::commands::authorized_project_directory(&app.state::<Store>(), &path)?;
        crate::commands::reject_remote_cache_path(&app, &folder)?;
        if controller.account_generation.load(Ordering::Acquire) != generation {
            return Err("Cloud account changed.".into());
        }
        let folder = folder
            .to_str()
            .ok_or("The folder path is not valid Unicode.")?;
        app.opener()
            .open_path(folder, None::<&str>)
            .map_err(|_| "Couldn’t open the folder.".into())
    })
    .await
}

/// Page cached suggestions without saving initial ON rows or changing consent.
/// Only native exporter evidence can qualify a folder for capture.
#[tauri::command]
pub(crate) async fn cloud_project_groups(
    app: tauri::AppHandle,
    window: tauri::WebviewWindow,
    binding: DestinationBinding,
    after: Option<ProjectCursor>,
    selectable_only: Option<bool>,
) -> Result<Discovery, String> {
    let surface = match window.label() {
        "onboarding" => "onboarding",
        "settings" => "settings",
        "main" => "main",
        _ => return Err("This window cannot check Cloud folders.".into()),
    };
    let controller = app.state::<Controller>();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let work = controller.blocking.clone();
    let discovery = controller.project_discovery_work.clone();
    let authority_app = app.clone();
    let authority_binding = binding.clone();
    // Release account admission before reading local session sources.
    let session = work
        .run(Priority::Timed(Duration::from_millis(750)), move || {
            let app = authority_app;
            let controller = app.state::<Controller>();
            let current = || controller.account_generation.load(Ordering::Acquire) == generation;
            let mut engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            if engine.generation != generation {
                return Err("Cloud account changed.".into());
            }
            let refreshed = engine.refresh(now(), current);
            if let Err(error) = refreshed {
                engine.status = error.into();
            }
            super::emit_snapshot(&app, super::snapshot(&app, &engine));
            refreshed.map_err(|_| "Connect to Cloud before choosing projects.")?;
            let session = engine
                .session()
                .filter(|session| authority_binding.matches(session))
                .ok_or("Cloud account changed.")?
                .clone();
            ensure_cloud_setup(&controller.setup_ready, &app.state::<Store>())?;
            Ok(session)
        })
        .await?;

    discovery
        .run(Priority::Normal, move || {
            let controller = app.state::<Controller>();
            let current = || controller.account_generation.load(Ordering::Acquire) == generation;
            if !current() {
                return Err("Cloud account changed.".into());
            }
            let store = app.state::<Store>();
            let mut cache = controller
                .project_listing_cache
                .lock()
                .map_err(|_| "Project discovery is unavailable.")?;
            let (mut known, partial) = if after.is_none() {
                known_sources(
                    &store,
                    antiburn_local::discovery::agents::opencode::native_database_paths(),
                )?
            } else {
                (Vec::new(), false)
            };
            if after.is_none() {
                known.extend(super::file_sources::roots());
            }
            discover_projects_for_surface(
                &store,
                &mut cache,
                &session,
                &binding,
                after.as_ref(),
                (
                    (known, partial),
                    (surface, selectable_only.unwrap_or(false)),
                ),
                &current,
            )
        })
        .await
}

#[cfg(all(test, unix))]
#[path = "tests/projects_integration_tests.rs"]
mod tests;
