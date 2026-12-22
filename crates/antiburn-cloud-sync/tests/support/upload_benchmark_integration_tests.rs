//! Time synthetic queue admission through local integrity receipts.

use super::*;
use std::time::Instant;

fn setting(name: &str, choices: &[usize]) -> usize {
    let Some(value) = std::env::var_os(name) else {
        return choices[0];
    };
    let value = value.to_str().unwrap().parse().unwrap();
    assert!(choices.contains(&value), "invalid {name}");
    value
}

#[tokio::test]
#[ignore = "opt-in synthetic upload and backfill"]
async fn synthetic_upload_backfill() {
    let count = setting("ANTIBURN_BENCH_UPLOADS", &[8, 960, 2500]);
    let delay = setting("ANTIBURN_BENCH_RTT_MS", &[0, 20, 100, 200]);
    let confirmation = setting("ANTIBURN_BENCH_CONFIRM_MS", &[0, 100, 500]);
    let team = setting("ANTIBURN_BENCH_TEAM", &[0, 1]);
    let chunks = setting("ANTIBURN_BENCH_CHUNKS", &[2, 0, 1, 16, 32]);
    let order = |i: usize| (2 * i + 1 - team) as i64;
    let tree = Tree::new();
    let server = Loopback::start().await;
    {
        let mut state = server.state.lock().unwrap();
        if chunks > 2 {
            // The largest fixture has 240 MiB of padding plus the header and metadata.
            state.limit = Some(256 * 1024 * 1024);
        }
        state.request_delay = Duration::from_millis(delay as u64);
        state.confirmation_delay = Duration::from_millis(confirmation as u64);
        state.reuse.all = chunks == 0;
        if chunks == 1 {
            state.reuse.keys.insert(chunk("capture-metadata", 0));
        }
    }
    let queue = Queue::open(tree.db_path()).await.unwrap();
    // Pad one capture only. The other sessions keep the same small fixture.
    let deliveries: Vec<_> = (1..=count)
        .rev()
        .map(|i| {
            let id = format!("sample-{i:05}");
            if i == count - 1 && chunks > 2 {
                padded_pi(&tree, &server, &id, order(i), chunks - 2)
            } else {
                tree.pi(&server.service, &id, order(i))
            }
        })
        .collect();
    let runtime = tree
        .open(queue.clone(), &server.service, providers(), true)
        .await;
    let begin = Instant::now();
    for page in deliveries.chunks(8) {
        assert_eq!(queue.enqueue(page.to_vec()).await.unwrap(), page.len());
    }
    let admission_us = begin.elapsed().as_micros();
    let (stop, worker) = start(runtime);
    let drain = async {
        let newest = &deliveries[0];
        await_receipt(&queue, newest).await;
        let first_us = begin.elapsed().as_micros();
        assert!(server.state.lock().unwrap().finalizations.len() < count);
        let edit = Instant::now();
        let mut file = fs::OpenOptions::new()
            .append(true)
            .open(&newest.locator.location)
            .unwrap();
        let event = serde_json::json!({
            "type":"message","id":"extra","timestamp":"2026-01-02T00:00:00Z",
            "message":{"role":"user","content":"Synthetic edit"}
        });
        writeln!(file, "\n{event}").unwrap();
        drop(file);
        let changed = tree.delivery(
            &server.service,
            "edited",
            order(count + 1),
            newest.locator.clone(),
        );
        assert!(changed.source_version != newest.source_version);
        assert_eq!(queue.enqueue(vec![changed.clone()]).await.unwrap(), 1);
        await_receipt(&queue, &changed).await;
        let edit_us = edit.elapsed().as_micros();
        for delivery in &deliveries[1..] {
            await_receipt(&queue, delivery).await;
        }
        (first_us, edit_us, begin.elapsed().as_micros(), changed)
    };
    let (first_us, edit_us, elapsed_us, changed) =
        tokio::time::timeout(Duration::from_secs(3600), drain)
            .await
            .expect("incomplete upload workload");
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    server.check();
    drop(queue);
    let reopened = Queue::open(tree.db_path()).await.unwrap();
    assert_eq!(reopened.enqueue(vec![changed]).await.unwrap(), 0);
    for page in deliveries.chunks(8) {
        assert_eq!(reopened.enqueue(page.to_vec()).await.unwrap(), 0);
    }
    let state = server.state.lock().unwrap();
    let receipts = count + 1;
    assert_eq!(state.reserves.len(), receipts);
    assert_eq!(state.manifests, receipts);
    assert_eq!(state.finalizations.len(), receipts);
    assert_eq!(
        state.finalizations.iter().collect::<BTreeSet<_>>().len(),
        receipts
    );
    assert_eq!(state.put_order.len(), count * chunks.min(2) + chunks);
    println!(
        "desktop-work {}",
        serde_json::json!({
            "workload":"upload", "sessions":count, "team":team, "chunks":chunks,
            "rttMs":delay, "confirmationMs":confirmation, "receipts":receipts,
            "requests":state.request_count, "puts":state.put_order.len(),
            "bytes":state.put_bytes.values().sum::<u64>(), "peakPuts":state.peak_puts,
            "statusReads":state.status_reads.len(), "admissionUs":admission_us,
            "newestUs":first_us, "editUs":edit_us, "elapsedUs":elapsed_us
        })
    );
}
