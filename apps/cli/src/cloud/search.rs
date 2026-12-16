//! Search one Cloud workspace. Pair only emitted hits with proved local upload bindings.

use serde::{Deserialize, Serialize};

use crate::{
    cli::{SearchMode, SessionFilters, SessionPageArgs},
    config::Config,
    sessions::{SearchPage, SearchResponse, SearchSources, SourceState},
};

use super::{
    CloudClient, Endpoint, MAX_PAGE_BYTES,
    combined::{self, LocalReference, MatchedPage},
    query::SessionPage,
    read_body,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

/// One Cloud session search. The limit is the resolved page size for both sources.
pub(crate) struct SearchRequest<'a> {
    pub query: &'a str,
    pub limit: u16,
    pub filters: &'a mut SessionFilters,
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
struct CombinedCursor(String, Position, Option<MatchedPage>);

fn flat_query(request: &SearchRequest<'_>) -> Value {
    let mut body: Map<_, _> = request
        .filters
        .fields()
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
    fn add_to(&self, mut body: Value) -> Value {
        let mut page = Map::new();
        page.insert("limit".into(), json!(self.limit));
        for (key, cursor) in [("after", self.after), ("before", self.before)] {
            if let Some(cursor) = cursor {
                page.insert(key.into(), json!(cursor));
            }
        }
        if let Some(fields) = body.as_object_mut() {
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
) -> Result<SessionPage, String> {
    let workspace = request.workspace_id;
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{workspace}/sessions/search"));
    let post = client
        .authed(client.http.post(url))
        .header(reqwest::header::CONTENT_TYPE, "application/json")
        .body(page.add_to(flat).to_string());
    let bytes = read_body(post, MAX_PAGE_BYTES, Endpoint::Search).await?;
    let result = SessionPage::decode(&bytes, workspace, page.limit)?;
    result.validate_author(request.filters)?;
    result.validate_catalog(request.filters)?;
    result.validate_event_filters(request.filters)?;
    result.validate_summary(request.filters.summary)?;
    Ok(result)
}

pub(crate) async fn search(
    mode: SearchMode,
    request: SearchRequest<'_>,
    config: Config,
    client: CloudClient,
) -> Result<SearchResponse, String> {
    let combined = matches!(mode, SearchMode::All);
    let limit = request.limit;
    request
        .filters
        .resolve_author(&client, &config, request.workspace_id)
        .await?;
    let body = flat_query(&request);
    let context = json!([
        client.origin.as_str(),
        client.personal_workspace_id,
        request.workspace_id,
        limit,
        &body
    ]);
    let binding = Sha256::digest(context.to_string().as_bytes())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    let mut matched = None;
    let position = match (combined, request.page.after.as_deref()) {
        (true, Some(cursor)) => {
            let CombinedCursor(saved, pos, proof) = serde_json::from_slice(
                &URL_SAFE_NO_PAD
                    .decode(cursor)
                    .map_err(|_| "invalid combined search cursor")?,
            )
            .map_err(|_| "invalid combined search cursor")?;
            if saved != binding {
                return Err("combined search cursor belongs to another search or account".into());
            }
            if proof
                .as_ref()
                .is_some_and(|page| page.limit != limit || !matches!(pos, Position::Local(_)))
            {
                return Err("invalid combined search cursor".into());
            }
            matched = proof;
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
    let result = fetch_page(&client, &request, &page, body).await?;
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
                serde_json::to_vec(&CombinedCursor(binding, pos, matched))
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
    Ok(SearchResponse {
        source: if combined { "all" } else { "cloud" },
        sources: combined.then_some(SearchSources {
            local: SourceState {
                truncated: local_truncated,
            },
            cloud: SourceState {
                truncated: cloud_truncated,
            },
        }),
        workspace_id: Some(request.workspace_id),
        sessions,
        page: SearchPage {
            limit,
            truncated: next_cursor.is_some(),
            next_cursor,
            previous_cursor,
        },
        index_coverage: Some(result.index_coverage),
        catalog_coverage: result.catalog_coverage,
        event_coverage: result.event_coverage,
        summary: result.summary,
    })
}
