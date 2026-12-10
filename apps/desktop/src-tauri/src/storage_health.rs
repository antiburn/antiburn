//! Reports local database failures that prevent the app from saving data.
//!
//! Scans handle SQLite contention through scan retry and diagnostics. A busy
//! or locked scan write leaves the banner unchanged. Other writes report
//! contention like any other failure.
//!
//! A scan can also report a database read failure that stops session admission.
//! A confirmed write clears only its own operation's failure. This module does
//! not track database startup. It emits an event only when the banner changes.

use std::{collections::BTreeMap, sync::Mutex};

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
    /// The operation named by the current warning.
    pub(crate) operation: Option<StorageOperation>,
    /// Increases when the warning changes. The popover ignores older updates.
    pub revision: u64,
}

/// Database operations that can fail and recover independently.
/// The popover shows the first active failure in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) enum StorageOperation {
    SessionIndex,
    FolderPermissions,
    ScanResults,
    ProviderUsageHistory,
}

impl StorageOperation {
    fn label(self) -> &'static str {
        match self {
            Self::SessionIndex => "The session index",
            Self::FolderPermissions => "Folder permission results",
            Self::ScanResults => "The scan results",
            Self::ProviderUsageHistory => "Provider usage history",
        }
    }
}

/// Active storage failures, registered as Tauri managed state.
#[derive(Default)]
pub struct StorageHealth(Mutex<StorageFailures>);

#[derive(Default)]
struct StorageFailures {
    active: BTreeMap<StorageOperation, String>,
    revision: u64,
}

impl StorageHealth {
    /// Return the current banner status.
    pub fn status(&self) -> StorageHealthStatus {
        self.lock().status()
    }

    /// Update one operation and return the banner only if it changes.
    fn replace_failure(
        &self,
        operation: StorageOperation,
        message: Option<String>,
    ) -> Option<StorageHealthStatus> {
        let mut failures = self.lock();
        let before = failures.status();
        if let Some(message) = message {
            failures.active.insert(operation, message);
        } else {
            failures.active.remove(&operation);
        }
        let mut after = failures.status();
        if before == after {
            return None;
        }
        failures.revision += 1;
        after.revision = failures.revision;
        Some(after)
    }

    /// A poisoned lock still holds a usable status: the panic that poisoned it
    /// happened in a caller.
    fn lock(&self) -> std::sync::MutexGuard<'_, StorageFailures> {
        self.0
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }
}

impl StorageFailures {
    fn status(&self) -> StorageHealthStatus {
        let failure = self.active.first_key_value();
        StorageHealthStatus {
            failing: failure.is_some(),
            message: failure.map(|(_, message)| message.clone()),
            operation: failure.map(|(operation, _)| *operation),
            revision: self.revision,
        }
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
fn note_failure(app: &AppHandle<impl Runtime>, operation: StorageOperation, error: &anyhow::Error) {
    let label = operation.label();
    if announce(app, operation, Some(message_for(label, error))) {
        ::tracing::warn!(
            event = "storage_write_failed",
            operation = label,
            sqlite_code = sqlite_error(error).map(|error| error.extended_code),
            error = %error
        );
    }
}

/// Clear this operation's failure after a confirmed write. A no-op does not count.
pub(crate) fn note_ok(app: &AppHandle<impl Runtime>, operation: StorageOperation) {
    announce(app, operation, None);
}

/// Return the current banner status, or healthy if no state is registered.
pub fn status(app: &AppHandle) -> StorageHealthStatus {
    app.try_state::<StorageHealth>()
        .map(|health| health.status())
        .unwrap_or_default()
}

fn announce(
    app: &AppHandle<impl Runtime>,
    operation: StorageOperation,
    message: Option<String>,
) -> bool {
    let Some(changed) = app
        .try_state::<StorageHealth>()
        .and_then(|health| health.replace_failure(operation, message))
    else {
        return false;
    };
    let _ = app.emit(EVENT, changed);
    true
}

/// Return the original database result. Scan contention stays with scan retry.
/// Report other failures in storage health.
pub(crate) fn checked<T>(
    app: &AppHandle<impl Runtime>,
    operation: StorageOperation,
    result: anyhow::Result<T>,
) -> anyhow::Result<T> {
    if let Err(error) = &result
        && (operation == StorageOperation::ProviderUsageHistory
            || sqlite_contention(error).is_none())
    {
        note_failure(app, operation, error);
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
        let operation = StorageOperation::SessionIndex;
        let failing = "The session index could not be saved. Free some disk space and retry";

        assert!(
            health
                .replace_failure(operation, Some(failing.into()))
                .is_some(),
            "the first failure is news"
        );
        assert!(
            health
                .replace_failure(operation, Some(failing.into()))
                .is_none(),
            "a scan can run again soon; the same failure is not news every time"
        );

        // A different error can require a different recovery step.
        let other = "The session index could not be saved. Check access to Antiburn's data folder and retry";
        assert!(
            health
                .replace_failure(operation, Some(other.into()))
                .is_some()
        );

        assert!(
            health.replace_failure(operation, None).is_some(),
            "recovery is news"
        );
        assert!(health.replace_failure(operation, None).is_none());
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
            let error = checked(app, StorageOperation::SessionIndex, busy()).unwrap_err();
            assert_eq!(sqlite_contention(&error), Some(code));
            assert!(!health.status().failing);

            let error = checked(app, StorageOperation::ProviderUsageHistory, busy()).unwrap_err();
            assert_eq!(sqlite_contention(&error), Some(code));
            let failing = health.status();
            assert!(failing.failing);
            assert_eq!(
                failing.message.as_deref(),
                Some("Provider usage history could not be saved. The database is busy")
            );

            assert!(checked(app, StorageOperation::SessionIndex, busy()).is_err());
            assert_eq!(health.status(), failing);
            note_ok(app, StorageOperation::ProviderUsageHistory);
        }
    }

    #[test]
    fn provider_usage_recovery_keeps_an_active_scan_failure() {
        let app = tauri::test::mock_app();
        app.manage(StorageHealth::default());
        let health = app.state::<StorageHealth>();
        let app = app.handle();
        let error = |code| rusqlite::Error::SqliteFailure(ffi::Error::new(code), None).into();

        let _ = checked::<()>(
            app,
            StorageOperation::SessionIndex,
            Err(error(ffi::SQLITE_FULL)),
        );
        let scan_failure = health.status();
        assert!(scan_failure.failing);
        let _ = checked::<()>(
            app,
            StorageOperation::ProviderUsageHistory,
            Err(error(ffi::SQLITE_BUSY)),
        );
        assert_eq!(health.status(), scan_failure);

        note_ok(app, StorageOperation::ProviderUsageHistory);
        assert_eq!(health.status(), scan_failure);

        let _ = checked::<()>(
            app,
            StorageOperation::ProviderUsageHistory,
            Err(error(ffi::SQLITE_BUSY)),
        );
        note_ok(app, StorageOperation::SessionIndex);
        assert_eq!(
            health.status().message.as_deref(),
            Some("Provider usage history could not be saved. The database is busy")
        );
        note_ok(app, StorageOperation::ProviderUsageHistory);
        let recovered = health.status();
        assert!(!recovered.failing);
        assert!(recovered.revision > scan_failure.revision);
    }

    #[test]
    fn the_status_serializes_as_the_shape_the_popover_renders() {
        let json = serde_json::to_value(StorageHealthStatus {
            failing: true,
            message: Some("the session index could not be written: disk full".into()),
            operation: Some(StorageOperation::SessionIndex),
            revision: 1,
        })
        .unwrap();
        assert_eq!(json["failing"], true);
        assert!(json["message"].as_str().unwrap().contains("disk full"));
        assert_eq!(json["operation"], "sessionIndex");
        assert_eq!(json["revision"], 1);

        let healthy = serde_json::to_value(StorageHealthStatus::default()).unwrap();
        assert_eq!(healthy["failing"], false);
        assert!(healthy["message"].is_null());
        assert!(healthy["operation"].is_null());
    }
}
