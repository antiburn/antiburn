use std::collections::HashMap;

use antiburn_local::analysis::{
    install_runtime_pricing, price_breakdown, pricing_generation, turn_pricing_key,
};
use antiburn_local::pricing::{ModelPricing, ModelTokens};

#[test]
fn runtime_snapshot_overrides_the_offline_benchmark() {
    let breakdown = HashMap::from([(
        "sample-model".to_string(),
        ModelTokens {
            input_tokens: 1,
            ..Default::default()
        },
    )]);
    assert_eq!(price_breakdown(&breakdown).unwrap().total_usd, 2e-6);
    let before = pricing_generation();
    let snapshot = HashMap::from([(
        "SAMPLE-MODEL-20260901".to_string(),
        ModelPricing {
            input_cost_per_token: 0.1,
            output_cost_per_token: 0.2,
            cache_read_cost_per_token: 0.03,
            cache_write_cost_per_token: 0.04,
        },
    )]);

    assert!(install_runtime_pricing(snapshot.clone()));
    assert_eq!(pricing_generation(), before + 1);
    assert_eq!(price_breakdown(&breakdown).unwrap().total_usd, 0.1);

    assert!(!install_runtime_pricing(snapshot));
    assert_eq!(pricing_generation(), before + 1);

    assert!(install_runtime_pricing(HashMap::new()));
    assert_eq!(price_breakdown(&breakdown).unwrap().total_usd, 2e-6);

    let free = ModelPricing {
        input_cost_per_token: 0.0,
        output_cost_per_token: 0.0,
        cache_read_cost_per_token: 0.0,
        cache_write_cost_per_token: 0.0,
    };
    let cached_offer = ModelPricing {
        input_cost_per_token: 6e-6,
        output_cost_per_token: 30e-6,
        ..free.clone()
    };
    let saved = |key: &str| {
        HashMap::from([(
            key.to_owned(),
            ModelTokens {
                input_tokens: 1_000_000,
                output_tokens: 1_000_000,
                ..Default::default()
            },
        )])
    };
    let during = saved("gpt-6.2-sol-ultrafast@promo");
    let after = saved("gpt-6.2-sol-ultrafast");
    for model in ["example-fast", "example-ultrafast", "vendor/example-fast"] {
        let key = turn_pricing_key(model, None);
        assert_eq!(price_breakdown(&saved(&key)).unwrap().total_usd, 12.0);
    }
    let explicit = turn_pricing_key("example", Some("fast"));
    assert_eq!(price_breakdown(&saved(&explicit)).unwrap().total_usd, 24.0);
    assert_eq!(price_breakdown(&during).unwrap().total_usd, 36.0);
    install_runtime_pricing(HashMap::from([
        ("gpt-6.2-sol-ultrafast".into(), cached_offer),
        ("synthetic-fast".into(), free),
    ]));
    assert_eq!(price_breakdown(&during).unwrap().total_usd, 36.0);
    assert_eq!(price_breakdown(&after).unwrap().total_usd, 72.0);
    assert_eq!(turn_pricing_key("synthetic-fast", None), "synthetic-fast");
    assert_eq!(
        price_breakdown(&saved("synthetic-fast")).unwrap().total_usd,
        0.0
    );

    let base = "kilo/qwen/qwen3.5-plus";
    let edition = "kilo/qwen/qwen3.5-plus-20260420";
    let input_price = |input_cost_per_token| ModelPricing {
        input_cost_per_token,
        output_cost_per_token: 0.0,
        cache_read_cost_per_token: 0.0,
        cache_write_cost_per_token: 0.0,
    };
    let mut rates = HashMap::from([
        (base.to_owned(), input_price(0.40e-6)),
        (edition.to_owned(), input_price(0.30e-6)),
        (format!("{base}-20260101"), input_price(0.20e-6)),
    ]);
    install_runtime_pricing(rates.clone());
    let estimate = |model: &str| {
        let key = turn_pricing_key(model, None);
        price_breakdown(&saved(&key)).unwrap().input_usd
    };
    assert_eq!(estimate(base), 0.40);
    assert_eq!(estimate(edition), 0.30);
    assert_eq!(estimate(&format!("{base}-20260501")), 0.40);
    rates.remove(base);
    install_runtime_pricing(rates);
    assert_eq!(estimate(base), 0.30);
    assert_eq!(estimate(&format!("{base}-20260101")), 0.20);
}
