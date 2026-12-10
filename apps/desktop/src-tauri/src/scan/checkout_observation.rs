//! Read the current Git identity of a recorded local working directory.

use std::path::Path;

use super::{ProjectAccessDecision, git, unix_now};
use crate::store::model::CheckoutObservation;

/// Record a checkout only while access and its two filesystem objects stay
/// current. This observation is local history and cannot authorize an upload.
pub(super) async fn observe(
    checkout_root: &Path,
    project_root: &Path,
    git_access: &(impl Fn(&Path) -> ProjectAccessDecision + Sync),
) -> Option<CheckoutObservation> {
    if !git_access(checkout_root).is_allowed() {
        return None;
    }
    let identity = checkout_identity(checkout_root).await?;
    let fetch_origin = git::unique_origin_url_at(checkout_root)
        .await
        .ok()
        .flatten()
        .filter(|origin| supported_origin(origin));
    let main_root = git::git_common_dir_at(checkout_root)
        .await
        .ok()
        .flatten()
        .filter(|dir| dir.file_name().is_some_and(|name| name == ".git"))
        .filter(|dir| {
            let Some(parent) = dir.parent() else {
                return false;
            };
            // Git may omit the verbatim prefix that Windows canonicalization adds.
            #[cfg(windows)]
            let matches = {
                use antiburn_local::repositories::normalize_for_prefix;
                normalize_for_prefix(parent) == normalize_for_prefix(project_root)
            };
            #[cfg(not(windows))]
            let matches = parent == project_root;
            matches
        })
        .and_then(|_| project_root.to_str().map(str::to_owned));
    if !git_access(checkout_root).is_allowed()
        || checkout_identity(checkout_root).await.as_deref() != Some(&identity)
    {
        return None;
    }
    Some(CheckoutObservation {
        checkout_root: checkout_root.to_str()?.into(),
        checkout_identity: identity,
        main_root,
        fetch_origin,
        observed_at_epoch: unix_now(),
    })
}

fn supported_origin(value: &str) -> bool {
    if value.len() > 4096 || value.contains(['\r', '\n']) {
        return false;
    }
    if let Ok(url) = tauri::Url::parse(value) {
        return matches!(url.scheme(), "https" | "http" | "ssh")
            && url.host().is_some()
            && (url.username().is_empty() || (url.scheme() == "ssh" && url.username() == "git"))
            && url.password().is_none()
            && url.query().is_none()
            && url.fragment().is_none();
    }
    value
        .strip_prefix("git@")
        .and_then(|remote| remote.split_once(':'))
        .is_some_and(|(host, path)| {
            !host.is_empty()
                && host
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b".-".contains(&byte))
                && !path.is_empty()
                && !path.contains(['?', '#'])
        })
}

async fn checkout_identity(path: &Path) -> Option<String> {
    let path = path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let root = file_identity(&path)?;
        let git_marker = file_identity(&path.join(".git"))?;
        Some(format!("{root}/{git_marker}"))
    })
    .await
    .ok()
    .flatten()
}

fn file_identity(path: &Path) -> Option<String> {
    let metadata = std::fs::symlink_metadata(path).ok()?;
    if metadata.file_type().is_symlink() {
        return None;
    }
    let mut options = std::fs::OpenOptions::new();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW);
    }
    let opened = options.open(path).ok()?;
    let stat = antiburn_local::discovery::SourceStat::from_open_std_file(&opened)?;
    stat.identity
}
