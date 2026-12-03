//! Run session commands and format the same result for terminals and scripts.

use std::fmt::Write;

use serde::Serialize;

#[cfg(feature = "cloud")]
mod paging;

#[cfg(feature = "cloud")]
use crate::{
    cli::SearchMode,
    cloud::{self, CloudSession},
};
use crate::{
    cli::{GetArgs, GetSource, SearchArgs},
    config::Config,
    document::SessionDocument,
    search::{self, SearchSession},
};

/// A result carries each source identity separately. Only a confirmed match has both.
#[derive(Serialize)]
pub(crate) struct SessionMatch {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<SearchSession>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud: Option<CloudSession>,
}

impl SessionMatch {
    pub(crate) fn local(row: SearchSession) -> Self {
        Self {
            local: Some(row),
            #[cfg(feature = "cloud")]
            cloud: None,
        }
    }

    fn write_summary(&self, text: &mut String) {
        let local_title = self.local.as_ref().and_then(|row| row.title.as_deref());
        #[cfg(feature = "cloud")]
        let local_title = local_title.or_else(|| self.cloud.as_ref()?.title.as_deref());
        let _ = writeln!(
            text,
            "{}",
            safe_text(local_title.unwrap_or("Untitled session"))
        );
        if let Some(local) = &self.local {
            let id = &local.identity;
            let _ = writeln!(
                text,
                "  Local: {} · {} · {}",
                safe_text(&id.session_id),
                safe_text(&id.agent),
                safe_text(&id.environment_key),
            );
        }
        #[cfg(feature = "cloud")]
        if let Some(cloud) = &self.cloud {
            let _ = writeln!(
                text,
                "  Cloud: {} · workspace {} · revision {}",
                cloud.session_id, cloud.workspace_id, cloud.revision
            );
        }
    }
}

/// Records whether this source reported more matches on this page.
/// Local truncation stays false until combined search reaches the local index.
#[derive(Serialize)]
pub(crate) struct SourceState {
    pub truncated: bool,
}

#[derive(Serialize)]
pub(crate) struct SearchSources {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub local: Option<SourceState>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cloud: Option<SourceState>,
}

/// The search response uses the same session entry shape for every source.
#[derive(Serialize)]
pub(crate) struct SearchResponse {
    pub source: &'static str,
    pub sources: SearchSources,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub workspace_id: Option<uuid::Uuid>,
    pub sessions: Vec<SessionMatch>,
    pub truncated: bool,
    /// Cloud page cursor for the next `--after`, when more results exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub previous_cursor: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub rank_version: Option<u32>,
    /// Whether the service applied a requested author filter. Absent when no author filter was set.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author_filter_applied: Option<bool>,
}

/// Keep the requested display mode with the typed session result.
pub struct SessionOutput {
    json: bool,
    result: SessionResult,
}

enum SessionResult {
    Search {
        response: SearchResponse,
        #[cfg(feature = "cloud")]
        paging: Option<Box<paging::Context>>,
    },
    Get(Box<SessionDocument>),
}

impl SessionOutput {
    /// Keep the original invocation for text pages that have cursors.
    pub(crate) fn from_search(
        args: SearchArgs,
        response: SearchResponse,
        #[cfg(feature = "cloud")] limit: u16,
        #[cfg(feature = "cloud")] config_path: Option<std::path::PathBuf>,
        #[cfg(feature = "cloud")] debug_terminal: bool,
    ) -> Self {
        let json = args.json;
        Self {
            json,
            result: SessionResult::Search {
                #[cfg(feature = "cloud")]
                paging: (!json
                    && (response.next_cursor.is_some() || response.previous_cursor.is_some()))
                .then(|| {
                    Box::new(paging::Context {
                        args,
                        limit,
                        config_path,
                        debug_terminal,
                    })
                }),
                response,
            },
        }
    }

    pub(crate) async fn write(
        self,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
    ) -> Result<(), String> {
        if self.json {
            return match self.result {
                SessionResult::Search { response, .. } => {
                    super::write_response(writer, &response).await
                }
                SessionResult::Get(response) => {
                    super::write_output(writer, &response.to_json()?).await
                }
            };
        }
        let mut text = String::new();
        match self.result {
            SessionResult::Search {
                response,
                #[cfg(feature = "cloud")]
                paging,
            } => {
                let count = response.sessions.len();
                let _ = writeln!(
                    text,
                    "{count} {} ({})",
                    if count == 1 { "session" } else { "sessions" },
                    response.source,
                );
                for session in &response.sessions {
                    session.write_summary(&mut text);
                }
                if response.truncated {
                    text.push_str("More matches may exist. Narrow the query or raise --limit.\n");
                }
                #[cfg(feature = "cloud")]
                if let Some(paging) = paging {
                    paging.write(&mut text, &response);
                }
                if response.author_filter_applied == Some(false) {
                    text.push_str(
                        "The service did not apply the author filter; results are not attributed to that author.\n",
                    );
                }
            }
            SessionResult::Get(response) => {
                return super::write_output(writer, &response.to_text()?).await;
            }
        }
        super::write_output(writer, text.as_bytes()).await
    }
}

/// Search with the resolved limit. Cloud requires the feature and read setup.
pub(crate) async fn search(
    args: &SearchArgs,
    limit: u16,
    config: Config,
) -> Result<SearchResponse, String> {
    let query = args.query.as_deref().unwrap_or_default();
    #[cfg(feature = "cloud")]
    {
        let filters = cloud::SessionFilters {
            active_from: args.active_from.as_deref(),
            active_before: args.active_before.as_deref(),
            author_id: args.author_id.as_deref(),
            author_name: args.author_name.as_deref(),
            author_email: args.author_email.as_deref(),
        };
        let cloud_only = args.workspace.is_some()
            || filters.has_author()
            || filters.active_from.is_some()
            || filters.active_before.is_some()
            || args.before.is_some();
        let mut source = args.source;
        if cloud_only {
            if matches!(source, Some(SearchMode::Local | SearchMode::All)) {
                return Err(
                    "workspace, time, author and backward paging require Cloud search".into(),
                );
            }
            source = Some(SearchMode::Cloud);
        }
        if args.after.is_some() && source.is_none() {
            source = Some(SearchMode::All);
        }
        if args.after.is_some() && matches!(source, Some(SearchMode::Local)) {
            return Err("--after requires Cloud or combined search".into());
        }
        let client = match source {
            Some(SearchMode::Local) => None,
            Some(_) => Some(cloud_client(&config).await?),
            None => cloud::CloudClient::connect(&config).await?,
        };
        if let Some(client) = client {
            let workspace_id = args.workspace.unwrap_or_else(|| client.workspace_id());
            return cloud::search(
                source.unwrap_or(SearchMode::All),
                cloud::SearchRequest {
                    query,
                    limit,
                    filters,
                    after: args.after.as_deref(),
                    before: args.before.as_deref(),
                    workspace_id,
                },
                config,
                client,
            )
            .await;
        }
    }
    local_search(query, limit, config).await
}

async fn local_search(query: &str, limit: u16, config: Config) -> Result<SearchResponse, String> {
    let result = search::lookup_page(query.to_owned(), limit, config, None).await?;
    Ok(SearchResponse {
        source: "local",
        sources: SearchSources {
            local: Some(SourceState {
                truncated: result.truncated,
            }),
            #[cfg(feature = "cloud")]
            cloud: None,
        },
        #[cfg(feature = "cloud")]
        workspace_id: None,
        sessions: result
            .sessions
            .into_iter()
            .map(SessionMatch::local)
            .collect(),
        truncated: result.truncated,
        next_cursor: None,
        previous_cursor: None,
        rank_version: None,
        author_filter_applied: None,
    })
}

/// Read one document for the exact identity without falling back to another source.
pub(crate) async fn get(args: GetArgs, config: Config) -> Result<SessionOutput, String> {
    let GetArgs {
        session_id,
        source,
        agent,
        environment,
        #[cfg(feature = "cloud")]
        workspace,
        #[cfg(feature = "cloud")]
        matched_revision,
        json,
    } = args;
    let response = match source {
        GetSource::Local => {
            #[cfg(feature = "cloud")]
            if matched_revision.is_some() {
                return Err("--matched-revision requires --source cloud".into());
            }
            search::get_local_document(session_id, agent, environment, config).await?
        }
        #[cfg(feature = "cloud")]
        GetSource::Cloud => {
            if agent.is_some() || environment.is_some() {
                return Err("--agent and --environment select a local session only".into());
            }
            let client = cloud_client(&config).await?;
            let workspace_id = workspace.unwrap_or_else(|| client.workspace_id());
            let doc = cloud::get(&session_id, workspace_id, client).await?;
            if let Some(expected) = matched_revision
                && doc.cloud_revision() != Some(expected)
            {
                return Err("the matched revision changed; read the current document again without --matched-revision and locate the evidence before citing it".into());
            }
            doc
        }
    };
    Ok(SessionOutput {
        json,
        result: SessionResult::Get(Box::new(response)),
    })
}

#[cfg(feature = "cloud")]
async fn cloud_client(config: &Config) -> Result<cloud::CloudClient, String> {
    cloud::CloudClient::connect(config)
        .await?
        .ok_or_else(|| cloud::SIGNED_OUT.to_string())
}

/// Render untrusted metadata on one terminal line without control codes.
pub(super) fn safe_text(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect()
}
