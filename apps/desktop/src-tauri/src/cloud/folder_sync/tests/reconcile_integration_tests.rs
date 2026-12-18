use super::*;
use antiburn_cloud_sync::policy::PolicyOwner;

#[tokio::test]
async fn stale_fence_does_not_block_cleanup_of_later_sources() {
    // Exercise the Desktop queue with the same private profile and SQLite
    // sidecars required by Windows, rather than an inherited temp directory ACL.
    let (_directory, database) = tokio::task::spawn_blocking(|| {
        let directory = tempfile::tempdir().unwrap();
        let profile = crate::cloud::tests::desktop_profile(&directory);
        (directory, crate::store::database_path(&profile))
    })
    .await
    .unwrap();
    let queue = Queue::open_desktop(database).await.unwrap();
    let owner = PolicyOwner {
        issuer: "https://issuer.example".into(),
        resource: "https://service.example".into(),
        account_id: "account".into(),
    };
    let first = queue
        .begin_observation(&owner, "first")
        .await
        .unwrap()
        .unwrap();
    let second = queue
        .begin_observation(&owner, "second")
        .await
        .unwrap()
        .unwrap();
    queue.abandon_observation(first.clone()).await.unwrap();
    let newer = queue
        .begin_observation(&owner, "first")
        .await
        .unwrap()
        .unwrap();
    assert!(matches!(
        release_fences(&queue, [first, second].into_iter()).await,
        Err(CoverageGap::StorageUnavailable)
    ));
    assert!(
        queue
            .begin_observation(&owner, "first")
            .await
            .unwrap()
            .is_none()
    );
    let next = queue
        .begin_observation(&owner, "second")
        .await
        .unwrap()
        .unwrap();
    queue.abandon_observation(newer).await.unwrap();
    queue.abandon_observation(next).await.unwrap();
}
