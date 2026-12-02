//! Browse or filter one workspace directory using a member-read child token.

use super::{CloudClient, bounded_body, device::ReadScope, send};
use crate::{cli::MembersArgs, config::Config, sessions::safe_text};
use serde::{Deserialize, Serialize};
use std::fmt::Write;
use uuid::Uuid;

#[derive(Serialize)]
struct Query {
    #[serde(skip_serializing_if = "Option::is_none")]
    name_prefix: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    email: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    page: Option<PageRequest>,
}

#[derive(Serialize)]
struct PageRequest {
    #[serde(skip_serializing_if = "Option::is_none")]
    size: Option<u16>,
    #[serde(skip_serializing_if = "Option::is_none")]
    after: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    before: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct MemberList {
    items: Vec<Member>,
    page: Page,
}

#[derive(Deserialize, Serialize)]
struct Member {
    user_id: Uuid,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    display_name: Option<String>,
}

#[derive(Deserialize, Serialize)]
struct Page {
    size: u16,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    next_cursor: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    previous_cursor: Option<String>,
    total_count: (),
}

pub(crate) async fn list(args: MembersArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect_for(config, ReadScope::Members)
        .await?
        .ok_or("Desktop member directory access is unavailable")?;
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{}/members/search", args.workspace));
    let page = (args.limit.is_some() || args.after.is_some() || args.before.is_some()).then_some(
        PageRequest {
            size: args.limit,
            after: args.after,
            before: args.before,
        },
    );
    let query = Query {
        name_prefix: args.name_prefix,
        email: args.email,
        page,
    };
    let body = serde_json::to_vec(&query).map_err(|_| "could not encode the member query")?;
    let response = send(
        client.authed(
            client
                .http
                .post(url)
                .header(reqwest::header::CONTENT_TYPE, "application/json")
                .body(body),
        ),
    )
    .await?;
    match response.status().as_u16() {
        200 => {}
        400 => return Err("invalid_query: Cloud rejected the member query".into()),
        401 => return Err("unauthenticated: not signed in to Cloud".into()),
        403 => return Err("forbidden: member directory access denied".into()),
        404 => return Err("not_found: member directory not found".into()),
        503 => return Err("service_unavailable: Cloud is unavailable; try again".into()),
        _ => return Err("Cloud request failed".into()),
    }
    let invalid = "Cloud returned an invalid member page";
    let bytes = bounded_body(response, 512 * 1024).await?;
    let result: MemberList = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    if result.page.size != args.limit.unwrap_or(10)
        || result.items.len() > usize::from(result.page.size)
    {
        return Err(invalid.into());
    }
    if args.json {
        return serde_json::to_string(&result)
            .map(|json| format!("{json}\n"))
            .map_err(|e| e.to_string());
    }
    let mut text = String::new();
    for member in result.items {
        let _ = writeln!(
            text,
            "{} · {}",
            member.user_id,
            safe_text(member.display_name.as_deref().unwrap_or("No display name"))
        );
    }
    for (label, cursor) in [
        ("Next", result.page.next_cursor),
        ("Previous", result.page.previous_cursor),
    ] {
        if let Some(cursor) = cursor {
            let _ = writeln!(text, "{label} cursor: {}", safe_text(&cursor));
        }
    }
    Ok(text)
}
