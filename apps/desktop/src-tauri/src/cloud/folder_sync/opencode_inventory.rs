//! Freeze the OpenCode ID set for one sweep. The source scope includes the
//! account and store. The queue commits the page position with its evidence.

use antiburn_cloud_sync::{
    policy::{CoverageGap, PolicyOwner, PolicyStore},
    queue::Queue,
};
use rusqlite::{OptionalExtension, params};

/// Keep the last visited native ID as the cursor so older readers can resume.
pub(super) struct Page {
    pub ids: Vec<String>,
    pub next: Option<String>,
}

/// Publish all bounded pages together. A failed write leaves the prior
/// inventory intact. Never hold a provider transaction during this write.
pub(super) async fn publish(
    queue: &Queue,
    owner: &PolicyOwner,
    scope: String,
    revision: i64,
    sequence: i64,
    ids: Vec<String>,
) -> Result<Page, CoverageGap> {
    let owner = owner.clone();
    let total = ids.len().div_ceil(super::source_scan::PAGE_SOURCES);
    queue
        .write(move |tx| {
            // A save can invalidate this sweep while Desktop reads the store.
            anyhow::ensure!(PolicyStore::revision(tx, &owner)? == revision);
            retire_in(tx, &scope)?;
            let mut insert = tx.prepare(
                "INSERT INTO cloud_opencode_inventory(scope, revision, sweep, page, total, ids)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let pages = ids.chunks(super::source_scan::PAGE_SOURCES);
            // Each continuation must match the previous page's final ID.
            for (index, batch) in pages.enumerate() {
                insert.execute(params![
                    scope,
                    revision,
                    sequence,
                    index,
                    total,
                    serde_json::to_string(batch)?
                ])?;
            }
            let mut first = ids;
            first.truncate(super::source_scan::PAGE_SOURCES);
            Ok::<_, anyhow::Error>(Page {
                next: first.last().filter(|_| total > 1).cloned(),
                ids: first,
            })
        })
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)
}

/// Return no page when the policy changed or the cursor predates inventories.
pub(super) async fn resume(
    queue: &Queue,
    scope: String,
    revision: i64,
    sequence: i64,
    position: &str,
) -> Result<Option<Page>, CoverageGap> {
    let position = position.to_owned();
    queue
        .read(move |tx| {
            let row: Option<(bool, String)> = tx
                .query_row(
                    "SELECT current.page + 1 < current.total, current.ids
                     FROM cloud_opencode_inventory current
                     JOIN cloud_opencode_inventory previous
                       ON previous.scope = current.scope AND previous.page = current.page - 1
                     WHERE current.scope = ?1 AND current.revision = ?2
                       AND current.sweep + current.page = ?3
                       AND json_extract(previous.ids, '$[#-1]') = ?4",
                    params![scope, revision, sequence, position],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((more, ids)) = row else {
                return Ok::<_, anyhow::Error>(None);
            };
            let ids: Vec<String> = serde_json::from_str(&ids)?;
            anyhow::ensure!(!ids.is_empty() && ids.len() <= super::source_scan::PAGE_SOURCES);
            Ok(Some(Page {
                next: ids.last().filter(|_| more).cloned(),
                ids,
            }))
        })
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)
}

/// Remove only the staged IDs. Queue checkpoints and deliveries remain intact.
pub(super) fn retire_in(tx: &rusqlite::Transaction<'_>, scope: &str) -> rusqlite::Result<()> {
    tx.execute(
        "DELETE FROM cloud_opencode_inventory WHERE scope = ?1",
        [scope],
    )?;
    Ok(())
}

/// Discard completed inventories and stores absent from a complete root list.
pub(super) async fn retire(queue: &Queue, scope: String) -> Result<(), CoverageGap> {
    queue
        .write(move |tx| Ok::<_, anyhow::Error>(retire_in(tx, &scope)?))
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)
}

#[cfg(test)]
#[path = "tests/opencode_inventory_integration_tests.rs"]
mod tests;
