//! Bounded, bearer-only requests to one explicitly configured Cloud origin.

use std::time::Duration;

use reqwest::{Client, RequestBuilder, StatusCode, Url, header::HeaderValue, redirect::Policy};

use uuid::Uuid;

use crate::{
    cli::MessageView,
    config::Config,
    document::{MAX_DOCUMENT_BYTES, SessionDocument},
};

mod combined;
pub(crate) mod costs;
mod device;
pub(crate) mod evidence;
pub(crate) mod members;
pub(crate) mod query;
mod receipt;
mod search;
pub(crate) mod workspaces;

/// Maximum body size for Cloud search and workspace list pages.
const MAX_PAGE_BYTES: usize = 512 * 1024;

pub(crate) use query::CloudSession;
pub(crate) use search::{SearchRequest, search};

/// Shown when no signed-in Cloud device is available.
pub(crate) const SIGNED_OUT: &str =
    "not_connected: not signed in to Cloud; sign in to Antiburn Desktop and try again";

const SIGN_IN_GUIDANCE: &str = "sign in to Antiburn Desktop and try again";

#[cfg(any(unix, windows))]
pub(crate) const UPDATE_REQUIRED: &str =
    "approval_required: Open Antiburn Desktop Settings, choose Update device access, then retry.";

pub(crate) const ACCESS_DENIED: &str = "Cloud access denied";

const NOT_FOUND_SESSION: &str = "Cloud session or document not found";
const REVISION_CHANGED: &str = "revision_changed: the matched revision changed; read the current document again without --matched-revision and locate the evidence before citing it";

/// Restrict Cloud requests to the service and workspace from the device connection.
pub(crate) struct CloudClient {
    http: Client,
    origin: Url,
    workspace_id: Uuid,
    personal_workspace_id: Uuid,
    authorization: HeaderValue,
}

impl CloudClient {
    /// Load the app's current access proof. Absence means Cloud is not available.
    pub(crate) async fn connect(config: &Config) -> Result<Option<Self>, String> {
        Self::connect_for(config, device::ReadScope::Sessions).await
    }

    async fn connect_for(
        config: &Config,
        scope: device::ReadScope,
    ) -> Result<Option<Self>, String> {
        let Some(connection) = device::current(config, scope).await? else {
            return Ok(None);
        };
        let origin = validate_origin(&connection.origin)?;
        let config = config.cloud.clone().unwrap_or_default();
        let workspace_id = config
            .workspace_id
            .unwrap_or(connection.personal_workspace_id);
        if workspace_id.is_nil() {
            return Err("the Cloud device connection did not return a workspace".into());
        }
        let token = connection.read_token;
        if token.is_empty()
            || token.len() > 16_384
            || token.bytes().any(|byte| !byte.is_ascii_graphic())
        {
            return Err("invalid Cloud device access proof".into());
        }
        let mut authorization = HeaderValue::from_str(&format!("Bearer {token}"))
            .map_err(|_| "invalid Cloud device access proof")?;
        authorization.set_sensitive(true);
        let builder = Client::builder()
            .redirect(Policy::none())
            .retry(reqwest::retry::never())
            .no_proxy()
            .connect_timeout(Duration::from_secs(config.connect_timeout_secs))
            .timeout(Duration::from_secs(config.request_timeout_secs));
        let builder = if origin.scheme() == "http" && origin.host_str() == Some("localhost") {
            builder.resolve("localhost", ([127, 0, 0, 1], 0).into())
        } else {
            builder
        };
        let http = builder
            .build()
            .map_err(|_| "could not initialize the Cloud client")?;
        Ok(Some(Self {
            http,
            origin,
            workspace_id,
            personal_workspace_id: connection.personal_workspace_id,
            authorization,
        }))
    }

    /// Default workspace for this connection. Commands can select another workspace.
    pub(crate) fn workspace_id(&self) -> Uuid {
        self.workspace_id
    }

    fn authed(&self, request: RequestBuilder) -> RequestBuilder {
        request
            .header(reqwest::header::AUTHORIZATION, self.authorization.clone())
            .header(reqwest::header::ACCEPT, "application/json")
    }

    /// A second broker read must resolve to the same signed-in account and service.
    fn verify_connection(&self, current: &Self) -> Result<(), String> {
        if self.origin != current.origin
            || self.personal_workspace_id != current.personal_workspace_id
        {
            return Err("the Cloud connection changed; retry the command".into());
        }
        Ok(())
    }

    fn get(&self, url: Url) -> RequestBuilder {
        self.authed(self.http.get(url))
    }

    fn document_url(&self, workspace_id: Uuid, session_id: Uuid) -> Url {
        let mut url = self.origin.clone();
        url.set_path(&format!(
            "/v1/workspaces/{workspace_id}/sessions/{session_id}/document"
        ));
        url
    }

    /// Send the view on the first read. A continuation already pins the view.
    /// Old servers reject the new query field on the first read.
    async fn read_document_body(
        &self,
        url: Url,
        message_view: Option<MessageView>,
        max_bytes: usize,
        endpoint: Endpoint,
    ) -> Result<Vec<u8>, String> {
        let Some(message_view) = message_view else {
            return read_body(self.get(url), max_bytes, endpoint).await;
        };
        let request = self
            .get(url.clone())
            .query(&[("message_view", message_view.as_str())]);
        let response = send(request).await?;
        if message_view == MessageView::Original && response.status() == StatusCode::BAD_REQUEST {
            let code = error_code(response).await;
            if code.as_deref() == Some("invalid_query") {
                return read_body(self.get(url), max_bytes, endpoint).await;
            }
            return Err(bad_document_query(endpoint, code.as_deref()).into());
        }
        checked_body(response, max_bytes, endpoint).await
    }
}

/// Read a complete public document. Never substitute local data.
pub(crate) async fn get(
    session_id: &str,
    workspace_id: Uuid,
    expected_revision: Option<Uuid>,
    message_view: MessageView,
    client: CloudClient,
) -> Result<SessionDocument, String> {
    let session_id = parse_session_id(session_id)?;
    let mut url = client.document_url(workspace_id, session_id);
    if let Some(revision) = expected_revision {
        url.query_pairs_mut()
            .append_pair("expected_revision", &revision.to_string());
    }
    let body = client
        .read_document_body(
            url,
            Some(message_view),
            MAX_DOCUMENT_BYTES,
            Endpoint::Document,
        )
        .await?;
    let document = SessionDocument::decode_cloud(&body)?;
    document.validate_cloud(workspace_id, session_id)?;
    message_view.validate_echo(document.message_view)?;
    // Older services can ignore expected_revision on a full read.
    if expected_revision.is_some() && expected_revision != document.cloud_revision() {
        return Err(REVISION_CHANGED.into());
    }
    Ok(document)
}

fn parse_session_id(value: &str) -> Result<Uuid, String> {
    let id = Uuid::parse_str(value).map_err(|_| "select a Cloud session UUID")?;
    if id.is_nil() {
        return Err("select a non-nil Cloud session UUID".into());
    }
    Ok(id)
}

fn validate_origin(value: &str) -> Result<Url, String> {
    let invalid = "Cloud origin must be a canonical HTTPS origin with no path";
    if value.len() > 2048 {
        return Err(invalid.into());
    }
    let origin = Url::parse(value).map_err(|_| invalid)?;
    let https = origin.scheme() == "https";
    let loopback_debug = cfg!(debug_assertions)
        && origin.scheme() == "http"
        && matches!(origin.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"));
    if !(https || loopback_debug)
        || origin.host().is_none()
        || origin.origin().ascii_serialization() != value
    {
        return Err(invalid.into());
    }
    Ok(origin)
}

enum Endpoint {
    Document,
    Evidence,
    Search,
    Workspaces,
}

const CATALOG_UNAVAILABLE: &str =
    "catalog_unavailable: Cloud could not confirm repository access; try again";

/// Read only the expected success body. Never put response details in diagnostics.
async fn read_body(
    request: RequestBuilder,
    max_bytes: usize,
    endpoint: Endpoint,
) -> Result<Vec<u8>, String> {
    let response = send(request).await?;
    checked_body(response, max_bytes, endpoint).await
}

fn bad_document_query(endpoint: Endpoint, code: Option<&str>) -> &'static str {
    match (endpoint, code) {
        (Endpoint::Evidence, Some("invalid_continuation")) => {
            "invalid_continuation: restart the evidence read without the continuation"
        }
        (Endpoint::Evidence, _) => "invalid_query: Cloud rejected the evidence query",
        _ => "Cloud rejected the request",
    }
}

async fn checked_body(
    response: reqwest::Response,
    max_bytes: usize,
    endpoint: Endpoint,
) -> Result<Vec<u8>, String> {
    let status = response.status();
    if status != StatusCode::OK {
        if status == StatusCode::SERVICE_UNAVAILABLE && matches!(endpoint, Endpoint::Search) {
            return Err(
                if error_code(response).await.as_deref() == Some("catalog_unavailable") {
                    CATALOG_UNAVAILABLE.into()
                } else {
                    "service_unavailable: Cloud is unavailable; try again".into()
                },
            );
        }
        if status == StatusCode::BAD_REQUEST && matches!(endpoint, Endpoint::Evidence) {
            let code = error_code(response).await;
            return Err(bad_document_query(endpoint, code.as_deref()).into());
        }
        let (code, message) = match status {
            StatusCode::BAD_REQUEST => (
                "invalid_query",
                match endpoint {
                    Endpoint::Workspaces => "Cloud rejected the workspace query",
                    _ => "Cloud rejected the request",
                },
            ),
            StatusCode::UNPROCESSABLE_ENTITY if matches!(endpoint, Endpoint::Search) => (
                "invalid_query",
                "Cloud rejected the session query; check the options and Cloud version",
            ),
            StatusCode::UNAUTHORIZED => ("unauthenticated", SIGN_IN_GUIDANCE),
            StatusCode::FORBIDDEN => ("forbidden", ACCESS_DENIED),
            StatusCode::NOT_FOUND => (
                "not_found",
                match endpoint {
                    Endpoint::Document | Endpoint::Evidence => NOT_FOUND_SESSION,
                    Endpoint::Search => {
                        "Cloud workspace not found or session read access unavailable"
                    }
                    Endpoint::Workspaces => "workspace list not found",
                },
            ),
            StatusCode::CONFLICT if matches!(endpoint, Endpoint::Search) => (
                "author_ambiguous",
                "select an exact account ID or verified email",
            ),
            StatusCode::CONFLICT if matches!(endpoint, Endpoint::Document | Endpoint::Evidence) => {
                return Err(REVISION_CHANGED.into());
            }
            StatusCode::PAYLOAD_TOO_LARGE | StatusCode::UNPROCESSABLE_ENTITY
                if matches!(endpoint, Endpoint::Document | Endpoint::Evidence) =>
            {
                return Err("Cloud cannot read this document format or size".into());
            }
            StatusCode::SERVICE_UNAVAILABLE => {
                ("service_unavailable", "Cloud is unavailable; try again")
            }
            _ => return Err("Cloud request failed".into()),
        };
        return Err(match endpoint {
            Endpoint::Document => message.into(),
            _ => format!("{code}: {message}"),
        });
    }
    bounded_body(response, max_bytes).await
}

/// Extract a bounded public code. Callers only print recognized codes and fixed messages.
async fn error_code(response: reqwest::Response) -> Option<String> {
    #[derive(serde::Deserialize)]
    struct ErrorCode {
        code: String,
    }
    let bytes = bounded_body(response, 4096).await.ok()?;
    serde_json::from_slice::<ErrorCode>(&bytes)
        .ok()
        .map(|error| error.code)
}

async fn send(request: RequestBuilder) -> Result<reqwest::Response, String> {
    let timeout = "Cloud request timed out; check cloud.request_timeout_secs";
    request.send().await.map_err(|error| {
        if !error.is_timeout() {
            "Cloud request failed"
        } else if error.is_connect() {
            "Cloud connection timed out; check cloud.connect_timeout_secs and cloud.request_timeout_secs"
        } else {
            timeout
        }
    }).map_err(String::from)
}

async fn bounded_body(
    mut response: reqwest::Response,
    max_bytes: usize,
) -> Result<Vec<u8>, String> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err("Cloud response exceeds the size limit".into());
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|error| {
        if error.is_timeout() {
            "Cloud request timed out; check cloud.request_timeout_secs"
        } else {
            "Cloud response could not be read"
        }
    })? {
        if chunk.len() > max_bytes - bytes.len() {
            return Err("Cloud response exceeds the size limit".into());
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}
