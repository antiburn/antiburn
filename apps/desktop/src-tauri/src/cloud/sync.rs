//! Session upload scheduling. One worker owns capture turns and policy writes.
//! Renderers supply explicit consent and read scoped status. They do not own
//! capture turns or retries.

use super::{
    Controller, DestinationBinding, Folder, auth, capture,
    engine::{Engine, RequestAuthority, SharedEngine},
    ensure_cloud_setup, file_sources, now, upload,
};
use crate::session_folder_paths::SessionFolderPaths;
#[cfg(test)]
use crate::store::cloud_capture::SourceKind;
use crate::store::{
    Store,
    cloud_capture::{
        SourceSelection,
        sync::{
            Job, JobState, MAX_RECORDED_PROJECT_PATH_BYTES, MAX_SYNC_PROJECT_BINDINGS,
            MAX_SYNC_PROJECT_PATHS, MAX_SYNC_SOURCE_ROOTS, ONGOING_CONSENT_VERSION, Policy,
            ProjectSelection,
        },
    },
};
use antiburn_cloud_capture::{
    CaptureSourceKind, CaptureState, Error as CaptureError, FinalizationReplay, QueueEntry,
    TransportError, UploadAttempt,
};
#[cfg(all(test, unix))]
use antiburn_cloud_capture::{Limits, MetadataSections, discover_claude, discover_opencode};
use antiburn_local::discovery::agents::codex::CodexThreadState;
use serde::{Deserialize, Serialize};
use std::{
    cell::Cell,
    collections::{BTreeMap, BTreeSet, HashSet, VecDeque},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant},
};
use tauri::Manager;
use tokio::sync::Notify;

#[path = "backfill_progress.rs"]
mod backfill_progress;
mod device_upload;
mod discovery;
mod folder_move;
#[path = "git_checkout.rs"]
mod git_checkout;
mod preparation_recovery;
mod project_directories;
mod repository_capture;
mod repository_policy;
mod runtime_progress;
mod saved_captures;
mod saved_work;
mod scheduler_tick;
pub(crate) mod session_sync;
mod size_recovery;
mod status_query;
mod transfer_progress;
use repository_policy::{
    has_folders, revoke_repository, saved_folders, saved_team_folder_id, team_policy_status,
};
use session_sync::record_status;
use status_query::emit_status;

use backfill_progress::{BackfillProgress, SourceProblem, UploadProgress};
#[cfg(all(test, unix, debug_assertions))]
use discovery::legacy_file_observation;
use discovery::{DiscoveryCursor, Selection, check_retry_observation};
#[cfg(all(test, unix))]
use discovery::{discover_policy, discover_policy_page, discover_root};
pub(super) use discovery::{discover_root_page, metadata_limits, source_observation};
use folder_move::{verify_project_move, verify_project_move_to_new_policy};
#[cfg(all(test, unix, debug_assertions))]
use preparation_recovery::SavedRetries;
#[cfg(all(test, unix))]
use preparation_recovery::retry_saved_jobs;
use preparation_recovery::{SavedRetry, empty_preparation, entry_for_job, saved_retry};
use project_directories::{exact_project_directories, validate_project_directories};
use saved_captures::{
    can_restore_reservation, check_job_codex_state, check_saved_codex_eligibility,
    read_upload_codex_thread, restore_jobs, saved_job_paths_allowed, waiting_project_directories,
};
use saved_work::{SyncWork, change_saved_upload_work};
pub(super) use scheduler_tick::start;
use transfer_progress::{Progress, UploadTransfer, saved_transfer_progress};
use upload::FinalizationRecovery;

const RESERVATION_RETRY_DELAY: Duration = Duration::from_secs(15);
const INTEGRITY_POLL_DELAY: Duration = Duration::from_secs(5);
const FINALIZATION_PROBE_LIMIT: u8 = 3;
const ROUTE_DENIAL_RETRY_DELAY: Duration = Duration::from_secs(60);

/// Explicit full session content confirmation for initial and future sessions.
/// Old source selections and upload preferences cannot deserialize as consent.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Consent {
    version: String,
    account_id: String,
    destination_id: String,
    selected_sources: Vec<SourceSelection>,
    projects: Vec<ProjectSelection>,
    /// Full confirmed UI group snapshot. Only roots and projects grant admission.
    project_choices: BTreeMap<String, bool>,
    full_content: bool,
    ongoing: bool,
    attachments: bool,
    move_from: Option<MoveFrom>,
}

/// One Settings change. Adding projects requires a new full session confirmation.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProjectChange {
    account_id: String,
    destination_id: String,
    group_id: String,
    selected: bool,
    projects: Vec<ProjectSelection>,
    folder_paths: Vec<String>,
    expected_policy_revision: String,
    /// For a move, revoke only these exact saved selections.
    expected_removals: Option<Vec<ProjectSelection>>,
    move_from: Option<MoveFrom>,
}

/// The source workspace and its policy revision after the move's removal step.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct MoveFrom {
    destination_id: String,
    policy_revision: String,
}

/// Confirm the exact saved folder list and any explicit additions for one Team.
/// This confirmation never authorizes old jobs from a different membership.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct TeamConfirmation {
    account_id: String,
    destination_id: String,
    expected_policy_revision: String,
    folder_paths: Vec<String>,
    #[serde(default)]
    additions: BTreeMap<String, Vec<ProjectSelection>>,
}

/// Closed upload outcomes. Byte progress alone never reports acceptance.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub(crate) enum State {
    #[default]
    ConsentRequired,
    Ready,
    Syncing,
    Paused,
    Offline,
    ReauthRequired,
    UploadUnavailable,
    RouteDenied,
    Fenced,
    Interrupted,
    StorageUnavailable,
}

/// Account-bound renderer state. It contains no capture IDs, payload, signed
/// URLs, service diagnostics, credentials, or authority to read content.
#[derive(Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Status {
    status: State,
    /// Counts and progress are current only when the complete storage read succeeds.
    storage_known: bool,
    account_id: Option<String>,
    destination_id: Option<String>,
    consent_version: Option<String>,
    policy_revision: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    team_statuses: Vec<Status>,
    #[serde(skip_serializing_if = "Option::is_none")]
    workspace_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    saved_folders: Option<Vec<SavedFolder>>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    repository_group_ids: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    repository_folders: Vec<repository_policy::RepositoryFolder>,
    #[serde(skip_serializing_if = "Option::is_none")]
    exact_projects: Option<Vec<ProjectSelection>>,
    /// Current Team eligibility is verified, but saved folder consent is stale.
    folder_confirmation_required: bool,
    device_upload_enabled: bool,
    paused: bool,
    source_confirmation_required: bool,
    /// At least one saved job can be retried for this exact destination.
    retry_available: bool,
    /// Desktop still has a requested sweep for this saved policy.
    backfill_in_progress: bool,
    /// The explicit scan still has discovery, upload, or automatic verification work.
    full_sync_in_progress: bool,
    /// Normal discovery or resumable saved work remains, even without scan counters.
    background_sync_in_progress: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    upload_progress: Option<UploadProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    background_progress: Option<UploadProgress>,
    #[serde(skip_serializing_if = "Option::is_none")]
    upload_transfer: Option<UploadTransfer>,
    selected_sources: Vec<SourceSelection>,
    projects: Vec<ProjectSelection>,
    project_choices: BTreeMap<String, bool>,
    queued_count: u32,
    interrupted_count: u32,
    recovery_required_count: u32,
    /// Saved jobs the current scheduler can advance without an explicit Retry.
    #[serde(skip_serializing_if = "Option::is_none")]
    automatic_recovery_count: Option<u32>,
    fenced_count: u32,
    accepted_count: u32,
    suppressed_count: u32,
    progress: Progress,
}

impl Status {
    fn with_device_upload_enabled(mut self, enabled: bool) -> Self {
        self.apply_device_upload_enabled(enabled);
        self
    }

    fn apply_device_upload_enabled(&mut self, enabled: bool) {
        self.device_upload_enabled = enabled;
        self.retry_available &= enabled;
        self.backfill_in_progress &= enabled;
        self.full_sync_in_progress &= enabled;
        self.background_sync_in_progress &= enabled;
        if !enabled {
            self.upload_progress = None;
            self.background_progress = None;
            self.upload_transfer = None;
            self.automatic_recovery_count = None;
        }
        if !enabled && self.consent_version.is_some() {
            self.paused = true;
            if !matches!(
                self.status,
                State::StorageUnavailable | State::ReauthRequired
            ) {
                self.status = State::Paused;
            }
        }
        for team in &mut self.team_statuses {
            team.apply_device_upload_enabled(enabled);
        }
    }
}

/// One exact saved folder that the renderer can confirm or turn off without discovery.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SavedFolder {
    group_id: String,
    path: String,
}

/// Memory-only scheduling hints. Durable policy, jobs, and spool entries remain
/// authoritative after restart. Each bounded discovery page stays until drained.
#[derive(Default)]
struct Runner {
    /// Team destination verified for this turn. None is the Personal runner.
    team: Option<(String, String)>,
    candidates: VecDeque<Selection>,
    /// Last SQLite row checked for work that is not in the current source page or spool.
    saved_job_cursor: i64,
    /// This turn paged through saved jobs without advancing discovery or transfer.
    saved_job_page_only: bool,
    /// Rotate due reservation retries with fresh selections for this destination.
    reservation_cursor: Option<String>,
    next_reconcile: Option<Instant>,
    next_reservation: Option<Instant>,
    route_denied_until: Option<Instant>,
    /// Bound retries of saved requests without delaying unrelated captures.
    retry_deadlines: BTreeMap<String, (Instant, upload::Failure)>,
    /// A local admission failure applies only to the version checked before reservation.
    blocked_selection_versions: BTreeMap<String, String>,
    size_rejections: BTreeMap<String, size_recovery::SizeRejection>,
    codex_state_waits: BTreeMap<String, Instant>,
    codex_discard_retries: BTreeMap<String, Instant>,
    receipt_retry_at: BTreeMap<String, Instant>,
    /// A successful capability lookup did not advertise this saved job's format.
    unsupported_saved_uploads: BTreeSet<String>,
    /// Rejections of both the saved request and its recovery. Stop probing a
    /// persistent fence until the user retries, signs in again, or restarts.
    conflict_attempts: BTreeMap<String, u8>,
    /// Skip a replay after seeing a successful submission under this sign-in.
    finalization_submissions: BTreeSet<String>,
    /// Bind the replay budget to the durable attempt. Status can save a
    /// replacement even if its follow-up read fails.
    finalization_replays: BTreeMap<String, (Option<UploadAttempt>, FinalizationRecovery)>,
    /// The first observed or last reconciled grant for this route.
    retry_grant: Option<RetryGrant>,
    binding: Option<(String, String, Option<String>, String)>,
    discovery_cursor: Option<DiscoveryCursor>,
    /// An unfinished listing cannot prove that a source is missing.
    refresh_coverage_incomplete: bool,
    tree_inventory: Option<(usize, super::file_sources::TreeScan)>,
    waiting_inventory: Option<(String, super::file_sources::TreeScan)>,
    continue_discovery: bool,
    /// A confirmed chunk yields its worker permit before the next ready capture.
    continue_upload: bool,
    backfill_revision: Option<String>,
    backfill_progress: Option<BackfillProgress>,
    /// Keep explicit run ownership until its scheduled uploads and verification drain.
    full_sync_pending: bool,
    background_progress: Option<BackfillProgress>,
    /// The normal sweep has read a page that has not drained through its final cursor.
    background_page: bool,
    backfill_page: bool,
    /// Give backfill a discovery turn before another integrity poll, even if the
    /// time between scheduler turns exceeds the poll delay.
    backfill_discovery_due: bool,
    cursor: Option<String>,
    next_integrity_poll: Option<Instant>,
    discovery_blocked: bool,
    /// A failed provider read or capability lookup cannot advance discovery now.
    /// This hint affects status only, not scheduling or upload admission.
    discovery_unavailable: bool,
    unsupported_format: bool,
    state: State,
    last_status: Option<Status>,
    last_status_origin: Option<String>,
    repository_migration: Option<(String, Instant)>,
}

enum DiscoveryRefresh {
    Unchanged,
    ReadPage,
    YieldedDiscoverySlice,
}

struct RetryGrant {
    account_id: String,
    destination_id: String,
    grant_id: String,
}

const DEVICE_PAUSE_PENDING: u64 = 1;
const DEVICE_WRITE_FAILED: u64 = 2;
const DEVICE_FENCE_FLAGS: u64 = DEVICE_PAUSE_PENDING | DEVICE_WRITE_FAILED;

/// Controller-owned wakeup and content fence. Pause invalidates sensitive work
/// before waiting for the shared blocking permit.
#[derive(Default)]
pub(super) struct Scheduler {
    wake: Arc<Notify>,
    pub generation: AtomicU64,
    // The low bits record a pending Pause or a failed write. Both stop uploads,
    // but only a pending Pause blocks Resume. The high bits identify each Pause.
    device_pause: AtomicU64,
    runner: Mutex<Runner>,
    team_runners: Mutex<BTreeMap<(String, String), Runner>>,
    team_cursors: Mutex<scheduler_tick::TeamTurnCursors>,
    published_status: Mutex<PublishedStatus>,
    session_transfer: Mutex<Option<session_sync::ActiveTransfer>>,
    session_workspaces: Mutex<Option<session_sync::WorkspaceEvidence>>,
    session_workspace_timeout: Mutex<Option<session_sync::WorkspaceTimeout>>,
}

/// Keep the latest complete worker result for each destination in one account
/// generation. Readers still check the saved policy revision before using it.
#[derive(Default)]
struct PublishedStatus {
    generation: u64,
    destinations: BTreeMap<String, Status>,
}

impl PublishedStatus {
    fn record(&mut self, generation: u64, status: &Status) {
        let Some(id) = status.destination_id.as_ref() else {
            return;
        };
        if self.generation != generation {
            self.generation = generation;
            self.destinations.clear();
        }
        let mut status = status.clone();
        status.team_statuses.clear();
        self.destinations.insert(id.clone(), status);
    }

    fn get(
        &self,
        generation: u64,
        account_id: &str,
        destination_id: &str,
        revision: Option<&str>,
    ) -> Option<&Status> {
        if self.generation != generation {
            return None;
        }
        self.destinations.get(destination_id).filter(|status| {
            status.account_id.as_deref() == Some(account_id)
                && status.policy_revision.as_deref() == revision
        })
    }
}

impl Scheduler {
    fn device_admission_open(&self) -> bool {
        self.device_pause.load(Ordering::Acquire) & DEVICE_FENCE_FLAGS == 0
    }

    fn fence_device_uploads(&self) -> u64 {
        let next_pause = |value: u64| {
            (value & !DEVICE_FENCE_FLAGS).wrapping_add(DEVICE_FENCE_FLAGS + 1)
                | DEVICE_PAUSE_PENDING
        };
        let previous = self
            .device_pause
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                Some(next_pause(value))
            })
            .expect("device pause always advances");
        self.generation.fetch_add(1, Ordering::AcqRel);
        next_pause(previous)
    }

    /// Clear a fence only after its own durable write succeeds.
    fn confirm_device_switch(&self, expected: u64) -> bool {
        self.device_pause
            .compare_exchange(
                expected,
                expected & !DEVICE_FENCE_FLAGS,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
    }

    /// Keep uploads fenced without marking a failed write as a pending Pause.
    fn fail_device_switch(&self, expected: u64) {
        let _ = self.device_pause.compare_exchange(
            expected,
            (expected & !DEVICE_FENCE_FLAGS) | DEVICE_WRITE_FAILED,
            Ordering::AcqRel,
            Ordering::Acquire,
        );
    }

    fn allows_device_resume(&self, expected: u64) -> bool {
        expected & DEVICE_PAUSE_PENDING == 0
            && self.device_pause.load(Ordering::Acquire) == expected
    }

    /// Read the saved preference only if no local fence blocks uploads.
    pub(super) fn device_upload_enabled(&self, store: &Store) -> Result<bool, String> {
        if !self.device_admission_open() {
            return Ok(false);
        }
        store
            .cloud_device_upload_enabled()
            .map_err(|_| "Could not read Cloud upload controls.".into())
    }
}

/// Rotate among ready Team destinations. Each turn needs fresh membership proof.
fn turn_team_workspace(
    app: &tauri::AppHandle,
    store: &Store,
    engine: &mut impl RequestAuthority,
    host: &mut capture::Host,
    cache: &mut super::projects::Cache,
    fences: (&dyn Fn() -> bool, &dyn Fn() -> bool),
    regular_tick: bool,
) -> Result<bool, String> {
    let (current, account_current) = fences;
    let controller = app.state::<Controller>();
    let Some(session) = engine
        .with_engine(|engine| engine.session().cloned())
        .map_err(|_| "Cloud is unavailable.")?
    else {
        return Ok(false);
    };
    let mut runners = controller
        .sync
        .team_runners
        .lock()
        .map_err(|_| "Cloud sync is unavailable.")?;
    if !regular_tick && !runners.values().any(Runner::discovery_continuation_due) {
        return Ok(false);
    }
    let policies = store
        .saved_team_sync_policies(
            &session.user.id,
            &session.workspace.id,
            &session.resource,
            &session.iss,
        )
        .map_err(|_| "Could not read team folder consent.")?;
    if !policies.iter().any(|policy| {
        policy.membership_generation.is_some() && !policy.paused && has_folders(policy)
    }) {
        runners.clear();
        return Ok(false);
    }
    let binding = DestinationBinding {
        account_id: session.user.id.clone(),
        destination_id: session.workspace.id.clone(),
    };
    let engine_generation = engine
        .with_engine(|engine| engine.generation)
        .map_err(|_| "Cloud is unavailable.")?;
    let eligible = engine.eligible_workspaces(&binding, account_current);
    if !current() {
        return Ok(false);
    }
    if eligible.is_err() {
        // A Personal continuation must not repeat a failed Team proof.
        for runner in runners.values_mut() {
            runner.continue_discovery = false;
            runner.continue_upload = false;
        }
    }
    let mut destinations = verified_team_turns(
        &policies,
        &session,
        &mut runners,
        eligible.as_deref().map_err(|error| *error),
        |status| {
            if current() {
                emit_status(
                    app,
                    engine_generation,
                    status.with_device_upload_enabled(true),
                );
            }
        },
    );
    if !regular_tick {
        destinations.retain(|policy| {
            runners
                .get(&(session.user.id.clone(), policy.destination_id.clone()))
                .is_some_and(Runner::discovery_continuation_due)
        });
    }
    let policy = controller
        .sync
        .team_cursors
        .lock()
        .map_err(|_| "Cloud sync is unavailable.")?
        .next(&destinations, regular_tick);
    let Some(policy) = policy else {
        return Ok(false);
    };
    let Some(generation) = &policy.membership_generation else {
        return Ok(false);
    };
    let runner = runners
        .entry((session.user.id.clone(), policy.destination_id.clone()))
        .or_default();
    let team = (policy.destination_id.clone(), generation.clone());
    if runner.team.as_ref() != Some(&team) {
        *runner = Runner {
            team: Some(team),
            ..Runner::default()
        };
    }
    let proof = eligible.as_deref().ok().and_then(|entries| {
        TeamTurnProof::for_policy(&session, engine_generation, policy, entries)
    });
    let failed = runner
        .turn(
            store,
            host,
            engine,
            current,
            (account_current, proof),
            cache,
        )
        .is_err();
    if !runner.should_report_turn(regular_tick, failed) {
        return Ok(runners.values().any(Runner::discovery_continuation_due));
    }
    let live = runner.report_status(store, host, engine, failed, account_current, |_| {});
    let same_grant = engine
        .with_engine(|engine| {
            engine
                .session()
                .is_some_and(|active| active.same_grant(&session))
        })
        .map_err(|_| "Cloud is unavailable.")?;
    if current() && same_grant {
        emit_status(
            app,
            engine_generation,
            team_policy_status(policy, Some(live), eligible.as_deref().ok())
                .with_device_upload_enabled(true),
        );
    }
    Ok(runners.values().any(Runner::discovery_continuation_due))
}

/// A failed lookup is not evidence of removal. Keep scheduling state only for
/// the saved Team binding, but do not return any Team to run without fresh proof.
fn verified_team_turns<'a>(
    policies: &'a [Policy],
    session: &auth::Session,
    runners: &mut BTreeMap<(String, String), Runner>,
    eligible: Result<&[auth::EligibleWorkspace], auth::Failure>,
    mut publish: impl FnMut(Status),
) -> Vec<&'a Policy> {
    let destinations = policies
        .iter()
        .filter(|policy| {
            !policy.paused
                && has_folders(policy)
                && eligible.is_ok_and(|entries| team_has_proof(policy, entries))
        })
        .collect::<Vec<_>>();
    runners.retain(|(account, id), runner| {
        if account != &session.user.id {
            return false;
        }
        if destinations
            .iter()
            .any(|policy| &policy.destination_id == id)
        {
            return true;
        }
        if let Some(policy) = policies.iter().find(|policy| &policy.destination_id == id) {
            if let Err(error) = eligible
                && !policy.paused
                && has_folders(policy)
                && runner.team.as_ref().is_some_and(|(team, generation)| {
                    team == id && Some(generation) == policy.membership_generation.as_ref()
                })
            {
                let live = runner.last_status.clone().filter(|_| {
                    runner.last_status_origin.as_deref() == Some(&session.resource)
                        && runner.has_retry_grant(session, id)
                });
                let status = runner.backfill_status(
                    team_lookup_failed(policy, live, error),
                    Some(&session.grant_id),
                );
                runner.last_status = Some(status.clone());
                publish(status);
                return true;
            }
            publish(team_policy_status(policy, None, eligible.ok()));
        }
        false
    });
    destinations
}

fn team_has_proof(policy: &Policy, entries: &[auth::EligibleWorkspace]) -> bool {
    policy
        .membership_generation
        .as_ref()
        .is_some_and(|generation| {
            entries.iter().any(|entry| {
                entry.workspace.kind == auth::WorkspaceKind::Team
                    && entry.workspace.id == policy.destination_id
                    && entry.membership_generation.as_ref() == Some(generation)
            })
        })
}

/// Reuse the selected Team's membership only within the turn that fetched it.
struct TeamTurnProof<'a> {
    session: &'a auth::Session,
    engine_generation: u64,
    policy: &'a Policy,
}

impl<'a> TeamTurnProof<'a> {
    /// Create proof only for the selected destination and membership generation.
    fn for_policy(
        session: &'a auth::Session,
        engine_generation: u64,
        policy: &'a Policy,
        entries: &[auth::EligibleWorkspace],
    ) -> Option<Self> {
        (policy.account_id == session.user.id
            && policy.resource_origin.as_deref() == Some(session.resource.as_str())
            && policy.issuer_origin.as_deref() == Some(session.iss.as_str())
            && team_has_proof(policy, entries))
        .then_some(Self {
            session,
            engine_generation,
            policy,
        })
    }

    /// Check the grant and exact route again after refresh and policy reload.
    fn matches(&self, session: &auth::Session, engine_generation: u64, policy: &Policy) -> bool {
        self.engine_generation == engine_generation
            && self.session.same_grant(session)
            && self.policy.account_id == policy.account_id
            && self.policy.resource_origin == policy.resource_origin
            && self.policy.issuer_origin == policy.issuer_origin
            && self.policy.destination_id == policy.destination_id
            && self.policy.membership_generation == policy.membership_generation
    }
}

/// Do not present retained counters as authority to retry after a failed lookup.
fn team_lookup_failed(policy: &Policy, live: Option<Status>, error: auth::Failure) -> Status {
    let mut status = team_policy_status(policy, live, None);
    status.status = match error {
        auth::Failure::Offline | auth::Failure::OfflineBeforeSend => State::Offline,
        _ => State::ReauthRequired,
    };
    status.retry_available = false;
    status.backfill_in_progress = false;
    status.full_sync_in_progress = false;
    status.background_sync_in_progress = false;
    status.upload_progress = None;
    status.background_progress = None;
    status.upload_transfer = None;
    status
}

/// Read saved Team consent and recovery for the unexpired Personal principal.
/// Explicit status reads can check eligibility. No provider files are read.
fn saved_team_statuses(
    store: &Store,
    anchor: Option<&auth::Session>,
    mut live_status: impl FnMut(&Policy) -> Option<Status>,
    eligible: Option<&Result<Vec<auth::EligibleWorkspace>, auth::Failure>>,
) -> Result<Vec<Status>, String> {
    let Some(anchor) =
        anchor.filter(|session| session.workspace.kind == auth::WorkspaceKind::Personal)
    else {
        return Ok(Vec::new());
    };
    let policies = store
        .saved_team_sync_policies(
            &anchor.user.id,
            &anchor.workspace.id,
            &anchor.resource,
            &anchor.iss,
        )
        .map_err(|_| "Could not read saved team consent.")?;
    Ok(policies
        .iter()
        .map(|policy| match eligible {
            Some(Ok(entries)) => {
                let live = team_has_proof(policy, entries)
                    .then(|| live_status(policy))
                    .flatten();
                team_policy_status(policy, live, Some(entries))
            }
            Some(Err(error)) => team_lookup_failed(policy, live_status(policy), *error),
            None => team_policy_status(policy, None, None),
        })
        .collect())
}

fn saved_team_runner_status(
    runners: &BTreeMap<(String, String), Runner>,
    session: &auth::Session,
    policy: &Policy,
) -> Option<Status> {
    runners
        .get(&(policy.account_id.clone(), policy.destination_id.clone()))
        .filter(|runner| {
            runner.last_status_origin.as_deref() == Some(&session.resource)
                && runner.has_retry_grant(session, &policy.destination_id)
                && runner.team.as_ref().is_some_and(|(id, generation)| {
                    id == &policy.destination_id
                        && Some(generation) == policy.membership_generation.as_ref()
                })
        })
        .and_then(|runner| runner.last_status.clone())
}

impl Runner {
    fn has_retry_grant(&self, session: &auth::Session, destination: &str) -> bool {
        self.retry_grant.as_ref().is_some_and(|grant| {
            grant.account_id == session.user.id
                && grant.destination_id == destination
                && grant.grant_id == session.grant_id
        })
    }

    /// Remember the first grant before a hold can stop reconciliation.
    /// A later grant on this route stays pending until saved jobs are reconciled.
    fn observe_retry_grant(&mut self, session: &auth::Session) -> bool {
        let destination = self
            .team
            .as_ref()
            .map_or(&session.workspace.id, |(id, _)| id);
        if let Some(grant) = &self.retry_grant
            && grant.account_id == session.user.id
            && &grant.destination_id == destination
        {
            return grant.grant_id != session.grant_id;
        }
        let grant = RetryGrant {
            account_id: session.user.id.clone(),
            destination_id: destination.clone(),
            grant_id: session.grant_id.clone(),
        };
        if self.retry_grant.is_some() {
            // Do not carry scheduling hints from another account or destination.
            *self = Self {
                team: self.team.take(),
                ..Self::default()
            };
        }
        self.retry_grant = Some(grant);
        false
    }

    fn can_probe_saved_upload(&self, capture_id: &str, now: Instant) -> bool {
        self.has_saved_probe_budget(capture_id)
            && self
                .retry_deadlines
                .get(capture_id)
                .is_none_or(|(deadline, _)| *deadline <= now)
    }

    fn has_saved_probe_budget(&self, capture_id: &str) -> bool {
        self.conflict_attempts.get(capture_id).copied().unwrap_or(0) < 3
    }

    fn saved_finalization_recovery(&self, entry: &QueueEntry) -> Option<FinalizationRecovery> {
        self.finalization_replays
            .get(&entry.identity.capture_id)
            .filter(|(attempt, _)| attempt == &entry.upload_attempt)
            .map(|(_, recovery)| *recovery)
    }

    /// Save the dispatch count for this attempt. Renewal does not spend it.
    fn record_finalization_replay(
        &mut self,
        entry: &QueueEntry,
        attempts: u8,
        submitted: bool,
        retryable: bool,
    ) -> FinalizationRecovery {
        let recovery = if submitted {
            FinalizationRecovery::Submitted
        } else if retryable && attempts < FINALIZATION_PROBE_LIMIT {
            FinalizationRecovery::Retry(attempts)
        } else {
            FinalizationRecovery::Exhausted
        };
        self.finalization_replays.insert(
            entry.identity.capture_id.clone(),
            (entry.upload_attempt.clone(), recovery),
        );
        recovery
    }

    /// Count saved work with an automatic recovery path, including future
    /// retry deadlines. An ordinary queued capture is not recovery.
    fn will_recover_automatically(
        &self,
        job: &Job,
        entry: Option<&QueueEntry>,
        is_empty_preparation: bool,
        state: State,
    ) -> bool {
        if job.state.codex_held() {
            return false;
        }
        if job.state.recovering_preparation() {
            return (job.state != JobState::CancellingPreparation || state != State::RouteDenied)
                && saved_retry(job, entry, is_empty_preparation).is_some();
        }
        if matches!(state, State::RouteDenied | State::UploadUnavailable) {
            return false;
        }
        if is_empty_preparation && entry.is_some_and(|entry| can_restore_reservation(job, entry)) {
            return job.recorded_project_paths.is_some();
        }
        let waiting_for_capacity = match job.state {
            JobState::WaitingForCapacity => entry.is_some_and(|entry| {
                entry.state == CaptureState::Preparing
                    && entry.reservation_id.is_none()
                    && is_empty_preparation
            }),
            JobState::WaitingForLocalCapacity => entry.is_none(),
            JobState::WaitingForReservation => entry
                .is_some_and(|entry| is_empty_preparation && entry.reservation_request.is_some()),
            _ => false,
        };
        if waiting_for_capacity
            && job.reservation_retry_at.is_some()
            && job.recorded_project_paths.is_some()
        {
            return true;
        }
        let Some(entry) = entry else { return false };
        let capture_id = &job.identity.capture_id;
        let retry = self
            .retry_deadlines
            .get(capture_id)
            .map(|(_, reason)| *reason);
        let transient = matches!(
            retry,
            Some(
                upload::Failure::Offline
                    | upload::Failure::Backpressure
                    | upload::Failure::Conflict
            )
        );
        job.state != JobState::Interrupted
            && self.has_saved_probe_budget(capture_id)
            && !self.unsupported_saved_uploads.contains(capture_id)
            && !matches!(
                retry,
                Some(
                    upload::Failure::Unavailable
                        | upload::Failure::Unauthorized
                        | upload::Failure::Rejected
                )
            )
            && (entry.state == CaptureState::AwaitingIntegrity
                || (entry.state == CaptureState::Queued
                    && (job.state == JobState::Fenced || transient)))
    }

    fn defer_conflict(&mut self, capture_id: &str) {
        let attempts = self
            .conflict_attempts
            .entry(capture_id.to_owned())
            .or_default();
        *attempts = attempts.saturating_add(1);
        self.retry_deadlines.insert(
            capture_id.to_owned(),
            (
                Instant::now() + Duration::from_secs(60),
                upload::Failure::Conflict,
            ),
        );
    }

    /// Limit capture requests for this destination without pausing the device.
    fn defer_route_denial(&mut self, retry_after: Option<Duration>) {
        let delay = retry_after.map_or(ROUTE_DENIAL_RETRY_DELAY, |hint| {
            hint.max(ROUTE_DENIAL_RETRY_DELAY)
        });
        self.route_denied_until = Some(Instant::now() + delay);
        self.state = State::RouteDenied;
    }

    /// Recheck this source later without spending the destination's next turn on it.
    fn defer_blocked_source(&mut self, job: &Job) -> Result<(), String> {
        self.discovery_blocked = true;
        if job.state == JobState::Selected {
            self.blocked_selection_versions
                .insert(job.identity.capture_id.clone(), job.observation_key.clone());
        }
        self.retry_deadlines.insert(
            job.identity.capture_id.clone(),
            (
                Instant::now() + RESERVATION_RETRY_DELAY,
                upload::Failure::Rejected,
            ),
        );
        self.observe_backfill_problem(&job.identity.source_id, Some(SourceProblem::Blocked))
    }

    #[cfg(test)]
    fn refresh_candidates(
        &mut self,
        store: &Store,
        policy: &Policy,
        current: &dyn Fn() -> bool,
        cache: &mut super::projects::Cache,
    ) -> DiscoveryRefresh {
        self.read_discovery_page(store, policy, current, cache, &[], |_| Ok(false))
            .unwrap()
    }

    /// Save every selection before advancing the page. A failed commit leaves
    /// the cursor on the same page. Restart repeats discovery and uses the saved IDs.
    fn read_discovery_page(
        &mut self,
        store: &Store,
        policy: &Policy,
        current: &dyn Fn() -> bool,
        cache: &mut super::projects::Cache,
        entries: &[QueueEntry],
        save: impl FnOnce(&mut Vec<Selection>) -> Result<bool, String>,
    ) -> Result<DiscoveryRefresh, String> {
        if !current() {
            return Ok(DiscoveryRefresh::Unchanged);
        }
        let binding = (
            policy.account_id.clone(),
            policy.destination_id.clone(),
            policy.resource_origin.clone(),
            policy.revision.clone(),
        );
        if self.binding.as_ref() != Some(&binding) {
            self.candidates.clear();
            self.discovery_cursor = None;
            self.backfill_page = false;
            self.next_reconcile = None;
            self.next_reservation = None;
            self.discovery_unavailable = false;
            self.waiting_inventory = None;
            self.reservation_cursor = None;
            self.binding = Some(binding);
            self.size_rejections.clear();
            if self
                .backfill_progress
                .as_ref()
                .is_some_and(|progress| !progress.matches(policy))
            {
                self.backfill_progress = None;
                self.full_sync_pending = false;
            }
            if self
                .background_progress
                .as_ref()
                .is_some_and(|progress| !progress.matches(policy))
            {
                self.background_progress = None;
                self.background_page = false;
            }
        }
        if self.backfill_revision.as_deref() != Some(&policy.revision) {
            self.backfill_revision = None;
            self.backfill_page = false;
        }
        self.finish_backfill_scan()?;
        if !self.candidates.is_empty()
            || self
                .next_reconcile
                .is_some_and(|time| time > Instant::now())
        {
            return Ok(DiscoveryRefresh::Unchanged);
        }
        if self.discovery_cursor.is_none() {
            self.discovery_blocked = false;
            self.unsupported_format = false;
        }
        let cursor = self.discovery_cursor.clone().unwrap_or_default();
        if self.discovery_cursor.is_none() {
            self.tree_inventory = None;
            self.refresh_coverage_incomplete = false;
            for run in self.progress_trackers() {
                run.begin_refresh()?;
            }
        }
        Ok(
            match discovery::scan_policy_page(
                policy,
                current,
                cache,
                &cursor,
                Instant::now,
                &mut self.tree_inventory,
            ) {
                Ok((mut candidates, next_cursor, mut coverage)) => {
                    if self.discovery_cursor.is_none() {
                        self.start_background_scan(store, policy, entries)?;
                    }
                    if !candidates.is_empty() {
                        coverage.blocked |= save(&mut candidates)?;
                    }
                    self.discovery_unavailable = false;
                    let slice_advanced = coverage.opencode_slice_yielded
                        && next_cursor.as_ref().is_some_and(|next| next != &cursor);
                    self.backfill_page = self.backfill_revision.is_some();
                    self.background_page = !self.full_sync_pending
                        && self
                            .background_progress
                            .as_ref()
                            .is_some_and(|run| !run.finished());
                    if self.backfill_page
                        && let Some(progress) = &mut self.backfill_progress
                    {
                        if coverage.partial || coverage.blocked {
                            progress.record_decision("discovery_page_incomplete");
                            progress.mark_incomplete()?;
                        } else {
                            progress.record_decision("discovery_page_complete");
                        }
                    }
                    if self.background_page
                        && let Some(progress) = &mut self.background_progress
                        && (coverage.partial || coverage.blocked)
                    {
                        progress.mark_incomplete()?;
                    }
                    let refresh_only = !self.backfill_page && !self.background_page;
                    self.refresh_coverage_incomplete |= coverage.blocked || coverage.partial;
                    let coverage_incomplete = self.refresh_coverage_incomplete;
                    for run in self.progress_trackers() {
                        run.observe_page(&candidates, refresh_only)?;
                        if next_cursor.is_none() {
                            if coverage_incomplete {
                                run.defer_refresh()?;
                            } else {
                                run.finish_refresh()?;
                            }
                        }
                    }
                    tracing::debug!(
                        event = "cloud_sync_discovery_page",
                        backfill = self.backfill_page,
                        selected = candidates.len(),
                        has_next_page = next_cursor.is_some(),
                        blocked = coverage.blocked,
                        partial = coverage.partial
                    );
                    self.candidates = candidates.into();
                    self.discovery_cursor = next_cursor;
                    self.discovery_blocked |= coverage.blocked;
                    self.next_reconcile = self
                        .discovery_cursor
                        .is_none()
                        .then(|| Instant::now() + Duration::from_secs(60));
                    if slice_advanced || coverage.tree_slice_yielded {
                        DiscoveryRefresh::YieldedDiscoverySlice
                    } else {
                        DiscoveryRefresh::ReadPage
                    }
                }
                Err(_) if !current() => DiscoveryRefresh::Unchanged,
                Err(_) => {
                    if self.discovery_cursor.is_none() {
                        self.start_background_scan(store, policy, entries)?;
                    }
                    self.discovery_unavailable = true;
                    self.backfill_revision = None;
                    self.backfill_page = false;
                    self.discovery_blocked = true;
                    self.background_page = false;
                    for progress in self.progress_trackers() {
                        progress.abort("discovery_unavailable")?;
                    }
                    self.next_reconcile = Some(Instant::now() + Duration::from_secs(60));
                    DiscoveryRefresh::Unchanged
                }
            },
        )
    }

    /// Record a problem only in runs that already counted the source.
    fn observe_backfill_problem(
        &mut self,
        source_id: &str,
        problem: Option<SourceProblem>,
    ) -> Result<(), String> {
        for progress in self.progress_trackers() {
            progress.observe_problem(source_id, problem)?;
        }
        Ok(())
    }

    fn release_waiting_inventory(&mut self) {
        self.waiting_inventory = None;
    }

    /// End a turn when the account or policy can no longer admit uploads.
    /// A skipped turn leaves the scan in place so the same job can resume.
    fn stop_turn(&mut self, state: State) -> Result<(), String> {
        self.state = state;
        self.release_waiting_inventory();
        Ok(())
    }

    /// Reconcile receipts and finish terminal cleanup even after logout.
    /// Network and source work require the current account and destination policy.
    fn turn(
        &mut self,
        store: &Store,
        host: &mut capture::Host,
        engine: &mut impl RequestAuthority,
        current: &dyn Fn() -> bool,
        authority: (&dyn Fn() -> bool, Option<TeamTurnProof<'_>>),
        cache: &mut super::projects::Cache,
    ) -> Result<(), String> {
        let (account_current, team_proof) = authority;
        self.continue_discovery = false;
        self.continue_upload = false;
        self.saved_job_page_only = false;
        let was_paging_saved_jobs = self.saved_job_cursor != 0;
        // Retire expired attempts even while paused or signed out. A spool error
        // must not prevent a pause from releasing an open source scan.
        let spool = host.spool();
        let device_enabled = store
            .cloud_device_upload_enabled()
            .map_err(|_| "Could not read Cloud upload controls.")?;
        if !device_enabled {
            // The saved switch stops the scan before receipt or auth work runs.
            self.release_waiting_inventory();
        }
        let mut entries = spool?
            .entries()
            .map_err(|_| "Could not read saved captures.")?;
        host.prepare_receipt_replay(store)?;
        self.receipt_retry_at
            .retain(|id, _| entries.iter().any(|entry| entry.identity.capture_id == *id));
        for entry in entries
            .iter()
            .filter(|entry| entry.state == CaptureState::Accepted)
        {
            self.reconcile_receipt(store, host.spool()?, entry, engine.session_sync_app());
        }
        let spool = host.spool()?;
        preparation_recovery::discard_suppressed_preparations(store, spool, &mut entries);
        if self.discard_excluded_codex(store, spool, &mut entries) {
            host.close_spool();
        }
        let account_is_current = account_current();
        if !account_is_current || !current() {
            self.state = if account_is_current {
                State::Paused
            } else {
                State::ReauthRequired
            };
            return Ok(());
        }
        let refreshed = engine
            .with_engine_mut(|engine| match engine.refresh(now(), account_current) {
                Ok(()) => Ok((engine.session().cloned(), engine.generation)),
                Err(error) => {
                    engine.status = error.into();
                    Err(error)
                }
            })
            .map_err(|_| "Cloud is unavailable.")?;
        let (session, engine_generation) = match refreshed {
            Ok(value) => value,
            Err(error) => {
                self.state = match error {
                    auth::Failure::Offline | auth::Failure::OfflineBeforeSend => State::Offline,
                    _ => State::ReauthRequired,
                };
                return Ok(());
            }
        };
        let new_sign_in = session
            .as_ref()
            .is_some_and(|session| self.observe_retry_grant(session));
        if let Some(session) = &session
            && self
                .backfill_progress
                .as_ref()
                .is_some_and(|progress| !progress.matches_grant(&session.grant_id))
        {
            self.backfill_progress = None;
            self.full_sync_pending = false;
            self.backfill_revision = None;
            self.backfill_page = false;
            self.backfill_discovery_due = false;
            self.candidates.clear();
            self.discovery_cursor = None;
            self.next_reconcile = None;
        }
        if let Some(session) = &session
            && self
                .background_progress
                .as_ref()
                .is_some_and(|progress| !progress.matches_grant(&session.grant_id))
        {
            self.background_progress = None;
            self.background_page = false;
        }
        // Auth and acknowledged receipts are independent of upload admission.
        if !device_enabled || !current() {
            self.state = State::Paused;
            return Ok(());
        }
        cache.begin_scan();
        let Some(session) = session else {
            self.candidates.clear();
            self.discovery_cursor = None;
            self.next_reconcile = None;
            return self.stop_turn(State::ReauthRequired);
        };
        let (destination, generation) = self
            .team
            .as_ref()
            .map_or((session.workspace.id.as_str(), None), |(id, generation)| {
                (id.as_str(), Some(generation.as_str()))
            });
        let Some(policy) = store
            .cloud_sync_policy_for_origins(
                &session.user.id,
                destination,
                &session.resource,
                &session.iss,
            )
            .map_err(|_| "Could not read Cloud sync consent.")?
        else {
            self.candidates.clear();
            self.discovery_cursor = None;
            self.next_reconcile = None;
            self.next_reservation = None;
            return self.stop_turn(State::ConsentRequired);
        };
        if generation != policy.membership_generation.as_deref()
            || policy.is_team() != generation.is_some()
            || policy.team_grant_id.is_some()
        {
            self.candidates.clear();
            return self.stop_turn(State::Fenced);
        }
        let policy = repository_policy::try_migration(
            store,
            policy,
            &mut self.repository_migration,
            current,
        );
        if policy.paused || !current() {
            self.candidates.clear();
            self.discovery_cursor = None;
            self.next_reconcile = None;
            self.next_reservation = None;
            if policy.paused {
                self.backfill_revision = None;
                self.backfill_page = false;
                return self.stop_turn(State::Paused);
            }
            self.state = State::Paused;
            return Ok(());
        }
        let path_policy = store
            .repository_policy_snapshot()
            .map_err(|_| "Could not check folder access.")?;
        let session_paths = SessionFolderPaths::new(&path_policy.granted_dirs);
        if let Some(generation) = policy.membership_generation.as_deref()
            && !team_proof.is_some_and(|proof| proof.matches(&session, engine_generation, &policy))
            && !eligible_team(
                engine,
                &policy.account_id,
                &policy.destination_id,
                account_current,
            )
            .is_ok_and(|(live_generation, _)| live_generation == generation)
        {
            self.state = State::ReauthRequired;
            return Ok(());
        }
        if !current() {
            self.state = State::Paused;
            return Ok(());
        }
        self.restore_progress(store, &policy, &session.grant_id)?;
        let capture_ids = entries
            .iter()
            .map(|entry| entry.identity.capture_id.as_str())
            .chain(self.waiting_inventory.iter().map(|(id, _)| id.as_str()))
            .collect::<Vec<_>>();
        let source_ids = self
            .candidates
            .iter()
            .map(|selection| selection.candidate.source_id())
            .collect::<Vec<_>>();
        let mut jobs = store
            .cloud_sync_jobs_for_turn(
                &policy,
                &capture_ids,
                &source_ids,
                &mut self.saved_job_cursor,
            )
            .map_err(|_| "Could not read saved capture jobs.")?;
        let unverified_sources = restore_jobs(store, host.spool()?, &mut jobs, &entries)?;
        let waiting_is_due = |job: &Job| {
            job.state.waiting_for_capture()
                && job
                    .reservation_retry_at
                    .is_some_and(|deadline| deadline <= now())
        };
        // Release the scan if its saved job is no longer allowed or due.
        self.waiting_inventory = self.waiting_inventory.take().filter(|(owner, _)| {
            jobs.iter().any(|job| {
                job.identity.capture_id == *owner
                    && (waiting_is_due(job) || job.state == JobState::Selected)
                    && job.allowed(&policy)
            })
        });
        for job in &mut jobs {
            if !current() {
                return Ok(());
            }
            if job.state.codex_held() {
                continue;
            }
            let entry = entries.iter().find(|entry| entry.identity == job.identity);
            let next = if entry.is_none()
                && !job.state.recovering_preparation()
                && !(matches!(
                    job.state,
                    JobState::Selected | JobState::WaitingForLocalCapacity
                ) && host
                    .spool()?
                    .is_absent(&job.identity)
                    .map_err(|_| "Could not check the saved capture.")?)
            {
                JobState::Interrupted
            } else if new_sign_in
                && job.state == JobState::Interrupted
                && entry.is_some_and(|entry| {
                    matches!(
                        entry.state,
                        CaptureState::Queued | CaptureState::AwaitingIntegrity
                    )
                })
                && job.allowed(&policy)
            {
                JobState::Queued
            } else {
                continue;
            };
            if next != job.state {
                store
                    .set_cloud_sync_job_state(job, next)
                    .map_err(|_| "Could not save capture recovery state.")?;
                job.state = next;
                job.reservation_retry_at = None;
            }
        }
        // Keep the grant change pending until this route reconciles its jobs.
        if new_sign_in {
            if let Some(grant) = &mut self.retry_grant {
                grant.grant_id = session.grant_id.clone();
            }
            self.retry_deadlines
                .retain(|_, (_, reason)| *reason != upload::Failure::Conflict);
            self.conflict_attempts.clear();
            self.finalization_submissions.clear();
            self.finalization_replays.clear();
            self.next_integrity_poll = None;
            self.route_denied_until = None;
            tracing::info!(
                event = "cloud_sync_sign_in_changed",
                conflict_rechecks_cleared = true
            );
        }
        let now_instant = Instant::now();
        self.size_rejections
            .retain(|_, rejection| rejection.retry_at > now_instant);
        self.retry_deadlines.retain(|id, (deadline, _)| {
            *deadline > now_instant || jobs.iter().any(|job| &job.identity.capture_id == id)
        });
        self.blocked_selection_versions.retain(|id, _| {
            self.retry_deadlines
                .get(id)
                .is_some_and(|(_, reason)| *reason == upload::Failure::Rejected)
        });
        self.codex_state_waits.retain(|id, _| {
            self.retry_deadlines.contains_key(id)
                || jobs.iter().any(|job| &job.identity.capture_id == id)
        });
        self.unsupported_saved_uploads.retain(|id| {
            self.retry_deadlines.contains_key(id)
                || jobs.iter().any(|job| &job.identity.capture_id == id)
        });
        self.conflict_attempts
            .retain(|id, _| jobs.iter().any(|job| &job.identity.capture_id == id));
        self.finalization_submissions
            .retain(|id| jobs.iter().any(|job| &job.identity.capture_id == id));
        self.finalization_replays
            .retain(|id, _| jobs.iter().any(|job| &job.identity.capture_id == id));
        let route_denied = self
            .route_denied_until
            .is_some_and(|deadline| deadline > now_instant);
        if route_denied {
            self.state = State::RouteDenied;
        } else {
            self.route_denied_until = None;
        }
        if session.allows(auth::DeviceAction::CaptureWrite)
            && self.recover_preparation(
                store,
                host.spool()?,
                &policy,
                (&jobs, &entries),
                engine,
                (account_current, current),
            )?
        {
            return Ok(());
        }
        if route_denied {
            return Ok(());
        }
        // A page can contain only parked jobs. Give the next page a short turn.
        self.continue_upload |= self.saved_job_cursor != 0;
        let backfill_active = self.backfill_revision.as_deref() == Some(&policy.revision);
        let can_poll_integrity = !(backfill_active && self.backfill_discovery_due)
            && self
                .next_integrity_poll
                .is_none_or(|deadline| deadline <= now_instant);
        let pending = entries
            .iter()
            .filter(|entry| {
                entry.identity.account_id == policy.account_id
                    && entry.identity.destination_id == policy.destination_id
                    && matches!(
                        entry.state,
                        CaptureState::Queued | CaptureState::AwaitingIntegrity
                    )
                    && (entry.state != CaptureState::AwaitingIntegrity || can_poll_integrity)
                    && jobs.iter().any(|job| {
                        !job.state.codex_held()
                            && !job.state.recovering_preparation()
                            && job.state != JobState::Interrupted
                            && self.can_probe_saved_upload(&job.identity.capture_id, now_instant)
                            && job.identity == entry.identity
                            && job.allowed(&policy)
                            && (job.state != JobState::Fenced
                                || saved_job_paths_allowed(job, &session_paths))
                    })
            })
            .collect::<Vec<_>>();
        if !pending.is_empty() {
            let entry = pending
                .iter()
                .copied()
                .find(|entry| {
                    self.cursor
                        .as_ref()
                        .is_none_or(|cursor| entry.identity.capture_id > *cursor)
                })
                .unwrap_or(pending[0]);
            self.cursor = Some(entry.identity.capture_id.clone());
            let Some(job) = jobs.iter().find(|job| job.identity == entry.identity) else {
                return Err("Saved capture binding is unavailable.".into());
            };
            if !saved_job_paths_allowed(job, &session_paths)
                || !store
                    .repository_policy_is_current(path_policy.generation)
                    .unwrap_or(false)
            {
                store
                    .set_cloud_sync_job_state(job, JobState::Fenced)
                    .map_err(|_| "Could not save the changed capture folder state.")?;
                self.state = State::Fenced;
                return Ok(());
            }
            if entry.state == CaptureState::Queued
                && !repository_capture::saved_job_origin_current(job)
            {
                store
                    .set_cloud_sync_job_state(job, JobState::Fenced)
                    .map_err(|_| "Could not save the changed repository state.")?;
                self.retry_deadlines.insert(
                    job.identity.capture_id.clone(),
                    (
                        now_instant + ROUTE_DENIAL_RETRY_DELAY,
                        upload::Failure::Unavailable,
                    ),
                );
                self.state = State::Fenced;
                return Ok(());
            }
            let eligibility = check_saved_codex_eligibility(store, host.spool()?, &policy, job);
            if !current() {
                return Ok(());
            }
            if let Err(error) = eligibility {
                return self.hold_saved_codex(store, job, error);
            }
            let origin = job
                .resource_origin
                .as_deref()
                .ok_or("Confirm Cloud sync for this service.")?;
            if let Some(root) = policy.roots.iter().find(|root| {
                root.source_scope_id == job.source_scope_id && root.source_kind.is_project_only()
            }) {
                let capability = upload::capabilities(
                    engine,
                    &policy.account_id,
                    (&policy.destination_id, job.membership_generation.as_deref()),
                    account_current,
                    current,
                );
                if !capability
                    .as_ref()
                    .is_ok_and(|caps| caps.supports(root.source_kind))
                {
                    let unsupported = capability.is_ok();
                    if unsupported {
                        self.unsupported_saved_uploads
                            .insert(job.identity.capture_id.clone());
                    } else {
                        self.unsupported_saved_uploads
                            .remove(&job.identity.capture_id);
                    }
                    let failure = capability.err();
                    let kind = failure
                        .as_ref()
                        .map_or(upload::Failure::Unavailable, |err| err.failure);
                    if !unsupported
                        && matches!(
                            kind,
                            upload::Failure::Unavailable
                                | upload::Failure::Unauthorized
                                | upload::Failure::Rejected
                        )
                    {
                        self.discovery_unavailable = true;
                    }
                    if kind == upload::Failure::RouteDenied {
                        self.defer_route_denial(failure.and_then(|err| err.retry_after));
                        return Ok(());
                    }
                    let delay = failure
                        .and_then(|err| err.retry_after)
                        .unwrap_or(RESERVATION_RETRY_DELAY);
                    self.retry_deadlines.insert(
                        job.identity.capture_id.clone(),
                        (Instant::now() + delay, kind),
                    );
                    self.observe_backfill_problem(
                        &job.identity.source_id,
                        if unsupported {
                            Some(SourceProblem::Unsupported)
                        } else {
                            (kind == upload::Failure::Unavailable).then_some(SourceProblem::Blocked)
                        },
                    )?;
                    self.state = transport_state(Some(kind), &Ok(()));
                    return Ok(());
                }
                self.retry_deadlines.remove(&job.identity.capture_id);
                self.unsupported_saved_uploads
                    .remove(&job.identity.capture_id);
            }
            let source_authority = || repository_capture::saved_job_origin_current(job);
            let codex_state = || check_job_codex_state(store, &policy, job);
            let capture_id = &entry.identity.capture_id;
            let replay_state = self
                .saved_finalization_recovery(entry)
                .unwrap_or(FinalizationRecovery::Retry(0));
            let remaining_replays = Cell::new(0);
            let mut transport =
                upload::HttpTransport::new(engine, account_current, current, origin, None)
                    .with_source_authority(&source_authority)
                    .with_codex_state(&codex_state)
                    .with_finalization_recovery(replay_state, entry.completion_submitted)
                    .with_membership_generation(job.membership_generation.as_deref());
            let started = Instant::now();
            let mut result = host
                .spool()?
                .resume_step_without_finalization_replay(&entry.identity, &mut transport);
            if result.is_err() && !current() {
                // Keep the saved job resumable when local admission closes.
                self.state = State::Paused;
                return Ok(());
            }
            if let Some(error) = transport.codex_failure.take() {
                return self.hold_saved_codex(store, job, error);
            }
            let renewal_conflict = transport.status_renewal_conflict;
            let status_conflict = renewal_conflict || transport.status_finalization_conflict;
            let pending = result
                .as_ref()
                .ok()
                .filter(|step| step.entry.state == CaptureState::AwaitingIntegrity);
            if let Some(progress) = &mut self.backfill_progress {
                if renewal_conflict {
                    progress.record_decision("saved_status_and_renewal_conflict");
                }
                if pending.is_some() {
                    progress.record_decision("saved_integrity_pending");
                }
            }
            if backfill_active
                && (entry.state == CaptureState::AwaitingIntegrity || pending.is_some())
            {
                self.backfill_discovery_due = true;
            }
            let status_pending = pending.is_some();
            let replay_entry = pending.map_or(entry, |step| &step.entry);
            let saved_replay = self.saved_finalization_recovery(replay_entry);
            let replay_state = saved_replay.unwrap_or(FinalizationRecovery::Retry(0));
            if let FinalizationRecovery::Retry(attempts) = replay_state
                && entry.state == CaptureState::AwaitingIntegrity
                && current()
                && (status_conflict
                    || pending.is_some_and(|step| {
                        !step.entry.completion_submitted
                            || saved_replay.is_some()
                            || (entry.completion_submitted
                                && !self.finalization_submissions.contains(capture_id))
                    }))
            {
                let reason = if status_conflict {
                    FinalizationReplay::AfterConflict
                } else {
                    FinalizationReplay::Pending
                };
                remaining_replays.set(FINALIZATION_PROBE_LIMIT - attempts);
                transport.limit_finalization_replays(
                    &remaining_replays,
                    replay_entry.completion_submitted,
                );
                let replay = host.spool()?.replay_finalization(
                    &replay_entry.identity,
                    reason,
                    &mut transport,
                );
                let submitted = replay
                    .as_ref()
                    .is_ok_and(|step| step.entry.completion_submitted);
                let failure = transport_failure(transport.failure, &replay);
                let is_current = current();
                let retryable = !is_current
                    || transport.codex_failure.is_some()
                    || matches!(
                        failure,
                        Some(
                            upload::Failure::RouteDenied
                                | upload::Failure::Offline
                                | upload::Failure::Backpressure
                        )
                    );
                let recovery = self.record_finalization_replay(
                    replay_entry,
                    FINALIZATION_PROBE_LIMIT - remaining_replays.get(),
                    submitted,
                    retryable,
                );
                if !is_current {
                    self.state = State::Paused;
                    return Ok(());
                }
                if let Some(error) = transport.codex_failure.take() {
                    return self.hold_saved_codex(store, job, error);
                }
                if status_conflict {
                    if let Some(progress) = &mut self.backfill_progress {
                        progress.record_decision(if replay.is_ok() {
                            "conflict_finalize_replay_submitted"
                        } else {
                            "conflict_finalize_replay_failed"
                        });
                    }
                    tracing::info!(
                        event = "cloud_saved_finalization_replayed_after_status_conflict",
                        succeeded = replay.is_ok(),
                        failure = ?failure,
                        recovery = ?recovery,
                    );
                } else {
                    tracing::info!(
                        event = "cloud_saved_finalization_replayed",
                        succeeded = replay.is_ok(),
                        failure = ?failure,
                        recovery = ?recovery,
                    );
                }
                match replay {
                    Ok(step)
                        if renewal_conflict
                            && step.entry.state == CaptureState::AwaitingIntegrity
                            && step.entry.upload_attempt == entry.upload_attempt =>
                    {
                        // Cloud still denies status for this attempt. A 202 is not acceptance.
                        transport.failure = Some(upload::Failure::Conflict);
                    }
                    Ok(step) => {
                        transport.failure = None;
                        result = Ok(step);
                    }
                    Err(_)
                        if status_conflict
                            && matches!(
                                failure,
                                Some(
                                    upload::Failure::Conflict
                                        | upload::Failure::Rejected
                                        | upload::Failure::Unavailable
                                )
                            ) =>
                    {
                        transport.failure = Some(upload::Failure::Conflict);
                    }
                    Err(_)
                        if status_pending
                            && matches!(
                                failure,
                                Some(upload::Failure::Rejected | upload::Failure::Unavailable)
                            ) =>
                    {
                        // A rejected replay does not disprove the observed submission.
                        transport.failure = None;
                    }
                    Err(error) => {
                        transport.failure = failure;
                        result = Err(error);
                    }
                }
            }
            if let Ok(step) = &result
                && step.entry.upload_attempt != entry.upload_attempt
            {
                if !step.entry.completion_submitted {
                    self.finalization_submissions.remove(capture_id);
                }
                if self.saved_finalization_recovery(&step.entry).is_none() {
                    self.finalization_replays.remove(capture_id);
                }
            }
            if result
                .as_ref()
                .is_ok_and(|step| step.entry.completion_submitted)
            {
                self.finalization_submissions
                    .insert(entry.identity.capture_id.clone());
            }
            self.state = transport_state(transport.failure, &result);
            if result.is_err()
                && let Some(progress) = &mut self.backfill_progress
            {
                progress.record_decision(match transport.failure {
                    Some(upload::Failure::Offline) => "saved_upload_offline",
                    Some(upload::Failure::Backpressure) => "saved_upload_capacity",
                    Some(upload::Failure::Conflict) => "saved_upload_conflict",
                    Some(upload::Failure::RouteDenied) => "saved_upload_denied",
                    _ => "saved_upload_stopped",
                });
            }
            if transport.failure == Some(upload::Failure::RouteDenied) {
                self.defer_route_denial(transport.retry_after);
                return Ok(());
            }
            if result.is_ok() {
                self.continue_upload |= result
                    .as_ref()
                    .is_ok_and(|step| step.uploaded_chunk.is_some());
                self.codex_state_waits.remove(&job.identity.capture_id);
                self.observe_backfill_problem(&job.identity.source_id, None)?;
                self.conflict_attempts.remove(&job.identity.capture_id);
                self.retry_deadlines.remove(&job.identity.capture_id);
                if result
                    .as_ref()
                    .is_ok_and(|step| step.entry.state == CaptureState::AwaitingIntegrity)
                {
                    // Pace the whole runner so many pending captures cannot
                    // fill every turn with status checks.
                    self.next_integrity_poll = Some(Instant::now() + INTEGRITY_POLL_DELAY);
                }
            }
            if result.is_ok() && job.state == JobState::Fenced && current() {
                store
                    .set_cloud_sync_job_state(job, JobState::Queued)
                    .map_err(|_| "Could not save recovered capture progress.")?;
            }
            if result.is_err()
                && self.state == State::Fenced
                && let Some(job) = jobs.iter().find(|job| job.identity == entry.identity)
            {
                store
                    .set_cloud_sync_job_state(job, JobState::Fenced)
                    .map_err(|_| "Could not save fenced capture state.")?;
                self.defer_conflict(&job.identity.capture_id);
                self.observe_backfill_problem(
                    &job.identity.source_id,
                    Some(SourceProblem::Blocked),
                )?;
            }
            if result.is_err() && matches!(self.state, State::Offline | State::Syncing) {
                let delay = transport.retry_after.unwrap_or(RESERVATION_RETRY_DELAY);
                self.retry_deadlines.insert(
                    job.identity.capture_id.clone(),
                    (
                        Instant::now() + delay,
                        transport.failure.unwrap_or(upload::Failure::Offline),
                    ),
                );
            } else if result.is_err()
                && matches!(self.state, State::Interrupted | State::UploadUnavailable)
            {
                store
                    .set_cloud_sync_job_state(job, JobState::Interrupted)
                    .map_err(|_| "Could not save interrupted capture state.")?;
                self.observe_backfill_problem(
                    &job.identity.source_id,
                    Some(SourceProblem::Blocked),
                )?;
            }
            if job.state == JobState::Fenced || result.is_err() {
                tracing::info!(
                    event = "cloud_saved_upload_resume",
                    capture_state = ?entry.state,
                    job_state = ?job.state,
                    upload_state = ?self.state,
                    has_plan = entry.upload_plan.is_some(),
                    succeeded = result.is_ok(),
                    transport_failure = ?transport.failure,
                    conflict_probe_limit_reached = self
                        .conflict_attempts
                        .get(&job.identity.capture_id)
                        .is_some_and(|attempts| *attempts >= 3),
                    elapsed_ms = started.elapsed().as_millis() as u64,
                    retry_after_seconds = self.retry_deadlines
                        .get(&job.identity.capture_id)
                        .map(|(deadline, _)| deadline.saturating_duration_since(Instant::now()).as_secs())
                        .unwrap_or_default(),
                );
            }
            if let Ok(step) = result
                && step.entry.state == CaptureState::Accepted
            {
                self.reconcile_receipt(
                    store,
                    host.spool()?,
                    &step.entry,
                    engine.session_sync_app(),
                );
            }
            return Ok(());
        }
        let discovery = if self.replay_precedes_discovery(&jobs, &entries, &policy) {
            DiscoveryRefresh::Unchanged
        } else {
            self.read_discovery_page(store, &policy, current, cache, &entries, |page| {
                let spool = host.spool()?;
                let verified = || {
                    page.iter()
                        .filter(|source| !unverified_sources.contains(source.candidate.source_id()))
                };
                let mut selected = store
                    .save_cloud_sync_selections(
                        &policy,
                        verified().map(Selection::source),
                        current,
                        &|identity| spool.is_absent(identity).unwrap_or(false),
                    )
                    .map_err(|_| "Could not save the selected sessions.")?;
                session_sync::record_bindings(
                    engine.session_sync_app(),
                    store,
                    &policy,
                    verified().filter(|source| {
                        !selected
                            .invalid_receipts
                            .contains(source.candidate.source_id())
                    }),
                    current,
                );
                let delayed = restore_jobs(store, spool, &mut selected.jobs, &entries)?;
                let selected_ids: HashSet<_> = selected
                    .jobs
                    .iter()
                    .map(|job| &job.identity.capture_id)
                    .collect();
                jobs.retain(|job| {
                    !selected_ids.contains(&job.identity.capture_id)
                        && !selected.invalid_receipts.contains(&job.identity.source_id)
                        && !delayed.contains(&job.identity.source_id)
                });
                jobs.extend(selected.jobs);
                page.retain(|source| {
                    let id = source.candidate.source_id();
                    !selected.oversized_sources.contains(id)
                        && !selected.invalid_receipts.contains(id)
                });
                Ok(!selected.oversized_sources.is_empty() || !selected.invalid_receipts.is_empty())
            })?
        };
        if !matches!(discovery, DiscoveryRefresh::Unchanged)
            && !self.unsupported_saved_uploads.is_empty()
        {
            // A new sweep can pick up an advertised format change. Only clear the
            // local format check; a reserve or transport Retry-After still applies.
            for selection in &self.candidates {
                if let Some(job) = jobs.iter().find(|job| {
                    job.state == JobState::Selected
                        && job.identity.source_id == selection.candidate.source_id()
                }) && self
                    .unsupported_saved_uploads
                    .remove(&job.identity.capture_id)
                {
                    self.retry_deadlines.remove(&job.identity.capture_id);
                }
            }
        }
        if !current() {
            self.state = State::Paused;
            return Ok(());
        }
        self.backfill_discovery_due = false;
        let only_saved_page = (was_paging_saved_jobs || self.saved_job_cursor != 0)
            && matches!(discovery, DiscoveryRefresh::Unchanged)
            && !self.backfill_page
            && !self.background_page;
        if self
            .next_reservation
            .is_some_and(|time| time > Instant::now())
        {
            if self.state != State::Offline {
                self.state = State::Syncing;
            }
            self.saved_job_page_only = only_saved_page;
            return Ok(());
        }
        self.next_reservation = None;
        for job in &mut jobs {
            if !job.allowed(&policy)
                && job.state != JobState::Fenced
                && !job.state.recovering_preparation()
                && !job.state.codex_held()
            {
                if job.state == JobState::Selected {
                    store
                        .abandon_cloud_sync_selection(job)
                        .map_err(|_| "Could not retire the revoked session selection.")?;
                    job.state = JobState::Abandoned;
                    continue;
                }
                store
                    .set_cloud_sync_job_state(job, JobState::Fenced)
                    .map_err(|_| "Could not save fenced capture state.")?;
                job.state = JobState::Fenced;
                job.reservation_retry_at = None;
            }
        }
        // Reopen one due job directly. A filtered or incomplete discovery page
        // cannot prove that its saved source has moved or disappeared.
        let mut reopen = if self.candidates.is_empty()
            || jobs.iter().any(waiting_is_due)
            || self.waiting_inventory.is_some()
        {
            self.next_reservation_job(&jobs, &policy)
        } else {
            None
        };
        if let Some(job) = reopen
            && job.state == JobState::Selected
            && let Some(index) = self
                .candidates
                .iter()
                .position(|selection| selection.candidate.source_id() == job.identity.source_id)
        {
            let selection = self
                .candidates
                .remove(index)
                .expect("existing selection index");
            self.candidates.push_front(selection);
            reopen = None;
        }
        if let Some(job) = reopen {
            if !current() {
                return Ok(());
            }
            self.reservation_cursor = Some(job.identity.source_id.clone());
            if job.state == JobState::WaitingForReservation {
                if !saved_job_paths_allowed(job, &session_paths)
                    || !store
                        .repository_policy_is_current(path_policy.generation)
                        .unwrap_or(false)
                {
                    store
                        .set_cloud_sync_job_state(job, JobState::Fenced)
                        .map_err(|_| "Could not save the changed capture folder state.")?;
                    self.state = State::Fenced;
                    return Ok(());
                }
                if entry_for_job(&entries, job).is_some_and(QueueEntry::can_replay_reservation) {
                    let replay_current = || {
                        current()
                            && store
                                .repository_policy_is_current(path_policy.generation)
                                .unwrap_or(false)
                    };
                    if !self.replay_waiting_reservation(
                        store,
                        host.spool()?,
                        job,
                        engine,
                        (account_current, &replay_current),
                    )? {
                        return Ok(());
                    }
                    reopen = None;
                }
            }
            if reopen.is_some() && !self.reopen_saved_selection(store, &policy, job, current)? {
                return Ok(());
            }
        }
        let mut capabilities_for_turn = None;
        let mut unavailable_codex_roots = HashSet::new();
        let mut file_refresh_due = false;
        while let Some(selection) = self.candidates.pop_front() {
            if !current() {
                self.candidates.push_front(selection);
                self.state = State::Paused;
                return Ok(());
            }
            let saved = jobs
                .iter()
                .find(|job| job.identity.source_id == selection.candidate.source_id());
            if selection.candidate.source_kind() == CaptureSourceKind::CodexJsonl
                && store
                    .cloud_sync_codex_source_excluded(&policy, selection.candidate.source_id())
                    .map_err(|_| "Could not check saved Codex exclusions.")?
            {
                self.observe_codex_exclusion(selection.candidate.source_id())?;
                continue;
            }
            let Some(job) = saved else { continue };
            if !job.allowed(&policy)
                || !(job.state == JobState::Selected || job.state.waiting_for_capture())
            {
                let allowed = job.allowed(&policy);
                let blocked = job.state.codex_held()
                    || job.state.recovering_preparation()
                    || matches!(job.state, JobState::Interrupted | JobState::Fenced)
                    || self
                        .retry_deadlines
                        .get(&job.identity.capture_id)
                        .is_some_and(|(_, failure)| *failure == upload::Failure::Unavailable);
                let problem = if !allowed {
                    Some(SourceProblem::Blocked)
                } else if self
                    .unsupported_saved_uploads
                    .contains(&job.identity.capture_id)
                {
                    Some(SourceProblem::Unsupported)
                } else {
                    blocked.then_some(SourceProblem::Blocked)
                };
                self.observe_backfill_problem(&job.identity.source_id, problem)?;
                if self.backfill_page
                    && let Some(progress) = &mut self.backfill_progress
                {
                    progress.record_decision(match problem {
                        Some(SourceProblem::Blocked) => "saved_job_blocked",
                        Some(SourceProblem::Unsupported) => "saved_job_unsupported",
                        None => "saved_job_pending",
                    });
                }
                tracing::debug!(
                    event = "cloud_backfill_saved_job_decision",
                    backfill = self.backfill_page,
                    job_state = ?job.state,
                    policy_allows_job = allowed,
                    problem = ?problem,
                );
                continue;
            }
            let capture_id = &job.identity.capture_id;
            if job.state == JobState::Selected
                && self
                    .blocked_selection_versions
                    .get(capture_id)
                    .is_some_and(|blocked| blocked != &selection.observation)
                && self
                    .retry_deadlines
                    .get(capture_id)
                    .is_some_and(|(_, reason)| *reason == upload::Failure::Rejected)
            {
                self.retry_deadlines.remove(capture_id);
                self.blocked_selection_versions.remove(capture_id);
            }
            if job
                .reservation_retry_at
                .is_some_and(|retry_at| retry_at > now())
                || !self.can_probe_saved_upload(&job.identity.capture_id, Instant::now())
                || (job.state.waiting_for_capture() && reopen != Some(job))
            {
                continue;
            }
            let waiting = job.state.waiting_for_capture().then_some(job);
            let accepted_observation = match store.cloud_sync_source(
                &policy.account_id,
                &policy.destination_id,
                policy
                    .resource_origin
                    .as_deref()
                    .ok_or("Confirm Cloud sync for this service.")?,
                selection.candidate.source_id(),
            ) {
                Ok(Some(source))
                    if source.suppressed
                        || (waiting.is_none()
                            && source.observation_key.as_deref()
                                == Some(&selection.observation)) =>
                {
                    continue;
                }
                Ok(source) => source.and_then(|source| source.observation_key),
                Err(_) => {
                    self.defer_blocked_source(job)?;
                    continue;
                }
            };
            if selection.candidate.source_kind() == CaptureSourceKind::CodexJsonl {
                let eligibility = if unavailable_codex_roots.contains(&selection.scope) {
                    Err(CaptureError::Busy)
                } else {
                    let state = read_upload_codex_thread(
                        store,
                        &policy,
                        &selection.scope,
                        selection.candidate.native_session_id(),
                    );
                    if state.is_err() {
                        unavailable_codex_roots.insert(selection.scope.clone());
                    }
                    state
                };
                match eligibility {
                    Ok(Some(CodexThreadState::Excluded)) => {
                        store
                            .set_cloud_sync_job_state(job, JobState::CodexExcluded)
                            .map_err(|_| "Could not save Codex capture eligibility.")?;
                        self.observe_codex_exclusion(selection.candidate.source_id())?;
                        continue;
                    }
                    Err(error) => {
                        self.hold_saved_codex(store, job, error)?;
                        continue;
                    }
                    Ok(Some(CodexThreadState::Unrecorded)) => {
                        self.hold_saved_codex(store, job, CaptureError::CodexStatePending)?;
                        continue;
                    }
                    Ok(Some(CodexThreadState::Eligible) | None) => {}
                }
                if !current() {
                    return Ok(());
                }
            }
            let capabilities = match &mut capabilities_for_turn {
                Some(capabilities) => capabilities,
                slot @ None => match upload::capabilities(
                    engine,
                    &policy.account_id,
                    (
                        &policy.destination_id,
                        policy.membership_generation.as_deref(),
                    ),
                    account_current,
                    current,
                ) {
                    Ok(capabilities) => {
                        self.discovery_unavailable = false;
                        slot.insert(capabilities)
                    }
                    Err(failure) if failure.failure == upload::Failure::RouteDenied => {
                        self.defer_route_denial(failure.retry_after);
                        self.candidates.push_front(selection);
                        return Ok(());
                    }
                    Err(failure) => {
                        self.state = match failure.failure {
                            upload::Failure::Backpressure | upload::Failure::Offline => {
                                self.next_reservation = Some(
                                    Instant::now()
                                        + failure.retry_after.unwrap_or(RESERVATION_RETRY_DELAY),
                                );
                                transport_state(Some(failure.failure), &Ok(()))
                            }
                            upload::Failure::Unauthorized => State::ReauthRequired,
                            _ => State::UploadUnavailable,
                        };
                        if matches!(self.state, State::UploadUnavailable | State::ReauthRequired) {
                            self.discovery_unavailable = true;
                            self.backfill_revision = None;
                            self.backfill_page = false;
                            self.background_page = false;
                            let reason = if self.state == State::ReauthRequired {
                                "capabilities_need_sign_in"
                            } else {
                                "capabilities_unavailable"
                            };
                            for progress in self.progress_trackers() {
                                progress.abort(reason)?;
                            }
                        }
                        self.candidates.push_front(selection);
                        return Ok(());
                    }
                },
            };
            if !capabilities.supports(selection.candidate.source_kind().into()) {
                self.unsupported_format = true;
                self.unsupported_saved_uploads
                    .insert(job.identity.capture_id.clone());
                self.retry_deadlines.insert(
                    job.identity.capture_id.clone(),
                    (
                        Instant::now() + ROUTE_DENIAL_RETRY_DELAY,
                        upload::Failure::Unavailable,
                    ),
                );
                self.observe_backfill_problem(
                    selection.candidate.source_id(),
                    Some(SourceProblem::Unsupported),
                )?;
                continue;
            }
            let limits = capabilities.limits.clone();
            host.configure_limits(limits.clone())?;
            let folders = if let Some(job) = waiting {
                waiting_project_directories(job)
            } else if selection.repository_origin.is_some() {
                vec![Path::new(&selection.project).to_owned()]
            } else {
                exact_project_directories(
                    policy
                        .projects
                        .iter()
                        .filter(|project| {
                            Path::new(&selection.project).starts_with(&project.project_path)
                                && policy.roots.iter().any(|root| {
                                    root.source_scope_id == selection.scope
                                        && root.source_kind == project.source_kind
                                        && root.path == project.source_path
                                })
                        })
                        .map(|project| project.project_path.as_str()),
                )
            };
            let projects = antiburn_cloud_capture::ProjectSelection::new(folders)
                .and_then(|projects| projects.admit_for_routing(&selection.candidate, &limits));
            if !current() {
                self.state = State::Paused;
                return Ok(());
            }
            let (mut candidate, recorded_paths) = match (projects, waiting) {
                (Ok(Some(candidate)), _) => candidate,
                (Err(CaptureError::SourceExcluded), _) => {
                    store
                        .set_cloud_sync_job_state(job, JobState::CodexExcluded)
                        .map_err(|_| "Could not save Codex capture eligibility.")?;
                    self.observe_codex_exclusion(selection.candidate.source_id())?;
                    continue;
                }
                (_, Some(job)) => {
                    store
                        .set_cloud_sync_job_state(job, JobState::Interrupted)
                        .map_err(|_| "Could not save the changed capture project state.")?;
                    self.state = State::Interrupted;
                    self.observe_backfill_problem(
                        &job.identity.source_id,
                        Some(SourceProblem::Blocked),
                    )?;
                    return Ok(());
                }
                (Ok(None), None) => {
                    let excluded = selection
                        .candidate
                        .project_evidence_with_limits(&limits)
                        .is_ok_and(|evidence| {
                            evidence.scan_complete()
                                && !evidence.project_paths().is_empty()
                                && evidence.project_paths().iter().all(|path| {
                                    path.to_str()
                                        .is_some_and(|path| !policy.allows(&selection.scope, path))
                                })
                        });
                    if !current() {
                        self.state = State::Paused;
                        return Ok(());
                    }
                    if excluded {
                        store
                            .abandon_cloud_sync_selection(job)
                            .map_err(|_| "Could not retire the excluded selection.")?;
                        for progress in self.progress_trackers() {
                            progress.observe_exclusion(selection.candidate.source_id())?;
                        }
                        continue;
                    }
                    for progress in self.progress_trackers() {
                        progress.mark_incomplete()?;
                    }
                    self.defer_blocked_source(job)?;
                    continue;
                }
                (Err(_), None) => {
                    self.defer_blocked_source(job)?;
                    tracing::debug!(
                        event = "cloud_sync_project_admission_failed",
                        backfill = self.backfill_page,
                        source_kind = ?selection.candidate.source_kind()
                    );
                    continue;
                }
            };
            if !session_paths.includes_path(Path::new(&selection.project))
                || !recorded_paths
                    .iter()
                    .all(|path| session_paths.includes_path(path))
                || !store
                    .repository_policy_is_current(path_policy.generation)
                    .unwrap_or(false)
            {
                self.defer_blocked_source(job)?;
                continue;
            }
            if recorded_paths
                .iter()
                .map(|path| path.as_os_str().len())
                .sum::<usize>()
                > MAX_RECORDED_PROJECT_PATH_BYTES
            {
                self.defer_blocked_source(job)?;
                continue;
            }
            if let Some(origin) = &selection.repository_origin
                && !repository_capture::recheck_repository_project(
                    &policy,
                    &selection.scope,
                    origin,
                    &selection.project,
                    &recorded_paths,
                )
            {
                if let Some(job) = waiting {
                    store
                        .set_cloud_sync_job_state(job, JobState::Interrupted)
                        .map_err(|_| "Could not save the changed capture project state.")?;
                }
                self.defer_blocked_source(job)?;
                continue;
            }
            let recorded_paths = recorded_paths
                .iter()
                .map(|path| path.to_str().map(str::to_owned))
                .collect::<Option<Vec<_>>>()
                .ok_or("Could not freeze the recorded workspace folders.")?;
            if let Some(job) = waiting
                && job.recorded_project_paths.as_ref() != Some(&recorded_paths)
            {
                store
                    .set_cloud_sync_job_state(job, JobState::Interrupted)
                    .map_err(|_| "Could not save the changed capture project state.")?;
                self.state = State::Interrupted;
                self.observe_backfill_problem(
                    &job.identity.source_id,
                    Some(SourceProblem::Blocked),
                )?;
                return Ok(());
            }
            if !current() {
                self.candidates.push_front(selection);
                self.state = State::Paused;
                return Ok(());
            }
            self.unsupported_saved_uploads
                .remove(&job.identity.capture_id);
            if job.state == JobState::Selected
                && (job.recorded_project_paths.as_ref() != Some(&recorded_paths)
                    || job.repository_origin != selection.repository_origin
                    || job.project_path != selection.project)
            {
                store
                    .abandon_cloud_sync_selection(job)
                    .map_err(|_| "Could not save the changed session selection.")?;
                self.request_backfill_refresh();
                continue;
            }
            let retry_reservation = matches!(
                job.state,
                JobState::WaitingForCapacity | JobState::WaitingForReservation
            );
            let updated_observation = if waiting.is_some() {
                let root = policy
                    .roots
                    .iter()
                    .find(|root| root.source_scope_id == selection.scope)
                    .ok_or("The capture source changed. Saved state is kept.")?;
                let source = SourceSelection {
                    source_kind: root.source_kind,
                    path: root.path.clone(),
                };
                let observation = cache
                    .evidence(
                        &policy.account_id,
                        &policy.destination_id,
                        &source,
                        &selection.candidate,
                        &limits,
                    )
                    .and_then(|evidence| {
                        evidence
                            .map(|evidence| {
                                if !current() {
                                    return Err("Cloud upload controls changed.".into());
                                }
                                check_retry_observation(
                                    &mut candidate,
                                    &evidence,
                                    &job.observation_key,
                                    &limits,
                                )
                            })
                            .transpose()
                    });
                if !current() {
                    self.state = State::Paused;
                    return Ok(());
                }
                if matches!(observation, Ok(None)) {
                    self.candidates.push_back(selection);
                    self.state = State::Syncing;
                    return Ok(());
                };
                if let Ok(Some(observation)) = observation
                    && job.identity.source_id == candidate.source_id()
                {
                    Some(observation)
                } else {
                    store
                        .set_cloud_sync_job_state(job, JobState::Interrupted)
                        .map_err(|_| "Could not save the changed capture source state.")?;
                    self.state = State::Interrupted;
                    self.observe_backfill_problem(
                        &job.identity.source_id,
                        Some(SourceProblem::Blocked),
                    )?;
                    return Ok(());
                }
            } else {
                match selection.refresh_sqlite_measurement(
                    &mut candidate,
                    &limits,
                    &job.observation_key,
                ) {
                    Ok(observation) => observation,
                    Err(_) => {
                        self.defer_blocked_source(job)?;
                        continue;
                    }
                }
            };
            let sections = git_checkout::capture_sections(&candidate, current, &|root| {
                root.to_str()
                    .is_some_and(|root| policy.allows(&selection.scope, root))
            });
            if !current() {
                self.candidates.push_front(selection);
                self.state = State::Paused;
                return Ok(());
            }
            let observation = updated_observation
                .as_deref()
                .unwrap_or(&job.observation_key);
            if waiting.is_none() && updated_observation.is_some() {
                self.refresh_changed_source(&job.identity.source_id)?;
            }
            if waiting.is_none() && accepted_observation.as_deref() == Some(observation) {
                store
                    .abandon_cloud_sync_selection(job)
                    .map_err(|_| "Could not retire the accepted session selection.")?;
                self.request_backfill_refresh();
                continue;
            }
            if self
                .size_rejection(&job.identity.source_id, observation)
                .is_some_and(|rejection| rejection.capture_bytes == limits.capture_bytes)
            {
                self.defer_blocked_source(job)?;
                continue;
            }
            let refreshed_job = if waiting.is_none() && updated_observation.is_some() {
                Some(
                    store
                        .refresh_cloud_sync_selection_observation(job, observation)
                        .map_err(|_| "Could not save the measured session version.")?,
                )
            } else {
                None
            };
            let job = refreshed_job.as_ref().unwrap_or(job);
            if reopen.is_none() {
                // Keep the saved job's place when another source can proceed.
                self.reservation_cursor = Some(job.identity.source_id.clone());
            }
            let session_binding = (!retry_reservation)
                .then(|| session_sync::capture_binding(store, &policy, &selection, &candidate))
                .flatten();
            let dispatched = std::cell::Cell::new(None);
            let reservation_ready = || {
                if !current() {
                    return Err(antiburn_cloud_capture::TransportError::Rejected);
                }
                let result =
                    store.begin_cloud_sync_reservation(job, observation, session_binding.as_ref());
                dispatched.set(Some(result.is_ok()));
                result.map_err(|_| antiburn_cloud_capture::TransportError::Rejected)
            };
            let source = upload::Source::from_candidate(&candidate);
            let source_authority = || repository_capture::saved_job_origin_current(job);
            let codex_state = || check_job_codex_state(store, &policy, job);
            let mut transport = upload::HttpTransport::new(
                engine,
                account_current,
                current,
                job.resource_origin
                    .as_deref()
                    .ok_or("Confirm Cloud sync for this service.")?,
                Some(source),
            )
            .with_membership_generation(job.membership_generation.as_deref())
            .with_source_authority(&source_authority)
            .with_codex_state(&codex_state)
            .with_expected_file_generation(observation)
            .with_reservation_ready(&reservation_ready);
            let result = if retry_reservation {
                host.spool()?.retry_reservation(
                    job.identity.clone(),
                    &candidate,
                    sections,
                    &mut transport,
                )
            } else {
                host.spool()?
                    .capture(job.identity.clone(), &candidate, sections, &mut transport)
            };
            let mut job = job.clone();
            match dispatched.get() {
                Some(true) => {
                    job.state = JobState::Pending;
                    job.reservation_retry_at = None;
                    job.observation_key = observation.to_owned();
                }
                Some(false) => return Err("Could not save capture dispatch state.".into()),
                None => {}
            }
            let releasing_preparation = matches!(result, Err(CaptureError::Limit))
                && self.schedule_size_recovery(store, host.spool()?, &job, limits.capture_bytes)?;
            if !current() {
                self.state = State::Paused;
                return Ok(());
            }
            if releasing_preparation {
                self.state = State::Interrupted;
                self.observe_backfill_problem(
                    &job.identity.source_id,
                    Some(SourceProblem::Blocked),
                )?;
                return Ok(());
            }
            if matches!(
                result,
                Err(antiburn_cloud_capture::Error::FileGenerationChanged)
            ) {
                if retry_reservation {
                    // A prior reservation can exist even when the latest pin failed.
                    // Keep the same ID and record until its cancellation is confirmed.
                    store
                        .set_cloud_sync_job_state(&job, JobState::Interrupted)
                        .map_err(|_| "Could not save the changed capture source state.")?;
                    self.state = State::Interrupted;
                    self.observe_backfill_problem(
                        &job.identity.source_id,
                        Some(SourceProblem::Blocked),
                    )?;
                    return Ok(());
                } else {
                    store.abandon_cloud_sync_unreserved(&job).map_err(
                        |_| "Could not retire a job whose source changed before reservation.",
                    )?;
                }
                file_refresh_due = true;
                self.refresh_changed_source(&job.identity.source_id)?;
                tracing::debug!(
                    event = "cloud_sync_capture_decision",
                    backfill = self.backfill_page,
                    outcome = "file_generation_changed_before_reservation"
                );
                continue;
            }
            if transport.failure == Some(upload::Failure::SourceSuppressed) {
                store.suppress_cloud_sync(&job).map_err(
                    |_| "Could not save the Cloud deletion outcome. Saved captures are kept.",
                )?;
                if let Some(app) = engine.session_sync_app() {
                    session_sync::notify(app);
                }
                host.spool()?.cancel(&job.identity).map_err(
                    |_| "Cloud deletion is saved, but its empty local entry needs cleanup.",
                )?;
                self.state = State::Ready;
                return Ok(());
            }
            self.state = transport_state(transport.failure, &result);
            if transport.failure == Some(upload::Failure::RouteDenied) {
                self.defer_route_denial(transport.retry_after);
            }
            if result.is_ok() {
                self.codex_state_waits.remove(&job.identity.capture_id);
            }
            let codex_failure = transport.codex_failure.take();
            let capacity_refused = matches!(
                result,
                Err(antiburn_cloud_capture::Error::Transport(
                    antiburn_cloud_capture::TransportError::Backpressure
                ))
            );
            let saved_entries = host
                .spool()?
                .entries()
                .map_err(|_| "Could not read interrupted capture state.")?;
            if job.state == JobState::Selected
                && matches!(
                    result,
                    Err(CaptureError::Limit
                        | CaptureError::InvalidSource
                        | CaptureError::UnsupportedSource)
                )
                && host.spool()?.is_absent(&job.identity).unwrap_or(false)
            {
                self.defer_blocked_source(&job)?;
                continue;
            }
            let state = match (
                codex_failure.as_ref().or(result.as_ref().err()),
                saved_entries
                    .iter()
                    .find(|entry| entry.identity == job.identity),
            ) {
                (Some(CaptureError::SourceExcluded), _) => JobState::CodexExcluded,
                (Some(CaptureError::EligibilityUnverified), _) => {
                    JobState::CodexEligibilityUnverified
                }
                (_, Some(entry))
                    if matches!(
                        entry.state,
                        CaptureState::Queued | CaptureState::AwaitingIntegrity
                    ) =>
                {
                    JobState::Queued
                }
                (_, Some(entry))
                    if (capacity_refused
                        || matches!(
                            codex_failure,
                            Some(CaptureError::Busy | CaptureError::CodexStatePending)
                        ))
                        && entry.state == CaptureState::Preparing
                        && entry.reservation_id.is_none()
                        && entry.manifest.is_none()
                        && entry.upload_plan.is_none()
                        && entry.server_status.is_none()
                        && !entry.completion_submitted =>
                {
                    JobState::WaitingForCapacity
                }
                (Some(CaptureError::SpoolCapacity), None)
                    if !retry_reservation
                        && host.spool()?.is_absent(&job.identity).unwrap_or(false) =>
                {
                    JobState::WaitingForLocalCapacity
                }
                (error, Some(entry))
                    if entry.state == CaptureState::Preparing
                        && entry.reservation_request.is_some()
                        && (transport.failure == Some(upload::Failure::Offline)
                            || matches!(
                                error,
                                Some(
                                    CaptureError::SpoolCapacity
                                        | CaptureError::Transport(TransportError::Offline)
                                )
                            )) =>
                {
                    JobState::WaitingForReservation
                }
                _ => JobState::Interrupted,
            };
            if state == JobState::WaitingForCapacity {
                if let Some(progress) = &mut self.backfill_progress {
                    progress.record_decision("reservation_capacity");
                }
                let delay = transport.retry_after.unwrap_or(RESERVATION_RETRY_DELAY);
                if matches!(
                    codex_failure,
                    Some(CaptureError::Busy | CaptureError::CodexStatePending)
                ) {
                    self.state = State::Syncing;
                }
                // Round up persisted seconds so a restart cannot shorten the delay.
                let retry_at = now().saturating_add(delay.as_secs() as i64 + 1);
                store
                    .defer_cloud_sync_reservation(&job, retry_at)
                    .map_err(|_| "Could not save reservation backpressure.")?;
            } else if state == JobState::WaitingForReservation {
                let delay = transport.retry_after.unwrap_or(RESERVATION_RETRY_DELAY);
                store
                    .defer_cloud_sync_reservation_replay(
                        &job,
                        now().saturating_add(delay.as_secs() as i64 + 1),
                    )
                    .map_err(|_| "Could not save the reservation retry time.")?;
            } else if state == JobState::WaitingForLocalCapacity {
                if let Some(progress) = &mut self.backfill_progress {
                    progress.record_decision("spool_capacity");
                }
                let delay = RESERVATION_RETRY_DELAY;
                store
                    .defer_cloud_sync_local_capture(
                        &job,
                        now().saturating_add(delay.as_secs() as i64 + 1),
                    )
                    .map_err(|_| "Could not save local capture backpressure.")?;
                self.state = State::Syncing;
            } else {
                store
                    .set_cloud_sync_job_state(&job, state)
                    .map_err(|_| "Could not save capture progress.")?;
            }
            if result.is_err() && transport.failure.is_none() && !state.waiting_for_capture() {
                self.state = State::Interrupted;
            }
            if state == JobState::CodexExcluded {
                self.state = State::Ready;
                self.observe_codex_exclusion(&job.identity.source_id)?;
            } else {
                self.observe_backfill_problem(
                    &job.identity.source_id,
                    (state == JobState::Interrupted || state.codex_held())
                        .then_some(SourceProblem::Blocked),
                )?;
            }
            tracing::debug!(
                event = "cloud_sync_capture_decision",
                backfill = self.backfill_page,
                job_state = ?state,
                succeeded = result.is_ok(),
                transport_failure = ?transport.failure
            );
            return Ok(());
        }
        self.state = if jobs.iter().any(|job| {
            job.allowed(&policy)
                && (job.state.codex_unverified()
                    || job.state.recovering_preparation()
                    || job.state == JobState::Interrupted)
        }) {
            State::Interrupted
        } else if self.unsupported_format
            || jobs.iter().any(|job| {
                job.allowed(&policy)
                    && self
                        .retry_deadlines
                        .get(&job.identity.capture_id)
                        .is_some_and(|(_, reason)| *reason == upload::Failure::Unavailable)
            })
        {
            State::UploadUnavailable
        } else if self.discovery_blocked
            || jobs
                .iter()
                .any(|job| job.allowed(&policy) && job.state == JobState::Fenced)
        {
            State::Fenced
        } else if file_refresh_due
            || !can_poll_integrity
                && entries.iter().any(|entry| {
                    entry.state == CaptureState::AwaitingIntegrity
                        && jobs.iter().any(|job| {
                            !job.state.codex_held()
                                && job.identity == entry.identity
                                && job.allowed(&policy)
                        })
                })
            || jobs.iter().any(|job| {
                job.allowed(&policy)
                    && (job.state.waiting_for_capture() || job.state == JobState::Selected)
            })
        {
            State::Syncing
        } else {
            State::Ready
        };
        self.continue_discovery |= matches!(discovery, DiscoveryRefresh::YieldedDiscoverySlice);
        self.saved_job_page_only = only_saved_page && !file_refresh_due;
        Ok(())
    }
}

fn transport_failure<T>(
    failure: Option<upload::Failure>,
    result: &Result<T, CaptureError>,
) -> Option<upload::Failure> {
    failure.or(match result {
        Err(CaptureError::Transport(error)) => Some(match error {
            TransportError::Backpressure => upload::Failure::Backpressure,
            TransportError::Offline => upload::Failure::Offline,
            TransportError::Unauthorized => upload::Failure::Unauthorized,
            TransportError::Conflict => upload::Failure::Conflict,
            TransportError::Rejected => upload::Failure::Rejected,
        }),
        _ => None,
    })
}

fn transport_state<T>(failure: Option<upload::Failure>, result: &Result<T, CaptureError>) -> State {
    match transport_failure(failure, result) {
        Some(upload::Failure::Backpressure) => State::Syncing,
        Some(upload::Failure::Offline) => State::Offline,
        Some(upload::Failure::Unauthorized) => State::ReauthRequired,
        Some(upload::Failure::RouteDenied) => State::RouteDenied,
        Some(upload::Failure::Unavailable) => State::UploadUnavailable,
        Some(upload::Failure::Conflict) => State::Fenced,
        Some(upload::Failure::Rejected) => State::Interrupted,
        Some(upload::Failure::SourceSuppressed) => State::Ready,
        None if result.is_ok() => State::Syncing,
        None => State::Interrupted,
    }
}

fn status(
    store: &Store,
    host: &mut capture::Host,
    engine: &impl RequestAuthority,
    state: State,
) -> Result<Status, String> {
    status_for_destination(store, host, engine, state, None, None)
}

/// Read one destination and refresh its scan counters from the same spool snapshot.
/// An absent runner leaves scan state unchanged. This does not request upload work.
fn status_for_destination(
    store: &Store,
    host: &mut capture::Host,
    authority: &impl RequestAuthority,
    state: State,
    team: Option<&str>,
    runner: Option<&mut Runner>,
) -> Result<Status, String> {
    let session = authority
        .with_engine(|engine| engine.session().cloned())
        .map_err(|_| "Cloud is unavailable.")?;
    let Some(session) = session else {
        return Ok(Status {
            status: State::ReauthRequired,
            ..Status::default()
        });
    };
    let destination = team.unwrap_or(&session.workspace.id);
    let policy = store
        .cloud_sync_policy_for_origins(
            &session.user.id,
            destination,
            &session.resource,
            &session.iss,
        )
        .map_err(|_| "Could not read Cloud sync consent.")?;
    let mut status = Status {
        status: state,
        account_id: Some(session.user.id.clone()),
        destination_id: Some(destination.to_owned()),
        ..Status::default()
    };
    let Some(policy) = policy else {
        status.status = State::ConsentRequired;
        return Ok(status);
    };
    status = saved_policy_status(&policy, state);
    let mut jobs = Vec::new();
    let spool = host.spool()?;
    let entries = spool
        .entries()
        .map_err(|_| "Could not read saved capture progress.")?;
    let can_offer_retry = !policy.paused
        && policy.team_grant_id.is_none()
        && session.allows(auth::DeviceAction::CaptureWrite)
        && !matches!(state, State::ReauthRequired | State::StorageUnavailable);
    let recovery_runner = runner
        .as_deref()
        .filter(|_| can_offer_retry && state != State::Paused);
    let recovery_known = recovery_runner.is_some();
    status.automatic_recovery_count = recovery_runner.map(|_| 0);
    let mut pending_upload = false;
    store
        .visit_cloud_sync_jobs(&session.user.id, destination, &session.resource, |job| {
            if !job.allowed(&policy) {
                return Ok(());
            }
            if job.state == JobState::CodexExcluded {
                return Ok(());
            }
            let entry = entry_for_job(&entries, &job);
            if entry.is_some_and(|entry| entry.identity != job.identity) {
                status.interrupted_count += 1;
                status.recovery_required_count += 1;
                return Ok(());
            }
            if entry.is_some() {
                jobs.push(job.clone());
            }
            let is_empty = empty_preparation(spool, &job, entry);
            if job.state.codex_unverified() {
                status.interrupted_count += 1;
                status.recovery_required_count += 1;
                status.retry_available |=
                    can_offer_retry && saved_retry(&job, entry, is_empty).is_some();
                return Ok(());
            }
            pending_upload |= recovery_runner
                .is_some_and(|runner| runner.has_scheduled_upload(&job, entry, is_empty, state));
            let retry = saved_retry(&job, entry, is_empty);
            if retry.is_some()
                && recovery_runner.is_some_and(|runner| {
                    entry.is_some_and(|entry| {
                        entry.state == CaptureState::AwaitingIntegrity
                            && !entry.completion_submitted
                            && runner.saved_finalization_recovery(entry)
                                == Some(FinalizationRecovery::Exhausted)
                    })
                })
            {
                // Keep polling for a lost acknowledgment, but offer Retry to resubmit.
                status.interrupted_count += 1;
                status.retry_available = true;
                return Ok(());
            }
            if recovery_runner.is_some_and(|runner| {
                runner.will_recover_automatically(&job, entry, is_empty, state)
            }) {
                if let Some(count) = &mut status.automatic_recovery_count {
                    *count += 1;
                }
                status.queued_count += 1;
                return Ok(());
            }
            status.retry_available |= can_offer_retry
                && retry.is_some_and(|retry| {
                    retry != SavedRetry::ClearDelay
                        || matches!(
                            state,
                            State::Offline
                                | State::UploadUnavailable
                                | State::RouteDenied
                                | State::Fenced
                                | State::Interrupted
                        )
                });
            if (entry.is_none()
                && retry.is_none()
                && !matches!(
                    job.state,
                    JobState::Selected | JobState::WaitingForLocalCapacity
                ))
                || entry.is_some_and(|entry| {
                    matches!(
                        entry.state,
                        CaptureState::Preparing | CaptureState::Cancelled
                    ) && !is_empty
                })
            {
                status.interrupted_count += 1;
                status.recovery_required_count += 1;
                return Ok(());
            }
            match job.state {
                JobState::Selected
                | JobState::Pending
                | JobState::WaitingForReservation
                | JobState::WaitingForCapacity
                | JobState::WaitingForLocalCapacity
                | JobState::Queued => status.queued_count += 1,
                JobState::Interrupted
                | JobState::Recovering
                | JobState::CancellingPreparation
                | JobState::CancellationConfirmed => status.interrupted_count += 1,
                JobState::Fenced => status.fenced_count += 1,
                JobState::Accepted
                | JobState::Suppressed
                | JobState::Abandoned
                | JobState::CodexExcluded
                | JobState::CodexEligibilityUnverified
                | JobState::CodexLocalEligibilityUnverified => {}
            }
            Ok(())
        })
        .map_err(|_| "Could not read capture progress.")?;
    if team.is_none() {
        (status.accepted_count, status.suppressed_count) = store
            .cloud_sync_outcome_counts(&session.user.id, destination, &session.resource)
            .map_err(|_| "Could not read accepted source state.")?;
    }
    let transfers = saved_transfer_progress(&policy, &jobs, &entries)?;
    status.progress = transfers.aggregate;
    if !policy.paused && matches!(state, State::Ready | State::Syncing) {
        status.upload_transfer = transfers.current;
    }
    let (same_grant, signed_in) = authority
        .with_engine(|engine| {
            (
                engine
                    .session()
                    .is_some_and(|active| active.same_grant(&session)),
                engine.status == super::AuthStatus::SignedIn,
            )
        })
        .map_err(|_| "Cloud is unavailable.")?;
    if !same_grant {
        return Ok(Status {
            status: State::ReauthRequired,
            ..Status::default()
        });
    }
    if let Some(runner) = runner {
        runner.restore_progress(store, &policy, &session.grant_id)?;
        for progress in runner
            .backfill_progress
            .iter_mut()
            .chain(&mut runner.background_progress)
        {
            if progress.matches(&policy) && progress.matches_grant(&session.grant_id) {
                progress.observe_transfers(&transfers.plans)?;
            }
        }
        status.storage_known = true;
        let pending_upload = recovery_known
            .then_some(pending_upload && (status.status != State::Offline || signed_in));
        runner.update_runtime_progress(&policy, &session.grant_id, pending_upload, &mut status)?;
    }
    status.storage_known = true;
    Ok(status)
}

/// Return current saved rules. Progress remains unknown until the spool is read.
fn saved_policy_status(policy: &Policy, mut state: State) -> Status {
    if policy.paused {
        state = State::Paused;
    } else if matches!(state, State::Paused | State::ConsentRequired) {
        state = State::Ready;
    }
    let mut status = Status {
        status: state,
        account_id: Some(policy.account_id.clone()),
        destination_id: Some(policy.destination_id.clone()),
        consent_version: Some(policy.consent_version.clone()),
        policy_revision: Some(policy.revision.clone()),
        paused: policy.paused,
        source_confirmation_required: policy.paused,
        saved_folders: Some(saved_folders(policy)),
        selected_sources: policy
            .roots
            .iter()
            .map(|root| SourceSelection {
                source_kind: root.source_kind,
                path: root.path.clone(),
            })
            .collect(),
        project_choices: policy.project_choices.clone(),
        ..Status::default()
    };
    repository_policy::apply_folder_status(&mut status, policy);
    status
}

fn can_return_sync_status(
    authority: &impl RequestAuthority,
    session: &auth::Session,
    account_current: &dyn Fn() -> bool,
) -> bool {
    authority
        .with_engine(|engine| {
            engine
                .session()
                .is_some_and(|active| active.same_grant(session))
                && account_current()
        })
        .unwrap_or(false)
}

/// Restore consent and counters. Use the verified published view while a
/// capture turn owns the spool.
#[tauri::command]
pub(crate) async fn cloud_sync_status(app: tauri::AppHandle) -> Result<Status, String> {
    status_query::read(app).await
}

fn selected_sources(folders: &[Folder]) -> Result<Vec<SourceSelection>, String> {
    let roots = capture::selected_roots(folders);
    if roots.is_empty()
        || roots.len() > MAX_SYNC_SOURCE_ROOTS
        || roots.windows(2).any(|pair| pair[0] == pair[1])
    {
        return Err("Choose valid session sources before confirming Cloud sync.".into());
    }
    let home = antiburn_local::discovery::home_dir();
    for root in &roots {
        let path = Path::new(&root.path);
        if !path.is_absolute()
            || root.path.len() > 4096
            || root.path.chars().any(char::is_control)
            || path.canonicalize().ok().as_deref() != Some(path)
            || (root.source_kind.is_project_only()
                && !home
                    .as_deref()
                    .is_some_and(|home| file_sources::is_default_root(home, root)))
            || if root.source_kind.is_directory() {
                !path.is_dir()
            } else {
                !path.is_file()
            }
        {
            return Err("Choose an existing session source without path aliases.".into());
        }
    }
    Ok(roots)
}

/// Resolve one exact Team through the current account bearer. The Personal
/// binding checks the account adapter only; it never substitutes a destination.
fn eligible_team(
    engine: &mut impl RequestAuthority,
    account: &str,
    destination: &str,
    account_current: &dyn Fn() -> bool,
) -> Result<(String, String), String> {
    let anchor = engine
        .with_engine(|engine| {
            engine
                .session()
                .filter(|session| session.user.id == account)
                .map(|session| DestinationBinding {
                    account_id: account.to_owned(),
                    destination_id: session.workspace.id.clone(),
                })
        })
        .map_err(|_| "Cloud is unavailable.")?
        .ok_or("Cloud account changed.")?;
    engine
        .eligible_workspaces(&anchor, account_current)
        .map_err(|_| "Could not verify Cloud workspaces.")?
        .into_iter()
        .find(|entry| {
            entry.workspace.id == destination && entry.workspace.kind == auth::WorkspaceKind::Team
        })
        .and_then(|entry| {
            entry
                .membership_generation
                .map(|generation| (generation, entry.workspace.name))
        })
        .ok_or_else(|| "The selected team workspace is not available.".into())
}

/// Persist separate ongoing content consent. The policy binds only selected
/// native sources and recorded project/CWD directories, never touched files.
#[tauri::command]
pub(crate) async fn cloud_enable_sync(
    app: tauri::AppHandle,
    mut consent: Consent,
) -> Result<Status, String> {
    if !cfg!(unix) {
        return Err("Session capture is not supported on this platform.".into());
    }
    let controller = app.state::<Controller>();
    let work = controller.sync_work.clone();
    let wake = controller.sync.wake.clone();
    let generation = controller.account_generation.load(Ordering::Acquire);
    let result = work
        .run(move || {
            let controller = app.state::<Controller>();
            let account_current =
                || controller.account_generation.load(Ordering::Acquire) == generation;
            let mut engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            if engine.generation != generation {
                return Err("Cloud account changed. Confirm Cloud sync again.".into());
            }
            let refreshed = engine.refresh(now(), account_current);
            if let Err(error) = refreshed {
                engine.status = error.into();
            }
            super::emit_snapshot(&app, super::snapshot(&app, &engine));
            refreshed.map_err(|_| "Connect to Cloud before confirming sync.")?;
            let binding = DestinationBinding {
                account_id: consent.account_id.clone(),
                destination_id: consent.destination_id.clone(),
            };
            let personal = engine
                .session()
                .is_some_and(|session| binding.matches(session));
            let principal = engine.session().cloned();
            drop(engine);
            let mut authority = SharedEngine::new(&controller.engine, generation);
            if consent.version != ONGOING_CONSENT_VERSION
                || !consent.full_content
                || !consent.ongoing
                || consent.attachments
                || consent.selected_sources.is_empty()
                || consent.selected_sources.len() > MAX_SYNC_SOURCE_ROOTS
                || consent.projects.is_empty()
                || serde_json::to_vec(&consent.project_choices)
                    .map_err(|_| "Could not read confirmed project choices.")?
                    .len()
                    > 524_288
            {
                return Err(
                    "Confirm full session content and ongoing sync for these projects.".into(),
                );
            }
            consent.selected_sources.sort();
            consent.projects.sort();
            validate_project_directories(consent.projects.iter())?;
            let folders = consent
                .selected_sources
                .iter()
                .map(|root| Folder {
                    path: root.path.clone(),
                    source_kind: root.source_kind,
                    selected: true,
                    ..Folder::default()
                })
                .collect::<Vec<_>>();
            let roots = selected_sources(&folders)?;
            if roots != consent.selected_sources || !account_current() {
                return Err("Cloud sources changed. Confirm sync again.".into());
            }
            let store = app.state::<Store>();
            ensure_cloud_setup(&controller.setup_ready, &store)?;
            let anchor = principal
                .as_ref()
                .filter(|session| {
                    session.user.id == binding.account_id
                        && session.workspace.kind == auth::WorkspaceKind::Personal
                })
                .map(|session| DestinationBinding {
                    account_id: session.user.id.clone(),
                    destination_id: session.workspace.id.clone(),
                })
                .ok_or("The selected workspace connection changed.")?;
            let (_, repository_anchors) = super::projects::confirm_project_choices_with_origins(
                &store,
                &mut *controller
                    .project_listing_cache
                    .lock()
                    .map_err(|_| "Project discovery is unavailable.")?,
                &anchor,
                &consent.project_choices,
                &consent.projects.iter().cloned().collect(),
                &account_current,
            )?;
            let team = if personal {
                None
            } else {
                Some(eligible_team(
                    &mut authority,
                    &binding.account_id,
                    &binding.destination_id,
                    &account_current,
                )?)
            };
            let generation = team.as_ref().map(|(generation, _)| generation.as_str());
            let capabilities = upload::capabilities(
                &mut authority,
                &consent.account_id,
                (&consent.destination_id, generation),
                &account_current,
                &account_current,
            );
            let capabilities = capabilities
                .map_err(|_| "Cloud upload is unavailable. No source content was uploaded.")?;
            if !consent
                .projects
                .iter()
                .any(|project| capabilities.supports(project.source_kind))
            {
                return Err("Cloud does not support the session formats in these folders.".into());
            }
            controller
                .capture
                .lock()
                .map_err(|_| "Session capture is unavailable.")?
                .configure_limits(capabilities.limits)?;
            let engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            let session = engine
                .session()
                .filter(|session| {
                    principal
                        .as_ref()
                        .is_some_and(|expected| session.same_grant(expected))
                        && session.user.id == consent.account_id
                        && account_current()
                })
                .cloned()
                .ok_or("The selected workspace connection changed.")?;
            if let Some(move_from) = &consent.move_from {
                verify_project_move_to_new_policy(
                    &store,
                    &session,
                    &binding.destination_id,
                    move_from,
                    &consent.projects,
                    &repository_anchors,
                )?;
            }
            controller.sync.generation.fetch_add(1, Ordering::AcqRel);
            let saved = store
                .save_cloud_sync_policy_with_repositories(
                    (
                        &consent.account_id,
                        &consent.destination_id,
                        &session.resource,
                        &session.iss,
                        team.as_ref()
                            .map(|(generation, name)| (generation.as_str(), name.as_str())),
                    ),
                    &roots,
                    &consent.projects,
                    &consent.project_choices,
                    &repository_anchors,
                    || {
                        account_current()
                            && engine
                                .session()
                                .is_some_and(|active| active.same_grant(&session))
                    },
                )
                .map_err(|_| "Could not save Cloud sync consent.")?;
            drop(engine);
            if personal {
                let mut runner = controller
                    .sync
                    .runner
                    .lock()
                    .map_err(|_| "Cloud sync is unavailable.")?;
                runner.next_reconcile = None;
                runner.state = State::Ready;
            }
            let mut host = controller
                .capture
                .lock()
                .map_err(|_| "Session capture is unavailable.")?;
            let result = status_for_destination(
                &store,
                &mut host,
                &authority,
                State::Ready,
                (!personal).then_some(consent.destination_id.as_str()),
                None,
            )?;
            let result = if personal {
                result
            } else {
                team_policy_status(&saved, Some(result), None)
            }
            .with_device_upload_enabled(controller.sync.device_upload_enabled(&store)?);
            authority
                .with_engine(|engine| super::emit_snapshot(&app, super::snapshot(&app, engine)))
                .map_err(|_| "Cloud is unavailable.")?;
            if !can_return_sync_status(&authority, &session, &account_current) {
                return Err("Cloud account changed. Saved work is kept.".into());
            }
            Ok(emit_status(&app, authority.expected_generation(), result))
        })
        .await;
    wake.notify_one();
    result
}

/// Renew the reviewed Team policy and add only validated new folder choices.
/// Check current membership through the Personal connection.
#[tauri::command]
pub(crate) async fn cloud_reapprove_team_sync(
    app: tauri::AppHandle,
    confirmation: TeamConfirmation,
) -> Result<Status, String> {
    let TeamConfirmation {
        account_id,
        destination_id,
        expected_policy_revision,
        folder_paths,
        additions,
    } = confirmation;
    if folder_paths.is_empty()
        || folder_paths.len() > MAX_SYNC_PROJECT_PATHS
        || !folder_paths
            .iter()
            .all(|path| crate::store::cloud_capture::sync::valid_project_path(path))
    {
        return Err("Reload the saved Team folders before confirming.".into());
    }
    let count = folder_paths.len();
    let confirmed_paths: BTreeSet<_> = folder_paths.into_iter().collect();
    if confirmed_paths.len() != count {
        return Err("Reload the saved Team folders before confirming.".into());
    }
    if additions.len() > MAX_SYNC_PROJECT_PATHS
        || additions.values().any(Vec::is_empty)
        || additions.values().map(Vec::len).sum::<usize>() > MAX_SYNC_PROJECT_BINDINGS
    {
        return Err("Reload projects and choose supported Team folders.".into());
    }
    let choices: BTreeMap<_, _> = additions.keys().map(|id| (id.clone(), true)).collect();
    let projects: BTreeSet<_> = additions.into_values().flatten().collect();
    let controller = app.state::<Controller>();
    let account_generation = controller.account_generation.load(Ordering::Acquire);
    let work = controller.sync_work.clone();
    let wake = controller.sync.wake.clone();
    let result = work
        .run(move || {
            let controller = app.state::<Controller>();
            let account_current =
                || controller.account_generation.load(Ordering::Acquire) == account_generation;
            let mut engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            if !account_current() || engine.generation != account_generation {
                return Err("Cloud account changed. Confirm again.".into());
            }
            engine
                .refresh(now(), account_current)
                .map_err(|_| "Connect to Cloud before confirming saved Team folders.")?;
            let session = engine
                .session()
                .filter(|session| {
                    session.workspace.kind == auth::WorkspaceKind::Personal
                        && session.user.id == account_id
                        && session.workspace.id != destination_id
                })
                .cloned()
                .ok_or("The selected workspace connection changed.")?;
            drop(engine);
            let mut authority = SharedEngine::new(&controller.engine, account_generation);
            let (generation, name) = eligible_team(
                &mut authority,
                &account_id,
                &destination_id,
                &account_current,
            )?;
            let store = app.state::<Store>();
            ensure_cloud_setup(&controller.setup_ready, &store)?;
            let mut repository_anchors = BTreeMap::new();
            if !projects.is_empty() {
                validate_project_directories(projects.iter())?;
                let anchor = DestinationBinding {
                    account_id: session.user.id.clone(),
                    destination_id: session.workspace.id.clone(),
                };
                (_, repository_anchors) = super::projects::confirm_project_choices_with_origins(
                    &store,
                    &mut *controller
                        .project_listing_cache
                        .lock()
                        .map_err(|_| "Project discovery is unavailable.")?,
                    &anchor,
                    &choices,
                    &projects,
                    &account_current,
                )?;
                let capabilities = upload::capabilities(
                    &mut authority,
                    &account_id,
                    (&destination_id, Some(&generation)),
                    &account_current,
                    &account_current,
                )
                .map_err(|_| "Cloud upload is unavailable. No source content was uploaded.")?;
                if !projects
                    .iter()
                    .any(|project| capabilities.supports(project.source_kind))
                {
                    return Err(
                        "Cloud does not support the session formats in these folders.".into(),
                    );
                }
                controller
                    .capture
                    .lock()
                    .map_err(|_| "Session capture is unavailable.")?
                    .configure_limits(capabilities.limits)?;
            }
            let engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            controller.sync.generation.fetch_add(1, Ordering::AcqRel);
            let can_publish = || {
                account_current()
                    && engine
                        .session()
                        .is_some_and(|active| active.same_grant(&session))
            };
            let saved = store
                .renew_cloud_team_sync_policy_with_repositories(
                    (
                        &account_id,
                        &destination_id,
                        &session.resource,
                        &session.iss,
                        Some((&generation, &name)),
                    ),
                    &expected_policy_revision,
                    &confirmed_paths,
                    (!projects.is_empty()).then_some((&projects, &choices, &repository_anchors)),
                    can_publish,
                )
                .map_err(|_| "Could not renew the saved Team folders. Reload and try again.")?;
            let state = if saved.paused {
                State::Paused
            } else {
                State::Ready
            };
            let status = team_policy_status(
                &saved,
                Some(Status {
                    status: state,
                    account_id: Some(account_id),
                    destination_id: Some(destination_id),
                    policy_revision: Some(saved.revision.clone()),
                    ..Status::default()
                }),
                None,
            )
            .with_device_upload_enabled(controller.sync.device_upload_enabled(&store)?);
            if !can_publish() {
                return Err("Cloud account changed. Saved work is kept.".into());
            }
            Ok(emit_status(&app, account_generation, status))
        })
        .await;
    if result.is_ok() {
        wake.notify_one();
    }
    result
}

/// Change one approved Settings group without replacing a paged policy or resuming uploads.
#[tauri::command]
pub(crate) async fn cloud_set_sync_project(
    app: tauri::AppHandle,
    mut change: ProjectChange,
) -> Result<Status, String> {
    use super::projects::confirm_project_sources;
    use crate::store::cloud_capture::sync::valid_project_path;

    if change.projects.len() > MAX_SYNC_PROJECT_BINDINGS
        || change.folder_paths.len() > MAX_SYNC_PROJECT_PATHS
        || change
            .expected_removals
            .as_ref()
            .is_some_and(|removals| removals.len() > MAX_SYNC_PROJECT_BINDINGS)
    {
        return Err("Reload projects and choose a supported Cloud project.".into());
    }
    let group_key = if !change.selected {
        change
            .group_id
            .strip_prefix("saved-")
            .unwrap_or(&change.group_id)
    } else {
        &change.group_id
    };
    if group_key.len() != 43
        || !group_key
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
        || !change
            .folder_paths
            .iter()
            .all(|path| valid_project_path(path))
        || (change.selected && change.expected_removals.is_some())
        || (change.move_from.is_some() && !change.selected)
        || (change.selected && change.projects.is_empty())
    {
        return Err("Reload projects and choose a supported Cloud project.".into());
    }
    let controller = app.state::<Controller>();
    let account_generation = controller.account_generation.load(Ordering::Acquire);
    let work = controller.sync_work.clone();
    let wake = controller.sync.wake.clone();
    if !change.selected {
        controller.sync.generation.fetch_add(1, Ordering::AcqRel);
    }
    let result = work
        .run(move || {
            let controller = app.state::<Controller>();
            let account_current =
                || controller.account_generation.load(Ordering::Acquire) == account_generation;
            let mut engine = controller
                .engine
                .lock()
                .map_err(|_| "Cloud is unavailable.")?;
            if engine.generation != account_generation || !account_current() {
                return Err("Cloud account changed. Reload projects.".into());
            }
            if change.selected {
                let refreshed = engine.refresh(now(), account_current);
                if let Err(error) = refreshed {
                    engine.status = error.into();
                }
                super::emit_snapshot(&app, super::snapshot(&app, &engine));
                refreshed.map_err(|_| "Connect to Cloud before confirming sync.")?;
            }
            let binding = DestinationBinding {
                account_id: change.account_id.clone(),
                destination_id: change.destination_id.clone(),
            };
            let session = engine
                .session()
                .cloned()
                .ok_or("Cloud account changed. Reload projects.")?;
            let personal = binding.matches(&session);
            if session.workspace.kind != auth::WorkspaceKind::Personal
                || session.user.id != binding.account_id
                || !account_current()
            {
                return Err("Cloud account changed. Reload projects.".into());
            }
            let store = app.state::<Store>();
            ensure_cloud_setup(&controller.setup_ready, &store)?;
            let policy = store
                .cloud_sync_policy_for_origins(
                    &binding.account_id,
                    &binding.destination_id,
                    &session.resource,
                    &session.iss,
                )
                .map_err(|_| "Could not read Cloud sync consent.")?
                .ok_or("Confirm Cloud sync first.")?;
            if policy.revision != change.expected_policy_revision {
                return Err("Cloud project choices changed. Reload projects and try again.".into());
            }
            if !personal && !change.selected {
                let can_publish = || {
                    account_current()
                        && engine
                            .session()
                            .is_some_and(|active| active.same_grant(&session))
                };
                let saved = disable_team_folder(&store, &policy, &change, &can_publish)?;
                let result = team_policy_status(&saved, None, None)
                    .with_device_upload_enabled(controller.sync.device_upload_enabled(&store)?);
                if !can_publish() {
                    return Err("Cloud account changed. Saved work is kept.".into());
                }
                return Ok(emit_status(&app, account_generation, result));
            }
            drop(engine);
            let mut authority = SharedEngine::new(&controller.engine, account_generation);
            let anchor = DestinationBinding {
                account_id: session.user.id.clone(),
                destination_id: session.workspace.id.clone(),
            };
            let team = if !personal {
                if !policy.is_team() {
                    return Err("The saved workspace policy changed. Reload projects.".into());
                }
                Some(eligible_team(
                    &mut authority,
                    &binding.account_id,
                    &binding.destination_id,
                    &account_current,
                )?)
            } else {
                None
            };
            let membership_generation = team.as_ref().map(|(generation, _)| generation.as_str());
            let reapprove = membership_generation
                .is_some_and(|generation| policy.needs_team_membership(generation));
             if reapprove && has_folders(&policy) {
                return Err("Confirm the saved Team folders before adding more.".into());
            }
            if !account_current() {
                return Err("Cloud account changed. Reload projects.".into());
            }
            let mut host = controller
                .capture
                .lock()
                .map_err(|_| "Session capture is unavailable.")?;
             let mut repository_anchors = BTreeMap::new();
             let remove_repository = !change.selected && policy.repository_rule_for_group(&change.group_id).is_some();
             let (projects, clear_source_hold) = if change.selected {
                let projects: BTreeSet<_> = std::mem::take(&mut change.projects).into_iter().collect();
                validate_project_directories(projects.iter())?;
                 let (allowed_roots, verified_anchors) = confirm_project_sources(
                    &store,
                    &mut *controller
                        .project_listing_cache
                        .lock()
                        .map_err(|_| "Project discovery is unavailable.")?,
                    &anchor,
                    &[(change.group_id.clone(), true)].into(),
                    &projects,
                    &account_current,
                    antiburn_local::discovery::home_dir().as_deref(),
                    if policy.paused { &policy.roots } else { &[] },
                 )?;
                 repository_anchors = verified_anchors;
                let clear_source_hold = policy.paused
                    && policy.roots.iter().all(|root| {
                        allowed_roots.iter().any(|allowed| {
                            allowed.source_kind == root.source_kind && allowed.path == root.path
                        })
                    });
                if policy.paused && !clear_source_hold {
                    return Err("Restore access to the saved sources or turn off their folders, then save again.".into());
                }
                let capabilities = upload::capabilities(
                    &mut authority,
                    &binding.account_id,
                    (&binding.destination_id, membership_generation),
                    &account_current,
                    &account_current,
                );
                authority
                    .with_engine(|engine| super::emit_snapshot(&app, super::snapshot(&app, engine)))
                    .map_err(|_| "Cloud is unavailable.")?;
                let capabilities = capabilities
                    .map_err(|_| "Cloud upload is unavailable. No source content was uploaded.")?;
                if !projects
                    .iter()
                    .any(|project| capabilities.supports(project.source_kind))
                {
                    return Err("Cloud does not support the session formats in this folder.".into());
                }
                host.configure_limits(capabilities.limits)?;
                if let Some(move_from) = &change.move_from {
                     verify_project_move(&store, &session, &binding.destination_id, move_from, &projects, &repository_anchors)?;
                }
                controller.sync.generation.fetch_add(1, Ordering::AcqRel);
                (projects, clear_source_hold)
            } else {
                (
                     if remove_repository { BTreeSet::new() } else { project_removals(&policy, &change)? },
                    false,
                )
            };
            let engine = controller.engine.lock().map_err(|_| "Cloud is unavailable.")?;
            let can_commit = || {
                account_current()
                    && engine
                        .session()
                        .is_some_and(|active| active.same_grant(&session))
            };
             let saved = if remove_repository {
                 revoke_repository(&store, &policy, &change, &can_commit)
             } else if let Some((generation, name)) = team.as_ref().filter(|_| reapprove) {
                let roots = projects
                    .iter()
                    .map(|project| SourceSelection {
                        source_kind: project.source_kind,
                        path: project.source_path.clone(),
                    })
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .collect::<Vec<_>>();
                let projects = projects.into_iter().collect::<Vec<_>>();
                 store.reapprove_cloud_sync_policy_with_repositories(
                    &policy,
                    (
                        &binding.account_id,
                        &binding.destination_id,
                        &session.resource,
                        &session.iss,
                        Some((generation, name)),
                    ),
                    &roots,
                     (&projects, &repository_anchors),
                    &[(change.group_id, true)].into(),
                    can_commit,
                )
            } else {
                 store.set_cloud_sync_project_with_repositories(
                    &policy,
                    &change.group_id,
                    change.selected,
                     (&projects, &repository_anchors),
                    clear_source_hold,
                    can_commit,
                )
            }
            .map_err(
                |_| "Could not save the Cloud project change. Reload projects and try again.",
            )?;
            drop(engine);
            if !personal {
                let result = status_for_destination(
                    &store,
                    &mut host,
                    &authority,
                    State::Ready,
                    Some(&saved.destination_id),
                    None,
                )?;
                let result = team_policy_status(&saved, Some(result), None)
                    .with_device_upload_enabled(controller.sync.device_upload_enabled(&store)?);
                if !can_return_sync_status(&authority, &session, &account_current) {
                    return Err("Cloud account changed. Saved work is kept.".into());
                }
                return Ok(emit_status(&app, account_generation, result));
            }
            let mut runner = controller
                .sync
                .runner
                .lock()
                .map_err(|_| "Cloud sync is unavailable.")?;
            let device_enabled = controller.sync.device_upload_enabled(&store)?;
            if change.selected && !saved.paused && device_enabled {
                runner.next_reconcile = None;
                runner.state = State::Ready;
            }
            let result = status(&store, &mut host, &authority, runner.state)
                .unwrap_or_else(|_| saved_policy_status(&saved, State::StorageUnavailable))
                .with_device_upload_enabled(device_enabled);
            if !can_return_sync_status(&authority, &session, &account_current) {
                return Err("Cloud account changed. Saved work is kept.".into());
            }
            Ok(emit_status(&app, account_generation, result))
        })
        .await;
    wake.notify_one();
    result
}

/// Turn off only current saved Team consent. A saved-only row names one exact
/// directory and never needs Git grouping, provider access, or a team bearer.
fn disable_team_folder(
    store: &Store,
    policy: &Policy,
    change: &ProjectChange,
    current: &dyn Fn() -> bool,
) -> Result<Policy, String> {
    if change.selected
        || !change.projects.is_empty()
        || !policy.is_team()
        || change.account_id != policy.account_id
        || change.destination_id != policy.destination_id
        || change.expected_policy_revision != policy.revision
        || !current()
    {
        return Err("Reload the saved team folder and try turning it off again.".into());
    }
    if policy.repository_rule_for_group(&change.group_id).is_some() {
        return revoke_repository(store, policy, change, current).map_err(|_| {
            "Could not turn off team folder uploads. Reload folders and try again.".into()
        });
    }
    let removals = project_removals(policy, change)?;
    store
        .set_cloud_sync_project(policy, &change.group_id, false, &removals, false, current)
        .map_err(|_| "Could not turn off team folder uploads. Reload folders and try again.".into())
}

/// Remove an exact saved path without access to its provider or Git metadata.
fn project_removals(
    policy: &Policy,
    change: &ProjectChange,
) -> Result<BTreeSet<ProjectSelection>, String> {
    let removals: BTreeSet<_> = if change.group_id.starts_with("saved-") {
        let [path] = change.folder_paths.as_slice() else {
            return Err("Choose one exact saved folder.".into());
        };
        if saved_team_folder_id(path) != change.group_id {
            return Err("The saved folder changed. Reload it and try again.".into());
        }
        if policy.projects.iter().any(|project| {
            project.project_path != *path && Path::new(path).starts_with(&project.project_path)
        }) {
            return Err("Turn off the enclosing saved folder first.".into());
        }
        policy
            .projects
            .iter()
            .filter(|project| project.project_path == *path)
            .cloned()
            .collect()
    } else {
        super::projects::group_projects_to_remove(
            &change.group_id,
            &change.folder_paths,
            &policy.projects,
        )?
    };
    if removals.is_empty() {
        return Err("The saved folder changed. Reload it and try again.".into());
    }
    if let Some(expected) = &change.expected_removals
        && expected.iter().collect::<BTreeSet<_>>() != removals.iter().collect()
    {
        return Err("The saved folder paths changed. Reload folders before moving them.".into());
    }
    Ok(removals)
}

/// Change upload admission for every destination on this device. OFF fences
/// in-flight work before waiting. ON requires the caller's current Personal
/// connection and does not retry interrupted captures.
#[tauri::command]
pub(crate) async fn cloud_set_sync_enabled(
    app: tauri::AppHandle,
    enabled: bool,
    binding: Option<DestinationBinding>,
) -> Result<Status, String> {
    let controller = app.state::<Controller>();
    let work = controller.sync_work.clone();
    let wake = controller.sync.wake.clone();
    let account_generation = controller.account_generation.load(Ordering::Acquire);
    let expected_pause = if enabled {
        controller.sync.device_pause.load(Ordering::Acquire)
    } else {
        controller.sync.fence_device_uploads()
    };
    let result = work
        .run(move || {
            let controller = app.state::<Controller>();
            let store = app.state::<Store>();
            ensure_cloud_setup(&controller.setup_ready, &store).inspect_err(|_| {
                if !enabled {
                    controller.sync.fail_device_switch(expected_pause);
                }
            })?;
            device_upload::save_switch(
                &controller,
                &store,
                enabled,
                binding.as_ref(),
                expected_pause,
                account_generation,
            )?;
            let result =
                status_query::read_exact(&app, account_generation, None).unwrap_or_else(|_| {
                    Status {
                        status: State::StorageUnavailable,
                        device_upload_enabled: controller
                            .sync
                            .device_upload_enabled(&store)
                            .unwrap_or(false),
                        ..Status::default()
                    }
                });
            Ok(emit_status(&app, account_generation, result))
        })
        .await;
    wake.notify_one();
    result
}

/// Retry saved work in one destination. Keep saved chunks, plans, consent, and
/// the device upload switch. A verified empty preparation can get a new ID after
/// Cloud confirms cancellation of its saved reservation, if it has one.
#[tauri::command]
pub(crate) async fn cloud_retry_sync(
    app: tauri::AppHandle,
    binding: DestinationBinding,
    expected_policy_revision: String,
) -> Result<Status, String> {
    change_saved_upload_work(app, binding, expected_policy_revision, SyncWork::Retry).await
}

/// Start a fresh scan of one workspace's saved folders. This does not change
/// consent, resume device uploads, retry failed jobs, or clear source outcomes.
/// Skip matching acceptance receipts and keep local deletion markers.
#[tauri::command]
pub(crate) async fn cloud_backfill_sync(
    app: tauri::AppHandle,
    binding: DestinationBinding,
    expected_policy_revision: String,
) -> Result<Status, String> {
    change_saved_upload_work(app, binding, expected_policy_revision, SyncWork::Backfill).await
}

/// Reject an action from an older view before checking Team membership or
/// touching saved jobs. The Cloud permit serializes policy writes with Retry.
fn retry_policy_for_revision(
    store: &Store,
    session: &auth::Session,
    binding: &DestinationBinding,
    expected_revision: &str,
) -> Result<Policy, String> {
    if session.user.id != binding.account_id {
        return Err("Cloud account changed. Saved work is kept.".into());
    }
    let policy = store
        .cloud_sync_policy_for_origins(
            &binding.account_id,
            &binding.destination_id,
            &session.resource,
            &session.iss,
        )
        .map_err(|_| "Could not read Cloud sync consent.")?
        .ok_or("Confirm Cloud sync first.")?;
    if policy.revision != expected_revision {
        return Err("Cloud folder choices changed. Reload before retrying saved work.".into());
    }
    Ok(policy)
}

#[cfg(all(test, unix))]
#[path = "tests/sync_integration_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "tests/sync_paging_integration_tests.rs"]
mod paging_tests;

#[cfg(all(test, unix, debug_assertions))]
#[path = "tests/sync_scheduler_integration_tests.rs"]
mod scheduler_tests;

#[cfg(test)]
#[path = "tests/sync_consent_tests.rs"]
mod consent_tests;

#[cfg(test)]
#[path = "tests/sync_capacity_tests.rs"]
mod capacity_tests;

#[cfg(test)]
#[path = "tests/sync_workspace_status_integration_tests.rs"]
mod workspace_status_tests;
