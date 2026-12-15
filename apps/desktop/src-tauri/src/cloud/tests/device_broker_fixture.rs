use super::{SharedEngine, read_reply, socket};

pub(in crate::cloud) fn serve_test_engine(
    directory: &std::path::Path,
    engine: crate::cloud::engine::Engine,
) -> tokio::task::JoinHandle<()> {
    #[cfg(unix)]
    let (listener, lock) = socket::bind(directory).unwrap();
    #[cfg(unix)]
    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
    #[cfg(windows)]
    let listener = super::windows::Listener::bind(directory).unwrap();
    let generation = engine.generation;
    let engine = std::sync::Arc::new(std::sync::Mutex::new(engine));
    tokio::spawn(async move {
        #[cfg(unix)]
        let _lock = lock;
        socket::serve(
            listener,
            move |scope| {
                let engine = engine.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        read_reply(
                            &mut SharedEngine::new(&engine, generation),
                            generation,
                            scope,
                            &|| true,
                            |_| (),
                        )
                        .unwrap()
                    })
                    .await
                    .unwrap()
                }
            },
            move |current| generation == current,
        )
        .await;
    })
}

#[tokio::test]
async fn read_reply_discards_the_token_when_the_account_changes_during_minting() {
    use super::ReadScope;
    use crate::cloud::{auth::CAPTURE_AND_SESSION_SCOPE, engine::Engine};
    use std::{
        sync::{
            Arc, Mutex,
            atomic::{AtomicU64, Ordering},
        },
        time::Duration,
    };
    use tokio::{
        io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
        net::TcpListener,
        time::timeout,
    };

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let directory = tempfile::tempdir().unwrap();
    let mut engine = Engine::with_test_cli_grant(directory.path(), CAPTURE_AND_SESSION_SCOPE);
    engine.config.as_mut().unwrap().session = format!("http://{}", listener.local_addr().unwrap())
        .parse()
        .unwrap();
    let generation = engine.generation;
    let engine = Mutex::new(engine);
    let account_generation = Arc::new(AtomicU64::new(generation));
    let mint_generation = account_generation.clone();
    let read = tokio::task::spawn_blocking(move || {
        read_reply(
            &mut SharedEngine::new(&engine, generation),
            generation,
            ReadScope::Sessions,
            &|| mint_generation.load(Ordering::Acquire) == generation,
            |_| (),
        )
    });

    let reply = timeout(Duration::from_secs(5), async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut request = String::new();
        stream.read_line(&mut request).await.unwrap();
        assert_eq!(request, "POST /v1/devices/grants/current/token HTTP/1.1\r\n");

        account_generation.fetch_add(1, Ordering::AcqRel);
        let body = r#"{"access_token":"synthetic-child","scope":"sessions:list sessions:read"}"#;
        let response = format!(
            "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        stream.write_all(response.as_bytes()).await.unwrap();
        read.await.unwrap().unwrap()
    })
    .await
    .expect("the synthetic mint did not finish");
    assert!(reply.is_none());
}
