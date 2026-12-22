use super::*;

#[derive(Debug, PartialEq)]
enum Event {
    Resolved(Option<String>, bool),
    Uncertain,
}

fn observe(fixture: &mut Fixture) -> std::sync::mpsc::Receiver<Event> {
    let (send, receive) = std::sync::mpsc::channel();
    fixture.engine = fixture.reopen().with_identity_observer(move |change| {
        send.send(match change {
            engine::IdentityChange::Resolved(id, interactive, _) => {
                Event::Resolved(id.map(str::to_owned), interactive)
            }
            engine::IdentityChange::Uncertain => Event::Uncertain,
        })
        .unwrap();
    });
    receive
}

#[cfg(feature = "analytics")]
#[tokio::test]
async fn cloud_sign_out_keeps_admission_until_traits_retire_even_if_caller_cancels() {
    use crate::analytics::identify::Profile;
    use std::time::Duration;

    let admission = Arc::new(tokio::sync::Mutex::new(()));
    let generation = AtomicU64::new(1);
    let (finished, cleanup) = tokio::sync::oneshot::channel();
    let profile = Profile::default();
    let (locked, ready) = tokio::sync::oneshot::channel();
    let (release, wait) = std::sync::mpsc::channel();
    let delivery = tokio::task::spawn_blocking(move || {
        let _transition = crate::analytics::lock_settings_transition();
        locked.send(()).unwrap();
        wait.recv_timeout(Duration::from_secs(5)).unwrap();
    });
    ready.await.unwrap();
    let before = profile.traits(Some("Example"));
    {
        let mut sign_out = std::pin::pin!(run_sign_out(
            admission.clone(),
            &generation,
            BlockingWork::default(),
            move |claimed| {
                finished.send(claimed).unwrap();
                Ok(())
            },
        ));
        // Drop the command after its first poll while delivery still owns the lock.
        assert!(
            sign_out
                .as_mut()
                .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
                .is_pending()
        );
    }
    assert_eq!(generation.load(Ordering::Acquire), 2);
    assert!(admission.try_lock().is_err());
    assert!(before == profile.traits(Some("Example")));
    release.send(()).unwrap();
    delivery.await.unwrap();
    {
        let _admission = tokio::time::timeout(Duration::from_secs(5), admission.lock())
            .await
            .unwrap();
        assert!(before != profile.traits(Some("Example")));
    }
    assert_eq!(
        tokio::time::timeout(Duration::from_secs(5), cleanup)
            .await
            .unwrap()
            .unwrap(),
        2
    );
}

#[cfg(feature = "analytics")]
#[test]
fn cloud_identity_supplies_traits_only_from_verified_browser_and_restoration_responses() {
    let mut fixture = Fixture::new();
    let (send, receive) = std::sync::mpsc::channel();
    let observe = move |change: engine::IdentityChange<'_>| {
        if let engine::IdentityChange::Resolved(_, _, traits) = change {
            send.send(traits).unwrap();
        }
    };
    fixture.engine = fixture.reopen().with_identity_observer(observe.clone());
    let (_, _listener, attempt) = fixture.engine.begin(100, 0).unwrap();
    complete_browser_return(
        &mut fixture.engine,
        &attempt,
        auth::Callback::Code("synthetic-code".into()),
        101,
        || true,
        |_| {},
    );
    let expected = crate::analytics::identify::Profile::default().traits(Some("Example"));
    assert!(receive.try_recv().unwrap().as_ref() == Some(&expected));
    fixture.engine = fixture.reopen().with_identity_observer(observe);
    fixture.engine.restore_identity();
    assert!(receive.try_recv().unwrap().is_none());
    fixture.engine.refresh(102, || true).unwrap();
    assert!(receive.try_recv().unwrap().as_ref() == Some(&expected));
    fixture.engine.refresh(103, || true).unwrap();
    assert!(receive.try_recv().unwrap().is_none());
}

#[test]
fn cloud_identity_only_marks_committed_browser_sign_in_interactive() {
    let mut fixture = Fixture::new();
    let events = observe(&mut fixture);
    let (_, _listener, attempt) = fixture.engine.begin(100, 0).unwrap();
    complete_browser_return(
        &mut fixture.engine,
        &attempt,
        auth::Callback::Code("synthetic-code".into()),
        101,
        || true,
        |_| assert!(events.try_recv().is_err()),
    );
    assert_eq!(
        events.try_recv().unwrap(),
        Event::Resolved(Some(session().user.id), true)
    );
    let attempt = begin_session_access_update(&mut fixture);
    offer_session_access_update(&fixture, "synthetic-user");
    assert!(complete_browser_return(
        &mut fixture.engine,
        &attempt,
        auth::Callback::Code("synthetic-upgrade".into()),
        103,
        || true,
        |_| panic!("upgrade is not a sign-in"),
    ));
    fixture.engine.wait_remote_logout();
    fixture.engine.refresh(200, || true).unwrap();
    let reconciles: Vec<_> = events.try_iter().collect();
    assert!(!reconciles.is_empty());
    assert!(
        reconciles
            .iter()
            .all(|event| *event == Event::Resolved(Some(session().user.id), false))
    );
    fixture.engine.sign_out().unwrap();
    assert_eq!(events.try_recv().unwrap(), Event::Resolved(None, false));
}

#[test]
fn cloud_identity_ignores_stale_cancelled_and_unsaved_browser_returns() {
    for (current, callback, fail_write) in [
        (false, auth::Callback::Code("stale".into()), false),
        (true, auth::Callback::Cancelled, false),
        (true, auth::Callback::Code("unsaved".into()), true),
    ] {
        let mut fixture = Fixture::new();
        let events = observe(&mut fixture);
        let (_, _listener, attempt) = fixture.engine.begin(100, 0).unwrap();
        fixture
            .vault
            .fail_write
            .store(fail_write, Ordering::Release);
        complete_browser_return(
            &mut fixture.engine,
            &attempt,
            callback,
            101,
            || current,
            |_| {},
        );
        assert!(fixture.engine.session().is_none());
        assert!(events.try_recv().is_err());
    }
}

#[test]
fn cloud_identity_restores_offline_without_live_access_and_retires_on_rejection() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let events = observe(&mut fixture);
    fixture.engine = fixture.engine.with_clock(|| 1_000);
    fixture.engine.restore_identity();
    assert_eq!(
        events.try_recv().unwrap(),
        Event::Resolved(Some(session().user.id), false)
    );
    assert!(fixture.engine.session().is_none());
    assert_eq!(fixture.transport.calls.load(Ordering::Acquire), 1);
    fixture
        .transport
        .fail_before_send
        .store(true, Ordering::Release);
    assert_eq!(
        fixture.engine.refresh(1_000, || true),
        Err(Failure::Offline)
    );
    assert_eq!(
        events.try_recv().unwrap(),
        Event::Resolved(Some(session().user.id), false)
    );
    fixture
        .transport
        .fail_before_send
        .store(false, Ordering::Release);
    fixture
        .transport
        .fail_exchange
        .store(true, Ordering::Release);
    assert_eq!(
        fixture.engine.refresh(1_500, || true),
        Err(Failure::Offline)
    );
    assert_eq!(
        events.try_recv().unwrap(),
        Event::Resolved(Some(session().user.id), false)
    );
    fixture
        .transport
        .fail_exchange
        .store(false, Ordering::Release);
    *fixture.transport.exchange_failure.lock().unwrap() = Some(Failure::Rejected);
    assert_eq!(
        fixture.engine.refresh(2_000, || true),
        Err(Failure::ReauthRequired)
    );
    assert_eq!(events.try_recv().unwrap(), Event::Resolved(None, false));
    fixture.engine.restore_identity();
    assert_eq!(events.try_recv().unwrap(), Event::Resolved(None, false));
}

#[test]
fn cloud_identity_pauses_during_vault_and_state_failures_then_recovers() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let events = observe(&mut fixture);
    let bound = Event::Resolved(Some(session().user.id), false);
    fixture.vault.fail_read.store(true, Ordering::Release);
    fixture.engine.restore_identity();
    assert_eq!(events.try_recv().unwrap(), Event::Uncertain);
    fixture.vault.fail_read.store(false, Ordering::Release);
    fixture.engine.restore_identity();
    assert_eq!(events.try_recv().unwrap(), bound);
    fixture.engine.refresh(200, || true).unwrap();
    assert_eq!(events.try_recv().unwrap(), bound);
    fixture.vault.fail_read.store(true, Ordering::Release);
    // A cached principal is not proof that the vault is still readable.
    for _ in 0..2 {
        assert_eq!(fixture.engine.refresh(300, || true), Err(Failure::Offline));
        assert_eq!(events.try_recv().unwrap(), Event::Uncertain);
    }
    fixture.vault.fail_read.store(false, Ordering::Release);
    fixture.engine.refresh(400, || true).unwrap();
    assert_eq!(events.try_recv().unwrap(), bound);

    let marker = fixture.directory.path().join("cloud/auth/state.json");
    let saved = std::fs::read(&marker).unwrap();
    std::fs::write(&marker, b"{torn").unwrap();
    fixture.engine.restore_identity();
    assert_eq!(events.try_recv().unwrap(), Event::Uncertain);
    assert_eq!(
        fixture.engine.refresh(401, || true),
        Err(Failure::CredentialFailed)
    );
    assert_eq!(events.try_recv().unwrap(), Event::Uncertain);
    std::fs::write(&marker, saved).unwrap();
    fixture.engine.refresh(500, || true).unwrap();
    assert_eq!(events.try_recv().unwrap(), bound);
}

#[test]
fn cloud_identity_requires_the_committed_epoch_and_a_readable_unexpired_grant() {
    let mut fixture = Fixture::new();
    fixture.sign_in();
    let events = observe(&mut fixture);
    let saved = fixture.vault.read().unwrap().unwrap();
    for change in [
        (|c: &mut Credential| c.logout_only = true) as fn(&mut Credential),
        |c| c.epoch.push('x'),
        |c| c.session.expires_at = 100,
        |c| c.issuer = "https://other.example".into(),
        |c| c.refresh_token.clear(),
    ] {
        let mut invalid = saved.clone();
        change(&mut invalid);
        fixture.vault.write(Some(&invalid)).unwrap();
        fixture.engine.restore_identity();
        assert_eq!(events.try_recv().unwrap(), Event::Resolved(None, false));
    }
    let mut staged = saved.clone();
    staged.epoch.push('x');
    staged.session.user.id = "not-committed".into();
    staged.replacement = Some(auth::ReplacementCredential {
        epoch: saved.epoch.clone(),
        refresh_token: saved.refresh_token.clone(),
        session: saved.session.clone(),
    });
    fixture.vault.write(Some(&staged)).unwrap();
    fixture.engine.restore_identity();
    assert_eq!(
        events.try_recv().unwrap(),
        Event::Resolved(Some(session().user.id), false)
    );
    fixture.vault.write(Some(&saved)).unwrap();
    fixture.engine.refresh(200, || true).unwrap();
    assert_eq!(
        events.try_recv().unwrap(),
        Event::Resolved(Some(session().user.id), false)
    );
}
