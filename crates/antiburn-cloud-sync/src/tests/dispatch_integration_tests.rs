use super::*;
use crate::queue::{Service, WorkerOwner, now_ms};
use antiburn_cloud_capture::{
    CaptureIdentity, CaptureSourceKind, CaptureState, ConcurrentSpool, Limits, QueueEntry,
    SourceLocator,
};
use std::{path::Path, time::Duration};

fn test_delivery(directory: &Path) -> Delivery {
    Delivery {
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
            pi_parent_ids: Vec::new(),
            format: CaptureSourceKind::PiJsonl,
            location: directory.join("test.journal"),
            native_session_id: "test-id".into(),
            native_agent_id: None,
            source_scope_id: "test-scope".into(),
        },
        source_version: "test-version".into(),
        activity_key: "test-activity".into(),
        activity_at_ms: 1,
        approval_ids: [1].into(),
        approved_folders: vec![directory.to_path_buf()],
        recorded_cwds: None,
        folder_proofs: Vec::new(),
        live_origins: Vec::new(),
        pi_origin_cwd: None,
        pi_origin_revision: None,
    }
}

#[test]
fn cached_and_queued_routes_accept_one_equivalent_legacy_choice_but_reject_conflicts() {
    use crate::policy::{
        Activity, Approval, ApprovalRule, FolderDecision, FolderEvidence, FolderRoutes,
    };

    let mut connection = Connection::open_in_memory().unwrap();
    migrate(&mut connection).unwrap();
    let tx = connection.transaction().unwrap();
    let path = Path::new("/example/Work");
    let mut delivery = test_delivery(path);
    delivery.folder_proofs.push(FolderProof {
        path: path.to_owned(),
        directory_id: "old-device-key".into(),
        checkout_root: false,
    });
    let owner = owner(&delivery);
    let key = serde_json::to_string(&owner).unwrap();
    let workspace = Workspace {
        owner: owner.clone(),
        id: delivery.identity.destination_id.clone(),
        membership_generation: None,
    };
    let scope = delivery.locator.source_scope_id.clone();
    let choice = |id: &str| FolderChoice {
        id: id.into(),
        parent: None,
        decision: FolderDecision::Approved {
            workspace: workspace.clone(),
            inherited: false,
            source_scopes: [scope.clone()].into(),
            routes: FolderRoutes::Full { origin: None },
        },
    };
    let mut policy = PolicySnapshot {
        revision: 1,
        choices: [
            ("saved".into(), choice("saved")),
            ("duplicate".into(), choice("duplicate")),
            (
                "sibling".into(),
                FolderChoice {
                    decision: FolderDecision::Excluded,
                    ..choice("sibling")
                },
            ),
        ]
        .into(),
        approvals: vec![Approval {
            id: 1,
            workspace: workspace.clone(),
            source_scope: scope.clone(),
            rule: ApprovalRule::OwnedCwd("saved".into()),
            approved_at_ms: 10,
            folders: ["saved".into()].into(),
        }],
    };
    Queue::set_folder_paths_in(
        &tx,
        &owner,
        &[
            ("saved".into(), path.to_owned()),
            ("duplicate".into(), path.to_owned()),
            ("sibling".into(), PathBuf::from("/example/work")),
        ]
        .into(),
    )
    .unwrap();
    let evidence = SourceEvidence {
        source_scope: scope.clone(),
        read_at_ms: 10,
        activity: Some(Activity {
            id: "activity".into(),
            unix_millis: 10,
            first_read_at_ms: 10,
        }),
        routes: vec![RouteEvidence::OwnedCwd(FolderEvidence {
            folders: vec!["saved".into()],
            checkout_origin: None,
        })],
        routes_complete: true,
    };
    let check = |policy: &PolicySnapshot, expected| {
        assert_eq!(
            unknown_reviewed_folders(&tx, &key, policy, &delivery.folder_proofs, &evidence)
                .unwrap(),
            expected != RetryPermission::Send
        );
        assert_eq!(
            permission(&tx, policy, &delivery, &evidence).unwrap(),
            expected
        );
    };
    check(&policy, RetryPermission::Send);
    if let FolderDecision::Approved { workspace, .. } =
        &mut policy.choices.get_mut("duplicate").unwrap().decision
    {
        workspace.id = "different".into();
    }
    check(&policy, RetryPermission::Revoked);
    policy.choices.get_mut("duplicate").unwrap().decision = FolderDecision::Excluded;
    check(&policy, RetryPermission::Revoked);
}

#[tokio::test]
async fn pause_and_first_request_poll_share_the_writer_lock() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cloud.sqlite");
    let queue = Queue::open(path.clone()).await.unwrap();
    let delivery = test_delivery(temp.path());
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

#[tokio::test]
async fn renewal_recovers_after_eight_sends_and_restart() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().join("cloud.sqlite");
    let queue = Queue::open(path.clone()).await.unwrap();
    let delivery = test_delivery(temp.path());
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let id = delivery.identity.capture_id.clone();
    queue
        .write::<_, QueueError>(move |tx| {
            tx.execute(
                "INSERT INTO sync_transfer_replays
                 (capture_id, attempt, operation, sent, last_sent_at_ms)
                 VALUES (?1, 'legacy', 'renew', 8, ?2)",
                params![id, crate::queue::now_ms()],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    drop(queue);

    let queue = Queue::open(path.clone()).await.unwrap();
    tokio::task::spawn_blocking(move || {
        let guard = queue.dispatch_guard(Arc::new(queue.acquire_owner().unwrap()), false);
        let permit = || guard.permit_recovery(&delivery, None, "renew");
        assert!(matches!(permit(), Err(TransportError::Backpressure)));

        let connection = Connection::open(path).unwrap();
        connection
            .execute(
                "UPDATE sync_transfer_replays SET last_sent_at_ms = ?1
                 WHERE capture_id = ?2 AND attempt = 'legacy' AND operation = 'renew'",
                params![
                    crate::queue::now_ms() - 300_000,
                    delivery.identity.capture_id
                ],
            )
            .unwrap();

        permit().unwrap();
        assert!(matches!(permit(), Err(TransportError::Backpressure)));
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn delivery_wait_survives_selection_refresh_and_revocation() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap();
    let path = directory.join("cloud.sqlite");
    let queue = Queue::open(path.clone()).await.unwrap();
    let selected = test_delivery(&directory);
    let mut revoked = selected.clone();
    revoked.identity.capture_id = "revoked".into();
    revoked.activity_key = "revoked".into();
    queue
        .enqueue(vec![selected.clone(), revoked.clone()])
        .await
        .unwrap();
    let owner_queue = queue.clone();
    let owner = tokio::task::spawn_blocking(move || WorkerOwner {
        database: Arc::new(owner_queue.acquire_owner().unwrap()),
        spool: Arc::new(
            ConcurrentSpool::open(&directory.join("spool"), Limits::default()).unwrap(),
        ),
    })
    .await
    .unwrap();

    let wait = Some(Duration::from_secs(120));
    queue
        .defer(
            &selected.identity.capture_id,
            DeliveryState::Selected,
            Duration::ZERO,
            wait,
            owner.clone(),
        )
        .await
        .unwrap();
    let mut refreshed = selected.clone();
    refreshed.source_version = "refreshed".into();
    let selection = refreshed.encode().unwrap();
    queue
        .write::<_, QueueError>(move |tx| {
            // Refresh an unsent selection and revoke a transfer before its checkpoint.
            tx.execute(
                "UPDATE sync_deliveries SET selection = ?1, ready_at_ms = 0
                 WHERE capture_id = 'test-capture'",
                [selection],
            )?;
            tx.execute(
                "UPDATE sync_deliveries SET state = 'revoked', ready_at_ms = 0
                 WHERE capture_id = 'revoked'",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    queue
        .save_entry(
            QueueEntry {
                identity: revoked.identity,
                state: CaptureState::Queued,
                reservation_id: Some("saved-reservation".into()),
                reservation_request: None,
                upload_attempt: None,
                attempt_retired: false,
                manifest: None,
                upload_plan: None,
                server_status: None,
                completion_submitted: false,
            },
            Duration::ZERO,
            wait,
            true,
            owner.clone(),
            None,
        )
        .await
        .unwrap();
    drop(queue);

    let queue = Queue::open(path).await.unwrap();
    let schedule = queue
        .schedule(
            true,
            None,
            Default::default(),
            now_ms(),
            owner.clone(),
            None,
        )
        .await
        .unwrap();
    assert!(schedule.export.is_none());
    assert!(schedule.transfers.is_empty());
    assert!(schedule.ready_at_ms.unwrap() > now_ms() + 60_000);
    let progress = queue
        .read::<_, QueueError>(move |tx| {
            Queue::upload_progress_in(tx, &selected.service, &selected.identity.account_id)
        })
        .await
        .unwrap();
    assert_eq!(progress.retrying, 1);

    queue
        .confirm_cancelled("revoked", owner.clone())
        .await
        .unwrap();
    let schedule = queue
        .schedule(true, None, Default::default(), now_ms(), owner, None)
        .await
        .unwrap();
    assert!(schedule.export.is_none());
    assert_eq!(schedule.transfers.len(), 1);
    assert_eq!(schedule.transfers[0].state, DeliveryState::Cancelled);
}

#[tokio::test]
async fn malformed_frozen_rows_defer_without_blocking_another_delivery() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().canonicalize().unwrap();
    let queue = Queue::open(directory.join("cloud.sqlite")).await.unwrap();
    let valid = test_delivery(&directory);
    let account = super::owner(&valid);
    let mut bad_selection = valid.clone();
    bad_selection.identity.capture_id = "bad-selection".into();
    bad_selection.activity_key = "bad-selection".into();
    bad_selection.activity_at_ms = 3;
    let mut bad_evidence = valid.clone();
    bad_evidence.identity.capture_id = "bad-evidence".into();
    bad_evidence.activity_key = "bad-evidence".into();
    bad_evidence.activity_at_ms = 2;
    queue
        .enqueue(vec![valid, bad_selection, bad_evidence])
        .await
        .unwrap();

    let owner_queue = queue.clone();
    let owner = tokio::task::spawn_blocking(move || WorkerOwner {
        database: Arc::new(owner_queue.acquire_owner().unwrap()),
        spool: Arc::new(
            ConcurrentSpool::open(&directory.join("spool"), Limits::default()).unwrap(),
        ),
    })
    .await
    .unwrap();
    queue
        .write::<_, QueueError>(|tx| {
            tx.execute_batch(
                "UPDATE sync_deliveries SET state = 'frozen', export_started = 1;
             UPDATE sync_deliveries SET selection = x'21' WHERE capture_id = 'bad-selection';
             INSERT INTO sync_delivery_policy VALUES ('bad-evidence', x'21');",
            )?;
            Ok(())
        })
        .await
        .unwrap();

    let changes = queue.subscribe_changes();
    let first = queue
        .schedule(
            false,
            None,
            Default::default(),
            now_ms(),
            owner.clone(),
            None,
        )
        .await
        .unwrap();
    assert!(first.transfers.is_empty());
    assert!(!changes.has_changed().unwrap());
    assert!(
        first
            .ready_at_ms
            .is_some_and(|deadline| deadline <= now_ms())
    );

    let next = queue
        .schedule(false, None, Default::default(), now_ms(), owner, None)
        .await
        .unwrap();
    assert_eq!(next.transfers.len(), 1);
    assert_eq!(
        next.transfers[0].delivery.identity.capture_id,
        "test-capture"
    );
    let deferred = queue
        .read::<_, QueueError>(|tx| {
            Ok(tx.query_row(
                "SELECT count(*) FROM sync_deliveries LEFT JOIN sync_delivery_policy USING (capture_id)
                 WHERE (capture_id = 'bad-selection' AND selection = x'21'
                     OR capture_id = 'bad-evidence' AND evidence = x'21')
                   AND state = 'frozen' AND export_started = 1 AND spool_released = 0
                   AND failures = 0 AND ready_at_ms > ?1",
                [now_ms()],
                |row| row.get::<_, u32>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(deferred, 2);

    let fenced = queue
        .write(move |tx| {
            let policy = PolicyStore::load(tx, &account)?;
            fence_revoked(tx, &account, &policy)?;
            Ok::<_, PolicyError>(tx.query_row(
                "SELECT count(*) FROM sync_deliveries LEFT JOIN sync_delivery_policy USING (capture_id)
                 WHERE (capture_id = 'bad-selection' AND selection = x'21'
                     OR capture_id = 'bad-evidence' AND evidence = x'21')
                   AND state = 'revoked' AND export_started = 1 AND spool_released = 0",
                [],
                |row| row.get::<_, u32>(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(fenced, 2);
}
