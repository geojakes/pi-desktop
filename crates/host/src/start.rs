//! `pi-host start`: makes sure that this pi-host serves the user's sessions
//! in the background. The app runs it whenever it finds no host.
//!
//! The host runs from a copy in its own folder, not from inside the app: the
//! app may be moved, updated or deleted while a session works, and macOS
//! runs a downloaded app from a temporary place until it is moved.

use std::fs::{self, File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use pi_platform::files::{Private, canonical, make_private, make_private_dir};
use pi_platform::socket;
use pi_session_protocol::{HostInfo, Retired};
use pi_session_wire as wire;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{process, removed};

/// How long an old host gets to stop its idle sessions and exit.
const RETIRE_WAIT: Duration = Duration::from_secs(20);
/// How long the new host gets to answer.
const START_WAIT: Duration = Duration::from_secs(30);
/// The log starts again above this size, when the host is started.
const MAX_LOG: u64 = 5 * 1024 * 1024;
/// The host's log.
const LOG: &str = "pi-host.log";
/// The log of earlier builds, which could quote Pi. It has another name, so
/// that such a host, if it is still busy, does not write into the new one.
const OLD_LOG: &str = "host.log";

pub struct Options {
    pub home: PathBuf,
    /// On macOS, the label of the launch agent that runs the host. Without
    /// one, the host is started as an ordinary background process.
    pub launch_agent: Option<String>,
    /// Leave a host of another build alone. For an app that finds its host
    /// gone: if two versions of the app were open, each would replace the
    /// other's host for ever.
    pub any_build: bool,
    /// Options for `pi-host serve`.
    pub serve_args: Vec<String>,
}

pub fn socket_path(home: &Path) -> PathBuf {
    home.join("host.sock")
}

/// Identifies a program file by its contents (64-bit FNV-1a).
pub fn build_id(program: &[u8]) -> String {
    let hash = program.iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, b| {
        (h ^ u64::from(*b)).wrapping_mul(0x0100_0000_01b3)
    });
    format!("{hash:016x}")
}

/// The build of the program that runs now.
pub fn own_build() -> std::io::Result<String> {
    Ok(build_id(&fs::read(std::env::current_exe()?)?))
}

/// Starts the host if need be. Returns where it listens. `outdated` means
/// that an older host is still busy and carries on.
pub fn start(o: &Options) -> Result<Value, String> {
    let at = |p: &Path, e: std::io::Error| format!("{}: {e}", p.display());
    make_private_dir(&o.home).map_err(|e| at(&o.home, e))?;
    let home = canonical(&o.home).map_err(|e| at(&o.home, e))?;
    let socket = socket_path(&home);
    socket::check_path(&socket).map_err(|e| at(&socket, e))?;

    // One at a time: two apps may start together.
    let lock_path = home.join("start.lock");
    let lock = File::create(&lock_path).map_err(|e| at(&lock_path, e))?;
    lock.lock().map_err(|e| at(&lock_path, e))?;

    let me = std::env::current_exe().map_err(|e| e.to_string())?;
    let program = fs::read(&me).map_err(|e| at(&me, e))?;
    let build = build_id(&program);
    let agent_file = match &o.launch_agent {
        Some(label) if cfg!(target_os = "macos") => Some(agent_file(label)?),
        _ => None,
    };
    removed::note(&home, &me, agent_file.clone()).map_err(|e| at(&home, e))?;
    if let Some(running) = ask::<HostInfo>(&socket, "GET", "/host") {
        if running.build == build || o.any_build {
            return Ok(json!({"socket": socket, "outdated": false}));
        }
        let retired = ask::<Retired>(&socket, "POST", "/host/retire").is_some_and(|r| r.retired);
        if !retired {
            return Ok(json!({"socket": socket, "outdated": true}));
        }
        let deadline = Instant::now() + RETIRE_WAIT;
        while socket::connect(&socket).is_ok() {
            if Instant::now() > deadline {
                return Err("the older pi-host does not stop".into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    let installed =
        install(&home, &program, &build).map_err(|e| format!("install pi-host: {e}"))?;
    let log = home.join(LOG);
    if log.metadata().is_ok_and(|m| m.len() > MAX_LOG) {
        let _ = fs::remove_file(&log);
    }
    let mut args = vec!["serve".to_owned(), "--home".to_owned(), text(&home)?];
    args.extend(o.serve_args.iter().cloned());
    // launchd would make it readable by everybody.
    open_log(&log)
        .and_then(|_| make_private(&log))
        .map_err(|e| at(&log, e))?;
    let started = match (&o.launch_agent, &agent_file) {
        (Some(label), Some(file)) => agent(label, file, &installed, &args, &log),
        _ => Err("no launch agent".to_owned()),
    };
    if let Err(problem) = started {
        if o.launch_agent.is_some() {
            eprintln!("pi-host: starting it without launchd: {problem}");
        }
        spawn(&installed, &args, &log).map_err(|e| at(&installed, e))?;
    }

    let deadline = Instant::now() + START_WAIT;
    while ask::<HostInfo>(&socket, "GET", "/host").is_none() {
        if Instant::now() > deadline {
            return Err(format!(
                "pi-host did not start. The end of {}:\n{}",
                log.display(),
                last_lines(&log)
            ));
        }
        thread::sleep(Duration::from_millis(30));
    }
    let _ = fs::remove_file(home.join(OLD_LOG));
    Ok(json!({"socket": socket, "outdated": false}))
}

fn text(p: &Path) -> Result<String, String> {
    p.to_str()
        .map(str::to_owned)
        .ok_or_else(|| format!("{} is not UTF-8", p.display()))
}

fn ask<T: for<'a> Deserialize<'a>>(socket: &Path, method: &str, path: &str) -> Option<T> {
    let (status, body) = wire::request(socket, method, path, "", Duration::from_secs(5)).ok()?;
    (status == 200).then(|| serde_json::from_slice(&body).ok())?
}

fn last_lines(log: &Path) -> String {
    let text = fs::read(log).unwrap_or_default();
    let text = String::from_utf8_lossy(&text);
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(5)..].join("\n")
}

/// Puts the program in the host's folder. It is written anew instead of
/// copied, so that macOS's quarantine mark does not come along, and renamed
/// into place, because the old one may be running.
///
/// Windows lets nothing take the place of a program that runs, so each build
/// has a name of its own there.
fn install(home: &Path, program: &[u8], build: &str) -> std::io::Result<PathBuf> {
    let bin = home.join("bin");
    let path = if cfg!(windows) {
        bin.join(format!("pi-host-{build}.exe"))
    } else {
        bin.join("pi-host")
    };
    if fs::read(&path).is_ok_and(|now| now == program) {
        return Ok(path);
    }
    fs::create_dir_all(&bin)?;
    let new = bin.join("pi-host.new");
    let _ = fs::remove_file(&new);
    if cfg!(windows) {
        // Those that still run stay.
        for old in fs::read_dir(&bin)?.flatten() {
            let _ = fs::remove_file(old.path());
        }
    }
    let mut options = OpenOptions::new();
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o755);
    let mut file = options.write(true).create_new(true).open(&new)?;
    file.write_all(program)?;
    file.sync_all()?;
    drop(file);
    fs::rename(&new, &path)?;
    Ok(path)
}

fn open_log(log: &Path) -> std::io::Result<File> {
    OpenOptions::new()
        .append(true)
        .create(true)
        .private()
        .open(log)
}

fn spawn(program: &Path, args: &[String], log: &Path) -> std::io::Result<()> {
    let log = open_log(log)?;
    let mut cmd = Command::new(program);
    // Not where the app was started, which would then be in use.
    let place = match program.parent() {
        Some(bin) if cfg!(windows) => bin,
        _ => Path::new("/"),
    };
    cmd.args(args)
        .current_dir(place)
        .stdin(Stdio::null())
        .stdout(log.try_clone()?)
        .stderr(log);
    process::spawn_for_long(&mut cmd)
}

fn agent_file(label: &str) -> Result<PathBuf, String> {
    let home = std::env::home_dir().ok_or("no home folder")?;
    Ok(home.join(format!("Library/LaunchAgents/{label}.plist")))
}

/// Runs the host as a launch agent. launchd then starts it at login, and
/// again if it crashes.
fn agent(
    label: &str,
    file: &Path,
    program: &Path,
    args: &[String],
    log: &Path,
) -> Result<(), String> {
    if let Some(dir) = file.parent() {
        fs::create_dir_all(dir).map_err(|e| e.to_string())?;
    }
    let plist = plist(label, &text(program)?, args, &text(log)?);
    let domain = format!("gui/{}", user_id());
    let service = format!("{domain}/{label}");
    let same = fs::read_to_string(file).is_ok_and(|now| now == plist);
    if same && launchctl(&["kickstart", &service]).is_ok() {
        return Ok(());
    }
    fs::write(file, plist).map_err(|e| e.to_string())?;
    let _ = launchctl(&["bootout", &service]);
    let mut result = Err(String::new());
    // launchd may still be busy with the bootout.
    for _ in 0..20 {
        result = launchctl(&["bootstrap", &domain, &text(file)?]);
        if result.is_ok() {
            return Ok(());
        }
        thread::sleep(Duration::from_millis(250));
    }
    result
}

fn user_id() -> String {
    #[cfg(unix)]
    return nix::unistd::getuid().to_string();
    #[cfg(windows)]
    String::new()
}

fn launchctl(args: &[&str]) -> Result<(), String> {
    let out = Command::new("/bin/launchctl")
        .args(args)
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("launchctl: {e}"))?;
    if out.status.success() {
        return Ok(());
    }
    let said = String::from_utf8_lossy(&out.stderr);
    Err(format!("launchctl {}: {}", args[0], said.trim()))
}

fn plist(label: &str, program: &str, args: &[String], log: &str) -> String {
    let string = |s: &str| {
        let s = s.replace('&', "&amp;").replace('<', "&lt;");
        format!("<string>{s}</string>")
    };
    let command: String = std::iter::once(program)
        .chain(args.iter().map(String::as_str))
        .map(|a| format!("\n    {}", string(a)))
        .collect();
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>{}
  <key>ProgramArguments</key>
  <array>{command}
  </array>
  <key>KeepAlive</key>
  <dict><key>SuccessfulExit</key><false/></dict>
  <key>ProcessType</key><string>Interactive</string>
  <key>StandardErrorPath</key>{}
</dict>
</plist>
"#,
        string(label),
        string(log)
    )
}
