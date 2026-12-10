//! Check the upload and queue limits with synthetic sources and loopback HTTP.

use super::*;
use std::{future::poll_fn, io::Write, task::Poll};
use tokio::sync::oneshot;

fn large_pi(tree: &Tree, server: &Loopback, id: &str, order: i64) -> Delivery {
    let small = tree.pi(&server.service, id, order);
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&small.locator.location)
        .unwrap();
    // The Pi header proves ownership. Keep a synthetic, incompressible tail
    // to make the first gzip part a full-size network transfer.
    let mut state = 47_u64;
    let mut block = [0; 64 * 1024];
    for _ in 0..128 {
        for bytes in block.chunks_exact_mut(8) {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            bytes.copy_from_slice(&state.to_le_bytes());
        }
        file.write_all(&block).unwrap();
    }
    drop(file);
    tree.delivery(&server.service, id, order, small.locator)
}

async fn await_receipt(queue: &Queue, delivery: &Delivery) {
    let mut changes = queue.subscribe_changes();
    loop {
        let id = &delivery.identity.capture_id;
        if let Some(saved) = live_delivery_status(queue, id).await
            && saved.spool_released
        {
            let verified = saved.receipt.unwrap();
            assert_eq!(verified.status.identity, delivery.identity);
            assert!(verified.status.integrity_accepted);
            assert_eq!(verified.confirmed_bytes, verified.required_bytes);
            return;
        }
        changes.changed().await.unwrap();
    }
}

/// Capture the last known server and queue states after a milestone fails.
async fn report_upload_failure(
    tree: &Tree,
    server: &Loopback,
    queue: &Queue,
    id: &'static str,
    milestone: &str,
) -> ! {
    let server = server.upload_diagnostics(id);
    let spool = tree.spool();
    let deadline = Duration::from_secs(1);
    let saved = tokio::time::timeout(
        deadline,
        read_live_queue_result(
            async || {
                queue
                    .read(move |tx| {
                        tx.query_row(
                            "SELECT state, failures, ready_at_ms, required_bytes, confirmed_bytes,
                         receipt IS NOT NULL, spool_released
                         FROM sync_deliveries WHERE capture_id = ?1",
                            [id],
                            |row| {
                                Ok((
                                    row.get::<_, String>(0)?,
                                    row.get::<_, u32>(1)?,
                                    row.get::<_, i64>(2)?,
                                    row.get::<_, Option<u64>>(3)?,
                                    row.get::<_, u64>(4)?,
                                    row.get::<_, bool>(5)?,
                                    row.get::<_, bool>(6)?,
                                ))
                            },
                        )
                        .optional()
                        .map_err(QueueError::from)
                    })
                    .await
            },
            QueueError::Unavailable,
        ),
    );
    let directory_status = async |path: PathBuf| {
        tokio::time::timeout(deadline, async {
            tokio::fs::try_exists(path)
                .await
                .map_err(|error| error.kind())
        })
        .await
    };
    let (saved, original, deleting) = tokio::join!(
        saved,
        directory_status(spool.join(id)),
        directory_status(spool.join(format!(".delete-{id}"))),
    );
    panic!(
        "{milestone} ({id})\n{server}\n\
         queue (state, failures, ready_at_ms, required bytes, confirmed bytes, receipt saved, spool released): {saved:?}\n\
         spool directory exists: {original:?}; .delete-{id} exists: {deleting:?}"
    );
}

#[tokio::test]
async fn progressing_full_size_put_at_two_megabits_reaches_integrity_receipt() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = large_pi(&tree, &server, "slow", 1);
    server
        .state
        .lock()
        .unwrap()
        .slow_bodies
        .insert("slow".into());
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let start_time = tokio::time::Instant::now();
    if tokio::time::timeout(Duration::from_secs(65), await_receipt(&queue, &delivery))
        .await
        .is_err()
    {
        report_upload_failure(
            &tree,
            &server,
            &queue,
            "slow",
            "the paced upload did not finish",
        )
        .await;
    }
    assert!(start_time.elapsed() >= Duration::from_secs(33));
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(
        state.put_body_starts().collect::<Vec<_>>(),
        ["slow", "slow", "slow"]
    );
}

#[tokio::test]
async fn stalled_body_retries_without_blocking_other_lane() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let stalled = large_pi(&tree, &server, "stalled", 2);
    let ready = tree.pi(&server.service, "ready", 1);
    let first_body_stalled = server.stall_first_put_body("stalled");
    queue.enqueue(vec![stalled.clone()]).await.unwrap();
    let (stop, mut worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    let stalled_body_starts = || {
        server
            .state
            .lock()
            .unwrap()
            .put_body_starts()
            .filter(|id| *id == "stalled")
            .count()
    };
    let verify_uploads = async {
        if !matches!(
            tokio::time::timeout(Duration::from_secs(30), first_body_stalled).await,
            Ok(Ok(()))
        ) {
            return Err(("stalled", "first PUT did not reach the body stall"));
        }
        let retry_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
        if tokio::time::timeout(Duration::from_secs(10), async {
            queue.enqueue(vec![ready.clone()]).await.unwrap();
            await_receipt(&queue, &ready).await;
        })
        .await
        .is_err()
        {
            return Err((
                "ready",
                "the other lane did not complete while the first PUT was stalled",
            ));
        }
        assert_eq!(
            read_live_queue(
                async || test_failures(&queue, "stalled").await,
                QueueError::Unavailable,
            )
            .await,
            0
        );
        assert_eq!(
            stalled_body_starts(),
            1,
            "the other lane must finish before the retry"
        );
        assert!(
            live_delivery_status(&queue, "stalled")
                .await
                .unwrap()
                .receipt
                .is_none()
        );

        // Start the receipt deadline when the retried request reaches storage.
        if tokio::time::timeout_at(retry_deadline, async {
            while stalled_body_starts() == 1 {
                server.check();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .is_err()
        {
            return Err(("stalled", "the stalled PUT did not retry"));
        }
        if tokio::time::timeout(Duration::from_secs(30), await_receipt(&queue, &stalled))
            .await
            .is_err()
        {
            return Err((
                "stalled",
                "the retried upload did not save its integrity receipt and release its spool",
            ));
        }
        Ok(())
    };
    let result = tokio::select! {
        result = &mut worker => Err(("stalled", format!("upload worker stopped before both receipts: {result:?}"))),
        result = verify_uploads => result.map_err(|(id, message)| (id, message.to_owned())),
    };
    if let Err((id, message)) = result {
        report_upload_failure(&tree, &server, &queue, id, &message).await;
    }
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(stalled_body_starts(), 4);
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 2);
    assert_eq!(
        state.put_order.iter().filter(|id| *id == "stalled").count(),
        3
    );
}

/// Make a saved retry due without restarting the worker or sleeping for its
/// exponential delays. Leave the replay budget intact unless the test advances
/// its saved send time as well.
async fn advance_retry(queue: &Queue, advance_send_time: bool) {
    queue.write::<_, antiburn_cloud_sync::queue::QueueError>(move |tx| {
        tx.execute("UPDATE sync_deliveries SET ready_at_ms = 0 WHERE capture_id = 'finalize'", [])?;
        if advance_send_time {
            tx.execute(
                "UPDATE sync_transfer_replays SET last_sent_at_ms = 0 WHERE capture_id = 'finalize'",
                [],
            )?;
        }
        Ok(())
    }).await.unwrap();
}

async fn retry_is_parked(queue: &Queue, failures: i64) -> bool {
    read_live_queue(
        async || {
            queue.read(move |tx| {
                Ok(tx.query_row(
                    "SELECT ready_at_ms > 0 AND failures >= ?1 FROM sync_deliveries WHERE capture_id = 'finalize'",
                    [failures], |row| row.get(0),
                )?)
            }).await
        },
        QueueError::Unavailable,
    )
    .await
}

#[tokio::test]
async fn legacy_finalization_budget_survives_restart_and_allows_later_exact_replay() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().failed_finalizations = 8;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "finalize", 1);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    for sends in 1..=8 {
        until(async || retry_is_parked(&queue, sends).await).await;
        assert_eq!(
            server.state.lock().unwrap().finalizations.len(),
            sends as usize
        );
        if sends < 8 {
            advance_retry(&queue, true).await;
        }
    }
    let saved_chunk = fs::read(tree.spool().join("finalize/chunk-transcript-00000.gz")).unwrap();
    fs::remove_file(&delivery.locator.location).unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    // A status probe after restart does not reset the finalization budget.
    let probes = server.state.lock().unwrap().status_reads.len();
    advance_retry(&queue, false).await;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until(async || retry_is_parked(&queue, 9).await).await;
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.status_reads.len(), probes + 1);
        assert_eq!(state.finalizations.len(), 8);
    }
    assert_eq!(
        fs::read(tree.spool().join("finalize/chunk-transcript-00000.gz")).unwrap(),
        saved_chunk
    );
    advance_retry(&queue, true).await;
    tokio::time::timeout(Duration::from_secs(5), await_receipt(&queue, &delivery))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(state.manifests, 1);
    assert_eq!(state.put_order, ["finalize", "finalize"]);
    assert_eq!(state.finalization_requests.len(), 9);
    assert!(
        state
            .finalization_requests
            .windows(2)
            .all(|pair| pair[0] == pair[1])
    );
}

#[tokio::test]
async fn pending_expired_attempt_replays_only_an_unconfirmed_finalize() {
    for submitted in [false, true] {
        let tree = Tree::new();
        let server = Loopback::start().await;
        {
            let mut state = server.state.lock().unwrap();
            state.lose_first_finalization = !submitted;
            state.pending_first_finalization = submitted;
        }
        let queue = Queue::open(tree.db_path()).await.unwrap();
        let delivery = tree.pi(&server.service, "finalize", 1);
        queue.enqueue(vec![delivery.clone()]).await.unwrap();
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        until(async || retry_is_parked(&queue, 1).await).await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();

        // The first status reply with attempt headers arrives after expiry.
        server.state.lock().unwrap().attempt_expires_at = Some("2025-01-01T00:00:00Z".into());
        advance_retry(&queue, false).await;
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, Providers::new(), true)
                .await,
        );
        if submitted {
            until(async || retry_is_parked(&queue, 1).await).await;
            assert_eq!(server.state.lock().unwrap().finalizations.len(), 1);
            assert!(
                live_delivery_status(&queue, "finalize")
                    .await
                    .unwrap()
                    .receipt
                    .is_none()
            );
            server.accept_integrity("finalize");
            advance_retry(&queue, false).await;
        }
        tokio::time::timeout(Duration::from_secs(5), await_receipt(&queue, &delivery))
            .await
            .unwrap();
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let state = server.state.lock().unwrap();
        assert_eq!(
            state.finalization_requests.len(),
            if submitted { 1 } else { 2 }
        );
        assert!(
            state
                .finalization_requests
                .windows(2)
                .all(|pair| pair[0] == pair[1])
        );
        assert_eq!(state.reserves.len(), 1);
        assert_eq!(state.manifests, 1);
        assert_eq!(state.renewals, 0);
        assert_eq!(state.put_order, ["finalize", "finalize"]);
    }
}

#[tokio::test]
async fn full_spool_waits_without_reopening_sources_and_wakes_newest_on_release() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let release = server.stall_first_put("held");
    let calls = Arc::new(AtomicUsize::new(0));
    let mut providers = providers();
    providers.insert(
        CaptureSourceKind::PiJsonl,
        Arc::new(CountProvider {
            calls: calls.clone(),
        }),
    );
    let limits = Limits {
        queue_entries: 1,
        ..Limits::default()
    };
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        limits,
        providers,
        HttpTransportFactory::new(
            server.service.clone(),
            Arc::new(TestAuthority {
                online: true,
                malformed_manifest_authorized: None,
            }),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let held = tree.pi(&server.service, "held", 1);
    let pending = tree.pi(&server.service, "pending", 3);
    queue.enqueue(vec![held.clone()]).await.unwrap();
    let (stop, worker) = start(runtime);
    until(async || server.state.lock().unwrap().in_flight == 1).await;
    for first in (0..1000).step_by(64) {
        queue
            .enqueue(
                (first..(first + 64).min(1000))
                    .map(|order| {
                        let mut delivery = pending.clone();
                        let id = format!("pending-{order}");
                        delivery.activity_key = id.clone();
                        delivery.identity.capture_id = id;
                        delivery.activity_at_ms += order;
                        delivery
                    })
                    .collect(),
            )
            .await
            .unwrap();
    }
    tokio::time::sleep(Duration::from_millis(250)).await;
    assert_eq!(calls.load(Ordering::Relaxed), 1);
    assert_eq!(server.state.lock().unwrap().capabilities, 1);
    let newest = server.stall_first_put("pending-999");
    release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), await_receipt(&queue, &held))
        .await
        .unwrap();
    until(async || {
        server
            .state
            .lock()
            .unwrap()
            .put_order
            .iter()
            .any(|id| id == "pending-999")
    })
    .await;
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.reserves.len(), 2);
        assert_eq!(state.reserves[1].0.identity.capture_id, "pending-999");
    }
    assert_eq!(calls.load(Ordering::Relaxed), 2);
    stop.send(true).unwrap();
    newest.add_permits(1);
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn a_capture_that_exceeds_the_spool_budget_yields_to_a_smaller_capture() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let large = large_pi(&tree, &server, "over-budget", 2);
    let small = tree.pi(&server.service, "fits", 1);
    let limits = Limits {
        spool_bytes: 2 * 1024 * 1024,
        ..Limits::default()
    };
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        limits,
        providers(),
        HttpTransportFactory::new(
            server.service.clone(),
            Arc::new(TestAuthority {
                online: true,
                malformed_manifest_authorized: None,
            }),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    queue.enqueue(vec![large, small.clone()]).await.unwrap();
    let (stop, worker) = start(runtime);
    tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &small))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(state.reserves[0].0.identity, small.identity);
}

#[tokio::test]
async fn unchanged_integrity_checks_back_off_without_losing_confirmed_bytes() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().hold_integrity = true;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "finalize", 1);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );

    until(async || retry_is_parked(&queue, 1).await).await;
    let initial_probes = server.state.lock().unwrap().status_reads.len();
    let mut elapsed = 0;
    for poll in 1..=15 {
        let remaining_ms = queue
            .read::<_, antiburn_cloud_sync::queue::QueueError>(|tx| {
                Ok(tx.query_row(
                    "SELECT ready_at_ms - unixepoch('subsec') * 1000 FROM sync_deliveries
                 WHERE capture_id = 'finalize' AND confirmed_bytes > 0
                   AND confirmed_bytes = required_bytes AND receipt IS NULL",
                    [],
                    |row| row.get::<_, f64>(0),
                )?)
            })
            .await
            .unwrap();
        elapsed += remaining_ms.round() as i64;
        if elapsed >= 600_000 {
            break;
        }
        advance_retry(&queue, true).await;
        until(async || retry_is_parked(&queue, poll + 1).await).await;
    }
    assert!(elapsed >= 600_000);
    let pending_probes = server.state.lock().unwrap().status_reads.len() - initial_probes;
    assert_eq!(
        pending_probes, 8,
        "status probes after the initial poll across ten minutes"
    );
    server.accept_integrity("finalize");
    advance_retry(&queue, true).await;
    tokio::time::timeout(Duration::from_secs(5), await_receipt(&queue, &delivery))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn paused_receipt_expiry_during_a_queue_read_still_notifies() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().hold_integrity = true;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "finalize", 1);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || retry_is_parked(&queue, 1).await).await;
    let owner = antiburn_cloud_sync::policy::PolicyOwner {
        issuer: delivery.service.issuer.clone(),
        resource: delivery.service.resource.clone(),
        account_id: delivery.identity.account_id.clone(),
    };
    let (writing, write_started) = oneshot::channel();
    let (commit, commit_allowed) = oneshot::channel();
    let write_queue = queue.clone();
    let write = tokio::spawn(async move {
        write_queue.write::<_, antiburn_cloud_sync::policy::PolicyError>(move |tx| {
            Queue::set_paused_in(tx, &owner, true)?;
            writing.send(()).unwrap();
            commit_allowed.blocking_recv().unwrap();
            tx.execute(
                "UPDATE sync_deliveries SET attempt_expires_at_ms = cast(unixepoch('subsec') * 1000 AS INTEGER) + 400
                 WHERE capture_id = 'finalize'", [],
            )?;
            Ok(())
        }).await.unwrap();
    });
    write_started.await.unwrap();

    // Queue this reader ahead of the worker's commit wake. The worker cannot
    // see the new deadline until the receipt has already expired.
    let (observed, observed_before_expiry) = oneshot::channel();
    let (release, release_read) = oneshot::channel();
    let service = delivery.service.clone();
    let account = delivery.identity.account_id.clone();
    let read = queue.read::<_, antiburn_cloud_sync::queue::QueueError>(move |tx| {
        observed
            .send(Queue::outstanding_in(tx, &service, &account)?)
            .unwrap();
        release_read.blocking_recv().unwrap();
        Ok(())
    });
    tokio::pin!(read);
    poll_fn(|cx| {
        assert!(read.as_mut().poll(cx).is_pending());
        Poll::Ready(())
    })
    .await;
    commit.send(()).unwrap();

    let probes = server.state.lock().unwrap().status_reads.len();
    let wait_for_expiry = async {
        write.await.unwrap();
        let confirmed = observed_before_expiry.await.unwrap();
        assert_eq!(
            (confirmed.measured_uploads, confirmed.measured_bytes),
            (1, 0)
        );
        let mut changes = queue.subscribe_changes();
        tokio::time::sleep(Duration::from_millis(450)).await;
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), changes.changed())
            .await
            .unwrap()
            .unwrap();
    };
    let (result, ()) = tokio::join!(read, wait_for_expiry);
    result.unwrap();
    let bytes = queue
        .read::<_, antiburn_cloud_sync::queue::QueueError>(move |tx| {
            Queue::outstanding_in(tx, &delivery.service, &delivery.identity.account_id)
        })
        .await
        .unwrap()
        .measured_bytes;
    assert!(
        bytes > 0,
        "expired receipts must no longer count as uploaded bytes"
    );
    assert_eq!(server.state.lock().unwrap().status_reads.len(), probes);
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
}

#[tokio::test]
async fn receipt_expiry_notifies_while_a_claim_delays_spool_retirement() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let held = tree.pi(&server.service, "held", 1);
    let later = tree.pi(&server.service, "later-expiry", 2);
    let waiting = tree.pi(&server.service, "waiting", 3);
    let release = Arc::new(Semaphore::new(0));
    let runtime = tree
        .open(queue.clone(), &server.service, providers(), true)
        .await;
    let expiry = time::OffsetDateTime::now_utc() + time::Duration::seconds(5);
    {
        let mut state = server.state.lock().unwrap();
        state.attempt_expires_at = Some(format!(
            "{}T{:02}:{:02}:{:02}Z",
            expiry.date(),
            expiry.hour(),
            expiry.minute(),
            expiry.second(),
        ));
        state
            .stalled_finalizations
            .insert("held".into(), release.clone());
    }
    queue.enqueue(vec![held.clone()]).await.unwrap();
    let (stop, worker) = start(runtime);
    until_checked(&server, async || {
        server.state.lock().unwrap().finalizations == ["held"]
    })
    .await;

    // Keep a second credit deadline in SQLite. The held claim has the first
    // deadline in both SQLite and the spool.
    let first_bytes: u64 = queue
        .write::<_, QueueError>(move |tx| {
            let (deadline, confirmed): (i64, u64) = tx.query_row(
                "SELECT attempt_expires_at_ms, confirmed_bytes FROM sync_deliveries
                 WHERE capture_id = 'held'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert!(deadline > 0 && confirmed > 0);
            Queue::enqueue_in(tx, vec![later, waiting])?;
            tx.execute(
                "UPDATE sync_deliveries SET state = 'frozen', required_bytes = 100,
                     confirmed_bytes = 100, attempt_expires_at_ms = ?1, ready_at_ms = ?2
                 WHERE capture_id = 'later-expiry'",
                rusqlite::params![deadline + 1_500, i64::MAX],
            )?;
            tx.execute(
                "UPDATE sync_deliveries SET ready_at_ms = ?1 WHERE capture_id = 'waiting'",
                [deadline + 500],
            )?;
            Ok(confirmed)
        })
        .await
        .unwrap();

    let mut changes = queue.subscribe_changes();
    let notifications = tokio::time::timeout(Duration::from_secs(9), async {
        for expected_bytes in [first_bytes, first_bytes + 100] {
            loop {
                // Wait for the worker to notify before reading. A read can
                // retire credit on its own.
                changes.changed().await.unwrap();
                let service = held.service.clone();
                let account = held.identity.account_id.clone();
                let counts = queue
                    .read::<_, QueueError>(move |tx| Queue::outstanding_in(tx, &service, &account))
                    .await
                    .unwrap();
                if counts.measured_bytes >= expected_bytes {
                    assert_eq!(counts.measured_bytes, expected_bytes);
                    break;
                }
            }
        }
    })
    .await;
    let reserves = server.state.lock().unwrap().reserves.len();
    stop.send(true).unwrap();
    release.add_permits(1);
    worker.await.unwrap().unwrap();
    notifications.expect("worker did not notify at both receipt deadlines");
    assert_eq!(reserves, 1);
}

#[tokio::test]
async fn failed_export_does_not_delay_a_revoked_claim() {
    use antiburn_cloud_sync::queue::QueueError;

    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "export-waits", 1);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    queue
        .write::<_, QueueError>(|tx| {
            tx.execute("UPDATE sync_deliveries SET failures = 8", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let waiting = Arc::new(AtomicBool::new(false));
    let release = Arc::new(Semaphore::new(0));
    let mut providers = providers();
    providers.insert(
        CaptureSourceKind::PiJsonl,
        Arc::new(GatedProvider {
            waiting: waiting.clone(),
            release: release.clone(),
        }),
    );
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers, true)
            .await,
    );
    until(async || waiting.load(Ordering::Acquire)).await;
    queue
        .write::<_, QueueError>(|tx| {
            tx.execute(
                "UPDATE sync_deliveries SET state = 'revoked', ready_at_ms = 0",
                [],
            )?;
            Ok(())
        })
        .await
        .unwrap();
    fs::remove_file(delivery.locator.location).unwrap();
    release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(5), async {
        let mut changes = queue.subscribe_changes();
        while !released(&queue, "export-waits").await {
            changes.changed().await.unwrap();
        }
    })
    .await
    .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        queue.status("export-waits").await.unwrap().unwrap().state,
        DeliveryState::Cancelled
    );
    assert!(server.state.lock().unwrap().reserves.is_empty());
}
