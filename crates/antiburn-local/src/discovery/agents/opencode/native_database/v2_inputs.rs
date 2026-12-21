//! Read indexed OpenCode steps and split parts for analysis and source validation.

use std::collections::BTreeMap;

use crate::analysis::opencode_v2_schema::{OpenCodeV2SnapshotError, table_columns};
use crate::analysis::{EVIDENCE_STRING_CAP, MAX_USER_MESSAGE_PARTS};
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
    let columns = table_columns(connection, "event")?;
    if !["type", "data", "aggregate_id", "seq"]
        .iter()
        .all(|name| columns.contains(*name))
    {
        return Ok(false);
    }
    has_index(
        connection,
        "event",
        "event_aggregate_seq_idx",
        &["aggregate_id", "seq"],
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
        && value
            .get("content")
            .is_none_or(|content| content.as_array().is_some_and(Vec::is_empty))
}

pub(crate) const PART_BATCH: usize = 32;

/// Probe once per read transaction. Older text projections lack the call ID.
pub(crate) enum PartLayout {
    Absent,
    Unsupported,
    Indexed { call_id: bool },
}

pub(crate) fn part_layout(connection: &Connection) -> rusqlite::Result<PartLayout> {
    let columns = table_columns(connection, "session_part")?;
    if columns.is_empty() {
        return Ok(PartLayout::Absent);
    }
    let keys = ["session_id", "message_id", "ordinal"];
    if !["type", "data"]
        .iter()
        .chain(&keys)
        .all(|name| columns.contains(*name))
        || !has_index(
            connection,
            "session_part",
            "session_part_session_message_idx",
            &keys,
        )?
    {
        return Ok(PartLayout::Unsupported);
    }
    Ok(PartLayout::Indexed {
        call_id: columns.contains("call_id"),
    })
}

#[derive(Default)]
pub(crate) struct SplitParts {
    pub by_message: BTreeMap<String, Vec<(i64, Value)>>,
    pub rows: u64,
    pub bytes: u64,
    pub oversized: u64,
    pub malformed: u64,
    pub exhausted: bool,
}

/// Read only the requested message keys. Charge physical rows before validation.
/// Hash raw fields during discovery so a tool-only edit invalidates the claim.
impl PartLayout {
    pub(crate) fn read(
        &self,
        connection: &Connection,
        session_id: &str,
        ids: &[&str],
        cancel: &dyn Fn() -> bool,
        limits: (u64, u64),
    ) -> anyhow::Result<SplitParts> {
        self.read_rows(connection, session_id, ids, cancel, limits, None)
    }

    pub(super) fn read_rows(
        &self,
        connection: &Connection,
        session_id: &str,
        ids: &[&str],
        cancel: &dyn Fn() -> bool,
        (row_limit, byte_limit): (u64, u64),
        mut hash: Option<&mut super::DbFingerprintHash>,
    ) -> anyhow::Result<SplitParts> {
        const MAX_MESSAGE_BYTES: u64 = 8 * 1024 * 1024;
        let mut result = SplitParts::default();
        if ids.is_empty() || matches!(self, Self::Absent) {
            return Ok(result);
        }
        if cancel() {
            return Err(OpenCodeV2SnapshotError::Cancelled.into());
        }
        let Self::Indexed { call_id } = self else {
            result.malformed = 1;
            return Ok(result);
        };
        let call = if *call_id { "call_id" } else { "NULL" };
        let mut query = connection.prepare_cached(&format!(
            "SELECT message_id, CASE WHEN typeof(ordinal) = 'integer' THEN ordinal END, size,
             CASE WHEN size <= ?3 THEN type END,
             CASE WHEN size <= ?3 THEN native_call END,
             CASE WHEN size <= ?3 THEN data END
         FROM (SELECT message_id, ordinal, type, {call} AS native_call, data,
                 coalesce(octet_length(data),0) + coalesce(octet_length(type),0)
                 + coalesce(octet_length({call}),0) AS size
               FROM session_part INDEXED BY session_part_session_message_idx
               WHERE session_id = ?1 COLLATE BINARY AND message_id COLLATE BINARY IN
                  (SELECT value FROM json_each(?2)))
         ORDER BY message_id COLLATE BINARY, ordinal COLLATE BINARY LIMIT ?4"
        ))?;
        let mut rows = query.query(params![
            session_id,
            serde_json::to_string(ids)?,
            MAX_MESSAGE_BYTES,
            row_limit + 1
        ])?;
        let mut current = String::new();
        let mut count = 0;
        let mut bytes = 0;
        let mut previous = None;
        while let Some(row) = rows.next()? {
            if cancel() {
                return Err(OpenCodeV2SnapshotError::Cancelled.into());
            }
            let id = row
                .get_ref(0)?
                .as_str()
                .map_err(|_| OpenCodeV2SnapshotError::ScopeChanged)?;
            if !ids.contains(&id) {
                return Err(OpenCodeV2SnapshotError::ScopeChanged.into());
            }
            if current != id {
                current = id.to_owned();
                count = 0;
                bytes = 0;
                previous = None;
            }
            // Even the lookahead row can make the last retained native key ambiguous.
            let ordinal = row.get_ref(1)?.as_i64().ok();
            let duplicate = ordinal.is_some() && ordinal == previous;
            if duplicate
                && let Some(parts) = result.by_message.get_mut(id)
                && parts.last().is_some_and(|(last, _)| Some(*last) == ordinal)
            {
                parts.pop();
            }
            previous = ordinal;
            if result.rows >= row_limit {
                result.exhausted = true;
                break;
            }
            result.rows += 1;
            count += 1;
            let size = row.get::<_, u64>(2)?;
            // The SQL projection omits individual payloads over the limit.
            // Charge all other payloads, even after a message fills its quota.
            if size <= MAX_MESSAGE_BYTES {
                if size > byte_limit - result.bytes {
                    result.exhausted = true;
                    break;
                }
                result.bytes += size;
            }
            if count > MAX_USER_MESSAGE_PARTS || size > MAX_MESSAGE_BYTES - bytes {
                result.oversized += 1;
                bytes = MAX_MESSAGE_BYTES;
                if hash.is_some() {
                    result.exhausted = true;
                    break;
                }
                continue;
            }
            bytes += size;
            if let Some(hash) = hash.as_deref_mut() {
                for index in 0..6 {
                    hash.write_value_cancellable(row.get_ref(index)?, cancel)
                        .ok_or(OpenCodeV2SnapshotError::Cancelled)?;
                }
                continue;
            }
            let Some(ordinal) = ordinal.filter(|n| *n >= 0 && !duplicate) else {
                result.malformed += 1;
                continue;
            };
            let parts = result.by_message.entry(current.clone()).or_default();
            let kind = row.get_ref(3)?.as_str().ok();
            let call = row.get_ref(4)?;
            let Some(mut part) = row
                .get_ref(5)?
                .as_str()
                .ok()
                .and_then(|text| serde_json::from_str::<Value>(text).ok())
            else {
                result.malformed += 1;
                continue;
            };
            let valid = part["type"].is_string()
                && part["type"].as_str() == kind
                && part.get("sessionID").is_none_or(|v| v == session_id)
                && part.get("messageID").is_none_or(|v| v == id)
                && match kind {
                    Some("text" | "reasoning") => {
                        call == rusqlite::types::ValueRef::Null && part["text"].is_string()
                    }
                    Some("tool") => {
                        *call_id
                            && call.as_str().is_ok_and(|v| {
                                !v.is_empty() && v.len() <= EVIDENCE_STRING_CAP && part["id"] == v
                            })
                            && part["name"].is_string()
                            && part["state"].is_object()
                    }
                    _ => false,
                };
            if !valid {
                result.malformed += 1;
                continue;
            }
            if kind == Some("reasoning") {
                part = serde_json::json!({"type":"reasoning","text":""});
            }
            parts.push((ordinal, part));
        }
        Ok(result)
    }
}
