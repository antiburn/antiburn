//! Run session commands and format the same result for terminals and scripts.

use std::fmt::Write;

use serde::Serialize;

#[cfg(feature = "cloud")]
mod paging;

use crate::{
    CliError,
    cli::{GetArgs, GetSource, SearchArgs},
    config::Config,
    document::SessionDocument,
    search::{self, SearchSession},
    terminal::safe_text,
};
#[cfg(feature = "cloud")]
use crate::{
    cli::SearchMode,
    cloud::{self, CloudSession},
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

    fn write_summary(&self, text: &mut String, terminal: crate::terminal::Terminal) {
        let local_title = self.local.as_ref().and_then(|row| row.title.as_deref());
        #[cfg(feature = "cloud")]
        let local_title = local_title.or_else(|| self.cloud.as_ref()?.title.as_deref());
        let _ = writeln!(
            text,
            "{}",
            terminal.title(local_title.unwrap_or("Untitled session"))
        );
        if let Some(local) = &self.local {
            let id = &local.identity;
            let _ = writeln!(
                text,
                "  {} {} · {} · {}",
                terminal.label("Local:"),
                safe_text(&id.session_id),
                safe_text(&id.agent),
                safe_text(&id.environment_key),
            );
        }
        #[cfg(feature = "cloud")]
        if let Some(cloud) = &self.cloud {
            let _ = writeln!(
                text,
                "  {} {} · workspace {} · revision {}",
                terminal.label("Cloud:"),
                cloud.session_id,
                cloud.workspace_id,
                cloud.revision
            );
            cloud.write_matches(text);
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
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub schema_version: Option<u32>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<cloud::query::Page>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub index_incomplete: Option<bool>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub catalog_coverage: Option<String>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub event_coverage: Option<cloud::query::EventCoverage>,
    #[cfg(feature = "cloud")]
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<cloud::query::SelectionSummary>,
}

/// Keep the requested display mode with the typed session result.
pub struct SessionOutput {
    output: crate::cli::ReadOutput,
    result: SessionResult,
}

enum SessionResult {
    Search {
        response: Box<SearchResponse>,
        sort: Option<String>,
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
        let output = args.output;
        Self {
            output,
            result: SessionResult::Search {
                #[cfg(feature = "cloud")]
                sort: args.page.sort.clone(),
                #[cfg(not(feature = "cloud"))]
                sort: None,
                #[cfg(feature = "cloud")]
                paging: (!output.json
                    && !output.compact
                    && (response.next_cursor.is_some() || response.previous_cursor.is_some()))
                .then(|| {
                    Box::new(paging::Context {
                        args,
                        limit,
                        config_path,
                        debug_terminal,
                    })
                }),
                response: Box::new(response),
            },
        }
    }

    pub(crate) async fn write(
        self,
        writer: &mut (impl tokio::io::AsyncWrite + Unpin),
        terminal: crate::terminal::Terminal,
    ) -> Result<(), String> {
        if self.output.compact {
            let bytes = match self.result {
                SessionResult::Search { response, sort, .. } => {
                    crate::compact::search(&response, sort.as_deref())?
                }
                SessionResult::Get(response) => crate::compact::document(&response)?,
            };
            return super::write_output(writer, &bytes).await;
        }
        if self.output.json {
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
                ..
            } => {
                let count = response.sessions.len();
                let _ = writeln!(
                    text,
                    "{count} {} ({})",
                    if count == 1 { "session" } else { "sessions" },
                    response.source,
                );
                for session in &response.sessions {
                    session.write_summary(&mut text, terminal);
                }
                #[cfg(feature = "cloud")]
                {
                    if let Some(summary) = &response.summary {
                        summary.write_text(&mut text);
                    }
                    if response.index_incomplete == Some(true) {
                        text.push_str("Some matching sessions lack a current search index.\n");
                    }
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
                return super::write_output(writer, &response.to_text(terminal)?).await;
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
) -> Result<SearchResponse, CliError> {
    let query = args.query.as_deref().unwrap_or_default();
    #[cfg(feature = "cloud")]
    {
        let filters = &args.filters;
        let explicit_workspace = args
            .workspace
            .or_else(|| config.cloud.as_ref()?.workspace_id);
        if explicit_workspace.is_none() && filters.needs_workspace() {
            return Err(CliError::usage(
                "select a workspace with --workspace or cloud.workspace_id for this query",
            ));
        }
        let cloud_only = args.workspace.is_some()
            || filters.uses_cloud()
            || args.page.before.is_some()
            || args.page.sort.is_some();
        let mut source = args.source;
        if cloud_only {
            if matches!(source, Some(SearchMode::Local | SearchMode::All)) {
                return Err(CliError::usage(
                    "workspace, structured filters, sorting and backward paging require Cloud search",
                ));
            }
            source = Some(SearchMode::Cloud);
        }
        if args.page.after.is_some() && source.is_none() {
            source = Some(SearchMode::All);
        }
        if args.page.after.is_some() && matches!(source, Some(SearchMode::Local)) {
            return Err(CliError::usage("--after requires Cloud or combined search"));
        }
        let client = match source {
            Some(SearchMode::Local) => None,
            Some(_) => Some(cloud_client(&config).await.map_err(CliError::runtime)?),
            None => cloud::CloudClient::connect(&config)
                .await
                .map_err(CliError::runtime)?,
        };
        if let Some(client) = client {
            let workspace_id = explicit_workspace.unwrap_or_else(|| client.workspace_id());
            return cloud::search(
                source.unwrap_or(SearchMode::All),
                cloud::SearchRequest {
                    query,
                    limit,
                    filters,
                    page: &args.page,
                    workspace_id,
                },
                config,
                client,
            )
            .await
            .map_err(CliError::runtime);
        }
    }
    #[cfg(feature = "cloud")]
    if query.len() > 512 {
        return Err(CliError::usage(
            "local search accepts at most 512 UTF-8 bytes",
        ));
    }
    let result = search::lookup_page(query.to_owned(), limit, config, None)
        .await
        .map_err(CliError::runtime)?;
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
        #[cfg(feature = "cloud")]
        schema_version: None,
        #[cfg(feature = "cloud")]
        page: None,
        #[cfg(feature = "cloud")]
        index_incomplete: None,
        #[cfg(feature = "cloud")]
        catalog_coverage: None,
        #[cfg(feature = "cloud")]
        event_coverage: None,
        #[cfg(feature = "cloud")]
        summary: None,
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
        #[cfg(feature = "cloud")]
        message_view,
        #[cfg(feature = "cloud")]
            evidence: _,
        output,
    } = args;
    let response = match source {
        GetSource::Local => {
            search::get_local_document(session_id, agent, environment, config).await?
        }
        #[cfg(feature = "cloud")]
        GetSource::Cloud => {
            if agent.is_some() || environment.is_some() {
                return Err("--agent and --environment select a local session only".into());
            }
            let client = cloud_client(&config).await?;
            let workspace_id = workspace.unwrap_or_else(|| client.workspace_id());
            cloud::get(
                &session_id,
                workspace_id,
                matched_revision,
                message_view.unwrap_or_default(),
                client,
            )
            .await?
        }
    };
    Ok(SessionOutput {
        output,
        result: SessionResult::Get(Box::new(response)),
    })
}

#[cfg(feature = "cloud")]
async fn cloud_client(config: &Config) -> Result<cloud::CloudClient, String> {
    cloud::CloudClient::connect(config)
        .await?
        .ok_or_else(|| cloud::SIGNED_OUT.to_string())
}
