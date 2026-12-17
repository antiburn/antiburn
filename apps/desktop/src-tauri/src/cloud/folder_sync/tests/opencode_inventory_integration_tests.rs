use super::super::open_queue;
use super::*;

#[tokio::test]
async fn restart_resumes_the_original_set_and_rejects_another_sweep() {
    let temp = tempfile::tempdir().unwrap();
    let db = crate::store::database_path(&crate::cloud::tests::desktop_profile(&temp));
    let scope = "synthetic-store".to_owned();
    let owner = PolicyOwner {
        issuer: "https://auth.example.test".into(),
        resource: "https://api.example.test".into(),
        account_id: "account".into(),
    };
    let ids: Vec<_> = (0..5230).map(|i| format!("ses_{i:05}")).collect();
    let queue = open_queue(db.clone()).await.unwrap();
    let first = publish(&queue, &owner, scope.clone(), 0, 87, ids.clone())
        .await
        .unwrap();
    let position = first.next.clone().unwrap();
    drop(queue);
    let queue = open_queue(db).await.unwrap();
    assert!(
        resume(&queue, scope.clone(), 2, 88, &position)
            .await
            .unwrap()
            .is_none()
    );
    let mut seen = first.ids;
    let mut next = first.next;
    let mut pages = 1;
    while let Some(cursor) = next {
        let batch = resume(&queue, scope.clone(), 0, 87 + pages, &cursor)
            .await
            .unwrap()
            .unwrap();
        seen.extend(batch.ids);
        next = batch.next;
        pages += 1;
    }
    assert_eq!(pages, 654);
    assert_eq!(seen, ids);
    publish(&queue, &owner, scope.clone(), 0, 741, ids)
        .await
        .unwrap();
    assert!(
        resume(&queue, scope.clone(), 0, 88, &position)
            .await
            .unwrap()
            .is_none()
    );
    retire(&queue, scope.clone()).await.unwrap();
    assert!(
        resume(&queue, scope, 0, 742, &position)
            .await
            .unwrap()
            .is_none()
    );
}
