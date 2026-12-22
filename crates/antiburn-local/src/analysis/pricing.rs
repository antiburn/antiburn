//! On-device session estimates use bundled rates and optional runtime prices.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::analysis::engine::SessionCost;
use crate::pricing::{ModelPricing, ModelTokens};

use crate::pricing::rates::{RequestRate, resolve};

/// Use a recognized response mode before a request setting or model variant.
pub(crate) fn message_speed(value: &serde_json::Value, provider: Option<&str>) -> Option<String> {
    [
        "/usage/speed",
        "/response/service_tier",
        "/response/serviceTier",
        "/providerMetadata/openai/serviceTier",
        "/service_tier",
        "/serviceTier",
        "/speed",
        "/model/variant",
        "/variant",
    ]
    .iter()
    .find_map(|path| crate::pricing::rates::mode(provider, value.pointer(path)?.as_str()?))
    .map(str::to_owned)
}

static PRICING_GENERATION: AtomicU64 = AtomicU64::new(1 << 32);

struct Snapshot {
    models: HashMap<String, ModelPricing>,
    bands: HashMap<String, Vec<u64>>,
}

impl Snapshot {
    fn new(models: HashMap<String, ModelPricing>) -> Self {
        let mut bands = HashMap::<String, Vec<u64>>::new();
        for key in models.keys() {
            if let Some((model, limit)) = key.rsplit_once('@')
                && let Ok(limit) = limit.parse::<u64>()
            {
                bands.entry(model.to_string()).or_default().push(limit);
            }
        }
        Self { models, bands }
    }
}

fn pricing_table() -> &'static std::sync::RwLock<Snapshot> {
    static TABLE: std::sync::OnceLock<std::sync::RwLock<Snapshot>> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| std::sync::RwLock::new(Snapshot::new(initial_pricing())))
}

#[cfg(not(any(test, feature = "test-instrumentation")))]
fn initial_pricing() -> HashMap<String, ModelPricing> {
    HashMap::new()
}

// These fixtures keep cost tests deterministic. Production builds start empty.
#[cfg(any(test, feature = "test-instrumentation"))]
fn initial_pricing() -> HashMap<String, ModelPricing> {
    fn price(input: f64, output: f64, cache_read: f64, cache_write: f64) -> ModelPricing {
        ModelPricing {
            input_cost_per_token: input,
            output_cost_per_token: output,
            cache_read_cost_per_token: cache_read,
            cache_write_cost_per_token: cache_write,
        }
    }

    let opus = price(5e-6, 25e-6, 0.5e-6, 10e-6);
    HashMap::from([
        ("claude-opus-4-6".to_string(), opus.clone()),
        ("claude-opus-4-7".to_string(), opus.clone()),
        ("claude-opus-4-8".to_string(), opus),
        (
            "claude-opus-5".to_string(),
            price(4e-6, 20e-6, 0.4e-6, 8e-6),
        ),
        (
            "claude-sonnet-4-5".to_string(),
            price(3e-6, 15e-6, 0.3e-6, 6e-6),
        ),
        (
            "claude-sonnet-4-6".to_string(),
            price(3e-6, 15e-6, 0.3e-6, 6e-6),
        ),
        (
            "claude-sonnet-5".to_string(),
            price(3e-6, 15e-6, 0.3e-6, 6e-6),
        ),
        (
            "claude-3-5-haiku".to_string(),
            price(0.8e-6, 4e-6, 0.08e-6, 1.6e-6),
        ),
        (
            "claude-haiku-4-5".to_string(),
            price(1e-6, 5e-6, 0.1e-6, 2e-6),
        ),
        (
            "claude-fable-5".to_string(),
            price(10e-6, 50e-6, 1e-6, 20e-6),
        ),
        ("gpt-5.4".to_string(), price(2.5e-6, 15e-6, 0.25e-6, 0.0)),
        ("gpt-5.6".to_string(), price(5e-6, 30e-6, 0.5e-6, 6.25e-6)),
        (
            "gpt-5.6-sol".to_string(),
            price(5e-6, 30e-6, 0.5e-6, 6.25e-6),
        ),
        (
            "gpt-5.6-sol-fast".to_string(),
            price(7.5e-6, 45e-6, 0.75e-6, 9.375e-6),
        ),
        (
            "gpt-5.6-luna".to_string(),
            price(1e-6, 6e-6, 0.1e-6, 1.25e-6),
        ),
        (
            "gpt-6-astra".to_string(),
            price(10e-6, 50e-6, 1e-6, 12.5e-6),
        ),
        (
            "gpt-6-astra-fast".to_string(),
            price(20e-6, 100e-6, 2e-6, 25e-6),
        ),
        (
            "gemini-3.8-pro".to_string(),
            price(2e-6, 12e-6, 0.2e-6, 2e-6),
        ),
        (
            "gemini-3.8-flash".to_string(),
            price(0.5e-6, 3e-6, 0.05e-6, 0.5e-6),
        ),
    ])
}

fn normalized_pricing(runtime: HashMap<String, ModelPricing>) -> HashMap<String, ModelPricing> {
    // A feed can list only dated editions. Use the newest one for bare
    // requests only when the provider has no explicit undated price.
    let mut entries: Vec<_> = runtime
        .into_iter()
        .map(|(model, price)| {
            let key = strip_window_tag(&model).trim().to_lowercase();
            ((key, model), price)
        })
        .collect();
    entries.sort_unstable_by(|a, b| b.0.cmp(&a.0));
    let mut models = HashMap::with_capacity(entries.len());
    for ((key, _), price) in entries {
        let base = crate::pricing::normalize_model_key(&key);
        if base != key {
            models
                .entry(base.to_owned())
                .or_insert_with(|| price.clone());
        }
        models.insert(key, price);
    }
    models
}

/// Replace the active runtime snapshot. Returns whether the table changed.
pub fn install_runtime_pricing(runtime: HashMap<String, ModelPricing>) -> bool {
    let runtime = normalized_pricing(runtime);
    let models = runtime.len();
    let mut table = pricing_table()
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    if table.models == runtime {
        return false;
    }
    *table = Snapshot::new(runtime);
    let generation = PRICING_GENERATION.fetch_add(1, Ordering::Relaxed) + 1;
    ::tracing::info!(event = "runtime_pricing_installed", generation, models);
    true
}

/// Return the process-local generation of the active pricing snapshot.
pub fn pricing_generation() -> u64 {
    PRICING_GENERATION.load(Ordering::Relaxed)
}

/// Strip a trailing context-window tag from a transcript model ID.
pub fn strip_window_tag(model: &str) -> &str {
    match model.find('[') {
        Some(index) => model[..index].trim_end(),
        None => model,
    }
}

/// Look up one model in the active pricing snapshot.
pub fn lookup_pricing(model: &str) -> Option<ModelPricing> {
    let table = pricing_table()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    resolve(strip_window_tag(model), &table.models, false)
}

pub(crate) fn now_ms() -> i64 {
    (time::OffsetDateTime::now_utc().unix_timestamp_nanos() / 1_000_000) as i64
}

pub(crate) fn request_rate(
    model: &str,
    speed: Option<&str>,
    context: u64,
    timestamp: Option<i64>,
) -> RequestRate {
    let table = pricing_table()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    RequestRate::new(
        strip_window_tag(model),
        speed,
        context,
        timestamp,
        &table.bands,
        &table.models,
    )
}

impl RequestRate {
    /// Keep a listed edition distinct when aggregating requests by price.
    pub(crate) fn key(self, model: &str, fallback_ms: i64) -> String {
        let model = model.trim();
        let base = crate::pricing::normalize_model_key(model);
        let model = if base != model
            && !pricing_table()
                .read()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .models
                .contains_key(&model.to_lowercase())
        {
            base
        } else {
            model
        };
        self.tier_key(model, fallback_ms)
    }
}

/// Return the catalog key for one model turn and its observed speed.
pub fn turn_pricing_key(model: &str, speed: Option<&str>) -> String {
    let model = strip_window_tag(model).trim();
    request_rate(model, speed, 0, None).key(model, now_ms())
}

/// Look up the exact catalog tier observed for one model turn.
pub fn lookup_turn_pricing(model: &str, speed: Option<&str>) -> Option<ModelPricing> {
    lookup_pricing(&turn_pricing_key(model, speed))
}

/// Read both listed prices from one snapshot for a savings comparison.
pub(crate) fn comparison_rates(
    actual: &str,
    replacement: &str,
) -> Option<(ModelPricing, ModelPricing)> {
    let table = pricing_table()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let rate = |key| crate::pricing::rates::listed_rate(key, &table.models);
    rate(actual).zip(rate(replacement))
}

/// Estimate a complete breakdown. An empty model ID uses the comparison rate
/// without assigning the measured tokens to a named model.
pub fn price_breakdown(breakdown: &HashMap<String, ModelTokens>) -> Option<SessionCost> {
    if breakdown.is_empty() {
        return None;
    }
    let table = pricing_table()
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let result = crate::pricing::calc::price_models(breakdown, &table.models, true);
    if !result.unpriced_models.is_empty() {
        for model in &result.unpriced_models {
            ::tracing::trace!(event = "model_unpriced", model);
        }
        return None;
    }
    let cost = result.cost;
    Some(SessionCost {
        total_usd: cost.total_usd,
        input_usd: cost.input_usd,
        output_usd: cost.output_usd,
        cache_read_usd: cost.cache_read_usd,
        cache_write_usd: cost.cache_write_usd,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_and_date_suffixes_resolve() {
        let base = lookup_pricing("claude-opus-4-7").unwrap();
        assert_eq!(lookup_pricing("claude-opus-4-7[1m]"), Some(base.clone()));
        assert_eq!(lookup_pricing("claude-opus-4-7-20260301"), Some(base));
    }

    #[test]
    fn unknown_models_use_the_comparison_rate() {
        let unknown = HashMap::from([(
            "unknown-model".to_string(),
            ModelTokens {
                output_tokens: 1,
                ..Default::default()
            },
        )]);
        assert_eq!(price_breakdown(&unknown).unwrap().total_usd, 10e-6);
        assert!(price_breakdown(&HashMap::new()).is_none());
    }

    #[test]
    fn missing_model_keeps_the_session_estimate_and_stays_unpriced_in_measured_usage() {
        let tokens = ModelTokens {
            input_tokens: 1_000_000,
            ..Default::default()
        };
        let breakdown = HashMap::from([
            (String::new(), tokens.clone()),
            ("gpt-4.1-fast".into(), tokens.clone()),
            ("vendor/claude-opus-unknown".into(), tokens),
        ]);
        assert_eq!(
            price_breakdown(&breakdown).unwrap().total_usd,
            2.0 + 3.5 + 5.0
        );
        let measured = crate::pricing::calculate_cost(&breakdown, &HashMap::new());
        assert_eq!(measured.unpriced_models, ["", "vendor/claude-opus-unknown"]);
        assert_eq!(measured.cost.total_usd, 3.5);
    }

    #[test]
    fn priority_uses_listed_prices_instead_of_doubling_the_base() {
        for (model, input, output) in [
            ("openai/gpt-4.1", 3.5e-6, 14e-6),
            ("gpt-4.1-mini", 0.7e-6, 2.8e-6),
            ("gpt-4o", 4.25e-6, 17e-6),
            ("gpt-4o-2024-05-13", 8.75e-6, 26.25e-6),
            ("o3", 3.5e-6, 14e-6),
            ("o4-mini", 2e-6, 8e-6),
        ] {
            let rate = lookup_turn_pricing(model, Some("priority")).unwrap();
            assert_eq!(rate.input_cost_per_token, input, "{model}");
            assert_eq!(rate.output_cost_per_token, output, "{model}");
        }
    }

    #[test]
    fn family_estimates_keep_the_request_tier_and_context_band() {
        for (model, speed, context, expected) in [
            ("gpt-4-unknown", Some("priority"), 0, 3.5),
            ("gpt-5-unknown", None, 272_001, 5.0),
            ("gemini-unknown", None, 200_001, 2.5),
            ("claude-haiku-unknown", None, 0, 1.0),
            ("claude-unknown", None, 0, 3.0),
        ] {
            let key = request_rate(model, speed, context, None).key(model, 0);
            assert!(lookup_pricing(&key).is_none());
            let tokens = ModelTokens {
                input_tokens: 1_000_000,
                ..Default::default()
            };
            let cost = price_breakdown(&HashMap::from([(key, tokens)])).unwrap();
            assert_eq!(cost.total_usd, expected, "{model}");
        }
    }

    #[test]
    fn runtime_keys_are_normalized_before_installation() {
        let rate = ModelPricing {
            input_cost_per_token: 1.0,
            output_cost_per_token: 2.0,
            cache_read_cost_per_token: 3.0,
            cache_write_cost_per_token: 4.0,
        };
        let normalized = normalized_pricing(HashMap::from([(
            "SAMPLE-MODEL-20260301[1m]".to_string(),
            rate.clone(),
        )]));
        assert_eq!(normalized.get("sample-model"), Some(&rate));
    }

    #[test]
    fn astra_prices_keep_standard_and_fast_context_bands_separate() {
        let model = "gpt-6.3-astra";
        for (tier, context, input, output) in [
            ("default", 272_000, 8.0, 40.0),
            ("standard", 272_001, 16.0, 60.0),
            ("priority", 272_000, 16.0, 80.0),
            ("fast", 272_001, 32.0, 120.0),
        ] {
            let key = request_rate(model, Some(tier), context, None).key(model, 0);
            let price = lookup_pricing(&key).unwrap();
            assert!(
                (price.input_cost_per_token * 1e6 - input).abs() < 1e-9,
                "{key}"
            );
            assert!(
                (price.output_cost_per_token * 1e6 - output).abs() < 1e-9,
                "{key}"
            );
        }
    }

    #[test]
    fn fast_pricing_keys_preserve_namespaces_and_avoid_double_suffixes() {
        assert_eq!(
            turn_pricing_key("openai/gpt-6-astra-20260901[272k]", Some(" FAST ")),
            "openai/gpt-6-astra-fast"
        );
        assert_eq!(
            turn_pricing_key("openai.gpt-6-astra-fast[272k]", Some("fast")),
            "openai.gpt-6-astra-fast"
        );
        assert_eq!(
            turn_pricing_key("gpt-6-astra", Some("standard")),
            "gpt-6-astra"
        );
    }

    #[test]
    fn fast_pricing_uses_specific_or_default_premiums() {
        assert!(lookup_turn_pricing("gpt-6-astra", Some("fast")).is_some());
        assert!(lookup_turn_pricing("gpt-5.6", Some("fast")).is_some());
        assert!(lookup_turn_pricing("gpt-5.6-sol-fast", Some("fast")).is_some());
    }
}
