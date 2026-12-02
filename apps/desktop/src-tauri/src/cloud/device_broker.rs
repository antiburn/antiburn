//! Give the same-user CLI a read-only token for the current Desktop connection.
//! Full device proof and refresh stay in Desktop.

mod socket;

use super::{
    Controller, emit_snapshot,
    engine::{RequestAuthority, SharedEngine},
    snapshot,
};
use socket::DeviceSession;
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
                move || load_session(app.clone())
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
async fn load_session(app: tauri::AppHandle) -> Option<(u64, DeviceSession)> {
    let generation = account_generation(&app);
    let work = app.state::<Controller>().reads.clone();
    work.run(move || {
        let controller = app.state::<Controller>();
        let mut engine = SharedEngine::new(&controller.engine, generation);
        let current = || account_generation(&app) == generation;

        let result = engine.cli_device_session(&current);
        let signed_in = engine
            .with_engine(|engine| {
                emit_snapshot(&app, snapshot(&app, engine));
                engine.generation == generation && engine.session().is_some()
            })
            .map_err(|_| "Cloud is unavailable.")?;
        if !current() || !signed_in {
            return Ok(None);
        }
        Ok(result
            .ok()
            .map(|(origin, read_token, personal_workspace_id)| {
                (
                    generation,
                    DeviceSession {
                        origin,
                        read_token,
                        personal_workspace_id,
                    },
                )
            }))
    })
    .await
    .ok()
    .flatten()
}
