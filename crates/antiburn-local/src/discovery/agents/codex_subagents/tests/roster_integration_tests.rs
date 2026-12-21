use super::*;

#[tokio::test]
async fn native_roster_checks_edge_filename_and_first_header_before_copied_records() {
    let home = TempDir::new().unwrap();
    let sessions = home.path().join("sessions");
    tokio::fs::create_dir_all(&sessions).await.unwrap();
    let parent = sessions.join(rollout_name(PARENT));
    let child = sessions.join(rollout_name(CHILD_A));
    let other = sessions.join(rollout_name(CHILD_B));
    let header =
        |id: &str| format!(r#"{{"type":"session_meta","payload":{{"id":"{id}","source":"cli"}}}}"#);
    tokio::fs::write(&parent, header(PARENT)).await.unwrap();
    tokio::fs::write(&other, header(CHILD_B)).await.unwrap();
    let db = home.path().join("state_5.sqlite");
    let db = tokio::task::spawn_blocking(move || {
        seed_spawn_db(
            &db,
            &[(PARENT, CHILD_A, "open")],
            &[(CHILD_A, other.to_str().unwrap())],
        );
        db
    })
    .await
    .unwrap();
    assert!(list_subagents(&parent).await.is_empty());
    assert_eq!(locate_subagent(&parent, CHILD_A).await, None);
    let rollout = child.clone();
    tokio::task::spawn_blocking(move || {
        Connection::open(db)
            .unwrap()
            .execute(
                "UPDATE threads SET rollout_path = ?1",
                [rollout.to_str().unwrap()],
            )
            .unwrap();
    })
    .await
    .unwrap();
    for first in [
        header(CHILD_B),
        format!(
            r#"{{"type":"session_meta","payload":{{"id":"{CHILD_A}","source":"cli","forked_from_id":"{PARENT}"}}}}"#
        ),
        format!(
            r#"{{"type":"session_meta","payload":{{"id":"{CHILD_A}","source":"cli","thread_source":"tui_side_chat","attached_thread":true,"forked_from_id":"{PARENT}"}}}}"#
        ),
    ] {
        tokio::fs::write(&child, format!("{first}\n{}\n", header(CHILD_A)))
            .await
            .unwrap();
        assert!(list_subagents(&parent).await.is_empty());
        assert_eq!(locate_subagent(&parent, CHILD_A).await, None);
    }
    tokio::fs::write(&child, format!("{}\n{}\n", header(CHILD_A), header(PARENT)))
        .await
        .unwrap();
    assert_eq!(list_subagents(&parent).await, std::slice::from_ref(&child));
    assert_eq!(locate_subagent(&parent, CHILD_A).await, Some(child));
}
