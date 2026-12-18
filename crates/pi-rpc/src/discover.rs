//! Finding the `pi` executable.

use std::env;
use std::path::{Path, PathBuf};

/// Pi was not found in any of the places [`find_pi`] looks.
#[derive(Debug, thiserror::Error)]
#[error("Pi is not installed. Install it from https://pi.dev, or set PI_BIN to the pi executable.")]
pub struct PiNotFound;

/// Finds `pi`, in this order:
///
/// 1. the `PI_BIN` environment variable;
/// 2. `pi` on the `PATH`;
/// 3. the official installer's launcher, `~/.pi/agent/bin/pi`.
///
/// Apps started from the macOS Finder get a minimal `PATH`, which is why the
/// installer location is checked explicitly.
pub fn find_pi() -> Result<PathBuf, PiNotFound> {
    if let Some(path) = env::var_os("PI_BIN").map(PathBuf::from).filter(|p| is_executable(p)) {
        return Ok(path);
    }
    let exe = if cfg!(windows) { "pi.cmd" } else { "pi" };
    if let Some(paths) = env::var_os("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join(exe);
            if is_executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    if let Some(home) = home_dir() {
        let candidate = home.join(".pi").join("agent").join("bin").join(exe);
        if is_executable(&candidate) {
            return Ok(candidate);
        }
    }
    Err(PiNotFound)
}

fn home_dir() -> Option<PathBuf> {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else { return false };
    if !meta.is_file() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        meta.permissions().mode() & 0o111 != 0
    }
    #[cfg(not(unix))]
    {
        true
    }
}
