//! Local named pipe for one Desktop profile. The kernel checks the user ACL
//! before a client connects. Check the client process again before issuing proof.

use sha2::{Digest, Sha256};
use std::{
    ffi::CStr,
    fmt::Write,
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
};
use tokio::net::windows::named_pipe::{NamedPipeServer, ServerOptions};
use windows_sys::Win32::{
    Foundation::{ERROR_BROKEN_PIPE, ERROR_NO_DATA, ERROR_PIPE_NOT_CONNECTED, HANDLE, LocalFree},
    Security::{
        Authorization::{
            ConvertSidToStringSidA, ConvertStringSecurityDescriptorToSecurityDescriptorA,
            SDDL_REVISION_1,
        },
        GetTokenInformation, SECURITY_ATTRIBUTES, SECURITY_MAX_SID_SIZE, TOKEN_QUERY, TOKEN_USER,
        TokenUser,
    },
    System::{
        Pipes::GetNamedPipeClientProcessId,
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

pub(super) struct Listener {
    name: String,
    user: String,
    pending: NamedPipeServer,
}

/// The CLI hashes the same canonical UTF-16 path.
fn pipe_name(directory: &Path) -> io::Result<String> {
    let path: Vec<_> = directory
        .canonicalize()?
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut name = String::from(r"\\.\pipe\antiburn-cloud-device-");
    for byte in Sha256::digest(path) {
        write!(name, "{byte:02x}").expect("writing to a string cannot fail");
    }
    Ok(name)
}

#[cfg(test)]
pub(in crate::cloud) fn test_client(
    directory: &Path,
) -> tokio::net::windows::named_pipe::NamedPipeClient {
    tokio::net::windows::named_pipe::ClientOptions::new()
        .open(pipe_name(directory).unwrap())
        .unwrap()
}

impl Listener {
    /// Call on a blocking worker to resolve the profile directory.
    pub(super) fn bind(directory: &Path) -> io::Result<Self> {
        let name = pipe_name(directory)?;
        // SAFETY: The process pseudo-handle is valid for the current process.
        let user = process_user(unsafe { GetCurrentProcess() })?;
        let pending = create(&name, &user, true)?;
        Ok(Self {
            name,
            user,
            pending,
        })
    }

    /// Keep the previous instance open until the next one owns the name.
    /// A disconnected or unverifiable client must not stop the listener.
    pub(super) async fn accept(&mut self) -> io::Result<Option<NamedPipeServer>> {
        let connected = match self.pending.connect().await {
            Ok(()) => true,
            Err(error)
                if matches!(
                    error.raw_os_error().map(|code| code as u32),
                    Some(ERROR_NO_DATA | ERROR_BROKEN_PIPE | ERROR_PIPE_NOT_CONNECTED)
                ) =>
            {
                false
            }
            Err(error) => return Err(error),
        };
        let next = create(&self.name, &self.user, false)?;
        let stream = std::mem::replace(&mut self.pending, next);
        if !connected || !self.same_user_client(&stream) {
            return Ok(None);
        }
        Ok(Some(stream))
    }

    fn same_user_client(&self, stream: &NamedPipeServer) -> bool {
        let mut pid = 0;
        // SAFETY: The server owns the connected handle while Windows reads the PID.
        if unsafe { GetNamedPipeClientProcessId(stream.as_raw_handle(), &mut pid) } == 0 {
            return false;
        }
        // SAFETY: OpenProcess returns a new handle or null.
        let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
        if process.is_null() {
            return false;
        }
        let process = unsafe { OwnedHandle::from_raw_handle(process) };
        process_user(process.as_raw_handle()).is_ok_and(|sid| sid == self.user)
    }
}

/// Set the owner explicitly, even if the process defaults to a group owner.
/// The protected access list gives only this user access to the pipe.
fn create(name: &str, user: &str, first: bool) -> io::Result<NamedPipeServer> {
    let policy = format!("O:{user}D:P(A;;GA;;;{user})\0");
    let mut descriptor = null_mut();
    // SAFETY: The policy contains only ASCII SID text and ends in a null byte.
    if unsafe {
        ConvertStringSecurityDescriptorToSecurityDescriptorA(
            policy.as_ptr(),
            SDDL_REVISION_1,
            &mut descriptor,
            null_mut(),
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    let mut attributes = SECURITY_ATTRIBUTES {
        nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
        lpSecurityDescriptor: descriptor,
        bInheritHandle: 0,
    };
    // SAFETY: Windows copies the descriptor during CreateNamedPipe. Both the
    // attributes and the descriptor remain valid until that call returns.
    unsafe {
        let pipe = ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .create_with_security_attributes_raw(name, (&raw mut attributes).cast());
        LocalFree(descriptor);
        pipe
    }
}

fn process_user(process: HANDLE) -> io::Result<String> {
    let mut token = null_mut();
    // SAFETY: The caller supplies a live process handle. Windows returns a new token handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    const SIZE: usize = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
    let mut buffer = [0usize; SIZE.div_ceil(size_of::<usize>())];
    let mut length = 0;
    let mut sid = null_mut();
    // SAFETY: The aligned buffer holds TOKEN_USER and the largest Windows SID.
    // Windows allocates the terminated SID string on success.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            SIZE as u32,
            &mut length,
        ) == 0
            || ConvertSidToStringSidA((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid, &mut sid)
                == 0
        {
            return Err(io::Error::last_os_error());
        }
        let user = CStr::from_ptr(sid.cast())
            .to_str()
            .map(String::from)
            .map_err(io::Error::other);
        LocalFree(sid.cast());
        user
    }
}

#[cfg(test)]
#[path = "../tests/device_broker_windows_tests.rs"]
mod tests;
