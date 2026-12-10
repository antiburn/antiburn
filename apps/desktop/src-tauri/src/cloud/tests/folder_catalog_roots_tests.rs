use super::*;

#[tokio::test(start_paused = true)]
async fn a_busy_filesystem_keeps_home_and_macos_documents_hints() {
    let app = tauri::test::mock_app();
    let home = app.path().home_dir().unwrap();
    let _slots = FILESYSTEM_SLOTS.acquire_many(2).await.unwrap();
    let roots = FolderRoots::from_desktop(app.handle(), &HashSet::new())
        .await
        .unwrap();
    assert_eq!(roots.home.as_deref(), Some(home.as_path()));
    if cfg!(target_os = "macos") {
        assert_eq!(roots.documents, Some(home.join("Documents")));
    }
    assert!(roots.ghq_incomplete);
    assert!(roots.ghq_roots.is_empty());
}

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
