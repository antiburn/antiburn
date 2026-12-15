//! Per-model cost calculation.

use std::collections::HashMap;

use crate::pricing::model::{Cost, ModelPricing, ModelTokens};
use crate::pricing::rates::resolve;

/// The calculated cost and model IDs that have no price.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct CostResult {
    pub cost: Cost,
    pub unpriced_models: Vec<String>,
}

/// Calculate cache-write cost, including the one-hour write premium.
pub fn calculate_cache_write_cost(tokens: &ModelTokens, pricing: &ModelPricing) -> f64 {
    let one_hour_tokens = tokens
        .cache_creation_1h_tokens
        .min(tokens.cache_creation_tokens);
    let default_tokens = tokens.cache_creation_tokens - one_hour_tokens;

    charge(default_tokens, pricing.cache_write_cost_per_token)
        + charge(one_hour_tokens, pricing.input_cost_per_token * 2.0)
}

fn charge(count: u64, usd_per_token: f64) -> f64 {
    let pico = (usd_per_token * 1e12).round() as u64;
    (u128::from(count) * u128::from(pico)) as f64 / 1e12
}

/// Calculate the total estimated cost from a per-model token breakdown.
pub fn calculate_cost(
    breakdown: &HashMap<String, ModelTokens>,
    pricing_map: &HashMap<String, ModelPricing>,
) -> CostResult {
    price_models(breakdown, pricing_map, false)
}

/// Outlier checks need exact model matches. Only a session estimate can
/// substitute a comparison rate for an unknown model.
pub(crate) fn price_models(
    breakdown: &HashMap<String, ModelTokens>,
    pricing_map: &HashMap<String, ModelPricing>,
    estimate: bool,
) -> CostResult {
    let mut cost = Cost::default();
    let mut unpriced_models = Vec::new();
    let mut model_ids: Vec<&String> = breakdown.keys().collect();
    model_ids.sort_unstable();

    for model_id in model_ids {
        let tokens = &breakdown[model_id];
        let Some(pricing) = resolve(model_id, pricing_map, estimate) else {
            unpriced_models.push(model_id.clone());
            continue;
        };

        let input = charge(tokens.input_tokens, pricing.input_cost_per_token);
        let output = charge(tokens.output_tokens, pricing.output_cost_per_token);
        let cache_read = charge(tokens.cache_read_tokens, pricing.cache_read_cost_per_token);
        let cache_write = calculate_cache_write_cost(tokens, &pricing);

        cost.input_usd += input;
        cost.output_usd += output;
        cost.cache_read_usd += cache_read;
        cost.cache_write_usd += cache_write;
        cost.total_usd += input + output + cache_read + cache_write;
    }

    CostResult {
        cost,
        unpriced_models,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pricing() -> HashMap<String, ModelPricing> {
        HashMap::from([(
            "sample-model".to_string(),
            ModelPricing {
                input_cost_per_token: 0.1,
                output_cost_per_token: 0.2,
                cache_read_cost_per_token: 0.03,
                cache_write_cost_per_token: 0.04,
            },
        )])
    }

    #[test]
    fn calculates_all_token_categories() {
        let tokens = ModelTokens {
            input_tokens: 2,
            output_tokens: 3,
            cache_read_tokens: 4,
            cache_creation_tokens: 5,
            cache_creation_1h_tokens: 0,
        };
        let result = calculate_cost(
            &HashMap::from([("sample-model".to_string(), tokens)]),
            &pricing(),
        );
        assert!((result.cost.total_usd - 1.12).abs() < 1e-12);
        assert!(result.unpriced_models.is_empty());
    }

    #[test]
    fn one_hour_writes_cost_twice_the_input_rate() {
        let tokens = ModelTokens {
            cache_creation_tokens: 5,
            cache_creation_1h_tokens: 2,
            ..Default::default()
        };
        let cost = calculate_cache_write_cost(&tokens, &pricing()["sample-model"]);
        assert!((cost - 0.52).abs() < 1e-12);
    }

    #[test]
    fn reports_unpriced_models_in_stable_order() {
        let breakdown = HashMap::from([
            ("z-model".to_string(), ModelTokens::default()),
            ("a-model".to_string(), ModelTokens::default()),
        ]);
        let result = calculate_cost(&breakdown, &HashMap::new());
        assert_eq!(result.unpriced_models, ["a-model", "z-model"]);
        assert_eq!(result.cost, Cost::default());
    }
}
