use super::{Fixture, Installation, RuntimeDigestCache};
use crate::RuntimeUnavailable;
use std::fs;

fn resolution_errors(cli: &Installation) -> [anyhow::Error; 3] {
    [
        cli.resolve().unwrap_err(),
        cli.resolve_cached(&mut RuntimeDigestCache::default())
            .unwrap_err(),
        cli.runtime_for_test().unwrap_err(),
    ]
}

fn assert_unavailable(cli: &Installation, has_installation_record: bool) {
    for error in resolution_errors(cli) {
        assert_eq!(
            error
                .downcast_ref::<RuntimeUnavailable>()
                .map(RuntimeUnavailable::has_installation_record),
            Some(has_installation_record),
            "{error:#}"
        );
    }
}

fn assert_unverified(cli: &Installation) {
    for error in resolution_errors(cli) {
        assert!(!error.is::<RuntimeUnavailable>(), "{error:#}");
    }
}

#[test]
fn a_missing_stable_entry_is_unavailable_with_or_without_a_receipt() {
    let fixture = Fixture::new();
    let cli = &fixture.i;
    assert_unavailable(cli, false);

    cli.reconcile().unwrap();
    fs::remove_file(cli.stable()).unwrap();
    assert_unavailable(cli, true);
    fs::remove_dir(cli.root.join("bin")).unwrap();
    assert_unavailable(cli, true);
}

#[test]
fn a_pending_or_previous_manifest_counts_as_an_installation_record() {
    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    fs::remove_file(cli.stable()).unwrap();
    let mut receipt = cli.receipt().unwrap();
    receipt.pending = receipt.active.take();
    cli.save(&receipt).unwrap();
    assert_unavailable(cli, true);

    receipt.previous = receipt.pending.take();
    cli.save(&receipt).unwrap();
    assert_unavailable(cli, true);

    receipt.previous = None;
    cli.save(&receipt).unwrap();
    assert_unavailable(cli, false);
}

#[test]
fn an_existing_command_with_a_stale_or_missing_receipt_stays_unverified() {
    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    let receipt = cli.root.join("receipt.json");
    let first_receipt = fs::read(&receipt).unwrap();
    let updated = b"updated synthetic CLI";
    fixture.payload(updated);
    cli.reconcile().unwrap();
    let stable = cli.resolve().unwrap().executable;

    fs::write(&receipt, first_receipt).unwrap();
    assert_unverified(cli);
    fs::remove_file(&receipt).unwrap();
    assert_unverified(cli);
    assert_eq!(fs::read(stable).unwrap(), updated);
}

#[test]
fn changed_or_missing_immutable_file_is_unavailable() {
    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    let immutable = cli.immutable(&cli.receipt().unwrap().active.unwrap());
    fs::write(&immutable, b"changed bytes").unwrap();
    assert_unavailable(cli, true);
    fs::remove_file(&immutable).unwrap();
    assert_unavailable(cli, true);
    fs::remove_dir(immutable.parent().unwrap()).unwrap();
    assert_unavailable(cli, true);
}

#[cfg(unix)]
#[test]
fn mode_zero_reports_missing_execute_permission_before_reading_the_binary() {
    use std::os::unix::fs::PermissionsExt;

    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    let immutable = cli.immutable(&cli.receipt().unwrap().active.unwrap());
    fs::write(&immutable, b"changed bytes").unwrap();
    fs::set_permissions(&immutable, fs::Permissions::from_mode(0o000)).unwrap();
    for error in resolution_errors(cli) {
        let unavailable = error.downcast_ref::<RuntimeUnavailable>().unwrap();
        assert!(unavailable.has_installation_record());
        assert_eq!(unavailable.to_string(), "CLI runtime is not executable");
    }

    fs::set_permissions(&immutable, fs::Permissions::from_mode(0o022)).unwrap();
    assert_unverified(cli);
}

#[cfg(unix)]
#[test]
fn a_redirected_parent_does_not_prove_its_missing_child_is_unavailable() {
    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    let versions = cli.root.join("versions");
    fs::rename(&versions, cli.root.join("saved-versions")).unwrap();
    std::os::unix::fs::symlink(cli.root.join("absent"), versions).unwrap();
    assert_unverified(cli);
}

#[test]
fn lock_contention_and_an_invalid_receipt_do_not_confirm_absence() {
    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    let (lock, _) = cli.runtime_for_test().unwrap();
    for error in resolution_errors(cli) {
        assert!(matches!(
            error.downcast_ref::<fs::TryLockError>(),
            Some(fs::TryLockError::WouldBlock)
        ));
        assert!(!error.is::<RuntimeUnavailable>());
    }
    drop(lock);
    cli.resolve().unwrap();

    fs::write(cli.root.join("receipt.json"), b"{}").unwrap();
    for error in resolution_errors(cli) {
        assert!(error.is::<serde_json::Error>());
        assert!(!error.is::<RuntimeUnavailable>());
    }
}

#[cfg(unix)]
#[test]
fn denied_stable_entry_lookup_does_not_confirm_absence() {
    use std::io::ErrorKind;
    use std::os::unix::fs::PermissionsExt;

    // Root can search a directory without its execute bit.
    if unsafe { libc::geteuid() } == 0 {
        return;
    }
    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    let bin = cli.root.join("bin");
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o600)).unwrap();
    let errors = resolution_errors(cli);
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o700)).unwrap();
    for error in errors {
        assert_eq!(
            error.downcast_ref::<std::io::Error>().unwrap().kind(),
            ErrorKind::PermissionDenied
        );
        assert!(!error.is::<RuntimeUnavailable>());
    }
    cli.resolve().unwrap();
}

#[cfg(windows)]
#[test]
fn exclusive_stable_entry_handle_does_not_confirm_absence() {
    use std::os::windows::fs::OpenOptionsExt;

    let fixture = Fixture::new();
    let cli = &fixture.i;
    cli.reconcile().unwrap();
    let handle = fs::File::options()
        .read(true)
        .share_mode(0)
        .open(cli.stable())
        .unwrap();
    assert_unverified(cli);
    drop(handle);
    cli.resolve().unwrap();
}
