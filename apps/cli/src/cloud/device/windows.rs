//! Connect only to a local pipe owned and served by the current Windows user.

use super::UNAVAILABLE;
use sha2::{Digest, Sha256};
use std::{
    fmt::Write,
    io::ErrorKind,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
    ptr::null_mut,
    time::Duration,
};
use tokio::net::windows::named_pipe::{ClientOptions, NamedPipeClient};
use windows_sys::Win32::{
    Foundation::{ERROR_PIPE_BUSY, HANDLE, LocalFree},
    Security::{
        Authorization::{GetSecurityInfo, SE_FILE_OBJECT},
        GetLengthSid, GetTokenInformation, OWNER_SECURITY_INFORMATION, PSID, SECURITY_MAX_SID_SIZE,
        TOKEN_QUERY, TOKEN_USER, TokenUser,
    },
    Storage::FileSystem::SECURITY_IDENTIFICATION,
    System::{
        Pipes::GetNamedPipeServerProcessId,
        Threading::{
            GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
        },
    },
};

fn pipe_name(directory: &Path) -> String {
    // Hash the canonical UTF-16 path so a profile cannot select a remote pipe.
    let path: Vec<_> = directory
        .as_os_str()
        .encode_wide()
        .flat_map(u16::to_le_bytes)
        .collect();
    let mut name = String::from(r"\\.\pipe\antiburn-cloud-device-");
    for byte in Sha256::digest(path) {
        write!(name, "{byte:02x}").expect("writing to a string cannot fail");
    }
    name
}

pub(super) async fn connect(data: &Path) -> Result<Option<NamedPipeClient>, String> {
    let directory = match tokio::fs::canonicalize(data).await {
        Ok(directory) => directory,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(UNAVAILABLE.into()),
    };
    let name = pipe_name(&directory);
    loop {
        match ClientOptions::new()
            .security_qos_flags(SECURITY_IDENTIFICATION)
            .open(&name)
        {
            Ok(pipe) => {
                let server = server_user(&pipe).ok_or(UNAVAILABLE)?;
                let owner = pipe_owner(&pipe).ok_or(UNAVAILABLE)?;
                return verify_peer(pipe, &owner, &server).map(Some);
            }
            Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
            Err(error) if error.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                // Desktop creates the next instance after accepting the previous client.
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            _ => return Err(UNAVAILABLE.into()),
        }
    }
}

/// Only release the stream to the request writer after both checks pass.
/// A process ID alone can refer to a different process after a restart.
fn verify_peer(
    pipe: NamedPipeClient,
    owner: &[u8],
    server: &[u8],
) -> Result<NamedPipeClient, String> {
    // SAFETY: The pseudo-handle refers to this process.
    let user = process_user(unsafe { GetCurrentProcess() }).ok_or(UNAVAILABLE)?;
    if user != owner || user != server {
        return Err(UNAVAILABLE.into());
    }
    Ok(pipe)
}

fn server_user(pipe: &NamedPipeClient) -> Option<Vec<u8>> {
    let mut pid = 0;
    let handle = pipe.as_raw_handle();
    // SAFETY: The pipe stays open while Windows reads its server process ID.
    if unsafe { GetNamedPipeServerProcessId(handle, &mut pid) } == 0 {
        return None;
    }
    // SAFETY: OpenProcess returns a new handle or null.
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if process.is_null() {
        return None;
    }
    let process = unsafe { OwnedHandle::from_raw_handle(process) };
    process_user(process.as_raw_handle())
}

fn pipe_owner(pipe: &NamedPipeClient) -> Option<Vec<u8>> {
    let mut owner = null_mut();
    let mut descriptor = null_mut();
    // SAFETY: Windows stores the owner SID in the returned descriptor.
    if unsafe {
        GetSecurityInfo(
            pipe.as_raw_handle(),
            SE_FILE_OBJECT,
            OWNER_SECURITY_INFORMATION,
            &mut owner,
            null_mut(),
            null_mut(),
            null_mut(),
            &mut descriptor,
        )
    } != 0
    {
        return None;
    }
    // SAFETY: The descriptor owns the SID until LocalFree.
    let sid = (!owner.is_null()).then(|| unsafe { copy_sid(owner) });
    // SAFETY: GetSecurityInfo allocates the descriptor with LocalAlloc.
    unsafe { LocalFree(descriptor) };
    sid
}

fn process_user(process: HANDLE) -> Option<Vec<u8>> {
    let mut token = null_mut();
    // SAFETY: Both callers supply a live process handle. The token is a new handle.
    if unsafe { OpenProcessToken(process, TOKEN_QUERY, &mut token) } == 0 {
        return None;
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    const SIZE: usize = size_of::<TOKEN_USER>() + SECURITY_MAX_SID_SIZE as usize;
    let mut buffer = [0usize; SIZE.div_ceil(size_of::<usize>())];
    let mut length = 0;
    // SAFETY: The aligned buffer holds TOKEN_USER and the largest Windows SID.
    // Copy the SID before the buffer goes out of scope.
    unsafe {
        if GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            SIZE as u32,
            &mut length,
        ) == 0
        {
            return None;
        }
        Some(copy_sid((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid))
    }
}

/// The caller must supply a valid Windows SID for the duration of the copy.
unsafe fn copy_sid(sid: PSID) -> Vec<u8> {
    // SAFETY: GetLengthSid includes all subauthorities in the binary SID.
    unsafe { std::slice::from_raw_parts(sid.cast(), GetLengthSid(sid) as usize).to_vec() }
}

#[cfg(test)]
#[path = "tests/windows_tests.rs"]
mod tests;

#[cfg(all(test, debug_assertions))]
#[path = "tests/windows_uploads_integration_tests.rs"]
mod uploads_tests;
