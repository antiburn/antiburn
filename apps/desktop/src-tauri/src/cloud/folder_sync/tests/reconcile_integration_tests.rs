use super::*;
use antiburn_cloud_sync::policy::PolicyOwner;

#[tokio::test]
async fn stale_fence_does_not_block_cleanup_of_later_sources() {
    let (_temp, database) = tokio::task::spawn_blocking(|| {
        let temp = tempfile::tempdir().unwrap();
        let profile = crate::cloud::tests::desktop_profile(&temp);
        (temp, crate::store::database_path(&profile))
    })
    .await
    .unwrap();
    let queue = Queue::open_desktop(database)
        .await
        .expect("open the private Desktop queue fixture");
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
