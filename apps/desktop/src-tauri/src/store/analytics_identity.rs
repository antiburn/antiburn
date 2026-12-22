//! Durable account binding and pending analytics delivery.

use anyhow::Result;
use rusqlite::OptionalExtension;
#[cfg(any(feature = "cloud", test))]
use rusqlite::params;

use super::Store;

impl Store {
    pub(crate) fn analytics_user_id(&self) -> Result<Option<String>> {
        Ok(self.lock().query_row(
            "SELECT (SELECT user_id FROM analytics_identity WHERE id = 1)",
            [],
            |row| row.get(0),
        )?)
    }

    /// Bind only the installation the caller observed. An account change must
    /// retire it first. Return the row ID of the new ID-only identify event.
    #[cfg(any(feature = "cloud", test))]
    pub(crate) fn bind_analytics_user(
        &self,
        user_id: &str,
        install_id: &str,
        session_id: &str,
    ) -> Result<i64> {
        anyhow::ensure!(
            !user_id.trim().is_empty()
                && !install_id.trim().is_empty()
                && !session_id.trim().is_empty(),
            "missing analytics identifier"
        );
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let matched = tx.execute(
            "UPDATE analytics_identity SET user_id = ?1
             WHERE id = 1 AND install_id = ?2 AND (user_id IS NULL OR user_id = ?1)",
            params![user_id, install_id],
        )?;
        anyhow::ensure!(matched == 1, "analytics identity changed");
        tx.execute(
            "UPDATE analytics_event SET payload = json_set(payload, '$.userId', ?1)
             WHERE name NOT IN ('identify', 'antiburn.analytics_opted_out')
               AND CASE WHEN json_valid(payload) THEN
                   json_extract(payload, '$.anonymousId') = ?2
                   AND coalesce(json_extract(payload, '$.userId'), '') = ''
               ELSE 0 END",
            params![user_id, install_id],
        )?;
        let row = Self::insert_identify(&tx, user_id, install_id, session_id)?;
        tx.commit()?;
        Ok(row)
    }

    /// A verified profile refresh does not bind historical events.
    #[cfg(feature = "cloud")]
    pub(crate) fn queue_identify(
        &self,
        user_id: &str,
        install_id: &str,
        session_id: &str,
    ) -> Result<i64> {
        let mut connection = self.lock();
        let tx = connection.transaction()?;
        let row = Self::insert_identify(&tx, user_id, install_id, session_id)?;
        tx.commit()?;
        Ok(row)
    }

    #[cfg(any(feature = "cloud", test))]
    fn insert_identify(
        tx: &rusqlite::Transaction<'_>,
        user_id: &str,
        install_id: &str,
        session_id: &str,
    ) -> Result<i64> {
        let payload = serde_json::json!({
            "platform": "desktop",
            "anonymousId": install_id,
            "sessionId": session_id,
            "userId": user_id,
        });
        Self::queue_analytics_event_in(tx, "identify", &payload.to_string())?;
        Ok(tx.last_insert_rowid())
    }

    /// Leave already captured events attached to their original identities.
    #[cfg(any(feature = "cloud", test))]
    pub(crate) fn retire_analytics_identity(&self) -> Result<()> {
        self.lock().execute("DELETE FROM analytics_identity", [])?;
        Ok(())
    }

    /// A loaded batch may predate a bind, withdrawal or queue eviction.
    pub(crate) fn analytics_payload(&self, id: i64) -> Result<Option<String>> {
        Ok(self
            .lock()
            .query_row(
                "SELECT payload FROM analytics_event WHERE id = ?1",
                [id],
                |row| row.get(0),
            )
            .optional()?)
    }
}
