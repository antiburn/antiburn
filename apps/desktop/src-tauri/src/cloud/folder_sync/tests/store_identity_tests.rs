use super::{normalize_id, volume_key};

#[test]
fn volume_ids_ignore_case_and_reject_missing_or_invalid_evidence() {
    assert_eq!(
        normalize_id("01234567-89AB-CDEF-0123-456789ABCDEF").as_deref(),
        Some("01234567-89ab-cdef-0123-456789abcdef")
    );
    for id in [
        "",
        "2049",
        "00000000-0000-0000-0000-000000000000",
        "01234567-89ab-cdef-0123-456789abcdeg",
        "0123456-789ab-cdef-0123-456789abcdef",
    ] {
        assert_eq!(normalize_id(id), None);
    }
}

#[test]
fn missing_path_does_not_inherit_the_parent_volume() {
    let dir = tempfile::tempdir().unwrap();
    assert_eq!(volume_key(&dir.path().join("missing")), None);
}

#[test]
fn file_and_directory_share_the_local_volume_when_available() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("store");
    std::fs::write(&file, b"store").unwrap();
    let key = volume_key(dir.path());
    #[cfg(any(target_os = "macos", windows))]
    assert!(key.is_some());
    assert_eq!(volume_key(&file), key);
}
