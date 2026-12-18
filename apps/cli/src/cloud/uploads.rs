//! Compare authorized queue selections without opening provider stores.

use std::collections::{BTreeMap, BTreeSet};

use rusqlite::{Connection, params};
use serde::{Deserialize, Serialize};

use super::{CloudClient, receipt::safe_capture_id, workspaces};
use crate::{config::Config, search::open_session_database};

#[cfg(test)]
#[path = "tests/upload_locator_tests.rs"]
mod tests;

const UNAVAILABLE: &str = "could not verify local upload bindings; check Desktop sync and retry";

/// Only the workspace list goes over the network. Keep the local read in one snapshot.
pub(crate) async fn report(config: Config, native_id: String) -> Result<String, String> {
    if native_id.is_empty() || native_id.len() > 128 || native_id.chars().any(char::is_control) {
        return Err("provide an exact provider session ID of 1 to 128 bytes".into());
    }
    let client = CloudClient::connect(&config)
        .await?
        .ok_or(super::SIGNED_OUT)?;
    let ids = workspaces::readable_ids(&client).await?;
    let origin = client.origin.origin().ascii_serialization();
    let personal = client.personal_workspace_id.to_string();
    let report = tokio::task::spawn_blocking(move || {
        let mut db = open_session_database(&config).map_err(|_| UNAVAILABLE)?;
        let tx = db.transaction().map_err(|_| UNAVAILABLE)?;
        bindings(&tx, &origin, &personal, &ids, &native_id)
    })
    .await
    .map_err(|_| UNAVAILABLE)??;
    crate::read_json::render(&report)
}

#[derive(Serialize)]
struct Report {
    cli_version: &'static str,
    native_session_hash: String,
    account_hash: String,
    binding_count: usize,
    source_count: usize,
    delivery_count: usize,
    bindings: Vec<Binding>,
}

#[derive(Serialize, Eq, PartialEq, Ord, PartialOrd)]
struct Identity {
    format: Format,
    native_agent_hash: Option<String>,
    workspace_hash: String,
    store_hash: String,
    store_scope_version: Option<u8>,
    source_hash: String,
    local_session_hash: String,
}

#[derive(Serialize)]
struct Binding {
    #[serde(flatten)]
    identity: Identity,
    version_count: usize,
    deliveries: Vec<Delivery>,
}

#[derive(Serialize, Eq, PartialEq, Ord, PartialOrd)]
struct Delivery {
    capture_hash: String,
    source_version_hash: String,
    state: String,
}

#[derive(Deserialize, Serialize, Clone, Copy, Eq, PartialEq, Ord, PartialOrd)]
enum Format {
    ClaudeJsonl,
    CodexJsonl,
    PiJsonl,
    OpenCodeSqliteV2,
    CursorIdeComposer,
    CursorCliAgentJsonl,
}

#[derive(Deserialize)]
struct Locator {
    format: Format,
    location: String,
    source_scope_id: String,
    native_session_id: String,
    native_agent_id: Option<String>,
}

impl Locator {
    fn store_scope_version(&self) -> Option<u8> {
        if self.source_scope_id.starts_with("source-v2-") {
            Some(2)
        } else if self.source_scope_id.starts_with("source-v3-") {
            Some(3)
        } else {
            None
        }
    }

    /// Match the scoped provider key. Indexed session IDs can include a local store suffix.
    fn matches(&self, agent: &str, source: &str, native_id: &str) -> bool {
        if self.native_session_id != native_id
            || !safe_capture_id(&self.source_scope_id)
            || !std::path::Path::new(&self.location).is_absolute()
        {
            return false;
        }
        let key = match (self.format, agent, &self.native_agent_id) {
            (Format::ClaudeJsonl, "claude-code", None) if safe_capture_id(native_id) => {
                native_id.to_owned()
            }
            (Format::ClaudeJsonl, "claude-code", Some(child))
                if safe_capture_id(native_id) && safe_capture_id(child) =>
            {
                format!("{native_id}/subagents/agent-{child}")
            }
            (Format::CodexJsonl, "codex", None) => format!("codex/{native_id}"),
            (Format::PiJsonl, "pi", None) => format!("pi/{native_id}"),
            (Format::CursorIdeComposer, "cursor", None) => format!("cursor/ide/{native_id}"),
            (Format::CursorCliAgentJsonl, "cursor", None) => format!("cursor/cli/{native_id}"),
            (Format::OpenCodeSqliteV2, "opencode", None) => {
                let Some(key) = super::receipt::opencode_key(&self.location, native_id) else {
                    return false;
                };
                key
            }
            _ => return false,
        };
        source == format!("{}/{key}", self.source_scope_id)
    }
}

fn hash(field: &str, value: &str) -> String {
    super::receipt::sha256_hex(&format!("{field}\0{value}"))
}

/// The broker identifies the owner by service and Personal workspace. Never pick
/// one account or issuer when more than one saved owner matches that pair.
fn owner(db: &Connection, origin: &str, personal: &str) -> rusqlite::Result<(String, String)> {
    db.query_row(
        "SELECT account_id, issuer_origin FROM cloud_session_workspace_access
         WHERE resource_origin = ?1 AND personal_destination_id = ?2
         GROUP BY resource_origin, personal_destination_id
         HAVING count(*) = 1 AND account_id <> '' AND issuer_origin <> ''",
        [origin, personal],
        |row| Ok((row.get(0)?, row.get(1)?)),
    )
}

/// Require both the discovery binding for this version and the queue's frozen identity.
/// CASE keeps malformed selections out of every JSON read, regardless of predicate order.
const SELECTIONS: &str = "
    WITH deliveries AS (
        SELECT issuer, resource, account_id, destination_id, source_id, capture_id, state,
               CASE WHEN json_valid(CAST(selection AS TEXT)) THEN CAST(selection AS TEXT) END AS selection
        FROM sync_deliveries
        WHERE issuer = ?1 AND resource = ?2 AND account_id = ?3
          AND destination_id IN (SELECT value FROM json_each(?4))
    )
    SELECT d.destination_id, d.source_id, b.session_id, b.agent,
           json_extract(d.selection, '$.locator'),
           d.capture_id, b.source_version, d.state
    FROM deliveries d
    JOIN cloud_session_observation_binding b USING (issuer, resource, account_id, source_id)
    WHERE json_extract(d.selection, '$.locator.native_session_id') = ?5
      AND json_extract(d.selection, '$.source_version') = b.source_version
      AND json_extract(d.selection, '$.service.issuer') = d.issuer
      AND json_extract(d.selection, '$.service.resource') = d.resource
      AND json_extract(d.selection, '$.identity.account_id') = d.account_id
      AND json_extract(d.selection, '$.identity.destination_id') = d.destination_id
      AND json_extract(d.selection, '$.identity.source_id') = d.source_id
      AND json_extract(d.selection, '$.identity.capture_id') = d.capture_id
      AND b.source_revision <> '' AND b.session_id <> '' AND b.source_version <> ''
      AND d.capture_id <> ''
      AND d.state IN ('selected','frozen','accepted','stale','blocked','revoked','recovery_required','cancelled')
    LIMIT 1001";

fn bindings(
    db: &Connection,
    origin: &str,
    personal: &str,
    ids: &[String],
    native_id: &str,
) -> Result<Report, &'static str> {
    let (account, issuer) = owner(db, origin, personal).map_err(|_| UNAVAILABLE)?;
    let ids = serde_json::to_string(ids).map_err(|_| UNAVAILABLE)?;
    let mut stmt = db.prepare(SELECTIONS).map_err(|_| UNAVAILABLE)?;
    let rows = stmt
        .query_map(params![issuer, origin, account, ids, native_id], |row| {
            let value: String = row.get(4)?;
            let Ok(locator) = serde_json::from_str::<Locator>(&value) else {
                return Ok(None);
            };
            let source: String = row.get(1)?;
            if !locator.matches(&row.get::<_, String>(3)?, &source, native_id) {
                return Ok(None);
            }
            Ok(Some((
                Identity {
                    store_scope_version: locator.store_scope_version(),
                    format: locator.format,
                    native_agent_hash: locator.native_agent_id.map(|id| hash("native_agent", &id)),
                    workspace_hash: hash("workspace", row.get_ref(0)?.as_str()?),
                    store_hash: hash("store", &locator.source_scope_id),
                    source_hash: super::receipt::sha256_hex(&source),
                    local_session_hash: hash("local_session", row.get_ref(2)?.as_str()?),
                },
                Delivery {
                    capture_hash: hash("capture", row.get_ref(5)?.as_str()?),
                    source_version_hash: hash("version", row.get_ref(6)?.as_str()?),
                    state: row.get(7)?,
                },
            )))
        })
        .map_err(|_| UNAVAILABLE)?;
    let mut groups = BTreeMap::<Identity, Vec<Delivery>>::new();
    let mut delivery_count = 0;
    for (index, row) in rows.enumerate() {
        let candidate = row.map_err(|_| UNAVAILABLE)?;
        // Skipped locators also use rows in the SQL limit.
        if index == 1000 {
            return Err("more than 1000 matching deliveries; cannot report complete bindings");
        }
        if let Some((key, delivery)) = candidate {
            delivery_count += 1;
            groups.entry(key).or_default().push(delivery);
        }
    }
    let source_count = groups
        .keys()
        .map(|key| &key.source_hash)
        .collect::<BTreeSet<_>>()
        .len();
    let bindings = groups
        .into_iter()
        .map(|(identity, mut deliveries)| {
            deliveries.sort();
            let version_count = deliveries
                .iter()
                .map(|d| &d.source_version_hash)
                .collect::<BTreeSet<_>>()
                .len();
            Binding {
                identity,
                version_count,
                deliveries,
            }
        })
        .collect::<Vec<_>>();
    Ok(Report {
        cli_version: env!("CARGO_PKG_VERSION"),
        native_session_hash: hash("native_session", native_id),
        account_hash: hash("account", &account),
        binding_count: bindings.len(),
        source_count,
        delivery_count,
        bindings,
    })
}
