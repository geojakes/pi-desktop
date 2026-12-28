//! What the rest of the workspace does in one way, and Windows in another:
//! local sockets, files that only this user can read, the names of paths, and
//! programs that open no console window.
//!
//! [`socket`] has the names of `std::os::unix::net` on both.

pub mod files;
pub mod socket;
#[cfg(windows)]
mod user;

use std::path::PathBuf;
use std::process::Command;

/// Has `cmd` open no console window. Pi Desktop has none itself, so Windows
/// would show one for every console program that it starts.
pub fn no_window(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows_sys::Win32::System::Threading::CREATE_NO_WINDOW;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    cmd
}

/// The variable that names the user's folder, for Pi as for everybody.
pub const HOME: &str = if cfg!(windows) { "USERPROFILE" } else { "HOME" };

/// The file name of a program that is called `name` here.
pub fn program(name: &str) -> PathBuf {
    format!("{name}{}", std::env::consts::EXE_SUFFIX).into()
}

/// Fills `bytes` from the system's source of randomness.
pub fn random(bytes: &mut [u8]) -> std::io::Result<()> {
    getrandom::fill(bytes).map_err(std::io::Error::other)
}
