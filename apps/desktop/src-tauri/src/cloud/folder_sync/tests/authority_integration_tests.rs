use super::*;

#[test]
fn local_grant_change_invalidates_request_admission_without_a_cloud_edit() {
    let temporary = tempfile::tempdir().unwrap();
    let store = Store::open(temporary.path()).unwrap();
    PolicyStore::migrate(&mut store.lock()).unwrap();
    store.grant_dir("Documents").unwrap();
    let policy = VerifiedPolicy {
        owner: PolicyOwner {
            account_id: "synthetic-account".into(),
            issuer: "https://example.com".into(),
            resource: "https://example.com".into(),
        },
        cloud_revision: 0,
        local_generation: store.repository_policy_snapshot().unwrap().generation,
    };
    let check = || {
        let mut connection = store.lock();
        let tx = connection.transaction().unwrap();
        assert_eq!(PolicyStore::revision(&tx, &policy.owner).unwrap(), 0);
        policy.is_current(&tx).unwrap()
    };
    assert!(check());
    store.revoke_dir_grant("Documents").unwrap();
    assert!(!check());
}
