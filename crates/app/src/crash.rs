//! The app's log, and how the next start learns of a crash. Nothing is sent
//! anywhere.

use std::fs;
use std::path::{Path, PathBuf};

#[cfg_attr(windows, path = "crash/windows.rs")]
#[cfg_attr(unix, path = "crash/unix.rs")]
mod system;

/// The log starts again above this size.
const MAX_LOG: u64 = 1024 * 1024;

pub fn log_path(home: &Path) -> PathBuf {
    home.join("app.log")
}

/// Has crashes logged from here on. Returns whether the last run crashed.
pub fn watch(home: &Path) -> bool {
    let mark = home.join("app.crashed");
    let crashed = fs::remove_file(&mark).is_ok();
    system::set_mark(&mark);
    if let Err(e) = keep_log(&log_path(home), crashed) {
        pi_session_wire::log!("pi-desktop: no log: {e}");
    }
    pi_session_wire::panics::log("pi-desktop", |_| {
        // A panic elsewhere does not end the app.
        if std::thread::current().name() == Some("main") {
            system::leave_mark();
        }
    });
    system::watch();
    crashed
}

/// An app that the system starts has nowhere to write to.
fn keep_log(path: &Path, crashed: bool) -> std::io::Result<()> {
    if let Some(home) = path.parent() {
        fs::create_dir_all(home)?;
    }
    if !crashed && path.metadata().is_ok_and(|m| m.len() > MAX_LOG) {
        fs::remove_file(path)?;
    }
    if system::is_unheard()? {
        system::say_to(path)?;
    }
    Ok(())
}
