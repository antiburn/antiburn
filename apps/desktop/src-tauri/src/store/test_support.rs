use antiburn_local::analysis::{
    EvidenceSource, SessionEvidenceAccumulator, SourceCapabilities, SourceKind, TurnFacts,
};

use super::SessionKey;

pub(crate) fn evidence_json(key: &SessionKey) -> String {
    let evidence = SessionEvidenceAccumulator::new(EvidenceSource {
        agent: key.agent.clone(),
        session_id: key.session_id.clone(),
        kind: SourceKind::Jsonl,
        capabilities: SourceCapabilities::claude(),
    })
    .evidence(&TurnFacts::default());
    serde_json::to_string(&evidence).expect("serialize test evidence")
}

/// A migrated database that new test stores start from.
///
/// Nextest runs each test in its own process, so an in-memory template cannot
/// be shared. The first process that needs the template runs the real
/// migrations and saves the result beside the test executable. A rebuilt
/// executable replaces the file, so the template always matches the compiled
/// migrations.
pub(crate) mod migrated_template {
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::time::Duration;

    use anyhow::{Context, Result, ensure};
    use rusqlite::backup::Backup;
    use rusqlite::{Connection, OpenFlags};

    use crate::store::Store;
    use crate::store::schema::PROVIDER_ACCOUNT_ROLLOUT_KEY;

    /// Copy the template into `connection` if its database has no content.
    ///
    /// A database that already has a schema or a version stays unchanged, so
    /// migration tests still run the migrations that they need.
    pub(crate) fn load_if_new(connection: Connection) -> Result<Connection> {
        let is_new: bool = connection.query_row(
            "SELECT NOT EXISTS(SELECT 1 FROM sqlite_master)
                AND (SELECT user_version FROM pragma_user_version) = 0",
            [],
            |row| row.get(0),
        )?;
        if is_new {
            load(path(), connection)
        } else {
            Ok(connection)
        }
    }

    /// Replace the content of `connection` with the database at `template`,
    /// and set its creation time to the current time.
    pub(crate) fn load(template: &Path, mut connection: Connection) -> Result<Connection> {
        // `Store::from_connection` sets the product value after this copy.
        connection.pragma_update(None, "synchronous", "OFF")?;
        let template = Connection::open_with_flags(template, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
        copy(&template, &mut connection)?;
        // A migration records the time at which it creates the database.
        let updated = connection.execute(
            "UPDATE setting SET value = CAST(strftime('%s', 'now') AS TEXT) WHERE key = ?1",
            [PROVIDER_ACCOUNT_ROLLOUT_KEY],
        )?;
        ensure!(updated == 1, "the template has no creation time");
        Ok(connection)
    }

    fn copy(source: &Connection, destination: &mut Connection) -> Result<()> {
        let backup = Backup::new(source, destination)?;
        Ok(backup.run_to_completion(i32::MAX, Duration::from_millis(10), None)?)
    }

    fn path() -> &'static Path {
        static PATH: OnceLock<PathBuf> = OnceLock::new();
        PATH.get_or_init(|| create().expect("create the migrated test database"))
    }

    fn create() -> Result<PathBuf> {
        let executable = std::env::current_exe()?;
        let built_at = executable.metadata()?.modified()?;
        let path = executable.with_extension("store-template.sqlite3");
        let is_current = || {
            path.metadata()
                .and_then(|metadata| metadata.modified())
                .is_ok_and(|created_at| created_at >= built_at)
        };
        if is_current() {
            return Ok(path);
        }

        let directory = tempfile::tempdir_in(executable.parent().context("no test directory")?)?;
        let partial = directory.path().join("template.sqlite3");
        let migrated = Store::from_connection(Connection::open_in_memory()?, PathBuf::new())?;
        // The connection closes here. Windows cannot rename an open file.
        copy(&migrated.lock(), &mut Connection::open(&partial)?)?;
        // Several test processes can create the template at the same time.
        // Windows refuses to replace a file that another process has open. That
        // file is then a current template from a different process.
        if let Err(error) = std::fs::rename(&partial, &path)
            && !is_current()
        {
            return Err(error).context("save the migrated test database");
        }
        Ok(path)
    }
}
