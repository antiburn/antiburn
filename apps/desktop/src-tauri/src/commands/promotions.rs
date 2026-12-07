//! Main-window access to local announcement eligibility and history.

use std::fs::OpenOptions;
use std::path::Path;

use antiburn_local::paths::{home_dir, non_empty_env_path};
use serde::Serialize;
use serde_json::Value;
use tauri::Manager;

use super::{CommandResult, fail, run_blocking};
use crate::agent_config::filesystem::{check_regular_file, read_bounded};
use crate::onboarding_window::OnboardingWindowState;
use crate::store::{PromotionReadiness, Store};

/// Selection inputs for the main window. The install flag applies to Claude Mod.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct PromotionStatus {
    #[serde(flatten)]
    readiness: PromotionReadiness,
    cloud_enabled: bool,
    claude_mod_installed: bool,
}

/// Return the committed seen pairs and check for an install when automatic display is eligible.
#[tauri::command]
pub async fn get_promotion_readiness(app: tauri::AppHandle) -> CommandResult<PromotionStatus> {
    let store = app.state::<Store>().inner().clone();
    let later_session = app
        .state::<OnboardingWindowState>()
        .promotion_later_session();
    run_blocking(move || {
        let readiness = store
            .promotion_readiness(
                later_session,
                time::OffsetDateTime::now_utc().unix_timestamp(),
            )
            .map_err(fail)?;
        let claude_mod_installed = readiness.automatic
            && claude_mod_installed(
                non_empty_env_path("CLAUDE_CONFIG_DIR").as_deref(),
                home_dir().as_deref(),
            );
        Ok(PromotionStatus {
            readiness,
            cloud_enabled: cfg!(feature = "cloud"),
            claude_mod_installed,
        })
    })
    .await
}

/// Save actual presentations and migrated history. Success means the merge committed.
#[tauri::command]
pub async fn mark_promotions_seen(app: tauri::AppHandle, keys: Vec<String>) -> CommandResult<()> {
    let store = app.state::<Store>().inner().clone();
    run_blocking(move || store.mark_promotions_seen(keys).map_err(fail)).await
}

/// Retire a campaign in this desktop profile and acknowledge the committed change.
#[tauri::command]
pub async fn retire_promotion(app: tauri::AppHandle, id: String) -> CommandResult<bool> {
    let store = app.state::<Store>().inner().clone();
    run_blocking(move || store.retire_promotion(id).map_err(fail)).await
}

fn claude_mod_installed(config: Option<&Path>, home: Option<&Path>) -> bool {
    let root = config
        .map(Path::to_path_buf)
        .or_else(|| home.map(|home| home.join(".claude")));
    let Some(root) = root else {
        return false;
    };
    let path = root.join("plugins/installed_plugins.json");
    let mut options = OpenOptions::new();
    options.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NONBLOCK);
    }
    let Ok(metadata) = path.metadata() else {
        return false;
    };
    if check_regular_file(&metadata).is_err() {
        return false;
    }
    let Ok(file) = options.open(path) else {
        return false;
    };
    let Ok(opened) = file.metadata() else {
        return false;
    };
    if check_regular_file(&opened).is_err() {
        return false;
    }
    let Ok(bytes) = read_bounded(file) else {
        return false;
    };
    let Ok(registry) = serde_json::from_slice::<Value>(&bytes) else {
        return false;
    };
    registry["version"].as_u64() == Some(2)
        && registry["plugins"]["antiburn@antiburn"]
            .as_array()
            .is_some_and(|entries| {
                entries.iter().any(|entry| {
                    matches!(
                        entry["scope"].as_str(),
                        Some("user" | "project" | "local" | "managed")
                    )
                })
            })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn promotion_detects_only_the_exact_plugin_in_the_selected_claude_profile() {
        let dir = tempfile::tempdir().unwrap();
        let default = dir.path().join(".claude/plugins");
        let custom = dir.path().join("custom");
        let custom_plugins = custom.join("plugins");
        std::fs::create_dir_all(&default).unwrap();
        std::fs::create_dir_all(&custom_plugins).unwrap();
        let installed = r#"{"version":2,"plugins":{"antiburn@antiburn":[{"scope":"user"}]}}"#;
        std::fs::write(default.join("installed_plugins.json"), installed).unwrap();
        assert!(claude_mod_installed(None, Some(dir.path())));
        assert!(!claude_mod_installed(Some(&custom), Some(dir.path())));

        let registry = custom_plugins.join("installed_plugins.json");
        for contents in [
            "broken JSON",
            r#"{"version":1,"plugins":{"antiburn@antiburn":[{"scope":"user"}]}}"#,
            r#"{"version":2,"plugins":{"antiburn@other":[{"scope":"user"}]}}"#,
            r#"{"version":2,"plugins":{"antiburn@antiburn":[]}}"#,
            r#"{"version":2,"plugins":{"antiburn@antiburn":[{}]}}"#,
        ] {
            std::fs::write(&registry, contents).unwrap();
            assert!(!claude_mod_installed(Some(&custom), Some(dir.path())));
        }
        std::fs::write(&registry, installed).unwrap();
        assert!(claude_mod_installed(Some(&custom), None));
        let mut oversized = installed.as_bytes().to_vec();
        oversized.resize(
            crate::agent_config::filesystem::MAX_CONFIG_BYTES as usize + 1,
            b' ',
        );
        std::fs::write(&registry, oversized).unwrap();
        assert!(!claude_mod_installed(Some(&custom), None));
    }
}
