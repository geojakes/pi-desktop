//! What the app asks of Windows itself.

use std::ffi::OsStr;
use std::os::windows::ffi::{OsStrExt, OsStringExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr::null_mut;

use windows_sys::Win32::UI::Shell::{ASSOCF_NONE, ASSOCSTR_EXECUTABLE, AssocQueryStringW};
use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

fn wide(text: impl AsRef<OsStr>) -> Vec<u16> {
    text.as_ref().encode_wide().chain([0]).collect()
}

pub fn alert(title: &str, text: &str) {
    let (title, text) = (wide(title), wide(text));
    // SAFETY: both texts end with a zero.
    unsafe {
        MessageBoxW(
            null_mut(),
            text.as_ptr(),
            title.as_ptr(),
            MB_OK | MB_ICONERROR,
        )
    };
}

/// Opens a file in the user's program for plain text. To open it like a
/// document would run a script.
pub fn edit(file: &Path) {
    let started = |program: &Path| Command::new(program).arg(file).spawn().is_ok();
    let own = editor().filter(|editor| editor.is_file());
    if !own.is_some_and(|editor| started(&editor)) {
        started(Path::new("notepad.exe"));
    }
}

fn editor() -> Option<PathBuf> {
    let (kind, how) = (wide(".txt"), wide("open"));
    let mut path = [0_u16; 1024];
    let mut length = path.len() as u32;
    // SAFETY: the texts end with a zero, and the path is as long as it says.
    let result = unsafe {
        AssocQueryStringW(
            ASSOCF_NONE,
            ASSOCSTR_EXECUTABLE,
            kind.as_ptr(),
            how.as_ptr(),
            path.as_mut_ptr(),
            &mut length,
        )
    };
    // The length counts the zero at the end.
    let path = path.get(..(length as usize).checked_sub(1)?)?;
    (result == 0).then(|| std::ffi::OsString::from_wide(path).into())
}

/// Such as `10.0.26100.1742`.
pub fn version() -> String {
    let mut cmd = Command::new("cmd");
    let out = pi_platform::no_window(cmd.args(["/d", "/c", "ver"])).output();
    let said = out.map(|out| out.stdout).unwrap_or_default();
    // `Microsoft Windows [Version 10.0.26100.1742]`, where one word is in the
    // user's language.
    let said = String::from_utf8_lossy(&said);
    let inside = said.split(['[', ']']).nth(1).unwrap_or_default();
    inside.split(' ').next_back().unwrap_or_default().to_owned()
}
