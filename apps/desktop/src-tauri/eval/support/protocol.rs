pub(crate) mod capture;
#[path = "../provider_validation/fixtures.rs"]
pub(crate) mod fixtures;
pub(crate) mod provider;
pub(crate) mod run;
pub(crate) mod selection;

#[path = "../../src/jev/client.rs"]
pub(crate) mod client;
#[path = "../../src/jev/config.rs"]
pub(crate) mod config;
#[path = "../../src/jev_cloudflare.rs"]
pub(crate) mod jev_cloudflare;
#[path = "../../src/jev_ollama.rs"]
pub(crate) mod jev_ollama;

#[test]
fn case_selection_preserves_order_and_applies_the_limit_after_ids() {
    let ids = std::collections::BTreeSet::from(["b".into(), "c".into()]);
    assert_eq!(
        selection::select_ids(vec!["a", "b", "c"], |case| case, Some(&ids), Some(1)),
        vec!["b"]
    );
}

#[test]
#[should_panic(expected = "unknown case ID")]
fn unknown_case_ids_do_not_fall_back_to_the_full_suite() {
    let ids = std::collections::BTreeSet::from(["missing".into()]);
    selection::select_ids(vec!["a"], |case| case, Some(&ids), None);
}
