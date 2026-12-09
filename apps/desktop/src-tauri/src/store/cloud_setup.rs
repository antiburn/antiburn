//! Store the onboarding screen preference for an account and Personal workspace.

use super::Store;
use anyhow::{Result, ensure};
use rusqlite::{OptionalExtension, params};

impl Store {
    /// Initialize onboarding storage before reading or saving the draft.
    /// Use a separate table so old setup data cannot become current preferences.
    pub(crate) fn initialize_cloud_setup(&self) -> Result<()> {
        self.lock().execute_batch(
            "CREATE TABLE IF NOT EXISTS cloud_onboarding_draft (
                account_id TEXT NOT NULL,
                workspace_id TEXT NOT NULL,
                draft_json TEXT NOT NULL CHECK(length(CAST(draft_json AS BLOB)) <= 524288),
                PRIMARY KEY (account_id, workspace_id)
            );",
        )?;
        Ok(())
    }

    /// Read the draft for this account and workspace on a blocking worker.
    /// Return `None` only if there is no saved preference.
    pub(crate) fn cloud_draft(&self, account: &str, workspace: &str) -> Result<Option<String>> {
        Ok(self
            .lock()
            .query_row(
                "SELECT draft_json FROM cloud_onboarding_draft
                 WHERE account_id = ?1 AND workspace_id = ?2",
                params![account, workspace],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Save the bounded onboarding preference in one SQLite statement.
    /// The caller checks current account authority and runs this on a blocking worker.
    pub(crate) fn save_cloud_draft(
        &self,
        account: &str,
        workspace: &str,
        draft: &str,
    ) -> Result<()> {
        ensure!(
            !account.is_empty() && !workspace.is_empty(),
            "Cloud account is required"
        );
        ensure!(draft.len() <= 524_288, "Cloud setup exceeds its size limit");
        self.lock().execute(
            "INSERT INTO cloud_onboarding_draft (account_id, workspace_id, draft_json)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(account_id, workspace_id) DO UPDATE SET draft_json = excluded.draft_json",
            params![account, workspace, draft],
        )?;
        Ok(())
    }
}

#[cfg(test)]
#[path = "tests/cloud_setup_integration_tests.rs"]
mod tests;
