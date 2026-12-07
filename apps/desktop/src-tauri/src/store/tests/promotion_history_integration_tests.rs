use super::*;

#[test]
fn promotion_history_merges_pairs_and_survives_reopen() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    store
        .mark_promotions_seen(vec!["claude-mod@1".into(), "claude-mod@1".into()])
        .unwrap();
    store.mark_promotions_seen(vec!["other@2".into()]).unwrap();
    assert!(
        store
            .mark_promotions_seen(vec!["valid@3".into(), "invalid@0".into()])
            .is_err()
    );
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    assert_eq!(
        store.promotion_readiness(true, 0).unwrap().seen_promotions,
        BTreeSet::from(["claude-mod@1".into(), "other@2".into()])
    );
}

#[test]
fn promotion_retirement_persists_ids_independently_of_seen_revisions() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    assert!(
        store
            .promotion_readiness(true, 0)
            .unwrap()
            .retired_promotions
            .is_empty()
    );
    assert!(store.retire_promotion("claude-mod".into()).unwrap());
    assert!(!store.retire_promotion("claude-mod".into()).unwrap());
    assert!(store.retire_promotion("other-feature".into()).unwrap());
    assert!(store.retire_promotion("claude-mod@2".into()).is_err());
    store
        .mark_promotions_seen(vec!["claude-mod@1".into()])
        .unwrap();
    drop(store);

    let store = Store::open(directory.path()).unwrap();
    let history = store.promotion_readiness(true, 0).unwrap();
    assert_eq!(
        history.retired_promotions,
        BTreeSet::from(["claude-mod".into(), "other-feature".into()])
    );
    assert_eq!(
        history.seen_promotions,
        BTreeSet::from(["claude-mod@1".into()])
    );
}
