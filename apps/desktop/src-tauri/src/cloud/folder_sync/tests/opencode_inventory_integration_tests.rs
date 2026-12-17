use super::super::open_queue;
use super::*;

#[tokio::test]
async fn restart_resumes_the_original_set_and_rejects_another_sweep() {
    let temp = tempfile::tempdir().unwrap();
    let db = crate::store::database_path(&crate::cloud::tests::desktop_profile(&temp));
    let scope = "synthetic-store".to_owned();
    let ids: Vec<_> = (0..5230).map(|i| format!("ses_{i:05}")).collect();
    let queue = open_queue(db.clone()).await.unwrap();
    let first = publish(&queue, scope.clone(), 1, 87, ids.clone())
        .await
        .unwrap();
    let position = first.next.clone().unwrap();
    drop(queue);
    let queue = open_queue(db).await.unwrap();
    assert!(
        resume(&queue, scope.clone(), 2, &position)
            .await
            .unwrap()
            .is_none()
    );
    let mut seen = first.ids;
    let mut next = first.next;
    let mut pages = 1;
    while let Some(cursor) = next {
        let batch = resume(&queue, scope.clone(), 1, &cursor)
            .await
            .unwrap()
            .unwrap();
        seen.extend(batch.ids);
        next = batch.next;
        pages += 1;
    }
    assert_eq!(pages, 654);
    assert_eq!(seen, ids);
    publish(&queue, scope.clone(), 1, 741, ids).await.unwrap();
    assert!(
        resume(&queue, scope.clone(), 1, &position)
            .await
            .unwrap()
            .is_none()
    );
    retire(&queue, scope.clone()).await.unwrap();
    assert!(
        resume(&queue, scope, 1, &cursor(741, 1))
            .await
            .unwrap()
            .is_none()
    );
}
