#![cfg(all(unix, feature = "cloud"))]

//! Use a separate executable so the Rust and SQLite heap counters measure one export.

use antiburn_cloud_capture::{
    CHUNK_BYTES, Limits, METADATA_BYTES, ProjectSelection, reopen_opencode,
};
use rusqlite::Connection;
use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering::Relaxed};

struct CountingAllocator;

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;
static LIVE: AtomicUsize = AtomicUsize::new(0);
static PEAK: AtomicUsize = AtomicUsize::new(0);

// Forward the original layout and pointer to System. The counters allocate no memory.
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let pointer = unsafe { System.alloc(layout) };
        if !pointer.is_null() {
            let live = LIVE.fetch_add(layout.size(), Relaxed) + layout.size();
            PEAK.fetch_max(live, Relaxed);
        }
        pointer
    }

    unsafe fn dealloc(&self, pointer: *mut u8, layout: Layout) {
        unsafe { System.dealloc(pointer, layout) };
        LIVE.fetch_sub(layout.size(), Relaxed);
    }
}

#[test]
fn measured_sqlite_export_streams_large_cells_and_many_rows() {
    let temporary = tempfile::tempdir().unwrap();
    let project = temporary.path().canonicalize().unwrap();
    let database = project.join("opencode.db");
    let connection = Connection::open(&database).unwrap();
    connection.execute_batch("
        CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT, notes TEXT);
        CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT,
            seq INTEGER, data BLOB, UNIQUE(session_id, seq));
        WITH RECURSIVE seq(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM seq WHERE n<128)
        INSERT INTO session_message SELECT 'msg-'||n, 'session', 'synthetic', n, zeroblob(65536) FROM seq;
    ").unwrap();
    connection
        .execute(
            "INSERT INTO session_v2 VALUES('session', ?1, CAST(zeroblob(6291456) AS TEXT))",
            [project.to_str().unwrap()],
        )
        .unwrap();
    drop(connection);

    let limits = Limits {
        capture_bytes: 1_000_000_000,
        source_bytes: 1_000_000_000 - METADATA_BYTES,
        ..Limits::default()
    };
    let folders = ProjectSelection::new(vec![project]).unwrap();
    let mut candidate = reopen_opencode(&database, "session", &limits).unwrap();
    let start = LIVE.load(Relaxed);
    PEAK.store(start, Relaxed);
    // SQLite's process-wide counters take no handles or pointers.
    let sqlite_start = unsafe {
        rusqlite::ffi::sqlite3_memory_highwater(1);
        rusqlite::ffi::sqlite3_memory_used()
    };
    let (_, expanded) = candidate
        .measure_sqlite_export(&limits, Some(&folders))
        .unwrap();
    let peak_growth = PEAK.load(Relaxed) - start;
    let sqlite_growth = unsafe { rusqlite::ffi::sqlite3_memory_highwater(0) } - sqlite_start;
    assert!(expanded > 2 * CHUNK_BYTES);
    assert!(
        peak_growth < 4 * 1024 * 1024,
        "Rust heap grew by {peak_growth} bytes"
    );
    assert!(
        (1..6 * 1024 * 1024).contains(&sqlite_growth),
        "SQLite heap grew by {sqlite_growth} bytes"
    );
}
