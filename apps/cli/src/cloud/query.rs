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

use super::{CloudClient, Endpoint, MAX_PAGE_BYTES, read_body};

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
    pub(crate) fn selectors(&self) -> [(&'static str, Option<&str>); 16] {
        [
            ("active_from", self.active_from.as_deref()),
            ("active_before", self.active_before.as_deref()),
            ("started_from", self.started_from.as_deref()),
            ("started_before", self.started_before.as_deref()),
            ("author_id", self.author_id.as_deref()),
            ("agent", self.agent.as_deref()),
            ("agent_version", self.agent_version.as_deref()),
            ("model", self.model.as_deref()),
            ("mcp_server", self.mcp_server.as_deref()),
            ("skill", self.skill.as_deref()),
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

    /// Keep directory selectors out of session requests and paging commands.
    pub(super) async fn resolve_author(
        &mut self,
        client: &CloudClient,
        config: &Config,
        workspace: Uuid,
    ) -> Result<(), String> {
        if self.author_name.is_some() || self.author_email.is_some() {
            let id = super::members::resolve_author(
                client,
                config,
                workspace,
                self.author_name.take().as_deref(),
                self.author_email.take().as_deref(),
            )
            .await?;
            self.author_id = Some(id.to_string());
        }
        Ok(())
    }

    pub(super) fn fields(&self) -> Vec<(&'static str, String)> {
        let mut fields: Vec<_> = self
            .selectors()
            .into_iter()
            .filter_map(|(key, value)| Some((key, value?.to_owned())))
            .collect();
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
    field: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    target: Option<MatchTarget>,
}

#[derive(Clone, Deserialize, Serialize)]
struct MatchTarget {
    kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    message_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    part_id: Option<String>,
}

/// Public fields for one exact publication. The CLI never prints the upload binding.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct CloudSession {
    pub workspace_id: Uuid,
    pub session_id: Uuid,
    pub revision: Uuid,
    #[serde(skip_serializing)]
    source_key: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub title: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    author: Option<Author>,
    agent: Agent,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    started_at: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    ended_at: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    activity_started_at: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    activity_ended_at: Option<String>,
    #[serde(rename = "match", deserialize_with = "Deserialize::deserialize")]
    text_match: Option<TextMatch>,
    #[serde(skip_serializing_if = "Option::is_none")]
    matched_event: Option<super::evidence::Event>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    execution_origin: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    project_label: Option<String>,
    links: CatalogLinks,
    catalog_coverage: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    observed_models: Option<ObservedModels>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    relationships: Option<PublicationRelationships>,
    #[serde(
        rename = "request_token_usage",
        deserialize_with = "Deserialize::deserialize",
        skip_serializing
    )]
    _request_token_usage: Option<super::accounting::Counts>,
    #[serde(
        rename = "session_token_usage",
        deserialize_with = "Deserialize::deserialize",
        skip_serializing
    )]
    _session_token_usage: Option<super::accounting::Counts>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    token_usage: Option<SessionTokens>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    cost_estimate: Option<SessionEstimate>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pricing: Option<super::accounting::Pricing>,
}

#[derive(Clone, Deserialize, Serialize)]
struct SessionTokens {
    source: String,
    coverage: String,
    #[serde(flatten)]
    counts: super::accounting::Counts,
}

#[derive(Clone, Deserialize, Serialize)]
struct SessionEstimate {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    estimated_api_cost_usd: Option<String>,
    coverage: String,
    rate_coverage: String,
}

/// Document summaries can omit fields that flat session rows must include.
#[derive(Clone, Deserialize, Serialize)]
pub(crate) struct SessionMetadata {
    #[serde(skip_serializing_if = "Option::is_none")]
    execution_origin: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    project_label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    links: Option<CatalogLinks>,
    #[serde(skip_serializing_if = "Option::is_none")]
    catalog_coverage: Option<String>,
    #[serde(flatten)]
    accounting: super::accounting::Accounting,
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
    #[serde(deserialize_with = "Deserialize::deserialize")]
    title: Option<String>,
    url: String,
    state: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    merged_at: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
struct ObservedModels {
    items: Vec<ObservedModel>,
    truncated: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct ObservedModel {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    provider: Option<String>,
    model: String,
}

#[derive(Clone, Deserialize, Serialize)]
struct PublicationRelationships {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    is_delegated: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    is_fork: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    is_side_chat: Option<bool>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    parent_session_id: Option<Uuid>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    forked_from_session_id: Option<Uuid>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    side_chat_host_session_id: Option<Uuid>,
}

impl CloudSession {
    pub(super) fn source_key(&self) -> Option<&str> {
        self.source_key.as_deref()
    }

    /// A search term and an event filter can match different parts.
    pub(crate) fn write_matches(&self, text: &mut String) {
        if let Some(hit) = &self.text_match {
            let target = hit.target.as_ref();
            let _ = write!(text, "  Match: {}", safe_text(&hit.field));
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

#[derive(Deserialize, Serialize)]
pub(super) struct Page {
    pub limit: u16,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub next_cursor: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub previous_cursor: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct SessionPage {
    #[serde(skip_serializing)]
    schema_version: u32,
    workspace_id: Uuid,
    pub items: Vec<CloudSession>,
    pub page: Page,
    pub index_coverage: String,
    #[serde(
        deserialize_with = "Deserialize::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    pub catalog_coverage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_coverage: Option<EventCoverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<SelectionSummary>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct EventCoverage {
    missing_index: bool,
    outdated_index: bool,
    missing_event_time: bool,
    unknown_outcome: bool,
}

/// Optional non-cost totals for the matched population before pagination.
#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum SelectionSummary {
    Available(Box<SelectionTotals>),
    LimitExceeded {
        limit: u32,
        #[serde(skip_serializing_if = "Option::is_none")]
        events: Option<EventTotals>,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct SelectionTotals {
    matched_sessions: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    distinct_authors: Option<String>,
    sessions_missing_index: String,
    token_usage: super::accounting::AggregateTokens,
    #[serde(skip_serializing_if = "Option::is_none")]
    events: Option<EventTotals>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub(crate) enum EventTotals {
    Available {
        matched_events: String,
        events_by_outcome: std::collections::BTreeMap<String, String>,
        events_by_mcp_server: Vec<ServerEventCount>,
    },
    LimitExceeded {
        limit: u32,
    },
}

#[derive(Deserialize, Serialize)]
pub(crate) struct ServerEventCount {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    mcp_server: Option<String>,
    matched_events: String,
}

impl SelectionSummary {
    pub(crate) fn write_text(&self, text: &mut String) {
        let events = match self {
            Self::Available(totals) => {
                let tokens = &totals.token_usage;
                let _ = writeln!(
                    text,
                    "Matched sessions: {}. Sessions missing an index: {}.",
                    safe_text(&totals.matched_sessions),
                    safe_text(&totals.sessions_missing_index)
                );
                if let Some(authors) = &totals.distinct_authors {
                    let _ = writeln!(text, "Recorded authors: {}.", safe_text(authors));
                }
                let coverage = &tokens.sessions_by_coverage;
                let _ = writeln!(
                    text,
                    "Sessions with complete usage: {}. Sessions with partial usage: {}. Sessions with unknown usage: {}.",
                    safe_text(&coverage.complete),
                    safe_text(&coverage.partial),
                    safe_text(&coverage.unknown)
                );
                let _ = writeln!(
                    text,
                    "Token counts: uncached input {}, output {}, cache read {}, cache write {}.",
                    safe_text(
                        tokens
                            .counts
                            .uncached_input_tokens
                            .as_ref()
                            .and_then(Option::as_deref)
                            .unwrap_or("unknown")
                    ),
                    safe_text(
                        tokens
                            .counts
                            .output_tokens
                            .as_ref()
                            .and_then(Option::as_deref)
                            .unwrap_or("unknown")
                    ),
                    safe_text(
                        tokens
                            .counts
                            .cache_read_tokens
                            .as_ref()
                            .and_then(Option::as_deref)
                            .unwrap_or("unknown")
                    ),
                    safe_text(
                        tokens
                            .counts
                            .cache_write_tokens
                            .as_ref()
                            .and_then(Option::as_deref)
                            .unwrap_or("unknown")
                    ),
                );
                &totals.events
            }
            Self::LimitExceeded { limit, events } => {
                let _ = writeln!(
                    text,
                    "Session totals unavailable for more than {limit} matches. Narrow the filters."
                );
                events
            }
        };
        match events {
            Some(EventTotals::Available {
                matched_events,
                events_by_outcome,
                ..
            }) => {
                let _ = writeln!(
                    text,
                    "Matched events: {}. Events with unknown outcomes: {}.",
                    safe_text(matched_events),
                    safe_text(
                        events_by_outcome
                            .get("unknown")
                            .map_or("unknown", String::as_str)
                    ),
                );
            }
            Some(EventTotals::LimitExceeded { .. }) => {
                text.push_str(
                    "Event totals unavailable. The query exceeded a limit. Narrow the filters.\n",
                );
            }
            None => {}
        }
    }
}

/// Report gaps across eligible sessions even when no rows match.
pub(crate) fn write_coverage(
    text: &mut String,
    index_coverage: Option<&str>,
    events: Option<&EventCoverage>,
) {
    if index_coverage == Some("partial")
        || events.is_some_and(|coverage| coverage.missing_index || coverage.outdated_index)
    {
        text.push_str("Some eligible sessions lack a current search index.\n");
    }
    if let Some(events) = events {
        if events.missing_event_time {
            text.push_str("The time filter excluded some events with missing event times.\n");
        }
        if events.unknown_outcome {
            text.push_str("Some calls have unknown outcomes.\n");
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
            || filters.mcp_server.is_some()
            || filters.skill.is_some()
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

    pub(super) fn validate_author(&self, filters: &SessionFilters) -> Result<(), String> {
        if let Some(author) = &filters.author_id
            && self.items.iter().any(|item| {
                item.author
                    .as_ref()
                    .is_some_and(|actual| actual.user_id.to_string() != *author)
            })
        {
            return Err("Cloud session author does not match the request".into());
        }
        Ok(())
    }

    pub(super) fn decode(bytes: &[u8], workspace: Uuid, limit: u16) -> Result<Self, String> {
        let result: Self =
            serde_json::from_slice(bytes).map_err(|_| "Cloud returned an invalid response")?;
        if result.schema_version != super::READ_VERSION {
            return Err(
                "session_query_unavailable: Cloud did not return the requested session page".into(),
            );
        }
        let mut ids = HashSet::new();
        if result.workspace_id != workspace
            || !matches!(result.index_coverage.as_str(), "complete" | "partial")
            || result.page.limit != limit
            || result.items.len() > usize::from(limit)
            || result.items.iter().any(|row| {
                row.workspace_id != workspace
                    || row.session_id.is_nil()
                    || row.revision.is_nil()
                    || !ids.insert(row.session_id)
                    || !row.valid()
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
    fn valid(&self) -> bool {
        self.source_key().is_none_or(|key| {
            key.len() == 64
                && key
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        }) && [
            self.started_at.as_deref(),
            self.ended_at.as_deref(),
            self.activity_started_at.as_deref(),
            self.activity_ended_at.as_deref(),
        ]
        .into_iter()
        .flatten()
        .all(|value| OffsetDateTime::parse(value, &Rfc3339).is_ok())
    }
}

/// List one workspace. Never accept the grouped browser response as a flat page.
pub(crate) async fn list(mut args: ListArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect(config)
        .await?
        .ok_or(super::SIGNED_OUT)?;
    let limit = args.limit.unwrap_or(config.search_limit);
    args.filters
        .resolve_author(&client, config, args.workspace)
        .await?;
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{}/sessions", args.workspace));
    {
        let mut query = url.query_pairs_mut();
        query
            .append_pair("view", "flat")
            .append_pair("limit", &limit.to_string());
        query.extend_pairs(args.filters.fields());
        query.extend_pairs(page_fields(&args.page));
        if args.filters.summary {
            query.append_pair("summary", "true");
        }
    }
    let bytes = read_body(client.get(url), MAX_PAGE_BYTES, Endpoint::Search).await?;
    let page = SessionPage::decode(&bytes, args.workspace, limit)?;
    page.validate_author(&args.filters)?;
    page.validate_catalog(&args.filters)?;
    page.validate_event_filters(&args.filters)?;
    page.validate_summary(args.filters.summary)?;
    if args.json {
        return crate::read_json::list(&page, args.workspace, args.page.sort.as_deref());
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
    write_coverage(
        &mut text,
        Some(&page.index_coverage),
        page.event_coverage.as_ref(),
    );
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
