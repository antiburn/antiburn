//! Keep approved wire IDs while the live store uses stable volume evidence.

use crate::store::Store;
use antiburn_cloud_capture::Error;
use antiburn_cloud_sync::policy::PolicyOwner;
use rusqlite::{Transaction, params};
use std::{
    collections::BTreeMap,
    sync::{LazyLock, RwLock},
};

// Reopen checks also run inside queue transactions. They must not lock SQLite
// again. Both keys include the service, account, provider and store location.
static ALIASES: LazyLock<RwLock<BTreeMap<String, String>>> = LazyLock::new(Default::default);

/// Load the committed mappings before a worker can resume saved requests.
pub(super) fn restore(tx: &Transaction<'_>) -> anyhow::Result<()> {
    let mut rows = tx.prepare("SELECT stable, original FROM cloud_store_alias")?;
    let aliases = rows
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect::<rusqlite::Result<BTreeMap<String, String>>>()?;
    ALIASES
        .write()
        .map_err(|_| anyhow::anyhow!("Store identity lock failed"))?
        .extend(aliases);
    Ok(())
}

pub(super) fn resolve(stable: String) -> Result<String, Error> {
    Ok(ALIASES
        .read()
        .map_err(|_| Error::InvalidIdentity)?
        .get(&stable)
        .cloned()
        .unwrap_or(stable))
}

/// Pending deliveries can open before the first inventory. After adoption
/// they must prove the saved volume, even if the old device number matches.
pub(super) fn matches(stable: Option<&str>, legacy: &str, expected: &str) -> bool {
    let Ok(aliases) = ALIASES.read() else {
        return false;
    };
    if let Some(stable) = stable {
        if let Some(original) = aliases.get(stable) {
            return expected == original;
        }
        if stable == expected {
            return true;
        }
    }
    legacy == expected && !aliases.values().any(|original| original == expected)
}

/// Only adopt an exact legacy approval. A collision leaves both stores alone.
/// Recheck admission after any lock wait and hold it through the commit.
pub(super) fn adopt<G>(
    store: &Store,
    owner: &PolicyOwner,
    stable: Option<String>,
    legacy: String,
    admit: &impl Fn() -> Option<G>,
) -> Result<String, Error> {
    let owner = serde_json::to_string(owner).map_err(|_| Error::InvalidIdentity)?;
    let mut db = store.lock();
    if admit().is_none() {
        return Err(Error::Busy);
    }
    let tx = db.transaction().map_err(|_| Error::InvalidSource)?;
    let Some(stable) = stable else {
        let approved: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM cloud_policy_approval WHERE owner=?1 AND scope=?2)
             AND NOT EXISTS(SELECT 1 FROM cloud_store_alias WHERE original=?2)",
                params![owner, legacy],
                |row| row.get(0),
            )
            .map_err(|_| Error::InvalidSource)?;
        let _admission = admit().ok_or(Error::Busy)?;
        return approved.then_some(legacy).ok_or(Error::InvalidSource);
    };
    let original = adopt_in(&tx, &owner, &stable, &legacy).map_err(|_| Error::InvalidSource)?;
    if let Some(original) = original {
        let mut aliases = ALIASES.write().map_err(|_| Error::InvalidIdentity)?;
        let _admission = admit().ok_or(Error::Busy)?;
        tx.commit().map_err(|_| Error::InvalidSource)?;
        aliases.insert(stable, original.clone());
        return Ok(original);
    }
    let _admission = admit().ok_or(Error::Busy)?;
    tx.commit().map_err(|_| Error::InvalidSource)?;
    Ok(stable)
}

fn adopt_in(
    tx: &Transaction<'_>,
    owner: &str,
    stable: &str,
    legacy: &str,
) -> rusqlite::Result<Option<String>> {
    use rusqlite::OptionalExtension;
    tx.execute(
        "INSERT INTO cloud_store_alias(stable, original)
         SELECT ?2, ?3 WHERE EXISTS (
             SELECT 1 FROM cloud_policy_approval WHERE owner=?1 AND scope=?3
         ) AND NOT EXISTS (
             SELECT 1 FROM cloud_policy_approval WHERE owner=?1 AND scope=?2
         ) ON CONFLICT(stable) DO NOTHING",
        params![owner, stable, legacy],
    )?;
    tx.query_row(
        "SELECT original FROM cloud_store_alias WHERE stable=?1",
        [stable],
        |row| row.get(0),
    )
    .optional()
}

#[cfg(test)]
#[path = "tests/store_migration_integration_tests.rs"]
mod tests;
