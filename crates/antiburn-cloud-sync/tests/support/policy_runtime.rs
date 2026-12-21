//! Policy and delivery queue checks through the headless worker.

use super::*;
use antiburn_cloud_capture::activity::ActivityEvidence;
use antiburn_cloud_sync::{
    policy::{
        Activity, Coverage, CoverageGap, FolderChoice, FolderDecision, FolderEvidence,
        FolderRoutes, PolicyError, PolicyOwner, RepositoryId, RouteEvidence, SaveAuthority,
        SourceEvidence, Workspace,
    },
    queue::{QueueError, SourceObservation, SourcePage},
};
use std::collections::BTreeMap;

const SCOPE: &str = "policy-source";
const READ_AT: i64 = 1_767_225_610_000;

fn policy_owner(server: &Loopback) -> PolicyOwner {
    PolicyOwner {
        issuer: server.service.issuer.clone(),
        resource: server.service.resource.clone(),
        account_id: "synthetic-account".into(),
    }
}

fn folder(owner: &PolicyOwner, id: &str, destination: &str) -> (String, FolderChoice) {
    (
        id.into(),
        FolderChoice {
            id: id.into(),
            parent: None,
            decision: FolderDecision::Approved {
                workspace: Workspace {
                    owner: owner.clone(),
                    id: destination.into(),
                    membership_generation: (destination == "synthetic-team")
                        .then(|| "synthetic-membership".into()),
                },
                source_scopes: [SCOPE.into()].into(),
                inherited: false,
                routes: FolderRoutes::Full { origin: None },
            },
        },
    )
}

fn authority(choices: &BTreeMap<String, FolderChoice>) -> SaveAuthority {
    let mut proof = SaveAuthority::default();
    for choice in choices.values() {
        if let FolderDecision::Approved {
            workspace, routes, ..
        } = &choice.decision
        {
            proof.workspaces.insert(workspace.clone());
            proof
                .folder_scopes
                .insert((choice.id.clone(), SCOPE.into()));
            if let FolderRoutes::Full {
                origin: Some(origin),
            } = routes
            {
                proof.origins.insert(choice.id.clone(), origin.clone());
            }
        }
    }
    proof
}

fn complete() -> Coverage {
    Coverage {
        discovering: false,
        gaps: Default::default(),
    }
}

fn cwd(id: &str) -> RouteEvidence {
    RouteEvidence::OwnedCwd(FolderEvidence {
        folders: vec![id.into()],
        checkout_origin: None,
    })
}

async fn observe(
    queue: &Queue,
    owner: &PolicyOwner,
    delivery: &Delivery,
    read_at_ms: i64,
    routes: Vec<RouteEvidence>,
) -> SourceObservation {
    let fence = queue
        .begin_observation(owner, &delivery.identity.source_id)
        .await
        .unwrap()
        .unwrap();
    let delivery = delivery.clone();
    tokio::task::spawn_blocking(move || {
        let limits = Limits::default();
        let candidate = provider(delivery.locator.format)
            .reopen(&delivery.locator, &limits)
            .unwrap();
        let mut candidate = ProjectSelection::new(delivery.approved_folders.clone())
            .unwrap()
            .admit(&candidate)
            .unwrap()
            .unwrap();
        let (activity, proof) = candidate.activity_with_proof(&limits).unwrap();
        let ActivityEvidence::Verified {
            latest_unix_millis,
            fingerprint,
        } = activity
        else {
            panic!("expected owned activity")
        };
        #[cfg(unix)]
        let title_fingerprint = observed_title(&delivery, &candidate).and_then(|section| {
            antiburn_cloud_capture::title::fingerprint(&section, candidate.native_session_id())
                .map(str::to_owned)
        });
        #[cfg(not(unix))]
        let title_fingerprint = None;
        let mut read = SourceObservation {
            verified_no_work: false,
            fence,
            source_id: delivery.identity.source_id,
            locator: delivery.locator,
            source_version: candidate.capture_version(&limits).unwrap(),
            title_fingerprint,
            evidence: SourceEvidence {
                source_scope: SCOPE.into(),
                read_at_ms,
                activity: Some(Activity {
                    id: fingerprint,
                    unix_millis: latest_unix_millis,
                    first_read_at_ms: 0,
                }),
                routes,
                routes_complete: true,
            },
            capture_folders: delivery.approved_folders,
            recorded_cwds: delivery.recorded_cwds,
            folder_proofs: Vec::new(),
            pi_origin_cwd: None,
        };
        read.bind_relationship(&proof).unwrap();
        read
    })
    .await
    .unwrap()
}

#[tokio::test]
async fn overlapping_approvals_reuse_receipts_after_restart_and_only_send_child_edits() {
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let service = server.service.clone();
    let (tree, parent, child, path) = tokio::task::spawn_blocking(move || {
        let tree = Tree::new();
        let format = CaptureSourceKind::ClaudeJsonl;
        let root = tree.materialize("claude", format);
        let path = root.join("synthetic-main-session/subagents/agent-synthetic-worker.jsonl");
        let mut source = locator(format, root, "synthetic-main-session", SCOPE);
        let parent = tree.delivery(&service, "parent", 1, source.clone());
        source.native_agent_id = Some("synthetic-worker".into());
        let child = tree.delivery(&service, "child", 1, source);
        (tree, parent, child, path)
    })
    .await
    .unwrap();
    let original = tokio::fs::read_to_string(&path).await.unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let revision = save(
        &queue,
        &owner,
        0,
        [
            folder(&owner, "outer", "synthetic-personal"),
            folder(&owner, "inner", "synthetic-personal"),
            folder(&owner, "shared", "synthetic-team"),
        ]
        .into(),
    )
    .await;
    drop(queue);
    for (sequence, expected) in [2, 0, 0, 1, 0].into_iter().enumerate() {
        if sequence == 2 {
            tokio::fs::write(&path, &original).await.unwrap();
        } else if sequence == 3 {
            let mut edited = original.clone();
            for second in [4, 5] {
                edited.push_str(
                    &original
                        .replace("worker-record", &format!("worker-{second}"))
                        .replace("03.000Z", &format!("0{second}.000Z")),
                );
            }
            tokio::fs::write(&path, edited).await.unwrap();
        }
        let queue = Queue::open(tree.db_path()).await.unwrap();
        let policy = queue.load_policy(&owner).await.unwrap();
        let mut reads = Vec::new();
        let mut lookups = Vec::new();
        for source in [&parent, &child] {
            let mut read = observe(
                &queue,
                &owner,
                source,
                READ_AT + sequence as i64,
                vec![cwd("outer"), cwd("inner"), cwd("shared")],
            )
            .await;
            read.evidence.activity = queue
                .record_observed_activity(
                    &read.fence,
                    read.evidence.activity.take(),
                    read.evidence.read_at_ms,
                )
                .await
                .unwrap();
            for workspace in queue.lookup_needed(&policy, &read).await.unwrap() {
                let delivery = queue
                    .lookup_delivery(&policy, &read, &workspace)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(delivery.lookup_digest(), read.lookup_digest());
                if workspace.id == "synthetic-team" {
                    assert!(sequence == 0 || (sequence == 3 && source.identity == child.identity));
                    queue
                        .restore_acceptances(
                            policy.revision,
                            vec![antiburn_cloud_sync::queue::LookupAcceptance {
                                workspace,
                                source_id: read.source_id.clone(),
                                activity_sha256: read.lookup_digest().unwrap(),
                                capture_id: format!(
                                    "remote-{}-{sequence}",
                                    source.identity.capture_id
                                ),
                                source_fingerprint: "a".repeat(64),
                            }],
                        )
                        .await
                        .unwrap();
                    continue;
                }
                lookups.push(delivery.identity.source_id);
            }
            let mut shared_only = read.clone();
            shared_only.evidence.routes = vec![cwd("shared")];
            assert!(
                queue
                    .verify_lookup(&policy, &mut shared_only)
                    .await
                    .unwrap()
            );
            assert!(queue.apply_lookup(&policy, &mut read).await.unwrap());
            assert!(!read.verified_no_work);
            reads.push(read);
        }
        assert_eq!(lookups.len(), expected);
        if expected == 1 {
            assert_eq!(lookups[0], child.identity.source_id);
        }
        let mut batch = page(&owner, revision, sequence as i64, reads.remove(0));
        batch.observations.extend(reads);
        assert_eq!(
            queue
                .submit_source_page(batch)
                .await
                .unwrap()
                .new_deliveries,
            expected
        );
        let traffic = || {
            let state = server.state.lock().unwrap();
            (
                state.reserves.len(),
                state.control_requests,
                state.put_order.len(),
                state.put_body_bytes,
            )
        };
        let before = traffic();
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        until_checked(&server, async || {
            read_live_queue(
                async || queue.policy_progress(&owner).await,
                PolicyError::StorageUnavailable,
            )
            .await
            .uploads_left
                == 0
        })
        .await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let after = traffic();
        assert_eq!(after.0 - before.0, expected);
        if expected == 0 {
            assert_eq!(after, before);
        } else {
            assert!(after.3 > before.3);
            let state = server.state.lock().unwrap();
            let mut sent: Vec<_> = state.reserves[before.0..]
                .iter()
                .map(|(request, _)| request.identity.source_id.clone())
                .collect();
            lookups.sort();
            sent.sort();
            assert_eq!(sent, lookups);
        }
        println!(
            "pass={sequence} control={} puts={} payload_bytes={}",
            after.1 - before.1,
            after.2 - before.2,
            after.3 - before.3
        );
    }
}

#[cfg(unix)]
#[tokio::test]
async fn title_changes_create_deliveries_without_changing_native_transcript() {
    use serde_json::{Value, json};
    use sha2::Digest;

    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let service = server.service.clone();
    let id = "019b76da-a801-7000-8000-000000000002";
    let (tree, native, index, delivery) = tokio::task::spawn_blocking(move || {
        let tree = Tree::new();
        let format = CaptureSourceKind::CodexJsonl;
        let root = tree.materialize("codex", format);
        let path = root.join(format!("2026/01/01/rollout-2026-01-01T00-00-00-{id}.jsonl"));
        let native = fs::read(&path).unwrap();
        let index = root.parent().unwrap().join("session_index.jsonl");
        let delivery = tree.delivery(&service, "unused", 1, locator(format, path, id, SCOPE));
        (tree, native, index, delivery)
    })
    .await
    .unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "reviewed", "synthetic-personal")].into(),
    )
    .await;
    let mut manifests = Vec::new();
    server.state.lock().unwrap().hold_integrity = true;
    for (sequence, (title, expected_deliveries)) in [
        (Some(json!("Plan the trail")), 1),
        (None, 0),
        (Some(json!("Map the trail")), 1),
        (Some(Value::Null), 1),
        (Some(json!("Plan the trail")), 1),
    ]
    .into_iter()
    .enumerate()
    {
        if let Some(title) = title {
            let thread_name = title.as_str().unwrap_or("");
            tokio::fs::write(
                &index,
                format!(
                    "{}\n",
                    json!({"id":id,"thread_name":thread_name,"updated_at":"2026-01-01T00:00:00Z"})
                ),
            )
            .await
            .unwrap();
        } else if tokio::fs::try_exists(&index).await.unwrap() {
            tokio::fs::remove_file(&index).await.unwrap();
        }
        let read = observe(&queue, &owner, &delivery, READ_AT, vec![cwd("reviewed")]).await;
        assert_eq!(read.source_version, delivery.source_version);
        assert_eq!(
            read.title_fingerprint.is_some(),
            expected_deliveries != 0,
            "title lookup at step {sequence}",
        );
        let result = queue
            .submit_source_page(page(&owner, revision, sequence as i64, read))
            .await
            .unwrap();
        assert_eq!(
            result.new_deliveries, expected_deliveries,
            "delivery selection at step {sequence}",
        );
        if expected_deliveries == 0 {
            continue;
        }
        let capture_id: String = queue
            .read(|tx| {
                Ok::<_, QueueError>(tx.query_row(
                    "SELECT capture_id FROM sync_deliveries WHERE state = 'selected'",
                    [],
                    |row| row.get(0),
                )?)
            })
            .await
            .unwrap();
        if sequence == 0 {
            retry_title_after_lost_reservation(&tree, &server, &queue, &index, &capture_id).await;
        }
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, providers(), true)
                .await,
        );
        until_checked(&server, async || {
            server
                .state
                .lock()
                .unwrap()
                .finalizations
                .contains(&capture_id)
        })
        .await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
        let capture = tree.spool().join(&capture_id);
        let record = tokio::fs::read(capture.join("record.json")).await.unwrap();
        let saved: QueueEntry = serde_json::from_slice(&record).unwrap();
        let manifest = saved.manifest.unwrap();
        assert_eq!(manifest.streams[0].expanded_bytes, native.len() as u64);
        let stream = manifest
            .streams
            .iter()
            .find(|stream| stream.stream_id == "transcript")
            .unwrap();
        let expected = sha2::Sha256::digest(&native)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect::<String>();
        assert_eq!(stream.expanded_sha256, expected);
        manifests.push(manifest.metadata_fingerprint);

        if sequence == 0 {
            // Retry with the companion gone and no source provider to reopen.
            let metadata = capture.join("chunk-capture-metadata-00000.gz");
            let bytes = tokio::fs::read(&metadata).await.unwrap();
            tokio::fs::remove_file(&index).await.unwrap();
            let before = server.state.lock().unwrap().status_reads.len();
            let (stop, worker) = start(
                tree.open(queue.clone(), &server.service, Providers::new(), true)
                    .await,
            );
            until_checked(&server, async || {
                server.state.lock().unwrap().status_reads.len() > before
            })
            .await;
            assert_eq!(tokio::fs::read(&metadata).await.unwrap(), bytes);
            stop.send(true).unwrap();
            worker.await.unwrap().unwrap();
        }
        server.accept_integrity(&capture_id);
        let (stop, worker) = start(
            tree.open(queue.clone(), &server.service, Providers::new(), true)
                .await,
        );
        until_checked(&server, async || released(&queue, &capture_id).await).await;
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
    }
    assert_eq!(manifests.len(), 4);
    assert_ne!(manifests[0], manifests[1]);
    assert_ne!(manifests[1], manifests[2]);
    assert_eq!(manifests[0], manifests[3]);
}

#[cfg(unix)]
async fn retry_title_after_lost_reservation(
    tree: &Tree,
    server: &Loopback,
    queue: &Queue,
    index: &Path,
    capture_id: &str,
) {
    server.state.lock().unwrap().lose_first_reservation = true;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(server, async || {
        server.state.lock().unwrap().reserves.len() == 1
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    let bytes = tokio::fs::read(index).await.unwrap();
    tokio::fs::remove_file(index).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(server, async || {
        server.state.lock().unwrap().reserves.len() == 2
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        live_delivery_status(queue, capture_id).await.unwrap().state,
        DeliveryState::Selected,
    );
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.reserves[0], state.reserves[1]);
        assert_eq!(state.manifests, 0);
        assert!(state.cancellations.is_empty());
    }
    tokio::fs::write(index, bytes).await.unwrap();
}

fn page(
    owner: &PolicyOwner,
    revision: i64,
    sequence: i64,
    observation: SourceObservation,
) -> SourcePage {
    SourcePage {
        owner: owner.clone(),
        revision,
        root: SCOPE.into(),
        expected_sequence: sequence,
        next_cursor: None,
        coverage: complete(),
        observations: vec![observation],
    }
}

async fn save(
    queue: &Queue,
    owner: &PolicyOwner,
    revision: i64,
    choices: BTreeMap<String, FolderChoice>,
) -> i64 {
    queue
        .save_policy(
            owner,
            revision,
            choices.clone(),
            authority(&choices),
            READ_AT,
        )
        .await
        .unwrap()
        .revision
}

async fn selected(queue: &Queue) -> (String, Delivery) {
    queue
        .read(|transaction| {
            Ok::<_, QueueError>(transaction.query_row(
                "SELECT capture_id, selection FROM sync_deliveries ORDER BY capture_id LIMIT 1",
                [],
                |row| {
                    Ok((
                        row.get(0)?,
                        serde_json::from_slice::<Delivery>(&row.get::<_, Vec<u8>>(1)?).unwrap(),
                    ))
                },
            )?)
        })
        .await
        .unwrap()
}

#[tokio::test]
async fn recorded_pi_origin_qualifies_after_the_checkout_is_deleted() {
    use serde_json::json;

    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let path = tree.root.join("2026-01-01T00-00-00-000Z_session.jsonl");
    let url = "https://github.com/example/project.git";
    let journal = [
        json!({"type": "session", "id": "session", "version": 3, "cwd": tree.project,
            "timestamp": "2026-01-01T00:00:00Z"}),
        json!({"type": "message", "id": "call", "parentId": null, "cwd": tree.project, "timestamp": "2026-01-01T00:00:01Z",
            "message": {"role": "assistant", "content": [
                {"type": "toolCall", "name": "bash", "id": "remote", "arguments": {"command": "git remote -v"}}
            ]}}),
        json!({"type": "message", "id": "result", "parentId": "call", "timestamp": "2026-01-01T00:00:02Z",
            "message": {"role": "toolResult", "toolName": "bash", "toolCallId": "remote", "isError": false,
                "content": [{"type": "text", "text": format!("origin\t{url} (fetch)\n")}]}}),
    ].iter().map(|entry| format!("{entry}\n")).collect::<String>();
    tokio::fs::write(&path, &journal).await.unwrap();
    let locator = locator(CaptureSourceKind::PiJsonl, path.clone(), "session", SCOPE);
    let service = server.service.clone();
    let (tree, source, proof) = tokio::task::spawn_blocking(move || {
        let source = tree.delivery(&service, "origin", 1, locator);
        let candidate = provider(source.locator.format)
            .reopen(&source.locator, &Limits::default())
            .unwrap();
        let proof = candidate
            .routing_evidence(&Limits::default())
            .unwrap()
            .unwrap()
            .git_origin
            .unwrap();
        (tree, source, proof)
    })
    .await
    .unwrap();
    let repository = RepositoryId("github.com/example/project".into());
    let (id, mut choice) = folder(&owner, "approved-checkout", "synthetic-personal");
    let FolderDecision::Approved { routes, .. } = &mut choice.decision else {
        unreachable!();
    };
    *routes = FolderRoutes::Full {
        origin: Some(repository.clone()),
    };
    let revision = save(&queue, &owner, 0, [(id, choice)].into()).await;
    let mut observation = observe(
        &queue,
        &owner,
        &source,
        READ_AT,
        vec![RouteEvidence::PiOrigin(
            FolderEvidence {
                folders: Vec::new(),
                checkout_origin: Some(repository),
            },
            proof,
        )],
    )
    .await;
    observation.capture_folders.clear();
    observation.pi_origin_cwd = Some(tree.project.clone());
    tokio::fs::remove_dir(&tree.project).await.unwrap();
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 0, observation))
            .await
            .unwrap()
            .new_deliveries,
        1
    );
    let (capture_id, delivery) = selected(&queue).await;
    assert!(delivery.approved_folders.is_empty());
    assert_eq!(
        delivery.pi_origin_cwd.as_deref(),
        Some(tree.project.as_path())
    );
    assert_eq!(delivery.pi_origin_revision, Some(revision));

    let gate = server.stall_first_put(&capture_id);
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || server.state.lock().unwrap().in_flight == 1).await;

    let mut choices = queue.load_policy(&owner).await.unwrap().choices;
    choices.insert(
        "other".into(),
        FolderChoice {
            id: "other".into(),
            parent: None,
            decision: FolderDecision::Excluded,
        },
    );
    let paths = [
        ("approved-checkout".into(), tree.root.join("alternate")),
        ("other".into(), tree.root.join("unrelated")),
    ]
    .into();
    queue
        .write({
            let owner = owner.clone();
            move |tx| {
                Queue::set_paused_in(tx, &owner, true)?;
                Queue::set_folder_paths_in(tx, &owner, &paths)?;
                let proof = authority(&choices);
                Queue::save_policy_in(tx, &owner, revision, choices, &proof, READ_AT + 1)
            }
        })
        .await
        .unwrap();
    gate.add_permits(1);
    assert_eq!(
        queue.status(&capture_id).await.unwrap().unwrap().state,
        DeliveryState::Frozen
    );
    queue
        .write(move |tx| Queue::set_paused_in(tx, &owner, false))
        .await
        .unwrap();
    until(async || released(&queue, &capture_id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let receipt = queue
        .status(&capture_id)
        .await
        .unwrap()
        .unwrap()
        .receipt
        .unwrap();
    assert_eq!(receipt.status.identity, delivery.identity);
    assert_eq!(tokio::fs::read_to_string(path).await.unwrap(), journal);
}

#[tokio::test]
async fn live_checkout_origin_persists_the_exact_checkout_and_captures_the_owned_cwd() {
    use antiburn_cloud_sync::queue::{FolderProof, LiveOriginProof};

    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let (id, mut choice) = folder(&owner, "approved-checkout", "synthetic-personal");
    let repository = RepositoryId("github.com/example/project".into());
    let FolderDecision::Approved { routes, .. } = &mut choice.decision else {
        unreachable!()
    };
    *routes = FolderRoutes::Full {
        origin: Some(repository.clone()),
    };
    let revision = save(&queue, &owner, 0, [(id, choice)].into()).await;
    let proof = LiveOriginProof {
        cwd: tree.project.clone(),
        checkout: FolderProof {
            path: tree.project.clone(),
            directory_id: "alternate-checkout".into(),
            checkout_root: true,
        },
        repository,
    };
    let mut observation = observe(
        &queue,
        &owner,
        &source,
        READ_AT,
        vec![RouteEvidence::LiveCheckoutOrigin {
            folders: vec!["alternate-checkout".into()],
            proof: proof.clone(),
        }],
    )
    .await;
    observation.folder_proofs.push(proof.checkout.clone());
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 0, observation))
            .await
            .unwrap()
            .new_deliveries,
        1
    );
    let (capture_id, delivery) = selected(&queue).await;
    assert_eq!(
        delivery.approved_folders.as_slice(),
        std::slice::from_ref(&tree.project)
    );
    assert_eq!(delivery.live_origins, [proof]);
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || released(&queue, &capture_id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let receipt = queue
        .status(&capture_id)
        .await
        .unwrap()
        .unwrap()
        .receipt
        .unwrap();
    assert_eq!(receipt.status.identity, delivery.identity);
}

#[tokio::test]
async fn changed_recorded_cwd_marks_the_selection_stale_before_reservation() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let nested = tree.project.join("nested");
    fs::create_dir(&nested).unwrap();
    let transcript = &source.locator.location;
    let changed = fs::read_to_string(transcript)
        .unwrap()
        .replace(tree.project.to_str().unwrap(), nested.to_str().unwrap());
    fs::write(transcript, changed).unwrap();
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "approved", "synthetic-personal")].into(),
    )
    .await;
    let mut read = observe(&queue, &owner, &source, READ_AT, vec![cwd("approved")]).await;
    read.recorded_cwds = Some(vec![tree.project.clone()]);
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 0, read))
            .await
            .unwrap()
            .new_deliveries,
        1,
    );
    let (capture_id, _) = selected(&queue).await;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || {
        live_delivery_status(&queue, &capture_id)
            .await
            .is_some_and(|status| status.state == DeliveryState::Stale && status.receipt.is_none())
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert!(server.state.lock().unwrap().reserves.is_empty());
}

#[tokio::test]
async fn frozen_folder_delivery_can_keep_its_original_origin_grant() {
    use antiburn_cloud_sync::queue::{FolderProof, LiveOriginProof};

    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let repository = RepositoryId("github.com/example/project".into());
    let mut choices: BTreeMap<_, _> = ["other-checkout", "owned-checkout"]
        .map(|id| folder(&owner, id, "synthetic-personal"))
        .into();
    for choice in choices.values_mut() {
        let FolderDecision::Approved { routes, .. } = &mut choice.decision else {
            unreachable!()
        };
        *routes = FolderRoutes::Full {
            origin: Some(repository.clone()),
        };
    }
    let revision = save(&queue, &owner, 0, choices.clone()).await;
    let proof = LiveOriginProof {
        cwd: tree.project.clone(),
        checkout: FolderProof {
            path: tree.project.clone(),
            directory_id: "checkout-identity".into(),
            checkout_root: true,
        },
        repository,
    };
    let mut read = observe(
        &queue,
        &owner,
        &source,
        READ_AT,
        vec![
            cwd("owned-checkout"),
            RouteEvidence::LiveCheckoutOrigin {
                folders: vec!["owned-checkout".into()],
                proof: proof.clone(),
            },
        ],
    )
    .await;
    let unrelated = tree.root.join("unrelated");
    read.folder_proofs.extend([
        proof.checkout.clone(),
        FolderProof {
            path: unrelated.clone(),
            directory_id: "raw-unrelated".into(),
            checkout_root: false,
        },
    ]);
    queue
        .submit_source_page(page(&owner, revision, 0, read))
        .await
        .unwrap();
    let (capture_id, delivery) = selected(&queue).await;
    assert_eq!(delivery.approval_ids.len(), 2);
    assert_eq!(
        delivery.live_origins.as_slice(),
        std::slice::from_ref(&proof)
    );
    let gate = server.stall_first_put(&capture_id);
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || server.state.lock().unwrap().in_flight == 1).await;
    choices.remove("owned-checkout");
    choices.insert(
        "new-exclusion".into(),
        FolderChoice {
            id: "new-exclusion".into(),
            parent: None,
            decision: FolderDecision::Excluded,
        },
    );
    let revised = queue
        .write({
            let owner = owner.clone();
            move |tx| {
                Queue::set_folder_paths_in(
                    tx,
                    &owner,
                    &[("new-exclusion".into(), unrelated)].into(),
                )?;
                let authority = authority(&choices);
                Ok::<_, PolicyError>(
                    Queue::save_policy_in(tx, &owner, revision, choices, &authority, READ_AT)?
                        .revision,
                )
            }
        })
        .await
        .unwrap();
    assert_eq!(
        queue.status(&capture_id).await.unwrap().unwrap().state,
        DeliveryState::Frozen
    );
    queue
        .read(move |tx| {
            assert_eq!(Queue::verified_routes_in(tx, &delivery, false, &[])?, None);
            assert_eq!(
                Queue::verified_routes_in(tx, &delivery, false, &[proof])?,
                Some(revised)
            );
            Ok::<_, PolicyError>(())
        })
        .await
        .unwrap();
    gate.add_permits(1);
    until(async || released(&queue, &capture_id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert!(
        queue
            .status(&capture_id)
            .await
            .unwrap()
            .unwrap()
            .receipt
            .is_some()
    );
}

#[tokio::test]
async fn new_editor_id_fences_saved_raw_ancestor_evidence() {
    use antiburn_cloud_sync::queue::FolderProof;

    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let child = tree.project.join("private");
    fs::create_dir(&child).unwrap();
    let transcript = fs::read_to_string(&source.locator.location)
        .unwrap()
        .replace(tree.project.to_str().unwrap(), child.to_str().unwrap());
    fs::write(&source.locator.location, transcript).unwrap();
    let root = folder(&owner, "root", "synthetic-personal");
    let revision = save(&queue, &owner, 0, [root.clone()].into()).await;
    let mut read = observe(
        &queue,
        &owner,
        &source,
        READ_AT,
        vec![RouteEvidence::OwnedCwd(FolderEvidence {
            folders: vec!["raw-child".into(), "root".into()],
            checkout_origin: None,
        })],
    )
    .await;
    read.capture_folders = vec![child.clone()];
    read.folder_proofs = [(child.clone(), "raw-child"), (tree.project.clone(), "root")]
        .into_iter()
        .map(|(path, id)| FolderProof {
            path,
            directory_id: id.into(),
            checkout_root: false,
        })
        .collect();
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 0, read))
            .await
            .unwrap()
            .new_deliveries,
        1
    );
    let (capture_id, _) = selected(&queue).await;
    let exclusion = FolderChoice {
        id: "editor-child".into(),
        parent: Some("root".into()),
        decision: FolderDecision::Excluded,
    };
    queue
        .write(move |tx| {
            Queue::set_folder_paths_in(
                tx,
                &owner,
                &[
                    ("root".into(), tree.project),
                    ("editor-child".into(), child),
                ]
                .into(),
            )?;
            let choices = [root, ("editor-child".into(), exclusion)].into();
            let proof = authority(&choices);
            Queue::save_policy_in(tx, &owner, revision, choices, &proof, READ_AT + 1)
        })
        .await
        .unwrap();
    assert_eq!(
        queue.status(&capture_id).await.unwrap().unwrap().state,
        DeliveryState::Revoked
    );
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(
        queue
            .policy_progress(&policy_owner(&server))
            .await
            .unwrap()
            .uploads_left,
        0
    );
}

#[tokio::test]
async fn pi_write_without_historical_directory_identity_stays_local() {
    use antiburn_cloud_capture::routing::{SuccessfulWrite, ToolRecordBinding};

    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "approved", "synthetic-personal")].into(),
    )
    .await;
    let mut observation = observe(
        &queue,
        &owner,
        &source,
        READ_AT,
        vec![RouteEvidence::PiWrite(
            FolderEvidence {
                folders: vec!["approved".into()],
                checkout_origin: None,
            },
            SuccessfulWrite {
                path: tree.project.join("output.txt"),
                recorded_target: Some("output.txt".into()),
                tool: ToolRecordBinding {
                    call_entry_id: "entry".into(),
                    call_id: "call".into(),
                    result_entry_id: "result".into(),
                },
            },
        )],
    )
    .await;
    observation.capture_folders.clear();
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 0, observation))
            .await
            .unwrap()
            .new_deliveries,
        0
    );
}

#[tokio::test]
async fn a_failed_page_write_releases_read_tokens_without_a_restart() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "a", "synthetic-personal")].into(),
    )
    .await;
    let connection = rusqlite::Connection::open(tree.db_path()).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER fail_page BEFORE INSERT ON sync_pending_source_pages BEGIN
                SELECT RAISE(ABORT, 'synthetic interruption');
             END;",
        )
        .unwrap();
    let first = observe(&queue, &owner, &source, READ_AT - 9_000, vec![cwd("a")]).await;
    assert!(first.evidence.activity.as_ref().unwrap().unix_millis > READ_AT - 9_000);
    queue
        .record_observed_activity(
            &first.fence,
            first.evidence.activity.clone(),
            READ_AT - 9_000,
        )
        .await
        .unwrap();
    assert!(
        queue
            .submit_source_page(page(&owner, revision, 0, first))
            .await
            .is_err()
    );
    connection.execute("DROP TRIGGER fail_page", []).unwrap();

    let reread = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    let result = queue
        .submit_source_page(page(&owner, revision, 0, reread))
        .await
        .unwrap();
    assert_eq!(result.cursor.sequence, 1);
    assert_eq!(result.new_deliveries, 0);
}

#[tokio::test]
async fn workspace_fanout_resumes_before_advancing_the_provider_cursor() {
    check_interrupted_workspace_fanout(false).await;
}

#[tokio::test]
async fn a_policy_edit_discards_the_staged_workspace_continuation() {
    check_interrupted_workspace_fanout(true).await;
}

async fn check_interrupted_workspace_fanout(change_policy: bool) {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let mut choices: BTreeMap<_, _> = (0..10)
        .map(|n| folder(&owner, &format!("folder-{n}"), &format!("workspace-{n}")))
        .collect();
    let revision = save(&queue, &owner, 0, choices.clone()).await;
    while queue.reevaluate_saved_page().await.unwrap() {}
    let progress = queue.policy_progress(&owner).await.unwrap();
    assert!(progress.coverage.discovering);
    assert!(!progress.routing_pending);
    let connection = rusqlite::Connection::open(tree.db_path()).unwrap();
    connection
        .execute_batch(
            "CREATE TRIGGER stop_source_page BEFORE INSERT ON sync_deliveries
         WHEN new.destination_id = 'workspace-8' BEGIN
             SELECT RAISE(ABORT, 'synthetic interruption');
         END;",
        )
        .unwrap();
    let read = observe(
        &queue,
        &owner,
        &source,
        READ_AT,
        choices.keys().map(|id| cwd(id)).collect(),
    )
    .await;
    assert!(
        queue
            .submit_source_page(page(&owner, revision, 0, read))
            .await
            .is_err()
    );
    let progress = queue.policy_progress(&owner).await.unwrap();
    assert_eq!(progress.uploads_left, 8);
    assert!(progress.routing_pending);
    assert_eq!(
        queue
            .load_source_cursor(&owner, SCOPE)
            .await
            .unwrap()
            .sequence,
        0
    );
    drop(queue);
    connection
        .execute("DROP TRIGGER stop_source_page", [])
        .unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    if change_policy {
        choices.remove("folder-0");
        choices.remove("folder-8");
        let revision = save(&queue, &owner, revision, choices.clone()).await;
        assert!(
            queue
                .resume_source_page(&owner, SCOPE)
                .await
                .unwrap()
                .is_none()
        );
        assert_eq!(
            queue
                .load_source_cursor(&owner, SCOPE)
                .await
                .unwrap()
                .sequence,
            0
        );
        assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 7);
        let read = observe(
            &queue,
            &owner,
            &source,
            READ_AT,
            choices.keys().map(|id| cwd(id)).collect(),
        )
        .await;
        let result = queue
            .submit_source_page(page(&owner, revision, 0, read))
            .await
            .unwrap();
        assert_eq!(result.new_deliveries, 1);
        assert_eq!(result.cursor.sequence, 1);
        assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 8);
        return;
    }
    fs::remove_file(&source.locator.location).unwrap();
    assert_eq!(
        queue
            .pending_approved_source_scopes(&owner, revision)
            .await
            .unwrap(),
        [SCOPE]
    );
    let resumed = queue
        .resume_source_page(&owner, SCOPE)
        .await
        .unwrap()
        .unwrap();
    assert_eq!(resumed.new_deliveries, 10);
    assert_eq!(resumed.cursor.sequence, 1);
    let progress = queue.policy_progress(&owner).await.unwrap();
    assert_eq!(progress.uploads_left, 10);
    assert!(!progress.routing_pending);
    assert!(
        queue
            .resume_source_page(&owner, SCOPE)
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn complete_source_sweep_drops_obsolete_gaps_and_keeps_activity_history() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "approved", "synthetic-personal")].into(),
    )
    .await;
    queue
        .set_inventory_coverage(&owner, revision, complete())
        .await
        .unwrap();
    let mut read = observe(&queue, &owner, &source, READ_AT, vec![cwd("approved")]).await;
    read.evidence.read_at_ms = read.evidence.activity.as_ref().unwrap().unix_millis - 1;
    queue
        .submit_source_page(page(&owner, revision, 0, read))
        .await
        .unwrap();
    fs::remove_file(&source.locator.location).unwrap();
    let gaps = || async { queue.policy_progress(&owner).await.unwrap().coverage.gaps };
    assert!(gaps().await.contains(&CoverageGap::UnknownActivity));
    let mut sweep = SourcePage {
        owner: owner.clone(),
        revision,
        root: SCOPE.into(),
        expected_sequence: 1,
        next_cursor: None,
        coverage: Coverage {
            discovering: false,
            gaps: [CoverageGap::SourceAccess].into(),
        },
        observations: vec![],
    };
    queue.submit_source_page(sweep.clone()).await.unwrap();
    assert!(gaps().await.contains(&CoverageGap::UnknownActivity));
    sweep.expected_sequence = 2;
    sweep.coverage = complete();
    queue.submit_source_page(sweep).await.unwrap();
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert!(gaps().await.is_empty());

    let restored = tree.pi(&server.service, SCOPE, 1);
    let read = observe(
        &queue,
        &owner,
        &restored,
        READ_AT + 1_000,
        vec![cwd("approved")],
    )
    .await;
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 3, read))
            .await
            .unwrap()
            .new_deliveries,
        0
    );
    assert!(gaps().await.contains(&CoverageGap::UnknownActivity));
}

#[tokio::test]
async fn new_workspace_reevaluates_saved_pages_without_advancing_the_source() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let personal = folder(&owner, "a", "synthetic-personal");
    let team = folder(&owner, "b", "synthetic-team");
    let revision = save(&queue, &owner, 0, [personal.clone()].into()).await;
    let observation = observe(&queue, &owner, &source, READ_AT, vec![cwd("a"), cwd("b")]).await;
    let first = queue
        .submit_source_page(page(&owner, revision, 0, observation))
        .await
        .unwrap();
    assert_eq!(first.new_deliveries, 1);
    queue
        .set_inventory_coverage(&owner, revision, complete())
        .await
        .unwrap();
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert!(
        queue
            .policy_progress(&owner)
            .await
            .unwrap()
            .coverage
            .is_complete()
    );

    let next = save(&queue, &owner, revision, [personal, team].into()).await;
    assert!(next > revision);
    let progress = queue.policy_progress(&owner).await.unwrap();
    assert_eq!(progress.uploads_left, 1);
    assert!(progress.coverage.discovering);
    assert!(progress.routing_pending);
    while queue.reevaluate_saved_page().await.unwrap() {}
    let progress = queue.policy_progress(&owner).await.unwrap();
    assert_eq!((progress.sessions_left, progress.uploads_left), (1, 2));
    assert!(progress.coverage.is_complete());
    assert!(!progress.routing_pending);
    assert_eq!(
        queue.load_source_cursor(&owner, SCOPE).await.unwrap(),
        first.cursor
    );
    assert!(server.state.lock().unwrap().reserves.is_empty());
}

#[tokio::test]
async fn collection_preserves_the_first_read_of_future_activity() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let personal = folder(&owner, "a", "synthetic-personal");
    let revision = save(&queue, &owner, 0, [personal.clone()].into()).await;
    let first_read = READ_AT - 9_000;
    let first = observe(&queue, &owner, &source, first_read, vec![cwd("a")]).await;
    assert!(first.evidence.activity.as_ref().unwrap().unix_millis > first_read);
    let current_revision = save(
        &queue,
        &owner,
        revision,
        [personal, folder(&owner, "b", "synthetic-personal")].into(),
    )
    .await;
    assert!(matches!(
        queue.submit_source_page(page(&owner, revision, 0, first)).await,
        Err(PolicyError::StaleRevision { current }) if current == current_revision
    ));
    assert_eq!(
        queue
            .load_source_cursor(&owner, SCOPE)
            .await
            .unwrap()
            .sequence,
        0
    );

    let reread = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    let result = queue
        .submit_source_page(page(&owner, current_revision, 0, reread))
        .await
        .unwrap();
    assert_eq!(result.new_deliveries, 0);
    let reread = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    let old_cursor = page(&owner, current_revision, 0, reread);
    assert!(matches!(
        queue.submit_source_page(old_cursor).await,
        Err(PolicyError::StaleCursor)
    ));
    let reread = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    let result = queue
        .submit_source_page(page(&owner, current_revision, 1, reread))
        .await
        .unwrap();
    assert_eq!(result.new_deliveries, 0);
    assert!(
        queue
            .policy_progress(&owner)
            .await
            .unwrap()
            .coverage
            .gaps
            .contains(&CoverageGap::UnknownActivity)
    );
}

#[tokio::test]
async fn current_cwd_grants_refresh_unsent_versions_but_origin_only_does_not_dispatch() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let mut personal = folder(&owner, "a", "synthetic-personal");
    let repository = RepositoryId("https://example.test/group/project".into());
    if let FolderDecision::Approved { routes, .. } = &mut personal.1.decision {
        *routes = FolderRoutes::Full {
            origin: Some(repository.clone()),
        };
    }
    let revision = save(&queue, &owner, 0, [personal].into()).await;
    let unsupported = observe(
        &queue,
        &owner,
        &source,
        READ_AT,
        vec![RouteEvidence::PullRequest(repository)],
    )
    .await;
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 0, unsupported))
            .await
            .unwrap()
            .new_deliveries,
        0
    );

    let first = observe(&queue, &owner, &source, READ_AT + 1, vec![cwd("a")]).await;
    queue
        .submit_source_page(page(&owner, revision, 1, first))
        .await
        .unwrap();
    let (capture_id, original) = selected(&queue).await;
    let text = tokio::fs::read_to_string(&source.locator.location)
        .await
        .unwrap()
        .replace("Synthetic native title", "Changed title");
    tokio::fs::write(&source.locator.location, text)
        .await
        .unwrap();
    let updated = observe(&queue, &owner, &source, READ_AT + 2, vec![cwd("a")]).await;
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 2, updated))
            .await
            .unwrap()
            .new_deliveries,
        0
    );
    let (same_id, current) = selected(&queue).await;
    assert_eq!(same_id, capture_id);
    assert_ne!(current.source_version, original.source_version);
    assert_eq!(current.activity_key, original.activity_key);

    queue
        .write(move |transaction| {
            transaction.execute(
                "UPDATE sync_deliveries SET state = 'stale' WHERE capture_id = ?1",
                [capture_id],
            )?;
            Ok::<_, QueueError>(())
        })
        .await
        .unwrap();
    let unchanged = observe(&queue, &owner, &source, READ_AT + 3, vec![cwd("a")]).await;
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 3, unchanged))
            .await
            .unwrap()
            .new_deliveries,
        0
    );

    let text = tokio::fs::read_to_string(&source.locator.location)
        .await
        .unwrap()
        .replace("Changed title", "Another title");
    tokio::fs::write(&source.locator.location, text)
        .await
        .unwrap();
    let updated = observe(&queue, &owner, &source, READ_AT + 4, vec![cwd("a")]).await;
    assert_eq!(
        queue
            .submit_source_page(page(&owner, revision, 4, updated))
            .await
            .unwrap()
            .new_deliveries,
        1
    );
    let (replacement_id, replacement) = selected(&queue).await;
    assert_ne!(replacement_id, same_id);
    assert_ne!(replacement.source_version, current.source_version);
    assert_eq!(replacement.activity_key, current.activity_key);
}

struct PolicyAuthority;

#[async_trait]
impl Authority for PolicyAuthority {
    fn check_source(&self, _: &Delivery) -> Result<(), TransportError> {
        Ok(())
    }

    async fn authorize(
        &self,
        _: &Delivery,
        _: Operation,
    ) -> Result<RequestAuthorization, TransportError> {
        Ok(RequestAuthorization::new(
            "synthetic-access".into(),
            AllowRequest,
        ))
    }

    fn authorize_upload_target(
        &self,
        delivery: &Delivery,
        origin: &str,
        path: &str,
    ) -> Result<(), TransportError> {
        TestAuthority {
            online: true,
            malformed_manifest_authorized: None,
        }
        .authorize_upload_target(delivery, origin, path)
    }
}

fn factory(server: &Loopback) -> HttpTransportFactory {
    HttpTransportFactory::new(server.service.clone(), Arc::new(PolicyAuthority)).unwrap()
}

#[tokio::test]
async fn manual_check_retries_only_the_original_approved_team_upload() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 2);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "a", "synthetic-team")].into(),
    )
    .await;
    let observation = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    queue
        .submit_source_page(page(&owner, revision, 0, observation))
        .await
        .unwrap();
    let (id, original) = selected(&queue).await;
    server
        .state
        .lock()
        .unwrap()
        .reject_status
        .insert(id.clone());
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until_checked(&server, async || {
        live_delivery_status(&queue, &id)
            .await
            .is_some_and(|status| status.request_held)
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    queue.write::<_, PolicyError>({
        let id = id.clone();
        move |tx| {
            let mut other = owner.clone();
            other.account_id = "other-account".into();
            assert_eq!(Queue::retry_held_requests_in(tx, &other)?, 0);
            Queue::set_paused_in(tx, &owner, true)?;
            assert_eq!(Queue::retry_held_requests_in(tx, &owner)?, 0);
            assert!(Queue::paused_in(tx, &owner)?);
            Queue::set_paused_in(tx, &owner, false)?;

            let selection: Vec<u8> = tx.query_row("SELECT selection FROM sync_deliveries WHERE capture_id = ?1", [&id], |row| row.get(0))?;
            let mut changed: Delivery = serde_json::from_slice(&selection).unwrap();
            changed.membership_generation = Some("later-membership".into());
            tx.execute("UPDATE sync_deliveries SET selection = ?2 WHERE capture_id = ?1",
                rusqlite::params![id, serde_json::to_vec(&changed).unwrap()])?;
            assert_eq!(Queue::retry_held_requests_in(tx, &owner)?, 0);
            changed.membership_generation = Some("synthetic-membership".into());
            changed.approval_ids = [i64::MAX].into();
            tx.execute("UPDATE sync_deliveries SET selection = ?2 WHERE capture_id = ?1",
                rusqlite::params![id, serde_json::to_vec(&changed).unwrap()])?;
            assert_eq!(Queue::retry_held_requests_in(tx, &owner)?, 0);
            tx.execute("UPDATE sync_deliveries SET selection = ?2, ready_at_ms = ?3 WHERE capture_id = ?1",
                rusqlite::params![id, selection, i64::MAX])?;
            tx.execute("INSERT INTO sync_delivery_retries VALUES (?1, ?2)", rusqlite::params![id, i64::MAX])?;
            assert_eq!(Queue::retry_held_requests_in(tx, &owner)?, 1);
            assert_eq!(Queue::retry_held_requests_in(tx, &owner)?, 0);
            assert!(tx.query_row(
                "SELECT job.selection = ?2 AND job.ready_at_ms = ?3 AND retry.ready_at_ms = ?3
                 FROM sync_deliveries AS job JOIN sync_delivery_retries AS retry USING (capture_id)
                 WHERE capture_id = ?1", rusqlite::params![id, selection, i64::MAX], |row| row.get::<_, bool>(0))?);
            tx.execute("DELETE FROM sync_delivery_retries WHERE capture_id = ?1", [&id])?;
            tx.execute("UPDATE sync_deliveries SET ready_at_ms = 0 WHERE capture_id = ?1", [&id])?;
            Ok(())
        }
    }).await.unwrap();
    server.state.lock().unwrap().reject_status.clear();
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        Providers::new(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until_checked(&server, async || released(&queue, &id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        live_delivery_status(&queue, &id)
            .await
            .unwrap()
            .receipt
            .unwrap()
            .status
            .identity,
        original.identity
    );
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert_eq!(
        state.reserves[0].0.membership_generation,
        original.membership_generation
    );
    assert_eq!(state.manifests, 1);
}

#[tokio::test]
async fn paused_account_yields_both_lanes_and_resumes_the_same_deliveries() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let personal = folder(&owner, "a", "synthetic-personal");
    let team = folder(&owner, "b", "synthetic-team");
    let revision = save(&queue, &owner, 0, [personal.clone()].into()).await;
    let observation = observe(&queue, &owner, &source, READ_AT, vec![cwd("a"), cwd("b")]).await;
    queue
        .submit_source_page(page(&owner, revision, 0, observation))
        .await
        .unwrap();
    let (frozen_id, _) = selected(&queue).await;
    let gate = server.stall_first_put(&frozen_id);
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until(async || server.state.lock().unwrap().in_flight == 1).await;

    let paused_policy = queue
        .write({
            let owner = owner.clone();
            move |tx| {
                let choices = [personal, team].into();
                let proof = authority(&choices);
                Queue::set_paused_in(tx, &owner, true)?;
                Queue::save_policy_in(tx, &owner, revision, choices, &proof, READ_AT + 1)
            }
        })
        .await
        .unwrap();
    gate.add_permits(1);
    until(async || {
        read_live_queue(
            async || queue.policy_progress(&owner).await,
            PolicyError::StorageUnavailable,
        )
        .await
        .uploads_left
            == 2
    })
    .await;

    let mut other = tree.pi(&server.service, "other", 1);
    other.identity.account_id = "other-account".into();
    queue.enqueue(vec![other]).await.unwrap();
    until(async || released(&queue, "other").await).await;
    assert_eq!(
        queue.status(&frozen_id).await.unwrap().unwrap().state,
        DeliveryState::Frozen
    );
    let selected_id: String = queue
        .read::<_, QueueError>(|tx| {
            Ok(tx.query_row(
                "SELECT capture_id FROM sync_deliveries WHERE state = 'selected'",
                [],
                |row| row.get(0),
            )?)
        })
        .await
        .unwrap();
    {
        let state = server.state.lock().unwrap();
        assert_eq!(state.reserves.len(), 2);
        assert_eq!(state.put_order, [frozen_id.as_str(), "other", "other"]);
    }

    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .write({
            let owner = owner.clone();
            move |tx| {
                assert!(Queue::paused_in(tx, &owner)?);
                Queue::set_paused_in(tx, &owner, false)
            }
        })
        .await
        .unwrap();
    assert_eq!(queue.load_policy(&owner).await.unwrap(), paused_policy);
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until(async || released(&queue, &frozen_id).await && released(&queue, &selected_id).await)
        .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    let ids: Vec<_> = state
        .reserves
        .iter()
        .map(|(request, _)| request.identity.capture_id.as_str())
        .collect();
    assert_eq!(ids, [frozen_id.as_str(), "other", selected_id.as_str()]);
}

#[tokio::test]
async fn revoked_lost_reservation_replays_without_an_activity_header() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().lookup_version = Some(1);
    server.state.lock().unwrap().lose_first_reservation = true;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let owner = policy_owner(&server);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "a", "synthetic-personal")].into(),
    )
    .await;
    let source = tree.pi(&server.service, SCOPE, 1);
    let read = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    let digest = read.lookup_digest().unwrap();
    queue
        .submit_source_page(page(&owner, revision, 0, read))
        .await
        .unwrap();
    let (capture_id, _) = selected(&queue).await;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        !server.state.lock().unwrap().reserves.is_empty()
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    save(&queue, &owner, revision, BTreeMap::new()).await;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until_checked(&server, async || released(&queue, &capture_id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 2);
    assert_eq!(state.reserves[0], state.reserves[1]);
    assert_eq!(state.reservation_digests, [digest]);
    assert_eq!(state.confirmed_cancellations, [capture_id]);
}

#[tokio::test]
async fn manual_check_retries_held_cancellation_without_any_approved_folder() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "a", "synthetic-personal")].into(),
    )
    .await;
    let observation = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    queue
        .submit_source_page(page(&owner, revision, 0, observation))
        .await
        .unwrap();
    let (id, _) = selected(&queue).await;
    {
        let mut state = server.state.lock().unwrap();
        state.reject_status.insert(id.clone());
        state.reject_cancel = true;
    }
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        live_delivery_status(&queue, &id)
            .await
            .is_some_and(|status| status.request_held)
    })
    .await;
    save(&queue, &owner, revision, BTreeMap::new()).await;
    until_checked(&server, async || {
        live_delivery_status(&queue, &id)
            .await
            .is_some_and(|status| status.state == DeliveryState::Revoked && status.request_held)
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    let queue = Queue::open(tree.db_path()).await.unwrap();
    let chunk = tree.spool().join(&id).join("chunk-transcript-00000.gz");
    let saved = tokio::fs::read(&chunk).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    {
        let mut state = server.state.lock().unwrap();
        assert_eq!(state.cancellations, std::slice::from_ref(&id));
        state.reject_cancel = false;
        state.reject_status.clear();
    }
    assert_eq!(tokio::fs::read(&chunk).await.unwrap(), saved);
    queue.write::<_, PolicyError>({
        let id = id.clone();
        move |tx| {
            let mut other = owner.clone();
            other.account_id = "other-account".into();
            assert!(!Queue::has_held_recovery_in(tx, &other)?);
            assert_eq!(Queue::retry_held_requests_in(tx, &other)?, 0);
            Queue::set_paused_in(tx, &owner, true)?;
            assert_eq!(Queue::retry_held_requests_in(tx, &owner)?, 0);
            assert!(Queue::has_held_recovery_in(tx, &owner)?);
            Queue::set_paused_in(tx, &owner, false)?;
            tx.execute("INSERT INTO sync_delivery_retries VALUES (?1, ?2)", rusqlite::params![id, i64::MAX])?;
            assert_eq!(Queue::retry_held_requests_in(tx, &owner)?, 1);
            assert!(!Queue::has_held_recovery_in(tx, &owner)?);
            assert_eq!(tx.execute("DELETE FROM sync_delivery_retries WHERE capture_id = ?1 AND ready_at_ms = ?2", rusqlite::params![id, i64::MAX])?, 1);
            Ok(())
        }
    }).await.unwrap();
    until_checked(&server, async || released(&queue, &id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert!(!tokio::fs::try_exists(chunk).await.unwrap());
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert!(state.put_order.is_empty());
    assert!(state.finalizations.is_empty());
    assert_eq!(state.confirmed_cancellations, [id]);
}

#[tokio::test]
async fn revocation_reconciles_the_original_id_and_releases_only_after_cancellation() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "a", "synthetic-personal")].into(),
    )
    .await;
    let observation = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    queue
        .submit_source_page(page(&owner, revision, 0, observation))
        .await
        .unwrap();
    let (capture_id, _) = selected(&queue).await;
    let gate = server.stall_first_put(&capture_id);
    server.state.lock().unwrap().refuse_cancel = true;
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until(async || server.state.lock().unwrap().in_flight == 1).await;
    let revoked = queue
        .write({
            let owner = owner.clone();
            move |tx| {
                Queue::set_paused_in(tx, &owner, true)?;
                Queue::save_policy_in(
                    tx,
                    &owner,
                    revision,
                    BTreeMap::new(),
                    &SaveAuthority::default(),
                    READ_AT,
                )
            }
        })
        .await
        .unwrap();
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    gate.add_permits(1);
    until_checked(&server, async || {
        !server.state.lock().unwrap().cancellations.is_empty()
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        queue.status(&capture_id).await.unwrap().unwrap().state,
        DeliveryState::Revoked
    );
    let chunk = tree
        .spool()
        .join(&capture_id)
        .join("chunk-transcript-00000.gz");
    assert!(tokio::fs::try_exists(chunk).await.unwrap());
    save(
        &queue,
        &owner,
        revoked.revision,
        [folder(&owner, "a", "synthetic-personal")].into(),
    )
    .await;
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    server.state.lock().unwrap().refuse_cancel = false;
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        Providers::new(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until(async || released(&queue, &capture_id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let status = queue.status(&capture_id).await.unwrap().unwrap();
    assert_eq!(status.state, DeliveryState::Cancelled);
    assert!(status.receipt.is_none());
    assert!(
        !tokio::fs::try_exists(tree.spool().join(&capture_id))
            .await
            .unwrap()
    );
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 1);
    let state = server.state.lock().unwrap();
    assert_eq!(state.put_order, std::slice::from_ref(&capture_id));
    assert!(state.cancellations.iter().all(|id| id == &capture_id));
    assert_eq!(state.confirmed_cancellations, [capture_id]);
}

#[cfg(target_os = "macos")]
#[tokio::test]
async fn macos_restores_a_legacy_spool_after_device_renumbering() {
    use std::os::unix::fs::MetadataExt;

    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let open = || {
        Runtime::open(
            queue.clone(),
            tree.spool(),
            Limits::default(),
            providers(),
            factory(&server),
        )
    };
    drop(open().await.unwrap());
    let metadata = tokio::fs::metadata(tree.spool()).await.unwrap();
    let old = metadata.dev() + 2;
    let binding = format!("{old}:{}", metadata.ino());
    queue
        .write(move |tx| {
            tx.execute("UPDATE sync_spool_identity SET physical_id = ?1", [binding])?;
            Ok::<_, QueueError>(())
        })
        .await
        .unwrap();
    for _ in 0..2 {
        drop(open().await.unwrap());
        assert_eq!(
            queue.spool_devices(tree.spool()).await.unwrap(),
            Some((old, metadata.dev()))
        );
    }
    queue
        .write(|tx| {
            tx.execute(
                "UPDATE sync_spool_identity SET physical_id = physical_id || '0'",
                [],
            )?;
            Ok::<_, QueueError>(())
        })
        .await
        .unwrap();
    assert!(matches!(
        open().await,
        Err(RuntimeError::Queue(QueueError::InvalidState))
    ));
}

#[tokio::test]
async fn a_replaced_spool_cannot_acquire_the_database_owner_or_restart() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await
    .unwrap();
    tokio::fs::rename(tree.spool(), tree.root.join("original-spool"))
        .await
        .unwrap();
    tokio::fs::create_dir(tree.spool()).await.unwrap();
    let duplicate = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await;
    assert!(matches!(
        duplicate,
        Err(RuntimeError::Queue(QueueError::OwnerBusy))
    ));
    drop(runtime);
    let replaced = Runtime::open(
        queue,
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await;
    assert!(matches!(
        replaced,
        Err(RuntimeError::Queue(QueueError::InvalidState))
    ));
}

#[tokio::test]
async fn interrupted_export_with_staged_bytes_cancels_before_release() {
    use std::os::unix::fs::OpenOptionsExt as _;
    let tree = Tree::new();
    let server = Loopback::start().await;
    server.state.lock().unwrap().lose_first_reservation = true;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let delivery = tree.pi(&server.service, "interrupted", 1);
    queue.enqueue(vec![delivery]).await.unwrap();
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || !server.state.lock().unwrap().reserves.is_empty()).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let spool = tree.spool();
    let (staged, temporary) = tokio::task::spawn_blocking(move || {
        use std::io::Write as _;
        let record = spool.join("interrupted/record.json");
        let mut saved: serde_json::Value =
            serde_json::from_slice(&fs::read(&record).unwrap()).unwrap();
        saved["reservation_id"] = serde_json::json!("synthetic-reservation");
        fs::write(&record, serde_json::to_vec(&saved).unwrap()).unwrap();
        let staged = spool.join("interrupted/chunk-transcript-00000.gz");
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&staged)
            .unwrap()
            .write_all(b"synthetic staged bytes")
            .unwrap();
        let original: antiburn_cloud_capture::QueueEntry = serde_json::from_value(saved).unwrap();
        let mut partial = serde_json::to_vec(&original).unwrap();
        partial.truncate(partial.len() - 8);
        let temporary = record.with_file_name("record.next");
        fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .mode(0o600)
            .open(&temporary)
            .unwrap()
            .write_all(&partial)
            .unwrap();
        (staged, temporary)
    })
    .await
    .unwrap();
    server.state.lock().unwrap().refuse_cancel = true;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until_checked(&server, async || {
        !server.state.lock().unwrap().cancellations.is_empty()
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        queue.status("interrupted").await.unwrap().unwrap().state,
        DeliveryState::RecoveryRequired
    );
    assert!(tokio::fs::try_exists(&staged).await.unwrap());
    assert!(tokio::fs::try_exists(&temporary).await.unwrap());
    server.state.lock().unwrap().refuse_cancel = false;
    let (stop, worker) = start(
        tree.open(queue.clone(), &server.service, Providers::new(), true)
            .await,
    );
    until(async || released(&queue, "interrupted").await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert!(!tokio::fs::try_exists(staged).await.unwrap());
    assert!(!tokio::fs::try_exists(temporary).await.unwrap());
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 1);
    assert!(state.put_order.is_empty());
    assert!(state.cancellations.iter().all(|id| id == "interrupted"));
    assert_eq!(state.confirmed_cancellations, ["interrupted"]);
}

#[tokio::test]
async fn late_integrity_receipt_wins_over_revocation_for_the_original_capture() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 2);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "a", "synthetic-team")].into(),
    )
    .await;
    let observation = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    queue
        .submit_source_page(page(&owner, revision, 0, observation))
        .await
        .unwrap();
    let (capture_id, original) = selected(&queue).await;
    let reply = Arc::new(Semaphore::new(0));
    server
        .state
        .lock()
        .unwrap()
        .stalled_finalizations
        .insert(capture_id.clone(), reply.clone());
    let runtime = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(runtime);
    until(async || !server.state.lock().unwrap().finalizations.is_empty()).await;
    let revoked_revision = save(&queue, &owner, revision, BTreeMap::new()).await;
    assert_eq!(
        queue.status(&capture_id).await.unwrap().unwrap().state,
        DeliveryState::Revoked
    );
    assert!(
        tokio::fs::try_exists(tree.spool().join(&capture_id).join("record.json"))
            .await
            .unwrap()
    );
    save(
        &queue,
        &owner,
        revoked_revision,
        [folder(&owner, "a", "synthetic-team")].into(),
    )
    .await;
    while queue.reevaluate_saved_page().await.unwrap() {}
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    assert_eq!(server.state.lock().unwrap().finalizations.len(), 1);
    reply.add_permits(1);
    until(async || released(&queue, &capture_id).await).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let status = queue.status(&capture_id).await.unwrap().unwrap();
    assert_eq!(status.state, DeliveryState::Accepted);
    assert_eq!(status.receipt.unwrap().status.identity, original.identity);
    assert!(server.state.lock().unwrap().cancellations.is_empty());
    assert_eq!(queue.policy_progress(&owner).await.unwrap().uploads_left, 0);
    assert_eq!(server.state.lock().unwrap().reserves.len(), 1);
}

#[tokio::test]
async fn revoked_job_with_lost_manifest_reply_keeps_its_bytes_without_guessing_a_plan() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let manifest_reply = Arc::new(Semaphore::new(0));
    {
        let mut state = server.state.lock().unwrap();
        state.lose_first_manifest = true;
        state.stalled_manifest = Some(manifest_reply.clone());
    }
    let owner = policy_owner(&server);
    let queue = Queue::open(tree.db_path()).await.unwrap();
    let source = tree.pi(&server.service, SCOPE, 1);
    let revision = save(
        &queue,
        &owner,
        0,
        [folder(&owner, "a", "synthetic-personal")].into(),
    )
    .await;
    let observation = observe(&queue, &owner, &source, READ_AT, vec![cwd("a")]).await;
    queue
        .submit_source_page(page(&owner, revision, 0, observation))
        .await
        .unwrap();
    let (capture_id, _) = selected(&queue).await;
    let worker = Runtime::open(
        queue.clone(),
        tree.spool(),
        Limits::default(),
        providers(),
        factory(&server),
    )
    .await
    .unwrap();
    let (stop, worker) = start(worker);
    until_checked(&server, async || {
        server.state.lock().unwrap().manifests == 1
    })
    .await;
    save(&queue, &owner, revision, BTreeMap::new()).await;
    manifest_reply.add_permits(1);
    until_checked(&server, async || {
        read_live_queue(
            async || test_failures(&queue, &capture_id).await,
            QueueError::Unavailable,
        )
        .await
            > 1
    })
    .await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(
        queue.status(&capture_id).await.unwrap().unwrap().state,
        DeliveryState::Revoked
    );
    assert!(
        tree.spool()
            .join(&capture_id)
            .join("chunk-transcript-00000.gz")
            .exists()
    );
    let state = server.state.lock().unwrap();
    assert_eq!(state.manifests, 1);
    assert!(state.cancellations.is_empty());
    assert!(state.put_order.is_empty());
}

#[tokio::test]
async fn worker_stops_checkpointing_when_the_database_owner_name_disappears() {
    let tree = Tree::new();
    let server = Loopback::start().await;
    let queue = Queue::open(tree.db_path()).await.unwrap();
    queue
        .enqueue(vec![tree.pi(&server.service, "owner-loss", 1)])
        .await
        .unwrap();
    let release = server.stall_first_put("owner-loss");
    let (_stop, worker) = start(
        tree.open(queue.clone(), &server.service, providers(), true)
            .await,
    );
    until(async || server.state.lock().unwrap().in_flight == 1).await;
    tokio::fs::rename(
        tree.root.join("cloud.sqlite.owner"),
        tree.root.join("replaced.owner"),
    )
    .await
    .unwrap();
    release.add_permits(1);
    assert!(matches!(
        tokio::time::timeout(Duration::from_secs(10), worker)
            .await
            .unwrap()
            .unwrap(),
        Err(RuntimeError::Queue(QueueError::OwnerBusy))
    ));
    let status = queue.status("owner-loss").await.unwrap().unwrap();
    assert_eq!(status.state, DeliveryState::Frozen);
    assert!(!status.spool_released);
    assert!(tree.spool().join("owner-loss/record.json").exists());
}
