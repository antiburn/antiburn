//! Preserve reported decimal strings and explicit unknowns. Request totals
//! can overlap session totals, so the client never adds them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::document::read_nullable;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Accounting {
    #[serde(skip_serializing_if = "Option::is_none")]
    token_usage: Option<TokenUsage>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    session_token_usage: Option<Option<TokenUsage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_token_usage: Option<TokenUsage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_estimate: Option<Estimate>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<Pricing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_usage: Option<ModelUsage>,
}

#[derive(Clone, Deserialize, Serialize)]
struct ModelUsage {
    coverage: String,
    items: Vec<Model>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    unattributed: Option<Option<Measurements>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    truncated: Option<bool>,
}

#[derive(Clone, Deserialize, Serialize)]
struct Model {
    provider: Option<String>,
    model: String,
    #[serde(flatten)]
    measurements: Measurements,
}

#[derive(Clone, Deserialize, Serialize)]
struct Measurements {
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    request_count: Option<Option<String>>,
    token_usage: TokenUsage,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_estimate: Option<Estimate>,
}

#[derive(Clone, Deserialize, Serialize)]
struct TokenUsage {
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    source: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    coverage: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    coverage_reasons: Option<Option<Vec<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_count: Option<String>,
    #[serde(flatten)]
    counts: Counts,
}

#[derive(Deserialize, Serialize)]
pub(super) struct AggregateTokens {
    #[serde(flatten)]
    pub counts: Counts,
    pub sessions_by_coverage: Coverage,
    tokens_by_source: BTreeMap<String, String>,
}

#[derive(Deserialize, Serialize)]
pub(super) struct Coverage {
    pub complete: String,
    pub partial: String,
    pub unknown: String,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Counts {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    total_tokens: Option<String>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    input_tokens: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub output_tokens: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub uncached_input_tokens: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_read_tokens: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    pub cache_write_tokens: Option<Option<String>>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    reasoning_tokens: Option<Option<String>>,
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Estimate {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pub estimated_api_cost_usd: Option<String>,
    coverage: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    rate_coverage: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    cost_by_usage_source_usd: Option<BTreeMap<String, String>>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub(super) enum Pricing {
    Single(Edition),
    Mixed { editions: Vec<Edition> },
}

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Edition {
    source: String,
    pub version: String,
    effective_on: String,
    calculation_id: String,
}

#[cfg(test)]
mod tests {
    use super::Accounting;
    use serde_json::json;

    #[test]
    fn preserves_separate_usage_and_mixed_price_editions() {
        let summary = json!({
            "session_token_usage":{"coverage":"complete","total_tokens":"9007199254740993"},
            "request_token_usage":{"coverage":"partial","coverage_reasons":null,"total_tokens":"7"},
            "cost_estimate":{"estimated_api_cost_usd":"0.001000","coverage":"partial",
                "cost_by_usage_source_usd":{"text_estimate":"0.001000","measured_requests":"0"}},
            "pricing":{"kind":"mixed","editions":[
                {"source":"example","version":"a","effective_on":"2026-01-01","calculation_id":"alpha"},
                {"source":"example","version":"b","effective_on":"2026-02-01","calculation_id":"beta"}
            ]},
            "model_usage":{"coverage":"unknown","items":[],"unattributed":null,"truncated":false}
        });
        let accounting: Accounting = serde_json::from_value(summary.clone()).unwrap();
        assert_eq!(serde_json::to_value(accounting).unwrap(), summary);
    }
}
