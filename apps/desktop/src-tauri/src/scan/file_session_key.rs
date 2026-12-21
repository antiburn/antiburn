//! Bind native file sessions to the configured store that supplied their path.

use super::{
    AgentKind, DescriptionLog, Explorers, SessionRecord, SessionSource, Store, store_task,
};
use std::path::Path;

/// Keep existing raw keys only for their recorded file. New keys outside the
/// default store require a header that proves the provider's native ID.
pub(super) async fn bind(
    store: &Store,
    home: &Path,
    description: &mut DescriptionLog,
    previous: Option<&SessionRecord>,
) -> anyhow::Result<bool> {
    let log = &description.log;
    let SessionSource::File(path) = &log.source else {
        return Ok(true);
    };
    if !log.environment.is_native() {
        return Ok(true);
    }
    let default_root = match log.agent_type {
        AgentKind::Pi => home.join(".pi/agent/sessions"),
        AgentKind::Codex => home.join(".codex/sessions"),
        _ => return Ok(true),
    };
    let root = Explorers::DISK
        .watch_roots_for(&log.agent_type, home)
        .into_iter()
        .map(|root| root.path)
        .filter(|root| root.is_absolute() && path.starts_with(root))
        .max_by_key(|root| root.components().count());
    let Some(root) = root else {
        // Legacy and directly selected locators without a configured store
        // retain their existing exact-file key, if there is one.
        if let Some(record) = previous {
            description.key = record.key.clone();
            return Ok(true);
        }
        let raw = description.key.clone();
        return store_task(store, move |store| Ok(store.session(&raw)?.is_none())).await;
    };
    let default_store = root == default_root;
    let raw = description.key.clone();
    let path = path.clone();
    let bound = store_task(store, move |store| {
        store.file_store_session_key(&raw, &path, &root, default_store)
    })
    .await?;
    let Some(bound) = bound else {
        return Ok(false);
    };
    if bound != description.key
        && previous.is_none_or(|record| record.key != bound)
        && !description
            .read
            .as_ref()
            .and_then(|read| read.source.content.as_deref())
            .is_some_and(|content| {
                verified_header(content, log.agent_type, bound.provider_session_id())
            })
    {
        return Ok(false);
    }
    description.key = bound;
    Ok(true)
}

fn verified_header(content: &str, agent: AgentKind, native_id: &str) -> bool {
    let Some(line) = content
        .lines()
        .next()
        .filter(|line| line.len() <= 256 * 1024)
    else {
        return false;
    };
    let Ok(header) = serde_json::from_str::<serde_json::Value>(line) else {
        return false;
    };
    match agent {
        AgentKind::Pi => header["type"] == "session" && header["id"] == native_id,
        AgentKind::Codex => {
            header["type"] == "session_meta" && header["payload"]["id"] == native_id
        }
        _ => false,
    }
}
