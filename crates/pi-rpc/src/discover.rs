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
    if let Some(path) = env::var_os("PI_BIN")
        .map(PathBuf::from)
        .filter(|p| is_executable(p))
    {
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

/// Adds the login shell's `PATH` entries to this process's `PATH`.
///
/// An app started from the macOS Finder gets a short `PATH`
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), so it finds neither `pi` nor the
/// `node` that `pi` needs when they live in `/opt/homebrew/bin` or a version
/// manager's folder. This asks the login shell for its `PATH` once and
/// appends the missing entries. It does nothing on Windows or if the shell
/// does not answer within five seconds. (L1's pi-host loads the whole login
/// environment; the test app only needs `PATH`.)
pub fn add_login_shell_path() {
    if cfg!(windows) {
        return;
    }
    let Some(shell) = env::var_os("SHELL") else {
        return;
    };
    let marker = "__PI_DESKTOP_PATH__";
    let child = std::process::Command::new(shell)
        .args([
            "-l",
            "-c",
            &format!("printf '{marker}%s{marker}' \"$PATH\""),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn();
    let Ok(mut child) = child else { return };
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                return;
            }
        }
    }
    let Ok(out) = child.wait_with_output() else {
        return;
    };
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(login) = text.split(marker).nth(1) else {
        return;
    };
    let mut paths: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    for p in env::split_paths(login) {
        if !p.as_os_str().is_empty() && !paths.contains(&p) {
            paths.push(p);
        }
    }
    if let Ok(joined) = env::join_paths(paths) {
        // SAFETY: called once at startup, before the app starts other threads.
        unsafe { env::set_var("PATH", joined) };
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

fn is_executable(path: &Path) -> bool {
    let Ok(meta) = path.metadata() else {
        return false;
    };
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
