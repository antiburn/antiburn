//! Explicit current-user ACLs for files that contain Cloud data.

use std::ffi::c_void;
use std::fs::File;
use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::ptr::{addr_of, null_mut};
use windows_sys::Win32::{
    Foundation::LocalFree,
    Security::{
        ACCESS_ALLOWED_ACE, ACE_HEADER,
        Authorization::{
            ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW,
            GetSecurityInfo, SDDL_REVISION_1, SE_FILE_OBJECT,
        },
        CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid, GetAce,
        GetSecurityDescriptorControl, GetTokenInformation, IsWellKnownSid, OBJECT_INHERIT_ACE,
        OWNER_SECURITY_INFORMATION, SE_DACL_PROTECTED, TOKEN_QUERY, TOKEN_USER, TokenUser,
        WinBuiltinAdministratorsSid, WinLocalSystemSid,
    },
    Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, FILE_ALL_ACCESS, GetFileInformationByHandle,
    },
    System::Threading::{GetCurrentProcess, OpenProcessToken},
};

/// Release Windows-allocated ACLs and SID strings.
struct LocalAllocation(*mut c_void);

impl Drop for LocalAllocation {
    fn drop(&mut self) {
        // SAFETY: each API that returns the pointer allocates it with LocalAlloc.
        unsafe { LocalFree(self.0) };
    }
}

/// The spool requires one explicit full-access entry for the current user.
/// This also prevents new children from inheriting access from a shared parent.
pub(super) struct PrivatePolicy {
    descriptor: LocalAllocation,
    token_user: Vec<usize>,
    directory: bool,
}

impl PrivatePolicy {
    pub(super) fn new(directory: bool) -> io::Result<Self> {
        let token_user = current_user()?;
        let mut sid_text = null_mut();
        // SAFETY: token_user retains the SID and the API writes an allocated string.
        if unsafe { ConvertSidToStringSidW(user_sid(&token_user), &mut sid_text) } == 0 {
            return Err(io::Error::last_os_error());
        }
        let sid_text = LocalAllocation(sid_text.cast());
        let sid_ptr = sid_text.0.cast::<u16>();
        // SAFETY: ConvertSidToStringSidW returns a terminated UTF-16 string.
        let sid: Vec<_> = unsafe { (0..).map(|index| *sid_ptr.add(index)) }
            .take_while(|unit| *unit != 0)
            .collect();
        let sid = String::from_utf16(&sid).map_err(io::Error::other)?;
        let flags = if directory { "OICI" } else { "" };
        let sddl: Vec<_> = format!("O:{sid}D:P(A;{flags};FA;;;{sid})")
            .encode_utf16()
            .chain(Some(0))
            .collect();
        let mut descriptor = null_mut();
        // SAFETY: sddl is terminated and the API writes an allocated descriptor.
        if unsafe {
            ConvertStringSecurityDescriptorToSecurityDescriptorW(
                sddl.as_ptr(),
                SDDL_REVISION_1,
                &mut descriptor,
                null_mut(),
            )
        } == 0
        {
            return Err(io::Error::last_os_error());
        }
        Ok(Self {
            descriptor: LocalAllocation(descriptor),
            token_user,
            directory,
        })
    }

    pub(super) fn descriptor(&self) -> *mut c_void {
        self.descriptor.0
    }

    /// Read policy from the opened object. Never trust a separate path lookup.
    pub(super) fn verify(&self, file: &File, profile_acl: bool) -> io::Result<()> {
        let mut owner = null_mut();
        let mut dacl = null_mut();
        let mut descriptor = null_mut();
        // SAFETY: file owns the handle. The descriptor owns the returned SID and DACL.
        let status = unsafe {
            GetSecurityInfo(
                file.as_raw_handle(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION | DACL_SECURITY_INFORMATION,
                &mut owner,
                null_mut(),
                &mut dacl,
                null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return Err(io::Error::from_raw_os_error(status as i32));
        }
        let descriptor = LocalAllocation(descriptor);
        let user = user_sid(&self.token_user);
        let mut control = 0;
        let mut revision = 0;
        if unsafe { GetSecurityDescriptorControl(descriptor.0, &mut control, &mut revision) } == 0 {
            return Err(io::Error::last_os_error());
        }
        if owner.is_null()
            || unsafe { EqualSid(owner, user) } == 0
            || dacl.is_null()
            || (!profile_acl
                && (control & SE_DACL_PROTECTED == 0 || unsafe { (*dacl).AceCount } != 1))
        {
            return Err(unprivate());
        }
        let flags = if self.directory {
            OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE
        } else {
            0
        };
        for index in 0..u32::from(unsafe { (*dacl).AceCount }) {
            let mut ace = null_mut();
            if unsafe { GetAce(dacl, index, &mut ace) } == 0 {
                return Err(io::Error::last_os_error());
            }
            let header = unsafe { &*ace.cast::<ACE_HEADER>() };
            // A deny entry grants no access. Existing app data can inherit such entries.
            if profile_acl && header.AceType == 1 {
                continue;
            }
            if header.AceType != 0 {
                return Err(unprivate());
            }
            let allowed = unsafe { &*ace.cast::<ACCESS_ALLOWED_ACE>() };
            let sid = addr_of!(allowed.SidStart).cast_mut().cast();
            let mine = unsafe { EqualSid(sid, user) } != 0;
            if profile_acl {
                let system = unsafe { IsWellKnownSid(sid, WinLocalSystemSid) } != 0;
                let admins = unsafe { IsWellKnownSid(sid, WinBuiltinAdministratorsSid) } != 0;
                if !mine && !system && !admins {
                    return Err(unprivate());
                }
            } else if !mine
                || allowed.Mask != FILE_ALL_ACCESS
                || u32::from(header.AceFlags) != flags
            {
                return Err(unprivate());
            }
        }
        if !self.directory {
            let mut info = BY_HANDLE_FILE_INFORMATION::default();
            if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                return Err(io::Error::last_os_error());
            }
            if info.nNumberOfLinks != 1 {
                return Err(unprivate());
            }
        }
        Ok(())
    }
}

fn unprivate() -> io::Error {
    io::Error::new(
        io::ErrorKind::PermissionDenied,
        "Windows file is not private",
    )
}

fn current_user() -> io::Result<Vec<usize>> {
    let mut token = null_mut();
    // SAFETY: this returns a new process-token handle on success.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(io::Error::last_os_error());
    }
    let token = unsafe { OwnedHandle::from_raw_handle(token) };
    let mut length = 0;
    unsafe { GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut length) };
    if length < size_of::<TOKEN_USER>() as u32 || length > 65_536 {
        return Err(io::Error::last_os_error());
    }
    let mut buffer = vec![0usize; (length as usize).div_ceil(size_of::<usize>())];
    if unsafe {
        GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            buffer.as_mut_ptr().cast(),
            length,
            &mut length,
        )
    } == 0
    {
        return Err(io::Error::last_os_error());
    }
    Ok(buffer)
}

fn user_sid(token_user: &[usize]) -> *mut c_void {
    // SAFETY: current_user initializes a TOKEN_USER at the start of the buffer.
    unsafe { (*token_user.as_ptr().cast::<TOKEN_USER>()).User.Sid }
}
