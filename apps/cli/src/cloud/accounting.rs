//! Preserve reported decimal strings and explicit unknowns. Request totals
//! can overlap session totals, so the client never adds them.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

use crate::document::read_nullable;

#[derive(Clone, Deserialize, Serialize)]
pub(super) struct Accounting {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    token_usage: Option<TokenUsage>,
    #[serde(
        default,
        deserialize_with = "read_nullable",
        skip_serializing_if = "Option::is_none"
    )]
    session_token_usage: Option<Option<TokenUsage>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    request_token_usage: Option<TokenUsage>,
    cost_estimate: Estimate,
    #[serde(skip_serializing_if = "Option::is_none")]
    pricing: Option<Pricing>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_usage: Option<ModelUsage>,
}

#[derive(Clone, Deserialize, Serialize)]
struct ModelUsage {
    coverage: String,
    items: Vec<Model>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    unattributed: Option<Measurements>,
    truncated: bool,
}

#[derive(Clone, Deserialize, Serialize)]
struct Model {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    provider: Option<String>,
    model: String,
    #[serde(flatten)]
    measurements: Measurements,
}

#[derive(Clone, Deserialize, Serialize)]
struct Measurements {
    #[serde(deserialize_with = "Deserialize::deserialize")]
    request_count: Option<String>,
    token_usage: TokenUsage,
    cost_estimate: Estimate,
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
    use crate::cloud::query::SessionMetadata;
    use serde_json::{Value, json};

    fn decode(summary: &Value) -> serde_json::Result<SessionMetadata> {
        serde_json::from_slice(&serde_json::to_vec(summary)?)
    }

    #[test]
    fn flattened_summary_distinguishes_missing_fields_from_null() {
        let summary = json!({
            "project_label":"Example",
            "token_usage":null,
            "cost_estimate":{"estimated_api_cost_usd":null,"coverage":"unknown",
                "rate_coverage":"unknown","cost_by_usage_source_usd":{}},
            "model_usage":{"coverage":"unknown","items":[],"unattributed":null,"truncated":false}
        });
        assert_eq!(
            serde_json::to_value(decode(&summary).unwrap()).unwrap(),
            summary
        );
        for (parent, field) in [
            ("", "token_usage"),
            ("", "cost_estimate"),
            ("/cost_estimate", "estimated_api_cost_usd"),
            ("/model_usage", "truncated"),
            ("/model_usage", "unattributed"),
        ] {
            let mut missing = summary.clone();
            missing
                .pointer_mut(parent)
                .unwrap()
                .as_object_mut()
                .unwrap()
                .remove(field);
            assert!(decode(&missing).is_err(), "missing {parent}/{field}");
        }
        for path in ["/cost_estimate", "/model_usage/truncated"] {
            let mut invalid = summary.clone();
            *invalid.pointer_mut(path).unwrap() = Value::Null;
            assert!(decode(&invalid).is_err(), "null {path}");
        }
    }

    #[test]
    fn flattened_summary_preserves_known_zeros_and_model_truncation() {
        let tokens = json!({"source":"requests","coverage":"complete","total_tokens":"0",
            "input_tokens":"0","output_tokens":"0","uncached_input_tokens":"0",
            "cache_read_tokens":"0","cache_write_tokens":"0","reasoning_tokens":"0"});
        let estimate = json!({"estimated_api_cost_usd":"0","coverage":"complete",
            "rate_coverage":"complete","cost_by_usage_source_usd":{"measured_requests":"0"}});
        let summary = json!({
            "token_usage":tokens,"cost_estimate":estimate,
            "model_usage":{"coverage":"partial","truncated":true,"items":[],
                "unattributed":{"request_count":"0","token_usage":tokens,"cost_estimate":estimate}}
        });
        assert_eq!(
            serde_json::to_value(decode(&summary).unwrap()).unwrap(),
            summary
        );
    }

    #[test]
    fn preserves_separate_usage_and_mixed_price_editions() {
        let summary = json!({
            "token_usage":null,
            "session_token_usage":{"coverage":"complete","total_tokens":"9007199254740993"},
            "request_token_usage":{"coverage":"partial","coverage_reasons":null,"total_tokens":"7"},
            "cost_estimate":{"estimated_api_cost_usd":"0.001000","coverage":"partial","rate_coverage":"complete",
                "cost_by_usage_source_usd":{"text_estimate":"0.001000","measured_requests":"0"}},
            "pricing":{"kind":"mixed","editions":[
                {"source":"example","version":"a","effective_on":"2026-01-01","calculation_id":"alpha"},
                {"source":"example","version":"b","effective_on":"2026-02-01","calculation_id":"beta"}
            ]},
            "model_usage":{"coverage":"unknown","items":[],"unattributed":null,"truncated":false}
        });
        assert_eq!(
            serde_json::to_value(decode(&summary).unwrap()).unwrap(),
            summary
        );
    }
}
