//! The records the store reads and writes.
//!
//! These are storage shapes, not wire shapes: the IPC layer maps them into the
//! camelCase payloads in [`crate::dto`]. Keeping the two apart means a schema
//! change never silently alters what the webview receives.

use antiburn_local::analysis::StoredResume;
use serde::{Deserialize, Serialize};

/// A session identity includes the execution environment, agent, and session ID. IDs
/// can repeat across agents or environments. `Ord` supplies deterministic full-identity
/// ordering.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct SessionKey {
    pub environment_key: String,
    pub agent: String,
    pub session_id: String,
}

/// The single writer connection supplies this process-local revision through
/// `total_changes()` under the Store mutex. Row evidence and its revision share one
/// critical section. Committed row changes advance the revision. Reopening the database
/// starts a new revision scope.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Revision(pub u64);

/// Each inserted session receives an incarnation from an increasing persisted counter.
/// Updates preserve it. Re-created keys receive higher values. Pre-migration rows
/// retain zero.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Incarnation(pub u64);

/// This row evidence includes its incarnation and activity epoch. The writer reads it
/// together with a [`Revision`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Presence {
    pub key: SessionKey,
    pub incarnation: Incarnation,
    pub epoch: i64,
}

/// An existing session has this published model evidence. Missing sessions produce no row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PublishedModel {
    pub key: SessionKey,
    pub incarnation: Incarnation,
    pub published_fence: Option<i64>,
    pub model: Option<String>,
    pub provider: Option<String>,
}

/// The next active-window page starts strictly after this full cursor.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActiveCursor {
    pub epoch: i64,
    pub session_id: String,
    pub environment_key: String,
    pub agent: String,
}

impl ActiveCursor {
    /// Create a cursor after the last row.
    pub fn after(last: &Presence) -> Self {
        Self {
            epoch: last.epoch,
            session_id: last.key.session_id.clone(),
            environment_key: last.key.environment_key.clone(),
            agent: last.key.agent.clone(),
        }
    }
}

/// The durable lifecycle state for one remediation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RemediationState {
    Reserved,
    Writing,
    RecoveryNeeded,
    WaitingForPromptUse,
    Watching,
    Fixed,
    Recurred,
}

impl RemediationState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Reserved => "reserved",
            Self::Writing => "writing",
            Self::RecoveryNeeded => "recoveryNeeded",
            Self::WaitingForPromptUse => "waitingForPromptUse",
            Self::Watching => "watching",
            Self::Fixed => "fixed",
            Self::Recurred => "recurred",
        }
    }
}

impl std::str::FromStr for RemediationState {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "reserved" => Ok(Self::Reserved),
            "writing" => Ok(Self::Writing),
            "recoveryNeeded" => Ok(Self::RecoveryNeeded),
            "waitingForPromptUse" => Ok(Self::WaitingForPromptUse),
            "watching" => Ok(Self::Watching),
            "fixed" => Ok(Self::Fixed),
            "recurred" => Ok(Self::Recurred),
            _ => Err("unknown remediation state"),
        }
    }
}

/// Values needed to create one durable remediation watch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remediation {
    pub remediation_id: String,
    pub target_key: String,
    pub environment_key: String,
    pub agent: String,
    pub scope_kind: String,
    pub scope_key: String,
    pub state: RemediationState,
    /// The purpose of a new row. Legacy rows may still have no origin in the database.
    pub origin: String,
    /// The copied-prompt group. Legacy and non-prompt actions have no group.
    pub prompt_group_id: Option<String>,
    pub definition_json: String,
    pub result_json: String,
    pub created_at_epoch: i64,
    pub effective_boundary_ms: Option<i64>,
}

/// One exact evidence identity checked in the watch creation transaction.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemediationEvidenceGuard {
    pub environment_key: String,
    pub agent: String,
    pub session_id: String,
    pub source_generation: i64,
    pub published_fence: i64,
    pub source_fingerprint: Option<String>,
    pub processed_fingerprint: Option<String>,
    pub parser_revision: i64,
    pub analyzer_revision: i64,
    pub evidence_schema_revision: i64,
}

/// One persisted remediation and its current verification revision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemediationRecord {
    pub remediation_id: String,
    pub target_key: String,
    pub state: RemediationState,
    pub environment_key: String,
    pub agent: String,
    pub scope_kind: String,
    pub scope_key: String,
    pub definition_json: String,
    pub result_json: String,
    pub dirty_revision: i64,
    pub evaluated_revision: i64,
    pub created_at_epoch: i64,
    pub updated_at_epoch: i64,
    pub effective_boundary_ms: Option<i64>,
    pub verified_at_epoch: Option<i64>,
    pub recurred_at_epoch: Option<i64>,
    pub origin: Option<String>,
    pub prompt_group_id: Option<String>,
    pub action_joined_at_ms: Option<i64>,
}

/// A remediation verification result ready for guarded persistence.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemediationResult {
    pub state: RemediationState,
    pub result_json: String,
    pub evaluated_at_epoch: i64,
    pub transition_at_ms: Option<i64>,
}

impl SessionKey {
    /// Encodes exact session ownership for branch IDs, persistence, and deletion.
    pub(crate) fn to_identity_json(&self) -> String {
        serde_json::to_string(&(&self.environment_key, &self.agent, &self.session_id))
            .expect("session identity serializes")
    }

    pub fn for_origin(
        agent: &str,
        session_id: &str,
        wsl_distro: Option<&str>,
        remote_host_id: Option<&str>,
    ) -> Result<Self, &'static str> {
        let wsl = wsl_distro.map(str::trim).filter(|value| !value.is_empty());
        let remote = remote_host_id.map(str::trim);
        match (wsl, remote) {
            (Some(_), Some(_)) => Err("a session cannot be both WSL and remote"),
            (None, Some("")) => Err("remote host ID is empty"),
            (None, Some(host_id)) => Ok(Self::new(format!("ssh:{host_id}"), agent, session_id)),
            (_, None) => Ok(Self::for_session(agent, session_id, wsl_distro)),
        }
    }

    pub fn remote_host_id(&self) -> Option<&str> {
        self.environment_key
            .strip_prefix("ssh:")
            .filter(|host_id| !host_id.is_empty())
    }

    pub fn new(
        environment_key: impl Into<String>,
        agent: impl Into<String>,
        session_id: impl Into<String>,
    ) -> Self {
        Self {
            environment_key: environment_key.into(),
            agent: agent.into(),
            session_id: session_id.into(),
        }
    }

    /// The key for a session the webview named by agent, id, and (optionally)
    /// WSL distribution — which is all the identity a view ever carries.
    pub fn for_session(agent: &str, session_id: &str, wsl_distro: Option<&str>) -> Self {
        SessionKey::new(environment_key(wsl_distro), agent, session_id)
    }
}

/// The environment key discovery stamps a session with.
///
/// Mirrors `DiscoveryEnvironment::key`, which is what the scan actually writes;
/// a test pins the two together so a divergence cannot silently split a
/// session's rows in half.
pub fn environment_key(wsl_distro: Option<&str>) -> String {
    match wsl_distro
        .map(str::trim)
        .filter(|distro| !distro.is_empty())
    {
        Some(distro) => format!("wsl:{}", distro.to_ascii_lowercase()),
        None => "native".to_string(),
    }
}

/// Cached metadata for one discovered session. The `source_*` pair identifies
/// the provider's source even if other session content is also cached locally.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionRecord {
    pub key: SessionKey,
    /// `file`, `inline`, or `providerDb` — how `source_label` should be read.
    pub source_kind: String,
    /// The transcript's path, or the vendor-store label for a non-file source.
    pub source_label: String,
    pub wsl_distro: Option<String>,
    pub title: Option<String>,
    pub title_source: Option<String>,
    /// Workspace path for local operations, including live checks. Keep a
    /// path inferred from a Claude workspace key out of this field.
    pub cwd: Option<String>,
    /// Last verified local repository root for this session's CWD. Use it for
    /// display and exclusions only. It does not grant project access.
    pub project_root: Option<String>,
    /// Source-recorded path for Cloud discovery. Empty means checked without a
    /// recorded path. NULL marks metadata that still needs a source read.
    pub recorded_cwd: Option<String>,
    /// `cli`, `ide_desktop`, or `unknown`.
    pub surface: String,
    /// Most recent meaningful transcript activity, in unix seconds. A
    /// filesystem mtime is retained only when the source has no usable event
    /// timestamp; see [`Self::activity_source`].
    pub updated_at_epoch: Option<i64>,
    /// For native files, this tracks parent size and worker generations.
    /// Failed recovery keeps only a retry marker with the old comparison time.
    /// Use `unknown` and no timestamp until the next verified event.
    /// If a verified rewrite removes all events, keep its cursor and file
    /// fingerprint with `unknown` activity and no timestamp.
    /// A changed cursor or parent fingerprint lets a verified event replace
    /// a later timestamp.
    pub activity_cursor: String,
    /// Provenance of `updated_at_epoch`: `event` for a meaningful transcript
    /// event, `mtime` for the filesystem fallback, or `unknown` for sources
    /// without a file heartbeat.
    pub activity_source: String,
    pub subagent_count: u32,
    /// The session this one was branched from, when the vendor records it.
    pub fork_parent_session_id: Option<String>,
    pub source_fingerprint: Option<String>,
}

/// A current checkout observed when the scanner first admits a session.
/// This record is local history and supplies no authority to reopen the checkout.
#[derive(Debug)]
pub(crate) struct CheckoutObservation {
    pub(crate) checkout_root: String,
    pub(crate) checkout_identity: String,
    pub(crate) main_root: Option<String>,
    pub(crate) fetch_origin: Option<String>,
    pub(crate) observed_at_epoch: i64,
}

/// A deferred check must remain pending until a scan can check the recorded CWD.
#[derive(Debug)]
pub(crate) enum PiCheckoutCheck {
    Deferred,
    Finished(Option<CheckoutObservation>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceVersionState {
    pub source_fingerprint: Option<String>,
    pub source_generation: i64,
    pub started_at_epoch: Option<i64>,
}

/// Identity of one persisted activity cursor. The source label alone is not
/// enough: native and WSL environments can expose the same provider path.
///
/// `Ord` gives a stable order for a `BTreeSet<SessionActivityKey>`, which the
/// scoped scan passes use to keep a burst's admitted sessions deterministic
/// (phase 5b).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct SessionActivityKey {
    pub environment_key: String,
    pub agent: String,
    pub source_label: String,
}

impl SessionActivityKey {
    pub fn new(
        environment_key: impl Into<String>,
        agent: impl Into<String>,
        source_label: impl Into<String>,
    ) -> Self {
        Self {
            environment_key: environment_key.into(),
            agent: agent.into(),
            source_label: source_label.into(),
        }
    }
}

/// Engine-derived analysis for one session, as cached.
#[derive(Debug, Clone, PartialEq)]
pub struct AnalysisRecord {
    pub key: SessionKey,
    /// Billable tokens per normalized model key, as camelCase JSON.
    pub model_breakdown_json: String,
    /// This JSON groups billable tokens by the catalog key for each observed speed tier.
    pub pricing_breakdown_json: String,
    /// This JSON array puts parent model runs before sub-agent-only runs.
    pub inclusive_models_json: String,
    /// Serialized `InitialContextBreakdown`. `None` until an analysis pass
    /// fills it in.
    pub initial_context_json: Option<String>,
    /// Serialized `BTreeMap<String, SessionSummary>`, one entry per source
    /// (the parent transcript and every discovered child), keyed by
    /// `source_key`. Only a worker pass (one with a `turn_row_store`) writes
    /// this; every other pass leaves it `None`. The drilldown's rows-replay
    /// path reads it back to rebuild per-source metrics without a
    /// transcript — see `analysis::analysis_from_rows`.
    pub source_summaries_json: Option<String>,
    /// Serialized bounded `Vec<ProviderHint>` from the parent source summary.
    /// `None` means the analysis predates this projection or did not observe it.
    pub provider_hints_json: Option<String>,
    /// This fingerprint covers the parent transcript and its sub-agent transcripts.
    pub source_fingerprint: String,
    /// `antiburn_local::analysis::pricing_generation()` at the time of writing.
    pub pricing_generation: i64,
    pub analyzed_generation: i64,
    pub parser_revision: i64,
    pub analyzer_revision: i64,
    pub metrics_schema_revision: i64,
}

/// The persisted lifecycle state for one session's evidence.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceStatus {
    Pending,
    Processing,
    Ready,
    Unsupported,
    Failed,
}

impl EvidenceStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            EvidenceStatus::Pending => "pending",
            EvidenceStatus::Processing => "processing",
            EvidenceStatus::Ready => "ready",
            EvidenceStatus::Unsupported => "unsupported",
            EvidenceStatus::Failed => "failed",
        }
    }
}

impl std::str::FromStr for EvidenceStatus {
    type Err = &'static str;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value {
            "pending" => Ok(EvidenceStatus::Pending),
            "processing" => Ok(EvidenceStatus::Processing),
            "ready" => Ok(EvidenceStatus::Ready),
            "unsupported" => Ok(EvidenceStatus::Unsupported),
            "failed" => Ok(EvidenceStatus::Failed),
            _ => Err("unknown evidence status"),
        }
    }
}

/// A persisted evidence row and its queue state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceRow {
    pub key: SessionKey,
    pub status: EvidenceStatus,
    pub analyzed_generation: Option<i64>,
    pub processed_fingerprint: Option<String>,
    pub parser_revision: Option<i64>,
    pub analyzer_revision: Option<i64>,
    pub evidence_schema_revision: Option<i64>,
    pub evidence_json: Option<String>,
    pub retry_count: i64,
    pub claim_fence: i64,
    pub claimed_at_epoch: Option<i64>,
    pub lease_expires_at_epoch: Option<i64>,
    pub next_attempt_at_epoch: Option<i64>,
    pub analyzed_at_epoch: Option<i64>,
    pub last_error: Option<String>,
    /// The claim fence a winning publish last stamped, or `None` when this
    /// session has never published. Unlike `claim_fence`, a later reclaim or
    /// requeue does not move this value — only the next winning publish
    /// does. See the `v21` migration in `store::schema` for the full
    /// contract.
    pub published_fence: Option<i64>,
}

/// The current revisions for both transcript-derived projections.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProjectionRevisions {
    pub parser_revision: i64,
    pub analyzer_revision: i64,
    pub metrics_schema_revision: i64,
    pub evidence_schema_revision: i64,
}

/// A claimed evidence row.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceClaim {
    pub key: SessionKey,
    pub source_generation: i64,
    pub claim_fence: i64,
    pub retry_count: i64,
}

/// The two failure outcomes available after a claim.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EvidenceFailure {
    Retry {
        next_attempt_at_epoch: i64,
        /// Whether this retry consumes one of the claim's attempts. `false`
        /// for a pass abandoned before it read anything — cancellation, for
        /// example — so it cannot exhaust the attempt cap for a source that
        /// was never actually tried.
        counts_as_attempt: bool,
    },
    Failed {
        revisions: ProjectionRevisions,
    },
}

/// The two successful publication states.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PublishedEvidence {
    Ready,
    Unsupported,
}

impl PublishedEvidence {
    pub fn as_str(self) -> &'static str {
        match self {
            PublishedEvidence::Ready => "ready",
            PublishedEvidence::Unsupported => "unsupported",
        }
    }
}

/// The evidence values produced by one analyzed pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EvidenceCompletion {
    pub claim_fence: i64,
    pub status: PublishedEvidence,
    pub evidence_schema_revision: i64,
    pub evidence_json: String,
}

/// Whether one source in a completed pass resumed from a snapshot or read
/// fully.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourcePublishMode {
    /// The pass appended only new rows for this source, under the claim
    /// fence, alongside its rows already published under
    /// `published_fence`. [`super::Store::publish_projections`] re-stamps
    /// the appended rows onto `published_fence` instead of deleting the
    /// rows already there.
    Resumed,
    /// The pass read this source from the start. Its rows this pass
    /// replace every row already published for it.
    Full,
}

/// One source's fate in a completed pass: how [`super::Store::publish_projections`]
/// handles its rows, and the resume snapshot (if any) to persist for the
/// next pass. A source with no entry in the list a caller passes is
/// treated as [`SourcePublishMode::Full`] with no resume bookkeeping —
/// this is what every pre-resume caller's empty list means, and stays
/// correct for a caller that never claims resume support for any source.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcePublishOutcome {
    pub source_key: String,
    pub mode: SourcePublishMode,
    /// The source's resume snapshot to persist for the next pass. `None`
    /// when the source's adapter does not support resume, or its
    /// end-of-stream state was unsettled — [`super::Store::publish_projections`]
    /// then drops any snapshot already stored for this source instead of
    /// leaving a stale one behind.
    pub resume: Option<StoredResume>,
}

/// One session's token evidence, as the provider-usage aggregation reads it.
///
/// A projection rather than a record: the aggregation needs four columns out
/// of a two-table join and nothing else, and materializing whole
/// [`SessionRecord`]s and [`AnalysisRecord`]s to reach them would read
/// megabytes of metrics JSON per pass.
#[derive(Debug, Clone, PartialEq)]
pub struct UsageEvidenceRecord {
    /// The agent's discovery slug.
    pub agent: String,
    /// Most recent meaningful session activity, in unix seconds. Zero when
    /// the session never carried one, which puts it outside every window.
    pub updated_at_epoch: i64,
    /// Billable tokens per normalized model key, or `None` when the session has
    /// not been analyzed. Absence is "we do not know yet", never "zero".
    pub model_breakdown_json: Option<String>,
    /// This value contains speed-aware billable tokens after a current analysis pass.
    pub pricing_breakdown_json: Option<String>,
    /// Bounded provider hints, or `None` when analysis has not observed them.
    pub provider_hints_json: Option<String>,
    /// Opaque account observations keyed by canonical provider.
    pub provider_accounts_json: String,
}

/// A session [`super::Store::sessions_owning_turn_uuids`] found already
/// holding a published turn row for one of the queried uuids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwningSession {
    pub session_id: String,
    /// When antiburn first indexed this session, RFC3339. Plain text
    /// comparison sorts an earlier value first.
    pub first_seen_at: String,
    /// How many turn rows this session has published under its current
    /// fence — a proxy for how long the session ran.
    pub published_turn_rows: i64,
}

/// One local relationship between two sessions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RelationRecord {
    pub kind: RelationKind,
    /// The related session's id — a sub-agent transcript id, or a fork parent's
    /// session id.
    pub related_id: String,
    pub label: Option<String>,
}

/// What a [`RelationRecord`] describes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelationKind {
    /// A sub-agent this session launched.
    Subagent,
    /// The session this one was branched from.
    ForkParent,
}

impl RelationKind {
    pub fn as_str(self) -> &'static str {
        match self {
            RelationKind::Subagent => "subagent",
            RelationKind::ForkParent => "forkParent",
        }
    }

    /// Parse the stored spelling. Named `parse` rather than `from_str` so it
    /// does not read as an unimplemented `FromStr`.
    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "subagent" => Some(RelationKind::Subagent),
            "forkParent" => Some(RelationKind::ForkParent),
            _ => None,
        }
    }
}

/// A repository located on this machine, plus the user's include choice.
#[derive(Debug, Clone, PartialEq)]
pub struct RepositoryRecord {
    /// Stable identity — the canonical repository root, folded per platform.
    pub key: String,
    pub repo_name: String,
    pub full_name: String,
    /// `accessible`, `permission_denied`, `not_cloned`, or `disabled`.
    pub status: String,
    pub repo_root: Option<String>,
    pub suspected_path: Option<String>,
    pub worktree_count: u32,
    pub session_count: u32,
    pub wsl_distro: Option<String>,
    pub enabled: bool,
}

/// How the app renders itself. `System` follows the OS appearance.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum ThemePreference {
    #[default]
    System,
    Light,
    Dark,
}

impl ThemePreference {
    pub fn as_str(self) -> &'static str {
        match self {
            ThemePreference::System => "system",
            ThemePreference::Light => "light",
            ThemePreference::Dark => "dark",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "system" => Some(ThemePreference::System),
            "light" => Some(ThemePreference::Light),
            "dark" => Some(ThemePreference::Dark),
            _ => None,
        }
    }
}

/// Where the notification window appears.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum NudgePlacement {
    /// Anchored under the tray icon, like the popover. macOS only; other
    /// platforms have no meaningful menu-bar anchor and always use `TopRight`.
    #[default]
    MenuBar,
    TopRight,
}

impl NudgePlacement {
    pub fn as_str(self) -> &'static str {
        match self {
            NudgePlacement::MenuBar => "menuBar",
            NudgePlacement::TopRight => "topRight",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "menuBar" => Some(NudgePlacement::MenuBar),
            "topRight" => Some(NudgePlacement::TopRight),
            _ => None,
        }
    }
}

/// The days of the week the reader works.
///
/// This exists because a weekly allowance does not refill on a schedule that
/// matches the reader. A reader who works Monday to Friday reaches Friday
/// evening with the whole week spent, and a marker that measures plain clock
/// time says they are only 71% through. The marker is right about the calendar
/// and wrong about the reader.
///
/// The variants name whole days, not a count. A count cannot move a marker: it
/// scales the elapsed time and the total time by the same factor and gives
/// back the number it started with. What helps is knowing *which* days do not
/// count, so the marker holds still across them.
///
/// `Seven` is the default, so an install that never opens this setting keeps
/// exactly the behaviour it had before the setting existed.
///
/// A reader whose week is neither Monday-first nor contiguous — Tuesday to
/// Saturday, say — is not served by these three. A `Custom` variant with its
/// own day set can be added here later; the stored value is a name and not a
/// number, so that addition needs no migration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum WorkingWeek {
    /// Monday to Friday. Saturday and Sunday do not count.
    Five,
    /// Monday to Saturday. Sunday does not count.
    Six,
    /// Every day counts. The default, and the behaviour before this setting.
    #[default]
    Seven,
}

impl WorkingWeek {
    pub fn as_str(self) -> &'static str {
        match self {
            WorkingWeek::Five => "five",
            WorkingWeek::Six => "six",
            WorkingWeek::Seven => "seven",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "five" => Some(WorkingWeek::Five),
            "six" => Some(WorkingWeek::Six),
            "seven" => Some(WorkingWeek::Seven),
            _ => None,
        }
    }

    /// Whether the reader works on `weekday`.
    pub fn includes(self, weekday: time::Weekday) -> bool {
        match self {
            WorkingWeek::Seven => true,
            WorkingWeek::Six => weekday != time::Weekday::Sunday,
            WorkingWeek::Five => {
                !matches!(weekday, time::Weekday::Saturday | time::Weekday::Sunday)
            }
        }
    }

    /// Whether every day counts. The caller can then use plain clock time and
    /// skip the day-by-day walk.
    pub fn is_every_day(self) -> bool {
        self == WorkingWeek::Seven
    }
}

/// When the menu bar shows the free-disk-space number.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum DiskSpaceDisplay {
    Always,
    /// The default: the number appears only while space is below the
    /// threshold, so a healthy machine keeps a quiet menu bar.
    #[default]
    WhenLow,
    Never,
}

impl DiskSpaceDisplay {
    pub fn as_str(self) -> &'static str {
        match self {
            DiskSpaceDisplay::Always => "always",
            DiskSpaceDisplay::WhenLow => "whenLow",
            DiskSpaceDisplay::Never => "never",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "always" => Some(DiskSpaceDisplay::Always),
            "whenLow" => Some(DiskSpaceDisplay::WhenLow),
            "never" => Some(DiskSpaceDisplay::Never),
            _ => None,
        }
    }
}

/// The metric shown in every session's activity badge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
pub enum SessionBadgeMetric {
    #[default]
    Cost,
    WeeklyPercent,
    FiveHourPercent,
}

impl SessionBadgeMetric {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cost => "cost",
            Self::WeeklyPercent => "weeklyPercent",
            Self::FiveHourPercent => "fiveHourPercent",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value {
            "cost" => Some(Self::Cost),
            "weeklyPercent" => Some(Self::WeeklyPercent),
            "fiveHourPercent" => Some(Self::FiveHourPercent),
            _ => None,
        }
    }
}

pub const MILESTONE_OPTIONS: [u8; 20] = [
    5, 10, 15, 20, 25, 30, 35, 40, 45, 50, 55, 60, 65, 70, 75, 80, 85, 90, 95, 100,
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Milestones(Vec<u8>);

impl Default for Milestones {
    fn default() -> Self {
        Self((10..=100).step_by(10).collect())
    }
}

impl Milestones {
    #[cfg(test)]
    pub fn none() -> Self {
        Self(Vec::new())
    }

    #[cfg(test)]
    pub fn all() -> Self {
        Self(MILESTONE_OPTIONS.to_vec())
    }

    pub fn selected(values: impl IntoIterator<Item = u8>) -> Self {
        Self(values.into_iter().collect()).normalized()
    }

    pub fn as_str(&self) -> String {
        self.0
            .iter()
            .map(u8::to_string)
            .collect::<Vec<_>>()
            .join(",")
    }

    pub fn parse(value: &str) -> Self {
        Self::selected(
            value
                .split(',')
                .filter_map(|part| part.trim().parse::<u8>().ok()),
        )
    }

    pub fn any(&self) -> bool {
        !self.0.is_empty()
    }

    pub fn contains(&self, threshold: u8) -> bool {
        self.0.binary_search(&threshold).is_ok()
    }

    fn normalized(mut self) -> Self {
        self.0
            .retain(|value| MILESTONE_OPTIONS.binary_search(value).is_ok());
        self.0.sort_unstable();
        self.0.dedup();
        self
    }
}

/// The providers whose meter the reader turned off, by canonical provider id.
///
/// Stores the *hidden* set, not the shown set. A provider a later build adds
/// is metered by default, and an id an older build wrote stays harmless.
///
/// Hidden means antiburn does not ask that provider for usage. The id is the
/// gate in `provider_usage::live::sources::collect`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct HiddenMeters(Vec<String>);

impl HiddenMeters {
    pub fn selected(values: impl IntoIterator<Item = String>) -> Self {
        Self(values.into_iter().collect()).normalized()
    }

    pub fn as_str(&self) -> String {
        self.0.join(",")
    }

    pub fn parse(value: &str) -> Self {
        Self::selected(value.split(',').map(str::to_string))
    }

    pub fn contains(&self, provider: &str) -> bool {
        let provider = provider.trim().to_ascii_lowercase();
        self.0.binary_search(&provider).is_ok()
    }

    pub fn any(&self) -> bool {
        !self.0.is_empty()
    }

    fn normalized(mut self) -> Self {
        for value in &mut self.0 {
            *value = value.trim().to_ascii_lowercase();
        }
        // An empty id matches no provider and would hide nothing. Drop it, so
        // that a stray comma in the stored value cannot survive a round trip.
        self.0.retain(|value| !value.is_empty());
        self.0.sort_unstable();
        self.0.dedup();
        self
    }
}

/// The coding agents whose sessions the reader turned off, by discovery slug.
///
/// Stores the *disabled* set, not the enabled set. An agent a later build
/// adds shows by default, and a slug an older build wrote stays harmless.
///
/// Disabled is a display filter: the agent's sessions stay indexed and
/// analyzed, but the session list does not show them. The reader can turn
/// the agent back on and see everything the index kept.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct DisabledAgents(Vec<String>);

impl DisabledAgents {
    pub fn selected(values: impl IntoIterator<Item = String>) -> Self {
        Self(values.into_iter().collect()).normalized()
    }

    pub fn as_str(&self) -> String {
        self.0.join(",")
    }

    pub fn parse(value: &str) -> Self {
        Self::selected(value.split(',').map(str::to_string))
    }

    pub fn contains(&self, agent: &str) -> bool {
        let agent = agent.trim().to_ascii_lowercase();
        self.0.binary_search(&agent).is_ok()
    }

    pub fn slugs(&self) -> &[String] {
        &self.0
    }

    pub fn any(&self) -> bool {
        !self.0.is_empty()
    }

    fn normalized(mut self) -> Self {
        for value in &mut self.0 {
            *value = value.trim().to_ascii_lowercase();
        }
        // An empty slug matches no agent and would hide nothing. Drop it, so
        // that a stray comma in the stored value cannot survive a round trip.
        self.0.retain(|value| !value.is_empty());
        self.0.sort_unstable();
        self.0.dedup();
        self
    }
}

/// Narrowest and widest activity windows the settings pane offers, in days.
/// These control presentation only: sessions already indexed follow the
/// desktop retention policy.
pub const MIN_ACTIVITY_DAYS: u32 = 1;
pub const MAX_ACTIVITY_DAYS: u32 = 14;
/// Days of activity a fresh install shows.
pub const DEFAULT_ACTIVITY_DAYS: u32 = 7;

/// "Current" means last activity inside this many days. A routine scan pass
/// discovers exactly this window, and the checks report covers the same
/// window, so the number of sessions a pass reads equals the number the
/// report checks. [`MAX_ACTIVITY_DAYS`] is a separate, narrower number: the
/// display slider's ceiling, not a discovery or report bound.
pub const CURRENT_WINDOW_DAYS: u32 = SESSION_DATA_RETENTION_DAYS_30 as u32;

/// Fixed desktop policy, also the legacy 30-day value for provider usage.
pub const SESSION_DATA_RETENTION_DAYS_30: i32 = 30;
/// Legacy 90-day policy preserved for provider usage history.
pub const SESSION_DATA_RETENTION_DAYS_90: i32 = 90;
/// Keep provider usage history indefinitely.
pub const RETAIN_SESSION_DATA_FOREVER: i32 = -1;

fn default_session_retention_days() -> i32 {
    SESSION_DATA_RETENTION_DAYS_30
}

/// Bounds for how long a nudge stays on screen before it dismisses itself.
pub const MIN_NUDGE_AUTO_DISMISS_SECS: u32 = 3;
pub const MAX_NUDGE_AUTO_DISMISS_SECS: u32 = 30;
pub const DEFAULT_NUDGE_AUTO_DISMISS_SECS: u32 = 10;

/// Bounds for the low-disk threshold. The pane offers presets; the wide range
/// is for hand-edited rows, clamped rather than rejected.
pub const MIN_DISK_THRESHOLD_GB: u32 = 5;
pub const MAX_DISK_THRESHOLD_GB: u32 = 2000;
pub const DEFAULT_DISK_THRESHOLD_GB: u32 = 50;

fn visible_by_default() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SidebarUsagePin {
    pub account: String,
    pub provider: String,
    pub name: String,
    pub window: String,
    pub scope: Option<String>,
    pub label: String,
}

#[derive(Debug, Default, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum SidebarUsageAppearance {
    #[default]
    Dials,
    Bars,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct SidebarUsagePatch {
    pub sidebar_usage_pins: Option<Vec<SidebarUsagePin>>,
    pub sidebar_usage_appearance: Option<SidebarUsageAppearance>,
}

/// Every user preference the app persists, as one value.
///
/// Stored key-by-key so adding a preference is additive; read and written as a
/// whole because that is how the settings window uses it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AppSettings {
    #[serde(default)]
    pub sidebar_usage_pins: Option<Vec<SidebarUsagePin>>,
    #[serde(default)]
    pub sidebar_usage_appearance: SidebarUsageAppearance,
    pub theme: ThemePreference,
    /// The application interface size as one supported percentage preset.
    #[serde(default = "default_interface_scale_percent")]
    pub interface_scale_percent: u16,
    /// Calendar days of activity the popover list shows.
    pub activity_window_days: u32,
    /// Fixed local retention in days. Older clients can still send this field.
    #[serde(default = "default_session_retention_days")]
    pub session_data_retention_days: i32,
    /// Whether the packaged app should register itself to start after sign-in.
    pub launch_at_login: bool,
    /// Whether the menu-bar or system-tray icon is visible.
    #[serde(default = "visible_by_default")]
    pub tray_icon_visible: bool,
    /// Whether the app is visible in the macOS Dock.
    #[serde(default = "visible_by_default")]
    pub dock_icon_visible: bool,
    /// Whether the updater may install and restart on its own. Read by
    /// [`crate::updates::spawn_scheduler`], which is what makes it real.
    pub auto_update: bool,
    /// Whether background discovery and indexing are paused.
    ///
    /// Paused stops the *scheduler* only: an explicit rescan still runs, and
    /// everything already indexed stays browsable. See [`crate::scan`].
    pub discovery_paused: bool,
    /// Stores Cloud intent without enabling network uploads.
    #[serde(default)]
    pub cloud_upload_enabled: bool,
    /// The master switch for desktop notifications. Off means nothing is
    /// delivered, whatever the per-kind preferences below say.
    pub notifications_enabled: bool,
    /// Notify before an automatic update installs and restarts the app.
    pub notify_update_available: bool,
    /// Where the notification window appears. See [`NudgePlacement`].
    pub nudge_placement: NudgePlacement,
    /// Seconds a nudge stays before dismissing itself. Clamped to
    /// [`MIN_NUDGE_AUTO_DISMISS_SECS`]..=[`MAX_NUDGE_AUTO_DISMISS_SECS`].
    pub nudge_auto_dismiss_secs: u32,
    /// Whether a nudge may play the notification chime.
    pub notification_sound: bool,
    /// Whether Focus and Do Not Disturb suppress automated nudges.
    ///
    /// Off by default: the OS Focus-status check needs its own macOS
    /// authorization prompt, so the check is an opt-in. Off means an
    /// automated nudge shows even while Focus is on.
    pub nudges_respect_dnd: bool,
    /// When the menu bar shows the free-disk-space number.
    pub disk_space_display: DiskSpaceDisplay,
    /// Free space, in binary GB, below which the disk counts as low.
    pub disk_space_threshold_gb: u32,
    /// Notify once each time free space drops below the threshold.
    pub notify_disk_space_low: bool,
    /// Five-hour-window usage milestones that notify. Only meaningful while
    /// the live usage source is enabled — milestones need a real limit.
    pub milestones_5h: Milestones,
    /// Weekly-window usage milestones that notify.
    pub milestones_weekly: Milestones,
    /// The per-feature online opt-out for live usage limits. On by default:
    /// fetching the reader's own usage from a provider they already use,
    /// with a credential they already hold, is an ordinary operation, not a
    /// risky one, so antiburn does not gate it behind a first-run choice.
    /// Turning this off is how a reader who wants no background traffic
    /// (a corporate or metered network, or plain preference) says so; it is
    /// not permission antiburn was waiting for. See
    /// [`AppSettings::live_usage_active`] for the second, unconditional gate
    /// that also has to hold before any of this runs.
    pub live_usage_enabled: bool,
    /// Legacy activation compatibility flag. True by default and after migration 94.
    #[serde(default = "visible_by_default")]
    pub live_usage_started: bool,
    /// The providers whose meter the reader turned off. See [`HiddenMeters`].
    ///
    /// This is a narrower form of the switch above it: that one stops every
    /// provider, this one stops the named provider. Both stop requests, so a
    /// hidden provider also stops its milestone notifications.
    pub live_usage_hidden_providers: HiddenMeters,
    /// The coding agents whose sessions the reader turned off. See
    /// [`DisabledAgents`]. A display filter only: indexing and analysis
    /// continue for a disabled agent.
    pub disabled_agents: DisabledAgents,
    /// The analytics opt-out. On by default for a new install and preserved
    /// when an existing install has explicitly disabled it.
    pub analytics_enabled: bool,
    /// Whether the popover's usage-limits section is expanded to its
    /// per-provider rows, rather than collapsed to the chip row. Purely a
    /// display preference — it never gates a fetch — so it defaults open and
    /// stays wherever the reader last left it.
    pub overview_limits_expanded: bool,
    /// Whether a session's Skills & MCPs table shows every row, rather than
    /// only the first group behind a "Show more" button. One answer for the
    /// whole app: it applies to every session, it survives a restart, and it
    /// carries across an upgrade. Purely a display preference — it never
    /// changes what antiburn reads or analyzes — so it defaults closed and
    /// stays wherever the reader last left it.
    pub skills_mcp_expanded: bool,
    /// The metric shown in each activity-session badge.
    pub session_badge_metric: SessionBadgeMetric,
    /// Store the Sessions filters verbatim. The renderer parses and migrates them.
    #[serde(default = "default_session_filter")]
    pub session_filter: String,
    /// The days the reader works, which is what the elapsed marker, the pace
    /// verdict, and the runway are measured against. See [`WorkingWeek`].
    pub working_week: WorkingWeek,
}

fn default_interface_scale_percent() -> u16 {
    crate::interface_scale::DEFAULT_PERCENT
}

/// Keep the legacy default for an unfiltered collection.
fn default_session_filter() -> String {
    "all".to_string()
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            theme: ThemePreference::System,
            interface_scale_percent: default_interface_scale_percent(),
            activity_window_days: DEFAULT_ACTIVITY_DAYS,
            session_data_retention_days: SESSION_DATA_RETENTION_DAYS_30,
            launch_at_login: true,
            tray_icon_visible: true,
            dock_icon_visible: true,
            auto_update: true,
            discovery_paused: false,
            cloud_upload_enabled: false,
            // On by default, and the per-kind switches with them: each kind
            // is about something the reader would want to act on, and none
            // repeats. A notification surface that has to be found before it
            // says anything useful is a notification surface nobody finds.
            notifications_enabled: true,
            notify_update_available: true,
            nudge_placement: NudgePlacement::default(),
            nudge_auto_dismiss_secs: DEFAULT_NUDGE_AUTO_DISMISS_SECS,
            notification_sound: true,
            // Off: honoring Focus needs a macOS authorization prompt, and
            // that prompt should follow a choice the reader made.
            nudges_respect_dnd: false,
            disk_space_display: DiskSpaceDisplay::default(),
            disk_space_threshold_gb: DEFAULT_DISK_THRESHOLD_GB,
            notify_disk_space_low: true,
            milestones_5h: Milestones::default(),
            milestones_weekly: Milestones::default(),
            // On by default. This is antiburn's own agent asking a provider
            // the reader already uses about usage the reader already has a
            // credential for — ordinary traffic, not a risky one, so it does
            // not sit behind a first-run choice. The switch is the opt-out
            // for a reader who wants no background traffic at all.
            live_usage_enabled: true,
            // Collect usage on startup unless the user turns the master switch off.
            live_usage_started: true,
            sidebar_usage_pins: None,
            sidebar_usage_appearance: SidebarUsageAppearance::default(),
            // Empty: every provider antiburn can meter is metered. A reader
            // who wants fewer meters says so one provider at a time.
            live_usage_hidden_providers: HiddenMeters::default(),
            // Empty: every agent with sessions shows. The Sources pane writes
            // slugs here when the reader turns one off.
            disabled_agents: DisabledAgents::default(),
            // Official analytics-capable builds start enabled. Source builds
            // omit the client unless the builder selects its Cargo feature.
            // `settings_from` keeps older completed installs disabled.
            analytics_enabled: true,
            // Open by default: a reader who has live limits at all should see
            // them without an extra click the first time they notice this.
            overview_limits_expanded: true,
            // Closed by default, unlike the limits section above. The table is
            // a long tail behind a summary. Opening it for every session
            // pushes the rest of the analysis off the screen.
            skills_mcp_expanded: false,
            session_badge_metric: SessionBadgeMetric::default(),
            session_filter: default_session_filter(),
            // Every day counts, so an install that never opens this setting
            // keeps the behaviour it had before the setting existed.
            working_week: WorkingWeek::Seven,
        }
    }
}

impl AppSettings {
    pub fn tray_shown(&self) -> bool {
        self.tray_icon_visible
    }

    pub fn dock_shown(&self) -> bool {
        self.dock_icon_visible
    }

    /// Whether live usage collection may actually run right now.
    ///
    /// The master switch preserves the user's opt-out. The legacy activation
    /// flag defaults to true and migration 94 enables it for existing installs.
    /// Credential access can trigger a macOS Keychain prompt.
    pub fn live_usage_active(&self) -> bool {
        self.live_usage_enabled && self.live_usage_started
    }

    /// Clamp anything a caller could get wrong. Called on both read and write,
    /// so a hand-edited database cannot produce an unrenderable window.
    pub fn normalized(mut self) -> Self {
        if !self.tray_icon_visible && !self.dock_icon_visible {
            self.dock_icon_visible = true;
        }
        self.interface_scale_percent =
            crate::interface_scale::normalize_percent(self.interface_scale_percent);
        self.activity_window_days = self
            .activity_window_days
            .clamp(MIN_ACTIVITY_DAYS, MAX_ACTIVITY_DAYS);
        self.session_data_retention_days = SESSION_DATA_RETENTION_DAYS_30;
        self.nudge_auto_dismiss_secs = self
            .nudge_auto_dismiss_secs
            .clamp(MIN_NUDGE_AUTO_DISMISS_SECS, MAX_NUDGE_AUTO_DISMISS_SECS);
        self.disk_space_threshold_gb = self
            .disk_space_threshold_gb
            .clamp(MIN_DISK_THRESHOLD_GB, MAX_DISK_THRESHOLD_GB);
        self.milestones_5h = self.milestones_5h.normalized();
        self.milestones_weekly = self.milestones_weekly.normalized();
        self.live_usage_hidden_providers = self.live_usage_hidden_providers.normalized();
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use antiburn_local::platform::environment::DiscoveryEnvironment;

    #[test]
    fn hidden_meters_survive_a_round_trip_through_their_stored_text() {
        let hidden = HiddenMeters::parse("openai,anthropic");
        assert_eq!(hidden.as_str(), "anthropic,openai");
        assert!(hidden.contains("openai"));
        assert!(hidden.any());
    }

    #[test]
    fn hidden_meters_tolerate_what_a_hand_edited_database_can_hold() {
        // Whitespace, case, duplicates, and a stray comma. Each one must
        // resolve to the same set rather than to a row that hides nothing.
        let hidden = HiddenMeters::parse(" OpenAI , openai,, ");
        assert_eq!(hidden.as_str(), "openai");
        assert!(hidden.contains("OPENAI"));

        // An empty value hides nothing, which is the default state.
        assert!(!HiddenMeters::parse("").any());
    }

    #[test]
    fn an_unknown_hidden_id_hides_nothing_it_should_not() {
        // A provider from a newer build, left behind by a downgrade. It stays
        // in the set, and matches no source this build registers.
        let hidden = HiddenMeters::parse("some-future-provider");
        assert!(!hidden.contains("anthropic"));
        assert!(!hidden.contains("openai"));
    }

    #[test]
    fn every_meter_is_shown_by_default() {
        // A provider a later build adds must be metered without the reader
        // asking. Storing the hidden set is what makes that true.
        assert!(!AppSettings::default().live_usage_hidden_providers.any());
    }

    #[test]
    fn disabled_agents_survive_a_round_trip_through_their_stored_text() {
        let disabled = DisabledAgents::parse("windsurf,kiro");
        assert_eq!(disabled.as_str(), "kiro,windsurf");
        assert!(disabled.contains("windsurf"));
        assert_eq!(disabled.slugs(), ["kiro", "windsurf"]);
        assert!(disabled.any());
    }

    #[test]
    fn disabled_agents_tolerate_what_a_hand_edited_database_can_hold() {
        // Whitespace, case, duplicates, and a stray comma. Each one must
        // resolve to the same set rather than to a row that hides nothing.
        let disabled = DisabledAgents::parse(" Kiro , kiro,, ");
        assert_eq!(disabled.as_str(), "kiro");
        assert!(disabled.contains("KIRO"));
        assert!(!DisabledAgents::parse("").any());
    }

    #[test]
    fn every_agent_is_shown_by_default() {
        // An agent a later build detects must surface without the reader
        // asking. Storing the disabled set is what makes that true.
        assert!(!AppSettings::default().disabled_agents.any());
        assert!(!DisabledAgents::parse("some-future-agent").contains("claude-code"));
    }

    #[test]
    fn app_presence_is_visible_by_default() {
        let settings = AppSettings::default();
        assert!(settings.tray_icon_visible);
        assert!(settings.dock_icon_visible);
    }

    #[test]
    fn missing_app_presence_fields_deserialize_as_visible() {
        let mut value = serde_json::to_value(AppSettings::default()).unwrap();
        let object = value.as_object_mut().unwrap();
        object.remove("trayIconVisible");
        object.remove("dockIconVisible");

        let settings: AppSettings = serde_json::from_value(value).unwrap();
        assert!(settings.tray_icon_visible);
        assert!(settings.dock_icon_visible);
    }

    #[test]
    fn normalization_keeps_one_persistent_entry_point_visible() {
        let settings = AppSettings {
            tray_icon_visible: false,
            dock_icon_visible: false,
            ..AppSettings::default()
        }
        .normalized();

        assert!(!settings.tray_icon_visible);
        assert!(settings.dock_icon_visible);
    }

    #[test]
    fn the_environment_key_matches_the_one_discovery_stamps_sessions_with() {
        assert_eq!(environment_key(None), DiscoveryEnvironment::Native.key());

        let wsl = DiscoveryEnvironment::Wsl {
            distribution: "Ubuntu".to_string(),
            user: "avery".to_string(),
        };
        assert_eq!(environment_key(Some("Ubuntu")), wsl.key());
        // Distribution names are case-insensitive in practice, and both sides
        // fold them the same way.
        assert_eq!(environment_key(Some("UBUNTU")), wsl.key());
    }

    #[test]
    fn environment_casing_preserves_non_ascii_letters() {
        for (distro, expected) in [
            ("UBUNTU", "wsl:ubuntu"),
            ("ÜBUNTU", "wsl:Übuntu"),
            ("İSTANBUL", "wsl:İstanbul"),
            ("ΣLINUX", "wsl:Σlinux"),
            ("ẞOS", "wsl:ẞos"),
            ("  ÉCOLE  ", "wsl:École"),
        ] {
            assert_eq!(environment_key(Some(distro)), expected);
            let environment = DiscoveryEnvironment::Wsl {
                distribution: distro.trim().to_string(),
                user: "avery".into(),
            };
            assert_eq!(environment.key(), expected);
        }
    }

    #[test]
    fn a_blank_distribution_is_the_native_environment() {
        assert_eq!(environment_key(Some("")), "native");
        assert_eq!(environment_key(Some("   ")), "native");
    }

    #[test]
    fn a_session_key_carries_all_three_identity_parts() {
        let key = SessionKey::for_session("claude-code", "abc", Some("Ubuntu"));
        assert_eq!(key.environment_key, "wsl:ubuntu");
        assert_eq!(key.agent, "claude-code");
        assert_eq!(key.session_id, "abc");
        assert_ne!(key, SessionKey::for_session("claude-code", "abc", None));
    }

    #[test]
    fn remote_identity_uses_the_immutable_host_id_and_rejects_wsl() {
        let key = SessionKey::for_origin(
            "claude-code",
            "abc",
            None,
            Some("11111111-1111-4111-8111-111111111111"),
        )
        .unwrap();
        assert_eq!(
            key.environment_key,
            "ssh:11111111-1111-4111-8111-111111111111"
        );
        assert_eq!(
            key.remote_host_id(),
            Some("11111111-1111-4111-8111-111111111111")
        );
        assert!(SessionKey::for_origin("claude-code", "abc", Some("Ubuntu"), Some("id")).is_err());
        assert!(SessionKey::for_origin("claude-code", "abc", None, Some("  ")).is_err());
    }
}
