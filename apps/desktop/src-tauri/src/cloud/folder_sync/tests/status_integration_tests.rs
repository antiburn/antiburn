use super::uploading_session_count;
use antiburn_cloud_sync::{
    policy::PolicyOwner,
    queue::{Queue, Service},
};

#[tokio::test]
async fn counts_each_active_session_once_and_keeps_scheduled_work_in_the_total() {
    let directory = tempfile::tempdir().unwrap();
    let queue = Queue::open(directory.path().join("queue.sqlite3"))
        .await
        .unwrap();
    let owner = PolicyOwner {
        issuer: "issuer".into(),
        resource: "resource".into(),
        account_id: "account".into(),
    };
    queue
        .write(move |tx| {
            tx.execute_batch(
                "INSERT INTO sync_deliveries (
                    capture_id, issuer, resource, account_id, destination_id,
                    source_id, activity_key, activity_at_ms, selection, state, failures, ready_at_ms
                 ) VALUES
                    ('prepare', 'issuer', 'resource', 'account', 'personal',
                     'source-1', 'new', 2, X'7B7D', 'selected', 0, 0),
                    ('send-personal', 'issuer', 'resource', 'account', 'personal',
                     'source-1', 'old', 1, X'7B7D', 'frozen', 0, 0),
                    ('send-team', 'issuer', 'resource', 'account', 'team',
                     'source-1', 'old', 1, X'7B7D', 'frozen', 0, 0),
                    ('send-other', 'issuer', 'resource', 'account', 'personal',
                     'source-2', 'old', 1, X'7B7D', 'frozen', 0, 0),
                    ('retry-personal', 'issuer', 'resource', 'account', 'personal',
                     'source-3', 'old', 1, X'7B7D', 'frozen', 1, 9223372036854775807),
                    ('retry-team', 'issuer', 'resource', 'account', 'team',
                     'source-3', 'old', 1, X'7B7D', 'frozen', 1, 9223372036854775807),
                    ('cancelled', 'issuer', 'resource', 'account', 'personal',
                     'source-4', 'old', 1, X'7B7D', 'cancelled', 0, 0);",
            )?;
            let active = [
                "prepare",
                "send-personal",
                "send-personal",
                "send-team",
                "send-other",
                "cancelled",
            ]
            .map(str::to_owned)
            .into_iter()
            .collect();
            assert_eq!(uploading_session_count(tx, &owner, active)?, 2);

            let service = Service {
                issuer: owner.issuer,
                resource: owner.resource,
            };
            let progress = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            assert_eq!(progress.retrying, 2);
            assert_eq!(progress.awaiting_confirmation, 0);
            assert!(!progress.waiting_for_cloud);
            tx.execute(
                "INSERT INTO sync_pending_integrity (capture_id) VALUES ('send-personal')",
                [],
            )?;
            let progress = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            assert_eq!(progress.awaiting_confirmation, 1);
            assert!(progress.confirming);
            assert!(!progress.waiting_for_cloud);
            tx.execute(
                "INSERT INTO sync_delivery_retries (capture_id, ready_at_ms)
                 VALUES ('retry-personal', CAST(unixepoch('subsec') * 1000 AS INTEGER) + 4000)",
                [],
            )?;
            assert!(!Queue::upload_progress_in(tx, &service, &owner.account_id)?.waiting_for_cloud);
            tx.execute(
                "UPDATE sync_delivery_retries SET ready_at_ms = 9223372036854775807
                 WHERE capture_id = 'retry-personal'",
                [],
            )?;
            let progress = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            assert!(progress.waiting_for_cloud);
            assert!(progress.confirming);
            let total = Queue::outstanding_in(tx, &service, &owner.account_id)?;
            assert_eq!(total.uploads, 6);
            assert_eq!(total.sessions, 3);
            tx.execute(
                "UPDATE sync_deliveries SET failures = 1, ready_at_ms = 9223372036854775807
                 WHERE capture_id = 'send-personal'",
                [],
            )?;
            assert!(Queue::upload_progress_in(tx, &service, &owner.account_id)?.confirming);
            tx.execute(
                "INSERT INTO sync_delivery_retries (capture_id, ready_at_ms)
                 VALUES ('send-personal', 9223372036854775807)",
                [],
            )?;
            let progress = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            assert_eq!(progress.awaiting_confirmation, 1);
            assert!(!progress.confirming);
            tx.execute_batch(
                "DELETE FROM sync_delivery_retries WHERE capture_id = 'send-personal';
                 INSERT INTO sync_destination_retries (issuer, resource, account_id, destination_id, ready_at_ms)
                 VALUES ('issuer', 'resource', 'account', 'personal', 9223372036854775807);",
            )?;
            assert!(!Queue::upload_progress_in(tx, &service, &owner.account_id)?.confirming);
            tx.execute(
                "INSERT INTO sync_pending_integrity (capture_id) VALUES ('send-team')",
                [],
            )?;
            assert!(Queue::upload_progress_in(tx, &service, &owner.account_id)?.confirming);
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
}
