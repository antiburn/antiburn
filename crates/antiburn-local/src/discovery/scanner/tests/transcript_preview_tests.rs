use super::*;
use crate::discovery::scanner::{max_activity_event_epoch, parse_session_metadata_with_agent};

#[tokio::test]
async fn native_pi_requires_the_original_file_generation() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("session.jsonl");
    assert!(read_native_transcript(&path, AgentKind::Pi).await.is_none());

    let header = "{\"type\":\"session\",\"id\":\"first\"}\n";
    tokio::fs::write(&path, header).await.unwrap();
    let (read, _) = read_native_transcript(&path, AgentKind::Pi).await.unwrap();
    let original = read.stat.unwrap();
    assert!(same_pi_generation(&path, Some(&original)).await);
    let mut unidentified = original.clone();
    unidentified.identity = None;
    assert!(!same_pi_generation(&path, Some(&unidentified)).await);

    tokio::fs::rename(&path, dir.path().join("old.jsonl"))
        .await
        .unwrap();
    assert!(!same_pi_generation(&path, Some(&original)).await);
    tokio::fs::write(&path, header).await.unwrap();
    assert!(!same_pi_generation(&path, Some(&original)).await);
    let (read, _) = read_native_transcript(&path, AgentKind::Pi).await.unwrap();
    tokio::fs::write(&path, format!("{header}{{}}\n"))
        .await
        .unwrap();
    assert!(!same_pi_generation(&path, read.stat.as_ref()).await);
}

#[test]
fn preview_rechecks_edits_beyond_the_head_fingerprint() {
    use crate::discovery::source_version::{FINGERPRINT_HEAD_BYTES, head_hash_of};

    let cache = Mutex::new(PreviewCache::default());
    let path = Path::new("session.jsonl");
    let padding = " ".repeat(FINGERPRINT_HEAD_BYTES);
    let before = format!("{padding}\n{{\"type\":\"custom-title\",\"customTitle\":\"one\"}}\n");
    let after = before.replace("one", "two");
    assert_eq!(
        head_hash_of(before.as_bytes()),
        head_hash_of(after.as_bytes())
    );
    let parse = |text: &str| parse_preview(&cache, path, Some("id"), AgentKind::Claude, text);
    assert_eq!(parse(&before).metadata.title.as_deref(), Some("one"));
    assert_eq!(parse(&after).metadata.title.as_deref(), Some("two"));
    assert_eq!(parse(&after).decodes, 0);
}

#[tokio::test]
async fn previews_match_fresh_metadata_and_activity_after_edits() {
    let cache = Mutex::new(PreviewCache::default());
    let path = Path::new("session.jsonl");
    let header = "{\"type\":\"session\",\"id\":\"first\",\"sessionId\":\"first\",\"cwd\":\"/a\"}\n";
    let title = "{\"type\":\"custom-title\",\"customTitle\":\"one\"}\n";
    for (agent, event) in [
        (AgentKind::Claude, "{\"type\":\"user\",\"timestamp\":100}"),
        (
            AgentKind::Codex,
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\"},\"timestamp\":200}",
        ),
        (
            AgentKind::Pi,
            "{\"type\":\"message\",\"message\":{\"role\":\"user\"},\"timestamp\":300}",
        ),
    ] {
        let full = format!("{header}{title}{event}\n");
        for (identity, text, decodes) in [
            ("one", header.to_owned(), 1),
            ("one", format!("{header}{title}{{"), 2),
            ("one", full.clone(), 1),
            ("one", full.clone(), 0),
            ("two", full.clone(), 3),
            ("two", full.replace("one", "two"), 3),
            ("two", header.to_owned(), 1),
            (
                "two",
                "{\n  \"sessionId\":\"json\",\n  \"cwd\":\"/new\"\n}".to_owned(),
                4,
            ),
        ] {
            let actual = parse_preview(&cache, path, Some(identity), agent, &text);
            assert_eq!(actual.decodes, decodes);
            assert_eq!(actual.activity, max_activity_event_epoch(&text, agent));
            let actual = finish_file_metadata(
                Explorers::DISK,
                path,
                &text,
                agent,
                actual.finish(&text, Some(agent)),
            )
            .await;
            let expected = parse_session_metadata_with_agent(path, &text, Some(agent)).await;
            assert_eq!(actual.session_id, expected.session_id);
            assert_eq!(actual.cwd, expected.cwd);
            assert_eq!(actual.recorded_cwd, expected.recorded_cwd);
            assert_eq!(actual.title, expected.title);
            assert_eq!(actual.title_source, expected.title_source);
        }
    }
}

#[test]
fn cache_evicts_individual_files_and_limits_large_fields() {
    let cache = Mutex::new(PreviewCache::default());
    for i in 0..=MAX_FILES {
        let path = PathBuf::from(format!("{i}.jsonl"));
        parse_preview(&cache, &path, Some("id"), AgentKind::Claude, "{}\n");
    }
    {
        let saved = cache.lock().unwrap();
        assert_eq!(saved.entries.len(), MAX_FILES);
        assert!(!saved.entries.contains_key(Path::new("0.jsonl")));
        assert!(saved.entries.contains_key(Path::new("1.jsonl")));
    }
    let text = format!("{{\"cwd\":\"/{}\"}}\n", "a".repeat(256 * 1024));
    for i in 0..32 {
        let path = PathBuf::from(format!("large{i}.jsonl"));
        parse_preview(&cache, &path, Some("id"), AgentKind::Claude, &text);
    }
    let saved = cache.lock().unwrap();
    assert!(saved.bytes <= CACHE_BYTES);
    assert!(saved.entries.len() < 32);
    assert!(saved.entries.contains_key(Path::new("large31.jsonl")));
}
