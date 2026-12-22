//! Keep scan progress and persisted agent counts consistent across slices.

use super::*;

/// Track changes to the owner's keyed outcomes without walking all sessions on each tick.
#[derive(Default)]
pub(super) struct AdmittedCounts(BTreeMap<String, usize>);

impl AdmittedCounts {
    pub(super) fn set(&mut self, key: &SessionKey, previous: bool, accepted: bool) {
        if previous != accepted {
            let count = self.0.entry(key.agent.clone()).or_default();
            if accepted {
                *count += 1;
            } else {
                *count -= 1;
            }
        }
    }

    pub(super) fn publish(&self, status: &mut ScanStatus, gate: &GateCounts) {
        for row in &mut status.found_by_agent {
            row.sessions = self.0.get(&row.agent).copied().unwrap_or_default();
        }
        status.sessions = status.found_by_agent.iter().map(|row| row.sessions).sum();
        status.gate = Some(read_gate_counts(gate, status.sessions));
    }
}

/// The selected-source view counts aliases once and includes earlier committed slices.
pub(super) fn indexed_totals(
    store: &Store,
    cutoff: i64,
) -> anyhow::Result<Vec<(String, i64, Option<i64>)>> {
    let connection = store.lock();
    let mut statement = connection.prepare(
        "SELECT agent, COUNT(*), MAX(updated_at_epoch) FROM current_session
         WHERE COALESCE(updated_at_epoch, 0) >= ?1 GROUP BY agent",
    )?;
    let rows = statement.query_map([cutoff], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

/// Recover the counts after restart, even if the last scan stopped before bookkeeping.
pub(crate) fn restore_indexed_counts(status: &mut ScanStatus, store: &Store) -> anyhow::Result<()> {
    if status.phase == ScanPhase::Idle && !status.running {
        let totals = indexed_totals(store, current_window_cutoff(unix_now()))?;
        if totals.is_empty() {
            return Ok(());
        }
        status.found_by_agent = AgentKind::ALL
            .iter()
            .map(|agent| AgentFoundCount {
                agent: agent.slug().to_owned(),
                sessions: 0,
                done: false,
            })
            .collect();
        apply_admitted_agent_counts(&mut status.found_by_agent, &totals);
        status.sessions = status.found_by_agent.iter().map(|row| row.sessions).sum();
    }
    Ok(())
}

/// The current-session view counts a session only once even when the live
/// probe, header, and message pages all return it. Partial slices update the
/// progress row but never replace a completed scan's saved total.
pub(super) async fn save_totals(
    app: &AppHandle,
    incremental: &IncrementalAdmission<'_>,
    described: &Described,
    trigger: &ScanTrigger,
    full: bool,
    result: Option<&OpenCodeResult>,
    now: i64,
) -> anyhow::Result<usize> {
    let controller = app.state::<ScanController>();
    let records = &described.records;
    if incremental.io.cancelled()
        || described.superseded_project_deferrals.is_some()
        || matches!(trigger, ScanTrigger::SourceRefresh { .. })
    {
        return Ok(records.len());
    }
    let indexed = if full {
        Some(
            incremental
                .store_operation("scan_indexed_totals", move |store| {
                    indexed_totals(&store, current_window_cutoff(now))
                })
                .await?,
        )
    } else {
        None
    };
    let mut totals = completed_totals(records, indexed.as_deref(), result);
    let mut progress = None;
    if let Some(OpenCodeResult::History(history, _)) = result {
        let (count, cursor) = if let Some(indexed) = &indexed {
            indexed
                .iter()
                .find(|row| row.0 == AgentKind::OpenCode.slug())
                .map_or((0, None), |row| (row.1, row.2))
        } else {
            incremental
                .store_operation("opencode_scan_total", move |store| {
                    opencode_schedule::current_total(&store, current_window_cutoff(now))
                })
                .await?
        };
        if history.range_complete() {
            totals.push((AgentKind::OpenCode.slug().to_owned(), count, cursor));
        }
        progress = Some((count as usize, history.range_complete()));
    }
    if !totals.is_empty() {
        let io = incremental.io.clone();
        let saved = incremental
            .store_operation("scan_bookkeeping", move |store| {
                store.record_scan_totals(&totals, || io.cancelled())
            })
            .await;
        if !storage_health::checked(app, StorageOperation::ScanResults, saved)? {
            return Ok(records.len());
        }
        storage_health::note_ok(app, StorageOperation::ScanResults);
    }
    if incremental.io.cancelled()
        || (!full && (progress.is_none() || !controller.opencode_schedule().full_pending))
    {
        return Ok(records.len());
    }
    let status = controller.update(|status| {
        status.phase = ScanPhase::Saving;
        if let Some(indexed) = &indexed {
            apply_admitted_agent_counts(&mut status.found_by_agent, indexed);
            status.sessions = status.found_by_agent.iter().map(|row| row.sessions).sum();
            status.gate = Some(read_gate_counts(&described.gate, status.sessions));
        }
        if let Some((count, complete)) = progress {
            apply_history_count(status, count, complete);
        }
    });
    let _ = app.emit(EVENT_PROGRESS, status.clone());
    Ok(status.gate.map_or(records.len(), |gate| gate.kept))
}

/// Only a full scan can infer zero from an absent index row. The history
/// scheduler saves OpenCode separately when its last slice finishes.
pub(super) fn completed_totals(
    records: &[SessionRecord],
    indexed: Option<&[(String, i64, Option<i64>)]>,
    result: Option<&OpenCodeResult>,
) -> Vec<(String, i64, Option<i64>)> {
    let mut totals = per_agent_totals(records);
    if let Some(indexed) = indexed {
        for agent in AgentKind::ALL {
            let slug = agent.slug();
            let count = indexed
                .iter()
                .find(|row| row.0 == slug)
                .map_or(0, |row| row.1);
            if let Some(row) = totals.iter_mut().find(|row| row.0 == slug) {
                row.1 = count;
            } else {
                totals.push((slug.to_owned(), count, None));
            }
        }
    }
    if result.is_some() {
        totals.retain(|(agent, ..)| agent != AgentKind::OpenCode.slug());
    }
    totals
}

/// Replace the previous slice's count instead of adding overlapping pages.
pub(super) fn apply_history_count(status: &mut ScanStatus, count: usize, complete: bool) {
    if let Some(entry) = status
        .found_by_agent
        .iter_mut()
        .find(|entry| entry.agent == AgentKind::OpenCode.slug())
    {
        entry.sessions = count;
        entry.done = complete;
    }
    status.sessions = status
        .found_by_agent
        .iter()
        .map(|entry| entry.sessions)
        .sum();
    if let Some(gate) = &mut status.gate {
        gate.kept = status.sessions;
    }
}

/// Keep the last scan time visible while the scheduler retries unfinished work.
pub(super) fn finish_scan_status(
    status: &mut ScanStatus,
    outcome: &anyhow::Result<PassSummary>,
    cancelled: bool,
    retry_busy: bool,
) {
    status.running = false;
    status.cancelled = cancelled;
    if !retry_busy {
        status.finished_at = Some(crate::store::now_rfc3339());
    }
    match outcome {
        Ok(summary) => {
            status.sessions = summary.sessions;
            status.list_changed = summary.list_changed;
            status.re_described = summary.re_described;
            if !cancelled {
                status.completed_agents = status.total_agents;
            }
            status.error = None;
        }
        Err(error) => {
            status.error = if retry_busy || (cancelled && sqlite_contention(error).is_some()) {
                None
            } else {
                Some("The scan did not finish".into())
            };
            status.re_described = 0;
        }
    }
}

/// Scoped scans cover a subset of agents. Only report the full count.
pub(super) fn scan_report(scope: &PassScope, outcome: Option<u64>) -> Option<Option<u64>> {
    matches!(scope, PassScope::Full).then_some(outcome)
}

/// Replace live counts with the current index, including agents with no remaining rows.
pub(super) fn apply_admitted_agent_counts(
    found_by_agent: &mut [AgentFoundCount],
    totals: &[(String, i64, Option<i64>)],
) {
    let admitted: BTreeMap<&str, usize> = totals
        .iter()
        .map(|(agent, seen, _cursor)| (agent.as_str(), *seen as usize))
        .collect();
    for entry in found_by_agent {
        entry.sessions = admitted.get(entry.agent.as_str()).copied().unwrap_or(0);
        entry.done = true;
    }
}

/// Per-agent `(slug, sessions seen, newest activity)` for the scan-state table.
pub(super) fn per_agent_totals(records: &[SessionRecord]) -> Vec<(String, i64, Option<i64>)> {
    let mut totals: BTreeMap<String, (i64, Option<i64>)> = BTreeMap::new();
    for record in records {
        let entry = totals.entry(record.key.agent.clone()).or_insert((0, None));
        entry.0 += 1;
        entry.1 = entry.1.max(record.updated_at_epoch);
    }
    totals
        .into_iter()
        .map(|(agent, (seen, cursor))| (agent, seen, cursor))
        .collect()
}
