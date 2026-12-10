//! Which repositories on this machine antiburn watches.
//!
//! # Why this is assembled here rather than taken whole from the engine
//!
//! The engine's repository-discovery building blocks are owner-scoped: the
//! forward scan ([`scan_roots_for_repos`]) keeps a clone only when its git
//! remote names a specific owner. antiburn has no account and therefore no
//! owner to supply, so it assembles the same two passes from the engine's
//! public parts:
//!
//! 1. **From sessions.** Every working directory the store has seen resolves to
//!    a canonical repository root through the engine's git helpers. This is the
//!    authoritative list — it finds clones wherever they live and yields the
//!    per-repository session count.
//! 2. **Forward, over the reader's own scan roots.** The engine's
//!    [`scan_roots_for_repos`] walk *is* owner-scoped, so it runs once per owner
//!    the first pass observed (capped at [`MAX_SCAN_OWNERS`]). That is what
//!    surfaces a sibling clone with no agent sessions yet.
//!
//! Both passes are bounded. Session working directories already under a known
//! root are resolved from the store rather than by shelling out to git again,
//! so the steady state costs one git call per genuinely new repository.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use antiburn_local::paths::protected::{self, ProjectAccessDecision};
use antiburn_local::paths::{home_dir, ignored_paths};
use antiburn_local::platform::git;
use antiburn_local::repositories::{
    ConsentGrants, DeferredProtectedPath, LocatedRepo, merge_located_repos, normalize_remote_url,
    parse_repo_name_from_url, repo_root_identity, scan_roots_for_repos, verify_dir_access,
};
use anyhow::Context;
use tauri::{AppHandle, Manager};

use crate::consent::{
    StoreConsentGrants, git_project_access, guarded_main_repo_root, project_path_access,
};
use crate::dto::{DeferredPermissionDir, RepositoryItem};
use crate::scan::IGNORE_SCOPE;
use crate::session_folder_paths::SessionFolderPaths;
use crate::store::{
    DisabledAgents, RepositoryDeferral, RepositoryDeferralSource, RepositoryPolicyPublishOutcome,
    RepositoryPolicySnapshot, RepositoryRecord, Store,
};

/// Owners the forward scan runs for, most sessions first. A machine that works
/// across many owners still gets its session-located repositories in full; the
/// cap only bounds the extra walk that finds clones with no sessions.
const MAX_SCAN_OWNERS: usize = 4;

/// Session working directories resolved through git in one pass. Directories
/// already under a known repository root do not count against this.
const MAX_NEW_ROOTS_PER_PASS: usize = 64;

/// Sessions considered when counting per-repository activity.
const MAX_SESSIONS_CONSIDERED: usize = 2_000;

// Keep toggles and refresh I/O in order with the ignored-path file mirror.
static REPOSITORY_POLICY_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[derive(serde::Deserialize)]
struct IgnoredPathsState {
    #[serde(default, rename = "orgs")]
    scopes: HashMap<String, Vec<IgnoredPathEntry>>,
}

#[derive(serde::Deserialize)]
struct IgnoredPathEntry {
    path: String,
    #[serde(default, rename = "ignoredAt")]
    _ignored_at: String,
}

fn load_ignored_paths(state_dir: &Path) -> anyhow::Result<HashSet<String>> {
    let path = ignored_paths::state_path(state_dir);
    let contents = match std::fs::read(&path) {
        Ok(contents) => contents,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(HashSet::new()),
        Err(error) => {
            return Err(error).with_context(|| format!("failed to read {}", path.display()));
        }
    };
    let state: IgnoredPathsState = serde_json::from_slice(&contents)
        .with_context(|| format!("failed to parse {}", path.display()))?;
    Ok(state
        .scopes
        .get(IGNORE_SCOPE)
        .into_iter()
        .flatten()
        .filter(|entry| !entry.path.trim().is_empty())
        .map(|entry| ignored_paths::normalize(&entry.path))
        .filter(|path| path != "/")
        .collect())
}

/// Apply saved exclusions before the local index is available to scans.
pub(crate) fn reconcile_startup_exclusions(store: &Store) -> anyhow::Result<usize> {
    let paths = legacy_ignored_paths_for_index(store.state_dir())?;
    store.reconcile_ignored_sessions(&paths)
}

/// Keep SQLite exclusions in force if the legacy JSON cannot be parsed.
/// Leave the legacy file in place so its contents can still be recovered.
fn legacy_ignored_paths_for_index(state_dir: &Path) -> anyhow::Result<HashSet<String>> {
    match load_ignored_paths(state_dir) {
        Err(error) if error.downcast_ref::<serde_json::Error>().is_some() => {
            tracing::warn!(event = "legacy_ignored_paths_invalid");
            Ok(HashSet::new())
        }
        result => result,
    }
}

/// Re-derive the repository list and persist it.
pub async fn refresh(app: &AppHandle) -> anyhow::Result<()> {
    refresh_from_store(&app.state::<Store>()).await
}

async fn refresh_from_store(store: &Store) -> anyhow::Result<()> {
    retry_repository_refresh(|| refresh_once(store)).await
}

async fn retry_repository_refresh<F>(mut refresh: impl FnMut() -> F) -> anyhow::Result<()>
where
    F: Future<Output = anyhow::Result<RepositoryPolicyPublishOutcome>>,
{
    for _ in 0..2 {
        if refresh().await? == RepositoryPolicyPublishOutcome::Published {
            return Ok(());
        }
    }
    anyhow::bail!("repository refresh was superseded by a policy change");
}

async fn refresh_once(store: &Store) -> anyhow::Result<RepositoryPolicyPublishOutcome> {
    let read_store = store.clone();
    let guard = REPOSITORY_POLICY_LOCK.lock().await;
    let (policy, ignored, sessions, known, scan_roots, repository_exclusions) =
        tauri::async_runtime::spawn_blocking(move || {
            let _guard = guard;
            let policy = read_store.repository_policy_snapshot()?;
            let mut ignored = policy.ignored_paths.clone();
            // Include legacy exclusions when rebuilding the repository list.
            ignored.extend(legacy_ignored_paths_for_index(read_store.state_dir())?);
            let sessions = read_store.recent_local_sessions_excluding(
                0,
                MAX_SESSIONS_CONSIDERED,
                &DisabledAgents::default(),
            )?;
            let known = read_store.repositories()?;
            let scan_roots: Vec<_> = read_store
                .scan_roots()?
                .into_iter()
                .map(PathBuf::from)
                .collect();
            let folder_exclusions = read_store
                .excluded_session_folders()?
                .iter()
                .map(|path| ignored_paths::normalize(path))
                .collect();
            let repository_exclusions = ignored.difference(&folder_exclusions).cloned().collect();
            Ok::<_, anyhow::Error>((
                policy,
                ignored,
                sessions,
                known,
                scan_roots,
                repository_exclusions,
            ))
        })
        .await??;

    let access = RefreshAccess {
        store,
        policy: &policy,
        consent: StoreConsentGrants::for_policy(store, &policy),
    };
    let cwds = distinct_cwds(&sessions);
    let (located, mut deferred) = locate_from_cwds(&cwds, &known, &ignored, &access).await;
    let counted = count_sessions(located, &sessions);

    let owners = top_owners(&counted);
    let (scanned, scan_deferred) = forward_scan(&owners, &scan_roots, &access.consent).await;
    // Forward discovery reports the configured scan root as the deferred path.
    deferred.extend(scan_deferred.into_iter().map(|path| RepositoryDeferral {
        path,
        source: RepositoryDeferralSource::ScanRoot,
    }));
    let merged = merge_located_repos(counted.into_iter().map(|(repo, _)| repo).collect(), scanned);
    let mut records = merged
        .iter()
        .map(|repo| to_record(repo, &sessions, &known, &ignored))
        .collect();
    retain_disabled(&mut records, known);
    surface_orphaned_opt_outs(&mut records, &repository_exclusions, &access).await;
    let store = store.clone();
    let guard = REPOSITORY_POLICY_LOCK.lock().await;
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = guard;
        store.publish_repository_refresh(policy.generation, &records, deferred)
    })
    .await?
}

/// Refresh only the stored session counts after local session deletion.
pub fn refresh_session_counts(store: &Store) -> anyhow::Result<()> {
    let sessions = store.recent_local_sessions_excluding(
        0,
        MAX_SESSIONS_CONSIDERED,
        &DisabledAgents::default(),
    )?;
    let mut repositories = store.repositories()?;
    for repository in &mut repositories {
        repository.session_count = repository
            .repo_root
            .as_deref()
            .map(|root| {
                sessions
                    .iter()
                    .filter(|session| session_belongs_to_repository(session, root))
                    .count() as u32
            })
            .unwrap_or(0);
    }
    let counts = repositories
        .into_iter()
        .map(|record| (record.key, record.session_count))
        .collect::<Vec<_>>();
    store.update_repository_session_counts(&counts)?;
    Ok(())
}

pub(crate) fn reportable_project_deferral(
    path: &Path,
    decision: ProjectAccessDecision,
) -> Option<DeferredProtectedPath> {
    let ProjectAccessDecision::DeferredProtected(protected_dir) = decision else {
        return None;
    };
    protected::protected_dir_names()
        .contains(&protected_dir.as_str())
        .then(|| DeferredProtectedPath {
            cwd: path.to_string_lossy().into_owned(),
            protected_dir,
        })
}

/// Summarize each promptable directory and count each affected path once.
pub(crate) fn summarize_deferred<'a>(
    deferred: impl IntoIterator<Item = &'a DeferredProtectedPath>,
) -> Vec<DeferredPermissionDir> {
    let mut counts = std::collections::BTreeMap::new();
    let mut seen = HashSet::new();
    for entry in deferred {
        if seen.insert((
            &entry.protected_dir,
            repo_root_identity(Path::new(&entry.cwd)),
        )) {
            *counts.entry(entry.protected_dir.clone()).or_insert(0u32) += 1;
        }
    }
    counts
        .into_iter()
        .map(|(dir, path_count)| DeferredPermissionDir { dir, path_count })
        .collect()
}

/// Give every opted-out root a Settings row, even when its record is gone.
///
/// An opted-out repository produces no session evidence, so nothing re-derives
/// its row — and a row that vanished (an earlier build dropped it) leaves the
/// opt-out active with no toggle to undo it. Any ignored path that exists on
/// disk and matches no listed record is surfaced as a disabled row: name from
/// its git remote when one answers, its folder name otherwise.
async fn surface_orphaned_opt_outs(
    records: &mut Vec<RepositoryRecord>,
    ignored: &HashSet<String>,
    access: &RefreshAccess<'_>,
) {
    let listed: HashSet<String> = records
        .iter()
        .flat_map(|record| {
            record
                .repo_root
                .iter()
                .chain(record.suspected_path.iter())
                .map(|path| repo_root_identity(Path::new(path)))
        })
        .collect();

    let mut paths: Vec<_> = ignored.iter().collect();
    paths.sort();
    for path in paths {
        let root = Path::new(path);
        if !access.consent.is_current() {
            break;
        }
        if listed.contains(&repo_root_identity(root)) {
            continue;
        }
        let readable = access.path(root).is_allowed();
        if readable
            && !tokio::fs::metadata(root)
                .await
                .is_ok_and(|metadata| metadata.is_dir())
        {
            continue;
        }
        let folder_name = root
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("repository")
            .to_string();
        let remote_name =
            git::first_remote_url_at_with_access(root, &|path| access.git(path).is_allowed())
                .await
                .ok()
                .flatten()
                .and_then(|url| parse_repo_name_from_url(&normalize_remote_url(&url)));
        let (repo_name, full_name) = match remote_name {
            Some(name) => (name.rsplit('/').next().unwrap_or(&name).to_string(), name),
            None => (folder_name.clone(), folder_name),
        };
        records.push(RepositoryRecord {
            key: repo_root_identity(root),
            repo_name,
            full_name,
            status: if readable {
                "accessible"
            } else {
                "permission_denied"
            }
            .to_string(),
            repo_root: readable.then(|| path.clone()),
            suspected_path: (!readable).then(|| path.clone()),
            worktree_count: 0,
            session_count: 0,
            wsl_distro: None,
            enabled: false,
        });
    }
}

/// Carry disabled repositories forward through a rebuild.
///
/// The list is re-derived from session evidence, and a disabled repository has
/// none: its rows are purged on opt-out and the scan indexes nothing new. But
/// the Settings list is where the reader turns it back ON — losing the row
/// would make the opt-out irreversible from the UI, so the stored record rides
/// along until it is re-enabled and re-located normally.
fn retain_disabled(records: &mut Vec<RepositoryRecord>, known: Vec<RepositoryRecord>) {
    let listed: HashSet<String> = records.iter().map(|record| record.key.clone()).collect();
    for record in known {
        if !record.enabled && !listed.contains(&record.key) {
            records.push(record);
        }
    }
}

/// The repository list as the settings pane renders it.
pub fn list(store: &Store) -> anyhow::Result<Vec<RepositoryItem>> {
    Ok(store
        .repositories()?
        .into_iter()
        .map(|record| RepositoryItem {
            key: record.key,
            repo_name: record.repo_name,
            full_name: record.full_name,
            status: if record.enabled {
                record.status
            } else {
                // The engine's own vocabulary: a present-but-excluded repository
                // is `disabled`, not "accessible but off".
                "disabled".to_string()
            },
            repo_root: record.repo_root,
            suspected_path: record.suspected_path,
            worktree_count: record.worktree_count,
            session_count: record.session_count,
            wsl_distro: record.wsl_distro,
            enabled: record.enabled,
            is_repository: true,
        })
        .collect())
}

struct SessionFolderListing {
    rows: Vec<RepositoryItem>,
    enabled_worktrees: Vec<String>,
    worktrees_complete: bool,
}

pub async fn list_session_folders(store: &Store) -> anyhow::Result<Vec<RepositoryItem>> {
    Ok(session_folder_listing(store, false).await?.rows)
}

async fn session_folder_listing(
    store: &Store,
    verify_exclusion: bool,
) -> anyhow::Result<SessionFolderListing> {
    let store = store.clone();
    let (mut rows, standalone, grants) = tauri::async_runtime::spawn_blocking(move || {
        let grants = store.granted_dirs()?;
        let locations = SessionFolderPaths::new(&grants);
        let mut rows = list(&store)?;
        rows.retain(|row| {
            row.wsl_distro.is_some()
                || row
                    .repo_root
                    .iter()
                    .chain(&row.suspected_path)
                    .all(|path| !locations.is_managed(Path::new(path)))
        });
        let listed_roots = rows
            .iter()
            .filter(|row| row.wsl_distro.is_none() && row.enabled)
            .filter_map(|row| row.repo_root.as_deref())
            .map(|root| repo_root_identity(Path::new(root)))
            .collect();
        let codex = home_dir().map(|home| home.join(".codex"));
        let standalone: Vec<_> = store
            .indexed_session_folders(&listed_roots)?
            .into_iter()
            .filter(|(path, _, enabled)| {
                let folder = Path::new(path);
                !locations.is_managed(folder)
                    && (!enabled || !SessionFolderPaths::is_hidden(folder))
                    && !codex.as_ref().is_some_and(|root| folder.starts_with(root))
            })
            .collect();
        Ok::<_, anyhow::Error>((rows, standalone, grants))
    })
    .await??;

    let mut covered: Vec<_> = rows
        .iter()
        .filter(|row| row.wsl_distro.is_none())
        .filter_map(|row| row.repo_root.clone().or_else(|| row.suspected_path.clone()))
        .collect();
    let candidates: Vec<_> = standalone
        .into_iter()
        .filter(|(path, _, enabled)| {
            let folder = Path::new(path);
            folder.is_absolute()
                && folder.parent().is_some()
                && (!enabled
                    || (!covered.iter().any(|root| under(path, root))
                        && protected::project_access_decision(folder, &grants).is_allowed()))
        })
        .collect();

    let mut worktrees_complete = true;
    let mut enabled_worktrees = Vec::new();
    if (verify_exclusion && !candidates.is_empty())
        || candidates.iter().any(|(_, _, enabled)| *enabled)
    {
        let mut worktrees = tokio::task::JoinSet::new();
        for row in rows
            .iter()
            .filter(|row| row.wsl_distro.is_none() && row.worktree_count > 1)
        {
            let enabled = row.enabled;
            let Some(repo) = row.repo_root.as_deref().map(Path::new) else {
                worktrees_complete &= !enabled;
                continue;
            };
            if !protected::git_project_access(repo, &grants).is_allowed() {
                worktrees_complete &= !enabled;
                continue;
            }
            if worktrees.len() == 8
                && let Some(result) = worktrees.join_next().await
            {
                worktrees_complete &=
                    collect_worktree_paths(&mut covered, &mut enabled_worktrees, result);
            }
            let repo = repo.to_path_buf();
            worktrees.spawn(async move {
                let paths = git::registered_worktree_paths_at(&repo).await;
                match paths {
                    Err(_) if !enabled => Ok((Vec::new(), false)),
                    result => result.map(|paths| (paths, enabled)),
                }
            });
        }
        while let Some(result) = worktrees.join_next().await {
            worktrees_complete &=
                collect_worktree_paths(&mut covered, &mut enabled_worktrees, result);
        }
    }

    let mut candidates: Vec<_> = candidates
        .into_iter()
        .filter(|(path, _, enabled)| !enabled || !covered.iter().any(|root| under(path, root)))
        .collect();
    if !worktrees_complete {
        let mut checks = tokio::task::JoinSet::new();
        for candidate in std::mem::take(&mut candidates) {
            let (path, _, enabled) = &candidate;
            if !enabled {
                candidates.push(candidate);
                continue;
            }
            if !protected::git_project_access(Path::new(path), &grants).is_allowed() {
                continue;
            }
            if checks.len() == 8
                && let Some(Ok(Some(folder))) = checks.join_next().await
            {
                candidates.push(folder);
            }
            checks.spawn(async move {
                let path = Path::new(&candidate.0);
                let missing = tokio::fs::symlink_metadata(path)
                    .await
                    .is_err_and(|error| error.kind() == std::io::ErrorKind::NotFound);
                (missing || matches!(git::repo_root_if_any_at(path).await, Ok(None)))
                    .then_some(candidate)
            });
        }
        while let Some(result) = checks.join_next().await {
            if let Ok(Some(folder)) = result {
                candidates.push(folder);
            }
        }
        candidates.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    }

    roll_up_indexed_checkouts(&mut candidates, &grants).await;
    for row in &mut rows {
        row.worktree_count = row.worktree_count.saturating_sub(1);
    }
    rows.extend(candidates.into_iter().filter_map(|(path, count, enabled)| {
        let name = Path::new(&path).file_name()?.to_str()?.to_owned();
        Some(RepositoryItem {
            key: format!("session-folder:{path}"),
            repo_name: name.clone(),
            full_name: name,
            status: if enabled { "accessible" } else { "disabled" }.into(),
            repo_root: Some(path),
            suspected_path: None,
            worktree_count: 0,
            session_count: count,
            wsl_distro: None,
            enabled,
            is_repository: false,
        })
    }));
    rows.retain(|row| {
        !row.enabled
            || row.is_repository
            || row.wsl_distro.is_some()
            || !row
                .repo_root
                .as_ref()
                .or(row.suspected_path.as_ref())
                .is_some_and(|path| SessionFolderPaths::is_hidden(Path::new(path)))
    });
    Ok(SessionFolderListing {
        rows,
        enabled_worktrees,
        worktrees_complete,
    })
}

/// Group indexed children when the repository index has no checkout row.
async fn roll_up_indexed_checkouts(
    candidates: &mut Vec<(String, u32, bool)>,
    grants: &HashSet<String>,
) {
    let present: HashSet<_> = candidates
        .iter()
        .filter(|(_, _, enabled)| *enabled)
        .map(|(path, _, _)| Path::new(path))
        .collect();
    let possible: BTreeSet<_> = present
        .iter()
        .flat_map(|path| path.ancestors().skip(1))
        .filter(|path| present.contains(path))
        .map(Path::to_path_buf)
        .collect();
    let mut checkouts = HashSet::new();
    let _ = tokio::time::timeout(std::time::Duration::from_secs(1), async {
        let mut checks = tokio::task::JoinSet::new();
        for path in possible {
            if !protected::git_project_access(&path, grants).is_allowed() {
                continue;
            }
            if checks.len() == 8
                && let Some(Ok(Some(root))) = checks.join_next().await
            {
                checkouts.insert(root);
            }
            checks.spawn(async move {
                tokio::fs::symlink_metadata(path.join(".git")).await.ok()?;
                let root = git::repo_root_if_any_at(&path).await.ok()??;
                (repo_root_identity(&root) == repo_root_identity(&path)).then_some(path)
            });
        }
        while let Some(result) = checks.join_next().await {
            if let Ok(Some(root)) = result {
                checkouts.insert(root);
            }
        }
    })
    .await;

    let mut counts = HashMap::<PathBuf, u32>::new();
    candidates.retain(|(path, count, enabled)| {
        let path = Path::new(path);
        if *enabled
            && !checkouts.contains(path)
            && let Some(root) = path
                .ancestors()
                .skip(1)
                .find(|root| checkouts.contains(*root))
        {
            let total = counts.entry(root.to_path_buf()).or_default();
            *total = total.saturating_add(*count);
            return false;
        }
        true
    });
    for (path, count, _) in candidates {
        *count = count.saturating_add(counts.get(Path::new(path)).copied().unwrap_or_default());
    }
}

fn collect_worktree_paths(
    covered: &mut Vec<String>,
    enabled_worktrees: &mut Vec<String>,
    result: Result<anyhow::Result<(Vec<PathBuf>, bool)>, tokio::task::JoinError>,
) -> bool {
    let Ok(Ok((paths, enabled))) = result else {
        return false;
    };
    for path in paths
        .into_iter()
        .filter_map(|path| path.into_os_string().into_string().ok())
    {
        if enabled {
            enabled_worktrees.push(path.clone());
        }
        covered.push(path);
    }
    true
}

#[derive(Debug)]
pub(crate) struct ScanFolderPolicyError(pub(crate) String);

impl std::fmt::Display for ScanFolderPolicyError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str(&self.0)
    }
}

impl std::error::Error for ScanFolderPolicyError {}

/// Include or ignore one repository.
///
/// The Store owns the policy. The ignored-path file mirrors it for scan readers.
/// Repeat the request to retry a failed file update or session purge.
pub async fn set_enabled(store: &Store, key: &str, enabled: bool) -> anyhow::Result<bool> {
    let store = store.clone();
    let key = key.to_owned();
    let guard = REPOSITORY_POLICY_LOCK.lock().await;
    // Keep the policy lock until any started blocking write finishes, even if
    // the caller stops waiting.
    tauri::async_runtime::spawn(async move {
        let _guard = guard;
        update_repository_policy(&store, &key, enabled).await
    })
    .await?
}

async fn update_repository_policy(store: &Store, key: &str, enabled: bool) -> anyhow::Result<bool> {
    if let Some(path) = key.strip_prefix("session-folder:") {
        let owned_store = store.clone();
        let path = path.to_owned();
        if enabled {
            let check_path = path.clone();
            let mirrored = tauri::async_runtime::spawn_blocking(move || {
                let mut exclusions = owned_store.excluded_session_folders()?;
                if !exclusions.remove(&check_path) {
                    return Ok(None);
                }
                let mut legacy = load_ignored_paths(owned_store.state_dir())?;
                let mirrored = legacy.remove(&ignored_paths::normalize(&check_path));
                exclusions.extend(legacy);
                exclusions.extend(owned_store.repositories()?.into_iter().filter_map(|repo| {
                    (!repo.enabled)
                        .then_some(repo.repo_root.or(repo.suspected_path))
                        .flatten()
                }));
                anyhow::ensure!(
                    !project_path_is_ignored(&exclusions, &check_path),
                    ScanFolderPolicyError(
                        "Another scan exclusion still covers this folder.".into()
                    )
                );
                Ok::<_, anyhow::Error>(Some(mirrored))
            })
            .await??;
            let Some(mirrored) = mirrored else {
                return Ok(false);
            };
            if mirrored {
                ignored_paths::unignore_path(store.state_dir(), IGNORE_SCOPE, &path).await?;
            }
            let owned_store = store.clone();
            tauri::async_runtime::spawn_blocking(move || {
                owned_store.set_session_folder_enabled(&path, true, &[])
            })
            .await??;
            return Ok(true);
        }
        let listing = session_folder_listing(store, true).await?;
        anyhow::ensure!(
            listing.worktrees_complete,
            ScanFolderPolicyError(
                "Could not check linked worktrees. Check folder access and try again.".into()
            )
        );
        if !listing
            .rows
            .iter()
            .any(|row| row.key == key && !row.is_repository)
        {
            return Ok(false);
        }
        return tauri::async_runtime::spawn_blocking(move || {
            owned_store.set_session_folder_enabled(&path, false, &listing.enabled_worktrees)?;
            purge_ignored_sessions(&owned_store)?;
            Ok(true)
        })
        .await?;
    }
    let owned_store = store.clone();
    let repository_key = key.to_owned();
    let (exists, path) = tauri::async_runtime::spawn_blocking(move || {
        let Some(record) = owned_store
            .repositories()?
            .into_iter()
            .find(|record| record.key == repository_key)
        else {
            return Ok((false, None));
        };
        // Keep scanning disabled until the legacy file also permits it.
        let exists = enabled || owned_store.set_repository_enabled(&repository_key, false)?;
        let path = record
            .repo_root
            .or(record.suspected_path)
            .filter(|_| exists);
        if path.is_some()
            && let Err(error) = load_ignored_paths(owned_store.state_dir())
        {
            // The engine treats read errors as an empty file. Check first so a
            // failed read cannot discard exclusions or report a successful restore.
            if enabled && error.is::<serde_json::Error>() {
                return Err(error.context(format!(
                    "Scanning stays off. Restore a valid copy of {} and try again.",
                    ignored_paths::state_path(owned_store.state_dir()).display()
                )));
            }
            return Err(error);
        }
        Ok::<_, anyhow::Error>((exists, path))
    })
    .await??;
    if !exists {
        return Ok(false);
    }
    if let Some(path) = path.as_deref() {
        if enabled {
            ignored_paths::unignore_path(store.state_dir(), IGNORE_SCOPE, path).await?;
        } else {
            ignored_paths::ignore_path(store.state_dir(), IGNORE_SCOPE, path).await?;
        }
    }
    let store = store.clone();
    let key = key.to_owned();
    if enabled {
        return tauri::async_runtime::spawn_blocking(move || {
            store.set_repository_enabled(&key, true)
        })
        .await?;
    }
    tauri::async_runtime::spawn_blocking(move || purge_ignored_sessions(&store)).await??;
    Ok(true)
}

/// Remove every stored session whose working directory the reader has opted
/// out of, using the same containment test the scan gate applies on the way
/// in. Returns how many rows were removed.
pub fn purge_ignored_sessions(store: &Store) -> anyhow::Result<usize> {
    store.purge_ignored_sessions()
}

/// Distinct, non-empty working directories across the considered sessions.
fn distinct_cwds(sessions: &[crate::store::SessionRecord]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut cwds = Vec::new();
    for session in sessions {
        let Some(cwd) = session.cwd.as_deref() else {
            continue;
        };
        if cwd.is_empty() {
            continue;
        }
        if seen.insert(cwd.to_string()) {
            cwds.push(cwd.to_string());
        }
    }
    cwds
}

struct RefreshAccess<'a> {
    store: &'a Store,
    policy: &'a RepositoryPolicySnapshot,
    consent: StoreConsentGrants<'a>,
}

impl RefreshAccess<'_> {
    fn path(&self, path: &Path) -> ProjectAccessDecision {
        project_path_access(self.store, self.policy, path)
    }

    fn git(&self, path: &Path) -> ProjectAccessDecision {
        git_project_access(self.store, self.policy, path)
    }

    async fn verify(&self, path: &Path) -> bool {
        self.path(path).is_allowed() && verify_dir_access(&self.consent, path).await
    }
}

/// Resolve new roots and carry known repository identity through deferrals.
async fn locate_from_cwds(
    cwds: &[String],
    known: &[RepositoryRecord],
    ignored: &HashSet<String>,
    access: &RefreshAccess<'_>,
) -> (Vec<LocatedRepo>, Vec<RepositoryDeferral>) {
    let mut by_key = HashMap::new();
    let mut deferred = Vec::new();
    let mut resolved = 0;
    let mut known_access = HashMap::new();
    for cwd in cwds {
        if !access.consent.is_current() {
            break;
        }
        if project_path_is_ignored(ignored, cwd) {
            continue;
        }
        let mut defer = |path: &Path, decision| {
            if let Some(path) = reportable_project_deferral(path, decision) {
                deferred.push(RepositoryDeferral {
                    path,
                    source: RepositoryDeferralSource::SessionCwd(cwd.clone()),
                });
            }
        };
        let cwd_path = Path::new(cwd);
        let cwd_access = protected::project_access_decision(cwd_path, &access.policy.granted_dirs);
        defer(cwd_path, cwd_access.clone());
        if let Some((record, root)) = known.iter().find_map(|record| {
            record
                .repo_root
                .as_deref()
                .or(record.suspected_path.as_deref())
                .filter(|root| under(cwd, root))
                .map(|root| (record, Path::new(root)))
        }) {
            let decision = known_access
                .entry(&record.key)
                .or_insert_with(|| access.path(root));
            defer(Path::new(cwd), decision.clone());
            if record.repo_root.is_some() || !decision.is_allowed() {
                if by_key.contains_key(&record.key) {
                    continue;
                }
                let dir_accessible = decision.is_allowed()
                    && (protected::project_access_decision(root, &HashSet::new()).is_allowed()
                        || access.verify(root).await);
                by_key.insert(
                    record.key.clone(),
                    LocatedRepo {
                        remote_url: String::new(),
                        repo_root: root.to_path_buf(),
                        dir_accessible,
                        worktree_count: record.worktree_count,
                        session_count: 0,
                    },
                );
                continue;
            }
        }

        if !cwd_access.is_allowed() {
            continue;
        }
        let cwd = cwd_path;
        if resolved >= MAX_NEW_ROOTS_PER_PASS {
            continue;
        }
        resolved += 1;
        let decision = access.git(cwd);
        if !decision.is_allowed() {
            defer(cwd, decision);
            continue;
        }
        let Ok(root) = git::repo_root_at(cwd).await else {
            continue;
        };
        let root = match guarded_main_repo_root(&root, &|path| access.git(path), &|path| {
            access.path(path)
        })
        .await
        {
            Ok(root) => root,
            Err((path, decision)) => {
                defer(&path, decision);
                continue;
            }
        };
        let key = repo_root_identity(&root);
        if by_key.contains_key(&key) || project_path_is_ignored(ignored, &root.to_string_lossy()) {
            continue;
        }
        let decision = access.git(&root);
        if !decision.is_allowed() {
            defer(&root, decision);
            continue;
        }
        let remote =
            git::preferred_remote_url_at_with_access(&root, &|path| access.git(path).is_allowed())
                .await
                .ok()
                .flatten()
                .unwrap_or_default();
        let dir_accessible = access.verify(&root).await;
        let worktree_count = if access.git(&root).is_allowed() {
            git::worktree_count_at(&root).await
        } else {
            0
        };
        by_key.insert(
            key,
            LocatedRepo {
                remote_url: normalize_remote_url(&remote),
                repo_root: root,
                dir_accessible,
                worktree_count,
                session_count: 0,
            },
        );
    }
    (by_key.into_values().collect(), deferred)
}

/// Attach the per-repository session count, keeping each root's own sessions.
fn count_sessions(
    located: Vec<LocatedRepo>,
    sessions: &[crate::store::SessionRecord],
) -> Vec<(LocatedRepo, String)> {
    located
        .into_iter()
        .map(|mut repo| {
            let root = repo.repo_root.to_string_lossy().to_string();
            repo.session_count = sessions
                .iter()
                .filter(|session| session_belongs_to_repository(session, &root))
                .count() as u32;
            (repo, root)
        })
        .collect()
}

/// Count verified groups by repository root. Old sessions fall back to the CWD.
fn session_belongs_to_repository(session: &crate::store::SessionRecord, root: &str) -> bool {
    if let Some(project_root) = &session.project_root {
        repo_root_identity(Path::new(project_root)) == repo_root_identity(Path::new(root))
    } else {
        session.cwd.as_deref().is_some_and(|cwd| under(cwd, root))
    }
}

/// The owners worth running the forward scan for, busiest first.
fn top_owners(located: &[(LocatedRepo, String)]) -> Vec<String> {
    let mut weight: HashMap<String, u32> = HashMap::new();
    for (repo, _) in located {
        let Some(owner) = git::parse_owner_from_url(&repo.remote_url) else {
            continue;
        };
        *weight.entry(owner).or_insert(0) += repo.session_count.max(1);
    }
    let mut owners: Vec<(String, u32)> = weight.into_iter().collect();
    owners.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    owners
        .into_iter()
        .take(MAX_SCAN_OWNERS)
        .map(|(owner, _)| owner)
        .collect()
}

/// The engine's owner-scoped forward walk, over the common code directories and
/// the reader's declared scan roots.
async fn forward_scan(
    owners: &[String],
    scan_roots: &[PathBuf],
    consent: &StoreConsentGrants<'_>,
) -> (Vec<LocatedRepo>, Vec<DeferredProtectedPath>) {
    let Some(home) = home_dir() else {
        return (Vec::new(), Vec::new());
    };
    let mut located = Vec::new();
    let mut deferred = Vec::new();
    for owner in owners {
        if !consent.is_current() {
            break;
        }
        // `probe_protected: false` — a background pass must never be able to
        // raise the operating system's consent dialog. Roots the user has
        // already granted are walked normally; the rest come back deferred.
        let (repos, skipped) = scan_roots_for_repos(&home, owner, false, scan_roots, consent).await;
        located.extend(repos);
        deferred.extend(skipped);
    }
    (located, deferred)
}

/// Shape one located repository into the record the store keeps.
fn to_record(
    repo: &LocatedRepo,
    sessions: &[crate::store::SessionRecord],
    known: &[RepositoryRecord],
    ignored: &HashSet<String>,
) -> RepositoryRecord {
    let root = repo.repo_root.to_string_lossy().to_string();
    let identity = repo_root_identity(&repo.repo_root);
    let previous = known.iter().find(|record| {
        record.key == identity
            || record
                .repo_root
                .as_deref()
                .or(record.suspected_path.as_deref())
                .is_some_and(|path| repo_root_identity(Path::new(path)) == identity)
    });
    let key = previous
        .map(|record| record.key.clone())
        .unwrap_or(identity);
    let name = parse_repo_name_from_url(&repo.remote_url)
        .or_else(|| previous.map(|record| record.repo_name.clone()))
        .unwrap_or_else(|| {
            repo.repo_root
                .file_name()
                .map(|name| name.to_string_lossy().to_string())
                .unwrap_or_else(|| root.clone())
        });
    let full_name = match git::parse_owner_from_url(&repo.remote_url) {
        Some(owner) => format!("{owner}/{name}"),
        // A clone with no usable remote is still a real repository on this
        // machine; it just has no owner-qualified name to show.
        None => previous
            .map(|record| record.full_name.clone())
            .unwrap_or_else(|| name.clone()),
    };
    let session_count = if repo.session_count > 0 {
        repo.session_count
    } else {
        sessions
            .iter()
            .filter(|session| session_belongs_to_repository(session, &root))
            .count() as u32
    };

    // Selection is the reader's, so a rescan inherits it; a repository seen for
    // the first time starts from the engine's opt-out list.
    let enabled = previous
        .map(|record| record.enabled)
        .unwrap_or_else(|| !project_path_is_ignored(ignored, &root));

    let wsl_distro =
        antiburn_local::platform::environment::environment_from_mounted_path(&repo.repo_root)
            .and_then(|environment| environment.wsl_distro().map(str::to_string));

    RepositoryRecord {
        key,
        repo_name: name,
        full_name,
        status: if repo.dir_accessible {
            "accessible".to_string()
        } else {
            "permission_denied".to_string()
        },
        repo_root: repo.dir_accessible.then(|| root.clone()),
        suspected_path: (!repo.dir_accessible).then_some(root),
        worktree_count: repo.worktree_count,
        session_count,
        wsl_distro,
        enabled,
    }
}

/// True when `path` is `root` or sits beneath it, comparing with `/` on every
/// platform so a Windows working directory still matches its root.
fn under(path: &str, root: &str) -> bool {
    let path = repo_root_identity(Path::new(path));
    let root = repo_root_identity(Path::new(root));
    path == root || path.starts_with(&format!("{root}/"))
}

pub(crate) fn project_path_identity(path: &str) -> String {
    let path = repo_root_identity(Path::new(path));
    #[cfg(target_os = "macos")]
    {
        let path = path.to_lowercase();
        for alias in ["/var", "/tmp", "/etc"] {
            if path == alias
                || path
                    .strip_prefix(alias)
                    .is_some_and(|part| part.starts_with('/'))
            {
                return format!("/private{path}");
            }
        }
        path
    }
    #[cfg(not(target_os = "macos"))]
    path
}

pub(crate) fn is_project_descendant(path: &str, root: &str) -> bool {
    path.strip_prefix(root)
        .is_some_and(|part| part.starts_with('/'))
}

pub(crate) fn project_path_is_ignored(ignored: &HashSet<String>, path: &str) -> bool {
    if ignored.is_empty() {
        return false;
    }
    let path = project_path_identity(path);
    ignored.iter().any(|root| {
        let root = project_path_identity(root);
        path == root || is_project_descendant(&path, &root)
    })
}

#[cfg(test)]
mod policy_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn located(remote: &str, root: &str, sessions: u32) -> (LocatedRepo, String) {
        (
            LocatedRepo {
                remote_url: normalize_remote_url(remote),
                repo_root: PathBuf::from(root),
                dir_accessible: true,
                worktree_count: 1,
                session_count: sessions,
            },
            root.to_string(),
        )
    }

    fn repo_record(key: &str, enabled: bool) -> RepositoryRecord {
        RepositoryRecord {
            key: key.to_string(),
            repo_name: key.to_string(),
            full_name: format!("avery/{key}"),
            status: "accessible".to_string(),
            repo_root: Some(format!("/home/avery/code/{key}")),
            suspected_path: None,
            worktree_count: 1,
            session_count: 0,
            wsl_distro: None,
            enabled,
        }
    }

    fn crowded_remote_repository_fixture() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        let mut native_repo = repo_record("native", true);
        native_repo.repo_root = Some(dir.path().join("native").to_string_lossy().into_owned());
        std::fs::create_dir(native_repo.repo_root.as_ref().unwrap()).unwrap();
        native_repo.session_count = 99;
        let mut wsl_repo = repo_record("wsl", true);
        wsl_repo.repo_root = Some(dir.path().join("wsl").to_string_lossy().into_owned());
        std::fs::create_dir(wsl_repo.repo_root.as_ref().unwrap()).unwrap();
        wsl_repo.wsl_distro = Some("Ubuntu".into());
        wsl_repo.session_count = 99;
        store
            .replace_repositories(&[native_repo.clone(), wsl_repo.clone()])
            .unwrap();
        let session = |environment: &str, id: &str, cwd: &str, epoch| crate::store::SessionRecord {
            key: crate::store::SessionKey::new(environment, "claude-code", id),
            source_kind: "file".into(),
            source_label: format!("file:{environment}:{id}"),
            wsl_distro: (environment == "wsl:ubuntu").then(|| "Ubuntu".into()),
            title: None,
            title_source: None,
            cwd: Some(cwd.into()),
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".into(),
            updated_at_epoch: Some(epoch),
            activity_cursor: String::new(),
            activity_source: "mtime".into(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: None,
        };
        let native_root = native_repo.repo_root.as_deref().unwrap();
        let wsl_root = wsl_repo.repo_root.as_deref().unwrap();
        let mut rows = (0..=MAX_SESSIONS_CONSIDERED)
            .map(|index| {
                session(
                    "ssh:host",
                    &format!("remote-{index}"),
                    native_root,
                    2000 + index as i64,
                )
            })
            .collect::<Vec<_>>();
        rows.extend([
            session("native", "same-id", native_root, 1000),
            session("wsl:ubuntu", "same-id", wsl_root, 1001),
        ]);
        store.upsert_sessions(&rows, &[]).unwrap();
        assert!(
            store
                .recent_sessions(0, MAX_SESSIONS_CONSIDERED)
                .unwrap()
                .iter()
                .all(|row| row.key.remote_host_id().is_some())
        );

        (dir, store)
    }

    #[test]
    fn newer_remote_sessions_do_not_displace_local_repository_counts() {
        let (_dir, store) = crowded_remote_repository_fixture();
        refresh_session_counts(&store).unwrap();

        let counts: HashMap<_, _> = store
            .repositories()
            .unwrap()
            .into_iter()
            .map(|repo| (repo.key, repo.session_count))
            .collect();
        assert_eq!(counts.get("native"), Some(&1));
        assert_eq!(counts.get("wsl"), Some(&1));
        assert_eq!(
            store
                .recent_sessions(0, MAX_SESSIONS_CONSIDERED)
                .unwrap()
                .len(),
            MAX_SESSIONS_CONSIDERED
        );
    }

    #[tokio::test]
    async fn newer_remote_sessions_do_not_displace_local_repository_discovery() {
        let (_dir, store) = crowded_remote_repository_fixture();
        refresh_from_store(&store).await.unwrap();
        let counts: HashMap<_, _> = store
            .repositories()
            .unwrap()
            .into_iter()
            .map(|repo| (repo.repo_name, repo.session_count))
            .collect();
        assert_eq!(counts.len(), 2);
        assert_eq!(counts.get("native"), Some(&1));
        assert_eq!(counts.get("wsl"), Some(&1));
    }

    #[tokio::test]
    async fn a_recovered_suspected_repository_supplies_its_git_owner() {
        let dir = tempfile::TempDir::new().unwrap();
        let root = dir.path().join("project");
        std::fs::create_dir(&root).unwrap();
        for args in [
            &["init"][..],
            &[
                "remote",
                "add",
                "origin",
                "https://github.com/avery/project.git",
            ],
        ] {
            let output = git::run_git_output_at(Some(&root), args, &[])
                .await
                .unwrap();
            assert!(
                output.status.success(),
                "{}",
                String::from_utf8_lossy(&output.stderr)
            );
        }
        let store = Store::open_in_memory(dir.path()).unwrap();
        let policy = store.repository_policy_snapshot().unwrap();
        let access = RefreshAccess {
            store: &store,
            policy: &policy,
            consent: StoreConsentGrants::for_policy(&store, &policy),
        };
        let mut suspected = repo_record(&repo_root_identity(&root), true);
        suspected.repo_root = None;
        suspected.suspected_path = Some(root.to_string_lossy().into_owned());
        let (located, _) = locate_from_cwds(
            &[root.to_string_lossy().into_owned()],
            &[suspected],
            &HashSet::new(),
            &access,
        )
        .await;

        let counted = count_sessions(located, &[]);
        assert_eq!(top_owners(&counted), ["avery"]);
    }

    #[tokio::test]
    async fn an_orphaned_opt_out_surfaces_as_a_disabled_row() {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().join("ingot");
        std::fs::create_dir_all(&repo).unwrap();
        ignored_paths::ignore_path(dir.path(), IGNORE_SCOPE, &repo.to_string_lossy())
            .await
            .unwrap();

        let mut records = vec![repo_record("widgets", true)];
        let ignored = load_ignored_paths(dir.path()).unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        let policy = store.repository_policy_snapshot().unwrap();
        let access = RefreshAccess {
            store: &store,
            policy: &policy,
            consent: StoreConsentGrants::for_policy(&store, &policy),
        };
        surface_orphaned_opt_outs(&mut records, &ignored, &access).await;

        assert_eq!(records.len(), 2);
        let orphan = &records[1];
        assert_eq!(orphan.repo_name, "ingot");
        assert!(!orphan.enabled);
        assert_eq!(orphan.repo_root.as_deref(), Some(&*repo.to_string_lossy()));

        // Idempotent: a second pass sees the row listed and adds nothing.
        let mut again = records.clone();
        surface_orphaned_opt_outs(&mut again, &ignored, &access).await;
        assert_eq!(again.len(), 2);
    }

    /// A disabled repository has no session evidence left (its rows were
    /// purged), but its Settings row must survive a rebuild — it is the only
    /// place the reader can turn it back on.
    #[test]
    fn a_disabled_repository_survives_a_list_rebuild() {
        let mut records = vec![repo_record("widgets", true)];
        retain_disabled(
            &mut records,
            vec![
                repo_record("widgets", true),   // re-located normally
                repo_record("gadgets", false),  // disabled, no evidence left
                repo_record("sprockets", true), // enabled but gone from disk
            ],
        );

        let keys: Vec<&str> = records.iter().map(|record| record.key.as_str()).collect();
        assert_eq!(keys, ["widgets", "gadgets"]);
        // An enabled repository that stopped being discoverable is genuinely
        // gone and must not be resurrected from stale records.
        assert!(!keys.contains(&"sprockets"));
    }

    /// Disabling a repository removes its already-indexed rows immediately;
    /// sessions from other repositories stay.
    #[tokio::test]
    async fn purging_removes_stored_sessions_under_the_opted_out_root() {
        let dir = tempfile::TempDir::new().unwrap();
        let store = crate::store::Store::open_in_memory(dir.path()).unwrap();

        let session = |id: &str, cwd: &str| crate::store::SessionRecord {
            key: crate::store::SessionKey::new("native", "claude-code", id),
            source_kind: "file".to_string(),
            source_label: format!("file:{id}"),
            wsl_distro: None,
            title: None,
            title_source: None,
            cwd: Some(cwd.to_string()),
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".to_string(),
            updated_at_epoch: Some(1_800_000_000),
            activity_cursor: String::new(),
            activity_source: "mtime".to_string(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: None,
        };
        store
            .upsert_sessions(
                &[
                    session("in-widgets", "/home/avery/code/widgets"),
                    session("in-widgets-sub", "/home/avery/code/widgets/src"),
                    session("in-gadgets", "/home/avery/code/gadgets"),
                ],
                &[],
            )
            .unwrap();

        store
            .replace_repositories(&[RepositoryRecord {
                key: "/home/avery/code/widgets".into(),
                repo_name: "widgets".into(),
                full_name: "avery/widgets".into(),
                status: "accessible".into(),
                repo_root: Some("/home/avery/code/widgets".into()),
                suspected_path: None,
                worktree_count: 1,
                session_count: 2,
                wsl_distro: None,
                enabled: false,
            }])
            .unwrap();
        let removed = purge_ignored_sessions(&store).unwrap();

        assert_eq!(removed, 2);
        let remaining = store.recent_sessions(0, 10).unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].key.session_id, "in-gadgets");
    }

    #[tokio::test]
    async fn indexed_checkout_children_roll_up_before_repository_discovery() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        let root = base.join("checkout");
        let child = root.join("docs");
        let excluded = root.join("private");
        let plain = base.join("notes");
        let plain_child = plain.join("current");
        std::fs::create_dir_all(&child).unwrap();
        std::fs::create_dir_all(&plain_child).unwrap();
        let output = git::run_git_output_at(Some(&root), &["init"], &[])
            .await
            .unwrap();
        assert!(output.status.success());
        let folder = |path: &Path, count, enabled| (path.to_str().unwrap().into(), count, enabled);
        let mut rows = vec![
            folder(&root, 2, true),
            folder(&child, 3, true),
            folder(&excluded, 0, false),
            folder(&plain, 1, true),
            folder(&plain_child, 1, true),
        ];

        roll_up_indexed_checkouts(&mut rows, &HashSet::new()).await;

        assert_eq!(
            rows,
            vec![
                folder(&root, 5, true),
                folder(&excluded, 0, false),
                folder(&plain, 1, true),
                folder(&plain_child, 1, true),
            ],
        );
    }

    #[tokio::test]
    async fn session_settings_hide_discovered_dot_directories() {
        let dir = tempfile::Builder::new()
            .prefix("session-settings-")
            .tempdir()
            .unwrap();
        let base = dir.path().canonicalize().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();

        for (id, path) in [
            ("claude", base.join(".claude")),
            ("audit", base.join(".claude/audit")),
            ("project", base.join("project")),
        ] {
            std::fs::create_dir_all(&path).unwrap();
            store.lock().execute(
                "INSERT INTO session(environment_key,agent,session_id,source_kind,source_label,cwd,
                    first_seen_at,last_seen_at,updated_at_epoch)
                 VALUES('native','codex',?1,'file',?1,?2,'synthetic','synthetic',1)",
                rusqlite::params![id, path.to_str().unwrap()],
            ).unwrap();
        }

        let rows = list_session_folders(&store).await.unwrap();
        assert_eq!(
            rows.iter()
                .map(|row| row.repo_name.as_str())
                .collect::<Vec<_>>(),
            ["project"]
        );
    }

    #[tokio::test]
    async fn a_covered_standalone_exclusion_remains_visible_and_can_be_cleared_by_key() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();

        let parent = dir.path().join("project");
        let child = parent.join("notes");
        std::fs::create_dir_all(&child).unwrap();
        let child = child.to_str().unwrap();
        let key = format!("session-folder:{child}");
        let mut repository = repo_record("project", true);
        repository.repo_root = Some(parent.to_str().unwrap().into());
        store.replace_repositories(&[repository]).unwrap();
        store.set_session_folder_enabled(child, false, &[]).unwrap();

        let rows = list_session_folders(&store).await.unwrap();
        assert!(rows.iter().any(|row| row.key == key && !row.enabled));

        assert!(set_enabled(&store, &key, true).await.unwrap());
        assert!(store.excluded_session_folders().unwrap().is_empty());
    }

    #[test]
    fn a_new_standalone_exclusion_cannot_cover_an_enabled_repository() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        let mut repository = repo_record("project", true);
        let child = dir.path().join("project");
        repository.repo_root = Some(child.to_str().unwrap().into());
        store.replace_repositories(&[repository]).unwrap();

        let parent = dir.path().to_str().unwrap();
        assert!(!child.exists());
        assert!(
            store
                .set_session_folder_enabled(parent, false, &[])
                .is_err()
        );
        std::fs::create_dir(child).unwrap();
        assert!(
            store
                .set_session_folder_enabled(parent, false, &[])
                .is_err()
        );
        assert!(store.excluded_session_folders().unwrap().is_empty());
        assert!(store.repositories().unwrap()[0].enabled);
    }

    #[tokio::test]
    async fn a_parent_exclusion_blocks_enabling_its_child() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        let parent = dir.path().join("project");
        let child = parent.join("notes");
        let parent = parent.to_str().unwrap();
        let child = child.to_str().unwrap();
        let key = format!("session-folder:{child}");
        store
            .set_session_folder_enabled(parent, false, &[])
            .unwrap();
        store.set_session_folder_enabled(child, false, &[]).unwrap();

        assert!(set_enabled(&store, &key, true).await.is_err());
        assert!(store.excluded_session_folders().unwrap().contains(child));

        assert!(
            set_enabled(&store, &format!("session-folder:{parent}"), true)
                .await
                .unwrap()
        );
        assert!(set_enabled(&store, &key, true).await.unwrap());
        assert!(store.excluded_session_folders().unwrap().is_empty());
    }

    #[tokio::test]
    async fn excluding_a_repository_with_no_sessions_advances_policy_generation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        store
            .replace_repositories(&[repo_record("widgets", true)])
            .unwrap();
        let before = store.repository_policy_snapshot().unwrap().generation;
        let epoch = store.capture_destructive_write_epoch();

        assert!(set_enabled(&store, "widgets", false).await.unwrap());

        let after = store.repository_policy_snapshot().unwrap().generation;
        assert!(after > before);
        assert_ne!(store.capture_destructive_write_epoch(), epoch);
        assert!(store.recent_sessions(0, 10).unwrap().is_empty());
        assert!(!store.repositories().unwrap()[0].enabled);
    }

    #[tokio::test]
    async fn restoring_a_repository_keeps_its_exclusion_until_the_legacy_file_is_updated() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        let root = dir.path().join("widgets");
        let path = root.to_str().unwrap();
        let mut repository = repo_record("widgets", false);
        repository.repo_root = Some(path.into());
        store.replace_repositories(&[repository]).unwrap();
        ignored_paths::ignore_path(store.state_dir(), IGNORE_SCOPE, path)
            .await
            .unwrap();
        let legacy = ignored_paths::state_path(store.state_dir());
        let saved = std::fs::read(&legacy).unwrap();
        std::fs::write(&legacy, r#"{"orgs":"#).unwrap();

        assert!(set_enabled(&store, "widgets", true).await.is_err());
        assert!(!store.repositories().unwrap()[0].enabled);
        std::fs::write(&legacy, saved).unwrap();
        reconcile_startup_exclusions(&store).unwrap();
        assert!(store.excluded_session_folders().unwrap().is_empty());
        assert!(set_enabled(&store, "widgets", true).await.unwrap());
        assert!(store.repositories().unwrap()[0].enabled);
        assert!(load_ignored_paths(store.state_dir()).unwrap().is_empty());
    }

    #[tokio::test]
    async fn retrying_exclusion_purges_sessions_left_after_an_interrupted_purge() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        let mut repository = repo_record("widgets", true);
        repository.repo_root = Some("/home/avery/code/widgets".into());
        store.replace_repositories(&[repository]).unwrap();

        let left_behind = crate::store::SessionRecord {
            key: crate::store::SessionKey::new("native", "claude-code", "left-behind"),
            source_kind: "file".into(),
            source_label: "file:left-behind".into(),
            wsl_distro: None,
            title: None,
            title_source: None,
            cwd: Some("/home/avery/code/widgets".into()),
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".into(),
            updated_at_epoch: Some(1),
            activity_cursor: String::new(),
            activity_source: "mtime".into(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: None,
        };
        store.upsert_sessions(&[left_behind], &[]).unwrap();
        store
            .lock()
            .execute_batch(
                "CREATE TEMP TRIGGER fail_repository_purge BEFORE DELETE ON session
                 BEGIN SELECT RAISE(ABORT, 'injected repository purge failure'); END;",
            )
            .unwrap();

        let before = store.repository_policy_snapshot().unwrap().generation;
        let error = set_enabled(&store, "widgets", false).await.unwrap_err();

        assert!(
            error
                .to_string()
                .contains("injected repository purge failure")
        );
        let policy = store.repository_policy_snapshot().unwrap();
        assert!(policy.generation > before);
        assert!(policy.ignored_paths.contains("/home/avery/code/widgets"));
        assert!(!store.repositories().unwrap()[0].enabled);
        assert_eq!(store.recent_sessions(0, 10).unwrap().len(), 1);
        assert!(
            load_ignored_paths(store.state_dir())
                .unwrap()
                .contains("/home/avery/code/widgets")
        );
        store
            .lock()
            .execute_batch("DROP TRIGGER fail_repository_purge")
            .unwrap();

        assert!(set_enabled(&store, "widgets", false).await.unwrap());
        assert!(store.recent_sessions(0, 10).unwrap().is_empty());
    }

    #[tokio::test]
    async fn refresh_retries_with_new_policy_after_a_grant_is_revoked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        store.add_scan_root("/home/avery/Documents/work").unwrap();
        store.grant_dir("Documents").unwrap();
        let mut attempts = 0;

        let mut attempt = || {
            let policy = store.repository_policy_snapshot()?;
            attempts += 1;
            if policy.granted_dirs.contains("Documents") {
                store.revoke_dir_grant("Documents")?;
                return store.publish_repository_refresh(
                    policy.generation,
                    &[repo_record("stale", true)],
                    Vec::new(),
                );
            }
            assert!(store.repositories()?.is_empty());
            store.publish_repository_refresh(
                policy.generation,
                &[repo_record("fresh", true)],
                vec![RepositoryDeferral {
                    path: DeferredProtectedPath {
                        cwd: "/home/avery/Documents/work".into(),
                        protected_dir: "Documents".into(),
                    },
                    source: RepositoryDeferralSource::ScanRoot,
                }],
            )
        };
        retry_repository_refresh(|| std::future::ready(attempt()))
            .await
            .unwrap();

        assert_eq!(attempts, 2);
        assert_eq!(store.repositories().unwrap()[0].key, "fresh");
        let deferred = store.deferred_permission_dirs().unwrap();
        assert_eq!(deferred.len(), 1);
        assert_eq!(deferred[0].dir, "Documents");
        assert_eq!(deferred[0].path_count, 1);
    }

    #[tokio::test]
    async fn twice_superseded_refresh_reports_failure_without_publishing() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open_in_memory(dir.path()).unwrap();
        let existing = repo_record("existing", true);
        store
            .replace_repositories(std::slice::from_ref(&existing))
            .unwrap();
        store.grant_dir("Documents").unwrap();
        store.grant_dir("Downloads").unwrap();
        let mut grants = ["Documents", "Downloads"].into_iter();

        let mut attempt = || {
            let policy = store.repository_policy_snapshot()?;
            store.revoke_dir_grant(grants.next().unwrap())?;
            store.publish_repository_refresh(
                policy.generation,
                &[repo_record("stale", true)],
                Vec::new(),
            )
        };
        let error = retry_repository_refresh(|| std::future::ready(attempt()))
            .await
            .unwrap_err();

        assert_eq!(
            error.to_string(),
            "repository refresh was superseded by a policy change"
        );
        assert!(grants.next().is_none());
        let repositories = store.repositories().unwrap();
        assert_eq!(repositories.len(), 1);
        assert_eq!(repositories[0].key, "existing");
        assert!(store.deferred_permission_dirs().unwrap().is_empty());
    }

    #[test]
    fn a_working_directory_matches_its_root_and_its_descendants_only() {
        assert!(under(
            "/home/avery/code/widgets",
            "/home/avery/code/widgets"
        ));
        assert!(under(
            "/home/avery/code/widgets/src/api",
            "/home/avery/code/widgets"
        ));
        assert!(under(
            "/home/avery/code/widgets/",
            "/home/avery/code/widgets"
        ));
        // A sibling whose name merely starts the same must not match.
        assert!(!under(
            "/home/avery/code/widgets-legacy",
            "/home/avery/code/widgets"
        ));
        assert!(!under("/home/avery/code", "/home/avery/code/widgets"));
    }

    #[test]
    fn windows_working_directories_match_their_root() {
        assert!(under(r"C:\work\widgets\src", r"C:\work\widgets"));
        assert!(!under(r"C:\work\widgets-legacy", r"C:\work\widgets"));
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn ignored_paths_match_fixed_macos_aliases_in_both_directions() {
        for alias in ["/var", "/tmp", "/etc"] {
            let ordinary = format!("{alias}/synthetic/project");
            let canonical = format!("/private{ordinary}");
            for (stored, cwd) in [(&ordinary, &canonical), (&canonical, &ordinary)] {
                let ignored = HashSet::from([stored.clone()]);
                assert!(project_path_is_ignored(&ignored, &format!("{cwd}/src")));
                assert!(!project_path_is_ignored(&ignored, &format!("{cwd}-other")));
            }
        }
        assert!(!project_path_is_ignored(
            &HashSet::from(["/various/synthetic".into()]),
            "/private/various/synthetic",
        ));
    }

    #[test]
    fn owners_are_ranked_by_activity_and_capped() {
        let repos = vec![
            located("https://github.com/avery/widgets.git", "/a", 9),
            located("https://github.com/avery/gadgets.git", "/b", 1),
            located("https://github.com/bailey/sprockets.git", "/c", 4),
            located("https://github.com/casey/cogs.git", "/d", 3),
            located("https://github.com/devon/bolts.git", "/e", 2),
            located("https://github.com/emery/nuts.git", "/f", 1),
        ];
        let owners = top_owners(&repos);
        assert_eq!(owners.len(), MAX_SCAN_OWNERS);
        assert_eq!(owners[0], "avery", "10 sessions across two clones");
        assert_eq!(owners[1], "bailey");
    }

    #[test]
    fn a_clone_with_no_remote_contributes_no_owner() {
        let repos = vec![located("", "/a", 3)];
        assert!(top_owners(&repos).is_empty());
    }

    #[test]
    fn session_counts_are_attributed_to_the_root_that_contains_them() {
        let session = |cwd: &str| crate::store::SessionRecord {
            key: crate::store::SessionKey::new("native", "claude-code", cwd),
            source_kind: "file".into(),
            source_label: "/tmp/x.jsonl".into(),
            wsl_distro: None,
            title: None,
            title_source: None,
            cwd: Some(cwd.to_string()),
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".into(),
            updated_at_epoch: Some(1),
            activity_cursor: String::new(),
            activity_source: "mtime".into(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: None,
        };
        let sessions = vec![
            session("/home/avery/code/widgets"),
            session("/home/avery/code/widgets/src"),
            session("/home/avery/code/gadgets"),
        ];
        let counted = count_sessions(
            vec![LocatedRepo {
                remote_url: String::new(),
                repo_root: PathBuf::from("/home/avery/code/widgets"),
                dir_accessible: true,
                worktree_count: 1,
                session_count: 0,
            }],
            &sessions,
        );
        assert_eq!(counted[0].0.session_count, 2);
    }
}
