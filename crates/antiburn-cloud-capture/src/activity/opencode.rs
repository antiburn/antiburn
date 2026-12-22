//! Activity from OpenCode's exact session message and split message-part rows.

use super::{MAX_ID_BYTES, MAX_ROWS, OpenCodeSource, check_deadline, selection::Schema, sql_error};
use crate::activity::{ActivityEvidence, ActivityScan, event_fields, unix_millis};
use crate::{Error, Limits, Result};
use rusqlite::{Connection, OptionalExtension, params, types::ValueRef};
use std::time::Instant;

const MAX_ACTIVITY_PAYLOAD_BYTES: u64 = 20 * 1024 * 1024;
const MAX_LARGE_JSON_DELIMITERS: usize = 32_768;

impl OpenCodeSource {
    /// Read message activity using the owner and sequence keys in one snapshot.
    pub(crate) fn activity_evidence(
        &self,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<ActivityEvidence> {
        Ok(self.activity_snapshot(limits, deadline, None)?.0)
    }

    /// Read the direct edge in the activity snapshot when discovery supplies
    /// the candidate that owns the scoped source key.
    pub(crate) fn activity_snapshot(
        &self,
        limits: &Limits,
        deadline: Instant,
        candidate: Option<&crate::Candidate>,
    ) -> Result<(ActivityEvidence, crate::Relationship)> {
        let db = self.database.connect(deadline)?;
        let schema = Schema::read(&db, limits, deadline)?;
        let present = db
            .query_row(
                "SELECT 1 FROM main.session_v2 WHERE id = ?1 COLLATE BINARY AND typeof(id) = 'text'",
                [&self.session_id],
                |_| Ok(()),
            )
            .optional()
            .map_err(sql_error)?;
        if present.is_none() {
            return Err(Error::SourceChanged);
        }
        let relationship = match candidate {
            Some(candidate) => crate::spool::opencode_relationship(
                candidate,
                self,
                schema.relationships(&db, &self.session_id)?,
            )?,
            None => crate::Relationship::Unknown,
        };
        let evidence = self.snapshot_activity(&db, &schema, limits, deadline)?;
        self.database.verify(Some(&db))?;
        check_deadline(deadline)?;
        Ok((evidence, relationship))
    }

    /// Use the caller's transaction so a lookup checks the rows it exports.
    pub(super) fn snapshot_activity(
        &self,
        db: &Connection,
        schema: &Schema,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<ActivityEvidence> {
        let timestamps = &["time_created", "time_updated"];
        if !schema.has_columns("session_message", timestamps)
            || (schema.has("session_part") && !schema.has_columns("session_part", timestamps))
        {
            return Ok(ActivityEvidence::Unknown);
        }
        let mut scan = MessageScan {
            activity: ActivityScan::new("opencode-v2"),
            bytes_left: limits.source_bytes,
            rows_left: MAX_ROWS,
        };
        scan.rows(
            db,
            "SELECT CASE WHEN octet_length(id) BETWEEN 1 AND ?3 THEN id END,
                            seq, CASE WHEN octet_length(type) BETWEEN 1 AND ?3 THEN type END,
                            time_created, time_updated, rowid
                     FROM main.session_message
                     WHERE session_id = ?1 COLLATE BINARY AND typeof(session_id) = 'text'
                       AND type COLLATE BINARY IN ('user', 'assistant')
                     ORDER BY seq LIMIT ?2",
            &self.session_id,
            "session_message",
            deadline,
        )?;
        if schema.has("session_part") {
            // Read messages by session sequence, then parts by the message key.
            // A part must name the same owner as its selected message.
            scan.rows(
                db,
                "SELECT CASE WHEN octet_length(part.message_id) BETWEEN 1 AND ?3
                                      THEN part.message_id END,
                                part.ordinal,
                                CASE WHEN octet_length(part.type) BETWEEN 1 AND ?3 THEN part.type END,
                                part.time_created, part.time_updated, part.rowid
                         FROM main.session_message AS message CROSS JOIN main.session_part AS part
                         WHERE message.session_id = ?1 COLLATE BINARY
                           AND typeof(message.session_id) = 'text'
                           AND message.type = 'assistant' COLLATE BINARY
                           AND part.message_id = message.id COLLATE BINARY
                           AND part.session_id = ?1 COLLATE BINARY AND typeof(part.session_id) = 'text'
                           AND part.type COLLATE BINARY IN ('text', 'reasoning', 'tool')
                         ORDER BY message.seq, part.ordinal LIMIT ?2",
                &self.session_id,
                "session_part",
                deadline,
            )?;
        }
        Ok(scan.activity.finish(None))
    }
}

struct MessageScan {
    activity: ActivityScan,
    bytes_left: u64,
    rows_left: usize,
}

impl MessageScan {
    /// Read payload only after the scoped query yields an exact row. SQLite
    /// orders bounded keys without loading payload into any temporary sort.
    fn rows(
        &mut self,
        db: &Connection,
        query: &str,
        id: &str,
        table: &'static str,
        deadline: Instant,
    ) -> Result<()> {
        let mut query = db.prepare(query).map_err(sql_error)?;
        let mut data_query = db
            .prepare(&format!(
                "SELECT CASE WHEN octet_length(data) <= ?2 THEN data END,
                    coalesce(octet_length(data) > ?2, 0)
                 FROM main.{table} WHERE rowid = ?1"
            ))
            .map_err(sql_error)?;
        let mut rows = query
            .query(params![id, self.rows_left + 1, MAX_ID_BYTES])
            .map_err(sql_error)?;
        while let Some(row) = rows.next().map_err(sql_error)? {
            check_deadline(deadline)?;
            self.rows_left = self.rows_left.checked_sub(1).ok_or(Error::Limit)?;
            let key = row
                .get_ref(0)
                .map_err(sql_error)?
                .as_str()
                .map_err(|_| Error::InvalidSource)?;
            let position: i64 = row.get(1).map_err(sql_error)?;
            let kind = row
                .get_ref(2)
                .map_err(sql_error)?
                .as_str()
                .map_err(|_| Error::InvalidSource)?;
            let created = time(row.get_ref(3).map_err(sql_error)?);
            let updated = time(row.get_ref(4).map_err(sql_error)?);
            let rowid: i64 = row.get(5).map_err(sql_error)?;
            let cell_limit = self.bytes_left.min(MAX_ACTIVITY_PAYLOAD_BYTES);
            let mut payload_rows = data_query
                .query(params![rowid, cell_limit])
                .map_err(sql_error)?;
            let payload_row = payload_rows
                .next()
                .map_err(sql_error)?
                .ok_or(Error::SourceChanged)?;
            let data = match payload_row.get_ref(0).map_err(sql_error)? {
                ValueRef::Text(data) | ValueRef::Blob(data) => data,
                ValueRef::Null if payload_row.get::<_, bool>(1).map_err(sql_error)? => {
                    return Err(Error::Limit);
                }
                _ => return Err(Error::InvalidSource),
            };
            self.bytes_left = self
                .bytes_left
                .checked_sub(data.len() as u64)
                .ok_or(Error::Limit)?;
            let large = data.len() > crate::PROJECT_RECORD_BYTES;
            if large {
                check_large_json(data)?;
            }
            let mut value = serde_json::from_slice(data).map_err(|_| Error::InvalidSource)?;
            let names = activity_fields(&mut value, table, kind);
            let timestamp = created
                .zip(updated)
                .map(|(created, updated)| created.max(updated));
            let position = position.to_le_bytes();
            let fields = [table.as_bytes(), key.as_bytes(), &position, kind.as_bytes()];
            if large {
                self.activity
                    .event_with_json_fields(timestamp, &fields, &value, names)?;
            } else {
                let payload = event_fields(&value, names)?;
                let [table, key, position, kind] = fields;
                self.activity
                    .event(timestamp, &[table, key, position, kind, &payload]);
            }
        }
        Ok(())
    }
}

/// Cap the nodes that serde_json can allocate for large payloads. String bytes
/// are already bounded by the input size. Serde still validates the full JSON.
fn check_large_json(data: &[u8]) -> Result<()> {
    if data.len() as u64 > MAX_ACTIVITY_PAYLOAD_BYTES {
        return Err(Error::Limit);
    }
    let mut delimiters_left = MAX_LARGE_JSON_DELIMITERS;
    let mut inside_string = false;
    let mut escaped = false;
    for &byte in data {
        if escaped {
            escaped = false;
        } else if byte == b'"' {
            inside_string = !inside_string;
        } else if inside_string {
            escaped = byte == b'\\';
        } else if matches!(byte, b'{' | b'[' | b',' | b':') {
            delimiters_left = delimiters_left.checked_sub(1).ok_or(Error::Limit)?;
        }
    }
    Ok(())
}

fn activity_fields(
    data: &mut serde_json::Value,
    table: &str,
    kind: &str,
) -> &'static [&'static str] {
    match (table, kind) {
        ("session_part", "tool") => &["id", "name", "state"],
        ("session_part", _) => &["text"],
        _ => {
            if let Some(parts) = data
                .get_mut("content")
                .and_then(serde_json::Value::as_array_mut)
            {
                for part in parts
                    .iter_mut()
                    .filter_map(serde_json::Value::as_object_mut)
                {
                    if matches!(
                        part.get("type").and_then(serde_json::Value::as_str),
                        Some("text" | "reasoning" | "tool")
                    ) {
                        part.remove("time");
                    }
                }
            }
            &["text", "content", "files"]
        }
    }
}

fn time(value: ValueRef<'_>) -> Option<i64> {
    unix_millis(value.as_i64().ok()?)
}
