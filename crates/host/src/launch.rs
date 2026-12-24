//! Deciding how to start Pi: the user's shell environment, which Pi, whether
//! its version is supported, and the guard extension.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde_json::{Value, json};

/// Pi versions this release was built for: from the first, up to but not
/// including the second.
pub const PI_SUPPORTED: ([u64; 3], [u64; 3]) = ([1, 10, 0], [2, 0, 0]);

const GUARD: &str = include_str!("../assets/guard.ts");

/// How long the user's shell gets to start and print its environment.
const SHELL_WAIT: Duration = Duration::from_secs(10);

pub type Env = BTreeMap<String, String>;

/// This process's own environment. Entries that are not UTF-8 are left out.
pub fn own_env() -> Env {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// The environment of the user's interactive login shell.
///
/// A program started by macOS rather than from a terminal has a short `PATH`
/// and none of the user's exported keys. Tools such as nvm add themselves in
/// `.zshrc`, which only an interactive shell reads, so this runs
/// `$SHELL -i -l -c '<pi-host> print-env FILE'`, like VS Code does. The
/// result comes back in a file, because start-up scripts may print anything
/// and may leave background processes that hold the output open.
pub fn shell_env(pi_host: &Path) -> Result<Env, String> {
    let shell = std::env::var_os("SHELL").ok_or("SHELL is not set")?;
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
    let mut env: Env = serde_json::from_slice(&text).map_err(|e| e.to_string())?;
    // These describe the helper shell, not the user's set-up.
    for name in ["PWD", "OLDPWD", "SHLVL", "_", RESOLVING] {
        env.remove(name);
    }
    Ok(env)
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
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe. Without a session of its own, an
    // interactive shell would fight over the terminal pi-host runs in.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid()?;
            Ok(())
        });
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| format!("{}: {e}", shell.to_string_lossy()))?;
    let deadline = Instant::now() + SHELL_WAIT;
    loop {
        match child.try_wait() {
            // The exit status says nothing useful: a script may end with an
            // error after the environment was written.
            Ok(Some(_)) => return Ok(()),
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(10));
            }
            _ => {
                let group = nix::unistd::Pid::from_raw(child.id() as i32);
                let _ = nix::sys::signal::killpg(group, nix::sys::signal::Signal::SIGKILL);
                let _ = child.wait();
                return Err(format!(
                    "{} did not finish within {} seconds",
                    shell.to_string_lossy(),
                    SHELL_WAIT.as_secs()
                ));
            }
        }
    }
}

/// `pi-host print-env FILE`: writes this process's environment as JSON.
pub fn print_env(file: &Path) -> std::io::Result<()> {
    let mut f = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(file)?;
    f.write_all(serde_json::to_string(&own_env())?.as_bytes())
}

/// Pi's version, from `pi --version`.
pub fn pi_version(pi: &Path, env: &Env) -> Result<String, String> {
    let out = Command::new(pi)
        .arg("--version")
        .env_clear()
        .envs(env)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("{}: {e}", pi.display()))?;
    let version = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || version.is_empty() {
        return Err(format!(
            "`{} --version` failed: {}",
            pi.display(),
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(version)
}

/// Whether this release was built for that Pi. A pre-release counts as the
/// version it leads to.
pub fn is_supported(version: &str) -> bool {
    let core = version
        .trim_start_matches('v')
        .split(['-', '+'])
        .next()
        .unwrap_or_default();
    let parts: Vec<u64> = core.split('.').map_while(|p| p.parse().ok()).collect();
    let Ok(v) = <[u64; 3]>::try_from(parts) else {
        return false;
    };
    PI_SUPPORTED.0 <= v && v < PI_SUPPORTED.1
}

fn dotted(v: [u64; 3]) -> String {
    v.map(|n| n.to_string()).join(".")
}

/// What `pi-host check` prints: which Pi would run, and whether it can.
pub fn check(env: &Env) -> Value {
    let supported = json!({"from": dotted(PI_SUPPORTED.0), "before": dotted(PI_SUPPORTED.1)});
    let pi = match pi_rpc::find_pi_in(|name| env.get(name).map(Into::into)) {
        Ok(pi) => pi,
        Err(e) => return json!({"ok": false, "problem": e.to_string(), "supported": supported}),
    };
    match pi_version(&pi, env) {
        Err(problem) => {
            json!({"ok": false, "pi": pi, "problem": problem, "supported": supported})
        }
        Ok(version) => {
            let ok = is_supported(&version);
            let mut out = json!({"ok": ok, "pi": pi, "version": version, "supported": supported});
            if !ok {
                out["problem"] = json!(format!(
                    "Pi {version} is outside the range this release was built for ({} up to {})",
                    dotted(PI_SUPPORTED.0),
                    dotted(PI_SUPPORTED.1)
                ));
            }
            out
        }
    }
}

/// Writes the guard extension beside the journal and returns its path.
pub fn write_guard(dir: &Path) -> std::io::Result<PathBuf> {
    let path = dir.join("guard.ts");
    if std::fs::read(&path).is_ok_and(|now| now == GUARD.as_bytes()) {
        return Ok(path);
    }
    // Written whole or not at all: another session's Pi may be loading it.
    let temp = dir.join(format!("guard.ts.{}", std::process::id()));
    std::fs::write(&temp, GUARD)?;
    std::fs::rename(&temp, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        for ok in [
            "1.10.0",
            "1.10.7",
            "1.11.0-beta.1",
            "v1.99.0",
            "1.10.0+build",
        ] {
            assert!(is_supported(ok), "{ok}");
        }
        for bad in [
            "1.9.9",
            "2.0.0",
            "0.80.1",
            "",
            "1.10",
            "pi 1.10.0",
            "latest",
        ] {
            assert!(!is_supported(bad), "{bad}");
        }
    }
}
