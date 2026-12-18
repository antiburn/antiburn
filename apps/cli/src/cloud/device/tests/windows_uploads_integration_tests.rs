use super::{GetCurrentProcess, pipe_name, process_user};
use clap::Parser;
use serde_json::json;
use std::{path::Path, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    net::{
        TcpListener,
        windows::named_pipe::{NamedPipeServer, ServerOptions},
    },
    time::timeout,
};
use windows_sys::Win32::Security::{
    InitializeSecurityDescriptor, SECURITY_ATTRIBUTES, SECURITY_DESCRIPTOR,
    SetSecurityDescriptorOwner,
};

const PERSONAL: &str = "18bb7532-8c59-45bc-b4b7-fc11ad27c5c1";
const TOKEN: &str = "synthetic-device-read-token";

fn broker_pipe(data: &Path) -> NamedPipeServer {
    let name = pipe_name(&data.canonicalize().unwrap());
    // Elevated processes can default to a group owner. Desktop sets the user explicitly.
    // SAFETY: The process handle is valid. The user SID and descriptor stay alive
    // until Windows copies the security attributes during pipe creation.
    unsafe {
        let mut user = process_user(GetCurrentProcess()).unwrap();
        let mut descriptor = SECURITY_DESCRIPTOR::default();
        let security = (&raw mut descriptor).cast();
        assert_ne!(InitializeSecurityDescriptor(security, 1), 0);
        assert_ne!(
            SetSecurityDescriptorOwner(security, user.as_mut_ptr().cast(), 0),
            0
        );
        let mut attributes = SECURITY_ATTRIBUTES {
            nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
            lpSecurityDescriptor: security,
            bInheritHandle: 0,
        };
        ServerOptions::new()
            .first_pipe_instance(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast())
            .unwrap()
    }
}

#[tokio::test]
async fn upload_bindings_requires_personal_access_with_the_windows_broker_token() {
    let root = tempfile::tempdir().unwrap();
    let data = root.path().join("ai.antiburn.desktop");
    std::fs::create_dir(&data).unwrap();
    let config = root.path().join("cli.json");
    std::fs::write(&config, json!({"data_root": root.path()}).to_string()).unwrap();
    let pipe = broker_pipe(&data);
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let reply = json!({
        "origin": format!("http://{}", listener.local_addr().unwrap()),
        "read_token": TOKEN,
        "personal_workspace_id": PERSONAL
    });
    let cli = crate::cli::Cli::try_parse_from([
        "antiburn",
        "--config",
        config.to_str().unwrap(),
        "upload-bindings",
        "synthetic-session",
        "--json",
    ])
    .unwrap();
    let serve = async move {
        pipe.connect().await.unwrap();
        let mut broker = BufReader::new(pipe);
        let mut request = String::new();
        broker.read_line(&mut request).await.unwrap();
        assert_eq!(request, "device-read-session-v1\n");
        broker
            .write_all(reply.to_string().as_bytes())
            .await
            .unwrap();
        drop(broker);

        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut headers = String::new();
        while !headers.ends_with("\r\n\r\n") {
            assert_ne!(stream.read_line(&mut headers).await.unwrap(), 0);
        }
        assert!(headers.starts_with("GET /v1/me/workspaces?limit=100 HTTP/1.1\r\n"));
        assert!(
            headers
                .lines()
                .any(|line| line == format!("authorization: Bearer {TOKEN}"))
        );
        let body = r#"{"items":[],"page":{"limit":100,"next_cursor":null,"previous_cursor":null}}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
    };
    let (result, ()) = timeout(Duration::from_secs(10), async {
        tokio::join!(crate::run(cli), serve)
    })
    .await
    .unwrap();
    let error = result.err().expect("Personal access is missing");
    assert_eq!(error.to_string(), "Cloud access denied");
}
