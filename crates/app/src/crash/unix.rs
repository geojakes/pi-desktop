//! Crashes on Unix: signals.

use std::ffi::CString;
use std::fs::{File, OpenOptions};
use std::io::IsTerminal;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::Path;
use std::sync::OnceLock;

use nix::fcntl::{OFlag, open};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, raise, sigaction};
use nix::sys::stat::Mode;

/// A file that is there after a crash.
static MARK: OnceLock<CString> = OnceLock::new();

pub fn set_mark(mark: &Path) {
    if let Ok(mark) = CString::new(mark.as_os_str().as_bytes()) {
        let _ = MARK.set(mark);
    }
}

pub fn watch() {
    // Once: the system's own crash report comes after it.
    let flags = SaFlags::SA_RESETHAND | SaFlags::SA_NODEFER | SaFlags::SA_ONSTACK;
    let action = SigAction::new(SigHandler::Handler(on_crash), flags, SigSet::empty());
    for signal in [
        Signal::SIGSEGV,
        Signal::SIGBUS,
        Signal::SIGILL,
        Signal::SIGTRAP,
        Signal::SIGFPE,
        Signal::SIGABRT,
    ] {
        // SAFETY: `on_crash` only makes calls that are allowed in a handler.
        let _ = unsafe { sigaction(signal, &action) };
    }
}

/// Whether what the app says goes nowhere, as for an app that macOS starts.
pub fn is_unheard() -> std::io::Result<bool> {
    let stderr = std::io::stderr();
    let now = File::from(stderr.as_fd().try_clone_to_owned()?);
    Ok(now.metadata()?.file_type().is_char_device() && !stderr.is_terminal())
}

/// Has it go to this file.
pub fn say_to(path: &Path) -> std::io::Result<()> {
    let log = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(path)?;
    nix::unistd::dup2_stderr(&log)?;
    Ok(())
}

pub fn leave_mark() {
    if let Some(mark) = MARK.get() {
        let flags = OFlag::O_CREAT | OFlag::O_WRONLY;
        let _ = open(mark.as_c_str(), flags, Mode::S_IRUSR | Mode::S_IWUSR);
    }
}

extern "C" fn on_crash(signal: i32) {
    leave_mark();
    if let Ok(signal) = Signal::try_from(signal) {
        let time = pi_session_wire::log::now();
        let signal_name = signal.as_str().as_bytes();
        let said = [&time[..], b"pi-desktop: crashed: ", signal_name, b"\n"];
        for part in said {
            let _ = nix::unistd::write(std::io::stderr().as_fd(), part);
        }
        let _ = raise(signal);
    }
}
