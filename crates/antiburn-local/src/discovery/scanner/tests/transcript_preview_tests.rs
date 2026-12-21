use super::*;
use crate::discovery::scanner::{max_activity_event_epoch, parse_session_metadata_with_agent};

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
