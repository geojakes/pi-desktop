//! Finding, naming and killing processes.

use std::collections::HashSet;
use std::io::{self, Read, Write};
use std::os::unix::process::CommandExt;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, OnceLock, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use nix::libc;
use nix::sys::resource::{Resource, getrlimit};
use nix::sys::signal::{Signal, kill, killpg};
use nix::sys::stat::{Mode, umask};
use nix::unistd::Pid;

use crate::journal::{Journal, JournalError};

/// How long a Pi left by an earlier host gets to exit by itself.
const LEFTOVER_GRACE: Duration = Duration::from_secs(2);
/// How long a killed process may take to go.
const KILL_WAIT: Duration = Duration::from_secs(5);
/// How long processes may take to hold still.
const STILL_WAIT: Duration = Duration::from_secs(1);
/// How long a host that stops waits for a busy helper.
const BUSY_WAIT: Duration = Duration::from_secs(5);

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

/// Kills the group of `leader` and all that it has started, unless it is
/// `busy` with something that must not be cut off. It is held still while that
/// is looked at, so that it cannot begin. False if it lives on.
pub fn kill_unless(leader: Pid, busy: &dyn Fn() -> bool) -> bool {
    if busy() {
        return false;
    }
    let _ = killpg(leader, Signal::SIGSTOP);
    let deadline = Instant::now() + STILL_WAIT;
    let is_still = loop {
        let all = ps(&["-axo", "pgid=,stat="]);
        let mut group = all.lines().filter_map(|l| {
            let (group, stat) = l.trim().split_once(char::is_whitespace)?;
            (group.parse() == Ok(leader.as_raw())).then(|| stat.trim())
        });
        if group.all(|stat| stat.starts_with(['T', 'Z'])) {
            break true;
        }
        if Instant::now() >= deadline {
            break false;
        }
        thread::sleep(Duration::from_millis(2));
    };
    if !is_still || busy() {
        let _ = killpg(leader, Signal::SIGCONT);
        return false;
    }
    kill_tree(leader);
    true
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
/// [`prepare`].
pub fn make_private_files() {
    let old = umask(Mode::from_bits_truncate(0o077));
    let _ = USERS_UMASK.set(old);
}

/// More files than pi-host ever has open.
const MOST_FILES: u64 = 10240;

/// From now on, what this process starts inherits only its input and output.
/// macOS can't make a pipe or a socket that is not inherited: it has to be
/// marked just after, and a program that another thread starts in between
/// gets it too. It would then hold it open for as long as it runs, and whoever
/// waits for its end waits for ever.
///
/// Async-signal-safe, for use between fork and exec.
pub fn keep_files() {
    let most = getrlimit(Resource::RLIMIT_NOFILE).map_or(MOST_FILES, |(soft, _)| soft);
    for file in 3..most.min(MOST_FILES) as i32 {
        // SAFETY: this only marks a file. If there is none, it fails.
        unsafe { libc::fcntl(file, libc::F_SETFD, libc::FD_CLOEXEC) };
    }
}

/// Prepares `cmd`, which may run for long: it inherits no files (see
/// [`keep_files`]), and gets this umask, or else the one that this process
/// was started with.
pub fn prepare(cmd: &mut Command, mode: Option<Mode>) {
    // SAFETY: keep_files is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            keep_files();
            Ok(())
        });
    }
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

/// Tells that a helper must not be killed now.
pub type Busy = Arc<dyn Fn() -> bool + Send + Sync>;

/// The helpers that are running, to kill when the host has to stop before they
/// are done.
static HELPERS: Mutex<Helpers> = Mutex::new(Helpers {
    running: Vec::new(),
    is_over: false,
});

struct Helpers {
    running: Vec<(Pid, Busy)>,
    /// The host stops: no new one may start.
    is_over: bool,
}

/// Keeps a helper among [`HELPERS`].
pub struct Listed(Pid);

impl Drop for Listed {
    fn drop(&mut self) {
        let mut helpers = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
        helpers.running.retain(|(pid, _)| *pid != self.0);
    }
}

/// Starts a helper that leads a process group of its own. A host that stops
/// kills it, but not while it is `busy`.
pub fn start(cmd: &mut Command, busy: Busy) -> io::Result<(Child, Listed)> {
    let mut helpers = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
    if helpers.is_over {
        return Err(io::Error::other("pi-host is stopping"));
    }
    let child = cmd.spawn()?;
    let pid = Pid::from_raw(child.id() as i32);
    helpers.running.push((pid, busy));
    Ok((child, Listed(pid)))
}

pub struct Finished {
    /// `None` if a signal ended it.
    pub code: Option<i32>,
    pub stdout: String,
}

/// Runs a helper program in a session of its own, for at most `limit`. Its
/// output counts only up to its exit: a background process that it leaves
/// may hold the pipe open.
pub fn run(cmd: &mut Command, limit: Duration) -> Result<Finished, String> {
    run_unless(cmd, "", limit, || false, Arc::new(|| false))
}

/// Like [`run`], but kills the program, with all that it has started, also when
/// `needless` says so. It is never killed while it is `busy`. It can read a
/// short `input`.
pub fn run_unless(
    cmd: &mut Command,
    input: &str,
    limit: Duration,
    needless: impl Fn() -> bool,
    busy: Busy,
) -> Result<Finished, String> {
    let (code, stdout) = run_until(cmd, input, limit, u64::MAX, needless, busy)?;
    Ok(Finished {
        code,
        stdout: String::from_utf8_lossy(&stdout).trim().to_owned(),
    })
}

/// Like [`run`], but returns the first `most` bytes that the program writes,
/// as they are. It cannot write more, which ends most programs.
pub fn read_from(
    cmd: &mut Command,
    limit: Duration,
    most: u64,
) -> Result<(Option<i32>, Vec<u8>), String> {
    run_until(cmd, "", limit, most, || false, Arc::new(|| false))
}

/// All of the above.
pub fn run_until(
    cmd: &mut Command,
    input: &str,
    limit: Duration,
    most: u64,
    needless: impl Fn() -> bool,
    busy: Busy,
) -> Result<(Option<i32>, Vec<u8>), String> {
    let name = cmd.get_program().to_string_lossy().into_owned();
    // SAFETY: setsid is async-signal-safe. Without a session of its own, an
    // interactive shell would fight over the terminal pi-host runs in.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid()?;
            Ok(())
        });
    }
    prepare(cmd, None);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    let (mut child, listed) = start(cmd, busy.clone()).map_err(|e| format!("{name}: {e}"))?;
    let pid = Pid::from_raw(child.id() as i32);

    // This fits into the pipe, so it does not wait.
    let _ = child
        .stdin
        .take()
        .expect("piped")
        .write_all(input.as_bytes());
    let mut out = child.stdout.take().expect("piped").take(most);
    let (send, output) = mpsc::channel();
    thread::spawn(move || {
        let mut buf = [0; 16 * 1024];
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
            Ok(None) => {
                if (Instant::now() >= deadline || needless()) && kill_unless(pid, &*busy) {
                    let _ = child.wait();
                    break None;
                }
                thread::sleep(Duration::from_millis(10));
            }
            Err(_) => {
                kill_tree(pid);
                let _ = child.wait();
                break None;
            }
        }
    };
    drop(listed);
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
    Ok((status.code(), stdout))
}

/// Kills the helpers that are running, and lets no new one start. One that stays busy is left to end by
/// itself.
pub fn stop_helpers() {
    let deadline = Instant::now() + BUSY_WAIT;
    let mut helpers = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
    helpers.is_over = true;
    for (pid, busy) in &helpers.running {
        while !kill_unless(*pid, &**busy) && Instant::now() < deadline {
            thread::sleep(Duration::from_millis(20));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_process_that_has_exited_has_no_start_time() {
        let mut cmd = Command::new("sleep");
        prepare(&mut cmd, None);
        let mut child = cmd.arg("600").spawn().unwrap();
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
    fn a_busy_helper_is_left_alone() {
        use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
        let begun = Instant::now();
        let busy: Busy = Arc::new(move || begun.elapsed() < Duration::from_secs(1));
        let cmd = &mut Command::new("sleep");
        let ended = run_unless(cmd.arg("60"), "", Duration::from_secs(20), || true, busy);
        assert!(ended.is_err() && begun.elapsed() >= Duration::from_secs(1));

        // It begins in the moment before it is held still.
        let mut cmd = Command::new("sleep");
        prepare(&mut cmd, None);
        let child = &mut cmd.arg("60").process_group(0).spawn().unwrap();
        let pid = Pid::from_raw(child.id() as i32);
        let looks = AtomicUsize::new(0);
        assert!(!kill_unless(pid, &|| looks.fetch_add(1, Ordering::SeqCst) == 1));
        let stat = || ps(&["-o", "stat=", "-p", &pid.to_string()]);
        let deadline = Instant::now() + Duration::from_secs(10);
        while !stat().trim().starts_with('S') {
            assert!(Instant::now() < deadline, "it goes on: {}", stat());
        }
        let was_still = AtomicBool::new(false);
        let look = || {
            was_still.store(stat().trim().starts_with('T'), Ordering::SeqCst);
            false
        };
        assert!(kill_unless(pid, &look) && was_still.load(Ordering::SeqCst));
        child.wait().unwrap();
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

    /// True once `reader` has nothing more to come, so nobody holds the
    /// other end.
    fn ends(mut reader: io::PipeReader) -> bool {
        let (send, end) = mpsc::channel();
        thread::spawn(move || send.send(reader.read(&mut [0])));
        matches!(end.recv_timeout(Duration::from_secs(5)), Ok(Ok(0)))
    }

    #[test]
    fn what_is_started_inherits_no_other_files() {
        use std::os::fd::AsRawFd;
        let (reader, writer) = io::pipe().unwrap();
        let mut cmd = Command::new("sleep");
        let raw = writer.as_raw_fd();
        // What macOS does to a pipe that another thread is making just now.
        // SAFETY: fcntl is async-signal-safe.
        unsafe {
            cmd.pre_exec(move || {
                libc::fcntl(raw, libc::F_SETFD, 0);
                Ok(())
            });
        }
        prepare(&mut cmd, None);
        let mut child = cmd.arg("60").spawn().unwrap();
        drop((writer, cmd));
        let ended = ends(reader);
        child.kill().unwrap();
        child.wait().unwrap();
        assert!(ended, "the program holds a pipe of ours open");
    }

    /// A Pi stops when its input closes. On macOS, one that was started at
    /// the same moment could hold that input open.
    #[test]
    fn programs_started_together_do_not_hold_each_others_input() {
        let started: Vec<_> = (0..8)
            .map(|_| {
                thread::spawn(|| -> Vec<Child> {
                    let start = |_| {
                        let mut cmd = Command::new("cat");
                        prepare(&mut cmd, None);
                        let piped = cmd.stdin(Stdio::piped()).stdout(Stdio::null());
                        piped.spawn().unwrap()
                    };
                    (0..25).map(start).collect()
                })
            })
            .collect();
        let all = started.into_iter().flat_map(|t| t.join().unwrap());
        let mut all: Vec<Child> = all.collect();
        // One after the other, while the rest still run.
        let mut stuck = 0;
        for child in &mut all {
            drop(child.stdin.take());
            let deadline = Instant::now() + Duration::from_millis(500);
            while child.try_wait().unwrap().is_none() {
                if Instant::now() >= deadline {
                    stuck += 1;
                    break;
                }
                thread::sleep(Duration::from_millis(1));
            }
        }
        for child in &mut all {
            let _ = child.kill();
            let _ = child.wait();
        }
        assert_eq!(stuck, 0, "of 200 programs did not see their input close");
    }
}
