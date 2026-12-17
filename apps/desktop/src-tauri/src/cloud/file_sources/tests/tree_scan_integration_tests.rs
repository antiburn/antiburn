use super::*;
use antiburn_cloud_capture::Candidate;
use std::fs;

const SESSION: &str = "12345678-1234-1234-1234-123456789abc";

fn journal(root: &Path, prefix: &str, id: &str) -> PathBuf {
    let file = root.join(format!("{prefix}_{id}.jsonl"));
    let cwd = crate::cloud::file_sources::provider_test_path(root);
    let header = serde_json::json!({"type":"session", "version":3, "id":id, "cwd":cwd.to_str()});
    fs::write(&file, format!("{header}\n")).unwrap();
    file
}

#[test]
fn inventory_uses_disk_storage_with_a_bounded_page_cache() {
    let inventory = open_inventory().unwrap();
    let (journal_mode, spill_pages, page_size): (String, i64, i64) = inventory
        .query_row(
            "SELECT journal_mode, cache_spill, page_size
             FROM pragma_journal_mode(), pragma_cache_spill(), pragma_page_size()",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(journal_mode, "delete");
    assert!((1..=1024 * 1024).contains(&(spill_pages * page_size)));
}

#[test]
fn a_page_waits_for_the_inventory_and_withholds_conflicting_ids() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    journal(&root, "2026-11-01T00-00-00Z", SESSION);
    journal(&root, "2026-11-02T00-00-00Z", SESSION);
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    let limits = Limits::default();
    loop {
        let turn = scan.turn_until(1, &limits, None, &|| true).unwrap();
        assert_eq!(turn.visited, 1);
        if turn.complete {
            assert!(turn.partial);
            break;
        }
        assert!(matches!(
            scan.unique_page(None, 1, &limits),
            Err(Error::Busy)
        ));
    }
    let page = scan.unique_page(None, 1, &limits).unwrap();
    assert_eq!(page.visited, 1);
    assert!(page.candidates.is_empty());
    assert!(page.next_cursor.is_none());
}

#[test]
fn a_later_turn_reads_the_pending_header_and_keeps_unrelated_sources() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let file = journal(&root, "2026-11-01T00-00-00Z", SESSION);
    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    // One directory open and one entry read exhaust this turn before header I/O.
    let turn = scan.turn_until(2, &limits, None, &|| true).unwrap();
    assert_eq!(turn.visited, 2);
    assert!(!turn.partial && !turn.complete);
    fs::write(file, b"invalid\n").unwrap();
    let turn = scan.turn_until(1, &limits, None, &|| true).unwrap();
    assert!(turn.partial);
    assert!(
        scan.turn_until(2, &limits, None, &|| true)
            .unwrap()
            .complete
    );

    let other_id = "22345678-1234-1234-1234-123456789abc";
    journal(&root, "2026-11-02T00-00-00Z", other_id);
    let mut next = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    while !next
        .turn_until(1, &limits, None, &|| true)
        .unwrap()
        .complete
    {}
    let page = next.unique_page(None, 1, &limits).unwrap();
    assert_eq!(page.candidates[0].native_session_id(), other_id);
    assert_eq!(page.next_cursor.as_deref(), Some(other_id));
    let last = next
        .unique_page(page.next_cursor.as_deref(), 1, &limits)
        .unwrap();
    assert!(last.candidates.is_empty() && last.partial && last.next_cursor.is_none());
}

#[test]
fn unrelated_files_do_not_grow_the_retained_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for index in 0..512 {
        fs::write(root.join(format!("other-{index}")), b"").unwrap();
    }
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    loop {
        let turn = scan
            .turn_until(16, &Limits::default(), None, &|| true)
            .unwrap();
        assert!(turn.visited <= 16);
        assert!(scan.validation_cursor <= 1 && scan.directories.len() <= 1);
        if turn.complete {
            break;
        }
    }
    assert_eq!(
        scan.unique_page(None, 1, &Limits::default())
            .unwrap()
            .visited,
        0
    );
}

#[test]
fn a_changed_child_directory_restarts_the_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let child = root.join("project");
    fs::create_dir(&child).unwrap();
    let healthy_id = "healthy";
    let healthy_file = journal(&child, "2026-11-01T00-00-00Z", healthy_id);
    journal(&child, "2026-11-01T00-00-00Z", SESSION);
    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    let turn = scan.turn_until(9, &limits, None, &|| true).unwrap();
    assert!(scan.directories.is_empty());
    assert!(!turn.complete);
    journal(&child, "2026-11-02T00-00-00Z", SESSION);
    let mut directory = fs::File::options();
    directory.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_WRITE_ATTRIBUTES,
        };
        // Windows requires a directory handle with permission to change timestamps.
        directory
            .custom_flags(FILE_FLAG_BACKUP_SEMANTICS)
            .access_mode(FILE_WRITE_ATTRIBUTES);
    }
    directory
        .open(&child)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let turn = scan.turn_until(1, &limits, None, &|| true).unwrap();
    assert!(!turn.complete);
    assert!(matches!(
        scan.unique_page(None, 1, &limits),
        Err(Error::Busy)
    ));
    while !scan
        .turn_until(1, &limits, None, &|| true)
        .unwrap()
        .complete
    {}
    assert_eq!(scan.restarts, 1);
    let page = scan.unique_page(None, 2, &limits).unwrap();
    assert!(page.partial);
    assert_eq!(page.candidates.len(), 1);
    assert_eq!(page.candidates[0].source_path(), healthy_file);
}

#[test]
fn pages_count_an_ambiguous_id_once_and_continue_in_binary_order() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    for (prefix, id) in [
        ("2026-11-01T00-00-00Z", "Z"),
        ("2026-11-02T00-00-00Z", "z"),
        ("2026-11-03T00-00-00Z", "m"),
    ] {
        journal(&root, prefix, id);
    }
    fs::write(root.join("2026-11-04T00-00-00Z_z.jsonl"), b"invalid\n").unwrap();
    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    while !scan
        .turn_until(2, &limits, None, &|| true)
        .unwrap()
        .complete
    {}

    let first = scan.unique_page(None, 1, &limits).unwrap();
    assert!(first.partial && first.candidates.is_empty());
    assert_eq!(first.visited, 1);
    assert_eq!(first.next_cursor.as_deref(), Some("z"));
    let rest = scan
        .unique_page(first.next_cursor.as_deref(), 2, &limits)
        .unwrap();
    assert_eq!(rest.visited, 2);
    assert!(rest.next_cursor.is_none());
    assert_eq!(
        rest.candidates
            .iter()
            .map(Candidate::native_session_id)
            .collect::<Vec<_>>(),
        ["m", "Z"]
    );
}

#[test]
fn a_write_failure_discards_the_inventory_with_unsettled_ids() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    journal(&root, "2026-11-01T00-00-00Z", SESSION);
    journal(&root, "2026-11-02T00-00-00Z", SESSION);
    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    let turn = scan.turn_until(3, &limits, None, &|| true).unwrap();
    assert_eq!(turn.visited, 3);
    assert!(!turn.complete);

    scan.inventory
        .as_ref()
        .unwrap()
        .execute_batch("PRAGMA query_only=ON;")
        .unwrap();

    assert!(matches!(
        scan.turn_until(1, &limits, None, &|| true),
        Err(Error::InvalidSource)
    ));
    assert!(scan.inventory.is_none());
    assert!(matches!(
        scan.unique_page(None, 1, &limits),
        Err(Error::InvalidSource)
    ));
}

#[test]
fn a_full_temporary_database_reports_local_capacity() {
    let failure =
        rusqlite::Error::SqliteFailure(rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_FULL), None);
    assert!(matches!(inventory_error(failure), Error::SpoolCapacity));
}

#[test]
#[cfg(target_os = "linux")]
fn session_paths_and_directory_validation_preserve_non_utf8_bytes() {
    use std::{ffi::OsString, os::unix::ffi::OsStringExt};

    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let child = root.join(OsString::from_vec(b"project-\xff".to_vec()));
    fs::create_dir(&child).unwrap();
    let path = journal(&child, "2026-11-01T00-00-00Z", SESSION);
    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    while !scan
        .turn_until(2, &limits, None, &|| true)
        .unwrap()
        .complete
    {}
    let page = scan.unique_page(None, 1, &limits).unwrap();
    assert_eq!(page.candidates[0].source_path(), path);
}
