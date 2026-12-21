//! Codex agent log discovery.
//!
//! Codex stores session logs under `~/.codex/sessions/`.
//! Unlike Claude Code, Codex session directories are not scoped to a
//! specific repo path -- all sessions live in a flat directory.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use crate::discovery::file_pages::{FilePages, is_jsonl};
use crate::discovery::scanner::{self, AgentKind, TitleSource};
use crate::discovery::{
    AgentExplorer, DirectSessionSource, DiscoveryBatch, ResolvedTitle, SessionLog, SessionSource,
    SurfacePaths, TitleLookupKind, WatchRoot, extract_json_string_field, home_dir,
    recent_files_with_exts,
};
use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags, params};
use serde::Deserialize;

use crate::platform::environment::WslEnvironmentInfo;

#[path = "codex_origin.rs"]
mod origin;
pub use origin::{CodexRolloutKind, classify_rollout_origin, first_rollout_kind};
use origin::{HEADER_BYTES, first_rollout_payload};

/// Return ALL directories containing `.jsonl` files under `~/.codex/sessions/`.
///
/// Codex stores session logs in a date-based directory hierarchy:
/// `~/.codex/sessions/YYYY/MM/DD/*.jsonl`. This function recursively
/// traverses the hierarchy to find the leaf directories that actually
/// contain session log files.
///
/// Used by the `backfill` command to scan all sessions regardless of repo.
pub async fn all_log_dirs() -> Vec<PathBuf> {
    let home = match home_dir() {
        Some(h) => h,
        None => return Vec::new(),
    };
    log_dirs_in(&home).await
}

pub struct CodexExplorer;

#[async_trait]
impl AgentExplorer for CodexExplorer {
    async fn discover_recent(&self, _now: i64, _since_secs: i64) -> Vec<SessionLog> {
        let (pages, matches) = native_session_pages(native_store_roots()).await;
        pages.collect(AgentKind::Codex, matches).await
    }

    async fn discover_recent_batches(
        &self,
        agent: AgentKind,
        _now: i64,
        _since_secs: i64,
        batch_size: usize,
        sender: tokio::sync::mpsc::Sender<DiscoveryBatch>,
    ) {
        let (pages, matches) = native_session_pages(native_store_roots()).await;
        pages.send(agent, batch_size, matches, sender).await;
    }

    /// Owns `~/.codex/**` plus `CODEX_HOME` overrides that still nest under
    /// `.codex/sessions/`. Bounded fragments avoid false hits like
    /// `.codex_backup` or `notes.codex.md`.
    ///
    /// Path alone cannot distinguish Codex CLI from the IDE extension.
    /// `session_surface_label` reads the `session_meta.source` field.
    fn owns_path(&self, path_lower: &str) -> bool {
        path_lower.contains("/.codex/") || path_lower.contains(".codex/sessions/")
    }

    fn title_lookup_kind(&self) -> TitleLookupKind {
        TitleLookupKind::Direct
    }

    fn recover_session_id_from_path(&self, file: &Path) -> Option<String> {
        super::codex_subagents::thread_id_from_rollout_path(file)
    }

    /// Resolve from Codex's indexed stores without opening a rollout.
    async fn indexed_session_title(&self, agent_session_id: &str) -> Option<ResolvedTitle> {
        let home = home_dir()?;
        let codex_home = std::env::var("CODEX_HOME").ok().map(PathBuf::from);
        indexed_session_title_in(&home, codex_home.as_deref(), agent_session_id).await
    }

    async fn indexed_session_titles(
        &self,
        agent_session_ids: &[String],
    ) -> HashMap<String, ResolvedTitle> {
        let Some(home) = home_dir() else {
            return HashMap::new();
        };
        let codex_home = std::env::var("CODEX_HOME").ok().map(PathBuf::from);
        indexed_session_titles_in(&home, codex_home.as_deref(), agent_session_ids).await
    }

    fn indexed_title_watch_files(&self, home: &Path) -> Vec<PathBuf> {
        let codex_home = std::env::var("CODEX_HOME").ok().map(PathBuf::from);
        state_db_paths(home, codex_home.as_deref())
            .into_iter()
            .chain(session_index_paths(home, codex_home.as_deref()))
            .collect()
    }

    /// Resolve an exact top-level thread. A filename matches only after the
    /// first header confirms the expected ID and the native origin.
    async fn direct_session_source(&self, session_id: &str) -> DirectSessionSource {
        let dirs = all_log_dirs().await;
        fast_locate(session_id, &dirs)
            .await
            .map_or(DirectSessionSource::Missing, |path| {
                DirectSessionSource::Found(SessionSource::File(path))
            })
    }

    // Codex CLI and the Codex Desktop app / IDE extension share the same
    // `~/.codex/sessions/**` rollout tree — path alone can't tell them
    // apart. Each rollout's first `session_meta` record carries the
    // distinguishing fields: `"source":"cli"` for the TUI/CLI, anything
    // else (`"vscode"`, …) for Desktop / IDE extension.
    // Codex's CLI and IDE/Desktop variants share `~/.codex/sessions/**`,
    // so `surface_paths` exposes the tree under `cli` only and per-session
    // disambiguation comes from the `session_meta.source` content marker.
    // Without content we return `"unknown"` rather than guess.
    fn session_surface_label(
        &self,
        _log: &SessionLog,
        content: Option<&str>,
        _home: &Path,
    ) -> &'static str {
        match content.and_then(session_meta_source) {
            Some("cli") => "cli",
            Some(_) => "ide_desktop",
            // No content available, or no `session_meta.source` field —
            // can't disambiguate from the slug alone.
            None => "unknown",
        }
    }

    /// Shared CLI + IDE/Desktop tree at `~/.codex/sessions/**`. Exposed only
    /// under `cli`; `session_surface_label` flips to `ide_desktop` via the
    /// `session_meta.source` content marker.
    fn surface_paths(&self, home: &Path) -> SurfacePaths {
        SurfacePaths {
            cli: vec![home.join(".codex").join("sessions")],
            ide_desktop: Vec::new(),
            mirror: Vec::new(),
        }
    }

    /// The same `sessions` roots discovery walks, `CODEX_HOME` included.
    fn watch_roots(&self, home: &Path) -> Vec<WatchRoot> {
        let codex_home = std::env::var("CODEX_HOME").ok().map(PathBuf::from);
        codex_session_roots(home, codex_home.as_deref())
            .into_iter()
            .map(WatchRoot::recursive)
            .collect()
    }

    // ---- Orchestration: Codex records each spawned sub-agent as a row in the
    // `thread_spawn_edges` table of `state_5.sqlite` (parent → child), with the
    // child's own rollout in the flat `sessions/` tree. These hooks expose that
    // to the vendor-agnostic orchestration layer; the implementation lives in
    // the `codex_subagents` module.

    fn supports_subagents(&self) -> bool {
        true
    }

    async fn list_subagents(&self, parent_transcript: &Path) -> Vec<PathBuf> {
        super::codex_subagents::list_subagents(parent_transcript).await
    }

    async fn locate_subagent(
        &self,
        parent_transcript: &Path,
        subagent_id: &str,
    ) -> Option<PathBuf> {
        super::codex_subagents::locate_subagent(parent_transcript, subagent_id).await
    }

    fn subagent_id(&self, path: &Path) -> Option<String> {
        super::codex_subagents::subagent_id(path)
    }

    async fn subagent_label(&self, path: &Path) -> String {
        super::codex_subagents::subagent_label(path).await
    }
}

fn native_store_roots() -> Vec<PathBuf> {
    home_dir().map_or_else(Vec::new, |home| {
        let codex_home = std::env::var_os("CODEX_HOME").map(PathBuf::from);
        codex_session_roots(&home, codex_home.as_deref())
    })
}

async fn native_session_pages(
    roots: Vec<PathBuf>,
) -> (FilePages, impl Fn(&Path) -> bool + Send + Sync + 'static) {
    let mut exclusions = Vec::new();
    for root in &roots {
        if let Some(state) = codex_state_path(root) {
            let ids = super::codex_subagents::top_level_excluded_thread_ids_in(&[state]).await;
            exclusions.push((root.clone(), ids));
        }
    }
    let matches = move |path: &Path| {
        is_jsonl(path)
            && !exclusions
                .iter()
                .any(|(root, ids)| path.starts_with(root) && is_excluded_subagent(path, ids))
            && super::codex_subagents::thread_id_from_rollout_path(path)
                .is_none_or(|id| local_top_level_path(path, &id))
    };
    // A resumed thread can have recent activity in an old folder or file.
    (FilePages::new(roots, 0, 16), matches)
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub(super) struct RolloutOrigin {
    /// Thread identity from the first `session_meta`.
    pub thread_id: Option<String>,
    /// Explicit modern parent identity; absent for unattached legacy children.
    pub parent_thread_id: Option<String>,
    /// Whether Codex marks this rollout as spawned rather than user top-level.
    pub subagent: bool,
    pub fork_or_side_chat: bool,
    /// Whether the source is an internal review/guardian/compaction rollout.
    pub internal: bool,
    /// Optional spawned-agent role used as a WSL-safe display label.
    pub role: Option<String>,
    /// Optional spawned-agent nickname, preferred over the generic role.
    pub nickname: Option<String>,
}

/// WSL Codex discovery is rollout-first and derives exclusions from the files
/// themselves. It intentionally never consults `state_5.sqlite` over UNC.
pub async fn discover_recent_in_wsl(
    info: &WslEnvironmentInfo,
    now: i64,
    since_secs: i64,
) -> Vec<SessionLog> {
    let dirs = log_dirs_in(&info.context.home).await;
    let files = recent_files_with_exts(&dirs, now, since_secs, &["jsonl"]).await;
    let mut origins = HashMap::with_capacity(files.len());
    for file in &files {
        origins.insert(file.path.clone(), rollout_origin(&file.path).await);
    }

    files
        .into_iter()
        .filter(|file| {
            origins.get(&file.path).is_some_and(|origin| {
                origin.thread_id.is_some() && !origin.subagent && !origin.internal
            })
        })
        .map(|file| SessionLog {
            agent_type: AgentKind::Codex,
            source: SessionSource::File(file.path),
            updated_at: Some(file.mtime_epoch),
            environment: info.context.environment.clone(),
        })
        .collect()
}

/// Read bounded first-line metadata from a rollout.
pub(super) async fn rollout_origin(path: &Path) -> RolloutOrigin {
    let id = super::codex_subagents::thread_id_from_rollout_path(path);
    read_rollout_first_line(path)
        .await
        .map(|line| parse_rollout_origin(&line, id.as_deref()))
        .unwrap_or_default()
}

/// Check an exact saved rollout path before treating it as a top-level session.
pub async fn is_top_level_rollout(path: &Path, id: &str) -> bool {
    read_rollout_first_line(path)
        .await
        .and_then(|line| first_rollout_kind(&line, id))
        .is_some_and(|kind| kind.is_local_top_level())
}

async fn read_rollout_first_line(path: &Path) -> Option<String> {
    use tokio::io::{AsyncBufReadExt, AsyncReadExt};

    let file = crate::discovery::source_fs::asynchronous::open(path)
        .await
        .ok()?;
    let mut first_line = String::new();
    let mut reader = tokio::io::BufReader::new(file).take(HEADER_BYTES + 1);
    reader.read_line(&mut first_line).await.ok()?;
    (!first_line.is_empty()).then_some(first_line)
}

fn parse_rollout_origin(line: &str, expected_id: Option<&str>) -> RolloutOrigin {
    let Some(payload) = first_rollout_payload(line)
        .filter(|payload| payload.trim_start().starts_with('{'))
        .and_then(|payload| serde_json::from_str::<origin::Payload>(payload).ok())
    else {
        return RolloutOrigin::default();
    };
    let kind = payload.kind(expected_id.unwrap_or(&payload.id));
    let parent_thread_id = match &kind {
        CodexRolloutKind::Spawned(parent) => Some(parent.clone()),
        _ => None,
    };
    let thread_id = (kind != CodexRolloutKind::Unverified).then(|| payload.id.clone());
    let fork_or_side_chat = payload.is_fork_or_side_chat();
    let (role, nickname) = payload.spawn_labels();
    RolloutOrigin {
        thread_id,
        fork_or_side_chat,
        parent_thread_id,
        subagent: matches!(
            kind,
            CodexRolloutKind::Spawned(_) | CodexRolloutKind::Unverified
        ),
        internal: matches!(
            kind,
            CodexRolloutKind::Guardian | CodexRolloutKind::Internal
        ),
        role,
        nickname,
    }
}

fn local_top_level_path(path: &Path, id: &str) -> bool {
    let Ok(file) = crate::discovery::source_fs::open(path) else {
        return false;
    };
    let mut line = String::new();
    BufReader::new(file)
        .take(HEADER_BYTES + 1)
        .read_line(&mut line)
        .is_ok()
        && first_rollout_kind(&line, id).is_some_and(|kind| kind.is_local_top_level())
}

/// Recovers the owning `.codex` directory without consulting process-global
/// home variables, which keeps native and mounted WSL lookups isolated.
pub fn codex_home_from_rollout(path: &Path) -> Option<PathBuf> {
    path.ancestors()
        .find(|ancestor| ancestor.file_name().and_then(|name| name.to_str()) == Some("sessions"))
        .and_then(Path::parent)
        .map(Path::to_path_buf)
}

/// Enumerates rollout leaf directories beneath the same Codex home as `path`.
pub(super) async fn log_dirs_for_rollout(path: &Path) -> Vec<PathBuf> {
    let Some(codex_home) = codex_home_from_rollout(path) else {
        return Vec::new();
    };
    let mut dirs = Vec::new();
    collect_dirs_with_jsonl(&codex_home.join("sessions"), &mut dirs).await;
    dirs.sort();
    dirs
}

/// Reads the latest matching title from the rollout's sibling session index.
/// This path-relative lookup is the WSL alternative to native state SQLite.
pub async fn index_title_for_rollout(path: &Path, session_id: &str) -> Option<String> {
    let codex_home = codex_home_from_rollout(path)?;
    read_session_title_from_index(&codex_home.join("session_index.jsonl"), session_id).await
}

/// Codex thread ids that should not appear in a top-level session list.
///
/// Exposed separately from discovery so a consumer holding records written by
/// an older version can filter them out after the fact.
pub async fn top_level_excluded_thread_ids() -> HashSet<String> {
    super::codex_subagents::top_level_excluded_thread_ids().await
}

/// Keep evidence of an observed database even if its contents cannot be read.
pub enum CodexState<T> {
    Missing,
    Present(std::io::Result<T>),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum CodexThreadState {
    Eligible,
    Excluded,
    Unrecorded,
}

/// Read the state exclusions for one native Codex sessions root.
pub fn codex_state_exclusions_for_root(
    root: &Path,
    deadline: Option<Instant>,
) -> std::io::Result<CodexState<HashSet<String>>> {
    codex_state_path(root).map_or(Ok(CodexState::Missing), |path| {
        super::codex_subagents::scoped_codex_state_exclusions(&path, deadline)
    })
}

/// Check a thread's source in its native state snapshot. A child must match an
/// exact spawn edge and the exact rollout path stored in the same database.
pub fn codex_thread_state_for_root(
    root: &Path,
    id: &str,
    rollout: &Path,
    expected_parent: Option<&str>,
    deadline: Instant,
) -> std::io::Result<CodexState<CodexThreadState>> {
    if rollout == root
        || !rollout.starts_with(root)
        || !crate::platform::environment::DiscoveryEnvironment::from_mounted_path(rollout)
            .is_native()
    {
        return Err(std::io::ErrorKind::PermissionDenied.into());
    }
    codex_state_path(root).map_or(Ok(CodexState::Missing), |path| {
        super::codex_subagents::codex_thread_state_in_db(
            &path,
            id,
            rollout,
            expected_parent,
            deadline,
        )
    })
}

fn codex_state_path(root: &Path) -> Option<PathBuf> {
    root.parent()
        .filter(|_| root.ends_with("sessions"))
        .map(|home| home.join("state_5.sqlite"))
}

/// True when `path` is a spawned sub-agent rollout — its thread id appears as a
/// known excluded Codex sub-agent id. Used to keep sub-agents out of top-level
/// discovery (see [`CodexExplorer::discover_recent`]). A path whose
/// thread id can't be parsed is never excluded (fail-open keeps real sessions).
fn is_excluded_subagent(path: &Path, child_ids: &HashSet<String>) -> bool {
    super::codex_subagents::thread_id_from_rollout_path(path)
        .is_some_and(|id| child_ids.contains(&id))
}

/// Extract the `payload.source` string from the first `session_meta` record
/// in a Codex rollout file. Returns `None` when the marker isn't present
/// (e.g. older rollout format, or the first line isn't a `session_meta`).
///
/// The session_meta record is always the first line of the rollout. The
/// shared substring extractor in [`crate::discovery::extract_json_string_field`] does
/// the field peek without a full JSON parse.
fn session_meta_source(content: &str) -> Option<&str> {
    let first_line = content.lines().next()?;
    if !first_line.contains("\"session_meta\"") {
        return None;
    }
    extract_json_string_field(first_line, "source")
}

/// Extract Codex-specific working-directory hints from rollout JSONL content.
///
/// This intentionally lives in the Codex adapter instead of the generic
/// scanner: Codex function-call arguments are often a JSON-encoded string, and
/// treating every agent's arbitrary string field that way would widen
/// cross-vendor path extraction too much.
pub fn repo_hint_cwds_from_transcript(content: &str) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut candidates = Vec::new();

    for line in content.lines() {
        let Ok(value) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        collect_codex_repo_hints(&value, &mut seen, &mut candidates, 0, false);
    }

    candidates
}

const CODEX_REPO_HINT_MAX_DEPTH: usize = 16;

fn collect_codex_repo_hints(
    value: &serde_json::Value,
    seen: &mut HashSet<String>,
    candidates: &mut Vec<String>,
    depth: usize,
    in_arguments: bool,
) {
    if depth > CODEX_REPO_HINT_MAX_DEPTH {
        return;
    }

    match value {
        serde_json::Value::Object(map) => {
            if in_arguments {
                for key in ["cwd", "workdir", "working_directory"] {
                    if let Some(path) = map.get(key).and_then(|v| v.as_str()) {
                        add_dir_candidate(path, seen, candidates);
                    }
                }
                for key in ["cmd", "command"] {
                    if let Some(command) = map.get(key).and_then(|v| v.as_str()) {
                        collect_command_path_hints(command, seen, candidates);
                    }
                }
            }

            for (key, val) in map {
                let argument_value = matches!(key.as_str(), "arguments" | "input" | "params");
                if let Some(raw) = val.as_str()
                    && argument_value
                    && let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw)
                {
                    collect_codex_repo_hints(&parsed, seen, candidates, depth + 1, true);
                    continue;
                }
                collect_codex_repo_hints(
                    val,
                    seen,
                    candidates,
                    depth + 1,
                    in_arguments || argument_value,
                );
            }
        }
        serde_json::Value::Array(items) => {
            for item in items {
                collect_codex_repo_hints(item, seen, candidates, depth + 1, in_arguments);
            }
        }
        _ => {}
    }
}

fn collect_command_path_hints(
    command: &str,
    seen: &mut HashSet<String>,
    candidates: &mut Vec<String>,
) {
    for segment in command.split("&&").flat_map(|part| part.split(';')) {
        let trimmed = segment.trim();
        if let Some(rest) = trimmed.strip_prefix("cd ") {
            let dir = rest.trim().trim_matches('"').trim_matches('\'');
            add_dir_candidate(dir, seen, candidates);
        }
    }

    for token in command.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                '"' | '\'' | '`' | ',' | ';' | '(' | ')' | '[' | ']' | '{' | '}'
            )
    }) {
        let token = token
            .trim()
            .trim_matches(':')
            .trim_end_matches([':', ',', '.']);
        add_path_candidate(token, seen, candidates);
    }
}

fn add_path_candidate(path: &str, seen: &mut HashSet<String>, candidates: &mut Vec<String>) {
    if !is_absolute_path(path) {
        return;
    }
    add_dir_candidate(path, seen, candidates);

    let path = Path::new(path);
    if looks_like_file(path)
        && let Some(parent) = path.parent()
    {
        add_dir_candidate(&parent.to_string_lossy(), seen, candidates);
    }
}

fn add_dir_candidate(dir: &str, seen: &mut HashSet<String>, candidates: &mut Vec<String>) {
    if is_absolute_path(dir) && seen.insert(dir.to_string()) {
        candidates.push(dir.to_string());
    }
}

fn is_absolute_path(path: &str) -> bool {
    path.starts_with('/')
        || path.as_bytes().get(1) == Some(&b':')
            && path
                .as_bytes()
                .first()
                .is_some_and(|b| b.is_ascii_alphabetic())
}

fn looks_like_file(path: &Path) -> bool {
    path.file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.contains('.'))
}

/// Internal: find Codex session directories under a given home directory.
///
/// Recursively traverses `~/.codex/sessions/` to find directories that
/// contain `.jsonl` files, since Codex uses a date-based hierarchy
/// (YYYY/MM/DD/) rather than flat directories.
///
/// Separated from `log_dirs` for testability -- tests pass a temp directory
/// instead of the real home, avoiding `unsafe` env var manipulation.
async fn log_dirs_in(home: &Path) -> Vec<PathBuf> {
    let codex_home = std::env::var("CODEX_HOME").ok().map(PathBuf::from);
    log_dirs_in_with_codex_home(home, codex_home.as_deref()).await
}

async fn log_dirs_in_with_codex_home(home: &Path, codex_home: Option<&Path>) -> Vec<PathBuf> {
    let session_roots = codex_session_roots(home, codex_home);
    let mut dirs = Vec::new();
    for root in &session_roots {
        collect_dirs_with_jsonl(root, &mut dirs).await;
    }
    dirs.sort();
    dirs.dedup();
    dirs
}

/// The `sessions` roots discovery walks: the real home's, plus `CODEX_HOME`'s
/// when it is set and does not already resolve to the same place. Shared by
/// discovery and [`AgentExplorer::watch_roots`] so a watcher observes exactly
/// what a pass reads.
pub(crate) fn codex_session_roots(home: &Path, codex_home: Option<&Path>) -> Vec<PathBuf> {
    let mut session_roots = vec![home.join(".codex").join("sessions")];
    if let Some(custom_home) = codex_home {
        let candidate = custom_home.join("sessions");
        if !session_roots.contains(&candidate) {
            session_roots.push(candidate);
        }
    }
    session_roots
}

#[cfg(test)]
pub(crate) fn sample_log_path(home: &Path) -> PathBuf {
    home.join(".codex")
        .join("sessions")
        .join("2026")
        .join("01")
        .join("01")
        .join("rollout-2026-01-01-abc.jsonl")
}

/// Recursively collect directories that contain at least one `.jsonl` file.
/// The whole walk runs as one `spawn_blocking` task (mirroring
/// [`crate::discovery::collect_dirs_with_exts`]): the sub-agent badge path resolves Codex
/// ids through `direct_session_source` -> `all_log_dirs`, so a deep
/// `~/.codex/sessions/**` tree must not spawn a blocking micro-task per
/// readdir/stat — that was the pool-spawner contention this fix removes.
async fn collect_dirs_with_jsonl(root: &Path, results: &mut Vec<PathBuf>) {
    let root = root.to_path_buf();
    let found = tokio::task::spawn_blocking(move || {
        let mut found = Vec::new();
        collect_dirs_with_jsonl_blocking(&root, &mut found);
        found
    })
    .await
    .unwrap_or_default();

    results.extend(found);
}

/// Collect directories that directly hold a `.jsonl` file.
fn collect_dirs_with_jsonl_blocking(root: &Path, found: &mut Vec<PathBuf>) {
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        let (subdirs, has_jsonl) = list_dir_jsonl_split(&dir);
        if has_jsonl {
            found.push(dir);
        }
        stack.extend(subdirs);
    }
}

/// Read `dir` once, splitting its entries into subdirectories and whether it
/// directly holds a `.jsonl` file. `(Vec::new(), false)` for a directory that
/// cannot be read (missing, permission denied).
fn list_dir_jsonl_split(dir: &Path) -> (Vec<PathBuf>, bool) {
    let Ok(entries) = crate::discovery::source_fs::read_dir(dir) else {
        return (Vec::new(), false);
    };
    let mut subdirs = Vec::new();
    let mut has_jsonl = false;
    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(file_type) = entry.file_type() else {
            continue;
        };
        if file_type.is_dir() {
            subdirs.push(path);
        } else if file_type.is_file()
            && !has_jsonl
            && path.extension().and_then(|e| e.to_str()) == Some("jsonl")
        {
            has_jsonl = true;
        }
    }
    (subdirs, has_jsonl)
}

async fn indexed_session_title_in(
    home: &Path,
    codex_home: Option<&Path>,
    session_id: &str,
) -> Option<ResolvedTitle> {
    indexed_session_titles_in(home, codex_home, &[session_id.to_string()])
        .await
        .remove(session_id)
}

/// Filename is pinned to the schema version Codex Desktop ships today
/// (`state_5.sqlite`). If a future release writes `state_6.sqlite`, this
/// lookup misses and falls through to the JSONL index — preferable to
/// silently reading from an unverified schema.
fn state_db_paths(home: &Path, codex_home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".codex").join("state_5.sqlite")];
    if let Some(custom_home) = codex_home {
        let candidate = custom_home.join("state_5.sqlite");
        if !paths.contains(&candidate) {
            paths.push(candidate);
        }
    }
    paths
}

/// The state-DB paths resolved against the real home + `CODEX_HOME` override.
/// Exposed for sub-agent (orchestration) lookups, which read the same
/// `state_5.sqlite` for `thread_spawn_edges` / `threads.rollout_path`.
pub(super) fn state_db_paths_resolved() -> Vec<PathBuf> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    let codex_home = std::env::var("CODEX_HOME").ok().map(PathBuf::from);
    state_db_paths(&home, codex_home.as_deref())
}

/// Resolve titles only from the rollout's own store. Mounted stores use JSONL only.
pub async fn indexed_title_for_rollout(path: &Path, session_id: &str) -> Option<ResolvedTitle> {
    indexed_titles_for_rollout_store(path, &[session_id.to_owned()])
        .await
        .remove(session_id)
        .flatten()
}

/// Batch IDs from the same store as `path`. Keep separate results for each store.
/// A `None` entry means the index cleared the title. Omit unknown IDs.
pub async fn indexed_titles_for_rollout_store(
    path: &Path,
    ids: &[String],
) -> HashMap<String, Option<ResolvedTitle>> {
    let Some(home) = codex_home_from_rollout(path) else {
        return HashMap::new();
    };
    let state = crate::platform::environment::DiscoveryEnvironment::from_mounted_path(path)
        .is_native()
        .then(|| home.join("state_5.sqlite"));
    indexed_titles_from_stores(state, [home.join("session_index.jsonl")], ids).await
}

pub(super) async fn session_title_text(path: &Path, session_id: &str) -> Option<String> {
    if let Some(title) = indexed_title_for_rollout(path, session_id).await {
        return Some(title.text);
    }
    scanner::parse_session_metadata(path).await.title
}

#[derive(Default)]
struct StateDbTitles {
    preferred: HashMap<String, ResolvedTitle>,
    fallback: HashMap<String, ResolvedTitle>,
}

enum StateDbTitle {
    Preferred(ResolvedTitle),
    Fallback(ResolvedTitle),
}

fn classify_current_state_title(
    name: Option<String>,
    title: Option<String>,
    first_user_message: Option<String>,
) -> Option<StateDbTitle> {
    if let Some(name) = trimmed_nonempty(name) {
        return Some(StateDbTitle::Preferred(ResolvedTitle::new(
            name,
            TitleSource::UserRename,
        )));
    }

    let title = trimmed_nonempty(title)?;
    let first_user_message = trimmed_nonempty(first_user_message);
    if first_user_message.as_deref() == Some(title.as_str()) {
        Some(StateDbTitle::Fallback(ResolvedTitle::new(
            title,
            TitleSource::FirstMessage,
        )))
    } else {
        Some(StateDbTitle::Preferred(ResolvedTitle::new(
            title,
            TitleSource::AiGenerated,
        )))
    }
}

fn trimmed_nonempty(value: Option<String>) -> Option<String> {
    value
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
}

enum ThreadTitleSchema {
    Current,
    Legacy,
    Unsupported,
}

fn thread_title_schema(conn: &Connection) -> ThreadTitleSchema {
    let Ok(mut statement) = conn.prepare("PRAGMA table_info(threads)") else {
        return ThreadTitleSchema::Unsupported;
    };
    let Ok(rows) = statement.query_map([], |row| row.get::<_, String>(1)) else {
        return ThreadTitleSchema::Unsupported;
    };
    let columns: HashSet<String> = rows.filter_map(Result::ok).collect();
    let has = |column| columns.contains(column);

    if ["id", "name", "title", "first_user_message"]
        .into_iter()
        .all(has)
    {
        ThreadTitleSchema::Current
    } else if columns.len() == 2 && has("id") && has("title") {
        ThreadTitleSchema::Legacy
    } else {
        ThreadTitleSchema::Unsupported
    }
}

fn query_thread_titles(path: &Path, session_ids: &[String]) -> StateDbTitles {
    let Ok(conn) = crate::discovery::source_fs::open_database(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    ) else {
        return StateDbTitles::default();
    };
    let _ = conn.busy_timeout(Duration::from_millis(200));

    match thread_title_schema(&conn) {
        ThreadTitleSchema::Current => query_current_thread_titles(&conn, session_ids),
        ThreadTitleSchema::Legacy => query_legacy_thread_titles(&conn, session_ids),
        ThreadTitleSchema::Unsupported => StateDbTitles::default(),
    }
}

fn query_current_thread_titles(conn: &Connection, session_ids: &[String]) -> StateDbTitles {
    let Ok(mut statement) =
        conn.prepare("SELECT name, title, first_user_message FROM threads WHERE id = ?1 LIMIT 1")
    else {
        return StateDbTitles::default();
    };
    let mut titles = StateDbTitles::default();
    for session_id in session_ids {
        let Ok((name, title, first_user_message)) =
            statement.query_row(params![session_id], |row| {
                Ok((
                    row.get::<_, Option<String>>(0)?,
                    row.get::<_, Option<String>>(1)?,
                    row.get::<_, Option<String>>(2)?,
                ))
            })
        else {
            continue;
        };
        match classify_current_state_title(name, title, first_user_message) {
            Some(StateDbTitle::Preferred(title)) => {
                titles.preferred.insert(session_id.clone(), title);
            }
            Some(StateDbTitle::Fallback(title)) => {
                titles.fallback.insert(session_id.clone(), title);
            }
            None => {}
        }
    }
    titles
}

fn query_legacy_thread_titles(conn: &Connection, session_ids: &[String]) -> StateDbTitles {
    let Ok(mut statement) = conn.prepare("SELECT title FROM threads WHERE id = ?1 LIMIT 1") else {
        return StateDbTitles::default();
    };
    let mut titles = StateDbTitles::default();
    for session_id in session_ids {
        let Ok(title) =
            statement.query_row(params![session_id], |row| row.get::<_, Option<String>>(0))
        else {
            continue;
        };
        if let Some(title) = trimmed_nonempty(title) {
            titles.preferred.insert(
                session_id.clone(),
                ResolvedTitle::new(title, TitleSource::UserRename),
            );
        }
    }
    titles
}

fn session_index_paths(home: &Path, codex_home: Option<&Path>) -> Vec<PathBuf> {
    let mut paths = vec![home.join(".codex").join("session_index.jsonl")];
    if let Some(custom_home) = codex_home {
        let candidate = custom_home.join("session_index.jsonl");
        if !paths.contains(&candidate) {
            paths.push(candidate);
        }
    }
    paths
}

#[derive(Deserialize)]
struct SessionIndexRow {
    id: String,
    thread_name: Option<String>,
}

async fn read_session_title_from_index(path: &Path, session_id: &str) -> Option<String> {
    let path = path.to_owned();
    let id = session_id.to_owned();
    tokio::task::spawn_blocking(move || index_titles(&path)?.get(&id)?.clone())
        .await
        .ok()?
}

async fn indexed_session_titles_in(
    home: &Path,
    codex_home: Option<&Path>,
    session_ids: &[String],
) -> HashMap<String, ResolvedTitle> {
    indexed_titles_from_stores(
        state_db_paths(home, codex_home),
        session_index_paths(home, codex_home),
        session_ids,
    )
    .await
    .into_iter()
    .filter_map(|(id, title)| title.map(|title| (id, title)))
    .collect()
}

async fn indexed_titles_from_stores(
    databases: impl IntoIterator<Item = PathBuf>,
    indexes: impl IntoIterator<Item = PathBuf>,
    session_ids: &[String],
) -> HashMap<String, Option<ResolvedTitle>> {
    let mut resolved = HashMap::new();
    let mut state_fallbacks = HashMap::new();
    for path in databases {
        if !crate::discovery::source_fs::asynchronous::try_exists(&path)
            .await
            .unwrap_or(false)
        {
            continue;
        }
        let ids = session_ids.to_vec();
        let titles = tokio::task::spawn_blocking(move || query_thread_titles(&path, &ids))
            .await
            .unwrap_or_default();
        for (session_id, title) in titles.preferred {
            resolved.entry(session_id).or_insert(Some(title));
        }
        for (session_id, title) in titles.fallback {
            state_fallbacks.entry(session_id).or_insert(title);
        }
    }

    let mut wanted: HashSet<String> = session_ids
        .iter()
        .filter(|session_id| !resolved.contains_key(*session_id))
        .cloned()
        .collect();
    for path in indexes {
        if wanted.is_empty() {
            break;
        }
        let Ok(Some(latest)) = tokio::task::spawn_blocking(move || index_titles(&path)).await
        else {
            continue;
        };
        wanted.retain(|session_id| {
            let Some(text) = latest.get(session_id) else {
                return true;
            };
            resolved.insert(
                session_id.clone(),
                text.clone()
                    .map(|text| ResolvedTitle::new(text, TitleSource::AiGenerated)),
            );
            false
        });
    }
    for (session_id, title) in state_fallbacks {
        resolved.entry(session_id).or_default().get_or_insert(title);
    }
    resolved
}

type IndexTitles = std::sync::Arc<HashMap<String, Option<String>>>;
type CachedIndex = (crate::discovery::SourceStat, IndexTitles);

const INDEX_CACHE_BYTES: usize = 16 * 1024 * 1024;

/// Keep the file size shortcut for small indexes. A larger file can contain
/// many old names, so estimate the space for the latest titles after parsing.
fn latest_titles_fit_cache(titles: &HashMap<String, Option<String>>) -> bool {
    let buckets = titles.capacity().next_power_of_two();
    let table = buckets * (size_of::<(String, Option<String>)>() + 1);
    if table > INDEX_CACHE_BYTES {
        return false;
    }
    let strings = titles
        .iter()
        .map(|(id, title)| id.capacity() + title.as_ref().map_or(0, String::capacity))
        .sum::<usize>();
    table + strings <= INDEX_CACHE_BYTES
}

/// Serialize reads for a store. Check the open handle and the path again after a read.
fn index_titles(path: &Path) -> Option<IndexTitles> {
    use crate::discovery::{SourceStat, source_fs};
    use std::sync::{Arc, LazyLock, Mutex};
    type Store = Arc<Mutex<Option<CachedIndex>>>;
    static STORES: LazyLock<Mutex<HashMap<PathBuf, Store>>> = LazyLock::new(Default::default);
    let store = {
        let mut stores = STORES.lock().ok()?;
        if stores.len() >= 8 && !stores.contains_key(path) {
            stores.clear();
        }
        stores.entry(path.to_owned()).or_default().clone()
    };
    let mut cache = store.lock().ok()?;
    let file = source_fs::open(path).ok()?;
    let stat = SourceStat::from_open_std_file(&file)?;
    if let Some((previous, titles)) = cache.as_ref()
        && previous == &stat
    {
        return Some(titles.clone());
    }
    *cache = None;
    let mut latest = HashMap::new();
    for line in BufReader::new(&file).lines() {
        let Ok(row) = serde_json::from_str::<SessionIndexRow>(&line.ok()?) else {
            continue;
        };
        let title = row
            .thread_name
            .map(|title| title.trim().to_string())
            .filter(|title| !title.is_empty());
        latest.insert(row.id, title);
    }
    if SourceStat::from_open_std_file(&file)? != stat
        || SourceStat::from_open_std_file(&source_fs::open(path).ok()?)? != stat
    {
        return None;
    }
    let titles = Arc::new(latest);
    if stat.identity.is_some()
        && stat.changed_nanos.is_some()
        && stat.modified_nanos.is_some()
        && (stat.size <= INDEX_CACHE_BYTES as u64 || latest_titles_fit_cache(&titles))
    {
        *cache = Some((stat, titles.clone()));
    }
    Some(titles)
}

/// Find the rollout file for a given Codex session UUID by filename suffix.
///
/// Searches every dir in `dirs` (non-recursive — caller already collected the
/// leaf dirs via [`all_log_dirs`]) and returns the first file whose name ends
/// with `-{session_id}.jsonl`.
pub(super) async fn find_session_file_by_id(dirs: &[PathBuf], session_id: &str) -> Option<PathBuf> {
    let suffix = format!("-{session_id}.jsonl");
    let dirs = dirs.to_vec();
    // One blocking task for the whole filename scan, not one per readdir step.
    tokio::task::spawn_blocking(move || {
        for dir in &dirs {
            let Ok(entries) = crate::discovery::source_fs::read_dir(dir) else {
                continue;
            };
            for entry in entries.flatten() {
                let path = entry.path();
                let matches = path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.ends_with(&suffix))
                    .unwrap_or(false);
                if matches {
                    return Some(path);
                }
            }
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// Resolve a rollout by ID without a fallback that could return an excluded
/// or mismatched thread after the first-header check.
async fn fast_locate(session_id: &str, dirs: &[PathBuf]) -> Option<PathBuf> {
    let path = find_session_file_by_id(dirs, session_id).await?;
    if !is_top_level_rollout(&path, session_id).await {
        return None;
    }
    if let Some(home) = codex_home_from_rollout(&path)
        && super::codex_subagents::top_level_excluded_thread_ids_in(&[home.join("state_5.sqlite")])
            .await
            .contains(session_id)
    {
        return None;
    }
    Some(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn automatic_rollout_kind_uses_origin_and_keeps_forks() {
        use CodexRolloutKind::*;
        use serde_json::json;

        for (payload, expected) in [
            (
                json!({"source": "cli", "forked_from_id": "parent"}),
                TopLevel,
            ),
            (
                json!({"source": "vscode", "title": "Review guardian work",
                       "attached_thread": true, "forked_from_id": "parent"}),
                TopLevel,
            ),
            (json!({"source": "exec"}), TopLevel),
            (json!({"thread_source": "user"}), TopLevel),
            (json!({"source": {"future": true}}), Unverified),
            (json!({"source": {"guardian": {}}}), Unverified),
            (
                json!({"source": {"subagent": {"other": "guardian"}}}),
                Guardian,
            ),
            (
                json!({"source": {"subagent": {"other": "guardian"}}, "thread_source": "guardian_review"}),
                Guardian,
            ),
            (
                json!({"source": "vscode", "thread_source": "guardian_review"}),
                Unverified,
            ),
            (
                json!({"source": "vscode", "thread_source": "agent_created_thread"}),
                ClientLabeled,
            ),
            (
                json!({"source": {"subagent": {"other": "guardian"}}, "thread_source": "user"}),
                Unverified,
            ),
            (json!({"source": {"subagent": "review"}}), Internal),
            (json!({"source": {"subagent": "compact"}}), Internal),
            (
                json!({"source": {"subagent": {"approval_review": {}}}}),
                Unverified,
            ),
            (
                json!({"source": {"subagent": {"thread_spawn": {
                    "parent_thread_id": "parent", "agent_role": "reviewer"
                }}}}),
                Spawned("parent".into()),
            ),
            (json!({"source": "subagent"}), Unverified),
            (json!({"thread_source": "subagent"}), Unverified),
            (json!({"parentThreadId": "parent"}), Unverified),
            (
                json!({"source": {"subagent": {"other": "guardian", "thread_spawn": {"parent_thread_id": "parent"}}}}),
                Unverified,
            ),
            (
                json!({"source": {"subagent": {"thread_spawn": ["parent", null, null]}}}),
                Unverified,
            ),
        ] {
            let mut payload = payload;
            payload["id"] = json!("thread");
            let payload = payload.to_string();
            assert_eq!(
                classify_rollout_origin(&payload, "thread"),
                expected,
                "{payload}"
            );
            assert_eq!(classify_rollout_origin(&payload, "other"), Unverified);
        }
    }

    #[test]
    fn modern_rollout_origin_reads_parent_role_and_nickname() {
        let line = r#"{"type":"session_meta","payload":{"id":"019e0000-0000-7000-8000-000000000001","source":{"subagent":{"thread_spawn":{"parent_thread_id":"019e0000-0000-7000-8000-000000000000","agent_role":"explorer","agent_nickname":"Scout"}}}}}"#;
        let origin = parse_rollout_origin(line, None);
        assert_eq!(
            origin.parent_thread_id.as_deref(),
            Some("019e0000-0000-7000-8000-000000000000")
        );
        assert_eq!(origin.role.as_deref(), Some("explorer"));
        assert_eq!(origin.nickname.as_deref(), Some("Scout"));
        assert!(origin.subagent);
        assert!(!origin.internal);
    }

    #[test]
    fn unparented_legacy_subagent_stays_unattached_and_internal_sources_are_hidden() {
        let child = parse_rollout_origin(
            r#"{"type":"session_meta","payload":{"id":"child","source":{"subagent":{"legacy":true}}}}"#,
            None,
        );
        assert!(child.parent_thread_id.is_none());

        for source in [r#"{"other":"guardian"}"#, r#""review""#, r#""compact""#] {
            let line = format!(
                r#"{{"type":"session_meta","payload":{{"id":"internal","source":{{"subagent":{source}}}}}}}"#
            );
            assert!(parse_rollout_origin(&line, None).internal, "{source}");
        }
    }

    #[tokio::test]
    async fn originating_session_index_uses_latest_name() {
        let home = TempDir::new().unwrap();
        let codex = home.path().join(".codex");
        let rollout = codex
            .join("sessions/2026/07/01")
            .join("rollout-2026-07-01T00-00-00-019e0000-0000-7000-8000-000000000001.jsonl");
        tokio::fs::create_dir_all(rollout.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(
            codex.join("session_index.jsonl"),
            "{\"id\":\"thread\",\"thread_name\":\"Old\"}\n{\"id\":\"thread\",\"thread_name\":\"Latest\"}\n",
        )
        .await
        .unwrap();
        assert_eq!(
            index_title_for_rollout(&rollout, "thread").await.as_deref(),
            Some("Latest")
        );
    }

    #[test]
    fn large_index_reuses_only_a_compact_set_of_latest_titles() {
        use std::io::Write;
        use std::sync::Arc;

        let home = TempDir::new().unwrap();
        let path = home.path().join("session_index.jsonl");
        let name = "a".repeat(4096);
        let write_index = |distinct: bool| {
            let mut file = std::io::BufWriter::new(std::fs::File::create(&path).unwrap());
            for i in 0..=INDEX_CACHE_BYTES / name.len() {
                let id = if distinct { i } else { 0 };
                writeln!(file, r#"{{"id":"{id}","thread_name":"{name}"}}"#).unwrap();
            }
            writeln!(file, r#"{{"id":"0","thread_name":""}}"#).unwrap();
            file.flush().unwrap();
        };
        write_index(false);
        let compact = index_titles(&path).unwrap();
        assert_eq!(compact["0"], None);
        assert!(Arc::ptr_eq(&compact, &index_titles(&path).unwrap()));

        write_index(true);
        let first = index_titles(&path).unwrap();
        let second = index_titles(&path).unwrap();
        assert_eq!(first["1"].as_deref(), Some(name.as_str()));
        assert_eq!(second["1"], first["1"]);
        assert!(!Arc::ptr_eq(&first, &second));
    }

    #[test]
    fn index_generation_tracks_renames_clears_replacement_and_store_identity() {
        use std::io::Write;
        let a = TempDir::new().unwrap();
        let b = TempDir::new().unwrap();
        let first = a.path().join("session_index.jsonl");
        let second = b.path().join("session_index.jsonl");
        let row = |title: &str| format!("{{\"id\":\"same\",\"thread_name\":\"{title}\"}}\n");
        std::fs::write(&first, row("old")).unwrap();
        std::fs::write(&second, row("two")).unwrap();
        let initial = index_titles(&first).unwrap();
        assert_eq!(initial["same"].as_deref(), Some("old"));
        assert!(std::sync::Arc::ptr_eq(
            &initial,
            &index_titles(&first).unwrap()
        ));
        assert_eq!(
            index_titles(&second).unwrap()["same"].as_deref(),
            Some("two")
        );
        let mut file = std::fs::OpenOptions::new()
            .append(true)
            .open(&first)
            .unwrap();
        file.write_all(row("new").as_bytes()).unwrap();
        assert_eq!(
            index_titles(&first).unwrap()["same"].as_deref(),
            Some("new")
        );
        file.write_all(row("").as_bytes()).unwrap();
        assert_eq!(index_titles(&first).unwrap()["same"], None);
        drop(file);
        let prior_time = std::fs::metadata(&first).unwrap().modified().unwrap();
        let replacement = a.path().join("replacement");
        std::fs::write(&replacement, [row("old"), row(""), row("end")].concat()).unwrap();
        std::fs::File::options()
            .write(true)
            .open(&replacement)
            .unwrap()
            .set_modified(prior_time)
            .unwrap();
        std::fs::remove_file(&first).unwrap();
        std::fs::rename(replacement, &first).unwrap();
        assert_eq!(
            index_titles(&first).unwrap()["same"].as_deref(),
            Some("end")
        );
        std::fs::remove_file(&first).unwrap();
        assert!(index_titles(&first).is_none());
        assert_eq!(
            index_titles(&second).unwrap()["same"].as_deref(),
            Some("two")
        );
    }

    #[test]
    fn title_watch_files_include_the_state_database_and_jsonl_index() {
        let home = TempDir::new().unwrap();
        let codex = home.path().join(".codex");

        let files = CodexExplorer.indexed_title_watch_files(home.path());

        assert!(files.contains(&codex.join("state_5.sqlite")));
        assert!(files.contains(&codex.join("session_index.jsonl")));
    }

    /// The top-level by-ID lookup must use the same header as file discovery.
    #[tokio::test]
    async fn fast_locate_excludes_children_and_finds_top_level() {
        let day = TempDir::new().unwrap();
        let top = "019e0000-0000-7000-8000-000000000001";
        let child = "019e0000-0000-7000-8000-000000000002";
        let top_path = day
            .path()
            .join(format!("rollout-2026-05-28T11-13-02-{top}.jsonl"));
        let child_path = day
            .path()
            .join(format!("rollout-2026-05-28T11-13-02-{child}.jsonl"));
        let request = format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta", "payload": {"id": top, "source": "cli"}
            })
        );
        let reviewer = format!(
            "{}\n",
            serde_json::json!({
                "type": "session_meta", "payload": {"id": child, "source": {"subagent": {"other": "guardian"}}}
            })
        );
        tokio::fs::write(&top_path, format!("{request}{reviewer}"))
            .await
            .unwrap();
        tokio::fs::write(&child_path, reviewer).await.unwrap();

        let dirs = [day.path().to_path_buf()];

        assert!(fast_locate(child, &dirs).await.is_none());
        assert_eq!(fast_locate(top, &dirs).await, Some(top_path));
        assert!(fast_locate("unknown", &dirs).await.is_none());
    }

    #[tokio::test]
    async fn test_log_dirs_finds_directories_with_jsonl_files() {
        let home = TempDir::new().unwrap();
        let sessions_dir = home.path().join(".codex").join("sessions");

        let day1 = sessions_dir.join("2026").join("02").join("10");
        let day2 = sessions_dir.join("2026").join("02").join("09");
        tokio::fs::create_dir_all(&day1).await.unwrap();
        tokio::fs::create_dir_all(&day2).await.unwrap();
        tokio::fs::write(day1.join("session-abc.jsonl"), "{}")
            .await
            .unwrap();
        tokio::fs::write(day2.join("session-def.jsonl"), "{}")
            .await
            .unwrap();

        let result = log_dirs_in(home.path()).await;

        assert_eq!(result.len(), 2);
        assert!(result.contains(&day1));
        assert!(result.contains(&day2));
    }

    #[tokio::test]
    async fn test_log_dirs_skips_empty_directories() {
        let home = TempDir::new().unwrap();
        let sessions_dir = home.path().join(".codex").join("sessions");

        // Directory with jsonl file
        let day1 = sessions_dir.join("2026").join("02").join("10");
        tokio::fs::create_dir_all(&day1).await.unwrap();
        tokio::fs::write(day1.join("session.jsonl"), "{}")
            .await
            .unwrap();

        // Empty directory (no jsonl files)
        let day2 = sessions_dir.join("2026").join("02").join("09");
        tokio::fs::create_dir_all(&day2).await.unwrap();

        let result = log_dirs_in(home.path()).await;

        assert_eq!(result.len(), 1);
        assert_eq!(result[0], day1);
    }

    #[tokio::test]
    async fn test_log_dirs_returns_empty_when_sessions_dir_missing() {
        let home = TempDir::new().unwrap();
        // Don't create .codex/sessions/

        let result = log_dirs_in(home.path()).await;

        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn test_log_dirs_ignores_non_jsonl_files() {
        let home = TempDir::new().unwrap();
        let sessions_dir = home.path().join(".codex").join("sessions");
        let day_dir = sessions_dir.join("2026").join("01").join("01");
        tokio::fs::create_dir_all(&day_dir).await.unwrap();

        // Only a .txt file, no .jsonl
        tokio::fs::write(day_dir.join("not-a-session.txt"), "content")
            .await
            .unwrap();

        let result = log_dirs_in(home.path()).await;

        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn test_log_dirs_finds_flat_and_nested_dirs() {
        let home = TempDir::new().unwrap();
        let sessions_dir = home.path().join(".codex").join("sessions");

        // Nested date directory
        let nested = sessions_dir.join("2026").join("02").join("10");
        tokio::fs::create_dir_all(&nested).await.unwrap();
        tokio::fs::write(nested.join("session.jsonl"), "{}")
            .await
            .unwrap();

        // Flat directory at top level (in case Codex format changes)
        let flat = sessions_dir.join("flat-session");
        tokio::fs::create_dir_all(&flat).await.unwrap();
        tokio::fs::write(flat.join("session.jsonl"), "{}")
            .await
            .unwrap();

        let result = log_dirs_in(home.path()).await;

        assert_eq!(result.len(), 2);
        assert!(result.contains(&nested));
        assert!(result.contains(&flat));
    }

    #[tokio::test]
    async fn test_log_dirs_graceful_when_codex_dir_missing() {
        // If ~/.codex/ does not exist at all, log_dirs should return
        // an empty Vec, not error.
        let home = TempDir::new().unwrap();
        // Don't create .codex/ at all

        let result = log_dirs_in(home.path()).await;
        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn test_log_dirs_empty_sessions_directory() {
        let home = TempDir::new().unwrap();
        let sessions_dir = home.path().join(".codex").join("sessions");
        tokio::fs::create_dir_all(&sessions_dir).await.unwrap();
        // Sessions dir exists but is empty

        let result = log_dirs_in(home.path()).await;

        assert!(result.is_empty());
    }

    #[tokio::test]
    async fn test_log_dirs_supports_codex_home_override() {
        let home = TempDir::new().unwrap();
        let codex_home = TempDir::new().unwrap();
        let override_day = codex_home
            .path()
            .join("sessions")
            .join("2026")
            .join("02")
            .join("10");
        tokio::fs::create_dir_all(&override_day).await.unwrap();
        tokio::fs::write(override_day.join("zed-session.jsonl"), "{}")
            .await
            .unwrap();

        let result = log_dirs_in_with_codex_home(home.path(), Some(codex_home.path())).await;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0], override_day);
    }

    #[tokio::test]
    async fn test_log_dirs_dedupes_default_and_override_roots() {
        let home = TempDir::new().unwrap();
        let shared_home = home.path().join(".codex");
        let day = shared_home
            .join("sessions")
            .join("2026")
            .join("02")
            .join("10");
        tokio::fs::create_dir_all(&day).await.unwrap();
        tokio::fs::write(day.join("session.jsonl"), "{}")
            .await
            .unwrap();

        let result = log_dirs_in_with_codex_home(home.path(), Some(&shared_home)).await;
        assert_eq!(result.len(), 1);
        assert_eq!(result[0], day);
    }

    #[tokio::test]
    async fn file_pages_include_resumed_threads_in_old_day_directories() {
        let home = TempDir::new().unwrap();
        let roots = codex_session_roots(home.path(), None);
        let day_dir = roots[0].join("2020/02/01");
        tokio::fs::create_dir_all(&day_dir).await.unwrap();
        let now = 1_800_000_000;
        let since_secs = 30 * 86_400;
        let cutoff = now - since_secs;
        let resumed = day_dir.join("rollout-resumed.jsonl");
        let idle = day_dir.join("rollout-idle.jsonl");
        tokio::fs::write(&resumed, "{}").await.unwrap();
        tokio::fs::write(&idle, "{}").await.unwrap();
        crate::discovery::set_file_mtime(&resumed, cutoff);
        crate::discovery::set_file_mtime(&idle, cutoff - 1);

        let (pages, matches) = native_session_pages(roots).await;
        let logs = pages.collect(AgentKind::Codex, matches).await;
        assert_eq!(logs.len(), 2);
        assert!(logs.iter().any(|log| {
            matches!(&log.source, SessionSource::File(path) if path == &idle)
                && log.updated_at == Some(cutoff - 1)
        }));
    }

    #[test]
    fn codex_repo_hints_extract_stringified_arguments_workdir() {
        let content = r#"{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"pnpm test\",\"workdir\":\"/Users/foo/Developer/Workspace/core-api\"}"}"#;

        let candidates = repo_hint_cwds_from_transcript(content);

        assert_eq!(
            candidates,
            vec!["/Users/foo/Developer/Workspace/core-api".to_string()]
        );
    }

    #[test]
    fn codex_repo_hints_work_for_cli_rollout_arguments() {
        let content = [
            r#"{"type":"session_meta","payload":{"id":"sid","cwd":"/Users/foo/Developer","source":"cli"}}"#,
            r#"{"type":"response_item","payload":{"type":"function_call","name":"shell","arguments":"{\"command\":\"cargo test\",\"workdir\":\"/Users/foo/Developer/Workspace/core-api\"}"}}"#,
        ]
        .join("\n");

        let candidates = repo_hint_cwds_from_transcript(&content);

        assert_eq!(
            candidates,
            vec!["/Users/foo/Developer/Workspace/core-api".to_string()]
        );
    }

    #[test]
    fn codex_repo_hints_extract_cmd_absolute_file_parent() {
        let content = r#"{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"sed -n '1,80p' /Users/foo/Developer/Workspace/core-ui/src/App.tsx\"}"}"#;

        let candidates = repo_hint_cwds_from_transcript(content);

        assert_eq!(
            candidates,
            vec![
                "/Users/foo/Developer/Workspace/core-ui/src/App.tsx".to_string(),
                "/Users/foo/Developer/Workspace/core-ui/src".to_string(),
            ]
        );
    }

    #[test]
    fn codex_repo_hints_preserve_dotted_command_directory() {
        let content = r#"{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"ls /Users/foo/Developer/my.repo\"}"}"#;

        let candidates = repo_hint_cwds_from_transcript(content);

        assert_eq!(
            candidates,
            vec![
                "/Users/foo/Developer/my.repo".to_string(),
                "/Users/foo/Developer".to_string(),
            ]
        );
    }

    #[test]
    fn codex_repo_hints_preserve_dotted_workdir_directory() {
        let content = r#"{"type":"function_call","name":"shell","arguments":"{\"cmd\":\"git status --short\",\"workdir\":\"/Users/foo/Developer/my.repo\"}"}"#;

        let candidates = repo_hint_cwds_from_transcript(content);

        assert_eq!(candidates, vec!["/Users/foo/Developer/my.repo".to_string()]);
    }

    #[test]
    fn codex_repo_hints_empty_without_repo_evidence_for_cli_and_app() {
        let content = [
            r#"{"type":"session_meta","payload":{"id":"cli-sid","cwd":"/Users/foo/Developer","source":"cli"}}"#,
            r#"{"type":"session_meta","payload":{"id":"app-sid","cwd":"/Users/foo/Developer","source":"vscode"}}"#,
        ]
        .join("\n");

        let candidates = repo_hint_cwds_from_transcript(&content);

        assert!(candidates.is_empty());
    }

    fn seed_legacy_state_db(path: &Path, rows: &[(&str, &str)]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch("CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT NOT NULL);")
            .unwrap();
        for (id, title) in rows {
            conn.execute(
                "INSERT INTO threads (id, title) VALUES (?1, ?2)",
                params![id, title],
            )
            .unwrap();
        }
    }

    fn seed_current_state_db(path: &Path, rows: &[(&str, Option<&str>, &str, &str)]) {
        let conn = Connection::open(path).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (\
                 id TEXT PRIMARY KEY,\
                 name TEXT,\
                 title TEXT NOT NULL,\
                 first_user_message TEXT NOT NULL\
             );",
        )
        .unwrap();
        for (id, name, title, first_user_message) in rows {
            conn.execute(
                "INSERT INTO threads (id, name, title, first_user_message) \
                 VALUES (?1, ?2, ?3, ?4)",
                params![id, name, title, first_user_message],
            )
            .unwrap();
        }
    }

    #[tokio::test]
    async fn legacy_state_title_remains_a_user_rename() {
        let home = TempDir::new().unwrap();
        let codex_dir = home.path().join(".codex");
        tokio::fs::create_dir_all(&codex_dir).await.unwrap();
        seed_legacy_state_db(
            &codex_dir.join("state_5.sqlite"),
            &[("11111111-aaaa-bbbb-cccc-222222222222", "renamed by user")],
        );
        let title =
            indexed_session_title_in(home.path(), None, "11111111-aaaa-bbbb-cccc-222222222222")
                .await;
        assert_eq!(
            title,
            Some(ResolvedTitle::new(
                "renamed by user",
                TitleSource::UserRename
            ))
        );
    }

    #[tokio::test]
    async fn legacy_state_title_skips_blank_titles() {
        let home = TempDir::new().unwrap();
        let codex_dir = home.path().join(".codex");
        tokio::fs::create_dir_all(&codex_dir).await.unwrap();
        seed_legacy_state_db(
            &codex_dir.join("state_5.sqlite"),
            &[("33333333-aaaa-bbbb-cccc-444444444444", "   ")],
        );
        let title =
            indexed_session_title_in(home.path(), None, "33333333-aaaa-bbbb-cccc-444444444444")
                .await;
        assert!(title.is_none());
    }

    #[tokio::test]
    async fn partial_state_schema_does_not_claim_a_user_rename() {
        let home = TempDir::new().unwrap();
        let codex_dir = home.path().join(".codex");
        tokio::fs::create_dir_all(&codex_dir).await.unwrap();
        let conn = Connection::open(codex_dir.join("state_5.sqlite")).unwrap();
        conn.execute_batch(
            "CREATE TABLE threads (\
                 id TEXT PRIMARY KEY,\
                 title TEXT NOT NULL,\
                 future_title_kind TEXT NOT NULL\
             );\
             INSERT INTO threads (id, title, future_title_kind)\
             VALUES ('partial', 'Generated title', 'generated');",
        )
        .unwrap();
        drop(conn);

        let title = indexed_session_title_in(home.path(), None, "partial").await;

        assert!(title.is_none());
    }

    #[test]
    fn explorer_recovers_the_canonical_thread_id_from_a_rollout_path() {
        let session_id = "01a01251-9875-7121-ac24-0d99fd8ccbe1";
        let path = PathBuf::from(format!(
            "/home/avery/.codex/sessions/2026/08/18/rollout-2026-08-18T10-42-12-{session_id}.jsonl"
        ));

        assert_eq!(
            CodexExplorer.recover_session_id_from_path(&path).as_deref(),
            Some(session_id)
        );
    }

    #[tokio::test]
    async fn scoped_titles_keep_duplicate_thread_ids_in_their_own_stores() {
        let home = TempDir::new().unwrap();
        for name in ["default", "override"] {
            let store = home.path().join(name);
            tokio::fs::create_dir_all(store.join("sessions"))
                .await
                .unwrap();
            seed_current_state_db(
                &store.join("state_5.sqlite"),
                &[("thread", Some(name), "prompt", "prompt")],
            );
            tokio::fs::write(
                store.join("session_index.jsonl"),
                "{\"id\":\"thread\",\"thread_name\":\"stale\"}\n",
            )
            .await
            .unwrap();
        }
        for name in ["override", "default"] {
            let path = home.path().join(name).join("sessions/rollout.jsonl");
            assert_eq!(
                indexed_title_for_rollout(&path, "thread").await,
                Some(ResolvedTitle::new(name, TitleSource::UserRename))
            );
        }
    }

    #[tokio::test]
    async fn indexed_title_batch_reads_stores_once_and_keeps_precedence() {
        let home = TempDir::new().unwrap();
        let codex_dir = home.path().join(".codex");
        tokio::fs::create_dir_all(&codex_dir).await.unwrap();
        seed_current_state_db(
            &codex_dir.join("state_5.sqlite"),
            &[
                (
                    "renamed",
                    Some("Reader rename"),
                    "Original request",
                    "Original request",
                ),
                (
                    "generated",
                    None,
                    "State generated name",
                    "Original generated request",
                ),
                (
                    "indexed",
                    None,
                    "Raw indexed request",
                    "Raw indexed request",
                ),
                (
                    "fallback",
                    None,
                    "Raw fallback request",
                    "Raw fallback request",
                ),
            ],
        );
        tokio::fs::write(
            codex_dir.join("session_index.jsonl"),
            concat!(
                r#"{"id":"renamed","thread_name":"Generated name"}"#,
                "\n",
                r#"{"id":"generated","thread_name":"Stale generated name"}"#,
                "\n",
                r#"{"id":"indexed","thread_name":"Old generated name"}"#,
                "\n",
                r#"{"id":"ignored","thread_name":"Not requested"}"#,
                "\n",
                r#"{"id":"indexed","thread_name":"Latest generated name"}"#,
                "\n",
                r#"{"id":"cleared","thread_name":"Old generated name"}"#,
                "\n",
                r#"{"id":"cleared","thread_name":null}"#,
                "\n",
            ),
        )
        .await
        .unwrap();

        let titles = indexed_session_titles_in(
            home.path(),
            None,
            &[
                "renamed".into(),
                "generated".into(),
                "indexed".into(),
                "fallback".into(),
                "cleared".into(),
                "missing".into(),
            ],
        )
        .await;
        assert_eq!(
            titles.get("renamed"),
            Some(&ResolvedTitle::new(
                "Reader rename",
                TitleSource::UserRename
            ))
        );
        assert_eq!(
            titles.get("generated"),
            Some(&ResolvedTitle::new(
                "State generated name",
                TitleSource::AiGenerated
            ))
        );
        assert_eq!(
            titles.get("indexed"),
            Some(&ResolvedTitle::new(
                "Latest generated name",
                TitleSource::AiGenerated
            ))
        );
        assert_eq!(
            titles.get("fallback"),
            Some(&ResolvedTitle::new(
                "Raw fallback request",
                TitleSource::FirstMessage
            ))
        );
        assert!(!titles.contains_key("ignored"));
        assert!(!titles.contains_key("cleared"));
        assert!(!titles.contains_key("missing"));
    }

    #[test]
    fn is_excluded_subagent_drops_only_known_children() {
        let child = "019e0000-0000-7000-8000-000000000001";
        let parent = "019e6c24-5ad0-7610-8d65-fae1fd70b5d3";
        let mut child_ids = HashSet::new();
        child_ids.insert(child.to_string());

        let child_path = PathBuf::from(format!(
            "/s/2026/05/28/rollout-2026-05-28T11-13-02-{child}.jsonl"
        ));
        let parent_path = PathBuf::from(format!(
            "/s/2026/05/28/rollout-2026-05-28T11-13-02-{parent}.jsonl"
        ));

        // The spawned child is excluded; the parent (not a child id) is kept.
        assert!(is_excluded_subagent(&child_path, &child_ids));
        assert!(!is_excluded_subagent(&parent_path, &child_ids));
        // A non-UUID name fails open (kept), and an empty set excludes nothing.
        assert!(!is_excluded_subagent(
            &PathBuf::from("/s/notes.jsonl"),
            &child_ids
        ));
        assert!(!is_excluded_subagent(&child_path, &HashSet::new()));
    }
}
