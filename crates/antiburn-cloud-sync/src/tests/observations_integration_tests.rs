use super::*;
use crate::policy::{
    Activity, FolderChoice, FolderDecision, FolderEvidence, FolderRoutes, RepositoryId,
    SaveAuthority,
};
use antiburn_cloud_capture::routing::{SuccessfulWrite, ToolRecordBinding};
use std::collections::BTreeMap;

const ROOT: &str = "synthetic-pi";

struct Fixture {
    temp: tempfile::TempDir,
    queue: Queue,
    owner: PolicyOwner,
}

impl Fixture {
    async fn new() -> Self {
        let temp = tokio::task::spawn_blocking(|| tempfile::tempdir().unwrap())
            .await
            .unwrap();
        let queue = Queue::open(temp.path().join("cloud.sqlite")).await.unwrap();
        let owner = PolicyOwner {
            resource: "https://capture.example.test".into(),
            issuer: "https://identity.example.test".into(),
            account_id: "account".into(),
        };
        Self { temp, queue, owner }
    }

    async fn save(
        &self,
        revision: i64,
        folders: impl IntoIterator<Item = (String, String, Option<RepositoryId>)>,
    ) -> PolicySnapshot {
        let mut authority = SaveAuthority::default();
        let mut choices = BTreeMap::new();
        for (folder, destination, origin) in folders {
            let workspace = Workspace {
                owner: self.owner.clone(),
                id: destination,
                membership_generation: None,
            };
            authority.workspaces.insert(workspace.clone());
            authority
                .folder_scopes
                .insert((folder.clone(), ROOT.into()));
            if let Some(origin) = &origin {
                authority.origins.insert(folder.clone(), origin.clone());
            }
            choices.insert(
                folder.clone(),
                FolderChoice {
                    id: folder,
                    parent: None,
                    decision: FolderDecision::Approved {
                        workspace,
                        source_scopes: [ROOT.into()].into(),
                        inherited: false,
                        routes: FolderRoutes::Full { origin },
                    },
                },
            );
        }
        self.queue
            .save_policy(&self.owner, revision, choices, authority, now_ms())
            .await
            .unwrap()
    }

    async fn observation(
        &self,
        source_id: &str,
        routes: Vec<RouteEvidence>,
        has_cwd: bool,
    ) -> SourceObservation {
        let fence = self
            .queue
            .begin_observation(&self.owner, source_id)
            .await
            .unwrap()
            .unwrap();
        let read_at_ms = now_ms();
        SourceObservation {
            fence,
            source_id: source_id.into(),
            locator: SourceLocator {
                format: CaptureSourceKind::PiJsonl,
                location: self.temp.path().join("session.jsonl"),
                native_session_id: source_id.into(),
                native_agent_id: None,
                source_scope_id: ROOT.into(),
            },
            source_version: "synthetic-version".into(),
            evidence: SourceEvidence {
                source_scope: ROOT.into(),
                read_at_ms,
                activity: Some(Activity {
                    id: "activity".into(),
                    unix_millis: read_at_ms - 1,
                    first_read_at_ms: read_at_ms,
                }),
                routes,
                routes_complete: true,
            },
            capture_folders: if has_cwd {
                vec![self.temp.path().to_path_buf()]
            } else {
                Vec::new()
            },
        }
    }

    async fn submit(
        &self,
        revision: i64,
        observations: Vec<SourceObservation>,
    ) -> SourcePageResult {
        let cursor = self
            .queue
            .load_source_cursor(&self.owner, ROOT)
            .await
            .unwrap();
        self.queue
            .submit_source_page(SourcePage {
                owner: self.owner.clone(),
                revision,
                root: ROOT.into(),
                expected_sequence: cursor.sequence,
                next_cursor: None,
                coverage: Coverage {
                    discovering: false,
                    gaps: Default::default(),
                },
                observations,
            })
            .await
            .unwrap()
    }

    async fn delivery_totals(&self) -> (usize, usize) {
        self.queue
            .read(|tx| {
                Ok::<_, PolicyError>(tx.query_row(
                    "SELECT count(*), coalesce(sum(length(selection) + length(evidence)), 0)
                 FROM sync_deliveries JOIN sync_delivery_policy USING (capture_id)",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )?)
            })
            .await
            .unwrap()
    }
}

fn folder(id: impl Into<String>) -> FolderEvidence {
    FolderEvidence {
        folders: vec![id.into()],
        checkout_origin: None,
    }
}

#[tokio::test]
async fn an_oversized_observation_keeps_its_activity_without_blocking_the_page() {
    let fixture = Fixture::new().await;
    let policy = fixture.save(0, [("a".into(), "dest".into(), None)]).await;
    let routes = (0..100)
        .map(|i| {
            let target = format!("/synthetic/{}file-{i}", "x/".repeat(350));
            RouteEvidence::PiWrite(
                folder("a"),
                SuccessfulWrite {
                    path: PathBuf::from(&target),
                    tool: ToolRecordBinding {
                        call_entry_id: format!("call-{i}"),
                        call_id: format!("tool-{i}"),
                        result_entry_id: format!("result-{i}"),
                    },
                    recorded_target: Some(target),
                },
            )
        })
        .collect();
    let oversized = fixture.observation("oversized", routes, false).await;
    let read_at_ms = oversized.evidence.read_at_ms;
    let ordinary = fixture
        .observation("ordinary", vec![RouteEvidence::OwnedCwd(folder("a"))], true)
        .await;

    let result = fixture
        .submit(policy.revision, vec![oversized, ordinary])
        .await;
    assert_eq!(result.cursor.sequence, 1);
    assert_eq!(result.new_deliveries, 1);
    let fence = fixture
        .queue
        .begin_observation(&fixture.owner, "oversized")
        .await
        .unwrap()
        .unwrap();
    fixture.queue.abandon_observation(fence).await.unwrap();
    let (saved, gap) = fixture
        .queue
        .read(|tx| {
            let (saved, gap): (Vec<u8>, String) = tx.query_row(
            "SELECT observation, gap FROM sync_source_observations WHERE source_id = 'oversized'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )?;
            Ok::<_, PolicyError>((
                serde_json::from_slice::<SavedObservation>(&saved)?,
                serde_json::from_str::<CoverageGap>(&gap)?,
            ))
        })
        .await
        .unwrap();
    assert_eq!(gap, CoverageGap::IncompleteEvidence);
    assert_eq!(
        saved.evidence.activity.unwrap().first_read_at_ms,
        read_at_ms
    );
    assert!(saved.evidence.routes.is_empty());
}

#[tokio::test]
async fn cancelling_acquisition_releases_only_the_undelivered_generation() {
    let fixture = Fixture::new().await;
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let path = fixture.temp.path().join("cloud.sqlite");
    let writer = tokio::task::spawn_blocking(move || {
        let mut connection = Connection::open(path).unwrap();
        let lock = connection
            .transaction_with_behavior(super::super::TransactionBehavior::Immediate)
            .unwrap();
        ready_tx.send(()).unwrap();
        release_rx.blocking_recv().unwrap();
        lock.commit().unwrap();
    });
    ready_rx.await.unwrap();
    let queue = fixture.queue.clone();
    let owner = fixture.owner.clone();
    let acquire = tokio::spawn(async move { queue.begin_observation(&owner, "source").await });
    tokio::time::timeout(std::time::Duration::from_secs(2), async {
        while fixture.queue.blocking.available_permits() != 0 {
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    acquire.abort();
    assert!(matches!(acquire.await, Err(error) if error.is_cancelled()));
    release_tx.send(()).unwrap();
    writer.await.unwrap();
    let fence = tokio::time::timeout(std::time::Duration::from_secs(2), async {
        loop {
            if let Some(fence) = fixture
                .queue
                .begin_observation(&fixture.owner, "source")
                .await
                .unwrap()
            {
                break fence;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .unwrap();
    assert!(
        fixture
            .queue
            .begin_observation(&fixture.owner, "source")
            .await
            .unwrap()
            .is_none()
    );
    fixture.queue.abandon_observation(fence).await.unwrap();
}

#[tokio::test]
async fn undelivered_fence_cleanup_retries_a_locked_database() {
    use std::time::Duration;

    let fixture = Fixture::new().await;
    let fence = fixture
        .queue
        .begin_observation(&fixture.owner, "source")
        .await
        .unwrap()
        .unwrap();
    let (ready_tx, ready_rx) = tokio::sync::oneshot::channel();
    let (release_tx, release_rx) = tokio::sync::oneshot::channel();
    let path = fixture.temp.path().join("cloud.sqlite");
    let writer = tokio::task::spawn_blocking(move || {
        let mut connection = Connection::open(path).unwrap();
        let lock = connection
            .transaction_with_behavior(super::super::TransactionBehavior::Immediate)
            .unwrap();
        ready_tx.send(()).unwrap();
        release_rx.blocking_recv().unwrap();
        lock.commit().unwrap();
    });
    ready_rx.await.unwrap();
    let cleanup = fixture.queue.release_undelivered_observation(fence);
    tokio::pin!(cleanup);
    // Poll cleanup first so it takes the permit before this test waits for it.
    // Keep the writer locked until that attempt returns.
    let permit = tokio::select! {
        biased;
        () = &mut cleanup => panic!("cleanup ended while the database was locked"),
        permit = tokio::time::timeout(Duration::from_secs(10), fixture.queue.blocking.acquire()) => {
            permit.expect("the first cleanup attempt did not return").unwrap()
        }
    };
    release_tx.send(()).unwrap();
    writer.await.unwrap();
    drop(permit);
    cleanup.await;
    let next = fixture
        .queue
        .begin_observation(&fixture.owner, "source")
        .await
        .unwrap()
        .unwrap();
    fixture.queue.abandon_observation(next).await.unwrap();
}

#[tokio::test]
async fn observation_fanout_resumes_after_reopen_at_selection_count_limit() {
    let fixture = Fixture::new().await;
    let routes = (0..65)
        .map(|i| RouteEvidence::OwnedCwd(folder(format!("folder-{i}"))))
        .collect();
    let observation = fixture.observation("fanout", routes, true).await;
    let result = fixture.submit(0, vec![observation]).await;
    assert_eq!(result.new_deliveries, 0);
    assert_eq!(result.cursor.sequence, 1);
    fixture
        .save(
            0,
            (0..65).map(|i| (format!("folder-{i}"), format!("dest-{i}"), None)),
        )
        .await;
    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    assert_eq!(fixture.delivery_totals().await.0, 64);
    assert!(
        fixture
            .queue
            .begin_observation(&fixture.owner, "fanout")
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        fixture
            .queue
            .policy_progress(&fixture.owner)
            .await
            .unwrap()
            .coverage
            .discovering
    );

    let reopened = Queue::open(fixture.temp.path().join("cloud.sqlite"))
        .await
        .unwrap();
    assert!(reopened.reevaluate_saved_page().await.unwrap());
    assert_eq!(fixture.delivery_totals().await.0, 65);
    let next = reopened
        .begin_observation(&fixture.owner, "fanout")
        .await
        .unwrap()
        .unwrap();
    reopened.abandon_observation(next).await.unwrap();
    while reopened.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(fixture.delivery_totals().await.0, 65);
}

#[tokio::test]
async fn observation_fanout_respects_encoded_selection_and_evidence_bytes() {
    let fixture = Fixture::new().await;
    let policy = fixture
        .save(
            0,
            (0..48).map(|i| (format!("folder-{i}"), format!("dest-{i}"), None)),
        )
        .await;
    let mut routes: Vec<_> = (0..48)
        .map(|i| RouteEvidence::OwnedCwd(folder(format!("folder-{i}"))))
        .collect();
    let RouteEvidence::OwnedCwd(first) = &mut routes[0] else {
        unreachable!();
    };
    for i in 0..32 {
        first
            .folders
            .push(format!("synthetic-{i}-{}", "x".repeat(1_000)));
    }
    let observation = fixture.observation("fanout", routes, true).await;
    let result = fixture.submit(policy.revision, vec![observation]).await;
    let (count, bytes) = fixture.delivery_totals().await;
    assert_eq!(count, result.new_deliveries);
    assert!((1..48).contains(&count));
    assert!(bytes <= MAX_BATCH_BYTES);

    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    let (next_count, next_bytes) = fixture.delivery_totals().await;
    assert!(next_count > count);
    assert!(next_bytes - bytes <= MAX_BATCH_BYTES);
    while fixture.queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(fixture.delivery_totals().await.0, 48);
}

#[tokio::test]
async fn invalid_selection_records_a_gap_without_stopping_reevaluation() {
    let fixture = Fixture::new().await;
    let mut routes = vec![
        RouteEvidence::OwnedCwd(folder("good")),
        RouteEvidence::OwnedCwd(folder("bad")),
    ];
    routes.extend((0..100).map(|i| RouteEvidence::OwnedCwd(folder(format!("cwd-{i}")))));
    let mut bad = fixture.observation("first", routes, true).await;
    bad.locator.format = CaptureSourceKind::ClaudeJsonl;
    let good = fixture
        .observation(
            "second",
            vec![RouteEvidence::OwnedCwd(folder("good"))],
            true,
        )
        .await;
    assert_eq!(fixture.submit(0, vec![bad, good]).await.new_deliveries, 0);
    fixture
        .save(
            0,
            [
                ("good".into(), "a".into(), None),
                ("bad".into(), "b".into(), None),
            ]
            .into_iter()
            .chain((0..100).map(|i| (format!("cwd-{i}"), "b".into(), None))),
        )
        .await;
    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());

    let (source, gap): (String, String) = fixture
        .queue
        .read(|tx| {
            let source = tx.query_row("SELECT source_id FROM sync_deliveries", [], |row| {
                row.get(0)
            })?;
            let gap = tx.query_row(
                "SELECT gap FROM sync_source_observations WHERE source_id = 'first'",
                [],
                |row| row.get(0),
            )?;
            Ok::<_, PolicyError>((source, gap))
        })
        .await
        .unwrap();
    assert_eq!(source, "second");
    assert_eq!(fixture.delivery_totals().await.0, 1);
    assert_eq!(
        serde_json::from_str::<CoverageGap>(&gap).unwrap(),
        CoverageGap::IncompleteEvidence
    );
    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    assert!(!fixture.queue.reevaluate_saved_page().await.unwrap());
}

#[tokio::test]
async fn pinned_selection_keeps_only_grants_that_can_support_its_export() {
    let fixture = Fixture::new().await;
    let repo = RepositoryId("https://git.example.test/groups/repo".into());
    let unpinned = ("unpinned".into(), "team".into(), Some(repo.clone()));
    let first = ("first".into(), "team".into(), None);
    let second = ("second".into(), "team".into(), None);
    let legacy = ("legacy".into(), "team".into(), None);
    let policy = fixture
        .save(0, [first.clone(), second.clone(), unpinned.clone(), legacy])
        .await;
    let mut routes = vec![RouteEvidence::PullRequest(repo)];
    for id in ["first", "second", "legacy"] {
        let path = fixture.temp.path().join(id).join("file.txt");
        let recorded_target = (id != "legacy").then(|| path.to_str().unwrap().to_owned());
        routes.push(RouteEvidence::PiWrite(
            folder(id),
            SuccessfulWrite {
                path,
                tool: ToolRecordBinding {
                    call_entry_id: format!("{id}-call"),
                    call_id: format!("{id}-tool"),
                    result_entry_id: format!("{id}-result"),
                },
                recorded_target,
            },
        ));
    }
    let observation = fixture.observation("pinned", routes, false).await;
    assert_eq!(
        fixture
            .submit(policy.revision, vec![observation])
            .await
            .new_deliveries,
        1
    );

    let (selection, evidence): (Vec<u8>, Vec<u8>) = fixture.queue
        .write(|tx| {
            tx.execute("UPDATE sync_deliveries SET state = 'frozen'", [])?;
            Ok::<_, PolicyError>(tx.query_row(
            "SELECT selection, evidence FROM sync_deliveries JOIN sync_delivery_policy USING (capture_id)",
            [],
            |row| Ok((row.get(0)?, row.get(1)?)),
            )?)
        })
        .await
        .unwrap();
    let delivery: Delivery = serde_json::from_slice(&selection).unwrap();
    let evidence: SourceEvidence = serde_json::from_slice(&evidence).unwrap();
    assert_eq!(delivery.approval_ids.len(), 2);
    assert_eq!(evidence.routes.len(), 2);
    assert!(evidence.routes.iter().all(RouteEvidence::is_pinned_pi));
    let policy = fixture
        .save(policy.revision, [second, unpinned.clone()])
        .await;
    assert_eq!(
        fixture
            .queue
            .status(&delivery.identity.capture_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        super::super::DeliveryState::Frozen
    );
    fixture.save(policy.revision, [unpinned]).await;
    assert_eq!(
        fixture
            .queue
            .status(&delivery.identity.capture_id)
            .await
            .unwrap()
            .unwrap()
            .state,
        super::super::DeliveryState::Revoked
    );
}

#[tokio::test]
async fn cwd_revocation_fences_current_and_legacy_frozen_deliveries() {
    let fixture = Fixture::new().await;
    let repo = RepositoryId("https://git.example.test/groups/repo".into());
    let cwd = ("cwd".into(), "team".into(), None);
    let unpinned = ("unpinned".into(), "team".into(), Some(repo.clone()));
    let policy = fixture.save(0, [cwd, unpinned]).await;
    let routes = vec![
        RouteEvidence::OwnedCwd(FolderEvidence {
            folders: vec!["cwd".into()],
            checkout_origin: Some(repo.clone()),
        }),
        RouteEvidence::PullRequest(repo),
    ];
    let current = fixture.observation("current", routes.clone(), true).await;
    let legacy = fixture.observation("legacy", routes.clone(), true).await;
    assert_eq!(
        fixture
            .submit(policy.revision, vec![current, legacy])
            .await
            .new_deliveries,
        2
    );

    let origin_id = policy
        .approvals
        .iter()
        .find(|approval| matches!(approval.rule, crate::policy::ApprovalRule::Origin(_)))
        .unwrap()
        .id;
    let ids: Vec<String> = fixture.queue.write(move |tx| {
        let mut statement = tx.prepare(
            "SELECT selection, evidence FROM sync_deliveries JOIN sync_delivery_policy USING (capture_id)",
        )?;
        let rows = statement
            .query_map([], |row| Ok((row.get::<_, Vec<u8>>(0)?, row.get::<_, Vec<u8>>(1)?)))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut ids = Vec::new();
        for (selection, evidence) in rows {
            let mut delivery: Delivery = serde_json::from_slice(&selection)?;
            let mut evidence: SourceEvidence = serde_json::from_slice(&evidence)?;
            assert_eq!(delivery.approval_ids.len(), 1);
            assert_eq!(evidence.routes, vec![RouteEvidence::OwnedCwd(folder("cwd"))]);
            let id = &delivery.identity.capture_id;
            ids.push(id.clone());
            if delivery.identity.source_id == "legacy" {
                delivery.approval_ids.insert(origin_id);
                evidence.routes.clone_from(&routes);
                tx.execute(
                    "UPDATE sync_delivery_policy SET evidence = ?2 WHERE capture_id = ?1",
                    params![id, serde_json::to_vec(&evidence)?],
                )?;
                tx.execute(
                    "UPDATE sync_deliveries SET selection = ?2 WHERE capture_id = ?1",
                    params![id, delivery.encode()?],
                )?;
            }
        }
        tx.execute("UPDATE sync_deliveries SET state = 'frozen'", [])?;
        Ok::<_, PolicyError>(ids)
    }).await.unwrap();
    // Model a previous build that revoked the CWD but left the export active.
    let owner = fixture.owner.clone();
    let mut choices = policy.choices;
    choices.remove("cwd");
    fixture
        .queue
        .write(move |tx| {
            PolicyStore::save(
                tx,
                &owner,
                policy.revision,
                choices,
                &SaveAuthority::default(),
                now_ms(),
            )?;
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    let queue = fixture.queue.clone();
    let _owner = tokio::task::spawn_blocking(move || queue.acquire_owner().unwrap())
        .await
        .unwrap();
    fixture.queue.recover_observations().await.unwrap();
    for id in ids {
        assert_eq!(
            fixture.queue.status(&id).await.unwrap().unwrap().state,
            super::super::DeliveryState::Revoked
        );
    }
}

#[tokio::test]
async fn restored_activity_replaces_a_superseded_selection_without_reusing_its_id() {
    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("folder".into(), "dest".into(), None)])
        .await;
    let start = now_ms() - 100;
    for (id, time) in [
        ("original", start),
        ("newer", start + 1),
        ("original", start),
    ] {
        let mut observation = fixture
            .observation(
                "source",
                vec![RouteEvidence::OwnedCwd(folder("folder"))],
                true,
            )
            .await;
        let activity = observation.evidence.activity.as_mut().unwrap();
        activity.id = id.into();
        activity.unix_millis = time;
        assert_eq!(
            fixture
                .submit(policy.revision, vec![observation])
                .await
                .new_deliveries,
            1
        );
    }
    let originals = fixture.queue.read(|tx| {
        Ok::<_, PolicyError>(tx.query_row(
            "SELECT count(*), sum(state = 'selected'), count(DISTINCT capture_id)
             FROM sync_deliveries WHERE json_extract(CAST(selection AS TEXT), '$.activity_key') = 'original'",
            [],
            |row| Ok((row.get::<_, i64>(0)?, row.get::<_, i64>(1)?, row.get::<_, i64>(2)?)),
        )?)
    }).await.unwrap();
    assert_eq!(originals, (2, 1, 2));
}

#[tokio::test]
async fn restored_activity_replaces_only_legacy_cancellations_that_never_started() {
    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("folder".into(), "dest".into(), None)])
        .await;
    let time = now_ms() - 100;
    for attempt in 0..2 {
        let mut observations = Vec::new();
        for id in ["before-export", "after-export"] {
            let mut read = fixture
                .observation(id, vec![RouteEvidence::OwnedCwd(folder("folder"))], true)
                .await;
            read.evidence.activity.as_mut().unwrap().unix_millis = time;
            observations.push(read);
        }
        assert_eq!(
            fixture
                .submit(policy.revision, observations)
                .await
                .new_deliveries,
            2 - attempt
        );
        if attempt == 0 {
            fixture
                .queue
                .write(|tx| {
                    tx.execute(
                        "UPDATE sync_deliveries SET state = 'cancelled',
                         export_started = source_id = 'after-export'",
                        [],
                    )?;
                    Ok::<_, PolicyError>(())
                })
                .await
                .unwrap();
        }
    }
    assert_eq!(fixture.delivery_totals().await.0, 3);
}

#[tokio::test]
async fn confirmed_recovery_cancellation_selects_only_a_new_source_version() {
    use antiburn_cloud_capture::{ConcurrentSpool, Limits};
    use std::sync::Arc;

    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("folder".into(), "dest".into(), None)])
        .await;
    let time = now_ms() - 100;
    let mut observations = Vec::new();
    for source in ["changed", "unchanged"] {
        let mut read = fixture
            .observation(
                source,
                vec![RouteEvidence::OwnedCwd(folder("folder"))],
                true,
            )
            .await;
        read.evidence.activity.as_mut().unwrap().unix_millis = time;
        observations.push(read);
    }
    assert_eq!(
        fixture
            .submit(policy.revision, observations)
            .await
            .new_deliveries,
        2
    );
    let originals = fixture
        .queue
        .write(|tx| {
            tx.execute(
                "UPDATE sync_deliveries SET export_started = 1, state = 'recovery_required'",
                [],
            )?;
            let mut stmt = tx.prepare("SELECT source_id, capture_id FROM sync_deliveries")?;
            let originals = stmt
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()?;
            Ok::<_, PolicyError>(originals)
        })
        .await
        .unwrap();
    let mut changed = fixture
        .observation(
            "changed",
            vec![RouteEvidence::OwnedCwd(folder("folder"))],
            true,
        )
        .await;
    changed.source_version = "new-generation".into();
    changed.evidence.activity.as_mut().unwrap().unix_millis = time;
    assert_eq!(
        fixture
            .submit(policy.revision, vec![changed])
            .await
            .new_deliveries,
        0
    );
    while fixture.queue.reevaluate_saved_page().await.unwrap() {}

    let queue = fixture.queue.clone();
    let spool = fixture.temp.path().join("spool");
    let owner = tokio::task::spawn_blocking(move || {
        let spool = spool
            .parent()
            .unwrap()
            .canonicalize()
            .unwrap()
            .join("spool");
        super::super::WorkerOwner {
            database: Arc::new(queue.acquire_owner().unwrap()),
            spool: Arc::new(ConcurrentSpool::open(&spool, Limits::default()).unwrap()),
        }
    })
    .await
    .unwrap();
    for capture in originals.values() {
        fixture
            .queue
            .confirm_cancelled(capture, owner.clone())
            .await
            .unwrap();
    }
    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    while fixture.queue.reevaluate_saved_page().await.unwrap() {}
    let selected: Delivery = fixture
        .queue
        .read(|tx| {
            let (count, selection): (i64, Vec<u8>) = tx.query_row(
                "SELECT count(*), selection FROM sync_deliveries WHERE state = 'selected'",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(count, 1);
            Ok::<_, PolicyError>(serde_json::from_slice(&selection)?)
        })
        .await
        .unwrap();
    assert_eq!(selected.identity.source_id, "changed");
    assert_eq!(selected.source_version, "new-generation");
    assert_ne!(selected.identity.capture_id, originals["changed"]);
    assert_eq!(fixture.delivery_totals().await.0, 3);
}

#[tokio::test]
async fn blocked_export_observation_retries_exact_result_and_keeps_its_read_boundary() {
    use antiburn_cloud_capture::{ConcurrentSpool, Error, Limits};
    use std::os::unix::fs::DirBuilderExt;
    use std::sync::Arc;

    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("folder".into(), "dest".into(), None)])
        .await;
    let read = fixture
        .observation(
            "source",
            vec![RouteEvidence::OwnedCwd(folder("folder"))],
            true,
        )
        .await;
    fixture.submit(policy.revision, vec![read]).await;
    let delivery = fixture
        .queue
        .read(|tx| {
            let selection: Vec<u8> =
                tx.query_row("SELECT selection FROM sync_deliveries", [], |row| {
                    row.get(0)
                })?;
            Ok::<Delivery, PolicyError>(serde_json::from_slice(&selection)?)
        })
        .await
        .unwrap();
    let queue = fixture.queue.clone();
    let spool_path = fixture.temp.path().join("spool");
    let db_path = fixture.temp.path().join("cloud.sqlite");
    let (owner, future_at) = tokio::task::spawn_blocking(move || {
        std::fs::DirBuilder::new()
            .mode(0o700)
            .create(&spool_path)
            .unwrap();
        let spool_path = spool_path.canonicalize().unwrap();
        let owner = super::super::WorkerOwner {
            database: Arc::new(queue.acquire_owner().unwrap()),
            spool: Arc::new(ConcurrentSpool::open(&spool_path, Limits::default()).unwrap()),
        };
        let mut writer = Connection::open(db_path).unwrap();
        let mut lock = None;
        let mut future_at = 0;
        let result = queue.verify_activity(&delivery, &owner, || {
            future_at = now_ms() + 1;
            lock = Some(
                writer
                    .transaction_with_behavior(super::super::TransactionBehavior::Immediate)
                    .unwrap(),
            );
            Ok(ActivityEvidence::Verified {
                latest_unix_millis: future_at,
                fingerprint: "later-fingerprint".into(),
            })
        });
        assert!(matches!(result, Err(Error::Busy)));
        let lock = lock.unwrap();
        lock.execute_batch(
            "CREATE TRIGGER fail_activity_write BEFORE INSERT ON cloud_policy_activity
             BEGIN SELECT RAISE(ABORT, 'synthetic write failure'); END;",
        )
        .unwrap();
        lock.commit().unwrap();
        (owner, future_at)
    })
    .await
    .unwrap();

    fixture
        .queue
        .reevaluate_owned_page(owner.clone())
        .await
        .unwrap();
    assert!(
        fixture
            .queue
            .begin_observation(&fixture.owner, "source")
            .await
            .unwrap()
            .is_none()
    );
    fixture
        .queue
        .write(|tx| {
            tx.execute_batch("DROP TRIGGER fail_activity_write")?;
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    if future_at >= now_ms() {
        tokio::time::sleep(std::time::Duration::from_millis(2)).await;
    }
    assert!(future_at <= now_ms());
    fixture.queue.reevaluate_owned_page(owner).await.unwrap();
    let fence = fixture
        .queue
        .begin_observation(&fixture.owner, "source")
        .await
        .unwrap()
        .unwrap();
    let activity = fixture
        .queue
        .write(move |tx| {
            let activity =
                PolicyStore::record_activity(tx, &fence, "later-fingerprint", future_at, now_ms())?;
            PolicyStore::finish_observation(tx, &fence)?;
            Ok::<_, PolicyError>(activity)
        })
        .await
        .unwrap();
    assert!(activity.first_read_at_ms < future_at);
    assert!(!activity.verified_at(now_ms()));
}

#[tokio::test]
async fn queue_progress_includes_recorded_gaps_for_current_approval_scans() {
    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("folder".into(), "dest".into(), None)])
        .await;
    let page = fixture.submit(policy.revision, Vec::new()).await;
    fixture
        .queue
        .set_inventory_coverage(&fixture.owner, policy.revision, page.cursor.coverage)
        .await
        .unwrap();
    while fixture.queue.reevaluate_saved_page().await.unwrap() {}
    assert!(
        fixture
            .queue
            .policy_progress(&fixture.owner)
            .await
            .unwrap()
            .coverage
            .is_complete()
    );

    let owner = fixture.owner.clone();
    let revision = policy.revision;
    let approval = policy.approvals[0].id;
    fixture
        .queue
        .write(move |tx| {
            let scan = PolicyStore::begin_coverage_scan(tx, &owner, revision, approval)?.unwrap();
            let coverage = Coverage {
                discovering: false,
                gaps: [CoverageGap::SourceAccess].into(),
            };
            assert!(PolicyStore::record_coverage(tx, &scan, &coverage)?);
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    let progress = fixture.queue.policy_progress(&fixture.owner).await.unwrap();
    assert_eq!(progress.coverage.gaps, [CoverageGap::SourceAccess].into());
    assert_eq!(progress.bytes_left, crate::policy::BytesLeft::Unknown);
}
