use super::*;
use antiburn_cloud_capture::windows::PrivateDirectory;
use std::fs;

#[tokio::test]
async fn windows_queue_rejects_a_replaced_owner_lock() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("queue");
    PrivateDirectory::open(&directory).unwrap();
    let queue = Queue::open(directory.join("cloud.sqlite")).await.unwrap();
    let mut owner = queue.acquire_owner().unwrap();
    let saved_lock = owner.lock_path.with_file_name("old.lock");
    owner.check().unwrap();
    assert!(fs::rename(&owner.lock_path, &saved_lock).is_err());

    // The normal owner denies rename. Use an open handle that permits it to
    // exercise the identity check after the name points to another file.
    owner.lock = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open(&owner.lock_path)
        .unwrap();
    owner.lock.try_lock().unwrap();
    owner.check().unwrap();
    fs::rename(&owner.lock_path, saved_lock).unwrap();
    let replacement = queue.acquire_owner().unwrap();
    replacement.check().unwrap();
    assert!(matches!(owner.check(), Err(QueueError::OwnerBusy)));
}
