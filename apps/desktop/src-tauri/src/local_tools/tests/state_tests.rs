use super::*;

fn unrecorded_absence() -> Observation {
    Observation::Missing {
        has_installation_record: false,
    }
}

fn skills(result: Result<(), Reason>, terminal: Option<TerminalStatus>) -> Observation {
    Observation::Skills {
        sha256: "same-digest".into(),
        result,
        terminal,
    }
}

fn ready_state() -> State {
    let mut state = State::new();
    let (_, worker) = state.begin_setup();
    state.finish_setup(worker.unwrap(), None, skills(Ok(()), None));
    state
}

#[test]
fn old_ready_inspection_cannot_replace_a_new_failed_setup_with_unchanged_bytes() {
    let mut state = ready_state();
    let old_revision = state.snapshot.status.revision;
    let (_, worker) = state.begin_setup();
    let (latest, _) = state.finish_setup(
        worker.unwrap(),
        None,
        skills(Err(Reason::SetupUnavailable), None),
    );
    assert_eq!(
        state.snapshot.runtime_sha256.as_deref(),
        Some("same-digest")
    );
    let (response, changed) = state.observe(Some(old_revision), skills(Ok(()), None));
    assert!(!changed);
    assert_eq!(response.revision, latest.revision);
    assert_eq!(response.phase, Phase::Failed);
}

#[test]
fn old_ready_inspection_returns_current_pending_state_during_repair() {
    let mut state = ready_state();
    let old_revision = state.snapshot.status.revision;
    let (pending, _) = state.begin_setup();
    let (response, changed) = state.observe(Some(old_revision), skills(Ok(()), None));
    assert!(!changed);
    assert!(response.revision > pending.revision);
    assert_eq!(response.phase, Phase::Pending);
}

#[test]
fn queued_work_never_publishes_its_superseded_ready_result() {
    let mut state = ready_state();
    let (first, worker) = state.begin_setup();
    let worker = worker.unwrap();
    let (queued, second_worker) = state.begin_setup();
    assert!(second_worker.is_none());
    assert!(queued.revision > first.revision);
    let (rerun, again) = state.finish_setup(worker, None, skills(Ok(()), None));
    assert!(again);
    assert_eq!(rerun.phase, Phase::Pending);
    assert!(rerun.revision > queued.revision);
    let (finished, again) = state.finish_setup(worker, None, skills(Ok(()), None));
    assert!(!again);
    assert_eq!(finished.phase, Phase::Ready);
    assert!(finished.revision > rerun.revision);
}

#[test]
fn old_worker_cleanup_cannot_cancel_a_new_worker() {
    let mut state = ready_state();
    let (_, old_worker) = state.begin_setup();
    state.finish_setup(old_worker.unwrap(), None, skills(Ok(()), None));
    let (pending, new_worker) = state.begin_setup();
    assert!(state.abort_setup(old_worker.unwrap()).is_none());
    assert_eq!(state.snapshot.status.revision, pending.revision);
    assert!(state.abort_setup(new_worker.unwrap()).is_some());
    assert_eq!(state.snapshot().status.phase, Phase::Ready);
}

#[test]
fn inspection_failure_advances_revision_and_rejects_an_older_success() {
    let mut state = ready_state();
    let old_revision = state.snapshot.status.revision;
    let (failure, changed) = state.observe(
        Some(old_revision),
        skills(Err(Reason::OwnedFileChanged), None),
    );
    assert!(changed);
    assert!(failure.revision > old_revision);
    let (response, changed) = state.observe(Some(old_revision), skills(Ok(()), None));
    assert!(!changed);
    assert_eq!(response.phase, Phase::Failed);
    assert_eq!(response.revision, failure.revision);
}

#[test]
fn terminal_and_skill_changes_keep_the_tested_cli_installed() {
    use crate::cli_install::TerminalAvailability;

    let mut state = ready_state();
    let terminal = Some(TerminalStatus {
        command: "antiburn-dev",
        availability: TerminalAvailability::CommandShadowed,
    });
    let (ready, changed) = state.observe(
        Some(state.snapshot.status.revision),
        skills(Ok(()), terminal.clone()),
    );
    assert!(changed);
    assert_eq!(ready.phase, Phase::Ready);
    assert!(ready.cli_installed && ready.cli_tested && ready.skill_installed);
    assert_eq!(ready.terminal, terminal);

    let (failed, changed) = state.observe(
        Some(ready.revision),
        skills(Err(Reason::OwnedFileChanged), terminal.clone()),
    );
    assert!(changed);
    assert_eq!(failed.phase, Phase::Failed);
    assert!(failed.cli_installed && failed.cli_tested && !failed.skill_installed);
    assert_eq!(failed.terminal, terminal);
}

#[test]
fn release_staging_fences_reads_and_waits_for_overlapping_repair() {
    let mut state = State::new();
    let old = state.snapshot().status.revision;
    let first = state.begin_staging();
    assert_eq!(first.phase, Phase::Pending);
    assert_eq!(
        state.observe(Some(old), unrecorded_absence()),
        (first, false)
    );
    let before_validation = state.begin_staging().revision;
    let (pending, _) = state.observe(None, Observation::Installed("new".into()));
    assert!(pending.cli_installed);
    let (pending, worker) = state.finish_staging(false);
    assert_eq!(pending.phase, Phase::Pending);
    assert!(worker.is_none());
    let (installed, worker) = state.finish_staging(false);
    assert!(worker.is_none());
    assert_eq!(installed.phase, Phase::Installed);
    assert!(installed.cli_installed && !installed.cli_tested && !installed.skill_installed);
    assert!(installed.revision > pending.revision);
    assert_eq!(
        state.observe(Some(before_validation), unrecorded_absence()),
        (installed, false)
    );
}

#[test]
fn unsupported_profile_reports_absence_only_after_installation_or_repair() {
    let mut state = State::new();
    assert_eq!(
        state.observe(None, unrecorded_absence()).0.phase,
        Phase::Unavailable
    );
    state.begin_staging();
    state.observe(None, unrecorded_absence());
    let (missing, _) = state.finish_staging(false);
    assert_eq!(missing.phase, Phase::Failed);
    assert_eq!(missing.reason, Some(Reason::CliUnavailable));
    assert!(!missing.cli_installed);
}

#[test]
fn replacement_digest_discards_passed_and_failed_tests() {
    let mut state = ready_state();
    let (replacement, _) = state.observe(None, Observation::Installed("second".into()));
    assert_eq!(replacement.phase, Phase::Installed);
    assert!(!replacement.cli_tested && !replacement.skill_installed);
    let (failed, _) = state.observe(None, Observation::TestFailed("second".into()));
    assert!(failed.cli_installed && !failed.cli_tested);
    assert_eq!(failed.reason, Some(Reason::CliTestFailed));
    let (same, changed) = state.observe(
        Some(failed.revision),
        Observation::Installed("second".into()),
    );
    assert!(!changed);
    assert_eq!(same.reason, failed.reason);
    assert!(same.revision > failed.revision);
    let (passed, _) = state.observe(
        None,
        Observation::TestPassed {
            sha256: "third".into(),
            keep_skill_status: true,
        },
    );
    assert_eq!(passed.phase, Phase::Installed);
    assert!(passed.cli_tested && !passed.skill_installed);
    assert_eq!(passed.reason, None);
    let (missing, _) = state.observe(None, unrecorded_absence());
    assert_eq!(missing.reason, Some(Reason::CliUnavailable));
    assert!(!missing.cli_installed && !missing.cli_tested && !missing.skill_installed);
}

#[test]
fn repair_supersedes_a_debug_worker_before_it_publishes_old_bytes() {
    let mut state = ready_state();
    let (_, worker) = state.begin_setup();
    state.begin_staging();
    state.observe(None, Observation::Installed("replacement".into()));
    let (pending, rerun) = state.finish_setup(worker.unwrap(), None, skills(Ok(()), None));
    assert!(!rerun);
    assert_eq!(pending.phase, Phase::Pending);
    assert!(pending.cli_installed && !pending.cli_tested);
    let (_, next) = state.finish_staging(true);
    let (settled, _) = state.finish_setup(next.unwrap(), None, Observation::Inconclusive);
    assert_eq!(settled.phase, Phase::Installed);
    assert!(!settled.cli_tested && !settled.skill_installed);
}

#[test]
fn repair_of_the_same_digest_supersedes_an_earlier_missing_result() {
    let mut state = ready_state();
    let pending = state.begin_staging();
    let (validated, _) = state.observe(None, Observation::Installed("same-digest".into()));
    assert!(validated.revision > pending.revision);
    assert_eq!(
        state.observe(Some(pending.revision), unrecorded_absence()),
        (validated, false)
    );
    assert_eq!(state.finish_staging(false).0.phase, Phase::Ready);
}

#[test]
fn queued_inconclusive_probe_keeps_a_failed_test_for_the_same_digest() {
    let mut state = ready_state();
    let (_, worker) = state.begin_setup();
    let worker = worker.unwrap();
    state.begin_setup();
    let (pending, rerun) =
        state.finish_setup(worker, None, Observation::TestFailed("same-digest".into()));
    assert!(rerun);
    assert_eq!(pending.phase, Phase::Pending);
    assert!(pending.cli_installed && !pending.cli_tested && !pending.skill_installed);
    assert_eq!(pending.reason, None);
    let (failed, rerun) =
        state.finish_setup(worker, None, Observation::Installed("same-digest".into()));
    assert!(!rerun);
    assert_eq!(failed.phase, Phase::Failed);
    assert_eq!(failed.reason, Some(Reason::CliTestFailed));

    let (_, worker) = state.begin_setup();
    let worker = worker.unwrap();
    state.begin_setup();
    state.finish_setup(worker, None, Observation::Installed("replacement".into()));
    let (replacement, _) = state.finish_setup(worker, None, Observation::Inconclusive);
    assert_eq!(replacement.phase, Phase::Installed);
    assert!(!replacement.cli_tested && !replacement.skill_installed);
}

#[test]
fn superseded_skill_setup_retains_a_passing_probe_after_an_earlier_failure() {
    for repair_finishes_first in [true, false] {
        let mut state = State::new();
        state.observe(None, Observation::TestFailed("same-digest".into()));
        let (_, worker) = state.begin_setup();
        let mut worker = worker.unwrap();
        state.begin_staging();
        if repair_finishes_first {
            state.finish_staging(true);
        }
        let (pending, rerun) = state.finish_setup(worker, None, skills(Ok(()), None));
        assert_eq!(rerun, repair_finishes_first);
        assert_eq!(pending.phase, Phase::Pending);
        assert!(pending.cli_installed && pending.cli_tested && !pending.skill_installed);
        if !repair_finishes_first {
            worker = state.finish_staging(true).1.unwrap();
        }
        let (settled, _) = state.finish_setup(worker, None, Observation::Inconclusive);
        assert_eq!(settled.phase, Phase::Installed);
        assert_eq!(settled.reason, None);
        assert!(settled.cli_tested && !settled.skill_installed);
    }
}

#[test]
fn a_new_digest_replaces_a_failed_probe_retained_during_staging() {
    let mut state = ready_state();
    let (_, worker) = state.begin_setup();
    state.begin_staging();
    let (pending, rerun) = state.finish_setup(
        worker.unwrap(),
        None,
        Observation::TestFailed("same-digest".into()),
    );
    assert!(!rerun);
    assert_eq!(pending.phase, Phase::Pending);
    assert!(pending.cli_installed && !pending.cli_tested && !pending.skill_installed);
    state.observe(None, Observation::Installed("replacement".into()));
    let (_, worker) = state.finish_staging(true);
    let (installed, _) = state.finish_setup(worker.unwrap(), None, Observation::Inconclusive);
    assert_eq!(installed.phase, Phase::Installed);
    assert_eq!(installed.reason, None);
    assert!(installed.cli_installed && !installed.cli_tested);
}

#[test]
fn overlapping_status_reads_publish_in_disk_observation_order() {
    use super::super::Controller;
    use std::sync::{TryLockError, mpsc::sync_channel};

    let controller = &Controller::new();
    std::thread::scope(|scope| {
        let (observed, wait_for_observation) = sync_channel(0);
        let (resume, wait_to_publish) = sync_channel(0);
        let first = scope.spawn(move || {
            controller.inspect(
                |_| {
                    observed.send(()).unwrap();
                    wait_to_publish.recv().unwrap();
                    Observation::Installed("first".into())
                },
                |_| {
                    assert!(matches!(
                        controller.inspection.try_lock(),
                        Err(TryLockError::WouldBlock)
                    ))
                },
            )
        });
        wait_for_observation.recv().unwrap();

        let (starting, wait_for_second) = sync_channel(0);
        let second = scope.spawn(move || {
            starting.send(()).unwrap();
            controller.inspect(
                |snapshot| {
                    assert_eq!(snapshot.status.phase, Phase::Installed);
                    unrecorded_absence()
                },
                |_| {},
            )
        });
        wait_for_second.recv().unwrap();
        resume.send(()).unwrap();
        let installed = first.join().unwrap();
        let missing = second.join().unwrap();
        assert!(missing.revision > installed.revision);
        assert_eq!(missing.reason, Some(Reason::CliUnavailable));
        assert_eq!(controller.lock().snapshot().status, missing);
    });
}

#[test]
fn staging_can_supersede_a_passive_read_before_it_publishes() {
    let controller = super::super::Controller::new();
    let pending = controller.inspect(
        |_| {
            let mut state = controller.lock();
            state.begin_staging();
            state.observe(None, Observation::Installed("replacement".into()));
            Observation::Installed("old".into())
        },
        |_| panic!("A superseded read must not emit an event"),
    );
    assert_eq!(pending.phase, Phase::Pending);
    assert!(pending.cli_installed);
    assert_eq!(
        controller.lock().snapshot().runtime_sha256.as_deref(),
        Some("replacement")
    );
    assert_eq!(
        controller.inspect(|_| panic!("Pending setup must not inspect files"), |_| {}),
        pending
    );
}
