use super::*;

fn snapshot(routes: usize, bands: usize) -> PricingSnapshot {
    let price = convert_cost(&ModelsDevCost {
        input: Some(1.0),
        output: Some(2.0),
        ..Default::default()
    })
    .unwrap();
    let mut models = HashMap::new();
    let mut bare = BTreeMap::new();
    for i in 0..routes {
        add_candidate(
            &mut models,
            &mut bare,
            "sample",
            &format!("model-{i}"),
            price.clone(),
        );
        if i < bands {
            add_candidate(
                &mut models,
                &mut bare,
                "sample",
                &format!("model-{i}@200000"),
                price.clone(),
            );
        }
    }
    PricingSnapshot {
        schema: CACHE_SCHEMA,
        rate_schema: RATE_SCHEMA,
        source: "models.dev".into(),
        version: "2026-10-06".into(),
        fetched_at: "2026-10-06T00:00:00Z".into(),
        etag: Some("old".into()),
        models,
    }
}

#[test]
fn stale_rate_schemas_cannot_override_bundled_prices_offline() {
    let mut snapshot = snapshot(MIN_ROUTES, MIN_BANDS);
    snapshot.schema = 1;
    snapshot.rate_schema = 0;
    assert!(validate_snapshot(&snapshot).is_err());
    snapshot.schema = CACHE_SCHEMA;
    assert!(validate_snapshot(&snapshot).is_err());
    snapshot.rate_schema = RATE_SCHEMA;
    assert!(validate_snapshot(&snapshot).is_ok());
    snapshot.schema = CACHE_SCHEMA + 1;
    assert!(validate_snapshot(&snapshot).is_err());
}

#[tokio::test]
async fn partial_first_download_and_cache_leave_bundled_prices_active() {
    let dir = tempfile::tempdir().unwrap();
    let state = PricingState::load(dir.path());
    let partial = snapshot(1, 0);
    let bytes = serde_json::to_vec(&partial).unwrap();
    assert!(install_snapshot(&state, partial).await.is_err());
    assert!(!state.cache_path.exists());
    tokio::fs::write(&state.cache_path, bytes).await.unwrap();
    let restarted = PricingState::load(dir.path());
    assert_eq!(restarted.version(), "bundled-v1");
    assert_eq!(restarted.etag(), None);
    assert!(antiburn_local::analysis::lookup_pricing("sample/model-0").is_none());
    assert!(antiburn_local::analysis::lookup_pricing("gpt-6.2-sol").is_some());
    assert!(validate_snapshot(&snapshot(MIN_ROUTES, 0)).is_err());
    assert!(validate_snapshot(&snapshot(MIN_ROUTES - 1, MIN_BANDS)).is_err());
}

#[tokio::test]
async fn refresh_keeps_saved_and_active_prices_when_routes_or_bands_disappear() {
    let dir = tempfile::tempdir().unwrap();
    let original = snapshot(10_000, 1_000);
    let bytes = serde_json::to_vec(&original).unwrap();
    tokio::fs::write(dir.path().join(CACHE_FILE), &bytes)
        .await
        .unwrap();
    let state = PricingState::load(dir.path());
    let generation = antiburn_local::analysis::pricing_generation();
    for (routes, bands) in [(8_999, 1_000), (10_000, 899)] {
        let mut next = snapshot(routes, bands);
        next.version = "2026-10-07".into();
        next.etag = Some("new".into());
        assert!(install_snapshot(&state, next).await.is_err());
        assert_eq!(state.version(), original.version);
        assert_eq!(state.etag(), original.etag);
        assert_eq!(antiburn_local::analysis::pricing_generation(), generation);
        assert_eq!(tokio::fs::read(&state.cache_path).await.unwrap(), bytes);
    }
    let mut next = snapshot(9_000, 900);
    next.etag = Some("accepted".into());
    assert!(install_snapshot(&state, next).await.unwrap());
    assert_eq!(state.etag().as_deref(), Some("accepted"));
    assert_eq!(PricingState::load(dir.path()).etag(), state.etag());
}
