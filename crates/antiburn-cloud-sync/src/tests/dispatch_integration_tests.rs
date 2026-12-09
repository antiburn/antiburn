use super::*;
use crate::queue::Service;
use antiburn_cloud_capture::{CaptureIdentity, CaptureSourceKind, SourceLocator};

#[tokio::test]
async fn pause_and_first_request_poll_share_the_writer_lock() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cloud.sqlite");
    let queue = Queue::open(path.clone()).await.unwrap();
    let delivery = Delivery {
        identity: CaptureIdentity {
            capture_id: "test-capture".into(),
            account_id: "test-account".into(),
            destination_id: "test-destination".into(),
            source_id: "test-scope/test-id".into(),
        },
        service: Service {
            issuer: "https://issuer.example.test".into(),
            resource: "https://api.example.test".into(),
        },
        membership_generation: None,
        locator: SourceLocator {
            format: CaptureSourceKind::PiJsonl,
            location: temp.path().join("test.journal"),
            native_session_id: "test-id".into(),
            native_agent_id: None,
            source_scope_id: "test-scope".into(),
        },
        source_version: "test-version".into(),
        activity_key: "test-activity".into(),
        activity_at_ms: 1,
        approval_ids: [1].into(),
        approved_folders: vec![temp.path().to_path_buf()],
        recorded_cwds: None,
        folder_proofs: Vec::new(),
        live_origins: Vec::new(),
        pi_origin_cwd: None,
        pi_origin_revision: None,
    };
    queue.enqueue(vec![delivery.clone()]).await.unwrap();

    tokio::task::spawn_blocking(move || {
        let policy_owner = owner(&delivery);
        let owner_lock = Arc::new(queue.acquire_owner().unwrap());
        let guard = queue.dispatch_guard(owner_lock, false);
        let mut writer = Connection::open(path).unwrap();
        writer.busy_timeout(std::time::Duration::ZERO).unwrap();
        writer
            .execute_batch(
                "CREATE TABLE host_policy (revision INTEGER NOT NULL);
             INSERT INTO host_policy VALUES (1);",
            )
            .unwrap();
        guard.check(&delivery).unwrap();
        guard
            .admit_with_transaction::<_, TransportError>(&delivery, |dispatch| {
                let revision: i64 = dispatch
                    .query_row("SELECT revision FROM host_policy", [], |row| row.get(0))
                    .unwrap();
                assert_eq!(revision, 1);
                let attempt = writer.transaction_with_behavior(TransactionBehavior::Immediate);
                assert!(matches!(
                    attempt,
                    Err(rusqlite::Error::SqliteFailure(error, _))
                        if error.code == rusqlite::ErrorCode::DatabaseBusy
                ));
                Ok(())
            })
            .unwrap();
        let tx = writer
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .unwrap();
        Queue::set_paused_in(&tx, &policy_owner, true).unwrap();
        tx.commit().unwrap();

        assert!(matches!(
            guard.check(&delivery),
            Err(TransportError::Unauthorized)
        ));
        assert!(matches!(
            guard.admit::<(), TransportError>(&delivery, || panic!("pause must block admission")),
            Err(TransportError::Unauthorized)
        ));
    })
    .await
    .unwrap();
}
