//! Read the declared Cursor IDE and Desktop message order from v18 header chunks.

use std::collections::HashSet;

use rusqlite::Connection;
use serde::Deserialize;
use serde_json::Value;

use super::{MAX_CURSOR_STORE_BYTES, MAX_CURSOR_STORE_ROWS, cursor_kv_text, is_safe_session_id};

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct HeaderLog {
    generation: String,
    chunk_size: usize,
    chunk_count: usize,
    count: usize,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Header {
    pub(super) bubble_id: String,
    #[serde(rename = "type")]
    pub(super) role: u64,
}

/// The caller holds a read snapshot for the composer row, chunks, and bubbles.
/// Reject an incomplete sequence so callers never infer order from keys.
pub(super) fn read_cursor_header_chunks(
    global: &Connection,
    composer_id: &str,
    composer: &Value,
) -> Option<Vec<Header>> {
    if composer.get("_v")?.as_u64()? != 18
        || !composer
            .get("fullConversationHeadersOnly")?
            .as_array()?
            .is_empty()
    {
        return None;
    }
    let log = HeaderLog::deserialize(composer.get("headerLog")?).ok()?;
    if log.chunk_size != 256
        || !(1..=256).contains(&log.chunk_count)
        || !(1..=MAX_CURSOR_STORE_ROWS).contains(&log.count)
        || log.count > log.chunk_size * log.chunk_count
        || log.generation.len() > 128
        || !is_safe_session_id(&log.generation)
    {
        return None;
    }
    let mut bytes = 0;
    let mut headers = Vec::with_capacity(log.count);
    let mut seen = HashSet::new();
    for index in 0..log.chunk_count {
        let key = format!("composerConvHeaders:{composer_id}:{index:06}");
        let raw = cursor_kv_text(global, "cursorDiskKV", &key)?;
        bytes += raw.len();
        if bytes > MAX_CURSOR_STORE_BYTES {
            return None;
        }
        let chunk = serde_json::from_str::<Vec<Header>>(&raw).ok()?;
        if chunk.len() > log.chunk_size || headers.len() + chunk.len() > log.count {
            return None;
        }
        for header in chunk {
            if header.bubble_id.len() > 128
                || !is_safe_session_id(&header.bubble_id)
                || !matches!(header.role, 1 | 2)
                || !seen.insert(header.bubble_id.clone())
            {
                return None;
            }
            headers.push(header);
        }
    }
    (headers.len() == log.count).then_some(headers)
}
