//! Cursor agent log discovery.
//!
//! Cursor stores sessions in a few different local formats:
//! - Legacy/VS Code style `chatSessions/*.json`
//! - Agent transcript JSONL files under `~/.cursor/projects/*/agent-transcripts/**`
//! - Desktop composer state split across `workspaceStorage/*` and `globalStorage/state.vscdb`

use std::collections::{HashMap, HashSet};
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};
use std::time::{Duration, UNIX_EPOCH};

use async_trait::async_trait;
use rusqlite::{Connection, OpenFlags, params};
use serde_json::{Value, json};

mod claimed;
mod composer_index;
pub use claimed::claimed_source;
#[cfg(test)]
#[path = "cursor/tests/composer_integration_tests.rs"]
mod composer_tests;
mod headers;
mod json_encoding;

#[cfg(test)]
use self::composer_index::cursor_native_tool_fields;
pub use self::composer_index::{
    ComposerCheckpoint, ComposerIndexPage, ComposerLocator, read_composer_index_page,
};
use self::composer_index::{
    DesktopComposer, cursor_composer_bubble_line, cursor_kv_text, cursor_workspace,
    discover_cursor_batches, fetch_composer_last_updated_at_ms, indexed_composer_owner,
    parse_workspace_json_path, query_indexed_composers,
};
use self::headers::read_cursor_header_chunks;
use self::json_encoding::{decode_hex_jsonish, looks_like_jsonish};
use crate::discovery::scanner::{self, AgentKind};
use crate::discovery::{
    AgentExplorer, DiscoveryBatch, DuplicateForkDetector, FORK_OBSERVATION_KEY, ForkObservation,
    ProjectAccessSnapshot, SessionLog, SessionSource, SurfacePaths, WatchRoot, app_config_dir_in,
    find_chat_session_dirs, home_dir, recent_files_with_exts,
};

const CURSOR_PROJECT_SKIP_DIRS: &[&str] = &["mcps", "agent-tools", "terminals"];

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum CursorSourcePriority {
    LegacyChatSession = 0,
    StoreDb = 1,
    AgentTranscript = 2,
    DesktopComposer = 3,
}

#[derive(Debug, Clone, Default)]
struct CursorChatMetadata {
    title: Option<String>,
    created_at: Option<i64>,
    updated_at: Option<i64>,
}

struct CursorSyntheticMetadata<'a> {
    cwd: Option<&'a str>,
    model: Option<&'a str>,
    title: Option<&'a str>,
    created_at: Option<i64>,
    updated_at: Option<i64>,
    fork_observation: Option<&'a ForkObservation>,
    source_kind: &'a str,
}

#[derive(Debug, Clone)]
struct CursorDiscoveredSession {
    canonical_id: Option<String>,
    workspace_hint: Option<String>,
    content_len: usize,
    priority: CursorSourcePriority,
    log: SessionLog,
}

/// Cursor discovery over the vendor's own stores.
pub struct CursorExplorer {
    /// How to decide that one desktop composer was duplicated from another.
    ///
    /// Cursor's desktop composers record no parent id, so the only evidence is
    /// a copied conversation prefix and how much overlap counts as a fork is a
    /// policy call. Without a detector the adapter emits no duplicate-fork
    /// observation; the `store.db` sources, whose lineage the vendor's own blob
    /// ids make unambiguous, are unaffected.
    pub duplicate_fork_detector: Option<DuplicateForkDetector>,
}

/// The unconfigured adapter: no duplicate-fork detection.
pub static DISK_CURSOR: CursorExplorer = CursorExplorer {
    duplicate_fork_detector: None,
};

#[async_trait]
impl AgentExplorer for CursorExplorer {
    async fn discover_recent(&self, now: i64, since_secs: i64) -> Vec<SessionLog> {
        let home = match home_dir() {
            Some(h) => h,
            None => return Vec::new(),
        };
        discover_recent_in(&home, now, since_secs, self.duplicate_fork_detector).await
    }

    async fn discover_recent_with_project_access(
        &self,
        now: i64,
        since_secs: i64,
        access: ProjectAccessSnapshot,
    ) -> Vec<SessionLog> {
        let home = match home_dir() {
            Some(h) => h,
            None => return Vec::new(),
        };
        discover_recent_in_with_project_access(
            &home,
            now,
            since_secs,
            self.duplicate_fork_detector,
            &access,
        )
        .await
    }

    async fn discover_recent_batches_with_project_access(
        &self,
        agent: AgentKind,
        now: i64,
        since_secs: i64,
        batch_size: usize,
        access: ProjectAccessSnapshot,
        sender: tokio::sync::mpsc::Sender<DiscoveryBatch>,
    ) {
        let Some(home) = home_dir() else {
            crate::discovery::send_discovery_batches(
                agent,
                &mut Vec::new(),
                batch_size,
                true,
                &sender,
            )
            .await;
            return;
        };
        discover_cursor_batches(
            &home,
            now,
            since_secs,
            access,
            self.duplicate_fork_detector,
            (agent, batch_size, sender),
        )
        .await;
    }

    /// Owns `~/.cursor/{projects,chats}/**` (CLI) and `<app-config>/Cursor/User/**`
    /// (IDE). The loose `/cursor/` substring is intentionally avoided — it
    /// catches unrelated user directories named `cursor`.
    ///
    /// Substring → `surface_paths` bucket:
    /// - `/.cursor/`       → `cli` (`cursor-agent` projects + chats)
    /// - `/cursor/user/`   → `ide_desktop` (IDE workspaceStorage + state.vscdb)
    fn owns_path(&self, path_lower: &str) -> bool {
        path_lower.contains("/.cursor/") || path_lower.contains("/cursor/user/")
    }

    // Cursor is bi-modal:
    //   - CLI (`cursor-agent`): `~/.cursor/projects/**/agent-transcripts/**`
    //                           and `~/.cursor/chats/**`.
    //   - IDE chat:             `<app_config>/Cursor/User/workspaceStorage/**`
    //                           and store.db cascades labelled `cursor-store:` /
    //                           `cursor-desktop:`.
    // Trait default classifies via `surface_paths`; inline labels without
    // an embedded ws-root substring (e.g. `cursor-desktop:<ws>:<composer>`)
    // fall through to the IDE default below.
    fn unmatched_surface(&self) -> &'static str {
        "ide_desktop"
    }

    /// CLI: `~/.cursor/{projects,chats}/**` (cursor-agent). IDE:
    /// `<app-config>/Cursor/User/workspaceStorage/**` (chat sessions, store.db
    /// cascades surfaced via inline labels).
    fn surface_paths(&self, home: &Path) -> SurfacePaths {
        let user = app_config_dir_in("Cursor", home).join("User");
        SurfacePaths {
            cli: vec![
                home.join(".cursor").join("projects"),
                home.join(".cursor").join("chats"),
            ],
            ide_desktop: vec![user.join("workspaceStorage"), user.join("globalStorage")],
            mirror: Vec::new(),
        }
    }

    /// The same CLI and IDE roots discovery walks.
    fn watch_roots(&self, home: &Path) -> Vec<WatchRoot> {
        let paths = self.surface_paths(home);
        paths
            .cli
            .into_iter()
            .chain(paths.ide_desktop)
            .map(WatchRoot::recursive)
            .collect()
    }
}

#[cfg(test)]
pub(crate) fn sample_log_path(home: &Path) -> PathBuf {
    app_config_dir_in("Cursor", home)
        .join("User")
        .join("workspaceStorage")
        .join("x")
        .join("chatSessions")
        .join("session.json")
}

async fn discover_recent_in(
    home: &Path,
    now: i64,
    since_secs: i64,
    duplicate_fork_detector: Option<DuplicateForkDetector>,
) -> Vec<SessionLog> {
    discover_recent_in_with_project_access(
        home,
        now,
        since_secs,
        duplicate_fork_detector,
        &ProjectAccessSnapshot::new(HashSet::new(), || true),
    )
    .await
}

async fn discover_recent_in_with_project_access(
    home: &Path,
    now: i64,
    since_secs: i64,
    duplicate_fork_detector: Option<DuplicateForkDetector>,
    access: &ProjectAccessSnapshot,
) -> Vec<SessionLog> {
    if !access.is_current() {
        return Vec::new();
    }
    let mut discovered = discover_cursor_cli_and_legacy(home, now, since_secs, access).await;
    for candidate in discover_desktop_sessions(home, now, since_secs, duplicate_fork_detector).await
    {
        merge_cursor_session(&mut discovered, candidate);
    }
    let mut logs = discovered
        .into_values()
        .map(|candidate| candidate.log)
        .collect::<Vec<_>>();
    logs.sort_by(|a, b| {
        a.updated_at
            .cmp(&b.updated_at)
            .then_with(|| a.source_label().cmp(&b.source_label()))
    });
    logs
}

async fn discover_cursor_cli_and_legacy(
    home: &Path,
    now: i64,
    since_secs: i64,
    access: &ProjectAccessSnapshot,
) -> HashMap<String, CursorDiscoveredSession> {
    let mut discovered = HashMap::new();
    let ws_root = app_config_dir_in("Cursor", home)
        .join("User")
        .join("workspaceStorage");
    let chat_session_dirs = find_chat_session_dirs(&ws_root).await;
    for file in recent_files_with_exts(&chat_session_dirs, now, since_secs, &["json"]).await {
        let metadata = scanner::parse_session_metadata(&file.path).await;
        let candidate = CursorDiscoveredSession {
            canonical_id: metadata.session_id,
            workspace_hint: metadata.cwd,
            content_len: 0,
            priority: CursorSourcePriority::LegacyChatSession,
            log: SessionLog {
                environment: Default::default(),
                agent_type: AgentKind::Cursor,
                source: SessionSource::File(file.path),
                updated_at: Some(file.mtime_epoch),
            },
        };
        merge_cursor_session(&mut discovered, candidate);
    }

    for candidate in discover_agent_transcripts(home, now, since_secs, access).await {
        merge_cursor_session(&mut discovered, candidate);
    }

    for candidate in
        discover_store_db_sessions_with_project_access(home, now, since_secs, access).await
    {
        merge_cursor_session(&mut discovered, candidate);
    }

    discovered
}

#[cfg(test)]
async fn log_dirs_in(home: &Path) -> Vec<PathBuf> {
    let mut dirs = Vec::new();

    let ws_root = app_config_dir_in("Cursor", home)
        .join("User")
        .join("workspaceStorage");
    dirs.extend(find_chat_session_dirs(&ws_root).await);

    let projects_dir = home.join(".cursor").join("projects");
    dirs.extend(collect_agent_transcript_dirs(&projects_dir).await);

    dirs
}

/// How many directory levels [`collect_agent_transcript_dirs`] enters below
/// `root`. Cursor's CLI layout puts `agent-transcripts` two levels below the
/// projects root: `projects/<project>/agent-transcripts`. The walk never
/// enters a directory past this depth, so it never reads a project's other
/// subdirectories, such as `canvases`.
///
/// A directory's mtime cannot gate this walk instead (F2): a new session
/// file bumps only its immediate parent, `agent-transcripts/`, never the
/// project directory above it. An mtime gate on the project directory would
/// hide every session added to an old project from then on.
const MAX_TRANSCRIPT_WALK_DEPTH: usize = 2;

/// Collect `agent-transcripts` directories under `root`, entering a
/// directory no deeper than [`MAX_TRANSCRIPT_WALK_DEPTH`].
async fn collect_agent_transcript_dirs(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![(root.to_path_buf(), 0usize)];

    while let Some((dir, depth)) = stack.pop() {
        let mut entries = match crate::discovery::source_fs::asynchronous::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(_) => continue,
        };

        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let file_type = match entry.file_type().await {
                Ok(file_type) => file_type,
                Err(_) => continue,
            };

            if !file_type.is_dir() {
                continue;
            }

            let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
                continue;
            };

            if CURSOR_PROJECT_SKIP_DIRS.contains(&name) {
                continue;
            }

            if name == "agent-transcripts" {
                out.push(path);
                continue;
            }

            let entry_depth = depth + 1;
            if entry_depth < MAX_TRANSCRIPT_WALK_DEPTH {
                stack.push((path, entry_depth));
            }
        }
    }

    out
}

async fn discover_agent_transcripts(
    home: &Path,
    now: i64,
    since_secs: i64,
    access: &ProjectAccessSnapshot,
) -> Vec<CursorDiscoveredSession> {
    let cutoff = now - since_secs;
    let projects_dir = home.join(".cursor").join("projects");
    let transcript_dirs = collect_agent_transcript_dirs(&projects_dir).await;
    let workspace_map = collect_workspace_paths(home).await;
    let chat_metadata = collect_cursor_chat_metadata(home, None).await;
    let mut workspace_decode_cache: HashMap<String, Option<String>> = HashMap::new();
    let mut out = Vec::new();

    for dir in transcript_dirs {
        let mut stack = vec![dir.clone()];
        while let Some(current) = stack.pop() {
            let mut entries =
                match crate::discovery::source_fs::asynchronous::read_dir(&current).await {
                    Ok(entries) => entries,
                    Err(_) => continue,
                };

            while let Ok(Some(entry)) = entries.next_entry().await {
                let path = entry.path();
                let file_type = match entry.file_type().await {
                    Ok(file_type) => file_type,
                    Err(_) => continue,
                };

                if file_type.is_dir() {
                    stack.push(path);
                    continue;
                }
                if !file_type.is_file() {
                    continue;
                }
                if path.extension().and_then(|ext| ext.to_str()) != Some("jsonl") {
                    continue;
                }

                let metadata =
                    match crate::discovery::source_fs::asynchronous::metadata(&path).await {
                        Ok(metadata) => metadata,
                        Err(_) => continue,
                    };
                let mtime_epoch = match metadata.modified() {
                    Ok(mtime) => match mtime.duration_since(UNIX_EPOCH) {
                        Ok(d) => d.as_secs() as i64,
                        Err(_) => continue,
                    },
                    Err(_) => continue,
                };
                if mtime_epoch < cutoff {
                    continue;
                }

                let Some(session_id) = path.file_stem().and_then(|stem| stem.to_str()) else {
                    continue;
                };
                let workspace_key = path
                    .strip_prefix(&projects_dir)
                    .ok()
                    .and_then(|relative| relative.components().next())
                    .map(|component| component.as_os_str().to_string_lossy().to_string());
                let cwd = if let Some(workspace_key) = workspace_key.as_deref() {
                    if let Some(path) = workspace_map.get(workspace_key).cloned() {
                        Some(path)
                    } else if let Some(cached) = workspace_decode_cache.get(workspace_key) {
                        cached.clone()
                    } else {
                        let decoded = decode_cursor_workspace_path_with_project_access(
                            workspace_key,
                            home,
                            access,
                        )
                        .await;
                        workspace_decode_cache.insert(workspace_key.to_string(), decoded.clone());
                        decoded
                    }
                } else {
                    None
                };
                let content =
                    match crate::discovery::source_fs::asynchronous::read_to_string(&path).await {
                        Ok(content) => content,
                        Err(_) => continue,
                    };
                let metadata = chat_metadata.get(session_id).cloned().unwrap_or_default();
                let source =
                    agent_transcript_source(&path, session_id, &content, cwd.as_deref(), &metadata);
                out.push(CursorDiscoveredSession {
                    canonical_id: Some(session_id.to_string()),
                    workspace_hint: cwd,
                    content_len: content.len(),
                    priority: CursorSourcePriority::AgentTranscript,
                    log: SessionLog {
                        environment: Default::default(),
                        agent_type: AgentKind::Cursor,
                        source,
                        updated_at: Some(mtime_epoch),
                    },
                });
            }
        }
    }

    annotate_cursor_agent_forks(&mut out);
    out
}

fn agent_transcript_source(
    path: &Path,
    session_id: &str,
    content: &str,
    cwd: Option<&str>,
    metadata: &CursorChatMetadata,
) -> SessionSource {
    let fork = cursor_agent_subagent_parent(path).map(|parent_id| ForkObservation {
        parent_agent: "cursor".to_owned(),
        parent_agent_session_id: parent_id,
        fork_kind: "subagent".to_owned(),
        provider_fork_point_id: None,
        detection_source: "subagent_path".to_owned(),
        confidence: 100,
        inherited_item_count: None,
        extractor_version: "cursor-agent-subagent-v1".to_owned(),
    });
    SessionSource::Inline {
        label: path.to_string_lossy().into_owned(),
        source_format: None,
        content: prepend_cursor_metadata_line(
            content,
            session_id,
            CursorSyntheticMetadata {
                cwd,
                model: None,
                title: metadata.title.as_deref(),
                created_at: metadata.created_at,
                updated_at: metadata.updated_at,
                fork_observation: fork.as_ref(),
                source_kind: "agent_transcript",
            },
        ),
    }
}

/// How many directory levels [`collect_cursor_chat_metadata`] enters below
/// `~/.cursor/chats`. The layout is `chats/<workspace>/<chat>/meta.json`: a
/// workspace directory is depth 1, a chat directory is depth 2, and
/// `meta.json` is read from inside the chat directory. The walk never enters
/// a directory past this depth.
const MAX_CHAT_WALK_DEPTH: usize = 2;

/// Collect `meta.json` sidecars under `~/.cursor/chats`, entering a
/// directory no deeper than [`MAX_CHAT_WALK_DEPTH`].
async fn collect_cursor_chat_metadata(
    home: &Path,
    wanted: Option<&str>,
) -> HashMap<String, CursorChatMetadata> {
    let mut out = HashMap::new();
    let mut stack = vec![(home.join(".cursor").join("chats"), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        if depth == 1
            && let Some(id) = wanted
        {
            let candidate = dir.join(id);
            if crate::discovery::source_fs::admit(&candidate).is_ok()
                && tokio::fs::symlink_metadata(&candidate)
                    .await
                    .is_ok_and(|meta| meta.is_dir())
            {
                stack.push((candidate, 2));
            }
            continue;
        }
        let mut entries = match crate::discovery::source_fs::asynchronous::read_dir(&dir).await {
            Ok(entries) => entries,
            Err(_) => continue,
        };
        while let Ok(Some(entry)) = entries.next_entry().await {
            let path = entry.path();
            let Ok(file_type) = entry.file_type().await else {
                continue;
            };
            if file_type.is_dir() {
                let entry_depth = depth + 1;
                if entry_depth <= MAX_CHAT_WALK_DEPTH {
                    stack.push((path, entry_depth));
                }
                continue;
            }
            if !file_type.is_file()
                || path.file_name().and_then(|name| name.to_str()) != Some("meta.json")
            {
                continue;
            }
            let Some(session_id) = path
                .parent()
                .and_then(Path::file_name)
                .and_then(|name| name.to_str())
            else {
                continue;
            };
            let Ok(content) =
                crate::discovery::source_fs::asynchronous::read_to_string(&path).await
            else {
                continue;
            };
            let Ok(value) = serde_json::from_str::<Value>(&content) else {
                continue;
            };
            out.insert(
                session_id.to_string(),
                CursorChatMetadata {
                    title: value
                        .get("title")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        .filter(|title| !title.is_empty())
                        .map(str::to_string),
                    created_at: value.get("createdAtMs").and_then(Value::as_i64),
                    updated_at: value.get("updatedAtMs").and_then(Value::as_i64),
                },
            );
        }
    }
    out
}

async fn collect_workspace_paths(home: &Path) -> HashMap<String, String> {
    let ws_root = app_config_dir_in("Cursor", home)
        .join("User")
        .join("workspaceStorage");
    let mut out = HashMap::new();
    let mut entries = match crate::discovery::source_fs::asynchronous::read_dir(&ws_root).await {
        Ok(entries) => entries,
        Err(_) => return out,
    };

    while let Ok(Some(entry)) = entries.next_entry().await {
        let workspace_dir = entry.path();
        if !entry
            .file_type()
            .await
            .map(|ft| ft.is_dir())
            .unwrap_or(false)
        {
            continue;
        }
        let workspace_json = workspace_dir.join("workspace.json");
        let Ok(content) =
            crate::discovery::source_fs::asynchronous::read_to_string(&workspace_json).await
        else {
            continue;
        };
        let Some(path) = parse_workspace_json_path(&content) else {
            continue;
        };
        let encoded_key = encode_cursor_project_workspace_key(Path::new(&path));
        out.entry(encoded_key).or_insert(path);
    }

    out
}

#[cfg(test)]
async fn discover_store_db_sessions(
    home: &Path,
    now: i64,
    since_secs: i64,
) -> Vec<CursorDiscoveredSession> {
    discover_store_db_sessions_with_project_access(
        home,
        now,
        since_secs,
        &ProjectAccessSnapshot::new(HashSet::new(), || true),
    )
    .await
}

async fn discover_store_db_sessions_with_project_access(
    home: &Path,
    now: i64,
    since_secs: i64,
    access: &ProjectAccessSnapshot,
) -> Vec<CursorDiscoveredSession> {
    let chats_root = home.join(".cursor").join("chats");
    if !crate::discovery::source_fs::asynchronous::try_exists(&chats_root)
        .await
        .unwrap_or(false)
    {
        return Vec::new();
    }

    let cutoff = now - since_secs;
    let chats_root_clone = chats_root.clone();
    let mut candidates = tokio::task::spawn_blocking(move || {
        query_cursor_store_db_sessions(&chats_root_clone, cutoff)
    })
    .await
    .unwrap_or_default();

    // store.db's `meta` blob doesn't carry the workspace path. When the same
    // session also has an agent-transcript on disk (same UUID), backfill cwd
    // from the agent-transcript project dir so dedup against AgentTranscript
    // collapses to one row. Also rewrites the inline synthetic metadata line
    // so the scanner sees `cwd` / `workspacePath` populated.
    let projects_dir = home.join(".cursor").join("projects");
    let workspace_map = collect_workspace_paths(home).await;
    let mut workspace_decode_cache: HashMap<String, Option<String>> = HashMap::new();
    for candidate in candidates.iter_mut() {
        if candidate.workspace_hint.is_some() {
            continue;
        }
        let Some(session_id) = candidate.canonical_id.as_deref() else {
            continue;
        };
        let Some(workspace_key) =
            find_agent_transcript_workspace_key(&projects_dir, session_id).await
        else {
            continue;
        };
        let resolved = if let Some(path) = workspace_map.get(&workspace_key).cloned() {
            Some(path)
        } else if let Some(cached) = workspace_decode_cache.get(&workspace_key).cloned() {
            cached
        } else {
            let decoded =
                decode_cursor_workspace_path_with_project_access(&workspace_key, home, access)
                    .await;
            workspace_decode_cache.insert(workspace_key.clone(), decoded.clone());
            decoded
        };
        let Some(cwd) = resolved else { continue };
        candidate.workspace_hint = Some(cwd.clone());
        if let SessionSource::Inline { content, .. } = &mut candidate.log.source {
            *content = patch_session_cwd_inline(content, &cwd);
        }
    }
    candidates
}

/// Rewrite the first line of an inline synthetic session payload so its
/// `cwd` / `workspacePath` reflect a backfilled value. The scanner picks
/// the cwd off this line; nothing in the conversation bubbles touches it.
///
/// Splits the original content at the first newline (O(1) string slice)
/// rather than collecting/joining every line — important because the
/// `content` for a long Cursor session can be multiple MB and only the
/// first line needs editing.
fn patch_session_cwd_inline(content: &str, cwd: &str) -> String {
    let (first_line, tail) = match content.find('\n') {
        Some(idx) => (&content[..idx], &content[idx..]),
        None => (content, ""),
    };
    let Ok(mut header) = serde_json::from_str::<Value>(first_line) else {
        return content.to_string();
    };
    let Some(object) = header.as_object_mut() else {
        return content.to_string();
    };
    object.insert("cwd".into(), Value::String(cwd.to_string()));
    object.insert("workspacePath".into(), Value::String(cwd.to_string()));
    let rebuilt = header.to_string();
    let mut out = String::with_capacity(rebuilt.len() + tail.len());
    out.push_str(&rebuilt);
    out.push_str(tail);
    out
}

/// Walk `~/.cursor/projects/*/agent-transcripts/` looking for a session
/// folder named `session_id`. Returns the parent project-dir name (the
/// workspace key) so the caller can decode it to a workspace path.
///
/// `session_id` is validated against a positive allowlist (alphanumeric +
/// hyphen + underscore) before any `Path::join` — the value is sourced from
/// `store.db#meta.value.agentId`, which is on-disk and could in principle be
/// crafted to escape via `..`. Mirrors the same guard Claude uses on
/// transcript ids ([`resolve_cli_transcript_path`]).
async fn find_agent_transcript_workspace_key(
    projects_dir: &Path,
    session_id: &str,
) -> Option<String> {
    if !is_safe_session_id(session_id) {
        return None;
    }
    let mut entries = crate::discovery::source_fs::asynchronous::read_dir(projects_dir)
        .await
        .ok()?;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let project_path = entry.path();
        if !crate::discovery::source_fs::is_dir(&project_path) {
            continue;
        }
        let candidate = project_path.join("agent-transcripts").join(session_id);
        if crate::discovery::source_fs::asynchronous::try_exists(&candidate)
            .await
            .unwrap_or(false)
        {
            return project_path
                .file_name()
                .and_then(|name| name.to_str())
                .map(ToOwned::to_owned);
        }
    }
    None
}

/// Cursor stores a child transcript at
/// `agent-transcripts/<parent-id>/subagents/<child-id>.jsonl`. The parent
/// directory is a vendor-assigned session id, so this link is stronger than a
/// content-prefix fork guess and needs no title heuristic.
fn cursor_agent_subagent_parent(path: &Path) -> Option<String> {
    if path.extension().and_then(|extension| extension.to_str()) != Some("jsonl")
        || path.parent()?.file_name().and_then(|name| name.to_str()) != Some("subagents")
    {
        return None;
    }
    let transcript_root = path
        .parent()?
        .parent()?
        .parent()?
        .file_name()
        .and_then(|name| name.to_str())?;
    if transcript_root != "agent-transcripts" {
        return None;
    }
    let parent_id = path
        .parent()?
        .parent()?
        .file_name()
        .and_then(|name| name.to_str())?;
    is_safe_session_id(parent_id).then(|| parent_id.to_owned())
}

/// Positive allowlist for an on-disk-sourced session id used in a
/// `Path::join`. Accepts ASCII alphanumerics, hyphen, and underscore —
/// covers every UUID Cursor and Claude write while rejecting `..`, path
/// separators, null bytes, and anything else that could escape a parent.
fn is_safe_session_id(id: &str) -> bool {
    !id.is_empty()
        && id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
}

async fn discover_desktop_sessions(
    home: &Path,
    now: i64,
    since_secs: i64,
    duplicate_fork_detector: Option<DuplicateForkDetector>,
) -> Vec<CursorDiscoveredSession> {
    let ws_root = app_config_dir_in("Cursor", home)
        .join("User")
        .join("workspaceStorage");
    let global_db = app_config_dir_in("Cursor", home)
        .join("User")
        .join("globalStorage")
        .join("state.vscdb");

    tokio::task::spawn_blocking(move || {
        query_cursor_desktop_sessions(
            &ws_root,
            &global_db,
            now,
            since_secs,
            duplicate_fork_detector,
        )
    })
    .await
    .unwrap_or_default()
}

fn query_cursor_desktop_sessions(
    ws_root: &Path,
    global_db: &Path,
    now: i64,
    since_secs: i64,
    duplicate_fork_detector: Option<DuplicateForkDetector>,
) -> Vec<CursorDiscoveredSession> {
    let mut logs = Vec::new();
    let _ = visit_cursor_desktop_sessions(ws_root, global_db, now, since_secs, |composer| {
        logs.extend(composer.render(duplicate_fork_detector));
        ControlFlow::Continue(())
    });
    logs
}

fn visit_cursor_desktop_sessions(
    ws_root: &Path,
    global_db: &Path,
    now: i64,
    since_secs: i64,
    mut visit: impl FnMut(DesktopComposer<'_>) -> ControlFlow<()>,
) -> ControlFlow<()> {
    let cutoff_ms = now.saturating_sub(since_secs).saturating_mul(1000);
    let global = match open_sqlite_readonly(global_db) {
        Ok(conn) => conn,
        Err(_) => return ControlFlow::Continue(()),
    };
    query_indexed_composers(&global, global_db, ws_root, cutoff_ms, &mut visit)?;
    let workspace_dirs = match crate::discovery::source_fs::read_dir(ws_root) {
        Ok(entries) => entries,
        Err(_) => return ControlFlow::Continue(()),
    };

    for workspace_entry in workspace_dirs.flatten() {
        let workspace_dir = workspace_entry.path();
        if !crate::discovery::source_fs::is_dir(&workspace_dir) {
            continue;
        }

        let Some(workspace_id) = workspace_dir.file_name().and_then(|name| name.to_str()) else {
            continue;
        };
        let Some((workspace, cwd)) = cursor_workspace(&workspace_dir) else {
            continue;
        };
        let Some(composer_data_raw) =
            cursor_kv_text(&workspace, "ItemTable", "composer.composerData")
        else {
            continue;
        };
        let composers = parse_workspace_composers(&composer_data_raw);
        for mut composer in composers.iter().cloned() {
            // On newer builds the global index identifies the owner. Focused IDs
            // in the workspace blob also name composers from other workspaces.
            if indexed_composer_owner(&global, &composer.composer_id).is_some() {
                continue;
            }
            // Cursor's migrated workspace blob (`hasMigratedComposerData: true`)
            // no longer carries per-composer timestamps — only id lists.
            // Pull the authoritative `lastUpdatedAt` from the global
            // `cursorDiskKV` `composerData:<id>` row in that case.
            if composer.last_updated_at == 0
                && let Some(ts) = fetch_composer_last_updated_at_ms(&global, &composer.composer_id)
            {
                composer.last_updated_at = ts;
            }
            if composer.last_updated_at < cutoff_ms {
                continue;
            }
            visit(DesktopComposer {
                global: &global,
                composer: &composer,
                workspace_id,
                cwd: cwd.as_deref(),
                peers: Some(&composers),
            })?;
        }
    }

    ControlFlow::Continue(())
}

fn open_sqlite_readonly(path: &Path) -> rusqlite::Result<Connection> {
    let conn = crate::discovery::source_fs::open_database(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    let _ = conn.busy_timeout(Duration::from_millis(200));
    Ok(conn)
}

fn encode_cursor_project_workspace_key(path: &Path) -> String {
    use std::path::Component;

    let mut encoded = String::new();
    for component in path.components() {
        match component {
            Component::Prefix(prefix) => {
                let raw = prefix.as_os_str().to_string_lossy();
                if let Some(drive) = raw.strip_suffix(':') {
                    encoded.push_str(drive);
                    encoded.push_str("--");
                } else if !raw.is_empty() {
                    if !encoded.is_empty() && !encoded.ends_with('-') {
                        encoded.push('-');
                    }
                    encoded.push_str(&raw.replace(['/', '\\', ':'], "-"));
                }
            }
            Component::RootDir => {}
            Component::Normal(segment) => {
                let segment = segment.to_string_lossy();
                if segment.is_empty() {
                    continue;
                }
                if !encoded.is_empty() && !encoded.ends_with('-') {
                    encoded.push('-');
                }
                encoded.push_str(&segment);
            }
            Component::CurDir | Component::ParentDir => {}
        }
    }
    encoded
}

fn normalize_cursor_workspace_path(path: &str) -> String {
    let trimmed = path.strip_prefix("file://").unwrap_or(path);
    if cfg!(target_os = "windows") && trimmed.starts_with('/') && trimmed.len() > 3 {
        trimmed[1..].to_string()
    } else {
        trimmed.to_string()
    }
}

#[derive(Debug, Clone)]
struct WorkspaceComposerHead {
    composer_id: String,
    last_updated_at: i64,
    is_subagent: Option<bool>,
}

fn parse_workspace_composers(raw: &str) -> Vec<WorkspaceComposerHead> {
    let value = match serde_json::from_str::<Value>(raw) {
        Ok(value) => value,
        Err(_) => return Vec::new(),
    };

    // Legacy shape: `{"allComposers":[{composerId, lastUpdatedAt, createdAt, ...}]}`.
    // Carries the timestamp inline.
    let legacy: Vec<WorkspaceComposerHead> = value
        .get("allComposers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(|entry| {
            Some(WorkspaceComposerHead {
                composer_id: entry.get("composerId")?.as_str()?.to_string(),
                last_updated_at: entry
                    .get("lastUpdatedAt")
                    .and_then(Value::as_i64)
                    .or_else(|| entry.get("createdAt").and_then(Value::as_i64))?,
                is_subagent: entry.get("isSubagent").and_then(|value| {
                    value
                        .as_bool()
                        .or_else(|| value.as_i64().map(|value| value != 0))
                }),
            })
        })
        .collect();
    if !legacy.is_empty() {
        return legacy;
    }

    // Migrated shape (`hasMigratedComposerData: true`): only id lists in the
    // workspace blob — `lastUpdatedAt` lives on each global
    // `cursorDiskKV.composerData:<id>` row. Emit ids with sentinel `0` and
    // let the caller fill timestamps from global before applying cutoff.
    let mut ids: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for key in ["selectedComposerIds", "lastFocusedComposerIds"] {
        let Some(arr) = value.get(key).and_then(Value::as_array) else {
            continue;
        };
        for entry in arr {
            let Some(id) = entry.as_str() else { continue };
            if seen.insert(id.to_string()) {
                ids.push(id.to_string());
            }
        }
    }
    ids.into_iter()
        .map(|composer_id| WorkspaceComposerHead {
            composer_id,
            last_updated_at: 0,
            is_subagent: None,
        })
        .collect()
}

fn cursor_duplicate_observation(
    detect: DuplicateForkDetector,
    global: &Connection,
    composers: &[WorkspaceComposerHead],
    child: &WorkspaceComposerHead,
) -> Option<ForkObservation> {
    if child.is_subagent != Some(false) {
        return None;
    }
    let child_data = cursor_kv_text(
        global,
        "cursorDiskKV",
        &format!("composerData:{}", child.composer_id),
    )?;
    let child_store = json!({
        "composer_header": {
            "composerId": child.composer_id,
            "isSubagent": false,
        },
        "composer_data": serde_json::from_str::<Value>(&child_data).ok()?,
    })
    .to_string();
    let mut parents = composers.iter().filter(|parent| {
        parent.composer_id != child.composer_id
            && parent.is_subagent == Some(false)
            && parent.last_updated_at <= child.last_updated_at
    });
    let mut best = None::<ForkObservation>;
    let mut ambiguous = false;
    for (index, parent) in parents.by_ref().enumerate() {
        if index == MAX_CURSOR_FORK_STORES {
            return None;
        }
        let Some(parent_data) = cursor_kv_text(
            global,
            "cursorDiskKV",
            &format!("composerData:{}", parent.composer_id),
        ) else {
            continue;
        };
        let Some(parent_data) = serde_json::from_str::<Value>(&parent_data).ok() else {
            continue;
        };
        let parent_store = json!({
            "composer_header": {
                "composerId": parent.composer_id,
                "isSubagent": false,
            },
            "composer_data": parent_data,
        })
        .to_string();
        let Some(observation) = detect(&parent_store, &child_store) else {
            continue;
        };
        match best.as_ref().map(|best| {
            observation
                .inherited_item_count
                .cmp(&best.inherited_item_count)
        }) {
            Some(std::cmp::Ordering::Less) => {}
            Some(std::cmp::Ordering::Equal) => ambiguous = true,
            _ => {
                ambiguous = false;
                best = Some(observation);
            }
        }
    }
    if ambiguous { None } else { best }
}

fn build_desktop_cursor_session_content(
    global: &Connection,
    composer_id: &str,
    cwd: Option<&str>,
    fork_observation: Option<&ForkObservation>,
    workspace: Option<(&str, bool, Option<bool>)>,
) -> Option<String> {
    let snapshot = global.unchecked_transaction().ok()?;
    let global = &*snapshot;
    let composer_raw = cursor_kv_text(
        global,
        "cursorDiskKV",
        &format!("composerData:{composer_id}"),
    )?;
    let composer = serde_json::from_str::<Value>(&composer_raw).ok()?;
    let indexed = workspace.is_some_and(|(_, indexed, _)| indexed);
    let indexed_owner = indexed_composer_owner(global, composer_id);
    if composer
        .get("composerId")
        .and_then(Value::as_str)
        .is_some_and(|id| id != composer_id)
        || workspace.is_some_and(|(workspace_id, indexed, _)| {
            (indexed
                && indexed_owner.as_ref().and_then(|(id, _)| id.as_deref()) != Some(workspace_id))
                || [
                    composer.get("workspaceId"),
                    composer.pointer("/workspaceIdentifier/id"),
                ]
                .into_iter()
                .flatten()
                .any(|recorded| recorded.as_str().is_some_and(|id| id != workspace_id))
        })
    {
        return None;
    }
    let indexed_flag = indexed_owner.and_then(|(_, is_subagent)| is_subagent);
    let owner_flags = [
        workspace.and_then(|(_, _, is_subagent)| is_subagent),
        indexed_flag,
        composer.get("isSubagent").and_then(|value| {
            value
                .as_bool()
                .or_else(|| value.as_i64().map(|value| value != 0))
        }),
    ];
    let is_subagent = if owner_flags.contains(&Some(true)) {
        Some(true)
    } else if indexed {
        indexed_flag
    } else {
        owner_flags.into_iter().flatten().max()
    };
    let model = composer
        .pointer("/modelConfig/modelName")
        .or_else(|| composer.pointer("/lastUsedModel/name"))
        .or_else(|| composer.pointer("/model/name"))
        .and_then(Value::as_str)
        .filter(|value| {
            !value.trim().is_empty() && value.len() <= crate::analysis::EVIDENCE_STRING_CAP
        });

    let mut header_ids = composer
        .get("fullConversationHeadersOnly")
        .and_then(Value::as_array)
        .map(|headers| {
            headers
                .iter()
                .filter_map(|header| header.get("bubbleId").and_then(Value::as_str))
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    let inline_order_proven = composer
        .get("fullConversationHeadersOnly")
        .and_then(Value::as_array)
        .is_some_and(|headers| {
            !headers.is_empty()
                && headers.iter().all(|header| {
                    header
                        .get("bubbleId")
                        .and_then(Value::as_str)
                        .is_some_and(|id| !id.is_empty())
                })
                && header_ids.iter().collect::<HashSet<_>>().len() == header_ids.len()
        });
    let no_legacy_order = composer
        .get("conversation")
        .is_none_or(|value| value.is_null() || value.as_array().is_some_and(Vec::is_empty))
        && composer.get("conversationMap").is_none_or(|value| {
            value.is_null() || value.as_object().is_some_and(serde_json::Map::is_empty)
        });

    let mut chunk_roles = HashMap::new();
    let scope_ordering_proven = if composer
        .get("headerLog")
        .is_some_and(|value| !value.is_null())
    {
        if !indexed || !header_ids.is_empty() || !no_legacy_order {
            return None;
        }
        for header in read_cursor_header_chunks(global, composer_id, &composer)? {
            header_ids.push(header.bubble_id.clone());
            chunk_roles.insert(header.bubble_id, header.role);
        }
        true
    } else {
        header_ids.extend(extract_bubble_ids_from_value(
            composer.get("conversation").unwrap_or(&Value::Null),
        ));
        header_ids.extend(extract_bubble_ids_from_value(
            composer.get("conversationMap").unwrap_or(&Value::Null),
        ));
        dedupe_preserving_order(&mut header_ids);
        if header_ids.is_empty() {
            header_ids = query_cursor_bubble_ids(global, composer_id)?;
        }
        inline_order_proven && no_legacy_order
    };
    if header_ids.len() > MAX_CURSOR_STORE_ROWS {
        return None;
    }

    // Cursor IDE stores the composer title (both AI-set and user-renamed)
    // in `composer.name` on the global `cursorDiskKV` row. Surface it on the
    // synthetic metadata line as `title` so the scanner's Tier 2
    // ExplicitField picks it up — same mechanism Codex uses for its
    // SQLite-resolved title, except Cursor's `name` is dual-purpose
    // (no schema-level distinction between AI and rename), so the
    // resulting provenance is `Explicit` rather than `UserRename`.
    let composer_name = composer
        .get("name")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty());

    let mut output = json!({
            "sessionId": composer_id,
            "session_id": composer_id,
            "cwd": cwd,
            "workspacePath": cwd,
            "model": model,
            "title": composer_name,
            "createdAt": composer.get("createdAt").and_then(Value::as_i64),
            "lastUpdatedAt": composer.get("lastUpdatedAt").and_then(Value::as_i64),
            "cursor_source": "desktop_state_vscdb",
            "cursor_scope_ordering": if scope_ordering_proven { "recorded_headers" } else { "unproven" },
            "isSubagent": is_subagent,
            "workspaceId": composer.get("workspaceId").and_then(Value::as_str),
            FORK_OBSERVATION_KEY: fork_observation,
        }).to_string();
    let header_len = output.len();
    const LIMIT_MARKER: &str = "\n{\"type\":\"__composer_byte_limit__\"}";
    if header_len + LIMIT_MARKER.len() > MAX_CURSOR_STORE_BYTES {
        return None;
    }

    let mut bytes = 0;
    for bubble_id in header_ids {
        let bubble_raw = cursor_kv_text(
            global,
            "cursorDiskKV",
            &format!("bubbleId:{composer_id}:{bubble_id}"),
        );
        bytes += bubble_raw.as_ref().map_or(0, String::len);
        if bytes > MAX_CURSOR_STORE_BYTES {
            output.push_str(LIMIT_MARKER);
            break;
        }
        let Some(line) = cursor_composer_bubble_line(
            &bubble_id,
            bubble_raw.as_deref(),
            chunk_roles.get(&bubble_id).copied(),
        ) else {
            continue;
        };
        if output.len() + 1 + line.len() + LIMIT_MARKER.len() > MAX_CURSOR_STORE_BYTES {
            output.push_str(LIMIT_MARKER);
            break;
        }
        output.push('\n');
        output.push_str(&line);
    }
    (output.len() > header_len).then_some(output)
}

fn query_cursor_bubble_ids(global: &Connection, composer_id: &str) -> Option<Vec<String>> {
    let prefix = format!("bubbleId:{composer_id}:");
    let upper = format!("bubbleId:{composer_id};");
    let mut statement = global
        .prepare(
            "SELECT CASE WHEN length(CAST(key AS BLOB)) <= 512 THEN key END
           FROM cursorDiskKV WHERE key COLLATE BINARY > ?1 AND key COLLATE BINARY < ?2
          ORDER BY key COLLATE BINARY LIMIT ?3",
        )
        .ok()?;
    let rows = statement
        .query_map(params![prefix, upper, MAX_CURSOR_STORE_ROWS + 1], |row| {
            row.get::<_, String>(0)
        })
        .ok()?;
    let mut ids = Vec::new();
    for row in rows {
        let key = row.ok()?;
        ids.push(key.strip_prefix(&prefix)?.to_owned());
    }
    (ids.len() <= MAX_CURSOR_STORE_ROWS).then_some(ids)
}

fn cursor_role_for_type(kind: Option<i64>) -> Option<&'static str> {
    match kind {
        Some(1) => Some("user"),
        Some(2) => Some("assistant"),
        _ => None,
    }
}

fn cursor_role_for_value(value: &Value) -> Option<&'static str> {
    cursor_role_for_type(value.get("type").and_then(Value::as_i64)).or_else(|| {
        value
            .get("role")
            .and_then(Value::as_str)
            .and_then(|role| match role {
                "user" => Some("user"),
                "assistant" => Some("assistant"),
                _ => None,
            })
    })
}

fn extract_cursor_bubble_text(bubble: &Value) -> Option<String> {
    for key in ["text", "markdown", "content", "description"] {
        if let Some(text) = bubble.get(key).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text.to_string());
        }
    }

    if let Some(rich_text) = bubble.get("richText").and_then(Value::as_str)
        && serde_json::from_str::<Value>(rich_text).is_ok()
    {
        return Some(rich_text.to_owned());
    }

    if cursor_role_for_value(bubble) == Some("user") {
        return None;
    }

    for pointer in [
        "/toolFormerData/rawArgs",
        "/toolFormerData/result",
        "/toolFormerData/output",
        "/toolResult/output",
        "/errorDetails/message",
    ] {
        if let Some(text) = bubble.pointer(pointer).and_then(Value::as_str)
            && !text.trim().is_empty()
        {
            return Some(text.to_string());
        }
    }

    None
}

fn extract_bubble_ids_from_value(value: &Value) -> Vec<String> {
    let mut out = Vec::new();
    collect_bubble_ids(value, &mut out);
    out
}

fn dedupe_preserving_order(values: &mut Vec<String>) {
    let mut seen = HashSet::new();
    values.retain(|value| seen.insert(value.clone()));
}

fn collect_bubble_ids(value: &Value, out: &mut Vec<String>) {
    match value {
        Value::Object(map) => {
            for key in ["bubbleId", "id"] {
                if let Some(id) = map.get(key).and_then(Value::as_str)
                    && !id.trim().is_empty()
                {
                    out.push(id.to_string());
                }
            }
            for child in map.values() {
                collect_bubble_ids(child, out);
            }
        }
        Value::Array(items) => {
            for item in items {
                collect_bubble_ids(item, out);
            }
        }
        _ => {}
    }
}

fn prepend_cursor_metadata_line(
    content: &str,
    session_id: &str,
    metadata: CursorSyntheticMetadata<'_>,
) -> String {
    let metadata = json!({
        "sessionId": session_id,
        "session_id": session_id,
        "cwd": metadata.cwd,
        "workspacePath": metadata.cwd,
        "model": metadata.model,
        "title": metadata.title,
        "createdAt": metadata.created_at,
        "lastUpdatedAt": metadata.updated_at,
        FORK_OBSERVATION_KEY: metadata.fork_observation,
        "cursor_source": metadata.source_kind,
    })
    .to_string();
    if content.is_empty() {
        metadata
    } else {
        format!("{metadata}\n{content}")
    }
}

fn annotate_cursor_agent_forks(candidates: &mut [CursorDiscoveredSession]) {
    let snapshots = candidates
        .iter()
        .enumerate()
        .filter_map(|(index, candidate)| {
            if candidate.priority != CursorSourcePriority::AgentTranscript {
                return None;
            }
            let SessionSource::Inline { content, .. } = &candidate.log.source else {
                return None;
            };
            let metadata = content
                .lines()
                .next()
                .and_then(|line| serde_json::from_str::<Value>(line).ok())?;
            Some((
                index,
                metadata
                    .get("sessionId")
                    .and_then(Value::as_str)?
                    .to_string(),
                metadata
                    .get("cwd")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                metadata
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                metadata.get("createdAt").and_then(Value::as_i64),
                cursor_agent_visible_items(content),
            ))
        })
        .collect::<Vec<_>>();

    for (child_index, child_id, child_cwd, child_title, child_created, child_items) in &snapshots {
        let Some(parent_title) = child_title.as_deref().and_then(cursor_fork_parent_title) else {
            continue;
        };
        let mut matches = snapshots
            .iter()
            .filter(
                |(parent_index, parent_id, parent_cwd, title, parent_created, parent_items)| {
                    parent_index != child_index
                        && parent_id != child_id
                        && parent_cwd == child_cwd
                        && title.as_deref() == Some(parent_title)
                        && parent_created
                            .zip(*child_created)
                            .is_none_or(|(parent, child)| parent <= child)
                        && strict_visible_prefix(parent_items, child_items)
                },
            )
            .collect::<Vec<_>>();
        matches.sort_by_key(|(_, _, _, _, _, items)| std::cmp::Reverse(items.len()));
        let Some(parent) = matches.first() else {
            continue;
        };
        if matches
            .get(1)
            .is_some_and(|other| other.5.len() == parent.5.len())
        {
            continue;
        }
        let observation = ForkObservation {
            parent_agent: "cursor".to_string(),
            parent_agent_session_id: parent.1.clone(),
            fork_kind: "fork".to_string(),
            provider_fork_point_id: None,
            detection_source: "normalized_content".to_string(),
            confidence: 85,
            inherited_item_count: parent.5.len().try_into().ok(),
            extractor_version: "cursor-agent-transcript-v1".to_string(),
        };
        if let SessionSource::Inline { content, .. } = &mut candidates[*child_index].log.source {
            set_embedded_fork_observation(content, &observation);
        }
    }
}

fn cursor_fork_parent_title(title: &str) -> Option<&str> {
    title
        .trim()
        .strip_suffix(" (forked)")
        .filter(|title| !title.is_empty())
}

fn cursor_agent_visible_items(content: &str) -> Vec<(String, String)> {
    content
        .lines()
        .skip(1)
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter_map(|value| {
            let role = value.get("role")?.as_str()?;
            if !matches!(role, "user" | "assistant") {
                return None;
            }
            let text = value
                .pointer("/message/content")?
                .as_array()?
                .iter()
                .filter_map(|item| item.get("text").and_then(Value::as_str))
                .collect::<Vec<_>>()
                .join("\n");
            Some((role.to_string(), normalize_visible_text(&text)))
        })
        .filter(|(_, text)| !text.is_empty())
        .collect()
}

fn normalize_visible_text(value: &str) -> String {
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn strict_visible_prefix(parent: &[(String, String)], child: &[(String, String)]) -> bool {
    parent.len() >= 2 && parent.len() < child.len() && child.starts_with(parent)
}

fn set_embedded_fork_observation(content: &mut String, observation: &ForkObservation) {
    let Some((first, rest)) = content.split_once('\n') else {
        return;
    };
    let Ok(mut metadata) = serde_json::from_str::<Value>(first) else {
        return;
    };
    if metadata
        .get(FORK_OBSERVATION_KEY)
        .is_some_and(|value| !value.is_null())
    {
        return;
    }
    metadata[FORK_OBSERVATION_KEY] = serde_json::to_value(observation).unwrap_or(Value::Null);
    *content = format!("{metadata}\n{rest}");
}

async fn decode_cursor_workspace_path_with_project_access(
    encoded: &str,
    home_boundary: &Path,
    access: &ProjectAccessSnapshot,
) -> Option<String> {
    let decoded = super::path_codec::decode_cursor_workspace_path_buf_with_project_access(
        encoded,
        home_boundary,
        access,
    )
    .await?;
    Some(decoded.to_string_lossy().to_string())
}

fn merge_cursor_session(
    discovered: &mut HashMap<String, CursorDiscoveredSession>,
    incoming: CursorDiscoveredSession,
) {
    let key = cursor_discovered_key(&incoming);
    let Some(existing) = discovered.remove(&key) else {
        discovered.insert(key, incoming);
        return;
    };
    let (mut selected, other) = if should_replace_cursor_candidate(&existing, &incoming) {
        (incoming, existing)
    } else {
        (existing, incoming)
    };
    merge_cursor_candidate_metadata(&mut selected, &other);
    discovered.insert(key, selected);
}

fn merge_cursor_candidate_metadata(
    selected: &mut CursorDiscoveredSession,
    other: &CursorDiscoveredSession,
) {
    let bounded = selected.priority == CursorSourcePriority::DesktopComposer;
    merge_source_metadata(&mut selected.log.source, &other.log.source, bounded);
}

fn merge_source_metadata(selected: &mut SessionSource, other: &SessionSource, bounded: bool) {
    let (
        SessionSource::Inline {
            content: selected_content,
            ..
        },
        SessionSource::Inline {
            content: other_content,
            ..
        },
    ) = (selected, other)
    else {
        return;
    };
    let Some((selected_first, selected_rest)) = selected_content.split_once('\n') else {
        return;
    };
    let Some(other_first) = other_content.lines().next() else {
        return;
    };
    let (Ok(mut selected_metadata), Ok(other_metadata)) = (
        serde_json::from_str::<Value>(selected_first),
        serde_json::from_str::<Value>(other_first),
    ) else {
        return;
    };
    for key in [
        "title",
        "model",
        "createdAt",
        "lastUpdatedAt",
        FORK_OBSERVATION_KEY,
    ] {
        if selected_metadata.get(key).is_none_or(Value::is_null)
            && let Some(value) = other_metadata.get(key)
            && !value.is_null()
        {
            selected_metadata[key] = value.clone();
        }
    }
    let metadata = selected_metadata.to_string();
    if !bounded || metadata.len() + 1 + selected_rest.len() <= MAX_CURSOR_STORE_BYTES {
        *selected_content = format!("{metadata}\n{selected_rest}");
    }
}

fn cursor_discovered_key(candidate: &CursorDiscoveredSession) -> String {
    match (&candidate.canonical_id, &candidate.workspace_hint) {
        (Some(session_id), Some(cwd)) => format!("{session_id}::{cwd}"),
        (Some(session_id), None) => format!("{session_id}::"),
        (None, Some(cwd)) => format!("::<{cwd}>"),
        (None, None) => candidate.log.source_label(),
    }
}

fn should_replace_cursor_candidate(
    existing: &CursorDiscoveredSession,
    incoming: &CursorDiscoveredSession,
) -> bool {
    if incoming.priority != existing.priority {
        return incoming.priority > existing.priority;
    }
    if incoming.content_len != existing.content_len {
        return incoming.content_len > existing.content_len;
    }
    incoming.log.updated_at.unwrap_or_default() > existing.log.updated_at.unwrap_or_default()
}

fn query_cursor_store_db_sessions(chats_root: &Path, cutoff: i64) -> Vec<CursorDiscoveredSession> {
    let Ok(workspaces) = crate::discovery::source_fs::read_dir(chats_root) else {
        return Vec::new();
    };
    workspaces
        .flatten()
        .filter_map(|workspace| crate::discovery::source_fs::read_dir(workspace.path()).ok())
        .flat_map(|entries| entries.flatten())
        .filter_map(|session| {
            let snapshot =
                read_recent_cursor_store_db_snapshot(&session.path().join("store.db"), cutoff)?;
            let observation = cursor_store_db_fork_observation(&snapshot);
            snapshot.into_candidate(observation.as_ref())
        })
        .collect()
}

#[cfg(test)]
fn build_cursor_store_db_session(path: &Path) -> Option<CursorDiscoveredSession> {
    read_cursor_store_db_snapshot(path)?.into_candidate(None)
}

#[derive(Debug)]
struct CursorStoreDbSnapshot {
    path: PathBuf,
    workspace_dir: PathBuf,
    metadata: CursorStoreDbMetadata,
    records: Vec<(String, String)>,
    blob_ids: Option<HashSet<String>>,
    file_mtime: i64,
}

impl CursorStoreDbSnapshot {
    fn into_candidate(
        self,
        fork_observation: Option<&ForkObservation>,
    ) -> Option<CursorDiscoveredSession> {
        let explicit_observation = cursor_store_db_subagent_observation(&self.metadata);
        let observation = explicit_observation.as_ref().or(fork_observation);
        let content = build_cursor_store_db_content(&self.metadata, &self.records, observation)?;
        let updated_at = cursor_store_activity(&self.metadata, self.file_mtime);
        Some(CursorDiscoveredSession {
            canonical_id: Some(self.metadata.session_id.clone()),
            workspace_hint: self.metadata.cwd.clone(),
            content_len: content.len(),
            priority: CursorSourcePriority::StoreDb,
            log: SessionLog {
                environment: Default::default(),
                agent_type: AgentKind::Cursor,
                source: SessionSource::Inline {
                    label: format!("cursor-store:{}", self.path.display()),
                    content,
                    source_format: None,
                },
                updated_at: Some(updated_at),
            },
        })
    }
}

#[cfg(test)]
fn read_cursor_store_db_snapshot(path: &Path) -> Option<CursorStoreDbSnapshot> {
    read_recent_cursor_store_db_snapshot(path, i64::MIN)
}

fn read_recent_cursor_store_db_snapshot(path: &Path, cutoff: i64) -> Option<CursorStoreDbSnapshot> {
    let conn = open_sqlite_readonly(path).ok()?;
    let snapshot = conn.unchecked_transaction().ok()?;
    let metadata = read_cursor_store_db_metadata(&snapshot)?;
    let file_mtime = crate::discovery::source_fs::metadata(path)
        .ok()?
        .modified()
        .ok()?
        .duration_since(UNIX_EPOCH)
        .ok()?
        .as_secs() as i64;
    if cursor_store_activity(&metadata, file_mtime) < cutoff
        || !sqlite_table_exists(&snapshot, "blobs")
    {
        return None;
    }
    let (mut records, unreadable) = sqlite_table_string_rows(&snapshot, "blobs");
    if unreadable {
        records.push((
            "cursor-unreadable-blob".to_owned(),
            r#"{"type":"__unreadable_blob__"}"#.to_owned(),
        ));
    }
    if records.is_empty() {
        return None;
    }

    let workspace_dir = path.parent()?.parent()?.to_path_buf();
    Some(CursorStoreDbSnapshot {
        path: path.to_path_buf(),
        workspace_dir,
        metadata,
        records,
        blob_ids: cursor_store_blob_ids(&snapshot),
        file_mtime,
    })
}

fn cursor_store_activity(metadata: &CursorStoreDbMetadata, file_mtime: i64) -> i64 {
    let metadata_updated_at = metadata
        .updated_at
        .or(metadata.created_at)
        .map(normalize_epoch_guess)
        .unwrap_or_default();
    file_mtime.max(metadata_updated_at)
}

fn read_cursor_store_db_metadata(conn: &Connection) -> Option<CursorStoreDbMetadata> {
    let (rows, _) = sqlite_table_string_rows(conn, "meta");
    let values = rows.into_iter().map(|(_, value)| value).collect::<Vec<_>>();
    parse_cursor_store_db_metadata(&values)
}

const MAX_CURSOR_FORK_BLOB_IDS: usize = 1024;
const MAX_CURSOR_FORK_STORES: usize = 64;

fn cursor_store_blob_ids(conn: &Connection) -> Option<HashSet<String>> {
    for column in ["id", "key"] {
        let sql = format!(
            "SELECT CASE WHEN length(CAST({column} AS BLOB)) = 64 THEN {column} END
               FROM blobs LIMIT ?1"
        );
        let Ok(mut stmt) = conn.prepare(&sql) else {
            continue;
        };
        let rows = stmt
            .query_map([MAX_CURSOR_FORK_BLOB_IDS + 1], |row| {
                row.get::<_, Option<String>>(0)
            })
            .ok()?;
        let mut ids = HashSet::new();
        for (index, row) in rows.enumerate() {
            if index == MAX_CURSOR_FORK_BLOB_IDS {
                return None;
            }
            if let Some(id) = row
                .ok()?
                .filter(|id| id.bytes().all(|byte| byte.is_ascii_hexdigit()))
            {
                ids.insert(id);
            }
        }
        return Some(ids);
    }
    None
}

fn cursor_store_db_fork_observation(child: &CursorStoreDbSnapshot) -> Option<ForkObservation> {
    let child_created_at = child.metadata.created_at?;
    let child_ids = child.blob_ids.as_ref()?;
    if child_ids.is_empty() || child.metadata.parent_session_id.is_some() {
        return None;
    }
    let entries = crate::discovery::source_fs::read_dir(&child.workspace_dir).ok()?;
    let mut eligible = Vec::new();
    for (index, entry) in entries.enumerate() {
        if index == MAX_CURSOR_FORK_STORES {
            return None;
        }
        let parent_path = entry.ok()?.path().join("store.db");
        if parent_path == child.path
            || !crate::discovery::source_fs::try_exists(&parent_path).ok()?
        {
            continue;
        }
        let parent = open_sqlite_readonly(&parent_path).ok()?;
        let snapshot = parent.unchecked_transaction().ok()?;
        let Some(metadata) = read_cursor_store_db_metadata(&snapshot) else {
            continue;
        };
        if metadata.session_id == child.metadata.session_id
            || metadata
                .created_at
                .is_none_or(|created_at| created_at > child_created_at)
        {
            continue;
        }
        let ids = cursor_store_blob_ids(&snapshot)?;
        if !ids.is_empty() && ids.len() < child_ids.len() && ids.is_subset(child_ids) {
            eligible.push((metadata.session_id, ids));
        }
    }
    let maximal = eligible
        .iter()
        .filter(|(parent, ids)| {
            !eligible.iter().any(|(other, other_ids)| {
                parent != other && ids.len() < other_ids.len() && ids.is_subset(other_ids)
            })
        })
        .collect::<Vec<_>>();
    let [(parent, ids)] = maximal.as_slice() else {
        return None;
    };
    Some(ForkObservation {
        parent_agent: "cursor".to_string(),
        parent_agent_session_id: parent.clone(),
        fork_kind: "fork".to_string(),
        provider_fork_point_id: None,
        detection_source: "stable_id_prefix".to_string(),
        confidence: 100,
        inherited_item_count: ids.len().try_into().ok(),
        extractor_version: "cursor-store-db-v1".to_string(),
    })
}

#[derive(Debug, Clone)]
struct CursorStoreDbMetadata {
    session_id: String,
    parent_session_id: Option<String>,
    cwd: Option<String>,
    model: Option<String>,
    /// Title written by `cursor-agent`. Both `/rename` and the CLI's
    /// AI-generated initial label land in the `meta.value.name` field
    /// of `~/.cursor/chats/<ws>/<agent>/store.db`. Surfaced on the
    /// synthetic metadata line so the scanner picks it up at Tier 2.
    title: Option<String>,
    created_at: Option<i64>,
    updated_at: Option<i64>,
}

fn parse_cursor_store_db_metadata(values: &[String]) -> Option<CursorStoreDbMetadata> {
    let mut session_id = None;
    let mut parent_session_id = None;
    let mut cwd = None;
    let mut model = None;
    let mut title = None;
    let mut created_at = None;
    let mut updated_at = None;

    for value in values {
        let Ok(json) = serde_json::from_str::<Value>(value) else {
            continue;
        };
        session_id = session_id
            .or_else(|| find_string_in_value(&json, &["agentId", "sessionId", "composerId", "id"]));
        parent_session_id = parent_session_id.or_else(|| {
            json.pointer("/subagentInfo/parentAgentId")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|id| is_safe_session_id(id))
                .map(str::to_owned)
        });
        cwd = cwd.or_else(|| {
            find_string_in_value(
                &json,
                &[
                    "workspacePath",
                    "cwd",
                    "workingDirectory",
                    "working_directory",
                    "path",
                ],
            )
        });
        model =
            model.or_else(|| find_string_in_value(&json, &["lastUsedModel", "modelName", "model"]));
        title = title.or_else(|| find_string_in_value(&json, &["name", "title", "customTitle"]));
        created_at = created_at.or_else(|| find_i64_in_value(&json, &["createdAt", "created_at"]));
        updated_at = updated_at
            .or_else(|| find_i64_in_value(&json, &["lastUpdatedAt", "updatedAt", "updated_at"]));
    }

    Some(CursorStoreDbMetadata {
        session_id: session_id?,
        parent_session_id,
        cwd,
        model,
        title,
        created_at,
        updated_at,
    })
}

fn cursor_store_db_subagent_observation(
    metadata: &CursorStoreDbMetadata,
) -> Option<ForkObservation> {
    metadata
        .parent_session_id
        .as_ref()
        .filter(|parent_id| *parent_id != &metadata.session_id)
        .map(|parent_id| ForkObservation {
            parent_agent: "cursor".to_owned(),
            parent_agent_session_id: parent_id.clone(),
            fork_kind: "subagent".to_owned(),
            provider_fork_point_id: None,
            detection_source: "store_db_subagent_info".to_owned(),
            confidence: 100,
            inherited_item_count: None,
            extractor_version: "cursor-store-db-v1".to_owned(),
        })
}

fn build_cursor_store_db_content(
    metadata: &CursorStoreDbMetadata,
    records: &[(String, String)],
    fork_observation: Option<&ForkObservation>,
) -> Option<String> {
    let mut lines = vec![
        json!({
            "sessionId": metadata.session_id,
            "session_id": metadata.session_id,
            "cwd": metadata.cwd,
            "workspacePath": metadata.cwd,
            "model": metadata.model,
            "title": metadata.title,
            "createdAt": metadata.created_at,
            "lastUpdatedAt": metadata.updated_at,
            "cursor_source": "store_db",
            "cursor_scope_ordering": "unproven",
            FORK_OBSERVATION_KEY: fork_observation,
        })
        .to_string(),
    ];
    for (blob_id, value) in records {
        let Ok(json) = serde_json::from_str::<Value>(value) else {
            lines.push(r#"{"type":"__unreadable_blob__"}"#.to_owned());
            continue;
        };
        if json.get("type").and_then(Value::as_str) == Some("__unreadable_blob__") {
            lines.push(json.to_string());
            continue;
        }
        let messages = extract_cursor_message_candidates(&json);
        if messages.is_empty() && json != json!({"messages": []}) {
            lines.push(
                json!({"type":"__unrecognized_store_blob__", "blobId":blob_id, "native":json})
                    .to_string(),
            );
        }
        for message in messages {
            lines.push(
                json!({
                    "role": message.role,
                    "content": message.content,
                    "timestamp": message.timestamp,
                    "model": message.model,
                    "bubbleId": message.record_id.as_deref().or_else(|| json.get("role").is_some().then_some(blob_id.as_str())),
                    "providerOptions": message.provider_options,
                })
                .to_string(),
            );
        }
    }
    if lines.len() <= 1 {
        None
    } else {
        Some(lines.join("\n"))
    }
}

#[derive(Debug, Clone)]
struct CursorMessageCandidate {
    role: String,
    content: Value,
    provider_options: Option<Value>,
    timestamp: Option<i64>,
    model: Option<String>,
    record_id: Option<String>,
}

fn extract_cursor_message_candidates(value: &Value) -> Vec<CursorMessageCandidate> {
    if let Some(message) = cursor_transport_message(value) {
        return vec![message];
    }
    let Some(map) = value.as_object() else {
        return Vec::new();
    };
    if map.len() != 1 {
        return Vec::new();
    }
    map.get("messages")
        .and_then(Value::as_array)
        .and_then(|items| {
            items
                .iter()
                .map(cursor_transport_message)
                .collect::<Option<Vec<_>>>()
        })
        .unwrap_or_default()
}

fn cursor_transport_message(value: &Value) -> Option<CursorMessageCandidate> {
    let map = value.as_object()?;
    if map.contains_key("type") {
        return None;
    }
    let role = map.get("role")?.as_str()?;
    let content = map.get("content")?;
    if !matches!(role, "user" | "assistant" | "tool" | "system")
        || !(content.is_string() || content.is_array())
        || content.as_str().is_some_and(|text| text.trim().is_empty())
    {
        return None;
    }
    Some(CursorMessageCandidate {
        role: role.to_string(),
        content: content.clone(),
        provider_options: map.get("providerOptions").cloned(),
        timestamp: map
            .get("createdAt")
            .and_then(Value::as_i64)
            .or_else(|| map.get("timestamp").and_then(Value::as_i64)),
        model: map
            .get("model")
            .and_then(Value::as_str)
            .map(ToOwned::to_owned)
            .or_else(|| {
                value
                    .pointer("/modelInfo/modelName")
                    .and_then(Value::as_str)
                    .map(ToOwned::to_owned)
            }),
        record_id: ["bubbleId", "messageId", "id"]
            .into_iter()
            .find_map(|key| map.get(key).and_then(Value::as_str))
            .map(ToOwned::to_owned),
    })
}

fn find_string_in_value(value: &Value, keys: &[&str]) -> Option<String> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(string) = map.get(*key).and_then(Value::as_str)
                    && !string.trim().is_empty()
                {
                    return Some(string.to_string());
                }
            }
            for child in map.values() {
                if let Some(found) = find_string_in_value(child, keys) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items
            .iter()
            .find_map(|item| find_string_in_value(item, keys)),
        _ => None,
    }
}

fn find_i64_in_value(value: &Value, keys: &[&str]) -> Option<i64> {
    match value {
        Value::Object(map) => {
            for key in keys {
                if let Some(number) = map.get(*key).and_then(Value::as_i64) {
                    return Some(number);
                }
            }
            for child in map.values() {
                if let Some(found) = find_i64_in_value(child, keys) {
                    return Some(found);
                }
            }
            None
        }
        Value::Array(items) => items.iter().find_map(|item| find_i64_in_value(item, keys)),
        _ => None,
    }
}

fn normalize_epoch_guess(value: i64) -> i64 {
    if value > 100_000_000_000 {
        value / 1000
    } else {
        value
    }
}

fn sqlite_table_exists(conn: &Connection, table: &str) -> bool {
    conn.query_row(
        "SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = ?1 LIMIT 1",
        params![table],
        |_| Ok(()),
    )
    .is_ok()
}

const MAX_CURSOR_STORE_ROWS: usize = 16_384;
const MAX_CURSOR_STORE_BYTES: usize = 16 * 1024 * 1024;
const MAX_CURSOR_STORE_VALUE_BYTES: usize = 2 * 1024 * 1024;

fn sqlite_table_string_rows(conn: &Connection, table: &str) -> (Vec<(String, String)>, bool) {
    let mut out = Vec::new();
    let (key, value) = if table == "blobs" && conn.prepare("SELECT id, data FROM blobs").is_ok() {
        ("id", "data")
    } else {
        ("key", "value")
    };
    let bounded_value = |column: &str| {
        format!(
            "CASE WHEN length(CAST({column} AS BLOB)) <= {MAX_CURSOR_STORE_VALUE_BYTES}
                  THEN CAST({column} AS TEXT) END"
        )
    };
    let direct_sql = format!(
        "SELECT {}, {} FROM {table} ORDER BY rowid LIMIT {}",
        bounded_value(key),
        bounded_value(value),
        MAX_CURSOR_STORE_ROWS + 1,
    );
    if let Ok(mut stmt) = conn.prepare(&direct_sql)
        && let Ok(rows) = stmt.query_map([], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
    {
        let mut unreadable = false;
        let mut retained_bytes = 0;
        for (index, row) in rows.enumerate() {
            if index == MAX_CURSOR_STORE_ROWS {
                return (out, true);
            }
            let Ok((key, value)) = row else {
                unreadable = true;
                continue;
            };
            retained_bytes += key.len() + value.len();
            if retained_bytes > MAX_CURSOR_STORE_BYTES {
                return (out, true);
            }
            // Cursor stores may contain binary or truncated blobs. Keep the
            // readable rows, but retain a partial marker when a relevant row
            // cannot be decoded.
            if looks_like_jsonish(&value) {
                out.push((key, value));
            } else if let Some(decoded) = decode_hex_jsonish(&value) {
                out.push((key, decoded));
            } else {
                unreadable = true;
            }
        }
        if !out.is_empty() {
            return (out, unreadable);
        }
    }

    let pragma = format!("PRAGMA table_info({table})");
    let Ok(mut info_stmt) = conn.prepare(&pragma) else {
        return (out, true);
    };
    let Ok(columns) = info_stmt.query_map([], |row| row.get::<_, String>(1)) else {
        return (out, true);
    };
    let columns = columns.flatten().collect::<Vec<_>>();
    if columns.is_empty() {
        return (out, true);
    }
    let columns = columns.into_iter().take(32).collect::<Vec<_>>();
    let selected = columns
        .iter()
        .map(|column| bounded_value(&format!("\"{}\"", column.replace('"', "\"\""))))
        .collect::<Vec<_>>()
        .join(", ");
    let sql = format!("SELECT {selected} FROM {table} LIMIT {MAX_CURSOR_STORE_ROWS}");
    let Ok(mut stmt) = conn.prepare(&sql) else {
        return (out, true);
    };
    let Ok(mut rows) = stmt.query([]) else {
        return (out, true);
    };
    let mut retained_bytes = 0;
    while let Ok(Some(row)) = rows.next() {
        let mut key = None;
        let mut value = None;
        for (idx, column) in columns.iter().enumerate() {
            if key.is_none()
                && (column == "key" || column == "id" || column.ends_with("Id"))
                && let Ok(text) = row.get::<_, String>(idx)
            {
                key = Some(text);
            }
            if value.is_none()
                && let Ok(text) = row.get::<_, String>(idx)
            {
                if looks_like_jsonish(&text) {
                    value = Some(text);
                } else if let Some(decoded) = decode_hex_jsonish(&text) {
                    value = Some(decoded);
                }
            }
        }
        if let Some(value) = value {
            let key = key.unwrap_or_else(|| table.to_owned());
            retained_bytes += key.len() + value.len();
            if retained_bytes > MAX_CURSOR_STORE_BYTES {
                break;
            }
            out.push((key, value));
        }
    }
    (out, true)
}

#[cfg(test)]
mod tests {

    fn assert_cursor_scope_ordering_gap(content: &str) {
        let header_line = content.lines().next().expect("session has a header");
        let header: Value =
            serde_json::from_str(header_line).expect("session header is valid JSON");
        assert_eq!(header["cursor_scope_ordering"], "unproven");
        let input = crate::analysis::SessionInput {
            agent: "cursor".into(),
            session_id: "synthetic".into(),
            source: crate::analysis::RawSource::Jsonl(content.to_owned()),
            fork_parent_session_id: None,
            source_format: Default::default(),
        };
        let mut collector = crate::analysis::SessionCollector::new("cursor", "synthetic");
        crate::analysis::reader_for("cursor")
            .visit(&input, &mut collector)
            .expect("Cursor reader accepts the synthetic session");
        assert!(
            collector
                .partial_reasons()
                .contains(&crate::analysis::PartialReason::AttributionIncomplete)
        );
    }

    #[test]
    fn cursor_discovery_tool_aliases_and_unknown_wrappers_never_promote_nested_users() {
        let values: Vec<Value> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cursor_characterization/discovery_boundaries.json"
        ))
        .unwrap();
        let metadata =
            parse_cursor_store_db_metadata(&[json!({"agentId":"synthetic"}).to_string()]).unwrap();
        for value in values {
            assert!(
                extract_cursor_message_candidates(&value).is_empty(),
                "{value}"
            );
            let content = build_cursor_store_db_content(
                &metadata,
                &[("unknown".into(), value.to_string())],
                None,
            )
            .unwrap();
            let raw: Value = serde_json::from_str(content.lines().nth(1).unwrap()).unwrap();
            assert_eq!(raw["type"], "__unrecognized_store_blob__");
            assert_eq!(raw["native"], value);
        }
        let messages = extract_cursor_message_candidates(&json!({"messages":[
            {"role":"user","content":"Recorded task"},
            {"role":"assistant","content":"Recorded proposal"}
        ]}));
        assert_eq!(messages.len(), 2);
    }

    #[test]
    fn cursor_store_row_order_and_timestamps_do_not_prove_scope_chronology() {
        let values: Vec<Value> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cursor_characterization/ordering_corrections.json"
        ))
        .unwrap();
        for order in [[0, 1], [1, 0]] {
            let temp = TempDir::new().unwrap();
            let path = temp.path().join("store.db");
            let db = create_cursor_store_db(&path);
            db.execute(
                "INSERT INTO meta VALUES ('session', ?1)",
                params![json!({"agentId":"synthetic"}).to_string()],
            )
            .unwrap();
            for index in order {
                db.execute(
                    "INSERT INTO blobs VALUES (?1, ?2)",
                    params![
                        values[index]["id"].as_str().unwrap(),
                        values[index].to_string()
                    ],
                )
                .unwrap();
            }
            drop(db);
            let snapshot = read_cursor_store_db_snapshot(&path).unwrap();
            let content =
                build_cursor_store_db_content(&snapshot.metadata, &snapshot.records, None).unwrap();
            assert_cursor_scope_ordering_gap(&content);
            let turns = content
                .lines()
                .skip(1)
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(turns.len(), 2);
            assert_eq!(turns[0]["content"], values[order[0]]["content"]);
            assert_eq!(turns[1]["content"], values[order[1]]["content"]);
        }
    }

    #[test]
    fn cursor_native_id_fallback_and_tied_timestamps_do_not_prove_scope_chronology() {
        let values: Vec<Value> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cursor_characterization/ordering_corrections.json"
        ))
        .unwrap();
        for order in [[0, 1], [1, 0]] {
            let temp = TempDir::new().unwrap();
            let db = create_cursor_db(&temp.path().join("state.vscdb"));
            db.execute(
                "INSERT INTO cursorDiskKV VALUES ('composerData:synthetic', '{}')",
                [],
            )
            .unwrap();
            for index in order {
                db.execute(
                    "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
                    params![
                        format!(
                            "bubbleId:synthetic:{}",
                            values[index]["id"].as_str().unwrap()
                        ),
                        values[index].to_string()
                    ],
                )
                .unwrap();
            }
            let content =
                build_desktop_cursor_session_content(&db, "synthetic", None, None, None).unwrap();
            assert_cursor_scope_ordering_gap(&content);
            let turns = content
                .lines()
                .skip(1)
                .map(|line| serde_json::from_str::<Value>(line).unwrap())
                .collect::<Vec<_>>();
            assert_eq!(turns[0]["bubbleId"], "a-correction");
            assert_eq!(turns[1]["bubbleId"], "z-first");
            assert_eq!(turns[0]["content"], values[1]["content"]);
            assert_eq!(turns[1]["content"], values[0]["content"]);
        }
    }

    #[test]
    fn cursor_native_scope_preserves_text_and_does_not_make_tool_fallbacks_user_scope() {
        let bubbles: Vec<Value> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cursor_characterization/native_scope_bubbles.json"
        ))
        .unwrap();
        assert_eq!(
            extract_cursor_bubble_text(&bubbles[0]).as_deref(),
            bubbles[0]["text"].as_str()
        );
        assert_eq!(
            extract_cursor_bubble_text(&bubbles[1]).as_deref(),
            bubbles[1]["richText"].as_str()
        );
        assert_eq!(extract_cursor_bubble_text(&bubbles[2]), None);
        assert_eq!(
            extract_cursor_bubble_text(&bubbles[3]).as_deref(),
            Some("approved")
        );
        assert_eq!(cursor_role_for_value(&bubbles[3]), Some("assistant"));
    }

    #[test]
    fn desktop_native_tool_bubbles_keep_full_ids_and_bounded_result_fields() {
        let temp = TempDir::new().unwrap();
        let db = create_cursor_db(&temp.path().join("state.vscdb"));
        let bubble_id = "bubble/t:call\nresult";
        db.execute("INSERT INTO cursorDiskKV VALUES ('composerData:synthetic', ?1)", params![json!({"fullConversationHeadersOnly":[{"bubbleId":bubble_id}], "conversationMap":{}}).to_string()]).unwrap();
        let tool = json!({"name":"run_terminal_command_v2", "toolCallId":"call\nresult", "status":"completed", "params":json!({"command":"cargo test parser"}).to_string(), "result":json!({"output":"Parser failed", "exitCode":1}).to_string(), "toolCallBinary":"excluded"});
        db.execute(
            "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
            params![
                format!("bubbleId:synthetic:{bubble_id}"),
                json!({"type":2,"bubbleId":bubble_id,"toolFormerData":tool}).to_string()
            ],
        )
        .unwrap();
        let content =
            build_desktop_cursor_session_content(&db, "synthetic", None, None, None).unwrap();
        let records = content
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records[0]["cursor_scope_ordering"], "recorded_headers");
        assert_eq!(records[1]["bubbleId"], bubble_id);
        assert_eq!(records[1]["cursor_tool_result"]["result"], tool["result"]);
        assert!(
            records[1]["cursor_tool_result"]
                .get("toolCallBinary")
                .is_none()
        );
        let oversized = json!({"toolFormerData":{"result":"x".repeat(crate::analysis::MAX_CONTENT_PART_BYTES+1)}});
        assert!(
            cursor_native_tool_fields(&oversized)
                .get("result")
                .is_none()
        );
    }

    #[test]
    fn cursor_native_missing_user_and_missing_bubble_prevent_complete_history() {
        let temp = TempDir::new().unwrap();
        let db = create_cursor_db(&temp.path().join("state.vscdb"));
        let bubbles: Vec<Value> = serde_json::from_str(include_str!(
            "../../../tests/fixtures/cursor_characterization/native_scope_bubbles.json"
        ))
        .unwrap();
        let mut headers = bubbles
            .iter()
            .map(|bubble| json!({"bubbleId":bubble["bubbleId"]}))
            .collect::<Vec<_>>();
        headers.push(json!({"bubbleId":"missing-bubble"}));
        db.execute(
            "INSERT INTO cursorDiskKV VALUES ('composerData:synthetic', ?1)",
            params![json!({"fullConversationHeadersOnly":headers}).to_string()],
        )
        .unwrap();
        for bubble in &bubbles {
            db.execute(
                "INSERT INTO cursorDiskKV VALUES (?1, ?2)",
                params![
                    format!(
                        "bubbleId:synthetic:{}",
                        bubble["bubbleId"].as_str().unwrap()
                    ),
                    bubble.to_string()
                ],
            )
            .unwrap();
        }
        let content =
            build_desktop_cursor_session_content(&db, "synthetic", None, None, None).unwrap();
        let records = content
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(records[1]["bubbleId"], "user-1");
        assert_eq!(records[1]["content"], bubbles[0]["text"]);
        assert_eq!(records[2]["content"], bubbles[1]["richText"]);
        assert_eq!(records[3]["type"], "__unavailable_user_content__");
        assert_eq!(records[4]["role"], "assistant");
        assert_eq!(records[5]["type"], "__missing_bubble__");
        let mut collector = crate::analysis::SessionCollector::new("cursor", "synthetic");
        let input = crate::analysis::SessionInput {
            agent: "cursor".into(),
            session_id: "synthetic".into(),
            source: crate::analysis::RawSource::Jsonl(content),
            fork_parent_session_id: None,
            source_format: Default::default(),
        };
        crate::analysis::reader_for("cursor")
            .visit(&input, &mut collector)
            .unwrap();
        assert!(
            collector
                .partial_reasons()
                .contains(&crate::analysis::PartialReason::UnrecognizedRecordType)
        );
    }

    #[test]
    fn cursor_store_generic_blobs_preserve_structure_order_and_identity() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("store.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);").unwrap();
        db.execute(
            "INSERT INTO meta VALUES ('session', ?1)",
            params![json!({"agentId":"synthetic-session"}).to_string()],
        )
        .unwrap();
        let source = include_str!(
            "../../../tests/fixtures/cursor_characterization/store_reader_blocks.jsonl"
        );
        for (index, line) in source.lines().enumerate() {
            db.execute(
                "INSERT INTO blobs VALUES (?1, ?2)",
                params![format!("blob-{index}"), line.as_bytes()],
            )
            .unwrap();
        }
        let (rows, unreadable) = sqlite_table_string_rows(&db, "blobs");
        assert!(!unreadable);
        assert_eq!(rows.len(), 4);
        drop(db);
        let candidate = build_cursor_store_db_session(&path).unwrap();
        let SessionSource::Inline { content, .. } = candidate.log.source else {
            panic!("expected inline store")
        };
        let messages = content
            .lines()
            .skip(1)
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .collect::<Vec<_>>();
        assert_eq!(messages.len(), 4);
        for (message, original) in messages.iter().zip(source.lines()) {
            let original: Value = serde_json::from_str(original).unwrap();
            assert_eq!(message["content"], original["content"]);
            assert_eq!(message["role"], original["role"]);
            assert_eq!(message["bubbleId"], original["id"]);
            assert_eq!(message["providerOptions"], original["providerOptions"]);
        }
        assert_eq!(messages[0]["content"], messages[3]["content"]);
    }

    #[test]
    fn cursor_store_does_not_extract_user_turns_from_tool_arguments() {
        let messages = extract_cursor_message_candidates(&json!({
            "role":"assistant",
            "content":[{"type":"tool-call","toolName":"Unknown","toolCallId":"call-1","args":{
                "role":"user","content":"This is not user authorization"
            }}]
        }));
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].role, "assistant");
        assert!(
            extract_cursor_message_candidates(&json!({
                "type":"tool-call","toolName":"Unknown","toolCallId":"call-1",
                "args":{"role":"user","content":"Not a user turn"}
            }))
            .is_empty()
        );
    }

    #[test]
    fn cursor_store_unreadable_blob_remains_a_parser_gap() {
        let metadata =
            parse_cursor_store_db_metadata(&[json!({"agentId":"synthetic"}).to_string()]).unwrap();
        let content = build_cursor_store_db_content(
            &metadata,
            &[
                (
                    "user-1".into(),
                    json!({"role":"user","content":"Task"}).to_string(),
                ),
                ("bad".into(), r#"{"type":"__unreadable_blob__"}"#.into()),
            ],
            None,
        )
        .unwrap();
        let mut collector = crate::analysis::SessionCollector::new("cursor", "synthetic");
        let input = crate::analysis::SessionInput {
            agent: "cursor".into(),
            session_id: "synthetic".into(),
            source: crate::analysis::RawSource::Jsonl(content),
            fork_parent_session_id: None,
            source_format: Default::default(),
        };
        crate::analysis::reader_for("cursor")
            .visit(&input, &mut collector)
            .unwrap();
        assert!(
            collector
                .partial_reasons()
                .contains(&crate::analysis::PartialReason::UnrecognizedRecordType)
        );
    }

    #[test]
    fn cursor_store_generic_schema_rejects_missing_metadata_and_marks_invalid_utf8() {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("store.db");
        let db = Connection::open(&path).unwrap();
        db.execute_batch("CREATE TABLE meta (key TEXT PRIMARY KEY, value TEXT); CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);").unwrap();
        db.execute("INSERT INTO blobs VALUES ('call', ?1)", params![json!({"role":"assistant","content":[{"type":"tool-call","toolCallId":"call-1","toolName":"Read","args":{}}]}).to_string().as_bytes()]).unwrap();
        assert!(read_cursor_store_db_snapshot(&path).is_none());
        db.execute(
            "INSERT INTO meta VALUES ('session', ?1)",
            params![json!({"agentId":"synthetic"}).to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO blobs VALUES ('bad', ?1)",
            params![vec![0xff_u8, 0xfe]],
        )
        .unwrap();
        let (rows, unreadable) = sqlite_table_string_rows(&db, "blobs");
        assert!(unreadable);
        assert_eq!(rows.len(), 1);
        drop(db);
        let snapshot = read_cursor_store_db_snapshot(&path).unwrap();
        assert!(
            snapshot
                .records
                .iter()
                .any(|(id, _)| id == "cursor-unreadable-blob")
        );
    }

    #[tokio::test]
    async fn cursor_store_discovery_does_not_scan_acp_or_unrelated_plans() {
        let home = TempDir::new().unwrap();
        let acp = home.path().join(".cursor/acp-sessions/synthetic-session");
        std::fs::create_dir_all(&acp).unwrap();
        seed_cursor_store_db(&acp.join("store.db"), "synthetic-session");
        let plans = home.path().join(".cursor/plans");
        std::fs::create_dir_all(&plans).unwrap();
        std::fs::write(plans.join("unrelated.plan.md"), "# Unrelated plan").unwrap();
        assert!(
            discover_store_db_sessions(home.path(), current_unix_epoch_for_tests(), 3600)
                .await
                .is_empty()
        );
    }

    /// Read back the [`ForkObservation`] an adapter embedded in a synthetic
    /// metadata header. Mirrors what a consumer of the rendered content does.
    fn embedded_fork_observation(content: &str) -> Option<ForkObservation> {
        let first = content.lines().next()?;
        let value: Value = serde_json::from_str(first).ok()?;
        serde_json::from_value(value.get(FORK_OBSERVATION_KEY)?.clone()).ok()
    }

    /// Stand-in for the duplicate detector an embedding application supplies:
    /// accepts a parent whose conversation items are a structural prefix of the
    /// child's, ignoring per-item ids. That copied prefix is the only evidence
    /// Cursor's desktop composers leave behind.
    fn prefix_duplicate_detector(parent_store: &str, child_store: &str) -> Option<ForkObservation> {
        fn structural(mut value: Value) -> Value {
            if let Value::Object(object) = &mut value {
                object.retain(|key, _| key != "bubbleId");
            }
            value
        }
        fn parts(store: &str) -> Option<(String, Vec<Value>)> {
            let value: Value = serde_json::from_str(store).ok()?;
            let id = value
                .pointer("/composer_header/composerId")?
                .as_str()?
                .to_string();
            let items = value
                .pointer("/composer_data/fullConversationHeadersOnly")?
                .as_array()?
                .iter()
                .cloned()
                .map(structural)
                .collect();
            Some((id, items))
        }
        let (parent_id, parent_items) = parts(parent_store)?;
        let (child_id, child_items) = parts(child_store)?;
        if parent_id == child_id
            || parent_items.is_empty()
            || child_items.len() <= parent_items.len()
            || !child_items.starts_with(&parent_items)
        {
            return None;
        }
        Some(ForkObservation {
            parent_agent: "cursor".to_string(),
            parent_agent_session_id: parent_id,
            fork_kind: "duplicate".to_string(),
            provider_fork_point_id: None,
            detection_source: "stable_id_prefix".to_string(),
            confidence: 100,
            inherited_item_count: parent_items.len().try_into().ok(),
            extractor_version: "test".to_string(),
        })
    }
    use super::app_config_dir_in;
    use super::*;
    use crate::discovery::scanner;
    use tempfile::TempDir;

    fn create_cursor_db(path: &Path) -> Connection {
        let conn = Connection::open(path).expect("test Cursor database should open");
        conn.execute_batch(
            "CREATE TABLE ItemTable (key TEXT PRIMARY KEY, value BLOB);
             CREATE TABLE cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);",
        )
        .expect("test Cursor database schema should initialize");
        conn
    }

    fn create_cursor_store_db(path: &Path) -> Connection {
        let conn = Connection::open(path).expect("test Cursor store database should open");
        conn.execute_batch(
            "CREATE TABLE meta (key TEXT PRIMARY KEY, value BLOB);
             CREATE TABLE blobs (key TEXT PRIMARY KEY, value BLOB);",
        )
        .expect("test Cursor store database schema should initialize");
        conn
    }

    fn synthetic_cursor_blob_id(index: usize) -> String {
        format!("{index:064x}")
    }

    fn seed_cursor_store_db_with_blobs(
        chats_root: &Path,
        workspace: &str,
        session_id: &str,
        created_at: i64,
        blob_indexes: impl IntoIterator<Item = usize>,
    ) {
        let path = chats_root.join(workspace).join(session_id).join("store.db");
        std::fs::create_dir_all(
            path.parent()
                .expect("test Cursor store path should have a parent"),
        )
        .expect("test Cursor store directory should be created");
        let db = Connection::open(path).expect("test Cursor store should open");
        db.execute_batch(
            "CREATE TABLE meta (key TEXT, value TEXT);
             CREATE TABLE blobs (id TEXT PRIMARY KEY, data BLOB);",
        )
        .expect("test Cursor store schema should initialize");
        let blob_ids = blob_indexes
            .into_iter()
            .map(synthetic_cursor_blob_id)
            .collect::<Vec<_>>();
        let meta = json!({
            "agentId": session_id,
            "latestRootBlobId": blob_ids.last(),
            "name": format!("Synthetic {session_id}"),
            "createdAt": created_at,
            "mode": "agent",
            "lastUsedModel": "synthetic-model",
        })
        .to_string();
        let hex = meta
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)",
            params!["0", hex],
        )
        .expect("test Cursor store metadata should be inserted");
        for (index, blob_id) in blob_ids.iter().enumerate() {
            let data = if index == 0 {
                json!({ "role": "user", "content": "Synthetic prompt" }).to_string()
            } else {
                "{}".to_string()
            };
            db.execute(
                "INSERT INTO blobs (id, data) VALUES (?1, ?2)",
                params![blob_id, data.as_bytes()],
            )
            .expect("test Cursor store blob should be inserted");
        }
    }

    fn cursor_store_observation(session: &CursorDiscoveredSession) -> Option<ForkObservation> {
        let SessionSource::Inline { content, .. } = &session.log.source else {
            panic!("expected inline Cursor store session")
        };
        serde_json::from_str::<Value>(
            content
                .lines()
                .next()
                .expect("inline Cursor store session should contain metadata"),
        )
        .expect("inline Cursor store metadata should be valid JSON")
        .get(FORK_OBSERVATION_KEY)
        .cloned()
        .filter(|value| !value.is_null())
        .and_then(|value| serde_json::from_value(value).ok())
    }

    #[test]
    fn cursor_store_db_reader_detects_the_19_of_27_fork_boundary() {
        let fixture: Value =
            serde_json::from_str(include_str!("tests/fixtures/cursor-cli-store-fork.json"))
                .unwrap();
        let parent_blob_ids = fixture["parent"]["blob_ids"].as_array().unwrap();
        let child_blob_ids = fixture["child"]["blob_ids"].as_array().unwrap();
        assert_eq!(parent_blob_ids.len(), 19);
        assert_eq!(child_blob_ids.len(), 27);
        assert!(parent_blob_ids.iter().all(|id| child_blob_ids.contains(id)));

        let temp = TempDir::new().unwrap();
        let chats_root = temp.path().join("chats");
        seed_cursor_store_db_with_blobs(
            &chats_root,
            "workspace-a",
            "parent-session",
            1_000,
            0..parent_blob_ids.len(),
        );
        seed_cursor_store_db_with_blobs(
            &chats_root,
            "workspace-a",
            "child-session",
            2_000,
            0..child_blob_ids.len(),
        );

        let sessions = query_cursor_store_db_sessions(&chats_root, i64::MIN);
        let child = sessions
            .iter()
            .find(|session| session.canonical_id.as_deref() == Some("child-session"))
            .unwrap();
        let observation = cursor_store_observation(child).expect("strict blob subset lineage");
        assert_eq!(observation.parent_agent, "cursor");
        assert_eq!(observation.parent_agent_session_id, "parent-session");
        assert_eq!(observation.fork_kind, "fork");
        assert_eq!(observation.detection_source, "stable_id_prefix");
        assert_eq!(observation.inherited_item_count, Some(19));
        assert_eq!(observation.confidence, 100);
        assert_eq!(observation.extractor_version, "cursor-store-db-v1");
    }

    #[test]
    fn cursor_store_db_reader_rejects_independent_partial_overlap() {
        let temp = TempDir::new().unwrap();
        let chats_root = temp.path().join("chats");
        seed_cursor_store_db_with_blobs(&chats_root, "workspace-a", "independent-a", 1_000, 0..19);
        seed_cursor_store_db_with_blobs(&chats_root, "workspace-a", "independent-b", 2_000, 10..37);

        let sessions = query_cursor_store_db_sessions(&chats_root, i64::MIN);
        assert!(
            sessions
                .iter()
                .all(|session| cursor_store_observation(session).is_none())
        );
    }

    #[test]
    fn cursor_store_db_reader_rejects_ambiguous_maximal_parents() {
        let temp = TempDir::new().unwrap();
        let chats_root = temp.path().join("chats");
        seed_cursor_store_db_with_blobs(&chats_root, "workspace-a", "parent-a", 1_000, 0..19);
        seed_cursor_store_db_with_blobs(
            &chats_root,
            "workspace-a",
            "parent-b",
            1_000,
            (0..18).chain(std::iter::once(19)),
        );
        seed_cursor_store_db_with_blobs(&chats_root, "workspace-a", "child-session", 2_000, 0..27);

        let sessions = query_cursor_store_db_sessions(&chats_root, i64::MIN);
        let child = sessions
            .iter()
            .find(|session| session.canonical_id.as_deref() == Some("child-session"))
            .unwrap();
        assert!(cursor_store_observation(child).is_none());
    }

    #[test]
    fn cursor_store_db_reader_never_links_same_session_id_to_itself() {
        let temp = TempDir::new().unwrap();
        let chats_root = temp.path().join("chats");
        seed_cursor_store_db_with_blobs(
            &chats_root,
            "workspace-a",
            "resumed-session",
            1_000,
            0..19,
        );
        seed_cursor_store_db_with_blobs(
            &chats_root,
            "workspace-a",
            "resumed-session-copy",
            2_000,
            0..27,
        );
        let copied_path = chats_root
            .join("workspace-a")
            .join("resumed-session-copy")
            .join("store.db");
        let db = Connection::open(copied_path).unwrap();
        let meta = json!({
            "agentId": "resumed-session",
            "createdAt": 2_000,
            "name": "Synthetic resume",
        })
        .to_string();
        let hex = meta
            .bytes()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        db.execute("UPDATE meta SET value = ?1 WHERE key = '0'", params![hex])
            .unwrap();

        let sessions = query_cursor_store_db_sessions(&chats_root, i64::MIN);
        assert!(
            sessions
                .iter()
                .all(|session| cursor_store_observation(session).is_none())
        );
    }

    #[test]
    #[ignore = "requires a recent local Cursor Agent /fork"]
    fn live_cursor_cli_fork_store_matches_reader_contract() {
        let home = crate::paths::home_dir().expect("home directory");
        let sessions = query_cursor_store_db_sessions(&home.join(".cursor/chats"), i64::MIN);
        let observation = sessions
            .iter()
            .find_map(cursor_store_observation)
            .expect("a fixture-proven Cursor CLI fork");
        assert_eq!(observation.parent_agent, "cursor");
        assert_eq!(observation.fork_kind, "fork");
        assert_eq!(observation.inherited_item_count, Some(19));
    }

    async fn write_workspace(path: &Path, folder: &str, composer_id: &str, updated_at: i64) {
        tokio::fs::create_dir_all(path)
            .await
            .expect("test Cursor workspace directory should be created");
        tokio::fs::write(
            path.join("workspace.json"),
            json!({ "folder": folder }).to_string(),
        )
        .await
        .expect("test Cursor workspace metadata should be written");
        let db = create_cursor_db(&path.join("state.vscdb"));
        db.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            params![
                "composer.composerData",
                json!({
                    "allComposers": [{
                        "composerId": composer_id,
                        "lastUpdatedAt": updated_at,
                        "createdAt": updated_at - 1000,
                    }]
                })
                .to_string()
            ],
        )
        .expect("test Cursor workspace composer data should be inserted");
    }

    fn seed_global_cursor_session(path: &Path, composer_id: &str) {
        let db = create_cursor_db(path);
        db.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            params![
                format!("composerData:{composer_id}"),
                json!({
                    "composerId": composer_id,
                    "createdAt": 1_775_083_355_225i64,
                    "lastUpdatedAt": 1_775_083_382_256i64,
                    "modelConfig": { "modelName": "composer-2" },
                    "fullConversationHeadersOnly": [
                        { "bubbleId": "u1", "type": 1 },
                        { "bubbleId": "a1", "type": 2 }
                    ]
                })
                .to_string()
            ],
        )
        .expect("test Cursor composer data should be inserted");
        db.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            params![
                format!("bubbleId:{composer_id}:u1"),
                json!({
                    "type": 1,
                    "text": "Explain the architecture",
                    "createdAt": "2026-04-01T22:42:55.658Z",
                    "modelInfo": { "modelName": "composer-2" }
                })
                .to_string()
            ],
        )
        .expect("test Cursor user bubble should be inserted");
        db.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            params![
                format!("bubbleId:{composer_id}:a1"),
                json!({
                    "type": 2,
                    "markdown": "Here is the architecture.",
                    "createdAt": "2026-04-01T22:42:57.468Z"
                })
                .to_string()
            ],
        )
        .expect("test Cursor assistant bubble should be inserted");
    }

    #[test]
    fn cursor_desktop_reader_embeds_only_verified_duplicate_lineage() {
        let temp = TempDir::new().unwrap();
        let ws_root = temp.path().join("workspaceStorage");
        let workspace = ws_root.join("workspace-1");
        std::fs::create_dir_all(&workspace).unwrap();
        std::fs::write(
            workspace.join("workspace.json"),
            json!({ "folder": "/tmp/repo" }).to_string(),
        )
        .unwrap();
        let workspace_db = create_cursor_db(&workspace.join("state.vscdb"));
        workspace_db
            .execute(
                "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
                params![
                    "composer.composerData",
                    json!({
                        "allComposers": [
                            { "composerId": "parent", "lastUpdatedAt": 2_000_000, "isSubagent": 0 },
                            { "composerId": "child", "lastUpdatedAt": 3_000_000, "isSubagent": 0 }
                        ]
                    })
                    .to_string()
                ],
            )
            .unwrap();
        let global_path = temp.path().join("global.vscdb");
        let global = create_cursor_db(&global_path);
        for (id, headers) in [
            (
                "parent",
                json!([
                    { "bubbleId": "parent-u", "type": 1, "grouping": { "hasText": true } },
                    { "bubbleId": "parent-a", "type": 2, "grouping": { "hasText": true } }
                ]),
            ),
            (
                "child",
                json!([
                    { "bubbleId": "child-u", "type": 1, "grouping": { "hasText": true } },
                    { "bubbleId": "child-a", "type": 2, "grouping": { "hasText": true } },
                    { "bubbleId": "child-u2", "type": 1, "grouping": { "hasText": true } }
                ]),
            ),
        ] {
            global
                .execute(
                    "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                    params![
                        format!("composerData:{id}"),
                        json!({
                            "composerId": id,
                            "fullConversationHeadersOnly": headers,
                            "isBestOfNSubcomposer": false
                        })
                        .to_string()
                    ],
                )
                .unwrap();
        }
        for (id, bubble, kind, text) in [
            ("parent", "parent-u", 1, "question"),
            ("parent", "parent-a", 2, "answer"),
            ("child", "child-u", 1, "question"),
            ("child", "child-a", 2, "answer"),
            ("child", "child-u2", 1, "follow up"),
        ] {
            global
                .execute(
                    "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
                    params![
                        format!("bubbleId:{id}:{bubble}"),
                        json!({ "type": kind, "text": text }).to_string()
                    ],
                )
                .unwrap();
        }
        drop(global);

        let sessions = query_cursor_desktop_sessions(
            &ws_root,
            &global_path,
            4_000,
            4_000,
            Some(prefix_duplicate_detector),
        );
        let child = sessions
            .iter()
            .find(|session| session.canonical_id.as_deref() == Some("child"))
            .unwrap();
        let SessionSource::Inline { content, .. } = &child.log.source else {
            panic!("expected inline Cursor session")
        };
        let observation = embedded_fork_observation(content).expect("duplicate lineage");
        assert_eq!(observation.parent_agent_session_id, "parent");
        assert_eq!(observation.inherited_item_count, Some(2));
    }

    fn seed_cursor_store_db(path: &Path, session_id: &str) {
        let db = create_cursor_store_db(path);
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)",
            params![
                "sessionMeta",
                json!({
                    "agentId": session_id,
                    "workspacePath": "/Users/avery/dev/demo-cli",
                    "lastUsedModel": "claude-sonnet-4",
                    "createdAt": 1_775_083_355_225i64,
                    "lastUpdatedAt": 1_775_083_382_256i64,
                })
                .to_string()
            ],
        )
        .expect("test Cursor store session metadata should be inserted");
        db.execute(
            "INSERT INTO blobs (key, value) VALUES (?1, ?2)",
            params![
                "message-1",
                json!({
                    "messages": [
                        {"role": "user", "content": "Investigate the outage", "createdAt": 1_775_083_355_225i64},
                        {"role": "assistant", "content": "Here is the outage analysis.", "createdAt": 1_775_083_382_256i64}
                    ]
                })
                .to_string()
            ],
        )
        .expect("test Cursor store messages should be inserted");
    }

    #[tokio::test]
    async fn test_cursor_log_dirs_collects_chat_sessions_and_agent_transcripts() {
        let home = TempDir::new().unwrap();

        let ws_root = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("workspaceStorage")
            .join("abc")
            .join("chatSessions");
        tokio::fs::create_dir_all(&ws_root).await.unwrap();

        let transcripts_dir = home
            .path()
            .join(".cursor")
            .join("projects")
            .join("Users-avery-dev-demo-cli")
            .join("agent-transcripts")
            .join("conversation");
        tokio::fs::create_dir_all(&transcripts_dir).await.unwrap();
        tokio::fs::write(transcripts_dir.join("conversation.jsonl"), "{}\n")
            .await
            .unwrap();

        let dirs = log_dirs_in(home.path()).await;

        assert!(dirs.contains(&ws_root));
        assert!(dirs.iter().any(|dir| dir.ends_with("agent-transcripts")));
    }

    #[tokio::test]
    async fn test_cursor_log_dirs_ignore_non_session_project_dirs() {
        let home = TempDir::new().unwrap();
        let agent_tools_dir = home
            .path()
            .join(".cursor")
            .join("projects")
            .join("p1")
            .join("agent-tools");
        tokio::fs::create_dir_all(&agent_tools_dir).await.unwrap();
        tokio::fs::write(agent_tools_dir.join("tool.txt"), "content")
            .await
            .unwrap();

        let terminals_dir = home
            .path()
            .join(".cursor")
            .join("projects")
            .join("p1")
            .join("terminals");
        tokio::fs::create_dir_all(&terminals_dir).await.unwrap();
        tokio::fs::write(terminals_dir.join("1.txt"), "content")
            .await
            .unwrap();

        let dirs = log_dirs_in(home.path()).await;
        assert!(dirs.is_empty());
    }

    // F2: the walk never enters a directory past the documented depth, so a
    // project's other subdirectories (`canvases`, and anything else it
    // accumulates) are never read.
    #[tokio::test]
    async fn test_collect_agent_transcript_dirs_ignores_agent_transcripts_one_level_too_deep() {
        let home = TempDir::new().unwrap();
        let projects_dir = home.path().join(".cursor").join("projects");

        let too_deep = projects_dir
            .join("some-project")
            .join("canvases")
            .join("agent-transcripts");
        tokio::fs::create_dir_all(&too_deep).await.unwrap();

        let dirs = collect_agent_transcript_dirs(&projects_dir).await;

        assert!(!dirs.contains(&too_deep));
    }

    // Regression guard: an mtime gate on the project directory is wrong here
    // (see `MAX_TRANSCRIPT_WALK_DEPTH`'s doc comment) because a new session
    // file never touches it — only `agent-transcripts/` itself. A project
    // last used outside any recency window must still surface a session
    // added to it since.
    #[tokio::test]
    async fn test_collect_agent_transcript_dirs_finds_transcripts_under_an_old_project_dir() {
        let home = TempDir::new().unwrap();
        let projects_dir = home.path().join(".cursor").join("projects");

        let project_dir = projects_dir.join("old-project");
        let transcripts = project_dir.join("agent-transcripts");
        tokio::fs::create_dir_all(&transcripts).await.unwrap();
        // 30 days old — well outside any recency window this agent uses.
        crate::discovery::set_file_mtime(&project_dir, 1_700_000_000 - 30 * 86_400);

        let dirs = collect_agent_transcript_dirs(&projects_dir).await;

        assert!(dirs.contains(&transcripts));
    }

    #[tokio::test]
    async fn test_cursor_discovers_agent_transcript_and_recovers_metadata() {
        let home = TempDir::new().unwrap();
        let repo_root = home
            .path()
            .join("Users")
            .join("zack")
            .join("dev")
            .join("demo-cli");
        tokio::fs::create_dir_all(&repo_root).await.unwrap();

        let transcript = home
            .path()
            .join(".cursor")
            .join("projects")
            .join(encode_cursor_project_workspace_key(&repo_root))
            .join("agent-transcripts")
            .join("abc")
            .join("abc.jsonl");
        tokio::fs::create_dir_all(transcript.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(
            &transcript,
            "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
        )
        .await
        .unwrap();

        let now = std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64;
        let logs = discover_recent_in(home.path(), now, 3600, None).await;
        assert_eq!(logs.len(), 1);

        let content = match &logs[0].source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline transcript"),
            SessionSource::ProviderDb { .. } => panic!("expected inline transcript"),
        };
        let metadata = scanner::parse_session_metadata_str(content);
        assert_eq!(metadata.session_id.as_deref(), Some("abc"));
        assert_eq!(
            metadata.cwd.as_deref(),
            Some(repo_root.to_string_lossy().as_ref())
        );
    }

    #[cfg(target_os = "macos")]
    #[tokio::test]
    async fn cursor_agent_workspace_key_resolves_after_protected_folder_grant() {
        let home = TempDir::new().unwrap();
        let repo_root = home.path().join("Documents").join("repo");
        tokio::fs::create_dir_all(&repo_root).await.unwrap();

        let transcript = home
            .path()
            .join(".cursor")
            .join("projects")
            .join(encode_cursor_project_workspace_key(&repo_root))
            .join("agent-transcripts")
            .join("abc")
            .join("abc.jsonl");
        tokio::fs::create_dir_all(transcript.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(
            &transcript,
            "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hi\"}]}}\n",
        )
        .await
        .unwrap();
        let now = current_unix_epoch_for_tests();

        let no_grants = ProjectAccessSnapshot::new(HashSet::new(), || true);
        let before_grant =
            discover_recent_in_with_project_access(home.path(), now, 3600, None, &no_grants).await;
        let SessionSource::Inline { content, .. } = &before_grant[0].source else {
            panic!("expected the inline Cursor transcript");
        };
        assert_eq!(scanner::parse_session_metadata_str(content).cwd, None);

        let granted = ProjectAccessSnapshot::new(HashSet::from(["Documents".to_owned()]), || true);
        let after_grant =
            discover_recent_in_with_project_access(home.path(), now, 3600, None, &granted).await;
        let SessionSource::Inline { content, .. } = &after_grant[0].source else {
            panic!("expected the inline Cursor transcript");
        };
        assert_eq!(
            scanner::parse_session_metadata_str(content).cwd.as_deref(),
            Some(repo_root.to_string_lossy().as_ref())
        );
    }

    #[test]
    fn cursor_agent_subagent_path_proves_parent_session() {
        let child = Path::new(
            "/home/.cursor/projects/workspace/agent-transcripts/parent-123/subagents/child-456.jsonl",
        );
        assert_eq!(
            cursor_agent_subagent_parent(child).as_deref(),
            Some("parent-123")
        );

        let top_level = Path::new(
            "/home/.cursor/projects/workspace/agent-transcripts/parent-123/parent-123.jsonl",
        );
        assert!(cursor_agent_subagent_parent(top_level).is_none());

        let unsafe_parent = Path::new(
            "/home/.cursor/projects/workspace/agent-transcripts/../subagents/child.jsonl",
        );
        assert!(cursor_agent_subagent_parent(unsafe_parent).is_none());

        let nested = Path::new(
            "/home/.cursor/projects/workspace/agent-transcripts/parent-123/artifacts/subagents/child.jsonl",
        );
        assert!(cursor_agent_subagent_parent(nested).is_none());
    }

    #[tokio::test]
    async fn cursor_agent_discovery_embeds_subagent_parent_observation() {
        let home = TempDir::new().unwrap();
        let transcripts = home
            .path()
            .join(".cursor/projects/workspace/agent-transcripts");
        let parent_id = "parent-123";
        let child_id = "child-456";
        let parent = transcripts
            .join(parent_id)
            .join(format!("{parent_id}.jsonl"));
        let child = transcripts
            .join(parent_id)
            .join("subagents")
            .join(format!("{child_id}.jsonl"));
        tokio::fs::create_dir_all(parent.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::create_dir_all(child.parent().unwrap())
            .await
            .unwrap();
        let body = "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"hello\"}]}}\n";
        tokio::fs::write(&parent, body).await.unwrap();
        tokio::fs::write(&child, body).await.unwrap();

        let logs =
            discover_recent_in(home.path(), current_unix_epoch_for_tests(), 3600, None).await;
        let child_content = logs
            .iter()
            .find_map(|log| {
                let SessionSource::Inline { content, .. } = &log.source else {
                    return None;
                };
                (scanner::parse_session_metadata_str(content)
                    .session_id
                    .as_deref()
                    == Some(child_id))
                .then_some(content.as_str())
            })
            .expect("child transcript should be discovered");
        let observation = embedded_fork_observation(child_content).expect("parent observation");
        assert_eq!(observation.parent_agent_session_id, parent_id);
        assert_eq!(observation.fork_kind, "subagent");
        assert_eq!(observation.detection_source, "subagent_path");
        assert_eq!(observation.confidence, 100);
    }

    #[tokio::test]
    async fn test_cursor_discovers_desktop_state_vscdb_sessions() {
        let home = TempDir::new().unwrap();
        let global_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("globalStorage");
        tokio::fs::create_dir_all(&global_dir).await.unwrap();
        seed_global_cursor_session(&global_dir.join("state.vscdb"), "composer-1");

        let workspace_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("workspaceStorage")
            .join("workspace-1");
        write_workspace(
            &workspace_dir,
            if cfg!(windows) {
                "file:///C:/cursor-test-workspace"
            } else {
                "file:///tmp/cursor-test-workspace"
            },
            "composer-1",
            1_775_083_382_256i64,
        )
        .await;

        let logs = discover_recent_in(home.path(), 1_775_083_400, 3600, None).await;
        assert_eq!(logs.len(), 1);
        let content = match &logs[0].source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline desktop log"),
            SessionSource::ProviderDb { .. } => panic!("expected inline desktop log"),
        };
        let metadata = scanner::parse_session_metadata_str(content);
        assert_eq!(metadata.session_id.as_deref(), Some("composer-1"));
        assert_eq!(
            metadata.cwd.as_deref(),
            Some(if cfg!(windows) {
                "C:/cursor-test-workspace"
            } else {
                "/tmp/cursor-test-workspace"
            })
        );
        assert!(content.contains("Explain the architecture"));
        assert!(content.contains("Here is the architecture."));
    }

    /// Helper for the migrated-blob test. Mirrors `write_workspace` but seeds
    /// `composer.composerData` in the post-migration shape
    /// (`selectedComposerIds[]` + `hasMigratedComposerData: true`), which is
    /// what Cursor writes today.
    async fn write_workspace_migrated(path: &Path, folder: &str, composer_ids: &[&str]) {
        tokio::fs::create_dir_all(path).await.unwrap();
        tokio::fs::write(
            path.join("workspace.json"),
            json!({ "folder": folder }).to_string(),
        )
        .await
        .expect("migrated test Cursor workspace metadata should be written");
        let db = create_cursor_db(&path.join("state.vscdb"));
        db.execute(
            "INSERT INTO ItemTable (key, value) VALUES (?1, ?2)",
            params![
                "composer.composerData",
                json!({
                    "selectedComposerIds": composer_ids,
                    "lastFocusedComposerIds": composer_ids,
                    "hasMigratedComposerData": true,
                    "hasMigratedMultipleComposers": true,
                })
                .to_string()
            ],
        )
        .expect("migrated test Cursor composer data should be inserted");
    }

    /// Seed a composer with an explicit `name` field (Cursor's title slot,
    /// used by both AI-set initial names and user renames).
    fn seed_global_cursor_session_with_name(path: &Path, composer_id: &str, name: &str) {
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS ItemTable (key TEXT PRIMARY KEY, value BLOB);
             CREATE TABLE IF NOT EXISTS cursorDiskKV (key TEXT PRIMARY KEY, value BLOB);",
        )
        .expect("named test Cursor database schema should initialize");
        db.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            params![
                format!("composerData:{composer_id}"),
                json!({
                    "composerId": composer_id,
                    "name": name,
                    "createdAt": 1_775_083_355_225i64,
                    "lastUpdatedAt": 1_775_083_382_256i64,
                    "fullConversationHeadersOnly": [
                        { "bubbleId": "u1", "type": 1 }
                    ]
                })
                .to_string()
            ],
        )
        .expect("named test Cursor composer data should be inserted");
        db.execute(
            "INSERT INTO cursorDiskKV (key, value) VALUES (?1, ?2)",
            params![
                format!("bubbleId:{composer_id}:u1"),
                json!({
                    "type": 1,
                    "text": "any prompt",
                    "createdAt": "2026-04-01T22:42:55.658Z",
                })
                .to_string()
            ],
        )
        .expect("named test Cursor user bubble should be inserted");
    }

    #[tokio::test]
    async fn test_cursor_desktop_session_uses_composer_name_as_title() {
        // Composer's `name` field is Cursor IDE's title slot. AI-generated
        // initial names and user-renamed titles both land here. Assert the
        // scanner picks it up via Tier 2 (ExplicitField) so it beats the
        // first-message fallback, and the provenance is `Explicit`.
        use crate::discovery::scanner::TitleSource;

        let home = TempDir::new().unwrap();
        let global_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("globalStorage");
        tokio::fs::create_dir_all(&global_dir).await.unwrap();
        seed_global_cursor_session_with_name(
            &global_dir.join("state.vscdb"),
            "composer-1",
            "(RENAME) Hello world test from Cursor IDE",
        );

        let workspace_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("workspaceStorage")
            .join("workspace-1");
        write_workspace_migrated(
            &workspace_dir,
            if cfg!(windows) {
                "file:///C:/cursor-test-workspace"
            } else {
                "file:///tmp/cursor-test-workspace"
            },
            &["composer-1"],
        )
        .await;

        let logs = discover_recent_in(home.path(), 1_775_083_400, 3600, None).await;
        assert_eq!(logs.len(), 1);
        let content = match &logs[0].source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline desktop log"),
            SessionSource::ProviderDb { .. } => panic!("expected inline desktop log"),
        };
        let metadata = scanner::parse_session_metadata_str(content);
        assert_eq!(
            metadata.title.as_deref(),
            Some("(RENAME) Hello world test from Cursor IDE")
        );
        assert_eq!(metadata.title_source, Some(TitleSource::Explicit));
    }

    #[tokio::test]
    async fn test_cursor_discovers_desktop_sessions_with_migrated_workspace_blob() {
        // Real on-disk shape from a current Cursor install: the workspace
        // `composer.composerData` blob only carries id lists; the per-composer
        // `lastUpdatedAt` lives in the global `cursorDiskKV.composerData:<id>`
        // row. Verifies the fallback path through
        // `fetch_composer_last_updated_at_ms`.
        let home = TempDir::new().unwrap();
        let global_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("globalStorage");
        tokio::fs::create_dir_all(&global_dir).await.unwrap();
        seed_global_cursor_session(&global_dir.join("state.vscdb"), "composer-1");

        let workspace_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("workspaceStorage")
            .join("workspace-1");
        write_workspace_migrated(
            &workspace_dir,
            if cfg!(windows) {
                "file:///C:/cursor-test-workspace"
            } else {
                "file:///tmp/cursor-test-workspace"
            },
            &["composer-1"],
        )
        .await;

        let logs = discover_recent_in(home.path(), 1_775_083_400, 3600, None).await;
        assert_eq!(
            logs.len(),
            1,
            "expected one Cursor IDE session from migrated workspace blob"
        );
        let content = match &logs[0].source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline desktop log"),
            SessionSource::ProviderDb { .. } => panic!("expected inline desktop log"),
        };
        let metadata = scanner::parse_session_metadata_str(content);
        assert_eq!(metadata.session_id.as_deref(), Some("composer-1"));
        assert!(content.contains("Explain the architecture"));
    }

    #[test]
    fn test_cursor_dedupe_preserves_bubble_order() {
        let mut ids = vec![
            "bubble-2".to_string(),
            "bubble-10".to_string(),
            "bubble-2".to_string(),
            "bubble-1".to_string(),
        ];

        dedupe_preserving_order(&mut ids);

        assert_eq!(ids, vec!["bubble-2", "bubble-10", "bubble-1"]);
    }

    #[test]
    fn cursor_store_db_metadata_proves_subagent_parent() {
        let metadata = parse_cursor_store_db_metadata(&[json!({
            "agentId": "child-456",
            "subagentInfo": {"parentAgentId": " parent-123 "},
        })
        .to_string()])
        .expect("session metadata");
        let observation = cursor_store_db_subagent_observation(&metadata).expect("parent link");

        assert_eq!(observation.parent_agent_session_id, "parent-123");
        assert_eq!(observation.fork_kind, "subagent");
        assert_eq!(observation.detection_source, "store_db_subagent_info");
        assert_eq!(observation.confidence, 100);

        let invalid = parse_cursor_store_db_metadata(&[json!({
            "agentId": "child-456",
            "subagentInfo": {"parentAgentId": "../parent-123"},
        })
        .to_string()])
        .expect("session metadata");
        assert!(cursor_store_db_subagent_observation(&invalid).is_none());
    }

    #[tokio::test]
    async fn test_cursor_discovers_store_db_sessions() {
        let home = TempDir::new().unwrap();
        let store_dir = home
            .path()
            .join(".cursor")
            .join("chats")
            .join("a")
            .join("b");
        tokio::fs::create_dir_all(&store_dir).await.unwrap();
        seed_cursor_store_db(&store_dir.join("store.db"), "store-session-1");

        let logs =
            discover_store_db_sessions(home.path(), current_unix_epoch_for_tests(), 3600).await;
        assert_eq!(logs.len(), 1);
        let content = match &logs[0].log.source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline store db session"),
            SessionSource::ProviderDb { .. } => panic!("expected inline store db session"),
        };
        let metadata = scanner::parse_session_metadata_str(content);
        assert_eq!(metadata.session_id.as_deref(), Some("store-session-1"));
        assert_eq!(metadata.cwd.as_deref(), Some("/Users/avery/dev/demo-cli"));
        assert!(content.contains("Investigate the outage"));
        assert!(content.contains("Here is the outage analysis."));
        let access = ProjectAccessSnapshot::new(HashSet::new(), || true);
        let label = logs[0].log.source_label();
        let Some(SessionSource::Inline {
            content: reopened, ..
        }) = claimed::claimed_source_in(home.path(), &label, "store-session-1", &access).await
        else {
            panic!("missing store session")
        };
        assert_eq!(&reopened, content);
        assert!(
            claimed::claimed_source_in(home.path(), &label, "wrong", &access)
                .await
                .is_none()
        );
    }

    /// Seed a `store.db` with a `meta` blob carrying a `name` field but no
    /// workspace path — matches the actual on-disk shape of
    /// `~/.cursor/chats/<ws>/<agent>/store.db` written by `cursor-agent`
    /// (workspace path is recoverable only via the agent-transcripts side).
    fn seed_cursor_store_db_named_no_cwd(path: &Path, session_id: &str, name: &str) {
        let db = create_cursor_store_db(path);
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)",
            params![
                "sessionMeta",
                json!({
                    "agentId": session_id,
                    "name": name,
                    "lastUsedModel": "composer-2.5",
                    "createdAt": current_unix_epoch_for_tests() * 1000 - 60_000,
                    "lastUpdatedAt": current_unix_epoch_for_tests() * 1000,
                })
                .to_string()
            ],
        )
        .expect("named test Cursor store metadata should be inserted");
        db.execute(
            "INSERT INTO blobs (key, value) VALUES (?1, ?2)",
            params![
                "message-1",
                json!({
                    "messages": [
                        {"role": "user", "content": "doesn't matter — store.db `name` should win", "createdAt": 1i64},
                    ]
                })
                .to_string()
            ],
        )
        .expect("named test Cursor store message should be inserted");
    }

    #[test]
    fn test_decode_hex_jsonish_decodes_real_meta_blob_shape() {
        // Mirrors the exact bytes Cursor writes into
        // `~/.cursor/chats/*/store.db#meta.value`: literal ASCII hex of a
        // JSON document, stored in a TEXT column.
        let json = r#"{"agentId":"x","name":"renamed"}"#;
        let hex: String = json.bytes().map(|b| format!("{:02x}", b)).collect();
        let decoded = decode_hex_jsonish(&hex).expect("hex-encoded json must decode");
        assert_eq!(decoded, json);
    }

    #[test]
    fn test_decode_hex_jsonish_rejects_plain_json_and_garbage() {
        assert!(decode_hex_jsonish("{\"already\":\"json\"}").is_none());
        assert!(decode_hex_jsonish("not-hex").is_none());
        // First byte decodes to 'x' (`78`), not `{` / `[`.
        assert!(decode_hex_jsonish("78797a").is_none());
        // Odd length.
        assert!(decode_hex_jsonish("7b22").is_some()); // even
        assert!(decode_hex_jsonish("7b223").is_none()); // odd
    }

    /// Seed a store.db whose `meta.value` is hex-encoded JSON, matching the
    /// real on-disk shape Cursor writes (see `decode_hex_jsonish`).
    fn seed_cursor_store_db_hex_meta(path: &Path, session_id: &str, name: &str) {
        let db = create_cursor_store_db(path);
        let meta_json = json!({
            "agentId": session_id,
            "name": name,
            "createdAt": current_unix_epoch_for_tests() * 1000 - 60_000,
            "lastUpdatedAt": current_unix_epoch_for_tests() * 1000,
        })
        .to_string();
        let hex: String = meta_json.bytes().map(|b| format!("{:02x}", b)).collect();
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)",
            params!["sessionMeta", hex],
        )
        .unwrap();
        db.execute(
            "INSERT INTO blobs (key, value) VALUES (?1, ?2)",
            params![
                "msg-1",
                json!({"messages":[{"role":"user","content":"first prompt","createdAt":1i64}]})
                    .to_string()
            ],
        )
        .unwrap();
    }

    #[tokio::test]
    async fn test_cursor_cli_store_db_with_hex_encoded_meta_reads_rename_name() {
        // Production Cursor stores `meta.value` as a TEXT column whose content
        // is hex-encoded JSON. Verifies the reader's hex-decode fallback
        // surfaces the `name` field (the `/rename` slot) so it lands as the
        // tray title.
        use crate::discovery::scanner::TitleSource;

        let home = TempDir::new().unwrap();
        let session_id = "abc12345-6789-0000-aaaa-cccccccccccc";
        let store_dir = home
            .path()
            .join(".cursor")
            .join("chats")
            .join("workspacehash")
            .join(session_id);
        tokio::fs::create_dir_all(&store_dir).await.unwrap();
        seed_cursor_store_db_hex_meta(
            &store_dir.join("store.db"),
            session_id,
            "(RENAME) hello from real-shape store.db",
        );

        let logs =
            discover_recent_in(home.path(), current_unix_epoch_for_tests(), 3600, None).await;
        assert_eq!(logs.len(), 1);
        let content = match &logs[0].source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline log"),
            SessionSource::ProviderDb { .. } => panic!("expected inline log"),
        };
        let metadata = scanner::parse_session_metadata_str(content);
        assert_eq!(
            metadata.title.as_deref(),
            Some("(RENAME) hello from real-shape store.db"),
        );
        assert_eq!(metadata.title_source, Some(TitleSource::Explicit));
    }

    #[test]
    fn cursor_cli_store_metadata_ignores_nested_blob_names() {
        let temp = TempDir::new().unwrap();
        let db = create_cursor_store_db(&temp.path().join("store.db"));
        db.execute(
            "INSERT INTO meta (key, value) VALUES (?1, ?2)",
            params!["session", json!({ "agentId": "session-1" }).to_string()],
        )
        .unwrap();
        db.execute(
            "INSERT INTO blobs (key, value) VALUES (?1, ?2)",
            params![
                "tool-result",
                json!({
                    "name": "Nested tool blob must not become title",
                    "role": "user",
                    "content": "Actual first prompt"
                })
                .to_string()
            ],
        )
        .unwrap();
        drop(db);

        let candidate = build_cursor_store_db_session(&temp.path().join("store.db")).unwrap();
        let SessionSource::Inline { content, .. } = candidate.log.source else {
            panic!("expected inline store session")
        };
        let metadata = scanner::parse_session_metadata_str(&content);
        assert_eq!(metadata.title.as_deref(), Some("Actual first prompt"));
    }

    #[tokio::test]
    async fn test_cursor_cli_session_uses_store_db_name_and_backfills_cwd() {
        // Real on-disk shape: `cursor-agent` writes its session metadata to
        // `~/.cursor/chats/<ws-hash>/<agent_id>/store.db` and its transcript
        // to `~/.cursor/projects/<ws>/agent-transcripts/<id>/<id>.jsonl`.
        // The two stores share the agent UUID; only the agent-transcripts
        // side knows the workspace path. Asserts:
        // 1. `meta.value.name` becomes the title.
        // 2. cwd is backfilled from the agent-transcripts project dir, so
        //    the StoreDb + AgentTranscript candidates merge to a single row.
        let home = TempDir::new().unwrap();
        let repo_root = home
            .path()
            .join("Users")
            .join("zack")
            .join("dev")
            .join("demo-cli");
        tokio::fs::create_dir_all(&repo_root).await.unwrap();
        let session_id = "abc12345-6789-0000-aaaa-bbbbbbbbbbbb";

        // Agent-transcripts side: gives cwd via the workspace-key dir name.
        let transcript = home
            .path()
            .join(".cursor")
            .join("projects")
            .join(encode_cursor_project_workspace_key(&repo_root))
            .join("agent-transcripts")
            .join(session_id)
            .join(format!("{session_id}.jsonl"));
        tokio::fs::create_dir_all(transcript.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(
            &transcript,
            "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"<user_query>fallback prompt</user_query>\"}]}}\n",
        )
        .await
        .unwrap();

        // store.db side: same UUID, has the title, has no cwd.
        let store_dir = home
            .path()
            .join(".cursor")
            .join("chats")
            .join("workspacehash")
            .join(session_id);
        tokio::fs::create_dir_all(&store_dir).await.unwrap();
        seed_cursor_store_db_named_no_cwd(
            &store_dir.join("store.db"),
            session_id,
            "(RENAME) hello world from Cursor CLI",
        );

        let logs =
            discover_recent_in(home.path(), current_unix_epoch_for_tests(), 3600, None).await;
        assert_eq!(
            logs.len(),
            1,
            "expected the two candidates (transcript + store.db) to merge"
        );
        let content = match &logs[0].source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline log"),
            SessionSource::ProviderDb { .. } => panic!("expected inline log"),
        };
        let metadata = scanner::parse_session_metadata_str(content);
        assert_eq!(metadata.session_id.as_deref(), Some(session_id));
        let access = ProjectAccessSnapshot::new(HashSet::new(), || true);
        let Some(SessionSource::Inline {
            content: reopened, ..
        }) = claimed::claimed_source_in(home.path(), &logs[0].source_label(), session_id, &access)
            .await
        else {
            panic!("missing CLI transcript")
        };
        assert_eq!(&reopened, content);
        assert_eq!(
            metadata.title.as_deref(),
            Some("(RENAME) hello world from Cursor CLI"),
            "title must come from store.db `name`, not the transcript first-message"
        );
        assert_eq!(
            metadata.cwd.as_deref(),
            Some(repo_root.to_string_lossy().as_ref()),
            "cwd must be backfilled from the agent-transcripts side"
        );
    }

    #[tokio::test]
    async fn agent_fixture_keeps_distinct_sessions_and_detects_marked_fork() {
        let fixture: Value =
            serde_json::from_str(include_str!("tests/fixtures/cursor-cli-agent-fork.json"))
                .unwrap();
        let home = TempDir::new().unwrap();
        let repo_root = home.path().join("home/avery/projects/demo-app");
        tokio::fs::create_dir_all(&repo_root).await.unwrap();
        let project_dir = home
            .path()
            .join(".cursor/projects")
            .join(encode_cursor_project_workspace_key(&repo_root));

        for session in fixture["sessions"].as_array().unwrap() {
            let session_id = session["id"].as_str().unwrap();
            let transcript_path = project_dir
                .join("agent-transcripts")
                .join(session_id)
                .join(format!("{session_id}.jsonl"));
            tokio::fs::create_dir_all(transcript_path.parent().unwrap())
                .await
                .unwrap();
            let transcript = session["transcript"]
                .as_array()
                .unwrap()
                .iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n");
            tokio::fs::write(&transcript_path, format!("{transcript}\n"))
                .await
                .unwrap();

            let chat_dir = home
                .path()
                .join(".cursor/chats/fixture-workspace")
                .join(session_id);
            tokio::fs::create_dir_all(&chat_dir).await.unwrap();
            tokio::fs::write(chat_dir.join("meta.json"), session["meta"].to_string())
                .await
                .unwrap();
            seed_cursor_store_db_named_no_cwd(
                &chat_dir.join("store.db"),
                session_id,
                session["meta"]["title"].as_str().unwrap(),
            );
        }

        let logs =
            discover_recent_in(home.path(), current_unix_epoch_for_tests(), 3600, None).await;
        assert_eq!(logs.len(), 3, "all three Cursor Agent IDs stay distinct");
        let content_by_id = logs
            .iter()
            .filter_map(|log| {
                let SessionSource::Inline { content, .. } = &log.source else {
                    return None;
                };
                let id = scanner::parse_session_metadata_str(content).session_id?;
                Some((id, content))
            })
            .collect::<HashMap<_, _>>();
        let child_id = "00000000-0000-4000-8000-000000000102";
        assert_eq!(
            embedded_fork_observation(content_by_id[child_id])
                .expect("fork observation")
                .parent_agent_session_id,
            "00000000-0000-4000-8000-000000000101"
        );
        let unrelated_id = "00000000-0000-4000-8000-000000000103";
        assert!(
            embedded_fork_observation(content_by_id[unrelated_id]).is_none(),
            "a fork title without an exact copied prefix must fail closed"
        );
    }

    #[test]
    fn title_fork_annotation_preserves_an_existing_observation() {
        let existing = ForkObservation {
            parent_agent: "cursor".to_owned(),
            parent_agent_session_id: "declared-parent".to_owned(),
            fork_kind: "subagent".to_owned(),
            provider_fork_point_id: None,
            detection_source: "store_db_subagent_info".to_owned(),
            confidence: 100,
            inherited_item_count: None,
            extractor_version: "cursor-store-db-v1".to_owned(),
        };
        let replacement = ForkObservation {
            parent_agent_session_id: "title-parent".to_owned(),
            ..existing.clone()
        };
        let mut content = format!("{}\n{{}}", json!({FORK_OBSERVATION_KEY: existing}));

        set_embedded_fork_observation(&mut content, &replacement);

        assert_eq!(embedded_fork_observation(&content), Some(existing));
    }

    #[tokio::test]
    async fn test_cursor_dedupes_duplicate_transcript_and_desktop_session_ids() {
        let home = TempDir::new().unwrap();
        let repo_root = PathBuf::from("/Users/avery/dev/demo-cli");

        let global_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("globalStorage");
        tokio::fs::create_dir_all(&global_dir).await.unwrap();
        seed_global_cursor_session(&global_dir.join("state.vscdb"), "shared-session");

        let workspace_dir = app_config_dir_in("Cursor", home.path())
            .join("User")
            .join("workspaceStorage")
            .join("workspace-1");
        write_workspace(
            &workspace_dir,
            &format!("file://{}", repo_root.display()),
            "shared-session",
            1_775_083_382_256i64,
        )
        .await;

        let encoded = encode_cursor_project_workspace_key(&repo_root);
        let transcript = home
            .path()
            .join(".cursor")
            .join("projects")
            .join(encoded)
            .join("agent-transcripts")
            .join("shared-session")
            .join("shared-session.jsonl");
        tokio::fs::create_dir_all(transcript.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(
            &transcript,
            "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"short transcript\"}]}}\n",
        )
        .await
        .unwrap();

        let logs = discover_recent_in(home.path(), 1_775_083_400, 3600, None).await;
        assert_eq!(logs.len(), 1);
        let content = match &logs[0].source {
            SessionSource::Inline { content, .. } => content,
            SessionSource::File(_) => panic!("expected inline session"),
            SessionSource::ProviderDb { .. } => panic!("expected inline session"),
        };
        assert!(content.contains("Explain the architecture"));
        assert!(!content.contains("short transcript"));
    }

    fn current_unix_epoch_for_tests() -> i64 {
        std::time::SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs() as i64
    }

    #[test]
    fn test_encode_cursor_project_workspace_key_windows_drive_format() {
        let encoded =
            encode_cursor_project_workspace_key(Path::new(r"C:\Users\avery\dev\demo-cli"));

        if cfg!(windows) {
            assert_eq!(encoded, "C--Users-avery-dev-demo-cli");
        }
    }
}
