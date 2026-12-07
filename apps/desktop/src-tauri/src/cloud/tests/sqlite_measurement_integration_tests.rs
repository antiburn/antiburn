use super::*;
use rusqlite::Connection;

#[test]
fn refreshed_sqlite_export_can_update_a_selection_but_not_a_saved_request() {
    let directory = tempfile::tempdir().unwrap();
    let project = directory.path().canonicalize().unwrap();
    let database = project.join("opencode.db");
    let connection = Connection::open(&database).unwrap();
    connection
        .execute_batch(
            "CREATE TABLE session_v2(id TEXT PRIMARY KEY, directory TEXT);
             CREATE TABLE session_message(id TEXT PRIMARY KEY, session_id TEXT, type TEXT,
                seq INTEGER, data BLOB, UNIQUE(session_id, seq));
             INSERT INTO session_message VALUES ('first','session','synthetic',1,X'6161');",
        )
        .unwrap();
    connection
        .execute(
            "INSERT INTO session_v2 VALUES ('session',?1)",
            [project.to_str().unwrap()],
        )
        .unwrap();
    let limits = metadata_limits();
    let mut candidate = discover_opencode(&database, &limits).unwrap().remove(0);
    let folders = ProjectSelection::new(vec![project.clone()]).unwrap();
    let evidence = candidate.project_evidence_with_limits(&limits).unwrap();
    let (observation, _) =
        candidate_observation(&mut candidate, &evidence, Some(&folders), &limits).unwrap();
    let selection = Selection {
        candidate,
        scope: "test".into(),
        project: project.to_str().unwrap().into(),
        observation: observation.clone(),
        sqlite_generation: None,
        repository_origin: None,
        recorded_paths: Vec::new(),
        folder_group_id: None,
    };
    let mut admitted = folders.admit(&selection.candidate).unwrap().unwrap();
    assert_eq!(
        selection
            .refresh_sqlite_measurement(&mut admitted, &limits, &observation)
            .unwrap(),
        None
    );

    connection
        .execute("UPDATE session_message SET data=X'6262'", [])
        .unwrap();
    let updated = selection
        .refresh_sqlite_measurement(&mut admitted, &limits, &observation)
        .unwrap()
        .unwrap();
    assert_ne!(updated, observation);
    assert!(check_retry_observation(&mut admitted, &evidence, &observation, &limits).is_err());
}
