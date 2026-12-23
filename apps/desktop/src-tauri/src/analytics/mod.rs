//! Product events behind build and account-aware capture gates.
//!
//! This is the one place antiburn sends anything of its own beyond the update
//! check. The properties below define its privacy boundary.
//!
//! - **Official builds start enabled.** App launch and fixed onboarding
//!   events can be sent before setup finishes. Settings and
//!   `ANTIBURN_ANALYTICS_ENABLED=false` govern anonymous capture only.
//!   Cloud sign-in binds the installation to the verified account until logout.
//!   Only identify can include profile fields, added in memory at dispatch.
//! - **A build with no endpoint sends nothing.** See [`config`]; every build
//!   from a clean checkout of this repository is in that state.
//! - **The payload cannot carry the reader's work.** See [`event`], where the
//!   closed struct is the enforcement rather than a review convention.
//! - **The installation identifier persists.** It is random and has no
//!   scheduled expiry. Events can group one installation's activity over time.
//!   Opt-out removes the local identifier. Re-enable creates a fresh identifier.
//!   The `sessionId` generator stays in memory and resets on process exit.
//!   Queued payloads keep their captured identifiers until delivery or removal.
//!
//! What this module cannot enforce is what happens after delivery. Retention
//! and IP handling belong to whoever operates the endpoint, are stated in the
//! privacy policy rather than in the app, and are deliberately not claimed by
//! any copy this repository ships.

#[cfg(feature = "analytics")]
pub mod config;
#[cfg(feature = "analytics")]
mod delivery;
pub mod event;
#[cfg(all(feature = "cloud", feature = "analytics"))]
pub(crate) mod identify;
#[cfg(all(feature = "cloud", feature = "analytics"))]
pub(crate) use identify::Traits as IdentifyTraits;
#[cfg(all(feature = "cloud", not(feature = "analytics")))]
pub(crate) enum IdentifyTraits {}
pub mod ingested_incidents;
#[cfg(feature = "analytics")]
mod resources;
pub mod session;

pub fn record_cli_operation(
    app: &tauri::AppHandle,
    operation: event::CliOperation,
    succeeded: bool,
) {
    record(
        app,
        event::EventName::CliOperationCompleted,
        event::cli_operation_facts(operation, succeeded),
    );
}

#[cfg(not(feature = "analytics"))]
pub fn available() -> bool {
    false
}

#[cfg(not(feature = "analytics"))]
pub fn environment_disabled() -> bool {
    false
}

#[cfg(not(feature = "analytics"))]
pub fn operator() -> Option<&'static str> {
    None
}

#[cfg(not(feature = "analytics"))]
pub fn install(_app: &tauri::AppHandle) {}

#[cfg(not(feature = "analytics"))]
pub fn install_schedulers(_app: &tauri::AppHandle, _schedulers: &crate::Schedulers) {}

#[cfg(not(feature = "analytics"))]
pub fn record(_app: &tauri::AppHandle, _name: event::EventName, facts: event::Facts) {
    let _ = (
        facts.session_context,
        facts.session_visit_id,
        facts.bucket,
        facts.label,
        facts.detail,
        facts.origin,
        facts.usage_band,
        facts.response_shape,
        facts.eligibility,
        facts.ineligible_reason,
        facts.experiment,
        facts.reset_arm,
        facts.reset_availability,
        facts.resets_per_week,
        facts.next_reset_available,
        facts.plan,
        facts.factor_band,
        facts.residual_band,
        facts.estimate_bias,
        facts.unexplained_band,
        facts.reading_coverage,
        facts.unrecognized_types,
    );
}

#[cfg(not(feature = "analytics"))]
pub fn record_interaction(_app: &tauri::AppHandle, interaction: event::Interaction) {
    match interaction {
        event::Interaction::SessionOpened { agent, environment } => {
            let _ = (agent, environment);
        }
        event::Interaction::PopoverSessionOpened { context, visit } => {
            let _ = (context, visit);
        }
        event::Interaction::SessionDetailViewed {
            context,
            visit,
            origin,
        } => {
            let _ = (context, visit, origin);
        }
        event::Interaction::SessionDetailStateObserved {
            visit,
            state,
            origin,
        } => {
            let _ = (visit, state, origin);
        }
        event::Interaction::SessionDetailTabSelected {
            tab,
            context,
            visit,
        } => {
            let _ = (tab, context, visit);
        }
        event::Interaction::SessionDetailUsed {
            action,
            context,
            visit,
        } => {
            let _ = (action, context, visit);
        }
        event::Interaction::SessionFilterUsed { action } => {
            let _ = action;
        }
        event::Interaction::SessionFilterResultsObserved { result } => {
            let _ = result;
        }
        event::Interaction::SessionMetricSelected { metric, surface } => {
            let _ = (metric, surface);
        }
        event::Interaction::BurnCheckReminderCompleted { action, outcome } => {
            let _ = (action, outcome);
        }
        event::Interaction::SurfaceViewed { surface, origin } => {
            let _ = (surface, origin);
        }
        event::Interaction::SurfaceStateObserved {
            surface,
            state,
            origin,
        } => {
            let _ = (surface, state, origin);
        }
        event::Interaction::SettingsPaneViewed { pane } => {
            let _ = pane;
        }
        event::Interaction::LiveUsageStateObserved {
            provider,
            state,
            origin,
        } => {
            let _ = (provider, state, origin);
        }
        event::Interaction::BurnCheckAutoFixReviewed { outcome } => {
            let _ = outcome;
        }
        event::Interaction::BurnCheckAutoFixConfirmed => {}
        event::Interaction::BurnCheckAutoFixCompleted { outcome } => {
            let _ = outcome;
        }
        event::Interaction::BurnCheckPromptPrepared { outcome } => {
            let _ = outcome;
        }
        event::Interaction::BurnCheckPromptCopied {} => {}
        event::Interaction::BurnCheckOutcomeObserved { outcome, origin } => {
            let _ = (outcome, origin);
        }
        event::Interaction::ProjectFolderAction { action, outcome } => {
            let _ = (action, outcome);
        }
        event::Interaction::MemoryAction { action, outcome } => {
            let _ = (action, outcome);
        }
        event::Interaction::SessionFilterSelected { filter, agent } => {
            let _ = (filter, agent);
        }
        event::Interaction::NavigationHistoryMoved { direction } => {
            let _ = direction;
        }
        event::Interaction::PromotionUsed {
            campaign,
            action,
            origin,
        } => {
            let _ = (campaign, action, origin);
        }
        event::Interaction::UsageLimitsUsed { action } => {
            let _ = action;
        }
        event::Interaction::AppSearchOpened {} => {}
        event::Interaction::AppSearchResultOpened { category } => {
            let _ = category;
        }
        event::Interaction::SessionFiltersChanged { action, agent } => {
            let _ = (action, agent);
        }
        event::Interaction::OnboardingScreenViewed { screen } => {
            let _ = screen;
        }
        event::Interaction::OnboardingActionTaken { screen, action } => {
            let _ = (screen, action);
        }
        event::Interaction::OnboardingCloudUnavailable {} => {}
        event::Interaction::SidebarReauth { step } => {
            let _ = step;
        }
        event::Interaction::FirstRunStepReached {
            step,
            sessions,
            result,
        } => {
            let _ = (step, sessions, result);
        }
        event::Interaction::FirstRunAction { action } => {
            let _ = action;
        }
        event::Interaction::FirstRunFinished {} => {}
        event::Interaction::StepSettingsViewed { label, detail } => {
            let _ = (label, detail);
        }
    }
}

#[cfg(feature = "cloud")]
pub(crate) fn record_cloud_status(app: &tauri::AppHandle, status: event::OnboardingCloudStatus) {
    #[cfg(feature = "analytics")]
    record(
        app,
        event::EventName::OnboardingCloudOutcome,
        event::Facts {
            detail: Some(status.as_str()),
            ..event::Facts::default()
        },
    );
    #[cfg(not(feature = "analytics"))]
    let _ = (app, status);
}

pub(crate) fn record_onboarding_completed(app: &tauri::AppHandle) {
    record(
        app,
        event::EventName::OnboardingCompleted,
        event::Facts::default(),
    );
}

/// Record that an accepted link opened its screen. Call this from blocking
/// work, after the window opens. `route` is a fixed name, never link text.
pub(crate) fn record_app_link_opened(app: &tauri::AppHandle, route: &'static str, setup: bool) {
    #[cfg(feature = "analytics")]
    {
        use tauri::Manager;

        #[cfg(feature = "cloud")]
        let sign_in_pending = crate::cloud::sign_in_pending(app);
        #[cfg(not(feature = "cloud"))]
        let sign_in_pending = false;
        let Ok(user_id) = app.state::<crate::store::Store>().analytics_user_id() else {
            return;
        };
        let found = event::AppLinkContext::new(setup, sign_in_pending, user_id.is_some());
        record(app, event::EventName::AppLinkOpened, found.facts(route));
    }
    #[cfg(not(feature = "analytics"))]
    let _ = (app, route, setup);
}

pub(crate) fn record_onboarding_dismissed(
    app: &tauri::AppHandle,
    state: crate::store::OnboardingState,
) {
    #[cfg(feature = "analytics")]
    if let Some(facts) = event::onboarding_dismissed_facts(state) {
        record(app, event::EventName::OnboardingActionTaken, facts);
    }
    #[cfg(not(feature = "analytics"))]
    let _ = (app, state);
}

pub fn record_model_check_lifecycle(app: &tauri::AppHandle, lifecycle: event::ModelCheckLifecycle) {
    #[cfg(feature = "analytics")]
    {
        let (name, facts) = lifecycle.resolve();
        record(app, name, facts);
    }
    #[cfg(not(feature = "analytics"))]
    {
        let _ = app;
        match lifecycle {
            event::ModelCheckLifecycle::Enablement { enabled } => {
                let _ = enabled;
            }
            event::ModelCheckLifecycle::ProviderSetup { provider, outcome } => {
                let _ = (provider, outcome);
            }
            event::ModelCheckLifecycle::ProviderTest { provider, outcome } => {
                let _ = (provider, outcome);
            }
        }
    }
}

pub(crate) fn record_burn_check_input_prepared(
    app: &tauri::AppHandle,
    outcome: event::BurnCheckPreparationOutcome,
) {
    record(
        app,
        event::EventName::BurnCheckInputPrepared,
        outcome.facts(),
    );
}

pub(crate) fn record_burn_check_definition_opened(
    app: &tauri::AppHandle,
    outcome: event::BurnCheckDefinitionOpenOutcome,
) {
    record(
        app,
        event::EventName::BurnCheckDefinitionOpened,
        outcome.facts(),
    );
}

pub(crate) fn record_burn_check_directory_opened(
    app: &tauri::AppHandle,
    outcome: event::BurnCheckDirectoryOpenOutcome,
) {
    record(
        app,
        event::EventName::BurnCheckDirectoryOpened,
        outcome.facts(),
    );
}

#[cfg(not(feature = "analytics"))]
pub(crate) fn record_check_enablement_saved(
    _app: &tauri::AppHandle,
    detector: antiburn_local::checks::DetectorId,
    _enabled: bool,
) {
    let _ = event::CheckEnablementId::from(detector);
}

#[cfg(not(feature = "analytics"))]
pub fn prepare_hud_exposure(_origin: event::Origin) {}

#[cfg(not(feature = "analytics"))]
pub fn cancel_hud_exposure() {}

#[cfg(not(feature = "analytics"))]
pub fn take_hud_exposure_origin(_exposed: bool) -> Option<event::Origin> {
    None
}

#[cfg(not(feature = "analytics"))]
pub fn record_scan(_app: &tauri::AppHandle, _sessions: Option<u64>) {}

#[cfg(not(feature = "analytics"))]
pub fn record_unrecognized_records(
    _app: &tauri::AppHandle,
    _summary: &antiburn_local::insights::UnrecognizedRecords,
) {
    let _ = event::EventName::UnrecognizedRecordsObserved;
}

#[cfg(not(feature = "analytics"))]
pub fn record_quota_incidents(
    _app: &tauri::AppHandle,
    _section: &antiburn_local::insights::QuotaPressureSection,
) {
    let _ = event::EventName::QuotaIncidentsObserved;
}

#[cfg(not(feature = "analytics"))]
pub fn record_provider_incidents(
    _app: &tauri::AppHandle,
    _section: &antiburn_local::insights::ProviderIncidentsSection,
) {
    let _ = event::EventName::ProviderIncidentsObserved;
}

#[cfg(not(feature = "analytics"))]
pub fn record_provider_incidents_ingested(
    _app: &tauri::AppHandle,
    _agent: antiburn_local::model::AgentKind,
    _ingested: &ingested_incidents::IngestedIncidents,
) {
    let _ = event::EventName::ProviderIncidentsIngested;
}

#[cfg(not(feature = "analytics"))]
pub fn record_usage_observed(
    _app: &tauri::AppHandle,
    _snapshots: &[crate::provider_usage::live::ProviderUsageSnapshot],
) {
}

#[cfg(not(feature = "analytics"))]
pub fn record_limit_factor_observed(
    _app: &tauri::AppHandle,
    _learned: &[crate::provider_usage::factor::LearnedFactor],
) {
}

#[cfg(not(feature = "analytics"))]
pub fn record_quota_window_closed(
    _app: &tauri::AppHandle,
    _store: &crate::store::Store,
    _touched: &[crate::provider_usage::factor::TouchedLane],
    _now: i64,
) {
}

#[cfg(not(feature = "analytics"))]
pub fn handle_settings_transition(
    _app: &tauri::AppHandle,
    _previous: &crate::store::AppSettings,
    _saved: &crate::store::AppSettings,
) {
}

#[cfg(not(feature = "analytics"))]
pub fn prepare_opt_out_in_transaction(
    _app: &tauri::AppHandle,
    _transaction: &rusqlite::Transaction<'_>,
    _previous: &crate::store::AppSettings,
    _saved: &crate::store::AppSettings,
) -> anyhow::Result<()> {
    Ok(())
}

#[cfg(not(feature = "analytics"))]
pub struct SettingsTransitionGuard;

#[cfg(not(feature = "analytics"))]
pub fn lock_settings_transition() -> SettingsTransitionGuard {
    SettingsTransitionGuard
}

#[cfg(all(feature = "cloud", not(feature = "analytics")))]
pub(crate) fn cloud_identity(
    _: &tauri::AppHandle,
    _: Option<&str>,
    _: bool,
    _: Option<IdentifyTraits>,
) {
}

#[cfg(all(feature = "cloud", not(feature = "analytics")))]
pub(crate) fn cloud_identity_uncertain() {}

#[cfg(all(feature = "cloud", not(feature = "analytics")))]
pub(crate) fn cloud_required(_: &tauri::AppHandle) -> bool {
    false
}

#[cfg(feature = "analytics")]
mod enabled {

    use std::collections::{BTreeMap, BTreeSet};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{Duration, Instant};

    use antiburn_local::analysis::{ProviderIncidentKind, QuotaLimitKind};
    use antiburn_local::insights::{
        ProviderIncidentsSection, QuotaPressureSection, UnrecognizedRecords,
    };
    use antiburn_local::model::AgentKind;
    use tauri::Manager as _;

    use crate::provider_usage::factor::{LearnedFactor, TouchedLane};
    use crate::provider_usage::live::{ProviderUsageSnapshot, WindowRole, band_for_percent};
    use crate::provider_usage::quota::share::{ShareInput, share_period};
    use crate::provider_usage::quota::{QuotaPeriod, factor_point_at_or_earliest, resolve_periods};

    use super::delivery::{DeliverySchedule, FlushOutcome};
    use super::event::{
        Event, EventName, Facts, Interaction, LiveUsageProvider, LiveUsageState, Origin, Surface,
    };
    use super::{config, delivery, event, resources};
    use crate::store::{AppSettings, Store};

    /// How long a run identifier survives without a user-oriented event.
    ///
    /// Background telemetry does not refresh this timeout.
    pub const SESSION_TIMEOUT: Duration = Duration::from_secs(30 * 60);

    /// How many failures a queued event survives before it is given up on.
    const MAX_ATTEMPTS: u32 = 5;

    /// How long one delivery may take before it is abandoned.
    const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

    /// Deliberate events separated by this gap belong to different visits.
    const DELIBERATE_VISIT_TIMEOUT: Duration = Duration::from_secs(30 * 60);

    /// The floor between two `antiburn.limit_factor_observed` events for the
    /// same `(provider, lane)` pair, even across a genuine band change.
    const LIMIT_FACTOR_MIN_INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);

    /// Wakes the bounded delivery scheduler after a queue depth change.
    #[derive(Default)]
    struct DeliveryWake(tokio::sync::Notify);

    /// Whether this build could report at all, regardless of the reader's choice.
    ///
    /// Surfaces ask this to decide whether to offer the control as a live switch
    /// or as a disabled row that says why. Re-exported so callers do not have to
    /// know the configuration lives one module down.
    pub fn available() -> bool {
        config::configured()
    }

    /// Whether the process environment overrides the stored preference.
    pub fn environment_disabled() -> bool {
        std::env::var("ANTIBURN_ANALYTICS_ENABLED").is_ok_and(|value| disables_analytics(&value))
    }

    fn disables_analytics(value: &str) -> bool {
        value.trim().eq_ignore_ascii_case("false")
    }

    /// Who receives the events, for copy that names them.
    pub fn operator() -> Option<&'static str> {
        config::operator()
    }

    /// Persist withdrawal or complete cleanup with the preference change.
    ///
    /// The transaction makes the user's decision and the event durable as one
    /// unit. Re-enable must fail if the transaction cannot clear withdrawn data.
    pub fn prepare_opt_out_in_transaction(
        app: &tauri::AppHandle,
        transaction: &rusqlite::Transaction<'_>,
        previous: &AppSettings,
        saved: &AppSettings,
    ) -> anyhow::Result<()> {
        prepare_opt_out_payload(
            transaction,
            previous,
            saved,
            &format!("antiburn:{}", app.package_info().version),
        )
    }

    fn prepare_opt_out_payload(
        transaction: &rusqlite::Transaction<'_>,
        previous: &AppSettings,
        saved: &AppSettings,
        app_version: &str,
    ) -> anyhow::Result<()> {
        if !previous.analytics_enabled && saved.analytics_enabled {
            return Store::clear_analytics_in(transaction);
        }
        if previous.analytics_enabled && !saved.analytics_enabled {
            Store::mark_analytics_withdrawal_in(transaction)?;
        }
        if !previous.analytics_enabled
            || saved.analytics_enabled
            || !available()
            || environment_disabled()
        {
            return Ok(());
        }
        let Some((anonymous_id, _minted_at)) = Store::analytics_identity_in(transaction)? else {
            return Ok(());
        };
        let event = Event {
            platform: event::PLATFORM,
            message_id: random_identifier(),
            anonymous_id,
            user_id: None,
            session_id: current_session_id(true),
            event: EventName::AnalyticsOptedOut.as_str().to_string(),
            original_timestamp: crate::store::now_rfc3339(),
            properties: event::Properties {
                arch: event::arch(),
                session_context: None,
                session_visit_id: None,
                bucket: None,
                label: None,
                detail: None,
                origin: None,
                usage_band: None,
                response_shape: None,
                eligibility: None,
                ineligible_reason: None,
                experiment: None,
                reset_arm: None,
                reset_availability: None,
                resets_per_week: None,
                next_reset_available: None,
                plan: None,
                factor_band: None,
                residual_band: None,
                estimate_bias: None,
                unexplained_band: None,
                reading_coverage: None,
                resource_usage: None,
                unrecognized_types: None,
            },
            context: event::Context {
                app_version: app_version.to_string(),
                os: event::os_family(),
            },
        };
        let payload = serde_json::to_string(&event)?;
        Store::queue_analytics_event_in(
            transaction,
            EventName::AnalyticsOptedOut.as_str(),
            &payload,
        )?;
        Ok(())
    }

    /// Serialize settings writes with opt-out cleanup.
    pub struct SettingsTransitionGuard {
        _guard: std::sync::MutexGuard<'static, ()>,
    }

    pub fn lock_settings_transition() -> SettingsTransitionGuard {
        SettingsTransitionGuard {
            _guard: OPT_OUT_LIFECYCLE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner()),
        }
    }

    /// Whether an event may be recorded right now.
    ///
    /// Read fresh, and default to *not* acting: an unreadable preference is not
    /// permission, the same rule every notifier in this app follows. The
    pub fn allowed(app: &tauri::AppHandle) -> bool {
        if !available() || IDENTITY_UNCERTAIN.load(Ordering::Acquire) {
            return false;
        }
        app.try_state::<Store>()
            .is_some_and(|store| capture_permitted(&store, environment_disabled()).unwrap_or(false))
    }

    fn capture_permitted(store: &Store, disabled: bool) -> anyhow::Result<bool> {
        if store.analytics_user_id()?.is_some() {
            return Ok(cfg!(feature = "cloud"));
        }
        Ok(capture_allowed(available(), disabled, || {
            Some(
                store.settings().ok()?.analytics_enabled
                    && !store.analytics_opt_out_pending().ok()?,
            )
        }))
    }

    fn capture_allowed(
        configured: bool,
        environment_disabled: bool,
        consent: impl FnOnce() -> Option<bool>,
    ) -> bool {
        configured && !environment_disabled && consent() == Some(true)
    }

    /// Record one event, if the reader has allowed it.
    ///
    /// Failure is silent by design. Analytics that interrupt the reader, or that
    /// fail an operation the reader actually asked for, would be the tail wagging
    /// the dog; a dropped event is not worth a single line of user-facing text.
    pub fn record(app: &tauri::AppHandle, name: EventName, facts: Facts) {
        let _ = record_event(app, name, facts);
    }

    fn record_event(app: &tauri::AppHandle, name: EventName, facts: Facts) -> bool {
        let _lifecycle = lock_settings_transition();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        record_event_locked(app, name, facts)
    }

    fn record_event_locked(app: &tauri::AppHandle, name: EventName, facts: Facts) -> bool {
        if !allowed(app) {
            return false;
        }
        let Some(store) = app.try_state::<Store>() else {
            return false;
        };
        let user_oriented = name.is_user_oriented(&facts);
        let Some((install_id, session_id)) = current_identity_pair(&store, user_oriented) else {
            return false;
        };
        let Ok(user_id) = store.analytics_user_id() else {
            return false;
        };
        let payload = Event {
            platform: event::PLATFORM,
            user_id,
            // Generated at capture, not at send: it is the collector's dedup key,
            // so it has to survive a retry unchanged or a redelivered batch counts
            // twice.
            message_id: random_identifier(),
            anonymous_id: install_id,
            session_id,
            event: name.as_str().to_string(),
            original_timestamp: crate::store::now_rfc3339(),
            properties: event::Properties {
                arch: event::arch(),
                session_context: facts.session_context,
                session_visit_id: facts.session_visit_id,
                bucket: facts.bucket,
                label: facts.label,
                detail: facts.detail,
                origin: facts.origin,
                usage_band: facts.usage_band,
                response_shape: facts.response_shape,
                eligibility: facts.eligibility,
                ineligible_reason: facts.ineligible_reason,
                experiment: facts.experiment,
                reset_arm: facts.reset_arm,
                reset_availability: facts.reset_availability,
                resets_per_week: facts.resets_per_week,
                next_reset_available: facts.next_reset_available,
                plan: facts.plan,
                factor_band: facts.factor_band,
                residual_band: facts.residual_band,
                estimate_bias: facts.estimate_bias,
                unexplained_band: facts.unexplained_band,
                reading_coverage: facts.reading_coverage,
                resource_usage: facts.resource_usage,
                unrecognized_types: facts.unrecognized_types,
            },
            context: event::Context {
                app_version: format!("antiburn:{}", app.package_info().version),
                os: event::os_family(),
            },
        };
        if let Ok(json) = serde_json::to_string(&payload)
            && store.queue_analytics_event(name.as_str(), &json).is_ok()
        {
            if let Some(wake) = app.try_state::<DeliveryWake>() {
                wake.0.notify_one();
            }
            return true;
        }
        false
    }

    /// Record a changed Claude reset observation after all consent checks pass.
    pub fn record_claude_limit_reset(
        app: &tauri::AppHandle,
        diagnostic: crate::provider_usage::live::anthropic::LimitResetDiagnostic,
    ) {
        let _lifecycle = lock_settings_transition();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !allowed(app) {
            return;
        }
        let mut last = LAST_CLAUDE_LIMIT_RESET
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *last == Some(diagnostic) {
            return;
        }
        if record_event_locked(
            app,
            EventName::ClaudeLimitResetObserved,
            event::claude_limit_reset_facts(diagnostic),
        ) {
            *last = Some(diagnostic);
        }
    }

    /// Record each changed Claude login or refresh outcome, when analytics
    /// allows it.
    ///
    /// An outcome equal to the last one queued during this run is dropped,
    /// so a login that stays in one state reports once. A value outside the
    /// closed vocabularies is dropped.
    pub fn record_claude_login_observations(
        app: &tauri::AppHandle,
        observations: &[crate::provider_usage::live::LoginObservation],
    ) {
        if observations.is_empty() {
            return;
        }
        let _lifecycle = lock_settings_transition();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !allowed(app) {
            return;
        }
        let mut last = LAST_CLAUDE_LOGIN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for &observation in observations {
            if *last == Some(observation) {
                continue;
            }
            let Some(facts) = event::claude_login_facts(observation) else {
                continue;
            };
            if record_event_locked(app, EventName::ClaudeLoginObserved, facts) {
                *last = Some(observation);
            }
        }
    }

    /// Record a coarse usage band for every provider window an ordinary
    /// live-usage refresh just published, when analytics allows it.
    ///
    /// `snapshots` is expected to already carry only online, visible
    /// providers — see [`crate::provider_usage::live::sources::collect`] —
    /// so no further gate is applied here beyond [`allowed`]. A provider that
    /// failed this pass has no snapshot in the slice, so it contributes no
    /// observation and its last reported band is left exactly as it was.
    pub fn record_usage_observed(app: &tauri::AppHandle, snapshots: &[ProviderUsageSnapshot]) {
        let _lifecycle = lock_settings_transition();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !allowed(app) {
            return;
        }
        let candidates = usage_observed_candidates(snapshots);
        if candidates.is_empty() {
            return;
        }
        let mut last = LAST_USAGE_OBSERVED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (label, detail, band) in candidates {
            if !usage_observed_is_new(&last, label, detail, band) {
                continue;
            }
            if record_event_locked(
                app,
                EventName::UsageObserved,
                Facts {
                    label: Some(label),
                    detail: Some(detail),
                    usage_band: Some(band),
                    ..Facts::default()
                },
            ) {
                last.insert((label, detail), band);
            }
        }
    }

    /// Every `(provider, window role, band)` this build can report for one
    /// collected pass.
    ///
    /// Only the two windows that make up a provider's primary allowance
    /// count: the short rolling window and the long weekly or billing-period
    /// one. A supplemental or provider-named window is not part of this
    /// coarse picture, the same narrowing the milestone engine applies. A
    /// provider id this build does not recognize is skipped rather than
    /// given an invented label. `authoritative` is not checked — the band is
    /// coarse enough that even a derived figure stays useful here.
    fn usage_observed_candidates(
        snapshots: &[ProviderUsageSnapshot],
    ) -> Vec<(&'static str, &'static str, &'static str)> {
        snapshots
            .iter()
            .filter_map(|snapshot| {
                let label = LiveUsageProvider::from_provider_id(snapshot.provider)?.as_str();
                Some(snapshot.windows.iter().filter_map(move |window| {
                    let detail = match &window.role {
                        WindowRole::PrimaryShort => "short",
                        WindowRole::PrimaryLong => "long",
                        WindowRole::Supplemental | WindowRole::Other(_) => return None,
                    };
                    Some((label, detail, band_for_percent(window.used_percent)))
                }))
            })
            .flatten()
            .collect()
    }

    /// Whether `(label, detail)`'s band differs from the last one reported.
    ///
    /// A pure lookup rather than a mutating check, so the duplicate rule can
    /// be tested without the process-wide static behind it.
    fn usage_observed_is_new(
        last: &BTreeMap<(&'static str, &'static str), &'static str>,
        label: &'static str,
        detail: &'static str,
        band: &'static str,
    ) -> bool {
        last.get(&(label, detail)) != Some(&band)
    }

    /// A limit-factor pair's `(plan, factor band, residual band)` tuple.
    type LimitFactorTuple = (&'static str, &'static str, &'static str);

    /// The last tuple reported for each `(provider, lane)` pair, and when.
    type LastLimitFactorObserved =
        BTreeMap<(&'static str, &'static str), (LimitFactorTuple, Instant)>;

    /// One `(provider, lane)` pair's coarse dimensions, computed from a
    /// learning pass's [`LearnedFactor`].
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    struct LimitFactorObservation {
        label: &'static str,
        detail: &'static str,
        plan: &'static str,
        factor_band: &'static str,
        residual_band: &'static str,
    }

    /// The lane detail `antiburn.limit_factor_observed` reports, matching the
    /// vocabulary `antiburn.usage_observed` already uses for the same window
    /// roles. Every model-scoped weekly lane collapses to the single value
    /// `model`, never the model name or its slug.
    fn limit_factor_lane_detail(lane: &str) -> Option<&'static str> {
        match lane {
            crate::store::provider_limit::LANE_FIVE_HOUR => Some("short"),
            crate::store::provider_limit::LANE_WEEKLY => Some("long"),
            lane if lane.starts_with("model:") => Some("model"),
            _ => None,
        }
    }

    /// Every `(provider, lane)` observation this build can report for one
    /// learning pass.
    ///
    /// A provider id this build does not recognize, or a lane outside the two
    /// this app tracks a factor for, is skipped rather than given an invented
    /// label — the same narrowing `usage_observed_candidates` applies.
    fn limit_factor_observed_candidates(learned: &[LearnedFactor]) -> Vec<LimitFactorObservation> {
        learned
            .iter()
            .filter_map(|factor| {
                let provider = LiveUsageProvider::from_provider_id(&factor.provider)?;
                let label = provider.as_str();
                let detail = limit_factor_lane_detail(&factor.lane)?;
                Some(LimitFactorObservation {
                    label,
                    detail,
                    plan: event::map_plan(
                        provider,
                        factor.plan.as_deref(),
                        factor.plan_tier.as_deref(),
                    ),
                    factor_band: event::factor_band(factor.usd_per_percent),
                    residual_band: event::residual_band(factor.residual),
                })
            })
            .collect()
    }

    /// Whether one `(label, detail)` pair's dimensions are worth a second
    /// event: the pair is new to this run, or its tuple changed and at least
    /// 24 hours have passed since the last fire. The 24-hour floor applies
    /// even to a genuine change, so a factor bouncing between two bands
    /// cannot report more than once a day.
    ///
    /// A pure lookup rather than a mutating check, so the rule can be tested
    /// without the process-wide static behind it.
    fn limit_factor_observed_is_new(
        last: &LastLimitFactorObserved,
        key: (&'static str, &'static str),
        tuple: LimitFactorTuple,
        now: Instant,
    ) -> bool {
        match last.get(&key) {
            None => true,
            Some((last_tuple, last_fired_at)) => {
                *last_tuple != tuple
                    && now.duration_since(*last_fired_at) >= LIMIT_FACTOR_MIN_INTERVAL
            }
        }
    }

    /// Record a coarse limit-factor observation for every `(provider, lane)`
    /// pair one learning pass touched, when analytics allows it.
    ///
    /// Multiple accounts on one provider collapse onto the same
    /// `(provider, lane)` key — the payload carries no account dimension, by
    /// design, so there is nothing to key a second observation on. Within one
    /// pass, only the first account processed for a pair can report.
    pub fn record_limit_factor_observed(app: &tauri::AppHandle, learned: &[LearnedFactor]) {
        let _lifecycle = lock_settings_transition();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !allowed(app) {
            return;
        }
        let candidates = limit_factor_observed_candidates(learned);
        if candidates.is_empty() {
            return;
        }
        let now = Instant::now();
        let mut last = LAST_LIMIT_FACTOR_OBSERVED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for observation in candidates {
            let key = (observation.label, observation.detail);
            let tuple = (
                observation.plan,
                observation.factor_band,
                observation.residual_band,
            );
            if !limit_factor_observed_is_new(&last, key, tuple, now) {
                continue;
            }
            if record_event_locked(
                app,
                EventName::LimitFactorObserved,
                Facts {
                    label: Some(observation.label),
                    detail: Some(observation.detail),
                    plan: Some(observation.plan),
                    factor_band: Some(observation.factor_band),
                    residual_band: Some(observation.residual_band),
                    ..Facts::default()
                },
            ) {
                last.insert(key, (tuple, now));
            }
        }
    }

    /// How far back a closed quota window may have reset and still be
    /// eligible for `antiburn.quota_window_closed`. Bounds a fresh install
    /// with a long local history to a handful of events per lane on its
    /// first pass, rather than its whole history.
    const QUOTA_WINDOW_CLOSED_LOOKBACK_SECS: i64 = 14 * 24 * 60 * 60;

    /// Record `antiburn.quota_window_closed` for every closed,
    /// not-yet-reported window under a `(provider, account, lane)` pair the
    /// factor-learning pass just touched.
    ///
    /// [`quota_window_closed_reports`] does the store work and writes the
    /// durable per-period marker; this only gates consent and hands each
    /// decided report to [`record_event_locked`].
    pub fn record_quota_window_closed(
        app: &tauri::AppHandle,
        store: &Store,
        touched: &[TouchedLane],
        now: i64,
    ) {
        let _lifecycle = lock_settings_transition();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for (name, facts) in quota_window_closed_reports(store, touched, now, allowed(app)) {
            record_event_locked(app, name, facts);
        }
    }

    /// The store-level half of [`record_quota_window_closed`], kept apart so
    /// it stays testable against a bare [`Store`]: `allowed` stands in for
    /// the consent gate the public function reads from the app handle.
    ///
    /// Returns nothing and marks nothing when `allowed` is `false`.
    /// Otherwise, for each touched pair, finds every window that closed
    /// within [`QUOTA_WINDOW_CLOSED_LOOKBACK_SECS`] of `now`, carries an
    /// observed `period_id` (never a cadence-extrapolated or
    /// turn-gap-inferred one), and has no `quota_window_reported` marker yet.
    /// A window whose facts cannot be computed (a store read failed, or its
    /// turn activity overflowed the bounded query) is left unmarked, so a
    /// later pass can retry it; every other qualifying window is marked
    /// reported before this returns, so the same window cannot be handed
    /// back on a later pass even if the caller never delivers the event.
    fn quota_window_closed_reports(
        store: &Store,
        touched: &[TouchedLane],
        now: i64,
        allowed: bool,
    ) -> Vec<(EventName, Facts)> {
        if !allowed {
            return Vec::new();
        }
        let mut reports = Vec::new();
        for lane in touched {
            let Some(provider) = LiveUsageProvider::from_provider_id(&lane.provider) else {
                continue;
            };
            let Some(detail) = limit_factor_lane_detail(&lane.lane) else {
                continue;
            };
            for period in closed_quota_windows(store, lane, now) {
                let Some(period_id) = period.period_id else {
                    continue;
                };
                if store
                    .quota_window_already_reported(period_id)
                    .unwrap_or(true)
                {
                    continue;
                }
                let Some(facts) = quota_window_closed_facts(store, provider, detail, lane, period)
                else {
                    continue;
                };
                if store.mark_quota_window_reported(period_id, now).is_err() {
                    continue;
                }
                reports.push((EventName::QuotaWindowClosed, facts));
            }
        }
        reports
    }

    /// Every window `lane` ran through that has already closed, within
    /// [`QUOTA_WINDOW_CLOSED_LOOKBACK_SECS`] of `now`, carrying an observed
    /// `period_id`.
    ///
    /// `turn_epochs` is always empty: a turn-gap-inferred window never
    /// carries a `period_id`, so it cannot pass the caller's filter, and
    /// there is no need to load turns just to build one.
    fn closed_quota_windows(store: &Store, lane: &TouchedLane, now: i64) -> Vec<QuotaPeriod> {
        let cutoff = now - QUOTA_WINDOW_CLOSED_LOOKBACK_SECS;
        let lane_duration = crate::store::provider_limit::lane_duration_seconds(&lane.lane);
        let Ok(observed) = store.quota_periods_for_lane(
            &lane.provider,
            &lane.account_key,
            &lane.lane,
            cutoff,
            now,
        ) else {
            return Vec::new();
        };
        resolve_periods(&lane.lane, lane_duration, &observed, &[], cutoff, now, now)
            .into_iter()
            .filter(|period| period.period_id.is_some())
            .filter(|period| period.resets_at_epoch <= now && period.resets_at_epoch > cutoff)
            .collect()
    }

    /// One closed window's `antiburn.quota_window_closed` facts, from its own
    /// readings, bucketed dollars, and factor points. `None` when a store
    /// read failed or the window's turn activity overflowed the bounded
    /// bucket query.
    fn quota_window_closed_facts(
        store: &Store,
        provider: LiveUsageProvider,
        detail: &'static str,
        lane: &TouchedLane,
        period: QuotaPeriod,
    ) -> Option<Facts> {
        let period_id = period.period_id?;
        let points = store
            .factor_points_for_lane(&lane.provider, &lane.account_key, &lane.lane)
            .ok()?;
        let samples = store.quota_period_samples(period_id).ok()?;
        // The period's latest observation, whether or not it is
        // authoritative: the same plan and tier `limit_factor_observed`
        // would report for a live pass over this window.
        let (plan, plan_tier) = samples
            .last()
            .map(|sample| (sample.plan.clone(), sample.plan_tier.clone()))
            .unwrap_or((None, None));
        let readings: Vec<(i64, f64)> = samples
            .iter()
            .filter(|sample| sample.is_authoritative)
            .filter_map(|sample| {
                sample
                    .used_percent
                    .map(|percent| (sample.observed_at_epoch, percent))
            })
            .filter(|&(observed_at_epoch, _)| {
                observed_at_epoch >= period.starts_at_epoch
                    && observed_at_epoch < period.resets_at_epoch
            })
            .collect();
        let model_scope = lane
            .lane
            .strip_prefix(crate::store::provider_limit::MODEL_LANE_PREFIX);
        let dollars = store
            .attributed_turn_dollars_by_bucket(
                &lane.provider,
                &lane.account_key,
                model_scope,
                period.starts_at_epoch,
                period.resets_at_epoch,
            )
            .ok()??;
        let bucket_dollars: Vec<&[(i64, f64)]> =
            dollars.iter().map(|row| row.usage.as_slice()).collect();

        let shared = share_period(&ShareInput {
            start: period.starts_at_epoch,
            reset: period.resets_at_epoch,
            readings: &readings,
            buckets: &bucket_dollars,
            points: &points,
        });
        let peak_percent = readings
            .iter()
            .map(|&(_, percent)| percent)
            .reduce(f64::max);
        let last_reading = readings.last().copied();
        // The dollars-only estimate the badge and forecast would have shown
        // at the last reading: every bucket's own dollars up to that
        // reading, priced at the factor point in effect then. `None` with no
        // reading or no factor point yet to price it from.
        let estimate_residual = last_reading.and_then(|(last_epoch, meter_percent)| {
            let total: f64 = bucket_dollars
                .iter()
                .flat_map(|bucket| bucket.iter())
                .filter(|&&(ts_ms, _)| ts_ms <= last_epoch.saturating_mul(1_000))
                .map(|&(_, usd)| usd)
                .sum();
            factor_point_at_or_earliest(&points, last_epoch)
                .filter(|point| point.usd_per_percent > 0.0)
                .map(|point| (meter_percent, total / point.usd_per_percent))
        });
        let unexplained_total: f64 = shared.unexplained.iter().map(|&(_, percent)| percent).sum();

        Some(Facts {
            label: Some(provider.as_str()),
            detail: Some(detail),
            plan: Some(event::map_plan(
                provider,
                plan.as_deref(),
                plan_tier.as_deref(),
            )),
            usage_band: Some(band_for_percent(peak_percent)),
            bucket: Some(event::bucket(shared.meter_regressions as u64)),
            estimate_bias: Some(event::estimate_bias(estimate_residual)),
            unexplained_band: Some(event::unexplained_band(
                unexplained_total,
                last_reading.map(|(_, percent)| percent),
            )),
            reading_coverage: Some(event::reading_coverage(
                shared.coverage_until,
                period.resets_at_epoch,
            )),
            ..Facts::default()
        })
    }

    /// Record an interaction reported by the renderer.
    ///
    /// The renderer names a shape, not an event. See [`Interaction`] for why.
    pub fn record_interaction(app: &tauri::AppHandle, interaction: Interaction) {
        if interaction.is_retired() {
            return;
        }
        if let Some((provider, state)) = deliberate_live_usage_observation(interaction) {
            record_live_usage_state(app, provider, state);
            return;
        }
        if matches!(interaction, Interaction::LiveUsageStateObserved { .. }) {
            return;
        }
        let (name, facts) = interaction.resolve();
        if !record_event(app, name, facts) {
            return;
        }
        match interaction {
            Interaction::SurfaceViewed {
                surface,
                origin: Origin::User,
            } if surface != Surface::Settings => note_deliberate_activity(Instant::now()),
            _ => {}
        }
    }

    /// Record one successfully persisted change to a check's enabled state.
    pub fn record_check_enablement_saved(
        app: &tauri::AppHandle,
        detector: antiburn_local::checks::DetectorId,
        enabled: bool,
    ) {
        record_event(
            app,
            EventName::CheckEnablementSaved,
            event::check_enablement_facts(detector, enabled),
        );
    }

    fn deliberate_live_usage_observation(
        interaction: Interaction,
    ) -> Option<(LiveUsageProvider, LiveUsageState)> {
        match interaction {
            Interaction::LiveUsageStateObserved {
                provider,
                state,
                origin: Origin::User,
            } => Some((provider, state)),
            _ => None,
        }
    }

    #[derive(Default)]
    struct DeliberateVisit {
        last_activity: Option<Instant>,
        live_usage_states: Vec<(LiveUsageProvider, LiveUsageState)>,
    }

    static DELIBERATE_VISIT: std::sync::Mutex<DeliberateVisit> =
        std::sync::Mutex::new(DeliberateVisit {
            last_activity: None,
            live_usage_states: Vec::new(),
        });

    fn advance_deliberate_visit(visit: &mut DeliberateVisit, now: Instant) {
        if visit
            .last_activity
            .is_none_or(|last| now.duration_since(last) >= DELIBERATE_VISIT_TIMEOUT)
        {
            visit.live_usage_states.clear();
        }
        visit.last_activity = Some(now);
    }

    fn note_deliberate_activity(now: Instant) {
        let mut visit = DELIBERATE_VISIT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        advance_deliberate_visit(&mut visit, now);
    }

    fn record_live_usage_state(
        app: &tauri::AppHandle,
        provider: LiveUsageProvider,
        state: LiveUsageState,
    ) {
        let _lifecycle = lock_settings_transition();
        if !allowed(app) {
            return;
        }
        let now = Instant::now();
        let mut visit = DELIBERATE_VISIT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if !visit_accepts_live_usage_state(&mut visit, provider, state, now) {
            return;
        }
        let (name, facts) = Interaction::LiveUsageStateObserved {
            provider,
            state,
            origin: Origin::User,
        }
        .resolve();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if record_event_locked(app, name, facts) {
            visit.live_usage_states.push((provider, state));
        }
    }

    fn visit_accepts_live_usage_state(
        visit: &mut DeliberateVisit,
        provider: LiveUsageProvider,
        state: LiveUsageState,
        now: Instant,
    ) -> bool {
        let Some(last_activity) = visit.last_activity else {
            return false;
        };
        if now.duration_since(last_activity) >= DELIBERATE_VISIT_TIMEOUT {
            visit.live_usage_states.clear();
            visit.last_activity = None;
            return false;
        }
        !visit.live_usage_states.contains(&(provider, state))
    }

    /// The last scan outcome reported in this run.
    ///
    /// In memory, like [`SESSION`], and for the same reason: it is a suppression
    /// hint, not a fact about the reader, and it has no business on their disk.
    static LAST_SCAN: std::sync::Mutex<Option<&'static str>> = std::sync::Mutex::new(None);

    /// The last unknown-record outcome reported in this run.
    static LAST_UNRECOGNIZED: std::sync::Mutex<Option<UnrecognizedOutcome>> =
        std::sync::Mutex::new(None);

    /// The last bucket reported for each quota limit-kind label during
    /// this run. In memory only, for the same reason [`LAST_USAGE_OBSERVED`]
    /// is: it is a dedup key, not a fact worth keeping past this process.
    static LAST_QUOTA_INCIDENTS: std::sync::Mutex<BTreeMap<&'static str, &'static str>> =
        std::sync::Mutex::new(BTreeMap::new());

    /// The last bucket reported for each provider-incident kind label
    /// during this run. In memory only, for the same reason
    /// [`LAST_QUOTA_INCIDENTS`] is: it is a dedup key, not a fact worth
    /// keeping past this process.
    static LAST_PROVIDER_INCIDENTS: std::sync::Mutex<BTreeMap<&'static str, &'static str>> =
        std::sync::Mutex::new(BTreeMap::new());

    /// The last Claude limit-reset observation queued during this run.
    static LAST_CLAUDE_LIMIT_RESET: std::sync::Mutex<
        Option<crate::provider_usage::live::anthropic::LimitResetDiagnostic>,
    > = std::sync::Mutex::new(None);

    /// The last Claude login outcome queued during this run.
    static LAST_CLAUDE_LOGIN: std::sync::Mutex<
        Option<crate::provider_usage::live::LoginObservation>,
    > = std::sync::Mutex::new(None);

    /// The last band reported for each `(provider, window role)` pair queued
    /// during this run. In memory only, for the same reason every other
    /// suppression hint here is: it is a dedup key, not a fact worth keeping
    /// past this process.
    static LAST_USAGE_OBSERVED: std::sync::Mutex<
        BTreeMap<(&'static str, &'static str), &'static str>,
    > = std::sync::Mutex::new(BTreeMap::new());

    /// The last `(plan, factor band, residual band)` tuple reported for each
    /// `(provider, lane)` pair during this run, and when it was reported. In
    /// memory only, for the same reason [`LAST_USAGE_OBSERVED`] is: it is a
    /// dedup and rate-limit key, not a fact worth keeping past this process.
    static LAST_LIMIT_FACTOR_OBSERVED: std::sync::Mutex<LastLimitFactorObserved> =
        std::sync::Mutex::new(BTreeMap::new());

    static HUD_EXPOSURE_ORIGIN: std::sync::Mutex<Option<Origin>> = std::sync::Mutex::new(None);

    /// Hold the origin until the HUD confirms an actual reveal.
    pub fn prepare_hud_exposure(origin: Origin) {
        *HUD_EXPOSURE_ORIGIN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(origin);
    }

    /// Cancel a pending HUD exposure when reveal cannot complete.
    pub fn cancel_hud_exposure() {
        *HUD_EXPOSURE_ORIGIN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
    }

    /// Take the origin for one confirmed HUD reveal.
    pub fn take_hud_exposure_origin(exposed: bool) -> Option<Origin> {
        if !exposed {
            return None;
        }
        HUD_EXPOSURE_ORIGIN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take()
    }

    /// Maximum sanitized type names carried on one
    /// `antiburn.unrecognized_records_observed` event.
    const MAX_UNRECOGNIZED_TYPE_NAMES: usize = 16;

    /// Maximum bytes allowed for one sanitized type name.
    const MAX_UNRECOGNIZED_TYPE_NAME_BYTES: usize = 64;

    /// Stands in for a type name antiburn will not carry verbatim. It makes
    /// a rejection visible without leaking the value.
    const REJECTED_TYPE_NAME: &str = "<rejected>";

    #[derive(Debug, Clone, PartialEq, Eq)]
    enum UnrecognizedOutcome {
        None,
        Observed {
            label: &'static str,
            bucket: &'static str,
            types: Vec<String>,
        },
    }

    impl UnrecognizedOutcome {
        fn facts(self) -> Option<Facts> {
            let Self::Observed {
                label,
                bucket,
                types,
            } = self
            else {
                return None;
            };
            Some(Facts {
                bucket: Some(bucket),
                label: Some(label),
                unrecognized_types: Some(types),
                ..Facts::default()
            })
        }
    }

    /// Reduce a report's unknown record type names to the bounded, sanitized
    /// list an event may carry.
    ///
    /// Keeps at most [`MAX_UNRECOGNIZED_TYPE_NAMES`] names. Each name must be
    /// non-empty, ASCII, and at most [`MAX_UNRECOGNIZED_TYPE_NAME_BYTES`]
    /// bytes long. Each name must use only letters, digits, `_`, `.`, `:`,
    /// `/`, and `-`. A name that fails this check becomes the fixed sentinel
    /// [`REJECTED_TYPE_NAME`]. This keeps a rejection visible without the
    /// value itself. The sentinel appears at most once. The result is
    /// sorted and has no duplicates.
    fn sanitize_unrecognized_types(types: &BTreeSet<String>) -> Vec<String> {
        let mut sanitized = BTreeSet::new();
        for name in types.iter().take(MAX_UNRECOGNIZED_TYPE_NAMES) {
            if is_safe_unrecognized_type_name(name) {
                sanitized.insert(name.clone());
            } else {
                sanitized.insert(REJECTED_TYPE_NAME.to_string());
            }
        }
        sanitized.into_iter().collect()
    }

    /// Whether a type name is safe to carry verbatim on an analytics event.
    fn is_safe_unrecognized_type_name(name: &str) -> bool {
        !name.is_empty()
            && name.len() <= MAX_UNRECOGNIZED_TYPE_NAME_BYTES
            && name.is_ascii()
            && name.bytes().all(|byte| {
                byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'.' | b':' | b'/' | b'-')
            })
    }

    /// Record a discovery pass, if it says anything the previous one did not.
    ///
    /// `Some(count)` is a completed pass; `None` is a failed one. Call this
    /// only for a full pass. [`crate::scan::scan_report`] keeps a scoped
    /// pass — a watcher-burst retry of a handful of agents — from reaching
    /// this function at all: a scoped pass counts only its named agents, not
    /// the whole install, so its count is not comparable to a full pass's
    /// count and would flap the reported bucket on every burst.
    ///
    /// The scheduler runs a full pass every [`crate::scan::TICK`]. Reporting
    /// each one would put far more events into a channel whose other events
    /// are counted in ones, swamping the queue's own bound and every other
    /// event with it. It would also be the wrong measurement: what is worth
    /// knowing is roughly how large an install's history is and whether
    /// scanning works at all, and a repetition answers neither better than
    /// the first report did. A machine stuck failing every pass would
    /// additionally report that same failure over and over, which is not
    /// more information about one broken install.
    ///
    /// So the bucket, or the failure category, is compared against the last one
    /// reported and an unchanged outcome is dropped. What survives is the first
    /// pass of each run, every crossing of a bucket boundary, and every transition
    /// into or out of failure.
    pub fn record_scan(app: &tauri::AppHandle, sessions: Option<u64>) {
        // Ahead of the suppression check, not after it. A pass during first run,
        // or while the switch is off, must not leave a mark that then suppresses
        // the first pass the reader actually consented to.
        if !allowed(app) {
            return;
        }
        let (name, facts) = match sessions {
            Some(count) => (
                EventName::ScanCompleted,
                Facts {
                    bucket: Some(event::bucket(count)),
                    ..Facts::default()
                },
            ),
            None => (
                EventName::ErrorOccurred,
                Facts {
                    label: Some("scan_failed"),
                    ..Facts::default()
                },
            ),
        };
        if !scan_outcome_is_new(facts.bucket.or(facts.label)) {
            return;
        }
        record(app, name, facts);
    }

    /// Whether this outcome differs from the last one reported, remembering it if
    /// it does. Buckets and failure categories share the comparison deliberately:
    /// recovering from a failure is a change worth one event.
    fn scan_outcome_is_new(outcome: Option<&'static str>) -> bool {
        let mut guard = LAST_SCAN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if *guard == outcome {
            return false;
        }
        *guard = outcome;
        true
    }

    /// Record a safe summary when an assessed cohort contains unknown types.
    pub fn record_unrecognized_records(app: &tauri::AppHandle, summary: &UnrecognizedRecords) {
        if !allowed(app) {
            return;
        }
        let outcome = unrecognized_records_outcome(summary);
        if !unrecognized_outcome_is_new(outcome.clone()) {
            return;
        }
        let Some(facts) = outcome.facts() else {
            return;
        };
        record(app, EventName::UnrecognizedRecordsObserved, facts);
    }

    fn unrecognized_records_outcome(summary: &UnrecognizedRecords) -> UnrecognizedOutcome {
        if summary.sessions_with_types == 0 {
            return UnrecognizedOutcome::None;
        }
        let label = if summary.evidence_bearing_sessions > 0 {
            "evidence_bearing"
        } else if summary.capped_sessions > 0 || summary.truncated_sessions > 0 {
            "inert_capped"
        } else {
            "inert_only"
        };
        UnrecognizedOutcome::Observed {
            label,
            bucket: event::bucket(summary.sessions_with_types),
            types: sanitize_unrecognized_types(&summary.types),
        }
    }

    /// Record a safe bucketed summary of each assessed quota limit kind.
    ///
    /// Fires one event per limit kind whose bucket differs from the last one
    /// reported for that label during this run. Carries no model name,
    /// session identifier, or message text.
    pub fn record_quota_incidents(app: &tauri::AppHandle, section: &QuotaPressureSection) {
        if !allowed(app) {
            return;
        }
        for (label, bucket) in quota_incident_outcomes(section) {
            if !quota_incident_bucket_is_new(label, bucket) {
                continue;
            }
            record(
                app,
                EventName::QuotaIncidentsObserved,
                Facts {
                    label: Some(label),
                    bucket: Some(bucket),
                    ..Facts::default()
                },
            );
        }
    }

    /// The `(label, bucket)` pair for each assessed limit kind. Empty when
    /// the section is not assessed (FR-15's one condition).
    fn quota_incident_outcomes(
        section: &QuotaPressureSection,
    ) -> Vec<(&'static str, &'static str)> {
        let QuotaPressureSection::Findings(findings) = section else {
            return Vec::new();
        };
        findings
            .hits_by_limit_kind
            .iter()
            .map(|(&kind, &hits)| (quota_limit_kind_label(kind), event::bucket(hits)))
            .collect()
    }

    /// Maps a limit kind to the closed analytics label vocabulary.
    fn quota_limit_kind_label(kind: QuotaLimitKind) -> &'static str {
        match kind {
            QuotaLimitKind::RollingWindow => "rolling_window",
            QuotaLimitKind::Weekly => "weekly",
            QuotaLimitKind::ModelSpecific => "model_specific",
            QuotaLimitKind::WeightedUsage => "weighted_usage",
            QuotaLimitKind::RateLimit => "rate_limit",
            QuotaLimitKind::UsageLimit => "usage_limit",
        }
    }

    /// Record a safe bucketed summary of each assessed provider-incident kind.
    ///
    /// Fires one event per incident kind whose bucket differs from the last
    /// one reported for that label during this run. Carries no model name,
    /// session identifier, or message text.
    pub fn record_provider_incidents(app: &tauri::AppHandle, section: &ProviderIncidentsSection) {
        if !allowed(app) {
            return;
        }
        for (label, bucket) in provider_incident_outcomes(section) {
            if !provider_incident_bucket_is_new(label, bucket) {
                continue;
            }
            record(
                app,
                EventName::ProviderIncidentsObserved,
                Facts {
                    label: Some(label),
                    bucket: Some(bucket),
                    ..Facts::default()
                },
            );
        }
    }

    /// The `(label, bucket)` pair for each assessed incident kind. Empty
    /// when the section is not assessed (FR-15's one condition).
    fn provider_incident_outcomes(
        section: &ProviderIncidentsSection,
    ) -> Vec<(&'static str, &'static str)> {
        let ProviderIncidentsSection::Findings(findings) = section else {
            return Vec::new();
        };
        findings
            .hits_by_kind
            .iter()
            .map(|(&kind, &hits)| (provider_incident_kind_label(kind), event::bucket(hits)))
            .collect()
    }

    /// Maps an incident kind to the closed analytics label vocabulary.
    fn provider_incident_kind_label(kind: ProviderIncidentKind) -> &'static str {
        match kind {
            ProviderIncidentKind::Capacity => "capacity",
            ProviderIncidentKind::ServerError => "server_error",
            ProviderIncidentKind::Connection => "connection",
        }
    }

    /// Record every newly reportable incident from one evidence publish.
    ///
    /// This fires one event per `(kind, count)` pair with `count > 0`. That
    /// is at most five events per publish, one for each kind
    /// [`ingested_incidents::IngestedIncidentKind`] names. This function
    /// keeps no in-memory suppression state. The caller's own content-based
    /// dedup against the session's previously published evidence, plus the
    /// freshness window, bound this event instead. See
    /// `insights_worker::apply_outcome`.
    pub fn record_provider_incidents_ingested(
        app: &tauri::AppHandle,
        agent: AgentKind,
        ingested: &super::ingested_incidents::IngestedIncidents,
    ) {
        if !allowed(app) {
            return;
        }
        for (&kind, &count) in &ingested.counts {
            if count == 0 {
                continue;
            }
            record(
                app,
                EventName::ProviderIncidentsIngested,
                Facts {
                    label: Some(agent.slug()),
                    detail: Some(kind.label()),
                    bucket: Some(event::bucket(count as u64)),
                    ..Facts::default()
                },
            );
        }
    }

    /// Whether `bucket` differs from the last one reported for `label`
    /// during this run. Remembers the new bucket when it does.
    fn provider_incident_bucket_is_new(label: &'static str, bucket: &'static str) -> bool {
        let mut guard = LAST_PROVIDER_INCIDENTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.get(label) == Some(&bucket) {
            return false;
        }
        guard.insert(label, bucket);
        true
    }

    /// Whether `bucket` differs from the last one reported for `label`
    /// during this run. Remembers the new bucket when it does.
    fn quota_incident_bucket_is_new(label: &'static str, bucket: &'static str) -> bool {
        let mut guard = LAST_QUOTA_INCIDENTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.get(label) == Some(&bucket) {
            return false;
        }
        guard.insert(label, bucket);
        true
    }

    /// Whether this outcome differs from the last one reported. Remembers
    /// the new outcome when it does. A changed sanitized type list counts
    /// as a change, the same as a changed label or bucket. A new unknown
    /// record name is exactly what this event exists to surface.
    fn unrecognized_outcome_is_new(outcome: UnrecognizedOutcome) -> bool {
        let mut guard = LAST_UNRECOGNIZED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if guard.as_ref() == Some(&outcome) {
            return false;
        }
        *guard = Some(outcome);
        true
    }

    /// Clear all in-memory suppression hints after consent withdrawal.
    fn reset_suppression() {
        *LAST_SCAN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *LAST_UNRECOGNIZED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        LAST_QUOTA_INCIDENTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        LAST_PROVIDER_INCIDENTS
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *LAST_CLAUDE_LIMIT_RESET
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        *LAST_CLAUDE_LOGIN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        LAST_USAGE_OBSERVED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        LAST_LIMIT_FACTOR_OBSERVED
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clear();
        *DELIBERATE_VISIT
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = DeliberateVisit::default();
        cancel_hud_exposure();
    }

    // A failed local transition must never attribute new activity to the prior account.
    static IDENTITY_UNCERTAIN: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    /// A locked vault is not a logout. Pause capture until Cloud reconciles it.
    #[cfg(feature = "cloud")]
    pub(crate) fn cloud_identity_uncertain() {
        let _lifecycle = lock_settings_transition();
        super::identify::clear();
        IDENTITY_UNCERTAIN.store(true, Ordering::Release);
    }

    // A failed local retirement is distinct from an unreadable grant. Only
    // the former authorizes retrying a logout without another vault read.
    #[cfg(feature = "cloud")]
    static RETIREMENT_PENDING: std::sync::atomic::AtomicBool =
        std::sync::atomic::AtomicBool::new(false);

    #[cfg(feature = "cloud")]
    pub(crate) fn retirement_pending() -> bool {
        RETIREMENT_PENDING.load(Ordering::Acquire)
    }

    /// Settings follows the durable binding even while a locked vault pauses capture.
    #[cfg(feature = "cloud")]
    pub(crate) fn cloud_required(app: &tauri::AppHandle) -> bool {
        available()
            && app
                .try_state::<Store>()
                .is_some_and(|store| account_bound(&store))
    }

    #[cfg(feature = "cloud")]
    fn account_bound(store: &Store) -> bool {
        // Never offer a preference change unless the store confirms no binding.
        !matches!(store.analytics_user_id(), Ok(None))
    }

    /// Called by the serialized Cloud controller. Never wait for HTTP here:
    /// capture and account changes share the same lock order, not the flush lock.
    #[cfg(feature = "cloud")]
    pub(crate) fn cloud_identity(
        app: &tauri::AppHandle,
        user_id: Option<&str>,
        interactive: bool,
        traits: Option<super::IdentifyTraits>,
    ) {
        let Some(store) = app.try_state::<Store>() else {
            return;
        };
        if !available() {
            return;
        }
        let _lifecycle = lock_settings_transition();
        let recovering = IDENTITY_UNCERTAIN.load(Ordering::Acquire);
        let result = apply_resolution(&store, user_id, interactive, environment_disabled(), traits);
        match result {
            Ok(change) if change != Resolution::Unchanged || recovering => {
                if change == Resolution::Binding || recovering {
                    resources::settings_changed(app);
                }
                if let Some(wake) = app.try_state::<DeliveryWake>() {
                    wake.0.notify_one();
                }
            }
            Ok(_) => {}
            Err(_) => ::tracing::warn!(event = "analytics_binding_failed"),
        }
    }

    /// Only binding transitions affect capture policy and resource sampling.
    #[cfg(feature = "cloud")]
    #[derive(Debug, PartialEq, Eq)]
    enum Resolution {
        Unchanged,
        ProfileQueued,
        Binding,
    }

    #[cfg(feature = "cloud")]
    fn apply_resolution(
        store: &Store,
        user_id: Option<&str>,
        interactive: bool,
        disabled: bool,
        traits: Option<super::IdentifyTraits>,
    ) -> anyhow::Result<Resolution> {
        if traits.as_ref().is_some_and(super::identify::stale) {
            return Ok(Resolution::Unchanged);
        }
        let result = reconcile_after_resolution(store, user_id, interactive, disabled, traits);
        if result.is_err() {
            super::identify::clear();
        }
        RETIREMENT_PENDING.store(user_id.is_none() && result.is_err(), Ordering::Release);
        IDENTITY_UNCERTAIN.store(result.is_err(), Ordering::Release);
        result
    }

    /// Finish any cleanup deferred by a locked vault only after confirming
    /// that the installation is signed out. Caller holds the lifecycle lock.
    #[cfg(feature = "cloud")]
    fn reconcile_after_resolution(
        store: &Store,
        user_id: Option<&str>,
        interactive: bool,
        disabled: bool,
        traits: Option<super::IdentifyTraits>,
    ) -> anyhow::Result<Resolution> {
        let changed = {
            let _capture = CAPTURE_LOCK.lock().unwrap_or_else(|p| p.into_inner());
            reconcile_identity(store, user_id, interactive, traits)?
        };
        if user_id.is_none() && IDENTITY_UNCERTAIN.load(Ordering::Acquire) {
            clear_pending_withdrawal(store, disabled)?;
        }
        Ok(changed)
    }

    /// Keep a legacy anonymous installation on upgrade. Only a previously
    /// bound account can retire its installation. Queued identities are final.
    #[cfg(feature = "cloud")]
    fn reconcile_identity(
        store: &Store,
        user_id: Option<&str>,
        interactive: bool,
        traits: Option<super::IdentifyTraits>,
    ) -> anyhow::Result<Resolution> {
        let previous = store.analytics_user_id()?;
        let binding = previous.as_deref() != user_id || interactive;
        if !binding && let Some(user) = user_id {
            let Some(traits) = traits else {
                return Ok(Resolution::Unchanged);
            };
            // The binding is already confirmed. Optional enrichment failures
            // must not suspend capture or reset a resource reporting window.
            let queued = super::identify::refresh(
                user,
                traits,
                |row| Ok(store.analytics_payload(row)?.is_some()),
                || {
                    let (installation, session) = current_identity_pair(store, false)
                        .ok_or_else(|| anyhow::anyhow!("analytics installation unavailable"))?;
                    let row = store.queue_identify(user, &installation, &session)?;
                    Ok((row, installation, session))
                },
            );
            return Ok(match queued {
                Ok(true) => Resolution::ProfileQueued,
                Ok(false) => Resolution::Unchanged,
                Err(_) => {
                    ::tracing::warn!(event = "analytics_profile_refresh_failed");
                    Resolution::Unchanged
                }
            });
        }
        super::identify::clear();
        if previous.is_some() && previous.as_deref() != user_id {
            store.retire_analytics_identity()?;
            reset_session();
            reset_suppression();
        }
        if let Some(user_id) = user_id {
            if store.analytics_opt_out_pending()? {
                store.clear_analytics()?;
                finish_reenabled_opt_out();
            }
            let (installation, session) = current_identity_pair(store, interactive)
                .ok_or_else(|| anyhow::anyhow!("analytics installation unavailable"))?;
            let row = store.bind_analytics_user(user_id, &installation, &session)?;
            if let Some(traits) = traits {
                super::identify::remember(row, user_id, installation, session, traits);
            }
        }
        Ok(if binding {
            Resolution::Binding
        } else {
            Resolution::Unchanged
        })
    }

    /// Reuse the stored installation identifier or create one if none exists.
    ///
    /// Preserve existing identifiers across upgrades, regardless of their mint
    /// timestamps. Return no identifier when the store cannot read or save it.
    /// Call this under `IDENTITY_SESSION_LOCK` to serialize first capture.
    fn current_install_id(store: &Store) -> Option<String> {
        if let Some((id, _minted_at)) = store.analytics_identity().ok()? {
            return Some(id);
        }
        let fresh = random_identifier();
        store.set_analytics_identity(&fresh).ok()?;
        // A session identifier must not join the old and new installation IDs.
        reset_session();
        Some(fresh)
    }

    /// Serialize identity creation so concurrent captures use one identifier pair.
    fn current_identity_pair(store: &Store, user_oriented: bool) -> Option<(String, String)> {
        let _guard = IDENTITY_SESSION_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        Some((
            current_install_id(store)?,
            current_session_id(user_oriented),
        ))
    }

    /// The current run identifier and the last user-oriented event time.
    ///
    /// Background-only events can have an identifier, but they never refresh a
    /// user-oriented session. A restart mints new state.
    #[derive(Clone)]
    struct SessionState {
        id: String,
        last_user_activity: Option<std::time::Instant>,
    }

    static SESSION: std::sync::Mutex<Option<SessionState>> = std::sync::Mutex::new(None);

    static IDENTITY_SESSION_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Serializes consent checks, capture, and consent withdrawal.
    static CAPTURE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    /// Serializes ordinary and final queue drains.
    static FLUSH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    /// The run identifier to stamp on an event, minting or rolling it as needed.
    fn current_session_id(user_oriented: bool) -> String {
        current_session_id_at(user_oriented, std::time::Instant::now())
    }

    fn current_session_id_at(user_oriented: bool, now: std::time::Instant) -> String {
        let mut guard = match SESSION.lock() {
            Ok(guard) => guard,
            // A poisoned lock means some earlier holder panicked. Taking the
            // value anyway is right here: the worst outcome is one run identifier
            // reused or replaced a little early, which nothing observes and which
            // is strictly less harmful than dropping the event.
            Err(poisoned) => poisoned.into_inner(),
        };
        if let Some(session) = guard.as_mut() {
            match session.last_user_activity {
                Some(last_user_activity)
                    if now.duration_since(last_user_activity) < SESSION_TIMEOUT =>
                {
                    if user_oriented {
                        session.last_user_activity = Some(now);
                    }
                    return session.id.clone();
                }
                None if !user_oriented => return session.id.clone(),
                _ => {}
            }
        }
        let fresh = random_identifier();
        *guard = Some(SessionState {
            id: fresh.clone(),
            last_user_activity: user_oriented.then_some(now),
        });
        fresh
    }

    /// Forget the current run identifier, so the next event starts a new one.
    fn reset_session() {
        match SESSION.lock() {
            Ok(mut guard) => *guard = None,
            Err(poisoned) => *poisoned.into_inner() = None,
        }
    }

    /// A version-4 UUID from the system's randomness.
    ///
    /// Hand-formatted rather than pulling a crate for it: `getrandom` is already
    /// in this tree, and the whole requirement is sixteen unpredictable bytes that
    /// are not derived from anything about the machine.
    fn random_identifier() -> String {
        let mut bytes = [0u8; 16];
        if getrandom::fill(&mut bytes).is_err() {
            // Randomness being unavailable is not a reason to fall back to
            // something guessable or machine-derived; a nil identifier is
            // honestly useless, which is the correct failure here.
            return "00000000-0000-4000-8000-000000000000".to_string();
        }
        bytes[6] = (bytes[6] & 0x0f) | 0x40;
        bytes[8] = (bytes[8] & 0x3f) | 0x80;
        let hex: String = bytes.iter().map(|byte| format!("{byte:02x}")).collect();
        format!(
            "{}-{}-{}-{}-{}",
            &hex[0..8],
            &hex[8..12],
            &hex[12..16],
            &hex[16..20],
            &hex[20..32]
        )
    }

    /// React to a settings change. Called from the one transition hub in
    /// `commands.rs` so the queue can never drift out of step with the switch.
    ///
    /// A consent change also resets and wakes the resource sampler. Opt-out
    /// queues one final signal, then withdraws all remaining local state.
    pub fn handle_settings_transition(
        app: &tauri::AppHandle,
        previous: &AppSettings,
        saved: &AppSettings,
    ) {
        if saved.analytics_enabled != previous.analytics_enabled {
            resources::settings_changed(app);
        }
        if saved.analytics_enabled {
            if !previous.analytics_enabled {
                finish_reenabled_opt_out();
            }
            return;
        }
        if !previous.analytics_enabled {
            return;
        }
        if app.try_state::<Store>().is_none() {
            reset_suppression();
            return;
        }
        let generation = begin_opt_out();
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let _ = flush_opt_out_once(&handle, generation).await;
            finish_opt_out(&handle, generation);
        });
    }

    static NEXT_OPT_OUT_GENERATION: AtomicU64 = AtomicU64::new(0);
    static ACTIVE_OPT_OUT_GENERATION: AtomicU64 = AtomicU64::new(0);
    static OPT_OUT_LIFECYCLE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

    fn begin_opt_out() -> u64 {
        let generation = NEXT_OPT_OUT_GENERATION
            .fetch_add(1, Ordering::AcqRel)
            .wrapping_add(1);
        let generation = if generation == 0 { 1 } else { generation };
        ACTIVE_OPT_OUT_GENERATION.store(generation, Ordering::Release);
        generation
    }

    fn opt_out_is_active(generation: u64) -> bool {
        ACTIVE_OPT_OUT_GENERATION.load(Ordering::Acquire) == generation
    }

    fn cancel_opt_out() {
        ACTIVE_OPT_OUT_GENERATION.store(0, Ordering::Release);
    }

    fn finish_reenabled_opt_out() {
        cancel_opt_out();
        // The settings transaction clears stored state before consent is enabled.
        reset_session();
        reset_suppression();
    }

    fn finish_opt_out(app: &tauri::AppHandle, generation: u64) {
        let _lifecycle = lock_settings_transition();
        let Some(store) = app.try_state::<Store>() else {
            if opt_out_is_active(generation) {
                cancel_opt_out();
                reset_suppression();
            }
            return;
        };
        // Re-enable can commit before this worker reaches cleanup. Check the
        // persisted preference while holding the lifecycle lock, so fresh
        // identity state is never removed by an old opt-out task.
        if opt_out_is_active(generation)
            && store
                .settings()
                .ok()
                .is_some_and(|settings| !settings.analytics_enabled)
        {
            match clear_local_state(&store) {
                Ok(()) => cancel_opt_out(),
                Err(error) => ::tracing::warn!(event = "analytics_cleanup_failed", error = %error),
            }
        }
    }

    /// Remove all analytics state after either opt-out mechanism is used.
    fn clear_local_state(store: &Store) -> anyhow::Result<()> {
        // Withdrawal leaves authenticated requests intact. The run identifier
        // lives in memory, so it also needs a separate reset.
        let result = {
            let _capture = CAPTURE_LOCK
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let result = store.clear_analytics();
            reset_session();
            result
        };
        reset_suppression();
        result
    }

    /// Retry incomplete withdrawal before startup can capture or deliver events.
    fn clear_pending_withdrawal(store: &Store, environment_disabled: bool) -> anyhow::Result<()> {
        if store.analytics_user_id()?.is_some() {
            return Ok(());
        }
        if environment_disabled
            || !store.settings()?.analytics_enabled
            || store.analytics_opt_out_pending()?
        {
            clear_local_state(store)?;
        }
        Ok(())
    }

    /// Install the TLS crypto provider this crate's client needs.
    ///
    /// `reqwest` is taken with `rustls-no-provider` so the provider is a decision
    /// rather than a default (see `Cargo.toml`), which means one has to be
    /// installed before any client is built. Idempotent: a second call, or one
    /// racing another, returns `Err` because a provider is already present, and
    /// that is the success case as much as `Ok` is.
    fn ensure_crypto_provider() {
        static ONCE: std::sync::Once = std::sync::Once::new();
        ONCE.call_once(|| {
            let _ = rustls::crypto::ring::default_provider().install_default();
        });
    }

    /// Start the background flusher. A no-op in any build that cannot transmit.
    pub fn install(app: &tauri::AppHandle) {
        if !IDENTITY_UNCERTAIN.load(Ordering::Acquire)
            && let Some(store) = app.try_state::<Store>()
            && let Err(error) = clear_pending_withdrawal(&store, environment_disabled())
        {
            ::tracing::warn!(event = "analytics_cleanup_failed", error = %error);
        }
        // Even with anonymous delivery disabled, a later sign-in can wake us.
        if !available() {
            return;
        }
        ensure_crypto_provider();
        app.manage(DeliveryWake::default());
        let handle = app.clone();
        tauri::async_runtime::spawn(async move {
            let started = Instant::now();
            let initial_depth = handle
                .try_state::<Store>()
                .and_then(|store| store.analytics_event_count().ok())
                .unwrap_or(0);
            let mut schedule = DeliverySchedule::new(Duration::ZERO, initial_depth);
            loop {
                let now = started.elapsed();
                let Some(delay) = schedule.next_delay(now) else {
                    let wake = handle.state::<DeliveryWake>();
                    wake.0.notified().await;
                    let depth = handle
                        .try_state::<Store>()
                        .and_then(|store| store.analytics_event_count().ok())
                        .unwrap_or(0);
                    schedule.queued(started.elapsed(), depth);
                    continue;
                };
                let wake = handle.state::<DeliveryWake>();
                tokio::select! {
                    () = tokio::time::sleep(delay) => {
                        let outcome = flush_once(&handle).await;
                        schedule.flush_completed(started.elapsed(), outcome);
                    }
                    () = wake.0.notified() => {
                        let depth = handle
                            .try_state::<Store>()
                            .and_then(|store| store.analytics_event_count().ok())
                            .unwrap_or(0);
                        schedule.queued(started.elapsed(), depth);
                    }
                }
            }
        });
    }

    pub fn install_schedulers(app: &tauri::AppHandle, schedulers: &crate::Schedulers) {
        resources::install(app, schedulers);
    }

    pub(super) fn record_resource_usage(
        app: &tauri::AppHandle,
        generation: u64,
        summary: resources::schema::ResourceUsageSummary,
    ) {
        let _lifecycle = lock_settings_transition();
        let _capture = CAPTURE_LOCK
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let Some(control) = app.try_state::<resources::ResourceSamplerControl>() else {
            return;
        };
        if control.generation() != generation {
            return;
        }
        let _ = record_event_locked(
            app,
            EventName::ResourceUsageObserved,
            Facts {
                resource_usage: Some(summary),
                ..Facts::default()
            },
        );
    }

    /// Deliver authenticated requests and any still-permitted anonymous events.
    ///
    /// One request per event, which is the contract's shape, but drained from a
    /// local queue rather than fired at the call site: an event captured while the
    /// machine was offline is still worth sending later, and a call site that
    /// blocks on the network to report on itself has its priorities inverted.
    async fn flush_once(app: &tauri::AppHandle) -> FlushOutcome {
        flush_once_with_mode(app, None).await
    }

    /// Deliver one final bounded pass while the durable opt-out is active.
    async fn flush_opt_out_once(app: &tauri::AppHandle, generation: u64) -> FlushOutcome {
        match tokio::time::timeout(
            Duration::from_secs(30),
            flush_once_with_mode(app, Some(generation)),
        )
        .await
        {
            Ok(outcome) => outcome,
            Err(_) => FlushOutcome::Failed {
                remaining: app
                    .try_state::<Store>()
                    .and_then(|store| store.analytics_event_count().ok())
                    .unwrap_or(0),
            },
        }
    }

    async fn flush_once_with_mode(
        app: &tauri::AppHandle,
        opt_out_generation: Option<u64>,
    ) -> FlushOutcome {
        if !available() {
            return FlushOutcome::Suspended;
        }
        let Some(base) = config::endpoint() else {
            return FlushOutcome::Suspended;
        };
        let Some(store) = app.try_state::<Store>() else {
            return FlushOutcome::Suspended;
        };
        // The current account never confers consent on an anonymous row.
        let anonymous_permitted = || {
            if IDENTITY_UNCERTAIN.load(Ordering::Acquire)
                || environment_disabled()
                || !matches!(store.analytics_user_id(), Ok(None))
            {
                return false;
            }
            let Ok(settings) = store.settings() else {
                return false;
            };
            let Ok(pending) = store.analytics_opt_out_pending() else {
                return false;
            };
            match opt_out_generation {
                Some(generation) => {
                    opt_out_is_active(generation) && !settings.analytics_enabled && pending
                }
                None => settings.analytics_enabled && !pending,
            }
        };
        flush_pending_events(&store, base, anonymous_permitted).await
    }

    async fn flush_pending_events(
        store: &Store,
        base: &str,
        permitted: impl Fn() -> bool,
    ) -> FlushOutcome {
        flush_pending_events_with_timeout(store, base, permitted, REQUEST_TIMEOUT).await
    }

    /// RequestBuilder::send is lazy. Serialize the first poll (selection and
    /// request admission) with account transitions, never the network wait.
    async fn admit_delivery<T>(dispatch: impl Future<Output = T>) -> T {
        let mut dispatch = std::pin::pin!(dispatch);
        let mut starting = true;
        std::future::poll_fn(|cx| {
            let _guard = std::mem::take(&mut starting).then(lock_settings_transition);
            dispatch.as_mut().poll(cx)
        })
        .await
    }

    async fn flush_pending_events_with_timeout(
        store: &Store,
        base: &str,
        permitted: impl Fn() -> bool,
        request_timeout: Duration,
    ) -> FlushOutcome {
        let _flush = FLUSH_LOCK.lock().await;
        // A withdrawn prefix must not starve authenticated rows behind it.
        // The store caps the queue at 500; the budget limits requests, not reads.
        let Ok(pending) = store.pending_analytics_events(u32::MAX) else {
            return FlushOutcome::Suspended;
        };
        if pending.is_empty() {
            return FlushOutcome::Empty;
        }
        ensure_crypto_provider();
        let Ok(client) = reqwest::Client::builder().timeout(request_timeout).build() else {
            return FlushOutcome::Failed {
                remaining: store.analytics_event_count().unwrap_or(0),
            };
        };

        let base = base.trim_end_matches('/');
        let track = format!("{base}/v1/track");
        let identify = format!("{base}/v1/identify");
        let mut delivered = Vec::new();
        let mut failed = Vec::new();
        let mut suspended = false;
        for (id, _) in pending {
            if delivered.len() >= delivery::REQUEST_BUDGET as usize {
                break;
            }
            let dispatch = async {
                // Sign-in can backfill a loaded batch while the previous request
                // is in flight. Serialize selection and dispatch with identity
                // changes, but never hold the lifecycle lock across network I/O.
                let Ok(Some(payload)) = store.analytics_payload(id) else {
                    return None;
                };
                let value = serde_json::from_str::<serde_json::Value>(&payload).unwrap_or_default();
                let nonempty =
                    |key: &str| value[key].as_str().is_some_and(|id| !id.trim().is_empty());
                let authenticated = nonempty("userId");
                if !authenticated && !permitted() {
                    return None;
                }
                let (endpoint, body) = if authenticated
                    && value.get("event").is_none()
                    && value["platform"] == "desktop"
                    && nonempty("anonymousId")
                    && nonempty("sessionId")
                {
                    #[cfg(feature = "cloud")]
                    let body = super::identify::body(id, value);
                    #[cfg(not(feature = "cloud"))]
                    let body = payload.clone();
                    (&identify, body)
                } else if let Some(body) = stamp_sent_at(&payload) {
                    (&track, body)
                } else {
                    // Drop an unparseable payload; retry cannot repair it.
                    return Some((payload, true));
                };
                Some((
                    payload,
                    client
                        .post(endpoint)
                        .header("content-type", "application/json")
                        .body(body)
                        .send()
                        .await
                        .is_ok_and(|response| response.status().is_success()),
                ))
            };
            match admit_delivery(dispatch).await {
                Some((payload, true)) => delivered.push((id, payload)),
                None => suspended = true,
                Some((payload, false)) => {
                    failed.push((id, payload));
                    // Don't spend the whole batch's attempts on a single outage.
                    break;
                }
            }
        }

        // The same row can acquire a user ID while HTTP is in flight. Neither
        // success nor failure acknowledges that new payload. Serialize the
        // comparison and settlement with binding, not with network I/O.
        let _transition = lock_settings_transition();
        let unchanged = |batch: &[(i64, String)]| {
            batch
                .iter()
                .filter_map(|(id, sent)| {
                    (store.analytics_payload(*id).ok().flatten().as_ref() == Some(sent))
                        .then_some(*id)
                })
                .collect::<Vec<_>>()
        };
        if !delivered.is_empty() {
            let rows = unchanged(&delivered);
            let _ = store.drop_analytics_events(&rows);
            #[cfg(feature = "cloud")]
            super::identify::delivered(&rows);
        }
        if !failed.is_empty() {
            let _ = store.fail_analytics_events(&unchanged(&failed), MAX_ATTEMPTS);
        }
        let remaining = store.analytics_event_count().unwrap_or(0);
        if remaining == 0 {
            FlushOutcome::Empty
        } else if !failed.is_empty() {
            FlushOutcome::Failed { remaining }
        } else if suspended && delivered.is_empty() {
            FlushOutcome::Suspended
        } else {
            FlushOutcome::Delivered { remaining }
        }
    }

    /// Add the delivery stamp the collector uses to correct for clock skew.
    ///
    /// Kept out of the stored payload so a queued event reports when it was
    /// captured and, separately, when it actually went — which is the whole point
    /// of the pair.
    fn stamp_sent_at(payload: &str) -> Option<String> {
        let mut value: serde_json::Value = serde_json::from_str(payload).ok()?;
        value
            .as_object_mut()?
            .insert("sentAt".into(), crate::store::now_rfc3339().into());
        serde_json::to_string(&value).ok()
    }

    #[cfg(test)]
    mod tests {
        use antiburn_local::insights::{ProviderIncidentFindings, QuotaPressureFindings};
        use rusqlite::params;

        use super::*;

        static SUPPRESSION_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

        #[path = "identity_integration_tests.rs"]
        mod identity;

        #[cfg(feature = "cloud")]
        #[path = "cloud_identity_integration_tests.rs"]
        mod cloud_identity;

        fn unrecognized_summary(
            sessions: u64,
            evidence_bearing: u64,
            capped: u64,
            truncated: u64,
        ) -> UnrecognizedRecords {
            unrecognized_summary_with_types(sessions, evidence_bearing, capped, truncated, &[])
        }

        fn unrecognized_summary_with_types(
            sessions: u64,
            evidence_bearing: u64,
            capped: u64,
            truncated: u64,
            types: &[&str],
        ) -> UnrecognizedRecords {
            UnrecognizedRecords {
                sessions_with_types: sessions,
                evidence_bearing_sessions: evidence_bearing,
                capped_sessions: capped,
                truncated_sessions: truncated,
                types: types.iter().map(|name| name.to_string()).collect(),
                ..UnrecognizedRecords::default()
            }
        }

        #[test]
        fn opt_out_generations_do_not_reuse_a_cancelled_token() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            cancel_opt_out();
            let first = begin_opt_out();
            cancel_opt_out();
            let second = begin_opt_out();

            assert_ne!(first, second);
            assert!(!opt_out_is_active(first));
            assert!(opt_out_is_active(second));
            cancel_opt_out();
        }

        /// The delivery client must actually build.
        ///
        /// `flush_once` swallows a builder error and returns, so a TLS
        /// misconfiguration would not crash, log, or fail any other test — it
        /// would simply mean nothing is ever sent, silently, in release builds
        /// only. That is the worst failure this module could have, and this is
        /// the cheapest possible guard against it.
        #[test]
        fn a_delivery_client_can_actually_be_built() {
            ensure_crypto_provider();
            reqwest::Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .build()
                .expect("the analytics delivery client must build");
        }

        #[test]
        fn availability_requires_a_permitted_endpoint_and_an_operator() {
            assert_eq!(
                available(),
                config::endpoint().is_some() && config::operator().is_some()
            );
        }

        #[test]
        fn only_false_disables_analytics_from_the_environment() {
            for value in ["false", "FALSE", " false "] {
                assert!(disables_analytics(value), "{value}");
            }
            for value in ["", "0", "off", "true"] {
                assert!(!disables_analytics(value), "{value}");
            }
        }

        #[test]
        fn native_check_events_share_fail_closed_capture_and_opt_out_rules() {
            for (name, facts) in [
                (
                    EventName::BurnCheckInputPrepared,
                    event::BurnCheckPreparationOutcome::Shortened.facts(),
                ),
                (
                    EventName::BurnCheckDefinitionOpened,
                    event::BurnCheckDefinitionOpenOutcome::Succeeded.facts(),
                ),
                (
                    EventName::BurnCheckDirectoryOpened,
                    event::BurnCheckDirectoryOpenOutcome::Succeeded.facts(),
                ),
                event::ModelCheckLifecycle::Enablement { enabled: true }.resolve(),
                event::ModelCheckLifecycle::ProviderSetup {
                    provider: event::DecisionProvider::Jev,
                    outcome: event::ProviderSetupOutcome::Saved,
                }
                .resolve(),
                event::ModelCheckLifecycle::ProviderSetup {
                    provider: event::DecisionProvider::Jev,
                    outcome: event::ProviderSetupOutcome::ConnectionRemoved,
                }
                .resolve(),
                event::ModelCheckLifecycle::ProviderTest {
                    provider: event::DecisionProvider::Jev,
                    outcome: event::ProviderTestOutcome::Failed,
                }
                .resolve(),
            ] {
                assert_eq!(
                    name.is_user_oriented(&facts),
                    name != EventName::BurnCheckInputPrepared
                );
                assert!(!capture_allowed(false, false, || panic!(
                    "Unconfigured builds must not read consent"
                )));
                assert!(!capture_allowed(true, true, || panic!(
                    "Environment opt-out must stop capture"
                )));
                for consent in [None, Some(false)] {
                    assert!(!capture_allowed(true, false, || consent));
                }
                assert!(capture_allowed(true, false, || Some(true)));
            }
        }

        #[test]
        fn automatic_live_usage_observations_are_not_reportable() {
            let automatic = Interaction::LiveUsageStateObserved {
                provider: LiveUsageProvider::Anthropic,
                state: LiveUsageState::Fresh,
                origin: Origin::Automatic,
            };
            assert_eq!(deliberate_live_usage_observation(automatic), None);

            let user = Interaction::LiveUsageStateObserved {
                provider: LiveUsageProvider::Anthropic,
                state: LiveUsageState::Fresh,
                origin: Origin::User,
            };
            assert_eq!(
                deliberate_live_usage_observation(user),
                Some((LiveUsageProvider::Anthropic, LiveUsageState::Fresh))
            );
        }

        #[test]
        fn provider_polling_cannot_extend_a_deliberate_visit() {
            let started = Instant::now();
            let mut visit = DeliberateVisit::default();
            advance_deliberate_visit(&mut visit, started);
            assert!(visit_accepts_live_usage_state(
                &mut visit,
                LiveUsageProvider::Openai,
                LiveUsageState::Fresh,
                started + Duration::from_secs(1),
            ));
            visit
                .live_usage_states
                .push((LiveUsageProvider::Openai, LiveUsageState::Fresh));

            for elapsed in [60, 15 * 60, 29 * 60] {
                assert!(!visit_accepts_live_usage_state(
                    &mut visit,
                    LiveUsageProvider::Openai,
                    LiveUsageState::Fresh,
                    started + Duration::from_secs(elapsed),
                ));
                assert_eq!(visit.last_activity, Some(started));
            }

            assert!(!visit_accepts_live_usage_state(
                &mut visit,
                LiveUsageProvider::Openai,
                LiveUsageState::Stale,
                started + DELIBERATE_VISIT_TIMEOUT,
            ));
            assert_eq!(visit.last_activity, None);
            assert!(visit.live_usage_states.is_empty());
        }

        /// A minimal snapshot for one provider, with one window per
        /// `(role, used_percent)` pair given.
        fn usage_snapshot(
            provider: &'static str,
            windows: Vec<(WindowRole, Option<f64>)>,
        ) -> ProviderUsageSnapshot {
            ProviderUsageSnapshot {
                provider,
                account: None,
                account_uuid: None,
                account_email: None,
                plan: None,
                plan_tier: None,
                refusal_kind: None,
                observed_at: time::OffsetDateTime::UNIX_EPOCH,
                source: crate::provider_usage::live::model::UsageSource {
                    id: "fixture",
                    label: "fixture".into(),
                    confidence: crate::provider_usage::live::Confidence::High,
                    freshness: crate::provider_usage::live::Freshness::Fresh,
                },
                windows: windows
                    .into_iter()
                    .enumerate()
                    .map(
                        |(index, (role, used_percent))| crate::provider_usage::live::UsageWindow {
                            id: format!("window-{index}"),
                            role,
                            kind: crate::provider_usage::live::UsageWindowKind::Rolling,
                            scope: crate::provider_usage::live::UsageScope::Account,
                            used_percent,
                            starts_at: None,
                            resets_at: None,
                            authoritative: true,
                        },
                    )
                    .collect(),
                supplemental: None,
                reset_credits: None,
            }
        }

        #[test]
        fn a_window_at_eighty_five_percent_reports_the_under_hundred_band() {
            let snapshot = usage_snapshot(
                crate::provider_usage::providers::ANTHROPIC,
                vec![(WindowRole::PrimaryShort, Some(85.0))],
            );
            assert_eq!(
                usage_observed_candidates(std::slice::from_ref(&snapshot)),
                vec![("anthropic", "short", "80_to_under_100")]
            );
        }

        #[test]
        fn short_and_long_windows_each_report_their_own_role() {
            let snapshot = usage_snapshot(
                crate::provider_usage::providers::OPENAI,
                vec![
                    (WindowRole::PrimaryShort, Some(10.0)),
                    (WindowRole::PrimaryLong, Some(100.0)),
                ],
            );
            assert_eq!(
                usage_observed_candidates(std::slice::from_ref(&snapshot)),
                vec![
                    ("openai", "short", "below_80"),
                    ("openai", "long", "at_limit"),
                ]
            );
        }

        #[test]
        fn a_supplemental_or_unrecognized_window_role_is_not_part_of_the_coarse_picture() {
            let snapshot = usage_snapshot(
                crate::provider_usage::providers::ANTHROPIC,
                vec![
                    (WindowRole::Supplemental, Some(95.0)),
                    (WindowRole::Other("daily".into()), Some(50.0)),
                ],
            );
            assert!(usage_observed_candidates(std::slice::from_ref(&snapshot)).is_empty());
        }

        #[test]
        fn a_provider_this_build_does_not_recognize_reports_nothing() {
            let snapshot = usage_snapshot(
                "some-future-provider",
                vec![(WindowRole::PrimaryShort, Some(50.0))],
            );
            assert!(usage_observed_candidates(std::slice::from_ref(&snapshot)).is_empty());
        }

        #[test]
        fn a_missing_percentage_is_unknown_rather_than_zero() {
            let snapshot = usage_snapshot(
                crate::provider_usage::providers::GOOGLE,
                vec![(WindowRole::PrimaryShort, None)],
            );
            assert_eq!(
                usage_observed_candidates(std::slice::from_ref(&snapshot)),
                vec![("google", "short", "unknown")]
            );
        }

        #[test]
        fn a_failed_providers_absent_snapshot_contributes_no_candidate() {
            // `collect` never puts a failed source's provider in `snapshots` —
            // see `provider_usage::live::sources::collect`. An empty slice is
            // what a pass where every source failed looks like here.
            assert!(usage_observed_candidates(&[]).is_empty());
        }

        #[test]
        fn a_repeated_band_is_not_worth_a_second_event_but_a_changed_one_is() {
            let mut last = BTreeMap::new();
            assert!(usage_observed_is_new(
                &last,
                "anthropic",
                "short",
                "below_80"
            ));
            last.insert(("anthropic", "short"), "below_80");
            assert!(!usage_observed_is_new(
                &last,
                "anthropic",
                "short",
                "below_80"
            ));
            assert!(usage_observed_is_new(
                &last,
                "anthropic",
                "short",
                "80_to_under_100"
            ));
            // A second provider's pair is judged independently of the first.
            assert!(usage_observed_is_new(&last, "openai", "short", "below_80"));
        }

        fn learned_factor(
            provider: &'static str,
            lane: &'static str,
            usd_per_percent: f64,
            plan: Option<&str>,
            plan_tier: Option<&str>,
            residual: Option<(f64, f64)>,
        ) -> LearnedFactor {
            LearnedFactor {
                provider: provider.to_string(),
                lane: lane.to_string(),
                usd_per_percent,
                plan: plan.map(str::to_string),
                plan_tier: plan_tier.map(str::to_string),
                residual,
            }
        }

        #[test]
        fn a_learned_factor_reports_its_provider_lane_plan_and_bands() {
            let learned = vec![learned_factor(
                crate::provider_usage::providers::ANTHROPIC,
                crate::store::provider_limit::LANE_FIVE_HOUR,
                5.0,
                Some("Max"),
                Some("default_claude_max_5x"),
                Some((50.0, 48.0)),
            )];
            assert_eq!(
                limit_factor_observed_candidates(&learned),
                vec![LimitFactorObservation {
                    label: "anthropic",
                    detail: "short",
                    plan: "max_5x",
                    factor_band: "4_to_under_8",
                    residual_band: "within_5",
                }]
            );
        }

        #[test]
        fn a_model_scoped_lane_reports_the_single_detail_value_model_never_the_slug() {
            let learned = vec![learned_factor(
                crate::provider_usage::providers::ANTHROPIC,
                "model:fable",
                5.0,
                None,
                None,
                None,
            )];
            let candidates = limit_factor_observed_candidates(&learned);
            assert_eq!(candidates.len(), 1);
            assert_eq!(candidates[0].detail, "model");
        }

        #[test]
        fn a_missing_residual_reports_the_unknown_band() {
            let learned = vec![learned_factor(
                crate::provider_usage::providers::OPENAI,
                crate::store::provider_limit::LANE_WEEKLY,
                40.0,
                None,
                None,
                None,
            )];
            let candidates = limit_factor_observed_candidates(&learned);
            assert_eq!(candidates[0].detail, "long");
            assert_eq!(candidates[0].plan, "unknown");
            assert_eq!(candidates[0].factor_band, "32_to_under_64");
            assert_eq!(candidates[0].residual_band, "unknown");
        }

        #[test]
        fn provider_tiers_reach_the_candidate_event_as_closed_plan_values() {
            let learned = vec![
                learned_factor(
                    crate::provider_usage::providers::ANTHROPIC,
                    crate::store::provider_limit::LANE_FIVE_HOUR,
                    5.0,
                    Some("max"),
                    Some("default_claude_max_20x"),
                    None,
                ),
                learned_factor(
                    crate::provider_usage::providers::OPENAI,
                    crate::store::provider_limit::LANE_FIVE_HOUR,
                    5.0,
                    Some("prolite"),
                    None,
                    None,
                ),
            ];
            let candidates = limit_factor_observed_candidates(&learned);
            assert_eq!(candidates[0].plan, "max_20x");
            assert_eq!(candidates[1].plan, "prolite");
        }

        #[test]
        fn an_unrecognized_provider_or_lane_reports_nothing() {
            let unrecognized_provider = vec![learned_factor(
                "some-future-provider",
                crate::store::provider_limit::LANE_WEEKLY,
                5.0,
                None,
                None,
                None,
            )];
            assert!(limit_factor_observed_candidates(&unrecognized_provider).is_empty());

            let unrecognized_lane = vec![learned_factor(
                crate::provider_usage::providers::ANTHROPIC,
                "supplemental",
                5.0,
                None,
                None,
                None,
            )];
            assert!(limit_factor_observed_candidates(&unrecognized_lane).is_empty());
        }

        #[test]
        fn a_pair_fires_first_then_only_on_a_changed_tuple_at_least_a_day_later() {
            let mut last = BTreeMap::new();
            let key = ("anthropic", "short");
            let tuple_a = ("max_5x", "2_to_under_4", "within_5");
            let tuple_b = ("max_20x", "2_to_under_4", "within_5");
            let tuple_c = ("max_5x", "4_to_under_8", "within_5");
            let start = Instant::now();

            assert!(
                limit_factor_observed_is_new(&last, key, tuple_a, start),
                "the first observation for a pair always fires"
            );
            last.insert(key, (tuple_a, start));

            assert!(
                !limit_factor_observed_is_new(&last, key, tuple_a, start),
                "an unchanged tuple is not worth a second event"
            );
            assert!(
                !limit_factor_observed_is_new(
                    &last,
                    key,
                    tuple_b,
                    start + Duration::from_secs(3_600)
                ),
                "a changed tuple inside the 24-hour floor is still suppressed"
            );
            assert!(
                !limit_factor_observed_is_new(
                    &last,
                    key,
                    tuple_c,
                    start + Duration::from_secs(3_600)
                ),
                "a changed factor band inside the 24-hour floor is still suppressed"
            );
            assert!(
                limit_factor_observed_is_new(
                    &last,
                    key,
                    tuple_b,
                    start + LIMIT_FACTOR_MIN_INTERVAL
                ),
                "a changed tuple past the floor fires again"
            );
            assert!(limit_factor_observed_is_new(
                &last,
                key,
                tuple_c,
                start + LIMIT_FACTOR_MIN_INTERVAL
            ));
            // A different pair is judged independently.
            assert!(limit_factor_observed_is_new(
                &last,
                ("openai", "short"),
                tuple_a,
                start
            ));
        }

        const QUOTA_WINDOW_TEST_PROVIDER: &str = "anthropic";

        fn quota_window_test_account() -> String {
            "a".repeat(64)
        }

        fn quota_window_test_store() -> Store {
            Store::open_in_memory(std::path::Path::new(
                "/tmp/antiburn-quota-window-closed-test",
            ))
            .expect("opens store")
        }

        /// A synthetic five-hour period, closed or open depending on
        /// `resets_at_epoch`, in the shape [`closed_quota_windows`] reads.
        fn quota_window_insert_period(
            store: &Store,
            starts_at_epoch: i64,
            resets_at_epoch: i64,
        ) -> i64 {
            let connection = store.lock();
            connection
                .execute(
                    "INSERT INTO provider_usage_period (
                         provider, account_key, window_id, window_kind, window_role,
                         scope_key, scope_label, duration_seconds, starts_at_epoch,
                         resets_at_epoch, first_observed_epoch, last_observed_epoch
                     ) VALUES (?1, ?2, 'five-hour', 'rolling', 'primaryShort',
                               'account', 'account', ?3, ?4, ?5, ?6, ?6)",
                    params![
                        QUOTA_WINDOW_TEST_PROVIDER,
                        quota_window_test_account(),
                        resets_at_epoch - starts_at_epoch,
                        starts_at_epoch,
                        resets_at_epoch,
                        resets_at_epoch
                    ],
                )
                .expect("inserts a synthetic period");
            connection.last_insert_rowid()
        }

        fn quota_window_insert_observation(
            store: &Store,
            period_id: i64,
            observed_at_epoch: i64,
            used_percent: f64,
        ) {
            store
                .lock()
                .execute(
                    "INSERT INTO provider_usage_observation (
                         period_id, provider, account_key, window_id, window_kind, window_role,
                         scope_key, scope_label, observed_at_epoch, used_percent, is_fresh,
                         is_authoritative, confidence, source_id
                     ) VALUES (?1, ?2, ?3, 'five-hour', 'rolling', 'primaryShort',
                               'account', 'account', ?4, ?5, 1, 1, 'high', 'test')",
                    params![
                        period_id,
                        QUOTA_WINDOW_TEST_PROVIDER,
                        quota_window_test_account(),
                        observed_at_epoch,
                        used_percent
                    ],
                )
                .expect("inserts a synthetic observation");
        }

        fn quota_window_touched() -> Vec<TouchedLane> {
            vec![TouchedLane {
                provider: QUOTA_WINDOW_TEST_PROVIDER.to_string(),
                account_key: quota_window_test_account(),
                lane: crate::store::provider_limit::LANE_FIVE_HOUR.to_string(),
            }]
        }

        /// A closed window with one authoritative reading reports once, and
        /// the durable marker survives it.
        #[test]
        fn a_closed_window_reports_once_and_the_marker_row_exists() {
            let store = quota_window_test_store();
            let period_id = quota_window_insert_period(&store, 0, 18_000);
            quota_window_insert_observation(&store, period_id, 9_000, 50.0);
            let now = 20_000;

            let reports = quota_window_closed_reports(&store, &quota_window_touched(), now, true);

            assert_eq!(reports.len(), 1);
            let (name, facts) = &reports[0];
            assert_eq!(*name, EventName::QuotaWindowClosed);
            assert_eq!(facts.label, Some("anthropic"));
            assert_eq!(facts.detail, Some("short"));
            assert_eq!(facts.plan, Some("unknown"));
            assert_eq!(facts.usage_band, Some("below_80"));
            assert_eq!(facts.bucket, Some("0"));
            // No factor point exists yet, so the dollars-only estimate has
            // nothing to price itself from.
            assert_eq!(facts.estimate_bias, Some("unknown"));
            // The one reading's whole rise has no local dollars behind it.
            assert_eq!(facts.unexplained_band, Some("30_and_over"));
            // The only reading is well over an hour before the window's end.
            assert_eq!(facts.reading_coverage, Some("stale"));
            assert!(
                store
                    .quota_window_already_reported(period_id)
                    .expect("reads the marker")
            );
        }

        #[test]
        fn closed_window_bias_excludes_usage_after_the_last_reading_in_the_same_bucket() {
            let store = quota_window_test_store();
            let period_id = quota_window_insert_period(&store, 0, 900);
            quota_window_insert_observation(&store, period_id, 200, 20.0);
            {
                let connection = store.lock();
                connection.execute_batch(
                    "INSERT INTO session (environment_key, agent, session_id, source_kind,
                         source_label, first_seen_at, last_seen_at)
                     VALUES ('native', 'claude-code', 'timed-analytics', 'inline', 'synthetic', '', '');
                     INSERT INTO session_evidence (environment_key, agent, session_id, status, published_fence)
                     VALUES ('native', 'claude-code', 'timed-analytics', 'ready', 1);
                     INSERT INTO turn (environment_key, agent, session_id, claim_fence, source_key,
                         thread_id, turn_index, scope, role, ts_ms, model, input_tokens,
                         cache_read_tokens, cache_write_tokens, output_tokens, is_compaction_boundary)
                     VALUES ('native', 'claude-code', 'timed-analytics', 1, 'synthetic', 'synthetic',
                         0, 'main', 'assistant', 100000, 'claude-opus-4-6', 100000, 0, 0, 0, 0),
                         ('native', 'claude-code', 'timed-analytics', 1, 'synthetic', 'synthetic',
                         1, 'main', 'assistant', 300000, 'claude-opus-4-6', 900000, 0, 0, 0, 0);"
                ).unwrap();
                connection.execute(
                    "INSERT INTO provider_account_seen (agent, provider, account_key, first_seen_epoch)
                     VALUES ('claude-code', 'anthropic', ?1, 0)", [quota_window_test_account()],
                ).unwrap();
            }
            let rate =
                antiburn_local::analysis::lookup_turn_pricing("claude-opus-4-6", None).unwrap();
            store
                .upsert_factor_point(&crate::store::provider_limit::FactorPoint {
                    id: 0,
                    provider: "anthropic".into(),
                    account_key: quota_window_test_account(),
                    lane: "fiveHour".into(),
                    effective_at_epoch: 0,
                    usd_per_percent: rate.input_cost_per_token * 100_000.0 / 20.0,
                    method: "delta".into(),
                    sample_count: 1,
                    plan: None,
                    plan_tier: None,
                })
                .unwrap();
            let reports = quota_window_closed_reports(&store, &quota_window_touched(), 1_000, true);
            assert_eq!(reports.len(), 1);
            assert_eq!(reports[0].1.estimate_bias, Some("within_5"));
            assert_eq!(reports[0].1.unexplained_band, Some("none"));
        }

        /// The durable marker, not an in-memory hint, suppresses a second
        /// pass over the same closed window.
        #[test]
        fn a_second_pass_over_the_same_closed_window_reports_nothing() {
            let store = quota_window_test_store();
            let period_id = quota_window_insert_period(&store, 0, 18_000);
            quota_window_insert_observation(&store, period_id, 9_000, 50.0);
            let now = 20_000;
            let touched = quota_window_touched();

            assert_eq!(
                quota_window_closed_reports(&store, &touched, now, true).len(),
                1
            );
            assert_eq!(
                quota_window_closed_reports(&store, &touched, now, true).len(),
                0,
                "the marker from the first pass suppresses the second"
            );
        }

        /// A window whose reset has not yet passed is not a closed window.
        #[test]
        fn an_open_window_reports_nothing() {
            let store = quota_window_test_store();
            let now = 20_000;
            let period_id = quota_window_insert_period(&store, now - 1_000, now + 1_000);
            quota_window_insert_observation(&store, period_id, now - 500, 50.0);

            let reports = quota_window_closed_reports(&store, &quota_window_touched(), now, true);

            assert!(reports.is_empty());
        }

        /// A window that closed more than the lookback ago is too old to
        /// report, even though it is otherwise a perfectly ordinary closed
        /// window.
        #[test]
        fn a_window_closed_more_than_the_lookback_ago_reports_nothing() {
            let store = quota_window_test_store();
            let now = 20 * 24 * 60 * 60;
            let resets_at_epoch = now - (QUOTA_WINDOW_CLOSED_LOOKBACK_SECS + 3_600);
            let period_id =
                quota_window_insert_period(&store, resets_at_epoch - 18_000, resets_at_epoch);
            quota_window_insert_observation(&store, period_id, resets_at_epoch - 9_000, 50.0);

            let reports = quota_window_closed_reports(&store, &quota_window_touched(), now, true);

            assert!(reports.is_empty());
        }

        /// Disabled analytics reports nothing, and — because the marker is
        /// only written once a report is decided — leaves no marker behind
        /// either, so a later pass with consent restored still reports it.
        #[test]
        fn a_disabled_pass_reports_nothing_and_writes_no_marker() {
            let store = quota_window_test_store();
            let period_id = quota_window_insert_period(&store, 0, 18_000);
            quota_window_insert_observation(&store, period_id, 9_000, 50.0);
            let now = 20_000;

            let reports = quota_window_closed_reports(&store, &quota_window_touched(), now, false);

            assert!(reports.is_empty());
            assert!(
                !store
                    .quota_window_already_reported(period_id)
                    .expect("reads the marker")
            );
        }

        #[test]
        fn a_hidden_hud_cannot_consume_its_pending_origin() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            cancel_hud_exposure();
            prepare_hud_exposure(Origin::Automatic);

            assert_eq!(take_hud_exposure_origin(false), None);
            assert_eq!(take_hud_exposure_origin(true), Some(Origin::Automatic));
            assert_eq!(take_hud_exposure_origin(true), None);
        }

        #[test]
        fn an_environment_opt_out_clears_local_analytics_state() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open_in_memory(directory.path()).unwrap();
            store
                .set_analytics_identity("11111111-1111-4111-8111-111111111111")
                .unwrap();
            store.queue_analytics_event("app_launched", "{}").unwrap();
            store
                .queue_analytics_event(EventName::BurnCheckInputPrepared.as_str(), "{}")
                .unwrap();
            store
                .queue_analytics_event(EventName::BurnCheckDefinitionOpened.as_str(), "{}")
                .unwrap();
            store
                .queue_analytics_event(EventName::BurnCheckDirectoryOpened.as_str(), "{}")
                .unwrap();

            clear_local_state(&store).unwrap();

            assert!(store.pending_analytics_events(10).unwrap().is_empty());
            assert!(store.analytics_identity().unwrap().is_none());
        }

        #[test]
        fn identifiers_are_version_4_and_do_not_repeat() {
            let first = random_identifier();
            let second = random_identifier();
            assert_ne!(first, second);
            assert_eq!(first.len(), 36);
            assert_eq!(&first[14..15], "4");
            assert!(matches!(&first[19..20], "8" | "9" | "a" | "b"));
        }

        #[test]
        fn the_delivery_stamp_is_added_at_send_and_leaves_capture_time_alone() {
            let captured =
                r#"{"event":"antiburn.app_launched","originalTimestamp":"2026-08-18T00:00:00Z"}"#;
            let stamped = stamp_sent_at(captured).expect("stamps");
            let value: serde_json::Value = serde_json::from_str(&stamped).unwrap();
            assert_eq!(value["originalTimestamp"], "2026-08-18T00:00:00Z");
            assert!(value["sentAt"].is_string());
        }

        #[test]
        fn an_unparsable_queued_row_is_not_stamped() {
            assert!(stamp_sent_at("not json").is_none());
            // A JSON array is valid JSON but not an event; it has no object to
            // stamp, so it is dropped rather than retried forever.
            assert!(stamp_sent_at("[]").is_none());
        }

        /// The run identifier holds still for the length of a run and is dropped
        /// when consent is withdrawn.
        ///
        /// The first half is what makes the collector's rows coherent; the second
        /// is what stops opting out and straight back in from continuing the
        /// session that was just withdrawn. It is the only identifier here with
        /// no separate persisted generator state, so nothing else can assert this.
        #[test]
        fn a_run_identifier_is_stable_within_a_run_and_dropped_on_opt_out() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_session();
            let first = current_session_id(true);
            assert_eq!(first, current_session_id(false), "stable inside one run");
            assert_eq!(first.len(), 36);
            assert_eq!(&first[14..15], "4");

            reset_session();
            assert_ne!(first, current_session_id(true), "withdrawn, not resumed");
            reset_session();
        }

        #[test]
        fn background_events_do_not_extend_the_user_session_timeout() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_session();
            let start = std::time::Instant::now();
            let first = current_session_id_at(true, start);
            let background = current_session_id_at(false, start + Duration::from_secs(25 * 60));
            assert_eq!(
                first, background,
                "background event stays in active session"
            );

            let after_timeout = current_session_id_at(true, start + Duration::from_secs(31 * 60));
            assert_ne!(
                first, after_timeout,
                "background event did not refresh timeout"
            );
            reset_session();
        }

        #[test]
        fn user_events_refresh_the_timeout_but_background_events_do_not() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_session();
            let start = std::time::Instant::now();
            let first = current_session_id_at(true, start);
            let refreshed = current_session_id_at(true, start + Duration::from_secs(25 * 60));
            assert_eq!(first, refreshed);
            let still_active = current_session_id_at(false, start + Duration::from_secs(50 * 60));
            assert_eq!(first, still_active, "user event refreshed the timeout");
            let expired = current_session_id_at(false, start + Duration::from_secs(56 * 60));
            assert_ne!(first, expired, "background event does not refresh timeout");
            reset_session();
        }

        #[test]
        fn background_only_session_is_not_adopted_by_a_later_user_event() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_session();
            let start = std::time::Instant::now();
            let background = current_session_id_at(false, start);
            let later = start + Duration::from_secs(2 * 60 * 60);
            assert_eq!(background, current_session_id_at(false, later));
            let user = current_session_id_at(true, later);
            assert_ne!(background, user);
            reset_session();
        }

        /// A frequent pass is the scheduler's business; a frequent event in the
        /// payload is not. Only a changed outcome survives, and recovering from a
        /// failure counts as a change.
        #[test]
        fn only_a_changed_scan_outcome_is_worth_an_event() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            *LAST_SCAN.lock().unwrap() = None;

            assert!(
                scan_outcome_is_new(Some("10-49")),
                "the first pass of a run"
            );
            assert!(!scan_outcome_is_new(Some("10-49")), "the same pass again");
            assert!(!scan_outcome_is_new(Some("10-49")));
            assert!(scan_outcome_is_new(Some("50-199")), "a bucket boundary");
            assert!(scan_outcome_is_new(Some("scan_failed")), "into failure");
            assert!(!scan_outcome_is_new(Some("scan_failed")), "still failing");
            assert!(scan_outcome_is_new(Some("50-199")), "out of failure");

            *LAST_SCAN.lock().unwrap() = None;
        }

        #[test]
        fn an_unrecognized_records_report_becomes_a_bucketed_event() {
            let inert = unrecognized_records_outcome(&unrecognized_summary(7, 0, 0, 0))
                .facts()
                .unwrap();
            assert_eq!(inert.label, Some("inert_only"));
            assert_eq!(inert.bucket, Some("1-9"));
            assert_eq!(inert.unrecognized_types, Some(Vec::new()));

            let capped = unrecognized_records_outcome(&unrecognized_summary(12, 0, 1, 0))
                .facts()
                .unwrap();
            assert_eq!(capped.label, Some("inert_capped"));
            assert_eq!(capped.bucket, Some("10-49"));

            let evidence = unrecognized_records_outcome(&unrecognized_summary(200, 1, 1, 1))
                .facts()
                .unwrap();
            assert_eq!(evidence.label, Some("evidence_bearing"));
            assert_eq!(evidence.bucket, Some("200-999"));
            assert!(
                unrecognized_records_outcome(&unrecognized_summary(0, 0, 0, 0))
                    .facts()
                    .is_none()
            );
        }

        /// The event carries the sanitizer's own output: sorted,
        /// deduplicated, and never the raw report order.
        #[test]
        fn the_outcome_carries_the_sanitized_sorted_type_names() {
            let summary = unrecognized_summary_with_types(
                7,
                0,
                0,
                0,
                &["zzz_custom", "aaa_custom", "aaa_custom"],
            );
            let facts = unrecognized_records_outcome(&summary).facts().unwrap();
            assert_eq!(
                facts.unrecognized_types,
                Some(vec!["aaa_custom".to_string(), "zzz_custom".to_string()])
            );
        }

        #[test]
        fn a_normal_type_name_passes_the_sanitizer_unchanged() {
            let types = sanitize_unrecognized_types(&BTreeSet::from(["custom_event".to_string()]));
            assert_eq!(types, vec!["custom_event".to_string()]);
        }

        #[test]
        fn an_unsafe_type_name_becomes_the_rejected_sentinel() {
            let with_space =
                sanitize_unrecognized_types(&BTreeSet::from(["has space".to_string()]));
            assert_eq!(with_space, vec![REJECTED_TYPE_NAME.to_string()]);

            let with_non_ascii = sanitize_unrecognized_types(&BTreeSet::from(["café".to_string()]));
            assert_eq!(with_non_ascii, vec![REJECTED_TYPE_NAME.to_string()]);

            let too_long = sanitize_unrecognized_types(&BTreeSet::from(["a".repeat(65)]));
            assert_eq!(too_long, vec![REJECTED_TYPE_NAME.to_string()]);

            let empty = sanitize_unrecognized_types(&BTreeSet::from([String::new()]));
            assert_eq!(empty, vec![REJECTED_TYPE_NAME.to_string()]);
        }

        /// More than one rejected name still yields one sentinel. The
        /// sentinel shows that a rejection happened. It does not show how
        /// many names were rejected.
        #[test]
        fn multiple_rejected_names_collapse_to_one_sentinel() {
            let types = sanitize_unrecognized_types(&BTreeSet::from([
                "has space".to_string(),
                "café".to_string(),
                "custom_event".to_string(),
            ]));
            assert_eq!(
                types,
                vec![REJECTED_TYPE_NAME.to_string(), "custom_event".to_string()]
            );
        }

        #[test]
        fn the_sanitizer_keeps_at_most_sixteen_names() {
            let many: BTreeSet<String> = (0..20).map(|index| format!("type_{index:02}")).collect();
            let types = sanitize_unrecognized_types(&many);
            assert_eq!(types.len(), MAX_UNRECOGNIZED_TYPE_NAMES);
        }

        fn quota_findings(
            hits_by_limit_kind: BTreeMap<QuotaLimitKind, u64>,
        ) -> QuotaPressureFindings {
            QuotaPressureFindings {
                hits_by_limit_kind,
                total_hits: 0,
                hard_hits: 0,
                warnings: 0,
                affected_session_count: 0,
                affected_session_examples: Vec::new(),
                affected_models: BTreeSet::new(),
                affected_models_truncated: false,
                first_observed_ts_ms: 0,
                last_observed_ts_ms: 0,
                observed_times_ms: Vec::new(),
            }
        }

        #[test]
        fn a_not_assessed_quota_section_yields_no_outcomes() {
            assert!(quota_incident_outcomes(&QuotaPressureSection::NotAssessed).is_empty());
        }

        #[test]
        fn two_limit_kinds_each_become_their_own_outcome() {
            let section = QuotaPressureSection::Findings(quota_findings(BTreeMap::from([
                (QuotaLimitKind::RateLimit, 3),
                (QuotaLimitKind::UsageLimit, 12),
            ])));

            let outcomes = quota_incident_outcomes(&section);

            // `hits_by_limit_kind` is a `BTreeMap`, so outcomes come out in
            // `QuotaLimitKind`'s declared variant order, not alphabetically.
            assert_eq!(
                outcomes,
                vec![("rate_limit", "1-9"), ("usage_limit", "10-49")]
            );
        }

        #[test]
        fn a_repeat_quota_outcome_is_not_worth_a_second_event() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_suppression();

            assert!(quota_incident_bucket_is_new("rate_limit", "1-9"));
            assert!(!quota_incident_bucket_is_new("rate_limit", "1-9"));

            reset_suppression();
        }

        #[test]
        fn a_changed_bucket_for_one_kind_reports_only_that_kind() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_suppression();

            assert!(quota_incident_bucket_is_new("rate_limit", "1-9"));
            assert!(quota_incident_bucket_is_new("weekly", "1-9"));

            // Weekly's bucket changes; rate limit's does not.
            assert!(quota_incident_bucket_is_new("weekly", "10-49"));
            assert!(!quota_incident_bucket_is_new("rate_limit", "1-9"));

            reset_suppression();
        }

        fn provider_findings(
            hits_by_kind: BTreeMap<ProviderIncidentKind, u64>,
        ) -> ProviderIncidentFindings {
            ProviderIncidentFindings {
                hits_by_kind,
                total_hits: 0,
                affected_session_count: 0,
                affected_session_examples: Vec::new(),
                affected_models: BTreeSet::new(),
                affected_models_truncated: false,
                first_observed_ts_ms: 0,
                last_observed_ts_ms: 0,
                observed_times_ms: Vec::new(),
            }
        }

        #[test]
        fn a_not_assessed_provider_section_yields_no_outcomes() {
            assert!(provider_incident_outcomes(&ProviderIncidentsSection::NotAssessed).is_empty());
        }

        #[test]
        fn a_repeat_provider_outcome_is_not_worth_a_second_event() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_suppression();

            assert!(provider_incident_bucket_is_new("capacity", "1-9"));
            assert!(!provider_incident_bucket_is_new("capacity", "1-9"));

            reset_suppression();
        }

        #[test]
        fn a_changed_provider_bucket_reports_a_new_outcome() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_suppression();

            assert!(provider_incident_bucket_is_new("capacity", "1-9"));

            // The bucket for the same kind changes: it is a new outcome.
            assert!(provider_incident_bucket_is_new("capacity", "10-49"));
            assert!(!provider_incident_bucket_is_new("capacity", "10-49"));

            reset_suppression();
        }

        #[test]
        fn one_incident_kind_becomes_one_outcome() {
            let section =
                ProviderIncidentsSection::Findings(provider_findings(BTreeMap::from([(
                    ProviderIncidentKind::Capacity,
                    5,
                )])));

            let outcomes = provider_incident_outcomes(&section);

            assert_eq!(outcomes, vec![("capacity", "1-9")]);
        }

        /// All three closed-vocabulary labels round-trip through
        /// `provider_incident_outcomes`, in `ProviderIncidentKind`'s
        /// declaration order (`hits_by_kind` is a `BTreeMap` keyed by it).
        #[test]
        fn every_incident_kind_label_round_trips() {
            let section = ProviderIncidentsSection::Findings(provider_findings(BTreeMap::from([
                (ProviderIncidentKind::Capacity, 1),
                (ProviderIncidentKind::ServerError, 5),
                (ProviderIncidentKind::Connection, 30),
            ])));

            let outcomes = provider_incident_outcomes(&section);

            assert_eq!(
                outcomes,
                vec![
                    ("capacity", "1-9"),
                    ("server_error", "1-9"),
                    ("connection", "10-49"),
                ]
            );
        }

        #[test]
        fn only_a_changed_unrecognized_outcome_is_worth_an_event() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_suppression();
            let inert = UnrecognizedOutcome::Observed {
                label: "inert_only",
                bucket: "1-9",
                types: Vec::new(),
            };

            assert!(unrecognized_outcome_is_new(inert.clone()));
            assert!(!unrecognized_outcome_is_new(inert.clone()));
            assert!(unrecognized_outcome_is_new(UnrecognizedOutcome::None));
            assert!(!unrecognized_outcome_is_new(UnrecognizedOutcome::None));
            assert!(unrecognized_outcome_is_new(inert.clone()));

            // Same label and bucket, a new type name: still a new outcome.
            let inert_new_type = UnrecognizedOutcome::Observed {
                label: "inert_only",
                bucket: "1-9",
                types: vec!["custom_event".to_string()],
            };
            assert!(unrecognized_outcome_is_new(inert_new_type.clone()));
            assert!(!unrecognized_outcome_is_new(inert_new_type));
            reset_suppression();
        }

        #[test]
        fn withdrawing_consent_clears_every_suppression_hint() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            reset_suppression();
            let inert = UnrecognizedOutcome::Observed {
                label: "inert_only",
                bucket: "1-9",
                types: Vec::new(),
            };
            assert!(scan_outcome_is_new(Some("1-9")));
            assert!(unrecognized_outcome_is_new(inert.clone()));
            *LAST_CLAUDE_LIMIT_RESET.lock().unwrap() = Some(
                crate::provider_usage::live::anthropic::empty_limit_reset_diagnostic(
                    "success", "null",
                ),
            );
            LAST_USAGE_OBSERVED
                .lock()
                .unwrap()
                .insert(("anthropic", "short"), "below_80");
            LAST_LIMIT_FACTOR_OBSERVED.lock().unwrap().insert(
                ("anthropic", "short"),
                (("max", "2_to_under_4", "within_5"), Instant::now()),
            );
            assert!(quota_incident_bucket_is_new("rate_limit", "1-9"));
            assert!(provider_incident_bucket_is_new("capacity", "1-9"));

            reset_suppression();

            assert!(scan_outcome_is_new(Some("1-9")));
            assert!(unrecognized_outcome_is_new(inert));
            assert_eq!(*LAST_CLAUDE_LIMIT_RESET.lock().unwrap(), None);
            assert!(LAST_USAGE_OBSERVED.lock().unwrap().is_empty());
            assert!(LAST_LIMIT_FACTOR_OBSERVED.lock().unwrap().is_empty());
            assert!(quota_incident_bucket_is_new("rate_limit", "1-9"));
            assert!(provider_incident_bucket_is_new("capacity", "1-9"));
            reset_suppression();
        }

        struct CollectedRequest {
            line: String,
            body: serde_json::Value,
        }

        fn collector(
            expected_requests: usize,
            response_delay: Duration,
            before_response: impl Fn(usize) + Send + 'static,
        ) -> (
            String,
            std::sync::mpsc::Receiver<CollectedRequest>,
            std::thread::JoinHandle<()>,
        ) {
            use std::io::{ErrorKind, Read, Write};
            use std::net::TcpListener;
            use std::time::Instant;

            let listener = TcpListener::bind(("127.0.0.1", 0)).unwrap();
            listener.set_nonblocking(true).unwrap();
            let endpoint = http_endpoint(
                &listener.local_addr().unwrap().ip().to_string(),
                listener.local_addr().unwrap().port(),
            );
            let (sent, received) = std::sync::mpsc::channel();
            let worker = std::thread::spawn(move || {
                for index in 0..expected_requests {
                    let progress =
                        format!("collector received {index}/{expected_requests} requests");
                    let deadline = Instant::now() + Duration::from_secs(5);
                    let mut stream = loop {
                        match listener.accept() {
                            Ok((stream, _)) => break stream,
                            Err(error) if error.kind() == ErrorKind::WouldBlock => {
                                assert!(Instant::now() < deadline, "{progress}: accept timed out");
                                std::thread::sleep(Duration::from_millis(5));
                            }
                            Err(error) => panic!("{progress}: accept failed: {error}"),
                        }
                    };
                    stream.set_nonblocking(false).unwrap();
                    let deadline = Instant::now() + Duration::from_secs(3);
                    let mut read_more = |request: &mut Vec<u8>, part: &str| {
                        let remaining = deadline.saturating_duration_since(Instant::now());
                        assert!(!remaining.is_zero(), "{progress}: timed out reading {part}");
                        stream.set_read_timeout(Some(remaining)).unwrap();
                        let mut buffer = [0_u8; 4096];
                        let read = stream.read(&mut buffer).unwrap_or_else(|error| {
                            panic!("{progress}: failed to read {part}: {error}")
                        });
                        assert!(read > 0, "{progress}: unexpected EOF reading {part}");
                        request.extend_from_slice(&buffer[..read]);
                    };
                    let mut request = Vec::new();
                    let header_end = loop {
                        read_more(&mut request, "headers");
                        if let Some(end) =
                            request.windows(4).position(|window| window == b"\r\n\r\n")
                        {
                            break end + 4;
                        }
                    };
                    let headers = String::from_utf8_lossy(&request[..header_end]);
                    let line = headers.lines().next().unwrap().to_owned();
                    let length = headers
                        .lines()
                        .filter_map(|line| line.split_once(':'))
                        .find(|(name, _)| name.eq_ignore_ascii_case("content-length"))
                        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                        .unwrap_or_else(|| panic!("{progress}: missing or invalid Content-Length"));
                    while request.len() < header_end + length {
                        read_more(&mut request, "body");
                    }
                    let body =
                        serde_json::from_slice(&request[header_end..header_end + length]).unwrap();
                    sent.send(CollectedRequest { line, body }).unwrap();
                    before_response(index);
                    if !response_delay.is_zero() {
                        std::thread::sleep(response_delay);
                    }
                    let _ = stream.write_all(
                        b"HTTP/1.1 202 Accepted\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                    );
                }
            });
            (endpoint, received, worker)
        }

        fn http_endpoint(host: &str, port: u16) -> String {
            format!("{}://{}:{}", "http", host, port)
        }

        fn opt_out_transition_store() -> (Store, tempfile::TempDir) {
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open_in_memory(directory.path()).unwrap();
            store
                .set_analytics_identity("11111111-1111-4111-8111-111111111111")
                .unwrap();
            store
                .queue_analytics_event("antiburn.app_launched", r#"{"event":"old"}"#)
                .unwrap();
            (store, directory)
        }

        #[test]
        fn the_production_transition_queues_one_fixed_signal_with_existing_identity() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            assert!(
                available(),
                "the enabled test suite needs analytics configuration"
            );
            let (store, _directory) = opt_out_transition_store();
            let mut disabled = store.settings().unwrap();
            disabled.analytics_enabled = false;

            let (previous, saved, ()) = store
                .replace_settings_with_transition(&disabled, |transaction, previous, saved| {
                    prepare_opt_out_payload(transaction, previous, saved, "antiburn:test")
                })
                .unwrap();

            assert!(previous.analytics_enabled);
            assert!(!saved.analytics_enabled);
            assert_eq!(
                store.analytics_identity().unwrap().unwrap().0,
                "11111111-1111-4111-8111-111111111111"
            );
            let pending = store.pending_analytics_events(50).unwrap();
            assert_eq!(pending.len(), 2);
            assert!(pending[0].1.contains("antiburn.analytics_opted_out"));
            let payload: serde_json::Value = serde_json::from_str(&pending[0].1).unwrap();
            assert_eq!(payload["event"], "antiburn.analytics_opted_out");
            assert_eq!(
                payload["anonymousId"],
                "11111111-1111-4111-8111-111111111111"
            );
            let properties = payload["properties"].as_object().unwrap();
            assert_eq!(properties["arch"], event::arch());
            assert!(
                properties
                    .iter()
                    .filter(|(key, _)| key.as_str() != "arch")
                    .all(|(_, value)| value.is_null())
            );
        }

        mod authenticated_delivery_tests;

        #[test]
        fn final_transition_delivery_drains_the_signal_and_backlog_before_cleanup() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            assert!(
                available(),
                "the enabled test suite needs analytics configuration"
            );
            let (store, _directory) = opt_out_transition_store();
            let mut disabled = store.settings().unwrap();
            disabled.analytics_enabled = false;
            store
                .replace_settings_with_transition(&disabled, |transaction, previous, saved| {
                    prepare_opt_out_payload(transaction, previous, saved, "antiburn:test")
                })
                .unwrap();
            let (endpoint, received, worker) = collector(2, Duration::ZERO, |_| {});

            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let outcome = runtime.block_on(flush_pending_events_with_timeout(
                &store,
                &endpoint,
                || true,
                Duration::from_secs(2),
            ));
            assert_eq!(outcome, FlushOutcome::Empty);
            let first = received.recv().unwrap();
            assert_eq!(first.line, "POST /v1/track HTTP/1.1");
            assert_eq!(first.body["event"], "antiburn.analytics_opted_out");
            let _second = received.recv().unwrap();
            worker.join().unwrap();
            assert_eq!(store.analytics_event_count().unwrap(), 0);
            assert!(store.analytics_identity().unwrap().is_some());

            clear_local_state(&store).unwrap();
            assert!(store.analytics_identity().unwrap().is_none());
            assert_eq!(store.analytics_event_count().unwrap(), 0);
        }

        #[test]
        fn failed_or_timed_out_final_delivery_still_cleans_up_without_retry() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            assert!(
                available(),
                "the enabled test suite needs analytics configuration"
            );
            for (delay, timeout) in [
                (Duration::ZERO, Duration::from_secs(2)),
                (Duration::from_millis(100), Duration::from_millis(10)),
            ] {
                let (store, _directory) = opt_out_transition_store();
                let mut disabled = store.settings().unwrap();
                disabled.analytics_enabled = false;
                store
                    .replace_settings_with_transition(&disabled, |transaction, previous, saved| {
                        prepare_opt_out_payload(transaction, previous, saved, "antiburn:test")
                    })
                    .unwrap();
                let endpoint = if delay.is_zero() {
                    // No listener means a refused connection tests a transport failure.
                    let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
                    let endpoint = http_endpoint(
                        &listener.local_addr().unwrap().ip().to_string(),
                        listener.local_addr().unwrap().port(),
                    );
                    drop(listener);
                    endpoint
                } else {
                    let (endpoint, _received, worker) = collector(1, delay, |_| {});
                    let runtime = tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap();
                    let outcome = runtime.block_on(flush_pending_events_with_timeout(
                        &store,
                        &endpoint,
                        || true,
                        timeout,
                    ));
                    assert!(matches!(outcome, FlushOutcome::Failed { .. }));
                    let _ = worker.join();
                    clear_local_state(&store).unwrap();
                    assert!(store.analytics_identity().unwrap().is_none());
                    assert_eq!(store.analytics_event_count().unwrap(), 0);
                    continue;
                };
                let runtime = tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                    .unwrap();
                let outcome = runtime.block_on(flush_pending_events_with_timeout(
                    &store,
                    &endpoint,
                    || true,
                    timeout,
                ));
                assert!(matches!(outcome, FlushOutcome::Failed { .. }));
                clear_local_state(&store).unwrap();
                assert!(store.analytics_identity().unwrap().is_none());
                assert_eq!(store.analytics_event_count().unwrap(), 0);
            }
        }

        #[test]
        fn a_second_disabled_transition_does_not_append_a_duplicate_signal() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            assert!(
                available(),
                "the enabled test suite needs analytics configuration"
            );
            let (store, _directory) = opt_out_transition_store();
            let mut disabled = store.settings().unwrap();
            disabled.analytics_enabled = false;
            store
                .replace_settings_with_transition(&disabled, |transaction, previous, saved| {
                    prepare_opt_out_payload(transaction, previous, saved, "antiburn:test")
                })
                .unwrap();
            let (_, _, ()) = store
                .replace_settings_with_transition(&disabled, |transaction, previous, saved| {
                    prepare_opt_out_payload(transaction, previous, saved, "antiburn:test")
                })
                .unwrap();
            assert_eq!(
                store
                    .pending_analytics_events(50)
                    .unwrap()
                    .iter()
                    .filter(|(_, payload)| payload.contains("antiburn.analytics_opted_out"))
                    .count(),
                1
            );
        }

        #[test]
        fn final_delivery_gate_can_stop_a_pass_before_it_sends_or_removes_rows() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            assert!(
                available(),
                "the enabled test suite needs analytics configuration"
            );
            let (store, _directory) = opt_out_transition_store();
            let runtime = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .unwrap();
            let outcome = runtime.block_on(flush_pending_events_with_timeout(
                &store,
                &http_endpoint("127.0.0.1", 1),
                || false,
                Duration::from_millis(10),
            ));
            assert_eq!(outcome, FlushOutcome::Suspended);
            assert_eq!(store.analytics_event_count().unwrap(), 1);
            clear_local_state(&store).unwrap();
            assert_eq!(store.analytics_event_count().unwrap(), 0);
            assert!(store.analytics_identity().unwrap().is_none());
        }

        #[test]
        fn opt_out_preparation_without_an_identity_does_not_mint_or_queue() {
            let _lock = SUPPRESSION_TEST_LOCK.lock().unwrap();
            assert!(
                available(),
                "the enabled test suite needs analytics configuration"
            );
            let directory = tempfile::tempdir().unwrap();
            let store = Store::open_in_memory(directory.path()).unwrap();
            let mut disabled = store.settings().unwrap();
            disabled.analytics_enabled = false;
            store
                .replace_settings_with_transition(&disabled, |transaction, previous, saved| {
                    prepare_opt_out_payload(transaction, previous, saved, "antiburn:test")
                })
                .unwrap();
            assert!(store.analytics_identity().unwrap().is_none());
            assert_eq!(store.analytics_event_count().unwrap(), 0);
        }
    }
}

#[cfg(feature = "analytics")]
pub use enabled::*;
