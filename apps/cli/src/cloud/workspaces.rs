//! List workspaces with the read credential from the Desktop broker.

use super::{CloudClient, Endpoint, MAX_PAGE_BYTES, query::Page, read_body};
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
    display_name: String,
    kind: Kind,
}

#[derive(Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
enum Kind {
    Personal,
    Team,
}

pub(crate) async fn list(args: WorkspacesArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect(config)
        .await?
        .ok_or(super::SIGNED_OUT)?;
    let list = fetch(&client, &args).await?;
    render(list, args)
}

async fn fetch(client: &CloudClient, args: &WorkspacesArgs) -> Result<WorkspaceList, String> {
    let mut url = client.origin.clone();
    url.set_path("/v1/me/workspaces");
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("limit", &args.limit.to_string());
        for (field, value) in [
            ("after", args.after.as_deref()),
            ("before", args.before.as_deref()),
            ("sort", args.sort.as_deref()),
        ] {
            if let Some(value) = value {
                query.append_pair(field, value);
            }
        }
    }
    let bytes = read_body(client.get(url), MAX_PAGE_BYTES, Endpoint::Workspaces).await?;
    let list: WorkspaceList = serde_json::from_slice(&bytes).map_err(|_| INVALID_PAGE)?;
    if list.page.limit != args.limit || list.items.len() > usize::from(args.limit) {
        return Err(INVALID_PAGE.into());
    }
    Ok(list)
}

/// Confirm the broker's Personal workspace and collect only current read grants.
pub(super) async fn readable_ids(client: &CloudClient) -> Result<Vec<String>, String> {
    let mut args = WorkspacesArgs {
        limit: crate::config::MAX_SEARCH_LIMIT,
        after: None,
        before: None,
        sort: None,
        json: true,
    };
    let mut ids = std::collections::BTreeSet::new();
    for _ in 0..10 {
        let list = fetch(client, &args).await?;
        for item in list.items {
            if item.workspace_id.is_nil()
                || matches!(item.kind, Kind::Personal)
                    != (item.workspace_id == client.personal_workspace_id)
                || !ids.insert(item.workspace_id)
            {
                return Err(INVALID_PAGE.into());
            }
        }
        let Some(next) = list.page.next_cursor else {
            if !ids.contains(&client.personal_workspace_id) {
                return Err(super::ACCESS_DENIED.into());
            }
            return Ok(ids.into_iter().map(|id| id.to_string()).collect());
        };
        crate::cli::validate_search_cursor(&next).map_err(|_| INVALID_PAGE)?;
        args.after = Some(next);
    }
    Err("too many workspace pages to verify upload access".into())
}

fn render(list: WorkspaceList, args: WorkspacesArgs) -> Result<String, String> {
    if args.json {
        return crate::read_json::render(
            &serde_json::json!({"source":"cloud", "items":list.items, "page":list.page}),
        );
    }
    let mut text = String::new();
    if list.items.is_empty() {
        let no_workspaces = args.after.is_none()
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
            safe_text(&workspace.display_name),
            kind,
            workspace.workspace_id
        );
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
