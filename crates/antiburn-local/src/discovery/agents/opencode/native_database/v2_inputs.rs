//! Read the same indexed OpenCode steps and split text for analysis and source validation.

use std::collections::BTreeMap;

use crate::analysis::MAX_USER_MESSAGE_PARTS;
use crate::analysis::opencode_v2_schema::{OpenCodeV2SnapshotError, table_columns};
use rusqlite::{Connection, params};
use serde_json::Value;

// Charge physical rows before filtering. A sparse aggregate can otherwise
// scan its entire history looking for 1,024 matching steps.
const STEP_SQL: &str = "SELECT CASE WHEN type = 'session.step.ended.1' COLLATE BINARY
            THEN octet_length(data) END,
        CASE WHEN type = 'session.step.ended.1' COLLATE BINARY AND octet_length(data) <= 65536
            THEN data END
    FROM event INDEXED BY event_aggregate_seq_idx
    WHERE aggregate_id = ?1 COLLATE BINARY
    ORDER BY seq COLLATE BINARY DESC LIMIT ?2";

/// Require the native key order and exact string comparisons before issuing
/// a lookup. A same-named index on other columns could force a full scan.
fn has_index(
    connection: &Connection,
    table: &str,
    index: &str,
    keys: &[&str],
) -> rusqlite::Result<bool> {
    let columns = table_columns(connection, table)?;
    if !["type", "data"]
        .iter()
        .chain(keys)
        .all(|name| columns.contains(*name))
    {
        return Ok(false);
    }
    let mut query = connection.prepare_cached(
        "SELECT x.name, x.coll FROM pragma_index_list(?1) i, pragma_index_xinfo(i.name) x
         WHERE i.name = ?2 AND i.partial = 0 AND x.key = 1
           AND (i.\"unique\" = 1 OR ?1 = 'session_part') ORDER BY x.seqno",
    )?;
    let mut rows = query.query([table, index])?;
    for key in keys {
        let Some(row) = rows.next()? else {
            return Ok(false);
        };
        if row.get_ref(0)?.as_str().ok() != Some(*key)
            || row.get_ref(1)?.as_str().ok() != Some("BINARY")
        {
            return Ok(false);
        }
    }
    Ok(rows.next()?.is_none())
}

pub(crate) fn has_steps(connection: &Connection) -> rusqlite::Result<bool> {
    has_index(
        connection,
        "event",
        "event_aggregate_seq_idx",
        &["aggregate_id", "seq"],
    )
}

pub(crate) fn has_parts(connection: &Connection) -> rusqlite::Result<bool> {
    has_index(
        connection,
        "session_part",
        "session_part_session_message_idx",
        &["session_id", "message_id", "ordinal"],
    )
}

/// Counts include discarded steps. Their size limits what later sessions can read.
#[derive(Default)]
pub(crate) struct Steps {
    pub by_message: BTreeMap<String, (String, String)>,
    pub rows: u64,
    pub bytes: u64,
    pub oversized: u64,
    pub exhausted: bool,
}

/// Call after checking the index in this transaction. The reader matches each
/// assistant and provider against its message before applying a tier.
pub(crate) fn read_steps(
    connection: &Connection,
    session_id: &str,
    cancel: &dyn Fn() -> bool,
    row_limit: u64,
    byte_limit: u64,
) -> anyhow::Result<Steps> {
    let mut result = Steps::default();
    let mut query = connection.prepare_cached(STEP_SQL)?;
    let mut rows = query.query(params![session_id, row_limit + 1])?;
    let mut steps = 0;
    while steps < 1024
        && let Some(row) = rows.next()?
    {
        if cancel() {
            return Err(OpenCodeV2SnapshotError::Cancelled.into());
        }
        if result.rows >= row_limit {
            result.exhausted = true;
            break;
        }
        result.rows += 1;
        let Some(size) = row.get::<_, Option<u64>>(0)? else {
            continue;
        };
        steps += 1;
        if size > 65536 {
            result.oversized += 1;
            continue;
        }
        if size > byte_limit - result.bytes {
            result.exhausted = true;
            break;
        }
        result.bytes += size;
        let Ok(data) = row.get_ref(1)?.as_str() else {
            continue;
        };
        let Ok(step) = serde_json::from_str::<Value>(data) else {
            continue;
        };
        if step["sessionID"].as_str() != Some(session_id) {
            continue;
        }
        let Some(id) = step["assistantMessageID"]
            .as_str()
            .filter(|s| s.len() <= 512)
        else {
            continue;
        };
        if let Some(native) = step["native"].as_object()
            && native.len() == 1
            && let Some((provider, metadata)) = native.iter().next()
            && provider.len() <= 256
            && let Some(tier) = [
                "/usage/speed",
                "/response/service_tier",
                "/response/serviceTier",
                "/providerMetadata/openai/serviceTier",
                "/service_tier",
                "/serviceTier",
                "/speed",
            ]
            .iter()
            .find_map(|key| {
                metadata
                    .pointer(key)?
                    .as_str()
                    .filter(|value| !value.is_empty() && value.len() <= 32)
            })
        {
            result
                .by_message
                .entry(id.to_owned())
                .or_insert_with(|| (provider.clone(), tier.to_owned()));
        }
    }
    Ok(result)
}

/// Inline content owns the message, even when it contains only non-text parts.
pub(crate) fn needs_parts(value: &Value) -> bool {
    value.is_object()
        && (value["content"].is_null() || value["content"].as_array().is_some_and(Vec::is_empty))
}

#[derive(Default)]
pub(crate) struct SplitText {
    pub content: Vec<Value>,
    pub rows: u64,
    pub bytes: u64,
    pub oversized: u64,
    pub malformed: u64,
    pub exhausted: bool,
}

/// Only read text from this assistant's own session. Count physical parts
/// before filtering so a sequence of non-text parts cannot bypass the limit.
pub(crate) fn read_parts(
    connection: &Connection,
    session_id: &str,
    message_id: &str,
    cancel: &dyn Fn() -> bool,
    row_limit: u64,
    byte_limit: u64,
) -> anyhow::Result<SplitText> {
    const MAX_MESSAGE_BYTES: u64 = 8 * 1024 * 1024;
    let mut query = connection.prepare_cached(
        "SELECT ordinal, CASE WHEN type = 'text' COLLATE BINARY THEN octet_length(data) END,
            CASE WHEN type = 'text' COLLATE BINARY AND octet_length(data) <= ?3 THEN data END
         FROM session_part INDEXED BY session_part_session_message_idx
         WHERE session_id = ?1 COLLATE BINARY AND message_id = ?2 COLLATE BINARY
         ORDER BY ordinal COLLATE BINARY LIMIT ?4",
    )?;
    let mut rows = query.query(params![
        session_id,
        message_id,
        MAX_MESSAGE_BYTES,
        MAX_USER_MESSAGE_PARTS + 1
    ])?;
    let mut result = SplitText::default();
    let mut previous = None;
    while let Some(row) = rows.next()? {
        if cancel() {
            return Err(OpenCodeV2SnapshotError::Cancelled.into());
        }
        if result.rows >= row_limit {
            result.exhausted = true;
            break;
        }
        result.rows += 1;
        if result.rows > MAX_USER_MESSAGE_PARTS as u64 {
            result.oversized += 1;
            break;
        }
        let Ok(ordinal) = row.get_ref(0)?.as_i64() else {
            result.malformed += 1;
            continue;
        };
        if ordinal < 0 || previous == Some(ordinal) {
            result.malformed += 1;
            continue;
        }
        previous = Some(ordinal);
        let Some(size) = row.get::<_, Option<u64>>(1)? else {
            continue;
        };
        if size > MAX_MESSAGE_BYTES - result.bytes {
            result.oversized += 1;
            break;
        }
        if size > byte_limit - result.bytes {
            result.exhausted = true;
            break;
        }
        result.bytes += size;
        let part = row
            .get_ref(2)?
            .as_str()
            .ok()
            .and_then(|text| serde_json::from_str::<Value>(text).ok());
        if let Some(part) = part
            && part["type"] == "text"
            && part["text"].is_string()
        {
            result.content.push(part);
        } else {
            result.malformed += 1;
        }
    }
    Ok(result)
}
