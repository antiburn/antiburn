use super::*;

#[test]
fn pi_and_codex_reuse_exact_legacy_paths_and_separate_profile_ids_after_restart() {
    let folder = tempfile::tempdir().unwrap();
    let legacy_profile = folder.path().join("legacy/sessions");
    let second = folder.path().join("second/sessions");
    let default = folder.path().join("default/sessions");
    for agent in ["pi", "codex"] {
        let legacy_file = legacy_profile.join("native-id.jsonl");
        let second_file = second.join("native-id.jsonl");
        let default_file = default.join("native-id.jsonl");
        let raw = SessionKey::new("native", agent, "native-id");
        let store = Store::open(folder.path()).unwrap();
        store
            .lock()
            .execute(
                "INSERT INTO session(environment_key, agent, session_id, source_kind, source_label,
                 first_seen_at, last_seen_at)
             VALUES('native',?1,'native-id','file',?2,'now','now')",
                params![agent, legacy_file.to_str().unwrap()],
            )
            .unwrap();
        assert_eq!(
            store
                .file_store_session_key(&raw, &legacy_file, &legacy_profile, false)
                .unwrap(),
            Some(raw.clone())
        );
        assert!(
            store
                .file_store_session_key(
                    &raw,
                    &legacy_profile.join("copy.jsonl"),
                    &legacy_profile,
                    false
                )
                .unwrap()
                .is_none()
        );
        let second_key = store
            .file_store_session_key(&raw, &second_file, &second, false)
            .unwrap()
            .unwrap();
        let default_key = store
            .file_store_session_key(&raw, &default_file, &default, true)
            .unwrap()
            .unwrap();
        assert_ne!(second_key, raw);
        assert_ne!(default_key, raw);
        assert_ne!(second_key, default_key);
        assert_eq!(second_key.provider_session_id(), "native-id");
        assert_eq!(default_key.provider_session_id(), "native-id");
        drop(store);

        let reopened = Store::open(folder.path()).unwrap();
        assert_eq!(
            reopened
                .file_store_session_key(&raw, &second_file, &second, false)
                .unwrap(),
            Some(second_key)
        );
        assert_eq!(
            reopened
                .file_store_session_key(&raw, &default_file, &default, true)
                .unwrap(),
            Some(default_key)
        );
        assert_eq!(
            reopened.session(&raw).unwrap().unwrap().source_label,
            legacy_file.to_str().unwrap()
        );
    }
}
