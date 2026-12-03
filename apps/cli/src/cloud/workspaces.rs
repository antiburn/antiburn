//! List workspaces with the read credential from the Desktop broker.

use super::{CloudClient, bounded_body, send};
use crate::{cli::WorkspacesArgs, config::Config, terminal::safe_text};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use uuid::Uuid;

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
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    previous_cursor: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    total_count: Option<String>,
}

pub(crate) async fn list(args: WorkspacesArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect(config)
        .await?
        .ok_or("connect Antiburn Desktop to Cloud to use this command")?;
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
    let response = send(client.get(url)).await?;
    match response.status().as_u16() {
        200 => {}
        400 => return Err("invalid_query: Cloud rejected the workspace query".into()),
        401 => return Err("unauthenticated: not signed in to Cloud".into()),
        403 => return Err("forbidden: Cloud access denied".into()),
        404 => return Err("not_found: workspace list not found".into()),
        503 => return Err("service_unavailable: Cloud is unavailable; try again".into()),
        _ => return Err("Cloud request failed".into()),
    }
    let invalid = "Cloud returned an invalid workspace page";
    let bytes = bounded_body(response, 512 * 1024).await?;
    let list: WorkspaceList = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    if list.page.size != args.limit
        || list.items.len() > usize::from(args.limit)
        || list
            .page
            .total_count
            .as_ref()
            .is_some_and(|n| n.is_empty() || !n.bytes().all(|b| b.is_ascii_digit()))
    {
        return Err(invalid.into());
    }
    if args.json {
        return serde_json::to_string(&list)
            .map(|json| format!("{json}\n"))
            .map_err(|e| e.to_string());
    }
    let mut text = String::new();
    if list.items.is_empty() {
        let no_workspaces = args.after.is_none()
            && args.before.is_none()
            && list.page.next_cursor.is_none()
            && list.page.previous_cursor.is_none()
            && list
                .page
                .total_count
                .as_ref()
                .is_none_or(|count| count.bytes().all(|digit| digit == b'0'));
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
