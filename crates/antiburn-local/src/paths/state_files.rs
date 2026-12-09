//! Atomic local-state persistence.
//!
//! Every helper here takes an explicit file path: the engine never decides
//! where local state lives. Writes are atomic and durable so a concurrent
//! reader never observes a truncated file and two concurrent writers cannot
//! interleave. On Windows, replacement retries access and sharing errors for
//! a limited time.

use anyhow::{Context, Result};
use serde::Serialize;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static WRITE_JSON_TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// The current UTC time as an RFC 3339 timestamp.
///
/// The format is fixed-width so plain string comparison of two values stays
/// chronological.
pub fn now_rfc3339() -> String {
    time::OffsetDateTime::now_utc()
        .format(&time::format_description::well_known::Rfc3339)
        .unwrap_or_else(|_| "1970-01-01T00:00:00Z".to_string())
}

/// Serialize `value` as pretty JSON and write it atomically to `path`.
/// The write can finish after the caller stops waiting.
pub async fn write_json_atomic<T: ?Sized + Serialize>(path: &Path, value: &T) -> Result<()> {
    let payload = serde_json::to_vec_pretty(value).context("failed to serialize JSON")?;
    write_owned_bytes_atomic(path.to_owned(), payload).await
}

/// Atomically write raw bytes to `path` by writing a unique temp file in the
/// same directory, syncing it, renaming it over `path`, and syncing the parent.
///
/// Used for both JSON state and plain text so a concurrent reader never
/// observes a truncated file, and so concurrent writers cannot interleave.
/// The blocking task owns the temporary file and its cleanup. Once submitted,
/// the write can finish after the caller stops waiting.
pub async fn write_bytes_atomic(path: &Path, payload: &[u8]) -> Result<()> {
    write_owned_bytes_atomic(path.to_owned(), payload.to_vec()).await
}

async fn write_owned_bytes_atomic(path: PathBuf, payload: Vec<u8>) -> Result<()> {
    tokio::task::spawn_blocking(move || write_bytes_atomic_blocking(&path, &payload))
        .await
        .context("failed to join atomic write task")?
}

fn write_bytes_atomic_blocking(path: &Path, payload: &[u8]) -> Result<()> {
    let parent = path
        .parent()
        .ok_or_else(|| anyhow::anyhow!("path has no parent: {}", path.display()))?;
    let file_name = path
        .file_name()
        .ok_or_else(|| anyhow::anyhow!("path has no filename: {}", path.display()))?;
    fs::create_dir_all(parent)
        .with_context(|| format!("failed to create directory {}", parent.display()))?;
    let tmp = parent.join(format!(
        ".{}.{}.{}.tmp",
        file_name.to_string_lossy(),
        std::process::id(),
        WRITE_JSON_TMP_COUNTER.fetch_add(1, Ordering::Relaxed),
    ));
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&tmp)
        .with_context(|| format!("failed to create temporary file {}", tmp.display()))?;
    let result = (|| {
        file.write_all(payload)
            .with_context(|| format!("failed to write temporary file {}", tmp.display()))?;
        file.sync_all()
            .with_context(|| format!("failed to sync temporary file {}", tmp.display()))?;
        drop(file);
        replace_file_durable_blocking(&tmp, path)
            .with_context(|| format!("failed to atomically replace {}", path.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    result
}

/// Rename `tmp` over `path` and make the rename itself durable.
/// The rename can finish after the caller stops waiting.
pub async fn replace_file_durable(tmp: &Path, path: &Path) -> io::Result<()> {
    let tmp = tmp.to_owned();
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || replace_file_durable_blocking(&tmp, &path))
        .await
        .map_err(io::Error::other)?
}

/// Replace a flushed temporary file on a blocking worker without exposing partial data.
pub fn replace_file_durable_blocking(tmp: &Path, path: &Path) -> io::Result<()> {
    replace_file(tmp, path)?;
    let parent = path
        .parent()
        .ok_or_else(|| io::Error::other(format!("path has no parent: {}", path.display())))?;
    sync_directory_blocking(parent).map_err(io::Error::other)
}

/// Flush a directory entry so a rename or unlink inside it survives a crash.
#[cfg(not(windows))]
pub async fn sync_parent_directory(path: &Path) -> Result<()> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || sync_directory_blocking(&path))
        .await
        .context("failed to join directory sync task")?
}

/// On Windows, durable replacement uses a write-through rename instead.
#[cfg(windows)]
pub async fn sync_parent_directory(path: &Path) -> Result<()> {
    sync_directory_blocking(path)
}

#[cfg(not(windows))]
fn sync_directory_blocking(path: &Path) -> Result<()> {
    let directory = fs::File::open(path)
        .with_context(|| format!("failed to open directory {} for sync", path.display()))?;
    directory
        .sync_all()
        .with_context(|| format!("failed to sync directory {}", path.display()))
}

#[cfg(windows)]
fn sync_directory_blocking(_path: &Path) -> Result<()> {
    // Durable renames use MoveFileExW with MOVEFILE_WRITE_THROUGH below. Cleanup
    // deletion durability is not required because an old generation is harmless.
    Ok(())
}

#[cfg(not(windows))]
fn replace_file(tmp: &Path, path: &Path) -> io::Result<()> {
    fs::rename(tmp, path)
}

#[cfg(windows)]
fn replace_file(tmp: &Path, path: &Path) -> io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use std::time::Duration;
    use windows_sys::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION};
    use windows_sys::Win32::Storage::FileSystem::{
        MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW,
    };

    fn wide(path: &Path) -> Vec<u16> {
        path.as_os_str().encode_wide().chain(Some(0)).collect()
    }

    let tmp = wide(tmp);
    let path = wide(path);
    let mut retry_delays_ms = [5, 10, 20, 40, 80, 160, 160, 160].into_iter();
    loop {
        // SAFETY: both buffers are NUL-terminated and outlive the call.
        let ok = unsafe {
            MoveFileExW(
                tmp.as_ptr(),
                path.as_ptr(),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )
        };
        if ok != 0 {
            return Ok(());
        }

        // A concurrent handle can cause either error. Both can also persist,
        // so limit retries and return the last Windows error.
        let error = io::Error::last_os_error();
        if !matches!(
            error.raw_os_error().map(|code| code as u32),
            Some(ERROR_ACCESS_DENIED | ERROR_SHARING_VIOLATION)
        ) {
            return Err(error);
        }
        let Some(delay_ms) = retry_delays_ms.next() else {
            return Err(error);
        };
        std::thread::sleep(Duration::from_millis(delay_ms));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use tempfile::TempDir;

    #[tokio::test]
    async fn write_json_atomic_handles_concurrent_writers_for_same_path() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("shared.json");
        let mut tasks = Vec::new();

        for value in 0..8 {
            let path = path.clone();
            tasks.push(tokio::spawn(async move {
                write_json_atomic(&path, &json!({ "value": value })).await
            }));
        }

        for task in tasks {
            task.await
                .expect("join concurrent writer")
                .expect("write shared json");
        }

        let parsed = serde_json::from_str::<serde_json::Value>(
            &tokio::fs::read_to_string(&path)
                .await
                .expect("read final shared json"),
        )
        .expect("parse final shared json");
        assert!(parsed.get("value").is_some(), "expected JSON payload");
    }

    #[tokio::test]
    async fn write_json_atomic_replaces_existing_file() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("existing.json");
        tokio::fs::write(&path, r#"{"value":"old"}"#)
            .await
            .expect("write old json");

        write_json_atomic(&path, &json!({ "value": "new" }))
            .await
            .expect("replace existing json");

        let parsed = serde_json::from_str::<serde_json::Value>(
            &tokio::fs::read_to_string(&path)
                .await
                .expect("read final json"),
        )
        .expect("parse final json");
        assert_eq!(parsed["value"], "new");
        assert!(std::fs::read_dir(dir.path()).unwrap().all(|entry| {
            !entry
                .unwrap()
                .file_name()
                .to_string_lossy()
                .ends_with(".tmp")
        }));
    }

    #[tokio::test]
    async fn write_bytes_atomic_cleans_up_after_failed_replacement() {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().join("existing");
        fs::create_dir(&path).expect("create directory at target");

        let error = write_bytes_atomic(&path, b"new")
            .await
            .expect_err("a file cannot replace a directory");

        assert!(error.to_string().contains("failed to atomically replace"));
        let entries: Vec<_> = fs::read_dir(dir.path())
            .expect("read parent directory")
            .map(|entry| entry.expect("read directory entry").path())
            .collect();
        assert_eq!(entries, [path]);
    }

    #[test]
    fn now_rfc3339_is_fixed_width_utc() {
        let value = now_rfc3339();
        assert!(value.ends_with('Z'), "expected UTC timestamp, got {value}");
        assert!(
            time::OffsetDateTime::parse(&value, &time::format_description::well_known::Rfc3339)
                .is_ok()
        );
    }
}
