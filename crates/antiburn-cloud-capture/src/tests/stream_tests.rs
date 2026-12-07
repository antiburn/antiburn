use super::*;

#[test]
fn sqlite_discard_keeps_staged_chunks_if_spool_ownership_check_fails() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let directory = Directory::open(&root.join("spool")).unwrap();
    let mut stream = ChunkStream::new(&directory, "native-rows", CHUNK_BYTES + 1);
    let block = [0; 64 * 1024];
    for _ in 0..CHUNK_BYTES / block.len() as u64 {
        stream.write(&block).unwrap();
    }
    stream.write(b"x").unwrap();

    assert!(matches!(
        stream.discard(|| Err(Error::Busy)),
        Err(Error::Busy)
    ));
    assert!(directory.file("chunk-native-rows-00000.gz", false).is_ok());
    assert!(directory.file("chunk-native-rows-00001.gz", false).is_ok());
}
