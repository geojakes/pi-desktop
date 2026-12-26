//! One session: one Pi process, its journal, and the clients watching it.
//!
//! All state sits behind one lock with one condition variable. Clients pull:
//! each connection's writer thread calls [`Session::next`], which reads the
//! journal from that client's own position. A slow client therefore costs
//! nothing but its place in the journal, and replay and live delivery are
//! the same code.
//!
//! The behaviour is described in `protocol/schema` and checked by the
//! conformance suite.

use std::collections::{HashMap, VecDeque};
use std::io::{BufRead, BufReader, Write};
use std::os::fd::AsFd;
use std::os::unix::process::CommandExt;
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, mpsc};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use nix::poll::{PollFd, PollFlags, PollTimeout, poll};
use nix::sys::signal::{Signal, killpg};
use nix::sys::stat::Mode;
use nix::unistd::Pid;
use pi_session_protocol::{self as proto, Answer, PiCommand, Status};
use serde_json::{Value, json};

use crate::journal::{Change, Journal, JournalError};
use crate::presence::{Presence, Present};
use crate::process;

pub const HOST_NAME: &str = concat!("pi-host ", env!("CARGO_PKG_VERSION"));

/// Commands that only ask Pi something. The journal keeps the newest answer to
/// each. The list of models alone can take 100 KB.
const QUESTIONS: &[&str] = &[
    "get_available_models",
    "get_available_thinking_levels",
    "get_commands",
    "get_state",
];
/// In the journal's `meta`: a dialog was declined because nobody was there, and
/// no client has opened the session since.
const MISSED: &str = "missed";
/// How long Pi gets to exit after its stdin closes.
const STOP_GRACE: Duration = Duration::from_secs(5);
/// How long a command waits for Pi to start.
const START_WAIT: Duration = Duration::from_secs(30);
/// Commands that bring Pi a message of the user.
const MESSAGES: &[&str] = &["prompt", "steer", "follow_up"];
/// How long Pi gets to answer a message before it gets the next one, or is told
/// to stop. Pi works on what it reads side by side, so without this it could
/// stop first and then begin. It answers an extension's command only once that
/// is done, which can take minutes: the user can say more during that time.
const ANSWER_WAIT: Duration = Duration::from_secs(2);
/// The ids of commands that no client sent begin with this.
const HOSTS_OWN: &str = "host-";
/// How long Pi may leave a full stdin pipe unread before it counts as hung.
const WRITE_WAIT: Duration = Duration::from_secs(10);
/// Unexpected exits count toward the restart limit for this long.
const CRASH_WINDOW: Duration = Duration::from_secs(60);
/// The guard extension's status key: Pi has no open dialog any more. The
/// same key is in `assets/guard.ts`.
pub(crate) const DIALOGS_KEY: &str = "pi-host:dialogs";
/// When a dialog's own timeout passes, Pi's report and this host's timer
/// come at almost the same time. A report this close to it means a timeout.
const TIMEOUT_SLACK: Duration = Duration::from_millis(250);
/// How much of Pi's last stderr output is kept to say why it failed.
const STDERR_TAIL: usize = 1500;
/// Records handed to a client at a time.
const PAGE: usize = 256;

/// How to start Pi.
#[derive(Debug, Clone)]
pub struct PiLaunch {
    pub program: PathBuf,
    /// Arguments after `--mode rpc`.
    pub args: Vec<String>,
    pub cwd: Option<PathBuf>,
    /// The whole environment, or `None` to pass on pi-host's own.
    pub env: Option<Vec<(String, String)>>,
    /// `None`: the one that pi-host was started with.
    pub umask: Option<Mode>,
    /// Pi's version, when known.
    pub version: Option<String>,
}

/// Called at every start of Pi, so that a new Pi, a changed environment or a
/// new trust decision counts from the next start on. An error ends the
/// attempt: it says why Pi cannot run, for the user to read.
pub type LaunchPi = Box<dyn Fn() -> Result<PiLaunch, String> + Send + Sync>;

/// What a list of sessions wants to know.
pub enum News<'a> {
    /// The status, and whether a dialog is open. One of them has changed.
    State(Status, bool),
    /// A turn has ended. Comes before the status that follows from it.
    TurnEnded { failed: bool },
    /// Pi began to work on this prompt.
    Prompt(&'a str),
    /// The session's name in Pi has changed.
    Name(&'a str),
    /// The model provider that Pi uses.
    Provider(&'a str),
}

/// Called with the session locked, so it must not call back.
pub type Observer = Box<dyn Fn(News) + Send + Sync>;

/// Asked before each command: why the session takes none now. Called with the
/// session locked, so it must not call back.
pub type Refuse = Box<dyn Fn() -> Option<String> + Send + Sync>;

pub struct Config {
    pub launch: LaunchPi,
    /// Pi's version, when known before the first start.
    pub pi_version: Option<String>,
    /// Start Pi now. Otherwise the first command does.
    pub start_now: bool,
    pub observer: Option<Observer>,
    pub refuse: Option<Refuse>,
    /// Stop Pi after this long idle. `None` keeps it running.
    pub idle_timeout: Option<Duration>,
    /// Give up after this many unexpected exits within a minute.
    pub max_restarts: u32,
    /// The clients of this session and of whatever else the host serves.
    pub presence: Arc<Presence>,
    /// Decline a dialog after this long without any of them.
    pub unattended_timeout: Duration,
}

struct OpenDialog {
    id: String,
    pi_id: String,
    method: String,
    /// A select dialog's options.
    options: Vec<String>,
    asked: Instant,
    /// When the dialog's own timeout passes.
    times_out: Option<Instant>,
    seq: u64,
    line: String,
}

struct RunningPi {
    /// Pi leads its own process group.
    group: Pid,
    /// `None` once the host has asked Pi to stop.
    stdin: Option<ChildStdin>,
}

/// Where a client is in the journal.
enum Reading {
    /// Before `resumeFrom`: no numbered messages.
    NotYet,
    /// Replaying toward the present. Open dialogs announced before `from`
    /// are sent again at the end.
    Replay {
        cursor: u64,
        from: u64,
    },
    Live {
        cursor: u64,
    },
}

struct Client {
    /// Messages for this client alone (welcome, acks, errors, replay).
    outbox: VecDeque<String>,
    reading: Reading,
    /// Close the connection once the outbox is empty.
    closing: bool,
    _present: Present,
}

/// A command that Pi has not answered.
struct Unanswered {
    kind: String,
    sent: Instant,
    prompt: Option<SentPrompt>,
    /// Pi was told to stop after it got this message. If it still begins with
    /// it, it is told again.
    stopped: bool,
}

impl Unanswered {
    fn new(kind: &str) -> Self {
        Self {
            kind: kind.into(),
            sent: Instant::now(),
            prompt: None,
            stopped: false,
        }
    }

    fn is_message(&self) -> bool {
        MESSAGES.contains(&&*self.kind)
    }
}

/// A prompt that Pi got.
struct SentPrompt {
    text: String,
    /// The number of the last message before it.
    seq: u64,
}

/// A command that Pi has not got.
struct Waiting {
    /// Who gets the ack: more than one connection after a retry.
    conns: Vec<u64>,
    client: String,
    key: String,
    command: PiCommand,
    /// `State::stops` when it came.
    stops: u64,
    /// When it became the next one.
    first_since: Option<Instant>,
    /// Pi was started for it.
    asked: bool,
}

/// What to do with the next command.
enum Step {
    Wait(Duration),
    Deliver,
    Refuse(&'static str, String),
}

struct State {
    journal: Journal,
    epoch: u64,
    /// The current epoch has no Pi process yet.
    epoch_unused: bool,
    status: Status,
    observer: Option<Observer>,
    /// The last prompt that was given to Pi.
    prompt: Option<String>,
    pi_version: Option<String>,
    /// The end of what Pi wrote to stderr since it was started.
    stderr: String,
    clients: HashMap<u64, Client>,
    next_client: u64,
    dialogs: Vec<OpenDialog>,
    presence: Arc<Presence>,
    unattended_timeout: Duration,
    /// See `MISSED`.
    missed: bool,
    pi: Option<RunningPi>,
    /// The first record of the turn Pi is running.
    turn_start: Option<u64>,
    /// Pi's latest answer ends with an error. Pi may try again.
    has_error: bool,
    compacting: bool,
    /// Commands that Pi has not answered yet, by host id.
    unanswered: HashMap<String, Unanswered>,
    /// The last message that Pi got, if it has not answered it, and when it
    /// got it.
    unanswered_message: Option<(String, Instant)>,
    /// There is an `abort` that Pi has not answered, which it does after the
    /// turn has settled. Until then every dialog is cancelled, also new
    /// ones, so that nothing keeps the turn alive.
    aborting: bool,
    last_activity: Instant,
    crashes: Vec<Instant>,
    /// Pi should be running.
    want_running: bool,
    /// Pi was asked to stop and has not exited yet.
    stopping: bool,
    /// A command arrived while Pi was stopping.
    restart_after_stop: bool,
    /// How often the session was stopped. Commands that came before a stop do
    /// not start Pi after it.
    stops: u64,
    /// Pi was started with settings that no longer hold. It is replaced as
    /// soon as it has nothing to do.
    outdated: bool,
    /// The host is about to exit, and takes no more commands.
    retiring: bool,
    /// The host is exiting.
    shutdown: bool,
    /// The supervisor has returned: no Pi runs and none will.
    finished: bool,
    /// Output is accepted only from the Pi of this epoch.
    listening_to: Option<u64>,
    /// Set when the journal cannot be written. Nothing may be sent that is
    /// not journaled, so the session ends.
    broken: Option<String>,
    /// In the order in which Pi gets them.
    waiting: VecDeque<Waiting>,
}

pub struct Session {
    launch: LaunchPi,
    refuse: Option<Refuse>,
    idle_timeout: Option<Duration>,
    max_restarts: u32,
    presence: Arc<Presence>,
    state: Mutex<State>,
    changed: Condvar,
}

type Guard<'a> = MutexGuard<'a, State>;

impl Session {
    /// Takes over the journal. Every start of a host begins a new epoch.
    pub fn start(journal: Journal, config: Config) -> Result<Arc<Self>, JournalError> {
        let left_open = journal.open_dialogs()?;
        let missed = journal.meta(MISSED)?.is_some_and(|m| m == "1");
        let epoch = next_epoch(journal.last_epoch());
        let first = if config.start_now {
            Status::Starting
        } else {
            Status::Stopped
        };
        let session = Arc::new(Self {
            launch: config.launch,
            refuse: config.refuse,
            idle_timeout: config.idle_timeout,
            max_restarts: config.max_restarts,
            presence: config.presence.clone(),
            state: Mutex::new(State {
                journal,
                epoch,
                epoch_unused: true,
                status: first,
                observer: config.observer,
                prompt: None,
                pi_version: config.pi_version,
                stderr: String::new(),
                clients: HashMap::new(),
                next_client: 1,
                dialogs: Vec::new(),
                presence: config.presence,
                unattended_timeout: config.unattended_timeout,
                missed,
                pi: None,
                turn_start: None,
                has_error: false,
                compacting: false,
                unanswered: HashMap::new(),
                unanswered_message: None,
                aborting: false,
                last_activity: Instant::now(),
                crashes: Vec::new(),
                want_running: config.start_now,
                stopping: false,
                restart_after_stop: false,
                stops: 0,
                outdated: false,
                retiring: false,
                shutdown: false,
                finished: false,
                listening_to: None,
                broken: None,
                waiting: VecDeque::new(),
            }),
            changed: Condvar::new(),
        });
        {
            let mut st = session.lock();
            // The Pi that asked these died with the previous host.
            for id in left_open {
                st.close_dialog(&id, "piExited", None);
            }
            // The epoch is in the journal, and on disk, before any client
            // can hear of it.
            st.report_status(None);
        }
        if let Some(why) = &session.lock().broken {
            return Err(JournalError::Broken(why.clone()));
        }
        let s = session.clone();
        spawn("supervise", move || {
            s.supervise();
            s.lock().finished = true;
            s.changed.notify_all();
        });
        let s = session.clone();
        spawn("idle", move || s.watch_idle());
        let s = session.clone();
        spawn("commands", move || s.pass_on_commands());
        Ok(session)
    }

    fn lock(&self) -> Guard<'_> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn wait<'a>(&self, st: Guard<'a>) -> Guard<'a> {
        self.changed.wait(st).unwrap_or_else(|e| e.into_inner())
    }

    fn wait_for<'a>(&self, st: Guard<'a>, time: Duration) -> Guard<'a> {
        self.changed
            .wait_timeout(st, time)
            .unwrap_or_else(|e| e.into_inner())
            .0
    }

    /// Stops Pi for good and returns once it has exited and clients had a
    /// moment to read the last messages.
    pub fn shut_down(&self) {
        let mut st = self.lock();
        st.shutdown = true;
        st.want_running = false;
        self.ask_pi_to_stop(&mut st);
        self.changed.notify_all();
        let deadline = Instant::now() + STOP_GRACE + Duration::from_secs(1);
        while !st.finished && Instant::now() < deadline {
            st = self.wait_for(st, Duration::from_millis(100));
        }
        for c in st.clients.values_mut() {
            c.closing = true;
        }
        self.changed.notify_all();
        let deadline = Instant::now() + Duration::from_secs(1);
        while !st.clients.is_empty() && Instant::now() < deadline {
            st = self.wait_for(st, Duration::from_millis(100));
        }
    }

    /// Stops Pi. The session stays, and the next command starts Pi again.
    pub fn stop(&self) {
        let mut st = self.lock();
        st.want_running = false;
        st.restart_after_stop = false;
        st.stops += 1;
        self.ask_pi_to_stop(&mut st);
        self.changed.notify_all();
    }

    /// Has the next command go to a new Pi, which starts with the settings of
    /// then. What Pi does now is not interrupted, but it stops right after.
    pub fn renew_pi(&self) {
        self.lock().outdated = true;
        self.changed.notify_all();
    }

    /// Sends Pi a command of the host's own, if Pi runs: `command` is called
    /// only then.
    pub fn tell_pi(&self, command: impl FnOnce() -> Option<Value>) {
        let mut st = self.lock();
        if st.pi_ready()
            && let Some(command) = command()
        {
            st.write_to_pi(&command);
        }
    }

    /// Takes no more commands from now on. False, and nothing changes, if Pi
    /// has something to do or waits for an answer.
    pub fn retire(&self) -> bool {
        let mut st = self.lock();
        st.retiring = !st.is_busy();
        st.retiring
    }

    /// Takes commands again after [`Session::retire`].
    pub fn carry_on(&self) {
        self.lock().retiring = false;
    }

    pub fn is_broken(&self) -> bool {
        self.lock().broken.is_some()
    }

    /// Waits until the session can no longer run, and says why.
    pub fn wait_until_broken(&self) -> String {
        let mut st = self.lock();
        loop {
            if let Some(why) = &st.broken {
                return why.clone();
            }
            st = self.wait(st);
        }
    }

    // ----- Pi -----

    /// Closes Pi's stdin, and kills Pi if it does not exit in time.
    fn ask_pi_to_stop(&self, st: &mut State) {
        let Some(pi) = &mut st.pi else { return };
        if pi.stdin.take().is_some() {
            st.stopping = true;
        }
    }

    fn supervise(self: &Arc<Self>) {
        loop {
            {
                let mut st = self.lock();
                while !st.want_running && !st.shutdown {
                    // Stopped while it was between two starts.
                    if !matches!(st.status, Status::Stopped | Status::Failed) {
                        st.set_status(Status::Stopped);
                        self.changed.notify_all();
                    }
                    st = self.wait(st);
                }
                if st.shutdown || st.broken.is_some() {
                    return;
                }
                if !std::mem::take(&mut st.epoch_unused) {
                    st.epoch = next_epoch(st.epoch);
                }
                // `launch` finds out what holds now.
                st.outdated = false;
                st.set_status(Status::Starting);
                self.changed.notify_all();
            }
            let started = Instant::now();
            // Trying again does not help if there is no way to start Pi.
            let (why, hopeless) = match (self.launch)() {
                Err(why) => (why, true),
                Ok(launch) => match self.run_pi(&launch) {
                    Ok(why) => (why, false),
                    Err(e) => {
                        let pi = launch.program.display();
                        (format!("could not start {pi}: {e}"), false)
                    }
                },
            };

            let mut st = self.lock();
            st.pi = None;
            for id in st.dialogs.iter().map(|d| d.id.clone()).collect::<Vec<_>>() {
                let reason = if st.stopping { "stopped" } else { "piExited" };
                st.close_dialog(&id, reason, None);
            }
            if st.turn_start.take().is_some() && !st.stopping {
                st.tell(News::TurnEnded { failed: true });
            }
            st.compacting = false;
            st.unanswered.clear();
            st.unanswered_message = None;
            st.aborting = false;
            if std::mem::take(&mut st.stopping) || st.shutdown {
                st.set_status(Status::Stopped);
                st.want_running = std::mem::take(&mut st.restart_after_stop) && !st.shutdown;
                self.changed.notify_all();
                continue;
            }
            // Pi's own words stay out of the log: they can quote anything.
            pi_session_wire::log!("pi-host: {}", why.lines().next().unwrap_or_default());
            let now = Instant::now();
            st.crashes.retain(|t| now - *t < CRASH_WINDOW);
            st.crashes.push(now);
            let crashes = st.crashes.len() as u32;
            if hopeless || crashes > self.max_restarts {
                st.want_running = false;
                st.set_status_because(Status::Failed, &why);
                self.changed.notify_all();
                continue;
            }
            st.set_status_because(Status::Restarting, &why);
            self.changed.notify_all();
            // Back off 50 ms, 100 ms ... 1.6 s, unless Pi ran for a while.
            let delay = if started.elapsed() > Duration::from_secs(30) {
                50
            } else {
                50 << (crashes - 1).min(5)
            };
            let until = now + Duration::from_millis(delay);
            while !st.shutdown && st.want_running && Instant::now() < until {
                let left = until.saturating_duration_since(Instant::now());
                st = self.wait_for(st, left);
            }
        }
    }

    /// Starts Pi and reads its output until it has exited. Returns how it
    /// ended.
    fn run_pi(self: &Arc<Self>, launch: &PiLaunch) -> std::io::Result<String> {
        let mut cmd = Command::new(&launch.program);
        cmd.args(["--mode", "rpc"]).args(&launch.args);
        if let Some(cwd) = &launch.cwd {
            cmd.current_dir(cwd);
        }
        if let Some(env) = &launch.env {
            cmd.env_clear()
                .envs(env.iter().map(|(k, v)| (k.as_str(), v.as_str())));
        }
        process::with_umask(&mut cmd, launch.umask);
        let mut child = cmd
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .process_group(0)
            .spawn()?;
        let stdin = child.stdin.take().expect("piped");
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        set_nonblocking(&stdin)?;
        let group = Pid::from_raw(child.id() as i32);
        let mark = process::mark(group);
        let epoch;
        {
            let mut st = self.lock();
            epoch = st.epoch;
            st.stderr.clear();
            if launch.version.is_some() {
                st.pi_version = launch.version.clone();
            }
            st.listening_to = Some(epoch);
            st.pi = Some(RunningPi {
                group,
                stdin: Some(stdin),
            });
            if let Err(e) = st.journal.set_meta("pi_process", &mark) {
                st.fail(e);
            }
            st.last_activity = Instant::now();
            st.set_status(Status::Idle);
            if st.shutdown || !st.want_running {
                self.ask_pi_to_stop(&mut st);
            }
            self.changed.notify_all();
        }
        let (stderr_done, stderr_read) = mpsc::channel();
        let session = self.clone();
        spawn("pi-stderr", move || {
            for line in BufReader::new(stderr).split(b'\n').map_while(Result::ok) {
                let line = String::from_utf8_lossy(&line);
                let mut st = session.lock();
                if st.epoch == epoch {
                    st.keep_stderr(&line);
                }
            }
            let _ = stderr_done.send(());
        });
        let (done, reader_done) = mpsc::channel();
        let session = self.clone();
        spawn("pi-stdout", move || {
            session.read_pi(stdout, epoch);
            let _ = done.send(());
        });
        let ended = self.reap(child);
        // Pi's last words are usually read by now. A process it left behind
        // may hold its output open for ever, so do not wait for that.
        let _ = reader_done.recv_timeout(Duration::from_secs(1));
        let _ = stderr_read.recv_timeout(Duration::from_secs(1));
        let mut st = self.lock();
        st.listening_to = None;
        let last_words = st.stderr.trim();
        Ok(if last_words.is_empty() {
            format!("Pi stopped unexpectedly ({ended})")
        } else {
            format!("Pi stopped unexpectedly ({ended}). It wrote:\n{last_words}")
        })
    }

    /// Waits for Pi to exit; kills it `STOP_GRACE` after the host asked it
    /// to stop or after its stdout closed. Also closes dialogs whose timeout
    /// has passed, since this loop runs for as long as Pi does.
    fn reap(&self, mut child: Child) -> String {
        let mut stop_by: Option<Instant> = None;
        let mut killed = false;
        loop {
            let mut st = self.lock();
            // Reaped under the lock: nobody can signal a reused pid.
            let ended = child.try_wait();
            if !matches!(ended, Ok(None)) {
                if let Some(pi) = st.pi.take() {
                    // Whatever Pi left in its group would hold its stdout.
                    let _ = killpg(pi.group, Signal::SIGKILL);
                }
                return match ended {
                    Ok(Some(status)) => status.to_string(),
                    _ => "unknown exit status".into(),
                };
            }
            let Some(pi) = &st.pi else {
                return "gone".into();
            };
            let mut pause = Duration::from_secs(1);
            if pi.stdin.is_none() {
                let by = *stop_by.get_or_insert_with(|| Instant::now() + STOP_GRACE);
                if Instant::now() >= by && !killed {
                    process::kill_tree(pi.group);
                    killed = true;
                }
                // An exit closes stdout, which wakes this through `read_pi`.
                pause = Duration::from_millis(20);
            } else {
                let next = [st.close_timed_out_dialogs(), st.close_unattended_dialogs()];
                pause = next.into_iter().flatten().fold(pause, Duration::min);
            }
            self.changed.notify_all();
            drop(self.wait_for(st, pause));
        }
    }

    fn read_pi(&self, stdout: impl std::io::Read, epoch: u64) {
        // Split on LF only: U+2028 is valid inside a JSON string.
        for line in BufReader::new(stdout).split(b'\n').map_while(Result::ok) {
            let line = line.strip_suffix(b"\r").unwrap_or(&line);
            if line.is_empty() {
                continue;
            }
            match serde_json::from_slice::<Value>(line) {
                Ok(record) if record.get("type").is_some_and(Value::is_string) => {
                    let mut st = self.lock();
                    if st.listening_to != Some(epoch) {
                        return;
                    }
                    st.on_record(record);
                    self.changed.notify_all();
                }
                // What it says stays out of the log: it can be a part of a reply.
                _ => pi_session_wire::log!(
                    "pi-host: ignoring a line from Pi that is not a record ({} bytes)",
                    line.len()
                ),
            }
        }
        // Pi has nothing more to say. If it is still alive, it is told to go.
        let mut st = self.lock();
        if st.listening_to == Some(epoch)
            && let Some(pi) = &mut st.pi
        {
            pi.stdin = None;
        }
        self.changed.notify_all();
    }

    fn watch_idle(&self) {
        let mut st = self.lock();
        while !st.shutdown {
            if st.outdated && st.pi_ready() && !st.is_busy() {
                self.ask_pi_to_stop(&mut st);
                continue;
            }
            let idle = st.status == Status::Idle
                && st.dialogs.is_empty()
                && st.unanswered.is_empty()
                && !st.stopping;
            let (Some(timeout), true) = (self.idle_timeout, idle) else {
                st = self.wait(st);
                continue;
            };
            let left = timeout.saturating_sub(st.last_activity.elapsed());
            if left.is_zero() {
                self.ask_pi_to_stop(&mut st);
                if !st.stopping {
                    // Pi is exiting by itself; its supervisor takes over.
                    st = self.wait(st);
                }
            } else {
                st = self.wait_for(st, left);
            }
        }
    }

    // ----- clients -----

    /// Adds a client that has said hello, and queues its welcome.
    pub fn join(&self, protocol: u64) -> u64 {
        let mut st = self.lock();
        let conn = st.next_client;
        st.next_client += 1;
        let welcome = json!({"welcome": {
            "protocol": protocol,
            "host": HOST_NAME,
            "journal": st.journal.id(),
            "pi": st.pi_version,
            "epoch": st.epoch,
            "seq": st.journal.last_seq(),
            "status": st.status,
            "openDialogs": st.dialogs.iter().map(|d| &d.id).collect::<Vec<_>>(),
        }});
        st.clients.insert(
            conn,
            Client {
                outbox: VecDeque::from([proto::encode(&welcome)]),
                reading: Reading::NotYet,
                closing: false,
                _present: self.presence.enter(),
            },
        );
        st.set_missed(false);
        self.changed.notify_all();
        conn
    }

    pub fn leave(&self, conn: u64) {
        let mut st = self.lock();
        st.clients.remove(&conn);
        st.prune();
        self.changed.notify_all();
    }

    /// Queues an `error` for one client.
    pub fn error(&self, conn: u64, message: &str) {
        self.lock().send(conn, &error(message));
        self.changed.notify_all();
    }

    /// The next messages for a client, waiting until there are some. `None`
    /// when the connection should close.
    pub fn next(&self, conn: u64) -> Option<Vec<String>> {
        let mut st = self.lock();
        loop {
            match st.take_messages(conn) {
                Ok(Some(messages)) if !messages.is_empty() => return Some(messages),
                Ok(Some(_)) => {}
                Ok(None) => return None,
                Err(e) => {
                    st.fail(e);
                    self.changed.notify_all();
                    return None;
                }
            }
            if st.clients.get(&conn)?.closing || st.broken.is_some() {
                return None;
            }
            st = self.wait(st);
        }
    }

    pub fn resume(&self, conn: u64, journal: &str, epoch: u64, seq: u64) {
        let mut st = self.lock();
        let (from, reset) = match st.replay_start(journal, epoch, seq) {
            Ok(start) => start,
            Err(e) => {
                st.fail(e);
                self.changed.notify_all();
                return;
            }
        };
        let Some(client) = st.clients.get_mut(&conn) else {
            return;
        };
        if !matches!(client.reading, Reading::NotYet) {
            let line = error("resumeFrom was already sent on this connection");
            st.send(conn, &line);
        } else {
            client.reading = Reading::Replay {
                cursor: from - 1,
                from,
            };
            st.send(conn, &json!({"replay": {"from": from, "reset": reset}}));
        }
        self.changed.notify_all();
    }

    /// Takes a command, which gets its ack once Pi has it, or cannot have it.
    pub fn command(&self, conn: u64, client: &str, key: &str, command: PiCommand) {
        let mut st = self.lock();
        self.changed.notify_all();
        let same = |w: &&mut Waiting| w.client == client && w.key == key;
        if let Some(first) = st.waiting.iter_mut().find(same) {
            // A retry gets what comes of the first try.
            return first.conns.push(conn);
        }
        match st.journal.ack(client, key, proto::COMMAND_KEY_TTL) {
            Ok(None) => {}
            Ok(Some(line)) => return st.send_line(conn, line),
            Err(e) => return st.fail(e),
        }
        if st.retiring || st.shutdown {
            return self.send_away(&mut st, conn);
        }
        if command.kind() == "abort" {
            if let Err(e) = st.withdraw_messages() {
                return st.fail(e);
            }
            // A dialog may be what keeps Pi from answering the message that
            // the abort waits for.
            if st.unanswered_message.is_some() {
                st.cancel_dialogs_to_stop();
            }
        }
        let stops = st.stops;
        st.waiting.push_back(Waiting {
            conns: vec![conn],
            client: client.into(),
            key: key.into(),
            command,
            stops,
            first_since: None,
            asked: false,
        });
    }

    /// Gives Pi one command after the other. The ack is queued under the same
    /// lock that journals Pi's output, so the client gets it before anything
    /// the command causes.
    fn pass_on_commands(&self) {
        let mut st = self.lock();
        while !st.shutdown && st.broken.is_none() {
            let Some(mut next) = st.waiting.pop_front() else {
                st = self.wait(st);
                continue;
            };
            let ack = match self.step(&mut st, &mut next) {
                Step::Wait(time) => {
                    st.waiting.push_front(next);
                    st = self.wait_for(st, time);
                    continue;
                }
                Step::Refuse(code, why) => Ok(refusal(&next.key, code, &why)),
                Step::Deliver => self
                    .deliver(&mut st, &next.client, &next.key, next.command)
                    .map(|ack| {
                        ack.unwrap_or_else(|| {
                            refusal(&next.key, "unavailable", "could not write to Pi")
                        })
                    }),
            };
            match ack {
                Ok(ack) => next.conns.iter().for_each(|c| st.send(*c, &ack)),
                Err(e) => st.fail(e),
            }
            self.changed.notify_all();
        }
        for conn in std::mem::take(&mut st.waiting)
            .into_iter()
            .flat_map(|w| w.conns)
        {
            self.send_away(&mut st, conn);
        }
    }

    /// Starts Pi for the command if it was stopped or had failed, and has the
    /// command wait while Pi stops, starts or restarts. Gives up when Pi fails
    /// again, after `START_WAIT`, or if the session was stopped since.
    fn step(&self, st: &mut State, next: &mut Waiting) -> Step {
        let kind = next.command.kind();
        if proto::BLOCKED_COMMANDS.contains(&kind) {
            let why = "is not allowed: it would replace the session under the host";
            return Step::Refuse("blocked", format!("{kind} {why}"));
        }
        if next.stops != st.stops {
            let why = "the session was stopped before Pi got this";
            return Step::Refuse("unavailable", why.into());
        }
        if let Some(why) = self.why_not(st, kind) {
            return Step::Refuse("unavailable", why);
        }
        if st.pi_ready() {
            if !st.outdated || st.works() {
                let is_message = MESSAGES.contains(&kind);
                let waits = is_message || matches!(kind, "clear_queue" | "abort");
                let message = st.unanswered_message.as_ref().filter(|_| waits);
                let message = message.map(|(_, sent)| ANSWER_WAIT.saturating_sub(sent.elapsed()));
                // Pi answers an abort when it has stopped. It would stop a
                // message that comes earlier too, or leave it in its queue.
                let aborts = st.unanswered.values().filter(|c| c.kind == "abort");
                let abort = aborts.map(|c| START_WAIT.saturating_sub(c.sent.elapsed()));
                let left = message.into_iter().chain(abort.filter(|_| is_message));
                return match left.max().filter(|left| !left.is_zero()) {
                    Some(left) => Step::Wait(left),
                    None => Step::Deliver,
                };
            }
            self.ask_pi_to_stop(st);
        }
        // Nobody starts Pi to stop it.
        let mut gives_up = false;
        if matches!(kind, "clear_queue" | "abort") {
            gives_up = st.stopping || !st.want_running;
        } else if st.stopping {
            st.restart_after_stop = true;
            next.asked = true;
        } else if !st.want_running {
            gives_up = next.asked;
            if !gives_up {
                st.crashes.clear();
                st.want_running = true;
                next.asked = true;
                self.changed.notify_all();
            }
        }
        let since = next.first_since.get_or_insert_with(Instant::now);
        let left = START_WAIT.saturating_sub(since.elapsed());
        if gives_up || left.is_zero() {
            let status = serde_json::to_value(st.status).unwrap_or_default();
            let status = status.as_str().unwrap_or_default();
            return Step::Refuse(
                "unavailable",
                format!("Pi is not running (status: {status})"),
            );
        }
        Step::Wait(left)
    }

    /// Why this command must not go to Pi. A Pi that runs can always be told
    /// to stop what it does.
    fn why_not(&self, st: &State, kind: &str) -> Option<String> {
        if kind == "abort" && st.pi_ready() {
            return None;
        }
        self.refuse.as_ref()?()
    }

    /// Closes a client's connection in place of an ack. The client connects
    /// to the next host and sends its command there.
    fn send_away(&self, st: &mut State, conn: u64) {
        if let Some(client) = st.clients.get_mut(&conn) {
            client.closing = true;
        }
        self.changed.notify_all();
    }

    /// Writes a command to Pi. Returns its ack, or `None` if Pi got none of
    /// it. The ack is stored before the write: if the host dies in between,
    /// a retry gets the ack and the command is lost, but never runs twice.
    fn deliver(
        &self,
        st: &mut State,
        client: &str,
        key: &str,
        command: PiCommand,
    ) -> Result<Option<Value>, JournalError> {
        let id = format!("h-{}", st.journal.next_number("last_command")?);
        let seq = st.journal.last_seq();
        let ack = json!({"ack": {"key": key, "id": id, "epoch": st.epoch, "seq": seq}});
        st.journal
            .save_ack(client, key, &proto::encode(&ack), proto::COMMAND_KEY_TTL)?;
        st.last_activity = Instant::now();
        let kind = command.kind().to_owned();
        let prompt = match (command.kind(), command.fields().get("message")) {
            ("prompt", Some(Value::String(text))) => Some(SentPrompt {
                text: text.clone(),
                seq,
            }),
            _ => None,
        };
        if st.write_to_pi(&Value::Object(command.with_id(&id))) {
            if let Some(prompt) = &prompt {
                st.prompt = Some(prompt.text.clone());
            }
            let command = Unanswered {
                prompt,
                ..Unanswered::new(&kind)
            };
            if command.is_message() {
                st.unanswered_message = Some((id.clone(), Instant::now()));
            }
            if kind == "abort" {
                for message in st.unanswered.values_mut() {
                    message.stopped = message.is_message();
                }
                st.cancel_dialogs_to_stop();
            }
            st.unanswered.insert(id, command);
            return Ok(Some(ack));
        }
        st.journal.forget_ack(client, key)?;
        Ok(None)
    }

    /// Answers a dialog, or tells the client why not.
    pub fn answer(&self, conn: u64, answer: Answer) {
        let mut st = self.lock();
        if let Err(problem) = st.answer(&answer) {
            st.send(
                conn,
                &error(&format!("dialog {}: {problem}", answer.dialog)),
            );
        }
        self.changed.notify_all();
    }
}

impl State {
    /// Pi has something to do, or waits for an answer.
    fn is_busy(&self) -> bool {
        self.works() || !self.waiting.is_empty()
    }

    /// Like `is_busy`, but without the commands that Pi has not got.
    fn works(&self) -> bool {
        !matches!(self.status, Status::Idle | Status::Stopped | Status::Failed)
            || !self.dialogs.is_empty()
            || !self.unanswered.is_empty()
    }

    fn pi_ready(&self) -> bool {
        self.pi.as_ref().is_some_and(|pi| pi.stdin.is_some())
    }

    /// Takes back the messages that Pi has not got, because the user stops it.
    /// These acks are kept: a retry must not run a message after all.
    fn withdraw_messages(&mut self) -> Result<(), JournalError> {
        let (messages, others) = std::mem::take(&mut self.waiting)
            .into_iter()
            .partition(|w| MESSAGES.contains(&w.command.kind()));
        self.waiting = others;
        let messages: VecDeque<Waiting> = messages;
        for w in messages {
            let ack = refusal(&w.key, "withdrawn", "Pi was stopped before it got this");
            let line = proto::encode(&ack);
            self.journal
                .save_ack(&w.client, &w.key, &line, proto::COMMAND_KEY_TTL)?;
            w.conns.iter().for_each(|c| self.send(*c, &ack));
        }
        Ok(())
    }

    /// Ends the session: the journal cannot be trusted any more.
    fn fail(&mut self, e: JournalError) {
        if self.broken.is_some() {
            return;
        }
        let why = e.to_string();
        pi_session_wire::log!("pi-host: {why}");
        let line = error(&format!("this session had to stop: {why}"));
        for c in self.clients.values_mut() {
            c.outbox.push_back(proto::encode(&line));
            c.closing = true;
        }
        self.broken = Some(why);
        self.want_running = false;
        self.shutdown = true;
        if let Some(pi) = &mut self.pi {
            pi.stdin = None;
        }
    }

    fn send(&mut self, conn: u64, message: &Value) {
        self.send_line(conn, proto::encode(message));
    }

    fn send_line(&mut self, conn: u64, line: String) {
        if let Some(c) = self.clients.get_mut(&conn) {
            c.outbox.push_back(line);
        }
    }

    /// Journals `body` as the next numbered message. Clients read it from
    /// the journal. Returns the encoded line.
    fn emit(&mut self, name: &str, body: Value, change: Change) -> String {
        self.emit_fields(
            serde_json::Map::from_iter([(name.to_owned(), body)]),
            change,
        )
    }

    fn emit_fields(&mut self, body: serde_json::Map<String, Value>, change: Change) -> String {
        let mut message = serde_json::Map::new();
        message.insert("epoch".into(), json!(self.epoch));
        message.insert("seq".into(), json!(self.journal.last_seq() + 1));
        message.extend(body);
        let line = proto::encode(&Value::Object(message));
        if self.broken.is_none()
            && let Err(e) = self.journal.append(self.epoch, &line, change)
        {
            self.fail(e);
        }
        line
    }

    fn set_status(&mut self, status: Status) {
        if self.status != status {
            self.status = status;
            self.report_status(None);
        }
    }

    fn set_status_because(&mut self, status: Status, why: &str) {
        self.status = status;
        self.report_status(Some(why));
    }

    /// Journals the status as it is now.
    fn report_status(&mut self, why: Option<&str>) {
        let status = json!(self.status);
        let mut message = serde_json::Map::from_iter([("status".to_owned(), status)]);
        if let Some(why) = why {
            message.insert("reason".into(), json!(why));
        }
        self.emit_fields(message, Change::None);
        self.tell_observer();
    }

    fn tell_observer(&self) {
        let asks = !self.dialogs.is_empty() || self.missed;
        self.tell(News::State(self.status, asks));
    }

    fn tell(&self, news: News) {
        if let Some(observer) = &self.observer {
            observer(news);
        }
    }

    /// Keeps the last `STDERR_TAIL` bytes of Pi's stderr, in whole lines
    /// where possible.
    fn keep_stderr(&mut self, line: &str) {
        self.stderr.push_str(line);
        self.stderr.push('\n');
        if self.stderr.len() > STDERR_TAIL {
            let mut cut = self.stderr.len() - STDERR_TAIL;
            while !self.stderr.is_char_boundary(cut) {
                cut += 1;
            }
            if let Some(lf) = self.stderr[cut..self.stderr.len() - 1].find('\n') {
                cut += lf + 1;
            }
            self.stderr.drain(..cut);
        }
    }

    /// `answer` is what the client chose, never what the user typed.
    fn close_dialog(&mut self, id: &str, reason: &str, answer: Option<Value>) {
        self.dialogs.retain(|d| d.id != id);
        let mut closed = json!({"id": id, "reason": reason});
        if let Some(answer) = answer {
            closed["answer"] = answer;
        }
        self.emit("dialogClosed", closed, Change::DialogClosed(id));
        self.tell_observer();
    }

    /// Closes a dialog that no client answered, and tells Pi. Pi ignores
    /// that for a dialog it has already dropped. If it is still waiting, the
    /// extension gets a "no" instead of waiting for ever.
    fn cancel_dialog(&mut self, id: &str, reason: &str) {
        let Some(dialog) = self.dialogs.iter().find(|d| d.id == id) else {
            return;
        };
        let response =
            json!({"type": "extension_ui_response", "id": dialog.pi_id, "cancelled": true});
        self.write_to_pi(&response);
        self.last_activity = Instant::now();
        self.close_dialog(id, reason, None);
    }

    /// Returns how long until the next dialog times out.
    fn close_timed_out_dialogs(&mut self) -> Option<Duration> {
        let now = Instant::now();
        let timed_out = |d: &&OpenDialog| d.times_out.is_some_and(|at| at <= now);
        let ids: Vec<String> = self
            .dialogs
            .iter()
            .filter(timed_out)
            .map(|d| d.id.clone())
            .collect();
        for id in ids {
            self.cancel_dialog(&id, "timedOut");
        }
        let next = self.dialogs.iter().filter_map(|d| d.times_out).min()?;
        Some(next.saturating_duration_since(now))
    }

    /// Declines the dialogs that nobody has been there to answer. Returns how
    /// long until the next one.
    fn close_unattended_dialogs(&mut self) -> Option<Duration> {
        let since = self.presence.nobody_since()?;
        let timeout = self.unattended_timeout;
        let waited = |d: &OpenDialog| d.asked.max(since).elapsed();
        let ids: Vec<String> = self
            .dialogs
            .iter()
            .filter(|d| waited(d) >= timeout)
            .map(|d| d.id.clone())
            .collect();
        for id in ids {
            // The user has not seen it, so the session still needs them.
            self.set_missed(true);
            self.cancel_dialog(&id, "unattended");
        }
        let left = |d: &OpenDialog| timeout.saturating_sub(waited(d));
        self.dialogs.iter().map(left).min()
    }

    /// Notes whether a dialog was declined that the user does not know of.
    fn set_missed(&mut self, missed: bool) {
        if self.missed == missed {
            return;
        }
        self.missed = missed;
        if let Err(e) = self
            .journal
            .set_meta(MISSED, if missed { "1" } else { "0" })
        {
            self.fail(e);
        }
        self.tell_observer();
    }

    /// Pi reported, through the guard extension, that it has no open dialog.
    fn pi_closed_its_dialogs(&mut self) {
        let soon = Instant::now() + TIMEOUT_SLACK;
        let open: Vec<(String, bool)> = self
            .dialogs
            .iter()
            .map(|d| (d.id.clone(), d.times_out.is_some_and(|at| at <= soon)))
            .collect();
        for (id, timed_out) in open {
            self.cancel_dialog(&id, if timed_out { "timedOut" } else { "withdrawn" });
        }
    }

    fn on_record(&mut self, record: Value) {
        let kind = record["type"].as_str().unwrap_or_default().to_owned();
        let method = record["method"].as_str().unwrap_or_default();
        if kind == "extension_ui_request"
            && matches!(method, "select" | "confirm" | "input" | "editor")
        {
            return self.open_dialog(&record);
        }
        if method == "setStatus" && record["statusKey"] == DIALOGS_KEY {
            return self.pi_closed_its_dialogs();
        }
        let mut handled = None;
        let mut begins_after_stop = false;
        if kind == "response"
            && let Some(id) = record["id"].as_str()
            && let Some(command) = self.unanswered.remove(id)
        {
            let disposition = &record["data"]["disposition"];
            begins_after_stop =
                command.stopped && (disposition == "started" || disposition == "queued");
            handled = command.prompt.filter(|_| disposition == "handled");
            self.last_activity = Instant::now();
            self.unanswered_message
                .take_if(|(message, _)| message == id);
            if record["command"] == "abort" {
                let mut left = self.unanswered.values();
                self.aborting = left.any(|c| c.kind == "abort");
            }
        }
        match kind.as_str() {
            "agent_start" if self.turn_start.is_none() => {
                self.turn_start = Some(self.journal.last_seq() + 1);
                self.has_error = false;
            }
            "message_end" if record["message"]["role"] == "assistant" => {
                self.has_error = record["message"]["stopReason"] == "error";
            }
            "compaction_start" => self.compacting = true,
            "message_start" if record["message"]["role"] == "user" => {
                // The prompt as the user wrote it: Pi replaces a `/skill`
                // or a template with its text.
                if let Some(prompt) = self.prompt.take() {
                    self.tell(News::Prompt(&prompt));
                }
            }
            "session_info_changed" => {
                self.tell(News::Name(record["name"].as_str().unwrap_or_default()));
            }
            _ => {}
        }
        let command = record["command"].as_str().unwrap_or_default().to_owned();
        let model = match (&*kind, &*command) {
            ("message_start", _) => &record["message"],
            ("response", "get_state" | "cycle_model") => &record["data"]["model"],
            ("response", "set_model") => &record["data"],
            _ => &Value::Null,
        };
        // Pi says "unknown" when it has no model.
        if let Some(provider) = model["provider"].as_str().filter(|p| *p != "unknown") {
            self.tell(News::Provider(provider));
        }
        if self.turn_start.is_some() || self.compacting {
            self.set_status(Status::Working);
        }
        let change = match kind.as_str() {
            "response" if QUESTIONS.contains(&&*command) && record["success"] == true => {
                Change::Answer(&command)
            }
            "message_update" | "tool_execution_update" => Change::Delta,
            "agent_settled" => match self.turn_start.take() {
                Some(from) => {
                    let failed = self.has_error;
                    self.tell(News::TurnEnded { failed });
                    Change::TurnSettled { from }
                }
                None => Change::None,
            },
            _ => Change::None,
        };
        if kind == "compaction_end" {
            self.compacting = false;
        }
        let ends = matches!(kind.as_str(), "agent_settled" | "compaction_end");
        let mut body = serde_json::Map::from_iter([("record".to_owned(), record)]);
        if let Some(prompt) = handled {
            // Nothing else in the journal says that the user sent it.
            let prompt = json!({"text": prompt.text, "seq": prompt.seq});
            body.insert("prompt".into(), prompt);
        }
        let outdates = matches!(change, Change::Answer(_));
        self.emit_fields(body, change);
        if outdates {
            self.prune();
        }
        if begins_after_stop {
            self.stop_pi_again();
        }
        if ends {
            self.last_activity = Instant::now();
            if self.turn_start.is_none() && !self.compacting {
                self.set_status(Status::Idle);
            }
            self.prune();
        }
    }

    /// Closes the open dialogs, and those that open until Pi has stopped.
    fn cancel_dialogs_to_stop(&mut self) {
        self.aborting = true;
        for id in self
            .dialogs
            .iter()
            .map(|d| d.id.clone())
            .collect::<Vec<_>>()
        {
            self.cancel_dialog(&id, "cancelled");
        }
    }

    /// Pi took so long to answer a message that the user's stop came first.
    /// What waits in this host was sent after that stop, so it stays.
    fn stop_pi_again(&mut self) {
        for kind in ["clear_queue", "abort"] {
            let id = match self.journal.next_number("last_command") {
                Ok(n) => format!("{HOSTS_OWN}{n}"),
                Err(e) => return self.fail(e),
            };
            if self.write_to_pi(&json!({"id": id, "type": kind})) {
                self.unanswered.insert(id, Unanswered::new(kind));
            }
        }
        self.cancel_dialogs_to_stop();
    }

    fn open_dialog(&mut self, record: &Value) {
        let id = match self.journal.next_number("last_dialog") {
            Ok(n) => format!("d-{n}"),
            Err(e) => return self.fail(e),
        };
        let mut dialog = serde_json::Map::new();
        dialog.insert("id".into(), json!(id));
        dialog.insert("method".into(), record["method"].clone());
        dialog.insert(
            "title".into(),
            json!(record["title"].as_str().unwrap_or("")),
        );
        for key in ["message", "options", "placeholder", "prefill", "timeout"] {
            if let Some(v) = record.get(key).filter(|v| !v.is_null()) {
                dialog.insert(key.into(), v.clone());
            }
        }
        let line = self.emit("dialog", Value::Object(dialog), Change::DialogOpened(&id));
        let timeout = record["timeout"].as_u64().filter(|ms| *ms > 0);
        self.dialogs.push(OpenDialog {
            id: id.clone(),
            asked: Instant::now(),
            times_out: timeout.and_then(|ms| Instant::now().checked_add(Duration::from_millis(ms))),
            pi_id: record["id"].as_str().unwrap_or_default().to_owned(),
            method: record["method"].as_str().unwrap_or_default().to_owned(),
            options: record["options"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|o| o.as_str().map(str::to_owned))
                .collect(),
            seq: self.journal.last_seq(),
            line,
        });
        self.tell_observer();
        if self.aborting {
            self.cancel_dialog(&id, "cancelled");
        }
    }

    fn answer(&mut self, answer: &Answer) -> Result<(), String> {
        let dialog = self
            .dialogs
            .iter()
            .find(|d| d.id == answer.dialog)
            .ok_or("it is not open")?;
        let mut response = json!({"type": "extension_ui_response", "id": dialog.pi_id});
        let mut given = None;
        if answer.cancelled == Some(true) {
            response["cancelled"] = json!(true);
            given = Some(json!({"cancelled": true}));
        } else if dialog.method == "confirm" {
            let yes = answer
                .confirmed
                .ok_or("a confirm dialog needs confirmed or cancelled")?;
            response["confirmed"] = json!(yes);
            given = Some(json!({"confirmed": yes}));
        } else {
            let value = answer
                .value
                .as_ref()
                .ok_or_else(|| format!("a {} dialog needs value or cancelled", dialog.method))?;
            if dialog.method == "select" && !dialog.options.contains(value) {
                return Err(format!(
                    "{value:?} is not one of the options {:?}",
                    dialog.options
                ));
            }
            response["value"] = json!(value);
            // What the user typed may be a password. It must not get into
            // the journal.
            if dialog.method == "select" {
                given = Some(json!({"value": value}));
            }
        }
        if !self.write_to_pi(&response) {
            return Err("Pi is not running".into());
        }
        self.last_activity = Instant::now();
        self.close_dialog(&answer.dialog, "answered", given);
        Ok(())
    }

    /// Writes one line to Pi. Returns true if any of it got through: a
    /// partly written command may still run, so it must not be retried. A Pi
    /// that stops reading is killed, which the client sees as a restart.
    fn write_to_pi(&mut self, value: &Value) -> bool {
        let Some(pi) = &mut self.pi else { return false };
        let Some(stdin) = &mut pi.stdin else {
            return false;
        };
        let line = proto::encode(value);
        let mut rest = line.as_bytes();
        let deadline = Instant::now() + WRITE_WAIT;
        while !rest.is_empty() {
            match stdin.write(rest) {
                Ok(0) => break,
                Ok(n) => rest = &rest[n..],
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    let left = deadline.saturating_duration_since(Instant::now());
                    if left.is_zero() {
                        pi_session_wire::log!("pi-host: Pi stopped reading its input; killing it");
                        process::kill_tree(pi.group);
                        break;
                    }
                    let left = PollTimeout::try_from(left).unwrap_or(PollTimeout::MAX);
                    let _ = poll(&mut [PollFd::new(stdin.as_fd(), PollFlags::POLLOUT)], left);
                }
                Err(_) => break,
            }
        }
        rest.len() < line.len()
    }

    /// Where a replay for a client at `(epoch, seq)` of `journal` starts,
    /// and whether the client must drop everything it has.
    fn replay_start(
        &self,
        journal: &str,
        epoch: u64,
        seq: u64,
    ) -> Result<(u64, bool), JournalError> {
        let last = self.journal.last_seq();
        if journal != self.journal.id() {
            return Ok((1, true));
        }
        if seq == 0 {
            return Ok((1, false));
        }
        if epoch == self.epoch && seq <= last {
            return Ok((seq + 1, false));
        }
        if epoch < self.epoch && self.journal.has_epoch(epoch)? {
            // A client can hold the end of an old epoch that this journal
            // lost in a power cut. The next epoch reused those numbers.
            let next = self.journal.next_epoch_start(epoch)?.unwrap_or(last + 1);
            return Ok((next.min(seq.saturating_add(1)), false));
        }
        Ok((1, true))
    }

    /// Everything that can be sent to a client now, up to a page of records.
    /// `None` if the client is gone.
    fn take_messages(&mut self, conn: u64) -> Result<Option<Vec<String>>, JournalError> {
        let last = self.journal.last_seq();
        let Some(client) = self.clients.get_mut(&conn) else {
            return Ok(None);
        };
        // Acks go first: they were queued before anything they cause.
        let mut out: Vec<String> = client.outbox.drain(..).collect();
        let (Reading::Replay { cursor, .. } | Reading::Live { cursor }) = &mut client.reading
        else {
            return Ok(Some(out));
        };
        if *cursor < last {
            let page = self.journal.read_after(*cursor, PAGE)?;
            // A short page reaches the end, whatever was deleted on the way.
            *cursor = if page.len() < PAGE {
                last
            } else {
                page.last().map_or(last, |(seq, _)| *seq)
            };
            out.extend(page.into_iter().map(|(_, line)| line));
        }
        let cursor = *cursor;
        if let Reading::Replay { from, .. } = client.reading
            && cursor >= last
        {
            out.extend(
                self.dialogs
                    .iter()
                    .filter(|d| d.seq < from)
                    .map(|d| d.line.clone()),
            );
            out.push(proto::encode(
                &json!({"caughtUp": {"epoch": self.epoch, "seq": last}}),
            ));
            client.reading = Reading::Live { cursor };
        }
        self.prune();
        Ok(Some(out))
    }

    /// Deletes the deltas of settled turns once every live client has read
    /// them, so that live clients never see a gap.
    fn prune(&mut self) {
        let seen = self
            .clients
            .values()
            .filter_map(|c| match c.reading {
                Reading::Live { cursor } => Some(cursor),
                _ => None,
            })
            .min()
            .unwrap_or(self.journal.last_seq());
        if self.broken.is_none()
            && let Err(e) = self.journal.prune(seen)
        {
            self.fail(e);
        }
    }
}

/// Epochs are numbered by the clock, so that a journal restored from a backup
/// does not give a number out twice. They always go up, also when the clock
/// does not.
fn next_epoch(last: u64) -> u64 {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    now.max(last + 1)
}

fn set_nonblocking(fd: &impl AsFd) -> std::io::Result<()> {
    use nix::fcntl::{FcntlArg, OFlag, fcntl};
    let flags = OFlag::from_bits_retain(fcntl(fd, FcntlArg::F_GETFL)?);
    fcntl(fd, FcntlArg::F_SETFL(flags | OFlag::O_NONBLOCK))?;
    Ok(())
}

fn refusal(key: &str, code: &str, why: &str) -> Value {
    json!({"ack": {"key": key, "error": why, "code": code}})
}

fn error(message: &str) -> Value {
    json!({"error": {"message": message}})
}

fn spawn(name: &str, f: impl FnOnce() + Send + 'static) {
    thread::Builder::new()
        .name(name.into())
        .spawn(f)
        .expect("start a thread");
}
