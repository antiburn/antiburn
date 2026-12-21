//! Keep Codex title reads in the same store as the selected rollout.

use std::collections::HashMap;
use std::path::Path;

use antiburn_local::discovery::agents::codex;

use super::{
    AgentKind, ResolvedTitle, SessionKey, SessionRecord, TitleSource, scanner, select_title_pair,
};

/// Use provider IDs inside one store and Desktop keys across stores.
/// Keep explicit clears separate from missing or unreadable index rows.
pub(super) async fn for_rollouts<'a>(
    rollouts: impl IntoIterator<Item = (&'a SessionKey, &'a Path)>,
) -> HashMap<SessionKey, Option<ResolvedTitle>> {
    let mut groups = HashMap::new();
    for (key, path) in rollouts {
        if let Some(home) = codex::codex_home_from_rollout(path) {
            let (_, keys) = groups.entry(home).or_insert_with(|| (path, Vec::new()));
            keys.push(key);
        }
    }
    let mut resolved = HashMap::new();
    for (path, keys) in groups.into_values() {
        let ids = keys
            .iter()
            .map(|key| key.provider_session_id().to_owned())
            .collect::<Vec<_>>();
        let titles = codex::indexed_titles_for_rollout_store(path, &ids).await;
        for key in keys {
            if let Some(title) = titles.get(key.provider_session_id()) {
                resolved.insert(key.clone(), title.clone());
            }
        }
    }
    resolved
}

pub(super) fn has_indexed_title(record: &SessionRecord) -> bool {
    record.title_source.as_deref().is_some_and(|source| {
        source == TitleSource::UserRename.as_str() || source == TitleSource::AiGenerated.as_str()
    })
}

/// After a clear, recover the transcript title only if it still belongs to this row.
pub(super) async fn restore_transcript_title(record: &mut SessionRecord) -> bool {
    if !has_indexed_title(record) {
        return false;
    }
    let Some((read, _)) =
        scanner::read_native_transcript(Path::new(&record.source_label), AgentKind::Codex).await
    else {
        return false;
    };
    if read.metadata.session_id.as_deref() != Some(record.key.provider_session_id()) {
        return false;
    }
    let next = select_title_pair(
        None,
        read.metadata.title,
        read.metadata.title_source,
        &AgentKind::Codex,
        read.content.as_deref(),
    );
    if (record.title.as_ref(), record.title_source.as_ref()) == (next.0.as_ref(), next.1.as_ref()) {
        return false;
    }
    (record.title, record.title_source) = next;
    true
}
