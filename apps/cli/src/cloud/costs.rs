//! Read official API-equivalent costs without falling back to another credential or report.

use std::{collections::BTreeMap, fmt::Write};

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{cli::CostsArgs, config::Config, terminal::safe_text};

use super::accounting::{AggregateTokens, Counts, Coverage, Estimate, Pricing};
use super::{CloudClient, SIGN_IN_GUIDANCE, SIGNED_OUT, bounded_body, error_code, send};

/// Preserve exact reported USD and counts. Unknown amounts are null.
#[derive(Deserialize, Serialize)]
struct Report {
    #[serde(skip_serializing)]
    schema_version: u32,
    workspace_id: Uuid,
    group_by: String,
    period: ReportPeriod,
    pricing: Pricing,
    summary: Summary,
    excluded: Exclusions,
    items: Vec<Group>,
}

#[derive(Deserialize, Serialize)]
struct ReportPeriod {
    from: String,
    until: String,
    time_zone: String,
    date_basis: String,
    in_progress: bool,
}

#[derive(Deserialize, Serialize)]
struct Summary {
    matched_sessions: String,
    priced_sessions: String,
    sessions_missing_summary: String,
    cost_estimate: Estimate,
    token_usage: AggregateTokens,
    sessions_by_estimate_coverage: Coverage,
    sessions_by_rate_coverage: Coverage,
}

#[derive(Deserialize, Serialize)]
struct Exclusions {
    pending_or_unpublished_sessions: String,
    undated_sessions: String,
}

#[derive(Deserialize, Serialize)]
struct Group {
    #[serde(flatten)]
    identity: Identity,
    session_count: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_count: Option<String>,
    token_usage: GroupTokens,
    cost_estimate: Estimate,
}

#[derive(Deserialize, Serialize)]
struct GroupTokens {
    #[serde(flatten)]
    counts: Counts,
    #[serde(skip_serializing_if = "Option::is_none")]
    sessions_by_coverage: Option<Coverage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    tokens_by_source: Option<BTreeMap<String, String>>,
}

#[derive(Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
enum Identity {
    Day {
        period: Period,
    },
    Week {
        period: Period,
    },
    Month {
        period: Period,
    },
    Author {
        author: Author,
    },
    Agent {
        agent: Agent,
    },
    Repository {
        repository: Repository,
    },
    MultipleRepositories,
    NoVisibleRepository,
    Model {
        provider: Option<String>,
        model: String,
    },
    Unattributed,
}

#[derive(Deserialize, Serialize)]
struct Author {
    user_id: Uuid,
    display_name: Option<String>,
}
#[derive(Deserialize, Serialize)]
struct Agent {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    name: Option<String>,
}
#[derive(Deserialize, Serialize)]
struct Repository {
    repository_id: String,
    slug: String,
}
#[derive(Deserialize, Serialize)]
struct Period {
    from: String,
    until: String,
    clipped: bool,
    in_progress: bool,
}

impl Identity {
    fn group_by(&self) -> &'static str {
        match self {
            Self::Day { .. } => "day",
            Self::Week { .. } => "week",
            Self::Month { .. } => "month",
            Self::Author { .. } => "author",
            Self::Agent { .. } => "agent",
            Self::Repository { .. } | Self::MultipleRepositories | Self::NoVisibleRepository => {
                "repo"
            }
            Self::Model { .. } | Self::Unattributed => "model",
        }
    }
    fn label(&self) -> String {
        match self {
            Self::Day { period } | Self::Week { period } | Self::Month { period } => {
                period.from.clone()
            }
            Self::Author { author } => author
                .display_name
                .clone()
                .unwrap_or_else(|| author.user_id.to_string()),
            Self::Agent { agent } => agent.name.clone().unwrap_or_else(|| "Unknown agent".into()),
            Self::Repository { repository } => repository.slug.clone(),
            Self::MultipleRepositories => "Multiple repositories".into(),
            Self::NoVisibleRepository => "No visible repository".into(),
            Self::Model { provider, model } => provider
                .as_ref()
                .map_or_else(|| model.clone(), |p| format!("{p}/{model}")),
            Self::Unattributed => "Unattributed".into(),
        }
    }
}

/// A denial reports why the user must use list or search instead of official Costs.
pub(crate) async fn get(args: CostsArgs, config: &Config) -> Result<String, String> {
    let client = CloudClient::connect(config).await?.ok_or(SIGNED_OUT)?;
    let mut url = client.origin.clone();
    url.set_path(&format!("/v1/workspaces/{}/costs", args.workspace));
    {
        let mut query = url.query_pairs_mut();
        query.append_pair("group_by", &args.group_by);
        for (key, value) in [
            ("from", args.from.as_deref()),
            ("until", args.until.as_deref()),
            ("agent", args.agent.as_deref()),
            ("author_id", args.author_id.as_deref()),
            ("repository", args.repo.as_deref()),
        ] {
            if let Some(value) = value {
                query.append_pair(key, value);
            }
        }
    }
    let response = send(client.get(url)).await?;
    if response.status() != StatusCode::OK {
        return Err(cost_error(response).await);
    }
    let bytes = bounded_body(response, 256 * 1024).await?;
    let report: Report = serde_json::from_slice(&bytes)
        .map_err(|_| "costs_unavailable: Cloud did not return the official Costs report")?;
    if report.schema_version != super::READ_VERSION
        || report.workspace_id != args.workspace
        || report.group_by != args.group_by
        || report.items.len() > 366
        || report.period.date_basis != "session_started_at"
        || report
            .items
            .iter()
            .any(|item| item.identity.group_by() != args.group_by)
        || args
            .from
            .as_ref()
            .is_some_and(|from| from != &report.period.from)
        || args
            .until
            .as_ref()
            .is_some_and(|until| until != &report.period.until)
    {
        return Err("Cloud Costs report does not match the request".into());
    }
    if args.json {
        #[derive(Serialize)]
        struct Costs {
            source: &'static str,
            #[serde(flatten)]
            report: Report,
        }
        return crate::read_json::render(&Costs {
            source: "cloud",
            report,
        });
    }
    Ok(report.to_text())
}

async fn cost_error(response: reqwest::Response) -> String {
    let status = response.status();
    let code = error_code(response).await;
    match (status, code.as_deref()) {
        (StatusCode::FORBIDDEN, Some("costs_unavailable")) =>
            "costs_unavailable: you cannot read Costs for this workspace; use list or search with --summary for recorded usage".into(),
        (StatusCode::FORBIDDEN, _) => "forbidden: Cloud Costs access denied".into(),
        (StatusCode::UNAUTHORIZED, _) => format!("unauthenticated: {SIGN_IN_GUIDANCE}"),
        (StatusCode::NOT_FOUND, _) => "not_found: workspace or repository not available".into(),
        (StatusCode::BAD_REQUEST, Some("too_many_sessions")) =>
            "too_many_sessions: use a shorter date range or narrow the selectors".into(),
        (StatusCode::BAD_REQUEST, Some("too_many_buckets")) =>
            "too_many_buckets: narrow the selectors or choose another breakdown".into(),
        (StatusCode::BAD_REQUEST, _) => "invalid_query: Cloud rejected the Costs request".into(),
        (StatusCode::SERVICE_UNAVAILABLE, Some("catalog_unavailable")) =>
            "catalog_unavailable: Cloud could not confirm repository access; try again".into(),
        (StatusCode::SERVICE_UNAVAILABLE, _) => "service_unavailable: Cloud Costs are unavailable; try again".into(),
        _ => "Cloud Costs request failed".into(),
    }
}

impl Report {
    fn to_text(&self) -> String {
        let mut text = String::new();
        let _ = writeln!(
            text,
            "Known API-equivalent cost: {}",
            self.summary
                .cost_estimate
                .estimated_api_cost_usd
                .as_ref()
                .map_or_else(|| "unknown".into(), |usd| format!("{} USD", safe_text(usd))),
        );
        let _ = writeln!(
            text,
            "Start dates: {} through before {} ({}). Price benchmark: {}.",
            safe_text(&self.period.from),
            safe_text(&self.period.until),
            safe_text(&self.period.time_zone),
            safe_text(match &self.pricing {
                Pricing::Single(edition) => &edition.version,
                Pricing::Mixed { .. } => "mixed",
            })
        );
        write_coverage(&mut text, &self.summary);
        if self.period.in_progress {
            text.push_str("The report includes the current incomplete day.\n");
        }
        let _ = writeln!(
            text,
            "Excluded: {} pending or unpublished, {} with unknown start dates.",
            safe_text(&self.excluded.pending_or_unpublished_sessions),
            safe_text(&self.excluded.undated_sessions)
        );
        for item in &self.items {
            let amount = item
                .cost_estimate
                .estimated_api_cost_usd
                .as_ref()
                .map_or_else(|| "unknown".into(), |usd| format!("{} USD", safe_text(usd)));
            let _ = writeln!(
                text,
                "{}: {amount} ({} sessions)",
                safe_text(&item.identity.label()),
                safe_text(&item.session_count)
            );
        }
        text
    }
}

fn write_coverage(text: &mut String, coverage: &Summary) {
    let _ = writeln!(
        text,
        "  Priced: {} of {} sessions. Estimate coverage: {} complete, {} partial, {} unknown.",
        safe_text(&coverage.priced_sessions),
        safe_text(&coverage.matched_sessions),
        safe_text(&coverage.sessions_by_estimate_coverage.complete),
        safe_text(&coverage.sessions_by_estimate_coverage.partial),
        safe_text(&coverage.sessions_by_estimate_coverage.unknown),
    );
}

#[cfg(test)]
mod tests {
    use super::Group;
    use serde_json::json;

    #[test]
    fn preserves_group_coverage_and_unknown_agent() {
        let item = json!({
            "kind":"agent","agent":{"name":null},"session_count":"2",
            "token_usage":{"total_tokens":"7",
                "sessions_by_coverage":{"complete":"1","partial":"1","unknown":"0"},
                "tokens_by_source":{"session":"0","requests":"7"}},
            "cost_estimate":{"estimated_api_cost_usd":null,"coverage":"unknown",
                "cost_by_usage_source_usd":{}}
        });
        let group: Group = serde_json::from_value(item.clone()).unwrap();
        assert_eq!(group.identity.label(), "Unknown agent");
        assert_eq!(serde_json::to_value(group).unwrap(), item);
    }
}
