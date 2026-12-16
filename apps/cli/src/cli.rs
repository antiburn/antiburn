use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::config::MAX_SEARCH_LIMIT;

/// Show Cloud commands on platforms with a local device broker.
#[cfg(feature = "cloud")]
const HIDE_CLOUD_HELP: bool = !cfg!(any(unix, windows));

#[derive(Debug, Parser)]
#[command(
    name = "antiburn",
    bin_name = "antiburn",
    version,
    about = "Search and read Antiburn sessions and check updates"
)]
pub struct Cli {
    #[arg(
        long,
        global = true,
        value_name = "PATH",
        help = "Path to a JSON config file"
    )]
    pub config: Option<PathBuf>,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// Search for sessions. Use --json for structured results.
    Search(SearchArgs),
    /// Read one session document. Use --json for the versioned response.
    Get(GetArgs),
    /// Report the CLI version and check-delivery protocols without opening a profile.
    Capabilities {
        #[arg(long, required = true)]
        json: bool,
    },
    /// Return new or changed findings for an exact local session ID as JSON.
    Checks {
        session_id: String,
        /// Use acknowledged delivery for a named consumer.
        #[arg(long)]
        delivery_v1: bool,
        /// Consumer name for acknowledged delivery.
        #[arg(long, requires = "delivery_v1")]
        consumer: Option<String>,
        /// Acknowledge a previous delivery for this consumer.
        #[arg(long, requires = "consumer")]
        ack: Option<String>,
    },
    /// List Cloud workspaces you can read. Requires a connected, signed-in device.
    #[cfg(feature = "cloud")]
    #[command(hide = HIDE_CLOUD_HELP)]
    Workspaces(WorkspacesArgs),
    /// Browse a Team workspace directory or filter its members.
    #[cfg(feature = "cloud")]
    #[command(hide = HIDE_CLOUD_HELP)]
    Members(MembersArgs),
    /// List flat Cloud session metadata in one workspace.
    #[cfg(feature = "cloud")]
    #[command(hide = HIDE_CLOUD_HELP)]
    List(ListArgs),
    /// Report known API-equivalent session costs and coverage in one workspace.
    #[cfg(feature = "cloud")]
    #[command(hide = HIDE_CLOUD_HELP)]
    Costs(CostsArgs),
}

/// Choose how to render a read without changing its request.
#[derive(Debug, Args, Clone, Copy)]
pub(crate) struct ReadOutput {
    /// Print the full structured response as JSON.
    #[arg(long)]
    pub(crate) json: bool,
    /// Print concise JSON with citation IDs. Takes precedence over --json.
    #[arg(long)]
    pub(crate) compact: bool,
}

/// Search terms, optional filters, paging, and result limit supplied on the command line.
#[derive(Debug, Args)]
pub struct SearchArgs {
    /// Omit the query to browse. Local search matches literal text in IDs and titles.
    #[arg(value_parser = parse_search_query)]
    pub(crate) query: Option<String>,
    /// Maximum results (1 to 100).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=i64::from(MAX_SEARCH_LIMIT)))]
    pub(crate) limit: Option<u16>,
    #[arg(
        long,
        value_enum,
        help = if cfg!(all(feature = "cloud", any(unix, windows))) {
            "Choose a source. The default includes Cloud when a device is connected."
        } else {
            "Choose a source. This build searches local sessions only."
        },
    )]
    pub(crate) source: Option<SearchMode>,
    #[command(flatten)]
    pub(crate) output: ReadOutput,
    /// Cloud workspace UUID to search. Defaults to cloud.workspace_id or your Personal workspace.
    #[cfg(feature = "cloud")]
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "UUID", value_parser = parse_workspace)]
    pub(crate) workspace: Option<uuid::Uuid>,
    #[cfg(feature = "cloud")]
    #[command(flatten)]
    pub(crate) filters: SessionFilters,
    #[cfg(feature = "cloud")]
    #[command(flatten)]
    pub(crate) page: SessionPageArgs,
}

#[cfg(feature = "cloud")]
#[derive(Debug, Args)]
pub struct ListArgs {
    /// Cloud workspace UUID from antiburn workspaces.
    #[arg(long, value_name = "UUID", value_parser = parse_workspace)]
    pub(crate) workspace: uuid::Uuid,
    /// Maximum results (1 to 100).
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=i64::from(MAX_SEARCH_LIMIT)))]
    pub(crate) limit: Option<u16>,
    #[command(flatten)]
    pub(crate) output: ReadOutput,
    #[command(flatten)]
    pub(crate) filters: SessionFilters,
    #[command(flatten)]
    pub(crate) page: SessionPageArgs,
}

/// Shared structured Cloud selectors. Different filters must all match.
#[cfg(feature = "cloud")]
#[derive(Debug, Args)]
pub(crate) struct SessionFilters {
    /// Keep Cloud sessions active at or after this RFC 3339 time. Overlap, not session start.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "TIME", value_parser = parse_rfc3339)]
    pub(crate) active_from: Option<String>,
    /// Keep Cloud sessions whose first activity is before this RFC 3339 time. Overlap, not session start.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "TIME", value_parser = parse_rfc3339)]
    pub(crate) active_before: Option<String>,
    /// Keep sessions by this author account UUID. Exclusive with --author-name and --author-email.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "ACCOUNT_ID", group = "author", value_parser = parse_account_id)]
    pub(crate) author_id: Option<String>,
    /// Keep sessions by this author display name. Exclusive with --author-id and --author-email.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "NAME", group = "author", value_parser = parse_author_name)]
    pub(crate) author_name: Option<String>,
    /// Keep sessions by this author email. Exclusive with --author-id and --author-name.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "EMAIL", group = "author", value_parser = parse_author_email)]
    pub(crate) author_email: Option<String>,
    /// Keep sessions that started at or after this RFC 3339 time.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "TIME", value_parser = parse_rfc3339)]
    pub(crate) started_from: Option<String>,
    /// Keep sessions that started before this RFC 3339 time.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "TIME", value_parser = parse_rfc3339)]
    pub(crate) started_before: Option<String>,
    /// Keep sessions recorded by this agent.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_parser = parse_selector)]
    pub(crate) agent: Option<String>,
    /// Keep sessions linked to this visible repository.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_parser = parse_selector)]
    pub(crate) repo: Option<String>,
    /// Keep sessions linked to this visible pull request.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_parser = parse_selector)]
    pub(crate) pr: Option<String>,
    /// Keep direct children of this readable session UUID.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "UUID", value_parser = parse_workspace)]
    pub(crate) parent_session_id: Option<uuid::Uuid>,
    /// Keep sessions with recorded evidence for this tool.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_parser = parse_selector)]
    pub(crate) tool: Option<String>,
    /// Keep sessions with this recorded tool or event outcome.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_parser = ["succeeded", "failed", "cancelled", "unknown", "rate_limit", "usage_limit", "overload", "context_compacted"])]
    pub(crate) outcome: Option<String>,
    /// Keep events recorded at or after this RFC 3339 time.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "TIME", value_parser = parse_rfc3339)]
    pub(crate) event_from: Option<String>,
    /// Keep events recorded before this RFC 3339 time.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "TIME", value_parser = parse_rfc3339)]
    pub(crate) event_before: Option<String>,
    /// Include non-cost totals over the matched Cloud sessions before pagination.
    #[arg(long, hide = HIDE_CLOUD_HELP)]
    pub(crate) summary: bool,
}

#[cfg(feature = "cloud")]
#[derive(Debug, Args)]
pub(crate) struct SessionPageArgs {
    /// Continue with the next_cursor returned by the same query.
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "CURSOR", allow_hyphen_values = true, value_parser = parse_after)]
    pub(crate) after: Option<String>,
    /// Read the previous Cloud page.
    #[arg(long, hide = HIDE_CLOUD_HELP, conflicts_with = "after", allow_hyphen_values = true, value_parser = parse_after)]
    pub(crate) before: Option<String>,
    /// Sort Cloud rows by started_at, total_tokens, or cost. Prefix with - for descending order.
    #[arg(long, hide = HIDE_CLOUD_HELP, allow_hyphen_values = true, value_parser = ["started_at", "-started_at", "total_tokens", "-total_tokens", "cost", "-cost"])]
    pub(crate) sort: Option<String>,
}

/// Sources selected for a search.
#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum SearchMode {
    /// Search only the local session index.
    Local,
    /// Search only the configured Cloud workspace.
    #[cfg(feature = "cloud")]
    #[value(hide = HIDE_CLOUD_HELP)]
    Cloud,
    /// Search both sources and merge only confirmed matches.
    #[cfg(feature = "cloud")]
    #[value(hide = HIDE_CLOUD_HELP)]
    All,
}

/// Read the exact identity from search, not a partial ID or a title.
#[derive(Debug, Args)]
pub struct GetArgs {
    /// The local session ID or the Cloud UUID returned by search.
    pub(crate) session_id: String,
    /// Select the source of the session document.
    #[arg(long, value_enum, default_value_t = GetSource::Local)]
    pub(crate) source: GetSource,
    /// Narrow a local ID to the agent returned by search.
    #[arg(long)]
    pub(crate) agent: Option<String>,
    /// Narrow a local ID to the environment_key returned by search.
    #[arg(long)]
    pub(crate) environment: Option<String>,
    /// Cloud workspace UUID containing the session. Defaults to cloud.workspace_id or your Personal workspace.
    #[cfg(feature = "cloud")]
    #[arg(long, hide = HIDE_CLOUD_HELP, value_name = "UUID", value_parser = parse_workspace)]
    pub(crate) workspace: Option<uuid::Uuid>,
    /// Check the current Cloud document against the revision returned by search.
    #[cfg(feature = "cloud")]
    #[arg(long, hide = HIDE_CLOUD_HELP, value_parser = parse_workspace)]
    pub(crate) matched_revision: Option<uuid::Uuid>,
    /// Cloud message view: conversation (default) or original.
    #[cfg(feature = "cloud")]
    #[arg(long, hide = HIDE_CLOUD_HELP, value_enum)]
    pub(crate) message_view: Option<MessageView>,
    #[cfg(feature = "cloud")]
    #[command(flatten)]
    pub(crate) evidence: EvidenceArgs,
    #[command(flatten)]
    pub(crate) output: ReadOutput,
}

/// Select the Cloud message projection independently of evidence paging.
#[cfg(feature = "cloud")]
#[derive(
    Debug,
    Default,
    Clone,
    Copy,
    PartialEq,
    Eq,
    clap::ValueEnum,
    serde::Deserialize,
    serde::Serialize,
)]
#[serde(rename_all = "snake_case")]
pub(crate) enum MessageView {
    #[default]
    Conversation,
    Original,
}

#[cfg(feature = "cloud")]
impl MessageView {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Conversation => "conversation",
            Self::Original => "original",
        }
    }

    /// Only an absent field can identify a legacy response. Reject explicit nulls.
    pub(crate) fn read_echo<'de, D: serde::Deserializer<'de>>(
        decoder: D,
    ) -> Result<Option<Self>, D::Error> {
        serde::Deserialize::deserialize(decoder).map(Some)
    }

    /// Only explicit original reads can use a legacy response.
    pub(crate) fn validate_echo(self, echo: Option<Self>) -> Result<(), String> {
        match echo {
            Some(view) if view == self => Ok(()),
            None if self == Self::Original => Ok(()),
            None => Err("message_view_unavailable: Cloud did not confirm the conversation view; use a Cloud version that supports it or request --message-view original".into()),
            Some(_) => Err("Cloud returned a different message view than requested".into()),
        }
    }
}

/// Select public Cloud evidence or keep the full-document read.
#[cfg(feature = "cloud")]
#[derive(Debug, Args)]
pub(crate) struct EvidenceArgs {
    /// Read a bounded page of public evidence.
    #[arg(long, hide = HIDE_CLOUD_HELP, conflicts_with = "full")]
    pub(crate) evidence: bool,
    /// Read the complete public document. This is the default.
    #[arg(long, hide = HIDE_CLOUD_HELP)]
    pub(crate) full: bool,
    /// Read a message ID from the cited publication.
    #[arg(long, hide = HIDE_CLOUD_HELP, conflicts_with_all = ["full", "continuation"], requires = "matched_revision", value_parser = parse_evidence_id)]
    pub(crate) message_id: Option<String>,
    /// Read a part ID from the cited publication.
    #[arg(long, hide = HIDE_CLOUD_HELP, conflicts_with_all = ["full", "continuation"], requires_all = ["matched_revision", "message_id"], value_parser = parse_evidence_id)]
    pub(crate) part_id: Option<String>,
    /// Continue an evidence page using its opaque continuation.
    #[arg(long, hide = HIDE_CLOUD_HELP, conflicts_with_all = ["full", "matched_revision"], allow_hyphen_values = true, value_parser = parse_evidence_cursor)]
    pub(crate) continuation: Option<String>,
}

#[cfg(feature = "cloud")]
impl EvidenceArgs {
    pub(crate) fn is_evidence(&self) -> bool {
        self.evidence
            || self.message_id.is_some()
            || self.part_id.is_some()
            || self.continuation.is_some()
    }
}

#[derive(Debug, Clone, Copy, clap::ValueEnum)]
pub(crate) enum GetSource {
    /// Read the local session source without using the network.
    Local,
    /// Read one Cloud session document. Never substitute local data.
    #[cfg(feature = "cloud")]
    #[value(hide = HIDE_CLOUD_HELP)]
    Cloud,
}

#[cfg(feature = "cloud")]
#[derive(Debug, Args)]
pub struct WorkspacesArgs {
    /// Number of workspaces per page.
    #[arg(long, default_value_t = 10, value_parser = clap::value_parser!(u16).range(1..=i64::from(MAX_SEARCH_LIMIT)))]
    pub(crate) limit: u16,
    /// Request the page after this cursor.
    #[arg(long, conflicts_with = "before", allow_hyphen_values = true)]
    pub(crate) after: Option<String>,
    /// Request the page before this cursor.
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) before: Option<String>,
    /// Include the total count.
    #[arg(long)]
    pub(crate) include_total: bool,
    /// Sort by workspace ID. The default order is ascending.
    #[arg(long, value_parser = ["workspace_id", "-workspace_id"], allow_hyphen_values = true)]
    pub(crate) sort: Option<String>,
    #[command(flatten)]
    pub(crate) output: ReadOutput,
}

#[cfg(feature = "cloud")]
#[derive(Debug, Args)]
pub struct MembersArgs {
    /// Team workspace ID from the readable workspace list.
    #[arg(long, value_name = "UUID", value_parser = parse_workspace)]
    pub(crate) workspace: uuid::Uuid,
    /// Match the start of a display name, ignoring case.
    #[arg(long, conflicts_with = "email")]
    pub(crate) name_prefix: Option<String>,
    /// Match a verified email address exactly after normalization.
    #[arg(long)]
    pub(crate) email: Option<String>,
    /// Page size from 1 through 100. The service defaults to 10.
    #[arg(long, value_parser = clap::value_parser!(u16).range(1..=i64::from(MAX_SEARCH_LIMIT)))]
    pub(crate) limit: Option<u16>,
    #[arg(long, conflicts_with = "before", allow_hyphen_values = true)]
    pub(crate) after: Option<String>,
    #[arg(long, allow_hyphen_values = true)]
    pub(crate) before: Option<String>,
    #[command(flatten)]
    pub(crate) output: ReadOutput,
}

/// One dated Costs report with a single breakdown.
#[cfg(feature = "cloud")]
#[derive(Debug, Args)]
pub struct CostsArgs {
    /// Cloud workspace UUID from antiburn workspaces.
    #[arg(long, value_name = "UUID", value_parser = parse_workspace)]
    pub(crate) workspace: uuid::Uuid,
    /// First included date in the account time zone.
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_date)]
    pub(crate) from: Option<String>,
    /// First excluded date in the account time zone.
    #[arg(long, value_name = "YYYY-MM-DD", value_parser = parse_date)]
    pub(crate) until: Option<String>,
    /// Return one breakdown of the selected start dates.
    #[arg(long, default_value = "day", value_parser = ["day", "week", "month", "author", "agent", "repo"])]
    pub(crate) group_by: String,
    /// Keep sessions produced by this agent.
    #[arg(long, value_parser = parse_selector)]
    pub(crate) agent: Option<String>,
    /// Keep sessions recorded by this account UUID.
    #[arg(long, value_name = "ACCOUNT_ID", value_parser = parse_account_id)]
    pub(crate) author_id: Option<String>,
    /// Keep sessions linked to a visible repository ID or owner/name.
    #[arg(long, value_parser = parse_selector)]
    pub(crate) repo: Option<String>,
    #[command(flatten)]
    pub(crate) output: ReadOutput,
}

#[cfg(feature = "cloud")]
fn parse_date(value: &str) -> Result<String, String> {
    let invalid = "date must be a calendar date in YYYY-MM-DD format";
    if value.len() != 10
        || !value.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 4 | 7) {
                byte == b'-'
            } else {
                byte.is_ascii_digit()
            }
        })
    {
        return Err(invalid.into());
    }
    let year = value[..4].parse().map_err(|_| invalid)?;
    let month: u8 = value[5..7].parse().map_err(|_| invalid)?;
    let month = time::Month::try_from(month).map_err(|_| invalid)?;
    let day = value[8..].parse().map_err(|_| invalid)?;
    if year == 0 || time::Date::from_calendar_date(year, month, day).is_err() {
        return Err(invalid.into());
    }
    Ok(value.to_owned())
}

fn parse_search_query(value: &str) -> Result<String, String> {
    if value.chars().any(char::is_control) {
        return Err("search query cannot contain control characters".into());
    }
    let query = value.trim();
    let limit = if cfg!(feature = "cloud") { 1024 } else { 512 };
    if query.is_empty() || query.len() > limit {
        return Err(format!(
            "search query must contain 1 to {limit} bytes after trimming"
        ));
    }
    Ok(query.to_owned())
}

#[cfg(feature = "cloud")]
fn parse_workspace(value: &str) -> Result<uuid::Uuid, String> {
    let id =
        uuid::Uuid::parse_str(value.trim()).map_err(|_| "workspace must be a UUID".to_owned())?;
    if id.is_nil() {
        return Err("workspace must not be a nil UUID".into());
    }
    Ok(id)
}

#[cfg(feature = "cloud")]
fn parse_account_id(value: &str) -> Result<String, String> {
    let id =
        uuid::Uuid::parse_str(value.trim()).map_err(|_| "author id must be a UUID".to_owned())?;
    if id.is_nil() {
        return Err("author id must not be a nil UUID".into());
    }
    Ok(id.to_string())
}

#[cfg(feature = "cloud")]
fn parse_author_name(value: &str) -> Result<String, String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) || value.len() > 256 {
        return Err("author name must contain 1 to 256 bytes without control characters".into());
    }
    Ok(value.to_owned())
}

#[cfg(feature = "cloud")]
fn parse_author_email(value: &str) -> Result<String, String> {
    if value.trim().is_empty() || value.chars().any(char::is_control) || value.len() > 320 {
        return Err("author email must contain 1 to 320 bytes without control characters".into());
    }
    Ok(value.to_owned())
}

#[cfg(feature = "cloud")]
fn parse_selector(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 512 || value.chars().any(char::is_control) {
        return Err("selector must contain 1 to 512 bytes without control characters".into());
    }
    Ok(value.to_owned())
}

#[cfg(feature = "cloud")]
fn parse_rfc3339(value: &str) -> Result<String, String> {
    time::OffsetDateTime::parse(value, &time::format_description::well_known::Rfc3339)
        .map_err(|_| "time must be an RFC 3339 timestamp".to_owned())?;
    Ok(value.to_owned())
}

#[cfg(feature = "cloud")]
fn parse_after(value: &str) -> Result<String, String> {
    validate_search_cursor(value)?;
    Ok(value.to_owned())
}

#[cfg(feature = "cloud")]
fn parse_evidence_id(value: &str) -> Result<String, String> {
    if value.is_empty() || value.len() > 1024 || value.chars().any(char::is_control) {
        return Err("evidence ID must contain 1 to 1024 bytes without control characters".into());
    }
    Ok(value.to_owned())
}

#[cfg(feature = "cloud")]
fn parse_evidence_cursor(value: &str) -> Result<String, String> {
    validate_evidence_cursor(value)?;
    Ok(value.to_owned())
}

#[cfg(feature = "cloud")]
pub(crate) fn validate_evidence_cursor(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 5500 || value.chars().any(char::is_control) {
        return Err("continuation must contain 1 to 5500 bytes without control characters".into());
    }
    Ok(())
}

#[cfg(feature = "cloud")]
pub(crate) fn validate_search_cursor(value: &str) -> Result<(), String> {
    if value.is_empty() || value.len() > 131072 || value.chars().any(char::is_control) {
        return Err("cursor must contain 1 to 131072 bytes without control characters".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_retired_get_cursor() {
        let error =
            Cli::try_parse_from(["antiburn", "get", "session", "--after", "cursor"]).unwrap_err();
        assert_eq!(error.kind(), clap::error::ErrorKind::UnknownArgument);
    }

    #[test]
    fn help_uses_the_public_name_for_platform_and_runtime_executable_names() {
        for executable in ["antiburn", "antiburn.exe", "antiburn-cli.exe"] {
            let error = Cli::try_parse_from([executable, "--help"])
                .expect_err("Help returns Clap's display result");
            assert_eq!(error.kind(), clap::error::ErrorKind::DisplayHelp);
            let help = error.to_string();
            assert!(help.contains("Usage: antiburn "), "{help}");
            assert!(!help.contains("Usage: antiburn.exe"), "{help}");
            assert!(!help.contains("Usage: antiburn-cli"), "{help}");
        }
    }
}
