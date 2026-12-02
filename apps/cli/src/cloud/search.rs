//! Search one Cloud workspace and keep local results separately identified.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

use crate::{
    cli::SearchMode,
    config::Config,
    search::{LocalPosition, lookup_page},
    sessions::{SearchResponse, SearchSources, SessionMatch, SourceState},
};

use super::{CloudClient, bounded_body, send};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const MAX_SEARCH_BYTES: usize = 512 * 1024;

const MAX_QUERY_BYTES: usize = 200;

/// One Cloud session search. `query` optional text; filters and paging applied by the service.
#[derive(Clone, Default)]
pub(crate) struct SearchRequest {
    pub query: String,
    pub limit: Option<u16>,
    pub filters: SessionFilters,
    pub after: Option<String>,
    pub before: Option<String>,
    pub workspace_id: uuid::Uuid,
}

/// Session filters passed through to `POST .../sessions/search`. Author selectors are exclusive.
#[derive(Clone, Default)]
pub(crate) struct SessionFilters {
    /// Keep sessions active at or after this RFC 3339 time. Overlap, not session start.
    pub active_from: Option<String>,
    /// Keep sessions whose first activity is before this RFC 3339 time. Overlap, not session start.
    pub active_before: Option<String>,
    /// Exclusive author selector.
    pub author_id: Option<String>,
    pub author_name: Option<String>,
    pub author_email: Option<String>,
}

impl SessionFilters {
    /// True when any author selector is set. Requires member reading on the service.
    pub(crate) fn has_author(&self) -> bool {
        self.author_id.is_some() || self.author_name.is_some() || self.author_email.is_some()
    }
}

#[derive(Deserialize, Serialize)]
struct Agent {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    name: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    version: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Author {
    user_id: Uuid,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    display_name: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct TextMatch {
    field: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    turn_ref: Option<String>,
}

#[derive(Deserialize, Serialize)]
pub(crate) struct CloudSession {
    pub workspace_id: Uuid,
    pub session_id: Uuid,
    pub revision: Uuid,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub title: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    author: Option<Author>,
    agent: Agent,
    activity_started_at: Option<String>,
    activity_ended_at: Option<String>,
    #[serde(rename = "match", deserialize_with = "Deserialize::deserialize")]
    text_match: Option<TextMatch>,
}

#[derive(Deserialize)]
struct SearchPage {
    items: Vec<CloudSession>,
    page: Page,
    author_filter_applied: bool,
    rank_version: u32,
}

#[derive(Deserialize)]
struct Page {
    size: u16,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    previous_cursor: Option<String>,
    #[serde(rename = "total_count")]
    _total_count: (),
}

/// Combined search exhausts Cloud first. A local continuation rechecks Cloud access.
#[derive(Deserialize, Serialize)]
enum Position {
    Cloud(String),
    Local(Option<LocalPosition>),
}

fn query_body(request: &SearchRequest) -> Value {
    let mut body = Map::new();
    if !request.query.is_empty() {
        body.insert("q".into(), json!(request.query));
    }
    let mut filter = Map::new();
    for (key, value) in [
        ("active_from", &request.filters.active_from),
        ("active_before", &request.filters.active_before),
    ] {
        if let Some(value) = value {
            filter.insert(key.into(), json!(value));
        }
    }
    for (key, value) in [
        ("id", &request.filters.author_id),
        ("name", &request.filters.author_name),
        ("email", &request.filters.author_email),
    ] {
        if let Some(value) = value {
            filter.insert("author".into(), json!({key:value}));
        }
    }
    if !filter.is_empty() {
        body.insert("filter".into(), Value::Object(filter));
    }
    Value::Object(body)
}

async fn fetch_page(
    client: &CloudClient,
    workspace: Uuid,
    body: Value,
    limit: u16,
) -> Result<SearchPage, String> {
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{workspace}/sessions/search"));
    let response = send(
        client
            .authed(client.http.post(url))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string()),
    )
    .await?;
    let error = match response.status().as_u16() {
        200 => None,
        400 => Some("invalid_query: Cloud rejected the request"),
        401 => Some("unauthenticated: not signed in to Cloud"),
        403 => Some("forbidden: Cloud access denied"),
        404 => Some("not_found: Cloud workspace not found or session read access unavailable"),
        409 => Some("author_ambiguous: select an exact account ID or verified email"),
        503 => Some("service_unavailable: Cloud is unavailable; try again"),
        _ => Some("Cloud request failed"),
    };
    if let Some(error) = error {
        return Err(error.into());
    }
    let bytes = bounded_body(response, MAX_SEARCH_BYTES).await?;
    let result: SearchPage =
        serde_json::from_slice(&bytes).map_err(|_| "Cloud returned an invalid response")?;
    let mut ids = HashSet::new();
    if result.page.size != limit
        || result.items.len() > usize::from(limit)
        || result.items.iter().any(|row| {
            row.workspace_id != workspace
                || row.session_id.is_nil()
                || row.revision.is_nil()
                || !ids.insert(row.session_id)
                || [&row.activity_started_at, &row.activity_ended_at]
                    .into_iter()
                    .flatten()
                    .any(|value| OffsetDateTime::parse(value, &Rfc3339).is_err())
        })
    {
        return Err("Cloud search response does not match the request".into());
    }
    Ok(result)
}

pub(crate) async fn search(
    mode: SearchMode,
    request: SearchRequest,
    config: Config,
    client: CloudClient,
) -> Result<SearchResponse, String> {
    if request.query.len() > MAX_QUERY_BYTES {
        return Err(format!(
            "Cloud search allows queries up to {MAX_QUERY_BYTES} bytes; use --source local to search only the local index"
        ));
    }
    let combined = matches!(mode, SearchMode::All);
    let limit = request.limit.unwrap_or(10);
    let mut body = query_body(&request);
    let context = json!([
        client.origin.as_str(),
        client.personal_workspace_id,
        request.workspace_id,
        &body
    ]);
    let binding = Sha256::digest(context.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let position = match (combined, request.after.as_deref()) {
        (true, Some(cursor)) => {
            let (saved, pos): (String, Position) = serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(cursor)
                    .map_err(|_| "invalid combined search cursor")?,
            )
            .map_err(|_| "invalid combined search cursor")?;
            if saved != binding {
                return Err("combined search cursor belongs to another search or account".into());
            }
            Some(pos)
        }
        (_, after) => after.map(|cursor| Position::Cloud(cursor.into())),
    };
    let mut page = Map::new();
    if request.limit.is_some() {
        page.insert("size".into(), json!(limit));
    }
    if let Some(Position::Cloud(cursor)) = &position {
        page.insert("after".into(), json!(cursor));
    }
    if let Some(cursor) = &request.before {
        page.insert("before".into(), json!(cursor));
    }
    if !page.is_empty() {
        body["page"] = Value::Object(page);
    }
    let result = fetch_page(&client, request.workspace_id, body, limit).await?;
    let previous_cursor = if combined {
        None
    } else {
        result.page.previous_cursor
    };
    let mut sessions = Vec::new();
    let mut next = None;
    let mut local_after = None;
    match position {
        Some(Position::Local(after)) => local_after = after,
        _ => {
            sessions.extend(result.items.into_iter().map(|row| SessionMatch {
                local: None,
                cloud: Some(row),
            }));
            next = result.page.next_cursor.map(Position::Cloud);
        }
    }
    let cloud_truncated = next.is_some();
    let mut local_truncated = combined;
    if combined && next.is_none() {
        let remaining = limit - sessions.len() as u16;
        let local = lookup_page(request.query, Some(remaining), config, local_after).await?;
        local_truncated = local.truncated;
        if local_truncated {
            let last = local.sessions.last().map(|row| {
                LocalPosition(
                    row.updated_at_epoch,
                    row.identity.environment_key.clone(),
                    row.identity.agent.clone(),
                    row.identity.session_id.clone(),
                )
            });
            next = Some(Position::Local(last));
        }
        sessions.extend(local.sessions.into_iter().map(SessionMatch::local));
    }
    let next_cursor = match next {
        Some(pos) if combined => Some(URL_SAFE_NO_PAD.encode(
            serde_json::to_vec(&(binding, pos)).map_err(|_| "could not encode search cursor")?,
        )),
        Some(Position::Cloud(cursor)) => Some(cursor),
        _ => None,
    };
    Ok(SearchResponse {
        source: if combined { "all" } else { "cloud" },
        sources: SearchSources {
            local: combined.then_some(SourceState {
                truncated: local_truncated,
            }),
            cloud: Some(SourceState {
                truncated: cloud_truncated,
            }),
        },
        workspace_id: Some(request.workspace_id),
        sessions,
        truncated: next_cursor.is_some(),
        next_cursor,
        previous_cursor,
        rank_version: Some(result.rank_version),
        author_filter_applied: request
            .filters
            .has_author()
            .then_some(result.author_filter_applied),
    })
}
