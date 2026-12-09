use super::*;

#[test]
fn a_snapshot_hides_counts_until_the_rows_fit_in_the_read_limit() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let now = 4_000_000;
    let cutoff = now - crate::store::model::CURRENT_WINDOW_DAYS as i64 * 86_400;
    let folder = directory.path().join("project");
    {
        let connection = store.lock();
        connection
            .execute_batch(
                "WITH RECURSIVE ids(id) AS (
                SELECT 1 UNION ALL SELECT id + 1 FROM ids WHERE id < 8193
             )
             INSERT INTO session(environment_key, agent, session_id, source_kind, source_label,
                 first_seen_at, last_seen_at)
             SELECT 'native', 'pi', CAST(id AS TEXT), 'file', CAST(id AS TEXT), 'now', 'now'
             FROM ids",
            )
            .unwrap();
        connection
            .execute(
                "INSERT INTO folder_session_evidence
             SELECT environment_key, agent, session_id, 'synthetic',
                    CASE WHEN session_id = '8193' THEN ?1 ELSE ?2 END, ?3, 1
             FROM session",
                params![cutoff, now, serde_json::to_string(&[&folder]).unwrap()],
            )
            .unwrap();
    }
    let paths = [folder.clone()];
    let capped = store
        .folder_session_counts(&paths, now, None)
        .unwrap()
        .unwrap();
    assert!(capped.counts.is_empty());
    assert_eq!(capped.expires_at, now + 1);
    let complete = store
        .folder_session_counts(
            &paths,
            now + 1,
            Some((capped.revision, capped.checked_at, capped.expires_at)),
        )
        .unwrap()
        .unwrap();
    assert_eq!(complete.counts[&folder].subtree, 8192);
}

#[test]
fn a_snapshot_deduplicates_scoped_sessions_and_expires_at_the_inclusive_cutoff() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    let now = 4_000_000;
    let cutoff = now - crate::store::model::CURRENT_WINDOW_DAYS as i64 * 86_400;
    let parent = directory.path().join("dev");
    let app = parent.join("app");
    let other = directory.path().join("devtools");
    for (environment, id, activity_epoch, directories) in [
        (
            "native",
            "store-one:a",
            Some(cutoff),
            vec![app.clone(), app.clone(), parent.clone(), parent.join("lib")],
        ),
        ("native", "store-two:a", Some(now), vec![app.join("src")]),
        ("native", "c", Some(now), vec![parent.clone()]),
        ("native", "old", Some(cutoff - 1), vec![parent.clone()]),
        ("native", "copied-undated", None, vec![parent.clone()]),
        ("native", "prefix-only", Some(now), vec![other]),
        ("wsl:example", "remote", Some(now), vec![parent.clone()]),
    ] {
        let connection = store.lock();
        connection.execute(
            "INSERT INTO session(environment_key, agent, session_id, source_kind, source_label,
              first_seen_at, last_seen_at, updated_at_epoch) VALUES(?1,'pi',?2,'file',?2,'now','now',?3)",
            params![environment, id, now],
        ).unwrap();
        replace_in(
            &connection,
            &SessionKey::new(environment, "pi", id),
            &FolderSessionEvidence {
                source_version: "synthetic".into(),
                activity_epoch,
                directories,
                complete: true,
            },
        )
        .unwrap();
    }
    let paths = [parent.clone(), app.clone()];
    let first = store
        .folder_session_counts(&paths, now, None)
        .unwrap()
        .unwrap();
    let parent_count = first.counts[&parent];
    let app_count = first.counts[&app];
    assert_eq!((parent_count.exact, parent_count.subtree), (2, 3));
    assert_eq!((app_count.exact, app_count.subtree), (1, 2));
    assert_eq!(first.expires_at, now + 1);
    let key = Some((first.revision, first.checked_at, first.expires_at));
    assert!(
        store
            .folder_session_counts(&paths, now, key)
            .unwrap()
            .is_none()
    );
    let clock_went_back = store
        .folder_session_counts(&paths, now - 1, key)
        .unwrap()
        .unwrap();
    assert_eq!(clock_went_back.counts[&parent].subtree, 2);
    let after_expiry = store
        .folder_session_counts(&paths, now + 1, key)
        .unwrap()
        .unwrap();
    assert_eq!(after_expiry.counts[&parent].subtree, 2);

    store
        .delete_session(&SessionKey::new("native", "pi", "c"))
        .unwrap();
    let after_delete = store
        .folder_session_counts(
            &paths,
            now + 1,
            Some((
                after_expiry.revision,
                after_expiry.checked_at,
                after_expiry.expires_at,
            )),
        )
        .unwrap()
        .unwrap();
    assert_eq!(after_delete.counts[&parent].subtree, 1);
    let retained = store
        .session(&SessionKey::new("native", "pi", "store-two:a"))
        .unwrap()
        .unwrap();
    let unchanged = store
        .begin_session_write(&retained.key, &retained.source_label)
        .unwrap();
    assert!(
        !store
            .discard_stale_folder_evidence(&unchanged, "synthetic")
            .unwrap()
    );
    let corrected = store
        .begin_session_write(&retained.key, &retained.source_label)
        .unwrap();
    assert!(
        store
            .discard_stale_folder_evidence(&corrected, "replacement-file")
            .unwrap()
    );
    let after_correction = store
        .folder_session_counts(&paths, now + 1, None)
        .unwrap()
        .unwrap();
    assert_eq!(after_correction.counts[&parent].subtree, 0);
    assert!(store.session(&retained.key).unwrap().is_some());
    let old_write = store
        .begin_session_write(&retained.key, &retained.source_label)
        .unwrap();
    store.clear_local_session_data().unwrap();
    let stale = store
        .upsert_scanned_session_if_current(
            &old_write,
            &retained,
            &[],
            false,
            Some(&FolderSessionEvidence {
                source_version: "stale".into(),
                activity_epoch: Some(now),
                directories: vec![parent.clone()],
                complete: true,
            }),
            None,
        )
        .unwrap();
    assert_eq!(
        stale,
        crate::store::SessionCommitOutcome::Rejected(
            crate::store::SessionCommitRejection::GlobalFenceChanged,
        )
    );
    let cleared = store
        .folder_session_counts(
            &paths,
            now + 1,
            Some((
                after_delete.revision,
                after_delete.checked_at,
                after_delete.expires_at,
            )),
        )
        .unwrap()
        .unwrap();
    assert_eq!(cleared.counts[&parent].subtree, 0);
}
