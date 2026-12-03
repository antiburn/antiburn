//! List workspaces with the read credential from the Desktop broker.

use super::{CloudClient, Endpoint, MAX_PAGE_BYTES, read_body};
use crate::{cli::WorkspacesArgs, config::Config, sessions::safe_text};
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
    let bytes = read_body(client.get(url), MAX_PAGE_BYTES, Endpoint::Workspaces).await?;
    let invalid = "Cloud returned an invalid workspace page";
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
    for workspace in list.items {
        let kind = match workspace.kind {
            Kind::Personal => "personal",
            Kind::Team => "team",
        };
        let _ = writeln!(
            text,
            "{} · {} · {}",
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
