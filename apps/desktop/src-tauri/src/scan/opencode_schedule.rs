//! Coordinate live OpenCode probes and fixed history ranges across scan owners.

use super::*;
use tokio::time::Instant;

#[derive(Default)]
pub(super) struct OpenCodeSchedule {
    pub generation: u64,
    pub history: DatabaseReconciliation,
    pub resume: Option<Instant>,
    pub retry_probe: Option<Instant>,
    pub full_pending: bool,
    next_hint: Option<Instant>,
}

pub(super) enum OpenCodeResult {
    Probe(bool),
    Deferred,
    History(DatabaseReconciliation, Option<Duration>),
}

#[derive(Clone, Copy)]
pub(super) enum OpenCodeCoverage {
    Other,
    Probe,
    Deferred,
    History { started: bool, complete: bool },
}

impl ScanController {
    /// Fence passes that hold a pre-clear copy of the history checkpoints.
    pub(super) fn reset_opencode_history(&self) {
        let mut schedule = self.opencode_schedule();
        *schedule = OpenCodeSchedule {
            generation: schedule.generation.wrapping_add(1),
            next_hint: schedule.next_hint,
            ..Default::default()
        };
        self.first_current_pass_done.store(false, Ordering::SeqCst);
    }
}

impl OpenCodeSchedule {
    pub(super) fn history_for(&self, trigger: &ScanTrigger) -> Option<DatabaseReconciliation> {
        match trigger {
            ScanTrigger::ManualRescan
            | ScanTrigger::WatcherAgents { .. }
            | ScanTrigger::SourceRefresh { .. } => None,
            ScanTrigger::IndexCleared | ScanTrigger::Launch => {
                Some(DatabaseReconciliation::default())
            }
            ScanTrigger::Tick | ScanTrigger::StorageRetry => Some(self.history.clone()),
            ScanTrigger::SettingsTransition
            | ScanTrigger::ScanFoldersChanged
            | ScanTrigger::FolderAccessGranted
            | ScanTrigger::WatcherOverflow => {
                let mut history = self.history.clone();
                history.invalidate();
                Some(history)
            }
        }
    }

    /// All probe starts use this floor, including source refresh and startup.
    /// Keep a wake for a denied request even if its owner exits.
    pub(super) fn admit_hint(&mut self, now: Instant) -> bool {
        if let Some(due) = self
            .retry_probe
            .max(self.next_hint)
            .filter(|due| now < *due)
        {
            self.retry_probe = Some(due);
            return false;
        }
        self.next_hint = Some(now + scoped::OPENCODE_DB_AGENT_REDISCOVER_MIN_INTERVAL);
        true
    }

    /// Only a successful pass can advance a range or complete a full scan.
    pub(super) fn finish_pass(
        &mut self,
        controller: &ScanController,
        generation: u64,
        result: Option<OpenCodeResult>,
        full: bool,
    ) -> Option<OpenCodeCoverage> {
        if generation != self.generation {
            return None;
        }
        let Some(result) = result else {
            if full {
                self.full_pending = false;
                controller.mark_current_pass_done();
            }
            return Some(OpenCodeCoverage::Other);
        };
        let coverage = match &result {
            OpenCodeResult::Probe(true) => OpenCodeCoverage::Probe,
            OpenCodeResult::Deferred | OpenCodeResult::Probe(false) => OpenCodeCoverage::Deferred,
            OpenCodeResult::History(history, _) => {
                let complete = history.range_complete();
                if history.active_ranges_finished() && (full || self.full_pending) {
                    controller.mark_current_pass_done();
                }
                self.full_pending =
                    (full || self.full_pending) && !history.active_ranges_finished();
                OpenCodeCoverage::History {
                    started: self.history.range_complete(),
                    complete,
                }
            }
        };
        self.commit(result, Instant::now());
        Some(coverage)
    }

    pub(super) fn commit(&mut self, result: OpenCodeResult, now: Instant) {
        match result {
            OpenCodeResult::Probe(success) => {
                if !success {
                    self.retry_probe = Some(now + Duration::from_secs(10));
                } else if self.retry_probe.is_some_and(|due| due <= now) {
                    self.retry_probe = None;
                }
                self.history.invalidate();
                self.resume.get_or_insert(now + Duration::from_secs(5));
            }
            OpenCodeResult::Deferred => {}
            OpenCodeResult::History(history, delay) => {
                self.history = history;
                self.resume = delay.map(|delay| now + delay);
            }
        }
    }
}

impl AnonymousLedger {
    /// An edit after a sweep starts may sit behind its cursor. Keep that
    /// generation outstanding until a later sweep visits the edited row.
    pub(super) fn restrict_opencode_cover(
        &mut self,
        covers: &mut Vec<AnonymousCover>,
        coverage: OpenCodeCoverage,
    ) {
        if matches!(coverage, OpenCodeCoverage::Other) {
            return;
        }
        let captured = covers
            .iter()
            .find(|cover| cover.agent == AgentKind::OpenCode)
            .copied();
        covers.retain(|cover| cover.agent != AgentKind::OpenCode);
        if let OpenCodeCoverage::History { started, complete } = coverage {
            if started {
                self.opencode_start = captured;
            }
            if complete {
                covers.extend(self.opencode_start.take());
            }
        }
    }
}

/// Count admitted current-window sessions once, including JSON and WSL.
/// The selected-source view removes aliases from repeated database reads.
pub(super) fn current_total(store: &Store, cutoff: i64) -> anyhow::Result<(i64, Option<i64>)> {
    Ok(store.lock().query_row(
        "SELECT COUNT(*), MAX(updated_at_epoch) FROM current_session
         WHERE agent = 'opencode' AND COALESCE(updated_at_epoch, 0) >= ?1",
        [cutoff],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )?)
}
