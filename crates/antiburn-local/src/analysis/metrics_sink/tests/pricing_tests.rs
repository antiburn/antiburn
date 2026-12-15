use super::*;
use crate::analysis::{SourceAccounting, TokenClasses};
use serde_json::Value;

#[test]
fn an_undated_session_keeps_its_first_estimate_period_on_replay() {
    let mut acc = SessionMetricsAccumulator::new("synthetic", "undated");
    acc.first_estimate_ms = 1_803_887_999_999;
    let mut total = event(None, Role::Assistant, 1_000_000, 1_000_000);
    total.cumulative_delta = true;
    total.model = Some("gpt-6.2-sol-ultrafast".into());
    acc.observe_event(total);
    let mut restored = SessionMetricsAccumulator::restore(acc.snapshot());
    restored.finish(SessionSummary::default());
    let result = restored.metrics();
    assert_eq!(result.cost.unwrap().total_usd, 36.0);
    assert!(
        result
            .pricing_breakdown
            .contains_key("gpt-6.2-sol-ultrafast@promo")
    );
}

#[test]
fn measured_steps_leave_unlinked_generation_at_the_base_rate() {
    let mut measured = event(None, Role::Assistant, 12, 3);
    measured.model = Some("gpt-6.2-sol".into());
    measured.speed = Some("fast".into());
    measured.usage.cache_read_tokens = 4;
    let result = finished(
        vec![measured],
        SessionSummary {
            model: Some("gpt-6.2-sol".into()),
            accounting: Some(SourceAccounting {
                aggregate_tokens: Some(TokenClasses {
                    input_tokens: 19,
                    visible_output_tokens: 4,
                    cache_read_tokens: 4,
                    ..Default::default()
                }),
                retained_tokens: Some(TokenClasses {
                    input_tokens: 12,
                    visible_output_tokens: 3,
                    cache_read_tokens: 4,
                    ..Default::default()
                }),
                ..Default::default()
            }),
            ..Default::default()
        },
    )
    .metrics();
    let remainder = &result.pricing_breakdown["gpt-6.2-sol"];
    assert_eq!((remainder.input_tokens, remainder.output_tokens), (7, 1));
    assert_eq!(result.model_breakdown["gpt-6.2-sol"].input_tokens, 12);
}

#[test]
fn later_model_switches_retain_character_weights_and_per_turn_rounding() {
    let mut acc = SessionMetricsAccumulator::new("synthetic", "long");
    for i in 0..1024 {
        let mut request = event(None, Role::Assistant, 0, 0);
        request.model = Some(
            if i < 512 {
                "gpt-6.2-sol"
            } else {
                "gpt-6.2-astra"
            }
            .into(),
        );
        request.missing_usage = [true; 4];
        acc.observe_event(request);
        acc.gaps.content(if i < 512 { 1 } else { 5 });
    }
    acc.finish(SessionSummary::default());
    let metrics = acc.metrics();
    assert_eq!(metrics.pricing_breakdown["gpt-6.2-sol"].output_tokens, 512);
    assert_eq!(
        metrics.pricing_breakdown["gpt-6.2-astra"].output_tokens,
        1024
    );
    acc.finish(SessionSummary {
        accounting: Some(SourceAccounting {
            aggregate_tokens: Some(TokenClasses {
                input_tokens: 3072,
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    });
    let metrics = acc.metrics();
    assert_eq!(metrics.pricing_breakdown["gpt-6.2-sol"].input_tokens, 512);
    assert_eq!(
        metrics.pricing_breakdown["gpt-6.2-astra"].input_tokens,
        2560
    );
    acc.finish(SessionSummary {
        accounting: Some(SourceAccounting {
            aggregate_tokens: Some(TokenClasses {
                input_tokens: 513,
                ..Default::default()
            }),
            ..Default::default()
        }),
        ..Default::default()
    });
    let metrics = acc.metrics();
    assert_eq!(metrics.pricing_breakdown["gpt-6.2-sol"].input_tokens, 512);
    assert_eq!(metrics.pricing_breakdown["gpt-6.2-astra"].input_tokens, 1);
}

#[test]
fn public_rate_cases() {
    let vectors: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/pricing/rates.json"
    ))
    .unwrap();
    for case in vectors["cases"].as_array().unwrap() {
        let mut request = event(
            case["turnMs"].as_i64(),
            Role::Assistant,
            case["input"].as_u64().unwrap(),
            case["output"].as_u64().unwrap(),
        );
        request.model = Some(case["model"].as_str().unwrap().into());
        request.speed = case["served"]
            .as_str()
            .or(case["requested"].as_str())
            .map(str::to_owned);
        request.usage_ts_ms = case["requestMs"].as_i64();
        let summary = SessionSummary {
            started_at_ms: case["sessionMs"].as_i64(),
            ..Default::default()
        };
        let metrics = finished(
            vec![request; case["requests"].as_u64().unwrap() as usize],
            summary,
        )
        .metrics();
        let cost = metrics.cost.unwrap().total_usd;
        assert!(
            (cost - case["usd"].as_f64().unwrap()).abs() < 1e-12,
            "{case}: {cost}"
        );
    }
}

#[test]
fn mixed_models_split_only_missing_categories() {
    let case: Value = serde_json::from_str(include_str!(
        "../../../../../../fixtures/pricing/mixed-model.json"
    ))
    .unwrap();
    let mut metrics = SessionMetricsAccumulator::new("synthetic", "synthetic");
    let mut retained = TokenClasses::default();
    for turn in case["turns"].as_array().unwrap() {
        let mut request = event(
            None,
            Role::Assistant,
            turn["input"].as_u64().unwrap_or_default(),
            turn["output"].as_u64().unwrap_or_default(),
        );
        request.usage.cache_read_tokens = turn["cacheRead"].as_u64().unwrap_or_default();
        request.model = Some(turn["model"].as_str().unwrap().into());
        request.speed = turn["speed"].as_str().map(str::to_owned);
        request.missing_usage =
            ["input", "output", "cacheRead", "cacheWrite"].map(|key| turn[key].is_null());
        retained.input_tokens += request.usage.input_tokens;
        retained.visible_output_tokens += request.usage.output_tokens;
        retained.cache_read_tokens += request.usage.cache_read_tokens;
        metrics.observe_event(request);
        metrics.gaps.content(turn["characters"].as_u64().unwrap());
    }
    let total = &case["session"];
    metrics.finish(SessionSummary {
        accounting: Some(SourceAccounting {
            aggregate_tokens: Some(TokenClasses {
                input_tokens: total["input"].as_u64().unwrap(),
                visible_output_tokens: total["output"].as_u64().unwrap(),
                cache_read_tokens: total["cacheRead"].as_u64().unwrap(),
                ..Default::default()
            }),
            retained_tokens: Some(retained),
            ..Default::default()
        }),
        ..Default::default()
    });
    let result = metrics.metrics();
    assert_eq!(result.tokens_in, 100);
    for (i, key) in ["gpt-6.2-sol", "gpt-6.2-sol-fast", "gpt-6.2-astra"]
        .iter()
        .enumerate()
    {
        let actual = &result.pricing_breakdown[*key];
        let expected = &case["expected"][i];
        assert_eq!(actual.input_tokens, expected["input"].as_u64().unwrap());
        assert_eq!(actual.output_tokens, expected["output"].as_u64().unwrap());
        assert_eq!(
            actual.cache_read_tokens,
            expected["cacheRead"].as_u64().unwrap()
        );
    }
    assert!((result.cost.unwrap().total_usd - case["usd"].as_f64().unwrap()).abs() < 1e-12);
}
