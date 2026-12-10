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
use tokio::sync::watch;

const TURN_DELAY: Duration = Duration::from_secs(30);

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
        loop {
            let _ = run(&app, host, &config).await;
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

async fn run(app: &AppHandle, host: &Host, config: &Config) -> anyhow::Result<()> {
    let queue = host.queue().await.map_err(anyhow::Error::msg)?;
    let service = Service {
        issuer: config.issuer.clone(),
        resource: config.resource.clone(),
    };
    let authority = Arc::new(DesktopAuthority(app.clone()));
    let transport = HttpTransportFactory::new(service, authority)
        .map_err(|_| anyhow::anyhow!("Could not configure the Cloud transport."))?;
    let runtime = Runtime::open(
        queue.clone(),
        host.directory.join("cloud-folder-sync-v1"),
        Limits::default(),
        providers(),
        transport,
    )
    .await?;
    host.ready.store(true, Ordering::Release);
    let _ = app.emit(super::EVENT_CHANGED, ());
    super::status::notify(app);
    let (_stop, stop) = watch::channel(false);
    let mut changes = queue.subscribe_changes();
    tokio::select! {
        result = runtime.run(stop) => Ok(result?),
        () = discovery_loop(app, host, queue) => Ok(()),
        () = async {
            while changes.changed().await.is_ok() {
                super::status::notify(app);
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
    loop {
        if let Ok(Some(account)) = connected_account(app).await {
            let _ = scan(app, queue, &account).await;
        }
        tokio::select! {
            _ = host.wake.notified() => {},
            _ = tokio::time::sleep(TURN_DELAY) => {},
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
            if engine.session().is_none() && engine.refresh(super::super::now(), current).is_err() {
                return Ok(None);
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

async fn scan(app: &AppHandle, queue: &Queue, account: &Access) -> Result<(), String> {
    let owner = account.owner.clone();
    let (policy, saved, paused) = queue
        .read(move |tx| {
            Ok::<_, anyhow::Error>((
                PolicyStore::load(tx, &owner)?,
                read_saved(tx, &owner)?,
                Queue::paused_in(tx, &owner)?,
            ))
        })
        .await
        .map_err(|_| "Could not read saved folder choices.")?;
    if paused || policy.approvals.is_empty() {
        return Ok(());
    }
    let host = &app.state::<Controller>().folder_sync;
    let request = super::status::start(host, app, account, saved.revision);
    let result = scan_approved(app, queue, account, &policy, &saved).await;
    super::status::finish(
        host,
        app,
        queue,
        account,
        saved.revision,
        request,
        result.is_ok(),
    )
    .await;
    result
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
