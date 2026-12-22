use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use antiburn_local::analysis::{
    ANALYZER_REVISION, EVIDENCE_SCHEMA_REVISION, InitialContextBreakdown, METRICS_SCHEMA_REVISION,
    PARSER_REVISION, SessionEvidence, SourceFormat,
};
use antiburn_local::insights::{
    CoverageBucket, CoverageCounts, DetectorId, DetectorSelection, EfficiencyReport,
    EfficiencyReportAccumulator, ReportCatalogs, ReportContext, ReportWindow,
};
use antiburn_local::model::AgentKind;
use antiburn_local::paths::protected;
use antiburn_local::pricing::ModelTokens;
use antiburn_local::remediation::{Finding, FindingAssessment, ModelVerificationObservation};
use anyhow::{Context, Result, ensure};
use rusqlite::{OptionalExtension, named_params, params};

use crate::agent_config::opencode_config_authority::ConfigReadAdmission;
use crate::remediation::WatchDefinition;
use crate::store::{
    RemediationRecord, ignored_repository_paths_in, open_read_only, read_granted_dirs_in,
    read_repository_policy_generation,
};
#[cfg(test)]
use antiburn_local::remediation::SAVINGS_METHOD_REVISION;

mod findings;
#[path = "installed_checks_report.rs"]
pub(crate) mod installed_checks;
mod queries;
mod resources;
mod token_burn;
mod verification;

#[cfg(test)]
use antiburn_local::analysis::SourceOrigin;
#[cfg(test)]
use antiburn_local::insights::TokenBurnSourceEvidence;
use queries::*;
#[cfg(test)]
use token_burn::avoidable_overdepth_tokens;
#[cfg(test)]
use token_burn::source_token_evidence;
use token_burn::{
    TokenBurnProbes, TokenBurnReportContext, TokenBurnSessionKey, token_burn_evidence,
};

#[cfg(test)]
pub(crate) use resources::ResourceSupportingSession;
pub(crate) use resources::{ResourceAssessment, ResourceAssessmentScope, UnusedResourceTarget};

#[cfg(test)]
pub(crate) use findings::reduce_report_blocking_with_home;
pub(crate) use findings::reduce_report_with_selection;
#[cfg(test)]
pub use findings::{ReportCancelled, reduce_report};
pub(crate) use findings::{ensure_not_cancelled, publication_findings_in};
#[cfg(test)]
use findings::{
    fair_bounded_selection, list_current_findings_on_snapshot,
    revalidate_current_finding_on_snapshot,
};
pub use findings::{is_cancelled, reduce_report_blocking};
pub use findings::{list_current_findings, revalidate_current_finding};
pub(crate) use verification::{
    CurrentDetectorAssessment, RemediationAssessments, has_current_evidence_after,
    old_model_remediation_evidence, remediation_assessments,
};
#[cfg(test)]
use verification::{checked_add_tokens, model_attribution_matches};

const REPORT_BUSY_TIMEOUT: Duration = Duration::from_secs(5);
const CURRENT_FINDING_SESSION_SCAN_BUDGET: usize = 512;
const CURRENT_FINDING_LIMIT: usize = 512;
const MAX_RESOURCE_REPOSITORIES: usize = 256;
const MAX_RESOURCE_INVENTORY_CONTEXTS: usize = 256;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReportRequest {
    pub environment_key: String,
    pub window: ReportWindow,
    pub computed_at_epoch: i64,
}

#[derive(Debug, Clone, PartialEq)]
pub struct ReducedReport {
    pub report: EfficiencyReport,
    pub evidence_settled: bool,
    pub pending_evidence: u64,
    /// The subset of `pending_evidence` that waits for a retry backoff.
    /// The worker cannot claim these rows before their next attempt time.
    pub deferred_evidence: u64,
    pub(crate) resources: ResourceAssessment,
    pub enabled_detectors: DetectorSelection,
}

/// Selects one detector's current findings in a bounded report window.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CurrentFindingsRequest {
    pub environment_key: String,
    pub window: ReportWindow,
    pub detector: DetectorId,
}

/// One trusted finding and the exact projection version that produced it.
#[derive(Clone, PartialEq)]
pub struct CurrentFinding {
    pub finding: Finding,
    pub environment_key: String,
    pub agent: String,
    pub session_id: String,
    pub source_generation: i64,
    pub incarnation: u64,
    pub published_fence: i64,
    pub source_fingerprint: Option<String>,
    pub processed_fingerprint: Option<String>,
    pub parser_revision: i64,
    pub analyzer_revision: i64,
    pub evidence_schema_revision: i64,
    pub metrics_schema_revision: i64,
    pub catalog_revision: i64,
    pub started_at_epoch: i64,
    pub(crate) observed_at_ms: i64,
    workspace_candidate: Option<PathBuf>,
    pub(crate) effective_model_target_hash: Option<String>,
    pub(crate) effective_model_scope: Option<String>,
    pub(crate) effective_model: Option<String>,
    pub(crate) effective_reasoning_target_hash: Option<String>,
    pub(crate) effective_reasoning_scope: Option<String>,
    pub(crate) effective_reasoning: Option<String>,
}

impl CurrentFinding {
    /// Returns the private path candidate for trusted configuration inspection.
    pub(crate) fn workspace_candidate(&self) -> Option<&Path> {
        self.workspace_candidate.as_deref()
    }
}

/// One bounded set of current findings in newest-session order.
#[derive(Clone, PartialEq)]
pub struct CurrentFindingsPage {
    pub findings: Vec<CurrentFinding>,
    pub truncated: bool,
}

#[cfg(test)]
fn reduce_on_snapshot(
    data_dir: &Path,
    request: ReportRequest,
    after_denominator: &mut dyn FnMut(),
    cancel: &AtomicBool,
) -> Result<EfficiencyReport> {
    Ok(reduce_with_state_on_snapshot(
        data_dir,
        request,
        after_denominator,
        cancel,
        &mut || {},
        None,
    )?
    .report)
}

fn reduce_with_state_on_snapshot(
    data_dir: &Path,
    request: ReportRequest,
    after_denominator: &mut dyn FnMut(),
    cancel: &AtomicBool,
    turn_probe: &mut dyn FnMut(),
    resource_home: Option<&Path>,
) -> Result<ReducedReport> {
    reduce_with_selection_on_snapshot(
        data_dir,
        request,
        ReportRead {
            after_denominator,
            cache: None,
        },
        cancel,
        turn_probe,
        resource_home,
        DetectorSelection::all(),
    )
}

/// SQLite data versions only compare on the same connection. Move the reader
/// with its results and release its snapshot before checking configuration.
#[derive(Default, Clone)]
pub(crate) struct ReportCache(Arc<Mutex<Option<CachedReader>>>);

struct CachedReader {
    connection: rusqlite::Connection,
    data_dir: PathBuf,
    version: (i64, u64),
    turns: token_burn::TurnReductions,
}

struct ReportRead<'a> {
    after_denominator: &'a mut dyn FnMut(),
    cache: Option<&'a ReportCache>,
}

fn reduce_with_selection_on_snapshot(
    data_dir: &Path,
    request: ReportRequest,
    read: ReportRead<'_>,
    cancel: &AtomicBool,
    turn_probe: &mut dyn FnMut(),
    resource_home: Option<&Path>,
    enabled_detectors: DetectorSelection,
) -> Result<ReducedReport> {
    ensure_not_cancelled(cancel)?;
    let started = std::time::Instant::now();
    let cached = read
        .cache
        .and_then(|cache| cache.0.lock().ok()?.take())
        .filter(|cached| cached.data_dir == data_dir);
    let (connection, previous) = match cached {
        Some(reader) => (reader.connection, Some((reader.version, reader.turns))),
        None => (open_read_only(data_dir, REPORT_BUSY_TIMEOUT)?, None),
    };
    let transaction = connection.unchecked_transaction()?;
    let mut coverage = CoverageCounts::default();
    let mut pending_evidence = 0_u64;
    let mut deferred_evidence = 0_u64;
    let denominator_sql = DENOMINATOR_SQL;
    {
        let mut statement = transaction.prepare(denominator_sql)?;
        let mut rows = statement.query(named_params![
            ":environment_key": request.environment_key,
            ":window_start": request.window.start_epoch,
            ":window_end": request.window.end_epoch,
            ":parser_revision": PARSER_REVISION,
            ":analyzer_revision": ANALYZER_REVISION,
            ":evidence_schema_revision": EVIDENCE_SCHEMA_REVISION,
            "?7": request.computed_at_epoch,
        ])?;
        while let Some(row) = rows.next()? {
            let bucket = coverage_bucket(row.get::<_, String>(0)?.as_str())?;
            let count = u64::try_from(row.get::<_, i64>(1)?)?;
            let awaiting_provider_support = u64::try_from(row.get::<_, i64>(2)?)?;
            coverage.observe(bucket, count);
            coverage.awaiting_provider_support += awaiting_provider_support;
            pending_evidence += u64::try_from(row.get::<_, i64>(3)?)?;
            deferred_evidence += u64::try_from(row.get::<_, i64>(4)?)?;
        }
    }
    ensure!(
        coverage.is_consistent(),
        "report coverage does not partition"
    );

    let version = (
        transaction.query_row("PRAGMA data_version", [], |row| row.get::<_, i64>(0))?,
        antiburn_local::analysis::pricing_generation(),
    );
    let mut reductions = previous
        .filter(|(last, _)| *last == version)
        .map(|(_, turns)| turns)
        .unwrap_or_default();
    reductions.hits = 0;
    (read.after_denominator)();
    ensure_not_cancelled(cancel)?;

    let mut accumulator = EfficiencyReportAccumulator::with_catalogs_and_selection(
        ReportCatalogs::default(),
        enabled_detectors.clone(),
    );
    let resource_detectors = [
        DetectorId::UnusedMcpServers,
        DetectorId::UnusedBuiltInTools,
        DetectorId::UnusedSkills,
    ];
    let assess_resources = resource_detectors
        .iter()
        .any(|&id| enabled_detectors.contains(id));
    let resource_home = resource_home.filter(|_| assess_resources);
    let mut resource_builder = resources::ResourceAssessmentBuilder::default();
    if coverage.discovered != coverage.ready {
        resource_builder.mark_window_incomplete();
    }
    let policy_generation = read_repository_policy_generation(&transaction)?;
    let granted_dirs = read_granted_dirs_in(&transaction)?;
    let ignored_paths = ignored_repository_paths_in(&transaction)?;
    let repository_roots = if assess_resources {
        trusted_repository_roots(
            &transaction,
            resource_home,
            &granted_dirs,
            &mut resource_builder,
        )?
    } else {
        Vec::new()
    };
    let mut admission_connection = None;
    let mut canonical_cwds = BTreeMap::new();
    let mut project_root_for_cwd = |cwd: &str| {
        let path = Path::new(cwd);
        if repository_roots.is_empty()
            || crate::repositories::project_path_is_ignored(&ignored_paths, cwd)
            || !protected::project_access_decision_in(resource_home, path, &granted_dirs)
                .is_allowed()
        {
            return None;
        }
        if let Some(root) = trusted_repository_for_cwd(path, &repository_roots) {
            return Some(root);
        }
        if let Some(root) = canonical_cwds.get(cwd) {
            return *root;
        }
        if canonical_cwds.len() >= MAX_RESOURCE_INVENTORY_CONTEXTS {
            return None;
        }
        let connection = admission_connection
            .get_or_insert_with(|| open_read_only(data_dir, REPORT_BUSY_TIMEOUT).ok());
        let current = || {
            connection.as_ref().is_some_and(|connection| {
                read_repository_policy_generation(connection)
                    .is_ok_and(|generation| generation == policy_generation)
            })
        };
        let root = canonical_resource_cwd(path, resource_home, &granted_dirs, current)
            .filter(|canonical| {
                !crate::repositories::project_path_is_ignored(
                    &ignored_paths,
                    &canonical.to_string_lossy(),
                )
            })
            .and_then(|canonical| trusted_repository_for_cwd(&canonical, &repository_roots));
        canonical_cwds.insert(cwd.to_owned(), root);
        root
    };
    let mut inventory_contexts = BTreeMap::new();
    let mut inventory_sources = BTreeMap::new();
    let depth_cap = u128::from(accumulator.catalogs().depth_cap_tokens);
    let cohort_sql = COHORT_SQL;
    {
        let mut statement = transaction.prepare(cohort_sql)?;
        let mut rows = statement.query(named_params![
            ":environment_key": request.environment_key,
            ":window_start": request.window.start_epoch,
            ":window_end": request.window.end_epoch,
            ":parser_revision": PARSER_REVISION,
            ":analyzer_revision": ANALYZER_REVISION,
            ":evidence_schema_revision": EVIDENCE_SCHEMA_REVISION,
            ":metrics_schema_revision": METRICS_SCHEMA_REVISION,
        ])?;
        let mut resource_session_index = 0_usize;
        while let Some(row) = rows.next()? {
            ensure_not_cancelled(cancel)?;
            let evidence_json: String = row.get(0)?;
            let evidence: SessionEvidence = serde_json::from_str(&evidence_json)
                .context("stored session evidence is invalid")?;
            let agent: String = row.get(1)?;
            let session_id: String = row.get(2)?;
            let published_fence: i64 = row.get(3)?;
            let initial_context_json: Option<String> = row.get(4)?;
            let cwd: Option<String> = row.get(5)?;
            let agent_kind = crate::agents::kind_from_slug(&agent).filter(|agent| {
                assess_resources && resources::resource_assessment_agents().contains(agent)
            });
            let project_root = agent_kind
                .and(cwd.as_deref())
                .and_then(&mut project_root_for_cwd);
            let initial_context = initial_context_json
                .as_deref()
                .map(serde_json::from_str::<InitialContextBreakdown>)
                .transpose()
                .context("stored initial context is invalid")?;
            let token_burn_context = TokenBurnReportContext {
                catalogs: accumulator.catalogs(),
                depth_cap,
            };
            let mut resource_turn_probe = |context_tokens| {
                if let Some(agent_kind) = agent_kind {
                    resource_builder.observe_turn_for_source(
                        agent_kind,
                        evidence.capabilities.source_format,
                        project_root,
                        resource_session_index,
                        context_tokens,
                    );
                }
            };
            let mut probes = TokenBurnProbes {
                turn: turn_probe,
                resource_turn: &mut resource_turn_probe,
            };
            let key = TokenBurnSessionKey {
                environment_key: &request.environment_key,
                agent: &agent,
                session_id: &session_id,
                published_fence,
                cwd: cwd.as_deref(),
            };
            let scan = |key: TokenBurnSessionKey<'_>, probes: &mut TokenBurnProbes<'_>| {
                token_burn_evidence(
                    &transaction,
                    key,
                    initial_context.as_ref(),
                    &evidence,
                    &token_burn_context,
                    cancel,
                    probes,
                )
            };
            let token_evidence = if read.cache.is_some() {
                reductions.reduce(key, &mut probes, cancel, scan)?
            } else {
                scan(key, &mut probes)?
            };
            if let Some(agent_kind) = agent_kind {
                if project_root.is_none() {
                    resource_builder.mark_scan_failed(agent_kind);
                }
                resource_builder.observe_session(
                    &request.environment_key,
                    agent_kind,
                    &session_id,
                    project_root,
                    &evidence,
                    initial_context.as_ref(),
                );
                resource_builder.observe_resource_estimates_for_source(
                    agent_kind,
                    evidence.capabilities.source_format,
                    project_root,
                    resource_session_index,
                    &token_evidence,
                );
                let source_format = resources::canonical_source_format(
                    agent_kind,
                    evidence.capabilities.source_format,
                );
                let source_key = resources::source_key(source_format);
                inventory_sources.insert((agent_kind, source_key), source_format);
                if let (Some(cwd), Some(root)) = (cwd.as_deref(), project_root) {
                    let context = (agent_kind, source_key, PathBuf::from(cwd), root.to_owned());
                    if inventory_contexts.contains_key(&context)
                        || inventory_contexts.len() < MAX_RESOURCE_INVENTORY_CONTEXTS
                    {
                        inventory_contexts.insert(context, source_format);
                    } else {
                        resource_builder.mark_scan_failed(agent_kind);
                    }
                }
            }
            accumulator.observe_session_with_token_burn(evidence, token_evidence);
            resource_session_index = resource_session_index.saturating_add(1);
        }
    }

    // Keep detector-ineligible sessions outside the historical report cohort.
    // Their direct positive uses can prevent a false current-inventory target.
    if assess_resources {
        let mut statement = transaction.prepare(RESOURCE_USE_SQL)?;
        let mut rows = statement.query(named_params![
            ":environment_key": request.environment_key,
            ":window_start": request.window.start_epoch,
            ":window_end": request.window.end_epoch,
            ":parser_revision": PARSER_REVISION,
            ":analyzer_revision": ANALYZER_REVISION,
            ":evidence_schema_revision": EVIDENCE_SCHEMA_REVISION,
            ":metrics_schema_revision": METRICS_SCHEMA_REVISION,
        ])?;
        while let Some(row) = rows.next()? {
            ensure_not_cancelled(cancel)?;
            let evidence: SessionEvidence = serde_json::from_str(&row.get::<_, String>(0)?)
                .context("stored resource-use evidence is invalid")?;
            let agent: String = row.get(1)?;
            let Some(agent_kind) = crate::agents::kind_from_slug(&agent)
                .filter(|agent| resources::resource_assessment_agents().contains(agent))
            else {
                continue;
            };
            let session_id: String = row.get(2)?;
            let initial_context = row
                .get::<_, Option<String>>(3)?
                .as_deref()
                .map(serde_json::from_str::<InitialContextBreakdown>)
                .transpose()
                .context("stored initial context is invalid")?;
            let cwd: Option<String> = row.get(4)?;
            let project_root = cwd.as_deref().and_then(&mut project_root_for_cwd);
            if project_root.is_none() {
                resource_builder.mark_scan_failed(agent_kind);
            }
            resource_builder.observe_positive_uses(
                &request.environment_key,
                agent_kind,
                &session_id,
                project_root,
                &evidence,
                initial_context.as_ref(),
            );
        }
    }

    ensure_not_cancelled(cancel)?;
    let report = accumulator.finish(ReportContext {
        environment_key: request.environment_key.clone(),
        window: request.window,
        computed_at_epoch: request.computed_at_epoch,
        parser_revision: PARSER_REVISION,
        analyzer_revision: ANALYZER_REVISION,
        evidence_schema_revision: EVIDENCE_SCHEMA_REVISION,
        coverage,
    });
    turn_probe();
    ensure_not_cancelled(cancel)?;
    ensure!(
        report.context.coverage.actively_growing <= report.context.coverage.ready,
        "actively growing coverage exceeds ready coverage"
    );
    ensure_not_cancelled(cancel)?;
    drop(transaction);
    ::tracing::debug!(
        event = "report_snapshot",
        elapsed_us = started.elapsed().as_micros(),
        reused_sessions = reductions.hits
    );
    let connection = if let Some(cache) = read.cache {
        let reader = CachedReader {
            connection,
            data_dir: data_dir.to_owned(),
            version,
            turns: reductions,
        };
        if let Ok(mut slot) = cache.0.lock() {
            *slot = Some(reader);
        }
        None
    } else {
        Some(connection)
    };
    if let Some(home) = resource_home {
        let connection = match connection {
            Some(connection) => connection,
            None => open_read_only(data_dir, REPORT_BUSY_TIMEOUT)?,
        };
        let connection = Arc::new(Mutex::new(connection));
        let policy_current = move || {
            connection.lock().is_ok_and(|connection| {
                read_repository_policy_generation(&connection)
                    .is_ok_and(|generation| generation == policy_generation)
            })
        };
        let current = policy_current.clone();
        let scan_home = home.to_owned();
        let scan_granted = granted_dirs.clone();
        let admission = ConfigReadAdmission::new(move |path| {
            current()
                && !crate::repositories::project_path_is_ignored(
                    &ignored_paths,
                    &path.to_string_lossy(),
                )
                && protected::project_path_access_in(Some(&scan_home), path, &scan_granted)
                    .is_allowed()
        });
        let inventory_started = std::time::Instant::now();
        scan_resource_inventories(
            &mut resource_builder,
            home,
            &granted_dirs,
            inventory_sources,
            inventory_contexts,
            || !cancel.load(Ordering::Acquire) && policy_current(),
            &admission,
        );
        ::tracing::debug!(
            event = "report_inventory",
            elapsed_us = inventory_started.elapsed().as_micros()
        );
        if !policy_current() {
            resource_builder = resources::ResourceAssessmentBuilder::default();
            resource_builder.mark_window_incomplete();
            for agent in resources::resource_assessment_agents() {
                resource_builder.mark_scan_failed(agent);
            }
        }
    } else {
        for agent in resources::resource_assessment_agents() {
            resource_builder.mark_scan_failed(agent);
        }
    }
    ensure_not_cancelled(cancel)?;
    let resources = resource_builder.finish_with_selection(&report, &enabled_detectors);
    debug_assert!(resource_detectors.into_iter().all(|detector| {
        !enabled_detectors.contains(detector) || resources.detector(detector).is_some()
    }));
    Ok(ReducedReport {
        report,
        evidence_settled: pending_evidence == 0,
        pending_evidence,
        deferred_evidence,
        resources,
        enabled_detectors,
    })
}

fn trusted_repository_roots(
    connection: &rusqlite::Connection,
    home: Option<&Path>,
    granted: &HashSet<String>,
    resource_builder: &mut resources::ResourceAssessmentBuilder,
) -> Result<Vec<PathBuf>> {
    let mut statement = connection.prepare(
        "SELECT repo_root FROM repository
          WHERE enabled = 1 AND status = 'accessible' AND repo_root IS NOT NULL
          ORDER BY repo_root
          LIMIT ?1",
    )?;
    let mut roots = Vec::new();
    let rows = statement.query_map([MAX_RESOURCE_REPOSITORIES as i64 + 1], |row| {
        row.get::<_, String>(0)
    })?;
    for row in rows {
        let Ok(root) = row else {
            resource_builder.mark_window_incomplete();
            continue;
        };
        let root = PathBuf::from(root);
        if protected::project_access_decision_in(home, &root, granted).is_allowed() {
            roots.push(root);
        } else {
            resource_builder.mark_window_incomplete();
        }
    }
    if roots.len() > MAX_RESOURCE_REPOSITORIES {
        resource_builder.mark_window_incomplete();
    }
    Ok(roots.into_iter().take(MAX_RESOURCE_REPOSITORIES).collect())
}

fn trusted_repository_for_cwd<'a>(cwd: &Path, roots: &'a [PathBuf]) -> Option<&'a Path> {
    #[cfg(windows)]
    let cwd = antiburn_local::repositories::repo_root_identity(cwd);
    roots
        .iter()
        .filter(|root| {
            #[cfg(windows)]
            {
                let root = antiburn_local::repositories::repo_root_identity(root);
                cwd == root
                    || cwd
                        .strip_prefix(&root)
                        .is_some_and(|suffix| suffix.starts_with('/'))
            }
            #[cfg(not(windows))]
            cwd.starts_with(root)
        })
        .max_by_key(|root| root.components().count())
        .map(PathBuf::as_path)
}

fn canonical_resource_cwd(
    cwd: &Path,
    home: Option<&Path>,
    granted: &HashSet<String>,
    mut policy_current: impl FnMut() -> bool,
) -> Option<PathBuf> {
    if !policy_current()
        || !protected::project_path_access_in(home, cwd, granted).is_allowed()
        || !policy_current()
    {
        return None;
    }
    let canonical = cwd.canonicalize().ok()?;
    (policy_current() && protected::project_path_access_in(home, &canonical, granted).is_allowed())
        .then_some(canonical)
}

fn scan_resource_inventories(
    builder: &mut resources::ResourceAssessmentBuilder,
    home: &Path,
    granted: &HashSet<String>,
    sources: BTreeMap<(AgentKind, resources::ResourceSourceKey), SourceFormat>,
    contexts: BTreeMap<(AgentKind, resources::ResourceSourceKey, PathBuf, PathBuf), SourceFormat>,
    policy_current: impl Fn() -> bool,
    admission: &ConfigReadAdmission,
) {
    let mut authorities =
        crate::agent_config::opencode_config_authority::CurrentConfigAuthorities::default();
    let skill_roots = crate::agent_config::ReportSkillRoots::default();
    for ((agent, _), source_format) in sources {
        if !policy_current() {
            return;
        }
        if agent == AgentKind::OpenCode {
            continue;
        }
        let mut context = crate::agent_config::ConfigContext::native(agent, home, None);
        context.granted_dirs = granted.clone();
        context.source_format = Some(source_format);
        context.runtime_override_present = crate::remediation::runtime_override_present(agent);
        context.managed_configuration_present =
            crate::remediation::managed_configuration_present(agent, home);
        match crate::agent_config::ResourceInventory::discover_with_skill_roots(
            &context,
            [],
            None,
            Some((admission, &policy_current)),
            Some(&skill_roots),
        ) {
            Ok(inventory) => builder.observe_inventory_for_source(inventory, None, source_format),
            Err(_) => builder.mark_scan_failed(agent),
        }
    }
    let mut grouped_contexts = BTreeMap::<_, BTreeMap<_, _>>::new();
    for ((agent, source_key, cwd, root), source_format) in contexts {
        grouped_contexts
            .entry((agent, cwd, root))
            .or_default()
            .insert(source_key, source_format);
    }
    for ((agent, cwd, root), formats) in grouped_contexts {
        if !policy_current() {
            return;
        }
        let mut context =
            crate::agent_config::ConfigContext::native_workspace(agent, home, &cwd, &root);
        context.granted_dirs = granted.clone();
        context.source_format = formats.values().next().copied();
        context.runtime_override_present = crate::remediation::runtime_override_present(agent);
        context.managed_configuration_present =
            crate::remediation::managed_configuration_present(agent, home);
        let authority = if agent == AgentKind::OpenCode {
            authorities.capture(&cwd, admission)
        } else {
            None
        };
        if !policy_current() {
            return;
        }
        match crate::agent_config::ResourceInventory::discover_with_skill_roots(
            &context,
            [],
            authority,
            Some((admission, &policy_current)),
            Some(&skill_roots),
        ) {
            Ok(inventory) => {
                for source_format in formats.into_values() {
                    builder.observe_inventory_for_source(
                        inventory.clone(),
                        Some(&root),
                        source_format,
                    );
                }
            }
            Err(_) => builder.mark_scan_failed(agent),
        }
    }
}

fn coverage_bucket(value: &str) -> Result<CoverageBucket> {
    match value {
        "unknown_start" => Ok(CoverageBucket::UnknownStart),
        "pending" => Ok(CoverageBucket::Pending),
        "processing" => Ok(CoverageBucket::Processing),
        "failed" => Ok(CoverageBucket::Failed),
        "unsupported" => Ok(CoverageBucket::Unsupported),
        "stale" => Ok(CoverageBucket::Stale),
        "ready" => Ok(CoverageBucket::Ready),
        _ => anyhow::bail!("unknown report coverage bucket: {value}"),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::mpsc;
    use std::thread;

    use antiburn_local::analysis::{
        EVIDENCE_SCHEMA_REVISION, EligibilityEvidence, EvidenceSource, EvidenceValue, LoadedSource,
        METRICS_SCHEMA_REVISION, ModelControlObservation, ModelTokens as AnalysisModelTokens,
        RepeatedContext, RepeatedContextAccounting, SessionEvidenceAccumulator, SessionTimeRange,
        SignalCoverage, SourceCapabilities, SourceKind, TurnCounts, TurnFacts, TurnRow,
        TurnRowStore, TurnScope,
    };
    use antiburn_local::model::AgentKind;
    use tempfile::TempDir;

    use super::*;
    use crate::store::{
        AnalysisRecord, EvidenceCompletion, EvidenceFailure, FencedTurnRowStore,
        ProjectionRevisions, PublishedEvidence, RepositoryRecord, SessionKey, SessionRecord, Store,
    };

    #[test]
    fn publication_cap_gives_all_detectors_an_opportunity() {
        let buckets = DetectorId::ALL
            .into_iter()
            .map(|detector| (0..150).map(move |index| (detector, index)).collect())
            .collect();

        let selected = fair_bounded_selection(buckets, 100);

        assert_eq!(selected.len(), 100);
        for detector in DetectorId::ALL {
            let count = selected
                .iter()
                .filter(|(found, _)| *found == detector)
                .count();
            assert!(
                count >= 100 / DetectorId::COUNT,
                "{detector:?} received only {count} slots"
            );
        }
        assert_eq!(selected[0], (DetectorId::SessionsOverDepth, 0));
        assert_eq!(selected[1], (DetectorId::ModelOverthinking, 0));
    }

    #[test]
    fn old_model_attribution_keeps_global_and_project_targets_separate() {
        let definition = WatchDefinition {
            version: 1,
            prompt_action: false,
            detector: "old_model_usage".into(),
            canonical_identity: "target".into(),
            source_format: "ClaudeJsonl".into(),
            workspace_key: Some("workspace".into()),
            workspace_relative_cwd: None,
            provider: Some("anthropic".into()),
            api: Some("messages".into()),
            old_model: Some("old".into()),
            replacement: Some("new".into()),
            resource: None,
            physical_target_key: Some("global-target".into()),
            config_setting: Some("model".into()),
            config_expected_value: Some("old".into()),
            config_proposed_value: Some("new".into()),
            verification_method_revision: 1,
            remediation_policy_revision: Some(1),
            savings_method_revision: 1,
            pricing_revision: None,
            old_pricing: None,
            replacement_pricing: None,
            catalog_revision: Some(ReportCatalogs::default().revision),
            target_model: None,
            target_control: None,
        };
        assert!(model_attribution_matches(
            &definition,
            "claude-code",
            "global",
            Some("global-target"),
            Some("global"),
            Some("new"),
            (Some("anthropic"), Some("messages")),
        ));
        assert!(!model_attribution_matches(
            &definition,
            "claude-code",
            "global",
            Some("project-target"),
            Some("project"),
            Some("new"),
            (Some("anthropic"), Some("messages")),
        ));
    }

    #[test]
    fn routed_model_attribution_normalizes_config_values_and_requires_the_reviewed_route() {
        let definition = WatchDefinition {
            version: 1,
            prompt_action: false,
            detector: "old_model_usage".into(),
            canonical_identity: "target".into(),
            source_format: "OpenCodeJsonl".into(),
            workspace_key: None,
            workspace_relative_cwd: None,
            provider: Some("openai".into()),
            api: Some("responses".into()),
            old_model: Some("gpt-5.5".into()),
            replacement: Some("gpt-5.6-sol".into()),
            resource: None,
            physical_target_key: Some("config-target".into()),
            config_setting: Some("model".into()),
            config_expected_value: Some("openai/gpt-5.5".into()),
            config_proposed_value: Some("openai/gpt-5.6-sol".into()),
            verification_method_revision: 1,
            remediation_policy_revision: Some(1),
            savings_method_revision: 1,
            pricing_revision: None,
            old_pricing: None,
            replacement_pricing: None,
            catalog_revision: Some(ReportCatalogs::default().revision),
            target_model: None,
            target_control: None,
        };
        assert!(model_attribution_matches(
            &definition,
            "opencode",
            "global",
            Some("config-target"),
            Some("global"),
            Some("openai/gpt-5.6-sol"),
            (Some("openai"), Some("responses")),
        ));
        let mut pi = definition.clone();
        pi.source_format = "PiV3Jsonl".into();
        pi.api = Some("openai-responses".into());
        assert!(model_attribution_matches(
            &pi,
            "pi",
            "global",
            Some("config-target"),
            Some("global"),
            Some("openai/gpt-5.6-sol"),
            (Some("openai"), Some("openai-responses")),
        ));
        for (provider, api, attributed) in [
            (
                Some("gateway"),
                Some("responses"),
                Some("openai/gpt-5.6-sol"),
            ),
            (Some("openai"), Some("messages"), Some("openai/gpt-5.6-sol")),
            (
                Some("openai"),
                Some("responses"),
                Some("gateway/gpt-5.6-sol"),
            ),
        ] {
            assert!(!model_attribution_matches(
                &definition,
                "opencode",
                "global",
                Some("config-target"),
                Some("global"),
                attributed,
                (provider, api),
            ));
        }
    }

    #[test]
    fn remediation_token_accumulation_reports_overflow_without_mutation() {
        let mut tokens = ModelTokens {
            input_tokens: u64::MAX,
            ..ModelTokens::default()
        };
        let before = tokens.clone();
        assert!(!checked_add_tokens(&mut tokens, 1, 0, 0, 0, 0));
        assert_eq!(tokens, before);
    }

    fn request() -> ReportRequest {
        ReportRequest {
            environment_key: "native".to_owned(),
            window: ReportWindow {
                start_epoch: 100,
                end_epoch: 200,
            },
            computed_at_epoch: 200,
        }
    }

    #[test]
    fn source_estimates_repeat_definition_tokens_across_compatible_turns() {
        let initial_context: InitialContextBreakdown = serde_json::from_str(
            r#"{"sources":[{"source":"skill_instructions","sourceName":"Review","tokenCount":200,"useCount":0,"origin":"user"}]}"#,
        )
        .unwrap();

        let sources = source_token_evidence(
            &initial_context,
            "skill_instructions",
            "claude",
            None,
            &[
                (199, "claude-sonnet-5"),
                (200, "claude-sonnet-5"),
                (800, "claude-sonnet-5"),
            ],
        )
        .unwrap();

        assert_eq!(
            sources,
            vec![TokenBurnSourceEvidence {
                scope: "claude:user".to_owned(),
                name: "review".to_owned(),
                replicated_tokens: 400,
                invoked: false,
                replicated_cost_usd: Some(400.0 * 0.3e-6),
            }]
        );
    }

    #[test]
    fn source_estimates_price_only_turns_with_a_resolvable_model() {
        let initial_context: InitialContextBreakdown = serde_json::from_str(
            r#"{"sources":[{"source":"skill_instructions","sourceName":"Review","tokenCount":200,"useCount":0,"origin":"user"}]}"#,
        )
        .unwrap();

        let sources = source_token_evidence(
            &initial_context,
            "skill_instructions",
            "claude",
            None,
            &[(200, "unpriced-model"), (200, "claude-sonnet-5")],
        )
        .unwrap();

        // Both turns still count toward replicated_tokens; only the
        // resolvable turn's model adds to replicated_cost_usd.
        assert_eq!(
            sources,
            vec![TokenBurnSourceEvidence {
                scope: "claude:user".to_owned(),
                name: "review".to_owned(),
                replicated_tokens: 400,
                invoked: false,
                replicated_cost_usd: Some(200.0 * 0.3e-6),
            }]
        );
    }

    #[test]
    fn token_burn_evidence_sums_cost_across_models_and_includes_delegated_scope() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        let session_id = "pricing-mix";
        let fingerprint = format!("sv1:{session_id}");
        let session = session_for("claude-code", session_id, 120, &fingerprint);
        store
            .upsert_sessions(std::slice::from_ref(&session), &["claude-code"])
            .unwrap();
        let claim = store
            .claim_next_evidence(&["claude-code"], 10, 60)
            .unwrap()
            .unwrap();
        let writer = FencedTurnRowStore::new(store.clone(), session.key.clone(), claim.claim_fence);
        let turn = |index: u64, scope: TurnScope, model: &str| TurnRow {
            accounting: None,
            source_key: "synthetic".to_owned(),
            thread_id: "synthetic".to_owned(),
            turn_index: index,
            scope,
            child_id: None,
            role: "assistant",
            ts_ms: Some(1_000 + index as i64),
            model: Some(model.to_owned()),
            provider: None,
            api: None,
            effort: None,
            speed: None,
            input_tokens: 300,
            cache_read_tokens: 0,
            cache_write_tokens: 0,
            cache_write_1h_tokens: 0,
            output_tokens: 5,
            is_compaction_boundary: false,
            message_id: None,
            uuid: None,
            parent_uuid: None,
            compaction_trigger: None,
            compaction_pre_tokens: None,
            compaction_post_tokens: None,
            has_thinking: false,
            last_tool: None,
            subagent_launches: 0,
            content: Vec::new(),
        };
        // A main turn on one model and a delegated turn on another: both
        // scopes count, and each turn's cost prices at its own model's rate.
        writer
            .write_turn_rows(&[
                turn(0, TurnScope::Main, "claude-sonnet-5"),
                turn(1, TurnScope::Delegated, "claude-opus-5"),
            ])
            .unwrap();

        let initial_context: InitialContextBreakdown = serde_json::from_str(
            r#"{"sources":[{"source":"builtin_tool","sourceName":"Bash","tokenCount":200,"useCount":0,"origin":"bundled"}]}"#,
        )
        .unwrap();
        let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
            agent: "claude-code".to_owned(),
            session_id: session_id.to_owned(),
            kind: SourceKind::File,
            capabilities: SourceCapabilities::claude(),
        })
        .evidence(&TurnFacts::default());

        let connection = open_read_only(data_dir.path(), REPORT_BUSY_TIMEOUT).unwrap();
        let catalogs = ReportCatalogs::default();
        let mut turn_probe = || {};
        let mut resource_turn_probe = |_| {};
        let mut probes = TokenBurnProbes {
            turn: &mut turn_probe,
            resource_turn: &mut resource_turn_probe,
        };
        let result = token_burn_evidence(
            &connection,
            TokenBurnSessionKey {
                environment_key: "native",
                agent: "claude-code",
                session_id,
                published_fence: claim.claim_fence,
                cwd: None,
            },
            Some(&initial_context),
            &evidence,
            &TokenBurnReportContext {
                depth_cap: u128::from(catalogs.depth_cap_tokens),
                catalogs: &catalogs,
            },
            &AtomicBool::new(false),
            &mut probes,
        )
        .unwrap();

        let sources = result.built_in_tool_sources.unwrap();
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].replicated_tokens, 400);
        assert_eq!(
            sources[0].replicated_cost_usd,
            Some(200.0 * 0.3e-6 + 200.0 * 0.4e-6)
        );
        assert!(result.pricing_revision.is_some());
    }

    #[test]
    fn overdepth_estimates_only_avoidable_cache_buckets_above_the_cap() {
        assert_eq!(
            avoidable_overdepth_tokens(10_000, 450_000, 20_000, 400_000),
            Some(80_000)
        );
        assert_eq!(
            avoidable_overdepth_tokens(10_000, 300_000, 20_000, 400_000),
            Some(0)
        );
    }

    #[test]
    fn source_estimates_reject_ambiguous_or_deferred_rows() {
        for row in [
            r#"{"source":"skill_instructions","sourceName":"Other skills","tokenCount":200,"useCount":0,"origin":"unknown"}"#,
            r#"{"source":"skill_instructions","sourceName":"Review","tokenCount":200,"useCount":0,"origin":"unknown","deferred":true}"#,
            r#"{"source":"skill_instructions","tokenCount":200,"useCount":0,"origin":"unknown"}"#,
        ] {
            let initial_context: InitialContextBreakdown =
                serde_json::from_str(&format!(r#"{{"sources":[{row}]}}"#)).unwrap();
            assert!(
                source_token_evidence(
                    &initial_context,
                    "skill_instructions",
                    "claude",
                    None,
                    &[(500, "unpriced-model")]
                )
                .is_none()
            );
        }
    }

    #[test]
    fn a_deferred_source_never_adds_tokens_or_cost_for_its_whole_group() {
        // A deferred tool's short name line never enters the request
        // prefix at full size, so the group that carries it must never
        // price a replicated cost, even for a sibling non-deferred tool.
        let initial_context: InitialContextBreakdown = serde_json::from_str(
            r#"{"sources":[
                {"source":"builtin_tool","sourceName":"Bash","tokenCount":200,"useCount":0,"origin":"bundled"},
                {"source":"builtin_tool","sourceName":"Read","tokenCount":5,"useCount":0,"origin":"bundled","deferred":true}
            ]}"#,
        )
        .unwrap();
        assert!(
            source_token_evidence(
                &initial_context,
                "builtin_tool",
                "claude",
                None,
                &[(500, "claude-sonnet-5")]
            )
            .is_none()
        );
    }

    #[test]
    fn project_skill_origins_use_the_working_directory_scope() {
        let initial_context: InitialContextBreakdown = serde_json::from_str(
            r#"{"sources":[{"source":"skill_instructions","sourceName":"Review","tokenCount":200,"useCount":0,"origin":"project"}]}"#,
        )
        .unwrap();

        let sources = source_token_evidence(
            &initial_context,
            "skill_instructions",
            "claude",
            Some("/projects/one"),
            &[(500, "unpriced-model")],
        )
        .unwrap();

        assert_eq!(sources[0].scope, "claude:cwd:/projects/one");
        assert!(
            source_token_evidence(
                &initial_context,
                "skill_instructions",
                "claude",
                None,
                &[(500, "unpriced-model")]
            )
            .is_none()
        );
    }

    #[test]
    fn unknown_skill_origins_use_the_working_directory_scope() {
        let initial_context: InitialContextBreakdown = serde_json::from_str(
            r#"{"sources":[{"source":"skill_instructions","sourceName":"Review","tokenCount":200,"useCount":0,"origin":"unknown"}]}"#,
        )
        .unwrap();

        let sources = source_token_evidence(
            &initial_context,
            "skill_instructions",
            "claude",
            Some("/projects/one"),
            &[(500, "unpriced-model")],
        )
        .unwrap();

        assert_eq!(sources[0].scope, "claude:cwd:/projects/one");
        assert!(
            source_token_evidence(
                &initial_context,
                "skill_instructions",
                "claude",
                None,
                &[(500, "unpriced-model")]
            )
            .is_none()
        );
    }

    fn session(session_id: &str, updated_at_epoch: i64, fingerprint: &str) -> SessionRecord {
        session_for("claude-code", session_id, updated_at_epoch, fingerprint)
    }

    fn session_for(
        agent: &str,
        session_id: &str,
        updated_at_epoch: i64,
        fingerprint: &str,
    ) -> SessionRecord {
        SessionRecord {
            key: SessionKey::new("native", agent, session_id),
            source_kind: "file".to_owned(),
            source_label: format!("/home/avery/.claude/{session_id}.jsonl"),
            wsl_distro: None,
            title: None,
            title_source: None,
            cwd: None,
            recorded_cwd: Some(String::new()),
            project_root: None,
            surface: "cli".to_owned(),
            updated_at_epoch: Some(updated_at_epoch),
            activity_cursor: String::new(),
            activity_source: "event".to_owned(),
            subagent_count: 0,
            fork_parent_session_id: None,
            source_fingerprint: Some(fingerprint.to_owned()),
        }
    }

    fn publish_evidence(
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        status: PublishedEvidence,
    ) {
        publish_evidence_with_turns(store, session_id, started_at_epoch, status, 0);
    }

    fn publish_evidence_with_turns(
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        status: PublishedEvidence,
        turn_count: usize,
    ) {
        publish_evidence_with_mutator(
            store,
            session_id,
            started_at_epoch,
            status,
            turn_count,
            |_| {},
        );
    }

    fn publish_evidence_with_mutator(
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        status: PublishedEvidence,
        turn_count: usize,
        mutate: impl FnOnce(&mut SessionEvidence),
    ) {
        publish_evidence_with_mutators(
            store,
            session_id,
            started_at_epoch,
            status,
            turn_count,
            |_| {},
            mutate,
        );
    }

    fn publish_evidence_with_mutators(
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        status: PublishedEvidence,
        turn_count: usize,
        mutate_session: impl FnOnce(&mut SessionRecord),
        mutate_evidence: impl FnOnce(&mut SessionEvidence),
    ) {
        publish_evidence_for_agent(
            store,
            EvidenceFixture {
                agent: "claude-code",
                capabilities: SourceCapabilities::claude(),
                session_id,
                started_at_epoch,
                status,
                turn_count,
            },
            mutate_session,
            mutate_evidence,
        );
    }

    struct EvidenceFixture<'a> {
        agent: &'a str,
        capabilities: SourceCapabilities,
        session_id: &'a str,
        started_at_epoch: i64,
        status: PublishedEvidence,
        turn_count: usize,
    }

    fn publish_evidence_for_agent(
        store: &Store,
        fixture: EvidenceFixture<'_>,
        mutate_session: impl FnOnce(&mut SessionRecord),
        mutate_evidence: impl FnOnce(&mut SessionEvidence),
    ) {
        let EvidenceFixture {
            agent,
            capabilities,
            session_id,
            started_at_epoch,
            status,
            turn_count,
        } = fixture;
        let fingerprint = format!("sv1:{session_id}");
        let mut session = session_for(agent, session_id, started_at_epoch, &fingerprint);
        mutate_session(&mut session);
        store
            .upsert_sessions(std::slice::from_ref(&session), &[agent])
            .unwrap();
        let claim = store
            .claim_next_evidence(&[agent], 10, 60)
            .unwrap()
            .unwrap();
        assert_eq!(claim.key, session.key);
        if turn_count > 0 {
            let writer =
                FencedTurnRowStore::new(store.clone(), session.key.clone(), claim.claim_fence);
            let turns = (0..turn_count)
                .map(|turn_index| TurnRow {
                    accounting: None,
                    source_key: "synthetic".to_owned(),
                    thread_id: "synthetic".to_owned(),
                    turn_index: turn_index as u64,
                    scope: TurnScope::Main,
                    child_id: None,
                    role: "assistant",
                    ts_ms: Some(1_000 + turn_index as i64),
                    model: Some("claude-sonnet-5".to_owned()),
                    provider: None,
                    api: None,
                    effort: Some("high".to_owned()),
                    speed: None,
                    input_tokens: 10,
                    cache_read_tokens: 0,
                    cache_write_tokens: 0,
                    cache_write_1h_tokens: 0,
                    output_tokens: 5,
                    is_compaction_boundary: false,
                    message_id: None,
                    uuid: None,
                    parent_uuid: None,
                    compaction_trigger: None,
                    compaction_pre_tokens: None,
                    compaction_post_tokens: None,
                    has_thinking: false,
                    last_tool: None,
                    subagent_launches: 0,
                    content: Vec::new(),
                })
                .collect::<Vec<_>>();
            writer.write_turn_rows(&turns).unwrap();
        }
        let mut evidence = SessionEvidenceAccumulator::new(EvidenceSource {
            agent: agent.to_owned(),
            session_id: session_id.to_owned(),
            kind: SourceKind::File,
            capabilities,
        })
        .evidence(&TurnFacts::default());
        mutate_evidence(&mut evidence);
        let analysis = AnalysisRecord {
            key: session.key,
            model_breakdown_json: "{}".to_owned(),
            pricing_breakdown_json: "{}".to_owned(),
            inclusive_models_json: "[]".to_owned(),
            initial_context_json: None,
            source_summaries_json: None,
            provider_hints_json: None,
            source_fingerprint: fingerprint,
            pricing_generation: 1,
            analyzed_generation: claim.source_generation,
            parser_revision: PARSER_REVISION,
            analyzer_revision: ANALYZER_REVISION,
            metrics_schema_revision: METRICS_SCHEMA_REVISION,
        };
        let completion = EvidenceCompletion {
            claim_fence: claim.claim_fence,
            status,
            evidence_schema_revision: EVIDENCE_SCHEMA_REVISION,
            evidence_json: serde_json::to_string(&evidence).unwrap(),
        };
        assert!(
            store
                .publish_projections(&analysis, Some(started_at_epoch), &completion, &[], &[])
                .unwrap()
        );
    }

    fn publish_ready(store: &Store, session_id: &str, started_at_epoch: i64) {
        publish_evidence(
            store,
            session_id,
            started_at_epoch,
            PublishedEvidence::Ready,
        );
    }

    #[test]
    fn current_evidence_must_start_after_the_action_boundary() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_ready(&store, "before-boundary", 120);

        assert!(
            !has_current_evidence_after(data_dir.path(), "native", "claude-code", 120_000).unwrap()
        );

        publish_ready(&store, "after-boundary", 121);
        assert!(
            has_current_evidence_after(data_dir.path(), "native", "claude-code", 120_000).unwrap()
        );
        assert!(
            !has_current_evidence_after(data_dir.path(), "native", "opencode", 120_000).unwrap()
        );
    }

    #[test]
    fn opencode_cache_findings_for_one_route_return_one_environment_target() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        for index in 0..20 {
            publish_evidence_for_agent(
                &store,
                EvidenceFixture {
                    agent: AgentKind::OpenCode.slug(),
                    capabilities: SourceCapabilities::opencode(),
                    session_id: &format!("cache-{index:02}"),
                    started_at_epoch: 120 + index,
                    status: PublishedEvidence::Ready,
                    turn_count: 0,
                },
                |_| {},
                |evidence| {
                    evidence.eligibility = EvidenceValue::Complete(EligibilityEvidence {
                        turns: 1,
                        assistant_turns: 1,
                        ..EligibilityEvidence::default()
                    });
                    evidence.time_range = EvidenceValue::Complete(SessionTimeRange {
                        first_ts_ms: 1_000 + index * 1_000,
                        last_ts_ms: 1_000 + index * 1_000,
                        timestamped_turns: 1,
                    });
                    let EvidenceValue::Complete(models) = &mut evidence.models else {
                        panic!("OpenCode model evidence must be complete");
                    };
                    models.dominant_main_model = Some("gpt-5.6-luna".to_owned());
                    models.by_model.insert(
                        "gpt-5.6-luna".to_owned(),
                        AnalysisModelTokens {
                            turns: 1,
                            first_ts_ms: 1_000 + index * 1_000,
                            last_ts_ms: 1_000 + index * 1_000,
                            ..AnalysisModelTokens::default()
                        },
                    );
                    let EvidenceValue::Complete(cache) = &mut evidence.cache else {
                        panic!("OpenCode cache evidence must be complete");
                    };
                    cache.repeated_context = EvidenceValue::Complete(RepeatedContext {
                        accounting: RepeatedContextAccounting::UncachedInput,
                        repeated_tokens: 100,
                        pairs_considered: 1,
                        pairs_skipped: 0,
                        paid_tokens: 100,
                        transient_miss_episodes: 0,
                        possible_rehydration_episodes: 1,
                    });
                },
            );
        }

        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());
        let listed = controller
            .list_burn_check_targets(
                &store,
                DetectorId::CacheChurn,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
            )
            .unwrap();

        assert_eq!(listed.targets.len(), 20);
        assert!(listed.targets.iter().all(|target| {
            target.occurrences == 1
                && target.display.observation_count == 1
                && target.display.quantity == Some(100)
                && target.sample_sessions.len() == 1
                && target.watch.is_none()
        }));
    }

    fn publish_attributed_model_turn(
        data_dir: &Path,
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        timestamp_ms: i64,
        model: &str,
    ) {
        publish_evidence_with_turns(
            store,
            session_id,
            started_at_epoch,
            PublishedEvidence::Ready,
            1,
        );
        let connection = rusqlite::Connection::open(crate::store::database_path(data_dir)).unwrap();
        connection
            .execute(
                "UPDATE turn SET ts_ms = ?1, model = ?2, provider = 'anthropic', api = 'messages'
                  WHERE environment_key = 'native' AND agent = 'claude-code' AND session_id = ?3",
                params![timestamp_ms, model, session_id],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE session_evidence SET effective_model_target_hash = 'physical',
                    effective_model_scope = 'global', effective_model = ?1
                  WHERE environment_key = 'native' AND agent = 'claude-code' AND session_id = ?2",
                params![model, session_id],
            )
            .unwrap();
    }

    #[derive(Clone, Copy)]
    struct RoutedModelFixture<'a> {
        agent: AgentKind,
        capabilities: SourceCapabilities,
        api: &'a str,
    }

    fn publish_routed_attributed_model_turn(
        data_dir: &Path,
        store: &Store,
        fixture: RoutedModelFixture<'_>,
        session_id: &str,
        started_at_epoch: i64,
        timestamp_ms: i64,
        model: &str,
    ) {
        let RoutedModelFixture {
            agent,
            capabilities,
            api,
        } = fixture;
        publish_evidence_for_agent(
            store,
            EvidenceFixture {
                agent: agent.slug(),
                capabilities,
                session_id,
                started_at_epoch,
                status: PublishedEvidence::Ready,
                turn_count: 1,
            },
            |_| {},
            |evidence| {
                evidence.time_range = EvidenceValue::Complete(SessionTimeRange {
                    first_ts_ms: timestamp_ms,
                    last_ts_ms: timestamp_ms,
                    timestamped_turns: 1,
                });
                let EvidenceValue::Complete(eligibility) = &mut evidence.eligibility else {
                    panic!("the routed fixture must have complete eligibility");
                };
                eligibility.assistant_turns = 1;
                let EvidenceValue::Complete(models) = &mut evidence.models else {
                    panic!("the routed fixture must have complete model evidence");
                };
                models.by_model.insert(
                    model.into(),
                    antiburn_local::analysis::ModelTokens {
                        input: 10,
                        turns: 1,
                        first_ts_ms: timestamp_ms,
                        last_ts_ms: timestamp_ms,
                        ..Default::default()
                    },
                );
                models.control_observations = vec![ModelControlObservation {
                    provider: Some("openai".into()),
                    api: Some(api.into()),
                    model: model.into(),
                    effort: None,
                    speed: None,
                    last_ts_ms: timestamp_ms,
                    turns: TurnCounts {
                        main_loop: 1,
                        delegated: 0,
                    },
                }];
            },
        );
        let connection = rusqlite::Connection::open(crate::store::database_path(data_dir)).unwrap();
        connection
            .execute(
                "UPDATE turn SET ts_ms = ?1, model = ?2, provider = 'openai', api = ?3
                  WHERE environment_key = 'native' AND agent = ?4 AND session_id = ?5",
                params![timestamp_ms, model, api, agent.slug(), session_id],
            )
            .unwrap();
        connection
            .execute(
                "UPDATE session_evidence SET effective_model_target_hash = 'physical',
                    effective_model_scope = 'global', effective_model = ?1
                  WHERE environment_key = 'native' AND agent = ?2 AND session_id = ?3",
                params![format!("openai/{model}"), agent.slug(), session_id],
            )
            .unwrap();
    }

    #[test]
    fn opencode_and_pi_replacement_evidence_verifies_and_stops_at_recurrence() {
        for (fixture, source) in [
            (
                RoutedModelFixture {
                    agent: AgentKind::OpenCode,
                    capabilities: SourceCapabilities::opencode(),
                    api: "responses",
                },
                "OpenCodeJsonl",
            ),
            (
                RoutedModelFixture {
                    agent: AgentKind::Pi,
                    capabilities: SourceCapabilities::pi(),
                    api: "openai-responses",
                },
                "PiV3Jsonl",
            ),
        ] {
            let agent = fixture.agent;
            let api = fixture.api;
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_routed_attributed_model_turn(
                data_dir.path(),
                &store,
                fixture,
                "replacement",
                102,
                102_000,
                "gpt-5.6-sol",
            );
            let definition = WatchDefinition {
                version: 1,
                prompt_action: false,
                detector: "old_model_usage".into(),
                canonical_identity: "identity".into(),
                source_format: source.into(),
                workspace_key: None,
                workspace_relative_cwd: None,
                provider: Some("openai".into()),
                api: Some(api.into()),
                old_model: Some("gpt-5.5".into()),
                replacement: Some("gpt-5.6-sol".into()),
                resource: None,
                physical_target_key: Some("physical".into()),
                config_setting: Some("model".into()),
                config_expected_value: Some("openai/gpt-5.5".into()),
                config_proposed_value: Some("openai/gpt-5.6-sol".into()),
                verification_method_revision: 1,
                remediation_policy_revision: Some(1),
                savings_method_revision: 1,
                pricing_revision: Some("test-pricing".into()),
                old_pricing: Some(antiburn_local::pricing::ModelPricing {
                    input_cost_per_token: 2.0,
                    output_cost_per_token: 0.0,
                    cache_read_cost_per_token: 0.0,
                    cache_write_cost_per_token: 0.0,
                }),
                replacement_pricing: Some(antiburn_local::pricing::ModelPricing {
                    input_cost_per_token: 1.0,
                    output_cost_per_token: 0.0,
                    cache_read_cost_per_token: 0.0,
                    cache_write_cost_per_token: 0.0,
                }),
                catalog_revision: Some(ReportCatalogs::default().revision),
                target_model: None,
                target_control: None,
            };
            let record = crate::store::RemediationRecord {
                remediation_id: "watch".into(),
                target_key: "target".into(),
                environment_key: "native".into(),
                agent: agent.slug().into(),
                scope_kind: "global".into(),
                scope_key: "physical".into(),
                state: crate::store::RemediationState::Watching,
                dirty_revision: 1,
                evaluated_revision: 0,
                definition_json: serde_json::to_string(&definition).unwrap(),
                result_json: r#"{"version":1}"#.into(),
                created_at_epoch: 100,
                updated_at_epoch: 100,
                effective_boundary_ms: Some(100_000),
                verified_at_epoch: None,
                recurred_at_epoch: None,
                origin: Some("action".into()),
                prompt_group_id: None,
                action_joined_at_ms: None,
            };
            let replacement = old_model_remediation_evidence(
                data_dir.path(),
                &record,
                &definition,
                100_000,
                None,
            )
            .unwrap();
            assert_eq!(replacement.observations.len(), 1, "{agent:?}");
            let replacement_tokens = replacement.replacement_tokens.clone().unwrap();
            assert_eq!(replacement_tokens.input_tokens, 10);
            let savings = antiburn_local::remediation::estimate_old_model_savings(
                &antiburn_local::remediation::OldModelSavingsInput {
                    interval: antiburn_local::remediation::SavingsInterval {
                        boundary_ms: 100_000,
                        measured_through_ms: 102_000,
                        recurrence_ms: None,
                    },
                    tokens: Some(replacement_tokens),
                    old_pricing: definition.old_pricing.clone(),
                    replacement_pricing: definition.replacement_pricing.clone(),
                    pricing_revision: definition.pricing_revision.clone(),
                },
            );
            let antiburn_local::remediation::OldModelSavingsEstimate::Known(savings) = savings
            else {
                panic!("{agent:?} replacement savings must be known");
            };
            assert_eq!(savings.api_equivalent_cost_avoided_usd, 10.0);
            let target = antiburn_local::remediation::OldModelVerificationTarget {
                scope: "physical".into(),
                provider: Some("openai".into()),
                api: Some(api.into()),
                old_model: "gpt-5.5".into(),
                replacement: "gpt-5.6-sol".into(),
            };
            assert_eq!(
                antiburn_local::remediation::verify_old_model(
                    &target,
                    antiburn_local::remediation::VerificationStage::Watching,
                    100_000,
                    &replacement.observations,
                )
                .outcome,
                antiburn_local::remediation::VerificationOutcome::Fixed
            );

            publish_routed_attributed_model_turn(
                data_dir.path(),
                &store,
                fixture,
                "recurrence",
                103,
                103_000,
                "gpt-5.5",
            );
            let recurred = old_model_remediation_evidence(
                data_dir.path(),
                &record,
                &definition,
                100_000,
                Some(102_000),
            )
            .unwrap();
            assert_eq!(recurred.recurrence_ms, Some(103_000), "{agent:?}");
            assert_eq!(recurred.replacement_tokens.unwrap().input_tokens, 10);
        }
    }

    #[test]
    fn old_model_remediation_evidence_prices_one_hour_cache_writes_in_replacement_tokens() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        let rows: u64 = 2;
        publish_attributed_model_turn(
            data_dir.path(),
            &store,
            "replacement-one",
            101,
            101_000,
            "claude-opus-5",
        );
        publish_attributed_model_turn(
            data_dir.path(),
            &store,
            "replacement-two",
            102,
            102_000,
            "claude-opus-5",
        );
        // Isolate the cache-write component: zero the input tokens so only
        // the one-hour cache-write subset contributes to the saving.
        rusqlite::Connection::open(crate::store::database_path(data_dir.path()))
            .unwrap()
            .execute(
                "UPDATE turn SET input_tokens = 0, cache_write_tokens = 40,
                    cache_write_1h_tokens = 40
                  WHERE environment_key = 'native' AND agent = 'claude-code'",
                [],
            )
            .unwrap();
        let definition = WatchDefinition {
            version: 1,
            prompt_action: false,
            detector: "old_model_usage".into(),
            canonical_identity: "identity".into(),
            source_format: "ClaudeJsonl".into(),
            workspace_key: None,
            workspace_relative_cwd: None,
            provider: Some("anthropic".into()),
            api: Some("messages".into()),
            old_model: Some("claude-opus-4-8".into()),
            replacement: Some("claude-opus-5".into()),
            resource: None,
            physical_target_key: Some("physical".into()),
            config_setting: Some("model".into()),
            config_expected_value: Some("claude-opus-4-8".into()),
            config_proposed_value: Some("claude-opus-5".into()),
            verification_method_revision: 1,
            remediation_policy_revision: Some(1),
            savings_method_revision: 1,
            pricing_revision: Some("test-pricing".into()),
            old_pricing: Some(antiburn_local::pricing::ModelPricing {
                input_cost_per_token: 3.0,
                output_cost_per_token: 0.0,
                cache_read_cost_per_token: 0.0,
                cache_write_cost_per_token: 0.0,
            }),
            replacement_pricing: Some(antiburn_local::pricing::ModelPricing {
                input_cost_per_token: 1.0,
                output_cost_per_token: 0.0,
                cache_read_cost_per_token: 0.0,
                cache_write_cost_per_token: 0.0,
            }),
            catalog_revision: Some(ReportCatalogs::default().revision),
            target_model: None,
            target_control: None,
        };
        let record = crate::store::RemediationRecord {
            remediation_id: "watch".into(),
            target_key: "target".into(),
            environment_key: "native".into(),
            agent: "claude-code".into(),
            scope_kind: "global".into(),
            scope_key: "physical".into(),
            state: crate::store::RemediationState::Watching,
            dirty_revision: 1,
            evaluated_revision: 0,
            definition_json: serde_json::to_string(&definition).unwrap(),
            result_json: r#"{"version":1}"#.into(),
            created_at_epoch: 100,
            updated_at_epoch: 100,
            effective_boundary_ms: Some(100_000),
            verified_at_epoch: None,
            recurred_at_epoch: None,
            origin: Some("action".into()),
            prompt_group_id: None,
            action_joined_at_ms: None,
        };
        let replacement =
            old_model_remediation_evidence(data_dir.path(), &record, &definition, 100_000, None)
                .unwrap();
        let replacement_tokens = replacement.replacement_tokens.clone().unwrap();
        assert_eq!(replacement_tokens.cache_creation_1h_tokens, 40 * rows);

        let savings = antiburn_local::remediation::estimate_old_model_savings(
            &antiburn_local::remediation::OldModelSavingsInput {
                interval: antiburn_local::remediation::SavingsInterval {
                    boundary_ms: 100_000,
                    measured_through_ms: 102_000,
                    recurrence_ms: None,
                },
                tokens: Some(replacement_tokens),
                old_pricing: definition.old_pricing.clone(),
                replacement_pricing: definition.replacement_pricing.clone(),
                pricing_revision: definition.pricing_revision.clone(),
            },
        );
        let antiburn_local::remediation::OldModelSavingsEstimate::Known(savings) = savings else {
            panic!("replacement savings must be known");
        };
        let input_rate_delta = 2.0;
        let expected_cache_write_saving = (40 * rows) as f64 * input_rate_delta * 2.0;
        assert_eq!(
            savings.api_equivalent_cost_avoided_usd,
            expected_cache_write_saving
        );

        store
            .lock()
            .execute("UPDATE session SET strict_fingerprint_pending = 1", [])
            .unwrap();
        let pending =
            old_model_remediation_evidence(data_dir.path(), &record, &definition, 100_000, None)
                .unwrap();
        assert!(pending.observations.is_empty());
        assert!(pending.replacement_tokens.is_none());
    }

    #[cfg(not(windows))]
    fn old_model_controller_fixture(
        data_dir: &Path,
        fixture: RoutedModelFixture,
        path: &str,
        config: &str,
    ) -> (
        Store,
        crate::remediation::RemediationController,
        String,
        PathBuf,
    ) {
        let agent = fixture.agent;
        let home = data_dir.join("home");
        let config_path = home.join(path);
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(&config_path, config).unwrap();
        let store = Store::open(data_dir).unwrap();
        publish_routed_attributed_model_turn(
            data_dir,
            &store,
            fixture,
            "old-model",
            2_000_000_000,
            2_000_000_000_000,
            "gpt-5.5",
        );
        let key = SessionKey::new("native", agent.slug(), "old-model");
        let workspace = home.join("workspace");
        std::fs::create_dir(&workspace).unwrap();
        store
            .replace_repositories(&[trusted_repository(&workspace, "workspace")])
            .unwrap();
        store
            .lock()
            .execute(
                "UPDATE session SET cwd = ?1 WHERE agent = ?2 AND session_id = 'old-model'",
                params![workspace.to_str().unwrap(), agent.slug()],
            )
            .unwrap();
        let evidence_json: String = store
            .lock()
            .query_row(
                "SELECT evidence_json FROM session_evidence
                  WHERE environment_key = 'native' AND agent = ?1 AND session_id = 'old-model'",
                [agent.slug()],
                |row| row.get(0),
            )
            .unwrap();
        if let Some(attribution) =
            crate::remediation::config::publication_config_attribution_with_home(
                &store,
                &key,
                PublishedEvidence::Ready,
                &evidence_json,
                &home,
            )
            .unwrap()
            .model
        {
            store
                .lock()
                .execute(
                    "UPDATE session_evidence SET effective_model_target_hash = ?1,
                        effective_model_scope = ?2, effective_model = ?3
                      WHERE environment_key = 'native' AND agent = ?4 AND session_id = 'old-model'",
                    params![attribution.0, attribution.1, attribution.2, agent.slug()],
                )
                .unwrap();
        }
        let controller = crate::remediation::RemediationController::new(data_dir.into());
        let listed = controller
            .list_burn_check_targets_with_home(
                &store,
                DetectorId::OldModelUsage,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: ReportWindow {
                        start_epoch: 1_900_000_000,
                        end_epoch: 2_100_000_000,
                    },
                },
                &home,
            )
            .unwrap();
        assert_eq!(listed.targets.len(), 1, "{agent:?}");
        assert_eq!(
            listed.targets[0].auto_fix,
            if agent == AgentKind::OpenCode {
                crate::remediation::AutoFixAvailability::Unavailable(
                    crate::remediation::AutoFixUnavailableReason::UnsupportedOrUnprovenTarget,
                )
            } else {
                crate::remediation::AutoFixAvailability::Available
            }
        );
        (
            store,
            controller,
            listed.targets[0].action_id.clone(),
            config_path,
        )
    }

    #[cfg(not(windows))]
    #[test]
    fn opencode_v1_old_model_controller_does_not_write_without_consumer_authority() {
        let data_dir = TempDir::new().unwrap();
        let config = r#"{"model":"openai/gpt-5.5"}"#;
        let (store, controller, action_id, config_path) = old_model_controller_fixture(
            data_dir.path(),
            RoutedModelFixture {
                agent: AgentKind::OpenCode,
                capabilities: SourceCapabilities::opencode(),
                api: "responses",
            },
            ".config/opencode/opencode.json",
            config,
        );

        assert!(matches!(
            controller.prepare_auto_fix_burn_check_target(&store, &action_id),
            Err(crate::remediation::ControllerError::AutoFixUnavailable(
                crate::remediation::AutoFixUnavailableReason::UnsupportedOrUnprovenTarget
            ))
        ));
        assert_eq!(std::fs::read_to_string(&config_path).unwrap(), config);
        assert_eq!(
            std::fs::read_dir(config_path.parent().unwrap())
                .unwrap()
                .count(),
            1
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn pi_old_model_controller_applies_once_to_a_temporary_config() {
        let data_dir = TempDir::new().unwrap();
        let (store, controller, action_id, config_path) = old_model_controller_fixture(
            data_dir.path(),
            RoutedModelFixture {
                agent: AgentKind::Pi,
                capabilities: SourceCapabilities::pi(),
                api: "openai-responses",
            },
            ".pi/agent/settings.json",
            r#"{"defaultProvider":"openai","defaultModel":"gpt-5.5"}"#,
        );
        let review = controller
            .prepare_auto_fix_burn_check_target(&store, &action_id)
            .unwrap();
        assert_eq!(review.current_value, "openai/gpt-5.5");
        assert_eq!(review.proposed_value, "openai/gpt-5.6-sol");
        let applied = controller
            .apply_prepared_burn_check_operation(&store, &review.prepared_operation_id)
            .unwrap();
        assert_eq!(
            controller
                .apply_prepared_burn_check_operation(&store, &review.prepared_operation_id)
                .unwrap(),
            applied
        );
        assert!(
            std::fs::read_to_string(config_path)
                .unwrap()
                .contains("gpt-5.6-sol")
        );
    }

    #[cfg(not(windows))]
    #[test]
    fn missing_cwd_keeps_the_finding_and_prompt_but_blocks_auto_fix_with_legacy_attribution() {
        use crate::remediation::{
            AutoFixAvailability, AutoFixUnavailableReason, BurnCheckTargetContext,
            PromptFixAvailability,
        };

        let data_dir = TempDir::new().unwrap();
        let config = r#"{"defaultProvider":"openai","defaultModel":"gpt-5.5"}"#;
        let (store, controller, _, config_path) = old_model_controller_fixture(
            data_dir.path(),
            RoutedModelFixture {
                agent: AgentKind::Pi,
                capabilities: SourceCapabilities::pi(),
                api: "openai-responses",
            },
            ".pi/agent/settings.json",
            config,
        );
        let list_target = || {
            let mut report = controller
                .list_burn_check_targets_with_home(
                    &store,
                    DetectorId::OldModelUsage,
                    BurnCheckTargetContext {
                        environment_key: "native".into(),
                        window: ReportWindow {
                            start_epoch: 1_900_000_000,
                            end_epoch: 2_100_000_000,
                        },
                    },
                    &data_dir.path().join("home"),
                )
                .unwrap();
            assert_eq!(report.targets.len(), 1);
            report.targets.pop().unwrap()
        };
        store
            .lock()
            .execute("UPDATE session SET cwd = NULL", [])
            .unwrap();
        let legacy_attribution = list_target();
        assert_eq!(
            legacy_attribution.prompt_fix,
            PromptFixAvailability::Available
        );
        let unavailable =
            AutoFixAvailability::Unavailable(AutoFixUnavailableReason::UnsupportedOrUnprovenTarget);
        assert_eq!(legacy_attribution.auto_fix, unavailable);
        store
            .lock()
            .execute(
                "UPDATE session_evidence SET effective_model_target_hash = NULL",
                [],
            )
            .unwrap();
        let unbound = list_target();
        assert_eq!(unbound.finding, legacy_attribution.finding);
        assert_eq!(unbound.prompt_fix, PromptFixAvailability::Available);
        assert_eq!(unbound.auto_fix, unavailable);
        assert_eq!(std::fs::read_to_string(config_path).unwrap(), config);
    }

    #[test]
    fn old_model_evaluation_defers_recurrence_and_keeps_cumulative_savings() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_attributed_model_turn(
            data_dir.path(),
            &store,
            "old-before-fix",
            101,
            101_000,
            "claude-opus-4-8",
        );
        publish_attributed_model_turn(
            data_dir.path(),
            &store,
            "fix",
            102,
            102_000,
            "claude-opus-5",
        );
        let definition = WatchDefinition {
            version: 1,
            prompt_action: false,
            detector: "old_model_usage".into(),
            canonical_identity: "identity".into(),
            source_format: "ClaudeJsonl".into(),
            workspace_key: None,
            workspace_relative_cwd: None,
            provider: Some("anthropic".into()),
            api: Some("messages".into()),
            old_model: Some("claude-opus-4-8".into()),
            replacement: Some("claude-opus-5".into()),
            resource: None,
            physical_target_key: Some("physical".into()),
            config_setting: Some("model".into()),
            config_expected_value: Some("claude-opus-4-8".into()),
            config_proposed_value: Some("claude-opus-5".into()),
            verification_method_revision: 1,
            remediation_policy_revision: Some(1),
            savings_method_revision: SAVINGS_METHOD_REVISION,
            pricing_revision: Some("test-pricing".into()),
            old_pricing: Some(antiburn_local::pricing::ModelPricing {
                input_cost_per_token: 2.0,
                output_cost_per_token: 0.0,
                cache_read_cost_per_token: 0.0,
                cache_write_cost_per_token: 0.0,
            }),
            replacement_pricing: Some(antiburn_local::pricing::ModelPricing {
                input_cost_per_token: 1.0,
                output_cost_per_token: 0.0,
                cache_read_cost_per_token: 0.0,
                cache_write_cost_per_token: 0.0,
            }),
            catalog_revision: Some(ReportCatalogs::default().revision),
            target_model: None,
            target_control: None,
        };
        rusqlite::Connection::open(crate::store::database_path(data_dir.path()))
            .unwrap()
            .execute(
                "INSERT INTO remediation (remediation_id, target_key, environment_key, agent,
                    scope_kind, scope_key, state, dirty_revision, evaluated_revision,
                    definition_json, result_json, created_at_epoch, updated_at_epoch,
                    effective_boundary_ms)
                 VALUES ('interval', 'target', 'native', 'claude-code', 'global', 'physical',
                    'watching', 1, 0, ?1,
                    '{\"version\":1,\"verification\":{\"status\":\"watching\"},\"savings\":{\"status\":\"pending\"}}',
                    100, 100, 100000)",
                [serde_json::to_string(&definition).unwrap()],
            )
            .unwrap();
        store
            .upsert_remediation_display_snapshot(&crate::store::RemediationDisplaySnapshot {
                remediation_id: "interval".into(),
                origin: "passive".into(),
                display_snapshot_json: serde_json::json!({
                    "version": 1,
                    "findingId": "target",
                    "display": {
                        "resourceKind": "model",
                        "resourceIdentity": "claude-opus-4-8",
                        "currentValue": "claude-opus-4-8",
                        "replacementValue": "claude-opus-5",
                        "scopeKind": "global",
                        "quantity": 1,
                        "quantityUnit": "turns",
                        "observationCount": 1,
                        "firstObservedAtMs": 101000,
                        "lastObservedAtMs": 101000,
                        "estimateMethod": "oldModelPriceDifference",
                        "verificationLimit": "freshEvidenceFromSameSourceAndTarget"
                    }
                })
                .to_string(),
                effective_boundary_ms: 100_000,
                verified_boundary_ms: None,
                recurred_boundary_ms: None,
            })
            .unwrap();

        let record = store.remediation("interval").unwrap().unwrap();
        assert!(
            crate::remediation::evaluate_dirty_remediation(data_dir.path(), &store, &record, 102)
                .unwrap()
        );
        let fixed = store.remediation("interval").unwrap().unwrap();
        assert_eq!(fixed.state, crate::store::RemediationState::Fixed);
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&fixed.result_json).unwrap()["observedAtMs"],
            102_000
        );

        store
            .lock()
            .execute(
                "UPDATE remediation SET dirty_revision = dirty_revision + 1 WHERE remediation_id = 'interval'",
                [],
            )
            .unwrap();
        let fixed_without_new_evidence = store.remediation("interval").unwrap().unwrap();
        assert!(
            crate::remediation::evaluate_dirty_remediation(
                data_dir.path(),
                &store,
                &fixed_without_new_evidence,
                102,
            )
            .unwrap()
        );
        let fixed_without_new_evidence = store.remediation("interval").unwrap().unwrap();
        assert_eq!(
            serde_json::from_str::<serde_json::Value>(&fixed_without_new_evidence.result_json)
                .unwrap()["verification"]["status"],
            "fixed"
        );

        publish_attributed_model_turn(
            data_dir.path(),
            &store,
            "more-savings",
            103,
            103_000,
            "claude-opus-5",
        );
        let fixed = store.remediation("interval").unwrap().unwrap();
        assert_eq!(fixed.verified_at_epoch, Some(102));
        assert!(fixed.updated_at_epoch >= 104);
        assert!(
            crate::remediation::evaluate_dirty_remediation(data_dir.path(), &store, &fixed, 103)
                .unwrap()
        );
        let cumulative = store.remediation("interval").unwrap().unwrap();
        let cumulative_result: serde_json::Value =
            serde_json::from_str(&cumulative.result_json).unwrap();
        assert_eq!(
            cumulative_result["savings"]["apiEquivalentCostAvoidedUsd"],
            20.0
        );
        assert_eq!(cumulative_result["verification"]["status"], "fixed");

        publish_attributed_model_turn(
            data_dir.path(),
            &store,
            "recurrence",
            104,
            104_000,
            "claude-opus-4-8",
        );
        let fixed = store.remediation("interval").unwrap().unwrap();
        assert_eq!(fixed.verified_at_epoch, Some(102));
        assert!(fixed.updated_at_epoch >= 104);
        let snapshot = old_model_remediation_evidence(
            data_dir.path(),
            &fixed,
            &definition,
            100_000,
            Some(102_000),
        )
        .unwrap();
        assert_eq!(snapshot.recurrence_ms, Some(104_000));
        assert!(
            crate::remediation::evaluate_dirty_remediation(data_dir.path(), &store, &fixed, 104)
                .unwrap()
        );
        let recurred = store.remediation("interval").unwrap().unwrap();
        let recurred_result: serde_json::Value =
            serde_json::from_str(&recurred.result_json).unwrap();
        assert_eq!(recurred.state, crate::store::RemediationState::Recurred);
        assert_eq!(recurred_result["observedAtMs"], 104_000);
        assert_eq!(
            recurred_result["savings"]["apiEquivalentCostAvoidedUsd"],
            20.0
        );
        let retained_contribution = store.remediation_contributions(1_000).unwrap();
        assert!(retained_contribution.is_empty());
        for session_id in ["old-before-fix", "fix", "more-savings", "recurrence"] {
            assert!(
                store
                    .delete_session(&SessionKey::new("native", "claude-code", session_id))
                    .unwrap()
                    .is_some()
            );
        }
        store
            .lock()
            .execute(
                "UPDATE remediation SET dirty_revision = dirty_revision + 1
                  WHERE remediation_id = 'interval'",
                [],
            )
            .unwrap();
        let retained = store.remediation("interval").unwrap().unwrap();
        assert!(
            crate::remediation::evaluate_dirty_remediation(
                data_dir.path(),
                &store,
                &retained,
                105,
            )
            .unwrap()
        );
        assert_eq!(
            store.remediation("interval").unwrap().unwrap().state,
            crate::store::RemediationState::Recurred
        );
        assert_eq!(
            store.remediation_contributions(1_000).unwrap(),
            retained_contribution
        );
    }

    fn publish_mcp_findings(
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        servers: &[&str],
    ) {
        publish_unused_resources(store, session_id, started_at_epoch, servers, &[]);
    }

    /// Publishes one session that loaded but never used every listed MCP
    /// server and skill.
    pub(crate) fn publish_unused_resources(
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        servers: &[&str],
        skills: &[&str],
    ) {
        publish_evidence_with_mutator(
            store,
            session_id,
            started_at_epoch,
            PublishedEvidence::Ready,
            1,
            |evidence| {
                let observed_at_ms = started_at_epoch.saturating_mul(1_000).saturating_add(1);
                evidence.time_range = EvidenceValue::Complete(SessionTimeRange {
                    first_ts_ms: observed_at_ms,
                    last_ts_ms: observed_at_ms,
                    timestamped_turns: 1,
                });
                let EvidenceValue::Complete(eligibility) = &mut evidence.eligibility else {
                    panic!("the Claude fixture must have complete eligibility");
                };
                eligibility.assistant_turns = 1;
                let EvidenceValue::Complete(sources) = &mut evidence.context_sources else {
                    panic!("the Claude fixture must have complete context sources");
                };
                let unused = || LoadedSource {
                    description: None,
                    configured: true,
                    available: true,
                    injected: true,
                    invoked: false,
                    token_count: None,
                    origin: EvidenceValue::Complete(SourceOrigin::User),
                };
                sources.mcp_coverage = EvidenceValue::Complete(());
                for server in servers {
                    sources.mcp_servers.insert((*server).to_owned(), unused());
                }
                if !skills.is_empty() {
                    sources.skill_coverage = EvidenceValue::Complete(());
                }
                for skill in skills {
                    sources.skills.insert((*skill).to_owned(), unused());
                }
            },
        );
    }

    fn publish_invoked_mcp(store: &Store, session_id: &str, started_at_epoch: i64, server: &str) {
        publish_evidence_with_mutator(
            store,
            session_id,
            started_at_epoch,
            PublishedEvidence::Ready,
            1,
            |evidence| {
                let observed_at_ms = started_at_epoch.saturating_mul(1_000).saturating_add(1);
                evidence.time_range = EvidenceValue::Complete(SessionTimeRange {
                    first_ts_ms: observed_at_ms,
                    last_ts_ms: observed_at_ms,
                    timestamped_turns: 1,
                });
                let EvidenceValue::Complete(eligibility) = &mut evidence.eligibility else {
                    panic!("the Claude fixture must have complete eligibility");
                };
                eligibility.assistant_turns = 1;
                let EvidenceValue::Complete(sources) = &mut evidence.context_sources else {
                    panic!("the Claude fixture must have complete context sources");
                };
                sources.mcp_coverage = EvidenceValue::Complete(());
                sources.mcp_servers.insert(
                    server.to_owned(),
                    LoadedSource {
                        description: None,
                        configured: true,
                        available: true,
                        injected: true,
                        invoked: true,
                        token_count: None,
                        origin: EvidenceValue::Unsupported,
                    },
                );
            },
        );
    }

    pub(crate) fn publish_reasoning_at_cwd(
        store: &Store,
        session_id: &str,
        started_at_epoch: i64,
        observed_at_ms: i64,
        cwd: &Path,
        effort: &str,
    ) {
        publish_evidence_with_mutators(
            store,
            session_id,
            started_at_epoch,
            PublishedEvidence::Ready,
            0,
            |session| session.cwd = Some(cwd.to_string_lossy().into_owned()),
            |evidence| {
                evidence.time_range = EvidenceValue::Complete(SessionTimeRange {
                    first_ts_ms: observed_at_ms,
                    last_ts_ms: observed_at_ms,
                    timestamped_turns: 2,
                });
                let EvidenceValue::Complete(eligibility) = &mut evidence.eligibility else {
                    panic!("the Claude fixture must have complete eligibility");
                };
                eligibility.assistant_turns = 2;
                let EvidenceValue::Complete(models) = &mut evidence.models else {
                    panic!("the Claude fixture must have complete model evidence");
                };
                models.effort_signal = SignalCoverage {
                    eligible_turns: 2,
                    present_turns: 2,
                };
                models.control_observations = vec![ModelControlObservation {
                    provider: Some("anthropic".into()),
                    api: Some("messages".into()),
                    model: "claude-opus-5".into(),
                    effort: Some(effort.into()),
                    speed: None,
                    last_ts_ms: observed_at_ms,
                    turns: TurnCounts {
                        main_loop: 2,
                        delegated: 0,
                    },
                }];
            },
        );
    }

    #[cfg(not(windows))]
    struct ReasoningFixture {
        agent: AgentKind,
        capabilities: SourceCapabilities,
        path: &'static str,
        config: &'static str,
        provider: &'static str,
        api: &'static str,
        model: &'static str,
        effort: &'static str,
    }

    #[cfg(not(windows))]
    fn publish_reasoning_for_agent(
        store: &Store,
        home: &Path,
        fixture: &ReasoningFixture,
        session_id: &str,
    ) {
        let workspace = home.join("workspace");
        std::fs::create_dir_all(&workspace).unwrap();
        store
            .replace_repositories(&[trusted_repository(&workspace, "workspace")])
            .unwrap();
        publish_evidence_for_agent(
            store,
            EvidenceFixture {
                agent: fixture.agent.slug(),
                capabilities: fixture.capabilities,
                session_id,
                started_at_epoch: 120,
                status: PublishedEvidence::Ready,
                turn_count: 0,
            },
            |session| session.cwd = Some(workspace.to_string_lossy().into_owned()),
            |evidence| {
                evidence.time_range = EvidenceValue::Complete(SessionTimeRange {
                    first_ts_ms: 120_000,
                    last_ts_ms: 120_000,
                    timestamped_turns: 2,
                });
                let EvidenceValue::Complete(eligibility) = &mut evidence.eligibility else {
                    panic!("the fixture must have complete eligibility");
                };
                eligibility.assistant_turns = 2;
                let EvidenceValue::Complete(models) = &mut evidence.models else {
                    panic!("the fixture must have complete model evidence");
                };
                models.effort_signal = SignalCoverage {
                    eligible_turns: 2,
                    present_turns: 2,
                };
                models.control_observations = vec![ModelControlObservation {
                    provider: Some(fixture.provider.into()),
                    api: Some(fixture.api.into()),
                    model: fixture.model.into(),
                    effort: Some(fixture.effort.into()),
                    speed: None,
                    last_ts_ms: 120_000,
                    turns: TurnCounts {
                        main_loop: 2,
                        delegated: 0,
                    },
                }];
            },
        );
        let key = SessionKey::new("native", fixture.agent.slug(), session_id);
        let evidence_json: String = store
            .lock()
            .query_row(
                "SELECT evidence_json FROM session_evidence
                  WHERE environment_key = 'native' AND agent = ?1 AND session_id = ?2",
                rusqlite::params![fixture.agent.slug(), session_id],
                |row| row.get(0),
            )
            .unwrap();
        let attribution = crate::remediation::publication_config_attribution_with_home(
            store,
            &key,
            PublishedEvidence::Ready,
            &evidence_json,
            home,
        )
        .unwrap();
        let reasoning = attribution.reasoning.expect("reasoning attribution");
        store
            .lock()
            .execute(
                "UPDATE session_evidence
                    SET effective_reasoning_target_hash = ?3,
                        effective_reasoning_scope = ?4,
                        effective_reasoning = ?5
                  WHERE environment_key = 'native' AND agent = ?1 AND session_id = ?2",
                rusqlite::params![
                    fixture.agent.slug(),
                    session_id,
                    reasoning.0,
                    reasoning.1,
                    reasoning.2
                ],
            )
            .unwrap();
    }

    fn requeue_without_source_change(store: &Store, session_id: &str) {
        store
            .lock()
            .execute(
                "UPDATE session_evidence SET status = 'pending'
                  WHERE environment_key = 'native' AND agent = 'claude-code'
                    AND session_id = ?1",
                [session_id],
            )
            .unwrap();
    }

    fn trusted_repository(root: &Path, key: &str) -> RepositoryRecord {
        RepositoryRecord {
            key: key.into(),
            repo_name: key.into(),
            full_name: format!("owner/{key}"),
            status: "accessible".into(),
            repo_root: Some(root.to_string_lossy().into_owned()),
            suspected_path: None,
            worktree_count: 1,
            session_count: 1,
            wsl_distro: None,
            enabled: true,
        }
    }

    fn finding_request() -> CurrentFindingsRequest {
        CurrentFindingsRequest {
            environment_key: "native".to_owned(),
            window: request().window,
            detector: DetectorId::UnusedMcpServers,
        }
    }

    #[test]
    fn current_finding_reads_evidence_and_analysis_from_one_snapshot() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_mcp_findings(&store, "snapshot", 120, &["server-a"]);
        let writer = Store::open(data_dir.path()).unwrap();
        let mut changed = false;

        let page = list_current_findings_on_snapshot(
            data_dir.path(),
            finding_request(),
            &mut || {
                if !changed {
                    change_source(&writer, "snapshot", &[]);
                    publish_mcp_findings(&writer, "snapshot", 120, &["server-b"]);
                    changed = true;
                }
            },
            &mut || {},
        )
        .unwrap();

        assert_eq!(page.findings.len(), 1);
        assert_eq!(page.findings[0].source_generation, 1);
        assert_eq!(
            page.findings[0].source_fingerprint.as_deref(),
            Some("sv1:snapshot")
        );
        assert_eq!(
            page.findings[0].processed_fingerprint.as_deref(),
            Some("sv1:snapshot")
        );
        assert_eq!(page.findings[0].parser_revision, PARSER_REVISION);
        assert_eq!(page.findings[0].analyzer_revision, ANALYZER_REVISION);
        assert_eq!(
            page.findings[0].evidence_schema_revision,
            EVIDENCE_SCHEMA_REVISION
        );
        assert_eq!(
            page.findings[0].metrics_schema_revision,
            METRICS_SCHEMA_REVISION
        );
        assert_eq!(
            page.findings[0].catalog_revision,
            ReportCatalogs::default().revision
        );
        assert_eq!(page.findings[0].started_at_epoch, 120);
        assert!(page.findings[0].workspace_candidate().is_none());
        let next = list_current_findings(data_dir.path(), finding_request()).unwrap();
        let antiburn_local::remediation::FindingCause::UnusedMcpServer { server, .. } =
            next.findings[0].finding.cause()
        else {
            panic!("the MCP detector must return an MCP cause");
        };
        assert_eq!(server, "server-b");
        assert!(next.findings[0].source_generation > page.findings[0].source_generation);
    }

    #[test]
    fn publication_does_not_enroll_resource_findings_without_target_proof() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_mcp_findings(&store, "historical", 120, &["server-a"]);
        let count: i64 = store
            .lock()
            .query_row("SELECT COUNT(*) FROM remediation", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn passive_and_controller_targets_share_the_longest_trusted_root_and_group_quantities() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        let parent = data_dir.path().join("work");
        let project = parent.join("project");
        let nested = project.join("src/module");
        std::fs::create_dir_all(&nested).unwrap();
        store
            .replace_repositories(&[
                trusted_repository(&parent, "parent"),
                trusted_repository(&project, "project"),
            ])
            .unwrap();

        publish_reasoning_at_cwd(&store, "first", 120, 120_000, &nested, "max");
        publish_reasoning_at_cwd(&store, "second", 121, 121_000, &nested, "max");
        let passive = store
            .lock()
            .query_row(
                "SELECT remediation_id, scope_kind, scope_key FROM remediation",
                [],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .unwrap();
        assert_eq!(passive.1, "project");
        assert_eq!(
            passive.2,
            crate::remediation::hashed_workspace_key(&store, &project.canonicalize().unwrap())
                .unwrap()
        );

        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());
        let listed = controller
            .list_burn_check_targets(
                &store,
                DetectorId::ModelOverthinking,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
            )
            .unwrap();
        assert_eq!(listed.targets.len(), 1);
        assert_eq!(
            listed.targets[0].watch.as_ref().unwrap().watch_id,
            passive.0
        );
        assert_eq!(listed.targets[0].occurrences, 2);
        assert_eq!(listed.targets[0].display.quantity, Some(4));
    }

    #[test]
    fn generic_corrections_revoke_fixed_proof_and_keep_recurred_attempts_closed() {
        for recur_before_correction in [false, true] {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            let project = data_dir.path().join("project");
            std::fs::create_dir(&project).unwrap();
            store
                .replace_repositories(&[trusted_repository(&project, "project")])
                .unwrap();

            publish_reasoning_at_cwd(&store, "baseline", 120, 120_000, &project, "max");
            let boundary_ms: i64 = store
                .lock()
                .query_row("SELECT effective_boundary_ms FROM remediation", [], |row| {
                    row.get(0)
                })
                .unwrap();
            let proof_start = boundary_ms.div_euclid(1_000).saturating_add(1);
            let proof_ms = proof_start.saturating_mul(1_000).saturating_add(1);
            publish_reasoning_at_cwd(&store, "proof", proof_start, proof_ms, &project, "medium");
            let proof_assessments = remediation_assessments(
                data_dir.path(),
                "native",
                "claude-code",
                DetectorId::ModelOverthinking,
                boundary_ms,
            )
            .unwrap();
            assert_eq!(proof_assessments.assessments.len(), 1);
            assert_eq!(
                proof_assessments.assessments[0].assessment,
                FindingAssessment::Clean
            );
            let dirty = store.next_dirty_remediation().unwrap().unwrap();
            assert!(
                crate::remediation::evaluate_dirty_remediation(
                    data_dir.path(),
                    &store,
                    &dirty,
                    proof_start,
                )
                .unwrap()
            );
            let fixed = store.remediation(&dirty.remediation_id).unwrap().unwrap();
            assert_eq!(
                fixed.state,
                crate::store::RemediationState::Fixed,
                "{}",
                fixed.result_json
            );
            assert_eq!(store.remediation_contributions(1_000).unwrap().len(), 1);

            let corrected_session = if recur_before_correction {
                let recurrence_start = proof_start.saturating_add(1);
                let recurrence_ms = recurrence_start.saturating_mul(1_000).saturating_add(1);
                publish_reasoning_at_cwd(
                    &store,
                    "recurrence",
                    recurrence_start,
                    recurrence_ms,
                    &project,
                    "max",
                );
                let dirty = store.next_dirty_remediation().unwrap().unwrap();
                assert!(
                    crate::remediation::evaluate_dirty_remediation(
                        data_dir.path(),
                        &store,
                        &dirty,
                        recurrence_start,
                    )
                    .unwrap()
                );
                assert_eq!(
                    store
                        .remediation(&dirty.remediation_id)
                        .unwrap()
                        .unwrap()
                        .state,
                    crate::store::RemediationState::Recurred
                );
                ("recurrence", recurrence_start, recurrence_ms, "medium")
            } else {
                ("proof", proof_start, proof_ms, "max")
            };
            requeue_without_source_change(&store, corrected_session.0);
            publish_reasoning_at_cwd(
                &store,
                corrected_session.0,
                corrected_session.1,
                corrected_session.2,
                &project,
                corrected_session.3,
            );

            let dirty = store.next_dirty_remediation().unwrap().unwrap();
            let terminal_state = dirty.state;
            assert!(
                crate::remediation::evaluate_dirty_remediation(
                    data_dir.path(),
                    &store,
                    &dirty,
                    corrected_session.1,
                )
                .unwrap()
            );
            let corrected = store.remediation(&dirty.remediation_id).unwrap().unwrap();
            let result: serde_json::Value = serde_json::from_str(&corrected.result_json).unwrap();
            assert_eq!(corrected.state, terminal_state);
            if terminal_state == crate::store::RemediationState::Recurred {
                assert_eq!(result["verification"]["status"], "recurred");
                assert!(store.remediation_contributions(1_000).unwrap().is_empty());
            } else {
                assert_eq!(result["verification"]["status"], "verificationUnavailable");
                assert!(store.remediation_contributions(1_000).unwrap().is_empty());
            }
        }
    }

    #[test]
    fn controller_action_creates_a_distinct_attempt_from_publication() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        let project = data_dir.path().join("project");
        std::fs::create_dir(&project).unwrap();
        store
            .replace_repositories(&[trusted_repository(&project, "project")])
            .unwrap();
        publish_reasoning_at_cwd(&store, "joined", 120, 120_000, &project, "max");
        let passive_id: String = store
            .lock()
            .query_row("SELECT remediation_id FROM remediation", [], |row| {
                row.get(0)
            })
            .unwrap();
        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());

        let listed = controller
            .list_burn_check_targets(
                &store,
                DetectorId::ModelOverthinking,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
            )
            .unwrap();
        assert_eq!(listed.targets.len(), 1);
        assert_eq!(
            listed.targets[0].watch.as_ref().unwrap().watch_id,
            passive_id
        );

        let action = controller
            .copy_prompt_fix_burn_check_target(&store, &listed.targets[0].action_id)
            .unwrap();
        assert!(action.prompt.contains("Remediation reference: ABR-"));
        assert_eq!(
            action.prompt.matches("Remediation reference: ABR-").count(),
            1
        );
        let action_id = action.watch.as_ref().unwrap().watch_id.clone();
        assert_ne!(action_id, passive_id);
        assert_eq!(
            action.watch.as_ref().unwrap().origin,
            crate::remediation::RemediationOrigin::Action
        );
        assert_eq!(
            store.remediation(&passive_id).unwrap().unwrap().state,
            crate::store::RemediationState::Watching
        );
        assert_eq!(
            store.remediation(&action_id).unwrap().unwrap().state,
            crate::store::RemediationState::WaitingForPromptUse
        );
        assert!(
            store
                .remediation(&action_id)
                .unwrap()
                .unwrap()
                .prompt_group_id
                .is_none()
        );
        let count: i64 = store
            .lock()
            .query_row("SELECT COUNT(*) FROM remediation", [], |row| row.get(0))
            .unwrap();
        assert_eq!(count, 2);
    }

    #[test]
    fn check_prompt_batch_revalidates_and_records_all_selected_targets() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_mcp_findings(&store, "first", 120, &["server-a", "server-b"]);
        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());
        let listed = controller
            .list_burn_check_targets(
                &store,
                DetectorId::UnusedMcpServers,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
            )
            .unwrap();
        let action_ids = listed
            .targets
            .iter()
            .map(|target| target.action_id.clone())
            .collect::<Vec<_>>();
        let resources = listed
            .targets
            .iter()
            .filter_map(|target| target.finding.facts.labels.first())
            .collect::<Vec<_>>();

        let prompt = controller
            .copy_prompt_fix_burn_check_targets(&store, &action_ids)
            .unwrap()
            .prompt;

        assert!(prompt.contains("Unused targets"));
        assert_eq!(prompt.matches("Remediation reference: ABR-").count(), 2);
        for resource in resources {
            assert!(prompt.contains(resource), "{prompt}");
        }
        assert_eq!(
            store
                .lock()
                .query_row("SELECT COUNT(*) FROM remediation", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            2
        );
        let groups: Vec<Option<String>> = store
            .lock()
            .prepare(
                "SELECT prompt_group_id FROM remediation
                  WHERE origin = 'action' ORDER BY remediation_id",
            )
            .unwrap()
            .query_map([], |row| row.get(0))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(groups.len(), 2);
        assert!(groups.iter().all(Option::is_none));
        assert_eq!(
            controller.copy_prompt_fix_burn_check_targets(&store, &[]),
            Err(crate::remediation::ControllerError::CheckPromptUnavailable)
        );
    }

    #[test]
    fn resource_prompt_has_an_exact_attempt_marker_without_verification_claims() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_mcp_findings(&store, "baseline", 120, &["server-a"]);
        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());
        let listed = controller
            .list_burn_check_targets(
                &store,
                DetectorId::UnusedMcpServers,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
            )
            .unwrap();
        let action = controller
            .copy_prompt_fix_burn_check_target(&store, &listed.targets[0].action_id)
            .unwrap();
        assert!(action.watch.is_some());
        assert_eq!(
            action.prompt.matches("Remediation reference: ABR-").count(),
            1
        );
        assert_eq!(
            store
                .lock()
                .query_row("SELECT COUNT(*) FROM remediation", [], |row| row
                    .get::<_, i64>(0))
                .unwrap(),
            1
        );
        assert!(store.remediation_contributions(1_000).unwrap().is_empty());
    }

    #[cfg(not(windows))]
    #[test]
    fn reasoning_targets_list_and_prepare_for_supported_agents() {
        let cases = [
            ReasoningFixture {
                agent: AgentKind::Claude,
                capabilities: SourceCapabilities::claude(),
                path: ".claude/settings.json",
                config: r#"{"model":"claude-opus-5","effortLevel":"max"}"#,
                provider: "anthropic",
                api: "messages",
                model: "claude-opus-5",
                effort: "max",
            },
            ReasoningFixture {
                agent: AgentKind::Codex,
                capabilities: SourceCapabilities::codex(),
                path: ".codex/config.toml",
                config: "model = \"gpt-5.6-sol\"\nmodel_reasoning_effort = \"xhigh\"\n",
                provider: "openai",
                api: "responses",
                model: "gpt-5.6-sol",
                effort: "xhigh",
            },
            ReasoningFixture {
                agent: AgentKind::Pi,
                capabilities: SourceCapabilities::pi(),
                path: ".pi/agent/settings.json",
                config: r#"{"defaultProvider":"openai","defaultModel":"gpt-5.6","defaultThinkingLevel":"max"}"#,
                provider: "openai",
                api: "openai-responses",
                model: "gpt-5.6",
                effort: "max",
            },
        ];

        for case in cases {
            let data_dir = TempDir::new().unwrap();
            let home = data_dir.path().join("home");
            let config_path = home.join(case.path);
            std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
            std::fs::write(&config_path, case.config).unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_reasoning_for_agent(&store, &home, &case, "reasoning");
            let controller =
                crate::remediation::RemediationController::new(data_dir.path().to_owned());
            let listed = controller
                .list_burn_check_targets_with_home(
                    &store,
                    DetectorId::ModelOverthinking,
                    crate::remediation::BurnCheckTargetContext {
                        environment_key: "native".into(),
                        window: request().window,
                    },
                    &home,
                )
                .unwrap();

            assert_eq!(listed.targets.len(), 1, "{:?}", case.agent);
            assert_eq!(
                listed.targets[0].auto_fix,
                crate::remediation::AutoFixAvailability::Available,
                "{:?}",
                case.agent
            );
            let review = controller
                .prepare_auto_fix_burn_check_target(&store, &listed.targets[0].action_id)
                .unwrap();
            assert_eq!(
                review.setting,
                crate::remediation::AutoFixSetting::Reasoning
            );
            assert_eq!(review.current_value, case.effort);
            assert_eq!(review.proposed_value, "medium");
            let applied = controller
                .apply_prepared_burn_check_operation(&store, &review.prepared_operation_id)
                .unwrap();
            assert_eq!(
                controller
                    .apply_prepared_burn_check_operation(&store, &review.prepared_operation_id)
                    .unwrap(),
                applied
            );
            assert!(
                std::fs::read_to_string(&config_path)
                    .unwrap()
                    .contains("medium")
            );
        }
    }

    #[cfg(not(windows))]
    #[test]
    fn any_active_action_watch_blocks_a_second_auto_fix() {
        let data_dir = TempDir::new().unwrap();
        let home = data_dir.path().join("home");
        let case = ReasoningFixture {
            agent: AgentKind::Pi,
            capabilities: SourceCapabilities::pi(),
            path: ".pi/agent/settings.json",
            config: r#"{"defaultProvider":"openai","defaultModel":"gpt-5.6","defaultThinkingLevel":"max"}"#,
            provider: "openai",
            api: "openai-responses",
            model: "gpt-5.6",
            effort: "max",
        };
        let config_path = home.join(case.path);
        std::fs::create_dir_all(config_path.parent().unwrap()).unwrap();
        std::fs::write(&config_path, case.config).unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_reasoning_for_agent(&store, &home, &case, "reasoning");
        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());
        let initial = controller
            .list_burn_check_targets_with_home(
                &store,
                DetectorId::ModelOverthinking,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
                &home,
            )
            .unwrap();
        controller
            .copy_prompt_fix_burn_check_target(&store, &initial.targets[0].action_id)
            .unwrap();
        let listed = controller
            .list_burn_check_targets_with_home(
                &store,
                DetectorId::ModelOverthinking,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
                &home,
            )
            .unwrap();
        assert_eq!(
            listed.targets[0].auto_fix,
            crate::remediation::AutoFixAvailability::Unavailable(
                crate::remediation::AutoFixUnavailableReason::ActiveWatch
            )
        );
        assert!(
            !std::fs::read_to_string(config_path)
                .unwrap()
                .contains("medium")
        );
    }

    #[test]
    fn current_findings_bound_no_match_session_scans_and_continue() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        for index in 0..=CURRENT_FINDING_SESSION_SCAN_BUDGET {
            publish_ready(&store, &format!("no-match-{index:03}"), 120);
        }
        publish_mcp_findings(&store, "older-finding", 110, &["server-a"]);
        let mut first_scan_count = 0;
        // Unused MCP Servers now consults per-turn source evidence (PR 1),
        // so every scanned session probes turn evidence at least once.
        let mut turn_probes = 0;

        let first = list_current_findings_on_snapshot(
            data_dir.path(),
            finding_request(),
            &mut || first_scan_count += 1,
            &mut || turn_probes += 1,
        )
        .unwrap();

        assert!(first.findings.is_empty());
        assert_eq!(first_scan_count, CURRENT_FINDING_SESSION_SCAN_BUDGET + 1);
        assert!(first.truncated);
        assert!(turn_probes > 0);

        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());
        let prompt = controller
            .copy_prompt_fix_burn_check(
                &store,
                DetectorId::UnusedMcpServers,
                crate::remediation::BurnCheckTargetContext {
                    environment_key: "native".into(),
                    window: request().window,
                },
            )
            .unwrap();
        assert!(prompt.prompt.contains("Resource: \"server-a\""));
        assert!(
            !prompt
                .prompt
                .contains("/home/avery/.claude/older-finding.jsonl")
        );

        let assessments = remediation_assessments(
            data_dir.path(),
            "native",
            "claude-code",
            DetectorId::UnusedMcpServers,
            -1,
        )
        .unwrap();
        assert_eq!(
            assessments.assessments.len(),
            CURRENT_FINDING_SESSION_SCAN_BUDGET
        );
        assert!(assessments.truncated);
    }

    #[test]
    fn check_level_prompt_requires_a_failed_check_but_allows_current_targets() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        let controller = crate::remediation::RemediationController::new(data_dir.path().to_owned());
        let context = crate::remediation::BurnCheckTargetContext {
            environment_key: "native".into(),
            window: request().window,
        };
        assert_eq!(
            controller.copy_prompt_fix_burn_check(
                &store,
                DetectorId::UnusedMcpServers,
                context.clone()
            ),
            Err(crate::remediation::ControllerError::CheckPromptUnavailable)
        );

        publish_mcp_findings(&store, "current-finding", 120, &["server-a"]);
        let prompt = controller
            .copy_prompt_fix_burn_check(&store, DetectorId::UnusedMcpServers, context)
            .unwrap();
        assert!(prompt.prompt.contains("server-a"));
    }

    #[test]
    fn non_token_detector_skips_turn_evidence_during_listing_and_revalidation() {
        // Unused MCP Servers, Unused Built-In Tools, and Unused Skills now
        // consult per-turn source evidence (see the request below for a
        // detector that still does not). Model Overthinking never reads a
        // session's initial-context breakdown, so its turn probe must stay
        // at zero.
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_reasoning_at_cwd(
            &store,
            "target",
            120,
            120_000,
            Path::new("/synthetic/project"),
            "max",
        );
        let mut turn_probes = 0;
        let overthinking_request = CurrentFindingsRequest {
            environment_key: "native".to_owned(),
            window: request().window,
            detector: DetectorId::ModelOverthinking,
        };

        let page = list_current_findings_on_snapshot(
            data_dir.path(),
            overthinking_request,
            &mut || {},
            &mut || turn_probes += 1,
        )
        .unwrap();
        assert_eq!(page.findings.len(), 1);
        assert_eq!(turn_probes, 0);

        assert!(
            revalidate_current_finding_on_snapshot(data_dir.path(), &page.findings[0], &mut || {
                turn_probes += 1
            },)
            .unwrap()
        );
        assert_eq!(turn_probes, 0);
    }

    #[test]
    fn token_detectors_now_consult_turn_evidence_during_listing_and_revalidation() {
        // Decision 1/PR 1 widened the token-burn source-evidence path to
        // the three prefix-burn detectors, so listing and revalidation now
        // probe turn evidence for Unused MCP Servers too.
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_mcp_findings(&store, "target", 120, &["target-server"]);
        let mut turn_probes = 0;

        let page = list_current_findings_on_snapshot(
            data_dir.path(),
            finding_request(),
            &mut || {},
            &mut || turn_probes += 1,
        )
        .unwrap();
        assert_eq!(page.findings.len(), 1);
        assert!(turn_probes > 0);

        turn_probes = 0;
        assert!(
            revalidate_current_finding_on_snapshot(data_dir.path(), &page.findings[0], &mut || {
                turn_probes += 1
            },)
            .unwrap()
        );
        assert!(turn_probes > 0);
    }

    #[test]
    fn incomplete_resource_evidence_cannot_verify_a_remediation() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_invoked_mcp(&store, "clean", 121, "server-a");

        let assessments = remediation_assessments(
            data_dir.path(),
            "native",
            "claude-code",
            DetectorId::UnusedMcpServers,
            -1,
        )
        .unwrap();

        assert_eq!(assessments.assessments.len(), 1);
        assert_eq!(
            assessments.assessments[0].assessment,
            FindingAssessment::Unavailable(
                antiburn_local::remediation::FindingUnavailableReason::IncompleteEvidence
            )
        );
        assert!(!assessments.assessments[0].clean_for_verification);
    }

    #[test]
    fn current_findings_reject_changed_generations_and_pending_evidence() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_mcp_findings(&store, "current", 120, &["current-server"]);
        publish_mcp_findings(&store, "changed", 121, &["changed-server"]);
        change_source(&store, "changed", &[]);
        publish_mcp_findings(&store, "pending", 122, &["pending-server"]);
        change_source(&store, "pending", &["claude-code"]);

        let page = list_current_findings(data_dir.path(), finding_request()).unwrap();

        assert_eq!(page.findings.len(), 1);
        assert_eq!(page.findings[0].session_id, "current");
        assert!(!page.truncated);
    }

    #[test]
    fn revalidation_requires_the_exact_detector_cause() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        publish_mcp_findings(&store, "target", 120, &["target-server"]);
        publish_mcp_findings(&store, "other", 121, &["other-server"]);
        let page = list_current_findings(data_dir.path(), finding_request()).unwrap();
        let target = page
            .findings
            .iter()
            .find(|finding| finding.session_id == "target")
            .unwrap();
        let other = page
            .findings
            .iter()
            .find(|finding| finding.session_id == "other")
            .unwrap();

        assert!(revalidate_current_finding(data_dir.path(), target).unwrap());
        let mut wrong_cause = target.clone();
        wrong_cause.finding = other.finding.clone();
        assert!(!revalidate_current_finding(data_dir.path(), &wrong_cause).unwrap());
    }

    #[test]
    fn cohort_query_uses_the_insights_window_index() {
        let data_dir = TempDir::new().unwrap();
        let _store = Store::open(data_dir.path()).unwrap();
        let connection = open_read_only(data_dir.path(), REPORT_BUSY_TIMEOUT).unwrap();
        let sql = format!("EXPLAIN QUERY PLAN {COHORT_SQL}");
        let mut statement = connection.prepare(&sql).unwrap();
        let details = statement
            .query_map(
                named_params![
                    ":environment_key": "native",
                    ":window_start": 100,
                    ":window_end": 200,
                    ":parser_revision": PARSER_REVISION,
                    ":analyzer_revision": ANALYZER_REVISION,
                    ":evidence_schema_revision": EVIDENCE_SCHEMA_REVISION,
                    ":metrics_schema_revision": METRICS_SCHEMA_REVISION,
                ],
                |row| row.get::<_, String>(3),
            )
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();

        assert!(
            details
                .iter()
                .any(|detail| detail.contains("session_insights_window")),
            "query plan did not use the Insights window index: {details:?}"
        );
        assert!(
            details
                .iter()
                .all(|detail| !detail.contains("USE TEMP B-TREE FOR ORDER BY")),
            "query plan used a temporary sort: {details:?}"
        );
    }

    #[test]
    fn token_turn_query_uses_the_session_index_without_a_temporary_sort() {
        let data_dir = TempDir::new().unwrap();
        let _store = Store::open(data_dir.path()).unwrap();
        let connection = open_read_only(data_dir.path(), REPORT_BUSY_TIMEOUT).unwrap();
        let mut statement = connection
            .prepare(&format!("EXPLAIN QUERY PLAN {TOKEN_BURN_TURNS_SQL}"))
            .unwrap();
        let details = statement
            .query_map(params!["native", "claude-code", "session", 1], |row| {
                row.get::<_, String>(3)
            })
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();

        assert!(
            details.iter().any(
                |detail| detail.contains("USING INDEX turn_assistant_session")
                    && detail.contains("environment_key=?")
                    && detail.contains("agent=?")
                    && detail.contains("session_id=?")
                    && detail.contains("claim_fence=?")
            ),
            "query plan did not constrain the assistant session index: {details:?}"
        );
        assert!(
            details
                .iter()
                .all(|detail| !detail.contains("USE TEMP B-TREE FOR ORDER BY")),
            "query plan used a temporary sort: {details:?}"
        );
    }

    fn change_source(store: &Store, session_id: &str, evidence_agents: &[&str]) {
        let changed = session(session_id, 150, &format!("sv2:{session_id}"));
        store
            .upsert_sessions(std::slice::from_ref(&changed), evidence_agents)
            .unwrap();
    }

    mod concurrency {
        use super::*;

        #[test]
        fn reports_share_turn_reductions_until_another_connection_commits() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_evidence_with_turns(&store, "ready", 120, PublishedEvidence::Ready, 3);
            let cache = ReportCache::default();
            let reduce = || {
                let mut probes = 0;
                let report = reduce_with_selection_on_snapshot(
                    data_dir.path(),
                    request(),
                    ReportRead {
                        after_denominator: &mut || {},
                        cache: Some(&cache),
                    },
                    &AtomicBool::new(false),
                    &mut || probes += 1,
                    None,
                    DetectorSelection::all(),
                )
                .unwrap();
                (report, probes)
            };
            let (cold, cold_probes) = reduce();
            let (warm, warm_probes) = reduce();
            assert_eq!(cold, warm);
            assert!(cold_probes > warm_probes);
            publish_ready(&store, "another", 140);
            let (changed, probes) = reduce();
            assert_eq!(changed.report.assessed_sessions, 2);
            assert!(probes >= cold_probes);
        }

        #[test]
        fn report_pins_one_snapshot_without_blocking_the_writer() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_ready(&store, "before", 120);
            let writer = Store::open(data_dir.path()).unwrap();
            let (release_tx, release_rx) = mpsc::channel();
            let (committed_tx, committed_rx) = mpsc::channel();
            let writer_thread = thread::spawn(move || {
                release_rx.recv().unwrap();
                publish_ready(&writer, "during", 130);
                committed_tx.send(()).unwrap();
            });
            let mut release_tx = Some(release_tx);

            let first = reduce_on_snapshot(
                data_dir.path(),
                request(),
                &mut || {
                    release_tx.take().unwrap().send(()).unwrap();
                    committed_rx
                        .recv_timeout(REPORT_BUSY_TIMEOUT)
                        .expect("the writer must commit while the reader holds its snapshot");
                },
                &AtomicBool::new(false),
            )
            .unwrap();
            writer_thread.join().unwrap();

            assert_eq!(first.context.coverage.discovered, 1);
            assert_eq!(first.assessed_sessions, 1);
            let second = reduce_on_snapshot(
                data_dir.path(),
                request(),
                &mut || {},
                &AtomicBool::new(false),
            )
            .unwrap();
            assert_eq!(second.context.coverage.discovered, 2);
            assert_eq!(second.assessed_sessions, 2);
        }

        #[tokio::test]
        async fn async_entry_point_reduces_inside_a_blocking_task() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_ready(&store, "ready", 120);

            let report = reduce_report(
                data_dir.path().to_path_buf(),
                request(),
                Arc::new(AtomicBool::new(false)),
            )
            .await
            .unwrap();

            assert_eq!(report.report.context.coverage.discovered, 1);
            assert_eq!(report.report.assessed_sessions, 1);
            assert!(report.evidence_settled);
        }

        #[tokio::test]
        async fn unknown_start_pending_evidence_keeps_the_snapshot_unsettled() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            store
                .upsert_sessions(&[session("pending", 120, "sv1:pending")], &["claude-code"])
                .unwrap();

            let report = reduce_report(
                data_dir.path().to_path_buf(),
                request(),
                Arc::new(AtomicBool::new(false)),
            )
            .await
            .unwrap();

            assert_eq!(report.report.context.coverage.unknown_start, 1);
            assert!(!report.evidence_settled);
        }

        #[tokio::test]
        async fn a_backed_off_session_counts_as_deferred_until_its_next_attempt() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_ready(&store, "ready", 120);
            store
                .upsert_sessions(&[session("live", 130, "sv1:live")], &["claude-code"])
                .unwrap();
            let claim = store
                .claim_next_evidence(&["claude-code"], 10, 60)
                .unwrap()
                .unwrap();
            assert_eq!(claim.key.session_id, "live");
            assert!(
                store
                    .fail_evidence(
                        &claim,
                        EvidenceFailure::Retry {
                            next_attempt_at_epoch: 230,
                            counts_as_attempt: true,
                        },
                        "source_changed",
                    )
                    .unwrap()
            );

            let backed_off = reduce_report(
                data_dir.path().to_path_buf(),
                request(),
                Arc::new(AtomicBool::new(false)),
            )
            .await
            .unwrap();
            assert_eq!(backed_off.pending_evidence, 1);
            assert_eq!(backed_off.deferred_evidence, 1);
            assert!(!backed_off.evidence_settled);

            let due = reduce_report(
                data_dir.path().to_path_buf(),
                ReportRequest {
                    computed_at_epoch: 230,
                    ..request()
                },
                Arc::new(AtomicBool::new(false)),
            )
            .await
            .unwrap();
            assert_eq!(due.pending_evidence, 1);
            assert_eq!(due.deferred_evidence, 0);
        }
    }

    mod resource_assessment_integration {
        use super::*;

        #[cfg(windows)]
        #[test]
        fn session_cwd_matches_the_verbatim_repository_root() {
            let roots = vec![
                PathBuf::from(r"\\?\C:\Users\avery\project"),
                PathBuf::from(r"\\?\C:\Users\avery\project\nested"),
            ];
            let cwd = Path::new(r"c:\Users\Avery\project\nested\src");
            assert_eq!(
                trusted_repository_for_cwd(cwd, &roots),
                Some(roots[1].as_path()),
            );
        }

        #[cfg(unix)]
        #[test]
        fn repository_attribution_does_not_follow_a_cwd_symlink() {
            let temp = TempDir::new().unwrap();
            let home = temp.path();
            let root = home.join("project");
            std::fs::create_dir(&root).unwrap();
            let alias = home.join("alias");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            assert_eq!(
                canonical_resource_cwd(&alias, Some(home), &HashSet::new(), || true),
                None,
            );
        }

        #[test]
        fn stale_grants_stop_canonical_resource_fallback_before_probing() {
            let temp = TempDir::new().unwrap();
            let home = temp.path();
            let cwd = home.join("Documents/project");
            std::fs::create_dir_all(&cwd).unwrap();
            let store = Store::open(home).unwrap();
            store.grant_dir("Documents").unwrap();
            let snapshot = store.repository_policy_snapshot().unwrap();
            let reader = open_read_only(home, REPORT_BUSY_TIMEOUT).unwrap();
            let current =
                || read_repository_policy_generation(&reader).unwrap() == snapshot.generation;
            assert!(
                canonical_resource_cwd(&cwd, Some(home), &snapshot.granted_dirs, current).is_some()
            );
            store.revoke_dir_grant("Documents").unwrap();
            assert!(
                canonical_resource_cwd(&cwd, Some(home), &snapshot.granted_dirs, current).is_none()
            );
        }

        #[test]
        fn the_report_window_adds_current_config_candidates_to_the_resource_assessment() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_ready(&store, "ready", 120);
            let home = data_dir.path().join("home");
            std::fs::create_dir(&home).unwrap();
            std::fs::write(
                home.join(".claude.json"),
                r#"{"mcpServers":{"docs":{"command":"docs"}}}"#,
            )
            .unwrap();

            let reduced = reduce_with_state_on_snapshot(
                data_dir.path(),
                request(),
                &mut || {},
                &AtomicBool::new(false),
                &mut || {},
                Some(&home),
            )
            .unwrap();

            let assessment = reduced
                .resources
                .detector(DetectorId::UnusedMcpServers)
                .unwrap();
            assert_eq!(assessment.candidate_count, 1);
            assert_eq!(assessment.unused_count, 1);
            assert_eq!(assessment.targets[0].canonical_name, "docs");
            let payload = crate::dto::ChecksReportPayload::from_reduced_report(&reduced);
            let category = &payload.categories[DetectorId::UnusedMcpServers.index()];
            assert_eq!(category.finding, 1);
            assert_eq!(category.clean, 0);
            assert_eq!(category.unavailable, 0);
            assert_eq!(category.agents, vec!["claude-code"]);
            assert_eq!(category.estimated_token_burn_basis_points, Some(500));
        }

        #[test]
        fn a_disabled_resource_check_does_not_assess_or_publish_its_candidates() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_ready(&store, "ready", 120);
            let home = data_dir.path().join("home");
            std::fs::create_dir(&home).unwrap();
            std::fs::write(
                home.join(".claude.json"),
                r#"{"mcpServers":{"docs":{"command":"docs"}}}"#,
            )
            .unwrap();
            let selection = DetectorSelection::from_enabled([DetectorId::SessionsOverDepth]);

            let reduced = reduce_with_selection_on_snapshot(
                data_dir.path(),
                request(),
                ReportRead {
                    after_denominator: &mut || {},
                    cache: None,
                },
                &AtomicBool::new(false),
                &mut || {},
                Some(&home),
                selection,
            )
            .unwrap();

            assert!(
                reduced
                    .resources
                    .detector(DetectorId::UnusedMcpServers)
                    .is_none()
            );
            let payload = crate::dto::ChecksReportPayload::from_reduced_report(&reduced);
            assert_eq!(payload.categories.len(), 1);
            assert_eq!(
                payload.categories[0].id,
                crate::dto::BurnCheckDetectorId::SessionsOverDepth
            );
        }

        #[test]
        fn an_empty_selection_keeps_coverage_without_claiming_any_check_result() {
            let data_dir = TempDir::new().unwrap();
            let store = Store::open(data_dir.path()).unwrap();
            publish_ready(&store, "ready", 120);

            let reduced = reduce_with_selection_on_snapshot(
                data_dir.path(),
                request(),
                ReportRead {
                    after_denominator: &mut || {},
                    cache: None,
                },
                &AtomicBool::new(false),
                &mut || {},
                None,
                DetectorSelection::none(),
            )
            .unwrap();

            assert_eq!(reduced.report.context.coverage.discovered, 1);
            assert!(
                reduced
                    .report
                    .detectors
                    .iter()
                    .all(|counts| *counts == Default::default())
            );
            let payload = crate::dto::ChecksReportPayload::from_reduced_report(&reduced);
            assert!(payload.categories.is_empty());
            assert_eq!(payload.estimated_token_burn_basis_points, None);
        }
    }

    mod cancellation;

    mod fingerprint_integration_tests;

    mod population;

    #[test]
    fn report_keeps_gap_maps_and_examples_bounded() {
        let data_dir = TempDir::new().unwrap();
        let store = Store::open(data_dir.path()).unwrap();
        for index in 0..10 {
            publish_ready(&store, &format!("ready-{index}"), 120 + index);
        }

        let report = reduce_on_snapshot(
            data_dir.path(),
            request(),
            &mut || {},
            &AtomicBool::new(false),
        )
        .unwrap();

        assert!(report.capability_gaps.len() <= 9);
        assert!(report.capability_gap_examples.len() <= 9);
        assert!(
            report
                .capability_gap_examples
                .values()
                .map(Vec::len)
                .sum::<usize>()
                <= 9 * antiburn_local::insights::MAX_EXAMPLES_PER_DETECTOR
        );
    }
}
