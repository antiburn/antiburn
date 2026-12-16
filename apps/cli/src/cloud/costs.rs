//! Read official API-equivalent costs without falling back to another credential or report.

use std::fmt::Write;

use reqwest::StatusCode;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::{cli::CostsArgs, config::Config, terminal::safe_text};

use super::{CloudClient, SIGN_IN_GUIDANCE, SIGNED_OUT, bounded_body, error_code, send};

/// Preserve exact reported USD and counts. Unknown amounts are null.
#[derive(Deserialize, Serialize)]
struct Report {
    schema_version: u32,
    workspace_id: Uuid,
    from: String,
    until: String,
    timezone: String,
    period_partial: bool,
    group_by: String,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    known_usd: Option<String>,
    coverage: Coverage,
    excluded: Exclusions,
    buckets: Vec<Bucket>,
    price: Price,
}

#[derive(Deserialize, Serialize)]
struct Coverage {
    matched_sessions: String,
    priced_sessions: String,
    estimate_complete: String,
    estimate_partial: String,
    estimate_unknown: String,
    summary_missing: String,
    usage_complete: String,
    usage_partial: String,
    usage_unknown: String,
    rates_complete: String,
    rates_partial: String,
    rates_unknown: String,
}

#[derive(Deserialize, Serialize)]
struct Exclusions {
    pending_or_unpublished: String,
    undated: String,
}

#[derive(Deserialize, Serialize)]
struct Bucket {
    #[serde(skip_serializing_if = "Option::is_none")]
    key: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    period: Option<Period>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    known_usd: Option<String>,
    coverage: Coverage,
}

#[derive(Deserialize, Serialize)]
struct Period {
    from: String,
    until: String,
    clipped: bool,
    in_progress: bool,
}

#[derive(Deserialize, Serialize)]
struct Price {
    version: String,
    source: String,
    effective_on: String,
    currency: String,
    calculation_id: String,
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
    if report.schema_version != 1
        || report.workspace_id != args.workspace
        || report.group_by != args.group_by
        || report.buckets.len() > 366
        || report.price.currency != "USD"
        || args.from.as_ref().is_some_and(|from| from != &report.from)
        || args
            .until
            .as_ref()
            .is_some_and(|until| until != &report.until)
    {
        return Err("Cloud Costs report does not match the request".into());
    }
    if args.json {
        #[derive(Serialize)]
        struct Costs {
            date_basis: &'static str,
            #[serde(flatten)]
            report: Report,
        }
        return crate::read_json::render(&Costs {
            date_basis: "session_start",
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
            self.known_usd
                .as_ref()
                .map_or_else(|| "unknown".into(), |usd| format!("{} USD", safe_text(usd))),
        );
        let _ = writeln!(
            text,
            "Start dates: {} through before {} ({}). Price benchmark: {}.",
            safe_text(&self.from),
            safe_text(&self.until),
            safe_text(&self.timezone),
            safe_text(&self.price.version)
        );
        write_coverage(&mut text, &self.coverage);
        if self.period_partial {
            text.push_str("The report includes the current incomplete day.\n");
        }
        let _ = writeln!(
            text,
            "Excluded: {} pending or unpublished, {} with unknown start dates.",
            safe_text(&self.excluded.pending_or_unpublished),
            safe_text(&self.excluded.undated)
        );
        for bucket in &self.buckets {
            let label = bucket
                .label
                .as_deref()
                .or(bucket.key.as_deref())
                .unwrap_or("Unknown");
            let _ = writeln!(
                text,
                "{}: {}",
                safe_text(label),
                bucket
                    .known_usd
                    .as_ref()
                    .map_or_else(|| "unknown".into(), |usd| format!("{} USD", safe_text(usd))),
            );
            write_coverage(&mut text, &bucket.coverage);
        }
        text
    }
}

fn write_coverage(text: &mut String, coverage: &Coverage) {
    let _ = writeln!(
        text,
        "  Priced: {} of {} sessions. Estimate coverage: {} complete, {} partial, {} unknown.",
        safe_text(&coverage.priced_sessions),
        safe_text(&coverage.matched_sessions),
        safe_text(&coverage.estimate_complete),
        safe_text(&coverage.estimate_partial),
        safe_text(&coverage.estimate_unknown),
    );
}
