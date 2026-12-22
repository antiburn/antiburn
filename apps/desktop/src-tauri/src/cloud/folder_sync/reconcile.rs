//! Restore Cloud acceptance before spending time on a full provider export.

use super::{
    Access,
    authority::{DesktopAuthority, lookup_generation},
    observe::{self, Pending},
};
use crate::cloud::{
    Controller,
    engine::SharedEngine,
    upload::lookup::{self, Failure, Item, Match, Status},
};
use crate::store::{Store, cloud_capture::SourceKind};
use antiburn_cloud_capture::Limits;
use antiburn_cloud_sync::{
    policy::{CoverageGap, ObservationFence, PolicySnapshot, Workspace},
    queue::{Delivery, LookupAcceptance, Queue, SourceObservation},
};
use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};
use tauri::{AppHandle, Manager};

/// A service delay applies to all pages for this destination.
#[derive(Default)]
pub(super) struct Delays(std::sync::Mutex<BTreeMap<Workspace, Instant>>);

impl Delays {
    fn ready(&self, workspace: &Workspace) -> bool {
        let Ok(mut deadlines) = self.0.lock() else {
            return false;
        };
        let now = Instant::now();
        deadlines.retain(|_, deadline| *deadline > now);
        !deadlines.contains_key(workspace)
    }

    fn defer(&self, workspace: &Workspace, delay: Option<Duration>) {
        if let Ok(mut deadlines) = self.0.lock()
            && let Some(at) = Instant::now().checked_add(delay.unwrap_or(Duration::from_secs(30)))
        {
            let deadline = deadlines.entry(workspace.clone()).or_insert(at);
            *deadline = (*deadline).max(at);
        }
    }
}

fn item(read: &SourceObservation) -> Option<Item> {
    let (agent, format) = SourceKind::from(read.locator.format).upload_names();
    Some(Item {
        source_id: read.source_id.clone(),
        agent: agent.into(),
        source_format: format.into(),
        native_session_id: read.locator.native_session_id.clone(),
        activity_sha256: read.lookup_digest()?,
        source_fingerprint: None,
    })
}

struct Page<'a> {
    app: &'a AppHandle,
    account: &'a Access,
    policy: &'a PolicySnapshot,
    queue: &'a Queue,
    limits: &'a Limits,
}

impl Page<'_> {
    async fn request(
        &self,
        workspace: &Workspace,
        selections: Vec<(Item, Delivery)>,
    ) -> Result<Vec<(Item, Match, Delivery)>, CoverageGap> {
        let app = self.app.clone();
        let controller = app.state::<Controller>();
        let delays = &controller.folder_sync.lookup_delays;
        if !delays.ready(workspace) || self.account.has_destination_gap([workspace]) {
            return Err(CoverageGap::WorkspaceAccess);
        }
        let generation = self.account.generation;
        let revision = self.policy.revision;
        let destination = workspace.clone();
        let handle = app.clone();
        let (result, rejected, approved) = controller
            .sync_work
            .run(move || {
                let mut rejected = Vec::new();
                let mut approved = Vec::new();
                let mut local = None;
                for (item, delivery) in selections {
                    if let Some(verified) = lookup_generation(&handle, &delivery)
                        && *local.get_or_insert(verified) == verified
                    {
                        approved.push((item, delivery));
                    } else {
                        rejected.push(item.source_id);
                    }
                }
                if approved.is_empty() {
                    return Ok((Ok(None), rejected, approved));
                }
                let items = approved
                    .iter()
                    .map(|(item, _)| item.clone())
                    .collect::<Vec<_>>();
                let current = || {
                    let store = handle.state::<Store>();
                    store.lock().transaction().is_ok_and(|tx| {
                        observe::codex_title_policy_is_current(&tx, &destination.owner, revision)
                            && crate::store::read_repository_policy_generation(&tx).ok() == local
                    })
                };
                let controller = handle.state::<Controller>();
                let account_current = || {
                    controller
                        .account_generation
                        .load(std::sync::atomic::Ordering::Acquire)
                        == generation
                };
                let mut engine = SharedEngine::new(&controller.engine, generation)
                    .with_session_sync_app(&handle)
                    .with_background_auth_notifications();
                let result = lookup::lookup(
                    &mut engine,
                    &destination,
                    &items,
                    &account_current,
                    &current,
                );
                Ok((result, rejected, approved))
            })
            .await
            .map_err(|_| CoverageGap::WorkspaceAccess)?;
        if let Err(Failure::Retry { retry_after }) = &result {
            delays.defer(workspace, *retry_after);
        }
        if !rejected.is_empty() {
            self.queue
                .defer_lookup(workspace, rejected, revision, Duration::from_secs(30))
                .await
                .map_err(|_| CoverageGap::StorageUnavailable)?;
        }
        match result {
            Ok(rows) => Ok(approved
                .into_iter()
                .zip(rows.unwrap_or_default())
                .map(|((item, delivery), row)| (item, row, delivery))
                .collect()),
            // One unsupported item can reject a whole batch. Keep normal
            // capture selection available without crediting any lookup.
            Err(Failure::InvalidBatch) => Ok(Vec::new()),
            Err(_) => Err(CoverageGap::WorkspaceAccess),
        }
    }

    async fn restore(&self, pending: &mut [Pending]) -> Result<(), CoverageGap> {
        let mut batches = BTreeMap::<Workspace, Vec<Item>>::new();
        let reads = pending
            .iter()
            .map(|source| &source.observation)
            .filter(|read| !read.verified_no_work)
            .collect::<Vec<_>>();
        let routes = self
            .queue
            .lookup_needed_page(self.policy, &reads)
            .await
            .map_err(|_| CoverageGap::StorageUnavailable)?;
        for (read, destinations) in reads.into_iter().zip(routes) {
            if destinations.is_empty() {
                continue;
            }
            let Some(item) = item(read) else { continue };
            for workspace in destinations {
                batches.entry(workspace).or_default().push(item.clone());
            }
        }
        for (workspace, items) in batches {
            self.destination(&workspace, items, pending).await?;
        }
        Ok(())
    }

    async fn destination(
        &self,
        workspace: &Workspace,
        mut items: Vec<Item>,
        pending: &mut [Pending],
    ) -> Result<(), CoverageGap> {
        for pass in 0..2 {
            let reads = items
                .iter()
                .map(|item| {
                    pending
                        .iter()
                        .find(|p| p.observation.source_id == item.source_id)
                        .map(|source| &source.observation)
                        .ok_or(CoverageGap::IncompleteEvidence)
                })
                .collect::<Result<Vec<_>, _>>()?;
            let deliveries = self
                .queue
                .lookup_delivery_page(self.policy, &reads, workspace)
                .await
                .map_err(|_| CoverageGap::StorageUnavailable)?;
            let selections = items
                .into_iter()
                .zip(deliveries)
                .filter_map(|(item, delivery)| Some((item, delivery?)))
                .collect::<Vec<_>>();
            if selections.is_empty() {
                break;
            }
            // Only this pass can fail. Earlier misses are ready for capture.
            let sources = selections
                .iter()
                .map(|(item, _)| item.source_id.clone())
                .collect();
            let results = match self.request(workspace, selections).await {
                Err(CoverageGap::WorkspaceAccess) => {
                    let delay = self
                        .app
                        .state::<Controller>()
                        .folder_sync
                        .lookup_delays
                        .0
                        .lock()
                        .map_err(|_| CoverageGap::StorageUnavailable)?
                        .get(workspace)
                        .map_or(Duration::from_secs(30), |at| {
                            at.saturating_duration_since(Instant::now())
                        });
                    return self
                        .queue
                        .defer_lookup(workspace, sources, self.policy.revision, delay)
                        .await
                        .map_err(|_| CoverageGap::StorageUnavailable);
                }
                result => result?,
            };
            let mut receipts = Vec::new();
            let mut verify = Vec::new();
            for (mut request, row, delivery) in results {
                match row.status {
                    Status::Accepted => receipts.push(LookupAcceptance {
                        workspace: workspace.clone(),
                        source_id: row.source_id,
                        activity_sha256: request.activity_sha256,
                        capture_id: row.capture_id.ok_or(CoverageGap::WorkspaceAccess)?,
                        source_fingerprint: row
                            .source_fingerprint
                            .ok_or(CoverageGap::WorkspaceAccess)?,
                    }),
                    Status::Unknown if pass == 0 => {
                        if let Some(source) = pending
                            .iter_mut()
                            .find(|p| p.observation.source_id == request.source_id)
                            && let Some((measurement, hash)) =
                                self.fingerprint(source, delivery).await
                        {
                            source.observation.source_version = measurement.version().to_owned();
                            source.measurement = Some(measurement);
                            request.source_fingerprint = Some(hash);
                            verify.push(request);
                        }
                    }
                    _ => {}
                }
            }
            if !receipts.is_empty() {
                self.queue
                    .restore_acceptances(self.policy.revision, receipts)
                    .await
                    .map_err(|_| CoverageGap::StorageUnavailable)?;
                crate::cloud::session_sync::notify(self.app);
            }
            if verify.is_empty() {
                break;
            }
            items = verify;
        }
        Ok(())
    }

    /// Older captures can have an exact fingerprint without an activity hint.
    /// Never approximate a missing metadata section as a positive match.
    async fn fingerprint(
        &self,
        pending: &mut Pending,
        delivery: Delivery,
    ) -> Option<(antiburn_cloud_capture::LookupMeasurement, String)> {
        let measured = pending.measurement.take();
        let read = pending.observation.clone();
        let candidate = pending.candidate.clone();
        let limits = self.limits.clone();
        let owner = self.account.owner.clone();
        let authority = DesktopAuthority::new(self.app.clone());
        self.app
            .state::<Controller>()
            .sync_work
            .run(move || {
                Ok((|| {
                    if !super::source_scan::matches_open_store(&owner, &read.locator, &candidate) {
                        return None;
                    }
                    let admitted = if delivery.approved_folders.is_empty() {
                        let routing = candidate.routing_evidence(&limits).ok()??;
                        if !read.matches_lookup_route(&delivery, &routing) {
                            return None;
                        }
                        candidate
                    } else {
                        let selection = antiburn_cloud_capture::ProjectSelection::new(
                            delivery.approved_folders.clone(),
                        )
                        .ok()?;
                        let (admitted, cwds) =
                            selection.admit_for_routing(&candidate, &limits).ok()??;
                        if Some(cwds) != read.recorded_cwds {
                            return None;
                        }
                        admitted
                    };
                    let version =
                        (!read.source_version.is_empty()).then_some(read.source_version.as_str());
                    let metadata = authority.lookup_metadata(&delivery, &admitted)?;
                    let title = metadata
                        .sections
                        .get(antiburn_cloud_capture::title::SECTION_KEY)
                        .and_then(|section| {
                            antiburn_cloud_capture::title::fingerprint(
                                section,
                                &read.locator.native_session_id,
                            )
                        });
                    if metadata.retry_checkout || title != read.title_fingerprint.as_deref() {
                        return None;
                    }
                    let measurement = match measured {
                        Some(saved) => saved,
                        None => {
                            let activity = read.evidence.activity.as_ref()?;
                            admitted
                                .measure_lookup_activity(
                                    &limits,
                                    version,
                                    &activity.id,
                                    activity.unix_millis,
                                )
                                .ok()?
                        }
                    };
                    if !delivery.matches_relationship(&measurement.relationship_proof().ok()?) {
                        return None;
                    }
                    let fingerprint = measurement.fingerprint(metadata.sections).ok()?;
                    Some((measurement, fingerprint))
                })())
            })
            .await
            .ok()
            .flatten()
    }
}

/// Check one visible page early. Do not advance a cursor or create deliveries.
/// The regular sweep still visits every ID in the original order.
pub(super) async fn preview(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    policy: &PolicySnapshot,
    saved: &super::SavedEditor,
    root: &crate::store::cloud_capture::RootScope,
    ids: Vec<String>,
) -> Result<(), CoverageGap> {
    use std::{path::Path, sync::atomic::Ordering};
    let handle = app.clone();
    let generation = account.generation;
    let scan_root = root.clone();
    let sources = app
        .state::<Controller>()
        .sync_work
        .run(move || {
            let current = || {
                handle
                    .state::<Controller>()
                    .account_generation
                    .load(Ordering::Acquire)
                    == generation
            };
            let scan = super::sources::ProviderScan::new(scan_root)
                .map_err(|_| "Could not open the session store.")?;
            Ok(scan.read_opencode_page(&ids, None, &Limits::default(), &current, &|_, _| false))
        })
        .await;
    let Ok(Ok(sources)) = sources else {
        return Ok(());
    };
    let limits = Limits::default();
    let mut pending = Vec::new();
    for source in sources.sources {
        if let Ok(Some(read)) = observe::observe(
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
            pending.push(read);
        }
    }
    let page = Page {
        app,
        queue,
        account,
        policy,
        limits: &limits,
    };
    let result = async {
        page.restore(&mut pending).await?;
        for source in &pending {
            if queue
                .has_lookup(policy, &source.observation)
                .await
                .map_err(|_| CoverageGap::StorageUnavailable)?
            {
                observe::bind_preview(app, account, source).await?;
            }
        }
        Ok(())
    }
    .await;
    release_fences(
        queue,
        pending.into_iter().map(|source| source.observation.fence),
    )
    .await?;
    result
}

/// A failed release must not prevent the next source from being scanned again.
async fn release_fences(
    queue: &Queue,
    fences: impl Iterator<Item = ObservationFence>,
) -> Result<(), CoverageGap> {
    let mut result = Ok(());
    for fence in fences {
        if queue.abandon_observation(fence).await.is_err() {
            result = Err(CoverageGap::StorageUnavailable);
        }
    }
    result
}

/// An interrupted request must not advance the provider cursor or prove absence.
pub(super) async fn finish_page(
    app: &AppHandle,
    queue: &Queue,
    account: &Access,
    policy: &PolicySnapshot,
    limits: &Limits,
    mut pending: Vec<Pending>,
) -> Result<Vec<SourceObservation>, CoverageGap> {
    let page = Page {
        app,
        queue,
        account,
        policy,
        limits,
    };
    let fences: Vec<_> = pending
        .iter()
        .map(|source| source.observation.fence.clone())
        .collect();
    let result = async {
        page.restore(&mut pending).await?;
        let mut reads = pending
            .iter_mut()
            .map(|source| &mut source.observation)
            .collect::<Vec<_>>();
        let bindings = queue
            .apply_lookup_page(policy, &mut reads)
            .await
            .map_err(|_| CoverageGap::StorageUnavailable)?;
        let mut observations = Vec::with_capacity(pending.len());
        for (source, bound) in pending.into_iter().zip(bindings) {
            observations.push(observe::finish(app, account, source, limits.clone(), bound).await?);
        }
        Ok(observations)
    }
    .await;
    if result.is_err() {
        release_fences(queue, fences.into_iter()).await?;
    }
    result
}

#[cfg(test)]
#[path = "tests/reconcile_integration_tests.rs"]
mod tests;
