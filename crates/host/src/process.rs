//! Finding, naming and killing processes.

use std::collections::HashSet;
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, Stdio};
use std::sync::{Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill, killpg};
use nix::sys::stat::{Mode, umask};
use nix::unistd::Pid;

use crate::journal::{Journal, JournalError};

/// How long a Pi left by an earlier host gets to exit by itself.
const LEFTOVER_GRACE: Duration = Duration::from_secs(2);
/// How long a killed process may take to go.
const KILL_WAIT: Duration = Duration::from_secs(5);

fn ps(args: &[&str]) -> String {
    Command::new("ps")
        .args(args)
        // Start times print the same in every host, wherever the user is.
        .envs([("LC_ALL", "C"), ("TZ", "UTC")])
        .stderr(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// Identifies a running process across pi-host restarts: its id and start
/// time, since ids are reused. Only the id if it is gone, also when its
/// parent has not collected it yet.
pub fn mark(pid: Pid) -> String {
    let out = ps(&["-o", "stat=,lstart=", "-p", &pid.to_string()]);
    let started = match out.trim().split_once(char::is_whitespace) {
        Some((stat, started)) if !stat.starts_with('Z') => started.trim(),
        _ => "",
    };
    format!("{pid} {started}")
}

/// Kills a process group and everything its leader started, also what moved
/// to a group of its own, as the commands of Pi's tools do.
pub fn kill_tree(leader: Pid) {
    // (pid, parent, group) of every process.
    let all: Vec<(i32, i32, i32)> = ps(&["-axo", "pid=,ppid=,pgid="])
        .lines()
        .filter_map(|l| {
            let mut n = l.split_whitespace().map(|n| n.parse().ok());
            Some((n.next()??, n.next()??, n.next()??))
        })
        .collect();
    let mut tree = HashSet::from([leader.as_raw()]);
    loop {
        let before = tree.len();
        tree.extend(
            all.iter()
                .filter(|p| tree.contains(&p.1))
                .map(|p| p.0)
                .collect::<Vec<_>>(),
        );
        if tree.len() == before {
            break;
        }
    }
    let _ = killpg(leader, Signal::SIGKILL);
    for (pid, _, group) in all {
        if pid == leader.as_raw() || !tree.contains(&pid) {
            continue;
        }
        let _ = kill(Pid::from_raw(pid), Signal::SIGKILL);
        if tree.contains(&group) && group != leader.as_raw() {
            let _ = killpg(Pid::from_raw(group), Signal::SIGKILL);
        }
    }
}

/// Stops the Pi that a previous host left behind, if it is still running, so
/// that a session never has two. Its stdin closed when that host died, but
/// Pi can take a while to notice in the middle of a tool call.
pub fn stop_leftover_pi(journal: &mut Journal) -> Result<(), JournalError> {
    let Some(old) = journal.meta("pi_process")? else {
        return Ok(());
    };
    let pid = old
        .split_once(' ')
        .and_then(|(pid, started)| (!started.is_empty()).then(|| pid.parse::<i32>().ok())?);
    let Some(pid) = pid.filter(|p| *p > 1).map(Pid::from_raw) else {
        return Ok(());
    };
    let start = Instant::now();
    let mut killed = false;
    while mark(pid) == old {
        if start.elapsed() >= LEFTOVER_GRACE && !killed {
            kill_tree(pid);
            killed = true;
        }
        if start.elapsed() >= LEFTOVER_GRACE + KILL_WAIT {
            return Err(JournalError::LeftoverPi(pid.as_raw()));
        }
        thread::sleep(Duration::from_millis(50));
    }
    Ok(())
}

/// The umask that this process was started with, once it has another.
static USERS_UMASK: OnceLock<Mode> = OnceLock::new();

/// From now on, only this user can read the files that this process makes.
/// What it starts for the user keeps the umask it would have had: see
/// [`with_umask`].
pub fn make_private_files() {
    let old = umask(Mode::from_bits_truncate(0o077));
    let _ = USERS_UMASK.set(old);
}

/// Makes `cmd` run with this umask, or else with the one that this process
/// was started with.
pub fn with_umask(cmd: &mut Command, mode: Option<Mode>) {
    if let Some(mode) = mode.or(USERS_UMASK.get().copied()) {
        // SAFETY: umask is async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                umask(mode);
                Ok(())
            });
        }
    }
}

/// The helper that [`run`] is waiting for, to kill when the host has to stop
/// before it is done.
static HELPER: Mutex<Option<Pid>> = Mutex::new(None);

pub struct Finished {
    pub success: bool,
    pub stdout: String,
}

/// Runs a helper program in a session of its own, for at most `limit`. Its
/// output counts only up to its exit: a background process that it leaves
/// may hold the pipe open.
pub fn run(cmd: &mut Command, limit: Duration) -> Result<Finished, String> {
    run_unless(cmd, limit, || false)
}

/// Like [`run`], but kills the program, with all that it has started, as soon
/// as `needless` says so.
pub fn run_unless(
    cmd: &mut Command,
    limit: Duration,
    needless: impl Fn() -> bool,
) -> Result<Finished, String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    // SAFETY: setsid is async-signal-safe. Without a session of its own, an
    // interactive shell would fight over the terminal pi-host runs in.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid()?;
            Ok(())
        });
    }
    with_umask(cmd, None);
    let mut helper = HELPER.lock().unwrap_or_else(|e| e.into_inner());
    let mut child = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    let pid = Pid::from_raw(child.id() as i32);
    *helper = Some(pid);
    drop(helper);

    let mut out = child.stdout.take().expect("piped");
    let (send, output) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = out.read(&mut buf) {
            if send.send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let deadline = Instant::now() + limit;
    let status = loop {
        match child.try_wait() {
            Ok(Some(status)) => break Some(status),
            Ok(None) if Instant::now() < deadline && !needless() => {
                thread::sleep(Duration::from_millis(10));
            }
            _ => {
                kill_tree(pid);
                let _ = child.wait();
                break None;
            }
        }
    };
    *HELPER.lock().unwrap_or_else(|e| e.into_inner()) = None;
    let Some(status) = status else {
        return Err(format!(
            "{name} did not finish within {} seconds",
            limit.as_secs()
        ));
    };
    let mut stdout = Vec::new();
    while let Ok(bytes) = output.recv_timeout(Duration::from_millis(100)) {
        stdout.extend(bytes);
    }
    Ok(Finished {
        success: status.success(),
        stdout: String::from_utf8_lossy(&stdout).trim().to_owned(),
    })
}

/// Kills the helper that is running, if there is one.
pub fn stop_helper() {
    if let Some(pid) = *HELPER.lock().unwrap_or_else(|e| e.into_inner()) {
        kill_tree(pid);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_has_exited_has_no_start_time() {
        let mut child = Command::new("sleep").arg("600").spawn().unwrap();
        let pid = Pid::from_raw(child.id() as i32);
        let running = mark(pid);
        assert!(running.len() > pid.to_string().len() + 10, "{running:?}");
        assert_eq!(mark(pid), running);
        child.kill().unwrap();
        // Not collected by this process yet: a zombie.
        let gone = format!("{pid} ");
        let deadline = Instant::now() + Duration::from_secs(10);
        while mark(pid) != gone {
            assert!(Instant::now() < deadline, "{:?}", mark(pid));
            thread::sleep(Duration::from_millis(10));
        }
        child.wait().unwrap();
        assert_eq!(mark(pid), gone);
    }

    #[test]
    fn a_helper_has_a_time_limit_and_may_leave_the_pipe_open() {
        let started = Instant::now();
        let out = run(
            Command::new("sh").args(["-c", "sleep 60 & echo hi"]),
            Duration::from_secs(20),
        );
        assert_eq!(out.ok().unwrap().stdout, "hi");
        let slow = run(Command::new("sleep").arg("60"), Duration::from_millis(200));
        assert!(slow.is_err());
        assert!(started.elapsed() < Duration::from_secs(20));
    }
}
