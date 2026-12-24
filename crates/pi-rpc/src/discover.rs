//! Finding the `pi` executable.

use std::env;
use std::ffi::OsString;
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
    find_pi_in(|name| env::var_os(name))
}

/// [`find_pi`] with another environment than this process's own.
pub fn find_pi_in(var: impl Fn(&str) -> Option<OsString>) -> Result<PathBuf, PiNotFound> {
    if let Some(path) = var("PI_BIN")
        .map(PathBuf::from)
        .filter(|p| is_executable(p))
    {
        return Ok(path);
    }
    let exe = if cfg!(windows) { "pi.cmd" } else { "pi" };
    if let Some(paths) = var("PATH") {
        for dir in env::split_paths(&paths) {
            let candidate = dir.join(exe);
            if is_executable(&candidate) {
                return Ok(candidate);
            }
        }
    }
    let home = var(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    if let Some(home) = home {
        let candidate = home.join(".pi").join("agent").join("bin").join(exe);
        if is_executable(&candidate) {
            return Ok(candidate);
        }
    }
    Err(PiNotFound)
}

/// Puts the user's shell `PATH` in front of this process's `PATH`.
///
/// An app started from the macOS Finder gets a short `PATH`
/// (`/usr/bin:/bin:/usr/sbin:/sbin`), so it finds neither `pi` nor the
/// `node` that `pi` needs when they live in `/opt/homebrew/bin` or a version
/// manager's folder. This asks the user's shell for its `PATH` once, the way
/// VS Code does: as an interactive login shell (`-i -l -c`), because nvm,
/// fnm and asdf add their setup to `.zshrc` or `.bashrc`, which a
/// non-interactive shell skips. The shell's entries go first, so the user's
/// tools win over the system's, as in their terminal. It does nothing on
/// Windows or if the shell does not answer within five seconds. (L1's
/// pi-host loads the whole login environment; the test app only needs
/// `PATH`.)
pub fn add_login_shell_path() {
    if cfg!(windows) {
        return;
    }
    let Some(shell) = env::var_os("SHELL") else {
        return;
    };
    let Some(login) = shell_path(&shell) else {
        return;
    };
    let current = env::var_os("PATH").unwrap_or_default();
    if let Ok(joined) = env::join_paths(merge_paths(&login, &current)) {
        // SAFETY: called once at startup, before the app starts other threads.
        unsafe { env::set_var("PATH", joined) };
    }
}

/// Runs `shell -i -l -c` and returns the `PATH` it prints.
fn shell_path(shell: &std::ffi::OsStr) -> Option<String> {
    let marker = "__PI_DESKTOP_PATH__";
    let mut child = std::process::Command::new(shell)
        .args([
            "-i",
            "-l",
            "-c",
            &format!("printf '{marker}%s{marker}' \"$PATH\""),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(std::time::Duration::from_millis(20))
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return None;
            }
        }
    }
    let out = child.wait_with_output().ok()?;
    let text = String::from_utf8_lossy(&out.stdout);
    // An interactive shell may print a banner; the markers find the PATH.
    text.split(marker).nth(1).map(str::to_owned)
}

/// The shell's entries first, then the current ones it lacks.
fn merge_paths(shell: &str, current: &std::ffi::OsStr) -> Vec<PathBuf> {
    let mut paths: Vec<PathBuf> = Vec::new();
    for p in env::split_paths(shell).chain(env::split_paths(current)) {
        if !p.as_os_str().is_empty() && !paths.contains(&p) {
            paths.push(p);
        }
    }
    paths
}

/// Where the desktop app keeps its own Pi sessions, apart from the ones
/// terminal Pi keeps in `~/.pi/agent/sessions`: desktop sessions are
/// separate, so they never show up in `pi -r`.
///
/// - macOS: `~/Library/Application Support/Pi Desktop/sessions`
/// - Linux: `$XDG_DATA_HOME/pi-desktop/sessions` (or `~/.local/share/...`)
/// - Windows: `%APPDATA%\\Pi Desktop\\sessions`
pub fn desktop_session_dir() -> Option<PathBuf> {
    let base = if cfg!(target_os = "macos") {
        home_dir()?.join("Library/Application Support/Pi Desktop")
    } else if cfg!(windows) {
        PathBuf::from(env::var_os("APPDATA")?).join("Pi Desktop")
    } else {
        env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| home_dir().map(|h| h.join(".local/share")))?
            .join("pi-desktop")
    };
    Some(base.join("sessions"))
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shell_entries_come_first() {
        let merged = merge_paths(
            "/Users/g/.nvm/versions/node/v22/bin:/opt/homebrew/bin:/usr/bin",
            std::ffi::OsStr::new("/usr/bin:/bin"),
        );
        let merged: Vec<_> = merged.iter().map(|p| p.to_str().unwrap()).collect();
        assert_eq!(
            merged,
            [
                "/Users/g/.nvm/versions/node/v22/bin",
                "/opt/homebrew/bin",
                "/usr/bin",
                "/bin"
            ]
        );
    }

    /// The nvm installer adds its setup to the rc file, which only an
    /// interactive shell reads. The fake shell here reads its rc file only
    /// when it gets `-i`, like zsh with `.zshrc`.
    #[cfg(unix)]
    #[test]
    fn reads_path_set_in_the_interactive_rc_file() {
        let dir = std::env::temp_dir().join(format!("pi-rpc-shell-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let rc = dir.join("zshrc-like");
        std::fs::write(&rc, "export PATH=/from/rc/file:$PATH\n").unwrap();
        // A fake login shell: sources the rc file only when started with -i.
        let script = dir.join("shell");
        std::fs::write(
            &script,
            format!(
                "#!/bin/sh\ncase \"$1\" in -i) . {} ;; esac\nshift 2\nexec /bin/sh \"$@\"\n",
                rc.display()
            ),
        )
        .unwrap();
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let path = shell_path(script.as_os_str());
        let _ = std::fs::remove_dir_all(&dir);
        let path = path.expect("the shell answered");
        assert!(
            path.starts_with("/from/rc/file:"),
            "the rc file's PATH is read: {path}"
        );
    }
}
