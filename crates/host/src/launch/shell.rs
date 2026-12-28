//! The environment of the user's login shell, on macOS and Linux.

use std::ffi::OsStr;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use nix::sys::stat::{Mode, umask};
use pi_platform::files::Private;
use serde::{Deserialize, Serialize};

use super::{Env, own_env};
use crate::process;

/// How long the user's shell gets to start and print its environment.
const SHELL_WAIT: Duration = Duration::from_secs(10);

/// What Pi gets from the user's login shell, as it would in a terminal.
#[derive(Serialize, Deserialize)]
pub(super) struct Shell {
    pub(super) env: Env,
    /// In octal.
    umask: String,
}

impl Shell {
    pub(super) fn umask(&self) -> Option<Mode> {
        let mode = u16::from_str_radix(&self.umask, 8).ok()?;
        Some(Mode::from_bits_truncate(mode.into()))
    }
}

/// The environment and umask of the user's interactive login shell.
///
/// A program started by macOS rather than from a terminal has a short `PATH`
/// and none of the user's exported keys. Tools such as nvm add themselves in
/// `.zshrc`, which only an interactive shell reads, so this runs
/// `$SHELL -i -l -c '<pi-host> print-env FILE'`, like VS Code does. The
/// result comes back in a file, because start-up scripts may print anything
/// and may leave background processes that hold the output open.
pub(super) fn shell_env(pi_host: &Path) -> Result<Shell, String> {
    let shell = std::env::var_os("SHELL").or_else(|| {
        let me = nix::unistd::User::from_uid(nix::unistd::getuid());
        Some(me.ok()??.shell.into_os_string())
    });
    let shell = shell.ok_or("there is no login shell")?;
    let file = std::env::temp_dir().join(format!(
        "pi-host-env-{}-{:x}",
        std::process::id(),
        Instant::now().elapsed().as_nanos() as u64
            ^ std::time::UNIX_EPOCH
                .elapsed()
                .map_or(0, |d| d.as_nanos() as u64)
    ));
    let result = run_shell(&shell, pi_host, &file);
    let text = std::fs::read(&file);
    let _ = std::fs::remove_file(&file);
    result?;
    let text = text.map_err(|e| format!("the shell did not run the command: {e}"))?;
    let mut shell: Shell = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    // These describe the helper shell, not the user's set-up.
    for name in ["PWD", "OLDPWD", "SHLVL", "_", RESOLVING] {
        shell.env.remove(name);
    }
    Ok(shell)
}

/// Set while the shell runs, so that start-up scripts can tell.
const RESOLVING: &str = "PI_DESKTOP_RESOLVING_ENVIRONMENT";

fn run_shell(shell: &OsStr, pi_host: &Path, file: &Path) -> Result<(), String> {
    let quote = |p: &Path| -> Result<String, String> {
        let p = p.to_str().ok_or("a path is not UTF-8")?;
        // Quoted for sh, zsh, bash and fish alike.
        if p.contains(['\'', '\\']) {
            return Err(format!("cannot pass {p} to a shell"));
        }
        Ok(format!("'{p}'"))
    };
    let mut cmd = Command::new(shell);
    cmd.args(["-i", "-l", "-c"])
        .arg(format!("{} print-env {}", quote(pi_host)?, quote(file)?))
        .env(RESOLVING, "1")
        .stderr(Stdio::null());
    // The exit status says nothing useful: a script may end with an error
    // after the environment was written.
    process::run(&mut cmd, SHELL_WAIT).map(|_| ())
}

/// `pi-host print-env FILE`: writes this process's environment and umask as
/// JSON.
pub fn print_env(file: &Path) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .private()
        .open(file)?;
    // There is no other way to read it. The file is open already.
    let mode = umask(Mode::empty());
    let shell = Shell {
        env: own_env(),
        umask: format!("{:o}", mode.bits()),
    };
    f.write_all(serde_json::to_string(&shell)?.as_bytes())
}
