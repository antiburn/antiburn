use super::*;
use crate::policy::{
    Activity, FolderChoice, FolderDecision, FolderEvidence, FolderRoutes, RepositoryId,
    SaveAuthority,
};
use crate::queue::LookupAcceptance;
use antiburn_cloud_capture::routing::{
    RecordedGitOrigin, RepositoryActionTarget, SuccessfulWrite, ToolRecordBinding,
};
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
                pi_parent_ids: Vec::new(),
                format: CaptureSourceKind::PiJsonl,
                location: self.temp.path().join("session.jsonl"),
                native_session_id: source_id.into(),
                native_agent_id: None,
                source_scope_id: ROOT.into(),
            },
            source_version: "synthetic-version".into(),
            verified_no_work: false,
            title_fingerprint: None,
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
            recorded_cwds: has_cwd.then(|| vec![self.temp.path().to_path_buf()]),
            folder_proofs: Vec::new(),
            pi_origin_cwd: None,
        }
    }

    async fn page(&self, revision: i64, observations: Vec<SourceObservation>) -> SourcePage {
        let cursor = self
            .queue
            .load_source_cursor(&self.owner, ROOT)
            .await
            .unwrap();
        SourcePage {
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
        }
    }

    async fn submit(
        &self,
        revision: i64,
        observations: Vec<SourceObservation>,
    ) -> SourcePageResult {
        self.queue
            .submit_source_page(self.page(revision, observations).await)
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

async fn opencode_read(fixture: &Fixture, policy: &PolicySnapshot, time: i64) -> SourceObservation {
    let mut read = fixture
        .observation(
            "opencode",
            ["one", "two"]
                .map(|id| RouteEvidence::OwnedCwd(folder(id)))
                .into(),
            true,
        )
        .await;
    read.locator.format = CaptureSourceKind::OpenCodeSqliteV2;
    read.capture_folders = vec![fixture.temp.path().join("a"), fixture.temp.path().join("b")];
    read.folder_proofs = vec![FolderProof {
        path: read.capture_folders[0].clone(),
        directory_id: "one".into(),
        checkout_root: true,
    }];
    read.recorded_cwds = Some(read.capture_folders.clone());
    read.source_version.clear();
    read.evidence.activity.as_mut().unwrap().unix_millis = time;
    read.evidence.activity = fixture
        .queue
        .record_observed_activity(
            &read.fence,
            read.evidence.activity.take(),
            read.evidence.read_at_ms,
        )
        .await
        .unwrap();
    fixture
        .queue
        .verify_accepted_activity(policy, &mut read)
        .await
        .unwrap();
    read
}

async fn accept_selected(fixture: &Fixture) {
    fixture
        .queue
        .write(|tx| {
            let selection: Vec<u8> =
                tx.query_row("SELECT selection FROM sync_deliveries WHERE state='selected'", [], |row| {
                    row.get(0)
                })?;
            let delivery: Delivery = serde_json::from_slice(&selection)?;
            let receipt = super::super::VerifiedReceipt {
                fingerprint: antiburn_cloud_capture::AcceptedSourceFingerprint {
                    account_id: delivery.identity.account_id.clone(),
                    destination_id: delivery.identity.destination_id.clone(),
                    source_id: delivery.identity.source_id.clone(),
                    source_fingerprint: "a".repeat(64),
                },
                status: antiburn_cloud_capture::ServerStatus {
                    identity: delivery.identity,
                    manifest_sha256: "b".repeat(64),
                    plan_id: "plan".into(),
                    uploaded_parts: Vec::new(),
                    integrity_accepted: true,
                },
                required_bytes: 0,
                confirmed_bytes: 0,
                reused_bytes: 500,
            };
            tx.execute(
                "UPDATE sync_deliveries SET state = 'accepted', receipt = ?1 WHERE state='selected'",
                [serde_json::to_vec(&receipt)?],
            )?;
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
}

fn lookup_receipt(read: &SourceObservation, workspace: Workspace) -> LookupAcceptance {
    LookupAcceptance {
        capture_id: format!("remote-{}", workspace.id),
        workspace,
        source_id: read.source_id.clone(),
        activity_sha256: read.lookup_digest().unwrap(),
        source_fingerprint: "a".repeat(64),
    }
}

#[tokio::test]
async fn claude_launch_recovery_cannot_reuse_the_first_accepted_delivery() {
    use antiburn_cloud_capture::{Limits, reopen_claude};
    use std::fs;

    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("one".into(), "personal".into(), None)])
        .await;
    let store = fixture.temp.path().canonicalize().unwrap();
    let children = store.join("session/subagents");
    fs::create_dir_all(&children).unwrap();
    fs::write(store.join("session.jsonl"), concat!(
        r#"{"sessionId":"session","type":"assistant","message":{"content":[{"type":"tool_use","name":"Agent","id":"launch"}]}}"#, "\n"
    )).unwrap();
    fs::write(children.join("agent-child.jsonl"), concat!(
        r#"{"sessionId":"session","agentId":"child","type":"user","uuid":"own","timestamp":"2026-01-01T00:00:10Z","message":{"content":"work"}}"#, "\n"
    )).unwrap();
    let claim = r#"{"toolUseId":"launch"}"#;
    fs::write(children.join("agent-child.meta.json"), claim).unwrap();
    fs::write(children.join("agent-sibling.jsonl"), "{}\n").unwrap();
    let sibling = children.join("agent-sibling.meta.json");
    let limits = Limits::default();
    let mut child = reopen_claude(&store, "session", Some("child"), &limits)
        .unwrap()
        .in_source_scope(ROOT)
        .unwrap();
    let mut activity = None;
    for (disputed, expected) in [
        (false, 1),
        (true, 1),
        (true, 0),
        (false, 1),
        (false, 0),
        (true, 1),
    ] {
        if disputed {
            fs::write(&sibling, claim).unwrap();
        } else if sibling.exists() {
            fs::remove_file(&sibling).unwrap();
        }
        let mut read = fixture
            .observation(
                child.source_id(),
                vec![RouteEvidence::OwnedCwd(folder("one"))],
                true,
            )
            .await;
        read.locator.format = CaptureSourceKind::ClaudeJsonl;
        read.locator.location = store.clone();
        read.locator.native_session_id = "session".into();
        read.locator.native_agent_id = Some("child".into());
        read.source_version = child.capture_version(&limits).unwrap();
        read.evidence.activity = activity
            .get_or_insert_with(|| read.evidence.activity.clone())
            .clone();
        let (_, proof) = child.activity_with_proof(&limits).unwrap();
        read.bind_relationship(&proof).unwrap();
        fixture
            .queue
            .apply_lookup(&policy, &mut read)
            .await
            .unwrap();
        let digest = read.lookup_digest();
        assert_eq!(
            fixture
                .submit(policy.revision, vec![read])
                .await
                .new_deliveries,
            expected
        );
        if expected == 1 {
            fixture
                .queue
                .write(move |tx| {
                    let selection: Vec<u8> = tx.query_row(
                        "SELECT selection FROM sync_deliveries WHERE state='selected'",
                        [],
                        |r| r.get(0),
                    )?;
                    let delivery: Delivery = serde_json::from_slice(&selection)?;
                    assert!(delivery.matches_relationship(&proof));
                    assert_eq!(delivery.lookup_digest(), digest);
                    Ok::<_, PolicyError>(())
                })
                .await
                .unwrap();
            accept_selected(&fixture).await;
        }
    }
}

#[tokio::test]
async fn corrected_claude_launch_on_the_same_root_requires_a_new_receipt() {
    check_claude_receipt_after_correction(false).await;
}

#[tokio::test]
async fn two_ambiguous_claude_launches_cannot_share_a_receipt() {
    check_claude_receipt_after_correction(true).await;
}

async fn check_claude_receipt_after_correction(ambiguous: bool) {
    use antiburn_cloud_capture::{Limits, Relationship, reopen_claude};
    use std::fs;

    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("one".into(), "personal".into(), None)])
        .await;
    let store = fixture.temp.path().canonicalize().unwrap();
    let children = store.join("session/subagents");
    fs::create_dir_all(&children).unwrap();
    let launches = concat!(
        r#"{"sessionId":"session","type":"assistant","message":{"content":["#,
        r#"{"type":"tool_use","name":"Agent","id":"first"},"#,
        r#"{"type":"tool_use","name":"Agent","id":"second"}]}}"#,
        "\n"
    );
    fs::write(
        store.join("session.jsonl"),
        launches.repeat(if ambiguous { 2 } else { 1 }),
    )
    .unwrap();
    fs::write(children.join("agent-child.jsonl"), concat!(
        r#"{"sessionId":"session","agentId":"child","type":"user","uuid":"own","timestamp":"2026-01-01T00:00:10Z","message":{"content":"work"}}"#, "\n"
    )).unwrap();
    let limits = Limits::default();
    let select = |companion: &str| {
        fs::write(children.join("agent-child.meta.json"), companion).unwrap();
        let mut candidate = reopen_claude(&store, "session", Some("child"), &limits)
            .unwrap()
            .in_source_scope(ROOT)
            .unwrap();
        let (activity, proof) = candidate.activity_with_proof(&limits).unwrap();
        (activity, proof, candidate.capture_version(&limits).unwrap())
    };
    let (activity, original, version) = select(r#"{"toolUseId":"first"}"#);
    if ambiguous {
        assert_eq!(original.relationship(), &Relationship::Unknown);
        assert!(original.digest().is_some());
    } else {
        assert!(
            matches!(original.relationship(), Relationship::Child { parent_source_id, .. }
            if parent_source_id == &format!("{ROOT}/session"))
        );
    }
    let mut read = fixture
        .observation(
            &format!("{ROOT}/session/subagents/agent-child"),
            vec![RouteEvidence::OwnedCwd(folder("one"))],
            true,
        )
        .await;
    read.locator.format = CaptureSourceKind::ClaudeJsonl;
    read.locator.location = store.clone();
    read.locator.native_session_id = "session".into();
    read.locator.native_agent_id = Some("child".into());
    read.source_version = version;
    let queue = &fixture.queue;
    read.evidence.activity = queue
        .record_observed_activity(
            &read.fence,
            read.evidence.activity.take(),
            read.evidence.read_at_ms,
        )
        .await
        .unwrap();
    read.bind_relationship(&original).unwrap();
    let routes = queue.lookup_needed(&policy, &read).await.unwrap();
    let receipt = lookup_receipt(&read, routes[0].clone());
    let old_digest = receipt.activity_sha256.clone();
    queue
        .restore_acceptances(policy.revision, vec![receipt])
        .await
        .unwrap();
    assert!(queue.verify_lookup(&policy, &mut read).await.unwrap());

    let (_, equivalent, _) = select(r#"{"extra":{"toolUseId":"second"},"toolUseId":"fi\u0072st"}"#);
    assert_eq!(equivalent, original);
    let (current, corrected, version) = select(r#"{"toolUseId":"second"}"#);
    assert_eq!(current, activity);
    assert_eq!(corrected.relationship(), original.relationship());
    read.source_version = version;
    read.bind_relationship(&corrected).unwrap();
    assert_ne!(read.lookup_digest().unwrap(), old_digest);
    assert!(!queue.verify_lookup(&policy, &mut read).await.unwrap());
    assert_eq!(queue.lookup_needed(&policy, &read).await.unwrap(), routes);
    let delivery = queue
        .lookup_delivery(&policy, &read, &routes[0])
        .await
        .unwrap()
        .unwrap();
    assert!(delivery.matches_relationship(&corrected));
    assert!(!delivery.matches_relationship(&original));
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        1
    );
}

/// Model reapproval with an empty queue and exact Cloud matches. The provider
/// page size stays at eight so a restart never skips an uncommitted page.
#[tokio::test]
#[ignore = "large synthetic reinstall workload"]
async fn restore_5230_sessions_without_measuring_or_selecting_uploads() {
    let fixture = Fixture::new().await;
    let policy = fixture
        .save(0, [("one".into(), "personal".into(), None)])
        .await;
    let queue = &fixture.queue;
    let mut batches = 0;
    let mut restored = 0;
    for start in (0..5230).step_by(8) {
        let mut reads = Vec::new();
        let mut receipts = Vec::new();
        for index in start..(start + 8).min(5230) {
            let id = format!("ses_{index:06}");
            let mut read = fixture
                .observation(
                    &format!("{ROOT}/opencode/{id}"),
                    vec![RouteEvidence::OwnedCwd(folder("one"))],
                    true,
                )
                .await;
            read.locator.native_session_id = id;
            read.locator.format = CaptureSourceKind::OpenCodeSqliteV2;
            read.locator.location = fixture.temp.path().join("opencode.db");
            read.source_version.clear();
            read.evidence.activity = queue
                .record_observed_activity(
                    &read.fence,
                    read.evidence.activity.take(),
                    read.evidence.read_at_ms,
                )
                .await
                .unwrap();
            let routes = queue.lookup_needed(&policy, &read).await.unwrap();
            assert_eq!(routes.len(), 1);
            let delivery = queue
                .lookup_delivery(&policy, &read, &routes[0])
                .await
                .unwrap()
                .unwrap();
            assert_eq!(delivery.lookup_digest(), read.lookup_digest());
            let mut receipt = lookup_receipt(&read, routes[0].clone());
            receipt.capture_id = format!("accepted-{index}");
            receipts.push(receipt);
            reads.push(read);
        }
        batches += 1;
        queue
            .restore_acceptances(policy.revision, receipts)
            .await
            .unwrap();
        for read in &mut reads {
            assert!(queue.verify_lookup(&policy, read).await.unwrap());
            assert!(read.verified_no_work && read.source_version.is_empty());
            restored += 1;
        }
        let mut page = fixture.page(policy.revision, reads).await;
        if start + 8 < 5230 {
            page.coverage.discovering = true;
            page.next_cursor = Some(format!("ses_{:06}", start + 7));
        }
        let result = queue.submit_source_page(page).await.unwrap();
        assert_eq!(result.new_deliveries, 0);
        assert_eq!(result.cursor.sequence, batches);
    }
    assert_eq!((batches, restored), (654, 5230));
    assert_eq!(fixture.delivery_totals().await, (0, 0));
}

#[tokio::test]
async fn deferred_lookup_survives_restart_and_only_blocks_its_destination_until_retry() {
    let mut fixture = Fixture::new().await;
    let policy = fixture
        .save(
            0,
            [
                ("one".into(), "a".into(), None),
                ("two".into(), "b".into(), None),
            ],
        )
        .await;
    let time = now_ms() - 100;
    let mut read = opencode_read(&fixture, &policy, time).await;
    let routes = fixture.queue.lookup_needed(&policy, &read).await.unwrap();
    let blocked = &routes[0];
    let source = vec![read.source_id.clone()];
    let delay = std::time::Duration::from_secs(3600);
    fixture
        .queue
        .defer_lookup(blocked, source.clone(), policy.revision, delay)
        .await
        .unwrap();
    fixture.queue = Queue::open(fixture.temp.path().join("cloud.sqlite"))
        .await
        .unwrap();
    let queue = &fixture.queue;
    assert_eq!(
        queue.lookup_needed(&policy, &read).await.unwrap(),
        routes[1..]
    );
    assert!(
        queue
            .lookup_delivery(&policy, &read, blocked)
            .await
            .unwrap()
            .is_none()
    );
    let check = queue
        .lookup_delivery(&policy, &read, &routes[1])
        .await
        .unwrap()
        .unwrap();
    assert!(check.identity.capture_id.is_empty() && check.source_version.is_empty());
    assert_eq!(check.lookup_digest(), read.lookup_digest());
    assert_eq!(fixture.delivery_totals().await.0, 0);
    read.source_version = "measured".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        1
    );
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert!(
        queue
            .policy_progress(&fixture.owner)
            .await
            .unwrap()
            .coverage
            .gaps
            .contains(&CoverageGap::WorkspaceAccess)
    );
    queue
        .read(move |tx| {
            let selection: Vec<u8> =
                tx.query_row("SELECT selection FROM sync_deliveries", [], |row| {
                    row.get(0)
                })?;
            let selected: Delivery = serde_json::from_slice(&selection)?;
            assert_eq!(
                selected.identity.destination_id,
                check.identity.destination_id
            );
            assert_eq!(selected.approval_ids, check.approval_ids);
            assert_eq!(selected.approved_folders, check.approved_folders);
            assert_eq!(selected.folder_proofs, check.folder_proofs);
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    queue
        .defer_lookup(&routes[1], source.clone(), policy.revision, delay)
        .await
        .unwrap();
    queue
        .write(|tx| {
            assert_eq!(
                tx.execute("UPDATE sync_lookup_retries SET retry_at_ms = 1", [])?,
                1
            );
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    let mut retry = opencode_read(&fixture, &policy, time).await;
    assert_eq!(
        queue.lookup_needed(&policy, &retry).await.unwrap(),
        routes[..1]
    );
    retry.source_version = "measured".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![retry])
            .await
            .new_deliveries,
        1
    );
    assert!(
        !queue
            .policy_progress(&fixture.owner)
            .await
            .unwrap()
            .coverage
            .gaps
            .contains(&CoverageGap::WorkspaceAccess)
    );
    assert_eq!(fixture.delivery_totals().await.0, 2);
}

#[tokio::test]
async fn lookup_admission_retires_only_the_expired_retry_after_the_read_started() {
    let fixture = Fixture::new().await;
    let queue = &fixture.queue;
    let policy = fixture
        .save(
            0,
            [
                ("one".into(), "a".into(), None),
                ("two".into(), "b".into(), None),
            ],
        )
        .await;
    let mut read = opencode_read(&fixture, &policy, now_ms() - 100).await;
    let routes = queue.lookup_needed(&policy, &read).await.unwrap();
    let sources = vec![read.source_id.clone()];
    let delay = std::time::Duration::from_secs(60);
    for workspace in &routes {
        queue
            .defer_lookup(workspace, sources.clone(), policy.revision, delay)
            .await
            .unwrap();
    }
    let deadline = read.evidence.read_at_ms + 1;
    if now_ms() < deadline {
        tokio::time::sleep(std::time::Duration::from_millis(1)).await;
    }
    queue
        .write(move |tx| {
            tx.execute(
                "UPDATE sync_lookup_retries SET retry_at_ms = ?1",
                [deadline],
            )?;
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    assert_eq!(queue.lookup_needed(&policy, &read).await.unwrap(), routes);
    assert!(
        queue
            .lookup_delivery(&policy, &read, &routes[0])
            .await
            .unwrap()
            .is_some()
    );
    queue
        .defer_lookup(&routes[1], sources, policy.revision, delay)
        .await
        .unwrap();
    assert!(
        queue
            .lookup_delivery(&policy, &read, &routes[1])
            .await
            .unwrap()
            .is_none()
    );
    read.source_version = "measured".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        1
    );
}

#[tokio::test]
async fn preview_miss_cannot_route_a_saved_observation_after_a_destination_change() {
    let fixture = Fixture::new().await;
    let queue = &fixture.queue;
    let policy = fixture.save(0, [("one".into(), "a".into(), None)]).await;
    let time = now_ms() - 10;
    let mut read = opencode_read(&fixture, &policy, time).await;
    let workspace = queue.lookup_needed(&policy, &read).await.unwrap().remove(0);
    queue
        .defer_lookup(
            &workspace,
            vec![read.source_id.clone()],
            policy.revision,
            std::time::Duration::from_secs(60),
        )
        .await
        .unwrap();
    read.source_version = "measured".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        0
    );
    queue
        .write(|tx| {
            tx.execute("UPDATE sync_lookup_retries SET retry_at_ms = 1", [])?;
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    let preview = opencode_read(&fixture, &policy, time).await;
    assert!(
        queue
            .lookup_delivery(&policy, &preview, &workspace)
            .await
            .unwrap()
            .is_some()
    );
    queue.abandon_observation(preview.fence).await.unwrap();
    fixture
        .save(policy.revision, [("one".into(), "b".into(), None)])
        .await;
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(fixture.delivery_totals().await.0, 0);
}

#[tokio::test]
async fn editing_approvals_cannot_replay_a_measured_partial_lookup() {
    let fixture = Fixture::new().await;
    let first = ("one".into(), "a".into(), None);
    let second = ("two".into(), "b".into(), None);
    let policy = fixture.save(0, [first.clone(), second]).await;
    let queue = &fixture.queue;
    let time = now_ms() - 10;
    let mut read = opencode_read(&fixture, &policy, time).await;
    let routes = queue.lookup_needed(&policy, &read).await.unwrap();
    queue
        .restore_acceptances(
            policy.revision,
            vec![lookup_receipt(&read, routes[0].clone())],
        )
        .await
        .unwrap();
    queue
        .defer_lookup(
            &routes[1],
            vec![read.source_id.clone()],
            policy.revision,
            std::time::Duration::from_secs(60),
        )
        .await
        .unwrap();
    read.source_version = "measured".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        0
    );
    let next = fixture
        .save(policy.revision, [first, ("two".into(), "c".into(), None)])
        .await;
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(fixture.delivery_totals().await.0, 0);
    let mut fresh = opencode_read(&fixture, &next, time).await;
    let routes = queue.lookup_needed(&next, &fresh).await.unwrap();
    assert!(routes.iter().any(|workspace| workspace.id == "c"));
    fresh.source_version = "measured".into();
    assert_eq!(
        fixture
            .submit(next.revision, vec![fresh])
            .await
            .new_deliveries,
        2
    );
}

#[tokio::test]
async fn lookup_only_skips_the_restored_destination_and_keeps_pending_work() {
    let fixture = Fixture::new().await;
    let queue = &fixture.queue;
    let policy = fixture
        .save(
            0,
            [
                ("one".into(), "a".into(), None),
                ("two".into(), "b".into(), None),
            ],
        )
        .await;
    let time = now_ms() - 100;
    let mut read = opencode_read(&fixture, &policy, time).await;
    let routes = queue.lookup_needed(&policy, &read).await.unwrap();
    assert_eq!(routes.len(), 2);
    assert!(!queue.has_lookup(&policy, &read).await.unwrap());
    let receipt = lookup_receipt(&read, routes[0].clone());
    queue
        .defer_lookup(
            &routes[0],
            vec![read.source_id.clone()],
            policy.revision,
            std::time::Duration::from_secs(60),
        )
        .await
        .unwrap();
    queue
        .restore_acceptances(policy.revision, vec![receipt])
        .await
        .unwrap();
    assert!(queue.has_lookup(&policy, &read).await.unwrap());
    let mut changed = read.clone();
    changed.evidence.activity.as_mut().unwrap().id = "next".into();
    assert_eq!(
        queue.lookup_needed(&policy, &changed).await.unwrap(),
        routes
    );
    assert_eq!(
        queue.lookup_needed(&policy, &read).await.unwrap(),
        routes[1..]
    );
    read.source_version = "measured".into();
    assert!(!queue.verify_lookup(&policy, &mut read).await.unwrap());
    assert_eq!(read.source_version, "measured");
    let late = lookup_receipt(&read, routes[1].clone());
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        1
    );
    queue
        .restore_acceptances(policy.revision, vec![late])
        .await
        .unwrap();
    let mut repeat = opencode_read(&fixture, &policy, time).await;
    assert!(
        queue
            .lookup_needed(&policy, &repeat)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!queue.verify_lookup(&policy, &mut repeat).await.unwrap());
    queue
        .read(|tx| {
            let selection: Vec<u8> = tx.query_row(
                "SELECT selection FROM sync_deliveries WHERE state = 'selected'",
                [],
                |row| row.get(0),
            )?;
            let delivery: Delivery = serde_json::from_slice(&selection)?;
            assert_eq!(delivery.identity.destination_id, "b");
            assert_eq!(delivery.source_version, "measured");
            assert_eq!(
                tx.query_row("SELECT count(*) FROM sync_lookup_receipts", [], |row| row
                    .get::<_, i64>(
                    0
                ))?,
                1
            );
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    accept_selected(&fixture).await;
    queue
        .verify_accepted_activity(&policy, &mut repeat)
        .await
        .unwrap();
    assert!(repeat.verified_no_work);
    assert!(
        queue
            .lookup_needed(&policy, &repeat)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(!queue.verify_lookup(&policy, &mut repeat).await.unwrap());
    queue.abandon_observation(repeat.fence).await.unwrap();
}

#[tokio::test]
async fn lookup_survives_restart_but_cannot_cover_new_activity_or_a_new_approval() {
    let mut fixture = Fixture::new().await;
    let first = ("one".into(), "a".into(), None);
    let policy = fixture.save(0, [first.clone()]).await;
    let time = now_ms() - 100;
    let mut read = opencode_read(&fixture, &policy, time).await;
    let workspace = fixture
        .queue
        .lookup_needed(&policy, &read)
        .await
        .unwrap()
        .remove(0);
    let receipt = lookup_receipt(&read, workspace);
    fixture
        .queue
        .restore_acceptances(policy.revision, vec![receipt.clone()])
        .await
        .unwrap();
    read.source_version = "measured".into();
    assert!(
        fixture
            .queue
            .verify_lookup(&policy, &mut read)
            .await
            .unwrap()
    );
    assert!(read.verified_no_work && read.source_version.is_empty());
    fixture.submit(policy.revision, vec![read]).await;
    fixture
        .queue
        .write(|tx| {
            tx.execute_batch("ALTER TABLE sync_lookup_receipts DROP COLUMN routing_stale;")?;
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    fixture.queue = Queue::open(fixture.temp.path().join("cloud.sqlite"))
        .await
        .unwrap();
    let mut repeat = opencode_read(&fixture, &policy, time).await;
    assert!(
        fixture
            .queue
            .lookup_needed(&policy, &repeat)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        fixture
            .queue
            .verify_lookup(&policy, &mut repeat)
            .await
            .unwrap()
    );
    let mut changed = repeat.clone();
    changed.evidence.activity.as_mut().unwrap().id = "changed".into();
    assert_eq!(
        fixture
            .queue
            .lookup_needed(&policy, &changed)
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        !fixture
            .queue
            .verify_lookup(&policy, &mut changed)
            .await
            .unwrap()
    );
    fixture.submit(policy.revision, vec![repeat]).await;
    let next = fixture
        .save(policy.revision, [first, ("two".into(), "b".into(), None)])
        .await;
    assert_eq!(
        fixture
            .queue
            .restore_acceptances(policy.revision, vec![receipt])
            .await,
        Err(PolicyError::StaleRevision {
            current: next.revision
        })
    );
    while fixture.queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(fixture.delivery_totals().await.0, 0);
    let mut fresh = opencode_read(&fixture, &next, time).await;
    assert_eq!(
        fixture
            .queue
            .lookup_needed(&next, &fresh)
            .await
            .unwrap()
            .len(),
        2
    );
    assert!(
        !fixture
            .queue
            .verify_lookup(&next, &mut fresh)
            .await
            .unwrap()
    );
    fixture
        .queue
        .abandon_observation(fresh.fence)
        .await
        .unwrap();
}

#[tokio::test]
async fn lookup_checks_membership_pause_and_the_exact_title() {
    let fixture = Fixture::new().await;
    let queue = &fixture.queue;
    let policy = fixture.save(0, [("one".into(), "dest".into(), None)]).await;
    let mut read = fixture
        .observation("codex", vec![RouteEvidence::OwnedCwd(folder("one"))], true)
        .await;
    read.locator.format = CaptureSourceKind::CodexJsonl;
    read.title_fingerprint = Some("b".repeat(64));
    let workspace = queue.lookup_needed(&policy, &read).await.unwrap().remove(0);
    let receipt = lookup_receipt(&read, workspace);
    let mut wrong = receipt.clone();
    wrong.workspace.membership_generation = Some("new".into());
    assert_eq!(
        queue
            .restore_acceptances(policy.revision, vec![receipt.clone(), wrong])
            .await,
        Err(PolicyError::UnavailableChoice)
    );
    assert!(!queue.verify_lookup(&policy, &mut read).await.unwrap());
    let owner = fixture.owner.clone();
    queue
        .write(move |tx| Queue::set_paused_in(tx, &owner, true))
        .await
        .unwrap();
    assert_eq!(
        queue
            .restore_acceptances(policy.revision, vec![receipt.clone()])
            .await,
        Err(PolicyError::UnavailableChoice)
    );
    let owner = fixture.owner.clone();
    queue
        .write(move |tx| Queue::set_paused_in(tx, &owner, false))
        .await
        .unwrap();
    queue
        .restore_acceptances(policy.revision, vec![receipt.clone()])
        .await
        .unwrap();
    let mut verified = read.clone();
    assert!(queue.verify_lookup(&policy, &mut verified).await.unwrap());
    assert!(verified.source_version.is_empty());
    assert!(queue.verify_lookup(&policy, &mut verified).await.unwrap());
    read.title_fingerprint = Some("c".repeat(64));
    assert!(!queue.verify_lookup(&policy, &mut read).await.unwrap());
    let expected = read.lookup_digest();
    let mut other = read.clone();
    other.locator.native_agent_id = Some("child".into());
    assert_ne!(other.lookup_digest(), expected);
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        1
    );
    queue
        .read(move |tx| {
            let selection: Vec<u8> =
                tx.query_row("SELECT selection FROM sync_deliveries", [], |row| {
                    row.get(0)
                })?;
            let delivery: Delivery = serde_json::from_slice(&selection)?;
            assert_eq!(delivery.lookup_digest(), expected);
            let saved: (String, String) = tx.query_row(
                "SELECT activity_sha256, capture_id FROM sync_lookup_receipts",
                [],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )?;
            assert_eq!(
                saved,
                (verified.lookup_digest().unwrap(), "remote-dest".into())
            );
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    accept_selected(&fixture).await;
    other.locator.native_agent_id = None;
    other.title_fingerprint = Some("b".repeat(64));
    assert!(!queue.verify_lookup(&policy, &mut other).await.unwrap());
    queue
        .restore_acceptances(policy.revision, vec![receipt])
        .await
        .unwrap();
    assert!(queue.verify_lookup(&policy, &mut other).await.unwrap());
}

#[tokio::test]
async fn cursor_combines_restored_and_local_receipts_only_for_the_same_activity() {
    let fixture = Fixture::new().await;
    let policy = fixture
        .save(
            0,
            [
                ("one".into(), "a".into(), None),
                ("two".into(), "b".into(), None),
            ],
        )
        .await;
    let time = now_ms() - 100;
    let mut read = opencode_read(&fixture, &policy, time).await;
    read.locator.format = CaptureSourceKind::CursorIdeComposer;
    let queue = &fixture.queue;
    let routes = queue.lookup_needed(&policy, &read).await.unwrap();
    queue
        .restore_acceptances(
            policy.revision,
            vec![lookup_receipt(&read, routes[0].clone())],
        )
        .await
        .unwrap();
    read.source_version = "composer-stream".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![read])
            .await
            .new_deliveries,
        1
    );
    accept_selected(&fixture).await;
    let mut repeat = opencode_read(&fixture, &policy, time).await;
    repeat.locator.format = CaptureSourceKind::CursorIdeComposer;
    queue
        .verify_accepted_activity(&policy, &mut repeat)
        .await
        .unwrap();
    assert!(repeat.verified_no_work);
    repeat.evidence.activity.as_mut().unwrap().id = "new-bubble".into();
    queue
        .verify_accepted_activity(&policy, &mut repeat)
        .await
        .unwrap();
    assert!(!repeat.verified_no_work);
    queue.abandon_observation(repeat.fence).await.unwrap();
}

#[tokio::test]
async fn accepted_opencode_activity_covers_the_sweep_but_cannot_supply_a_new_destination() {
    let mut fixture = Fixture::new().await;
    let first = ("one".into(), "dest".into(), None);
    let policy = fixture.save(0, [first.clone()]).await;
    let time = now_ms() - 100;
    let mut initial = opencode_read(&fixture, &policy, time).await;
    assert!(!initial.verified_no_work);
    initial.source_version = "first-measurement".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![initial])
            .await
            .new_deliveries,
        1
    );
    let mut pending = opencode_read(&fixture, &policy, time).await;
    assert!(!pending.verified_no_work);
    pending.source_version = "first-measurement".into();
    fixture.submit(policy.revision, vec![pending]).await;
    accept_selected(&fixture).await;

    for _ in 0..2 {
        let repeat = opencode_read(&fixture, &policy, time).await;
        assert!(repeat.verified_no_work);
        let page = fixture.submit(policy.revision, vec![repeat]).await;
        assert_eq!(page.new_deliveries, 0);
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
    }
    fixture.queue = Queue::open(fixture.temp.path().join("cloud.sqlite"))
        .await
        .unwrap();
    let policy = fixture
        .save(policy.revision, [first, ("two".into(), "new".into(), None)])
        .await;
    while fixture.queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(fixture.delivery_totals().await.0, 1);
    assert!(
        fixture
            .queue
            .policy_progress(&fixture.owner)
            .await
            .unwrap()
            .coverage
            .gaps
            .contains(&CoverageGap::IncompleteEvidence)
    );
    let mut changed = opencode_read(&fixture, &policy, time).await;
    assert!(!changed.verified_no_work);
    changed.source_version = "fresh-measurement".into();
    assert_eq!(
        fixture
            .submit(policy.revision, vec![changed])
            .await
            .new_deliveries,
        1
    );
    fixture
        .queue
        .read(|tx| {
            let selection: Vec<u8> = tx.query_row(
                "SELECT selection FROM sync_deliveries WHERE state = 'selected'",
                [],
                |row| row.get(0),
            )?;
            let delivery: Delivery = serde_json::from_slice(&selection)?;
            assert_eq!(delivery.identity.destination_id, "new");
            assert_eq!(delivery.source_version, "fresh-measurement");
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    let partial = opencode_read(&fixture, &policy, time).await;
    assert!(!partial.verified_no_work);
    fixture
        .queue
        .abandon_observation(partial.fence)
        .await
        .unwrap();
}

#[tokio::test]
async fn opencode_routing_rechecks_checkout_review_after_preflight() {
    let fixture = Fixture::new().await;
    let policy = fixture.save(0, [("one".into(), "dest".into(), None)]).await;
    let time = now_ms() - 100;
    let mut initial = opencode_read(&fixture, &policy, time).await;
    initial.source_version = "measured".into();
    fixture.submit(policy.revision, vec![initial]).await;
    accept_selected(&fixture).await;
    let read = opencode_read(&fixture, &policy, time).await;
    assert!(read.verified_no_work);
    let mut changed = read.clone();
    changed.evidence.activity.as_mut().unwrap().id = "other-activity".into();
    fixture
        .queue
        .verify_accepted_activity(&policy, &mut changed)
        .await
        .unwrap();
    assert!(!changed.verified_no_work);
    fixture.queue.write(|tx| {
        tx.execute("UPDATE sync_delivery_policy SET evidence = CAST(json_remove(CAST(evidence AS TEXT), '$.checkout_scan_version') AS BLOB)", [])?;
        Ok::<_, PolicyError>(())
    }).await.unwrap();
    let page = fixture.submit(policy.revision, vec![read]).await;
    assert_eq!(page.new_deliveries, 0);
    assert!(
        fixture
            .queue
            .policy_progress(&fixture.owner)
            .await
            .unwrap()
            .coverage
            .gaps
            .contains(&CoverageGap::IncompleteEvidence)
    );
    let mut review = opencode_read(&fixture, &policy, time).await;
    assert!(!review.verified_no_work);
    review.source_version = "measured".into();
    let page = fixture.submit(policy.revision, vec![review]).await;
    assert_eq!(page.new_deliveries, 1);
}

#[tokio::test]
async fn only_an_older_accepted_capture_needs_one_checkout_review_after_restart() {
    let mut fixture = Fixture::new().await;
    let policy = fixture
        .save(
            0,
            [
                ("folder".into(), "dest".into(), None),
                ("first".into(), "dest".into(), None),
            ],
        )
        .await;
    let time = now_ms() - 100;
    for (pass, expected) in [3, 1, 0, 1, 0].into_iter().enumerate() {
        let mut observations = Vec::new();
        for source in ["legacy", "current", "other-workspace"] {
            let routes = if source == "other-workspace" {
                ["folder", "unapproved"]
            } else {
                ["first", "folder"]
            };
            let mut read = fixture
                .observation(
                    source,
                    routes.map(|id| RouteEvidence::OwnedCwd(folder(id))).into(),
                    true,
                )
                .await;
            read.locator.format = CaptureSourceKind::ClaudeJsonl;
            read.evidence.activity.as_mut().unwrap().unix_millis = time;
            let root = fixture.temp.path();
            read.capture_folders = vec![root.join("a"), root.join("b")];
            read.recorded_cwds = Some(read.capture_folders.clone());
            read.folder_proofs = vec![
                FolderProof {
                    path: root.join("a"),
                    directory_id: routes[0].into(),
                    checkout_root: source != "other-workspace",
                },
                FolderProof {
                    path: root.join("b"),
                    directory_id: "folder".into(),
                    checkout_root: true,
                },
            ];
            observations.push(read);
        }
        let page = fixture.submit(policy.revision, observations).await;
        assert_eq!(page.new_deliveries, expected);
        if pass == 0 {
            fixture.queue.write(|tx| {
                tx.execute("UPDATE sync_deliveries SET state = 'accepted', receipt = CAST(json_object('fingerprint', json_object('source_fingerprint', ?1)) AS BLOB)", ["a".repeat(64)])?;
                tx.execute("UPDATE sync_delivery_policy SET evidence = CAST(json_remove(CAST(evidence AS TEXT), '$.checkout_scan_version') AS BLOB)
                    WHERE capture_id IN (SELECT capture_id FROM sync_deliveries WHERE source_id != 'current')", [])?;
                Ok::<_, PolicyError>(())
            }).await.unwrap();
        } else if pass == 1 {
            // Restart with an older review already waiting for a retry.
            fixture.queue.write(|tx| {
                assert_eq!(tx.execute(
                    "UPDATE sync_deliveries SET
                         activity_key = replace(activity_key, ':checkout-v2:', ':checkout-v1:'),
                         selection = CAST(replace(CAST(selection AS TEXT), ':checkout-v2:', ':checkout-v1:') AS BLOB),
                         failures = 1
                     WHERE state = 'selected' AND activity_key LIKE '%:checkout-v2:%'",
                    [],
                )?, 1);
                Ok::<_, PolicyError>(())
            }).await.unwrap();
        } else if pass == 2 || pass == 3 {
            // Only the newer reader can reconsider an absent checkout.
            fixture
                .queue
                .write(|tx| {
                    assert_eq!(
                        tx.execute(
                            "UPDATE sync_deliveries SET state = 'stale' WHERE state = 'selected'",
                            []
                        )?,
                        1
                    );
                    Ok::<_, PolicyError>(())
                })
                .await
                .unwrap();
        }
        fixture.queue = Queue::open(fixture.temp.path().join("cloud.sqlite"))
            .await
            .unwrap();
    }
    let selected = fixture
        .queue
        .read(|tx| {
            let bytes: Vec<u8> = tx.query_row(
                "SELECT selection FROM sync_deliveries WHERE state='stale' AND failures=1",
                [],
                |row| row.get(0),
            )?;
            Ok::<Delivery, PolicyError>(serde_json::from_slice(&bytes)?)
        })
        .await
        .unwrap();
    assert_eq!(selected.identity.source_id, "legacy");
    assert!(selected.activity_key.contains(":checkout-v1:"));
    assert_eq!(selected.checkout_review().unwrap().1, "a".repeat(64));
    assert_eq!(selected.activity_and_title(), ("activity", None));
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
    assert!(!saved.evidence.routes_complete);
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
    // Poll cleanup first so it takes the permit. Keep the writer locked until
    // that attempt returns. The timeout only guards a hang in the busy wait.
    let permit = tokio::select! {
        biased;
        () = &mut cleanup => panic!("cleanup ended while the database was locked"),
        permit = tokio::time::timeout(Duration::from_secs(30), fixture.queue.blocking.acquire()) => {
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
    let policy = fixture
        .save(
            0,
            (0..65).map(|i| (format!("folder-{i}"), format!("dest-{i}"), None)),
        )
        .await;
    let routes = (0..65)
        .map(|i| RouteEvidence::OwnedCwd(folder(format!("folder-{i}"))))
        .collect();
    let observation = fixture.observation("fanout", routes, true).await;
    let page = fixture.page(policy.revision, vec![observation]).await;
    fixture
        .queue
        .write(move |tx| stage_page(tx, page))
        .await
        .unwrap()
        .unwrap();
    let owner = fixture.owner.clone();
    assert!(matches!(
        fixture
            .queue
            .write(move |tx| { resume_page(tx, &owner, &serde_json::to_string(&owner)?, ROOT) })
            .await
            .unwrap(),
        PageTurn::Pending
    ));
    assert_eq!(
        fixture.delivery_totals().await.0,
        WORKSPACES_PER_TRANSACTION
    );
    let competing = fixture.observation("fanout", Vec::new(), false).await;
    let competing_page = fixture.page(policy.revision, vec![competing]).await;
    assert_eq!(
        fixture.queue.submit_source_page(competing_page).await,
        Err(PolicyError::StaleCursor)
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
    let result = reopened
        .resume_source_page(&fixture.owner, ROOT)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(result.new_deliveries, 65);
    assert_eq!(result.cursor.sequence, 1);
    assert_eq!(fixture.delivery_totals().await.0, 65);
}

#[tokio::test]
async fn observation_fanout_respects_encoded_selection_and_evidence_bytes() {
    let fixture = Fixture::new().await;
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
    assert_eq!(fixture.submit(0, vec![observation]).await.new_deliveries, 0);
    fixture
        .save(
            0,
            (0..48).map(|i| (format!("folder-{i}"), format!("dest-{i}"), None)),
        )
        .await;
    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    let (count, bytes) = fixture.delivery_totals().await;
    assert_eq!(count, WORKSPACES_PER_TRANSACTION);
    assert!(bytes <= MAX_BATCH_BYTES);

    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    let (next_count, next_bytes) = fixture.delivery_totals().await;
    assert!(next_count > count);
    assert!(next_bytes - bytes <= MAX_BATCH_BYTES);
    while fixture.queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(fixture.delivery_totals().await.0, 48);
}

#[tokio::test]
async fn reevaluation_keeps_its_observation_when_an_incomplete_read_races() {
    let fixture = Fixture::new().await;
    let workspace_count = WORKSPACES_PER_TRANSACTION + 1;
    let routes = (0..workspace_count)
        .map(|i| RouteEvidence::OwnedCwd(folder(format!("folder-{i}"))))
        .collect();
    let saved = fixture.observation("fanout", routes, true).await;
    fixture.submit(0, vec![saved]).await;
    let policy = fixture
        .save(
            0,
            (0..workspace_count).map(|i| (format!("folder-{i}"), format!("dest-{i}"), None)),
        )
        .await;

    let mut racing = fixture.observation("fanout", Vec::new(), false).await;
    racing.evidence.routes_complete = false;
    racing.evidence.activity.as_mut().unwrap().id = "racing".into();
    let read_at_ms = racing.evidence.read_at_ms;
    let page = fixture.page(policy.revision, vec![racing]).await;
    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    assert_eq!(
        fixture.delivery_totals().await.0,
        WORKSPACES_PER_TRANSACTION
    );
    assert_eq!(
        fixture.queue.submit_source_page(page).await,
        Err(PolicyError::StaleCursor)
    );
    assert_eq!(
        fixture
            .queue
            .load_source_cursor(&fixture.owner, ROOT)
            .await
            .unwrap()
            .sequence,
        1
    );
    let saved_read: i64 = fixture
        .queue
        .read(|tx| {
            Ok::<_, PolicyError>(tx.query_row(
                "SELECT first_read_at_ms FROM cloud_policy_activity WHERE activity_id = 'racing'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    assert_eq!(saved_read, read_at_ms);
    assert!(
        fixture
            .queue
            .begin_observation(&fixture.owner, "fanout")
            .await
            .unwrap()
            .is_none()
    );
    let unrelated = fixture
        .queue
        .begin_observation(&fixture.owner, "unrelated")
        .await
        .unwrap()
        .unwrap();
    fixture.queue.abandon_observation(unrelated).await.unwrap();

    assert!(fixture.queue.reevaluate_saved_page().await.unwrap());
    assert_eq!(fixture.delivery_totals().await.0, workspace_count);
    let completed = fixture
        .queue
        .begin_observation(&fixture.owner, "fanout")
        .await
        .unwrap()
        .unwrap();
    fixture.queue.abandon_observation(completed).await.unwrap();
}

#[tokio::test]
async fn reopen_routes_saved_work_from_a_legacy_continuation() {
    let fixture = Fixture::new().await;
    let saved = fixture
        .observation(
            "legacy",
            vec![RouteEvidence::OwnedCwd(folder("folder"))],
            true,
        )
        .await;
    fixture.submit(0, vec![saved]).await;
    fixture
        .save(0, [("folder".into(), "team".into(), None)])
        .await;
    let owner = fixture.owner.clone();
    fixture
        .queue
        .write(move |tx| {
            tx.execute_batch(
                "CREATE TABLE sync_pending_routes (owner TEXT NOT NULL, source_id TEXT NOT NULL,
                 PRIMARY KEY (owner, source_id)) STRICT;
             DELETE FROM sync_policy_reevaluation;",
            )?;
            tx.execute(
                "INSERT INTO sync_pending_routes VALUES (?1, 'legacy')",
                [serde_json::to_string(&owner)?],
            )?;
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();

    let reopened = Queue::open(fixture.temp.path().join("cloud.sqlite"))
        .await
        .unwrap();
    assert!(reopened.reevaluate_saved_page().await.unwrap());
    assert_eq!(fixture.delivery_totals().await.0, 1);
}

#[tokio::test]
async fn invalid_selection_records_a_gap_without_stopping_reevaluation() {
    let fixture = Fixture::new().await;
    let mut routes = vec![
        RouteEvidence::OwnedCwd(folder("good")),
        RouteEvidence::OwnedCwd(folder("bad")),
    ];
    routes.extend(
        (0..WORKSPACES_PER_TRANSACTION)
            .map(|i| RouteEvidence::OwnedCwd(folder(format!("before-{i}")))),
    );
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
                ("bad".into(), "z".into(), None),
            ]
            .into_iter()
            .chain(
                (0..WORKSPACES_PER_TRANSACTION)
                    .map(|i| (format!("before-{i}"), format!("before-{i}"), None)),
            )
            .chain((0..100).map(|i| (format!("cwd-{i}"), "z".into(), None))),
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
    let first_url = "https://git.example.test/groups/first";
    let second_url = "https://git.example.test/groups/second";
    let first = (
        "first".into(),
        "team".into(),
        Some(RepositoryId(first_url.into())),
    );
    let second = (
        "second".into(),
        "team".into(),
        Some(RepositoryId(second_url.into())),
    );
    let policy = fixture
        .save(0, [first.clone(), second.clone(), unpinned.clone()])
        .await;
    let mut routes = vec![RouteEvidence::PullRequest(repo)];
    for (id, url) in [("first", first_url), ("second", second_url)] {
        routes.push(RouteEvidence::PiRepositoryAction(
            RepositoryId(url.into()),
            RepositoryActionTarget::GitFetch {
                url: url.into(),
                tool: ToolRecordBinding {
                    call_entry_id: format!("{id}-call"),
                    call_id: format!("{id}-tool"),
                    result_entry_id: format!("{id}-result"),
                },
            },
        ));
    }
    let observation = fixture.observation("pinned", routes, false).await;
    let legacy_origin = SourceEvidence {
        routes: vec![RouteEvidence::PiOrigin(
            FolderEvidence {
                folders: vec!["first".into()],
                checkout_origin: Some(RepositoryId(first_url.into())),
            },
            RecordedGitOrigin {
                fetch_url: first_url.into(),
                tool: ToolRecordBinding {
                    call_entry_id: "legacy-call".into(),
                    call_id: "legacy-tool".into(),
                    result_entry_id: "legacy-result".into(),
                },
                recorded_cwd: None,
            },
        )],
        ..observation.evidence.clone()
    };
    assert_eq!(
        resolve(&policy, &legacy_origin),
        Routing::Matched(BTreeMap::new())
    );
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
    assert_eq!(evidence.routes.len(), 3);
    let pinned_ids: BTreeSet<_> = policy
        .approvals
        .iter()
        .filter_map(|approval| match &approval.rule {
            ApprovalRule::Origin(repo) if repo.0 == first_url || repo.0 == second_url => {
                Some(approval.id)
            }
            _ => None,
        })
        .collect();
    assert_eq!(delivery.approval_ids, pinned_ids);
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
            let evidence: SourceEvidence = serde_json::from_slice(&evidence)?;
            assert_eq!(delivery.approval_ids.len(), 1);
            assert_eq!(evidence.routes, routes);
            let id = &delivery.identity.capture_id;
            ids.push(id.clone());
            if delivery.identity.source_id == "legacy" {
                delivery.approval_ids.insert(origin_id);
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
