//! Freeze the OpenCode ID set for one sweep. The source scope includes the
//! account and store. The queue commits the page position with its evidence.

use antiburn_cloud_sync::{policy::CoverageGap, queue::Queue};
use rusqlite::{OptionalExtension, params};

/// A committed cursor names a page in one immutable inventory. A native ID
/// from an older release cannot resume that inventory.
pub(super) struct Page {
    pub ids: Vec<String>,
    pub next: Option<String>,
}

fn cursor(sweep: i64, page: usize) -> String {
    format!("inventory:{sweep}:{page}")
}

/// Publish all bounded pages together. A failed write leaves the prior
/// inventory intact. Never hold a provider transaction during this write.
pub(super) async fn publish(
    queue: &Queue,
    scope: String,
    revision: i64,
    sequence: i64,
    ids: Vec<String>,
) -> Result<Page, CoverageGap> {
    let total = ids.len().div_ceil(super::source_scan::PAGE_SOURCES);
    queue
        .write(move |tx| {
            tx.execute(
                "DELETE FROM cloud_opencode_inventory WHERE scope = ?1",
                [&scope],
            )?;
            let mut insert = tx.prepare(
                "INSERT INTO cloud_opencode_inventory(scope, revision, sweep, page, total, ids)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut pages = ids.chunks(super::source_scan::PAGE_SOURCES);
            let first = pages.next().unwrap_or_default().to_vec();
            // The first page has no committed cursor. Restart it with a fresh
            // snapshot if the process stops before it reaches the queue.
            for (index, batch) in pages.enumerate() {
                insert.execute(params![
                    scope,
                    revision,
                    sequence,
                    index + 1,
                    total,
                    serde_json::to_string(batch)?
                ])?;
            }
            Ok::<_, anyhow::Error>(Page {
                ids: first,
                next: (total > 1).then(|| cursor(sequence, 1)),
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
    position: &str,
) -> Result<Option<Page>, CoverageGap> {
    let Some((sweep, page)) = position
        .strip_prefix("inventory:")
        .and_then(|s| s.split_once(':'))
    else {
        return Ok(None);
    };
    let (Ok(sweep), Ok(page)) = (sweep.parse::<i64>(), page.parse::<usize>()) else {
        return Ok(None);
    };
    queue
        .read(move |tx| {
            let row: Option<(usize, String)> = tx
                .query_row(
                    "SELECT total, ids FROM cloud_opencode_inventory
             WHERE scope = ?1 AND revision = ?2 AND sweep = ?3 AND page = ?4",
                    params![scope, revision, sweep, page],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            let Some((total, ids)) = row else {
                return Ok::<_, anyhow::Error>(None);
            };
            let ids: Vec<String> = serde_json::from_str(&ids)?;
            anyhow::ensure!(
                page < total && !ids.is_empty() && ids.len() <= super::source_scan::PAGE_SOURCES
            );
            Ok(Some(Page {
                ids,
                next: (page + 1 < total).then(|| cursor(sweep, page + 1)),
            }))
        })
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)
}

/// Only the discovery worker publishes or retires a store's inventory.
pub(super) async fn retire(queue: &Queue, scope: String) -> Result<(), CoverageGap> {
    queue
        .write(move |tx| {
            tx.execute(
                "DELETE FROM cloud_opencode_inventory WHERE scope = ?1",
                [scope],
            )?;
            Ok::<_, anyhow::Error>(())
        })
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)
}

#[cfg(test)]
#[path = "tests/opencode_inventory_integration_tests.rs"]
mod tests;
