//! List workspaces with the read credential from the Desktop broker.

use super::{CloudClient, Endpoint, MAX_PAGE_BYTES, read_body};
use crate::{cli::WorkspacesArgs, config::Config, terminal::safe_text};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use uuid::Uuid;

const INVALID_PAGE: &str = "Cloud returned an invalid workspace page";

#[derive(Deserialize, Serialize)]
struct WorkspaceList {
    items: Vec<Workspace>,
    page: Page,
}

#[derive(Deserialize, Serialize)]
struct Workspace {
    workspace_id: Uuid,
    display_label: String,
    kind: Kind,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Personal,
    Team,
}

#[derive(Deserialize, Serialize)]
struct Page {
    size: u16,
    #[serde(
        deserialize_with = "Deserialize::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    next_cursor: Option<String>,
    #[serde(
        deserialize_with = "Deserialize::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    previous_cursor: Option<String>,
    #[serde(
        deserialize_with = "Deserialize::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    total_count: Option<String>,
}

pub(crate) async fn list(args: WorkspacesArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect(config)
        .await?
        .ok_or(super::SIGNED_OUT)?;
    let mut url = client.origin.clone();
    url.set_path("/v1/me/workspaces");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("page[size]", &args.limit.to_string());
        for (field, value) in [
            ("page[after]", args.after.as_deref()),
            ("page[before]", args.before.as_deref()),
            ("sort", args.sort.as_deref()),
        ] {
            if let Some(value) = value {
                query.append_pair(field, value);
            }
        }
        if args.include_total {
            query.append_pair("include_total", "true");
        }
    }
    let bytes = read_body(client.get(url), MAX_PAGE_BYTES, Endpoint::Workspaces).await?;
    let list: WorkspaceList = serde_json::from_slice(&bytes).map_err(|_| INVALID_PAGE)?;
    let has_workspaces = list
        .page
        .total_count
        .as_deref()
        .map(nonzero_total)
        .transpose()?;
    if list.page.size != args.limit || list.items.len() > usize::from(args.limit) {
        return Err(INVALID_PAGE.into());
    }
    if args.json {
        return crate::read_json::render(&list);
    }
    let mut text = String::new();
    if list.items.is_empty() {
        let no_workspaces = !has_workspaces.unwrap_or(false)
            && args.after.is_none()
            && args.before.is_none()
            && list.page.next_cursor.is_none()
            && list.page.previous_cursor.is_none();
        text.push_str(if no_workspaces {
            "No readable workspaces.\n"
        } else {
            "No workspaces on this page.\n"
        });
    }
    for workspace in list.items {
        let kind = match workspace.kind {
            Kind::Personal => "personal",
            Kind::Team => "team",
        };
        let _ = writeln!(
            text,
            "Workspace: {}\n  Kind: {}\n  Workspace ID: {}",
            safe_text(&workspace.display_label),
            kind,
            workspace.workspace_id
        );
    }
    if let Some(count) = list.page.total_count {
        let _ = writeln!(text, "Total: {count}");
    }
    for (label, cursor) in [
        ("Next", list.page.next_cursor),
        ("Previous", list.page.previous_cursor),
    ] {
        if let Some(cursor) = cursor {
            let _ = writeln!(text, "{label} cursor: {}", safe_text(&cursor));
        }
    }
    Ok(text)
}

/// Validate the decimal string and distinguish zero from a positive total without an integer limit.
fn nonzero_total(count: &str) -> Result<bool, &'static str> {
    if count.is_empty() {
        return Err(INVALID_PAGE);
    }
    count.bytes().try_fold(false, |nonzero, digit| match digit {
        b'0' => Ok(nonzero),
        b'1'..=b'9' => Ok(true),
        _ => Err(INVALID_PAGE),
    })
}
