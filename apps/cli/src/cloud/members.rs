//! Browse or filter one workspace directory using a member-read child token.

use super::{CloudClient, SIGN_IN_GUIDANCE, bounded_body, device::ReadScope, send};
use crate::{cli::MembersArgs, config::Config, terminal::safe_text};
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
    #[serde(
        deserialize_with = "Deserialize::deserialize",
        skip_serializing_if = "Option::is_none"
    )]
    display_name: Option<String>,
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
    #[serde(skip_serializing, rename = "total_count")]
    _total_count: (),
}

pub(crate) async fn list(args: MembersArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect_for(config, ReadScope::Members)
        .await?
        .ok_or(super::SIGNED_OUT)?;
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
    let result = fetch(&client, args.workspace, query).await?;
    if args.json {
        #[derive(Serialize)]
        struct Directory {
            workspace_id: Uuid,
            #[serde(flatten)]
            members: MemberList,
        }
        return crate::read_json::render(&Directory {
            workspace_id: args.workspace,
            members: result,
        });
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

/// Resolve one exact selector. A prefix page alone cannot prove that a name is unique.
pub(super) async fn resolve_author(
    prior: &CloudClient,
    config: &Config,
    workspace: Uuid,
    name: Option<&str>,
    email: Option<&str>,
) -> Result<Uuid, String> {
    let client = CloudClient::connect_for(config, ReadScope::Members)
        .await?
        .ok_or(super::SIGNED_OUT)?;
    prior.verify_connection(&client)?;
    let exact_name = name.map(|name| name.trim().to_lowercase());
    let mut matched = None;
    let mut after = None;
    for _ in 0..10 {
        let result = fetch(
            &client,
            workspace,
            Query {
                name_prefix: name.map(|name| name.trim().to_owned()),
                email: email.map(str::to_owned),
                page: Some(PageRequest {
                    size: Some(100),
                    after,
                    before: None,
                }),
            },
        )
        .await?;
        for member in result.items {
            if exact_name.as_ref().is_some_and(|name| {
                member
                    .display_name
                    .as_deref()
                    .map(str::to_lowercase)
                    .as_ref()
                    != Some(name)
            }) {
                continue;
            }
            if matched.replace(member.user_id).is_some() {
                return Err(
                    "author_ambiguous: select an exact account ID or verified email".into(),
                );
            }
        }
        after = result.page.next_cursor;
        if after.is_none() {
            return matched.ok_or_else(|| "author_not_found: no active Team member matches".into());
        }
    }
    Err("author_lookup_limit: select an exact account ID or verified email".into())
}

async fn fetch(client: &CloudClient, workspace: Uuid, query: Query) -> Result<MemberList, String> {
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{workspace}/members/search"));
    let limit = query.page.as_ref().and_then(|page| page.size).unwrap_or(10);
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
        401 => return Err(format!("unauthenticated: {SIGN_IN_GUIDANCE}")),
        403 => return Err("forbidden: member directory access denied".into()),
        404 => return Err("not_found: member directory not found".into()),
        503 => return Err("service_unavailable: Cloud is unavailable; try again".into()),
        _ => return Err("Cloud request failed".into()),
    }
    let invalid = "Cloud returned an invalid member page";
    let bytes = bounded_body(response, 512 * 1024).await?;
    let result: MemberList = serde_json::from_slice(&bytes).map_err(|_| invalid)?;
    if result.page.size != limit
        || result.items.len() > usize::from(result.page.size)
        || result.items.iter().any(|member| member.user_id.is_nil())
    {
        return Err(invalid.into());
    }
    Ok(result)
}
