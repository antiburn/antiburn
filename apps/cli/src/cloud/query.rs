//! Public flat session pages. Only the search client uses the private pairing proof.

use std::{collections::HashSet, fmt::Write};

use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{
    cli::{ListArgs, SessionFilters, SessionPageArgs, validate_search_cursor},
    config::Config,
    terminal::{Terminal, safe_text},
};

use super::{CloudClient, Endpoint, MAX_PAGE_BYTES, members, read_body};

impl SessionFilters {
    pub(crate) fn needs_workspace(&self) -> bool {
        self.repo.is_some()
            || self.pr.is_some()
            || self.parent_session_id.is_some()
            || self.summary
            || self.author_id.is_some()
            || self.author_name.is_some()
            || self.author_email.is_some()
    }

    /// Keep URL and JSON selector names in step with the continuation flags.
    pub(crate) fn selectors(&self) -> [(&'static str, Option<&str>); 11] {
        [
            ("active_from", self.active_from.as_deref()),
            ("active_before", self.active_before.as_deref()),
            ("started_from", self.started_from.as_deref()),
            ("started_before", self.started_before.as_deref()),
            ("agent", self.agent.as_deref()),
            ("repository", self.repo.as_deref()),
            ("pull_request", self.pr.as_deref()),
            ("tool", self.tool.as_deref()),
            ("outcome", self.outcome.as_deref()),
            ("event_from", self.event_from.as_deref()),
            ("event_before", self.event_before.as_deref()),
        ]
    }

    pub(crate) fn uses_cloud(&self) -> bool {
        self.needs_workspace() || self.selectors().iter().any(|(_, value)| value.is_some())
    }

    pub(super) async fn resolve_author(
        &self,
        client: &CloudClient,
        config: &Config,
        workspace: Uuid,
    ) -> Result<Option<Uuid>, String> {
        if let Some(id) = &self.author_id {
            return id.parse().map(Some).map_err(|_| "invalid author ID".into());
        }
        if self.author_name.is_some() || self.author_email.is_some() {
            return members::resolve_author(
                client,
                config,
                workspace,
                self.author_name.as_deref(),
                self.author_email.as_deref(),
            )
            .await
            .map(Some);
        }
        Ok(None)
    }

    pub(super) fn fields(&self, author: Option<Uuid>) -> Vec<(&'static str, String)> {
        let mut fields: Vec<_> = self
            .selectors()
            .into_iter()
            .filter_map(|(key, value)| Some((key, value?.to_owned())))
            .collect();
        fields.extend(author.map(|id| ("author_id", id.to_string())));
        fields.extend(
            self.parent_session_id
                .map(|id| ("parent_session_id", id.to_string())),
        );
        fields
    }
}

#[derive(Clone, Deserialize, Serialize)]
struct Agent {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    name: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    version: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Author {
    user_id: Uuid,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    display_name: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct TextMatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    field: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    turn_ref: Option<Option<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    target: Option<MatchTarget>,
}

#[derive(Clone, Deserialize, Serialize)]
struct MatchTarget {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    part_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    turn_ref: Option<String>,
}

/// Public fields for one exact publication. The CLI never prints the upload binding.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct CloudSession {
    pub workspace_id: Uuid,
    pub session_id: Uuid,
    pub revision: Uuid,
    #[serde(skip_serializing, default, deserialize_with = "read_present")]
    source_key: Option<Option<String>>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub title: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    author: Option<Author>,
    agent: Agent,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    started_at: Option<Option<String>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    ended_at: Option<Option<String>>,
    activity_started_at: Option<String>,
    activity_ended_at: Option<String>,
    #[serde(
        rename = "match",
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    text_match: Option<Option<TextMatch>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    matched_event: Option<super::evidence::Event>,
    #[serde(flatten)]
    metadata: SessionMetadata,
}

/// Additive public sections. Ignore fields outside the public row contract.
#[derive(Clone, Deserialize, Serialize)]
struct SessionMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repositories: Option<Vec<RepositoryLink>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pull_requests: Option<Vec<PullRequestLink>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    links: Option<CatalogLinks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    repositories_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pull_requests_truncated: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog_coverage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    usage: Option<PublicationUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost: Option<PublicationEstimate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_models: Option<ObservedModels>,
    #[serde(skip_serializing_if = "Option::is_none")]
    relationships: Option<PublicationRelationships>,
}

#[derive(Clone, Deserialize, Serialize)]
struct CatalogLinks {
    repositories: Vec<RepositoryLink>,
    pull_requests: Vec<PullRequestLink>,
    repositories_truncated: bool,
    pull_requests_truncated: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct RepositoryLink {
    repository_id: String,
    slug: String,
    url: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct PullRequestLink {
    repository_id: String,
    number: i32,
    title: Option<String>,
    url: String,
    state: String,
    merged_at: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct PublicationUsage {
    scope: String,
    coverage: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    coverage_reasons: Option<Option<Vec<String>>>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    input_total: Option<Option<String>>,
    input_uncached: Option<String>,
    output: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    output_reasoning: Option<Option<String>>,
    cache_read: Option<String>,
    cache_write: Option<String>,
    native_session: Option<NativeSessionUsage>,
}

#[derive(Clone, Deserialize, Serialize)]
struct NativeSessionUsage {
    coverage: String,
    input_tokens: Option<String>,
    output_tokens: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    reasoning_tokens: Option<Option<String>>,
    cache_read_tokens: Option<String>,
    cache_write_tokens: Option<String>,
    total_tokens: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct PublicationEstimate {
    known_usd: Option<String>,
    coverage: String,
    rate_coverage: String,
    currency: String,
    calculation_id: String,
    price_version: String,
    price_source: String,
    price_effective_on: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct ObservedModels {
    items: Vec<ObservedModel>,
    truncated: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct ObservedModel {
    provider: Option<String>,
    model: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct PublicationRelationships {
    is_delegated: Option<bool>,
    is_fork: Option<bool>,
    is_side_chat: Option<bool>,
    parent_session_id: Option<Uuid>,
    forked_from_session_id: Option<Uuid>,
    side_chat_host_session_id: Option<Uuid>,
}

fn read_present<'de, T: Deserialize<'de>, D: serde::Deserializer<'de>>(
    decoder: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(decoder).map(Some)
}

impl CloudSession {
    pub(super) fn source_key(&self) -> Option<&str> {
        self.source_key.as_ref()?.as_deref()
    }

    /// A search term and an event filter can match different parts.
    pub(crate) fn write_matches(&self, text: &mut String) {
        if let Some(hit) = self.text_match.as_ref().and_then(Option::as_ref) {
            let target = hit.target.as_ref();
            let field = hit
                .field
                .as_deref()
                .or_else(|| target.map(|t| t.kind.as_str()));
            let _ = write!(text, "  Match: {}", safe_text(field.unwrap_or("unknown")));
            if let Some(id) = target.and_then(|t| t.message_id.as_deref()) {
                let _ = write!(text, " · message {}", safe_text(id));
            }
            if let Some(id) = target.and_then(|t| t.part_id.as_deref()) {
                let _ = write!(text, " · part {}", safe_text(id));
            }
            text.push('\n');
        }
        if let Some(event) = &self.matched_event {
            event.write_text(text);
        }
    }
}

#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct Page {
    #[serde(alias = "size")]
    pub limit: u16,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub next_cursor: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub previous_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none", alias = "total_count")]
    pub total: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct SessionPage {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    pub items: Vec<CloudSession>,
    pub page: Page,
    #[serde(skip_serializing)]
    pub author_filter_applied: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank_version: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_incomplete: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_coverage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_coverage: Option<EventCoverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<SelectionSummary>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct EventCoverage {
    missing_index: bool,
    legacy_index: bool,
    missing_event_time: bool,
    unknown_outcome: bool,
}

/// Optional non-cost totals for the matched population before pagination.
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum SelectionSummary {
    Complete(Box<SelectionTotals>),
    LimitExceeded { limit: u32 },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SelectionTotals {
    sessions: String,
    recorded_authors: Option<String>,
    sessions_with_usage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    sessions_with_complete_usage: Option<String>,
    sessions_missing_index: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    token_scope: Option<TokenScope>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    input_total: Option<Option<String>>,
    input_uncached: Option<String>,
    output: Option<String>,
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "read_present"
    )]
    output_reasoning: Option<Option<String>>,
    cache_read: Option<String>,
    cache_write: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    events: Option<EventTotals>,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
enum TokenScope {
    WholePublications,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
enum EventTotals {
    Complete {
        matched_events: String,
        unknown_outcomes: String,
    },
    LimitExceeded {
        limit: u32,
    },
}

impl SelectionSummary {
    pub(crate) fn write_text(&self, text: &mut String) {
        match self {
            Self::Complete(totals) => {
                let _ = writeln!(
                    text,
                    "Matched sessions: {}. Sessions with known usage: {}. Sessions missing an index: {}.",
                    safe_text(&totals.sessions),
                    safe_text(&totals.sessions_with_usage),
                    safe_text(&totals.sessions_missing_index)
                );
                if let Some(authors) = &totals.recorded_authors {
                    let _ = writeln!(text, "Recorded authors: {}.", safe_text(authors));
                }
                if let Some(complete) = &totals.sessions_with_complete_usage {
                    let _ = writeln!(
                        text,
                        "Sessions with complete usage: {}.",
                        safe_text(complete)
                    );
                }
                let _ = writeln!(
                    text,
                    "Token counts: uncached input {}, output {}, cache read {}, cache write {}.",
                    safe_text(totals.input_uncached.as_deref().unwrap_or("unknown")),
                    safe_text(totals.output.as_deref().unwrap_or("unknown")),
                    safe_text(totals.cache_read.as_deref().unwrap_or("unknown")),
                    safe_text(totals.cache_write.as_deref().unwrap_or("unknown")),
                );
                match &totals.events {
                    Some(EventTotals::Complete {
                        matched_events,
                        unknown_outcomes,
                    }) => {
                        let _ = writeln!(
                            text,
                            "Matched events: {}. Events with unknown outcomes: {}.",
                            safe_text(matched_events),
                            safe_text(unknown_outcomes),
                        );
                    }
                    Some(EventTotals::LimitExceeded { limit }) => {
                        let _ = writeln!(
                            text,
                            "Event totals unavailable for more than {limit} events. Narrow the filters."
                        );
                    }
                    None => {}
                }
            }
            Self::LimitExceeded { limit } => {
                let _ = writeln!(
                    text,
                    "Totals unavailable for more than {limit} matches. Narrow the filters."
                );
            }
        }
    }
}

impl SessionPage {
    pub(super) fn validate_catalog(&self, filters: &SessionFilters) -> Result<(), String> {
        if (filters.repo.is_some() || filters.pr.is_some())
            && self.catalog_coverage.as_deref() != Some("current")
        {
            return Err(super::CATALOG_UNAVAILABLE.into());
        }
        Ok(())
    }

    pub(super) fn validate_event_filters(&self, filters: &SessionFilters) -> Result<(), String> {
        let requested = filters.tool.is_some()
            || filters.outcome.is_some()
            || filters.event_from.is_some()
            || filters.event_before.is_some();
        if requested && self.event_coverage.is_none() {
            return Err(
                "session_query_unavailable: Cloud did not confirm the event filters".into(),
            );
        }
        Ok(())
    }

    pub(super) fn validate_summary(&self, requested: bool) -> Result<(), String> {
        if requested && self.summary.is_none() {
            return Err("summary_unavailable: Cloud did not return the requested totals".into());
        }
        Ok(())
    }

    pub(super) fn validate_author(&self, author: Option<Uuid>) -> Result<(), String> {
        if let Some(author) = author
            && (self.author_filter_applied != Some(true)
                || self.items.iter().any(|item| {
                    item.author
                        .as_ref()
                        .is_some_and(|actual| actual.user_id != author)
                }))
        {
            return Err("author_filter_unavailable: Cloud did not apply the author filter".into());
        }
        Ok(())
    }

    pub(super) fn decode(
        bytes: &[u8],
        workspace: Uuid,
        limit: u16,
        legacy: bool,
    ) -> Result<Self, String> {
        let result: Self =
            serde_json::from_slice(bytes).map_err(|_| "Cloud returned an invalid response")?;
        let supported = if legacy {
            result.schema_version.is_none()
                && result.rank_version.is_some()
                && result.author_filter_applied.is_some()
        } else {
            result.schema_version == Some(1)
        };
        if !supported {
            return Err(
                "session_query_unavailable: Cloud did not return the requested session page".into(),
            );
        }
        let mut ids = HashSet::new();
        if result.page.limit != limit
            || result.items.len() > usize::from(limit)
            || result.items.iter().any(|row| {
                row.workspace_id != workspace
                    || row.session_id.is_nil()
                    || row.revision.is_nil()
                    || !ids.insert(row.session_id)
                    || !row.valid(legacy)
            })
        {
            return Err("Cloud session response does not match the request".into());
        }
        for cursor in [&result.page.next_cursor, &result.page.previous_cursor]
            .into_iter()
            .flatten()
        {
            validate_search_cursor(cursor)
                .map_err(|_| "Cloud returned an invalid session page cursor")?;
        }
        Ok(result)
    }
}

impl CloudSession {
    fn valid(&self, legacy: bool) -> bool {
        let fields_present = if legacy {
            self.source_key.is_some()
                && self.text_match.as_ref().is_some_and(|value| {
                    value
                        .as_ref()
                        .is_none_or(|hit| hit.field.is_some() && hit.turn_ref.is_some())
                })
        } else {
            self.started_at.is_some()
        };
        fields_present
            && self.source_key().is_none_or(|key| {
                key.len() == 64
                    && key
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            })
            && [
                self.started_at.as_ref().and_then(|value| value.as_deref()),
                self.ended_at.as_ref().and_then(|value| value.as_deref()),
                self.activity_started_at.as_deref(),
                self.activity_ended_at.as_deref(),
            ]
            .into_iter()
            .flatten()
            .all(|value| OffsetDateTime::parse(value, &Rfc3339).is_ok())
    }
}

/// List one workspace. Never accept the grouped browser response as a flat page.
pub(crate) async fn list(args: ListArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect(config)
        .await?
        .ok_or(super::SIGNED_OUT)?;
    let limit = args.limit.unwrap_or(config.search_limit);
    let author = args
        .filters
        .resolve_author(&client, config, args.workspace)
        .await?;
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{}/sessions", args.workspace));
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("view", "flat")
            .append_pair("limit", &limit.to_string());
        query.extend_pairs(args.filters.fields(author));
        query.extend_pairs(page_fields(&args.page));
        if args.filters.summary {
            query.append_pair("summary", "true");
        }
    }
    let bytes = read_body(client.get(url), MAX_PAGE_BYTES, Endpoint::Search).await?;
    let page = SessionPage::decode(&bytes, args.workspace, limit, false)?;
    page.validate_author(author)?;
    page.validate_catalog(&args.filters)?;
    page.validate_event_filters(&args.filters)?;
    page.validate_summary(args.filters.summary)?;
    if args.output.compact {
        return crate::compact::list(&page, args.workspace, args.page.sort.as_deref());
    }
    if args.output.json {
        return serde_json::to_string(&page)
            .map(|body| format!("{body}\n"))
            .map_err(|_| "could not encode the session page".into());
    }
    let terminal = Terminal::stdout();
    let mut text = String::new();
    let _ = writeln!(
        text,
        "{} sessions in workspace {}",
        page.items.len(),
        args.workspace
    );
    for row in page.items {
        let _ = writeln!(
            text,
            "{} · {} · revision {}",
            terminal.title(row.title.as_deref().unwrap_or("Untitled session")),
            row.session_id,
            row.revision,
        );
        row.write_matches(&mut text);
    }
    if let Some(summary) = &page.summary {
        summary.write_text(&mut text);
    }
    if page.index_incomplete == Some(true) {
        text.push_str("Some matching sessions lack a current search index.\n");
    }
    for (flag, cursor) in [
        ("--after", page.page.next_cursor),
        ("--before", page.page.previous_cursor),
    ] {
        if let Some(cursor) = cursor {
            let _ = writeln!(text, "{flag} cursor: {}", safe_text(&cursor));
        }
    }
    Ok(text)
}

fn page_fields(page: &SessionPageArgs) -> impl Iterator<Item = (&'static str, &str)> {
    [
        ("after", page.after.as_deref()),
        ("before", page.before.as_deref()),
        ("sort", page.sort.as_deref()),
    ]
    .into_iter()
    .filter_map(|(key, value)| Some((key, value?)))
}
