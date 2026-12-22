//! Check the upload and queue limits with synthetic sources and loopback HTTP.

use super::*;
use std::io::Write;
use tokio::sync::oneshot;

#[path = "upload_benchmark_integration_tests.rs"]
mod upload_benchmark;

pub(super) const ATTEMPT: (&str, &str) = (
    "00000000-0000-4000-8000-000000000001",
    "2099-01-01T00:00:00Z",
);

/// Report HTTP bodies only. The stalled connection stays open during recovery.
fn report_transfer(state: &loopback::State, elapsed: Duration, partial_bytes: u64) -> [usize; 7] {
    let counts = [
        state.capabilities,
        state.reserves.len(),
        state.manifests,
        state.part_grants,
        state.put_body_starts.len(),
        state.finalizations.len(),
        state.status_reads.len(),
    ];
    let requests = state.control_requests + state.put_body_starts.len();
    assert_eq!(requests, counts.iter().sum::<usize>());
    assert_eq!(
        state.put_body_bytes,
        state.put_bytes.values().sum::<u64>() + partial_bytes
    );
    eprintln!(
        "rtt_ms={} elapsed_ms={} requests={requests} peak_requests={} attempt_bound={} \
         [capabilities,reserve,manifest,grant,put,finalize,status]={counts:?} \
         control_body_bytes={} put_body_bytes={} partial_put_bytes={partial_bytes} response_body_bytes={}",
        state.round_trip.as_millis(),
        elapsed.as_millis(),
        state.peak_requests,
        state.attempt.is_some(),
        state.control_body_bytes,
        state.put_body_bytes,
        state.response_body_bytes,
    );
    counts
}

async fn wait_for_status_hold(queue: &Queue, server: &Loopback, id: &'static str) {
    until_checked(server, async || {
        live_delivery_status(queue, id)
            .await
            .is_some_and(|status| status.request_held)
    })
    .await;
}

#[tokio::test]
#[ignore = "Measures loopback HTTP latency with large synthetic captures"]
async fn capture_route_counts_at_fixed_round_trip_times() {
    use antiburn_cloud_capture::CHUNK_BYTES;
    for delay in [20, 100, 200] {
        for (uploads, bound) in [0_usize, 1, 2, 16, 32]
            .into_iter()
            .flat_map(|n| [(n, false), (n, true)])
        {
            let server = Loopback::start().await;
            let id = "timing";
            let (tree, mut delivery) = test_pi(&server.service, id, 1).await;
            if uploads > 2 {
                let file = tokio::fs::OpenOptions::new()
                    .write(true)
                    .open(&delivery.locator.location)
                    .await
                    .unwrap();
                file.set_len((uploads as u64 - 2) * CHUNK_BYTES + 1024)
                    .await
                    .unwrap();
                drop(file);
                delivery = tree.delivery(&server.service, id, 1, delivery.locator);
            }
            {
                let mut state = server.state.lock().unwrap();
                state.round_trip = Duration::from_millis(delay);
                state.limit = Some(512 * 1024 * 1024);
                state.attempt = bound.then_some(ATTEMPT);
                state.reuse.all = uploads == 0;
                if uploads == 1 {
                    state.reuse.keys.insert(chunk("capture-metadata", 0));
                }
            }
            let queue = Queue::open(tree.db_path()).await.unwrap();
            queue.enqueue(vec![delivery.clone()]).await.unwrap();
            let runtime = tree
                .open(queue.clone(), &server.service, providers(), true)
                .await;
            let started = tokio::time::Instant::now();
            let (stop, worker) = start(runtime);
            tokio::time::timeout(Duration::from_secs(180), await_receipt(&queue, &delivery))
                .await
                .unwrap();
            let elapsed = started.elapsed();
            stop.send(true).unwrap();
            worker.await.unwrap().unwrap();
            server.check();
            let state = server.state.lock().unwrap();
            let counts = report_transfer(&state, elapsed, 0);
            assert_eq!(state.put_order.len(), uploads);
            let preflights = if bound { uploads.div_ceil(2) } else { uploads }.max(1);
            assert_eq!(
                counts,
                [1, 1, 1, uploads, uploads, 1, preflights + uploads + 1]
            );
        }
    }
}

#[tokio::test]
async fn first_receipt_resets_backoff_and_credits_bytes_during_the_second_put() {
    let server = Loopback::start().await;
    let id = "finalize";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    {
        let mut state = server.state.lock().unwrap();
        state.attempt = Some(ATTEMPT);
        state.refuse_put = true;
    }
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    for failures in 1..=8 {
        if failures > 1 {
            advance_retry(&queue, false).await;
        }
        until_checked(&server, async || retry_is_parked(&queue, failures).await).await;
    }

    server.state.lock().unwrap().refuse_put = false;
    let first = server.stall_first_put(id);
    let second = server.stall_first_put(loopback::ANY_CAPTURE);
    advance_retry(&queue, false).await;
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    assert_eq!(test_failures(&queue, id).await.unwrap(), 8);
    first.add_permits(1);
    until_checked(&server, async || {
        let state = server.state.lock().unwrap();
        state.put_order.len() == 10 && state.in_flight == 1
    })
    .await;
    let first_bytes = {
        let mut state = server.state.lock().unwrap();
        assert_eq!(
            state.probes_before_grant[9],
            state.probes_before_grant[8] + 1
        );
        state.refuse_put = true;
        let (_, chunk) = state.manifest(id).chunks().next().unwrap();
        chunk.compressed_bytes
    };
    let (failures, confirmed, required) = queue
        .read::<_, QueueError>(|tx| {
            Ok(tx.query_row(
                "SELECT failures, confirmed_bytes, required_bytes FROM sync_deliveries
             WHERE capture_id = 'finalize' AND receipt IS NULL",
                [],
                |row| {
                    Ok((
                        row.get::<_, u32>(0)?,
                        row.get::<_, u64>(1)?,
                        row.get::<_, u64>(2)?,
                    ))
                },
            )?)
        })
        .await
        .unwrap();
    assert_eq!((failures, confirmed), (0, first_bytes));
    assert!(confirmed > 0 && confirmed < required);

    // Stop new claims so the retry deadline stays available for inspection.
    stop.send(true).unwrap();
    second.add_permits(1);
    worker.await.unwrap().unwrap();
    let (failures, remaining_ms) = queue
        .read::<_, QueueError>(|tx| {
            Ok(tx.query_row(
                "SELECT failures, ready_at_ms - cast(unixepoch('subsec') * 1000 AS INTEGER)
             FROM sync_deliveries WHERE capture_id = 'finalize' AND receipt IS NULL",
                [],
                |row| Ok((row.get::<_, u32>(0)?, row.get::<_, i64>(1)?)),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(failures, 1);
    assert!(remaining_ms <= 2001, "retry delayed by {remaining_ms} ms");

    server.state.lock().unwrap().refuse_put = false;
    advance_retry(&queue, false).await;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &delivery))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.put_order.len(), 11);
    assert_eq!(state.finalizations.len(), 1);
}

#[tokio::test]
async fn revocation_during_second_grant_prevents_put_and_finalization() {
    let server = Loopback::start().await;
    let id = "revoked-pair";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    server.state.lock().unwrap().attempt = Some(ATTEMPT);
    let first = server.stall_first_put(id);
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    let grant = Arc::new(Semaphore::new(0));
    server.state.lock().unwrap().stalled_part_grant = Some(grant.clone());
    first.add_permits(1);
    until_checked(&server, async || {
        server.state.lock().unwrap().part_grants == 2
    })
    .await;
    revoke_test_delivery(&queue, id).await;
    grant.add_permits(1);
    until_checked(&server, async || released(&queue, id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.probes_before_grant, [1, 2]);
    assert_eq!(state.put_body_starts, [id]);
    assert!(state.finalizations.is_empty());
    assert_eq!(state.confirmed_cancellations, [id]);
}

#[tokio::test]
async fn replacement_during_confirmation_requires_readback_and_a_fresh_turn() {
    let server = Loopback::start().await;
    let id = "replacement";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let release = server.stall_first_put(id);
    server.state.lock().unwrap().attempt = Some(ATTEMPT);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    server.state.lock().unwrap().attempt = Some((
        "00000000-0000-4000-8000-000000000002",
        "2099-01-02T00:00:00Z",
    ));
    release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &delivery))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.manifests, 2);
    assert_eq!(state.probes_before_grant, [1, 4]);
    assert_eq!(state.put_order.len(), 2);
    assert_eq!(state.finalizations.len(), 1);
}

#[tokio::test]
async fn invalid_confirmation_cannot_authorize_the_second_grant() {
    let server = Loopback::start().await;
    let id = "finalize";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let release = server.stall_first_put(id);
    server.state.lock().unwrap().attempt = Some(ATTEMPT);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    server.state.lock().unwrap().malformed_first_status = true;
    release.add_permits(1);
    until_checked(&server, async || retry_is_parked(&queue, 1).await).await;
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.status_reads.len(), 2);
        assert_eq!(state.part_grants, 1);
        assert!(state.finalizations.is_empty());
    }
    advance_retry(&queue, false).await;
    tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &delivery))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.probes_before_grant, [1, 3]);
    assert_eq!(state.put_order.len(), 2);
}

#[tokio::test]
async fn a_busy_slot_does_not_force_another_upload_to_repeat_its_preflight() {
    let server = Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        state.attempt = Some(ATTEMPT);
        state.keep_alive = true;
    }
    let tree = Tree::new();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let newer = tree.pi(&server.service, "newer", 2);
    let smaller = tree.pi(&server.service, "smaller", 1);
    let release = server.stall_first_put("newer");
    queue.enqueue(vec![newer.clone()]).await.unwrap();
    let runtime = tree
        .open(queue.clone(), &server.service, providers(), true)
        .await;
    let (stop, worker) = start(runtime);
    until_checked(&server, async || {
        server.state.lock().unwrap().in_flight == 1
    })
    .await;
    queue.enqueue(vec![smaller.clone()]).await.unwrap();
    tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &smaller))
        .await
        .unwrap();
    release.add_permits(1);
    tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &newer))
        .await
        .unwrap();
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    server.check();
    let state = server.state.lock().unwrap();
    assert_eq!(state.peak_puts, 2);
    assert_eq!(state.put_order, ["newer", "smaller", "smaller", "newer"]);
    assert_eq!(state.status_reads.len(), 8);
    assert!(state.connections < state.request_count);
}

#[tokio::test]
async fn only_a_bound_confirmation_skips_the_next_preflight() {
    for (attempt, probes) in [(None, [1, 3]), (Some(ATTEMPT), [1, 2])] {
        let server = Loopback::start().await;
        server.state.lock().unwrap().attempt = attempt;
        let (tree, delivery) = test_pi(&server.service, "pair", 1).await;
        let queue = Queue::open(tree.db_path()).await.unwrap();
        queue.enqueue(vec![delivery.clone()]).await.unwrap();
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &delivery))
            .await
            .unwrap();
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let state = server.state.lock().unwrap();
        assert_eq!(state.probes_before_grant, probes);
        assert_eq!(state.status_reads.len(), probes[1] + 2);
        assert_eq!(state.put_order.len(), 2);
        assert_eq!(state.finalizations.len(), 1);
    }
}

#[tokio::test]
async fn restart_rechecks_status_after_confirmed_or_uncertain_put() {
    for lost in [false, true] {
        let server = Loopback::start().await;
        let id = "finalize";
        let (tree, delivery) = test_pi(&server.service, id, 1).await;
        let queue = Queue::open(tree.db_path()).await.unwrap();
        let release = server.stall_first_put(id);
        {
            let mut state = server.state.lock().unwrap();
            state.attempt = Some(ATTEMPT);
            state.lose_put_reply = lost;
        }
        queue.enqueue(vec![delivery.clone()]).await.unwrap();
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        until_checked(&server, async || {
            server.state.lock().unwrap().in_flight == 1
        })
        .await;
        stop.send(true).unwrap();
        release.add_permits(1);
        worker.await.unwrap().unwrap();
        let probes = if lost { 1 } else { 2 };
        {
            let state = server.state.lock().unwrap();
            assert_eq!(state.status_reads.len(), probes);
            assert_eq!(state.part_grants, 1);
            assert!(state.finalizations.is_empty());
        }
        advance_retry(&queue, false).await;
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, Providers::new(), true)
                .await,
        );
        tokio::time::timeout(Duration::from_secs(10), await_receipt(&queue, &delivery))
            .await
            .unwrap();
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let state = server.state.lock().unwrap();
        assert_eq!(state.probes_before_grant, [1, probes + 1]);
        assert_eq!(state.put_order.len(), 2);
        assert_eq!(state.finalizations.len(), 1);
    }
}

#[tokio::test]
async fn refused_status_keeps_the_same_capture_while_another_destination_finishes() {
    let server = Loopback::start().await;
    let id = "held-team";
    let (tree, delivery) = test_pi(&server.service, id, 2).await;
    server.state.lock().unwrap().reject_status.insert(id.into());
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    wait_for_status_hold(&queue, &server, id).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    let queue = Queue::open(tree.db_path()).await.unwrap();
    let healthy = tree.delivery(&server.service, "healthy", 1, delivery.locator.clone());
    queue.enqueue(vec![healthy]).await.unwrap();
    queue
        .write::<_, QueueError>(|tx| {
            tx.execute("UPDATE sync_deliveries SET ready_at_ms = 0", [])?;
            Ok(())
        })
        .await
        .unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, "healthy").await).await;
    assert!(
        tokio::fs::try_exists(
            tree.spool()
                .join(id)
                .join("chunk-capture-metadata-00000.gz")
        )
        .await
        .unwrap()
    );
    {
        let mut state = server.state.lock().unwrap();
        assert_eq!(state.status_reads.iter().filter(|s| *s == id).count(), 1);
        assert_eq!(
            state
                .status_reads
                .iter()
                .filter(|s| *s == "healthy")
                .count(),
            5
        );
        assert!(state.cancellations.is_empty());
        state.reject_status.clear();
    }
    let mut wrong = delivery.identity.clone();
    wrong.destination_id = "synthetic-personal".into();
    assert_eq!(
        queue.retry_held_request(wrong).await,
        Err(QueueError::InvalidState)
    );
    assert!(
        queue
            .retry_held_request(delivery.identity.clone())
            .await
            .unwrap()
    );
    until_checked(&server, async || released(&queue, id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        live_delivery_status(&queue, id)
            .await
            .unwrap()
            .receipt
            .unwrap()
            .status
            .identity,
        delivery.identity
    );
    assert_eq!(server.state.lock().unwrap().reserves.len(), 2);
}

#[tokio::test]
async fn revoked_status_refusal_keeps_bytes_across_pending_and_lost_cancellation_replies() {
    let server = Loopback::start().await;
    let id = "finalize";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    {
        let mut state = server.state.lock().unwrap();
        state.hold_integrity = true;
        state.pending_first_cancel = true;
        state.lose_first_cancel = true;
    }
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        !server.state.lock().unwrap().finalizations.is_empty()
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let probes = server.state.lock().unwrap().status_reads.len();
    server.state.lock().unwrap().reject_after_finalize = true;
    revoke_test_delivery(&queue, id).await;
    for count in 1..=3 {
        advance_retry(&queue, false).await;
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, Providers::new(), true)
                .await,
        );
        if count < 3 {
            until_checked(&server, async || {
                server.state.lock().unwrap().cancellations.len() == count
            })
            .await;
        } else {
            until_checked(&server, async || released(&queue, id).await).await;
        }
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        assert_eq!(
            tokio::fs::try_exists(tree.spool().join(id).join("record.json"))
                .await
                .unwrap(),
            count < 3
        );
        assert_eq!(server.state.lock().unwrap().status_reads.len(), probes + 1);
    }
    assert_eq!(
        live_delivery_status(&queue, id).await.unwrap().state,
        DeliveryState::Cancelled
    );
    assert_eq!(
        server.state.lock().unwrap().confirmed_cancellations,
        [id, id]
    );
}

#[tokio::test]
async fn acceptance_after_refused_status_wins_a_cancellation_conflict() {
    let server = Loopback::start().await;
    let id = "accepted";
    let (tree, delivery) = test_pi(&server.service, id, 1).await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    {
        let mut state = server.state.lock().unwrap();
        state.malformed_first_status = true;
        state.reject_after_finalize = true;
        state.hold_integrity = true;
    }
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    wait_for_status_hold(&queue, &server, id).await;
    server.accept_integrity(id);
    server.state.lock().unwrap().reject_after_finalize = false;
    revoke_test_delivery(&queue, id).await;
    until_checked(&server, async || released(&queue, id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        live_delivery_status(&queue, id)
            .await
            .unwrap()
            .receipt
            .unwrap()
            .status
            .identity,
        delivery.identity
    );
    let state = server.state.lock().unwrap();
    assert_eq!(state.cancellations, [id]);
    assert!(state.confirmed_cancellations.is_empty());
    assert_eq!(state.reserves.len(), 1);
}

fn large_pi(tree: &Tree, server: &Loopback, id: &str, order: i64) -> Delivery {
    padded_pi(tree, server, id, order, 1)
}

fn padded_pi(tree: &Tree, server: &Loopback, id: &str, order: i64, parts: usize) -> Delivery {
    let small = tree.pi(&server.service, id, order);
    let mut file = fs::OpenOptions::new()
        .append(true)
        .open(&small.locator.location)
        .unwrap();
    // The Pi header proves ownership. Keep a synthetic, incompressible tail
    // to make the first gzip part a full-size network transfer.
    let mut state = 47_u64;
    let mut block = [0; 64 * 1024];
    for _ in 0..128 * parts {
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
    let elapsed = start_time.elapsed();
    assert!(elapsed >= Duration::from_secs(33));
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(state.put_body_starts, ["slow", "slow", "slow"]);
    report_transfer(&state, elapsed, 0);
}

#[tokio::test]
async fn stalled_body_retries_without_blocking_other_lane() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let stalled = large_pi(&tree, &server, "stalled", 2);
    let ready = tree.pi(&server.service, "ready", 1);
    let (signal, first_body_stalled) = oneshot::channel();
    server
        .state
        .lock()
        .unwrap()
        .stalled_bodies
        .insert("stalled".to_owned(), signal);
    queue.enqueue(vec![stalled.clone()]).await.unwrap();
    let started = tokio::time::Instant::now();
    let (stop, mut worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    let stalled_body_starts = || {
        server
            .state
            .lock()
            .unwrap()
            .put_body_starts
            .iter()
            .filter(|id| *id == "stalled")
            .count()
    };
    let verify_uploads = async {
        tokio::time::timeout(Duration::from_secs(30), first_body_stalled)
            .await
            .expect("first PUT did not reach the body stall")
            .unwrap();
        let stall_observed = tokio::time::Instant::now();
        let retry_deadline = stall_observed + Duration::from_secs(30);
        tokio::time::timeout(Duration::from_secs(10), async {
            queue.enqueue(vec![ready.clone()]).await.unwrap();
            await_receipt(&queue, &ready).await;
        })
        .await
        .expect("the other lane did not complete while the first PUT was stalled");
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
        tokio::time::timeout_at(retry_deadline, async {
            while stalled_body_starts() == 1 {
                server.check();
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the stalled PUT did not retry");
        let retry_observed = tokio::time::Instant::now();
        eprintln!(
            "setup_start_to_retry_ms={} stall_signal_to_retry_ms={}",
            (retry_observed - started).as_millis(),
            (retry_observed - stall_observed).as_millis(),
        );
        tokio::time::timeout(Duration::from_secs(30), await_receipt(&queue, &stalled))
            .await
            .expect("the retried upload did not reach an integrity receipt");
    };
    tokio::select! {
        result = &mut worker => panic!("upload worker stopped before both receipts: {result:?}"),
        () = verify_uploads => {}
    }
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(stalled_body_starts(), 4);
    let state = server.state.lock().unwrap();
    report_transfer(&state, started.elapsed(), 64 * 1024);
    assert!(state.peak_requests >= 2);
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
async fn frozen_checkout_section_keeps_its_bytes_on_restart() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().failed_finalizations = 2;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "finalize", 1);
    let head = tree.project.join("synthetic-head");
    fs::write(&head, "a".repeat(40)).unwrap();
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || retry_is_parked(&queue, 1).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let capture = tree.spool().join("finalize");
    let metadata = capture.join("chunk-capture-metadata-00000.gz");
    let manifest = capture.join("record.json");
    let frozen_metadata = fs::read(&metadata).unwrap();
    let frozen_manifest = fs::read(&manifest).unwrap();

    fs::write(&head, "b".repeat(40)).unwrap();
    advance_retry(&queue, true).await;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until(async || retry_is_parked(&queue, 2).await).await;
    assert_eq!(fs::read(&metadata).unwrap(), frozen_metadata);
    // Finalization updates retry state in the record, but not the manifest.
    let before: QueueEntry = serde_json::from_slice(&frozen_manifest).unwrap();
    let after: QueueEntry = serde_json::from_slice(&fs::read(&manifest).unwrap()).unwrap();
    assert_eq!(before.manifest, after.manifest);
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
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
    let initial_probes = {
        let state = server.state.lock().unwrap();
        assert_eq!(state.pending_probes.len(), 2);
        assert!(state.pending_probes[1] - state.pending_probes[0] >= Duration::from_millis(240));
        state.status_reads.len()
    };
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
    // The first eight waits total at most 510 seconds. With half-delay
    // jitter, eleven waits take at least 705 seconds.
    assert!(
        (8..=10).contains(&pending_probes),
        "{pending_probes} status probes after the initial poll across ten minutes"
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
    let expiry_queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "finalize", 1);
    queue.enqueue(vec![delivery.clone()]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || retry_is_parked(&queue, 1).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    let owner = antiburn_cloud_sync::policy::PolicyOwner {
        issuer: delivery.service.issuer.clone(),
        resource: delivery.service.resource.clone(),
        account_id: delivery.identity.account_id.clone(),
    };
    queue
        .write(move |tx| Queue::set_paused_in(tx, &owner, true))
        .await
        .unwrap();
    let runtime = tree
        .open(queue.clone(), &server.service, providers(), true)
        .await;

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
    let probes = server.state.lock().unwrap().status_reads.len();
    let wait_for_expiry = async {
        let confirmed = observed_before_expiry.await.unwrap();
        assert_eq!(
            (confirmed.measured_uploads, confirmed.measured_bytes),
            (1, 0)
        );
        let mut changes = queue.subscribe_changes();
        let running = start(runtime);
        // Expire the receipt through a separate queue while the reader still
        // holds the worker's queue permit. This write cannot notify its watchers.
        expiry_queue
            .write::<_, QueueError>(|tx| {
                tx.execute(
                    "UPDATE sync_deliveries
                     SET attempt_expires_at_ms = cast(unixepoch('subsec') * 1000 AS INTEGER)
                     WHERE capture_id = 'finalize'",
                    [],
                )?;
                Ok(())
            })
            .await
            .unwrap();
        release.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(5), changes.changed())
            .await
            .unwrap()
            .unwrap();
        running
    };
    let (result, (stop, worker)) = tokio::join!(read, wait_for_expiry);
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
            let (deadline, confirmed, required): (i64, u64, u64) = tx.query_row(
                "SELECT attempt_expires_at_ms, confirmed_bytes, required_bytes FROM sync_deliveries
                 WHERE capture_id = 'held'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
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
            // The last part can start finalization before SQLite records its
            // credit. At expiry the whole delivery counts as outstanding.
            Ok(required)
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
