use super::*;

#[tokio::test]
async fn configured_roots_keep_multiple_paths_without_following_includes() {
    let temp = tempfile::tempdir().unwrap();
    let included = temp.path().join("include");
    std::fs::write(&included, "[ghq]\nroot = excluded\n").unwrap();
    let config = format!(
        "[include]\npath = \"{}\"\n[ghq]\nroot = ~/repo store\nroot = ~/second\n\
         [ghq \"https://example.test\"]\nroot = ~/url-specific\n",
        included.to_string_lossy().replace('\\', "/"),
    );
    assert_eq!(
        configured_ghq_roots(config.as_bytes(), temp.path()).await,
        Some((
            vec![
                PathBuf::from("~/repo store"),
                PathBuf::from("~/second"),
                PathBuf::from("~/url-specific")
            ],
            true
        ))
    );
}
