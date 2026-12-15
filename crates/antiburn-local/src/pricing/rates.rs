//! Resolve request rates before combining token counts. Saved keys retain
//! the context threshold and promotion period, never the current wall clock.
use super::{ModelPricing, canonical_model_key};
use serde::{Deserialize, Serialize};
use std::{collections::HashMap, sync::LazyLock};

#[derive(Deserialize)]
struct Catalog {
    version: u32,
    rates: HashMap<String, [u64; 4]>,
    aliases: HashMap<String, String>,
    modes: HashMap<String, String>,
    benchmark: String,
    promotion: Promotion,
}

#[derive(Deserialize)]
struct Promotion {
    models: Vec<String>,
    start: i64,
    end: i64,
}

static CATALOG: LazyLock<Catalog> = LazyLock::new(|| {
    let data: Catalog = serde_json::from_str(include_str!("rates.json")).expect("bundled rates");
    assert_eq!(data.version, 1);
    data
});

pub(crate) fn mode(provider: Option<&str>, value: &str) -> Option<&'static str> {
    let value = value.trim().to_ascii_lowercase();
    CATALOG
        .modes
        .get(&value)
        .or_else(|| CATALOG.modes.get(&format!("{}/{}", provider?, value)))
        .map(String::as_str)
}

fn qualified(model: &str) -> String {
    let base = canonical_model_key(model);
    let id = CATALOG.aliases.get(&base).unwrap_or(&base);
    let provider = if id.starts_with("claude-") {
        "anthropic"
    } else if id.starts_with("gemini-") {
        "google"
    } else {
        "openai"
    };
    format!("{provider}/{id}")
}

/// Select a comparison model only for estimates. Keep the observed model ID
/// for measured usage and for any later lookup in a refreshed snapshot.
fn comparison_model(model: &str) -> &'static str {
    let id = canonical_model_key(model);
    if id.starts_with("claude-opus") {
        "anthropic/claude-opus-5"
    } else if id.starts_with("claude-haiku") {
        "anthropic/claude-haiku-4-5"
    } else if id.starts_with("claude-") {
        "anthropic/claude-sonnet-4-6"
    } else if id.starts_with("gpt-5") {
        "openai/gpt-5.4"
    } else if id.starts_with("gpt-4") {
        "openai/gpt-4.1"
    } else if id.starts_with("gemini-") {
        "google/gemini-2.5-pro"
    } else {
        &CATALOG.benchmark
    }
}

fn variant(model: &str) -> (&str, Option<&'static str>) {
    for speed in ["ultrafast", "fast"] {
        if let Some(base) = model
            .strip_suffix(speed)
            .and_then(|s| s.strip_suffix(['-', '_', ' ']))
            && CATALOG.rates.contains_key(&qualified(base))
        {
            return (base, Some(speed));
        }
    }
    (model, None)
}

pub(crate) fn in_promotion(ms: i64) -> bool {
    let promo = &CATALOG.promotion;
    (promo.start..promo.end).contains(&ms)
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RequestRate {
    speed: Speed,
    threshold: u64,
    promotion: Option<bool>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
enum Speed {
    #[default]
    Model,
    Standard,
    Fast,
    Ultrafast,
}

impl RequestRate {
    pub(crate) fn new(
        model: &str,
        speed: Option<&str>,
        context: u64,
        timestamp: Option<i64>,
        bands: &HashMap<String, Vec<u64>>,
        runtime: &HashMap<String, ModelPricing>,
    ) -> Self {
        let (base, suffix) = variant(model);
        let provider = base.split_once('/').map(|(p, _)| p).or_else(|| {
            (base.starts_with("openai.")
                || matches!(base.split('-').next(), Some("gpt" | "o3" | "o4")))
            .then_some("openai")
        });
        let speed = match speed.and_then(|s| mode(provider, s)).or(suffix) {
            Some("standard") => Speed::Standard,
            Some("fast") => Speed::Fast,
            Some("ultrafast") => Speed::Ultrafast,
            _ => Speed::Model,
        };
        let threshold = if context == 0 {
            0
        } else {
            let canonical = qualified(base);
            let model = if CATALOG.rates.contains_key(&canonical) || runtime.contains_key(base) {
                &canonical
            } else {
                comparison_model(base)
            };
            let mut band = 0;
            for limit in [200_000, 272_000] {
                if context > limit && CATALOG.rates.contains_key(&format!("{model}@{limit}")) {
                    band = limit;
                }
            }
            if let Some(limits) = bands.get(base) {
                band = limits
                    .iter()
                    .copied()
                    .filter(|limit| context > *limit)
                    .max()
                    .unwrap_or_default();
            }
            band
        };
        Self {
            speed,
            threshold,
            promotion: (speed == Speed::Ultrafast)
                .then(|| timestamp.map(in_promotion))
                .flatten(),
        }
    }

    pub(crate) fn tier_key(self, model: &str, fallback_ms: i64) -> String {
        let (base, suffix) = variant(model);
        let speed = match self.speed {
            Speed::Model => suffix.unwrap_or("standard"),
            Speed::Standard => "standard",
            Speed::Fast => "fast",
            Speed::Ultrafast => "ultrafast",
        };
        let mut key = base.to_owned();
        // Keep explicit modes separate from model names outside the catalog.
        let tagged = speed != "standard" && !CATALOG.rates.contains_key(&qualified(base));
        if speed != "standard" && !tagged {
            key.push('-');
            key.push_str(speed);
        }
        if self.threshold > 0 {
            key.push_str(&format!("@{}", self.threshold));
        }
        if tagged {
            key.push('@');
            key.push_str(speed);
        }
        if speed == "ultrafast"
            && CATALOG
                .promotion
                .models
                .contains(&canonical_model_key(base))
            && self.promotion.unwrap_or_else(|| in_promotion(fallback_ms))
        {
            key.push_str("@promo");
        }
        key
    }
}

fn from_fixed([input, output, read, write]: [u64; 4]) -> ModelPricing {
    ModelPricing {
        input_cost_per_token: input as f64 / 1e12,
        output_cost_per_token: output as f64 / 1e12,
        cache_read_cost_per_token: read as f64 / 1e12,
        cache_write_cost_per_token: write as f64 / 1e12,
    }
}

/// Savings require a listed price on the observed route. Never substitute a
/// benchmark, a different provider, or a multiplier for a missing tier.
pub(crate) fn listed_rate(
    key: &str,
    runtime: &HashMap<String, ModelPricing>,
) -> Option<ModelPricing> {
    let key = key.to_ascii_lowercase();
    let key = match key.rsplit_once('@') {
        Some((base, speed @ ("fast" | "ultrafast"))) => format!("{base}-{speed}"),
        Some((base, "promo")) => base.to_owned(),
        _ => key,
    };
    // The bundled Ultrafast offer depends on the request date. A turn key
    // without that date cannot prove the price paid.
    if let Some(base) = key.strip_suffix("-ultrafast")
        && CATALOG
            .promotion
            .models
            .contains(&canonical_model_key(base))
    {
        return None;
    }
    if let Some(rate) = super::lookup_pricing(&key, runtime) {
        return Some(rate.clone());
    }
    let canonical = qualified(&key);
    if let Some((provider, _)) = key.split_once('/')
        && !canonical.starts_with(&format!("{provider}/"))
    {
        return None;
    }
    let bundled = CATALOG.rates.get(&canonical)?;
    Some(
        runtime
            .get(&canonical)
            .cloned()
            .unwrap_or_else(|| from_fixed(*bundled)),
    )
}

/// Prefer the provider's own prices before equivalent models. A dated rate
/// always wins over a cached tier.
pub(crate) fn resolve(
    key: &str,
    runtime: &HashMap<String, ModelPricing>,
    estimate: bool,
) -> Option<ModelPricing> {
    let key = key.to_ascii_lowercase();
    let (key, promo) = key
        .strip_suffix("@promo")
        .map_or((key.as_str(), false), |s| (s, true));
    let (key, explicit) = match key.rsplit_once('@') {
        Some((key, speed @ ("fast" | "ultrafast"))) => (key, Some(speed)),
        _ => (key, None),
    };
    let (model, band) = key.split_at(key.find('@').unwrap_or(key.len()));
    let (base, speed) = match explicit {
        Some(speed) => (model, Some(speed)),
        None => variant(model),
    };
    let canonical = qualified(base);
    let dated = speed == Some("ultrafast")
        && CATALOG
            .promotion
            .models
            .contains(&canonical_model_key(base));
    let get = |k: &str| super::lookup_pricing(k, runtime).cloned();
    let tier = speed.map_or(String::new(), |s| format!("-{s}"));
    if !dated && let Some(rate) = get(&format!("{base}{tier}{band}")) {
        return Some(rate);
    }
    let multiplier = match speed {
        Some("fast") => 2,
        Some("ultrafast") if dated && promo => 3,
        Some("ultrafast") => 6,
        _ => 1,
    };
    let base_band = get(&format!("{base}{band}"));
    if base.contains('/')
        && base != canonical
        && let Some(rate) = base_band.clone().or_else(|| get(base))
    {
        return Some(scale(rate, multiplier));
    }
    if dated
        && promo
        && let Some(rate) = CATALOG.rates.get(&format!("{canonical}{tier}{band}"))
    {
        return Some(from_fixed(*rate));
    }
    let equivalent = |suffix: &str| {
        CATALOG.rates.get(&canonical)?;
        let id = format!("{canonical}{suffix}");
        get(&id).or_else(|| CATALOG.rates.get(&id).copied().map(from_fixed))
    };
    if !dated && let Some(rate) = equivalent(&format!("{tier}{band}")) {
        return Some(rate);
    }
    if let Some(rate) = base_band
        .or_else(|| equivalent(band))
        .or_else(|| get(base))
        .or_else(|| equivalent(""))
    {
        return Some(scale(rate, multiplier));
    }
    if !estimate {
        return None;
    }
    let comparison = comparison_model(base);
    if speed == Some("fast")
        && let Some(rate) = CATALOG.rates.get(&format!("{comparison}{tier}{band}"))
    {
        return Some(from_fixed(*rate));
    }
    let rate = CATALOG
        .rates
        .get(&format!("{comparison}{band}"))
        .unwrap_or(&CATALOG.rates[comparison]);
    Some(scale(from_fixed(*rate), multiplier))
}

fn scale(base_rate: ModelPricing, multiplier: u64) -> ModelPricing {
    from_fixed(
        [
            base_rate.input_cost_per_token,
            base_rate.output_cost_per_token,
            base_rate.cache_read_cost_per_token,
            base_rate.cache_write_cost_per_token,
        ]
        .map(|v| ((v * 1e12).round() as u64).saturating_mul(multiplier)),
    )
}
