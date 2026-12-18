use super::*;
use antiburn_cloud_sync::policy::PolicyOwner;

#[tokio::test]
async fn stale_fence_does_not_block_cleanup_of_later_sources() {
    let profile = tokio::task::spawn_blocking(tempfile::tempdir)
        .await
        .unwrap()
        .unwrap();
    let queue = Queue::open(profile.path().join("queue.sqlite"))
        .await
        .unwrap();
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
