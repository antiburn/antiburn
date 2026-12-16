use super::*;

#[test]
fn invalidation_fences_the_previous_history_even_if_the_clear_request_coalesces() {
    let controller = ScanController::default();
    controller.mark_current_pass_done();
    controller.request(ScanTrigger::SettingsTransition);
    let generation = controller.opencode_schedule().generation;
    controller.invalidate_current_pass();
    controller.request(ScanTrigger::IndexCleared);
    assert!(matches!(
        controller.take_pending_trigger(),
        Some(ScanTrigger::SettingsTransition)
    ));
    let mut schedule = controller.opencode_schedule();
    let stale = OpenCodeResult::History(Default::default(), Some(Duration::from_secs(5)));
    assert!(
        schedule
            .finish_pass(&controller, generation, Some(stale), true)
            .is_none()
    );
    assert!(schedule.resume.is_none());
    assert!(!controller.first_current_pass_done());
}

#[test]
fn continuing_writes_settle_only_the_generation_at_the_start_of_the_range() {
    let mut ledger = AnonymousLedger::default();
    let agent = AgentKind::OpenCode;
    let first = ledger.issue(agent).unwrap();
    let mut covers = ledger.capture(&PassScope::Full);
    ledger.restrict_opencode_cover(
        &mut covers,
        OpenCodeCoverage::History {
            started: true,
            complete: false,
        },
    );
    assert!(covers.is_empty());
    let later = ledger.issue(agent).unwrap();
    let mut covers = ledger.capture(&PassScope::Full);
    ledger.restrict_opencode_cover(
        &mut covers,
        OpenCodeCoverage::History {
            started: false,
            complete: true,
        },
    );
    assert_eq!(
        covers,
        [AnonymousCover {
            agent,
            through: first
        }]
    );
    ledger.settle(&covers);
    assert_eq!(
        ledger.capture(&PassScope::Full),
        [AnonymousCover {
            agent,
            through: later
        }]
    );
}

#[test]
fn a_deferred_source_probe_keeps_its_folder_keys_until_the_shared_floor() {
    let controller = ScanController::default();
    let now = tokio::time::Instant::now();
    assert!(controller.opencode_schedule().admit_hint(now));
    assert!(
        !controller
            .opencode_schedule()
            .admit_hint(now + Duration::from_secs(1))
    );
    let agent = AgentKind::OpenCode;
    let keys = HashSet::from([SessionKey::new("native", agent.slug(), "ses_retry")]);
    controller.finish_source_refresh(
        Some(PassCompletion {
            opencode: OpenCodeCoverage::Deferred,
            status: Default::default(),
            covered: true,
            storage_busy: false,
        }),
        BTreeSet::from([agent]),
        BTreeMap::from([(agent, keys.clone())]),
    );
    let mut queue = controller.source_refreshes();
    assert!(queue.take_due(now + Duration::from_secs(1)).is_empty());
    assert_eq!(
        queue.take_due(now + Duration::from_secs(2)).get(&agent),
        Some(&keys)
    );
}

#[test]
fn overlapping_slices_count_each_indexed_session_once_and_keep_other_agents() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(dir.path()).unwrap();
    let mut status = ScanStatus {
        found_by_agent: vec![
            AgentFoundCount {
                agent: "opencode".into(),
                sessions: 0,
                done: false,
            },
            AgentFoundCount {
                agent: "codex".into(),
                sessions: 2,
                done: true,
            },
        ],
        gate: Some(Default::default()),
        ..Default::default()
    };
    for (index, rows) in [
        vec![
            record("opencode", "old", Some(1)),
            record("opencode", "one", Some(100)),
        ],
        vec![
            record("opencode", "one", Some(100)),
            record("opencode", "two", Some(200)),
        ],
    ]
    .into_iter()
    .enumerate()
    {
        store.upsert_sessions(&rows, &["opencode"]).unwrap();
        let (count, cursor) = opencode_schedule::current_total(&store, 90).unwrap();
        assert_eq!(cursor, Some((index as i64 + 1) * 100));
        progress::apply_history_count(&mut status, count as usize, index == 1);
        assert_eq!(status.found_by_agent[0].done, index == 1);
        assert_eq!(status.found_by_agent[0].sessions, index + 1);
        assert_eq!(status.gate.unwrap().kept, index + 3);
    }
}
