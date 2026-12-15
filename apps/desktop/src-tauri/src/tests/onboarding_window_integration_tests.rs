use super::*;

#[test]
#[cfg(debug_assertions)]
fn debug_reset_clears_completion_and_replaces_the_renderer() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store
        .set_onboarding_state(OnboardingState::Completed)
        .unwrap();
    let window = OnboardingWindowState::load(&store);
    window.readiness().request_open(Instant::now());
    window.dismissal_recorded.store(true, Ordering::Release);
    window.reset(&store).unwrap();
    assert!(!window.completed());
    assert!(!window.promotion_later_session());
    assert!(!window.dismissal_recorded.load(Ordering::Acquire));
    assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Welcome);
    assert!(matches!(
        window.readiness().request_open(Instant::now()),
        OpenAction::StartLoading { .. }
    ));
}

#[test]
fn onboarding_launch_selection_tracks_durable_completion() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.set_onboarding_state(OnboardingState::Hud).unwrap();
    let window = OnboardingWindowState::load(&store);
    assert!(!window.completed());
    assert!(!window.promotion_later_session());

    store
        .set_onboarding_state(OnboardingState::Completed)
        .unwrap();
    window.set_completed(true);
    assert!(window.completed());
    assert!(!window.promotion_later_session());
    assert!(OnboardingWindowState::load(&store).promotion_later_session());
    assert!(OnboardingWindowState::load(&store).completed());
}

fn open_renderer(onboarding: &OnboardingWindowState) -> u64 {
    let OpenAction::StartLoading { generation } =
        onboarding.readiness().request_open(Instant::now())
    else {
        panic!("expected a fresh onboarding renderer");
    };
    generation
}

#[test]
fn onboarding_finishes_while_the_session_database_is_locked() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open(directory.path()).unwrap();
    let window = OnboardingWindowState::load(&store);
    let generation = open_renderer(&window);
    let mut writer =
        rusqlite::Connection::open(crate::store::database_path(directory.path())).unwrap();
    let transaction = writer
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .unwrap();
    store.lock().busy_timeout(Duration::ZERO).unwrap();
    for step in [
        OnboardingState::Sessions,
        OnboardingState::Cloud,
        OnboardingState::CloudUnavailable,
    ] {
        window.save(&store, generation, step).unwrap();
        assert_eq!(store.onboarding_state().unwrap(), step);
    }
    let (previous, saved, revision) = window
        .save(&store, generation, OnboardingState::Completed)
        .unwrap();
    assert_eq!(previous, OnboardingState::CloudUnavailable);
    assert_eq!(saved, OnboardingState::Completed);
    assert_eq!(window.completed_revision(), Some(revision));
    transaction.commit().unwrap();
    let reopened = Store::open(directory.path()).unwrap();
    assert_eq!(
        reopened.onboarding_state().unwrap(),
        OnboardingState::Completed
    );
}

#[test]
#[cfg(debug_assertions)]
fn reset_rejects_pending_saves_from_the_replaced_renderer() {
    let directory = tempfile::tempdir().unwrap();
    let store = Store::open_in_memory(directory.path()).unwrap();
    store.set_onboarding_state(OnboardingState::Cloud).unwrap();
    let onboarding = OnboardingWindowState::load(&store);
    let old = open_renderer(&onboarding);
    onboarding.check_renderer(old).unwrap();

    onboarding.reset(&store).unwrap();
    let current = open_renderer(&onboarding);
    assert_ne!(old, current);
    for state in [OnboardingState::Cloud, OnboardingState::Completed] {
        assert!(onboarding.save(&store, old, state).is_err());
        assert_eq!(store.onboarding_state().unwrap(), OnboardingState::Welcome);
        assert_eq!(onboarding.completed_revision(), None);
    }
    let (_, saved, _) = onboarding
        .save(&store, current, OnboardingState::Completed)
        .unwrap();
    assert_eq!(saved, OnboardingState::Completed);
}
