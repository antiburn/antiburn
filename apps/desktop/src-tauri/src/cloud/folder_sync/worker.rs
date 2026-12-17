//! Start the single folder sync worker independently of all windows.

use super::{
    Access, Availability, Binding, CAPTURE_SUPPORTED, Host, authority::DesktopAuthority,
    read_saved, source_scan,
};
use crate::cloud::{Controller, auth::Config, file_sources::check_codex_header};
use antiburn_cloud_capture::{BuiltinProvider, CaptureSourceKind, Limits};
use antiburn_cloud_sync::{
    policy::{Coverage, CoverageGap, PolicyOwner, PolicyStore},
    queue::{Queue, Service},
    runtime::{Providers, Runtime},
    transport::HttpTransportFactory,
};
use std::{
    collections::BTreeSet,
    sync::{Arc, atomic::Ordering},
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};
use tokio::{sync::watch, time::Instant};

const TURN_DELAY: Duration = Duration::from_secs(30);
const RECONCILE_DELAY: Duration = Duration::from_secs(5 * 60);

/// Local scans can miss companion files and stores outside the local index.
/// Only a complete pass can set this deadline. Auth checks never extend it.
struct IdleDiscovery {
    generation: u64,
    access_revision: u64,
    finished_at: Instant,
}

impl IdleDiscovery {
    fn can_wait(&self, generation: u64, access_revision: u64, now: Instant) -> bool {
        self.generation == generation
            && self.access_revision == access_revision
            && now < self.finished_at + RECONCILE_DELAY
    }
}

/// Return true to force discovery. Coalesce productive local scans at the
/// normal worker rate. Manual requests and approval changes bypass this limit.
async fn wait_for_discovery(host: &Host, idle: Option<&IdleDiscovery>) -> bool {
    let next = Instant::now() + TURN_DELAY;
    let deadline = idle.map_or(next, |last| next.min(last.finished_at + RECONCILE_DELAY));
    tokio::select! {
        _ = host.wake.notified() => true,
        _ = host.access_changed.notified() => false,
        _ = async {
            if let Some(last) = idle {
                tokio::time::sleep_until(last.finished_at + TURN_DELAY).await;
            }
            host.sources_changed.notified().await;
        }, if idle.is_some() => true,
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
    let authority = Arc::new(DesktopAuthority(app.clone()));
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

async fn discovery_loop(app: &AppHandle, host: &Host, queue: &Queue) {
    let mut idle: Option<IdleDiscovery> = None;
    loop {
        match connected_account(app).await {
            Ok(Some(account))
                if idle.as_ref().is_some_and(|last| {
                    last.can_wait(account.generation, account.access_revision, Instant::now())
                }) => {}
            Ok(Some(account)) => {
                idle = match scan(app, queue, &account).await {
                    Ok(true) => Some(IdleDiscovery {
                        generation: account.generation,
                        access_revision: account.access_revision,
                        finished_at: Instant::now(),
                    }),
                    _ => None,
                };
            }
            _ => idle = None,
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

async fn scan(app: &AppHandle, queue: &Queue, account: &Access) -> Result<bool, String> {
    let owner = account.owner.clone();
    let handle = app.clone();
    let access = account.clone();
    let admitted = queue
        .read(move |tx| {
            let policy = PolicyStore::load(tx, &owner)?;
            if Queue::paused_in(tx, &owner)? || policy.approvals.is_empty() {
                return Ok(None);
            }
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
        .map_err(|_| "Could not read saved folder choices.")?;
    let Some((policy, saved, request)) = admitted else {
        return Ok(false);
    };
    let host = &app.state::<Controller>().folder_sync;
    let result = scan_approved(app, queue, account, &policy, &saved).await;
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
    result.map(|()| idle)
}

async fn scan_approved(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    policy: &antiburn_cloud_sync::policy::PolicySnapshot,
    saved: &super::SavedEditor,
) -> Result<(), String> {
    let reads = &app.state::<Controller>().sync_work;
    let scopes: BTreeSet<_> = policy
        .approvals
        .iter()
        .map(|approval| approval.source_scope.as_str())
        .collect();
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
        Ok(inventory) => {
            coverage =
                source_scan::scan_roots(app, queue, account, saved, policy, &inventory, scopes)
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
    queue
        .set_inventory_coverage(&account.owner, policy.revision, coverage)
        .await
        .map_err(|_| "Could not save Cloud discovery status.")?;
    Ok(())
}

#[cfg(test)]
#[path = "tests/worker_tests.rs"]
mod tests;
