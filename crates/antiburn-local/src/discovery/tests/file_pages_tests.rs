use super::*;
use std::{collections::HashSet, fs};

#[cfg(unix)]
#[test]
fn sibling_reads_recheck_the_leaf_and_ancestors_after_a_replacement() {
    use std::os::unix::fs::symlink;
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let store = root.join("store");
    let moved = root.join("moved");
    fs::create_dir(&store).unwrap();
    let first = store.join("first.jsonl");
    let sibling = store.join("second.jsonl");
    fs::write(&first, "first").unwrap();
    fs::write(&sibling, "second").unwrap();
    assert_eq!(source_fs::listed_file_metadata(&first).unwrap().len(), 5);
    fs::remove_file(&sibling).unwrap();
    symlink(&first, &sibling).unwrap();
    assert_eq!(
        source_fs::listed_file_metadata(&sibling)
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    fs::remove_file(&sibling).unwrap();
    fs::write(&sibling, "second").unwrap();
    fs::rename(&store, &moved).unwrap();
    symlink(&moved, &store).unwrap();
    assert_eq!(
        source_fs::listed_file_metadata(&sibling)
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    assert_eq!(
        source_fs::open(&sibling).unwrap_err().kind(),
        ErrorKind::PermissionDenied
    );
    std::thread::sleep(std::time::Duration::from_millis(10));
    assert_eq!(
        source_fs::listed_file_metadata(&sibling)
            .unwrap_err()
            .kind(),
        ErrorKind::PermissionDenied
    );
    fs::remove_file(&store).unwrap();
    fs::create_dir(&store).unwrap();
    fs::write(&sibling, "new").unwrap();
    assert_eq!(source_fs::listed_file_metadata(&sibling).unwrap().len(), 3);
}

#[tokio::test]
async fn streams_multiple_stores_and_finds_a_late_insert_on_the_next_walk() {
    let temp = tempfile::tempdir().unwrap();
    let stores = ["default", "other"].map(|name| temp.path().join(name));
    for store in &stores {
        fs::create_dir_all(store.join("project")).unwrap();
        fs::write(store.join("project/same-id.jsonl"), "").unwrap();
        fs::write(store.join("project/ignored.txt"), "").unwrap();
    }
    let expected = stores
        .iter()
        .map(|root| root.join("project/same-id.jsonl"))
        .collect::<HashSet<_>>();
    let mut early = open_walk(&stores);
    let first = early.recv().await.unwrap();
    assert_eq!(first.candidates.len(), 1);
    assert!(!first.complete);
    let initial = paths(first).chain(collect(early).await).collect();
    assert_eq!(expected, initial);

    let late = stores[0].join("project/late.jsonl");
    fs::write(&late, "").unwrap();
    let after_insert = collect(open_walk(&stores)).await;
    assert_eq!(after_insert, expected.into_iter().chain([late]).collect());
}

#[tokio::test]
async fn a_failed_root_does_not_hide_readable_files_or_prove_completion() {
    let temp = tempfile::tempdir().unwrap();
    let invalid = temp.path().join("invalid-store");
    fs::write(&invalid, "").unwrap();
    let missing = temp.path().join("missing-store");
    let store = temp.path().join("store");
    fs::create_dir_all(store.join("project")).unwrap();
    let path = store.join("project/old.jsonl");
    fs::write(&path, "").unwrap();
    crate::discovery::set_file_mtime(&path, 1);

    let mut rx = open_walk(&[invalid, missing, store]);
    let mut found = Vec::new();
    while let Some(batch) = rx.recv().await {
        assert!(!batch.complete);
        found.extend(paths(batch));
    }
    assert_eq!(found, vec![path]);
}

fn paths(batch: DiscoveryBatch) -> impl Iterator<Item = PathBuf> {
    batch.candidates.into_iter().map(|log| match log.source {
        SessionSource::File(path) => path,
        _ => panic!("expected a file"),
    })
}

fn open_walk(stores: &[PathBuf]) -> mpsc::Receiver<DiscoveryBatch> {
    let (tx, rx) = mpsc::channel(1);
    tokio::spawn(FilePages::new(stores.to_vec(), 1, 1).send(AgentKind::Pi, 1, is_jsonl, tx));
    rx
}

async fn collect(mut rx: mpsc::Receiver<DiscoveryBatch>) -> HashSet<PathBuf> {
    let mut result = HashSet::new();
    while let Some(batch) = rx.recv().await {
        let complete = batch.complete;
        assert!(batch.candidates.len() <= 1);
        result.extend(paths(batch));
        if complete {
            assert!(rx.recv().await.is_none());
            return result;
        }
    }
    panic!("traversal ended without a completion marker");
}
