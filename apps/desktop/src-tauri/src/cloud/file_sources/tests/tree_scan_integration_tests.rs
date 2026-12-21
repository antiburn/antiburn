use super::*;
use crate::cloud::file_sources::{discover_page, provider_test_path};
use serde_json::json;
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
fn pi_children_use_header_ids_in_both_scans_and_require_unique_parents() {
    let temp = tempfile::tempdir().unwrap();
    let root = provider_test_path(temp.path());
    let project = root.join("workspace");
    fs::create_dir(&project).unwrap();
    let parent = project.join("time_parent.jsonl");
    let stem = parent.with_extension("");
    let fresh = stem.join("run").join("run-0").join("session.jsonl");
    let fork = stem.join("forks").join("run").join("time_fork.jsonl");
    let prompt = json!({"type":"message","id":"prompt","parentId":null,
        "message":{"role":"user","content":"launch"}});
    let call = json!({"type":"message","id":"launch","parentId":"prompt",
        "message":{"role":"assistant","content":[{"type":"toolCall","name":"subagent","id":"call","arguments":{}}]}});
    let result = json!({"type":"message","id":"reply","parentId":"launch",
        "message":{"role":"toolResult","toolCallId":"call","toolName":"subagent",
        "details":{"runId":"run","results":[{"sessionFile":fresh,"index":0},{"sessionFile":fork,"index":1}]}}});
    let header = json!({"type":"session","id":"parent","version":3,"cwd":root});
    fs::write(&parent, format!("{header}\n{prompt}\n{call}\n{result}\n")).unwrap();
    for (file, id, inherited) in [(&fresh, "fresh", false), (&fork, "fork", true)] {
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let header =
            json!({"type":"session","version":3,"id":id,"cwd":project,"parentSession":parent});
        let owned = json!({"type":"message","id":"owned","parentId":inherited.then_some("prompt"),
            "message":{"role":"user","content":"work"}});
        let prefix = if inherited {
            format!("{prompt}\n")
        } else {
            String::new()
        };
        fs::write(file, format!("{header}\n{prefix}{owned}\n")).unwrap();
    }
    let ignored = stem.join("run").join("run-other");
    fs::create_dir_all(&ignored).unwrap();
    fs::copy(&fresh, ignored.join("session.jsonl")).unwrap();
    fs::copy(&fork, fresh.with_file_name("extra_fork.jsonl")).unwrap();

    let limits = Limits::default();
    let kind = SourceKind::PiJsonl;
    let mut scan = TreeScan::new(kind, &root).unwrap();
    while !scan
        .turn_until(1, &limits, None, &|| true)
        .unwrap()
        .complete
    {}
    for page in [
        scan.unique_page(None, 3, &limits).unwrap(),
        discover_page(kind, &root, None, &limits).unwrap(),
    ] {
        assert!(!page.partial);
        assert_eq!(page.visited, 3);
        assert_eq!(
            page.candidates
                .iter()
                .map(Candidate::native_session_id)
                .collect::<Vec<_>>(),
            ["parent", "fresh", "fork"]
        );
        assert_eq!(page.candidates[1].source_path(), fresh);
        assert_eq!(page.candidates[2].source_path(), fork);
    }
    // A policy change after inventory must block recursive opens as well.
    let page = scan
        .page_with_access(None, 3, &limits, &|path| path != parent)
        .unwrap();
    assert!(page.candidates.is_empty());
    assert_eq!(page.visited, 3);
    let mut denied = TreeScan::new(kind, &root).unwrap();
    while !denied
        .turn_with_access(1, &limits, None, &|| true, &|path| path != fresh)
        .unwrap()
        .complete
    {}
    let page = denied.unique_page(None, 3, &limits).unwrap();
    assert!(page.partial);
    assert_eq!(page.visited, 2);
    assert!(
        page.candidates
            .iter()
            .all(|item| item.source_path() != fresh)
    );
    let tiny = Limits {
        discovery_entries: 2,
        ..limits.clone()
    };
    assert!(matches!(
        discover_page(kind, &root, None, &tiny),
        Err(Error::Limit)
    ));
    let duplicate = project.join("time_parent/run/run-1/session.jsonl");
    fs::create_dir_all(duplicate.parent().unwrap()).unwrap();
    fs::copy(&fresh, &duplicate).unwrap();
    let page = discover_page(kind, &root, None, &limits).unwrap();
    assert!(page.partial);
    assert_eq!(
        page.candidates
            .iter()
            .map(Candidate::native_session_id)
            .collect::<Vec<_>>(),
        ["parent", "fork"]
    );
    fs::remove_file(duplicate).unwrap();
    fs::write(&parent, format!("{header}\n{prompt}\n")).unwrap();
    let page = scan.unique_page(None, 3, &limits).unwrap();
    assert!(page.partial);
    assert_eq!(page.candidates.len(), 1);
    assert_eq!(page.candidates[0].native_session_id(), "parent");
    fs::write(&parent, format!("{header}\n{prompt}\n{call}\n{result}\n")).unwrap();
    fs::copy(&parent, project.join("other_parent.jsonl")).unwrap();
    let page = discover_page(kind, &root, None, &limits).unwrap();
    assert!(page.partial && page.candidates.is_empty());
    assert_eq!(page.visited, 3);
}

#[test]
fn inventory_uses_disk_storage_with_a_bounded_page_cache() {
    let inventory = open_inventory(SourceKind::PiJsonl).unwrap();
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
    // The default policy defers non-UTF-8 paths. Admit only this fixture
    // to check that the inventory preserves the original bytes.
    let allowed = |entry: &Path| entry.starts_with(&root);
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    while !scan
        .turn_with_access(2, &limits, None, &|| true, &allowed)
        .unwrap()
        .complete
    {}
    let page = scan.page_with_access(None, 1, &limits, &allowed).unwrap();
    assert!(!page.partial);
    assert_eq!(page.candidates.len(), 1);
    assert_eq!(page.candidates[0].source_path(), path);
    let denied = scan.unique_page(None, 1, &limits).unwrap();
    assert_eq!(denied.visited, 1);
    assert!(denied.candidates.is_empty());
}
