use super::{UploadStage, active_session_counts};
use antiburn_cloud_sync::{
    policy::PolicyOwner,
    queue::{Queue, Service},
};

#[tokio::test]
async fn counts_active_sources_per_stage_and_retries_per_delivery() {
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
                ("prepare", UploadStage::Preparing),
                ("send-personal", UploadStage::Uploading),
                ("send-personal", UploadStage::Uploading),
                ("send-team", UploadStage::Uploading),
                ("send-other", UploadStage::Uploading),
                ("cancelled", UploadStage::Uploading),
            ]
            .map(|(id, stage)| (id.to_owned(), stage))
            .to_vec();
            assert_eq!(active_session_counts(tx, &owner, active)?, (1, 2));

            let service = Service {
                issuer: owner.issuer,
                resource: owner.resource,
            };
            let progress = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            assert_eq!(progress.retrying, 2);
            assert_eq!(progress.awaiting_confirmation, 0);
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
}
