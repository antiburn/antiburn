//! Compare two table orders after the production exporter proves ownership.

use super::test_decode as reader;
use crate::directory::Directory;
use crate::opencode::{discover, export};
use crate::stream::ChunkStream;
use crate::{CHUNK_BYTES, Chunk, Limits};
use base64::{Engine, engine::general_purpose::STANDARD};
use rusqlite::{Connection, params};
use std::time::{Duration, Instant};

fn fixture(path: &std::path::Path) -> Connection {
    let db = Connection::open(path).unwrap();
    db.execute_batch(
        "PRAGMA journal_mode=WAL;
         CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT, summary TEXT, tokens INTEGER);
         CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, seq INTEGER, type TEXT,
             data TEXT, time_created INTEGER, time_updated INTEGER, UNIQUE(session_id,seq));
         CREATE TABLE session_part(message_id TEXT, session_id TEXT, ordinal INTEGER, type TEXT,
             data TEXT, time_created INTEGER, time_updated INTEGER, PRIMARY KEY(message_id,ordinal));
         CREATE TABLE event_sequence(aggregate_id TEXT PRIMARY KEY, seq INTEGER);
         CREATE TABLE event(id TEXT PRIMARY KEY, aggregate_id TEXT, seq INTEGER, type TEXT,
             data TEXT, UNIQUE(aggregate_id,seq));
         CREATE TABLE blob_ref(session_id TEXT, message_id TEXT, hash TEXT, seq INTEGER,
             PRIMARY KEY(session_id,message_id,hash));
         CREATE TABLE blob(hash TEXT PRIMARY KEY, data BLOB);
         INSERT INTO session_v2 VALUES('ses_test','/synthetic/project','start',999);
         INSERT INTO event_sequence VALUES('ses_test',0);",
    ).unwrap();
    db
}

fn payload(mut seed: u64, size: usize) -> String {
    let mut bytes = vec![0; size];
    for block in bytes.chunks_mut(8) {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        block.copy_from_slice(&seed.to_le_bytes()[..block.len()]);
    }
    STANDARD.encode(bytes)
}

fn append(db: &Connection, start: usize, messages: usize, parts: usize) {
    let mut message = db
        .prepare("INSERT INTO session_message VALUES(?1,'ses_test',?2,'assistant',?3,?4,?4)")
        .unwrap();
    let mut part = db
        .prepare("INSERT INTO session_part VALUES(?1,'ses_test',?2,?3,?4,?5,?5)")
        .unwrap();
    for i in 0..messages {
        let seq = start + i;
        let id = format!("msg_{seq:06}");
        let time = 1_767_225_600_000_u64 + seq as u64 * 1000;
        let text = payload(seq as u64 + 1, 870);
        let data = format!(r#"{{"parts":[{{"type":"text","text":"{text}"}}]}}"#);
        message.execute(params![id, seq, data, time]).unwrap();
        for ordinal in 0..parts / messages + usize::from(i < parts % messages) {
            let seed = (seq * 4 + ordinal + 1) as u64;
            let (kind, data) = if ordinal == 0 {
                let output = payload(seed, if seed % 401 == 1 { 48_000 } else { 2200 });
                (
                    "tool",
                    format!(r#"{{"state":{{"status":"completed","output":"{output}"}}}}"#),
                )
            } else {
                let text = if seq.is_multiple_of(5) {
                    "line ".repeat(600)
                } else {
                    payload(seed, 2300)
                };
                ("text", format!(r#"{{"text":"{text}"}}"#))
            };
            part.execute(params![id, ordinal, kind, data, time])
                .unwrap();
        }
    }
}

/// Keep the exact envelopes and row order. Only move complete table blocks.
fn parts_first(bytes: &[u8]) -> Vec<u8> {
    let (encoding, mut original) = reader::decode(bytes).unwrap();
    let mut blocks = Vec::new();
    let mut start = 0;
    let mut offset = 0;
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        if line.starts_with(br#"{"kind":"table","#) || line == b"{\"kind\":\"end\"}\n" {
            blocks.push(&bytes[start..offset]);
            start = offset;
        }
        offset += line.len();
    }
    assert_eq!(blocks.len(), original.len() + 1);
    assert_eq!(original[0].name, "session_v2");
    assert_eq!(original[1].name, "session_message");
    if original[2].name == "session_part" {
        blocks.swap(2, 3);
    }
    let summary = blocks.remove(1);
    blocks.push(summary);
    blocks.push(&bytes[start..]);
    let reordered = blocks.concat();
    let (other_encoding, mut other) = reader::decode(&reordered).unwrap();
    assert_eq!(encoding, other_encoding);
    original.sort_by(|a, b| a.name.cmp(&b.name));
    other.sort_by(|a, b| a.name.cmp(&b.name));
    assert_eq!(original, other);
    reordered
}

fn compress(bytes: &[u8]) -> Vec<Chunk> {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let dir = Directory::open(&root.join("spool")).unwrap();
    let mut stream = ChunkStream::new(&dir, "native-rows", bytes.len() as u64);
    for line in bytes.split_inclusive(|byte| *byte == b'\n') {
        stream.write(line).unwrap();
    }
    stream
        .finish("native_rows", "antiburn-sqlite-native")
        .unwrap()
        .chunks
}

#[test]
fn final_chunk_has_no_padding_or_empty_successor() {
    for length in [CHUNK_BYTES - 1, CHUNK_BYTES, CHUNK_BYTES + 1] {
        let chunks = compress(&vec![0; length as usize]);
        assert_eq!(chunks.len() as u64, length.div_ceil(CHUNK_BYTES));
        assert_eq!(chunks.iter().map(|c| c.expanded_bytes).sum::<u64>(), length);
    }
}

/// OpenCode records ordinary drive paths even when the approved path is verbatim.
fn record_project(db: &Connection, project: &std::path::Path) {
    #[cfg(windows)]
    let project = crate::windows::normalized_drive_path(project).unwrap();
    db.execute(
        "UPDATE session_v2 SET directory=?1",
        [project.to_str().unwrap()],
    )
    .unwrap();
}

#[test]
fn inline_events_and_media_reconstruct_in_both_orders() {
    let temp = tempfile::tempdir().unwrap();
    let project = temp.path().canonicalize().unwrap();
    let path = project.join("opencode.db");
    let db = fixture(&path);
    record_project(&db, &project);
    append(&db, 0, 2, 0);
    db.execute_batch(
        "INSERT INTO event VALUES('e1','ses_test',1,'session.created.1','{}');
         INSERT INTO blob VALUES(printf('%064d',1), zeroblob(98304));
         INSERT INTO blob_ref VALUES('ses_test','msg_000000',printf('%064d',1),1);",
    )
    .unwrap();
    let limits = Limits::default();
    let source = discover(&path, &limits).unwrap().pop().unwrap();
    let mut bytes = Vec::new();
    export(&source, &limits, |line| {
        bytes.extend_from_slice(line);
        Ok(())
    })
    .unwrap();
    let candidate = parts_first(&bytes);
    // A receipt review compares the exact stream digest, even for equal cells.
    let session = crate::reopen_opencode(&path, "ses_test", &limits).unwrap();
    let admitted = crate::ProjectSelection::new(vec![project])
        .unwrap()
        .admit(&session)
        .unwrap()
        .unwrap();
    let fingerprint = |stream: &[u8]| {
        admitted.source_fingerprint(
            &limits,
            &crate::contract::digest(stream),
            Default::default(),
        )
    };
    let measurement = admitted.measure_lookup(&limits, None).unwrap();
    assert_eq!(measurement.version(), crate::contract::digest(&bytes));
    assert_eq!(
        measurement.fingerprint(Default::default()).unwrap(),
        fingerprint(&bytes).unwrap()
    );
    assert!(matches!(
        fingerprint(&candidate),
        Err(crate::Error::SourceChanged)
    ));
    let (_, tables) = reader::decode(&candidate).unwrap();
    for table in tables {
        assert_eq!(table.columns, reader::observable_columns(&db, &table.name));
        assert_eq!(
            table.rows.len(),
            match table.name.as_str() {
                "session_part" => 0,
                "session_message" => 2,
                _ => 1,
            }
        );
    }
}

#[test]
#[ignore = "compresses multi-chunk inline, event and media histories"]
fn summary_growth_preserves_full_chunks_across_layouts() {
    for (layout, count, sql) in [
        (
            "inline",
            3,
            "DROP TABLE session_part;
            UPDATE session_message SET data=json_object('parts',json_array(json_object(
                'type','text','text',hex(zeroblob(7000000)))))",
        ),
        (
            "event",
            3,
            "INSERT INTO event VALUES('e1','ses_test',1,'session.created.1',
            json_object('text',hex(zeroblob(7000000))))",
        ),
        (
            "media",
            8,
            "INSERT INTO blob VALUES(printf('%064d',1),zeroblob(46000000));
            INSERT INTO blob_ref VALUES('ses_test','msg_000000',printf('%064d',1),1)",
        ),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path().canonicalize().unwrap().join("opencode.db");
        let db = fixture(&path);
        append(&db, 0, 1, 0);
        db.execute_batch(sql).unwrap();
        let limits = Limits::default();
        let source = discover(&path, &limits).unwrap().pop().unwrap();
        let capture = || {
            let mut bytes = Vec::new();
            export(&source, &limits, |line| {
                bytes.extend_from_slice(line);
                Ok(())
            })
            .unwrap();
            [compress(&bytes), compress(&parts_first(&bytes))]
        };
        let before = capture();
        db.execute_batch("UPDATE session_v2 SET summary='longer summary'")
            .unwrap();
        let after = capture();
        for order in 0..2 {
            assert_eq!(before[order].len(), count);
            assert_eq!(after[order].len(), count);
            let prefix = before[order]
                .iter()
                .zip(&after[order])
                .take_while(|(a, b)| a == b)
                .count();
            println!("layout={layout} order={order} prefix={prefix} chunks={count}");
            assert_eq!(prefix, if order == 0 { 0 } else { count - 1 });
        }
    }
}

fn revise(db: &mut Connection, revision: usize, messages: &mut usize) {
    let tx = db.transaction().unwrap();
    if revision == 0 {
        append(&tx, 0, 9800, 27500);
        *messages = 9800;
    } else if !revision.is_multiple_of(8) {
        append(&tx, *messages, 30, 90);
        *messages += 30;
        tx.execute(
            "INSERT INTO event VALUES('e'||?1,'ses_test',?1,'session.updated.1','{}')",
            [revision],
        )
        .unwrap();
        tx.execute("UPDATE event_sequence SET seq=?1", [revision])
            .unwrap();
    }
    tx.execute(
        "UPDATE session_v2 SET summary=?1,tokens=tokens+1",
        ["summary".repeat(revision + 1)],
    )
    .unwrap();
    match revision {
        7 => tx.execute_batch(
            "UPDATE session_part SET data='{\"text\":\"edit\"}'
            WHERE message_id='msg_000001' AND ordinal=1",
        ),
        15 => tx.execute_batch(
            "INSERT INTO session_part VALUES(
            'msg_000003','ses_test',9,'text','{\"text\":\"insert\"}',1767225600000,1767225600000)",
        ),
        23 => tx.execute_batch(
            "INSERT INTO blob VALUES(printf('%064d',1),zeroblob(1048576));
            INSERT INTO blob_ref VALUES('ses_test','msg_000000',printf('%064d',1),1)",
        ),
        _ => Ok(()),
    }
    .unwrap();
    tx.commit().unwrap();
}

#[test]
#[ignore = "writes and compresses 32 full-size synthetic OpenCode revisions"]
fn full_size_revision_cost() {
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path().canonicalize().unwrap().join("opencode.db");
    let mut db = fixture(&path);
    // A stable admitted directory keeps the exported digest comparable across runs.
    let project = std::env::current_dir().unwrap().canonicalize().unwrap();
    record_project(&db, &project);
    let selection = crate::ProjectSelection::new(vec![project]).unwrap();
    let limits = Limits::default();
    let mut previous = [Vec::<Chunk>::new(), Vec::new()];
    let mut previous_candidate = Vec::new();
    let mut totals = [0_u64; 2];
    let mut messages = 0;
    for revision in 0..32 {
        revise(&mut db, revision, &mut messages);
        let start = Instant::now();
        let source = discover(&path, &limits).unwrap().pop().unwrap();
        let inventory_us = start.elapsed().as_micros();
        let start = Instant::now();
        source
            .activity_evidence(&limits, start + Duration::from_secs(30))
            .unwrap();
        let activity_ms = start.elapsed().as_millis();
        let mut session = crate::reopen_opencode(&path, "ses_test", &limits).unwrap();
        let start = Instant::now();
        let (digest, size) = session
            .measure_sqlite_export(&limits, Some(&selection))
            .unwrap();
        println!(
            "measure={revision} version_ms={} digest={digest} size={size}",
            start.elapsed().as_millis()
        );
        let mut bytes = Vec::new();
        let start = Instant::now();
        export(&source, &limits, |line| {
            bytes.extend_from_slice(line);
            Ok(())
        })
        .unwrap();
        let export_ms = start.elapsed().as_millis();
        assert_eq!(crate::contract::digest(&bytes), digest);
        let candidate = parts_first(&bytes);
        for (order, data) in [&bytes, &candidate].into_iter().enumerate() {
            let start = Instant::now();
            let chunks = compress(data);
            let gzip_ms = start.elapsed().as_millis();
            let prefix = chunks
                .iter()
                .zip(&previous[order])
                .take_while(|(a, b)| a == b)
                .count();
            let spool: u64 = chunks.iter().map(|c| c.compressed_bytes).sum();
            let matching: u64 = chunks
                .iter()
                .zip(&previous[order])
                .filter(|(a, b)| a == b)
                .map(|(c, _)| c.compressed_bytes)
                .sum();
            totals[order] += spool - matching;
            if order == 1 {
                let unchanged = data
                    .iter()
                    .zip(&previous_candidate)
                    .take_while(|(a, b)| a == b)
                    .count();
                assert_eq!(prefix, unchanged / CHUNK_BYTES as usize);
                if revision > 0 && !matches!(revision, 7 | 15) {
                    assert!(prefix >= 12);
                }
            }
            println!(
                "revision={revision} order={order} inventory_us={inventory_us} activity_ms={activity_ms} export_ms={export_ms} gzip_ms={gzip_ms} prefix={prefix} spool={spool} matching={matching} cumulative={} chunks={}",
                totals[order],
                serde_json::to_string(&chunks).unwrap()
            );
            previous[order] = chunks;
        }
        previous_candidate = candidate;
    }
    assert!(totals[1] < totals[0]);
}
