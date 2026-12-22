use super::{Store, now_rfc3339};
use anyhow::Result;
use rusqlite::params;

impl Store {
    #[cfg(test)]
    pub fn record_agent_scan(
        &self,
        agent: &str,
        cursor_epoch: Option<i64>,
        seen: i64,
    ) -> Result<()> {
        self.record_scan_totals(&[(agent.to_owned(), seen, cursor_epoch)], || false)?;
        Ok(())
    }

    /// Save all agent totals together so a failed pass can retry the write.
    /// Check cancellation under the store lock so totals cannot survive an index clear.
    pub(crate) fn record_scan_totals(
        &self,
        totals: &[(String, i64, Option<i64>)],
        stopped: impl FnOnce() -> bool,
    ) -> Result<bool> {
        let mut connection = self.lock();
        if stopped() {
            return Ok(false);
        }
        let transaction = connection.transaction()?;
        let completed_at = now_rfc3339();
        for (agent, seen, cursor_epoch) in totals {
            transaction.execute(
                "INSERT INTO scan_state (agent, last_completed_at, cursor_epoch, sessions_seen)
                 VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(agent) DO UPDATE SET
                     last_completed_at = excluded.last_completed_at,
                     cursor_epoch = COALESCE(MAX(scan_state.cursor_epoch, excluded.cursor_epoch),
                                             scan_state.cursor_epoch, excluded.cursor_epoch),
                     sessions_seen = excluded.sessions_seen",
                params![agent, completed_at, cursor_epoch, seen],
            )?;
        }
        transaction.commit()?;
        Ok(true)
    }

    /// Return each agent's last completed scan time and session count.
    pub fn scan_state(&self) -> Result<Vec<(String, Option<String>, i64)>> {
        let connection = self.lock();
        let mut statement = connection.prepare(
            "SELECT agent, last_completed_at, sessions_seen FROM scan_state ORDER BY agent",
        )?;
        let rows = statement.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
        Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
    }
}
