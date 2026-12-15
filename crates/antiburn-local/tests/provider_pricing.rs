use std::collections::HashMap;

use antiburn_local::pricing::{ModelPricing, ModelTokens, calculate_cost};

#[test]
fn provider_prices_take_priority_over_equivalent_model_prices() {
    let price = |input| ModelPricing {
        input_cost_per_token: input,
        output_cost_per_token: 0.0,
        cache_read_cost_per_token: 0.0,
        cache_write_cost_per_token: 0.0,
    };
    let rates = HashMap::from([
        ("vendor/gpt-5.6".into(), price(3e-6)),
        ("vendor/gpt-5.6@272000".into(), price(7e-6)),
        ("vendor/gpt-5.6-fast@272000".into(), price(9e-6)),
        ("openai/gpt-5.6-fast".into(), price(11e-6)),
    ]);
    let cost = |key: &str| {
        let tokens = ModelTokens {
            input_tokens: 1_000_000,
            ..Default::default()
        };
        calculate_cost(&HashMap::from([(key.into(), tokens)]), &rates)
            .cost
            .total_usd
    };
    assert_eq!(cost("vendor/gpt-5.6-fast"), 6.0);
    assert_eq!(cost("vendor/gpt-5.6-ultrafast@272000"), 42.0);
    assert_eq!(cost("vendor/gpt-5.6-fast@272000"), 9.0);
    assert_eq!(cost("other/gpt-5.6-fast"), 11.0);
}
