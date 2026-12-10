//! Store the onboarding screen preference for an account and Personal workspace.

use super::Store;
use anyhow::{Result, ensure};
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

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
            );
             CREATE TABLE IF NOT EXISTS cloud_session_observation_binding (
                issuer TEXT NOT NULL,
                resource TEXT NOT NULL,
                account_id TEXT NOT NULL,
                source_id TEXT NOT NULL,
                source_version TEXT NOT NULL,
                agent TEXT NOT NULL,
                session_id TEXT NOT NULL,
                source_revision TEXT NOT NULL,
                PRIMARY KEY(issuer, resource, account_id, source_id, source_version)
             );
             CREATE INDEX IF NOT EXISTS cloud_session_observation_row
                ON cloud_session_observation_binding(issuer, resource, account_id, agent, session_id, source_revision);
             CREATE TABLE IF NOT EXISTS cloud_session_workspace_access (
                account_id TEXT NOT NULL,
                issuer_origin TEXT NOT NULL,
                resource_origin TEXT NOT NULL,
                personal_destination_id TEXT NOT NULL,
                team_ids_json TEXT NOT NULL CHECK(length(team_ids_json) <= 65536),
                PRIMARY KEY(account_id, issuer_origin, resource_origin, personal_destination_id)
             );
             CREATE TABLE IF NOT EXISTS cloud_session_workspace_names (
                account_id TEXT NOT NULL,
                issuer_origin TEXT NOT NULL,
                resource_origin TEXT NOT NULL,
                personal_destination_id TEXT NOT NULL,
                team_names_json TEXT NOT NULL CHECK(length(team_names_json) <= 65536),
                PRIMARY KEY(account_id, issuer_origin, resource_origin, personal_destination_id),
                FOREIGN KEY(account_id, issuer_origin, resource_origin, personal_destination_id)
                    REFERENCES cloud_session_workspace_access ON DELETE CASCADE
             );",
        )?;
        Ok(())
    }

    /// Read the draft for this account and workspace on a blocking worker.
    /// Return `None` only if there is no saved preference.
    pub(crate) fn cloud_draft(&self, account: &str, workspace: &str) -> Result<Option<String>> {
        Self::cloud_draft_in(&self.lock(), account, workspace)
    }

    /// Read and update the draft under one writer lock. Return `None` from the
    /// update to preserve a draft that a concurrent Start has already completed.
    pub(crate) fn update_cloud_draft(
        &self,
        account: &str,
        workspace: &str,
        update: impl FnOnce(Option<String>) -> Result<Option<String>>,
    ) -> Result<()> {
        let mut connection = self.lock();
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        if let Some(draft) = update(Self::cloud_draft_in(&tx, account, workspace)?)? {
            Self::write_cloud_draft_in(&tx, account, workspace, &draft)?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Read the current screen beside a folder policy change.
    pub(crate) fn cloud_draft_in(
        connection: &Connection,
        account: &str,
        workspace: &str,
    ) -> Result<Option<String>> {
        Ok(connection
            .query_row(
                "SELECT draft_json FROM cloud_onboarding_draft
                 WHERE account_id = ?1 AND workspace_id = ?2",
                params![account, workspace],
                |row| row.get(0),
            )
            .optional()?)
    }

    /// Write the new screen in the caller's transaction.
    pub(crate) fn write_cloud_draft_in(
        connection: &Connection,
        account: &str,
        workspace: &str,
        draft: &str,
    ) -> Result<()> {
        ensure!(
            !account.is_empty() && !workspace.is_empty(),
            "Cloud account is required"
        );
        ensure!(draft.len() <= 524_288, "Cloud setup exceeds its size limit");
        connection.execute(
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
