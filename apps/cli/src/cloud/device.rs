//! Read the current device connection from Desktop's same-user broker.

use serde::Deserialize;
use uuid::Uuid;

use crate::config::Config;

#[cfg(windows)]
mod windows;

pub(super) enum ReadScope {
    Sessions,
    AuthorSearch,
    Members,
}

#[cfg(any(unix, windows))]
#[derive(Deserialize)]
#[serde(untagged)]
enum DeviceReply {
    Connected(Connection),
    Unavailable { status: BrokerStatus },
}

#[cfg(any(unix, windows))]
#[derive(Deserialize)]
#[serde(rename_all = "snake_case")]
enum BrokerStatus {
    Unavailable,
    UpdateRequired,
    NotConnected,
    ReauthRequired,
    AccessDenied,
}

/// Read-only proof. The app alone owns the full connection and token rotation.
#[derive(Deserialize)]
pub(super) struct Connection {
    pub origin: String,
    pub read_token: String,
    pub personal_workspace_id: Uuid,
}

#[cfg(any(unix, windows))]
const UNAVAILABLE: &str = "could not read the local device connection";

#[cfg(unix)]
async fn connect(data: &std::path::Path) -> Result<Option<tokio::net::UnixStream>, String> {
    use std::io::ErrorKind;
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    use tokio::net::UnixStream;

    let path = data.join("cloud-device.sock");
    let socket = match tokio::fs::symlink_metadata(&path).await {
        Ok(metadata) => metadata,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNAVAILABLE.into()),
    };
    let directory = tokio::fs::symlink_metadata(data)
        .await
        .map_err(|_| UNAVAILABLE)?;
    // SAFETY: geteuid takes no arguments and reads the current process identity.
    let user = unsafe { libc::geteuid() };
    if !directory.is_dir()
        || directory.uid() != user
        || directory.mode() & 0o022 != 0
        || !socket.file_type().is_socket()
        || socket.uid() != user
        || socket.mode() & 0o077 != 0
        || tokio::fs::canonicalize(data)
            .await
            .map_err(|_| UNAVAILABLE)?
            != data
    {
        return Err(UNAVAILABLE.into());
    }

    let stream = match UnixStream::connect(path).await {
        Ok(stream) => stream,
        Err(error) if error.kind() == ErrorKind::ConnectionRefused => return Ok(None),
        Err(_) => return Err(UNAVAILABLE.into()),
    };
    if stream.peer_cred().map_err(|_| UNAVAILABLE)?.uid() != user {
        return Err(UNAVAILABLE.into());
    }
    Ok(Some(stream))
}

#[cfg(any(unix, windows))]
pub(super) async fn current(
    config: &Config,
    scope: ReadScope,
) -> Result<Option<Connection>, String> {
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    #[cfg(windows)]
    use windows::connect;

    let Some(data) = config.data_root.clone().or_else(dirs::data_dir) else {
        return Ok(None);
    };
    let data = data.join(&config.app_identifier);
    // Desktop may need to refresh and verify a saved connection before replying.
    tokio::time::timeout(Duration::from_secs(55), async {
        let Some(mut stream) = connect(&data).await? else {
            return Ok(None);
        };
        stream
            .write_all(match scope {
                ReadScope::Sessions => b"device-read-session-v1\n",
                ReadScope::AuthorSearch => b"device-read-authors-v1\n",
                ReadScope::Members => b"device-read-members-v1\n",
            })
            .await
            .map_err(|_| UNAVAILABLE)?;
        let mut reply = Vec::new();
        stream
            .take(32 * 1024 + 1)
            .read_to_end(&mut reply)
            .await
            .map_err(|_| UNAVAILABLE)?;
        if reply.len() > 32 * 1024 {
            return Err(UNAVAILABLE.into());
        }
        match serde_json::from_slice(&reply).map_err(|_| UNAVAILABLE)? {
            DeviceReply::Connected(connection) => Ok(Some(connection)),
            DeviceReply::Unavailable {
                status: BrokerStatus::UpdateRequired,
            } => Err(super::UPDATE_REQUIRED.into()),
            DeviceReply::Unavailable {
                status: BrokerStatus::ReauthRequired,
            } => Err(format!("reauth_required: {}", super::SIGN_IN_GUIDANCE)),
            DeviceReply::Unavailable {
                status: BrokerStatus::NotConnected,
            } => Ok(None),
            DeviceReply::Unavailable {
                status: BrokerStatus::Unavailable,
            } => Err(
                "temporarily_unavailable: Desktop could not verify Cloud access; try again".into(),
            ),
            DeviceReply::Unavailable {
                status: BrokerStatus::AccessDenied,
            } => Err("access_denied: Cloud access denied".into()),
        }
    })
    .await
    .map_err(|_| UNAVAILABLE)?
}

#[cfg(not(any(unix, windows)))]
pub(super) async fn current(
    _config: &Config,
    _scope: ReadScope,
) -> Result<Option<Connection>, String> {
    Ok(None)
}
