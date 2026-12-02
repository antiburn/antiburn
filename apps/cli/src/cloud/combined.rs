//! Recheck only Cloud pages on which this traversal emitted a proved pair.
//! Cursors contain page coordinates and a checksum, never local paths or source keys.
use std::collections::{HashMap, HashSet};

use super::{receipt::ReceiptLookup, search::CloudSession};
use crate::{
    checks::SessionIdentity,
    config::Config,
    search::{self, LocalPosition, SearchSession},
    sessions::SessionMatch,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use uuid::Uuid;

const STALE: &str = "the combined search changed; start a new search";
pub(super) const MAX_PAGES: usize = 32;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct MatchedPage {
    pub after: Option<String>,
    pub limit: u16,
    checksum: String,
}

pub(super) struct CloudRows {
    pub after: Option<String>,
    pub limit: u16,
    pub items: Vec<CloudSession>,
}

pub(super) struct CombinedRows {
    pub sessions: Vec<SessionMatch>,
    pub history: Vec<MatchedPage>,
    pub local_truncated: bool,
    pub local_after: Option<LocalPosition>,
}

pub(super) struct Traversal {
    pub history: Vec<MatchedPage>,
    pub replay: Vec<CloudRows>,
    pub current: CloudRows,
    pub local_after: Option<LocalPosition>,
    pub include_local: bool,
}

/// Check local hits against accepted bindings in one read-only SQLite snapshot.
/// A changed revision, lost binding, or loss of visibility invalidates the continuation.
pub(super) fn combine(
    config: Config,
    query: String,
    origin: String,
    workspace: Uuid,
    traversal: Traversal,
) -> Result<CombinedRows, String> {
    let Traversal {
        mut history,
        replay,
        current,
        local_after,
        include_local,
    } = traversal;
    let limit = current.limit;
    if !include_local
        && history.is_empty()
        && current.items.iter().all(|row| row.source_key.is_none())
    {
        return Ok(CombinedRows {
            sessions: current
                .items
                .into_iter()
                .map(|cloud| SessionMatch {
                    local: None,
                    cloud: Some(cloud),
                })
                .collect(),
            history,
            local_truncated: true,
            local_after: None,
        });
    }
    let mut conn = search::open_session_database(&config)?;
    let db = conn
        .transaction()
        .map_err(|_| "could not read the local search index")?;
    let keys: HashSet<_> = replay
        .iter()
        .chain([&current])
        .flat_map(|page| {
            page.items
                .iter()
                .filter_map(|row| row.source_key.as_deref())
        })
        .collect();
    let workspace = workspace.to_string();
    let matches = local_matches(&db, &query, &workspace, &origin, &keys)
        .map_err(|_| "could not check local upload bindings")?;
    let mut emitted = HashSet::new();
    for (saved, page) in history.iter().zip(replay) {
        let (_, checksum) = pair_rows(page.items, &matches, &mut emitted)?;
        if checksum.as_deref() != Some(&saved.checksum) {
            return Err(STALE.into());
        }
    }
    let (mut sessions, checksum) = pair_rows(current.items, &matches, &mut emitted)?;
    if let Some(checksum) = checksum {
        if history.len() >= MAX_PAGES {
            return Err("too many matched pages; narrow the combined search".into());
        }
        history.push(MatchedPage {
            after: current.after,
            limit: current.limit,
            checksum,
        });
    }
    let mut local_truncated = !include_local;
    let mut last = None;
    if include_local {
        let mut after = local_after;
        loop {
            let batch = search::read_sessions(&db, &query, limit, after)
                .map_err(|_| "could not search the local index")?;
            after = batch.sessions.last().map(local_position);
            for row in batch.sessions {
                if emitted.contains(&row.identity) {
                    continue;
                }
                if sessions.len() == usize::from(limit) {
                    local_truncated = true;
                    break;
                }
                last = Some(local_position(&row));
                sessions.push(SessionMatch::local(row));
            }
            if local_truncated || !batch.truncated {
                break;
            }
        }
    }
    Ok(CombinedRows {
        sessions,
        history,
        local_truncated,
        local_after: last,
    })
}

fn local_position(row: &SearchSession) -> LocalPosition {
    LocalPosition(
        row.updated_at_epoch,
        row.identity.environment_key.clone(),
        row.identity.agent.clone(),
        row.identity.session_id.clone(),
    )
}

fn local_matches(
    db: &rusqlite::Connection,
    query: &str,
    workspace: &str,
    origin: &str,
    keys: &HashSet<&str>,
) -> rusqlite::Result<HashMap<String, Option<SearchSession>>> {
    let mut result = HashMap::new();
    if keys.is_empty() {
        return Ok(result);
    }
    let Some(lookup) = ReceiptLookup::new(db, workspace, origin)? else {
        return Ok(result);
    };
    let mut statement = db.prepare(&format!(
        "{}
        WHERE environment_key='native' AND agent IN ('claude-code','opencode')
          AND (instr(lower(session_id), lower(?1))>0 OR instr(lower(display_title),lower(?1))>0)",
        search::SESSION_METADATA
    ))?;
    for row in statement.query_map([query], search::read_metadata)? {
        let row = row?;
        if let Some(key) = lookup.source_key(&row.identity)?
            && keys.contains(key.as_str())
        {
            result
                .entry(key)
                .and_modify(|previous| *previous = None)
                .or_insert(Some(row));
        }
    }
    Ok(result)
}

/// Rebuild the set from actual returned hits. A receipt never supplies a revision.
fn pair_rows(
    rows: Vec<CloudSession>,
    matches: &HashMap<String, Option<SearchSession>>,
    emitted: &mut HashSet<SessionIdentity>,
) -> Result<(Vec<SessionMatch>, Option<String>), String> {
    let mut count = HashMap::new();
    for key in rows.iter().filter_map(|row| row.source_key.clone()) {
        *count.entry(key).or_insert(0usize) += 1;
    }
    let mut checksum = Sha256::new();
    let mut paired = false;
    let mut sessions = Vec::new();
    for row in rows {
        let local = row
            .source_key
            .as_ref()
            .filter(|key| count[*key] == 1)
            .and_then(|key| matches.get(key))
            .and_then(Option::as_ref);
        if let Some(local) = local {
            if !emitted.insert(local.identity.clone()) {
                return Err(STALE.into());
            }
            checksum.update(
                serde_json::to_vec(&(
                    row.session_id,
                    row.revision,
                    &row.source_key,
                    &local.identity,
                ))
                .map_err(|_| STALE)?,
            );
            paired = true;
        }
        sessions.push(SessionMatch {
            local: local.cloned(),
            cloud: Some(row),
        });
    }
    Ok((
        sessions,
        paired.then(|| URL_SAFE_NO_PAD.encode(checksum.finalize())),
    ))
}
