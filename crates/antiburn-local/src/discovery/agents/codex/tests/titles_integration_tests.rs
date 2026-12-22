use super::*;

#[tokio::test]
async fn scoped_titles_keep_duplicate_thread_ids_in_their_own_stores() {
    let home = tokio::task::spawn_blocking(|| {
        let home = TempDir::new().unwrap();
        for name in ["default", "override"] {
            let store = home.path().join(name);
            std::fs::create_dir_all(store.join("sessions")).unwrap();
            seed_current_state_db(
                &store.join("state_5.sqlite"),
                &[("thread", Some(name), "prompt", "prompt")],
            );
            std::fs::write(
                store.join("session_index.jsonl"),
                "{\"id\":\"thread\",\"thread_name\":\"stale\"}\n",
            )
            .unwrap();
        }
        home
    })
    .await
    .unwrap();
    for name in ["override", "default"] {
        let path = home.path().join(name).join("sessions/rollout.jsonl");
        assert_eq!(
            indexed_title_for_rollout(&path, "thread").await,
            Some(ResolvedTitle::new(name, TitleSource::UserRename))
        );
    }
}
