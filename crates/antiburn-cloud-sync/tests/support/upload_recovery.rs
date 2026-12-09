//! Check the upload and queue limits with synthetic sources and loopback HTTP.

use super::*;
use std::io::Write;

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
        if let Some(saved) = queue.status(id).await.unwrap()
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
    tokio::time::timeout(Duration::from_secs(65), await_receipt(&queue, &delivery))
        .await
        .unwrap();
    assert!(start_time.elapsed() >= Duration::from_secs(33));
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(state.put_body_starts, ["slow", "slow", "slow"]);
}

#[tokio::test]
async fn stalled_body_retries_without_blocking_other_lane() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let stalled = large_pi(&tree, &server, "stalled", 2);
    let ready = tree.pi(&server.service, "ready", 1);
    let release = Arc::new(Semaphore::new(0));
    server
        .state
        .lock()
        .unwrap()
        .stalled_bodies
        .insert("stalled".into(), release.clone());
    queue
        .enqueue(vec![stalled.clone(), ready.clone()])
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || {
        server
            .state
            .lock()
            .unwrap()
            .put_body_starts
            .iter()
            .any(|id| id == "stalled")
    })
    .await;
    tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &ready))
        .await
        .unwrap();
    assert!(
        queue
            .status("stalled")
            .await
            .unwrap()
            .unwrap()
            .receipt
            .is_none()
    );
    tokio::time::timeout(Duration::from_secs(30), await_receipt(&queue, &stalled))
        .await
        .unwrap();
    release.add_permits(1);
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 2);
    assert_eq!(
        state
            .put_body_starts
            .iter()
            .filter(|id| *id == "stalled")
            .count(),
        4
    );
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
    queue.read::<_, antiburn_cloud_sync::queue::QueueError>(move |tx| {
        Ok(tx.query_row(
            "SELECT ready_at_ms > 0 AND failures >= ?1 FROM sync_deliveries WHERE capture_id = 'finalize'",
            [failures], |row| row.get(0),
        )?)
    }).await.unwrap()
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
            Arc::new(TestAuthority { online: true }),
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
            Arc::new(TestAuthority { online: true }),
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
async fn paused_receipt_expiry_notifies_without_a_new_request() {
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
    queue.write::<_, antiburn_cloud_sync::policy::PolicyError>(move |tx| {
        Queue::set_paused_in(tx, &owner, true)?;
        tx.execute(
            "UPDATE sync_deliveries SET attempt_expires_at_ms = cast(unixepoch('subsec') * 1000 AS INTEGER) + 400
             WHERE capture_id = 'finalize'", [],
        )?;
        Ok(())
    }).await.unwrap();
    let probes = server.state.lock().unwrap().status_reads.len();
    let mut changes = queue.subscribe_changes();
    tokio::time::timeout(Duration::from_secs(5), changes.changed())
        .await
        .unwrap()
        .unwrap();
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
