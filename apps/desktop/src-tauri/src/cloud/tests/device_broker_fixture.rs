use super::{SharedEngine, read_reply, socket};

pub(in crate::cloud) fn serve_test_engine(
    directory: &std::path::Path,
    engine: crate::cloud::engine::Engine,
) -> tokio::task::JoinHandle<()> {
    let (listener, lock) = socket::bind(directory).unwrap();
    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
    let generation = engine.generation;
    let engine = std::sync::Arc::new(std::sync::Mutex::new(engine));
    tokio::spawn(async move {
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
