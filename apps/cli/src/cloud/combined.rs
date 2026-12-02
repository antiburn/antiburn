//! Pair only a complete one-page Cloud result. A later Cloud page can repeat a source key.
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
/// A row reference resolves only in the local database. Detect a deleted, reused,
/// or reordered row before using its current identity as a keyset position.
#[derive(Deserialize, Serialize)]
pub(super) struct LocalReference(i64, String);

impl LocalReference {
    fn for_position(db: &rusqlite::Connection, position: &LocalPosition) -> Result<Self, String> {
        let rowid = db
            .query_row(
                "SELECT rowid FROM session WHERE environment_key=?1 AND agent=?2 AND session_id=?3",
                rusqlite::params![position.1, position.2, position.3],
                |row| row.get(0),
            )
            .map_err(|_| STALE)?;
        Ok(Self(rowid, position_checksum(position)?))
    }

    fn resolve(self, db: &rusqlite::Connection) -> Result<LocalPosition, String> {
        let position = db.query_row("SELECT updated_at_epoch,environment_key,agent,session_id FROM session WHERE rowid=?1", [self.0], |row| Ok(LocalPosition(row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))).map_err(|_| STALE)?;
        if position_checksum(&position)? != self.1 {
            return Err(STALE.into());
        }
        Ok(position)
    }
}

fn position_checksum(position: &LocalPosition) -> Result<String, String> {
    Ok(URL_SAFE_NO_PAD.encode(Sha256::digest(
        serde_json::to_vec(position).map_err(|_| STALE)?,
    )))
}

#[derive(Deserialize, Serialize)]
pub(super) struct MatchedPage {
    pub limit: u16,
    checksum: String,
}

pub(super) struct CombinedRows {
    pub sessions: Vec<SessionMatch>,
    pub matched: Option<MatchedPage>,
    pub local_truncated: bool,
    pub local_after: Option<LocalReference>,
}

pub(super) struct Traversal {
    pub matched: Option<MatchedPage>,
    pub items: Vec<CloudSession>,
    pub local_after: Option<LocalReference>,
    pub limit: u16,
    pub local_phase: bool,
    pub complete_first_page: bool,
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
        matched,
        items,
        local_after,
        limit,
        local_phase,
        complete_first_page,
    } = traversal;
    let mut conn = search::open_session_database(&config)?;
    let db = conn
        .transaction()
        .map_err(|_| "could not read the local search index")?;
    let mut emitted = HashSet::new();
    let (mut sessions, matched) = if complete_first_page && (!local_phase || matched.is_some()) {
        let keys = items
            .iter()
            .filter_map(|row| row.source_key.as_deref())
            .collect();
        let matches = local_matches(&db, &query, &workspace.to_string(), &origin, &keys)
            .map_err(|_| "could not check local upload bindings")?;
        let (rows, checksum) = pair_rows(items, &matches, &mut emitted)?;
        if let Some(saved) = matched {
            if checksum.as_ref() != Some(&saved.checksum) {
                return Err(STALE.into());
            }
            (Vec::new(), Some(saved))
        } else {
            (
                rows,
                checksum.map(|checksum| MatchedPage { limit, checksum }),
            )
        }
    } else {
        if matched.is_some() {
            return Err(STALE.into());
        }
        let rows = if local_phase {
            Vec::new()
        } else {
            cloud_only(items)
        };
        (rows, None)
    };
    let mut local_truncated = false;
    let mut last = None;
    {
        let mut after = local_after
            .map(|reference| reference.resolve(&db))
            .transpose()?;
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
        matched,
        local_truncated,
        local_after: if local_truncated {
            last.as_ref()
                .map(|p| LocalReference::for_position(&db, p))
                .transpose()?
        } else {
            None
        },
    })
}

pub(super) fn cloud_only(items: Vec<CloudSession>) -> Vec<SessionMatch> {
    items
        .into_iter()
        .map(|cloud| SessionMatch {
            local: None,
            cloud: Some(cloud),
        })
        .collect()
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
