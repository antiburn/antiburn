use std::{
    fs,
    io::{BufWriter, Seek, SeekFrom, Write},
    path::Path,
};

use super::{
    LocalSource, MessageView, Projection, RawSource, SessionIdentity, SessionInput, SourceFormat,
    provider_session_id, read_local, read_snapshot, visit_database,
};

#[test]
fn only_decode_complete_desktop_keys_for_the_matching_agent_and_environment() {
    for (agent, prefix, other) in [
        ("opencode", "opencode-db", "file-store"),
        ("pi", "file-store", "opencode-db"),
        ("codex", "file-store", "opencode-db"),
    ] {
        let scope = "aF".repeat(32);
        let mut identity = SessionIdentity {
            environment_key: "native".into(),
            agent: agent.into(),
            session_id: format!("{prefix}:{scope}:id:with:colons"),
        };
        assert_eq!(provider_session_id(&identity), "id:with:colons");
        identity.environment_key = "wsl:example".into();
        assert_eq!(provider_session_id(&identity), identity.session_id);
        identity.environment_key = "native".into();
        for key in [
            "legacy".into(),
            format!("{other}:{scope}:id"),
            format!("{prefix}:{scope}"),
            format!("{prefix}:{scope}:"),
            format!("{prefix}:{}:id", &scope[..63]),
            format!("{prefix}:{scope}0:id"),
            format!("{prefix}:{}g:id", &scope[..63]),
        ] {
            identity.session_id = key;
            assert_eq!(provider_session_id(&identity), identity.session_id);
        }
    }
}

#[test]
fn expired_database_read_reports_timeout_before_opening_the_source() {
    let input = SessionInput {
        agent: "opencode".into(),
        session_id: "plain-id".into(),
        source: RawSource::Sqlite("missing.db".into()),
        source_format: SourceFormat::OpenCodeSqliteV2,
        fork_parent_session_id: None,
    };
    let error = visit_database(
        &input,
        "sv1:db:1:1",
        std::time::Instant::now(),
        &mut Projection::default(),
    )
    .unwrap_err();
    assert_eq!(error, "the local OpenCode V2 read exceeded the time limit");
}

fn claude(path: &Path) -> LocalSource {
    LocalSource {
        identity: SessionIdentity {
            environment_key: "native".into(),
            agent: "claude-code".into(),
            session_id: "synthetic".into(),
        },
        kind: "file".into(),
        label: path.to_str().unwrap().into(),
        format: Some(r#""claude_jsonl""#.into()),
        title: None,
        database: None,
    }
}

fn write_messages(path: &Path, count: usize, padding: usize) {
    let mut file = BufWriter::new(fs::File::create(path).unwrap());
    let text = "a".repeat(padding);
    for index in 0..count {
        let parent = index
            .checked_sub(1)
            .map(|i| format!("d340bbc0-7e56-4bb9-aa1a-{i:012x}"));
        let parent = serde_json::to_string(&parent).unwrap();
        writeln!(file, r#"{{"type":"user","version":"2.1.278","entrypoint":"cli","isSidechain":false,"sessionId":"synthetic","parentUuid":{parent},"uuid":"d340bbc0-7e56-4bb9-aa1a-{index:012x}","message":{{"role":"user","content":"{index}:{text}"}}}}"#).unwrap();
    }
    file.flush().unwrap();
}

#[test]
fn pages_151_mb_in_source_order_with_stable_ids() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    write_messages(&path, 604, 250_000);
    assert!((151_000_000..152_000_000).contains(&path.metadata().unwrap().len()));
    let mut cursor = None;
    let mut index = 0;
    let mut calls = 0;
    loop {
        calls += 1;
        let response = read_local(
            claude(&path),
            MessageView::Conversation,
            cursor.as_deref(),
            false,
        )
        .unwrap();
        let page = response.page.unwrap();
        assert_eq!(page.kind, "segment");
        assert_eq!(
            serde_json::to_value(&page).unwrap()["ranges"][0]["start"],
            index
        );
        assert!((1..=5).contains(&response.document.messages.len()));
        for message in response.document.messages {
            assert_eq!(message.id, format!("message:{index}"));
            assert_eq!(message.parts[0].id, format!("message:{index}:0"));
            let text = message.parts[0].text.as_deref().unwrap();
            assert!(text.starts_with(&format!("{index}:")));
            assert_eq!(text.split_once(':').unwrap().1.len(), 250_000);
            index += 1;
        }
        cursor = page.next_cursor;
        if let Some(token) = &cursor {
            crate::cli::validate_evidence_cursor(token).unwrap();
            assert!(!token.contains("d340bbc0-7e56"));
        }
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(index, 604);
    assert_eq!(calls, 121);
    let error = read_local(claude(&path), MessageView::Conversation, None, true)
        .err()
        .unwrap();
    assert!(error.contains("without --full"));
}

#[test]
fn continuation_rejects_wrong_session_view_tampering_and_file_changes() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    write_messages(&path, 300, 4);
    let cursor = read_local(claude(&path), MessageView::Conversation, None, false)
        .unwrap()
        .page
        .unwrap()
        .next_cursor
        .unwrap();
    assert!(!cursor.contains("synthetic"));
    let reject = |source, view, token: &str| {
        let error = read_local(source, view, Some(token), false).err().unwrap();
        assert!(error.starts_with("source_changed:"));
        assert!(error.contains("restart get without --continuation"));
    };
    let mut other = claude(&path);
    other.identity.session_id = "other".into();
    reject(other, MessageView::Conversation, &cursor);
    reject(claude(&path), MessageView::Original, &cursor);
    reject(
        claude(&path),
        MessageView::Conversation,
        &format!("{cursor}a"),
    );
    reject(claude(&path), MessageView::Conversation, "invalid");
    let modified = path.metadata().unwrap().modified().unwrap();
    {
        let mut file = fs::OpenOptions::new().write(true).open(&path).unwrap();
        file.seek(SeekFrom::End(-6)).unwrap();
        file.write_all(b"b").unwrap();
        file.set_modified(modified).unwrap();
    }
    assert_eq!(path.metadata().unwrap().modified().unwrap(), modified);
    reject(claude(&path), MessageView::Conversation, &cursor);
    let replacement = directory.path().join("replacement.jsonl");
    write_messages(&replacement, 300, 4);
    fs::rename(&replacement, &path).unwrap();
    reject(claude(&path), MessageView::Conversation, &cursor);
    write_messages(&path, 301, 4);
    reject(claude(&path), MessageView::Conversation, &cursor);
}

#[test]
fn oversized_record_preserves_the_following_message_and_coverage() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    let block = "x".repeat(1024 * 1024);
    for _ in 0..25 {
        file.write_all(block.as_bytes()).unwrap();
    }
    writeln!(
        file,
        r#"{{"type":"user","message":{{"content":"invalid suffix"}}}}"#
    )
    .unwrap();
    drop(file);
    let mut file = fs::OpenOptions::new().append(true).open(&path).unwrap();
    write!(
        file,
        r#"{{"type":"user","message":{{"role":"user","content":"after"}}}}"#
    )
    .unwrap();
    let first = read_local(claude(&path), MessageView::Conversation, None, false).unwrap();
    assert!(first.document.messages.is_empty());
    assert_eq!(first.document.coverage.source.label(), "partial");
    let mut cursor = first.page.unwrap().next_cursor;
    let mut messages = Vec::new();
    let mut pages = 1;
    while let Some(token) = cursor {
        let next = read_local(
            claude(&path),
            MessageView::Conversation,
            Some(&token),
            false,
        )
        .unwrap();
        messages.extend(next.document.messages);
        cursor = next.page.unwrap().next_cursor;
        pages += 1;
        assert!(pages <= 5);
    }
    assert!(pages >= 4);
    assert_eq!(messages.len(), 1);
    assert_eq!(messages[0].parts[0].text.as_deref(), Some("after"));
}

#[test]
fn replayed_claude_uuids_do_not_advance_message_ids_across_batches() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    let mut file = BufWriter::new(fs::File::create(&path).unwrap());
    for i in (0..256).chain([255, 0, 256]) {
        writeln!(file, r#"{{"type":"user","sessionId":"synthetic","uuid":"d340bbc0-7e56-4bb9-aa1a-{i:012x}","message":{{"role":"user","content":"question {i}"}}}}"#).unwrap();
    }
    drop(file);
    let first = read_local(claude(&path), MessageView::Conversation, None, false).unwrap();
    assert_eq!(first.document.messages.len(), 256);
    let cursor = first.page.unwrap().next_cursor.unwrap();
    let last = read_local(
        claude(&path),
        MessageView::Conversation,
        Some(&cursor),
        false,
    )
    .unwrap();
    assert_eq!(last.document.messages.len(), 1);
    assert_eq!(last.document.messages[0].id, "message:256");
    assert_eq!(
        last.document.messages[0].parts[0].text.as_deref(),
        Some("question 256")
    );
    let full = read_local(claude(&path), MessageView::Conversation, None, true).unwrap();
    assert_eq!(full.document.messages.len(), 257);
    assert_eq!(full.document.messages[256].id, "message:256");
    assert_eq!(
        full.document.messages[256].parts[0].text.as_deref(),
        Some("question 256")
    );
}

#[test]
fn exact_replays_with_non_uuid_ids_require_matching_content_across_batches() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    let record = r#"{"type":"user","version":"2.1.278","entrypoint":"cli","isSidechain":false,"sessionId":"synthetic","uuid":"item-1","parentUuid":null,"message":{"role":"user","content":"first"}}"#;
    let changed = record.replace("first", "changed");
    fs::write(
        &path,
        format!(
            "{} {record}\n{changed}\n",
            format!("{record}\n").repeat(256)
        ),
    )
    .unwrap();
    let view = MessageView::Original;
    let first = read_local(claude(&path), view, None, false).unwrap();
    assert_eq!(first.document.messages.len(), 1);
    let cursor = first.page.unwrap().next_cursor.unwrap();
    let last = read_local(claude(&path), view, Some(&cursor), false).unwrap();
    assert_eq!(last.document.messages.len(), 1);
    assert_eq!(last.document.messages[0].id, "message:1");
    assert_eq!(
        last.document.messages[0].parts[0].text.as_deref(),
        Some("changed")
    );
    let full = read_local(claude(&path), view, None, true).unwrap();
    assert_eq!(full.document.messages.len(), 2);
    assert_eq!(
        full.document.messages[1].parts[0].text.as_deref(),
        Some("changed")
    );
}

#[test]
fn non_uuid_replay_does_not_need_its_parent_in_the_new_batch() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    let root = r#"{"type":"user","version":"2.1.278","entrypoint":"cli","isSidechain":false,"sessionId":"synthetic","uuid":"a","parentUuid":null,"message":{"role":"user","content":"first"}}"#;
    let child = root
        .replace(
            r#""uuid":"a","parentUuid":null"#,
            r#""uuid":"b","parentUuid":"a""#,
        )
        .replace("first", "second");
    let other = root
        .replace(r#""uuid":"a""#, r#""uuid":"c""#)
        .replace("first", "third");
    let padding = "{}\n".repeat(254);
    fs::write(
        &path,
        format!("{root}\n{child}\n{padding}{other}\n{child}\n"),
    )
    .unwrap();
    let view = MessageView::Original;
    let first = read_local(claude(&path), view, None, false).unwrap();
    assert_eq!(first.document.messages.len(), 2);
    let cursor = first.page.unwrap().next_cursor.unwrap();
    let last = read_local(claude(&path), view, Some(&cursor), false).unwrap();
    assert_eq!(last.document.messages.len(), 1);
    assert_eq!(
        last.document.messages[0].parts[0].text.as_deref(),
        Some("third")
    );
    let full = read_local(claude(&path), view, None, true).unwrap();
    assert_eq!(full.document.messages.len(), 3);
}

fn write_replay_gap(file: &mut fs::File) {
    // Keep sparse files where seeking past EOF is cheap.
    #[cfg(not(windows))]
    file.seek(SeekFrom::Current(24 * 1024 * 1024 + 32)).unwrap();
    #[cfg(windows)]
    {
        let block = vec![0; 1024 * 1024];
        for _ in 0..24 {
            file.write_all(&block).unwrap();
        }
        file.write_all(&[0; 32]).unwrap();
    }
}

#[test]
fn replayed_root_does_not_displace_the_parent_of_a_later_replay() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    let record = |id: &str, parent: Option<&str>| {
        serde_json::json!({
            "type": "user", "version": "2.1.278", "entrypoint": "cli",
            "isSidechain": false, "sessionId": "synthetic",
            "uuid": id, "parentUuid": parent, "message": {"role": "user", "content": id}
        })
        .to_string()
    };
    let a = record("A", None);
    let b = record("B", Some("A"));
    let c = record("C", Some("B"));
    let padding = "{}\n".repeat(254);
    for gap in [false, true] {
        let mut file = fs::File::create(&path).unwrap();
        write!(file, "{a}\n{b}\n{padding}").unwrap();
        if gap {
            write_replay_gap(&mut file);
            writeln!(file).unwrap();
        }
        writeln!(file, "{a}\n{c}\n{padding}{c}").unwrap();
        drop(file);
        let view = MessageView::Original;
        let mut cursor = None;
        let mut pages = Vec::new();
        for _ in 0..12 {
            let page = read_local(claude(&path), view, cursor.as_deref(), false).unwrap();
            pages.push(page.document.messages);
            let next = page.page.unwrap().next_cursor;
            assert!(next.is_none() || next != cursor);
            cursor = next;
            if cursor.is_none() {
                break;
            }
        }
        assert!(cursor.is_none());
        let full = read_local(claude(&path), view, None, true).unwrap();
        assert_eq!(pages.iter().map(Vec::len).sum::<usize>(), 3, "gap {gap}");
        assert_eq!(full.document.messages.len(), 3);
        for messages in [
            pages.into_iter().flatten().collect::<Vec<_>>(),
            full.document.messages,
        ] {
            for (index, id) in ["A", "B", "C"].into_iter().enumerate() {
                assert_eq!(messages[index].id, format!("message:{index}"));
                assert_eq!(messages[index].parts[0].text.as_deref(), Some(id));
            }
        }
    }
}

#[test]
fn prefix_check_resumes_without_losing_an_earlier_replay_match() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    let mut file = fs::File::create(&path).unwrap();
    let first = r#"{"type":"user","uuid":"2d84fbf8-8852-4282-842f-cad88ae98c23","message":{"role":"user","content":"first"}}"#;
    writeln!(file, "{first}").unwrap();
    write_replay_gap(&mut file);
    let middle = first
        .replace("2d84fbf8", "2d84fbf9")
        .replace("first", "middle");
    writeln!(file, "\n{middle}").unwrap();
    for _ in 0..254 {
        writeln!(file, "{{}}").unwrap();
    }
    writeln!(file, "{first}\n{middle}").unwrap();
    writeln!(file, r#"{{"type":"user","uuid":"7188538d-fdb2-47fc-83ac-127bd17aa86c","message":{{"role":"user","content":"last"}}}}"#).unwrap();
    drop(file);
    let mut cursor = None;
    let mut messages = Vec::new();
    for page in 0..6 {
        let response = read_local(
            claude(&path),
            MessageView::Original,
            cursor.as_deref(),
            false,
        )
        .unwrap();
        let next = response.page.unwrap().next_cursor;
        assert_ne!(next, cursor);
        cursor = next;
        if page < 5 {
            assert!(cursor.is_some());
        }
        messages.extend(response.document.messages);
    }
    assert!(cursor.is_none());
    assert_eq!(messages.len(), 3);
    assert_eq!(messages[0].parts[0].text.as_deref(), Some("first"));
    assert_eq!(messages[1].parts[0].text.as_deref(), Some("middle"));
    assert_eq!(messages[2].parts[0].text.as_deref(), Some("last"));
    assert_eq!(messages[2].id, "message:2");
}

#[test]
fn small_page_matches_full_and_preserves_part_ids_across_views() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("synthetic.jsonl");
    fs::write(&path, r#"{"type":"assistant","message":{"role":"assistant","content":[{"type":"thinking","thinking":"private"},{"type":"text","text":"reply"}]}}"#).unwrap();
    for view in [MessageView::Conversation, MessageView::Original] {
        let page = read_local(claude(&path), view, None, false).unwrap();
        let full = read_local(claude(&path), view, None, true).unwrap();
        assert_eq!(page.message_view, Some(view));
        assert!(page.page.as_ref().unwrap().next_cursor.is_none());
        assert_eq!(
            page.document.messages[0].parts.last().unwrap().id,
            "message:0:1"
        );
        let json = crate::read_json::document(&page).unwrap();
        assert_eq!(json, crate::read_json::document(&full).unwrap());
        let value: serde_json::Value = serde_json::from_slice(&json).unwrap();
        assert!(value.get("schema_version").is_none());
        assert_eq!(value["source"], "local");
        assert_eq!(value["environment_key"], "native");
        assert_eq!(value["session_id"], "synthetic");
        assert_eq!(value["message_view"], serde_json::to_value(view).unwrap());
        let message = &value["document"]["messages"][0];
        assert_eq!(message["message_id"], "message:0");
        let parts = message["parts"].as_array().unwrap();
        assert_eq!(parts.last().unwrap()["part_id"], "message:0:1");
        assert_eq!(parts.last().unwrap()["text"], "reply");
        assert_eq!(
            value.to_string().contains("private"),
            view == MessageView::Original
        );
    }
}

#[test]
fn read_snapshot_accepts_regular_file() {
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let content = "{}\n";
    fs::write(&path, content).unwrap();

    assert_eq!(read_snapshot(&path).unwrap(), (content.to_owned(), false));
}

#[cfg(windows)]
#[test]
fn read_snapshot_rejects_file_reparse_point() {
    use std::os::windows::fs::symlink_file;

    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("session.jsonl");
    let link = directory.path().join("link.jsonl");
    fs::write(&path, "{}\n").unwrap();
    if let Err(error) = symlink_file(&path, &link) {
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        if error.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD)
            && std::env::var_os("GITHUB_ACTIONS").is_none()
        {
            eprintln!(
                "Skipping symlink test: enable Windows Developer Mode or run with elevation."
            );
            return;
        }
        panic!("could not create the Windows file symlink: {error}");
    }

    assert_eq!(
        read_snapshot(&link).unwrap_err(),
        "the indexed local session file is missing or unreadable"
    );
}
