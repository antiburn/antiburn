//! Runtime model-pricing refresh and last-known-good persistence.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, RwLock};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use antiburn_local::pricing::ModelPricing;
use anyhow::{Context, Result, anyhow, bail};
use reqwest::StatusCode;
use reqwest::header::{ETAG, IF_NONE_MATCH};
use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Manager};
use tokio::sync::Notify;

const CACHE_FILE: &str = "model-pricing.json";
// The file layout is shared with the CLI. Reject older derived rates before
// installing a snapshot or reusing its ETag.
const CACHE_SCHEMA: u32 = 2;
const RATE_SCHEMA: u32 = 1;
const MAX_RESPONSE_BYTES: u64 = 16 * 1024 * 1024;
const MAX_MODELS: usize = 50_000;
// The feed lists about 9,700 priced routes and 1,075 context bands.
const MIN_ROUTES: usize = 8_000;
const MIN_BANDS: usize = 800;
const MAX_MODEL_ID_BYTES: usize = 512;
const REFRESH_INTERVAL: Duration = Duration::from_secs(60 * 60);
const RETRY_INTERVAL: Duration = Duration::from_secs(15 * 60);
const REQUEST_COOLDOWN_SECS: u64 = 15 * 60;

/// The fewest resellers that can set a bare price by majority alone.
const MIN_RESELLER_MAJORITY: usize = 3;

/// How far apart, as a fraction, two reseller rates can be and still agree.
/// Resellers round the same price in different ways, such as 0.125 and 0.13
/// dollars for one million cache-read tokens.
const RESELLER_RATE_TOLERANCE: f64 = 0.05;

// These provider IDs identify model creators, not price values.
const ORIGIN_PROVIDERS: &[&str] = &[
    "anthropic",
    "cohere",
    "deepseek",
    "google",
    "minimax",
    "mistral",
    "moonshotai",
    "openai",
    "qwen",
    "xai",
    "zai",
];

#[derive(Debug, Clone, Deserialize)]
struct ModelsDevProvider {
    #[serde(default)]
    models: BTreeMap<String, ModelsDevModel>,
}

#[derive(Debug, Clone, Deserialize)]
struct ModelsDevModel {
    #[serde(default)]
    last_updated: Option<String>,
    #[serde(default)]
    cost: Option<ModelsDevCost>,
    #[serde(default)]
    experimental: Option<ModelsDevExperimental>,
}

#[derive(Debug, Clone, Deserialize)]
struct ModelsDevExperimental {
    #[serde(default)]
    modes: BTreeMap<String, ModelsDevMode>,
}

#[derive(Debug, Clone, Deserialize)]
struct ModelsDevMode {
    #[serde(default)]
    cost: Option<ModelsDevCost>,
}

#[derive(Debug, Clone, Default, Deserialize)]
struct ModelsDevCost {
    input: Option<f64>,
    output: Option<f64>,
    #[serde(default)]
    cache_read: Option<f64>,
    #[serde(default)]
    cache_write: Option<f64>,
    #[serde(default)]
    tiers: Vec<ContextRate>,
    context_over_200k: Option<Box<ModelsDevCost>>,
}

#[derive(Debug, Clone, Deserialize)]
struct ContextRate {
    tier: Tier,
    #[serde(flatten)]
    cost: ModelsDevCost,
}

#[derive(Debug, Clone, Deserialize)]
struct Tier {
    #[serde(rename = "type")]
    kind: String,
    size: Option<u64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct PricingSnapshot {
    schema: u32,
    #[serde(default)]
    rate_schema: u32,
    source: String,
    version: String,
    fetched_at: String,
    etag: Option<String>,
    models: HashMap<String, ModelPricing>,
}

/// Shared pricing refresh state managed by Tauri.
pub struct PricingState {
    cache_path: PathBuf,
    version: RwLock<String>,
    etag: Mutex<Option<String>>,
    coverage: Mutex<Coverage>,
    ready: AtomicBool,
    ready_notify: Notify,
    refresh_notify: Notify,
    last_request_epoch: AtomicU64,
}

impl PricingState {
    /// Read and validate the pricing cache on the startup worker before scans start.
    pub fn load(data_dir: &Path) -> Self {
        let state = Self {
            cache_path: data_dir.join(CACHE_FILE),
            version: RwLock::new("bundled-v1".to_string()),
            etag: Mutex::new(None),
            coverage: Mutex::default(),
            ready: AtomicBool::new(false),
            ready_notify: Notify::new(),
            refresh_notify: Notify::new(),
            last_request_epoch: AtomicU64::new(0),
        };

        match read_snapshot(&state.cache_path) {
            Ok(Some((snapshot, coverage))) => {
                *state.coverage.lock().unwrap_or_else(|e| e.into_inner()) = coverage;
                let etag = snapshot.etag;
                antiburn_local::analysis::install_runtime_pricing(snapshot.models);
                *state
                    .version
                    .write()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.version;
                *state
                    .etag
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner()) = etag;
                state.mark_ready();
            }
            Ok(None) => {}
            Err(error) => {
                ::tracing::warn!(event = "pricing_cache_read_failed", error = %error);
            }
        }
        state
    }

    pub fn version(&self) -> String {
        self.version
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn etag(&self) -> Option<String> {
        self.etag
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    fn mark_ready(&self) {
        if !self.ready.swap(true, Ordering::Release) {
            self.ready_notify.notify_waiters();
        }
    }

    fn request_refresh(&self) {
        let now = epoch_seconds();
        let previous = self.last_request_epoch.load(Ordering::Relaxed);
        if now.saturating_sub(previous) < REQUEST_COOLDOWN_SECS {
            return;
        }
        if self
            .last_request_epoch
            .compare_exchange(previous, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
        {
            self.refresh_notify.notify_one();
        }
    }
}

/// Wait for a valid cache or the first refresh attempt. If the attempt
/// fails, analysis continues with the bundled rates.
pub async fn wait_until_ready(app: &AppHandle) {
    let state = app.state::<PricingState>();
    loop {
        let notified = state.ready_notify.notified();
        if state.ready.load(Ordering::Acquire) {
            return;
        }
        notified.await;
    }
}

/// Request an early refresh when the UI encounters an unpriced model.
pub fn request_refresh(app: &AppHandle) {
    app.state::<PricingState>().request_refresh();
}

/// Return the active catalog version shown in exports and About.
pub fn catalog_version(app: &AppHandle) -> String {
    app.state::<PricingState>().version()
}

/// Start the hourly refresh scheduler.
pub fn spawn_scheduler(app: &AppHandle) -> tauri::async_runtime::JoinHandle<()> {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        loop {
            let success = match refresh(&app).await {
                Ok(invalidated) => {
                    if invalidated {
                        // Session costs use the current pricing table on every
                        // read. Limit factor samples keep the dollars from when
                        // they were computed, so open the ones with no priced
                        // turns again. The next learning pass prices them.
                        let reopen_app = app.clone();
                        drop(tauri::async_runtime::spawn_blocking(move || {
                            let store = reopen_app.state::<crate::store::Store>();
                            if let Err(error) = store.reopen_unpriced_factor_samples() {
                                ::tracing::warn!(
                                    event = "limit_factor_unpriced_reopen_failed",
                                    error = %error
                                );
                            }
                        }));
                        crate::session_lifecycle::report(
                            &app,
                            crate::session_lifecycle::SyncObservation::IndexChanged {
                                reason: crate::session_lifecycle::IndexChangeReason::Invalidated,
                            },
                        );
                    }
                    true
                }
                Err(error) => {
                    ::tracing::warn!(event = "pricing_refresh_failed", error = ?error);
                    false
                }
            };
            app.state::<PricingState>().mark_ready();

            let delay = if success {
                REFRESH_INTERVAL
            } else {
                RETRY_INTERVAL
            };
            let state = app.state::<PricingState>();
            tokio::select! {
                () = tokio::time::sleep(delay) => {}
                () = state.refresh_notify.notified() => {}
            }
        }
    })
}

async fn refresh(app: &AppHandle) -> Result<bool> {
    let state = app.state::<PricingState>();
    state
        .last_request_epoch
        .store(epoch_seconds(), Ordering::Relaxed);
    let etag = state.etag();
    let downloaded = tauri::async_runtime::spawn_blocking(move || download(etag))
        .await
        .context("pricing download task failed")??;
    let Some(snapshot) = downloaded else {
        ::tracing::debug!(event = "pricing_catalog_not_modified");
        return Ok(false);
    };

    install_snapshot(&state, snapshot).await
}

/// The scheduler runs one refresh at a time. Reject incomplete prices before
/// changing the active table, cache file or conditional request headers.
async fn install_snapshot(state: &PricingState, snapshot: PricingSnapshot) -> Result<bool> {
    let coverage = validate_snapshot(&snapshot)?;
    {
        let mut previous = state.coverage.lock().unwrap_or_else(|e| e.into_inner());
        if !coverage.retains(&previous) {
            bail!("pricing refresh lost more than 10% of saved routes or context bands");
        }
        *previous = coverage;
    }
    let version_changed = state.version() != snapshot.version;
    let changed = antiburn_local::analysis::install_runtime_pricing(snapshot.models.clone());
    if let Err(error) =
        antiburn_local::paths::state_files::write_json_atomic(&state.cache_path, &snapshot).await
    {
        ::tracing::warn!(event = "pricing_cache_write_failed", error = %error);
    }

    *state
        .version
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.version.clone();
    *state
        .etag
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner()) = snapshot.etag.clone();
    ::tracing::info!(
        event = "pricing_catalog_refreshed",
        version = snapshot.version,
        models = snapshot.models.len(),
        changed
    );
    Ok(changed || version_changed)
}

fn download(etag: Option<String>) -> Result<Option<PricingSnapshot>> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let client = reqwest::blocking::Client::builder()
        .timeout(Duration::from_secs(20))
        .user_agent(concat!("antiburn/", env!("CARGO_PKG_VERSION")))
        .build()
        .context("failed to build the pricing client")?;
    let mut request = client.get(crate::runtime_pricing_config::MODELS_DEV.url());
    if let Some(etag) = etag {
        request = request.header(IF_NONE_MATCH, etag);
    }
    let mut response = request.send().context("failed to download model pricing")?;
    if response.status() == StatusCode::NOT_MODIFIED {
        return Ok(None);
    }
    if !response.status().is_success() {
        bail!("models.dev returned {}", response.status());
    }

    let response_etag = response
        .headers()
        .get(ETAG)
        .and_then(|value| value.to_str().ok())
        .map(str::to_string);
    let mut payload = Vec::new();
    response
        .by_ref()
        .take(MAX_RESPONSE_BYTES + 1)
        .read_to_end(&mut payload)
        .context("failed to read the pricing response")?;
    if payload.len() as u64 > MAX_RESPONSE_BYTES {
        bail!("models.dev response exceeded the size limit");
    }

    let catalog: BTreeMap<String, ModelsDevProvider> =
        serde_json::from_slice(&payload).context("failed to parse models.dev pricing")?;
    Ok(Some(snapshot_from_catalog(catalog, response_etag)?))
}

fn snapshot_from_catalog(
    catalog: BTreeMap<String, ModelsDevProvider>,
    etag: Option<String>,
) -> Result<PricingSnapshot> {
    let mut models = HashMap::new();
    let mut bare_candidates: BTreeMap<String, Vec<(String, ModelPricing)>> = BTreeMap::new();
    let mut version = String::new();

    for (provider_id, provider) in catalog {
        for (model_id, model) in provider.models {
            if let Some(last_updated) = model.last_updated.as_deref()
                && last_updated > version.as_str()
            {
                version = last_updated.to_string();
            }
            let mut add = |id: &str, cost: &ModelsDevCost| {
                let Some(base) = convert_cost(cost) else {
                    return;
                };
                add_candidate(&mut models, &mut bare_candidates, &provider_id, id, base);
                let mut add_band = |size: u64, cost: &ModelsDevCost| {
                    if size > 0
                        && let Some(price) = convert_cost(cost)
                    {
                        add_candidate(
                            &mut models,
                            &mut bare_candidates,
                            &provider_id,
                            &format!("{id}@{size}"),
                            price,
                        );
                    }
                };
                if cost.tiers.is_empty()
                    && let Some(legacy) = &cost.context_over_200k
                {
                    add_band(200_000, legacy);
                }
                for band in &cost.tiers {
                    if band.tier.kind == "context"
                        && let Some(size) = band.tier.size
                    {
                        add_band(size, &band.cost);
                    }
                }
            };
            if let Some(cost) = &model.cost {
                add(&model_id, cost);
            }
            if let Some(experimental) = model.experimental {
                for (mode, mode_data) in experimental.modes {
                    if let Some(cost) = &mode_data.cost {
                        add(&format!("{model_id}-{mode}"), cost);
                    }
                }
            }
        }
    }

    // A reseller can list a model under its creator's namespace, such as
    // "google/sample-model". That ID is also the key of the creator's own
    // entry, so a bare price only fills a key that has no price yet.
    for (model_id, candidates) in bare_candidates {
        if let Some(pricing) = select_bare_pricing(&candidates) {
            models.entry(model_id).or_insert(pricing);
        }
    }

    if models.is_empty() {
        bail!("models.dev returned no usable prices");
    }
    if version.is_empty() {
        return Err(anyhow!("models.dev returned no catalog version"));
    }

    Ok(PricingSnapshot {
        schema: CACHE_SCHEMA,
        rate_schema: RATE_SCHEMA,
        source: "models.dev".to_string(),
        version,
        fetched_at: antiburn_local::paths::state_files::now_rfc3339(),
        etag,
        models,
    })
}

/// Use a creator's rate, or the rate the resellers agree on, for a bare
/// model ID.
///
/// Resellers agree when all of them, and at least two, give the same rate, or
/// when more than half of them, and at least [`MIN_RESELLER_MAJORITY`], do.
/// The majority covers a retired model: the creator no longer lists it, and
/// some resellers sell it at a discount. Rates within
/// [`RESELLER_RATE_TOLERANCE`] of each other are the same rate. The chosen
/// rate is the one that most resellers agree with, and the lowest of those.
fn select_bare_pricing(candidates: &[(String, ModelPricing)]) -> Option<ModelPricing> {
    let origins = candidates
        .iter()
        .filter(|(provider, _)| ORIGIN_PROVIDERS.contains(&provider.as_str()))
        .map(|(_, pricing)| pricing)
        .collect::<Vec<_>>();
    if let Some(first) = origins.first() {
        return origins
            .iter()
            .all(|pricing| *pricing == *first)
            .then(|| (*first).clone());
    }
    let (pricing, count) = candidates
        .iter()
        .map(|(_, pricing)| {
            let agreeing = candidates
                .iter()
                .filter(|(_, other)| rates_agree(pricing, other))
                .count();
            (pricing, agreeing)
        })
        .max_by(|(left, left_count), (right, right_count)| {
            left_count
                .cmp(right_count)
                .then_with(|| rate_sum(right).total_cmp(&rate_sum(left)))
        })?;
    let unanimous = count == candidates.len() && count >= 2;
    let majority = count * 2 > candidates.len() && count >= MIN_RESELLER_MAJORITY;
    (unanimous || majority).then(|| pricing.clone())
}

fn pricing_rates(pricing: &ModelPricing) -> [f64; 4] {
    [
        pricing.input_cost_per_token,
        pricing.output_cost_per_token,
        pricing.cache_read_cost_per_token,
        pricing.cache_write_cost_per_token,
    ]
}

fn rates_agree(left: &ModelPricing, right: &ModelPricing) -> bool {
    pricing_rates(left)
        .into_iter()
        .zip(pricing_rates(right))
        .all(|(left, right)| {
            (left - right).abs() <= RESELLER_RATE_TOLERANCE * left.abs().max(right.abs())
        })
}

fn rate_sum(pricing: &ModelPricing) -> f64 {
    pricing_rates(pricing).into_iter().sum()
}

fn add_candidate(
    models: &mut HashMap<String, ModelPricing>,
    bare_candidates: &mut BTreeMap<String, Vec<(String, ModelPricing)>>,
    provider_id: &str,
    model_id: &str,
    pricing: ModelPricing,
) {
    if model_id.len() > MAX_MODEL_ID_BYTES
        || provider_id.len() + model_id.len() + 1 > MAX_MODEL_ID_BYTES
    {
        return;
    }
    let provider_id = provider_id.to_lowercase();
    let model_id = model_id.to_lowercase();
    models.insert(format!("{provider_id}/{model_id}"), pricing.clone());
    models.insert(format!("{provider_id}.{model_id}"), pricing.clone());
    bare_candidates
        .entry(model_id)
        .or_default()
        .push((provider_id, pricing));
}

fn convert_cost(cost: &ModelsDevCost) -> Option<ModelPricing> {
    let input = cost.input?;
    let output = cost.output?;
    let values = [
        input,
        output,
        cost.cache_read.unwrap_or(input),
        cost.cache_write.unwrap_or(input),
    ];
    if values
        .iter()
        .any(|value| !value.is_finite() || *value < 0.0)
    {
        return None;
    }
    Some(ModelPricing {
        input_cost_per_token: values[0] / 1_000_000.0,
        output_cost_per_token: values[1] / 1_000_000.0,
        cache_read_cost_per_token: values[2] / 1_000_000.0,
        cache_write_cost_per_token: values[3] / 1_000_000.0,
    })
}

fn read_snapshot(path: &Path) -> Result<Option<(PricingSnapshot, Coverage)>> {
    match std::fs::metadata(path) {
        Ok(metadata) if metadata.len() > MAX_RESPONSE_BYTES => {
            bail!("pricing cache exceeded the size limit");
        }
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("failed to inspect the pricing cache"),
    }
    let payload = match std::fs::read(path) {
        Ok(payload) => payload,
        Err(error) => return Err(error).context("failed to read the pricing cache"),
    };
    let snapshot: PricingSnapshot =
        serde_json::from_slice(&payload).context("failed to parse the pricing cache")?;
    let coverage = validate_snapshot(&snapshot)?;
    Ok(Some((snapshot, coverage)))
}

#[derive(Default)]
struct Coverage {
    routes: HashSet<String>,
    bands: HashSet<String>,
}

impl Coverage {
    /// Count each provider route once. Bare aliases can also contain a slash,
    /// but only provider routes have the paired dotted key from add_candidate.
    fn from_models(models: &HashMap<String, ModelPricing>) -> Self {
        let mut coverage = Self::default();
        for key in models.keys() {
            let Some((provider, model)) = key.split_once('/') else {
                continue;
            };
            if !models.contains_key(&format!("{provider}.{model}")) {
                continue;
            }
            if model
                .rsplit_once('@')
                .is_some_and(|(_, size)| size.parse::<u64>().is_ok())
            {
                coverage.bands.insert(key.clone());
            } else {
                coverage.routes.insert(key.clone());
            }
        }
        coverage
    }

    fn retains(&self, previous: &Self) -> bool {
        [
            (&self.routes, &previous.routes),
            (&self.bands, &previous.bands),
        ]
        .into_iter()
        .all(|(new, old)| new.intersection(old).count() * 10 >= old.len() * 9)
    }
}

fn validate_snapshot(snapshot: &PricingSnapshot) -> Result<Coverage> {
    if snapshot.schema != CACHE_SCHEMA
        || snapshot.rate_schema != RATE_SCHEMA
        || snapshot.source != "models.dev"
    {
        bail!("unsupported pricing cache format");
    }
    if snapshot.models.is_empty()
        || snapshot.models.len() > MAX_MODELS
        || !valid_catalog_version(&snapshot.version)
    {
        bail!("pricing cache has no usable catalog");
    }
    let valid = snapshot.models.iter().all(|(model, pricing)| {
        model.len() <= MAX_MODEL_ID_BYTES
            && [
                pricing.input_cost_per_token,
                pricing.output_cost_per_token,
                pricing.cache_read_cost_per_token,
                pricing.cache_write_cost_per_token,
            ]
            .iter()
            .all(|value| value.is_finite() && *value >= 0.0)
    });
    if !valid {
        bail!("pricing cache contains an invalid price");
    }
    let coverage = Coverage::from_models(&snapshot.models);
    if coverage.routes.len() < MIN_ROUTES || coverage.bands.len() < MIN_BANDS {
        bail!("pricing catalog has too few routes or context bands");
    }
    Ok(coverage)
}

fn valid_catalog_version(version: &str) -> bool {
    let bytes = version.as_bytes();
    bytes.len() == 10
        && bytes[4] == b'-'
        && bytes[7] == b'-'
        && bytes
            .iter()
            .enumerate()
            .all(|(index, byte)| index == 4 || index == 7 || byte.is_ascii_digit())
}

fn epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[cfg(test)]
#[path = "tests/runtime_pricing_tests.rs"]
mod coverage_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn cost(input: f64, output: f64) -> ModelsDevCost {
        ModelsDevCost {
            input: Some(input),
            output: Some(output),
            cache_read: Some(input / 10.0),
            cache_write: None,
            ..Default::default()
        }
    }

    #[test]
    fn origin_provider_wins_a_conflicting_bare_model_id() {
        let catalog = BTreeMap::from([
            (
                "anthropic".to_string(),
                ModelsDevProvider {
                    models: BTreeMap::from([(
                        "sample-model".to_string(),
                        ModelsDevModel {
                            last_updated: Some("2026-09-01".to_string()),
                            cost: Some(cost(10.0, 50.0)),
                            experimental: None,
                        },
                    )]),
                },
            ),
            (
                "reseller".to_string(),
                ModelsDevProvider {
                    models: BTreeMap::from([(
                        "sample-model".to_string(),
                        ModelsDevModel {
                            last_updated: Some("2026-08-01".to_string()),
                            cost: Some(cost(20.0, 60.0)),
                            experimental: None,
                        },
                    )]),
                },
            ),
        ]);
        let snapshot = snapshot_from_catalog(catalog, Some("tag".to_string())).unwrap();
        assert_eq!(snapshot.version, "2026-09-01");
        assert_eq!(snapshot.models["sample-model"].input_cost_per_token, 10e-6);
        assert_eq!(
            snapshot.models["reseller/sample-model"].input_cost_per_token,
            20e-6
        );
    }

    #[test]
    fn experimental_modes_become_model_suffixes() {
        let catalog = BTreeMap::from([(
            "openai".to_string(),
            ModelsDevProvider {
                models: BTreeMap::from([(
                    "sample-model".to_string(),
                    ModelsDevModel {
                        last_updated: Some("2026-09-01".to_string()),
                        cost: Some(cost(1.0, 2.0)),
                        experimental: Some(ModelsDevExperimental {
                            modes: BTreeMap::from([(
                                "fast".to_string(),
                                ModelsDevMode {
                                    cost: Some(cost(3.0, 4.0)),
                                },
                            )]),
                        }),
                    },
                )]),
            },
        )]);
        let snapshot = snapshot_from_catalog(catalog, None).unwrap();
        assert_eq!(
            snapshot.models["sample-model-fast"].input_cost_per_token,
            3e-6
        );
    }

    #[test]
    fn astra_fast_mode_keeps_official_rates_for_all_creator_keys() {
        let catalog = BTreeMap::from([(
            "openai".to_string(),
            ModelsDevProvider {
                models: BTreeMap::from([(
                    "gpt-6-astra".to_string(),
                    ModelsDevModel {
                        last_updated: Some("2026-09-01".to_string()),
                        cost: Some(ModelsDevCost {
                            input: Some(10.0),
                            output: Some(50.0),
                            cache_read: Some(1.0),
                            cache_write: Some(12.5),
                            ..Default::default()
                        }),
                        experimental: Some(ModelsDevExperimental {
                            modes: BTreeMap::from([(
                                "fast".to_string(),
                                ModelsDevMode {
                                    cost: Some(ModelsDevCost {
                                        input: Some(20.0),
                                        output: Some(100.0),
                                        cache_read: Some(2.0),
                                        cache_write: Some(25.0),
                                        ..Default::default()
                                    }),
                                },
                            )]),
                        }),
                    },
                )]),
            },
        )]);

        let snapshot = snapshot_from_catalog(catalog, None).expect("build snapshot");

        for key in [
            "gpt-6-astra-fast",
            "openai/gpt-6-astra-fast",
            "openai.gpt-6-astra-fast",
        ] {
            let price = &snapshot.models[key];
            assert_eq!(price.input_cost_per_token, 20e-6);
            assert_eq!(price.output_cost_per_token, 100e-6);
            assert_eq!(price.cache_read_cost_per_token, 2e-6);
            assert_eq!(price.cache_write_cost_per_token, 25e-6);
        }
    }

    #[test]
    fn a_single_reseller_price_stays_provider_qualified() {
        let candidates = vec![(
            "reseller".to_string(),
            convert_cost(&cost(1.0, 2.0)).unwrap(),
        )];
        assert!(select_bare_pricing(&candidates).is_none());
    }

    fn resellers(rates: &[(f64, f64)]) -> Vec<(String, ModelPricing)> {
        rates
            .iter()
            .enumerate()
            .map(|(index, (input, output))| {
                (
                    format!("reseller-{index}"),
                    convert_cost(&cost(*input, *output)).unwrap(),
                )
            })
            .collect()
    }

    #[test]
    fn two_resellers_that_agree_set_the_bare_price() {
        let pricing = select_bare_pricing(&resellers(&[(1.25, 10.0), (1.25, 10.0)])).unwrap();
        assert_eq!(pricing.input_cost_per_token, 1.25e-6);
        assert!(select_bare_pricing(&resellers(&[(1.25, 10.0), (1.0, 8.0)])).is_none());
    }

    #[test]
    fn a_reseller_majority_prices_a_model_its_creator_no_longer_lists() {
        // `gpt-5.1-codex-max` on 2026-10-06: most resellers charge the
        // creator's last rate, and a few charge less.
        let pricing = select_bare_pricing(&resellers(&[
            (1.25, 10.0),
            (1.25, 10.0),
            (1.25, 10.0),
            (1.1, 9.0),
            (1.0, 8.0),
        ]))
        .unwrap();
        assert_eq!(pricing.input_cost_per_token, 1.25e-6);
        assert_eq!(pricing.output_cost_per_token, 10e-6);
    }

    #[test]
    fn resellers_that_round_the_same_rate_differently_still_agree() {
        // `gpt-5-codex` on 2026-10-07: four resellers charge the creator's
        // last rate, but give its cache-read rate as 0.125 or 0.13.
        let with_cache_read = |input: f64, output: f64, cache_read: f64| {
            convert_cost(&ModelsDevCost {
                input: Some(input),
                output: Some(output),
                cache_read: Some(cache_read),
                cache_write: None,
                ..Default::default()
            })
            .unwrap()
        };
        let candidates = [
            ("abacus", with_cache_read(1.25, 10.0, 0.125)),
            ("azure", with_cache_read(1.25, 10.0, 0.13)),
            (
                "azure-cognitive-services",
                with_cache_read(1.25, 10.0, 0.13),
            ),
            (
                "helicone",
                with_cache_read(1.25, 10.0, 0.125_000_000_000_000_03),
            ),
            ("jiekou", with_cache_read(1.125, 9.0, 1.125)),
            ("opencode", with_cache_read(1.07, 8.5, 0.107)),
        ]
        .map(|(provider, pricing)| (provider.to_string(), pricing));

        let pricing = select_bare_pricing(&candidates).unwrap();
        assert_eq!(pricing.input_cost_per_token, 1.25e-6);
        assert!(
            (pricing.cache_read_cost_per_token - 0.125e-6).abs() < 1e-15,
            "the lowest of the agreeing rates"
        );
    }

    #[test]
    fn a_split_or_small_reseller_majority_sets_no_bare_price() {
        assert!(
            select_bare_pricing(&resellers(&[(1.25, 10.0), (1.25, 10.0), (1.0, 8.0)])).is_none(),
            "two resellers are not enough for a majority"
        );
        assert!(
            select_bare_pricing(&resellers(&[
                (1.25, 10.0),
                (1.25, 10.0),
                (1.25, 10.0),
                (1.0, 8.0),
                (1.0, 8.0),
                (1.0, 8.0),
            ]))
            .is_none(),
            "half is not a majority"
        );
    }

    #[test]
    fn a_creator_rate_still_wins_over_a_reseller_majority() {
        let mut candidates = resellers(&[(1.0, 8.0), (1.0, 8.0), (1.0, 8.0)]);
        candidates.push((
            "openai".to_string(),
            convert_cost(&cost(1.25, 10.0)).unwrap(),
        ));
        let pricing = select_bare_pricing(&candidates).unwrap();
        assert_eq!(pricing.input_cost_per_token, 1.25e-6);
    }

    #[test]
    fn a_reseller_price_never_replaces_a_provider_s_own_entry() {
        let model = |input: f64, output: f64| ModelsDevModel {
            last_updated: Some("2026-09-01".to_string()),
            cost: Some(cost(input, output)),
            experimental: None,
        };
        let mut catalog = BTreeMap::from([(
            "google".to_string(),
            ModelsDevProvider {
                models: BTreeMap::from([("sample-image".to_string(), model(0.5, 60.0))]),
            },
        )]);
        for reseller in ["reseller-a", "reseller-b", "reseller-c"] {
            catalog.insert(
                reseller.to_string(),
                ModelsDevProvider {
                    models: BTreeMap::from([("google/sample-image".to_string(), model(0.5, 3.0))]),
                },
            );
        }

        let snapshot = snapshot_from_catalog(catalog, None).unwrap();
        assert_eq!(
            snapshot.models["google/sample-image"].output_cost_per_token,
            60e-6
        );
    }

    #[test]
    fn invalid_or_incomplete_costs_are_rejected() {
        assert!(convert_cost(&cost(f64::NAN, 1.0)).is_none());
        assert!(
            convert_cost(&ModelsDevCost {
                input: Some(1.0),
                output: None,
                cache_read: None,
                cache_write: None,
                ..Default::default()
            })
            .is_none()
        );
    }

    #[test]
    fn explicit_context_threshold_supersedes_legacy_band() {
        let catalog = serde_json::from_str(
            r#"{"openai":{"models":{"sample":{
            "last_updated":"2026-11-17","cost":{"input":2,"output":10,
            "context_over_200k":{"input":4,"output":15},
            "tiers":[{"tier":{"type":"context","size":272000},"input":4,"output":15}]}
        }}}}"#,
        )
        .unwrap();
        let snapshot = snapshot_from_catalog(catalog, None).unwrap();
        assert_eq!(snapshot.models["sample@272000"].input_cost_per_token, 4e-6);
        assert!(!snapshot.models.contains_key("sample@200000"));
        assert_eq!(snapshot.models["sample"].cache_write_cost_per_token, 2e-6);
    }
}
