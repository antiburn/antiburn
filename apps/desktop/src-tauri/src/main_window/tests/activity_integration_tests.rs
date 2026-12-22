use super::*;
use crate::session_projection::RowLoader;

#[test]
fn samples_and_updates_keep_same_id_sessions_separate_while_the_writer_is_busy() {
    let directory = tempfile::tempdir().unwrap();
    let writer = Store::open(directory.path()).unwrap();
    let mut native = stored_session("shared", None);
    native.title = Some("Local".into());
    let mut wsl = stored_session("shared", Some("Ubuntu"));
    wsl.title = Some("Ubuntu".into());
    let keys = [native.key.clone(), wsl.key.clone()];
    writer.upsert_sessions(&[native, wsl], &[]).unwrap();
    let reader = writer
        .open_reader(crate::UI_READ_STORE_BUSY_TIMEOUT)
        .unwrap();
    let _writer = writer.lock();
    let entries = reader.load(&keys, 1000).unwrap();
    assert_eq!(entries[&keys[0]].title.as_deref(), Some("Local"));
    assert_eq!(entries[&keys[1]].title.as_deref(), Some("Ubuntu"));

    let samples = [
        failed_sample("codex", "shared", 1),
        BurnCheckSampleSession {
            environment_key: keys[1].environment_key.clone(),
            ..failed_sample("codex", "shared", 2)
        },
    ];
    let state = state();
    let rows = sample_payloads_with_keys_from_store(&state, &reader, &[], &samples, 1000).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].0, keys[1]);
    assert_eq!(rows[0].1.title, "Ubuntu");
    assert_eq!(rows[1].0, keys[0]);
    assert_eq!(rows[1].1.title, "Local");
    for (key, sample) in rows {
        let target = state
            .resolve_sample_handle(&sample.navigation_handle, Instant::now())
            .unwrap();
        assert_eq!(
            SessionKey::for_session(
                &target.agent,
                &target.session_id,
                target.wsl_distro.as_deref()
            ),
            key
        );
    }
}

#[test]
fn one_invalid_analysis_keeps_other_updates_available() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let records = [
        stored_session("valid", None),
        stored_session("invalid", None),
    ];
    store.upsert_sessions(&records, &[]).unwrap();
    // Simulate a malformed cached breakdown without changing the persistent schema.
    store
        .lock()
        .execute_batch(
            "CREATE TEMP VIEW session_analysis AS
         SELECT environment_key, agent, session_id, X'FF' AS model_breakdown_json,
                '[]' AS pricing_breakdown_json, '[]' AS inclusive_models_json
           FROM session WHERE session_id = 'invalid'",
        )
        .unwrap();
    let keys = records.map(|record| record.key);
    let entries = store.load(&keys, 1000).unwrap();
    assert_eq!(entries.len(), 1);
    assert!(entries.contains_key(&keys[0]));
}
