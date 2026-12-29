//! Deciding how to start Pi: the user's shell environment, which Pi, whether
//! its version is supported, and the guard extension.

use std::collections::BTreeMap;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use pi_platform::HOME;
use pi_session_protocol::{PiCheck, PiVersions};

use crate::journal::{Journal, JournalError};
use crate::process::{self, Mode};

#[cfg(unix)]
mod shell;
#[cfg(unix)]
pub use shell::print_env;

/// Pi versions this release was built for: from the first, up to but not
/// including the second.
pub const PI_SUPPORTED: ([u64; 3], [u64; 3]) = ([1, 10, 0], [2, 0, 0]);

const GUARD: &str = include_str!("../assets/guard.ts");
const PROVIDERS: &str = include_str!("../assets/providers.ts");

/// How long `pi --version` gets. On Windows, a virus scanner looks at every
/// file of a Pi that was just installed: that took more than 10 seconds once.
const VERSION_WAIT: Duration = Duration::from_secs(if cfg!(windows) { 60 } else { 10 });

pub type Env = BTreeMap<String, String>;

/// This process's own environment. Entries that are not UTF-8 are left out.
pub fn own_env() -> Env {
    text_only(std::env::vars_os())
}

/// Without what is not UTF-8.
fn text_only(all: impl IntoIterator<Item = (OsString, OsString)>) -> Env {
    all.into_iter()
        .filter_map(|(k, v)| Some((one_name(k.into_string().ok()?), v.into_string().ok()?)))
        .collect()
}

/// Windows does not mind how a variable's name is written, and writes `Path`.
/// This is how those are written that are looked up here.
fn one_name(name: String) -> String {
    const OURS: [&str; 5] = ["PATH", HOME, "PI_BIN", "PI_CODING_AGENT_DIR", "PATHEXT"];
    let is = |own: &&str| cfg!(windows) && name.eq_ignore_ascii_case(own);
    match OURS.iter().copied().find(is) {
        Some(own) => own.to_owned(),
        None => name,
    }
}

/// Pi's version, from `pi --version`.
pub fn pi_version(pi: &Path, env: &Env) -> Result<String, String> {
    let mut cmd = pi_command(pi);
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

/// What Pi's program can be called. npm makes a script for Windows, and beside
/// it one without an ending, for Git Bash, which Windows cannot run.
const PI: &[&str] = if cfg!(windows) {
    &["pi.exe", "pi.cmd"]
} else {
    &["pi"]
};

/// How to run this Pi. On Windows, npm's script would run a second program,
/// the command prompt, which also reads some characters in another way. So
/// this runs what the script would.
pub fn pi_command(pi: &Path) -> Command {
    if cfg!(windows)
        && let Some((node, code)) = behind_script(pi)
    {
        let mut cmd = Command::new(node);
        cmd.arg(code);
        return cmd;
    }
    Command::new(pi)
}

/// The Node and the JavaScript file that a script of npm's starts, as
/// `"%_prog%"  "%dp0%\node_modules\…\cli.js" %*`, or one of Pi's own
/// installer, as `"%node%" "%~dp0pi-launcher.js" %*`.
fn behind_script(script: &Path) -> Option<(PathBuf, PathBuf)> {
    if !script.extension()?.eq_ignore_ascii_case("cmd") {
        return None;
    }
    let (dir, text) = (script.parent()?, std::fs::read_to_string(script).ok()?);
    let line = text.lines().find(|l| l.trim_end().ends_with("%*"))?;
    let code = line.split('"').find_map(|part| {
        let part = part.strip_prefix("%dp0%").or(part.strip_prefix("%~dp0"))?;
        let is_code = [".js", ".mjs", ".cjs"]
            .iter()
            .any(|end| part.ends_with(end));
        is_code.then(|| {
            part.trim_start_matches('\\')
                .replace('\\', std::path::MAIN_SEPARATOR_STR)
        })
    });
    let code = dir.join(code?);
    // The installer names the one that it has put there itself, as
    // `IF EXIST "…" SET "node=%LOCALAPPDATA%\pi-node\current\node.exe"`.
    let set = text.lines().filter_map(|l| l.split_once("SET \"node="));
    let mut set = set.filter_map(|(_, node)| node.trim_end().strip_suffix('"'));
    let set = set
        .next_back()
        .map(|node| match node.strip_prefix("%LOCALAPPDATA%\\") {
            Some(rest) => {
                Path::new(&std::env::var_os("LOCALAPPDATA").unwrap_or_default()).join(rest)
            }
            None => node.into(),
        });
    let node = set.into_iter().chain([dir.join("node.exe")]);
    let node = { node }.find(|node| node.is_absolute() && node.is_file());
    code.is_file()
        .then(|| (node.unwrap_or("node".into()), code))
}

/// Finds `pi`: the `PI_BIN` variable, then `pi` on the `PATH`, then the
/// official installer's launcher.
pub fn find_pi(env: &Env) -> Result<PathBuf, String> {
    let set = |name: &str| env.get(name).filter(|v| !v.is_empty());
    let on_path = set("PATH")
        .into_iter()
        .flat_map(|path| std::env::split_paths(path))
        .flat_map(|dir| PI.iter().map(move |pi| dir.join(pi)));
    let installed = set(HOME).map(|home| Path::new(home).join(".pi/agent/bin"));
    let installed = installed
        .into_iter()
        .flat_map(|dir| PI.iter().map(move |pi| dir.join(pi)));
    set("PI_BIN")
        .map(PathBuf::from)
        .into_iter()
        .chain(on_path)
        .chain(installed)
        .find(|p| is_executable(p))
        .ok_or_else(|| "Pi is not installed. Get it from https://pi.dev.".into())
}

pub fn is_executable(path: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        path.metadata()
            .is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
    }
    #[cfg(windows)]
    path.is_file()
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
    file: Option<FileId>,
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

type FileId = (u64, i64, i64);

#[cfg(unix)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::unix::fs::MetadataExt;
    let m = path.metadata().ok()?;
    // npm gives its files an old modification time, so use the change time.
    Some((m.ino(), m.ctime(), m.ctime_nsec()))
}

#[cfg(windows)]
fn file_id(path: &Path) -> Option<FileId> {
    use std::os::windows::fs::MetadataExt;
    // npm writes its script anew, but it is the same for every version. The
    // code is not. That of Pi's own installer looks here for the version.
    let code = behind_script(path).map(|(_, code)| {
        let version = path.join("../../install/current-version");
        let is_launcher = code.ends_with("pi-launcher.js") && version.is_file();
        if is_launcher { version } else { code }
    });
    let m = code.as_deref().unwrap_or(path).metadata().ok()?;
    let times = (m.creation_time() as i64, m.last_write_time() as i64);
    Some((m.file_size(), times.0, times.1))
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
#[cfg(windows)]
fn environment(login: bool) -> (Env, Option<Mode>) {
    let mut env = own_env();
    if login {
        match process::users_env() {
            // What only this process has stays, such as `PI_BIN`.
            Ok(now) => env.extend(text_only(now)),
            Err(e) => pi_session_wire::log!("pi-host: could not read your environment: {e}"),
        }
    }
    (env, None)
}

/// The environment Pi gets.
#[cfg(unix)]
fn environment(login: bool) -> (Env, Option<Mode>) {
    if login {
        let me = std::env::current_exe().map_err(|e| e.to_string());
        match me.and_then(|me| shell::shell_env(&me)) {
            Ok(shell) => {
                let mode = shell.umask();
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

    #[test]
    fn what_a_script_of_npms_runs() {
        let dir = std::env::temp_dir().join(format!("pi-npm-{}", std::process::id()));
        let code = dir.join("node_modules/pi/dist/cli.js");
        std::fs::create_dir_all(code.parent().unwrap()).unwrap();
        std::fs::write(&code, "").unwrap();
        // As npm 11 and pnpm 10 write them.
        let npm = "@ECHO off\r\nGOTO start\r\n:find_dp0\r\nSET dp0=%~dp0\r\nEXIT /b\r\n:start\r\n\
            SETLOCAL\r\nCALL :find_dp0\r\n\r\nIF EXIST \"%dp0%\\node.exe\" (\r\n  SET \"_prog=%dp0%\\node.exe\"\r\n\
            ) ELSE (\r\n  SET \"_prog=node\"\r\n  SET PATHEXT=%PATHEXT:;.JS;=;%\r\n)\r\n\r\nendLocal & \
            goto #_undefined_# 2>NUL || title %COMSPEC% & \"%_prog%\"  \
            \"%dp0%\\node_modules\\pi\\dist\\cli.js\" %*\r\n";
        let pnpm = "@IF EXIST \"%~dp0\\node.exe\" (\r\n  \"%~dp0\\node.exe\"  \
            \"%~dp0\\node_modules\\pi\\dist\\cli.js\" %*\r\n) ELSE (\r\n)\r\n";
        let script = dir.join("pi.cmd");
        for text in [npm, pnpm] {
            std::fs::write(&script, text).unwrap();
            assert_eq!(behind_script(&script), Some(("node".into(), code.clone())));
        }
        std::fs::write(dir.join("node.exe"), "").unwrap();
        let own = Some((dir.join("node.exe"), code));
        assert_eq!(behind_script(&script), own);
        // As Pi's installer writes it. Then its Node is not on the `PATH`.
        let launcher = dir.join("pi-launcher.js");
        std::fs::write(&launcher, "").unwrap();
        let managed = |node: &Path| {
            let node = node.display();
            let text = format!(
                "@ECHO off\r\nSETLOCAL\r\nSET \"node=node\"\r\n\
                 IF EXIST \"{node}\" SET \"node={node}\"\r\n\
                 \"%node%\" \"%~dp0pi-launcher.js\" %*\r\nSET \"pi_exit_code=%ERRORLEVEL%\"\r\n\
                 EXIT /B %pi_exit_code%\r\n"
            );
            std::fs::write(&script, text).unwrap();
            behind_script(&script)
        };
        let theirs = dir.join("their node.exe");
        std::fs::write(&theirs, "").unwrap();
        assert_eq!(managed(&theirs), Some((theirs, launcher.clone())));
        std::fs::remove_file(dir.join("node.exe")).unwrap();
        assert_eq!(managed(Path::new("node")), Some(("node".into(), launcher)));
        // One that somebody wrote.
        std::fs::write(&script, "@wsl pi %*\r\n").unwrap();
        assert_eq!(behind_script(&script), None);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
