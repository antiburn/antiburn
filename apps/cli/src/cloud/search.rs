//! Search one Cloud workspace. Pair only emitted hits with proved local upload bindings.

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{
    cli::{SearchMode, SessionFilters, SessionPageArgs},
    config::Config,
    sessions::{SearchResponse, SearchSources, SourceState},
};

use super::{
    CloudClient, Endpoint, MAX_PAGE_BYTES, checked_body,
    combined::{self, LocalReference, MatchedPage},
    device::ReadScope,
    error_code,
    query::SessionPage,
    send,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// One Cloud session search. The limit is the resolved page size for both sources.
pub(crate) struct SearchRequest<'a> {
    pub query: &'a str,
    pub limit: u16,
    pub filters: &'a SessionFilters,
    pub page: &'a SessionPageArgs,
    pub workspace_id: uuid::Uuid,
}

/// Combined search exhausts Cloud first. A local continuation rechecks Cloud access.
#[derive(Deserialize, Serialize)]
enum Position {
    Cloud(String),
    Local(Option<LocalReference>),
}

#[derive(Deserialize, Serialize)]
struct CombinedCursor(String, Position, Option<MatchedPage>, bool);

fn legacy_query(request: &SearchRequest<'_>, author: Option<Uuid>) -> Value {
    let mut body = Map::new();
    if !request.query.is_empty() {
        body.insert("q".into(), json!(request.query));
    }
    let mut filter = Map::new();
    for (key, value) in [
        ("active_from", request.filters.active_from.as_deref()),
        ("active_before", request.filters.active_before.as_deref()),
    ] {
        if let Some(value) = value {
            filter.insert(key.into(), json!(value));
        }
    }
    if let Some(author) = author {
        filter.insert("author".into(), json!({"id": author}));
    }
    if !filter.is_empty() {
        body.insert("filter".into(), Value::Object(filter));
    }
    Value::Object(body)
}

fn flat_query(request: &SearchRequest<'_>, author: Option<Uuid>) -> Value {
    let mut body: Map<_, _> = request
        .filters
        .fields(author)
        .into_iter()
        .map(|(key, value)| (key.into(), Value::String(value)))
        .collect();
    body.insert("view".into(), json!("flat"));
    if !request.query.is_empty() {
        body.insert("query".into(), json!(request.query));
    }
    if let Some(sort) = &request.page.sort {
        body.insert("sort".into(), json!(sort));
    }
    if request.filters.summary {
        body.insert("summary".into(), json!(true));
    }
    Value::Object(body)
}

struct RequestPage<'a> {
    limit: u16,
    after: Option<&'a str>,
    before: Option<&'a str>,
}

impl RequestPage<'_> {
    fn add_to(&self, mut body: Value, legacy: bool) -> Value {
        let mut page = Map::new();
        page.insert(
            if legacy { "size" } else { "limit" }.into(),
            json!(self.limit),
        );
        for (key, cursor) in [("after", self.after), ("before", self.before)] {
            if let Some(cursor) = cursor {
                page.insert(key.into(), json!(cursor));
            }
        }
        if legacy {
            body["page"] = Value::Object(page);
        } else if let Some(fields) = body.as_object_mut() {
            fields.extend(page);
        }
        body
    }
}

async fn fetch_page(
    client: &CloudClient,
    request: &SearchRequest<'_>,
    page: &RequestPage<'_>,
    flat: Value,
    author: Option<Uuid>,
    pinned_legacy: Option<bool>,
    config: &Config,
) -> Result<(SessionPage, bool), String> {
    let workspace = request.workspace_id;
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{workspace}/sessions/search"));
    let post = |client: &CloudClient, body: Value| {
        client
            .authed(client.http.post(url.clone()))
            .header(reqwest::header::CONTENT_TYPE, "application/json")
            .body(body.to_string())
    };
    // Retry only when the legacy request can express every field of the flat query.
    let compatible = flat.as_object().is_some_and(|fields| {
        fields.keys().all(|key| {
            matches!(
                key.as_str(),
                "view" | "query" | "author_id" | "active_from" | "active_before"
            )
        })
    });
    if pinned_legacy != Some(true) {
        let response = send(post(client, page.add_to(flat, false))).await?;
        let can_retry = pinned_legacy.is_none()
            && compatible
            && matches!(
                response.status(),
                StatusCode::BAD_REQUEST | StatusCode::UNPROCESSABLE_ENTITY
            );
        if !can_retry {
            let bytes = checked_body(response, MAX_PAGE_BYTES, Endpoint::Search).await?;
            let result = SessionPage::decode(&bytes, workspace, page.limit, false)?;
            result.validate_author(author)?;
            result.validate_catalog(request.filters)?;
            result.validate_event_filters(request.filters)?;
            result.validate_summary(request.filters.summary)?;
            return Ok((result, false));
        }
        if response.status() == StatusCode::BAD_REQUEST
            && error_code(response).await.as_deref() != Some("invalid_query")
        {
            return Err("invalid_query: Cloud rejected the request".into());
        }
    }
    if !compatible {
        return Err("session_query_unavailable: this Cloud query needs flat search".into());
    }
    let body = page.add_to(legacy_query(request, author), true);
    let legacy_client = if author.is_some() {
        let current = CloudClient::connect_for(config, ReadScope::AuthorSearch)
            .await?
            .ok_or(super::SIGNED_OUT)?;
        client.verify_connection(&current)?;
        Some(current)
    } else {
        None
    };
    let bytes = super::read_body(
        post(legacy_client.as_ref().unwrap_or(client), body),
        MAX_PAGE_BYTES,
        Endpoint::Search,
    )
    .await?;
    let result = SessionPage::decode(&bytes, workspace, page.limit, true)?;
    result.validate_author(author)?;
    Ok((result, true))
}

pub(crate) async fn search(
    mode: SearchMode,
    request: SearchRequest<'_>,
    config: Config,
    client: CloudClient,
) -> Result<SearchResponse, String> {
    let combined = matches!(mode, SearchMode::All);
    let limit = request.limit;
    let author = request
        .filters
        .resolve_author(&client, &config, request.workspace_id)
        .await?;
    let body = flat_query(&request, author);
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
    let mut matched = None;
    let mut pinned_legacy = None;
    let position = match (combined, request.page.after.as_deref()) {
        (true, Some(cursor)) => {
            let CombinedCursor(saved, pos, proof, legacy) = serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(cursor)
                    .map_err(|_| "invalid combined search cursor")?,
            )
            .map_err(|_| "invalid combined search cursor")?;
            if saved != binding {
                return Err("combined search cursor belongs to another search or account".into());
            }
            if proof.as_ref().is_some_and(|page| {
                !(1..=100).contains(&page.limit) || !matches!(pos, Position::Local(_))
            }) {
                return Err("invalid combined search cursor".into());
            }
            matched = proof;
            pinned_legacy = Some(legacy);
            Some(pos)
        }
        (_, after) => after.map(|cursor| Position::Cloud(cursor.into())),
    };
    let local_phase = matches!(position, Some(Position::Local(_)));
    // Replay the original page to verify a pair. Other local continuations only check access.
    let cloud_limit = match &matched {
        Some(page) => page.limit,
        None if local_phase => 1,
        None => limit,
    };
    let page = RequestPage {
        limit: cloud_limit,
        after: match &position {
            Some(Position::Cloud(cursor)) => Some(cursor),
            _ => None,
        },
        before: request.page.before.as_deref(),
    };
    let (result, legacy) = fetch_page(
        &client,
        &request,
        &page,
        body,
        author,
        pinned_legacy,
        &config,
    )
    .await?;
    let mut public_page = result.schema_version.map(|_| result.page.clone());
    let previous_cursor = if combined {
        None
    } else {
        result.page.previous_cursor.clone()
    };
    let complete_first_page = !matches!(position, Some(Position::Cloud(_)))
        && result.page.next_cursor.is_none()
        && result.page.previous_cursor.is_none();
    let mut next = if local_phase {
        None
    } else {
        result.page.next_cursor.map(Position::Cloud)
    };
    let cloud_truncated = next.is_some();
    let mut local_truncated = false;
    let sessions = if combined && !cloud_truncated {
        let local_after = match position {
            Some(Position::Local(after)) => after,
            _ => None,
        };
        let origin = client.origin.origin().ascii_serialization();
        let query = request.query.to_owned();
        let rows = tokio::task::spawn_blocking(move || {
            combined::combine(
                config,
                query,
                origin,
                request.workspace_id,
                combined::Traversal {
                    matched,
                    items: result.items,
                    local_after,
                    limit,
                    local_phase,
                    complete_first_page,
                },
            )
        })
        .await
        .map_err(|_| "local search task failed")??;
        matched = rows.matched;
        local_truncated = rows.local_truncated;
        if local_truncated {
            next = Some(Position::Local(rows.local_after));
        }
        rows.sessions
    } else {
        combined::cloud_only(result.items)
    };
    let next_cursor = match next {
        Some(pos) if combined => Some(
            URL_SAFE_NO_PAD.encode(
                serde_json::to_vec(&CombinedCursor(binding, pos, matched, legacy))
                    .map_err(|_| "could not encode search cursor")?,
            ),
        ),
        Some(Position::Cloud(cursor)) => Some(cursor),
        _ => None,
    };
    if combined
        && next_cursor
            .as_ref()
            .is_some_and(|value| value.len() > 131072)
    {
        return Err("combined continuation exceeds the size limit; narrow the search".into());
    }
    if let Some(page) = &mut public_page {
        page.limit = limit;
        page.next_cursor.clone_from(&next_cursor);
        page.previous_cursor.clone_from(&previous_cursor);
        if combined {
            page.total = None;
        }
    }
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
        rank_version: result.rank_version,
        author_filter_applied: author.and(result.author_filter_applied),
        schema_version: result.schema_version,
        page: public_page,
        index_incomplete: result.index_incomplete,
        catalog_coverage: result.catalog_coverage,
        event_coverage: result.event_coverage,
        summary: result.summary,
    })
}
