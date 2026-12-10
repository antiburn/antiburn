use super::*;
use crate::{
    queue::{DATABASE_OPENS, Service},
    transport::{Authority, HttpTransportFactory, Operation, RequestAuthorization},
};
use async_trait::async_trait;
use std::sync::atomic::Ordering;

struct IdleAuthority;

#[async_trait]
impl Authority for IdleAuthority {
    fn check_source(&self, _: &Delivery) -> Result<(), TransportError> {
        panic!("an idle worker must not open a source");
    }

    async fn authorize(
        &self,
        _: &Delivery,
        _: Operation,
    ) -> Result<RequestAuthorization, TransportError> {
        panic!("an idle worker must not start a request");
    }

    fn authorize_upload_target(
        &self,
        _: &Delivery,
        _: &str,
        _: &str,
    ) -> Result<(), TransportError> {
        panic!("an idle worker must not start a PUT");
    }
}

#[tokio::test]
#[ignore = "measures a full minute of idle database activity"]
async fn opens_sqlite_at_most_twice_in_a_minute_when_idle() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let queue = Queue::open(root.join("queue.db")).await.unwrap();
    let transport = HttpTransportFactory::new(
        Service {
            issuer: "http://127.0.0.1:1".into(),
            resource: "http://127.0.0.1:1".into(),
        },
        Arc::new(IdleAuthority),
    )
    .unwrap();
    let runtime = Runtime::open(
        queue,
        root.join("spool"),
        Limits::default(),
        Providers::new(),
        transport,
    )
    .await
    .unwrap();
    let (stop, receiver) = watch::channel(false);
    let worker = tokio::spawn(runtime.run(receiver));
    // Wait for startup's own observation-recovery notification to drain.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let before = DATABASE_OPENS.load(Ordering::Relaxed);
    tokio::time::sleep(Duration::from_secs(60)).await;
    stop.send(true).unwrap();
    worker.await.unwrap().unwrap();
    let opens = DATABASE_OPENS.load(Ordering::Relaxed) - before;
    println!("{opens} SQLite opens in 60 seconds after startup");
    assert_eq!(opens, 2);
}
