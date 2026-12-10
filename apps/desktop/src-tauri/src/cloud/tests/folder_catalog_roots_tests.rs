use super::*;

#[tokio::test(start_paused = true)]
async fn a_busy_filesystem_keeps_home_and_protected_paths() {
    let app = tauri::test::mock_app();
    let home_variable = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = std::env::var_os(home_variable)
        .map(PathBuf::from)
        .filter(|path| path.is_absolute());
    let _slots = FILESYSTEM_SLOTS.acquire_many(2).await.unwrap();
    let roots = FolderRoots::from_desktop(app.handle()).await;
    assert_eq!(roots.home, home);
    assert_eq!(roots.protected, protected_locations());
    assert!(roots.ghq_incomplete);
    assert!(roots.ghq_roots.is_empty());
    assert!(roots.retry_config);
}

#[test]
fn configured_roots_keep_multiple_paths_without_following_includes() {
    let temp = tempfile::tempdir().unwrap();
    let included = temp.path().join("include");
    std::fs::write(&included, "[ghq]\nroot = excluded\n").unwrap();
    let config = format!(
        "[include]\npath = \"{}\"\n[ghq]\nroot = ~/repo store\nroot = ~/second\n\
         [ghq \"https://example.test\"]\nroot = ~/url-specific\n",
        included.to_string_lossy().replace('\\', "/"),
    );
    assert_eq!(
        configured_ghq_roots(config.as_bytes()),
        (
            vec![
                PathBuf::from("~/repo store"),
                PathBuf::from("~/second"),
                PathBuf::from("~/url-specific")
            ],
            true
        )
    );
}

#[test]
fn xdg_projects_respects_localized_paths_and_disabled_locations() {
    let root = if cfg!(windows) {
        r"C:\Users\example"
    } else {
        "/home/example"
    };
    let home = Path::new(root);
    assert_eq!(
        projects_path(home, Some(b"XDG_PROJECTS_DIR=\"$HOME/Projekte\"\n")),
        Some(home.join("Projekte"))
    );
    assert_eq!(
        projects_path(home, Some(b"XDG_PROJECTS_DIR=\"$HOME\"\n")),
        None
    );
    assert_eq!(projects_path(home, None), Some(home.join("Projects")));
}
