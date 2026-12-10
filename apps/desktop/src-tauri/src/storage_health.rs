//! Reports local database failures that prevent the app from saving data.
//!
//! Scans handle SQLite contention through scan retry and diagnostics. A busy
//! or locked scan write leaves the banner unchanged. Other writes report
//! contention like any other failure.
//!
//! A scan can also report a database read failure that stops session admission.
//! This module does not track database startup. It emits an event and logs a
//! warning only when the status changes.

use std::sync::Mutex;

use serde::Serialize;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Event the shell emits when storage health changes.
pub const EVENT: &str = "storage:health";

/// What the popover renders about the local database.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct StorageHealthStatus {
    /// True while a reported write failure is active.
    pub failing: bool,
    /// A plain-language message. Present only while `failing`.
    pub message: Option<String>,
}

/// The current banner status, registered as Tauri managed state.
#[derive(Default)]
pub struct StorageHealth(Mutex<StorageHealthStatus>);

impl StorageHealth {
    /// Return the current banner status.
    pub fn status(&self) -> StorageHealthStatus {
        self.lock().clone()
    }

    /// Replace the status, returning it only when it actually changed.
    fn replace(&self, next: StorageHealthStatus) -> Option<StorageHealthStatus> {
        let mut current = self.lock();
        if *current == next {
            return None;
        }
        *current = next.clone();
        Some(next)
    }

    /// A poisoned lock still holds a usable status: the panic that poisoned it
    /// happened in a caller.
    fn lock(&self) -> std::sync::MutexGuard<'_, StorageHealthStatus> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

fn sqlite_error(error: &anyhow::Error) -> Option<rusqlite::ffi::Error> {
    match error.downcast_ref::<rusqlite::Error>()? {
        rusqlite::Error::SqliteFailure(error, _) => Some(*error),
        _ => None,
    }
}

/// Return the extended SQLite code for a busy or locked database.
pub(crate) fn sqlite_contention(error: &anyhow::Error) -> Option<i32> {
    let error = sqlite_error(error)?;
    match error.code {
        rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked => {
            Some(error.extended_code)
        }
        _ => None,
    }
}

fn message_for(what: &str, error: &anyhow::Error) -> String {
    match sqlite_error(error).map(|error| error.code) {
        Some(rusqlite::ErrorCode::DiskFull) => {
            format!("{what} could not be saved. Free some disk space and retry")
        }
        Some(rusqlite::ErrorCode::ReadOnly | rusqlite::ErrorCode::PermissionDenied) => {
            format!("{what} could not be saved. Check access to Antiburn's data folder and retry")
        }
        Some(rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked) => {
            format!("{what} could not be saved. The database is busy")
        }
        _ => format!("{what} could not be saved"),
    }
}

/// Record a write failure. Log a warning only when the banner changes.
fn note_failure(app: &AppHandle<impl Runtime>, what: &str, error: &anyhow::Error) {
    let next = StorageHealthStatus {
        failing: true,
        message: Some(message_for(what, error)),
    };
    if announce(app, next) {
        ::tracing::warn!(
            event = "storage_write_failed",
            operation = what,
            sqlite_code = sqlite_error(error).map(|error| error.extended_code),
            error = %error
        );
    }
}

/// Clear the banner after a confirmed database write. A no-op does not count.
pub fn note_ok(app: &AppHandle<impl Runtime>) {
    announce(app, StorageHealthStatus::default());
}

/// Return the current banner status, or healthy if no state is registered.
pub fn status(app: &AppHandle) -> StorageHealthStatus {
    app.try_state::<StorageHealth>()
        .map(|health| health.status())
        .unwrap_or_default()
}

fn announce(app: &AppHandle<impl Runtime>, next: StorageHealthStatus) -> bool {
    let Some(changed) = app
        .try_state::<StorageHealth>()
        .and_then(|health| health.replace(next))
    else {
        return false;
    };
    let _ = app.emit(EVENT, changed);
    true
}

/// Return the result of a non-scan write. Report any error in storage health.
///
/// `what` starts the banner sentence. Pass a capitalized operation label.
pub fn checked<T>(
    app: &AppHandle<impl Runtime>,
    what: &str,
    result: anyhow::Result<T>,
) -> anyhow::Result<T> {
    if let Err(error) = &result {
        note_failure(app, what, error);
    }
    result
}

/// Return the result of a scan operation that needs the session index.
///
/// Report errors in storage health except `SQLITE_BUSY` and `SQLITE_LOCKED`.
/// The scan handles those errors through retry and its own diagnostics.
pub(crate) fn checked_scan_storage<T>(
    app: &AppHandle<impl Runtime>,
    what: &str,
    result: anyhow::Result<T>,
) -> anyhow::Result<T> {
    if let Err(error) = &result
        && sqlite_contention(error).is_none()
    {
        note_failure(app, what, error);
    }
    result
}

#[cfg(test)]
mod tests {
    use rusqlite::ffi;

    use super::*;

    #[test]
    fn a_healthy_store_reports_nothing_to_show() {
        let health = StorageHealth::default();
        let status = health.status();
        assert!(!status.failing);
        assert!(status.message.is_none());
    }

    #[test]
    fn only_a_change_is_worth_announcing() {
        let health = StorageHealth::default();
        let failing = StorageHealthStatus {
            failing: true,
            message: Some("the session index could not be written: disk full".into()),
        };

        assert!(
            health.replace(failing.clone()).is_some(),
            "the first failure is news"
        );
        assert!(
            health.replace(failing.clone()).is_none(),
            "a scan can run again soon; the same failure is not news every time"
        );

        // A *different* failure is news again, because it names something else.
        let other = StorageHealthStatus {
            failing: true,
            message: Some("the scan bookkeeping could not be written: database is locked".into()),
        };
        assert!(health.replace(other).is_some());

        assert!(
            health.replace(StorageHealthStatus::default()).is_some(),
            "recovery is news"
        );
        assert!(health.replace(StorageHealthStatus::default()).is_none());
    }

    #[test]
    fn the_message_names_the_part_of_the_app_that_stopped_working() {
        let error = rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_READONLY),
            Some("attempt to write a readonly database".into()),
        );
        let message = message_for("The session index", &error.into());
        assert!(message.contains("The session index"));
        assert!(message.contains("Check access"));
        assert!(!message.contains("readonly"));
    }

    #[test]
    fn only_scan_writes_keep_contention_out_of_storage_health() {
        let app = tauri::test::mock_app();
        app.manage(StorageHealth::default());
        let health = app.state::<StorageHealth>();
        let app = app.handle();

        for code in [ffi::SQLITE_BUSY_SNAPSHOT, ffi::SQLITE_LOCKED] {
            let busy = || -> anyhow::Result<()> {
                Err(rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into())
            };
            let error = checked_scan_storage(app, "The session index", busy()).unwrap_err();
            assert_eq!(sqlite_contention(&error), Some(code));
            assert_eq!(health.status(), StorageHealthStatus::default());

            let error = checked(app, "Provider usage history", busy()).unwrap_err();
            assert_eq!(sqlite_contention(&error), Some(code));
            let failing = health.status();
            assert!(failing.failing);
            assert_eq!(
                failing.message.as_deref(),
                Some("Provider usage history could not be saved. The database is busy")
            );

            assert!(checked_scan_storage(app, "The session index", busy()).is_err());
            assert_eq!(health.status(), failing);
            note_ok(app);
        }
    }

    #[test]
    fn the_status_serializes_as_the_shape_the_popover_renders() {
        let json = serde_json::to_value(StorageHealthStatus {
            failing: true,
            message: Some("the session index could not be written: disk full".into()),
        })
        .unwrap();
        assert_eq!(json["failing"], true);
        assert!(json["message"].as_str().unwrap().contains("disk full"));

        let healthy = serde_json::to_value(StorageHealthStatus::default()).unwrap();
        assert_eq!(healthy["failing"], false);
        assert!(healthy["message"].is_null());
    }
}
