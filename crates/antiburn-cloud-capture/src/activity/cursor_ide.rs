//! Activity from the exact workspace-owned Cursor composer and its bubbles.

use super::{IdeSource, exact_row, proof_bytes};
use crate::activity::{ActivityEvidence, ActivityScan, event_fields, parse_timestamp, unix_millis};
use crate::opencode::check_deadline;
use crate::{Error, Limits, Result};
use serde::Deserialize;
use serde_json::Value;
use std::time::Instant;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct ComposerTime {
    last_updated_at: Option<Value>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct BubbleEvent {
    bubble_id: String,
    composer_id: Option<String>,
    #[serde(rename = "type")]
    role: u8,
    created_at: Option<Value>,
}

impl IdeSource {
    /// Check workspace ownership before reading the selected composer and bubbles.
    /// The transcript can use inline headers or the supported v18 header log.
    pub(in crate::cursor) fn activity_evidence(
        &self,
        limits: &Limits,
        deadline: Instant,
    ) -> Result<ActivityEvidence> {
        let workspace = self.workspace.database.connect(deadline)?;
        let members = self.workspace.membership(&workspace, limits)?;
        let evidence = self.workspace.folder(limits)?;
        let global = self.workspace.global.connect(deadline)?;
        let (locator, row) = self.composer_row(&global)?;
        let identity = Self::composer_identity(&global, locator, row, limits)?;
        if !self.verify_composer(&global, &identity, &members, &evidence)? {
            return Err(Error::SourceChanged);
        }
        if !identity.has_inline_headers_only && !identity.has_chunked_headers {
            return Err(Error::UnsupportedSource);
        }
        let (rows, bubbles_start) =
            self.conversation_rows(&global, locator, row, limits, deadline)?;
        let activity = self.snapshot_activity(
            &global,
            locator,
            row,
            &rows[bubbles_start..],
            limits,
            deadline,
        )?;
        self.verify_workspace(workspace, &global, &identity, &evidence, limits, deadline)?;
        Ok(activity)
    }

    /// Read the selected composer and bubble rows in the caller's snapshot.
    pub(super) fn snapshot_activity(
        &self,
        global: &rusqlite::Connection,
        locator: &str,
        row: i64,
        bubbles: &[i64],
        limits: &Limits,
        deadline: Instant,
    ) -> Result<ActivityEvidence> {
        let composer = proof_bytes(global, "cursorDiskKV", locator, row, limits.source_bytes)?;
        let composer_bytes = composer.len() as u64;
        let composer: ComposerTime =
            serde_json::from_slice(&composer).map_err(|_| Error::UnsupportedSource)?;
        let session_time = composer
            .last_updated_at
            .as_ref()
            .and_then(millisecond_value);
        let mut scan = ActivityScan::new("cursor-ide");
        let mut remaining = limits
            .source_bytes
            .checked_sub(composer_bytes)
            .ok_or(Error::Limit)?;
        for row in bubbles {
            check_deadline(deadline)?;
            let bytes = proof_bytes(global, "cursorDiskKV", locator, *row, remaining)?;
            remaining = remaining
                .checked_sub(bytes.len() as u64)
                .ok_or(Error::Limit)?;
            let bubble: BubbleEvent =
                serde_json::from_slice(&bytes).map_err(|_| Error::UnsupportedSource)?;
            if !super::safe_id(&bubble.bubble_id)
                || !matches!(bubble.role, 1 | 2)
                || bubble.composer_id.as_ref().is_some_and(|id| id != &self.id)
            {
                return Err(Error::UnsupportedSource);
            }
            let key = format!("bubbleId:{}:{}", self.id, bubble.bubble_id);
            if exact_row(global, "cursorDiskKV", locator, &key)? != *row {
                return Err(Error::UnsupportedSource);
            }
            let at = bubble.created_at.as_ref().and_then(|value| {
                millisecond_value(value).or_else(|| value.as_str().and_then(parse_timestamp))
            });
            let bubble_value =
                serde_json::from_slice(&bytes).map_err(|_| Error::UnsupportedSource)?;
            let payload = event_fields(&bubble_value, &["text", "codeBlocks", "toolFormerData"])?;
            scan.event(at, &[bubble.bubble_id.as_bytes(), &[bubble.role], &payload]);
        }
        Ok(scan.finish(session_time))
    }
}

fn millisecond_value(value: &Value) -> Option<i64> {
    value.as_i64().and_then(unix_millis)
}
