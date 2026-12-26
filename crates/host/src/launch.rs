//! Deciding how to start Pi: the user's shell environment, which Pi, whether
//! its version is supported, and the guard extension.

use std::collections::BTreeMap;
use std::ffi::OsStr;
use std::io::Write;
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use nix::sys::stat::{Mode, umask};
use pi_session_protocol::{PiCheck, PiVersions};
use serde::{Deserialize, Serialize};

use crate::journal::{Journal, JournalError};
use crate::process;

/// Pi versions this release was built for: from the first, up to but not
/// including the second.
pub const PI_SUPPORTED: ([u64; 3], [u64; 3]) = ([1, 10, 0], [2, 0, 0]);

const GUARD: &str = include_str!("../assets/guard.ts");
const PROVIDERS: &str = include_str!("../assets/providers.ts");

/// How long the user's shell gets to start and print its environment.
const SHELL_WAIT: Duration = Duration::from_secs(10);
/// How long `pi --version` gets.
const VERSION_WAIT: Duration = Duration::from_secs(10);

pub type Env = BTreeMap<String, String>;

/// This process's own environment. Entries that are not UTF-8 are left out.
pub fn own_env() -> Env {
    std::env::vars_os()
        .filter_map(|(k, v)| Some((k.into_string().ok()?, v.into_string().ok()?)))
        .collect()
}

/// What Pi gets from the user's login shell, as it would in a terminal.
#[derive(Serialize, Deserialize)]
pub struct Shell {
    pub env: Env,
    /// In octal.
    umask: String,
}

/// The environment and umask of the user's interactive login shell.
///
/// A program started by macOS rather than from a terminal has a short `PATH`
/// and none of the user's exported keys. Tools such as nvm add themselves in
/// `.zshrc`, which only an interactive shell reads, so this runs
/// `$SHELL -i -l -c '<pi-host> print-env FILE'`, like VS Code does. The
/// result comes back in a file, because start-up scripts may print anything
/// and may leave background processes that hold the output open.
pub fn shell_env(pi_host: &Path) -> Result<Shell, String> {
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
        .mode(0o600)
        .open(file)?;
    // There is no other way to read it. The file is open already.
    let mode = umask(Mode::empty());
    let shell = Shell {
        env: own_env(),
        umask: format!("{:o}", mode.bits()),
    };
    f.write_all(serde_json::to_string(&shell)?.as_bytes())
}

/// Pi's version, from `pi --version`.
pub fn pi_version(pi: &Path, env: &Env) -> Result<String, String> {
    let mut cmd = Command::new(pi);
    cmd.arg("--version").env_clear().envs(env);
    let out = process::run(&mut cmd, VERSION_WAIT)?;
    if out.code != Some(0) || out.stdout.is_empty() {
        return Err(format!("`{} --version` failed", pi.display()));
    }
    Ok(out.stdout)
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

/// Finds `pi`: the `PI_BIN` variable, then `pi` on the `PATH`, then the
/// official installer's launcher.
pub fn find_pi(env: &Env) -> Result<PathBuf, String> {
    let set = |name: &str| env.get(name).filter(|v| !v.is_empty());
    let on_path = set("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(path))
        .map(|dir| dir.join("pi"));
    let installed = set("HOME").map(|home| Path::new(home).join(".pi/agent/bin/pi"));
    set("PI_BIN")
        .map(PathBuf::from)
        .into_iter()
        .chain(on_path)
        .chain(installed)
        .find(|p| is_executable(p))
        .ok_or_else(|| "Pi is not installed. Get it from https://pi.dev.".into())
}

pub fn is_executable(path: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    path.metadata()
        .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// The Pi that would run, and the environment it gets.
pub struct Found {
    pub env: Env,
    /// The login shell's umask.
    pub umask: Option<Mode>,
    /// Or why there is none.
    pub pi: Result<PathBuf, String>,
    /// Or why it did not say.
    pub version: Result<String, String>,
    /// Changes when Pi is updated.
    file: Option<(u64, i64, i64)>,
}

impl Found {
    fn look(pi_bin: Option<&Path>, login_env: bool) -> Self {
        let (env, umask) = environment(login_env);
        let pi = match pi_bin {
            Some(pi) => Ok(pi.to_owned()),
            None => find_pi(&env),
        };
        let file = pi.as_deref().ok().and_then(file_id);
        let version = pi.clone().and_then(|pi| pi_version(&pi, &env));
        Self {
            env,
            umask,
            pi,
            version,
            file,
        }
    }

    /// Why this Pi does not work, or may not.
    pub fn problem(&self) -> Option<String> {
        match (&self.pi, &self.version) {
            (Err(problem), _) | (_, Err(problem)) => Some(problem.clone()),
            (_, Ok(v)) if is_supported(v) => None,
            (_, Ok(v)) => Some(format!(
                "Pi {v} is outside the range this release was built for ({} up to {})",
                dotted(PI_SUPPORTED.0),
                dotted(PI_SUPPORTED.1)
            )),
        }
    }

    pub fn check(&self) -> PiCheck {
        let problem = self.problem();
        PiCheck {
            ok: problem.is_none(),
            pi: self.pi.as_ref().ok().map(|p| p.display().to_string()),
            version: self.version.clone().ok(),
            problem,
            supported: PiVersions {
                from: dotted(PI_SUPPORTED.0),
                before: dotted(PI_SUPPORTED.1),
            },
        }
    }
}

fn file_id(path: &Path) -> Option<(u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let m = path.metadata().ok()?;
    // npm gives its files an old modification time, so use the change time.
    Some((m.ino(), m.ctime(), m.ctime_nsec()))
}

/// Finds Pi, and remembers the result: a login shell and `pi --version` can
/// take seconds.
pub struct PiFinder {
    pi_bin: Option<PathBuf>,
    login_env: bool,
    found: Mutex<Option<Arc<Found>>>,
}

impl PiFinder {
    pub fn new(pi_bin: Option<PathBuf>, login_env: bool) -> Self {
        Self {
            pi_bin,
            login_env,
            found: Mutex::new(None),
        }
    }

    /// Looks again if asked to, if Pi was not there before, and if it has
    /// been updated since.
    pub fn get(&self, look_again: bool) -> Arc<Found> {
        let mut found = self.found.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = &*found
            && !look_again
            && f.version.is_ok()
            && f.file == f.pi.as_deref().ok().and_then(file_id)
        {
            return f.clone();
        }
        let new = Arc::new(Found::look(self.pi_bin.as_deref(), self.login_env));
        *found = Some(new.clone());
        new
    }
}

/// The environment Pi gets.
fn environment(login: bool) -> (Env, Option<Mode>) {
    if login {
        let me = std::env::current_exe().map_err(|e| e.to_string());
        match me.and_then(|me| shell_env(&me)) {
            Ok(shell) => {
                let mode = u16::from_str_radix(&shell.umask, 8).ok();
                let mode = mode.map(|m| Mode::from_bits_truncate(m.into()));
                return (shell.env, mode);
            }
            Err(e) => {
                pi_session_wire::log!("pi-host: could not read your shell's environment: {e}")
            }
        }
    }
    (own_env(), None)
}

/// Pi's own id for the conversation. The same id at every start makes Pi
/// carry on where it was.
pub fn pi_session_id(journal: &mut Journal) -> Result<String, JournalError> {
    if let Some(id) = journal.meta("pi_session")? {
        return Ok(id);
    }
    let id = journal.id().replacen("j-", "desktop-", 1);
    journal.set_meta("pi_session", &id)?;
    Ok(id)
}

/// The file in `dir` where Pi keeps the conversation with this id. Pi makes it
/// when the user sends the first message.
pub fn pi_session_file(dir: &Path, id: &str) -> Option<PathBuf> {
    let end = format!("_{id}.jsonl");
    let mut files = std::fs::read_dir(dir).ok()?.flatten();
    let file = files.find(|f| f.file_name().to_string_lossy().ends_with(&end));
    file.map(|f| f.path())
}

/// Pi's arguments after `--mode rpc`: the guard, then where Pi keeps the
/// conversation and its id.
pub fn pi_args(guard: &Path, session: Option<(&Path, &str)>) -> Result<Vec<String>, String> {
    let text = |p: &Path| {
        p.to_str()
            .map(str::to_owned)
            .ok_or_else(|| format!("{} is not UTF-8", p.display()))
    };
    let mut args = vec!["-e".to_owned(), text(guard)?];
    if let Some((dir, id)) = session {
        args.extend([
            "--session-dir".into(),
            text(dir)?,
            "--session-id".into(),
            id.into(),
        ]);
    }
    Ok(args)
}

/// Writes the guard extension beside the journal and returns its path.
pub fn write_guard(dir: &Path) -> std::io::Result<PathBuf> {
    write_extension(dir, "guard.ts", GUARD)
}

/// Writes the extension for [`crate::providers`] and returns its path.
pub fn write_providers(dir: &Path) -> std::io::Result<PathBuf> {
    write_extension(dir, "providers.ts", PROVIDERS)
}

fn write_extension(dir: &Path, name: &str, code: &str) -> std::io::Result<PathBuf> {
    let path = dir.join(name);
    if std::fs::read(&path).is_ok_and(|now| now == code.as_bytes()) {
        return Ok(path);
    }
    // Written whole or not at all: another session's Pi may be loading it.
    let temp = dir.join(format!("{name}.{}", std::process::id()));
    std::fs::write(&temp, code)?;
    std::fs::rename(&temp, &path)?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_guard_reports_dialogs_under_the_hosts_key() {
        let key = format!("setStatus(\"{}\", ", crate::session::DIALOGS_KEY);
        assert!(GUARD.contains(&key));
    }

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
