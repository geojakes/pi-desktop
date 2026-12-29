//! Processes on macOS and Linux.

use std::collections::HashSet;
use std::io::{self, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::OnceLock;
use std::thread;
use std::time::{Duration, Instant};

use nix::libc;
use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::resource::{Resource, getrlimit, setrlimit};
use nix::sys::signal::{Signal, kill, killpg};
use nix::sys::stat::umask;
use signal_hook::consts::{SIGINT, SIGTERM};
use signal_hook::iterator::Signals;

pub use nix::sys::stat::Mode;
pub use nix::unistd::Pid;

/// How long processes may take to hold still.
const STILL_WAIT: Duration = Duration::from_secs(1);

pub(super) fn ps(args: &[&str]) -> String {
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

/// Ends what a leader that has exited left in its group.
pub fn end_group(leader: Pid) {
    let _ = killpg(leader, Signal::SIGKILL);
}

/// Called once a leader has been waited for.
pub fn forget(_leader: Pid) {}

/// A process group that is held still.
pub struct Held(Pid, bool);

impl Held {
    pub fn hold(leader: Pid) -> Self {
        let _ = killpg(leader, Signal::SIGSTOP);
        let deadline = Instant::now() + STILL_WAIT;
        loop {
            let all = ps(&["-axo", "pgid=,stat="]);
            let mut group = all.lines().filter_map(|l| {
                let (group, stat) = l.trim().split_once(char::is_whitespace)?;
                (group.parse() == Ok(leader.as_raw())).then(|| stat.trim())
            });
            if group.all(|stat| stat.starts_with(['T', 'Z'])) {
                return Self(leader, true);
            }
            if Instant::now() >= deadline {
                return Self(leader, false);
            }
            thread::sleep(Duration::from_millis(2));
        }
    }

    pub fn is_still(&self) -> bool {
        self.1
    }

    pub fn let_go(self) {
        let _ = killpg(self.0, Signal::SIGCONT);
    }
}

/// Starts a program that leads a process group of its own, for [`kill_tree`].
pub fn spawn_leader(cmd: &mut Command) -> io::Result<Child> {
    cmd.process_group(0).spawn()
}

/// Starts a program in a session of its own, so also without a terminal.
pub fn spawn_apart(cmd: &mut Command) -> io::Result<Child> {
    // SAFETY: setsid is async-signal-safe.
    unsafe {
        cmd.pre_exec(|| {
            nix::unistd::setsid()?;
            Ok(())
        });
    }
    cmd.spawn()
}

/// Starts a program that outlives this one and what started it: it does not
/// get the signals of their terminal.
pub fn spawn_for_long(cmd: &mut Command) -> io::Result<()> {
    spawn_apart(cmd).map(|_| ())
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

/// Calls `then` when somebody asks this process to end. Only once.
pub fn when_asked_to_stop(then: impl FnOnce() + Send + 'static) -> io::Result<()> {
    let mut signals = Signals::new([SIGTERM, SIGINT])?;
    thread::spawn(move || {
        signals.forever().next();
        then();
    });
    Ok(())
}

/// Each session holds a few files, and macOS allows 256 by default.
pub fn allow_many_files() {
    if let Ok((soft, hard)) = getrlimit(Resource::RLIMIT_NOFILE)
        && soft < MOST_FILES
    {
        let _ = setrlimit(Resource::RLIMIT_NOFILE, hard.min(MOST_FILES), hard);
    }
}

/// The input of a program that may stop reading it.
pub struct Input(ChildStdin);

/// What became of a write to an [`Input`].
pub struct Written {
    /// How many bytes got through, or may have.
    pub bytes: usize,
    /// The program does not read.
    pub is_stuck: bool,
}

impl Input {
    pub fn new(stdin: ChildStdin) -> io::Result<Self> {
        use nix::fcntl::{FcntlArg, OFlag, fcntl};
        let flags = OFlag::from_bits_retain(fcntl(&stdin, FcntlArg::F_GETFL)?);
        fcntl(&stdin, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
        Ok(Self(stdin))
    }

    /// Writes all of it, or what the program takes within this time.
    pub fn write(&mut self, bytes: &[u8], patience: Duration) -> Written {
        let deadline = Instant::now() + patience;
        let (mut rest, mut is_stuck) = (bytes, false);
        while !rest.is_empty() {
            match self.0.write(rest) {
                Ok(0) => break,
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == io::ErrorKind::WouldBlock => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        is_stuck = true;
                        break;
                    }
                    let left = PollTimeout::try_from(left).unwrap_or(PollTimeout::MAX);
                    let _ = poll(&mut [PollFd::new(self.0.as_fd(), PollFlags::POLLOUT)], left);
                }
                Err(_) => break,
            }
        }
        Written {
            bytes: bytes.len() - rest.len(),
            is_stuck,
        }
    }
}
