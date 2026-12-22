//! Reopen one saved Cursor source and validate its companion metadata.

use super::*;
use crate::discovery::agents::opencode::{database_identity_at_path, verify_database_identity};
use crate::discovery::{SourceStat, source_fs};

/// A missing or invalid label needs discovery. A concurrent change needs a retry.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ClaimError {
    Missing,
    Changed,
}

use ClaimError::{Changed, Missing};

/// Reopen a local discovery label for an evidence claim. Compare the returned
/// source fingerprint with the claim before publishing evidence.
pub async fn claimed_source(
    label: &str,
    session_id: &str,
    access: &ProjectAccessSnapshot,
) -> Option<SessionSource> {
    try_claimed_source(label, session_id, access, None)
        .await
        .ok()
}

/// Like [`claimed_source`], but report concurrent composer changes so the
/// evidence worker can retry without waiting for another discovery pass.
/// A saved parent ID locates a possible subagent transcript. The reader
/// still requires the same workspace and the caller must check the fingerprint.
pub async fn try_claimed_source(
    label: &str,
    session_id: &str,
    access: &ProjectAccessSnapshot,
    parent: Option<&str>,
) -> Result<SessionSource, ClaimError> {
    reopen(
        &home_dir().ok_or(Missing)?,
        label,
        session_id,
        access,
        parent,
    )
    .await
}

#[cfg(test)]
pub(super) async fn claimed_source_in(
    home: &Path,
    label: &str,
    session_id: &str,
    access: &ProjectAccessSnapshot,
) -> Result<SessionSource, ClaimError> {
    reopen(home, label, session_id, access, None).await
}

pub(super) async fn reopen(
    home: &Path,
    label: &str,
    session_id: &str,
    access: &ProjectAccessSnapshot,
    parent: Option<&str>,
) -> Result<SessionSource, ClaimError> {
    if !is_safe_session_id(session_id) || !access.is_current() {
        return Err(Missing);
    }
    let source = if let Some(locator) = label.strip_prefix("cursor-desktop:") {
        let (workspace, id) = locator.split_once(':').ok_or(Missing)?;
        if id != session_id || !is_safe_session_id(workspace) {
            return Err(Missing);
        }
        let user = app_config_dir_in("Cursor", home).join("User");
        let workspace = workspace.to_owned();
        let id = id.to_owned();
        let (mut source, cwd) =
            tokio::task::spawn_blocking(move || composer_source(&user, &workspace, &id))
                .await
                .map_err(|_| Missing)??;
        let parent = parent.filter(|id| *id != session_id && is_safe_session_id(id));
        if let Some(index) = TranscriptIndex::for_claim(home, session_id, parent.is_none()).await {
            index
                .merge_companion(
                    home,
                    session_id,
                    cwd.as_deref(),
                    &mut source,
                    access,
                    parent,
                )
                .await;
        }
        source
    } else if let Some(store) = label.strip_prefix("cursor-store:") {
        let root = home.join(".cursor/chats");
        let path = PathBuf::from(store);
        let id = session_id.to_owned();
        let mut candidate = tokio::task::spawn_blocking(move || {
            let relative = checked_relative(&root, &path)?;
            if relative.components().count() != 3 || !path.ends_with("store.db") {
                return None;
            }
            let snapshot = read_recent_cursor_store_db_snapshot(&path, i64::MIN)?;
            if snapshot.metadata.session_id != id {
                return None;
            }
            let fork = cursor_store_db_fork_observation(&snapshot);
            snapshot.into_candidate(fork.as_ref())
        })
        .await
        .map_err(|_| Missing)?
        .ok_or(Missing)?;
        backfill_store_workspaces(home, std::slice::from_mut(&mut candidate), access).await;
        candidate.log.source
    } else {
        TranscriptIndex::for_claim(home, session_id, false)
            .await
            .ok_or(Missing)?
            .transcript_source(home, Path::new(label), session_id, access, None)
            .await
            .ok_or(Missing)?
    };
    access.is_current().then_some(source).ok_or(Missing)
}

/// A saved label cannot grant access outside the original store.
fn checked_relative<'a>(root: &Path, path: &'a Path) -> Option<&'a Path> {
    let relative = path.strip_prefix(root).ok()?;
    let mut current = root.to_owned();
    for part in relative.components() {
        let std::path::Component::Normal(name) = part else {
            return None;
        };
        current.push(name);
        source_fs::admit(&current).ok()?;
        let meta = std::fs::symlink_metadata(&current).ok()?;
        if meta.is_symlink() || (!meta.is_file() && !meta.is_dir()) {
            return None;
        }
    }
    Some(relative)
}

fn transcript_paths(root: &Path, id: &str) -> [PathBuf; 2] {
    let name = format!("{id}.jsonl");
    [root.join(id).join(&name), root.join(name)]
}

async fn read_transcript(home: &Path, path: &Path) -> Option<(String, String)> {
    let root = home.join(".cursor/projects");
    let file_path = path.to_owned();
    tokio::task::spawn_blocking(move || {
        let mut parts = checked_relative(&root, &file_path)?.iter();
        let workspace = parts.next()?.to_str()?.to_owned();
        if parts.next()?.to_str()? != "agent-transcripts" || file_path.extension()? != "jsonl" {
            return None;
        }
        let mut file = source_fs::open(&file_path).ok()?;
        let stat = SourceStat::from_open_std_file(&file)?;
        let mut content = String::new();
        std::io::Read::read_to_string(&mut file, &mut content).ok()?;
        if stat != SourceStat::from_open_std_file(&file)?
            || stat != SourceStat::from_open_std_file(&source_fs::open(&file_path).ok()?)?
        {
            return None;
        }
        Some((workspace, content))
    })
    .await
    .ok()?
}

impl TranscriptIndex {
    async fn for_claim(home: &Path, id: &str, composer: bool) -> Option<Self> {
        let mut chats = collect_cursor_chat_metadata(home, Some(id)).await;
        if composer && !chats.contains_key(id) {
            return None;
        }
        if chats
            .get(id)
            .and_then(|meta| meta.title.as_deref())
            .and_then(cursor_fork_parent_title)
            .is_some()
        {
            chats = collect_cursor_chat_metadata(home, None).await;
        }
        Some(Self {
            workspaces: collect_workspace_paths(home).await,
            chats,
        })
    }

    pub(super) async fn supplement_composer(
        &self,
        home: &Path,
        candidate: &mut CursorDiscoveredSession,
        access: &ProjectAccessSnapshot,
        existing: Option<&CursorDiscoveredSession>,
    ) {
        let Some(id) = candidate.canonical_id.as_deref() else {
            return;
        };
        let Some(chat) = self.chats.get(id) else {
            return;
        };
        if !is_safe_session_id(id)
            || existing.is_some_and(|item| item.priority == CursorSourcePriority::AgentTranscript)
            || (!chat.older_transcript
                && (chat.stores.is_empty()
                    || existing.is_some_and(|item| item.priority == CursorSourcePriority::StoreDb)))
        {
            return;
        }
        self.merge_companion(
            home,
            id,
            candidate.workspace_hint.as_deref(),
            &mut candidate.log.source,
            access,
            None,
        )
        .await;
    }

    async fn merge_companion(
        &self,
        home: &Path,
        id: &str,
        cwd: Option<&str>,
        source: &mut SessionSource,
        access: &ProjectAccessSnapshot,
        parent: Option<&str>,
    ) {
        if let Some(cwd) = cwd {
            let workspace = encode_cursor_project_workspace_key(Path::new(cwd));
            let root = home
                .join(".cursor/projects")
                .join(workspace)
                .join("agent-transcripts");
            let child = parent.map(|parent| {
                root.join(parent)
                    .join("subagents")
                    .join(format!("{id}.jsonl"))
            });
            for path in child.into_iter().chain(transcript_paths(&root, id)) {
                if let Some(transcript) = self
                    .transcript_source(home, &path, id, access, Some(cwd))
                    .await
                {
                    merge_source_metadata(source, &transcript, true);
                    return;
                }
            }
        }
        if let Some(mut store) = self.store(home, id, cwd).await {
            backfill_store_workspaces(home, std::slice::from_mut(&mut store), access).await;
            if store.workspace_hint.as_deref() == cwd {
                merge_source_metadata(source, &store.log.source, true);
            }
        }
    }

    async fn transcript_source(
        &self,
        home: &Path,
        path: &Path,
        id: &str,
        access: &ProjectAccessSnapshot,
        required_cwd: Option<&str>,
    ) -> Option<SessionSource> {
        if path.file_stem()?.to_str()? != id {
            return None;
        }
        let (workspace, content) = read_transcript(home, path).await?;
        let cwd = match self.workspaces.get(&workspace).cloned() {
            Some(path) => Some(path),
            None => {
                decode_cursor_workspace_path_with_project_access(&workspace, home, access).await
            }
        };
        if required_cwd.is_some() && required_cwd != cwd.as_deref() {
            return None;
        }
        let metadata = self.chats.get(id).cloned().unwrap_or_default();
        let mut source = agent_transcript_source(path, id, &content, cwd.as_deref(), &metadata);
        let root = home
            .join(".cursor/projects")
            .join(workspace)
            .join("agent-transcripts");
        self.annotate_fork(home, &root, id, cwd.as_deref(), &mut source)
            .await;
        if let Some(store) = self.store(home, id, cwd.as_deref()).await {
            merge_source_metadata(&mut source, &store.log.source, false);
        }
        Some(source)
    }

    pub(super) async fn annotate_fork(
        &self,
        home: &Path,
        root: &Path,
        id: &str,
        cwd: Option<&str>,
        source: &mut SessionSource,
    ) {
        let Some(title) = self
            .chats
            .get(id)
            .and_then(|meta| meta.title.as_deref())
            .and_then(cursor_fork_parent_title)
        else {
            return;
        };
        // A common title can match many IDs. Do not select a parent from
        // an incomplete set when the search exceeds the Cursor fork limit.
        let mut parents = Vec::new();
        let mut remaining = MAX_CURSOR_FORK_STORES;
        for (parent, meta) in &self.chats {
            if meta.title.as_deref() != Some(title) || parent == id || !is_safe_session_id(parent) {
                continue;
            }
            if remaining == 0 {
                return;
            }
            remaining -= 1;
            for path in transcript_paths(root, parent) {
                if let Some((_, body)) = read_transcript(home, &path).await {
                    parents.push(agent_transcript_source(&path, parent, &body, cwd, meta));
                }
            }
        }
        annotate_cursor_agent_forks(parents.iter_mut().chain(std::iter::once(source)));
    }

    pub(super) async fn store(
        &self,
        home: &Path,
        id: &str,
        cwd: Option<&str>,
    ) -> Option<CursorDiscoveredSession> {
        let paths = &self.chats.get(id)?.stores;
        if paths.is_empty() {
            return None;
        }
        let paths = paths.clone();
        let chats = home.join(".cursor/chats");
        let id = id.to_owned();
        let cwd = cwd.map(str::to_owned);
        tokio::task::spawn_blocking(move || transcript_store(&chats, paths, &id, cwd.as_deref()))
            .await
            .ok()?
    }
}

/// Cursor stores CLI titles in chats/<workspace>/<id>/store.db. An ID that
/// matches multiple stores cannot prove which one supplied the title.
fn transcript_store(
    chats: &Path,
    paths: Vec<PathBuf>,
    id: &str,
    cwd: Option<&str>,
) -> Option<CursorDiscoveredSession> {
    let mut found = None;
    for path in paths {
        if checked_relative(chats, &path).is_none() {
            continue;
        }
        let snapshot = read_recent_cursor_store_db_snapshot(&path, i64::MIN)?;
        if snapshot.metadata.session_id != id
            || snapshot
                .metadata
                .cwd
                .as_deref()
                .is_some_and(|path| Some(path) != cwd)
        {
            continue;
        }
        if found.is_some() {
            return None;
        }
        let fork = cursor_store_db_fork_observation(&snapshot);
        found = Some(snapshot.into_candidate(fork.as_ref())?);
    }
    found
}

fn data_version(db: &Connection) -> Option<i64> {
    db.query_row("PRAGMA data_version", [], |row| row.get(0))
        .ok()
}

/// SQLite snapshots cover individual databases. Reject a concurrent commit
/// or replacement across the workspace and global reads.
fn composer_source(
    user: &Path,
    workspace_id: &str,
    id: &str,
) -> Result<(SessionSource, Option<String>), ClaimError> {
    let global_path = user.join("globalStorage/state.vscdb");
    let dir = user.join("workspaceStorage").join(workspace_id);
    let workspace_path = dir.join("state.vscdb");
    let global_identity = database_identity_at_path(&global_path).ok_or(Missing)?;
    let workspace_identity = database_identity_at_path(&workspace_path).ok_or(Missing)?;
    let global = open_sqlite_readonly(&global_path).map_err(|_| Missing)?;
    let (workspace, cwd) = cursor_workspace(&dir).ok_or(Missing)?;
    let candidate = consistent_source(&global, &workspace, || {
        let (composer, peers) =
            if let Some((owner, is_subagent)) = indexed_composer_owner(&global, id) {
                if owner.as_deref() != Some(workspace_id) {
                    return None;
                }
                (
                    WorkspaceComposerHead {
                        composer_id: id.to_owned(),
                        last_updated_at: 0,
                        is_subagent,
                    },
                    None,
                )
            } else {
                let raw = cursor_kv_text(&workspace, "ItemTable", "composer.composerData")?;
                let peers = parse_workspace_composers(&raw);
                let head = peers.iter().find(|head| head.composer_id == id)?.clone();
                (head, Some(peers))
            };
        let candidate = DesktopComposer {
            global: &global,
            composer: &composer,
            workspace_id,
            cwd: cwd.as_deref(),
            peers: peers.as_deref(),
        }
        .render(None)?;
        Some(candidate.log.source)
    });
    verify_database_identity(&global, &global_identity).ok_or(Changed)?;
    verify_database_identity(&workspace, &workspace_identity).ok_or(Changed)?;
    Ok((candidate?, cwd))
}

pub(super) fn consistent_source(
    global: &Connection,
    workspace: &Connection,
    read: impl FnOnce() -> Option<SessionSource>,
) -> Result<SessionSource, ClaimError> {
    let versions = || Some((data_version(global)?, data_version(workspace)?));
    let before = versions().ok_or(Missing)?;
    let source = read();
    // A commit can also make the selected row disappear during this read.
    if versions() != Some(before) {
        return Err(Changed);
    }
    source.ok_or(Missing)
}
