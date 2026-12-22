use super::uploading_session_count;
use antiburn_cloud_sync::{
    policy::PolicyOwner,
    queue::{Queue, Service},
};

/// Test publication with real acceptance proofs from the Desktop receipt test.
#[cfg(debug_assertions)]
pub(in crate::cloud::folder_sync) async fn assert_receipts_publish_during_discovery(
    queue: &Queue,
    owner: PolicyOwner,
    grant: super::Binding,
    proofs: Vec<super::AcceptedSource>,
) {
    use super::{Checks, Completions, PolicyStore, Scope, saved_revision};

    let reading = proofs[0].source_id.clone();
    let staged = proofs[1].source_id.clone();
    let count = proofs.len();
    let fence = queue
        .begin_observation(&owner, &reading)
        .await
        .unwrap()
        .unwrap();
    let (mut checks, scope) = queue
        .write(move |tx| {
            let scope = Scope {
                revision: saved_revision(tx, &owner)?,
                owner,
                grant,
                generation: 1,
            };
            let mut checks = Checks {
                completions: Completions {
                    scope: Some(scope.delivery_scope()),
                    pending: proofs
                        .into_iter()
                        .map(|proof| {
                            assert!(proof.newly_uploaded && proof.settled());
                            (proof.source_id.clone(), proof)
                        })
                        .collect(),
                    ..Completions::default()
                },
                ..Checks::default()
            };
            checks.start(scope.clone(), false);
            let policy = PolicyStore::load(tx, &scope.owner)?;
            let page = serde_json::json!({
                "revision": policy.revision,
                "sources": [&staged],
                "next_source": 0,
            });
            tx.execute(
                "INSERT INTO sync_pending_source_pages (owner, root, work) VALUES (?1, 'test', ?2)",
                (serde_json::to_string(&scope.owner)?, page.to_string()),
            )?;
            assert!(checks.publish_completions_in(tx, scope.generation)?);
            assert_eq!(checks.completions.uploaded.len(), count - 2);
            assert!(checks.completions.pending.contains_key(&reading));
            assert!(checks.completions.pending.contains_key(&staged));

            tx.execute(
                "DELETE FROM sync_pending_source_pages WHERE root = 'test'",
                [],
            )?;
            assert!(checks.publish_completions_in(tx, scope.generation)?);
            assert_eq!(checks.completions.uploaded.len(), count - 1);
            assert!(checks.completions.pending.contains_key(&reading));
            Ok::<_, anyhow::Error>((checks, scope))
        })
        .await
        .unwrap();

    let changes = queue.subscribe_changes();
    queue.abandon_observation(fence).await.unwrap();
    assert!(changes.has_changed().unwrap());
    queue
        .read(move |tx| {
            assert!(checks.publish_completions_in(tx, scope.generation)?);
            assert_eq!(checks.completions.uploaded.len(), count);
            assert!(checks.completions.pending.is_empty());
            assert!(!checks.publish_completions_in(tx, scope.generation)?);
            assert!(checks.scanning.as_ref() == Some(&scope));
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
}

#[tokio::test]
async fn counts_each_active_session_once_and_keeps_scheduled_work_in_the_total() {
    let directory = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&directory);
    let database = crate::store::database_path(&profile);
    let queue = Queue::open_desktop(database).await.unwrap();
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
            tx.execute_batch(
                "DELETE FROM sync_destination_retries;
                 DELETE FROM sync_delivery_retries;
                 UPDATE sync_deliveries SET export_started = 1
                   WHERE capture_id IN ('send-personal', 'send-team');
                 INSERT INTO sync_request_holds (capture_id, recovery)
                   VALUES ('send-personal', 0), ('send-team', 0);
                 INSERT INTO sync_delivery_retries (capture_id, ready_at_ms)
                   VALUES ('send-personal', 9223372036854775807);",
            )?;
            let held = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            assert!(held.has_held_upload);
            assert!(!held.confirming && !held.waiting_for_cloud);
            assert_eq!(held.awaiting_confirmation, 0);
            assert_eq!(held.retrying, 2);
            assert_eq!(Queue::outstanding_in(tx, &service, &owner.account_id)?.sessions, 3);
            assert!(!Queue::upload_progress_in(tx, &service, "other")?.has_held_upload);
            tx.execute("DELETE FROM sync_request_holds WHERE capture_id = 'send-team'", [])?;
            let mixed = Queue::upload_progress_in(tx, &service, &owner.account_id)?;
            assert!(mixed.has_held_upload && mixed.confirming);
            assert_eq!(mixed.awaiting_confirmation, 1);
            Ok::<_, anyhow::Error>(())
        })
        .await
        .unwrap();
}
