use super::*;
use std::fs;

const SESSION: &str = "12345678-1234-1234-1234-123456789abc";

fn journal(root: &Path, prefix: &str, id: &str) -> PathBuf {
    let file = root.join(format!("{prefix}_{id}.jsonl"));
    let header = serde_json::json!({"type":"session", "version":3, "id":id, "cwd":root});
    fs::write(&file, format!("{header}\n")).unwrap();
    file
}

#[test]
fn a_header_can_prove_a_folder_before_duplicate_ids_are_settled() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    journal(&root, "2026-11-01T00-00-00Z", SESSION);
    journal(&root, "2026-11-02T00-00-00Z", SESSION);
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    let limits = Limits::default();
    let mut previews = 0;
    loop {
        let turn = scan.turn(1, &limits).unwrap();
        assert_eq!(turn.visited, 1);
        for candidate in turn.preview {
            assert_eq!(candidate.native_session_id(), SESSION);
            assert!(!turn.complete);
            assert!(matches!(scan.reopen(SESSION, &limits), Err(Error::Busy)));
            previews += 1;
        }
        if turn.complete {
            assert!(turn.partial);
            break;
        }
    }
    assert_eq!(previews, 2);
    let page = scan.unique_page(None, 1, &limits).unwrap();
    assert_eq!(page.visited, 1);
    assert!(page.candidates.is_empty());
    assert!(page.next_cursor.is_none());
    assert!(matches!(
        scan.reopen(SESSION, &limits),
        Err(Error::SourceChanged)
    ));
}

#[test]
fn a_later_turn_reads_the_pending_header_and_keeps_unrelated_sources() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let file = journal(&root, "2026-11-01T00-00-00Z", SESSION);
    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    // One directory open and one entry read exhaust this turn before header I/O.
    let turn = scan.turn(2, &limits).unwrap();
    assert_eq!(turn.visited, 2);
    assert!(turn.preview.is_empty());
    assert!(!turn.partial && !turn.complete);
    fs::write(file, b"invalid\n").unwrap();
    let turn = scan.turn(1, &limits).unwrap();
    assert!(turn.preview.is_empty());
    assert!(turn.partial);
    assert!(scan.turn(2, &limits).unwrap().complete);

    let other_id = "22345678-1234-1234-1234-123456789abc";
    journal(&root, "2026-11-02T00-00-00Z", other_id);
    let mut next = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    while !next.turn(1, &limits).unwrap().complete {}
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
        let turn = scan.turn(16, &Limits::default()).unwrap();
        assert!(turn.visited <= 16);
        assert!(scan.paths.is_empty());
        assert!(scan.validate.len() <= 1 && scan.directories.len() <= 1);
        if turn.complete {
            break;
        }
    }
}

#[test]
fn a_changed_directory_cannot_authorize_an_upload_from_the_old_inventory() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    journal(&root, "2026-11-01T00-00-00Z", SESSION);
    let limits = Limits::default();
    let mut scan = TreeScan::new(SourceKind::PiJsonl, &root).unwrap();
    let turn = scan.turn(4, &limits).unwrap();
    assert_eq!(turn.preview.len(), 1);
    assert!(!turn.complete);
    journal(&root, "2026-11-02T00-00-00Z", SESSION);
    fs::File::open(&root)
        .unwrap()
        .set_modified(std::time::UNIX_EPOCH)
        .unwrap();
    let turn = scan.turn(1, &limits).unwrap();
    assert!(!turn.complete);
    assert!(matches!(scan.reopen(SESSION, &limits), Err(Error::Busy)));
    while !scan.turn(1, &limits).unwrap().complete {}
    assert!(matches!(
        scan.reopen(SESSION, &limits),
        Err(Error::SourceChanged)
    ));
}
