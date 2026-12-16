//! Provider-reported usage limits: the half of the picture local evidence
//! cannot supply.
//!
//! # The division of labour with [`super`]
//!
//! The parent module answers *what was spent*, by pricing tokens the sessions
//! on this machine recorded. It can never answer *what remains*, because a
//! transcript has no denominator in it. This module holds the other answer,
//! and it only repeats provider facts: allowance use, reset times, and manual
//! reset credits.
//!
//! The two never merge. They travel over separate IPC commands
//! ([`crate::commands::get_provider_usage`] and
//! [`crate::commands::get_live_usage`]) so that the estimate payload's
//! structural guarantee — no percentage, no allowance, no reset, enforced by
//! its own test — stays provable no matter what this module does. The views
//! layer them; the shell does not.
//!
//! # Where the numbers come from
//!
//! [`LiveUsageSource`] implementations, registered at startup —
//! [`sources::anthropic_fetch`], [`sources::codex_fetch`], and
//! [`sources::antigravity_fetch`]. Each first asks its provider's own usage
//! endpoint directly, with a credential the reader's own CLI keeps on this
//! machine. Codex and Antigravity can fall back to bounded local process
//! protocols when direct retrieval fails. No service of ours sits in between,
//! and nothing read from a credential file is ever written anywhere new. Fetching
//! the reader's own usage from a provider they already use, with a
//! credential they already hold, is ordinary traffic, not a risky one — so it
//! runs by default rather than behind a first-run choice. Both sources still
//! check [`crate::store::AppSettings::live_usage_active`] before doing
//! anything: the reader's own opt-out switch, *and* a deliberate click in the
//! Overview's usage area, so the credential read — and the macOS Keychain
//! prompt it can trigger — never happens before the reader asks for it. See
//! [`sources`] for what is registered and why.
//!
//! # Fail closed, everywhere
//!
//! A percentage outside `0..=100`, a non-finite number, a timestamp that will
//! not parse — each rejects the whole snapshot rather than contributing a
//! clamped or partial one. A limit surface that is wrong is worse than a
//! limit surface that is absent, because the reader cannot tell which they
//! are looking at.

pub mod anthropic;
pub mod antigravity;
pub mod codex;
pub mod metrics;
pub mod milestones;
pub mod model;
pub mod normalize;
pub mod sources;
pub mod working_week;

#[cfg(test)]
mod tests;

pub use milestones::{MilestoneContent, MilestoneLedger, milestone_content};
#[cfg(feature = "analytics")]
pub use model::band_for_percent;
pub use model::{
    Confidence, Detection, Freshness, LoginCarrier, Presence, ProviderUsageError,
    ProviderUsageSnapshot, SourceErrorDetail, UsageScope, UsageWindow, UsageWindowKind, WindowRole,
};

use std::collections::BTreeMap;

use crate::dto::{
    LiveExtraUsage, LiveProviderPlan, LiveProviderUsage, LiveUsageForecast, LiveUsageFreshness,
    LiveUsageMeter, LiveUsageResetCredits, LiveUsageSourceError, LiveUsageSummary,
    LiveUsageSupport, LiveUsageWindow,
};
use crate::storage_health::{self, StorageOperation};

/// Whether a failed check keeps the last reading. Matches
/// `liveFailureIsRecoverable` in `lib/presentation/liveUsage.ts`.
pub(crate) fn failure_is_recoverable(error: &LiveUsageSourceError) -> bool {
    match error.detail {
        // A new sign-in is the only recovery for these states.
        Some(
            SourceErrorDetail::SignInRequired
            | SourceErrorDetail::CliMissing
            | SourceErrorDetail::NotSignedIn
            | SourceErrorDetail::DesktopOnly,
        ) => false,
        Some(SourceErrorDetail::RefreshPending | SourceErrorDetail::CredentialExpired) => true,
        _ => matches!(error.category.as_str(), "rateLimited" | "unavailable"),
    }
}

/// A source of provider-reported usage snapshots.
///
/// Implementations either read a local artefact another application wrote, or
/// per feature and gated on
/// [`crate::store::AppSettings::live_usage_active`] (an opt-out switch, on
/// by default, and the reader's own click to start live usage) — call a
/// provider endpoint
/// directly with a credential the reader's own tooling already stored, or
/// spawn the reader's own installed CLI and ask it over its own protocol.
/// Never a private-app endpoint, and never a credential written anywhere new.
///
/// `fetch` returns what the source can prove right now. An empty vector means
/// "nothing to say", which is a normal state and not an error; a source that
/// failed reports that through [`SourceOutcome`] instead, so the monitor can
/// tell "no account here" from "the account is there and we could not read
/// it".
pub trait LiveUsageSource: Send + Sync {
    /// A stable id for this source, used in the error surface and in logs.
    fn id(&self) -> &'static str;

    /// The canonical id of the provider this source answers for — one of the
    /// [`crate::provider_usage::providers`] constants.
    ///
    /// A failed source produces no snapshot, and without this the error would
    /// be the only trace of the provider: the views could not say *whose*
    /// usage they cannot show. Required rather than defaulted, so a new
    /// source cannot forget to say.
    fn provider(&self) -> &'static str;

    /// Whether this source may only run behind the online opt-in.
    ///
    /// Declared by the source rather than known by the caller, so adding one
    /// cannot accidentally leave it ungated: a source that causes any traffic
    /// — directly or through a child process — says so here, and
    /// [`sources::collect`] never calls it while live usage is not active
    /// (see [`crate::store::AppSettings::live_usage_active`]). The default is
    /// `false`, which is correct for a source that only reads a file already
    /// on the disk.
    fn requires_online_opt_in(&self) -> bool {
        false
    }

    /// Say whether this tool's login carrier is here, without reading a secret.
    ///
    /// With `online` false — before the first run finishes, or with live usage
    /// switched off — this reads metadata only: no credential file is opened
    /// and no Keychain prompt can appear. With `online` true a source may go
    /// one step further and ask the owning tool through its own CLI (Pi's
    /// `auth check --no-refresh`), which still never passes a token through
    /// this process. Subprocesses block for a bounded time. Call this off
    /// the IPC thread.
    fn detect(&self, online: bool) -> Presence {
        let _ = online;
        Presence::UNKNOWN
    }

    /// Collect whatever this source can currently prove.
    ///
    /// `max_age` is how old a successful reading the caller is willing to
    /// accept before it wants a real refetch rather than the cached last-good
    /// snapshot — see the `Cooldown` type every direct-fetch source is built
    /// on, in `sources::cooldown`. A source that reads a local file rather
    /// than a network endpoint is free to ignore it: there is no round trip
    /// there for a cooldown to gate.
    fn fetch(&self, max_age: std::time::Duration) -> SourceOutcome;

    /// The plan the provider's own tools wrote to a local file, for a failure
    /// with no reading to carry it. Asked only after a `DesktopOnly` failure,
    /// when no other login can own a different plan. Never reads a secret.
    fn local_plan(&self) -> Option<crate::dto::LiveProviderPlan> {
        None
    }

    /// Collect a provider-specific diagnostic for anonymised analytics.
    ///
    /// The default keeps sources out of analytics unless they explicitly
    /// implement a bounded diagnostic. Callers apply consent before this runs.
    #[cfg(feature = "analytics")]
    fn analytics_diagnostic(&self) -> Option<AnalyticsDiagnostic> {
        None
    }

    /// Take the login and refresh outcomes this source kept since the last
    /// call, for anonymised analytics. Callers apply consent first.
    #[cfg(feature = "analytics")]
    fn take_login_observations(&self) -> Vec<LoginObservation> {
        Vec::new()
    }
}

/// One login or refresh outcome of a source, as fixed analytics values.
///
/// `label` is the outcome, for example `refreshed` or
/// `keychain_metadata_failed`. `detail` is what started a refresh, for
/// example `expired`. Neither contains a token, a path, or an account.
#[cfg(feature = "analytics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LoginObservation {
    pub label: &'static str,
    pub detail: Option<&'static str>,
}

/// A provider diagnostic that can become a closed analytics event.
#[cfg(feature = "analytics")]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalyticsDiagnostic {
    ClaudeLimitReset(anthropic::LimitResetDiagnostic),
}

/// One source's answer for one collection pass.
#[derive(Debug, Default)]
pub struct SourceOutcome {
    /// Snapshots the source could prove. May be empty.
    pub snapshots: Vec<ProviderUsageSnapshot>,
    /// Why the source produced nothing, when the reason is worth surfacing.
    ///
    /// `None` covers both success and the ordinary "this provider is not
    /// configured on this machine" case. Only a genuine failure — an
    /// unreadable file, a rejected credential — belongs here, because every
    /// value in it becomes a line on the reader's screen.
    pub error: Option<ProviderUsageError>,
    pub detail: Option<SourceErrorDetail>,
}

impl SourceOutcome {
    /// A successful pass.
    pub fn found(snapshots: Vec<ProviderUsageSnapshot>) -> SourceOutcome {
        SourceOutcome {
            snapshots,
            error: None,
            detail: None,
        }
    }

    /// A pass with nothing to report and nothing wrong.
    pub fn absent() -> SourceOutcome {
        SourceOutcome::default()
    }

    pub fn failed_with_detail(
        error: ProviderUsageError,
        detail: SourceErrorDetail,
    ) -> SourceOutcome {
        SourceOutcome {
            detail: Some(detail),
            ..Self::failed(error)
        }
    }

    /// A pass that failed in a way the reader should be told about.
    pub fn failed(error: ProviderUsageError) -> SourceOutcome {
        SourceOutcome {
            snapshots: Vec::new(),
            error: Some(error),
            detail: None,
        }
    }
}

/// Collect from every registered source, fold in what history says, and shape
/// the result for the views.
///
/// `store` is where the reading series live: every pass appends whatever is
/// new before computing, so a forecast always sees the reading it is about.
/// Passing `None` skips both — used by tests that are only exercising the
/// shaping, and by the fallback path where no store is mounted.
///
/// `max_age` states how fresh *this caller* needs a reading to be, and is
/// passed straight through to [`sources::collect`] — see
/// [`LiveUsageSource::fetch`]. The popover, polling while visible, and the
/// background milestone monitor want different answers to "how old a reading
/// is acceptable", and this is the one place both meet, so it is the one
/// place that has to ask.
///
/// The ordering is by provider id so a re-render never reshuffles equal rows;
/// within a provider, windows keep the order the parser found them, which is
/// the provider's own order — shortest window first in practice, and not
/// something to second-guess.
#[cfg(test)]
pub fn summarize(
    sources: &[Box<dyn LiveUsageSource>],
    store: Option<&crate::store::Store>,
    now: i64,
    utc_offset_minutes: i32,
    max_age: std::time::Duration,
) -> LiveUsageSummary {
    // Read fresh, and default to *not* acting: an unreadable preference is not
    // permission, the same rule every notifier in this app follows. Both
    // gates — the reader's switch and the reader's own start click — are
    // folded into `live_usage_active` so this can never fetch before that
    // click even though the switch itself now defaults on.
    let settings = store.and_then(|store| store.settings().ok());
    let online = settings
        .as_ref()
        .is_some_and(|settings| settings.live_usage_active());
    let hidden = settings
        .map(|settings| settings.live_usage_hidden_providers)
        .unwrap_or_default();
    let collected = sources::collect(sources, online, &hidden, max_age);
    summarize_collected(
        collected,
        roster(sources, &hidden, &DetectionMap::default()),
        store,
        None,
        now,
        utc_offset_minutes,
    )
}

/// Each key is a canonical provider id.
pub type DetectionMap = BTreeMap<String, Presence>;

/// Read metadata for all sources and keep the strongest evidence per provider.
///
/// This operation can block. Run it off the IPC thread.
pub fn detect_all(sources: &[Box<dyn LiveUsageSource>], online: bool) -> DetectionMap {
    let mut detection = DetectionMap::new();
    for source in sources {
        let value = source.detect(online);
        detection
            .entry(source.provider().to_string())
            .and_modify(|current| *current = current.strongest(value))
            .or_insert(value);
    }
    detection
}

/// Every provider this build can meter, and whether the reader shows it.
///
/// Built from the registered sources rather than from the readings, because a
/// hidden provider produces no reading. Without this list its switch would
/// leave the screen the moment the reader used it, and nothing could turn the
/// meter back on.
///
/// Ordered by provider id, to match `LiveUsageSummary::providers`.
pub fn roster(
    sources: &[Box<dyn LiveUsageSource>],
    hidden: &crate::store::HiddenMeters,
    detection: &DetectionMap,
) -> Vec<LiveUsageMeter> {
    let mut meters: Vec<LiveUsageMeter> = sources
        .iter()
        .map(|source| {
            let presence = detection
                .get(source.provider())
                .copied()
                .unwrap_or_default();
            LiveUsageMeter {
                provider: source.provider().to_string(),
                display_name: super::providers::display_name(source.provider()).to_string(),
                shown: !hidden.contains(source.provider()),
                detection: presence.detection,
                carrier: presence.carrier,
                carrier_label: presence
                    .carrier
                    .map(|carrier| carrier.display_name().to_string()),
                desktop_app_label: presence
                    .desktop_app
                    .map(|app| app.display_name().to_string()),
            }
        })
        .collect();
    meters.sort_by(|a, b| a.provider.cmp(&b.provider));
    // Two sources can answer for one provider. The reader sees one meter.
    meters.dedup_by(|a, b| a.provider == b.provider);
    meters
}

/// Shape one completed collection for the views and record its history.
///
/// The background milestone monitor uses this entry point so its provider read
/// also advances the cached view. It keeps the raw snapshots long enough to
/// evaluate crossings before this function consumes them.
pub fn summarize_collected(
    mut collected: sources::Collected,
    mut meters: Vec<LiveUsageMeter>,
    store: Option<&crate::store::Store>,
    storage_app: Option<&tauri::AppHandle>,
    now: i64,
    utc_offset_minutes: i32,
) -> LiveUsageSummary {
    for meter in &mut meters {
        if let Some(detection) = detection_from_outcome(&collected, &meter.provider) {
            meter.detection = detection;
        }
    }
    let mut observed_tool_providers = Vec::new();
    for snapshot in &mut collected.snapshots {
        if let Some(store) = store
            && !observed_tool_providers.contains(&snapshot.provider)
        {
            observed_tool_providers.push(snapshot.provider);
            crate::provider_accounts::observe_tool_accounts(
                store,
                snapshot.provider,
                snapshot.observed_at.unix_timestamp(),
            );
        }
        let Some(subject) = snapshot.account.take() else {
            continue;
        };
        snapshot.account = store.and_then(|store| {
            match crate::provider_accounts::opaque_key(store, snapshot.provider, &subject) {
                Ok(key) => {
                    if let (Some(account_key), Some(agent)) =
                        (key.as_deref(), source_agent(snapshot.source.id))
                        && let Err(error) = store.observe_provider_account(
                            agent,
                            snapshot.provider,
                            account_key,
                            snapshot.observed_at.unix_timestamp(),
                            "provider_live",
                        )
                    {
                        ::tracing::warn!(
                            event = "provider_account_observation_failed",
                            provider = snapshot.provider,
                            error = %error
                        );
                    }
                    key
                }
                Err(error) => {
                    ::tracing::warn!(
                        event = "provider_account_key_failed",
                        provider = snapshot.provider,
                        error = %error
                    );
                    None
                }
            }
        });
        ::tracing::debug!(
            event = "live_provider_account_resolution",
            provider = snapshot.provider,
            assigned = snapshot.account.is_some()
        );
    }
    if let Some(store) = store {
        let result = store.save_provider_usage_snapshots(&collected.snapshots);
        if let Some(app) = storage_app {
            let operation = StorageOperation::ProviderUsageHistory;
            if let Ok(saved) = storage_health::checked(app, operation, result) {
                if saved.wrote_observation {
                    storage_health::note_ok(app, operation);
                }
                crate::usage_alerts::learn_after_usage_change(
                    app,
                    !saved.changed_periods.is_empty(),
                );
            }
        } else {
            match result {
                Ok(saved) if !saved.changed_periods.is_empty() => {
                    crate::provider_usage::factor::learn(store, now);
                }
                Ok(_) => {}
                Err(error) => {
                    ::tracing::warn!(event = "provider_usage_history_write_failed", error = %error);
                }
            }
        }
    }
    let midnight = local_midnight(now, utc_offset_minutes);
    let at =
        time::OffsetDateTime::from_unix_timestamp(now).unwrap_or(time::OffsetDateTime::UNIX_EPOCH);
    let samples_since_epoch = now - SAMPLE_LOOKBACK_SECONDS;
    // An unreadable preference counts every day, which is the behaviour before
    // this setting existed.
    let working_week = store
        .and_then(|store| store.settings().ok())
        .map(|settings| settings.working_week)
        .unwrap_or_default();
    let offset = working_week::offset_from_minutes(utc_offset_minutes);

    let mut providers: Vec<LiveProviderUsage> = collected
        .snapshots
        .into_iter()
        .map(|snapshot| LiveProviderUsage {
            account_key: snapshot.account.clone(),
            display_name: super::providers::display_name(snapshot.provider).to_string(),
            provider: snapshot.provider.to_string(),
            support: LiveUsageSupport::Live,
            freshness: match snapshot.source.freshness {
                Freshness::Fresh => LiveUsageFreshness::Fresh,
                Freshness::Stale => LiveUsageFreshness::Stale,
            },
            source_label: snapshot.source.label.clone(),
            observed_at: iso(snapshot.observed_at),
            windows: snapshot
                .windows
                .iter()
                .map(|entry| {
                    let samples = window_samples(store, &snapshot, &entry.id, samples_since_epoch);
                    window(
                        entry.clone(),
                        &samples,
                        &snapshot,
                        at,
                        midnight,
                        working_week,
                        offset,
                    )
                })
                .collect(),
            extra_usage: snapshot.supplemental.clone().map(|extra| LiveExtraUsage {
                enabled: extra.enabled,
                used_percent: extra.used_percent,
                used: extra.balance.as_ref().and_then(|balance| balance.used),
                remaining: extra.balance.as_ref().and_then(|balance| balance.remaining),
                limit: extra.balance.as_ref().and_then(|balance| balance.limit),
                currency: extra
                    .balance
                    .as_ref()
                    .and_then(|balance| balance.currency.clone()),
            }),
            reset_credits: snapshot.reset_credits.map(|credits| LiveUsageResetCredits {
                available_count: credits.available_count,
            }),
            plan: snapshot.plan.map(|name| LiveProviderPlan {
                name,
                tier: snapshot.plan_tier,
            }),
            account_uuid: snapshot.account_uuid,
            account_email: snapshot.account_email,
        })
        .collect();
    providers.sort_by(|a, b| a.provider.cmp(&b.provider));

    let mut summary = LiveUsageSummary {
        providers,
        errors: collected
            .errors
            .into_iter()
            .map(|failure| LiveUsageSourceError {
                source: failure.source.to_string(),
                provider: failure.provider.to_string(),
                display_name: super::providers::display_name(failure.provider).to_string(),
                category: failure.error.category().to_string(),
                detail: failure.detail,
                plan: failure.plan,
            })
            .collect(),
        meters,
        generated_at: crate::store::iso_from_epoch(Some(now)),
    };
    clear_expired_window_figures(&mut summary, at);
    summary
}

/// Remove old-period figures before any surface reads a retained snapshot.
pub(crate) fn clear_expired_window_figures(
    summary: &mut LiveUsageSummary,
    at: time::OffsetDateTime,
) {
    for provider in &mut summary.providers {
        let retained = provider.freshness == LiveUsageFreshness::Stale
            || summary
                .errors
                .iter()
                .any(|error| error.provider == provider.provider);
        if !retained {
            continue;
        }
        for window in &mut provider.windows {
            let reset = window.resets_at.as_deref().and_then(|value| {
                time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
                    .ok()
            });
            if reset.is_some_and(|reset| reset <= at) {
                window.used_percent = None;
                window.elapsed_fraction = None;
            }
        }
    }
}

/// The login state this pass proved for `provider`, when it proved one.
///
/// A reading without an error proves a usable login. A failure that only a
/// new sign-in fixes proves [`Detection::SignInRequired`]: the login exists,
/// but no refresh can recover it. [`SourceErrorDetail::NotSignedIn`] proves
/// an install without a login. Every other outcome keeps the detection.
fn detection_from_outcome(collected: &sources::Collected, provider: &str) -> Option<Detection> {
    let mut failures = collected
        .errors
        .iter()
        .filter(|failure| failure.provider == provider)
        .peekable();
    if failures.peek().is_none() {
        return collected
            .snapshots
            .iter()
            .any(|snapshot| snapshot.provider == provider)
            .then_some(Detection::SignedIn);
    }
    failures.find_map(|failure| match failure.detail {
        Some(SourceErrorDetail::SignInRequired | SourceErrorDetail::CliMissing) => {
            Some(Detection::SignInRequired)
        }
        Some(SourceErrorDetail::NotSignedIn) => Some(Detection::InstalledNotSignedIn),
        _ => None,
    })
}

/// How far back [`window_samples`] looks for history: a weekly window plus
/// one reading before its start, which is what
/// [`metrics::latest_stable_segment`] needs to tell a fresh window from a
/// continuing one.
const SAMPLE_LOOKBACK_SECONDS: i64 = 8 * 24 * 60 * 60;

/// Durable history for one snapshot's window, or empty when there is no
/// store to read or no opaque account key to key the readings by.
///
/// Called after [`crate::store::Store::record_provider_usage_snapshots`] has
/// already written this pass's readings, so the query sees the reading it is
/// about.
fn window_samples(
    store: Option<&crate::store::Store>,
    snapshot: &ProviderUsageSnapshot,
    window_id: &str,
    since_epoch: i64,
) -> Vec<metrics::UsageSample> {
    let (Some(store), Some(account_key)) = (store, snapshot.account.as_deref()) else {
        return Vec::new();
    };
    match store.provider_usage_samples(snapshot.provider, account_key, window_id, since_epoch) {
        Ok(samples) => samples,
        Err(error) => {
            ::tracing::warn!(event = "provider_usage_samples_query_failed", error = %error);
            Vec::new()
        }
    }
}

fn source_agent(source: &str) -> Option<&'static str> {
    match source {
        "claude-usage-fetch" => Some("claude-code"),
        "codex-usage-fetch" => Some("codex"),
        "antigravity-usage-fetch" => Some("antigravity"),
        _ => None,
    }
}

/// The length of the period a window's own identity states.
///
/// An id-keyed period wins, because it is the more specific fact. Without one,
/// the `kind` still names a recurrence for two kinds: a week is seven days and
/// a day is twenty-four hours.
///
/// `monthly` and `billingCycle` get nothing on purpose. A month is 28 to 31
/// days and a billing cycle can be shorter, so a fixed length would be a guess
/// that looks like a measurement.
fn implied_period(window: &UsageWindow) -> Option<time::Duration> {
    match window.id.as_str() {
        "five-hour" | "antigravity-gemini-5h" | "antigravity-claude-gpt-5h" => {
            return Some(time::Duration::hours(5));
        }
        _ => {}
    }
    match &window.kind {
        UsageWindowKind::Weekly => Some(time::Duration::days(7)),
        UsageWindowKind::Other(kind) if kind == "daily" => Some(time::Duration::days(1)),
        _ => None,
    }
}

/// How far into its own period a window has travelled, from 0 to 1.
///
/// The provider states the reset but seldom the start, so an absent start comes
/// from [`implied_period`]. A window with neither gets no marker, because a
/// marker from an assumed period is worse than no marker.
fn elapsed_fraction(
    window: &UsageWindow,
    now: time::OffsetDateTime,
    clock: working_week::WorkingClock,
) -> Option<f64> {
    let end = window.resets_at?;
    let start = match window.starts_at {
        Some(start) => start,
        None => end - implied_period(window)?,
    };
    clock.elapsed_fraction(start, end, now)
}

fn window(
    window: UsageWindow,
    samples: &[metrics::UsageSample],
    snapshot: &ProviderUsageSnapshot,
    now: time::OffsetDateTime,
    local_midnight: time::OffsetDateTime,
    working_week: crate::store::WorkingWeek,
    offset: time::UtcOffset,
) -> LiveUsageWindow {
    // The reader's week applies to a weekly allowance only. A five-hour period
    // rolls several times in one day, so the days they work say nothing about
    // it.
    let clock = if matches!(window.kind, UsageWindowKind::Weekly) {
        working_week::WorkingClock::new(working_week, offset)
    } else {
        working_week::WorkingClock::every_day(offset)
    };
    let elapsed_fraction = elapsed_fraction(&window, now, clock);
    let forecast = metrics::usage_forecast(
        samples,
        window.used_percent,
        window.resets_at,
        now,
        snapshot.source.freshness,
        snapshot.source.confidence,
        clock,
    );
    let has_nonzero_usage_in_current_period =
        metrics::has_nonzero_usage_in_current_period(samples, window.resets_at, now);
    // Only on a window longer than a day. "How much of your five-hour limit
    // you used today" is a question about a period that has already rolled
    // several times, and the answer would be nonsense dressed as a metric.
    let used_today = matches!(window.kind, UsageWindowKind::Weekly)
        .then(|| metrics::used_since(samples, local_midnight))
        .flatten();

    LiveUsageWindow {
        id: window.id,
        role: match window.role {
            WindowRole::PrimaryShort => "primaryShort".to_string(),
            WindowRole::PrimaryLong => "primaryLong".to_string(),
            WindowRole::Supplemental => "supplemental".to_string(),
            WindowRole::Other(other) => other,
        },
        kind: match window.kind {
            UsageWindowKind::Rolling => "rolling".to_string(),
            UsageWindowKind::Weekly => "weekly".to_string(),
            UsageWindowKind::Other(other) => other,
        },
        scope_model: match window.scope {
            UsageScope::Model(model) => Some(model),
            UsageScope::Account => None,
        },
        used_percent: window.used_percent,
        starts_at: window.starts_at.map(iso),
        resets_at: window.resets_at.map(iso),
        elapsed_fraction,
        has_nonzero_usage_in_current_period,
        forecast: LiveUsageForecast {
            unavailable_reason: forecast
                .unavailable_reason
                .map(|reason| reason.as_str().to_string()),
            confidence: forecast.confidence.map(|confidence| {
                match confidence {
                    Confidence::Medium => "medium",
                    Confidence::High => "high",
                }
                .to_string()
            }),
            consumption_rate: forecast.consumption_rate,
            pace_ratio: forecast.pace_ratio.filter(|ratio| ratio.is_finite()),
            pace_trend: forecast.pace_trend,
            runway_at: forecast.estimated_exhaustion_at.map(iso),
            used_today,
        },
    }
}

/// The reader's most recent local midnight, as an instant.
///
/// Their calendar day, not UTC's: "used today" is a claim about the day the
/// reader has been having. The offset comes from the webview for the same
/// reason it does on the estimate command — resolving a local offset inside a
/// multi-threaded process is not reliable on every platform.
fn local_midnight(now: i64, utc_offset_minutes: i32) -> time::OffsetDateTime {
    let start = super::window_bounds(now, utc_offset_minutes).today_start;
    time::OffsetDateTime::from_unix_timestamp(start).unwrap_or(time::OffsetDateTime::UNIX_EPOCH)
}

fn iso(at: time::OffsetDateTime) -> String {
    crate::store::iso_from_epoch(Some(at.unix_timestamp()))
}
