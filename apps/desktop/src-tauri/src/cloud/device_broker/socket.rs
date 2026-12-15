//! Bound local socket I/O. The transport does not read files that contain Cloud
//! credentials and does not own account state.

use super::ReadScope;
#[cfg(windows)]
use super::windows::Listener;
use serde::Serialize;
#[cfg(unix)]
use std::{
    fs::{self, File, OpenOptions, Permissions},
    os::unix::{
        fs::{FileTypeExt, MetadataExt, OpenOptionsExt, PermissionsExt},
        net::{SocketAddr, UnixListener as StdUnixListener},
    },
    path::Path,
};
use std::{
    future::Future,
    io::{self, ErrorKind},
    time::Duration,
};
#[cfg(unix)]
use tokio::net::{UnixListener, UnixStream};
#[cfg(unix)]
type Listener = UnixListener;
#[cfg(unix)]
type Stream = UnixStream;
#[cfg(windows)]
use tokio::net::windows::named_pipe::NamedPipeServer as Stream;
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    task::JoinSet,
    time::timeout,
};

#[cfg(unix)]
const SOCKET_NAME: &str = "cloud-device.sock";
#[cfg(unix)]
const OWNER_FILE: &str = ".cloud-device.lock";
const REQUEST: &[u8] = b"device-read-session-v1\n";
const AUTHOR_REQUEST: &[u8; REQUEST.len()] = b"device-read-authors-v1\n";
const MEMBER_REQUEST: &[u8; REQUEST.len()] = b"device-read-members-v1\n";
const UNAVAILABLE: &[u8] = b"{\"status\":\"unavailable\"}\n";
const MAX_RESPONSE: usize = 32 * 1024;
const MAX_CONNECTIONS: usize = 8;
const IO_DEADLINE: Duration = Duration::from_secs(2);
// Restore can exchange proof and verify the session before getting a read token.
const SESSION_DEADLINE: Duration = Duration::from_secs(50);

pub(super) enum BrokerReply {
    Connected(DeviceSession),
    UpdateRequired,
    SignedOut,
    ReauthRequired,
    AccessDenied,
    TemporarilyUnavailable,
}

/// Private wire fields. The access token is read-only. Never log it or send it
/// to a renderer.
#[derive(Serialize)]
pub(super) struct DeviceSession {
    pub(super) origin: String,
    pub(super) read_token: String,
    pub(super) personal_workspace_id: String,
}

#[cfg(unix)]
fn effective_uid() -> u32 {
    // SAFETY: geteuid has no arguments and does not modify memory.
    unsafe { libc::geteuid() }
}

/// Bind in the app's own directory on a blocking worker. Keep the returned
/// owner file open for the listener's lifetime so a second process cannot
/// remove a live socket. An owned stale socket is removed on the next start.
#[cfg(unix)]
pub(super) fn bind(directory: &Path) -> io::Result<(StdUnixListener, File)> {
    let path = directory.join(SOCKET_NAME);
    let address = SocketAddr::from_pathname(&path)?;
    let denied = || io::Error::from(ErrorKind::PermissionDenied);
    let uid = effective_uid();
    let app_directory = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW)
        .open(directory)?;
    let metadata = app_directory.metadata()?;
    if metadata.uid() != uid || metadata.mode() & 0o022 != 0 {
        return Err(denied());
    }
    let owner = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(directory.join(OWNER_FILE))?;
    let metadata = owner.metadata()?;
    if !metadata.is_file()
        || metadata.uid() != uid
        || metadata.nlink() != 1
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(denied());
    }
    owner.try_lock().map_err(io::Error::from)?;

    match fs::symlink_metadata(&path) {
        Ok(metadata)
            if metadata.file_type().is_socket()
                && metadata.uid() == uid
                && metadata.nlink() == 1 =>
        {
            fs::remove_file(&path)?;
        }
        Ok(_) => return Err(denied()),
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(error),
    }
    let listener = StdUnixListener::bind_addr(&address)?;
    fs::set_permissions(&path, Permissions::from_mode(0o600))?;
    let metadata = fs::symlink_metadata(&path)?;
    if !metadata.file_type().is_socket()
        || metadata.uid() != uid
        || metadata.nlink() != 1
        || metadata.mode() & 0o777 != 0o600
    {
        return Err(denied());
    }
    listener.set_nonblocking(true)?;
    Ok((listener, owner))
}

/// Admit only peers whose OS credential matches Desktop's effective user.
/// Limit the number of socket tasks independently of Cloud work admission.
pub(super) async fn serve<Load, Session, Current>(
    listener: Listener,
    load_session: Load,
    current: Current,
) where
    Load: FnOnce(ReadScope) -> Session + Clone + Send + 'static,
    Session: Future<Output = Option<(u64, BrokerReply)>> + Send + 'static,
    Current: Fn(u64) -> bool + Clone + Send + 'static,
{
    #[cfg(windows)]
    let mut listener = listener;
    let mut connections = JoinSet::new();
    loop {
        tokio::select! {
            _ = connections.join_next(), if !connections.is_empty() => {}
            connection = listener.accept(), if connections.len() < MAX_CONNECTIONS => {
                let Ok(connection) = connection else {
                    return;
                };
                #[cfg(unix)]
                let (stream, _) = connection;
                #[cfg(unix)]
                if !stream.peer_cred().is_ok_and(|peer| peer.uid() == effective_uid()) {
                    continue;
                }
                #[cfg(windows)]
                let Some(stream) = connection else { continue };
                connections.spawn(reply(stream, load_session.clone(), current.clone()));
            }
        }
    }
}

/// Read only the fixed request. Do not use a client-provided origin or workspace
/// ID and never start Cloud work for an invalid or partial request.
async fn reply<Session>(
    mut stream: Stream,
    load_session: impl FnOnce(ReadScope) -> Session,
    current: impl Fn(u64) -> bool,
) where
    Session: Future<Output = Option<(u64, BrokerReply)>>,
{
    let mut request = [0; REQUEST.len()];
    if !matches!(
        timeout(IO_DEADLINE, stream.read_exact(&mut request)).await,
        Ok(Ok(_))
    ) {
        return;
    }
    let scope = match request.as_slice() {
        REQUEST => Some(ReadScope::Sessions),
        bytes if bytes == AUTHOR_REQUEST => Some(ReadScope::AuthorSearch),
        bytes if bytes == MEMBER_REQUEST => Some(ReadScope::Members),
        _ => None,
    };
    let response = if let Some(scope) = scope
        && let Ok(Some((generation, session))) =
            timeout(SESSION_DEADLINE, load_session(scope)).await
        && let Some(bytes) = match session {
            BrokerReply::Connected(claim) => encode(&claim),
            BrokerReply::UpdateRequired => Some(b"{\"status\":\"update_required\"}\n".to_vec()),
            BrokerReply::ReauthRequired => Some(b"{\"status\":\"reauth_required\"}\n".to_vec()),
            BrokerReply::SignedOut => Some(b"{\"status\":\"not_connected\"}\n".to_vec()),
            BrokerReply::AccessDenied => Some(b"{\"status\":\"access_denied\"}\n".to_vec()),
            BrokerReply::TemporarilyUnavailable => Some(UNAVAILABLE.to_vec()),
        } {
        Some((generation, bytes))
    } else {
        None
    };
    let _ = timeout(IO_DEADLINE, async move {
        if let Some((generation, bytes)) = response {
            let mut written = 0;
            while written < bytes.len() {
                stream.writable().await?;
                if !current(generation) {
                    if written != 0 {
                        return Ok(());
                    }
                    break;
                }
                match stream.try_write(&bytes[written..]) {
                    Ok(0) => return Err(io::Error::from(ErrorKind::WriteZero)),
                    Ok(size) => written += size,
                    Err(error) if error.kind() == ErrorKind::WouldBlock => continue,
                    Err(error) => return Err(error),
                }
            }
            if written == bytes.len() {
                return Ok(());
            }
        }
        stream.write_all(UNAVAILABLE).await
    })
    .await;
}

/// Serialize directly into a capped buffer. Never send a truncated claim.
fn encode(session: &DeviceSession) -> Option<Vec<u8>> {
    struct BoundedResponse(Vec<u8>);

    impl io::Write for BoundedResponse {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            if bytes.len() >= MAX_RESPONSE - self.0.len() {
                return Err(io::Error::from(ErrorKind::InvalidData));
            }
            self.0.extend_from_slice(bytes);
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    let mut response = BoundedResponse(Vec::new());
    serde_json::to_writer(&mut response, session).ok()?;
    response.0.push(b'\n');
    Some(response.0)
}

#[cfg(test)]
#[path = "../tests/device_broker_tests.rs"]
mod tests;
