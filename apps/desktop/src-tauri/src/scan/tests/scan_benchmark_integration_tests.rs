//! See `docs/runbooks/desktop-performance.md` for the command and comparison rules.
//! Timing starts at candidate handoff. Discovery and evidence workers stay idle.

use super::*;
use serde_json::json;
use std::time::Instant;

#[cfg(target_os = "macos")]
fn process_usage() -> (i64, i64) {
    let mut usage = std::mem::MaybeUninit::<libc::rusage>::uninit();
    // SAFETY: getrusage initializes the supplied buffer on success.
    assert_eq!(
        unsafe { libc::getrusage(libc::RUSAGE_SELF, usage.as_mut_ptr()) },
        0
    );
    // SAFETY: the call above succeeded.
    let usage = unsafe { usage.assume_init() };
    let micros = |t: libc::timeval| t.tv_sec * 1_000_000 + i64::from(t.tv_usec);
    (
        micros(usage.ru_utime) + micros(usage.ru_stime),
        usage.ru_maxrss,
    )
}

fn size(name: &str, choices: &[usize]) -> usize {
    let Some(value) = std::env::var_os(name) else {
        return choices[0];
    };
    let size = value.to_str().unwrap().parse().unwrap();
    assert!(choices.contains(&size), "{name} must be one of {choices:?}");
    size
}

fn key(i: usize) -> SessionKey {
    SessionKey::new(
        "native",
        AgentKind::Claude.slug(),
        format!("00000000-0000-4000-8000-{i:012}"),
    )
}

struct Fixture {
    home: PathBuf,
    now: i64,
    count: usize,
    history: usize,
}

impl Fixture {
    fn path(&self, i: usize) -> PathBuf {
        // Half of the sessions share a project. The other projects have ten each.
        let project = if i.is_multiple_of(2) { 0 } else { 1 + i / 20 };
        self.home
            .join(".claude/projects")
            .join(format!("project-{project}"))
            .join(format!("{}.jsonl", key(i).session_id))
    }

    fn log(&self, i: usize) -> SessionLog {
        SessionLog {
            agent_type: AgentKind::Claude,
            source: SessionSource::File(self.path(i)),
            updated_at: Some(self.now),
            environment: DiscoveryEnvironment::Native,
        }
    }

    fn transcript(&self, i: usize, text: &str) -> String {
        let path = self.path(i);
        let folder = path.parent().unwrap();
        let event = json!({
            "type":"user", "sessionId": key(i).session_id, "cwd": folder,
            "timestamp": crate::store::iso_from_epoch(Some(self.now)),
            "message": {"role":"user","content":text}
        });
        format!("{event}\n")
    }

    fn write(&self, i: usize, text: &str) {
        let path = self.path(i);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, self.transcript(i, text)).unwrap();
    }

    fn seed_history(&self, store: &Store) {
        for start in (0..self.history).step_by(1000) {
            let rows: Vec<_> = (start..start + 1000)
                .map(|i| {
                    let key = key(self.count + i);
                    let project = self
                        .home
                        .join("archive")
                        .join(format!("project-{}", i / 10));
                    let path = project.join(format!("{}.jsonl", key.session_id));
                    SessionRecord {
                        key,
                        source_kind: "file".into(),
                        source_label: path.display().to_string(),
                        wsl_distro: None,
                        title: Some(format!("Archived task {i}")),
                        title_source: None,
                        cwd: Some(project.display().to_string()),
                        project_root: None,
                        recorded_cwd: Some(project.display().to_string()),
                        surface: "cli".into(),
                        updated_at_epoch: Some(1),
                        activity_cursor: activity_cursor(&path, 100, &[]),
                        activity_source: "event".into(),
                        subagent_count: 0,
                        fork_parent_session_id: None,
                        source_fingerprint: None,
                    }
                })
                .collect();
            store.upsert_sessions(&rows, &[]).unwrap();
        }
        assert_eq!(store.session_count().unwrap() as usize, self.history);
    }

    fn wal_bytes(store: &Store) -> u64 {
        let mut path = crate::store::database_path(store.state_dir()).into_os_string();
        path.push("-wal");
        match std::fs::metadata(path) {
            Ok(meta) => meta.len(),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => 0,
            Err(error) => panic!("cannot read WAL size: {error}"),
        }
    }

    async fn measure(
        &self,
        store: &Store,
        phase: &str,
        total: usize,
        changed: &[SessionKey],
        new: bool,
    ) {
        let expected: Vec<_> = (0..total).map(key).collect();
        let logs: Vec<_> = (0..total).map(|i| self.log(i)).collect();
        let (sender, finite) = mpsc::channel(2);
        let (_live, live) = mpsc::channel(1);
        let mut admission = writer(store);
        let AdmissionIo::Test { now, reports, .. } = &admission.io else {
            unreachable!()
        };
        now.store(self.now, Ordering::Release);
        let reports = Arc::clone(reports);
        let reader = store.open_reader(Duration::from_secs(5)).unwrap();
        let mut policy = policy(store, &self.home, None);
        policy.cutoff = Some(current_window_cutoff(self.now));
        let send = async move {
            for page in logs.chunks(BATCH_SIZE) {
                sender.send(batch(page.to_vec())).await.unwrap();
            }
        };
        let before = Self::wal_bytes(store);
        #[cfg(target_os = "macos")]
        let (cpu, _) = process_usage();
        let start = Instant::now();
        let mut first_report = None;
        let mut read_sample = None;
        let (done, mut finished) = tokio::sync::oneshot::channel();
        let probe = async {
            if phase != "cold" {
                return;
            }
            while reports.lock().unwrap().is_empty() {
                tokio::select! {
                    _ = &mut finished => return,
                    _ = tokio::time::sleep(Duration::from_millis(1)) => {}
                }
            }
            first_report = Some(start.elapsed().as_micros());
            let cutoff = current_window_cutoff(self.now);
            read_sample = Some(tokio::task::spawn_blocking(move || {
                let list = Instant::now();
                let rows = reader.recent_sessions(cutoff, 50).unwrap();
                let list_us = list.elapsed().as_micros();
                let keys: Vec<_> = rows.iter().map(|row| row.key.clone()).collect();
                assert!(!keys.is_empty());
                let detail = Instant::now();
                assert!(reader.session(&keys[0]).unwrap().is_some());
                let detail_us = detail.elapsed().as_micros();
                let evidence = Instant::now();
                let badges = reader.evidence_batch(&keys).unwrap();
                let evidence_us = evidence.elapsed().as_micros();
                assert!(badges.iter().all(Option::is_some));
                (start.elapsed(), json!({"rows":keys.len(), "listUs":list_us, "detailUs":detail_us, "evidenceUs":evidence_us}))
            }).await.unwrap());
        };
        let run_pass = async {
            let (result, ()) = tokio::join!(run(finite, live, None, &policy, &mut admission), send);
            admission.finish().unwrap();
            let elapsed = start.elapsed();
            #[cfg(target_os = "macos")]
            let usage = {
                let (end, peak) = process_usage();
                json!({"cpuUs": end - cpu, "processPeakRssBytes": peak})
            };
            #[cfg(not(target_os = "macos"))]
            let usage = serde_json::Value::Null;
            let _ = done.send(());
            (result, elapsed, usage)
        };
        let ((result, elapsed, usage), ()) = tokio::join!(run_pass, probe);
        let after = Self::wal_bytes(store);

        // Complete all checks before printing a sample. Missing work invalidates the run.
        assert_eq!(result.gate, GateCounts::default(), "{phase}");
        assert!(result.rejected.is_empty());
        assert!(result.superseded_project_deferrals.is_none());
        assert_keys(phase, &expected, result.records.iter().map(|r| &r.key));
        let replacement = phase == "equal-size";
        let reports = reports.lock().unwrap();
        let indexed = reports
            .iter()
            .filter_map(|report| match report {
                session_lifecycle::Observation::Indexed { sessions, .. } => Some(sessions),
                _ => None,
            })
            .flatten();
        let change_gap = check_scan_changes(
            phase,
            changed,
            &result.changed,
            indexed.map(|session| {
                assert_eq!(session.is_new, new, "{phase}: {:?}", session.key);
                &session.key
            }),
        );
        assert_eq!(
            store.session_count().unwrap() as usize,
            self.history + total
        );
        for page in expected.chunks(BATCH_SIZE) {
            let rows = store.session_records_for_session_keys(page).unwrap();
            assert_keys(phase, page, rows.iter().map(|r| &r.key));
            let evidence = store.evidence_batch(page).unwrap();
            assert_eq!(evidence.len(), page.len());
            for (key, row) in page.iter().zip(evidence) {
                let row = row.expect("missing evidence queue entry");
                assert_eq!(&row.key, key);
                assert_eq!(row.status, crate::store::EvidenceStatus::Pending);
            }
        }
        let replacement_current = replacement.then(|| {
            let row = store.session(&key(0)).unwrap().unwrap();
            row.title.as_deref() == Some("Edit the complete fixture again")
        });
        let incomplete = match phase {
            "cold" if read_sample.is_none() => Some("no reader sample"),
            "cold" if read_sample.as_ref().is_some_and(|(end, _)| *end > elapsed) => {
                Some("reader finished after import")
            }
            "equal-size" if change_gap.is_some() => change_gap,
            "equal-size" if replacement_current != Some(true) => Some("replacement title stale"),
            _ => None,
        };
        let read_times = read_sample
            .filter(|(end, _)| *end <= elapsed)
            .map(|(_, sample)| sample);
        println!(
            "desktop-scan {}",
            json!({
                "phase": phase, "agent": AgentKind::Claude.slug(), "history": self.history,
                "sessions": self.count, "eligible": total, "indexed": result.records.len(),
                "changed": result.changed.len(), "pending": total, "analyzed": 0,
                "pendingReason": "analysis worker disabled", "elapsedUs": elapsed.as_micros(),
                "walBefore": before, "walAfter": after, "usage":usage,
                "firstReportUs":first_report, "duringImport":read_times,
                "expectedChanges": changed.len(), "replacementCurrent":replacement_current,
                "complete": incomplete.is_none(), "incompleteReason": incomplete,
            })
        );
    }
}

/// A missed replacement can still produce an Indexed event for an upsert.
/// Neither that event nor its absence proves that the reader refreshed the edit.
fn check_scan_changes<'a>(
    phase: &str,
    planned: &[SessionKey],
    refreshed: &[SessionKey],
    indexed: impl Iterator<Item = &'a SessionKey>,
) -> Option<&'static str> {
    if phase == "equal-size" && refreshed != planned {
        let mut indexed = indexed.peekable();
        if indexed.peek().is_some() {
            assert_keys(phase, planned, indexed);
        }
        return Some("replacement change missing or unexpected");
    }
    assert_keys(phase, planned, refreshed.iter());
    assert_keys(phase, planned, indexed);
    None
}

#[test]
fn missed_replacement_is_incomplete_with_or_without_an_index_event() {
    let edit = [key(0)];
    for indexed in [&edit[..], &[]] {
        assert_eq!(
            check_scan_changes("equal-size", &edit, &[], indexed.iter()),
            Some("replacement change missing or unexpected")
        );
    }
    assert_eq!(
        check_scan_changes("equal-size", &edit, &edit, edit.iter()),
        None
    );
}

#[test]
#[should_panic(expected = "equal-size: 1 missing")]
fn refreshed_replacement_requires_its_index_event() {
    let edit = [key(0)];
    check_scan_changes("equal-size", &edit, &edit, std::iter::empty());
}

#[test]
#[should_panic(expected = "equal-size: unexpected or duplicate")]
fn missed_replacement_rejects_duplicate_index_events() {
    check_scan_changes("equal-size", &[key(0)], &[], [key(0), key(0)].iter());
}

fn assert_keys<'a>(
    phase: &str,
    expected: &[SessionKey],
    actual: impl Iterator<Item = &'a SessionKey>,
) {
    let mut missing: HashSet<_> = expected.iter().collect();
    for id in actual {
        assert!(
            missing.remove(id),
            "{phase}: unexpected or duplicate {id:?}"
        );
    }
    assert!(
        missing.is_empty(),
        "{phase}: {} missing, first {:?}",
        missing.len(),
        missing.iter().next()
    );
}

#[tokio::test]
#[ignore = "opt-in Desktop index benchmark"]
async fn synthetic_desktop_scan() {
    let temp = tempfile::tempdir().unwrap();
    let fixture = Fixture {
        home: temp.path().canonicalize().unwrap(),
        now: unix_now(),
        count: size("ANTIBURN_BENCH_SESSIONS", &[100, 1000, 5000, 10000]),
        history: size("ANTIBURN_BENCH_HISTORY", &[0, 100000]),
    };
    let n = fixture.count;
    let keys: Vec<_> = (0..n).map(key).collect();
    for i in 0..n {
        fixture.write(i, "Read the fixture");
    }
    let store = Store::open(&fixture.home).unwrap();
    fixture.seed_history(&store);
    fixture.measure(&store, "cold", n, &keys, true).await;
    fixture.measure(&store, "unchanged", n, &[], false).await;
    let edits: Vec<_> = (0..n).step_by(100).map(key).collect();
    for i in (0..n).step_by(100) {
        fixture.write(i, "Read the updated fixture");
    }
    fixture
        .measure(&store, "one-percent", n, &edits, false)
        .await;
    for i in 0..n {
        fixture.write(i, "Read the complete fixture again");
    }
    fixture.measure(&store, "all", n, &keys, false).await;

    let children = fixture.path(0).with_extension("").join("subagents");
    std::fs::create_dir_all(&children).unwrap();
    let child = children.join("agent-child.jsonl");
    std::fs::write(&child, "{}\n").unwrap();
    fixture.measure(&store, "child", n, &keys[..1], false).await;
    std::fs::remove_file(child).unwrap();
    fixture
        .measure(&store, "delete-child", n, &keys[..1], false)
        .await;
    let original = fixture.path(0);
    let replacement = original.with_extension("replacement");
    let bytes = std::fs::metadata(&original).unwrap().len();
    std::fs::write(
        &replacement,
        fixture.transcript(0, "Edit the complete fixture again"),
    )
    .unwrap();
    assert_eq!(bytes, std::fs::metadata(&replacement).unwrap().len());
    std::fs::rename(replacement, original).unwrap();
    fixture
        .measure(&store, "equal-size", n, &keys[..1], false)
        .await;
    drop(store);

    let restart = tempfile::tempdir().unwrap();
    let partial = Store::open(restart.path()).unwrap();
    fixture.seed_history(&partial);
    fixture
        .measure(&partial, "partial", n / 2, &keys[..n / 2], true)
        .await;
    drop(partial);
    let reopened = Store::open(restart.path()).unwrap();
    fixture
        .measure(&reopened, "restart", n, &keys[n / 2..], true)
        .await;
}
