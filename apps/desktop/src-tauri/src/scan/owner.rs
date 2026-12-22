use std::collections::HashMap;

use antiburn_local::discovery::{DiscoveryBatch, ProjectAccessSnapshot};
use antiburn_local::repositories::DeferredProtectedPath;
use anyhow::Context;
use tokio::sync::mpsc;
use tokio::task::Id;

use super::prepare::{
    PreparationOutcome, PreparationPolicy, PreparedDescription, prepare_description_with_read,
};
use super::queue::{QueueInput, ScanQueue, WorkOrigin};
use super::*;
use crate::store::{
    EvidenceSourceRefresh, Incarnation, RepositoryPolicyPublishOutcome, RepositoryPolicySnapshot,
};

const BATCH_SIZE: usize = 64;
const TICK_PREPARATION_LIMIT: usize = 2;
const PASS_PENDING_LIMIT: usize = 1024;
const LIVE_PENDING_LIMIT: usize = 256;
const OPENCODE_PENDING_LIMIT: usize = LIVE_PENDING_LIMIT / 2;
const EVENT_FOLDER_PERMISSIONS_CHANGED: &str = "folder-permissions:changed";

/// Keep one owner's committed folder updates until the store can publish them.
/// The next owner replays this batch before it can collect another one.
pub(super) struct PendingProjectDeferrals {
    policy_generation: u64,
    changes: HashMap<SessionKey, (Incarnation, Option<DeferredProtectedPath>)>,
    source_refresh: bool,
    // A dropped owner can leave a blocking write in flight. Replay waits for it.
    publication: Mutex<()>,
}

/// Retry folder publication on its own. Return false if another scan owns the slot.
pub(super) async fn replay_project_deferrals(app: &AppHandle) -> anyhow::Result<bool> {
    let controller = app.state::<ScanController>();
    if !on_demand_start(&controller) {
        return Ok(false);
    }
    let mut ownership = ScanOwnership::new(app.state::<ScanController>());
    let io = AdmissionIo::for_scan(app);
    let result = if controller
        .project_deferral_retry_due()
        .is_some_and(|due| due <= tokio::time::Instant::now())
    {
        replay_pending_project_deferrals(&controller, &app.state::<Store>(), &io).await
    } else {
        Ok(())
    };
    ownership.release();
    match result {
        // Publication already set the next deadline. The store retry logs contention.
        Err(error) if sqlite_contention(&error).is_some() => Ok(true),
        result => result.map(|()| true),
    }
}

async fn replay_pending_project_deferrals(
    controller: &ScanController,
    store: &Store,
    io: &AdmissionIo,
) -> anyhow::Result<()> {
    let pending = controller
        .pending_project_deferrals()
        .as_ref()
        .map(|retry| Arc::clone(&retry.batch));
    let Some(pending) = pending else {
        return Ok(());
    };
    if let Some(RepositoryPolicyPublishOutcome::Superseded) =
        publish_project_deferrals(Some(controller), store, io, &pending).await?
    {
        // Once the store rejects this batch, keep the follow-up even if the scan stops.
        if pending.source_refresh {
            retry_source_project_deferrals(controller, pending.changes.keys());
        } else {
            controller.request(ScanTrigger::WatcherOverflow);
        }
    }
    Ok(())
}

/// Save this scan's folder updates. Keep them if a lock or cancellation
/// prevents publication after the batch is queued.
async fn save_project_deferrals(
    controller: Option<&ScanController>,
    writer: &IncrementalAdmission<'_>,
    pending: &Arc<PendingProjectDeferrals>,
) -> anyhow::Result<Option<RepositoryPolicyPublishOutcome>> {
    if let Some(controller) = controller {
        let mut slot = controller.pending_project_deferrals();
        anyhow::ensure!(
            slot.is_none(),
            "A previous scan still has folder updates to publish"
        );
        *slot = Some(ProjectDeferralRetry {
            batch: Arc::clone(pending),
            due: tokio::time::Instant::now() + STORAGE_RETRY_DELAY,
        });
        drop(slot);
        controller.kick.notify_one();
    }
    if writer.storage_busy() || writer.io.cancelled() {
        return Ok(None);
    }
    publish_project_deferrals(controller, writer.store, &writer.io, pending).await
}

async fn publish_project_deferrals(
    controller: Option<&ScanController>,
    store: &Store,
    io: &AdmissionIo,
    pending: &Arc<PendingProjectDeferrals>,
) -> anyhow::Result<Option<RepositoryPolicyPublishOutcome>> {
    let batch = Arc::clone(pending);
    let write_io = io.clone();
    let result = store_retry::blocking(
        store,
        "save_folder_deferrals",
        || io.cancelled(),
        move |store| {
            let _publication = batch
                .publication
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            // The transaction checks policy, then reconciles each session incarnation.
            let published = store.publish_session_project_deferrals_if_current(
                batch.policy_generation,
                &batch.changes,
                || !write_io.cancelled(),
            )?;
            // Report the commit even if the scan drops its wait for this write.
            if matches!(
                published,
                Some((RepositoryPolicyPublishOutcome::Published, true))
            ) {
                write_io.note_written(StorageOperation::FolderPermissions);
                match &write_io {
                    AdmissionIo::App(app, _) => {
                        let _ = app.emit(EVENT_FOLDER_PERMISSIONS_CHANGED, ());
                    }
                    #[cfg(test)]
                    AdmissionIo::Test {
                        storage_app: Some(app),
                        ..
                    } => {
                        let _ = app.emit(EVENT_FOLDER_PERMISSIONS_CHANGED, ());
                    }
                    #[cfg(test)]
                    AdmissionIo::Test { .. } => {}
                }
            }
            Ok(published.map(|(outcome, _)| outcome))
        },
    )
    .await;
    if let Some(controller) = controller {
        let mut slot = controller.pending_project_deferrals();
        if let Some(retry) = slot
            .as_mut()
            .filter(|retry| Arc::ptr_eq(&retry.batch, pending))
        {
            let retain = match &result {
                Ok(outcome) => outcome.is_none(),
                Err(error) => sqlite_contention(error).is_some(),
            };
            if retain {
                retry.due = tokio::time::Instant::now() + STORAGE_RETRY_DELAY;
            } else {
                *slot = None;
            }
            drop(slot);
            controller.kick.notify_one();
        }
    }
    io.checked(StorageOperation::FolderPermissions, result)
}

pub(super) async fn recover_fingerprints(app: &AppHandle) -> anyhow::Result<bool> {
    if !on_demand_start(&app.state::<ScanController>()) {
        return Ok(false);
    }
    let mut ownership = ScanOwnership::new(app.state::<ScanController>());
    let store = app.state::<Store>();
    let write_fence =
        store_task(&store, |store| Ok(store.capture_destructive_write_epoch())).await?;
    let mut writer = IncrementalAdmission {
        io: AdmissionIo::for_scan(app),
        store: &store,
        previous_records: HashMap::new(),
        evidence_agents: agents::evidence_cohort(),
        write_fence,
        error: None,
        outcomes: HashMap::new(),
        list_changed: false,
        #[cfg(feature = "cloud")]
        folder_counts_dirty: false,
    };
    let outcome = refresh_logs(app, Vec::new(), &mut writer)
        .await
        .and_then(|_| writer.finish());
    let cancelled = writer.io.cancelled();
    ownership.release();
    match outcome {
        Err(error) if cancelled && sqlite_contention(&error).is_some() => Ok(true),
        result => result.map(|()| true),
    }
}

/// Select preparation limits and admission reuse for a finite discovery pass.
#[derive(Clone, Copy)]
pub(super) enum PreparationProfile {
    Standard,
    Periodic,
}

struct OwnerPolicy {
    home: PathBuf,
    repository_policy: RepositoryPolicySnapshot,
    cutoff: Option<i64>,
    progress: bool,
    refresh_repositories: bool,
    preparation_profile: PreparationProfile,
    source_refresh: Option<Arc<HashSet<SessionKey>>>,
    #[cfg(test)]
    hooks: Option<Arc<prepare::PreparationHooks>>,
}

enum PreparedTask {
    Identity(
        anyhow::Result<Option<DescriptionLog>>,
        Option<SessionRecord>,
    ),
    Ready(PreparedDescription, Arc<SessionWriteGuard>, SessionKey),
}

struct TaskOwner {
    key: String,
    generation: u64,
    origin: WorkOrigin,
    live: bool,
    activity: Option<i64>,
    session_key: Option<SessionKey>,
}

enum TitleInput {
    Prepared(
        Box<crate::store::SessionTitleRefreshGuard>,
        Option<ResolvedTitle>,
    ),
    Failed(anyhow::Error),
}

pub(super) struct PassInputs {
    pub initial_probe: bool,
    pub history: Option<DatabaseReconciliation>,
    pub now: i64,
    pub since_secs: i64,
    pub progress: bool,
    pub home: PathBuf,
    pub repository_policy: RepositoryPolicySnapshot,
    pub refresh_repositories: bool,
    pub preparation_profile: PreparationProfile,
    pub source_refresh: Option<Arc<HashSet<SessionKey>>>,
}

pub(super) async fn refresh_titles(
    app: &AppHandle,
    agents: &BTreeSet<AgentKind>,
) -> anyhow::Result<scoped::ScopedSummary> {
    let store = app.state::<Store>();
    let (write_fence, repository_policy) = store_retry::blocking(
        &store,
        "title_refresh_policy",
        || app.state::<ScanController>().cancelled(),
        |store| {
            let fence = store.capture_destructive_write_epoch();
            Ok((fence, store.repository_policy_snapshot()?))
        },
    )
    .await?;
    let mut writer = IncrementalAdmission {
        io: AdmissionIo::for_scan(app),
        store: &store,
        previous_records: HashMap::new(),
        evidence_agents: Vec::new(),
        write_fence,
        error: None,
        outcomes: HashMap::new(),
        list_changed: false,
        #[cfg(feature = "cloud")]
        folder_counts_dirty: false,
    };
    let (finite_sender, finite) = mpsc::channel(1);
    let (title_sender, titles) = mpsc::channel(2);
    let agents = agents.clone();
    let app_for_titles = app.clone();
    let mut producer = JoinSet::new();
    producer.spawn(async move {
        let _completion = finite_sender;
        let store = app_for_titles.state::<Store>();
        for agent in agents {
            let guards = match store_retry::blocking(
                &store,
                "title_refresh_guards",
                || app_for_titles.state::<ScanController>().cancelled(),
                move |store| store.native_session_title_refresh_guards(agent.slug()),
            )
            .await
            {
                Ok(guards) => guards,
                Err(error) => {
                    let _ = title_sender.send(TitleInput::Failed(error)).await;
                    return;
                }
            };
            if agent == AgentKind::Codex {
                for page in guards.chunks(256) {
                    let mut titles = codex_titles::for_rollouts(
                        page.iter()
                            .filter_map(|guard| Some((&guard.key, guard.file_path()?))),
                    )
                    .await;
                    for guard in page {
                        let Some(title) = titles.remove(&guard.key) else {
                            continue;
                        };
                        if title_sender
                            .send(TitleInput::Prepared(Box::new(guard.clone()), title))
                            .await
                            .is_err()
                        {
                            return;
                        }
                    }
                }
                continue;
            }
            let guards = guards
                .into_iter()
                .filter(|guard| guard.key.provider_session_id() == guard.key.session_id)
                .collect::<Vec<_>>();
            for page in guards.chunks(256) {
                let ids = page
                    .iter()
                    .map(|guard| guard.key.session_id.clone())
                    .collect::<Vec<_>>();
                let mut resolved = Explorers::DISK
                    .indexed_session_titles_for(&agent, &ids)
                    .await;
                for guard in page {
                    let title = resolved.remove(&guard.key.session_id);
                    if title_sender
                        .send(TitleInput::Prepared(Box::new(guard.clone()), title))
                        .await
                        .is_err()
                    {
                        return;
                    }
                }
            }
        }
    });
    let (_live_sender, live) = mpsc::channel(1);
    let policy = OwnerPolicy {
        home: home_dir().unwrap_or_default(),
        repository_policy,
        cutoff: None,
        progress: false,
        refresh_repositories: false,
        preparation_profile: PreparationProfile::Standard,
        source_refresh: None,
        #[cfg(test)]
        hooks: None,
    };
    let controller = app.state::<ScanController>();
    let described = run_with_titles(
        finite,
        live,
        titles,
        Some(app),
        Some(&controller),
        &policy,
        &mut writer,
    )
    .await;
    if let Some(Err(error)) = producer.join_next().await {
        writer.fail(anyhow::anyhow!("Title lookup task failed: {error}"));
    }
    writer.finish()?;
    Ok(scoped::ScopedSummary {
        sessions: described.records.len(),
        re_described: described.changed.len(),
    })
}

pub(super) async fn discover_and_run(
    app: &AppHandle,
    scope: &PassScope,
    inputs: PassInputs,
    writer: &mut IncrementalAdmission<'_>,
) -> anyhow::Result<(Described, Option<OpenCodeResult>)> {
    let PassInputs {
        initial_probe,
        history,
        now,
        since_secs,
        progress,
        home,
        repository_policy,
        refresh_repositories,
        preparation_profile,
        source_refresh,
    } = inputs;
    let (sender, receiver) = mpsc::channel(2);
    let scope = scope.clone();
    let mut discovery = JoinSet::new();
    let access = project_access_snapshot(writer.store, &repository_policy);
    let probe_app = app.clone();
    discovery.spawn(async move {
        if let Some(mut history) = history {
            let agents = AgentKind::ALL
                .iter()
                .copied()
                .filter(|agent| *agent != AgentKind::OpenCode)
                .collect::<Vec<_>>();
            let full = matches!(scope, PassScope::Full);
            let other_sender = sender.clone();
            let other = async move {
                if full {
                    tokio::join!(
                        Explorers::DISK.discover_recent_batches_for_agents_with_project_access(
                            &agents,
                            now,
                            since_secs,
                            BATCH_SIZE,
                            access,
                            other_sender.clone(),
                        ),
                        Explorers::DISK.discover_wsl_batches(
                            now,
                            since_secs,
                            BATCH_SIZE,
                            other_sender
                        ),
                    );
                }
            };
            let probe_sender = sender.clone();
            let (_, delay, _) = tokio::join!(
                other,
                history.advance(now, since_secs, full, BATCH_SIZE, sender),
                async {
                    if initial_probe {
                        scheduled_probe(&probe_app, now, None, probe_sender).await;
                    }
                }
            );
            return Some(OpenCodeResult::History(history, delay));
        }
        match scope {
            PassScope::Full => {
                Explorers::DISK
                    .discover_recent_batches_with_project_access(
                        now, since_secs, BATCH_SIZE, access, sender,
                    )
                    .await;
                None
            }
            PassScope::Agents(mut agents) => {
                // A source refresh filters candidates to its retry keys. The
                // following history sweep also visits older updated rows.
                let probe = agents.remove(&AgentKind::OpenCode);
                let agents = agents.into_iter().collect::<Vec<_>>();
                let other = Explorers::DISK.discover_recent_batches_for_agents_with_project_access(
                    &agents,
                    now,
                    since_secs,
                    BATCH_SIZE,
                    access,
                    sender.clone(),
                );
                let (_, result) = tokio::join!(other, async {
                    if probe {
                        Some(scheduled_probe(&probe_app, now, Some(since_secs), sender).await)
                    } else {
                        None
                    }
                });
                result
            }
        }
    });
    let (_live_sender, live_receiver) = mpsc::channel(2);
    let policy = OwnerPolicy {
        home,
        repository_policy,
        cutoff: Some(current_window_cutoff(now)),
        progress,
        refresh_repositories,
        preparation_profile,
        source_refresh,
        #[cfg(test)]
        hooks: None,
    };
    let described = run(receiver, live_receiver, Some(app), &policy, writer).await;
    if writer.io.cancelled() || writer.error.is_some() {
        return Ok((described, None));
    }
    let result = discovery
        .join_next()
        .await
        .context("Missing discovery task")??;
    Ok((described, result))
}

pub(super) async fn refresh_logs(
    app: &AppHandle,
    logs: Vec<SessionLog>,
    writer: &mut IncrementalAdmission<'_>,
) -> anyhow::Result<Described> {
    let now = unix_now();
    let policy = OwnerPolicy {
        home: home_dir().unwrap_or_default(),
        repository_policy: writer
            .store_operation("repository_policy", |store| {
                store.repository_policy_snapshot()
            })
            .await?,
        cutoff: Some(current_window_cutoff(now)),
        progress: false,
        refresh_repositories: false,
        preparation_profile: PreparationProfile::Standard,
        source_refresh: None,
        #[cfg(test)]
        hooks: None,
    };
    let (sender, receiver) = mpsc::channel(2);
    let mut discovery = JoinSet::new();
    discovery.spawn(async move {
        for chunk in logs.chunks(BATCH_SIZE) {
            if sender
                .send(DiscoveryBatch {
                    agent: chunk[0].agent_type,
                    candidates: chunk.to_vec(),
                    complete: false,
                })
                .await
                .is_err()
            {
                break;
            }
        }
    });
    let (_sender, live) = mpsc::channel(2);
    Ok(run(receiver, live, Some(app), &policy, writer).await)
}

fn identity(log: &SessionLog) -> String {
    let binding = match &log.source {
        SessionSource::File(path) => serde_json::json!(["file", path]),
        SessionSource::ProviderDb {
            db_path,
            session_id,
            ..
        } => serde_json::json!([
            "database",
            db_path,
            session_id,
            crate::analysis::source_format(log.agent_type, &log.source)
        ]),
        SessionSource::Inline { label, .. } => serde_json::json!(["inline", label]),
    };
    serde_json::json!([log.environment.key(), log.agent_type.slug(), binding]).to_string()
}

/// A database sweep can return a root on many message pages. Only reuse
/// successful reads in this pass. Live hints always get a fresh read.
#[derive(Default)]
struct AdmittedPages(HashMap<String, i64>);

impl AdmittedPages {
    fn remember(&mut self, key: &str, activity: i64) {
        if self.0.len() >= PASS_PENDING_LIMIT {
            self.0.clear();
        }
        self.0.insert(key.to_owned(), activity);
    }

    fn covers(&self, log: &SessionLog) -> bool {
        log.agent_type == AgentKind::OpenCode
            && log
                .updated_at
                .is_some_and(|at| self.0.get(&identity(log)).is_some_and(|seen| *seen >= at))
    }
}

/// Keep OpenCode pages out of the channel for file hints and other agents.
/// Each channel can back up independently when its pending slots fill.
struct ProbeInbox {
    opencode_sender: mpsc::Sender<DiscoveryBatch>,
    opencode_receiver: mpsc::Receiver<DiscoveryBatch>,
    other_sender: mpsc::Sender<DiscoveryBatch>,
    other_receiver: mpsc::Receiver<DiscoveryBatch>,
}

impl ProbeInbox {
    fn new() -> Self {
        let (opencode_sender, opencode_receiver) = mpsc::channel(2);
        let (other_sender, other_receiver) = mpsc::channel(2);
        Self {
            opencode_sender,
            opencode_receiver,
            other_sender,
            other_receiver,
        }
    }

    fn sender(&self, agent: AgentKind) -> mpsc::Sender<DiscoveryBatch> {
        if agent == AgentKind::OpenCode {
            self.opencode_sender.clone()
        } else {
            self.other_sender.clone()
        }
    }

    fn is_empty(&self) -> bool {
        self.opencode_receiver.is_empty() && self.other_receiver.is_empty()
    }

    async fn recv(&mut self, queue: &ScanQueue<SessionLog>) -> Option<DiscoveryBatch> {
        let mut opencode = 0;
        let mut other = 0;
        for log in queue.pending_live() {
            if log.agent_type == AgentKind::OpenCode
                && !matches!(log.source, SessionSource::File(_))
            {
                opencode += 1;
            } else {
                other += 1;
            }
        }
        tokio::select! {
            batch = self.opencode_receiver.recv(), if opencode + BATCH_SIZE <= OPENCODE_PENDING_LIMIT => batch,
            batch = self.other_receiver.recv(), if other + BATCH_SIZE <= LIVE_PENDING_LIMIT - OPENCODE_PENDING_LIMIT => batch,
            // The owner checks capacity again after a preparation finishes.
            else => std::future::pending().await,
        }
    }
}

fn enqueue(queue: &mut ScanQueue<SessionLog>, log: SessionLog, origin: WorkOrigin) {
    let keep_newest_activity = origin == WorkOrigin::Pass
        && log.agent_type == AgentKind::OpenCode
        && matches!(log.source, SessionSource::ProviderDb { .. });
    queue.enqueue(QueueInput {
        key: identity(&log),
        activity: log.updated_at,
        opencode_database: fingerprint::uses_bounded_admission(&log),
        payload: log,
        observed_at_epoch: unix_now(),
        observed_at: Instant::now(),
        origin,
        live: origin == WorkOrigin::Live,
        keep_newest_activity,
    });
}

/// Check the current retry state when discovery reaches a session.
async fn prepare_source_refresh_identity(
    store: &Store,
    description: DescriptionLog,
    origin: WorkOrigin,
    project_deferral_replays: &HashSet<SessionKey>,
) -> anyhow::Result<Option<DescriptionLog>> {
    let reason = source_refresh_reason(store, description.key.clone()).await?;
    if origin == WorkOrigin::Pass
        && reason.is_none()
        && !project_deferral_replays.contains(&description.key)
    {
        return Ok(None);
    }
    if reason == Some(EvidenceSourceRefresh::Changed)
        && matches!(description.log.source, SessionSource::File(_))
        && description.read.is_none()
    {
        // Read the file again when the size-based identity cache accepts it.
        let mut logs = prepare_description_logs(vec![description.log], &HashMap::new()).await?;
        let Some(mut fresh) = logs.pop() else {
            return Ok(None);
        };
        if fresh.key.provider_session_id() == description.key.provider_session_id() {
            fresh.key = description.key.clone();
        } else if description.key.provider_session_id() != description.key.session_id {
            // A full discovery pass must establish a new scoped identity.
            return Ok(None);
        }
        if origin == WorkOrigin::Pass
            && fresh.key != description.key
            && !project_deferral_replays.contains(&fresh.key)
            && source_refresh_reason(store, fresh.key.clone())
                .await?
                .is_none()
        {
            return Ok(None);
        }
        return Ok(Some(fresh));
    }
    Ok(Some(description))
}

async fn source_refresh_reason(
    store: &Store,
    key: SessionKey,
) -> anyhow::Result<Option<EvidenceSourceRefresh>> {
    let store = store.clone();
    tokio::task::spawn_blocking(move || store.evidence_source_refresh_reason(&key)).await?
}

/// Resolve the store before the owner ranks database candidates by desktop key.
async fn prepare_scanned_candidate(
    store: &Store,
    log: SessionLog,
    home: &std::path::Path,
    cutoff: Option<i64>,
) -> anyhow::Result<(Option<DescriptionLog>, Option<SessionRecord>)> {
    if let Some(cutoff) = cutoff
        && cold_pi::is_expired(&log, cutoff).await
    {
        return Ok((None, None));
    }
    if fingerprint::uses_bounded_admission(&log)
        && let SessionSource::ProviderDb { session_id, .. } = &log.source
    {
        let Some(revision) = fingerprint::admission_revision(&log).await else {
            return Ok((None, None));
        };
        let binding = crate::store::selected_source::OpenCodeDatabaseBinding::from_activity_cursor(
            &revision, session_id,
        )
        .context("OpenCode discovery did not bind the database")?;
        let native_id = session_id.clone();
        let (key, previous) = store_task(store, move |store| {
            let key = store.opencode_database_session_key(&binding, &native_id)?;
            let previous = store.session(&key)?;
            Ok((key, previous))
        })
        .await?;
        return Ok((
            Some(DescriptionLog {
                pi_children: None,
                log,
                key,
                read: None,
                admission_revision: Some(revision),
            }),
            previous,
        ));
    }

    let activity_key = SessionActivityKey::new(
        log.environment.key(),
        log.agent_type.slug(),
        log.source_label(),
    );
    let lookup_key = activity_key.clone();
    let previous = store_task(store, move |store| {
        let mut records =
            store.session_records_for_activity_keys(std::slice::from_ref(&lookup_key))?;
        Ok(records.remove(&lookup_key))
    })
    .await?;
    let previous_map = previous
        .as_ref()
        .map(|record| (activity_key, record.clone()))
        .into_iter()
        .collect();
    let mut descriptions = prepare_description_logs(vec![log], &previous_map).await?;
    let Some(mut description) = descriptions.pop() else {
        return Ok((None, previous));
    };
    if !file_session_key::bind(store, home, &mut description, previous.as_ref()).await? {
        return Ok((None, previous));
    }
    let previous = previous.filter(|record| record.key == description.key);
    Ok((Some(description), previous))
}

async fn run(
    finite: mpsc::Receiver<DiscoveryBatch>,
    live: mpsc::Receiver<DiscoveryBatch>,
    app: Option<&AppHandle>,
    policy: &OwnerPolicy,
    writer: &mut IncrementalAdmission<'_>,
) -> Described {
    let (sender, titles) = mpsc::channel(1);
    drop(sender);
    let controller = app.map(|app| app.state::<ScanController>());
    run_with_titles(
        finite,
        live,
        titles,
        app,
        controller.as_deref(),
        policy,
        writer,
    )
    .await
}

async fn run_with_titles(
    mut finite: mpsc::Receiver<DiscoveryBatch>,
    mut live: mpsc::Receiver<DiscoveryBatch>,
    mut titles: mpsc::Receiver<TitleInput>,
    app: Option<&AppHandle>,
    controller: Option<&ScanController>,
    policy: &OwnerPolicy,
    writer: &mut IncrementalAdmission<'_>,
) -> Described {
    // A busy replay keeps the retry slot, so this scan cannot admit new work.
    if let Some(controller) = controller
        && let Err(error) =
            replay_pending_project_deferrals(controller, writer.store, &writer.io).await
    {
        writer.fail(error);
        if writer.storage_busy() {
            return Described::default();
        }
    }
    let mut queue: ScanQueue<SessionLog> = match policy.preparation_profile {
        PreparationProfile::Standard => ScanQueue::new(),
        PreparationProfile::Periodic => ScanQueue::with_pass_limit(TICK_PREPARATION_LIMIT),
    };
    let non_repository_cwds = matches!(policy.preparation_profile, PreparationProfile::Periodic)
        .then(Arc::<NonRepositoryCwds>::default);
    let mut tasks = JoinSet::new();
    let mut owners: HashMap<Id, TaskOwner> = HashMap::new();
    let mut finite_closed = false;
    let mut finite_keys = HashSet::new();
    let mut admitted_pages = AdmittedPages::default();
    let mut selected: HashMap<SessionKey, (Option<i64>, String, bool)> = HashMap::new();
    let mut gate = GateCounts::default();
    let repository_policy = Arc::new(policy.repository_policy.clone());
    let mut project_deferrals = HashMap::new();
    let project_access = project_access_snapshot(writer.store, &repository_policy);
    let mut probes = JoinSet::new();
    let mut stamp_reads = JoinSet::new();
    let mut opencode_poll = live_poll::OpenCodePoll::default();
    let mut hints = JoinSet::new();
    let mut probing = BTreeSet::new();
    let mut probe_agents = HashMap::new();
    let mut dirty_agents = BTreeSet::new();
    let mut inbox = ProbeInbox::new();
    let mut overflow = false;
    let mut completed = 0;
    let mut found = 0;
    let mut admitted = progress::AdmittedCounts::default();
    let mut poll = tokio::time::interval(Duration::from_millis(100));
    poll.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    let mut next_probe = tokio::time::Instant::now() + Duration::from_secs(10);
    let mut last_progress = Instant::now();
    let mut finalizers = JoinSet::new();
    let mut finalizing = false;
    let mut draining_poll = false;
    let mut fingerprints = JoinSet::new();
    let mut attempted_fingerprints = Arc::new(HashSet::new());
    let mut deferred_fingerprints = Vec::new();
    let fingerprint_pass_started_at = writer.io.now();
    let mut fingerprint_keys: HashMap<Id, crate::store::PendingSourceFingerprint> = HashMap::new();
    let mut fingerprints_ready = true;
    let mut check_fingerprints = true;
    if let Some(controller) = controller
        && !writer.storage_busy()
        && controller
            .fingerprint_claims_interrupted
            .load(Ordering::Acquire)
    {
        let io = writer.io.clone();
        match writer
            .store_operation("release_fingerprint_claims", move |store| {
                store.release_interrupted_fingerprint_claims(|| io.is_current_owner())
            })
            .await
        {
            Ok(()) => controller
                .fingerprint_claims_interrupted
                .store(false, Ordering::Release),
            Err(error) => {
                writer.fail(error);
                fingerprints_ready = false;
            }
        }
    }
    let mut claims_interrupted = false;
    // The scheduler resumes due work in a separate turn. Stop claiming new
    // snapshots after the budget, but let an admitted hash finish.
    let hash_deadline = Instant::now() + Duration::from_secs(1);

    loop {
        if writer.io.cancelled() || writer.storage_busy() {
            break;
        }
        if fingerprints_ready
            && check_fingerprints
            && fingerprints.is_empty()
            && attempted_fingerprints.len() < 16
            && (attempted_fingerprints.is_empty() || Instant::now() < hash_deadline)
        {
            let attempted = Arc::clone(&attempted_fingerprints);
            let limit = 1;
            let io = writer.io.clone();
            match writer
                .store_operation("claim_fingerprints", move |store| {
                    store.claim_source_fingerprints(
                        io.now(),
                        &attempted,
                        limit,
                        fingerprint_pass_started_at,
                        || io.cancelled(),
                    )
                })
                .await
            {
                Ok(work) => {
                    // Once drained, wait for a database admission or the next due check.
                    check_fingerprints = work.len() == limit;
                    for pending in work {
                        let key = pending.key.clone();
                        Arc::make_mut(&mut attempted_fingerprints).insert(key.clone());
                        let log = SessionLog {
                            agent_type: AgentKind::OpenCode,
                            source: SessionSource::ProviderDb {
                                agent: AgentKind::OpenCode,
                                db_path: PathBuf::from(
                                    pending
                                        .source_path
                                        .as_ref()
                                        .expect("claimed source has a path"),
                                ),
                                session_id: key.provider_session_id().to_owned(),
                                source_format: Some(pending.source_format),
                            },
                            updated_at: pending.updated_at_epoch,
                            environment: DiscoveryEnvironment::Native,
                        };
                        let revision = pending.admission_revision.clone();
                        #[cfg(test)]
                        let hooks = policy.hooks.clone();
                        let task_pending = pending.clone();
                        let handle = fingerprints.spawn(async move {
                            #[cfg(test)]
                            if let Some(hooks) = &hooks {
                                hooks
                                    .wait(&log, prepare::PreparationStage::Fingerprint)
                                    .await;
                            }
                            let fingerprint =
                                fingerprint::fingerprint_attempt(&log, &revision).await;
                            #[cfg(test)]
                            if let Some(hooks) = &hooks {
                                hooks
                                    .wait(&log, prepare::PreparationStage::FingerprintCommit)
                                    .await;
                            }
                            (log, pending, fingerprint)
                        });
                        fingerprint_keys.insert(handle.id(), task_pending);
                    }
                }
                Err(error) => {
                    writer.fail(error);
                    if writer.storage_busy() {
                        break;
                    }
                }
            }
        }
        while !writer.io.cancelled()
            && let Some(dispatch) = queue.dispatch()
        {
            let work = dispatch.work;
            ::tracing::trace!(event = "scan_preparation_dispatched", lane = ?dispatch.lane,
                    generation = work.generation, ticket = work.ticket,
                    queue_wait_ms = work.enqueued_at.elapsed().as_millis() as u64,
                    dirty_wait_ms = work.dirtied_at.elapsed().as_millis() as u64,
                     activity = work.activity);
            ::tracing::trace!(
                event = "scan_admission_dispatched",
                agent = work.payload.agent_type.slug(),
                origin = ?work.origin,
                queue_wait_ms = work.enqueued_at.elapsed().as_millis() as u64,
                activity_age_secs = work.activity.map(|at| unix_now().saturating_sub(at).max(0))
            );
            let store = writer.store.clone();
            let home = policy.home.clone();
            let source_refresh = policy
                .source_refresh
                .as_ref()
                .map(|keys| (writer.store.clone(), Arc::clone(keys)));
            let origin = work.origin;
            let cutoff = match origin {
                WorkOrigin::Pass => policy.cutoff,
                WorkOrigin::Live => Some(current_window_cutoff(writer.io.now())),
                WorkOrigin::Recovery => None,
            };
            #[cfg(test)]
            let hooks = policy.hooks.clone();
            let handle = tasks.spawn(async move {
                #[cfg(test)]
                if let Some(hooks) = hooks {
                    hooks
                        .wait(&work.payload, prepare::PreparationStage::Identity)
                        .await;
                }
                let (prepared, previous) =
                    match prepare_scanned_candidate(&store, work.payload, &home, cutoff).await {
                        Ok((prepared, previous)) => (Ok(prepared), previous),
                        Err(error) => (Err(error), None),
                    };
                let description = match (prepared, source_refresh) {
                    (Ok(Some(description)), Some((store, keys))) => {
                        prepare_source_refresh_identity(&store, description, origin, &keys).await
                    }
                    (result, _) => result,
                };
                PreparedTask::Identity(description, previous)
            });
            owners.insert(
                handle.id(),
                TaskOwner {
                    key: work.key,
                    generation: work.generation,
                    origin: work.origin,
                    live: work.live,
                    activity: work.activity,
                    session_key: None,
                },
            );
        }
        if writer.io.cancelled() {
            break;
        }
        if finite_closed && !queue.has_pass_work() && titles.is_closed() && titles.is_empty() {
            if !finalizing {
                finalizing = true;
                if let Some(app) =
                    app.filter(|_| policy.refresh_repositories || writer.list_changed)
                {
                    let app = app.clone();
                    finalizers.spawn(async move {
                        store_retry::retry(
                            "refresh_repositories",
                            || app.state::<ScanController>().cancelled(),
                            || {
                                repositories::refresh(
                                    &app,
                                    repositories::RepositoryRefreshTrigger::Scan,
                                )
                            },
                        )
                        .await
                    });
                }
            }
            if finalizers.is_empty() && fingerprints.is_empty() {
                // A timer probe has no watcher burst to replay. Finish its bounded
                // work instead of scheduling another full scan on every long pass.
                if app.is_some()
                    && controller.is_some_and(|owner| !owner.has_pending_burst())
                    && (!probes.is_empty() || !inbox.is_empty() || !queue.is_empty())
                {
                    draining_poll = true;
                } else {
                    break;
                }
            }
        }
        tokio::select! {
            result = fingerprints.join_next_with_id(), if !fingerprints.is_empty() => {
                let Some(result) = result else { continue; };
                let id = match &result { Ok((id, _)) => *id, Err(error) => error.id() };
                let captured = fingerprint_keys.remove(&id).expect("each hash has an owner");
                let changed_key = captured.key.clone();
                match result {
                    Ok((_, (log, pending, fingerprint))) => {
                        let mut completed = false;
                        if let Some(fingerprint) = fingerprint.filter(|_| !writer.io.cancelled()) {
                            let work = pending.clone();
                            let source = log.clone();
                            let io = writer.io.clone();
                            let result = writer.store_operation("save_fingerprint", move |store| {
                                if io.cancelled() {
                                    return Ok(false);
                                }
                                let revision = fingerprint::admission_revision_blocking(&source);
                                if revision.as_deref() != Some(work.admission_revision.as_str())
                                    || io.cancelled()
                                {
                                    return Ok(false);
                                }
                                use antiburn_local::discovery::agents::opencode::DbFingerprintAttempt;
                                match fingerprint {
                                    DbFingerprintAttempt::Complete((hash, rows)) =>
                                        store.complete_source_fingerprint(&work, &format!("sv1:db:{hash}:{rows}"), io.now(), || io.cancelled()),
                                    DbFingerprintAttempt::TooLarge =>
                                        store.stop_oversized_fingerprint(&work, io.now(), || io.cancelled()),
                                }
                            }).await;
                            match writer.io.checked(StorageOperation::SessionIndex, result) {
                                Ok(true) => {
                                    completed = true;
                                    writer.io.note_written(StorageOperation::SessionIndex);
                                    writer.io.wake_workers();
                                }
                                Ok(false) => {},
                                Err(error) => writer.fail(error),
                            }
                        }
                        if writer.storage_busy() {
                            claims_interrupted = true;
                            continue;
                        }
                        if !completed {
                            let work = pending.clone();
                            let source = log.clone();
                            let io = writer.io.clone();
                            let recovery = store_task(writer.store, move |store| {
                                let deleted = fingerprint::source_is_deleted(&source);
                                let unbound = work.admission_revision.starts_with("opencode-admission-v1:");
                                let result = if deleted || unbound {
                                    store.quarantine_missing_source_fingerprint(&work, || io.is_current_owner())
                                } else {
                                    store.retry_source_fingerprint(&work, io.now(), io.cancelled(), || io.is_current_owner())
                                };
                                Ok((deleted, result))
                            }).await;
                            let deleted = match recovery {
                                Ok((deleted, result)) => {
                                    if let Err(error) = result {
                                        claims_interrupted = true;
                                        writer.fail(error);
                                    }
                                    deleted
                                }
                                Err(error) => {
                                    claims_interrupted = true;
                                    writer.fail(error);
                                    false
                                }
                            };
                            if !deleted {
                                deferred_fingerprints.push(pending);
                                // Discovery can admit this source again if its activity changes.
                                let cutoff = current_window_cutoff(writer.io.now());
                                if !writer.io.cancelled()
                                    && log.updated_at.is_none_or(|at| at >= cutoff)
                                {
                                    enqueue(&mut queue, log, WorkOrigin::Recovery);
                                }
                            }
                        }
                    }
                    Err(error) => {
                         let work = captured.clone();
                         let io = writer.io.clone();
                         if let Err(error) = store_task(writer.store, move |store| {
                              store.retry_source_fingerprint(&work, io.now(), false, || io.is_current_owner())
                          }).await {
                              claims_interrupted = true;
                              writer.fail(error);
                         }
                        deferred_fingerprints.push(captured);
                        writer.fail(anyhow::anyhow!("Source fingerprint task failed: {error}"));
                    },
                }
                if let Some(app) = app {
                    crate::insights_worker::announce_hygiene(app, &changed_key);
                }
            }
            title = titles.recv(), if !titles.is_closed() || !titles.is_empty() => {
                match title {
                    Some(TitleInput::Prepared(guard, title)) => {
                        finite_keys.insert(guard.key.clone());
                        let key = guard.key.clone();
                        let records = match writer.store_operation("title_refresh_session", move |store| {
                            store.session_records_for_session_keys(std::slice::from_ref(&key))
                        }).await {
                            Ok(records) => records,
                            Err(error) => { writer.fail(error); continue; }
                        };
                        let Some(mut record) = records.into_iter().next() else { continue; };
                        let previous = record.clone();
                        let changed = match (AgentKind::from_slug(&record.key.agent), title) {
                            (Some(agent), Some(title)) => apply_indexed_title(&mut record, &agent, title),
                            (Some(AgentKind::Codex), None) if guard.file_path() == Some(std::path::Path::new(&record.source_label)) => {
                                codex_titles::restore_transcript_title(&mut record).await
                            }
                            _ => false,
                        };
                        if !changed {
                            writer.outcomes.insert(record.key.clone(), AttemptOutcome::Accepted(Box::new(record), false));
                            continue;
                        }
                        let indexed_title = record.title.clone();
                        let title_source = record.title_source.clone();
                        let io = writer.io.clone();
                        let updated = writer.store_operation("save_title", move |store| {
                            if io.cancelled() {
                                return Ok(false);
                            }
                            store.update_session_title_if_current(&guard, indexed_title.as_deref(), title_source.as_deref())
                        }).await;
                        match writer.io.checked(StorageOperation::SessionIndex, updated) {
                            Ok(true) => {
                                writer.io.note_written(StorageOperation::SessionIndex);
                                let previous_map = HashMap::from([(previous.key.clone(), previous)]);
                                for (session, facets) in row_change_facets(std::slice::from_ref(&record), std::slice::from_ref(&record.key), &previous_map) {
                                    writer.io.report(session_lifecycle::Observation::RowChanged { session, facets, at: writer.io.now() }).await;
                                }
                                writer.outcomes.insert(record.key.clone(), AttemptOutcome::Accepted(Box::new(record), true));
                            }
                            Ok(false) => {}
                            Err(error) => writer.fail(error),
                        }
                    }
                    Some(TitleInput::Failed(error)) => writer.fail(error),
                    None => {}
                }
            }
            result = finalizers.join_next(), if !finalizers.is_empty() => {
                match result {
                    Some(Ok(Err(error))) => writer.fail(error),
                    Some(Err(error)) => writer.fail(anyhow::anyhow!("Repository refresh task failed: {error}")),
                    _ => {}
                }
            }
            batch = finite.recv(), if !finite_closed && queue.pending_len() <= PASS_PENDING_LIMIT - BATCH_SIZE => {
                match batch {
                    Some(mut batch) => {
                        batch.candidates.retain(|log| !admitted_pages.covers(log));
                        found += batch.candidates.len();
                        if let Some(app) = app.filter(|_| policy.progress) {
                            let status = app.state::<ScanController>().update(|status| {
                                status.read.total = found.max(completed);
                            });
                            let _ = app.emit(EVENT_PROGRESS, status);
                        }
                        for log in batch.candidates {
                            if queue.pending_len() < PASS_PENDING_LIMIT || queue.contains_pending(&identity(&log)) {
                                enqueue(&mut queue, log, WorkOrigin::Pass);
                            } else {
                                // First-run discovery must finish before its read gate opens.
                                // Reconciliation covers candidates beyond the memory budget.
                                overflow = true;
                                if writer.error.is_none() {
                                    writer.fail(anyhow::anyhow!("Session discovery exceeded its pending limit; reconciliation is required"));
                                }
                            }
                        }
                    }
                    None => finite_closed = true,
                }
            }
            batch = live.recv(), if !live.is_closed() || !live.is_empty() => {
                if let Some(batch) = batch {
                    for log in batch.candidates {
                        if queue.pending_live().count() < LIVE_PENDING_LIMIT || queue.contains_pending(&identity(&log)) { enqueue(&mut queue, log, WorkOrigin::Live); }
                        else { overflow = true; }
                    }
                }
            }
            batch = inbox.recv(&queue), if !probes.is_empty() || !hints.is_empty() || !inbox.is_empty() => {
                if let Some(batch) = batch {
                    for log in batch.candidates {
                        enqueue(&mut queue, log, WorkOrigin::Live);
                    }
                }
            }
            result = stamp_reads.join_next(), if !stamp_reads.is_empty() => {
                let stamps = result.and_then(Result::ok).flatten();
                let now = tokio::time::Instant::now();
                if !probing.contains(&AgentKind::OpenCode)
                    && controller.is_some_and(|controller| controller.opencode_schedule().admit_hint(now))
                    && opencode_poll.begin(stamps, now)
                {
                    dirty_agents.remove(&AgentKind::OpenCode);
                    spawn_agent_probe(&mut probes, &mut probing, &mut probe_agents, AgentKind::OpenCode, project_access.clone(), &inbox);
                }
            }
            result = probes.join_next_with_id(), if !probes.is_empty() => {
                let Some(result) = result else { continue; };
                let id = match &result { Ok((id, _)) => *id, Err(error) => error.id() };
                let agent = probe_agents.remove(&id).expect("each discovery probe has an owner");
                probing.remove(&agent);
                if agent == AgentKind::OpenCode {
                    let success = matches!(&result, Ok((_, true)));
                    opencode_poll.finish(success, tokio::time::Instant::now());
                    if !success && let Some(controller) = controller {
                        controller.opencode_schedule().retry_probe = Some(tokio::time::Instant::now() + Duration::from_secs(10));
                        controller.kick.notify_one();
                        dirty_agents.insert(agent);
                    }
                }
                match result {
                    Ok(_) => {
                        if agent != AgentKind::OpenCode && dirty_agents.remove(&agent) {
                            spawn_agent_probe(&mut probes, &mut probing, &mut probe_agents, agent, project_access.clone(), &inbox);
                        }
                    }
                    Err(error) => {
                        ::tracing::warn!(event = "scan_live_discovery_failed", error = %error);
                        overflow = true;
                    }
                }
            }
            result = hints.join_next(), if !hints.is_empty() => {
                let Some(result) = result else { continue; };
                match result.map_err(anyhow::Error::from).and_then(|result| result) {
                    Ok(agents) => for agent in agents {
                        if agent == AgentKind::OpenCode || probing.contains(&agent) { dirty_agents.insert(agent); }
                        else { spawn_agent_probe(&mut probes, &mut probing, &mut probe_agents, agent, project_access.clone(), &inbox); }
                    },
                    Err(error) => {
                        ::tracing::warn!(event = "scan_live_hint_failed", error = %error);
                        overflow = true;
                    }
                }
            }
            result = tasks.join_next_with_id(), if !tasks.is_empty() => {
                let Some(result) = result else { continue; };
                let id = match &result { Ok((id, _)) => *id, Err(error) => error.id() };
                let mut owner = owners.remove(&id).expect("each preparation task has an owner");
                match result {
                    Ok((_, PreparedTask::Identity(Ok(Some(description)), previous))) => {
                        let source_format = crate::analysis::source_format(description.log.agent_type, &description.log.source);
                        let key = description.key.clone();
                        match store_task(writer.store, move |store| {
                            store.session_source_is_allowed(&key, source_format)
                        }).await {
                            Ok(true) => {},
                            Ok(false) => { queue.release(&owner.key, owner.generation); continue; },
                            Err(error) => { writer.fail(error); queue.release(&owner.key, owner.generation); continue; },
                        }
                        let is_v2 = fingerprint::uses_bounded_admission(&description.log)
                            && source_format == antiburn_local::analysis::SourceFormat::OpenCodeSqliteV2;
                        let rank = (owner.activity, owner.key.clone(), is_v2);
                        let already_finite = finite_keys.contains(&description.key);
                        if owner.origin == WorkOrigin::Pass { finite_keys.insert(description.key.clone()); }
                        if selected.get(&description.key).is_some_and(|current| current.1 != owner.key &&
                            (current.2 && !is_v2 || current.2 == is_v2 &&
                             (owner.origin == WorkOrigin::Live && already_finite ||
                              already_finite && (current.0 > rank.0 || current.0 == rank.0 && current.1 < rank.1)))) {
                            queue.release(&owner.key, owner.generation);
                            continue;
                        }
                        selected.insert(description.key.clone(), rank);
                        let key = description.key.clone();
                        let label = indexed_source_label(&description.log, &description.key);
                        let source = physical_source(&description.log);
                        let fence = writer.write_fence;
                        let guard = match store_task(writer.store, move |store| {
                            store.begin_session_write_for_source_at(fence, &key, &label, &source)
                                .map(Arc::new)
                        }).await {
                            Ok(guard) => guard,
                            Err(error) => {
                                writer.fail(error);
                                queue.release(&owner.key, owner.generation);
                                continue;
                            }
                        };
                        if owner.origin == WorkOrigin::Pass {
                            writer.outcomes.entry(description.key.clone()).or_insert(AttemptOutcome::Failed);
                        }
                        let home = policy.home.clone();
                        let repository_policy = repository_policy.clone();
                        let store = writer.store.clone();
                        let cutoff = match owner.origin {
                            WorkOrigin::Pass => policy.cutoff,
                            WorkOrigin::Live => Some(current_window_cutoff(writer.io.now())),
                            WorkOrigin::Recovery => None,
                        };
                        // A live hint can arrive after Git checks the working directory.
                        let non_repository_cwds = non_repository_cwds
                            .as_ref()
                            .filter(|_| owner.origin == WorkOrigin::Pass && !owner.live)
                            .cloned();
                        let key = description.key.clone();
                        owner.session_key = Some(key.clone());
                        #[cfg(test)]
                        let hooks = policy.hooks.clone();
                        let handle = tasks.spawn(async move {
                            let policy = PreparationPolicy {
                                store: &store,
                                repository: &repository_policy,
                                non_repository_cwds: non_repository_cwds.as_deref(),
                            };
                            PreparedTask::Ready(prepare_description_with_read(description, home, previous, cutoff, policy,
                                #[cfg(test)] hooks,
                            ).await, guard, key)
                        });
                        owners.insert(handle.id(), owner);
                        continue;
                    }
                    Ok((_, PreparedTask::Ready(prepared, guard, key))) => {
                        if selected.get(&key).is_some_and(|current| current.1 != owner.key) {
                            queue.release(&owner.key, owner.generation);
                            if !finite_keys.contains(&key) && !owners.values().any(|owner| owner.session_key.as_ref() == Some(&key)) {
                                selected.remove(&key);
                            }
                            continue;
                        }
                        debug_assert_eq!(identity(&prepared.log), owner.key);
                        if let Some(previous) = prepared.previous {
                            writer.previous_records.insert(previous.key.clone(), previous);
                        }
                        let (outcome, deferral) = match prepared.outcome {
                            PreparationOutcome::ProjectDeferred { record, changed, path, access } => {
                                let checkout = prepare::tracks_pi_checkout(&record)
                                    .then_some(crate::store::model::PiCheckoutCheck::Deferred);
                                (
                                    PreparationOutcome::Accepted { record, changed, checkout },
                                    repositories::reportable_project_deferral(&path, access).map(Some),
                                )
                            }
                            outcome @ PreparationOutcome::Accepted { .. } => (outcome, Some(None)),
                            outcome => (outcome, None),
                        };
                        let parsed_key = match &outcome {
                            PreparationOutcome::Accepted { record, .. } => Some(&record.key),
                            PreparationOutcome::Rejected(key) | PreparationOutcome::ExcludedRepository(key, _) => Some(key),
                            _ => None,
                        };
                        let was_admitted = policy.progress && matches!(writer.outcomes.get(&key), Some(AttemptOutcome::Accepted(..)));
                        if parsed_key.is_some_and(|parsed| parsed != &key) {
                            writer.fail(anyhow::anyhow!("Session identity changed during preparation"));
                        } else {
                            if owner.origin == WorkOrigin::Pass {
                                gate.ignored += prepared.gate.ignored;
                                gate.subagent += prepared.gate.subagent;
                            }
                            match outcome {
                                PreparationOutcome::Accepted { record, changed, checkout } => {
                                    writer.evidence_agents = agents::evidence_cohort().iter().copied().filter(|agent| *agent == record.key.agent).collect();
                                    let committed = writer.commit_with_incarnation(
                                        &guard, &record, changed, Some(&prepared.log.source), checkout,
                                    ).await;
                                    if committed.is_some() && owner.origin == WorkOrigin::Pass
                                        && fingerprint::uses_bounded_admission(&prepared.log)
                                        && let Some(at) = owner.activity
                                    {
                                        admitted_pages.remember(&owner.key, at);
                                    }
                                    if committed.is_some() && fingerprint::uses_bounded_admission(&prepared.log)
                                        && (changed || record.source_fingerprint.is_none())
                                    {
                                        check_fingerprints = true;
                                    }
                                    if let (Some(incarnation), Some(deferral)) = (committed, deferral)
                                        && record.key.environment_key == "native"
                                    {
                                        project_deferrals.insert(record.key.clone(), (incarnation, deferral));
                                    }
                                }
                                PreparationOutcome::Rejected(key) => { writer.delete_rejected(&guard, &key, None).await; }
                                PreparationOutcome::ExcludedRepository(key, group) => {
                                    writer.delete_rejected(&guard, &key, Some(group)).await;
                                }
                                PreparationOutcome::ProjectDeferred { .. } => unreachable!(),
                                PreparationOutcome::OutsideWindow | PreparationOutcome::Skipped => {
                                    if matches!(outcome, PreparationOutcome::OutsideWindow)
                                        && !writer.io.cancelled()
                                    {
                                        match folder_evidence::discard_outside_window(
                                            writer.store, &prepared.log, &key, guard.clone(),
                                        ).await {
                                            #[cfg(feature = "cloud")]
                                            Ok(true) => writer.folder_counts_dirty = true,
                                            Ok(_) => {}
                                            Err(error) => writer.fail(error),
                                        }
                                    }
                                    if owner.origin == WorkOrigin::Pass { writer.outcomes.remove(&key); }
                                }
                            }
                        }
                        if !finite_keys.contains(&key) {
                            writer.outcomes.remove(&key);
                            if !owners.values().any(|owner| owner.session_key.as_ref() == Some(&key)) { selected.remove(&key); }
                            writer.previous_records.remove(&key);
                        }
                        if policy.progress {
                            let accepted = matches!(writer.outcomes.get(&key), Some(AttemptOutcome::Accepted(..)));
                            admitted.set(&key, was_admitted, accepted);
                        }
                    }
                    Ok((_, PreparedTask::Identity(Ok(None), _))) => {}
                    Ok((_, PreparedTask::Identity(Err(error), _))) => writer.fail(error),
                    Err(error) => writer.fail(anyhow::anyhow!("Session preparation task failed: {error}")),
                }
                queue.release(&owner.key, owner.generation);
                if owner.origin == WorkOrigin::Pass { completed += 1; }
            }
            _ = poll.tick() => {
                if let Some(app) = app {
                    if !draining_poll && scheduled_scanning_allowed(app) {
                        let now = tokio::time::Instant::now();
                        if dirty_agents.contains(&AgentKind::OpenCode) && !probing.contains(&AgentKind::OpenCode)
                            && app.state::<ScanController>().opencode_schedule().admit_hint(now) {
                            dirty_agents.remove(&AgentKind::OpenCode);
                            spawn_agent_probe(&mut probes, &mut probing, &mut probe_agents, AgentKind::OpenCode, project_access.clone(), &inbox);
                        }
                        if hints.is_empty() && let Some(burst) = app.state::<ScanController>().take_live_hints() {
                            spawn_live_hints(&mut hints, app.clone(), burst, inbox.other_sender.clone());
                        }
                        if now >= next_probe {
                            check_fingerprints = true;
                            next_probe = now + Duration::from_secs(10);
                            if stamp_reads.is_empty() && !probing.contains(&AgentKind::OpenCode) {
                                stamp_reads.spawn_blocking(live_poll::opencode_stamps);
                            }
                        }
                    }
                    if policy.progress && last_progress.elapsed() >= READ_PROGRESS_THROTTLE {
                        let status = app.state::<ScanController>().update(|status| {
                            status.phase = ScanPhase::Reading;
                            status.read = ReadProgress { completed, total: found.max(completed) };
                            admitted.publish(status, &gate);
                        });
                        let _ = app.emit(EVENT_PROGRESS, status);
                        last_progress = Instant::now();
                    }
                }
            }
        }
    }
    // The watcher burst remains with the idle scheduler. Poll-only work needs
    // reconciliation if the finite owner stops before it commits.
    if let Some(controller) = controller {
        let needs_reconciliation = overflow
            || (!queue.is_empty() || !probes.is_empty() || !hints.is_empty() || !inbox.is_empty())
                && !controller.has_pending_burst();
        if writer.storage_busy() && !writer.io.cancelled() {
            // A later scan can see already-saved sessions as unchanged.
            // Keep the repository refresh that those writes still need.
            if writer.list_changed || needs_reconciliation {
                controller.schedule_full_retry();
            }
        } else if needs_reconciliation {
            controller.request(ScanTrigger::WatcherOverflow);
        }
    }
    tasks.abort_all();
    fingerprints.abort_all();
    while fingerprints.join_next().await.is_some() {}
    if writer.storage_busy() {
        claims_interrupted |= !fingerprint_keys.is_empty();
    } else if !fingerprint_keys.is_empty() || !deferred_fingerprints.is_empty() {
        let io = writer.io.clone();
        let cleanup = store_task(writer.store, move |store| {
            let mut errors = Vec::new();
            for pending in fingerprint_keys.values() {
                if let Err(error) = store
                    .retry_source_fingerprint(pending, io.now(), true, || io.is_current_owner())
                {
                    errors.push(error);
                }
            }
            for pending in &deferred_fingerprints {
                if let Err(error) = store
                    .defer_source_fingerprint_retry(pending, io.now(), || io.is_current_owner())
                {
                    errors.push(error);
                }
            }
            Ok(errors)
        })
        .await;
        match cleanup {
            Ok(errors) => {
                claims_interrupted |= !errors.is_empty();
                for error in errors {
                    writer.fail(error);
                }
            }
            Err(error) => {
                claims_interrupted = true;
                writer.fail(error);
            }
        }
    }
    if claims_interrupted && let Some(controller) = controller {
        controller
            .fingerprint_claims_interrupted
            .store(true, Ordering::Release);
    }
    for (_, owner) in owners {
        queue.release(&owner.key, owner.generation);
    }
    #[cfg(test)]
    if let (Some(hooks), Some(key)) = (policy.hooks.as_ref(), project_deferrals.keys().next()) {
        hooks
            .wait_for_label(
                &key.session_id,
                prepare::PreparationStage::DeferralPublication,
            )
            .await;
    }
    let mut superseded_project_deferrals = None;
    if !project_deferrals.is_empty() {
        let pending = Arc::new(PendingProjectDeferrals {
            policy_generation: repository_policy.generation,
            changes: project_deferrals,
            source_refresh: policy.source_refresh.is_some(),
            publication: Mutex::new(()),
        });
        match save_project_deferrals(controller, writer, &pending).await {
            Ok(None | Some(RepositoryPolicyPublishOutcome::Published)) => {}
            Ok(Some(RepositoryPolicyPublishOutcome::Superseded)) => {
                superseded_project_deferrals = Some(if pending.source_refresh {
                    pending.changes.keys().cloned().collect()
                } else {
                    HashSet::new()
                });
            }
            Err(error) => writer.fail(error),
        }
    }
    // Individual writes commit during the pass. Notify readers once, including
    // when cancellation or a later failure leaves some writes committed.
    #[cfg(feature = "cloud")]
    if std::mem::take(&mut writer.folder_counts_dirty) {
        writer.io.folder_counts_changed();
    }
    let mut records = Vec::new();
    let mut changed = Vec::new();
    let mut rejected = Vec::new();
    for (key, outcome) in &writer.outcomes {
        if !finite_keys.contains(key) {
            continue;
        }
        match outcome {
            AttemptOutcome::Accepted(record, refreshed) => {
                records.push((**record).clone());
                if *refreshed {
                    changed.push(key.clone());
                }
            }
            AttemptOutcome::Rejected => rejected.push(key.clone()),
            AttemptOutcome::Failed => {}
        }
    }
    records.sort_by(|left, right| left.key.cmp(&right.key));
    changed.sort();
    rejected.sort();
    Described {
        records,
        rejected,
        changed,
        list_changed: writer.list_changed,
        gate,
        superseded_project_deferrals,
    }
}

fn spawn_live_hints(
    hints: &mut JoinSet<anyhow::Result<BTreeSet<AgentKind>>>,
    app: AppHandle,
    burst: watch::WatchBurst,
    sender: mpsc::Sender<DiscoveryBatch>,
) {
    hints.spawn(async move {
        let store = app.state::<Store>();
        let home = home_dir().unwrap_or_default();
        let work = scoped::classify_store_burst(&store, home.clone(), burst.paths.clone()).await?;
        report_touched(
            &app,
            &store,
            &mut AnonymousLedger::default(),
            &scoped::ScopedWork {
                sessions: work.sessions.clone(),
                ..Default::default()
            },
        )
        .await;
        let logs = store_task(&store, move |store| {
            let mut logs = Vec::new();
            for key in &work.sessions {
                let record = match store.session_record_by_activity_key(key) {
                    Ok(Some(record)) => record,
                    Ok(None) => continue,
                    Err(error) => {
                        ::tracing::warn!(event = "scan_live_source_lookup_failed", error = %error);
                        continue;
                    }
                };
                let Some(agent) = AgentKind::from_slug(&record.key.agent) else {
                    continue;
                };
                let path = PathBuf::from(record.source_label);
                if let Some(log) = scoped::live_file_log(agent, path) {
                    logs.push(log);
                }
            }
            logs.extend(scoped::direct_live_logs(
                &burst.paths,
                &home,
                &work.sessions,
            ));
            Ok(logs)
        })
        .await?;
        for log in logs {
            if sender
                .send(DiscoveryBatch {
                    agent: log.agent_type,
                    candidates: vec![log],
                    complete: false,
                })
                .await
                .is_err()
            {
                return Ok(BTreeSet::new());
            }
        }
        Ok(work
            .agents
            .into_iter()
            .chain(work.db_agents)
            .chain(work.quiet_agents)
            .chain(work.title_agents)
            .collect())
    });
}

pub(crate) fn project_access_snapshot(
    store: &Store,
    policy: &RepositoryPolicySnapshot,
) -> ProjectAccessSnapshot {
    let store = store.clone();
    let generation = policy.generation;
    ProjectAccessSnapshot::new(policy.granted_dirs.clone(), move || {
        store
            .repository_policy_is_current(generation)
            .unwrap_or(false)
    })
}

/// Watcher bursts and live polls need active sessions. The scheduled pass
/// checks the full retention window, including edits to older rows.
async fn scheduled_probe(
    app: &AppHandle,
    now: i64,
    legacy_window: Option<i64>,
    sender: mpsc::Sender<DiscoveryBatch>,
) -> OpenCodeResult {
    let controller = app.state::<ScanController>();
    if !controller
        .opencode_schedule()
        .admit_hint(tokio::time::Instant::now())
    {
        controller.kick.notify_one();
        return OpenCodeResult::Deferred;
    }
    let success = probe_opencode(now, legacy_window, sender).await;
    if !success {
        controller.opencode_schedule().retry_probe =
            Some(tokio::time::Instant::now() + Duration::from_secs(10));
        controller.kick.notify_one();
    }
    OpenCodeResult::Probe(success)
}

async fn probe_opencode(
    now: i64,
    legacy_window: Option<i64>,
    sender: mpsc::Sender<DiscoveryBatch>,
) -> bool {
    let explorer = antiburn_local::discovery::agents::opencode::OpenCodeExplorer;
    explorer
        .probe_recent_batches(
            now,
            ACTIVE_SESSION_WINDOW_SECS,
            legacy_window,
            BATCH_SIZE,
            sender,
        )
        .await
}

fn spawn_agent_probe(
    probes: &mut JoinSet<bool>,
    probing: &mut BTreeSet<AgentKind>,
    probe_agents: &mut HashMap<Id, AgentKind>,
    agent: AgentKind,
    access: ProjectAccessSnapshot,
    inbox: &ProbeInbox,
) {
    probing.insert(agent);
    let sender = inbox.sender(agent);
    let handle = probes.spawn(async move {
        if agent == AgentKind::OpenCode {
            return probe_opencode(unix_now(), Some(CURRENT_WINDOW_SECS), sender).await;
        }
        Explorers::DISK
            .discover_recent_batches_for_agents_with_project_access(
                &[agent],
                unix_now(),
                CURRENT_WINDOW_SECS,
                BATCH_SIZE,
                access,
                sender,
            )
            .await;
        true
    });
    probe_agents.insert(handle.id(), agent);
}

#[cfg(test)]
#[path = "tests_owner.rs"]
mod tests;

#[cfg(test)]
#[path = "owner_v2_tests.rs"]
mod v2_tests;
