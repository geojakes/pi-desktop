//! Who a process or a folder belongs to, on Windows.

use std::ffi::c_void;
use std::io;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::io::{AsRawHandle, AsRawSocket, FromRawHandle, OwnedHandle};
use std::path::Path;
use std::ptr::{null, null_mut};

use uds_windows::UnixStream;
use windows_sys::Win32::Foundation::{HANDLE, LocalFree};
use windows_sys::Win32::Networking::WinSock::{SOCKET, WSAIoctl};
use windows_sys::Win32::Security::Authorization::{
    ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1,
    SE_FILE_OBJECT, SetNamedSecurityInfoW,
};
use windows_sys::Win32::Security::{
    DACL_SECURITY_INFORMATION, GetSecurityDescriptorDacl, GetTokenInformation,
    PROTECTED_DACL_SECURITY_INFORMATION, TOKEN_QUERY, TOKEN_USER, TokenUser,
};
use windows_sys::Win32::System::Threading::{
    GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION,
};

/// From `afunix.h`: asks a socket for the process at its other end.
const SIO_AF_UNIX_GETPEERPID: u32 = 0x5800_0100;

fn done(result: i32) -> io::Result<()> {
    match result {
        0 => Err(io::Error::last_os_error()),
        _ => Ok(()),
    }
}

/// The user that a process runs as, such as `S-1-5-21-…-1001`.
fn user_of(process: HANDLE) -> io::Result<String> {
    // SAFETY: each call gets the room that it asks for, and what it gives is
    // looked at only if it succeeds.
    unsafe {
        let mut token = null_mut();
        done(OpenProcessToken(process, TOKEN_QUERY, &mut token))?;
        let token = OwnedHandle::from_raw_handle(token);
        // A `TOKEN_USER` and the longest id that there is. Of `u64` for the
        // alignment.
        let mut user = [0_u64; 32];
        let mut size = 0;
        done(GetTokenInformation(
            token.as_raw_handle(),
            TokenUser,
            user.as_mut_ptr().cast(),
            size_of_val(&user) as u32,
            &mut size,
        ))?;
        let id = (*user.as_ptr().cast::<TOKEN_USER>()).User.Sid;
        let mut text = null_mut();
        done(ConvertSidToStringSidW(id, &mut text))?;
        let length = (0..).take_while(|i| *text.add(*i) != 0).count();
        let id = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
        LocalFree(text.cast());
        Ok(id)
    }
}

fn own_user() -> io::Result<String> {
    // SAFETY: this only names the process.
    user_of(unsafe { GetCurrentProcess() })
}

/// Whether the process at the other end runs as this user.
pub fn is_at_other_end(stream: &UnixStream) -> bool {
    let (mut pid, mut size) = (0_u32, 0_u32);
    // SAFETY: there is room for the answer, and nothing happens later.
    let other = unsafe {
        let failed = WSAIoctl(
            stream.as_raw_socket() as SOCKET,
            SIO_AF_UNIX_GETPEERPID,
            null(),
            0,
            (&raw mut pid).cast::<c_void>(),
            size_of::<u32>() as u32,
            &mut size,
            null_mut(),
            None,
        );
        if failed != 0 {
            return false;
        }
        OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
    };
    if other.is_null() {
        return false;
    }
    // SAFETY: it was just opened, and nobody else closes it.
    let other = unsafe { OwnedHandle::from_raw_handle(other) };
    match (user_of(other.as_raw_handle()), own_user()) {
        (Ok(other), Ok(own)) => other == own,
        _ => false,
    }
}

/// Lets only this user into a folder, and the system and its administrators,
/// who could get in anyway. What is in it takes over these rights.
pub fn own_alone(folder: &Path) -> io::Result<()> {
    let wide = |text: &std::ffi::OsStr| text.encode_wide().chain([0]).collect::<Vec<u16>>();
    let rights = format!(
        "D:P(A;OICI;FA;;;{})(A;OICI;FA;;;SY)(A;OICI;FA;;;BA)",
        own_user()?
    );
    let (rights, folder) = (wide(rights.as_ref()), wide(folder.as_os_str()));
    // SAFETY: both texts end with a zero, and the list is used before it is
    // freed with what it is a part of.
    unsafe {
        let mut described = null_mut();
        done(ConvertStringSecurityDescriptorToSecurityDescriptorW(
            rights.as_ptr(),
            SDDL_REVISION_1,
            &mut described,
            null_mut(),
        ))?;
        let (mut is_there, mut list, mut is_default) = (0, null_mut(), 0);
        let read = done(GetSecurityDescriptorDacl(
            described,
            &mut is_there,
            &mut list,
            &mut is_default,
        ));
        let result = read.and_then(|()| {
            match SetNamedSecurityInfoW(
                folder.as_ptr(),
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION | PROTECTED_DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                list,
                null(),
            ) {
                0 => Ok(()),
                error => Err(io::Error::from_raw_os_error(error as i32)),
            }
        });
        LocalFree(described);
        result
    }
}
