//! Reopen one saved Cursor source without walking other conversations.

use super::*;
use crate::discovery::agents::opencode::{database_identity_at_path, verify_database_identity};
use crate::discovery::{SourceStat, source_fs};

/// Reopen a local discovery label for an evidence claim. Compare the returned
/// source fingerprint with the claim before publishing evidence.
pub async fn claimed_source(
    label: &str,
    session_id: &str,
    access: &ProjectAccessSnapshot,
) -> Option<SessionSource> {
    claimed_source_in(&home_dir()?, label, session_id, access).await
}

pub(super) async fn claimed_source_in(
    home: &Path,
    label: &str,
    session_id: &str,
    access: &ProjectAccessSnapshot,
) -> Option<SessionSource> {
    if !is_safe_session_id(session_id) || !access.is_current() {
        return None;
    }
    let source = if let Some(locator) = label.strip_prefix("cursor-desktop:") {
        let (workspace, id) = locator.split_once(':')?;
        if id != session_id || !is_safe_session_id(workspace) {
            return None;
        }
        let user = app_config_dir_in("Cursor", home).join("User");
        let workspace = workspace.to_owned();
        let id = id.to_owned();
        tokio::task::spawn_blocking(move || composer_source(&user, &workspace, &id))
            .await
            .ok()??
    } else if let Some(store) = label.strip_prefix("cursor-store:") {
        let root = home.join(".cursor/chats");
        let path = PathBuf::from(store);
        let id = session_id.to_owned();
        tokio::task::spawn_blocking(move || {
            let relative = checked_relative(&root, &path)?;
            if relative.components().count() != 3 || !path.ends_with("store.db") {
                return None;
            }
            let snapshot = read_recent_cursor_store_db_snapshot(&path, i64::MIN)?;
            if snapshot.metadata.session_id != id {
                return None;
            }
            let fork = cursor_store_db_fork_observation(&snapshot);
            Some(snapshot.into_candidate(fork.as_ref())?.log.source)
        })
        .await
        .ok()??
    } else {
        transcript_source(home, Path::new(label), session_id, access).await?
    };
    access.is_current().then_some(source)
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

async fn transcript_source(
    home: &Path,
    path: &Path,
    id: &str,
    access: &ProjectAccessSnapshot,
) -> Option<SessionSource> {
    if path.file_stem()?.to_str()? != id {
        return None;
    }
    let root = home.join(".cursor/projects");
    let file_path = path.to_owned();
    let (workspace, content) = tokio::task::spawn_blocking(move || {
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
    .ok()??;
    let cwd = match collect_workspace_paths(home).await.remove(&workspace) {
        Some(path) => Some(path),
        None => decode_cursor_workspace_path_with_project_access(&workspace, home, access).await,
    };
    let metadata = collect_cursor_chat_metadata(home, Some(id))
        .await
        .remove(id)
        .unwrap_or_default();
    let mut source = agent_transcript_source(path, id, &content, cwd.as_deref(), &metadata);
    let chats = home.join(".cursor/chats");
    let id = id.to_owned();
    let companion =
        tokio::task::spawn_blocking(move || transcript_store(&chats, &id, cwd.as_deref()))
            .await
            .ok()?;
    if let Some(store) = companion {
        merge_source_metadata(&mut source, &store, false);
    }
    Some(source)
}

/// Cursor stores CLI titles in chats/<workspace>/<id>/store.db. An ID that
/// matches multiple stores cannot prove which one supplied the title.
fn transcript_store(chats: &Path, id: &str, cwd: Option<&str>) -> Option<SessionSource> {
    let mut found = None;
    for entry in source_fs::read_dir(chats).ok()? {
        let path = entry.ok()?.path().join(id).join("store.db");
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
        found = Some(snapshot.into_candidate(fork.as_ref())?.log.source);
    }
    found
}

fn data_version(db: &Connection) -> Option<i64> {
    db.query_row("PRAGMA data_version", [], |row| row.get(0))
        .ok()
}

/// SQLite snapshots cover individual databases. Reject a concurrent commit
/// or replacement across the workspace and global reads.
fn composer_source(user: &Path, workspace_id: &str, id: &str) -> Option<SessionSource> {
    let global_path = user.join("globalStorage/state.vscdb");
    let dir = user.join("workspaceStorage").join(workspace_id);
    let workspace_path = dir.join("state.vscdb");
    let global_identity = database_identity_at_path(&global_path)?;
    let workspace_identity = database_identity_at_path(&workspace_path)?;
    let global = open_sqlite_readonly(&global_path).ok()?;
    let (workspace, cwd) = cursor_workspace(&dir)?;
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
    })?;
    verify_database_identity(&global, &global_identity)?;
    verify_database_identity(&workspace, &workspace_identity)?;
    Some(candidate)
}

pub(super) fn consistent_source(
    global: &Connection,
    workspace: &Connection,
    read: impl FnOnce() -> Option<SessionSource>,
) -> Option<SessionSource> {
    let versions = || Some((data_version(global)?, data_version(workspace)?));
    let before = versions()?;
    let source = read()?;
    (before == versions()?).then_some(source)
}
