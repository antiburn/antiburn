//! Exact burn-check targets and direct remediation actions.

pub(crate) mod config;
#[cfg(test)]
mod coverage_contract;
mod display;
mod models;
mod opencode_current;
#[cfg(test)]
mod opencode_v2_subagent_tests;
#[cfg(test)]
mod opencode_v2_tests;
#[cfg(test)]
mod opencode_v2_watch_tests;
mod prompts;
mod recovery;
mod stored;
mod target;
mod vendors;
mod watch;

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use antiburn_local::analysis::{ANALYZER_REVISION, EVIDENCE_SCHEMA_REVISION, SourceFormat};
use antiburn_local::insights::DetectorId;
use antiburn_local::model::AgentKind;
use antiburn_local::model_catalog::{
    ModelCatalog, ModelState, ModelTarget, ReviewedModelCatalog, Support, model_control_target,
};
use antiburn_local::pricing::ModelPricing;
use antiburn_local::remediation::{
    Finding, FindingAssessment, FindingCause, FindingUnavailableReason, NamedResourceAssessment,
    NamedResourceVerificationTarget, OldModelSavingsEstimate, OldModelSavingsInput,
    OldModelSavingsUnknownReason, OldModelVerificationTarget, REMEDIATION_POLICY_REVISION,
    RemediationUnavailableReason, SAVINGS_METHOD_REVISION, SavingsEstimateInput,
    SavingsEstimateMethod, SavingsInterval, SavingsValue, TargetAssessment,
    VERIFICATION_METHOD_REVISION, VerificationOutcome, VerificationStage,
    VerificationUnknownReason, built_in_tool_remediation_supported, estimate_old_model_savings,
    estimate_savings, fallback_remediation_prompt, remediation_prompt,
    verification_evidence_supported, verify_named_resource_watch, verify_old_model,
    verify_prompt_watch,
};
use anyhow::{Context, Result};
use hmac::{Hmac, KeyInit, Mac};
use serde_json::json;
use sha2::Sha256;

use crate::agent_config::{
    AgentConfigEditor, ConfigContext, ConfigOperation, ConfigScope, ConfigSetting,
    PreparedOperation, opencode_current::OpenCodeConfigSubject,
};
use crate::dto::{ChecksCategoryLifecyclePayload, ChecksReportPayload};
use crate::insights_report::{self, CurrentFinding, CurrentFindingsRequest};
use crate::store::{PassiveRemediation, SessionKey};
use crate::store::{
    Remediation, RemediationContribution, RemediationDisplaySnapshot, RemediationEvidenceGuard,
    RemediationRecord, RemediationResult, RemediationState, Store,
};
use vendors::{ActionSupport, RemediationAction, vendor_policy};

use config::*;
pub(crate) use config::{PublicationConfigAttribution, publication_config_attribution_async};
pub(crate) use config::{PublicationSettingAttribution, publication_config_attribution};
pub(crate) use config::{config_context, managed_configuration_present, runtime_override_present};
#[cfg(test)]
pub(crate) use config::{hashed_workspace_key, publication_config_attribution_with_home};
use display::*;
pub use models::*;
pub(crate) use opencode_current::AuthorityCache as PublicationAuthorityCache;
#[cfg(test)]
pub(crate) use recovery::recover_uncertain_write;
pub(crate) use recovery::recover_uncertain_write_with_cache;
pub(crate) use stored::WatchDefinition;
use stored::{
    StoredDisplaySnapshot, parse_display_snapshot, parse_watch_definition, stored_result,
    validate_envelope_version,
};
pub(crate) use target::passive_remediations;
use target::*;
pub(crate) use watch::evaluate_dirty_remediation;

fn representative_paths(
    store: &Store,
    keys: impl IntoIterator<Item = SessionKey>,
) -> Result<Vec<String>, ControllerError> {
    let keys = keys
        .into_iter()
        .take(MAX_PASSIVE_CANDIDATES)
        .collect::<Vec<_>>();
    let records = store
        .session_records_for_session_keys(&keys)
        .map_err(|_| ControllerError::Internal)?;
    let mut paths = Vec::new();
    for key in keys {
        let Some(record) = records.iter().find(|record| record.key == key) else {
            continue;
        };
        if record.source_kind != "file"
            || !(Path::new(&record.source_label).is_absolute()
                || record.source_label.starts_with('/'))
        {
            continue;
        }
        if !paths.contains(&record.source_label) {
            paths.push(record.source_label.clone());
            if paths.len() == 3 {
                break;
            }
        }
    }
    Ok(paths)
}

const ID_TTL: Duration = Duration::from_secs(10 * 60);
/// Per-detector cap on cached target ids. Two full listings fit, so the ids a
/// window still holds survive one background relist of the same check.
const TARGET_CACHE_LIMIT: usize = 6 * MAX_TARGETS;
const MAX_TARGETS: usize = 100;
const MAX_CHECK_PROMPT_TARGETS: usize = 100;
const MAX_PASSIVE_CANDIDATES: usize = 512;
const MAX_REMEDIATION_PROGRESS_RECORDS: usize = 1_000;
const PREPARED_CACHE_LIMIT: usize = 8;
const PREPARED_CACHE_BYTES: usize = 4 * 1024 * 1024;
const TARGET_DOMAIN: &[u8] = b"antiburn/remediation-target/v2\0";
const PROMPT_REFERENCE_PREFIX: &str = "Remediation reference: ABR-";

fn resource_target_matches(
    expected: &insights_report::UnusedResourceTarget,
    current: &insights_report::UnusedResourceTarget,
) -> bool {
    let name_matches = if vendor_policy(expected.agent)
        .is_some_and(|policy| policy.resource_names_case_sensitive(expected.source_format))
    {
        expected.canonical_name == current.canonical_name
    } else {
        expected
            .canonical_name
            .trim()
            .eq_ignore_ascii_case(current.canonical_name.trim())
    };
    expected.agent == current.agent
        && expected.source_format == current.source_format
        && expected.kind == current.kind
        && name_matches
        && expected.scope == current.scope
        && (!expected.indexed || current.indexed)
}

#[derive(Clone)]
struct CachedTarget {
    findings: Vec<CurrentFinding>,
    resource: Option<CachedResourceTarget>,
    target_key: String,
    canonical_identity: String,
    workspace_key: Option<String>,
    agent: AgentKind,
    scope_kind: String,
    scope_key: String,
    physical_target_key: Option<String>,
    config: Option<CachedConfig>,
}

/// True when the reduced report still lists this resource target.
fn resource_is_current(
    report: &insights_report::ReducedReport,
    resource: &CachedResourceTarget,
) -> bool {
    report
        .resources
        .detector(resource.finding.detector)
        .into_iter()
        .flat_map(|assessment| &assessment.targets)
        .any(|candidate| resource_target_matches(&resource.target, candidate))
}

#[derive(Clone)]
struct CachedResourceTarget {
    target: insights_report::UnusedResourceTarget,
    context: BurnCheckTargetContext,
    finding: antiburn_local::remediation::Finding,
}

impl CachedTarget {
    fn finding(&self) -> &antiburn_local::remediation::Finding {
        self.resource
            .as_ref()
            .map_or_else(|| &self.findings[0].finding, |resource| &resource.finding)
    }

    fn environment_key(&self) -> &str {
        self.resource.as_ref().map_or_else(
            || self.findings[0].environment_key.as_str(),
            |resource| resource.context.environment_key.as_str(),
        )
    }

    fn sample_sessions(&self) -> Vec<BurnCheckSampleSession> {
        // Resource evidence supports attribution and savings estimates, not sample-session UI.
        self.resource
            .as_ref()
            .map_or_else(|| sample_sessions(&self.findings), |_| Vec::new())
    }

    fn evidence_sessions(&self) -> Vec<BurnCheckSampleSession> {
        self.resource.as_ref().map_or_else(
            || sample_sessions(&self.findings),
            |resource| {
                resource
                    .target
                    .supporting_sessions
                    .iter()
                    .map(|session| BurnCheckSampleSession {
                        environment_key: session.environment_key.clone(),
                        agent: session.agent.clone(),
                        session_id: session.session_id.clone(),
                        observed_at_ms: session.observed_at_ms,
                        incarnation: None,
                    })
                    .collect()
            },
        )
    }
}

#[derive(Clone)]
struct CachedConfig {
    context: ConfigContext,
    additional_contexts: Vec<ConfigContext>,
    operation: ConfigOperation,
    physical_key: String,
    display_path: String,
}

struct TargetIdentity {
    group_key: String,
    target_key: String,
    canonical_identity: String,
    workspace_key: Option<String>,
    scope_kind: String,
    scope_key: String,
    physical_target_key: Option<String>,
}

#[derive(Clone, Copy)]
struct TargetListOptions<'a> {
    now: i64,
    home: Option<&'a Path>,
    cache_actions: bool,
}

struct TimedTarget {
    id: String,
    value: CachedTarget,
    check_preferences_revision: u64,
    created_at_epoch: i64,
}

struct PreparedAutoFix {
    id: String,
    target: CachedTarget,
    prepared: Option<PreparedConfigOperation>,
    retained_bytes: usize,
    check_preferences_revision: u64,
    created_at_epoch: i64,
    completed: Option<AutoFixResult>,
}

#[derive(Clone)]
pub(crate) struct OpenCodeAuthorityLookup {
    pub location: PathBuf,
}

enum PreparedConfigOperation {
    Generic(PreparedOperation),
    OpenCode(Box<crate::agent_config::opencode_current::PreparedOpenCodeOperation>),
}

impl PreparedConfigOperation {
    fn retained_bytes(&self) -> usize {
        match self {
            Self::Generic(prepared) => prepared.retained_bytes(),
            Self::OpenCode(prepared) => prepared.retained_bytes(),
        }
    }

    fn creates_file(&self) -> bool {
        matches!(self, Self::Generic(prepared) if prepared.creates_file())
    }

    fn physical_path(&self) -> &Path {
        match self {
            Self::Generic(prepared) => prepared.physical_identity().0,
            Self::OpenCode(prepared) => prepared.target().physical_path(),
        }
    }

    fn selector_label(&self) -> &str {
        match self {
            Self::Generic(prepared) => prepared.physical_identity().1,
            Self::OpenCode(prepared) => prepared.target().selector_label(),
        }
    }

    fn behavior_override_warning(&self) -> bool {
        match self {
            Self::Generic(prepared) => prepared.behavior_override_warning(),
            Self::OpenCode(_) => false,
        }
    }
}

#[derive(Default)]
struct ControllerState {
    /// Listed target ids, one bounded queue per detector so listing one check
    /// never evicts the ids another check's window still holds.
    targets: BTreeMap<DetectorId, VecDeque<TimedTarget>>,
    prepared: VecDeque<PreparedAutoFix>,
}

/// Caches one detector's freshly listed targets behind its own cap.
fn cache_listed_targets(
    state: &mut ControllerState,
    detector: DetectorId,
    entries: Vec<TimedTarget>,
    now: i64,
) {
    let queue = state.targets.entry(detector).or_default();
    queue.retain(|entry| now.saturating_sub(entry.created_at_epoch) <= ID_TTL.as_secs() as i64);
    for entry in entries {
        while queue.len() >= TARGET_CACHE_LIMIT {
            queue.pop_front();
        }
        queue.push_back(entry);
    }
}

pub struct RemediationController {
    data_dir: PathBuf,
    editor: AgentConfigEditor,
    state: Mutex<ControllerState>,
}

impl RemediationController {
    pub fn new(data_dir: PathBuf) -> Self {
        Self {
            data_dir,
            editor: AgentConfigEditor::new(),
            state: Mutex::new(ControllerState::default()),
        }
    }

    /// Returns bounded retained remediation attempts by exact target and cycle.
    pub fn burn_check_remediation_progress(
        &self,
        store: &Store,
    ) -> Result<BurnCheckRemediationProgress, ControllerError> {
        let enabled = store
            .enabled_checks()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let records = store
            .remediations_with_display_snapshots(MAX_REMEDIATION_PROGRESS_RECORDS)
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let mut seen = BTreeSet::new();
        let mut attempts = Vec::new();
        for retained in records {
            let Ok(definition) = parse_watch_definition(&retained.record.definition_json) else {
                continue;
            };
            let Some(detector) = DetectorId::from_key(&definition.detector) else {
                continue;
            };
            if !enabled.contains(&detector) {
                continue;
            }
            let Ok(snapshot) = parse_display_snapshot(&retained.snapshot.display_snapshot_json)
            else {
                continue;
            };
            let Ok(result) = stored_result(&retained.record.result_json) else {
                continue;
            };
            let origin = match retained.snapshot.origin.as_str() {
                "passive" => RemediationOrigin::Passive,
                "action" => RemediationOrigin::Action,
                _ => continue,
            };
            let cycle_id = retained.record.remediation_id.clone();
            if !seen.insert((snapshot.finding_id.clone(), cycle_id.clone())) {
                continue;
            }
            attempts.push(BurnCheckRemediationAttempt {
                detector,
                finding_id: snapshot.finding_id,
                watch_id: cycle_id.clone(),
                remediation_cycle_id: cycle_id,
                display: snapshot.display,
                origin,
                lifecycle: retained.record.state,
                outcome: if retained.record.state == RemediationState::Fixed {
                    BurnCheckRemediationOutcome::Passed
                } else {
                    BurnCheckRemediationOutcome::Failed
                },
                verification: result.verification,
                savings: result.savings,
                effective_boundary_ms: retained.record.effective_boundary_ms,
                verified_boundary_ms: retained.snapshot.verified_boundary_ms,
                recurred_boundary_ms: retained.snapshot.recurred_boundary_ms,
                environment_key: retained.record.environment_key,
                agent: retained.record.agent,
                scope_kind: retained.record.scope_kind,
                scope_key: retained.record.scope_key,
                target_key: retained.record.target_key,
                created_at_epoch: retained.record.created_at_epoch,
                prompt_action: definition.prompt_action,
            });
        }
        attempts.sort_by(|left, right| {
            left.detector
                .index()
                .cmp(&right.detector.index())
                .then_with(|| left.finding_id.cmp(&right.finding_id))
                .then_with(|| left.remediation_cycle_id.cmp(&right.remediation_cycle_id))
        });
        Ok(BurnCheckRemediationProgress { attempts })
    }

    pub fn list_burn_check_targets(
        &self,
        store: &Store,
        detector: DetectorId,
        context: BurnCheckTargetContext,
    ) -> Result<BurnCheckTargetList, ControllerError> {
        self.list_burn_check_targets_at(
            store,
            detector,
            context,
            TargetListOptions {
                now: now_epoch(),
                home: antiburn_local::paths::home_dir().as_deref(),
                cache_actions: true,
            },
        )
    }

    /// Applies the current target lifecycle to report categories.
    pub fn apply_category_lifecycles(
        &self,
        store: &Store,
        report: &mut ChecksReportPayload,
        environment_key: &str,
    ) -> Result<(), ControllerError> {
        let progress = self.burn_check_remediation_progress(store)?;
        for category in &mut report.categories {
            let mut action_boundaries = BTreeMap::new();
            for attempt in progress.attempts.iter().filter(|attempt| {
                attempt.detector == category.id.into()
                    && attempt.origin == RemediationOrigin::Action
                    && attempt.environment_key == environment_key
            }) {
                let Some(boundary_ms) = attempt.effective_boundary_ms else {
                    continue;
                };
                action_boundaries
                    .entry(attempt.agent.as_str())
                    .and_modify(|current: &mut i64| *current = (*current).max(boundary_ms))
                    .or_insert(boundary_ms);
            }
            let mut awaiting_evidence = false;
            for (agent, boundary_ms) in action_boundaries {
                if !insights_report::has_current_evidence_after(
                    &self.data_dir,
                    environment_key,
                    agent,
                    boundary_ms,
                )
                .map_err(|_| ControllerError::Internal)?
                {
                    awaiting_evidence = true;
                    break;
                }
            }
            category.lifecycle =
                resolve_category_lifecycle(category.finding, category.clean, awaiting_evidence);
        }
        Ok(())
    }

    fn list_burn_check_targets_at(
        &self,
        store: &Store,
        detector: DetectorId,
        context: BurnCheckTargetContext,
        options: TargetListOptions<'_>,
    ) -> Result<BurnCheckTargetList, ControllerError> {
        let (enabled, check_preferences_revision) = store
            .check_preferences_snapshot()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        if !enabled.contains(&detector) {
            return Ok(BurnCheckTargetList {
                targets: Vec::new(),
                sample_sessions: Vec::new(),
                truncated: false,
            });
        }
        if matches!(
            detector,
            DetectorId::UnusedMcpServers
                | DetectorId::UnusedBuiltInTools
                | DetectorId::UnusedSkills
        ) {
            return self.list_resource_targets(
                store,
                detector,
                context,
                options,
                check_preferences_revision,
            );
        }
        let page = insights_report::list_current_findings(
            &self.data_dir,
            CurrentFindingsRequest {
                environment_key: context.environment_key,
                window: context.window,
                detector,
            },
        )
        .map_err(|_| ControllerError::Internal)?;
        let check_samples = sample_sessions(&page.findings);
        let mut grouped: BTreeMap<String, CachedTarget> = BTreeMap::new();
        let mut authorities = opencode_current::AuthorityCache::for_listing();
        for finding in page.findings {
            let display = finding
                .finding
                .display()
                .map_err(|_| ControllerError::Internal)?;
            let (group_key, target) = if display.agent == AgentKind::OpenCode {
                let authority = finding
                    .workspace_candidate()
                    .filter(|cwd| {
                        options.home.is_some()
                            && opencode_subject(finding.finding.cause()).is_some()
                            && trusted_workspace(store, cwd).ok().flatten().is_some()
                    })
                    .and_then(|cwd| authorities.get(store, cwd));
                self.resolve_opencode_target(store, finding, options.home, authority)?
            } else {
                self.resolve_target(store, finding, display.agent, options.home)?
            };
            grouped
                .entry(group_key)
                .and_modify(|entry| {
                    entry.findings.extend(target.findings.clone());
                    match (&mut entry.config, target.config.as_ref()) {
                        (Some(existing), Some(incoming))
                            if existing.operation == incoming.operation
                                && existing.physical_key == incoming.physical_key =>
                        {
                            existing.additional_contexts.push(incoming.context.clone());
                            existing
                                .additional_contexts
                                .extend(incoming.additional_contexts.clone());
                        }
                        (None, None) => {}
                        _ => entry.config = None,
                    }
                })
                .or_insert(target);
        }
        let truncated = page.truncated || grouped.len() > MAX_TARGETS;
        let expires = options.now.saturating_add(ID_TTL.as_secs() as i64);
        let mut targets = Vec::new();
        let mut cached = Vec::new();
        for mut target in grouped.into_values().take(MAX_TARGETS) {
            target.findings.sort_by(|left, right| {
                right
                    .observed_at_ms
                    .cmp(&left.observed_at_ms)
                    .then_with(|| left.session_id.cmp(&right.session_id))
            });
            let display = target.findings[0]
                .finding
                .display()
                .map_err(|_| ControllerError::Internal)?;
            let display_facts = burn_check_display_facts(&target, None);
            let has_project_path = target.scope_kind == "project";
            let watch = store
                .latest_remediation_for_target(
                    &target.findings[0].environment_key,
                    target.agent.slug(),
                    &target.scope_kind,
                    &target.scope_key,
                    &target.target_key,
                )
                .map_err(|_| ControllerError::Internal)?
                .as_ref()
                .map(|watch| public_watch(store, watch))
                .transpose()?
                .flatten();
            let auto_fix = match (&target.config, watch.as_ref()) {
                (Some(_), Some(watch)) if auto_fix_blocked_by_watch(watch) => {
                    AutoFixAvailability::Unavailable(AutoFixUnavailableReason::ActiveWatch)
                }
                (Some(_), _) => AutoFixAvailability::Available,
                (None, _) => AutoFixAvailability::Unavailable(
                    AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
                ),
            };
            let id = if options.cache_actions {
                random_id().map_err(|_| ControllerError::Internal)?
            } else {
                String::new()
            };
            let target_samples = sample_sessions(&target.findings);
            targets.push(BurnCheckTarget {
                finding_id: stable_finding_id(&target),
                action_id: id.clone(),
                finding: display,
                display: display_facts,
                occurrences: target.findings.len(),
                affected_sessions: Some(
                    target
                        .findings
                        .iter()
                        .map(|finding| {
                            (
                                &finding.environment_key,
                                &finding.agent,
                                &finding.session_id,
                            )
                        })
                        .collect::<BTreeSet<_>>()
                        .len(),
                ),
                project_name: has_project_path
                    .then(|| {
                        target.findings[0]
                            .workspace_candidate()
                            .and_then(display::project_name)
                    })
                    .flatten(),
                project_location: has_project_path
                    .then(|| {
                        target.findings[0]
                            .workspace_candidate()
                            .and_then(display::project_location)
                    })
                    .flatten(),
                project_path: has_project_path
                    .then(|| {
                        target.findings[0]
                            .workspace_candidate()
                            .and_then(display::project_path)
                    })
                    .flatten(),
                config_file: target
                    .config
                    .as_ref()
                    .map(|config| config.display_path.clone()),
                auto_fix,
                prompt_fix: match remediation_prompt(&target.findings[0].finding) {
                    Ok(_) => PromptFixAvailability::Available,
                    Err(reason) => PromptFixAvailability::Unavailable(reason),
                },
                watch,
                evidence_available: false,
                coverage_limits: vec![CoverageLimit::CurrentPublishedEvidenceOnly],
                sample_sessions: target_samples,
                expires_at_epoch: expires,
            });
            if options.cache_actions {
                cached.push(TimedTarget {
                    id,
                    value: target,
                    check_preferences_revision,
                    created_at_epoch: options.now,
                });
            }
        }
        if !self.check_policy_matches(store, detector, check_preferences_revision)? {
            return Ok(BurnCheckTargetList {
                targets: Vec::new(),
                sample_sessions: Vec::new(),
                truncated: false,
            });
        }
        if !options.cache_actions {
            return Ok(BurnCheckTargetList {
                targets,
                sample_sessions: check_samples,
                truncated,
            });
        }
        let mut state = self.state.lock().map_err(|_| ControllerError::Internal)?;
        cache_listed_targets(&mut state, detector, cached, options.now);
        Ok(BurnCheckTargetList {
            targets,
            sample_sessions: check_samples,
            truncated,
        })
    }

    fn list_resource_targets(
        &self,
        store: &Store,
        detector: DetectorId,
        context: BurnCheckTargetContext,
        options: TargetListOptions<'_>,
        check_preferences_revision: u64,
    ) -> Result<BurnCheckTargetList, ControllerError> {
        let request = insights_report::ReportRequest {
            environment_key: context.environment_key.clone(),
            window: context.window,
            computed_at_epoch: context.window.end_epoch,
        };
        #[cfg(test)]
        let reduced = match options.home {
            Some(home) => {
                insights_report::reduce_report_blocking_with_home(&self.data_dir, request, home)
            }
            None => insights_report::reduce_report_blocking(&self.data_dir, request),
        }
        .map_err(|_| ControllerError::Internal)?;
        #[cfg(not(test))]
        let reduced = insights_report::reduce_report_blocking(&self.data_dir, request)
            .map_err(|_| ControllerError::Internal)?;
        let assessment = reduced
            .resources
            .detector(detector)
            .ok_or(ControllerError::Internal)?;
        let truncated = assessment.truncated || assessment.targets.len() > MAX_TARGETS;
        let expires = options.now.saturating_add(ID_TTL.as_secs() as i64);
        let mut targets = Vec::new();
        let mut cached = Vec::new();
        let mut check_samples = Vec::new();
        let mut seen_samples = BTreeSet::new();
        let mut authorities = opencode_current::AuthorityCache::for_listing();
        for resource in assessment.targets.iter().take(MAX_TARGETS) {
            let location = opencode_current::resource_authority_eligible(
                resource,
                &context.environment_key,
                options.home,
            )
            .then(|| opencode_current::resource_location(store, resource))
            .flatten()
            .filter(|cwd| trusted_workspace(store, cwd).ok().flatten().is_some());
            let authority = location
                .as_deref()
                .and_then(|cwd| authorities.get(store, cwd));
            let target = self.resolve_resource_target_at_location(
                store,
                resource,
                context.clone(),
                options.home,
                authority.zip(location.as_deref()),
            )?;
            let display = target
                .finding()
                .display()
                .map_err(|_| ControllerError::Internal)?;
            let watch = store
                .latest_remediation_for_target(
                    target.environment_key(),
                    target.agent.slug(),
                    &target.scope_kind,
                    &target.scope_key,
                    &target.target_key,
                )
                .map_err(|_| ControllerError::Internal)?
                .as_ref()
                .map(|watch| public_watch(store, watch))
                .transpose()?
                .flatten();
            let auto_fix = match (&target.config, watch.as_ref()) {
                (Some(_), Some(watch)) if auto_fix_blocked_by_watch(watch) => {
                    AutoFixAvailability::Unavailable(AutoFixUnavailableReason::ActiveWatch)
                }
                (Some(_), _) => AutoFixAvailability::Available,
                (None, _) => AutoFixAvailability::Unavailable(
                    AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
                ),
            };
            let id = if options.cache_actions {
                random_id().map_err(|_| ControllerError::Internal)?
            } else {
                String::new()
            };
            let project_name = match &resource.scope {
                insights_report::ResourceAssessmentScope::Project(root) => project_name(root),
                insights_report::ResourceAssessmentScope::Global => None,
            };
            let target_samples = target.sample_sessions();
            let evidence_samples = target.evidence_sessions();
            check_samples.extend(
                evidence_samples
                    .iter()
                    .filter(|sample| {
                        seen_samples.insert((
                            sample.environment_key.clone(),
                            sample.agent.clone(),
                            sample.session_id.clone(),
                        ))
                    })
                    .cloned(),
            );
            targets.push(BurnCheckTarget {
                finding_id: stable_finding_id(&target),
                action_id: id.clone(),
                finding: display,
                display: burn_check_display_facts(&target, Some(&reduced.report)),
                occurrences: usize::try_from(resource.observations).unwrap_or(usize::MAX),
                affected_sessions: None,
                project_name,
                project_location: None,
                project_path: None,
                config_file: target
                    .config
                    .as_ref()
                    .map(|config| config.display_path.clone()),
                auto_fix,
                prompt_fix: match remediation_prompt(target.finding()) {
                    Ok(_) => PromptFixAvailability::Available,
                    Err(reason) => PromptFixAvailability::Unavailable(reason),
                },
                watch,
                evidence_available: false,
                coverage_limits: vec![CoverageLimit::CurrentPublishedEvidenceOnly],
                sample_sessions: target_samples,
                expires_at_epoch: expires,
            });
            if options.cache_actions {
                cached.push(TimedTarget {
                    id,
                    value: target,
                    check_preferences_revision,
                    created_at_epoch: options.now,
                });
            }
        }
        if !self.check_policy_matches(store, detector, check_preferences_revision)? {
            return Ok(BurnCheckTargetList {
                targets: Vec::new(),
                sample_sessions: Vec::new(),
                truncated: false,
            });
        }
        if !options.cache_actions {
            return Ok(BurnCheckTargetList {
                targets,
                sample_sessions: check_samples,
                truncated,
            });
        }
        let mut state = self.state.lock().map_err(|_| ControllerError::Internal)?;
        cache_listed_targets(&mut state, detector, cached, options.now);
        Ok(BurnCheckTargetList {
            targets,
            sample_sessions: check_samples,
            truncated,
        })
    }

    #[cfg(test)]
    pub(crate) fn list_burn_check_targets_with_home(
        &self,
        store: &Store,
        detector: DetectorId,
        context: BurnCheckTargetContext,
        home: &Path,
    ) -> Result<BurnCheckTargetList, ControllerError> {
        self.list_burn_check_targets_at(
            store,
            detector,
            context,
            TargetListOptions {
                now: now_epoch(),
                home: Some(home),
                cache_actions: true,
            },
        )
    }

    /// Resolve a project folder from an unexpired local check action.
    pub fn project_folder(
        &self,
        store: &Store,
        action_id: &str,
    ) -> Result<String, ControllerError> {
        let target = self.cached_target(store, action_id, now_epoch())?;
        if target.scope_kind != "project" {
            return Err(ControllerError::TargetNotFound);
        }
        let finding = target
            .findings
            .first()
            .ok_or(ControllerError::TargetNotFound)?;
        let environment = &finding.environment_key;
        if environment != "native"
            && !environment
                .strip_prefix("wsl:")
                .is_some_and(|distro| !distro.is_empty())
        {
            return Err(ControllerError::TargetNotFound);
        }
        let key = SessionKey::new(environment, &finding.agent, &finding.session_id);
        if store
            .session(&key)
            .map_err(|_| ControllerError::Internal)?
            .is_none()
        {
            return Err(ControllerError::TargetNotFound);
        }
        finding
            .workspace_candidate()
            .and_then(display::project_path)
            .ok_or(ControllerError::TargetNotFound)
    }

    pub fn copy_prompt_fix_burn_check_target(
        &self,
        store: &Store,
        action_id: &str,
    ) -> Result<PromptFixResult, ControllerError> {
        let target = self.cached_target(store, action_id, now_epoch())?;
        let (watches, prompt) = self.copy_current_prompt_for_cached_targets(store, &[target])?;
        let watch = watches
            .into_iter()
            .next()
            .map(|watch| public_watch(store, &watch))
            .transpose()?
            .flatten();
        Ok(PromptFixResult { prompt, watch })
    }

    pub fn copy_prompt_fix_burn_check_targets(
        &self,
        store: &Store,
        action_ids: &[String],
    ) -> Result<CheckPromptFixResult, ControllerError> {
        if action_ids.is_empty() || action_ids.len() > MAX_CHECK_PROMPT_TARGETS {
            return Err(ControllerError::CheckPromptUnavailable);
        }
        let now = now_epoch();
        let mut targets = Vec::with_capacity(action_ids.len());
        for action_id in action_ids {
            if action_ids.iter().filter(|id| *id == action_id).count() != 1 {
                return Err(ControllerError::CheckPromptUnavailable);
            }
            targets.push(self.cached_target(store, action_id, now)?);
        }
        let (_, prompt) = self.copy_current_prompt_for_cached_targets(store, &targets)?;
        Ok(CheckPromptFixResult { prompt })
    }

    pub fn prepare_auto_fix_burn_check_target(
        &self,
        store: &Store,
        action_id: &str,
    ) -> Result<AutoFixReview, ControllerError> {
        self.prepare_auto_fix_with_receipt_at(store, action_id, now_epoch(), None)
    }

    pub(crate) fn opencode_authority_lookup(
        &self,
        store: &Store,
        action_id: &str,
    ) -> Result<Option<OpenCodeAuthorityLookup>, ControllerError> {
        let target = self.cached_target(store, action_id, now_epoch())?;
        if target.agent != AgentKind::OpenCode {
            return Ok(None);
        }
        let location = target
            .config
            .as_ref()
            .and_then(|config| config.context.workspace_cwd.clone());
        Ok(location.map(|location| OpenCodeAuthorityLookup { location }))
    }

    pub(crate) fn prepare_auto_fix_burn_check_target_with_registered_authority(
        &self,
        store: &Store,
        action_id: &str,
        location: &Path,
    ) -> Result<AutoFixReview, ControllerError> {
        let policy = store
            .repository_policy_snapshot()
            .map_err(|_| ControllerError::Internal)?;
        if !antiburn_local::paths::protected::project_path_access(location, &policy.granted_dirs)
            .is_allowed()
            || !store
                .repository_policy_is_current(policy.generation)
                .unwrap_or(false)
        {
            return Err(ControllerError::AutoFixUnavailable(
                AutoFixUnavailableReason::SafetyCheckFailed,
            ));
        }
        let generation = policy.generation;
        let admission = opencode_current::config_read_admission(
            store,
            policy,
            antiburn_local::paths::home_dir(),
        );
        let receipt =
            crate::agent_config::opencode_config_authority::CurrentConfigAuthority::registered(
                location, admission,
            )
            .map_err(|_| {
                ControllerError::AutoFixUnavailable(AutoFixUnavailableReason::SafetyCheckFailed)
            })?;
        if !store
            .repository_policy_is_current(generation)
            .unwrap_or(false)
        {
            return Err(ControllerError::AutoFixUnavailable(
                AutoFixUnavailableReason::SafetyCheckFailed,
            ));
        }
        self.prepare_auto_fix_with_receipt_at(store, action_id, now_epoch(), Some(&receipt))
    }

    fn prepare_auto_fix_with_receipt_at(
        &self,
        store: &Store,
        action_id: &str,
        now: i64,
        authority: Option<&crate::agent_config::opencode_config_authority::CurrentConfigAuthority>,
    ) -> Result<AutoFixReview, ControllerError> {
        let initial_check_preferences_revision = store
            .check_preferences_revision()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let target = self.cached_target(store, action_id, now)?;
        self.revalidate(&target)?;
        if let Some(watch) = store
            .latest_remediation_for_target(
                target.environment_key(),
                target.agent.slug(),
                &target.scope_kind,
                &target.scope_key,
                &target.target_key,
            )
            .map_err(|_| ControllerError::Internal)?
            .as_ref()
            .map(|watch| public_watch(store, watch))
            .transpose()?
            .flatten()
            && auto_fix_blocked_by_watch(&watch)
        {
            return Err(ControllerError::AutoFixUnavailable(
                AutoFixUnavailableReason::ActiveWatch,
            ));
        }
        let config = target.config.as_ref().ok_or({
            ControllerError::AutoFixUnavailable(
                AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
            )
        })?;
        let context = refreshed_config_context(store, &config.context)?;
        let prepared = if target.agent == AgentKind::OpenCode {
            let receipt = authority.ok_or(ControllerError::AutoFixUnavailable(
                AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
            ))?;
            let subject = opencode_subject(target.finding().cause()).ok_or(
                ControllerError::AutoFixUnavailable(
                    AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
                ),
            )?;
            let resolved = self
                .editor
                .resolve_opencode(&context, receipt, subject)
                .map_err(|_| {
                    ControllerError::AutoFixUnavailable(AutoFixUnavailableReason::SafetyCheckFailed)
                })?;
            if !resolved.matches_operation(&config.operation) {
                return Err(ControllerError::Conflict);
            }
            if !opencode_current::operation_reviewed(&resolved, &config.operation) {
                return Err(ControllerError::AutoFixUnavailable(
                    AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
                ));
            }
            if physical_key(
                store,
                target.agent,
                resolved.physical_identity(),
                resolved.selector_qualifier(),
            )
            .map_err(|_| ControllerError::Internal)?
                != config.physical_key
                || resolved.scope()
                    != scope_from_name(&target.scope_kind).ok_or(ControllerError::TargetChanged)?
            {
                return Err(ControllerError::TargetChanged);
            }
            let proposed = opencode_proposed_value(&config.operation).ok_or(
                ControllerError::AutoFixUnavailable(
                    AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
                ),
            )?;
            let mut prepared = self
                .editor
                .prepare_opencode_operation(&resolved, proposed)
                .map_err(|_| {
                    ControllerError::AutoFixUnavailable(AutoFixUnavailableReason::SafetyCheckFailed)
                })?;
            for additional in &config.additional_contexts {
                let cwd = additional
                    .workspace_cwd
                    .as_deref()
                    .ok_or(ControllerError::TargetChanged)?;
                let authority = receipt
                    .for_location(cwd)
                    .map_err(|_| ControllerError::TargetChanged)?;
                self.editor
                    .add_opencode_context(&mut prepared, additional, &authority)
                    .map_err(|_| ControllerError::TargetChanged)?;
            }
            PreparedConfigOperation::OpenCode(Box::new(prepared))
        } else {
            let prepared = self
                .editor
                .prepare_operation(&context, &config.operation)
                .map_err(|reason| {
                    if matches!(
                        reason,
                        crate::agent_config::ConfigUnavailableReason::CurrentValueMismatch
                            | crate::agent_config::ConfigUnavailableReason::ChangedIdentity
                    ) {
                        ControllerError::Conflict
                    } else {
                        ControllerError::AutoFixUnavailable(
                            AutoFixUnavailableReason::SafetyCheckFailed,
                        )
                    }
                })?;
            let selector_qualifier =
                physical_selector_qualifier(&self.editor, &context, prepared.physical_identity().1);
            if physical_key(
                store,
                target.agent,
                prepared.physical_identity(),
                selector_qualifier.as_deref(),
            )
            .map_err(|_| ControllerError::Internal)?
                != config.physical_key
                || prepared.scope()
                    != scope_from_name(&target.scope_kind).ok_or(ControllerError::TargetChanged)?
            {
                return Err(ControllerError::TargetChanged);
            }
            PreparedConfigOperation::Generic(prepared)
        };
        for context in config
            .additional_contexts
            .iter()
            .filter(|_| target.agent != AgentKind::OpenCode)
        {
            if !self.prepared_context_matches(
                store,
                target.agent,
                &target.scope_kind,
                config,
                context,
                prepared.creates_file(),
            )? {
                return Err(ControllerError::TargetChanged);
            }
        }
        let prepared_operation_id = random_id().map_err(|_| ControllerError::Internal)?;
        let retained_bytes = prepared.retained_bytes();
        if retained_bytes > PREPARED_CACHE_BYTES {
            return Err(ControllerError::AutoFixUnavailable(
                AutoFixUnavailableReason::SafetyCheckFailed,
            ));
        }
        let setting = match config.operation.setting {
            ConfigSetting::Model => AutoFixSetting::Model,
            ConfigSetting::Reasoning => AutoFixSetting::Reasoning,
            ConfigSetting::Compaction => AutoFixSetting::Compaction,
            ConfigSetting::FastMode => AutoFixSetting::FastMode,
            ConfigSetting::SubagentModel => AutoFixSetting::SubagentModel,
            ConfigSetting::McpServer => AutoFixSetting::McpServer,
            ConfigSetting::BuiltInTool => AutoFixSetting::BuiltInTool,
            ConfigSetting::Skill => AutoFixSetting::Skill,
        };
        let review = AutoFixReview {
            prepared_operation_id: prepared_operation_id.clone(),
            expires_at_epoch: now.saturating_add(ID_TTL.as_secs() as i64),
            agent: target.agent,
            scope: scope_display(&target.scope_kind),
            setting,
            config_file: display_config_file(prepared.physical_path(), &context.home_root),
            selector_label: prepared.selector_label().to_owned(),
            current_value: config.operation.expected_value.display_value(),
            proposed_value: config.operation.proposed_value.display_value(),
            behavior_override_warning: prepared.behavior_override_warning(),
            effect: match setting {
                AutoFixSetting::Model if target.agent == AgentKind::OpenCode => {
                    AutoFixEffect::FutureModelDefault
                }
                AutoFixSetting::Skill if target.agent == AgentKind::OpenCode => {
                    AutoFixEffect::SkillAdvertising
                }
                AutoFixSetting::Model => AutoFixEffect::ModelSelection,
                AutoFixSetting::Reasoning => AutoFixEffect::ReasoningEffort,
                AutoFixSetting::Compaction => AutoFixEffect::SessionCompaction,
                AutoFixSetting::SubagentModel => AutoFixEffect::WorkerModelSelection,
                AutoFixSetting::McpServer => AutoFixEffect::McpAvailability,
                AutoFixSetting::BuiltInTool => AutoFixEffect::ToolAvailability,
                AutoFixSetting::Skill => AutoFixEffect::SkillAvailability,
                AutoFixSetting::FastMode => AutoFixEffect::ServiceTierSelection,
            },
            side_effect: match setting {
                AutoFixSetting::Model if target.agent == AgentKind::OpenCode => {
                    AutoFixSideEffect::ActiveSessionsKeepTheirModel
                }
                AutoFixSetting::Skill if target.agent == AgentKind::OpenCode => {
                    AutoFixSideEffect::ExplicitSkillUseRemainsAvailable
                }
                AutoFixSetting::Model => AutoFixSideEffect::ModelBehaviorMayChange,
                AutoFixSetting::Reasoning => AutoFixSideEffect::ResponsesMayUseLessReasoning,
                AutoFixSetting::Compaction => AutoFixSideEffect::EarlierSessionSummarization,
                AutoFixSetting::SubagentModel => AutoFixSideEffect::WorkerBehaviorMayChange,
                AutoFixSetting::McpServer => AutoFixSideEffect::ServerWillNotBeAvailable,
                AutoFixSetting::BuiltInTool => AutoFixSideEffect::ToolWillNotBeAvailable,
                AutoFixSetting::Skill => AutoFixSideEffect::SkillWillNotBeAvailable,
                AutoFixSetting::FastMode => AutoFixSideEffect::ResponsesMayTakeLonger,
            },
        };
        let (enabled, check_preferences_revision) = store
            .check_preferences_snapshot()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        if check_preferences_revision != initial_check_preferences_revision {
            return Err(ControllerError::TargetChanged);
        }
        if !enabled.contains(&target.finding().detector) {
            return Err(ControllerError::TargetNotFound);
        }
        let mut state = self.state.lock().map_err(|_| ControllerError::Internal)?;
        prune_prepared(&mut state, now);
        while state.prepared.len() >= PREPARED_CACHE_LIMIT
            || prepared_retained_bytes(&state).saturating_add(retained_bytes) > PREPARED_CACHE_BYTES
        {
            if state.prepared.pop_front().is_none() {
                return Err(ControllerError::AutoFixUnavailable(
                    AutoFixUnavailableReason::SafetyCheckFailed,
                ));
            }
        }
        state.prepared.push_back(PreparedAutoFix {
            id: prepared_operation_id,
            target,
            prepared: Some(prepared),
            retained_bytes,
            check_preferences_revision,
            created_at_epoch: now,
            completed: None,
        });
        Ok(review)
    }

    pub fn apply_prepared_burn_check_operation(
        &self,
        store: &Store,
        prepared_operation_id: &str,
    ) -> Result<AutoFixResult, ControllerError> {
        self.apply_prepared_at(store, prepared_operation_id, now_epoch())
    }

    fn apply_prepared_at(
        &self,
        store: &Store,
        prepared_operation_id: &str,
        now: i64,
    ) -> Result<AutoFixResult, ControllerError> {
        let (enabled, check_preferences_revision) = store
            .check_preferences_snapshot()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let (target, prepared, prepared_check_preferences_revision) = {
            let mut state = self.state.lock().map_err(|_| ControllerError::Internal)?;
            let index = state
                .prepared
                .iter()
                .position(|entry| entry.id == prepared_operation_id)
                .ok_or(ControllerError::TargetNotFound)?;
            if now.saturating_sub(state.prepared[index].created_at_epoch) > ID_TTL.as_secs() as i64
            {
                state.prepared.remove(index);
                return Err(ControllerError::TargetExpired);
            }
            let entry = &mut state.prepared[index];
            if let Some(result) = &entry.completed {
                return Ok(result.clone());
            }
            if entry.check_preferences_revision != check_preferences_revision {
                state.prepared.remove(index);
                return Err(ControllerError::TargetChanged);
            }
            if !enabled.contains(&entry.target.finding().detector) {
                state.prepared.remove(index);
                return Err(ControllerError::TargetNotFound);
            }
            let prepared = entry.prepared.take().ok_or(ControllerError::Conflict)?;
            (
                entry.target.clone(),
                prepared,
                entry.check_preferences_revision,
            )
        };
        if let Err(error) = self.revalidate_prepared(store, &target, &prepared) {
            self.remove_prepared(prepared_operation_id);
            return Err(error);
        }
        if !self.check_policy_matches(
            store,
            target.finding().detector,
            prepared_check_preferences_revision,
        )? {
            self.remove_prepared(prepared_operation_id);
            return Err(ControllerError::TargetChanged);
        }
        let (remediation, guards) =
            self.watch_input(&target, RemediationState::Reserved, None, now, None)?;
        let watch = match store
            .create_or_reuse_remediations_for_enabled_check(
                &[(remediation, guards)],
                target.finding().detector,
                prepared_check_preferences_revision,
            )
            .map_err(|_| ControllerError::PersistenceFailed)?
            .and_then(|mut watches| watches.pop())
            .ok_or(ControllerError::TargetChanged)
        {
            Ok(watch) => watch,
            Err(error) => {
                self.remove_prepared(prepared_operation_id);
                return Err(error);
            }
        };
        if watch.state != RemediationState::Reserved {
            self.remove_prepared(prepared_operation_id);
            return Err(ControllerError::AutoFixUnavailable(
                AutoFixUnavailableReason::ActiveWatch,
            ));
        }
        if let Err(error) = self.persist_display_snapshot(
            store,
            &watch,
            &target,
            "action",
            now.saturating_mul(1_000),
        ) {
            let _ = store.cancel_remediation_reservation(&watch.remediation_id);
            self.remove_prepared(prepared_operation_id);
            return Err(error);
        }
        if !store
            .begin_remediation_write(&watch.remediation_id, now)
            .map_err(|_| ControllerError::PersistenceFailed)?
        {
            let _ = store.cancel_remediation_reservation(&watch.remediation_id);
            return Err(ControllerError::PersistenceFailed);
        }
        let result = (|| match apply_prepared_change(&self.editor, &prepared) {
            Ok(()) => {
                let readback_epoch = now_epoch().max(now);
                let boundary_ms = readback_epoch.saturating_mul(1_000);
                let definition = watch_definition(&target);
                let verification_available = watch_verification_available(
                    &definition,
                    &target.scope_kind,
                    target.agent.slug(),
                    target.finding().detector,
                );
                if !store
                    .finalize_remediation_write(
                        &watch.remediation_id,
                        boundary_ms,
                        readback_epoch,
                        verification_available,
                    )
                    .map_err(|_| ControllerError::RecoveryNeeded {
                        watch_id: watch.remediation_id.clone(),
                    })?
                {
                    return Err(ControllerError::RecoveryNeeded {
                        watch_id: watch.remediation_id,
                    });
                }
                Ok(AutoFixResult {
                    watch_id: watch.remediation_id,
                    verification_available,
                })
            }
            Err(error) if error.replacement_may_have_occurred() => {
                let _ = store.mark_remediation_recovery_needed(
                    &watch.remediation_id,
                    "writeOutcomeUnknown",
                    now_epoch(),
                );
                Err(ControllerError::RecoveryNeeded {
                    watch_id: watch.remediation_id,
                })
            }
            Err(error) => {
                // The editor reports these failures only before the atomic replacement.
                let _ = store.cancel_pre_replacement_write(&watch.remediation_id);
                Err(ControllerError::ApplyFailed(error))
            }
        })();
        match &result {
            Ok(completed) => {
                let mut state = self.state.lock().map_err(|_| ControllerError::Internal)?;
                if let Some(entry) = state
                    .prepared
                    .iter_mut()
                    .find(|entry| entry.id == prepared_operation_id)
                {
                    entry.completed = Some(completed.clone());
                    entry.retained_bytes = 0;
                }
            }
            Err(_) => self.remove_prepared(prepared_operation_id),
        }
        result
    }

    pub fn aggregate_wins(&self, store: &Store) -> Result<AggregateWins, ControllerError> {
        let now_ms = now_epoch().saturating_mul(1_000);
        let enabled = store
            .enabled_checks()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let snoozed = store
            .burn_check_snoozes()
            .map_err(|_| ControllerError::PersistenceFailed)?
            .into_iter()
            .filter(|snooze| snooze.until.is_none_or(|until| until > now_ms))
            .map(|snooze| DetectorId::from(snooze.detector))
            .collect::<BTreeSet<_>>();
        let rows = store
            .passed_remediation_contributions(1_000)
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let wins = rows
            .into_iter()
            .filter(|row| {
                enabled
                    .iter()
                    .any(|detector| detector.key() == row.contribution.detector_id)
                    && !snoozed
                        .iter()
                        .any(|detector| detector.key() == row.contribution.detector_id)
            })
            .map(|row| {
                let verified_boundary_ms = row.verified_boundary_ms;
                let row = row.contribution;
                let snapshot: StoredDisplaySnapshot =
                    serde_json::from_str(&row.display_snapshot_json)
                        .map_err(|_| ControllerError::Internal)?;
                let savings: AggregateSavings =
                    serde_json::from_str(&row.facts_json).map_err(|_| ControllerError::Internal)?;
                if snapshot.version != 1 || savings.version != 1 {
                    return Err(ControllerError::Internal);
                }
                let detector = DetectorId::ALL
                    .into_iter()
                    .find(|detector| detector.key() == row.detector_id)
                    .ok_or(ControllerError::Internal)?;
                Ok(AggregateWin {
                    finding_id: snapshot.finding_id,
                    remediation_cycle_id: row.remediation_id,
                    detector,
                    origin: row.origin,
                    display: snapshot.display,
                    savings,
                    verified_boundary_ms,
                    starts_at_ms: row.starts_at_ms,
                    ends_at_ms: row.ends_at_ms,
                })
            })
            .collect::<Result<Vec<_>, ControllerError>>()?;
        Ok(AggregateWins { wins })
    }

    fn resolve_target(
        &self,
        store: &Store,
        finding: CurrentFinding,
        agent: AgentKind,
        home: Option<&Path>,
    ) -> Result<(String, CachedTarget), ControllerError> {
        if agent == AgentKind::OpenCode {
            return self.resolve_opencode_target(store, finding, home, None);
        }
        let project_root = finding
            .workspace_candidate()
            .and_then(|path| trusted_workspace(store, path).ok().flatten());
        let secret = store
            .provider_account_secret()
            .map_err(|_| ControllerError::Internal)?;
        let mut identity = target_identity(&secret, &finding, project_root.as_deref());
        let attributed_physical_key = identity.physical_target_key.clone();
        let mut config = None;
        let operation = reviewed_config_operation(agent, finding.finding.cause());
        if let Some(home) = home
            && (operation.is_some()
                || matches!(
                    finding.finding.cause(),
                    FindingCause::SessionsOverDepth { .. }
                ))
            && automatic_editor_supported(
                agent,
                operation
                    .as_ref()
                    .map_or(ConfigSetting::Compaction, |operation| operation.setting),
                finding.finding.source_format,
                &identity.scope_kind,
                &finding.environment_key,
                current_editor_platform(),
            )
            // Older attribution could bind a global file without checking workspace overrides.
            && project_root.is_some()
        {
            let Some(mut context) = config_context(
                agent,
                home,
                finding.workspace_candidate(),
                project_root.as_deref(),
                &store
                    .granted_dirs()
                    .map_err(|_| ControllerError::Internal)?,
            )
            .filter(|context| {
                workspace_precedence_supported(
                    agent,
                    context.workspace_cwd.as_deref(),
                    context.trusted_workspace_root.as_deref(),
                )
            }) else {
                return Ok((
                    identity.group_key,
                    CachedTarget {
                        findings: vec![finding],
                        resource: None,
                        target_key: identity.target_key,
                        canonical_identity: identity.canonical_identity,
                        workspace_key: identity.workspace_key,
                        agent,
                        scope_kind: identity.scope_kind,
                        scope_key: identity.scope_key,
                        physical_target_key: identity.physical_target_key,
                        config: None,
                    },
                ));
            };
            context.runtime_override_present = runtime_override_present(agent);
            context.source_format = Some(finding.finding.source_format);
            context.managed_configuration_present = managed_configuration_present(agent, home);
            if let Some(operation) = operation.or_else(|| {
                self.editor
                    .effective(&context, ConfigSetting::Compaction)
                    .ok()
                    .and_then(|effective| {
                        compaction_operation(finding.finding.cause(), &effective.value)
                    })
            }) {
                let effective = self.editor.effective_for_value(
                    &context,
                    operation.setting,
                    operation
                        .expected_value
                        .scalar()
                        .or_else(|| operation.expected_value.key()),
                );
                if let Ok(effective) = effective
                    && operation.expected_value.display_value() == effective.value
                {
                    let selector_qualifier = physical_selector_qualifier(
                        &self.editor,
                        &context,
                        effective.physical_identity().1,
                    );
                    let key = physical_key(
                        store,
                        agent,
                        effective.physical_identity(),
                        selector_qualifier.as_deref(),
                    )
                    .map_err(|_| ControllerError::Internal)?;
                    if let Some(attributed_key) = attributed_physical_key.as_ref() {
                        if attributed_key == &key
                            && identity.scope_kind == scope_name(effective.scope)
                        {
                            let display_path = display_config_file(
                                effective.physical_identity().0,
                                &context.home_root,
                            );
                            config = Some(CachedConfig {
                                context: context.clone(),
                                additional_contexts: Vec::new(),
                                operation: operation.clone(),
                                physical_key: key,
                                display_path,
                            });
                        }
                    } else {
                        bind_current_config_identity(
                            &mut identity,
                            &secret,
                            &finding.environment_key,
                            &finding.finding,
                            agent,
                            effective.scope,
                            &key,
                        );
                        let display_path = display_config_file(
                            effective.physical_identity().0,
                            &context.home_root,
                        );
                        config = Some(CachedConfig {
                            context: context.clone(),
                            additional_contexts: Vec::new(),
                            operation: operation.clone(),
                            physical_key: key,
                            display_path,
                        });
                    }
                } else if attributed_physical_key.is_none()
                    && operation.setting == ConfigSetting::BuiltInTool
                    && let Ok(prepared) = self.editor.prepare_operation(&context, &operation)
                    && prepared.creates_file()
                {
                    let key = physical_key(store, agent, prepared.physical_identity(), None)
                        .map_err(|_| ControllerError::Internal)?;
                    bind_current_config_identity(
                        &mut identity,
                        &secret,
                        &finding.environment_key,
                        &finding.finding,
                        agent,
                        ConfigScope::Global,
                        &key,
                    );
                    let display_path = display_config_file(prepared.physical_identity().0, home);
                    config = Some(CachedConfig {
                        context,
                        additional_contexts: Vec::new(),
                        operation,
                        physical_key: key,
                        display_path,
                    });
                }
            }
        }
        Ok((
            identity.group_key,
            CachedTarget {
                findings: vec![finding],
                resource: None,
                target_key: identity.target_key,
                canonical_identity: identity.canonical_identity,
                workspace_key: identity.workspace_key,
                agent,
                scope_kind: identity.scope_kind,
                scope_key: identity.scope_key,
                physical_target_key: identity.physical_target_key,
                config,
            },
        ))
    }

    #[cfg(test)]
    fn resolve_resource_target(
        &self,
        store: &Store,
        resource: &insights_report::UnusedResourceTarget,
        context: BurnCheckTargetContext,
        home: Option<&Path>,
    ) -> Result<CachedTarget, ControllerError> {
        self.resolve_resource_target_with_authority(store, resource, context, home, None)
    }

    #[cfg(test)]
    fn resolve_resource_target_with_authority(
        &self,
        store: &Store,
        resource: &insights_report::UnusedResourceTarget,
        context: BurnCheckTargetContext,
        home: Option<&Path>,
        authority: Option<&crate::agent_config::opencode_config_authority::CurrentConfigAuthority>,
    ) -> Result<CachedTarget, ControllerError> {
        let location =
            opencode_current::resource_authority_eligible(resource, &context.environment_key, home)
                .then(|| opencode_current::resource_location(store, resource))
                .flatten();
        self.resolve_resource_target_at_location(
            store,
            resource,
            context,
            home,
            authority.zip(location.as_deref()),
        )
    }

    fn resolve_resource_target_at_location(
        &self,
        store: &Store,
        resource: &insights_report::UnusedResourceTarget,
        context: BurnCheckTargetContext,
        home: Option<&Path>,
        current: Option<(
            &crate::agent_config::opencode_config_authority::CurrentConfigAuthority,
            &Path,
        )>,
    ) -> Result<CachedTarget, ControllerError> {
        let (authority, location) = current.unzip();
        let source_format = resource.source_format;
        let cause = match resource.kind {
            crate::agent_config::ResourceKind::McpServer => FindingCause::UnusedMcpServer {
                server: resource.canonical_name.clone(),
                tokens: resource.replicated_tokens,
                cost_usd: None,
                pricing_revision: None,
            },
            crate::agent_config::ResourceKind::BuiltInTool => FindingCause::UnusedBuiltInTool {
                tool: resource.canonical_name.clone(),
                tokens: resource.replicated_tokens.map_or(
                    antiburn_local::remediation::BuiltInToolTokens::Unavailable,
                    antiburn_local::remediation::BuiltInToolTokens::Replicated,
                ),
                cost_usd: None,
                pricing_revision: None,
            },
            crate::agent_config::ResourceKind::Skill => FindingCause::UnusedSkill {
                skill: resource.canonical_name.clone(),
                tokens: resource.replicated_tokens,
                cost_usd: None,
                pricing_revision: None,
            },
        };
        let finding = Finding::advisory_resource(resource.agent, source_format, cause)
            .ok_or(ControllerError::Internal)?;
        let secret = store
            .provider_account_secret()
            .map_err(|_| ControllerError::Internal)?;
        let mut identity =
            resource_target_identity(&secret, &context.environment_key, &finding, &resource.scope)
                .ok_or(ControllerError::Internal)?;
        let mut config = None;
        let operation = reviewed_config_operation(resource.agent, finding.cause());
        let project_root = match &resource.scope {
            insights_report::ResourceAssessmentScope::Global => None,
            insights_report::ResourceAssessmentScope::Project(root) => Some(root.as_path()),
        };
        if resource.agent == AgentKind::OpenCode && resource.indexed {
            if let (Some(home), Some(operation), Some(location), Some(authority)) =
                (home, operation.as_ref(), location, authority)
                && automatic_editor_supported(
                    resource.agent,
                    operation.setting,
                    source_format,
                    &identity.scope_kind,
                    &context.environment_key,
                    current_editor_platform(),
                )
            {
                let root = trusted_workspace(store, location).ok().flatten();
                if let Some(root) = root {
                    if identity.workspace_key.is_none() {
                        identity.workspace_key = Some(hashed_parts_with_secret(
                            &secret,
                            b"workspace",
                            &[root.to_string_lossy().as_ref()],
                        ));
                    }
                    let mut config_context =
                        ConfigContext::native_workspace(resource.agent, home, location, root);
                    config_context.source_format = Some(source_format);
                    config = self.resolve_opencode_config(
                        store,
                        &mut identity,
                        opencode_current::OpenCodeConfigResolution {
                            secret: &secret,
                            environment_key: &context.environment_key,
                            finding: &finding,
                            context: config_context,
                            authority,
                            require_scope_match: true,
                        },
                    )?;
                }
            }
        } else if resource.indexed
            && let (Some(home), Some(operation)) = (home, operation)
            && automatic_editor_supported(
                resource.agent,
                operation.setting,
                source_format,
                &identity.scope_kind,
                &context.environment_key,
                current_editor_platform(),
            )
            && workspace_precedence_supported(resource.agent, project_root, project_root)
            && let Some(mut config_context) = config_context(
                resource.agent,
                home,
                project_root,
                project_root,
                &store
                    .granted_dirs()
                    .map_err(|_| ControllerError::Internal)?,
            )
        {
            config_context.runtime_override_present = runtime_override_present(resource.agent);
            config_context.managed_configuration_present =
                managed_configuration_present(resource.agent, home);
            let effective = self.editor.effective_for_value(
                &config_context,
                operation.setting,
                operation
                    .expected_value
                    .scalar()
                    .or_else(|| operation.expected_value.key()),
            );
            if let Ok(effective) = effective
                && effective.value == operation.expected_value.display_value()
                && scope_name(effective.scope) == identity.scope_kind
            {
                let selector_qualifier = physical_selector_qualifier(
                    &self.editor,
                    &config_context,
                    effective.physical_identity().1,
                );
                let key = physical_key(
                    store,
                    resource.agent,
                    effective.physical_identity(),
                    selector_qualifier.as_deref(),
                )
                .map_err(|_| ControllerError::Internal)?;
                bind_current_config_identity(
                    &mut identity,
                    &secret,
                    &context.environment_key,
                    &finding,
                    resource.agent,
                    effective.scope,
                    &key,
                );
                let display_path = display_config_file(effective.physical_identity().0, home);
                config = Some(CachedConfig {
                    context: config_context,
                    additional_contexts: Vec::new(),
                    operation,
                    physical_key: key,
                    display_path,
                });
            }
        }
        Ok(CachedTarget {
            findings: Vec::new(),
            resource: Some(CachedResourceTarget {
                target: resource.clone(),
                context,
                finding,
            }),
            target_key: identity.target_key,
            canonical_identity: identity.canonical_identity,
            workspace_key: identity.workspace_key,
            agent: resource.agent,
            scope_kind: identity.scope_kind,
            scope_key: identity.scope_key,
            physical_target_key: identity.physical_target_key,
            config,
        })
    }

    fn cached_target(
        &self,
        store: &Store,
        id: &str,
        now: i64,
    ) -> Result<CachedTarget, ControllerError> {
        let (enabled, check_preferences_revision) = store
            .check_preferences_snapshot()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let state = self.state.lock().map_err(|_| ControllerError::Internal)?;
        let entry = state
            .targets
            .values()
            .flatten()
            .find(|entry| entry.id == id)
            .ok_or(ControllerError::TargetNotFound)?;
        if now.saturating_sub(entry.created_at_epoch) > ID_TTL.as_secs() as i64 {
            return Err(ControllerError::TargetExpired);
        }
        if entry.check_preferences_revision != check_preferences_revision {
            return Err(ControllerError::TargetChanged);
        }
        if !enabled.contains(&entry.value.finding().detector) {
            return Err(ControllerError::TargetNotFound);
        }
        Ok(entry.value.clone())
    }

    fn check_policy_matches(
        &self,
        store: &Store,
        detector: DetectorId,
        expected_revision: u64,
    ) -> Result<bool, ControllerError> {
        let (enabled, current_revision) = store
            .check_preferences_snapshot()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        Ok(enabled.contains(&detector) && current_revision == expected_revision)
    }

    fn reduce_resource_report(
        &self,
        context: &BurnCheckTargetContext,
    ) -> Result<insights_report::ReducedReport, ControllerError> {
        insights_report::reduce_report_blocking(
            &self.data_dir,
            insights_report::ReportRequest {
                environment_key: context.environment_key.clone(),
                window: context.window,
                computed_at_epoch: context.window.end_epoch,
            },
        )
        .map_err(|_| ControllerError::Internal)
    }

    fn revalidate(&self, target: &CachedTarget) -> Result<(), ControllerError> {
        if let Some(resource) = &target.resource {
            let report = self.reduce_resource_report(&resource.context)?;
            return resource_is_current(&report, resource)
                .then_some(())
                .ok_or(ControllerError::TargetChanged);
        }
        for finding in &target.findings {
            match insights_report::revalidate_current_finding(&self.data_dir, finding) {
                Ok(true) => {}
                Ok(false) => return Err(ControllerError::TargetChanged),
                Err(_) => return Err(ControllerError::Internal),
            }
        }
        Ok(())
    }

    fn revalidate_prepared(
        &self,
        store: &Store,
        target: &CachedTarget,
        prepared: &PreparedConfigOperation,
    ) -> Result<(), ControllerError> {
        self.revalidate(target)?;
        if let PreparedConfigOperation::OpenCode(prepared) = prepared {
            if target.agent != AgentKind::OpenCode {
                return Err(ControllerError::Conflict);
            }
            return self
                .editor
                .revalidate_opencode_operation(prepared)
                .map_err(|_| ControllerError::Conflict);
        }
        let PreparedConfigOperation::Generic(prepared) = prepared else {
            return Err(ControllerError::Conflict);
        };
        let config = target
            .config
            .as_ref()
            .ok_or(ControllerError::TargetChanged)?;
        if prepared.creates_file() {
            let selector_qualifier = physical_selector_qualifier(
                &self.editor,
                &config.context,
                prepared.physical_identity().1,
            );
            let current_key = physical_key(
                store,
                target.agent,
                prepared.physical_identity(),
                selector_qualifier.as_deref(),
            )
            .map_err(|_| ControllerError::Internal)?;
            if prepared.setting() != config.operation.setting
                || prepared.scope()
                    != scope_from_name(&target.scope_kind).ok_or(ControllerError::TargetChanged)?
                || current_key != config.physical_key
            {
                return Err(ControllerError::Conflict);
            }
            for context in std::iter::once(&config.context).chain(&config.additional_contexts) {
                if !self.prepared_context_matches(
                    store,
                    target.agent,
                    &target.scope_kind,
                    config,
                    context,
                    true,
                )? {
                    return Err(ControllerError::Conflict);
                }
            }
            return Ok(());
        }
        for context in std::iter::once(&config.context).chain(&config.additional_contexts) {
            if !self.config_context_matches(store, target, config, context)? {
                return Err(ControllerError::Conflict);
            }
        }
        let effective = self
            .editor
            .effective_for_value(
                &refreshed_config_context(store, &config.context)?,
                config.operation.setting,
                config
                    .operation
                    .expected_value
                    .scalar()
                    .or_else(|| config.operation.expected_value.key()),
            )
            .map_err(|_| ControllerError::Conflict)?;
        let selector_qualifier = physical_selector_qualifier(
            &self.editor,
            &config.context,
            effective.physical_identity().1,
        );
        let current_key = physical_key(
            store,
            target.agent,
            effective.physical_identity(),
            selector_qualifier.as_deref(),
        )
        .map_err(|_| ControllerError::Internal)?;
        if config.operation.expected_value.display_value() != effective.value
            || effective.setting != prepared.setting()
            || effective.scope != prepared.scope()
            || effective.scope
                != scope_from_name(&target.scope_kind).ok_or(ControllerError::TargetChanged)?
            || current_key != config.physical_key
            || physical_key(
                store,
                target.agent,
                prepared.physical_identity(),
                selector_qualifier.as_deref(),
            )
            .map_err(|_| ControllerError::Internal)?
                != config.physical_key
        {
            return Err(ControllerError::Conflict);
        }
        Ok(())
    }

    fn config_context_matches(
        &self,
        store: &Store,
        target: &CachedTarget,
        config: &CachedConfig,
        context: &ConfigContext,
    ) -> Result<bool, ControllerError> {
        let Ok(effective) = self.editor.effective_for_value(
            &refreshed_config_context(store, context)?,
            config.operation.setting,
            config
                .operation
                .expected_value
                .scalar()
                .or_else(|| config.operation.expected_value.key()),
        ) else {
            return Ok(false);
        };
        let selector_qualifier =
            physical_selector_qualifier(&self.editor, context, effective.physical_identity().1);
        let key = physical_key(
            store,
            target.agent,
            effective.physical_identity(),
            selector_qualifier.as_deref(),
        )
        .map_err(|_| ControllerError::Internal)?;
        Ok(
            config.operation.expected_value.display_value() == effective.value
                && scope_name(effective.scope) == target.scope_kind
                && key == config.physical_key,
        )
    }

    fn prepared_context_matches(
        &self,
        store: &Store,
        agent: AgentKind,
        scope_kind: &str,
        config: &CachedConfig,
        context: &ConfigContext,
        creates_file: bool,
    ) -> Result<bool, ControllerError> {
        let Ok(prepared) = self.editor.prepare_operation(
            &refreshed_config_context(store, context)?,
            &config.operation,
        ) else {
            return Ok(false);
        };
        let selector_qualifier =
            physical_selector_qualifier(&self.editor, context, prepared.physical_identity().1);
        let key = physical_key(
            store,
            agent,
            prepared.physical_identity(),
            selector_qualifier.as_deref(),
        )
        .map_err(|_| ControllerError::Internal)?;
        Ok(prepared.creates_file() == creates_file
            && prepared.setting() == config.operation.setting
            && scope_name(prepared.scope()) == scope_kind
            && key == config.physical_key)
    }

    fn persist_display_snapshot(
        &self,
        store: &Store,
        watch: &RemediationRecord,
        target: &CachedTarget,
        origin: &str,
        fallback_boundary_ms: i64,
    ) -> Result<(), ControllerError> {
        let current = store
            .remediation(&watch.remediation_id)
            .map_err(|_| ControllerError::PersistenceFailed)?
            .ok_or(ControllerError::PersistenceFailed)?;
        validate_envelope_version(&current.result_json, "remediation result")
            .map_err(|_| ControllerError::Internal)?;
        let reservation: serde_json::Value =
            serde_json::from_str(&current.result_json).map_err(|_| ControllerError::Internal)?;
        let boundary = current
            .effective_boundary_ms
            .or_else(|| {
                reservation
                    .get("priorBoundaryMs")
                    .and_then(serde_json::Value::as_i64)
            })
            .unwrap_or(fallback_boundary_ms);
        let snapshot = StoredDisplaySnapshot {
            version: 1,
            finding_id: stable_finding_id(target),
            display: burn_check_display_facts(target, None),
        };
        let existing = store
            .remediation_display_snapshot(&current.remediation_id)
            .map_err(|_| ControllerError::PersistenceFailed)?;
        let saved = RemediationDisplaySnapshot {
            remediation_id: current.remediation_id,
            origin: existing
                .as_ref()
                .map(|snapshot| snapshot.origin.clone())
                .or_else(|| {
                    reservation
                        .get("priorOrigin")
                        .and_then(serde_json::Value::as_str)
                        .map(str::to_owned)
                })
                .unwrap_or_else(|| origin.to_owned()),
            display_snapshot_json: reservation
                .get("priorDisplaySnapshot")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
                .unwrap_or(
                    serde_json::to_string(&snapshot).map_err(|_| ControllerError::Internal)?,
                ),
            effective_boundary_ms: boundary,
            verified_boundary_ms: existing
                .as_ref()
                .and_then(|snapshot| snapshot.verified_boundary_ms)
                .or_else(|| {
                    reservation
                        .get("priorVerifiedBoundaryMs")
                        .and_then(serde_json::Value::as_i64)
                }),
            recurred_boundary_ms: existing
                .as_ref()
                .and_then(|snapshot| snapshot.recurred_boundary_ms)
                .or_else(|| {
                    reservation
                        .get("priorRecurredBoundaryMs")
                        .and_then(serde_json::Value::as_i64)
                }),
        };
        if !store
            .upsert_remediation_display_snapshot(&saved)
            .map_err(|_| ControllerError::PersistenceFailed)?
        {
            return Err(ControllerError::PersistenceFailed);
        }
        Ok(())
    }

    fn remove_prepared(&self, id: &str) {
        if let Ok(mut state) = self.state.lock() {
            state.prepared.retain(|entry| entry.id != id);
        }
    }

    #[cfg(all(test, not(windows)))]
    fn start_watch(
        &self,
        store: &Store,
        target: &CachedTarget,
        state: RemediationState,
        boundary_ms: Option<i64>,
        now: i64,
        prompt_group_id: Option<&str>,
    ) -> Result<RemediationRecord, ControllerError> {
        let (enabled, check_preferences_revision) = store
            .check_preferences_snapshot()
            .map_err(|_| ControllerError::PersistenceFailed)?;
        if !enabled.contains(&target.finding().detector) {
            return Err(ControllerError::TargetNotFound);
        }
        let (remediation, guards) =
            self.watch_input(target, state, boundary_ms, now, prompt_group_id)?;
        store
            .create_or_reuse_remediations_for_enabled_check(
                &[(remediation, guards)],
                target.finding().detector,
                check_preferences_revision,
            )
            .map_err(|_| ControllerError::PersistenceFailed)?
            .and_then(|mut watches| watches.pop())
            .ok_or(ControllerError::TargetChanged)
    }

    fn watch_input(
        &self,
        target: &CachedTarget,
        state: RemediationState,
        boundary_ms: Option<i64>,
        now: i64,
        prompt_group_id: Option<&str>,
    ) -> Result<(Remediation, Vec<RemediationEvidenceGuard>), ControllerError> {
        let definition = watch_definition(target);
        let result = if state == RemediationState::Reserved {
            json!({"version": 1, "verification": {"status": "reserved"}, "savings": {"status": "pending"}})
        } else if !watch_verification_available(
            &definition,
            &target.scope_kind,
            target.agent.slug(),
            target.finding().detector,
        ) {
            json!({"version": 1, "verification": {"status": "verificationUnavailable"}, "savings": {"status": "unavailable"}})
        } else if definition.old_model.is_none() {
            json!({"version": 1, "verification": {"status": "watching", "methodRevision": VERIFICATION_METHOD_REVISION}, "savings": {"status": "unavailable"}})
        } else if definition.physical_target_key.is_some() {
            json!({"version": 1, "verification": {"status": "watching", "methodRevision": VERIFICATION_METHOD_REVISION}, "savings": {"status": "pending", "methodRevision": SAVINGS_METHOD_REVISION}})
        } else {
            json!({"version": 1, "verification": {"status": "verificationUnavailable"}, "savings": {"status": "unavailable"}})
        };
        let remediation = Remediation {
            remediation_id: random_id().map_err(|_| ControllerError::Internal)?,
            target_key: target.target_key.clone(),
            environment_key: target.environment_key().to_owned(),
            agent: target.agent.slug().into(),
            scope_kind: target.scope_kind.clone(),
            scope_key: target.scope_key.clone(),
            state,
            origin: "action".into(),
            prompt_group_id: prompt_group_id.map(str::to_owned),
            definition_json: serde_json::to_string(&definition)
                .map_err(|_| ControllerError::Internal)?,
            result_json: result.to_string(),
            created_at_epoch: now,
            effective_boundary_ms: boundary_ms,
        };
        let guards = target
            .findings
            .iter()
            .map(evidence_guard)
            .collect::<Vec<_>>();
        Ok((remediation, guards))
    }
}

fn resolve_category_lifecycle(
    finding: u64,
    clean: u64,
    awaiting_evidence: bool,
) -> Option<ChecksCategoryLifecyclePayload> {
    if awaiting_evidence {
        Some(ChecksCategoryLifecyclePayload::AwaitingVerification)
    } else if clean > 0 {
        Some(ChecksCategoryLifecyclePayload::Passing)
    } else if finding > 0 {
        Some(ChecksCategoryLifecyclePayload::Failing)
    } else {
        None
    }
}

fn auto_fix_blocked_by_watch(watch: &WatchStatus) -> bool {
    watch.origin == RemediationOrigin::Action
        && !matches!(watch.lifecycle, RemediationState::Recurred)
}

fn display_config_file(path: &Path, home: &Path) -> String {
    path.strip_prefix(home)
        .map(|relative| format!("~/{}", relative.display()))
        .unwrap_or_else(|_| path.display().to_string())
}

const fn remediation_policy_is_current(definition: &WatchDefinition) -> bool {
    definition.version == 1
        && matches!(definition.remediation_policy_revision, Some(value) if value == REMEDIATION_POLICY_REVISION)
        && definition.verification_method_revision == VERIFICATION_METHOD_REVISION
        && definition.savings_method_revision == SAVINGS_METHOD_REVISION
}

fn watch_verification_available(
    definition: &WatchDefinition,
    scope_kind: &str,
    agent: &str,
    detector: DetectorId,
) -> bool {
    if !matches!(scope_kind, "global" | "project")
        || definition.detector != detector.key()
        || !verification_source_matches_agent(agent, definition.source_format.value())
        || !desktop_watch_verification_supported(detector, definition.source_format.value())
    {
        return false;
    }
    match detector {
        DetectorId::OldModelUsage => {
            definition.resource.is_none()
                && definition.old_model.is_some()
                && definition.replacement.is_some()
                && definition.physical_target_key.is_some()
                && definition.config_setting.as_deref() == Some("model")
                && !crate::agents::kind_from_slug(agent)
                    .and_then(vendor_policy)
                    .is_some_and(|policy| {
                        policy.model_watch_evidence(definition.source_format.value())
                            == vendors::ModelWatchEvidence::ConfigAttribution
                    })
        }
        DetectorId::ModelOverthinking | DetectorId::OveruseOfFastMode => {
            definition.resource.is_none()
                && definition.target_model.is_some()
                && definition.target_control.is_some()
        }
        DetectorId::UnusedMcpServers
        | DetectorId::UnusedBuiltInTools
        | DetectorId::UnusedSkills => false,
        DetectorId::OverpoweredSubagents => false,
        _ => false,
    }
}

fn desktop_watch_verification_supported(detector: DetectorId, source: SourceFormat) -> bool {
    !matches!(
        detector,
        DetectorId::UnusedMcpServers | DetectorId::UnusedBuiltInTools | DetectorId::UnusedSkills
    ) && verification_evidence_supported(detector, source)
}

fn verification_source_matches_agent(agent: &str, source_format: SourceFormat) -> bool {
    matches!(
        (agent, source_format),
        ("claude-code", SourceFormat::ClaudeJsonl)
            | ("codex", SourceFormat::CodexRolloutJsonl)
            | (
                "opencode",
                SourceFormat::OpenCodeJsonl
                    | SourceFormat::OpenCodeSqliteV1
                    | SourceFormat::OpenCodeSqliteV2
            )
            | ("pi", SourceFormat::PiV3Jsonl)
            | ("omp", SourceFormat::OmpV3Jsonl)
    )
}

fn bind_current_config_identity(
    identity: &mut TargetIdentity,
    secret: &[u8; 32],
    environment_key: &str,
    finding: &Finding,
    agent: AgentKind,
    scope: ConfigScope,
    physical_key: &str,
) {
    identity.scope_kind = scope_name(scope).to_owned();
    identity.scope_key = if scope == ConfigScope::Global {
        physical_key.to_owned()
    } else {
        identity
            .workspace_key
            .clone()
            .unwrap_or_else(|| physical_key.to_owned())
    };
    identity.canonical_identity = finding.canonical_identity(&identity.scope_key);
    identity.physical_target_key = Some(physical_key.to_owned());
    identity.group_key = hashed_parts_with_secret(
        secret,
        TARGET_DOMAIN,
        &[
            environment_key,
            agent.slug(),
            &identity.scope_kind,
            &identity.scope_key,
            physical_key,
            &identity.canonical_identity,
        ],
    );
    identity.target_key = hashed_parts_with_secret(
        secret,
        TARGET_DOMAIN,
        &[
            environment_key,
            agent.slug(),
            physical_key,
            &identity.canonical_identity,
        ],
    );
}

fn prune_prepared(state: &mut ControllerState, now: i64) {
    state
        .prepared
        .retain(|entry| now.saturating_sub(entry.created_at_epoch) <= ID_TTL.as_secs() as i64);
}

fn prepared_retained_bytes(state: &ControllerState) -> usize {
    state
        .prepared
        .iter()
        .map(|entry| entry.retained_bytes)
        .fold(0, usize::saturating_add)
}

fn random_id() -> Result<String> {
    let mut bytes = [0_u8; 24];
    getrandom::fill(&mut bytes).context("random id generation failed")?;
    Ok(hex(&bytes))
}

fn now_epoch() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|value| value.as_secs() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests;
