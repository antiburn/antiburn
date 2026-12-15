//! Give the same-user CLI a read-only token for the current Desktop connection.
//! Full device proof and refresh stay in Desktop.

mod socket;
#[cfg(windows)]
mod windows;
#[cfg(all(windows, test))]
pub(super) use windows::test_client;

use super::{
    Controller, emit_snapshot,
    engine::{RequestAuthority, SharedEngine},
    snapshot,
};
use socket::{BrokerReply, DeviceSession};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ReadScope {
    Sessions,
    AuthorSearch,
    Members,
}

use std::{path::PathBuf, sync::atomic::Ordering};
use tauri::Manager;

/// Start the broker without delaying Desktop startup. If the endpoint is not safe
/// or cannot bind, the CLI stays local and Desktop Cloud still works.
pub(super) fn start(app: tauri::AppHandle, directory: PathBuf) {
    tauri::async_runtime::spawn(async move {
        #[cfg(unix)]
        let Ok(Ok((listener, _owner))) =
            tokio::task::spawn_blocking(move || socket::bind(&directory)).await
        else {
            return;
        };
        #[cfg(unix)]
        let Ok(listener) = tokio::net::UnixListener::from_std(listener) else {
            return;
        };
        #[cfg(windows)]
        let Ok(Ok(listener)) =
            tokio::task::spawn_blocking(move || windows::Listener::bind(&directory)).await
        else {
            return;
        };
        socket::serve(
            listener,
            {
                let app = app.clone();
                move |scope| load_session(app.clone(), scope)
            },
            move |generation| account_generation(&app) == generation,
        )
        .await;
    });
}

fn account_generation(app: &tauri::AppHandle) -> u64 {
    app.state::<Controller>()
        .account_generation
        .load(Ordering::Acquire)
}

/// Fetch the read token without delaying other Cloud work. Carry the account
/// generation out so the socket can reject a late response.
async fn load_session(app: tauri::AppHandle, scope: ReadScope) -> Option<(u64, BrokerReply)> {
    let generation = account_generation(&app);
    let work = app.state::<Controller>().reads.clone();
    work.run(move || {
        let controller = app.state::<Controller>();
        let mut engine = SharedEngine::new(&controller.engine, generation);
        let current = || account_generation(&app) == generation;

        read_reply(&mut engine, generation, scope, &current, |engine| {
            emit_snapshot(&app, snapshot(&app, engine));
        })
        .map_err(|_| "Cloud is unavailable.".to_string())
    })
    .await
    .ok()
    .flatten()
}

/// Bind both successful tokens and errors to the connection that requested them.
fn read_reply(
    engine: &mut SharedEngine<'_>,
    generation: u64,
    scope: ReadScope,
    current: &dyn Fn() -> bool,
    notify: impl FnOnce(&super::engine::Engine),
) -> Result<Option<(u64, BrokerReply)>, super::auth::Failure> {
    let result = engine.cli_device_session(scope, current);
    engine.with_engine(|engine| {
        notify(engine);
        if !current() || engine.generation != generation {
            return None;
        }
        use super::auth::Failure;
        let reply = match result {
            Ok((origin, read_token, personal_workspace_id)) => {
                BrokerReply::Connected(DeviceSession {
                    origin,
                    read_token,
                    personal_workspace_id,
                })
            }
            Err(Failure::Unavailable)
                if engine.session().is_some_and(|session| {
                    !scope.actions().iter().all(|&action| session.allows(action))
                }) =>
            {
                BrokerReply::UpdateRequired
            }
            Err(Failure::ReauthRequired)
                if matches!(
                    engine.status,
                    super::AuthStatus::SignedOut | super::AuthStatus::Idle
                ) =>
            {
                BrokerReply::SignedOut
            }
            Err(Failure::ReauthRequired) => BrokerReply::ReauthRequired,
            Err(Failure::Rejected) => BrokerReply::AccessDenied,
            Err(_) => BrokerReply::TemporarilyUnavailable,
        };
        Some((generation, reply))
    })
}

#[cfg(all(test, debug_assertions))]
#[path = "tests/device_broker_fixture.rs"]
mod fixture;
#[cfg(all(test, debug_assertions))]
pub(super) use fixture::serve_test_engine;
