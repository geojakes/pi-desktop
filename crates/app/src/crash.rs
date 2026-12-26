//! The app's log, and how the next start learns of a crash. Nothing is sent
//! anywhere.

use std::ffi::CString;
use std::fs::{self, File, OpenOptions};
use std::io::IsTerminal;
use std::os::fd::AsFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{FileTypeExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use nix::fcntl::{OFlag, open};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, raise, sigaction};
use nix::sys::stat::Mode;

/// The log starts again above this size.
const MAX_LOG: u64 = 1024 * 1024;

/// A file that is there after a crash.
static MARK: OnceLock<CString> = OnceLock::new();

pub fn log_path(home: &Path) -> PathBuf {
    home.join("app.log")
}

/// Has crashes logged from here on. Returns whether the last run crashed.
pub fn watch(home: &Path) -> bool {
    let mark = home.join("app.crashed");
    let crashed = fs::remove_file(&mark).is_ok();
    if let Ok(mark) = CString::new(mark.as_os_str().as_bytes()) {
        let _ = MARK.set(mark);
    }
    if let Err(e) = keep_log(&log_path(home), crashed) {
        pi_session_wire::log!("pi-desktop: no log: {e}");
    }
    pi_session_wire::panics::log("pi-desktop", |_| {
        // A panic elsewhere does not end the app.
        if std::thread::current().name() == Some("main") {
            leave_mark();
        }
    });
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
    crashed
}

/// An app that macOS starts has nowhere to write to.
fn keep_log(path: &Path, crashed: bool) -> std::io::Result<()> {
    if let Some(home) = path.parent() {
        fs::create_dir_all(home)?;
    }
    if !crashed && path.metadata().is_ok_and(|m| m.len() > MAX_LOG) {
        fs::remove_file(path)?;
    }
    let stderr = std::io::stderr();
    let now = File::from(stderr.as_fd().try_clone_to_owned()?);
    let is_null = now.metadata()?.file_type().is_char_device() && !stderr.is_terminal();
    if is_null {
        let log = OpenOptions::new()
            .append(true)
            .create(true)
            .mode(0o600)
            .open(path)?;
        nix::unistd::dup2_stderr(&log)?;
    }
    Ok(())
}

fn leave_mark() {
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
