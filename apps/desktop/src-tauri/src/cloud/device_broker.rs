//! Give the same-user CLI a read-only token for the current Desktop connection.
//! Full device proof and refresh stay in Desktop.

mod socket;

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

/// Start the broker without delaying Desktop startup. If the socket is not safe
/// or cannot bind, the CLI stays local and Desktop Cloud still works.
pub(super) fn start(app: tauri::AppHandle, directory: PathBuf) {
    tauri::async_runtime::spawn(async move {
        let Ok(Ok((listener, owner))) =
            tokio::task::spawn_blocking(move || socket::bind(&directory)).await
        else {
            return;
        };
        let Ok(listener) = tokio::net::UnixListener::from_std(listener) else {
            return;
        };
        let _owner = owner;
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
pub(super) fn serve_test_engine(
    directory: &std::path::Path,
    engine: super::engine::Engine,
) -> tokio::task::JoinHandle<()> {
    let (listener, lock) = socket::bind(directory).unwrap();
    let listener = tokio::net::UnixListener::from_std(listener).unwrap();
    let generation = engine.generation;
    let engine = std::sync::Arc::new(std::sync::Mutex::new(engine));
    tokio::spawn(async move {
        let _lock = lock;
        socket::serve(
            listener,
            move |scope| {
                let engine = engine.clone();
                async move {
                    tokio::task::spawn_blocking(move || {
                        read_reply(
                            &mut SharedEngine::new(&engine, generation),
                            generation,
                            scope,
                            &|| true,
                            |_| (),
                        )
                        .unwrap()
                    })
                    .await
                    .unwrap()
                }
            },
            move |current| generation == current,
        )
        .await;
    })
}
