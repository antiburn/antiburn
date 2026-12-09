//! Discover scoped provider roots and commit bounded source pages.

use super::{
    Access, SavedEditor,
    observe::observe,
    sources::{ProviderScan, RootDiscovery},
};
use crate::{
    cloud::{Controller, work::BlockingWork},
    store::{
        Store,
        cloud_capture::{RootScope, SourceSelection},
    },
};
use antiburn_cloud_capture::{Error, Limits};
use antiburn_cloud_sync::{
    policy::{Coverage, CoverageGap, PolicyOwner, PolicySnapshot},
    queue::{Queue, SourcePage},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    path::Path,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tauri::{AppHandle, Manager};

const INVENTORY_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_ROOTS: usize = 512;
const PAGE_SOURCES: usize = 8;

/// Root IDs match the account and the provider's exact native store path.
/// Folder access grants do not change them. Exclusions use the saved local paths.
pub(super) struct Inventory {
    pub(super) roots: BTreeMap<String, RootScope>,
    pub(super) coverage: Coverage,
    ignored: Arc<HashSet<String>>,
}

/// List a bounded inventory. If the OS stalls, the blocking lane stays owned
/// until the filesystem call returns.
pub(super) async fn inventory(
    app: &AppHandle,
    account: &Access,
    reads: &BlockingWork,
) -> Result<Inventory, String> {
    let app = app.clone();
    let owner = account.owner.clone();
    let generation = account.generation;
    let deadline = tokio::time::Instant::now() + INVENTORY_TIMEOUT;
    tokio::time::timeout_at(
        deadline,
        reads.run(move || {
            let store = app.state::<Store>();
            let policy = store
                .repository_policy_snapshot()
                .map_err(|_| "Could not read saved source access.")?;
            let home =
                antiburn_local::paths::home_dir().ok_or("Could not find the home directory.")?;
            let mut discovery = RootDiscovery::new(&home);
            let current =
                || current_account(&app, generation) && tokio::time::Instant::now() < deadline;
            let mut roots = BTreeMap::new();
            let mut coverage = Coverage {
                discovering: false,
                gaps: BTreeSet::new(),
            };
            let mut scope_for = |root: &SourceSelection| {
                let path = Path::new(&root.path);
                if is_ignored(path, &policy.ignored_paths) {
                    return Ok(None);
                }
                if !antiburn_local::discovery::source_path_access(path).is_allowed() {
                    return Err(Error::InvalidSource);
                }
                scope_id(&owner, root).map(Some)
            };
            loop {
                let page = discovery
                    .next_page(&BTreeSet::new(), &current, &mut scope_for)
                    .map_err(|_| "Could not list the session stores.")?;
                if page.partial {
                    coverage.gaps.insert(CoverageGap::SourceAccess);
                }
                for root in page.roots {
                    if roots.len() == MAX_ROOTS && !roots.contains_key(&root.source_scope_id) {
                        coverage.gaps.insert(CoverageGap::IncompleteEvidence);
                        return Ok(Inventory {
                            roots,
                            coverage,
                            ignored: Arc::new(policy.ignored_paths),
                        });
                    }
                    roots.insert(root.source_scope_id.clone(), root);
                }
                if page.complete {
                    return Ok(Inventory {
                        roots,
                        coverage,
                        ignored: Arc::new(policy.ignored_paths),
                    });
                }
            }
        }),
    )
    .await
    .map_err(|_| "Could not finish listing the session stores.".to_owned())?
}

/// Observe all pages for one scope. A committed page advances the exact cursor.
/// A busy reader leaves that cursor unchanged for the next turn.
pub(super) async fn scan_root(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    saved: &SavedEditor,
    policy: &PolicySnapshot,
    inventory: &Inventory,
    scope: &str,
    reads: &BlockingWork,
) -> Result<(), String> {
    let root = inventory
        .roots
        .get(scope)
        .ok_or("The session store is unavailable.")?;
    let mut scan =
        ProviderScan::new(root.clone()).map_err(|_| "Could not open the session store.")?;
    let mut checkpoint = queue
        .load_source_cursor(&account.owner, scope)
        .await
        .map_err(|_| "Could not read Cloud discovery progress.")?;
    let mut gaps = if checkpoint.cursor.is_some() {
        checkpoint.coverage.gaps.clone()
    } else {
        BTreeSet::new()
    };
    let limits = Limits {
        discovery_sessions: PAGE_SOURCES,
        ..Limits::default()
    };
    while current_account(app, account.generation) {
        let worker_app = app.clone();
        let generation = account.generation;
        let cursor = checkpoint.cursor.clone();
        let ignored = Arc::clone(&inventory.ignored);
        let page_limits = limits.clone();
        let (next_scan, page) = reads
            .run(move || {
                let page = scan
                    .read_page(
                        cursor.as_deref(),
                        &page_limits,
                        &|| current_account(&worker_app, generation),
                        &|locator, _| is_ignored(&locator.location, &ignored),
                    )
                    .map_err(|_| "Could not check the next session page.")?;
                Ok((scan, page))
            })
            .await?;
        scan = next_scan;
        if page.partial {
            gaps.insert(CoverageGap::SourceAccess);
        }
        let mut observations = Vec::with_capacity(page.sources.len());
        let mut defer = false;
        for source in page.sources {
            match observe(
                app,
                queue,
                account,
                saved,
                policy,
                source,
                limits.clone(),
                reads,
            )
            .await
            {
                Ok(Some(observation)) => observations.push(observation),
                Ok(None) => defer = true,
                Err(gap) => {
                    gaps.insert(gap);
                }
            }
        }
        let complete = page.complete && !defer;
        let page = SourcePage {
            owner: account.owner.clone(),
            revision: policy.revision,
            root: scope.to_owned(),
            expected_sequence: checkpoint.sequence,
            next_cursor: if defer {
                checkpoint.cursor.clone()
            } else {
                page.next_cursor
            },
            coverage: Coverage {
                discovering: !complete,
                gaps: gaps.clone(),
            },
            observations,
        };
        let result = queue
            .submit_source_page(page)
            .await
            .map_err(|_| "Could not save Cloud discovery progress.")?;
        checkpoint = result.cursor;
        if complete || defer {
            return Ok(());
        }
    }
    Err("Cloud account changed.".into())
}

fn current_account(app: &AppHandle, generation: u64) -> bool {
    app.state::<Controller>()
        .account_generation
        .load(Ordering::Acquire)
        == generation
}

fn is_ignored(path: &Path, ignored: &HashSet<String>) -> bool {
    ignored
        .iter()
        .any(|excluded| path.starts_with(Path::new(excluded)))
}

fn scope_id(owner: &PolicyOwner, source: &SourceSelection) -> Result<String, Error> {
    let input = serde_json::to_vec(&(owner, source)).map_err(|_| Error::InvalidIdentity)?;
    Ok(format!(
        "source-v1-{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(input))
    ))
}
