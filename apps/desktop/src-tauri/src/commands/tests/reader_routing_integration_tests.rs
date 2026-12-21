use super::super::ensure_checks_report_policy;
use super::file_backed_store;

#[test]
fn report_policy_reads_avoid_the_writer_and_reject_changed_preferences() {
    let (_dir, writer) = file_backed_store();
    let reader = writer
        .open_reader(crate::UI_READ_STORE_BUSY_TIMEOUT)
        .unwrap();
    let guard = writer.lock();
    let (enabled, revision) = reader.check_preferences_snapshot().unwrap();
    let yaml = crate::jev::settings::yaml_discovery_enabled(&reader);
    assert_eq!(reader.check_preferences_revision().unwrap(), revision);
    ensure_checks_report_policy(&reader, revision, yaml).unwrap();
    drop(guard);

    let detector = antiburn_local::insights::DetectorId::UnusedSkills;
    writer
        .set_check_enabled(detector, !enabled.contains(&detector))
        .unwrap();
    let _guard = writer.lock();
    assert!(ensure_checks_report_policy(&reader, revision, yaml).is_err());
}
