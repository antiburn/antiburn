//! Order CLI observations and serialize debug skill setup.

use super::{Phase, Reason, Snapshot, Status, TerminalStatus};
use crate::cli_install::{CliRuntime, probe::CapabilityFailure};

/// Evidence about the receipt-bound CLI. Only the capability probe can report a failed test.
pub(super) enum Observation {
    Inconclusive,
    Missing {
        has_installation_record: bool,
    },
    Installed(String),
    TestPassed {
        sha256: String,
        keep_skill_status: bool,
    },
    TestFailed(String),
    Skills {
        sha256: String,
        result: Result<(), Reason>,
        terminal: Option<TerminalStatus>,
    },
}

impl Observation {
    pub fn resolution_error(error: &anyhow::Error) -> Self {
        match error.downcast_ref::<antiburn_cli_runtime::RuntimeUnavailable>() {
            Some(unavailable) => Self::Missing {
                has_installation_record: unavailable.has_installation_record(),
            },
            None => Self::Inconclusive,
        }
    }

    pub fn probe(runtime: &CliRuntime, result: &anyhow::Result<()>) -> Self {
        let sha256 = runtime.sha256.clone();
        match result {
            Ok(()) => Self::TestPassed {
                sha256,
                keep_skill_status: true,
            },
            Err(error) if error.is::<CapabilityFailure>() => Self::TestFailed(sha256),
            Err(_) => Self::Installed(sha256),
        }
    }
}

impl Snapshot {
    fn install(&mut self, sha256: String) {
        if self.runtime_sha256.as_ref() != Some(&sha256) {
            self.status = Status::installed();
            self.runtime_sha256 = Some(sha256);
        }
    }

    fn observe(&mut self, observation: Observation, installation_expected: bool) -> bool {
        match observation {
            Observation::Missing {
                has_installation_record,
            } if installation_expected || has_installation_record => {
                self.runtime_sha256 = None;
                self.status = Status::cli_failure(Reason::CliUnavailable, false);
            }
            Observation::Missing { .. } | Observation::Inconclusive => return false,
            Observation::Installed(sha256) => self.install(sha256),
            Observation::TestPassed {
                sha256,
                keep_skill_status,
            } => {
                self.install(sha256);
                if !keep_skill_status || !self.status.cli_tested {
                    self.status = Status::installed();
                    self.status.cli_tested = true;
                }
            }
            Observation::TestFailed(sha256) => {
                self.runtime_sha256 = Some(sha256);
                self.status = Status::cli_failure(Reason::CliTestFailed, true);
            }
            Observation::Skills {
                sha256,
                result,
                terminal,
            } => {
                self.runtime_sha256 = Some(sha256);
                self.status = Status::checked(result, terminal);
            }
        }
        true
    }
}

pub(super) struct State {
    // Keep settled evidence while a worker presents it as pending.
    snapshot: Snapshot,
    // Pending and finished notifications do not supersede evidence from disk.
    confirmed_revision: u64,
    staging: usize,
    installation_expected_since: Option<u64>,
    running: bool,
    queued: bool,
    worker: u64,
}

impl State {
    /// Start with no evidence that this profile has installed or tried to install the CLI.
    pub fn new() -> Self {
        Self {
            snapshot: Snapshot {
                status: Status::initial(Some(Reason::SetupUnavailable)),
                runtime_sha256: None,
            },
            confirmed_revision: 0,
            staging: 0,
            installation_expected_since: None,
            running: false,
            queued: false,
            worker: 0,
        }
    }

    pub fn snapshot(&self) -> Snapshot {
        let mut snapshot = self.snapshot.clone();
        if self.staging > 0 || self.running {
            snapshot.status.phase = Phase::Pending;
            snapshot.status.reason = None;
        }
        snapshot
    }

    fn advance(&mut self) -> Status {
        self.snapshot.status.revision += 1;
        self.snapshot().status
    }

    /// Reserve a staging operation before it enters the blocking worker queue.
    pub fn begin_staging(&mut self) -> Status {
        self.staging += 1;
        self.queued = self.running;
        let status = self.advance();
        self.installation_expected_since
            .get_or_insert(status.revision);
        status
    }

    /// Start debug setup only after the last startup or Repair worker releases its runtime lock.
    pub fn finish_staging(&mut self, debug_setup: bool) -> (Status, Option<u64>) {
        self.staging -= 1;
        if self.staging == 0 && debug_setup {
            self.begin_setup()
        } else {
            (self.advance(), None)
        }
    }

    /// Queue one rerun or reserve the sole debug setup worker.
    pub fn begin_setup(&mut self) -> (Status, Option<u64>) {
        if self.running {
            self.queued = true;
            return (self.advance(), None);
        }
        self.running = true;
        let status = self.advance();
        self.worker = status.revision;
        (status, Some(self.worker))
    }

    /// Accept a read until newer disk or test evidence supersedes it. A caller
    /// that still holds the installation lock can publish without a start revision.
    pub fn observe(&mut self, revision: Option<u64>, observation: Observation) -> (Status, bool) {
        let current = self.snapshot.status.revision;
        let started = revision.unwrap_or(current);
        if started < self.confirmed_revision {
            return (self.snapshot().status, false);
        }
        let mut next = self.snapshot.clone();
        let expected = self
            .installation_expected_since
            .is_some_and(|since| since <= started);
        if !next.observe(observation, expected) {
            return (self.snapshot().status, false);
        }
        next.status.revision = current;
        let changed = revision.is_none() || next != self.snapshot;
        self.snapshot = next;
        // A fresh observation of unchanged bytes still supersedes an older result.
        let status = self.advance();
        self.confirmed_revision = status.revision;
        self.installation_expected_since
            .get_or_insert(status.revision);
        (status, changed)
    }

    fn settle(&mut self, revision: Option<u64>, observation: Observation) -> Status {
        let previous = self.snapshot.status.revision;
        let (status, _) = self.observe(revision, observation);
        if status.revision == previous {
            self.advance()
        } else {
            status
        }
    }

    /// Keep the current digest's probe result while Repair is pending. Only
    /// the final attempt can publish completed skill setup.
    pub fn finish_setup(
        &mut self,
        worker: u64,
        revision: Option<u64>,
        observation: Observation,
    ) -> (Status, bool) {
        if !self.running || self.worker != worker {
            return (self.snapshot().status, false);
        }
        let superseded = self.staging > 0 || self.queued;
        let rerun = self.staging == 0 && self.queued;
        self.running = rerun;
        self.queued = false;
        let observation = match observation {
            Observation::Skills { sha256, .. } if superseded => {
                if self.confirmed_revision <= worker
                    || self.snapshot.runtime_sha256.as_ref() == Some(&sha256)
                {
                    Observation::TestPassed {
                        sha256,
                        keep_skill_status: false,
                    }
                } else {
                    Observation::Inconclusive
                }
            }
            other => other,
        };
        (self.settle(revision, observation), rerun)
    }

    /// A failed or cancelled worker cannot leave setup permanently marked running.
    pub fn abort_setup(&mut self, worker: u64) -> Option<Status> {
        if !self.running || self.worker != worker {
            return None;
        }
        self.running = false;
        self.queued = false;
        Some(self.settle(None, Observation::Inconclusive))
    }
}

#[cfg(test)]
#[path = "tests/state_tests.rs"]
mod tests;
