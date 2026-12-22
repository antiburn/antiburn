//! Submit isolated synthetic families through the Desktop queue and authority.
use super::*;
use antiburn_cloud_sync::queue::{DeliveryState, Service};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;

#[path = "family_databases.rs"]
mod databases;
#[path = "family_files.rs"]
mod files;

#[derive(Deserialize)]
struct Input {
    api_url: String,
    checkpoint_url: Option<String>,
    access_token: String,
    user_id: String,
    workspace_id: String,
}

#[derive(Clone, Serialize)]
struct Marker {
    provider: String,
    native_id: String,
    parent_native_id: Option<String>,
    marker: String,
}

impl Marker {
    fn new(provider: &str, native_id: &str, parent_native_id: Option<&str>, marker: &str) -> Self {
        Self {
            provider: provider.into(),
            native_id: native_id.into(),
            parent_native_id: parent_native_id.map(str::to_owned),
            marker: marker.into(),
        }
    }
}

#[derive(Serialize)]
struct Session {
    #[serde(flatten)]
    marker: Marker,
    source_id: String,
    capture_id: String,
}

#[tokio::test]
#[ignore = "requires a disposable loopback API and synthetic account on stdin"]
async fn desktop_family_replay() {
    use std::io::Read;
    let mut line = Vec::new();
    std::io::stdin().take(65537).read_to_end(&mut line).unwrap();
    assert!(line.len() <= 65536);
    let input = serde_json::from_slice(&line).unwrap_or_else(|_| panic!("Invalid replay input"));
    let sessions = replay(input).await;
    println!(
        "\nfamily-report {}",
        serde_json::json!({"sessions": sessions})
    );
}

#[tokio::test]
#[ignore = "requires the built family replay launcher"]
async fn family_launcher_protocol() {
    use std::process::Stdio;
    use tokio::io::AsyncWriteExt;
    let server = loopback::Loopback::start().await;
    let input = serde_json::json!({
        "api_url": server.service.resource,
        "access_token": "synthetic-access",
        "user_id": "synthetic-account",
        "workspace_id": "synthetic-personal",
    });
    let mut child = tokio::process::Command::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../../scripts/desktop-family-replay.sh"
    ))
    .env_clear()
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .kill_on_drop(true)
    .spawn()
    .unwrap();
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("{input}\n").as_bytes())
        .await
        .unwrap();
    let output = child.wait_with_output().await.unwrap();
    assert!(output.status.success());
    let report: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
    let sessions = report["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 14);
    let mut ide = sessions
        .iter()
        .filter(|row| row["provider"] == "cursor-ide");
    let primary = ide.next().unwrap();
    assert_eq!(primary["native_id"], "synthetic-ide-composer");
    assert_eq!(
        primary.get("parent_native_id"),
        Some(&serde_json::Value::Null)
    );
    assert!(ide.next().is_none());
    let state = server.state.lock().unwrap();
    for session in sessions {
        assert!(state.reserves.iter().any(|(request, _)| {
            session["capture_id"] == request.identity.capture_id
                && session["source_id"] == request.identity.source_id
        }));
    }
}

#[tokio::test]
async fn synthetic_family_receipts() {
    let server = loopback::Loopback::start().await;
    let sessions = replay(Input {
        api_url: server.service.resource.clone(),
        checkpoint_url: None,
        access_token: "synthetic-access".into(),
        user_id: "synthetic-account".into(),
        workspace_id: "synthetic-personal".into(),
    })
    .await;
    assert_eq!(sessions.len(), 14);
    let state = server.state.lock().unwrap();
    assert_eq!(state.reserves.len(), 18);
    let east = sessions
        .iter()
        .find(|session| session.marker.native_id == EAST)
        .unwrap();
    let captures: Vec<_> = state
        .reserves
        .iter()
        .filter(|(request, _)| request.identity.source_id == east.source_id)
        .map(|(request, _)| &request.identity.capture_id)
        .collect();
    assert_eq!(captures.len(), 3);
    assert_eq!(captures[1], &east.capture_id);
}

const EAST: &str = "synthetic-pi-east";

async fn checkpoint(url: Option<&str>, stage: &str, sessions: &[Session]) {
    let Some(url) = url else { return };
    let url = reqwest::Url::parse(url).unwrap();
    assert_eq!(url.scheme(), "http");
    assert!(matches!(url.host_str(), Some("127.0.0.1" | "[::1]")));
    let response = reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .unwrap()
        .post(url)
        .json(&serde_json::json!({"stage": stage, "sessions": sessions}))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), reqwest::StatusCode::OK, "{stage}");
}

async fn replay(input: Input) -> Vec<Session> {
    let owner = PolicyOwner {
        issuer: input.api_url.clone(),
        resource: input.api_url,
        account_id: input.user_id,
    };
    let workspace = Workspace {
        owner: owner.clone(),
        id: input.workspace_id,
        membership_generation: None,
    };
    let temp = tempfile::tempdir().unwrap();
    let root = crate::cloud::tests::desktop_profile_with(&temp, |_| {});
    let project = root.join("family-project");
    fs::create_dir(&project).unwrap();
    let mut sources = Vec::new();
    let mut markers = BTreeMap::new();
    for (source_kind, path, family) in files::materialize(&root, &project)
        .into_iter()
        .chain(databases::materialize(&root, &project))
    {
        let source_scope_id = source_scan::scope_at(&owner, source_kind, &path).unwrap();
        sources.push(RootScope {
            path: path.to_str().unwrap().into(),
            source_scope_id,
            source_kind,
        });
        for marker in family {
            assert!(markers.insert(marker.native_id.clone(), marker).is_none());
        }
    }
    assert_eq!(markers.len(), 14);
    let url = input.checkpoint_url.as_deref();
    let mut seen = HashSet::new();
    let codex = sources
        .iter()
        .find(|scope| scope.source_kind == SourceKind::CodexJsonl)
        .unwrap();
    let child = markers
        .values()
        .find(|marker| marker.provider == "codex" && marker.parent_native_id.is_some())
        .unwrap();
    let parent_id = child.parent_native_id.as_ref().unwrap();
    let parent = Path::new(&codex.path)
        .join("2026/01/01")
        .join(format!("rollout-2026-01-01T00-00-01-{parent_id}.jsonl"));
    let hidden = root.join("parent.hidden");
    tokio::fs::rename(&parent, &hidden).await.unwrap();
    let (queue, runtime, found) = prepare_profile(
        &root,
        &workspace,
        &project,
        &sources,
        codex,
        input.access_token.clone(),
    )
    .await;
    let (stop, stopping) = watch::channel(false);
    let worker = tokio::spawn(runtime.run(stopping));
    let mut sessions = accept_new(&queue, found, &markers, &mut seen).await;
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0].marker.native_id, child.native_id);
    checkpoint(url, "child", &sessions).await;

    tokio::fs::rename(hidden, parent).await.unwrap();
    let found = scan_sources(&queue, &owner, sources.clone()).await;
    let family = accept_new(&queue, found, &markers, &mut seen).await;
    assert_eq!(family.len(), 13);
    sessions.extend(family);
    let detected: BTreeSet<_> = sessions.iter().map(|row| &row.marker.native_id).collect();
    assert_eq!(detected, markers.keys().collect());
    checkpoint(url, "family", &sessions[1..]).await;

    files::append_east(&root);
    let found = scan_sources(&queue, &owner, sources.clone()).await;
    let mut append = accept_new(&queue, found, &markers, &mut seen).await;
    assert_eq!(append.len(), 1);
    assert_eq!(append[0].marker.native_id, EAST);
    let east = sessions
        .iter_mut()
        .find(|row| row.marker.native_id == EAST)
        .unwrap();
    assert_eq!(append[0].source_id, east.source_id);
    checkpoint(url, "append", &append).await;
    *east = append.pop().unwrap();

    let unchanged = scan_sources(&queue, &owner, sources.clone()).await;
    assert_eq!(unchanged.len(), sessions.len());
    assert!(
        sessions
            .iter()
            .all(|row| unchanged.contains_key(&row.source_id))
    );
    assert_eq!(
        captures(&queue).await.into_keys().collect::<HashSet<_>>(),
        seen
    );
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();

    // A separate profile has no local receipts for the same Pi activity.
    let second = tempfile::tempdir().unwrap();
    let profile = crate::cloud::tests::desktop_profile(&second);
    let pi = sources
        .iter()
        .find(|scope| scope.source_kind == SourceKind::PiJsonl)
        .unwrap();
    let (queue, runtime, found) = prepare_profile(
        &profile,
        &workspace,
        &project,
        std::slice::from_ref(pi),
        pi,
        input.access_token,
    )
    .await;
    let (stop, stopping) = watch::channel(false);
    let worker = tokio::spawn(runtime.run(stopping));
    let duplicate = accept_new(&queue, found, &markers, &mut seen).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    assert_eq!(duplicate.len(), 3);
    assert_eq!(seen.len(), 18);
    for row in &duplicate {
        assert_eq!(row.marker.provider, "pi");
        let original = sessions
            .iter()
            .find(|prior| prior.marker.native_id == row.marker.native_id)
            .unwrap();
        assert_eq!(row.source_id, original.source_id);
        assert_ne!(row.capture_id, original.capture_id);
    }
    checkpoint(url, "duplicate", &duplicate).await;
    sessions
}

type ScannedSources = BTreeMap<String, (String, Option<String>)>;

/// Reopen the queue before starting the worker to test saved selections.
async fn prepare_profile(
    root: &Path,
    workspace: &Workspace,
    project: &Path,
    approved: &[RootScope],
    first: &RootScope,
    access_token: String,
) -> (Queue, Runtime<HttpTransportFactory>, ScannedSources) {
    let store = crate::store::Store::open(root).unwrap();
    store.initialize_cloud_setup().unwrap();
    let owner = &workspace.owner;
    let database = crate::store::database_path(root);
    let queue = open_queue(database.clone()).await.unwrap();
    approve_project(&queue, workspace, project, approved, None).await;
    let found = scan_sources(&queue, owner, vec![first.clone()]).await;
    drop(queue);
    let queue = open_queue(database).await.unwrap();
    let authority = authority::DesktopAuthority::loopback(
        store,
        owner.clone(),
        workspace.id.clone(),
        access_token,
    );
    let transport = HttpTransportFactory::new(
        Service {
            issuer: owner.issuer.clone(),
            resource: owner.resource.clone(),
        },
        Arc::new(authority),
    )
    .unwrap();
    let runtime = Runtime::open(
        queue.clone(),
        root.join("family-spool"),
        Limits::default(),
        worker::providers(),
        transport,
    )
    .await
    .unwrap();
    (queue, runtime, found)
}

pub(super) async fn captures(queue: &Queue) -> BTreeMap<String, String> {
    queue
        .read(|tx| -> anyhow::Result<_> {
            let mut query = tx.prepare("SELECT capture_id,source_id FROM sync_deliveries")?;
            Ok(query
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<BTreeMap<_, _>>>()?)
        })
        .await
        .unwrap()
}

/// Wait for receipts only for captures selected by this scan.
async fn accept_new(
    queue: &Queue,
    mut found: ScannedSources,
    markers: &BTreeMap<String, Marker>,
    seen: &mut HashSet<String>,
) -> Vec<Session> {
    let mut changes = queue.subscribe_changes();
    let result = tokio::time::timeout(Duration::from_secs(180), async {
        let mut sessions = Vec::new();
        for (capture_id, source_id) in captures(queue).await {
            if !seen.insert(capture_id.clone()) {
                continue;
            }
            let (id, agent) = found.remove(&source_id).unwrap();
            let marker = markers[&agent.unwrap_or(id)].clone();
            loop {
                let status = queue.status(&capture_id).await.unwrap().unwrap();
                if let Some(receipt) = status.receipt {
                    assert!(receipt.status.integrity_accepted);
                    assert_eq!(receipt.status.identity.source_id, source_id);
                    assert_eq!(receipt.status.identity.capture_id, capture_id);
                    break;
                }
                assert!(
                    !status.request_held
                        && matches!(
                            status.state,
                            DeliveryState::Selected | DeliveryState::Frozen
                        ),
                    "Stopped {}: {:?}, held={}",
                    marker.native_id,
                    status.state,
                    status.request_held
                );
                changes.changed().await.unwrap();
            }
            sessions.push(Session {
                marker,
                source_id,
                capture_id,
            });
        }
        sessions
    })
    .await;
    result.expect("Family receipt deadline expired")
}
