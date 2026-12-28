//! Finding, naming and killing processes.

use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use crate::journal::{Journal, JournalError};

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::*;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub use windows::*;

/// How long a Pi left by an earlier host gets to exit by itself.
const LEFTOVER_GRACE: Duration = Duration::from_secs(2);
/// How long a killed process may take to go.
const KILL_WAIT: Duration = Duration::from_secs(5);
/// How long a host that stops waits for a busy helper.
const BUSY_WAIT: Duration = Duration::from_secs(5);

/// Kills the group of `leader` and all that it has started, unless it is
/// `busy` with something that must not be cut off. It is held still while that
/// is looked at, so that it cannot begin. False if it lives on.
pub fn kill_unless(leader: Pid, busy: &dyn Fn() -> bool) -> bool {
    if busy() {
        return false;
    }
    let held = Held::hold(leader);
    if !held.is_still() || busy() {
        held.let_go();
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
        forget(self.0);
    }
}

pub fn pid_of(child: &Child) -> Pid {
    Pid::from_raw(child.id() as i32)
}

/// Starts a helper that leads a process group of its own. A host that stops
/// kills it, but not while it is `busy`.
pub fn start(cmd: &mut Command, busy: Busy) -> io::Result<(Child, Listed)> {
    start_with(cmd, busy, spawn_leader)
}

fn start_with(
    cmd: &mut Command,
    busy: Busy,
    spawn: fn(&mut Command) -> io::Result<Child>,
) -> io::Result<(Child, Listed)> {
    let mut helpers = HELPERS.lock().unwrap_or_else(|e| e.into_inner());
    if helpers.is_over {
        return Err(io::Error::other("pi-host is stopping"));
    }
    let child = spawn(cmd)?;
    let pid = pid_of(&child);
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
    prepare(cmd, None);
    cmd.stdin(Stdio::piped()).stdout(Stdio::piped());
    // An interactive shell would fight over the terminal pi-host runs in.
    let (mut child, listed) =
        start_with(cmd, busy.clone(), spawn_apart).map_err(|e| format!("{name}: {e}"))?;
    let pid = pid_of(&child);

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
    // Until all have closed it. What a shell leaves behind may never do so, and
    // on a busy computer the reader can take a moment to be woken.
    while let Ok(bytes) = output.recv_timeout(Duration::from_secs(1)) {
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

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use nix::libc;
    use std::os::unix::process::CommandExt;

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
}
