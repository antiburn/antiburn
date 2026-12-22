//! Discover scoped provider roots and commit bounded source pages.

use super::{
    Access, SavedEditor,
    observe::observe,
    opencode_inventory,
    sources::{ProviderScan, RootDiscovery},
};
use crate::{
    cloud::{Controller, is_ignored, work::BlockingWork},
    store::{
        Store,
        cloud_capture::{RootScope, SourceKind, SourceSelection},
    },
};
use antiburn_cloud_capture::title::CodexTitleHome;
use antiburn_cloud_capture::{Candidate, Error, Limits, SourceLocator};
use antiburn_cloud_sync::{
    policy::{
        Coverage, CoverageGap, FolderDecision, PolicyOwner, PolicySnapshot, PolicyStore,
        route_paths_equal,
    },
    queue::{Queue, SourceCursor, SourcePage},
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tauri::{AppHandle, Manager};

const INVENTORY_TIMEOUT: Duration = Duration::from_secs(8);
// Allow a full page, a final store lookup and time to commit the page.
const INVENTORY_WAIT: Duration = INVENTORY_TIMEOUT.saturating_mul(3);
pub(super) const PAGE_SOURCES: usize = 8;
const ACTIVE_TREE_SCANS: usize = 8;
const SCAN_SLICE: Duration = Duration::from_millis(100);

/// Pause between pages without dropping tree handles or restarting discovery.
/// Cap the pause so a slow filesystem does not add a second long wait.
pub(super) async fn pace_discovery(started: &mut tokio::time::Instant) {
    let elapsed = started.elapsed();
    if elapsed >= SCAN_SLICE {
        tokio::time::sleep(elapsed.min(Duration::from_secs(1))).await;
        *started = tokio::time::Instant::now();
    }
}

/// Root IDs bind the account to the provider's exact native store identity.
/// Exclusions use the saved local paths.
pub(super) struct Inventory {
    pub(super) roots: BTreeMap<String, RootScope>,
    pub(super) codex_title_homes: BTreeMap<String, CodexTitleHome>,
    pub(super) coverage: Coverage,
    pub(super) local_generation: u64,
    pub(super) projects: BTreeSet<String>,
    lookup_interrupted: bool,
    project_homes: BTreeMap<String, String>,
    ignored: Arc<HashSet<String>>,
}

impl Inventory {
    pub(super) fn new(ignored: HashSet<String>, local_generation: u64) -> Self {
        Self {
            roots: BTreeMap::new(),
            codex_title_homes: BTreeMap::new(),
            coverage: Coverage::default(),
            ignored: Arc::new(ignored),
            local_generation,
            projects: BTreeSet::new(),
            lookup_interrupted: false,
            project_homes: BTreeMap::new(),
        }
    }

    /// Give each store a full lookup budget, even near the end of a page.
    /// A timeout leaves the store out of this pass and blocks new approvals.
    fn lookup_scope<G>(
        &mut self,
        store: &Store,
        owner: &PolicyOwner,
        root: &SourceSelection,
        admit: &impl Fn() -> Option<G>,
        deadline: tokio::time::Instant,
    ) -> Result<Option<String>, Error> {
        let path = Path::new(&root.path);
        if is_ignored(path, &self.ignored) {
            return Ok(None);
        }
        let scope = if antiburn_local::discovery::source_path_access(path).is_allowed() {
            store_keys(owner, root.source_kind, path).and_then(|keys| {
                super::store_migration::adopt(store, owner, keys.stable, keys.legacy, &|| {
                    admit().filter(|_| tokio::time::Instant::now() < deadline)
                })
            })
        } else {
            Err(Error::InvalidSource)
        };
        if tokio::time::Instant::now() >= deadline || matches!(scope, Err(Error::Busy)) {
            self.lookup_interrupted = true;
            return Err(Error::Busy);
        }
        scope.map(Some)
    }

    /// Hold account admission across commit only. A cancelled page must roll
    /// back even when it waited for the store lock or a SQLite write.
    pub(super) fn admit_page<G>(
        &mut self,
        store: &Store,
        owner: &PolicyOwner,
        page: super::sources::RootPage,
        admit: &impl Fn() -> Option<G>,
    ) -> anyhow::Result<()> {
        if page.partial {
            self.coverage.gaps.insert(CoverageGap::SourceAccess);
        }
        // Resolve each projects directory once per page, outside the SQLite lock.
        let mut homes = BTreeMap::new();
        for root in &page.roots {
            if root.source_kind == SourceKind::ClaudeJsonl
                && let Some(parent) = Path::new(&root.path).parent()
            {
                homes
                    .entry(parent)
                    .or_insert_with(|| project_home(owner, parent));
            }
        }
        {
            let mut db = store.lock();
            anyhow::ensure!(admit().is_some());
            let tx = db.transaction()?;
            for root in &page.roots {
                if root.source_kind == SourceKind::ClaudeJsonl {
                    let home = Path::new(&root.path)
                        .parent()
                        .and_then(|parent| homes.get(parent))
                        .and_then(Option::as_ref);
                    if project_store_matches(&tx, owner, root)?
                        && let Some(home) = home
                        && project_home_matches(&tx, &root.source_scope_id, home)?
                    {
                        self.project_homes
                            .insert(root.source_scope_id.clone(), home.clone());
                        if root.source_scope_id.starts_with("source-v3-") {
                            self.projects.insert(root.source_scope_id.clone());
                        }
                    } else {
                        self.coverage.gaps.insert(CoverageGap::SourceAccess);
                    }
                }
            }
            anyhow::ensure!(
                crate::store::read_repository_policy_generation(&tx)? == self.local_generation
            );
            let _admission = admit().ok_or_else(|| anyhow::anyhow!("Inventory interrupted"))?;
            tx.commit()?;
        }
        for root in page.roots {
            self.admit_root(owner, root);
        }
        self.coverage.discovering = !page.complete;
        Ok(())
    }

    /// An interrupted identity check cannot supply a new set of grants.
    pub(super) fn can_save_scopes(&self) -> bool {
        !self.lookup_interrupted && !self.coverage.discovering
    }

    /// Old approvals contain opaque IDs. Until every ID is accounted for, a
    /// first-seen path might be a replacement for a missing approved store.
    /// Only a surviving sibling approved for this folder proves its home.
    pub(super) fn approved_project_homes(
        &self,
        policy: &PolicySnapshot,
    ) -> Result<BTreeMap<String, BTreeSet<String>>, CoverageGap> {
        if !self.can_save_scopes() {
            return Err(CoverageGap::SourceAccess);
        }
        let mut homes = BTreeMap::<String, BTreeSet<String>>::new();
        for choice in policy.choices.values() {
            let FolderDecision::Approved { source_scopes, .. } = &choice.decision else {
                continue;
            };
            let mut seen = BTreeSet::new();
            for scope in source_scopes {
                if !self.roots.contains_key(scope) {
                    return Err(CoverageGap::SourceAccess);
                }
                if let Some(home) = self.project_homes.get(scope)
                    && seen.insert(home)
                {
                    homes
                        .entry(home.clone())
                        .or_default()
                        .insert(choice.id.clone());
                }
            }
        }
        Ok(homes)
    }

    pub(super) fn projects_by_home(
        &self,
        scopes: BTreeSet<String>,
    ) -> Result<BTreeMap<String, Vec<String>>, CoverageGap> {
        let mut groups = BTreeMap::<String, Vec<String>>::new();
        for scope in scopes {
            let home = self
                .project_homes
                .get(&scope)
                .ok_or(CoverageGap::SourceAccess)?;
            groups.entry(home.clone()).or_default().push(scope);
        }
        Ok(groups)
    }

    fn admit_root(&mut self, owner: &PolicyOwner, root: RootScope) {
        if root.source_kind == SourceKind::CodexJsonl
            && let Ok((scope, identities)) =
                scope_with_identities(owner, root.source_kind, Path::new(&root.path))
            && scope == root.source_scope_id
            && let Some(&sessions) = identities.first()
            && let Ok(home) = CodexTitleHome::admit(Path::new(&root.path), sessions)
        {
            #[cfg(target_os = "macos")]
            let home = saved_title_home(home, sessions.0, super::legacy_spool_device());
            self.codex_title_homes.insert(scope, home);
        }
        self.roots.insert(root.source_scope_id.clone(), root);
    }

    /// A store that disappeared after a successful pass needs a new scan
    /// when it returns. Keep the other completed stores out of the retry.
    fn pending_scopes<'a>(
        &self,
        approved: impl Iterator<Item = &'a str>,
        complete: &mut BTreeSet<String>,
    ) -> BTreeSet<&'a str> {
        complete.retain(|scope| self.roots.contains_key(scope));
        approved
            .filter(|scope| !complete.contains(*scope))
            .collect()
    }
}

/// Commit interrupted routing before opening new provider pages. A missing
/// provider can still have a saved page that needs no more source reads.
pub(super) async fn resume_staged_pages(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    revision: i64,
) -> bool {
    let Ok(scopes) = queue
        .pending_approved_source_scopes(&account.owner, revision)
        .await
    else {
        return false;
    };
    let mut complete = true;
    for scope in scopes {
        if !current_account(app, account.generation)
            || !queue
                .source_scan_is_current(&account.owner, revision)
                .await
                .unwrap_or(false)
        {
            return false;
        }
        complete &= queue
            .resume_source_page(&account.owner, &scope)
            .await
            .is_ok();
    }
    complete
}

/// Bound both permit acquisition and the blocking call. The blocking task
/// keeps its permit after timeout. Dropping the waiter cancels late writes.
async fn inventory_turn<T: Send + 'static>(
    reads: &BlockingWork,
    operation: impl FnOnce(&dyn Fn() -> bool) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let deadline = tokio::time::Instant::now() + INVENTORY_WAIT;
    let (cancel, _waiter) = tokio::sync::oneshot::channel::<()>();
    let turn = reads.run(move || {
        let active = || !cancel.is_closed() && tokio::time::Instant::now() < deadline;
        if !active() {
            return Err("Cloud discovery was interrupted.".into());
        }
        operation(&active)
    });
    tokio::time::timeout_at(deadline, turn)
        .await
        .map_err(|_| "Could not finish listing the session stores.".to_owned())?
}

/// Retain the directory handles between bounded turns. A slow listing must
/// not spend the whole timeout on the same prefix on every attempt.
pub(super) async fn inventory(
    app: &AppHandle,
    account: &Access,
    reads: &BlockingWork,
) -> Result<Inventory, String> {
    let generation = account.generation;
    let handle = app.clone();
    let (mut discovery, mut inventory) = inventory_turn(reads, move |active| {
        let app = handle;
        let store = app.state::<Store>();
        let policy = store
            .repository_policy_snapshot()
            .map_err(|_| "Could not read saved source access.")?;
        if !active() || !current_account(&app, generation) {
            return Err("Cloud discovery was interrupted.".into());
        }
        let home = antiburn_local::paths::home_dir().ok_or("Could not find the home directory.")?;
        let inventory = Inventory::new(policy.ignored_paths, policy.generation);
        Ok((RootDiscovery::new(&home), inventory))
    })
    .await?;
    let mut started = tokio::time::Instant::now();
    loop {
        pace_discovery(&mut started).await;
        let app = app.clone();
        let owner = account.owner.clone();
        (discovery, inventory) = inventory_turn(reads, move |active| {
            let store = app.state::<Store>();
            let controller = app.state::<Controller>();
            let current =
                || active() && controller.account_generation.load(Ordering::Acquire) == generation;
            let admit = || {
                let guard = controller.account_admission.try_lock().ok()?;
                current().then_some(guard)
            };
            let deadline = tokio::time::Instant::now() + INVENTORY_TIMEOUT;
            let mut scope_for = |root: &SourceSelection| {
                inventory.lookup_scope(
                    &store,
                    &owner,
                    root,
                    &admit,
                    tokio::time::Instant::now() + INVENTORY_TIMEOUT,
                )
            };
            let page = discovery
                .next_page(
                    &BTreeSet::new(),
                    &current,
                    &|| tokio::time::Instant::now() < deadline,
                    &mut scope_for,
                )
                .map_err(|_| "Could not list the session stores.")?;
            inventory
                .admit_page(&store, &owner, page, &admit)
                .map_err(|_| "Could not verify store access.")?;
            if !current() {
                return Err("Cloud discovery was interrupted.".into());
            }
            Ok((discovery, inventory))
        })
        .await?;
        if !inventory.coverage.discovering {
            return Ok(inventory);
        }
    }
}

pub(super) fn project_home(owner: &PolicyOwner, parent: &Path) -> Option<String> {
    store_keys(owner, SourceKind::ClaudeJsonl, parent)
        .ok()?
        .stable
}

/// Pin the projects directory to the exact child identity. A moved child
/// inside a replacement directory cannot establish continuity on its own.
fn project_home_matches(
    db: &rusqlite::Connection,
    scope: &str,
    home: &str,
) -> anyhow::Result<bool> {
    db.prepare_cached(
        "INSERT INTO cloud_project_home(scope, home) VALUES (?1, ?2) ON CONFLICT DO NOTHING",
    )?
    .execute([scope, home])?;
    Ok(db
        .prepare_cached("SELECT home = ?2 FROM cloud_project_home WHERE scope = ?1")?
        .query_row([scope, home], |row| row.get(0))?)
}

/// A replacement at a known project location needs explicit approval.
/// This record can only restrict automatic discovery. It grants no access.
fn project_store_matches(
    db: &rusqlite::Connection,
    owner: &PolicyOwner,
    root: &RootScope,
) -> anyhow::Result<bool> {
    let location = serde_json::to_vec(&(owner, root.source_kind, &root.path))?;
    let key = URL_SAFE_NO_PAD.encode(Sha256::digest(location));
    db.prepare_cached(
        "INSERT INTO cloud_project_store(location, scope) VALUES (?1, ?2)
        ON CONFLICT(location) DO UPDATE SET scope = excluded.scope
        WHERE scope <> excluded.scope AND EXISTS (
            SELECT 1 FROM cloud_policy_approval WHERE owner = ?3 AND scope = ?2
        )",
    )?
    .execute(rusqlite::params![
        key,
        root.source_scope_id,
        serde_json::to_string(owner)?
    ])?;
    Ok(db
        .prepare_cached("SELECT scope = ?2 FROM cloud_project_store WHERE location = ?1")?
        .query_row(rusqlite::params![key, root.source_scope_id], |row| {
            row.get(0)
        })?)
}

/// Rotate one page at a time across approved stores. Tree scans hold directory
/// handles between pages, so admit only a fixed number of them at a time.
pub(super) async fn scan_roots(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    saved: &SavedEditor,
    policy: &mut PolicySnapshot,
    inventory: &Inventory,
    complete: &mut BTreeSet<String>,
) -> Result<Coverage, String> {
    // Legacy aliases need the oldest grant across all scopes to break ties.
    let aliases = saved.folders.values().enumerate().any(|(i, folder)| {
        saved
            .folders
            .values()
            .take(i)
            .any(|other| route_paths_equal(&folder.path, &other.path))
    });
    let owner = account.owner.clone();
    let revision = policy.revision;
    let (approved, grants) = queue
        .read(move |tx| {
            anyhow::ensure!(PolicyStore::revision(tx, &owner)? == revision);
            let grants = if aliases {
                PolicyStore::load(tx, &owner)?.approvals
            } else {
                Vec::new()
            };
            Ok::<_, anyhow::Error>((PolicyStore::approved_scopes(tx, &owner)?, grants))
        })
        .await
        .map_err(|_| "Could not check approved session stores.")?;
    policy.approvals = grants;
    let scopes = inventory.pending_scopes(approved.iter().map(String::as_str), complete);
    let mut coverage = inventory.coverage.clone();
    let mut pending_trees = VecDeque::new();
    let mut ready = VecDeque::new();
    for scope in scopes {
        match inventory.roots.get(scope) {
            Some(root) if root.source_kind.is_codex_or_pi() => pending_trees.push_back(root),
            Some(root) => ready.push_back((root, None)),
            None => {
                if inventory.coverage.is_complete() {
                    opencode_inventory::retire(queue, scope.to_owned())
                        .await
                        .map_err(|_| "Could not retire the missing store inventory.")?;
                }
                coverage.gaps.insert(CoverageGap::SourceAccess);
            }
        }
    }
    ready.extend(
        (0..ACTIVE_TREE_SCANS)
            .filter_map(|_| pending_trees.pop_front())
            .map(|root| (root, None)),
    );
    let mut started = tokio::time::Instant::now();
    while let Some((root, state)) = ready.pop_front() {
        pace_discovery(&mut started).await;
        if !current_account(app, account.generation) {
            return Err("The Cloud account changed.".into());
        }
        let owner = account.owner.clone();
        let scope = root.source_scope_id.clone();
        match queue
            .read(move |tx| {
                if Queue::paused_in(tx, &owner)? || PolicyStore::revision(tx, &owner)? != revision {
                    return Ok(None);
                }
                let grants = if aliases {
                    Vec::new()
                } else {
                    PolicyStore::grants_for_scope(tx, &owner, revision, &scope)?
                };
                Ok::<_, anyhow::Error>(Some(grants))
            })
            .await
        {
            Ok(Some(grants)) if !aliases => policy.approvals = grants,
            Ok(Some(_)) => {}
            Ok(None) => return Err("Cloud discovery was interrupted.".into()),
            Err(_) => {
                coverage.gaps.insert(CoverageGap::StorageUnavailable);
                break;
            }
        }
        let scan = match state {
            Some(state) => Ok(state),
            None => RootScan::load(queue, &account.owner, root)
                .await
                .map_err(|_| CoverageGap::StorageUnavailable),
        };
        let turn = match scan {
            Ok(scan) => {
                scan.page(app, queue, account, saved, policy, inventory)
                    .await
            }
            Err(error) => Err(error),
        };
        match turn {
            Ok(Some(scan)) => ready.push_back((root, Some(scan))),
            _ => {
                if let Err(gap) = turn {
                    coverage.gaps.insert(gap);
                } else {
                    complete.insert(root.source_scope_id.clone());
                }
                if root.source_kind.is_codex_or_pi()
                    && let Some(root) = pending_trees.pop_front()
                {
                    ready.push_back((root, None));
                }
            }
        }
    }
    Ok(coverage)
}

struct RootScan<'a> {
    root: &'a RootScope,
    scan: ProviderScan,
    checkpoint: SourceCursor,
    pages: usize,
    visited: usize,
    skipped: usize,
    started: tokio::time::Instant,
}

impl<'a> RootScan<'a> {
    async fn load(queue: &Queue, owner: &PolicyOwner, root: &'a RootScope) -> Result<Self, String> {
        let scan =
            ProviderScan::new(root.clone()).map_err(|_| "Could not open the session store.")?;
        let checkpoint = queue
            .load_source_cursor(owner, &root.source_scope_id)
            .await
            .map_err(|_| "Could not read Cloud discovery progress.")?;
        Ok(Self {
            root,
            scan,
            checkpoint,
            pages: 0,
            visited: 0,
            skipped: 0,
            started: tokio::time::Instant::now(),
        })
    }

    /// A saved cursor resumes exactly the inventory that produced it.
    async fn inventory_page(
        &mut self,
        app: &AppHandle,
        queue: &Queue,
        account: &Access,
        policy: &PolicySnapshot,
        saved: &SavedEditor,
        limits: &Limits,
    ) -> Result<Option<opencode_inventory::Page>, CoverageGap> {
        let reads = &app.state::<Controller>().sync_work;
        let root = self.root;
        let checkpoint = &mut self.checkpoint;
        if root.source_kind != SourceKind::OpenCodeSqliteV2 {
            return Ok(None);
        }
        let scope = root.source_scope_id.clone();
        if let Some(position) = checkpoint.cursor.as_deref()
            && let Some(page) = opencode_inventory::resume(
                queue,
                scope.clone(),
                policy.revision,
                checkpoint.sequence,
                position,
            )
            .await?
        {
            return Ok(Some(page));
        }
        if checkpoint.sequence > 0 && checkpoint.coverage.discovering {
            // End the abandoned sweep without retiring unseen observations.
            *checkpoint = queue
                .submit_source_page(SourcePage {
                    owner: account.owner.clone(),
                    revision: policy.revision,
                    root: scope.clone(),
                    expected_sequence: checkpoint.sequence,
                    next_cursor: None,
                    coverage: Coverage {
                        discovering: false,
                        gaps: BTreeSet::from([CoverageGap::IncompleteEvidence]),
                    },
                    observations: Vec::new(),
                })
                .await
                .map_err(|_| CoverageGap::StorageUnavailable)?
                .cursor;
        }
        let handle = app.clone();
        let owner = account.owner.clone();
        let generation = account.generation;
        let store = root.clone();
        let budget = limits.clone();
        let ids = reads
            .run(move || {
                let current = || current_account(&handle, generation);
                let matches = || {
                    scope_at(&owner, store.source_kind, Path::new(&store.path))
                        .is_ok_and(|scope| scope == store.source_scope_id)
                };
                if !matches() {
                    return Err("The session store changed.".into());
                }
                let ids = ProviderScan::new(store.clone())
                    .and_then(|scan| scan.opencode_inventory(&budget, &current));
                if !current() || !matches() {
                    return Err("The session store changed.".into());
                }
                Ok(ids)
            })
            .await
            .map_err(|_| CoverageGap::SourceAccess)?
            .map_err(|error| match error {
                Error::UnsupportedSource | Error::UnsupportedFormat => {
                    CoverageGap::UnsupportedSource
                }
                _ => CoverageGap::SourceAccess,
            })?;
        tracing::info!(event = "cloud_opencode_inventory", candidates = ids.len());
        if ids.len() > PAGE_SOURCES {
            let mut later = ids[PAGE_SOURCES..].to_vec();
            let visible = crate::cloud::session_sync::prioritize_visible(app, &mut later);
            later.truncate(visible.min(PAGE_SOURCES));
            if !later.is_empty() {
                super::reconcile::preview(app, queue, account, policy, saved, root, later).await?;
            }
        }
        opencode_inventory::publish(
            queue,
            &account.owner,
            scope,
            policy.revision,
            checkpoint.sequence,
            ids,
        )
        .await
        .map(Some)
    }

    /// Keep each healthy sibling moving. A gap prevents this pass from
    /// proving absence when a source is busy or cannot be read.
    async fn page(
        mut self,
        app: &AppHandle,
        queue: &Queue,
        account: &Access,
        saved: &SavedEditor,
        policy: &PolicySnapshot,
        inventory: &Inventory,
    ) -> Result<Option<Self>, CoverageGap> {
        let limits = Limits {
            discovery_sessions: PAGE_SOURCES,
            ..Limits::default()
        };
        let frozen = self
            .inventory_page(app, queue, account, policy, saved, &limits)
            .await?;
        let reads = &app.state::<Controller>().sync_work;
        let root = self.root;
        let mut scan = self.scan;
        let checkpoint = self.checkpoint;
        let mut gaps = if checkpoint.coverage.discovering {
            checkpoint.coverage.gaps.clone()
        } else {
            BTreeSet::new()
        };
        let worker_app = app.clone();
        let generation = account.generation;
        let owner = account.owner.clone();
        let scan_root = root.clone();
        let cursor = checkpoint.cursor.clone();
        let ignored = Arc::clone(&inventory.ignored);
        let page_limits = limits.clone();
        let result = reads
            .run(move || {
                let current = || current_account(&worker_app, generation);
                let check_store = || {
                    scope_at(&owner, scan_root.source_kind, Path::new(&scan_root.path))
                        .is_ok_and(|scope| scope == scan_root.source_scope_id)
                };
                if !current() || !check_store() {
                    return Err("The session store changed.".into());
                }
                let excluded =
                    |locator: &SourceLocator, _: &str| is_ignored(&locator.location, &ignored);
                let page = match frozen {
                    Some(batch) => scan.read_opencode_page(
                        &batch.ids,
                        batch.next,
                        &page_limits,
                        &current,
                        &excluded,
                    ),
                    None => scan.read_page(cursor.as_deref(), &page_limits, &current, &excluded),
                };
                if !current() || !check_store() {
                    return Err("The session store changed.".into());
                }
                Ok(page.map(|page| (scan, page)))
            })
            .await
            .map_err(|_| CoverageGap::SourceAccess)?;
        let (next_scan, page) = result.map_err(|error| {
            tracing::debug!(
                event = "cloud_source_scan_deferred",
                format = root.source_kind.upload_names().1,
                ?error,
                "Cloud session store check deferred"
            );
            match error {
                Error::UnsupportedSource | Error::UnsupportedFormat => {
                    CoverageGap::UnsupportedSource
                }
                _ => CoverageGap::SourceAccess,
            }
        })?;
        scan = next_scan;
        self.pages += 1;
        self.visited += page.visited;
        if page.partial {
            gaps.insert(if root.source_kind == SourceKind::OpenCodeSqliteV2 {
                CoverageGap::IncompleteEvidence
            } else {
                CoverageGap::SourceAccess
            });
        }
        let mut observations = Vec::with_capacity(page.sources.len());
        for source in page.sources {
            match observe(
                app,
                queue,
                account,
                saved,
                policy,
                (source, Path::new(&root.path)),
                limits.clone(),
            )
            .await
            {
                Ok(Some(observation)) => observations.push(observation),
                Ok(None) | Err(CoverageGap::SourceAccess) => {
                    self.skipped += 1;
                    gaps.insert(CoverageGap::IncompleteEvidence);
                }
                Err(gap) => {
                    self.skipped += 1;
                    gaps.insert(gap);
                }
            }
        }
        let observations =
            super::reconcile::finish_page(app, queue, account, policy, &limits, observations)
                .await?;
        let complete = page.complete;
        let page = SourcePage {
            owner: account.owner.clone(),
            revision: policy.revision,
            root: root.source_scope_id.clone(),
            expected_sequence: checkpoint.sequence,
            next_cursor: page.next_cursor,
            coverage: Coverage {
                discovering: !complete,
                gaps,
            },
            observations,
        };
        let result = queue
            .submit_source_page(page)
            .await
            .map_err(|_| CoverageGap::StorageUnavailable)?;
        if complete {
            if root.source_kind == SourceKind::OpenCodeSqliteV2 {
                opencode_inventory::retire(queue, root.source_scope_id.clone()).await?;
            }
            tracing::info!(
                event = "cloud_source_scan_finished",
                format = root.source_kind.upload_names().1,
                pages = self.pages,
                visited = self.visited,
                skipped = self.skipped,
                elapsed_ms = self.started.elapsed().as_millis() as u64
            );
            finish_store(&result.cursor.coverage)?;
            return Ok(None);
        }
        self.scan = scan;
        self.checkpoint = result.cursor;
        Ok(Some(self))
    }
}

/// A storage failure can skip an observation on an earlier page. Retry the
/// store from the start. Partial listings can include permanent gaps such as
/// duplicate session IDs, so leave those for reconciliation.
fn finish_store(coverage: &Coverage) -> Result<(), CoverageGap> {
    if coverage.gaps.contains(&CoverageGap::StorageUnavailable) {
        return Err(CoverageGap::StorageUnavailable);
    }
    Ok(())
}

fn current_account(app: &AppHandle, generation: u64) -> bool {
    app.state::<Controller>()
        .account_generation
        .load(Ordering::Acquire)
        == generation
}

/// Find the original store behind a saved locator. File locators contain the
/// transcript path, so identify their granted ancestor by its exact scope ID.
/// A path-only scope cannot prove continuity after an upgrade.
pub(super) fn matching_store(owner: &PolicyOwner, locator: &SourceLocator) -> Option<PathBuf> {
    if !locator.source_scope_id.starts_with("source-v2-")
        && !locator.source_scope_id.starts_with("source-v3-")
    {
        return None;
    }
    let kind = SourceKind::from(locator.format);
    let matches = |path| {
        store_keys(owner, kind, path).is_ok_and(|keys| keys.matches(&locator.source_scope_id))
    };
    if kind == SourceKind::CursorCliAgentJsonl
        && locator
            .location
            .extension()
            .is_some_and(|ext| ext == "jsonl")
    {
        let directory = locator.location.parent()?;
        if !directory.ends_with("subagents") {
            return None;
        }
        let root = directory.parent()?.parent()?;
        return matches(root).then(|| root.to_owned());
    }
    if kind.is_codex_or_pi() {
        locator
            .location
            .ancestors()
            .skip(1)
            .take(64)
            .find(|path| matches(path))
            .map(Path::to_owned)
    } else {
        matches(&locator.location).then(|| locator.location.clone())
    }
}

/// Check the actual candidate binding against the originally approved store.
/// A temporary replacement cannot pass just because the original path is
/// visible again when discovery or reopen finishes.
pub(super) fn matches_open_store(
    owner: &PolicyOwner,
    locator: &SourceLocator,
    candidate: &Candidate,
) -> bool {
    let Some(root) = matching_store(owner, locator) else {
        return false;
    };
    let kind = SourceKind::from(locator.format);
    store_keys(owner, kind, &root).is_ok_and(|keys| {
        keys.matches(&locator.source_scope_id)
            && candidate
                .store_identities(&root)
                .is_ok_and(|ids| ids == keys.opened)
    })
}

/// Read only a title companion allowed by the current account and local policy.
/// Run after the candidate's exact store has been checked. Resolve the Codex
/// home proof just before admission so discovery can recheck the scan policy.
pub(super) fn observe_title<'a>(
    app: &AppHandle,
    owner: &PolicyOwner,
    locator: &SourceLocator,
    candidate: &Candidate,
    codex_title_home: impl FnOnce() -> Option<&'a CodexTitleHome>,
    limits: &Limits,
    current: &dyn Fn() -> bool,
) -> Option<antiburn_cloud_capture::MetadataSection> {
    if !antiburn_cloud_capture::title::supports(locator.format) || !current() {
        return None;
    }
    let store = app.state::<Store>();
    let local = store.repository_policy_snapshot().ok()?;
    let allowed = |path: &Path| {
        current()
            && !is_ignored(path, &local.ignored_paths)
            && antiburn_local::discovery::source_path_access(path).is_allowed()
    };
    let root = matching_store(owner, locator)?;
    if !allowed(&root) || !allowed(&locator.location) {
        return None;
    }
    let home = codex_title_home();
    #[cfg(target_os = "macos")]
    let live_home = home.and_then(|proof| {
        let sessions = *candidate.store_identities(&root).ok()?.first()?;
        Some(live_title_home(
            proof,
            sessions.0,
            super::legacy_spool_device(),
        ))
    });
    #[cfg(target_os = "macos")]
    let home = live_home.as_ref();
    let section = candidate.observe_title(
        &root,
        home,
        limits,
        &allowed,
        env!("CARGO_PKG_VERSION"),
        u64::try_from(super::observe::unix_millis()).ok()?,
    )?;
    (current()
        && store.repository_policy_snapshot().ok()?.generation == local.generation
        && matches_open_store(owner, locator, candidate))
    .then_some(section)
}

#[cfg(target_os = "macos")]
fn saved_title_home(
    home: CodexTitleHome,
    sessions_device: u64,
    binding: Option<(u64, u64)>,
) -> CodexTitleHome {
    match binding {
        Some((saved, current)) if sessions_device == current => home.map_device(current, saved),
        _ => home,
    }
}

#[cfg(target_os = "macos")]
fn live_title_home(
    home: &CodexTitleHome,
    sessions_device: u64,
    binding: Option<(u64, u64)>,
) -> CodexTitleHome {
    match binding {
        Some((saved, current)) if sessions_device == current => {
            home.clone().map_device(saved, current)
        }
        _ => home.clone(),
    }
}

pub(super) fn scope_at(
    owner: &PolicyOwner,
    kind: SourceKind,
    path: &Path,
) -> Result<String, Error> {
    scope_with_identities(owner, kind, path).map(|(scope, _)| scope)
}

type StoreFileIds = Vec<(u64, u64)>;

fn scope_with_identities(
    owner: &PolicyOwner,
    kind: SourceKind,
    path: &Path,
) -> Result<(String, StoreFileIds), Error> {
    let keys = store_keys(owner, kind, path)?;
    Ok((
        super::store_migration::resolve(keys.stable.unwrap_or(keys.legacy))?,
        keys.opened,
    ))
}

struct StoreKeys {
    stable: Option<String>,
    legacy: String,
    opened: StoreFileIds,
}

impl StoreKeys {
    fn matches(&self, expected: &str) -> bool {
        super::store_migration::matches(self.stable.as_deref(), &self.legacy, expected)
    }
}

/// Read replacement evidence for each store component, including mounted directories.
fn store_keys(owner: &PolicyOwner, kind: SourceKind, path: &Path) -> Result<StoreKeys, Error> {
    #[cfg(unix)]
    fn identity(path: &Path, directory: bool) -> Result<(u64, u64, std::time::SystemTime), Error> {
        use std::os::unix::fs::MetadataExt;
        if !antiburn_local::discovery::source_path_access(path).is_allowed()
            || path.ancestors().skip(1).any(|parent| {
                !parent
                    .symlink_metadata()
                    .is_ok_and(|metadata| metadata.is_dir())
            })
        {
            return Err(Error::InvalidSource);
        }
        let metadata = path.symlink_metadata()?;
        if (directory && !metadata.is_dir())
            || (!directory && (!metadata.is_file() || metadata.nlink() != 1))
        {
            return Err(Error::InvalidSource);
        }
        // Birth time rejects inode reuse without changing on normal store writes.
        Ok((metadata.dev(), metadata.ino(), metadata.created()?))
    }

    #[cfg(windows)]
    fn identity(path: &Path, directory: bool) -> Result<(u64, u64, std::time::SystemTime), Error> {
        use antiburn_cloud_capture::windows::{open_source, queue_file_identity};

        if !antiburn_local::discovery::source_path_access(path).is_allowed() {
            return Err(Error::InvalidSource);
        }
        let file = open_source(path, directory)?;
        let (first, second) = queue_file_identity(&file)?;
        Ok((first, second, file.metadata()?.created()?))
    }

    let mut paths = vec![(path.to_path_buf(), kind != SourceKind::OpenCodeSqliteV2)];
    match kind {
        SourceKind::CursorIdeComposer => {
            let user = path
                .parent()
                .and_then(Path::parent)
                .ok_or(Error::InvalidSource)?;
            paths.push((path.join("state.vscdb"), false));
            paths.push((user.join("globalStorage/state.vscdb"), false));
        }
        SourceKind::CursorCliAgentJsonl => {
            let cursor = path.ancestors().nth(3).ok_or(Error::InvalidSource)?;
            paths.push((cursor.join("chats"), true));
        }
        _ => {}
    }
    #[cfg(target_os = "macos")]
    let binding = super::legacy_spool_device();
    #[cfg(not(target_os = "macos"))]
    let binding = None;
    let mut identities = Vec::new();
    let mut evidence = Vec::new();
    for (component, directory) in paths {
        let id = identity(&component, directory)?;
        let volume = super::store_identity::volume_key(&component);
        if identity(&component, directory)? != id {
            return Err(Error::InvalidSource);
        }
        evidence.push((volume, id.1, id.2));
        identities.push(id);
    }
    let stable = evidence
        .iter()
        .all(|id| id.0.is_some())
        .then(|| stable_scope(owner, kind, path, &evidence))
        .transpose()?;
    let (legacy, opened) = store_scope(owner, kind, path, identities, binding)?;
    Ok(StoreKeys {
        stable,
        legacy,
        opened,
    })
}

fn stable_scope(
    owner: &PolicyOwner,
    kind: SourceKind,
    path: &Path,
    evidence: &[(Option<String>, u64, std::time::SystemTime)],
) -> Result<String, Error> {
    let input =
        serde_json::to_vec(&(owner, kind, path, evidence)).map_err(|_| Error::InvalidIdentity)?;
    Ok(format!(
        "source-v3-{}",
        URL_SAFE_NO_PAD.encode(Sha256::digest(input))
    ))
}

/// Use the original spool device only when every component shares its
/// volume. Keep the live identities for comparison with the open handles.
fn store_scope(
    owner: &PolicyOwner,
    kind: SourceKind,
    path: &Path,
    mut identities: Vec<(u64, u64, std::time::SystemTime)>,
    binding: Option<(u64, u64)>,
) -> Result<(String, StoreFileIds), Error> {
    let opened = identities.iter().map(|&(dev, ino, _)| (dev, ino)).collect();
    let mut digest = Sha256::new();
    if let Some((saved, current)) = binding {
        if identities.iter().all(|id| id.0 == current) {
            for id in &mut identities {
                id.0 = saved;
            }
        } else if identities.iter().all(|id| id.0 == saved) {
            // macOS can assign the old number to a different volume.
            digest.update(b"other-volume:");
        }
    }
    let input = serde_json::to_vec(&(owner, kind, path, &identities))
        .map_err(|_| Error::InvalidIdentity)?;
    digest.update(input);
    let scope = format!("source-v2-{}", URL_SAFE_NO_PAD.encode(digest.finalize()));
    Ok((scope, opened))
}

#[cfg(test)]
#[path = "tests/source_scan_integration_tests.rs"]
mod tests;
