//! Crashes on Windows: exceptions that nothing handles.

use std::fs::OpenOptions;
use std::io::{IsTerminal, Write};
use std::os::windows::io::IntoRawHandle;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE;
use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_CHAR, GetFileType};
use windows_sys::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, SetStdHandle};
use windows_sys::Win32::System::Diagnostics::Debug::{
    EXCEPTION_CONTINUE_SEARCH, EXCEPTION_POINTERS, SetUnhandledExceptionFilter,
};

/// A file that is there after a crash.
static MARK: OnceLock<PathBuf> = OnceLock::new();

pub fn set_mark(mark: &Path) {
    let _ = MARK.set(mark.to_owned());
}

pub fn watch() {
    // SAFETY: the function is there for as long as the process.
    unsafe { SetUnhandledExceptionFilter(Some(on_crash)) };
}

/// Whether what the app says goes nowhere. Windows gives a program without a
/// console nothing to write to, unless whoever starts it does.
pub fn is_unheard() -> std::io::Result<bool> {
    // SAFETY: this only asks.
    unsafe {
        let stderr = GetStdHandle(STD_ERROR_HANDLE);
        Ok(stderr.is_null()
            || stderr == INVALID_HANDLE_VALUE
            // `NUL`
            || GetFileType(stderr) == FILE_TYPE_CHAR && !std::io::stderr().is_terminal())
    }
}

/// Has it go to this file, which has its rights from its folder.
pub fn say_to(path: &Path) -> std::io::Result<()> {
    let log = OpenOptions::new().append(true).create(true).open(path)?;
    // SAFETY: the file stays open.
    match unsafe { SetStdHandle(STD_ERROR_HANDLE, log.into_raw_handle()) } {
        0 => Err(std::io::Error::last_os_error()),
        _ => Ok(()),
    }
}

pub fn leave_mark() {
    if let Some(mark) = MARK.get() {
        let _ = std::fs::write(mark, b"");
    }
}

unsafe extern "system" fn on_crash(what: *const EXCEPTION_POINTERS) -> i32 {
    leave_mark();
    // SAFETY: Windows says what happened, for as long as this runs.
    let code = unsafe { (*(*what).ExceptionRecord).ExceptionCode };
    let mut said = Vec::from(pi_session_wire::log::now());
    let _ = writeln!(said, "pi-desktop: crashed: {code:#010x}");
    let _ = std::io::stderr().write_all(&said);
    // The system's own report comes after it.
    EXCEPTION_CONTINUE_SEARCH
}
