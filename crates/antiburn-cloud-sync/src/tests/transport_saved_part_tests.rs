use std::{
    fs,
    future::{Future, poll_fn},
    io,
    pin::{Pin, pin},
    task::Poll,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, ReadBuf},
    runtime::Builder,
    sync::oneshot,
};

use super::SavedPartFile;

#[test]
fn saved_part_closes_while_the_http_reader_is_alive() {
    let directory = tempfile::tempdir().unwrap();
    let capture = directory.path().join("capture");
    fs::create_dir(&capture).unwrap();
    let path = capture.join("part");
    fs::write(&path, b"part").unwrap();
    let file = fs::File::open(path).unwrap();

    let runtime = Builder::new_current_thread()
        .max_blocking_threads(1)
        .build()
        .unwrap();
    runtime.block_on(async {
        // Keep the file read queued until close has started.
        let (unblock, blocked) = oneshot::channel::<()>();
        let blocking_task = tokio::task::spawn_blocking(move || blocked.blocking_recv());
        let file = SavedPartFile::new(file);
        let mut reader = file.clone();
        let mut byte = [0; 1];
        let mut close = pin!(file.close());
        poll_fn(|context| {
            let mut buffer = ReadBuf::new(&mut byte);
            assert!(
                Pin::new(&mut reader)
                    .poll_read(context, &mut buffer)
                    .is_pending()
            );
            assert!(close.as_mut().poll(context).is_pending());
            Poll::Ready(())
        })
        .await;
        unblock.send(()).unwrap();
        close.await;
        blocking_task.await.unwrap().unwrap();

        tokio::fs::rename(capture, directory.path().join("deleting"))
            .await
            .unwrap();
        let error = reader.read(&mut byte).await.unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::BrokenPipe);
    });
    directory.close().unwrap();
}
