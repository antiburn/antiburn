use super::*;

#[test]
fn aliases_neither_extend_quota_minutes_nor_consume_the_turn_limit() {
    let store = memory_store();
    let old = insert_session_for_agent(&store, "old", "opencode");
    let current = insert_session_for_agent(&store, "current", "opencode");
    let owner = account('a');
    bind_account(&store, &old, &owner);
    bind_account(&store, &current, &owner);
    insert_turn(&store, &old, 60_000, 1);
    insert_turn(&store, &old, 120_000, 2);
    insert_turn(&store, &current, 180_000, 3);
    store
        .lock()
        .execute_batch(
            "INSERT INTO opencode_database_alias VALUES
            ('old', 'stable', 'current'), ('current', 'stable', 'current');",
        )
        .unwrap();

    assert_eq!(
        store
            .attributed_turn_epochs(PROVIDER, &owner, 0, 900)
            .unwrap(),
        vec![180]
    );
    assert_eq!(store.session_turn_epoch_bounds(&old).unwrap(), None);
    let input = read_quota_turn_input(&store.lock(), 0, 900, 1)
        .unwrap()
        .unwrap();
    assert_eq!(input.rows.len(), 1);
    assert_eq!(input.rows[0].key, current);
}
