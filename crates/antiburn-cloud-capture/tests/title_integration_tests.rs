#![cfg(all(any(unix, windows), feature = "cloud"))]

use antiburn_cloud_capture::{Limits, title};
use md5::{Digest, Md5};
use rusqlite::{Connection, params};
use serde_json::{Value, json};
use std::{fs, path::Path};

const ID: &str = "synthetic-session";
const OBSERVED_AT: u64 = 1_767_225_600_000;

#[test]
fn codex_observes_only_the_matching_title_and_uses_the_recorded_clear() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let sessions = root.join("sessions");
    fs::create_dir_all(&sessions).unwrap();
    let rollout = sessions.join("rollout-synthetic.jsonl");
    let transcript = format!(
        "{}\n",
        json!({"type":"session_meta","payload":{"id":ID,"cwd":root.join("work")}})
    );
    fs::write(&rollout, &transcript).unwrap();
    let index = root.join("session_index.jsonl");
    let index_row = |title| {
        fs::write(
            &index,
            format!(
                "{}\n{}\n{}\n{}\n{}\n{}\n{}\n",
                json!({"id":ID,"thread_name":title,"updated_at":"2026-01-01T00:00:00Z"}),
                json!({"id":ID,"thread_name":"Invalid title record","updated_at":"invalid"}),
                json!({"id":ID,"thread_name":"No timestamp","updated_at":null}),
                json!({"id":ID,"thread_name":"Missing timestamp"}),
                json!({"id":ID,"thread_name":"Wrong timestamp type","updated_at":[]}),
                json!({"id":"other-session","thread_name":"Wrong timestamp type","updated_at":1}),
                json!({"id":"other-session","thread_name":"Another title","updated_at":"2026-01-01T00:00:00Z"}),
            ),
        )
        .unwrap();
    };
    let limits = Limits::default();
    let candidate = antiburn_cloud_capture::reopen_codex(&rollout, ID, &limits).unwrap();
    let sessions_identity = candidate.store_identities(&sessions).unwrap()[0];
    let home = title::CodexTitleHome::admit(&sessions, sessions_identity).unwrap();
    let read = |allowed: &dyn Fn(&Path) -> bool| {
        candidate.observe_title(
            &sessions,
            Some(&home),
            &limits,
            allowed,
            "1.0.0",
            OBSERVED_AT,
        )
    };
    assert!(read(&|_| true).is_none());
    index_row(json!("Indexed title"));
    assert_eq!(read(&|_| true).unwrap().data["title"], "Indexed title");
    assert!(read(&|path| path != index).is_none());
    let rows = fs::read_to_string(&index).unwrap();
    fs::write(&index, format!("{rows}{{\n")).unwrap();
    assert!(read(&|_| true).is_none());
    fs::write(&index, rows).unwrap();

    let db_path = root.join("state_5.sqlite");
    let db = Connection::open(&db_path).unwrap();
    db.execute_batch(
        "CREATE TABLE threads (id TEXT PRIMARY KEY, rollout_path TEXT, name TEXT,
                               title TEXT, first_user_message TEXT)",
    )
    .unwrap();
    db.execute(
        "INSERT INTO threads VALUES (?1, ?2, ?3, ?4, ?5)",
        params![
            ID,
            rollout.to_str(),
            "Renamed title",
            "Follow-up prompt",
            "[Image]"
        ],
    )
    .unwrap();
    assert_eq!(read(&|_| true).unwrap().data["title"], "Renamed title");
    db.execute("UPDATE threads SET name = NULL", []).unwrap();
    assert_eq!(read(&|_| true).unwrap().data["title"], "Indexed title");
    fs::remove_file(&index).unwrap();
    assert!(
        read(&|_| true).is_none(),
        "The follow-up prompt is not a title"
    );
    index_row(Value::Null);
    assert!(read(&|_| true).is_none());
    index_row(json!(""));
    assert_eq!(read(&|_| true).unwrap().data["title"], Value::Null);
    db.execute(
        "UPDATE threads SET rollout_path = '/different/rollout.jsonl'",
        [],
    )
    .unwrap();
    assert!(read(&|_| true).is_none());
    assert_eq!(fs::read_to_string(&rollout).unwrap(), transcript);

    db.execute(
        "UPDATE threads SET rollout_path = ?1, title = 'Parent display title'",
        [rollout.to_str().unwrap()],
    )
    .unwrap();
    fs::remove_file(index).unwrap();
    let fork = json!({"type":"session_meta","payload":{
        "id":ID,"cwd":root.join("work"),"forked_from_id":"synthetic-parent"
    }});
    fs::write(&rollout, format!("{fork}\n")).unwrap();
    assert!(read(&|_| true).is_none());
    db.execute("UPDATE threads SET name = 'Own fork name'", [])
        .unwrap();
    assert_eq!(read(&|_| true).unwrap().data["title"], "Own fork name");
}

#[test]
fn cursor_reads_only_the_exact_session_meta_row_and_bounds_utf8() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    #[cfg(windows)]
    let root = Path::new(root.to_str().unwrap().strip_prefix(r"\\?\").unwrap());
    let work = root.join("work");
    #[cfg(windows)]
    let project_key = work.to_str().unwrap().replace([':', '\\'], "-");
    #[cfg(unix)]
    let project_key = work
        .to_str()
        .unwrap()
        .trim_start_matches('/')
        .replace('/', "-");
    let workspace: String = Md5::digest(work.to_str().unwrap())
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    let cursor = root.join(".cursor");
    let transcripts = cursor
        .join("projects")
        .join(project_key)
        .join("agent-transcripts");
    let directory = transcripts.join(ID);
    fs::create_dir_all(&directory).unwrap();
    let transcript = directory.join(format!("{ID}.jsonl"));
    let native = "{\"role\":\"user\",\"message\":{\"content\":[{\"type\":\"text\",\"text\":\"Check the route\"}]}}\n";
    fs::write(&transcript, native).unwrap();
    let chat = cursor.join("chats").join(workspace).join(ID);
    fs::create_dir_all(&chat).unwrap();
    fs::write(
        chat.join("meta.json"),
        json!({"schemaVersion":1,"hasConversation":true,"cwd":work,"updatedAtMs":OBSERVED_AT})
            .to_string(),
    )
    .unwrap();
    let limits = Limits::default();
    let candidate = antiburn_cloud_capture::reopen_cursor_cli(&transcripts, ID, &limits).unwrap();
    let read =
        || candidate.observe_title(&transcripts, None, &limits, &|_| true, "1.0.0", OBSERVED_AT);
    assert!(read().is_none());
    let db = Connection::open(chat.join("store.db")).unwrap();
    db.execute_batch("CREATE TABLE meta (key TEXT, value TEXT);")
        .unwrap();
    let set_name = |id: &str, name: Value| {
        db.execute("DELETE FROM meta", []).unwrap();
        let raw = json!({"agentId":id,"name":name}).to_string();
        let hex: String = raw.bytes().map(|byte| format!("{byte:02x}")).collect();
        db.execute("INSERT INTO meta VALUES ('sessionMeta', ?1)", [hex])
            .unwrap();
        db.execute(
            "INSERT INTO meta VALUES ('other', ?1)",
            [json!({"agentId":ID,"name":"Do not read this title"}).to_string()],
        )
        .unwrap();
    };
    set_name("wrong-session", json!("Do not use this title"));
    assert!(read().is_none());
    set_name(ID, json!("First title"));
    let initial = read().unwrap();
    set_name(ID, json!("Revised title"));
    let revised = read().unwrap();
    assert_eq!(revised.data["title"], "Revised title");
    assert_ne!(
        title::fingerprint(&initial, ID),
        title::fingerprint(&revised, ID)
    );
    assert!(
        candidate
            .observe_title(
                &transcripts,
                None,
                &limits,
                &|path| !path.ends_with("store.db-wal"),
                "1.0.0",
                OBSERVED_AT,
            )
            .is_none()
    );
    set_name(ID, json!("é".repeat(513)));
    assert!(read().is_none());
    set_name(ID, json!("é".repeat(512)));
    let section = read().unwrap();
    assert_eq!(section.data["title"], "é".repeat(512));
    assert!(title::fingerprint(&section, ID).is_some());
    assert!(title::fingerprint(&section, "wrong-session").is_none());
    set_name(ID, json!("\0".repeat(1024)));
    assert!(read().is_none(), "the compact envelope exceeds 4096 bytes");
    set_name(ID, Value::Null);
    assert_eq!(read().unwrap().data["title"], Value::Null);
    db.execute(
        "INSERT INTO meta SELECT key, value FROM meta WHERE key = 'sessionMeta'",
        [],
    )
    .unwrap();
    assert!(read().is_none());
    assert_eq!(fs::read_to_string(&transcript).unwrap(), native);
}
