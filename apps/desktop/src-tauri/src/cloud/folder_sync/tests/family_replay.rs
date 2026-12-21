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
    access_token: String,
    user_id: String,
    workspace_id: String,
}

#[derive(Serialize)]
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
    assert_eq!(sessions.len(), 13);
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
        access_token: "synthetic-access".into(),
        user_id: "synthetic-account".into(),
        workspace_id: "synthetic-personal".into(),
    })
    .await;
    assert_eq!(sessions.len(), server.state.lock().unwrap().reserves.len());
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
    let store = crate::store::Store::open(&root).unwrap();
    store.initialize_cloud_setup().unwrap();
    let authority = authority::DesktopAuthority::loopback(
        store,
        owner.clone(),
        workspace.id.clone(),
        input.access_token,
    );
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
    let database = crate::store::database_path(&root);
    let queue = open_queue(database.clone()).await.unwrap();
    approve_project(&queue, &workspace, &project, &sources, None).await;
    let mut found = scan_sources(&queue, &owner, sources).await;
    let detected: BTreeSet<_> = found
        .values()
        .map(|(id, agent)| agent.as_ref().unwrap_or(id))
        .collect();
    assert_eq!(detected, markers.keys().collect());
    drop(queue);
    let queue = open_queue(database).await.unwrap();
    let captures = queue
        .read(|tx| -> anyhow::Result<_> {
            let mut query =
                tx.prepare("SELECT capture_id,source_id FROM sync_deliveries ORDER BY capture_id")?;
            Ok(query
                .query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?)
        })
        .await
        .unwrap();
    assert_eq!(captures.len(), found.len());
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
    let mut changes = queue.subscribe_changes();
    let (stop, stopping) = watch::channel(false);
    let worker = tokio::spawn(runtime.run(stopping));
    let result = tokio::time::timeout(Duration::from_secs(180), async {
        let mut sessions = Vec::new();
        for (capture_id, source_id) in captures {
            let (id, agent) = found.remove(&source_id).unwrap();
            let marker = markers.remove(&agent.unwrap_or(id)).unwrap();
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
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    result.expect("Family receipt deadline expired")
}
