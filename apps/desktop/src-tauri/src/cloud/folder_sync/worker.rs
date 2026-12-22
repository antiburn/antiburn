//! Start the single folder sync worker independently of all windows.

use super::{
    Access, Availability, Binding, CAPTURE_SUPPORTED, Host, authority::DesktopAuthority,
    read_saved, source_scan,
};
use crate::cloud::{Controller, auth::Config, file_sources::check_codex_header};
use antiburn_cloud_capture::{BuiltinProvider, CaptureSourceKind, Limits};
use antiburn_cloud_sync::{
    policy::{Coverage, CoverageGap, FolderDecision, PolicyOwner, PolicySnapshot, PolicyStore},
    queue::{Queue, Service},
    runtime::{Providers, Runtime},
    transport::HttpTransportFactory,
};
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{sync::watch, time::Instant};

const TURN_DELAY: Duration = Duration::from_secs(30);
const RECONCILE_DELAY: Duration = Duration::from_secs(5 * 60);

/// Auth checks never extend the deadline. A retry revisits unfinished
/// stores only. Local changes and manual requests start a new pass.
struct IdleDiscovery {
    generation: u64,
    access_revision: u64,
    finished_at: Instant,
    delay: Duration,
}

impl IdleDiscovery {
    fn can_wait(&self, generation: u64, access_revision: u64, now: Instant) -> bool {
        self.generation == generation
            && self.access_revision == access_revision
            && now < self.finished_at + self.delay
    }
}

/// Return true to force discovery. Coalesce productive local scans at the
/// normal worker rate. Manual requests and approval changes bypass this limit.
async fn wait_for_discovery(host: &Host, idle: Option<&IdleDiscovery>) -> bool {
    let next = Instant::now() + TURN_DELAY;
    let deadline = idle.map_or(next, |last| next.min(last.finished_at + last.delay));
    tokio::select! {
        // A change and the first retry can become ready on the same tick.
        // Include active edits in that pass before starting a retry alone.
        biased;
        _ = host.wake.notified() => true,
        _ = async {
            if let Some(last) = idle {
                tokio::time::sleep_until(last.finished_at + TURN_DELAY).await;
            }
            host.sources_changed.notified().await;
        }, if idle.is_some() => true,
        _ = host.access_changed.notified() => false,
        _ = tokio::time::sleep_until(deadline) => false,
    }
}

/// Desktop exposes the editor on every Cloud build. Platforms that cannot
/// export safely report that state through the editor instead of another worker.
pub(in crate::cloud) fn start(app: AppHandle, config: Option<Config>) {
    if !CAPTURE_SUPPORTED {
        return;
    }
    let Some(config) = config else {
        return;
    };
    tauri::async_runtime::spawn(async move {
        let controller = app.state::<Controller>();
        let host = &controller.folder_sync;
        let mut failures = 0u64;
        loop {
            if let Err(error) = run(&app, host, &config, &mut failures).await {
                failures = failures.saturating_add(1);
                if failures.is_power_of_two() {
                    tracing::warn!(event = "cloud_sync_worker_stopped", stage = error, failures);
                }
            }
            host.ready.store(false, Ordering::Release);
            let _ = app.emit(super::EVENT_CHANGED, ());
            super::status::reset(host, &app);
            tokio::select! {
                _ = host.wake.notified() => {},
                _ = tokio::time::sleep(TURN_DELAY) => {},
            }
        }
    });
}

async fn run(
    app: &AppHandle,
    host: &Host,
    config: &Config,
    failures: &mut u64,
) -> Result<(), &'static str> {
    let queue = host.queue().await.map_err(|_| "queue_open")?;
    let service = Service {
        issuer: config.issuer.clone(),
        resource: config.resource.clone(),
    };
    let authority = Arc::new(DesktopAuthority::new(app.clone()));
    let transport =
        HttpTransportFactory::new(service, authority).map_err(|_| "transport_config")?;
    let spool = host.directory.join("cloud-folder-sync-v1");
    #[cfg(target_os = "macos")]
    if let Some(devices) = queue
        .spool_devices(spool.clone())
        .await
        .map_err(|_| "spool_binding")?
    {
        super::SPOOL_DEVICES.get_or_init(|| devices);
    }
    let runtime = Runtime::open(
        queue.clone(),
        spool,
        Limits::default(),
        providers(),
        transport,
    )
    .await
    .map_err(|_| "runtime_open")?
    .with_observer(Arc::new(super::status::ObserveSync(app.clone())));
    if *failures != 0 {
        tracing::info!(event = "cloud_sync_worker_recovered", failures = *failures);
        *failures = 0;
    }
    host.ready.store(true, Ordering::Release);
    let _ = app.emit(super::EVENT_CHANGED, ());
    super::status::notify(app);
    let (_stop, stop) = watch::channel(false);
    let mut changes = queue.subscribe_changes();
    let status_queue = queue.clone();
    tokio::select! {
        result = runtime.run(stop) => result.map_err(|_| "runtime"),
        () = discovery_loop(app, host, queue) => Ok(()),
        () = async {
            loop {
                tokio::select! {
                    result = changes.changed() => {
                        if result.is_err() {
                            break;
                        }
                        super::status::notify(app);
                    }
                    _ = host.status_wake.notified() => {}
                }
                super::status::publish_completions(app, &status_queue).await;
            }
        } => Ok(()),
    }
}

pub(super) fn providers() -> Providers {
    use CaptureSourceKind::*;
    [
        ClaudeJsonl,
        CodexJsonl,
        PiJsonl,
        OpenCodeSqliteV2,
        CursorIdeComposer,
        CursorCliAgentJsonl,
    ]
    .into_iter()
    .map(|format| {
        let policy = (format == CodexJsonl)
            .then_some(check_codex_header as antiburn_cloud_capture::CodexHeaderPolicy);
        (
            format,
            Arc::new(BuiltinProvider::new(format, policy))
                as Arc<dyn antiburn_cloud_capture::CaptureProvider>,
        )
    })
    .collect()
}

/// A failing store must not extend the reconciliation deadline for healthy ones.
#[derive(Default)]
struct DiscoverySchedule {
    complete: BTreeSet<String>,
    reconcile: Option<Instant>,
    retries: u32,
}

impl DiscoverySchedule {
    fn after_pass(&mut self, finished: bool, now: Instant) -> Duration {
        let deadline = *self.reconcile.get_or_insert(now + RECONCILE_DELAY);
        let remaining = deadline.saturating_duration_since(now);
        let delay = TURN_DELAY * (1 << self.retries.min(4));
        if finished || delay >= remaining {
            *self = Self::default();
            return remaining;
        }
        self.retries += 1;
        delay
    }
}

async fn discovery_loop(app: &AppHandle, host: &Host, queue: &Queue) {
    let mut idle: Option<IdleDiscovery> = None;
    let mut schedule = DiscoverySchedule::default();
    loop {
        let pending = super::status::pending(host);
        match connected_account(app).await {
            Ok(Some(account))
                if idle.as_ref().is_some_and(|last| {
                    last.can_wait(account.generation, account.access_revision, Instant::now())
                }) => {}
            Ok(Some(account)) => {
                if idle.as_ref().is_none_or(|last| {
                    last.generation != account.generation
                        || last.access_revision != account.access_revision
                }) {
                    schedule = DiscoverySchedule::default();
                }
                let started = Instant::now();
                let result = scan(app, queue, &account, &mut schedule.complete, pending).await;
                let delay = schedule.after_pass(matches!(result, Ok(true)), Instant::now());
                tracing::debug!(
                    event = "cloud_discovery_finished",
                    success = result.is_ok(),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    next_seconds = delay.as_secs()
                );
                idle = Some(IdleDiscovery {
                    generation: account.generation,
                    access_revision: account.access_revision,
                    finished_at: Instant::now(),
                    delay,
                });
            }
            _ => {
                super::status::fail_pending(host, app, pending);
                idle = None;
            }
        }
        if wait_for_discovery(host, idle.as_ref()).await {
            idle = None;
        }
    }
}

async fn connected_account(app: &AppHandle) -> Result<Option<Access>, String> {
    let app = app.clone();
    let reads = app.state::<Controller>().reads.clone();
    reads
        .run(move || {
            let controller = app.state::<Controller>();
            let generation = controller.account_generation.load(Ordering::Acquire);
            let current = || controller.account_generation.load(Ordering::Acquire) == generation;
            let mut engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            if engine.generation != generation {
                return Ok(None);
            }
            if engine.needs_refresh() {
                let previous = engine.status;
                let _ = engine.refresh(super::super::now(), current);
                if previous != engine.status || engine.session().is_some() {
                    super::super::emit_snapshot(&app, super::super::snapshot(&app, &engine));
                }
            }
            Ok(engine
                .session()
                .filter(|session| {
                    current() && session.allows(crate::cloud::auth::DeviceAction::CaptureWrite)
                })
                .map(|session| Access {
                    owner: PolicyOwner {
                        issuer: session.iss.clone(),
                        resource: session.resource.clone(),
                        account_id: session.user.id.clone(),
                    },
                    generation,
                    access_revision: engine.access_revision(),
                    grant: Binding {
                        account_id: session.user.id.clone(),
                        destination_id: session.workspace.id.clone(),
                        grant_id: session.grant_id.clone(),
                        grant_expires_at: session.expires_at,
                    },
                    availability: Availability::Ready,
                    workspaces: Vec::new(),
                }))
        })
        .await
}

async fn scan(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    complete: &mut BTreeSet<String>,
    pending: Option<(super::status::Scope, u64)>,
) -> Result<bool, String> {
    let owner = account.owner.clone();
    let handle = app.clone();
    let access = account.clone();
    let host = &app.state::<Controller>().folder_sync;
    let admitted = queue
        .read(move |tx| {
            if Queue::paused_in(tx, &owner)? || !PolicyStore::has_approvals(tx, &owner)? {
                return Ok(None);
            }
            let policy = PolicyStore::load_choices(tx, &owner)?;
            let controller = handle.state::<Controller>();
            if controller.account_generation.load(Ordering::Acquire) != access.generation {
                return Ok(None);
            }
            let saved = read_saved(tx, &owner)?;
            let service = Service {
                issuer: owner.issuer.clone(),
                resource: owner.resource.clone(),
            };
            let no_owed_work = Queue::outstanding_in(tx, &service, &owner.account_id)?.uploads == 0;
            let request = super::status::start(
                &controller.folder_sync,
                &handle,
                &access,
                saved.revision,
                no_owed_work,
            );
            Ok::<_, anyhow::Error>(Some((policy, saved, request)))
        })
        .await
        .map_err(|_| {
            super::status::fail_pending(host, app, pending.clone());
            "Could not read saved folder choices."
        })?;
    let Some((policy, saved, request)) = admitted else {
        super::status::fail_pending(host, app, pending);
        return Ok(false);
    };
    if request.is_some() {
        complete.clear();
    }
    let result = scan_approved(app, queue, account, policy, &saved, complete).await;
    let idle = super::status::finish(
        host,
        app,
        queue,
        account,
        saved.revision,
        request,
        result.is_ok(),
    )
    .await;
    result.map(|enumerated| enumerated && idle)
}

async fn scan_approved(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    mut policy: PolicySnapshot,
    saved: &super::SavedEditor,
    complete: &mut BTreeSet<String>,
) -> Result<bool, String> {
    let reads = &app.state::<Controller>().sync_work;
    let mut coverage = Coverage {
        discovering: true,
        gaps: BTreeSet::new(),
    };
    queue
        .set_inventory_coverage(&account.owner, policy.revision, coverage.clone())
        .await
        .map_err(|_| "Could not start Cloud discovery.")?;
    let staged_complete =
        source_scan::resume_staged_pages(app, queue, account, policy.revision).await;
    let inventory = source_scan::inventory(app, account, reads).await;
    match inventory {
        Ok(mut inventory) => {
            if staged_complete {
                match attach_projects(app, queue, account, &policy, saved, &mut inventory).await {
                    Ok(Some(updated)) => {
                        policy = updated;
                        queue
                            .set_inventory_coverage(
                                &account.owner,
                                policy.revision,
                                coverage.clone(),
                            )
                            .await
                            .map_err(|_| "Could not resume Cloud discovery.")?;
                    }
                    Ok(None) => {}
                    Err(gap) => {
                        inventory.coverage.gaps.insert(gap);
                    }
                }
            }
            complete.extend(
                queue
                    .finished_inventory_roots(&account.owner, policy.revision)
                    .await
                    .map_err(|_| "Could not resume Cloud discovery.")?,
            );
            coverage = source_scan::scan_roots(
                app,
                queue,
                account,
                saved,
                &mut policy,
                &inventory,
                complete,
            )
            .await?;
        }
        Err(_) => {
            coverage.discovering = false;
            coverage.gaps.insert(CoverageGap::SourceAccess);
        }
    }
    if !staged_complete {
        coverage.gaps.insert(CoverageGap::StorageUnavailable);
    }
    let enumerated = enumeration_finished(&coverage);
    queue
        .set_inventory_coverage(&account.owner, policy.revision, coverage)
        .await
        .map_err(|_| "Could not save Cloud discovery status.")?;
    Ok(enumerated)
}

/// Only existing approvals can acquire a newly verified project store.
pub(super) fn pending_projects(
    policy: &PolicySnapshot,
    projects: &BTreeSet<String>,
) -> (BTreeSet<String>, BTreeMap<String, super::Workspace>) {
    let mut scopes = BTreeSet::new();
    let mut pending = BTreeMap::new();
    for choice in policy.choices.values() {
        if let FolderDecision::Approved {
            workspace,
            source_scopes,
            ..
        } = &choice.decision
            && !projects.is_subset(source_scopes)
        {
            scopes.extend(projects.difference(source_scopes).cloned());
            pending.insert(choice.id.clone(), workspace.clone());
        }
    }
    (scopes, pending)
}

/// Keep each home paired with the folders that proved continuity there.
pub(super) struct ProjectGroup {
    pub(super) home: String,
    pub(super) scopes: Vec<String>,
    pub(super) folders: BTreeSet<String>,
}

pub(super) fn eligible_projects(
    policy: &PolicySnapshot,
    inventory: &mut source_scan::Inventory,
    scopes: BTreeSet<String>,
) -> Result<Vec<ProjectGroup>, CoverageGap> {
    let mut homes = inventory.approved_project_homes(policy)?;
    let mut groups = Vec::new();
    for (home, scopes) in inventory.projects_by_home(scopes)? {
        if let Some(folders) = homes.remove(&home) {
            groups.push(ProjectGroup {
                home,
                scopes,
                folders,
            });
        } else {
            inventory.coverage.gaps.insert(CoverageGap::SourceAccess);
        }
    }
    Ok(groups)
}

/// Reuse only reviewed folder rules. Claude creates a store per project.
/// A new database or provider home still needs explicit approval.
async fn attach_projects(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    policy: &PolicySnapshot,
    saved: &super::SavedEditor,
    inventory: &mut source_scan::Inventory,
) -> Result<Option<PolicySnapshot>, CoverageGap> {
    use super::super::folder_catalog::FolderAccess;
    let (scopes, pending) = pending_projects(policy, &inventory.projects);
    if pending.is_empty() {
        return Ok(None);
    }
    let groups = eligible_projects(policy, inventory, scopes)?;
    if groups.is_empty() {
        return Ok(None);
    }
    let host = &app.state::<Controller>().folder_sync;
    let roots = host.roots(app).await;
    let mut folders = BTreeMap::new();
    for (id, workspace) in pending {
        let Some(folder) = saved.folders.get(&id) else {
            return Err(CoverageGap::StorageUnavailable);
        };
        let checked = super::inspect_saved_folder(&folder.path, roots).await;
        if checked.access != FolderAccess::Ready
            || !antiburn_cloud_sync::policy::route_paths_equal(&checked.path, &folder.path)
        {
            inventory.coverage.gaps.insert(CoverageGap::SourceAccess);
            continue;
        }
        folders.insert(id, workspace);
    }
    if folders.is_empty() {
        return Ok(None);
    }
    let access = super::access(app, account.grant.clone(), super::AccessCheck::Save)
        .await
        .map_err(|_| CoverageGap::WorkspaceAccess)?;
    if !account.same_grant(&access)
        || access.availability != Availability::Ready
        || access.workspaces.is_empty()
    {
        return Err(CoverageGap::WorkspaceAccess);
    }
    folders.retain(|_, workspace| {
        let allowed = workspace.owner == access.owner && !access.has_destination_gap([&*workspace]);
        if !allowed {
            inventory.coverage.gaps.insert(CoverageGap::WorkspaceAccess);
        }
        allowed
    });
    if folders.is_empty() {
        return Ok(None);
    }
    let mut revision = policy.revision;
    let mut updated = None;
    let mut started = Instant::now();
    for group in groups {
        let mut allowed = folders.clone();
        allowed.retain(|id, _| group.folders.contains(id));
        if allowed.len() != folders.len() {
            inventory.coverage.gaps.insert(CoverageGap::SourceAccess);
        }
        if allowed.is_empty() {
            continue;
        }
        for page in group.scopes.chunks(super::sources::ROOT_PAGE_SIZE) {
            source_scan::pace_discovery(&mut started).await;
            let roots: Vec<_> = page
                .iter()
                .map(|scope| inventory.roots[scope].clone())
                .collect();
            let owner = account.owner.clone();
            let expected = group.home.clone();
            let verified = app
                .state::<Controller>()
                .sync_work
                .run(move || {
                    let parent = std::path::Path::new(&roots[0].path).parent();
                    if parent.and_then(|path| source_scan::project_home(&owner, path))
                        != Some(expected)
                    {
                        return Err("The Claude projects directory changed.".into());
                    }
                    Ok(roots
                        .into_iter()
                        .filter_map(|root| {
                            let live = source_scan::scope_at(
                                &owner,
                                root.source_kind,
                                std::path::Path::new(&root.path),
                            )
                            .ok()?;
                            (live == root.source_scope_id).then_some(live)
                        })
                        .collect::<BTreeSet<_>>())
                })
                .await
                .map_err(|_| CoverageGap::SourceAccess)?;
            if verified.len() != page.len() {
                inventory.coverage.gaps.insert(CoverageGap::SourceAccess);
            }
            if verified.is_empty() {
                continue;
            }
            let next = attach_page(
                app,
                queue,
                access.clone(),
                (revision, saved.revision, inventory.local_generation),
                allowed.clone(),
                verified,
            )
            .await?;
            revision = next.revision;
            updated = Some(next);
        }
    }
    Ok(updated)
}

/// Keep account admission until SQLite commits. No network or filesystem
/// check runs while the queue writer holds the transaction.
async fn attach_page(
    app: &AppHandle,
    queue: &Queue,
    access: Access,
    (revision, editor, local): (i64, i64, u64),
    folders: BTreeMap<String, super::Workspace>,
    scopes: BTreeSet<String>,
) -> Result<PolicySnapshot, CoverageGap> {
    let app = app.clone();
    let (updated, _admission) = queue
        .write(move |tx| {
            let controller = app.state::<Controller>();
            let engine = controller
                .engine
                .try_lock()
                .map_err(|_| anyhow::anyhow!("Account busy"))?;
            let admission = controller
                .account_admission
                .clone()
                .try_lock_owned()
                .map_err(|_| anyhow::anyhow!("Account busy"))?;
            anyhow::ensure!(
                controller.account_generation.load(Ordering::Acquire) == access.generation
                    && access.grant.grant_expires_at > super::observe::unix_millis() / 1000
                    && access.verify_check(&engine, || {}).is_ok()
                    && controller
                        .folder_sync
                        .editor_access()
                        .cached(&access)
                        .is_some_and(|current| current.availability == Availability::Ready
                            && !current.workspaces.is_empty()
                            && !current.has_destination_gap(folders.values()))
            );
            drop(engine);
            anyhow::ensure!(
                crate::store::read_repository_policy_generation(tx)? == local
                    && read_saved(tx, &access.owner)?.revision == editor
            );
            let updated =
                Queue::extend_folder_scopes_in(tx, &access.owner, revision, &folders, &scopes)?;
            Ok::<_, anyhow::Error>((updated, admission))
        })
        .await
        .map_err(|_| CoverageGap::StorageUnavailable)?;
    Ok(updated)
}

/// Finished stores with partial evidence can wait for reconciliation.
fn enumeration_finished(coverage: &Coverage) -> bool {
    !coverage.discovering && !coverage.gaps.contains(&CoverageGap::StorageUnavailable)
}

#[cfg(test)]
#[path = "tests/worker_tests.rs"]
mod tests;
