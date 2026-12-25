//! The reference session host.
//!
//! It owns one Pi process for one session, numbers everything Pi says, keeps
//! it in an in-memory journal, and serves any number of clients over a Unix
//! socket with the session protocol (`protocol/schema`). It is deliberately
//! small and keeps nothing on disk: it exists to pin down the protocol's
//! behaviour, and to check the host conformance suite itself. pi-host (L1)
//! implements the same behaviour with a SQLite journal.
//!
//! Behaviour, in the order the conformance suite checks it:
//!
//! - Every connection starts with `hello`; the host picks the highest common
//!   protocol version or answers `refused` and closes.
//! - The journal has a random id, sent in `welcome`. A client gets numbered
//!   messages only after `resumeFrom`: first `replay` with the seq the
//!   replay starts at, then the journal from there, then open dialogs it may
//!   have missed, then `caughtUp`, then live messages. A position from
//!   another journal, or one the host cannot place, replays everything with
//!   `reset: true`.
//! - Commands get a host id (`h-N`) and go to Pi in arrival order. The ack
//!   reaches the client before anything the command causes. A repeated key
//!   from the same client within ten minutes gets the first ack again and is
//!   not sent twice, unless the first attempt was refused as `unavailable`.
//!   Commands that would replace the session are refused. A command that
//!   arrives while Pi is stopping, starting or restarting waits until Pi is
//!   up; commands that wait keep their arrival order.
//! - Pi gets one message (`prompt`, `steer`, `follow_up`) at a time: the next
//!   one, `clear_queue` or `abort` waits until Pi has answered it, for at most
//!   two seconds. An `abort` takes back the messages that wait here
//!   (`withdrawn`). If Pi begins or queues a message after the abort, the host
//!   clears the queue and aborts again, with ids `host-N`. `clear_queue` and
//!   `abort` never start Pi. This small host reads the next command of a
//!   connection only after the ack to the one before, so an abort takes back
//!   only what other connections sent. pi-host reads on.
//! - Pi's dialog requests become numbered `dialog` messages with host ids.
//!   The first valid answer wins; every client then gets `dialogClosed`.
//!   When Pi exits, open dialogs close with reason `piExited`. A dialog
//!   closes as `timedOut` when its own timeout passes, and as `withdrawn`
//!   when pi-host's guard extension reports (as a status under a reserved
//!   key, which clients never see) that Pi has closed it. From an `abort`
//!   until Pi's response to it, every dialog is `cancelled`.
//! - When Pi exits unexpectedly, the host starts it again in a new epoch,
//!   with back-off, and gives up (`failed`) after too many crashes in a
//!   minute. Sequence numbers keep counting across epochs. After `failed`,
//!   a command resets the crash count and starts Pi again.
//! - With an idle timeout set, the host stops Pi (`stopped`) once it has
//!   been idle that long with no open dialog and no unanswered command; the next command starts it in
//!   a new epoch. The session counts as working, not idle, while Pi runs a
//!   prompt or compacts.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command, Stdio};
use std::sync::mpsc::{self, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::{Duration, Instant};

use pi_session_protocol::{self as proto, ClientMessage, PiCommand, Status};
use serde_json::{Value, json};

pub const HOST_NAME: &str = concat!("reference-host ", env!("CARGO_PKG_VERSION"));

/// The status key under which pi-host's guard extension reports that Pi has
/// no open dialog any more.
const DIALOGS_KEY: &str = "pi-host:dialogs";
/// A report this close to a dialog's timeout means that it timed out.
const TIMEOUT_SLACK: Duration = Duration::from_millis(250);

#[derive(Debug, Clone)]
pub struct Config {
    /// Where to listen.
    pub socket: PathBuf,
    /// The Pi executable (or Fake Pi).
    pub pi_bin: PathBuf,
    /// Arguments after `--mode rpc`.
    pub pi_args: Vec<String>,
    /// Pi's working folder.
    pub cwd: Option<PathBuf>,
    /// Stop Pi after this long idle. `None` keeps it running.
    pub idle_timeout: Option<Duration>,
    /// Give up after this many unexpected exits within a minute.
    pub max_restarts: u32,
}

impl Config {
    pub fn new(socket: impl Into<PathBuf>, pi_bin: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            pi_bin: pi_bin.into(),
            pi_args: Vec::new(),
            cwd: None,
            idle_timeout: None,
            max_restarts: 5,
        }
    }
}

struct OpenDialog {
    pi_id: String,
    /// When its own timeout passes.
    times_out: Option<Instant>,
    method: String,
    /// A select dialog's options.
    options: Vec<String>,
    epoch: u64,
    /// The journal line that announced it, re-sent to clients that resume
    /// after it.
    line: String,
    seq: u64,
}

struct Subscriber {
    conn: u64,
    tx: Sender<String>,
}

struct State {
    /// The journal's random id.
    journal_id: String,
    epoch: u64,
    seq: u64,
    /// The first seq of each epoch, in order.
    epoch_starts: Vec<(u64, u64)>,
    /// Between agent_start and agent_settled.
    agent_running: bool,
    /// Between compaction_start and compaction_end.
    compacting: bool,
    /// How many `abort`s have come.
    aborts: u64,
    /// The last message that Pi got, if it has not answered it, and when.
    unanswered_message: Option<(String, Instant)>,
    /// All messages that it has not answered, and whether Pi got an `abort`
    /// since.
    unanswered_messages: Vec<(String, bool)>,
    /// The aborts that Pi has not answered, and since when.
    unanswered_aborts: Vec<(String, Instant)>,
    /// Commands that Pi has not answered yet, by host id.
    /// With the text and `seq` of those that are prompts.
    unanswered: HashMap<String, Option<(String, u64)>>,
    /// Pi has not answered an `abort` yet.
    aborting: bool,
    /// A command arrived while the idle stop was in progress: start Pi again
    /// once it has exited.
    restart_after_stop: bool,
    /// Commands go to Pi in the order they arrived, also when several wait
    /// for Pi to start: each takes a ticket and waits for its turn.
    next_ticket: u64,
    now_serving: u64,
    status: Status,
    /// Every numbered message, encoded, in order. In memory only.
    journal: Vec<(u64, String)>,
    subscribers: Vec<Subscriber>,
    /// (client id, key) -> (ack line, when).
    /// `None` while the first command with that key is still running: a
    /// duplicate waits for its ack instead of running the command again.
    keys: HashMap<(String, String), (Option<String>, Instant)>,
    next_command: u64,
    next_dialog: u64,
    dialogs: Vec<(String, OpenDialog)>,
    pi_stdin: Option<ChildStdin>,
    pi_child: Option<Arc<Mutex<Child>>>,
    pi_version: Option<String>,
    last_activity: Instant,
    /// Unexpected exits, for the restart limit.
    crashes: Vec<Instant>,
    /// Set while the host stops Pi on purpose.
    stopping: bool,
    /// True when Pi should be running (not stopped, not failed).
    want_running: bool,
}

pub struct Host {
    config: Config,
    state: Mutex<State>,
    wake: Condvar,
}

impl Host {
    pub fn new(config: Config) -> Arc<Self> {
        Arc::new(Self {
            config,
            state: Mutex::new(State {
                journal_id: new_journal_id(),
                epoch: 0,
                seq: 0,
                epoch_starts: Vec::new(),
                agent_running: false,
                compacting: false,
                aborts: 0,
                unanswered_message: None,
                unanswered_messages: Vec::new(),
                unanswered_aborts: Vec::new(),
                unanswered: HashMap::new(),
                aborting: false,
                restart_after_stop: false,
                next_ticket: 0,
                now_serving: 0,
                status: Status::Stopped,
                journal: Vec::new(),
                subscribers: Vec::new(),
                keys: HashMap::new(),
                next_command: 1,
                next_dialog: 1,
                dialogs: Vec::new(),
                pi_stdin: None,
                pi_child: None,
                pi_version: None,
                last_activity: Instant::now(),
                crashes: Vec::new(),
                stopping: false,
                want_running: true,
            }),
            wake: Condvar::new(),
        })
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Starts Pi and serves clients until the process exits.
    pub fn run(self: &Arc<Self>) -> std::io::Result<()> {
        let _ = std::fs::remove_file(&self.config.socket);
        let listener = UnixListener::bind(&self.config.socket)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&self.config.socket, std::fs::Permissions::from_mode(0o600))?;
        }
        self.lock().pi_version = self.probe_pi_version();
        {
            let host = self.clone();
            thread::spawn(move || host.supervise());
        }
        {
            let host = self.clone();
            thread::spawn(move || host.watch_dialogs());
        }
        if self.config.idle_timeout.is_some() {
            let host = self.clone();
            thread::spawn(move || host.watch_idle());
        }
        let mut next_conn = 1;
        for stream in listener.incoming() {
            let Ok(stream) = stream else { continue };
            let host = self.clone();
            let conn = next_conn;
            next_conn += 1;
            thread::spawn(move || host.serve(stream, conn));
        }
        Ok(())
    }

    fn probe_pi_version(&self) -> Option<String> {
        let out = Command::new(&self.config.pi_bin)
            .arg("--version")
            .stdin(Stdio::null())
            .output()
            .ok()?;
        let v = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        (out.status.success() && !v.is_empty()).then_some(v)
    }

    // ----- numbered messages -----

    /// Gives `body` the next sequence number, journals it, and sends it to
    /// every client that has resumed. Must be called with the lock held, so
    /// every client sees the same order.
    fn emit(&self, st: &mut State, (name, body): (&str, Value)) -> (u64, String) {
        self.emit_fields(st, serde_json::Map::from_iter([(name.to_owned(), body)]))
    }

    fn emit_fields(&self, st: &mut State, body: serde_json::Map<String, Value>) -> (u64, String) {
        st.seq += 1;
        if st.epoch_starts.last().is_none_or(|(e, _)| *e != st.epoch) {
            let start = (st.epoch, st.seq);
            st.epoch_starts.push(start);
        }
        let mut msg = serde_json::Map::new();
        msg.insert("epoch".into(), json!(st.epoch));
        msg.insert("seq".into(), json!(st.seq));
        msg.extend(body);
        let line = proto::encode(&Value::Object(msg));
        st.journal.push((st.seq, line.clone()));
        st.subscribers.retain(|s| s.tx.send(line.clone()).is_ok());
        (st.seq, line)
    }

    fn set_status(&self, st: &mut State, status: Status) {
        if st.status != status {
            st.status = status;
            let value = serde_json::to_value(status).unwrap();
            self.emit(st, ("status", value));
        }
    }

    // ----- Pi process -----

    fn supervise(self: Arc<Self>) {
        loop {
            {
                let mut st = self.lock();
                while !st.want_running {
                    st = self.wake.wait(st).unwrap_or_else(|e| e.into_inner());
                }
            }
            let ran_for = Instant::now();
            let exit = self.run_pi_once();
            let mut st = self.lock();
            // Pi is gone: close its dialogs.
            let open: Vec<String> = st.dialogs.iter().map(|(id, _)| id.clone()).collect();
            let reason = if st.stopping { "stopped" } else { "piExited" };
            for id in open {
                self.emit(
                    &mut st,
                    ("dialogClosed", json!({"id": id, "reason": reason})),
                );
            }
            st.dialogs.clear();
            st.pi_stdin = None;
            st.pi_child = None;
            st.agent_running = false;
            st.compacting = false;
            st.unanswered.clear();
            st.unanswered_message = None;
            st.unanswered_messages.clear();
            st.unanswered_aborts.clear();
            st.aborting = false;
            if st.stopping {
                st.stopping = false;
                self.set_status(&mut st, Status::Stopped);
                // A command that came in during the stop starts Pi again.
                st.want_running = std::mem::take(&mut st.restart_after_stop);
                continue;
            }
            // An unexpected exit (or Pi failed to start).
            let now = Instant::now();
            st.crashes
                .retain(|t| now.duration_since(*t) < Duration::from_secs(60));
            st.crashes.push(now);
            if let Err(e) = &exit {
                eprintln!("reference-host: could not start Pi: {e}");
            }
            if st.crashes.len() as u32 > self.config.max_restarts {
                st.want_running = false;
                self.set_status(&mut st, Status::Failed);
                continue;
            }
            self.set_status(&mut st, Status::Restarting);
            let attempt = st.crashes.len() as u32;
            drop(st);
            // Back off: 50 ms, 100 ms, 200 ms ... up to 2 s, shorter if Pi
            // ran for a while before it exited.
            let mut delay = Duration::from_millis(50 * 2u64.pow(attempt.saturating_sub(1).min(5)));
            if ran_for.elapsed() > Duration::from_secs(30) {
                delay = Duration::from_millis(50);
            }
            thread::sleep(delay.min(Duration::from_secs(2)));
        }
    }

    /// Starts Pi, pumps its output until it exits, and returns.
    fn run_pi_once(self: &Arc<Self>) -> std::io::Result<()> {
        let mut cmd = Command::new(&self.config.pi_bin);
        cmd.args(["--mode", "rpc"]).args(&self.config.pi_args);
        if let Some(cwd) = &self.config.cwd {
            cmd.current_dir(cwd);
        }
        cmd.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        {
            let mut st = self.lock();
            st.epoch += 1;
            self.set_status(&mut st, Status::Starting);
        }
        let mut child = cmd.spawn()?;
        let stdout = child.stdout.take().expect("piped");
        let stderr = child.stderr.take().expect("piped");
        let stdin = child.stdin.take();
        let child = Arc::new(Mutex::new(child));
        {
            let mut st = self.lock();
            st.pi_stdin = stdin;
            st.pi_child = Some(child.clone());
            st.last_activity = Instant::now();
            self.set_status(&mut st, Status::Idle);
        }
        thread::spawn(move || {
            for line in BufReader::new(stderr).lines().map_while(Result::ok) {
                eprintln!("pi: {line}");
            }
        });
        let mut reader = BufReader::new(stdout);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            // Split on LF only; strip LF and an optional CR before it.
            if buf.last() == Some(&b'\n') {
                buf.pop();
            }
            if buf.last() == Some(&b'\r') {
                buf.pop();
            }
            if buf.is_empty() {
                continue;
            }
            match serde_json::from_slice::<Value>(&buf) {
                Ok(record @ Value::Object(_))
                    if record.get("type").is_some_and(Value::is_string) =>
                {
                    self.on_pi_record(record)
                }
                _ => eprintln!(
                    "reference-host: ignoring a line from Pi that is not a record: {}",
                    String::from_utf8_lossy(&buf)
                ),
            }
        }
        let mut child = child.lock().unwrap_or_else(|e| e.into_inner());
        let _ = child.wait();
        Ok(())
    }

    fn on_pi_record(&self, record: Value) {
        let mut st = self.lock();
        let kind = record["type"].as_str().unwrap_or_default().to_owned();
        let kind = kind.as_str();
        let method = record
            .get("method")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if kind == "extension_ui_request"
            && matches!(method, "select" | "confirm" | "input" | "editor")
        {
            let id = format!("d-{}", st.next_dialog);
            st.next_dialog += 1;
            let mut dialog = serde_json::Map::new();
            dialog.insert("id".into(), json!(id));
            dialog.insert("method".into(), json!(method));
            dialog.insert(
                "title".into(),
                record.get("title").cloned().unwrap_or(json!("")),
            );
            for key in ["message", "options", "placeholder", "prefill", "timeout"] {
                if let Some(v) = record.get(key).filter(|v| !v.is_null()) {
                    dialog.insert(key.into(), v.clone());
                }
            }
            let pi_id = record
                .get("id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let (seq, line) = self.emit(&mut st, ("dialog", Value::Object(dialog)));
            let epoch = st.epoch;
            let timeout = record.get("timeout").and_then(Value::as_u64);
            let times_out = timeout
                .filter(|ms| *ms > 0)
                .map(|ms| Instant::now() + Duration::from_millis(ms));
            st.dialogs.push((
                id.clone(),
                OpenDialog {
                    pi_id,
                    times_out,
                    method: method.to_owned(),
                    options: record
                        .get("options")
                        .and_then(Value::as_array)
                        .map(|o| {
                            o.iter()
                                .filter_map(|v| v.as_str().map(str::to_owned))
                                .collect()
                        })
                        .unwrap_or_default(),
                    epoch,
                    line,
                    seq,
                },
            ));
            if st.aborting {
                self.cancel_dialogs(&mut st, |_| Some("cancelled"));
            }
            return;
        }
        if method == "setStatus" && record["statusKey"] == DIALOGS_KEY {
            // Pi's report and the timer below come together when a dialog
            // times out.
            let soon = Instant::now() + TIMEOUT_SLACK;
            self.cancel_dialogs(&mut st, |d| match d.times_out {
                Some(at) if at <= soon => Some("timedOut"),
                _ => Some("withdrawn"),
            });
            return;
        }
        let mut handled = None;
        let mut stop_again = false;
        if kind == "response"
            && let Some(id) = record["id"].as_str()
            && let Some(prompt) = st.unanswered.remove(id)
        {
            handled = prompt.filter(|_| record["data"]["disposition"] == "handled");
            st.last_activity = Instant::now();
            st.unanswered_message.take_if(|(message, _)| message == id);
            let mut messages = st.unanswered_messages.iter();
            if let Some(i) = messages.position(|(m, _)| m == id) {
                let (_, stopped) = st.unanswered_messages.remove(i);
                let disposition = &record["data"]["disposition"];
                stop_again = stopped && (disposition == "started" || disposition == "queued");
            }
            if record["command"] == "abort" {
                st.unanswered_aborts.retain(|(abort, _)| abort != id);
                st.aborting = false;
            }
        }
        match kind {
            "agent_start" => st.agent_running = true,
            "compaction_start" => st.compacting = true,
            _ => {}
        }
        if st.agent_running || st.compacting {
            self.set_status(&mut st, Status::Working);
        }
        let mut body = serde_json::Map::from_iter([("record".to_owned(), record)]);
        if let Some((text, seq)) = handled {
            body.insert("prompt".into(), json!({"text": text, "seq": seq}));
        }
        self.emit_fields(&mut st, body);
        if stop_again {
            for kind in ["clear_queue", "abort"] {
                let id = format!("host-{}", st.next_command);
                st.next_command += 1;
                if self.write_to_pi(&mut st, &json!({"id": id, "type": kind})) {
                    if kind == "abort" {
                        st.unanswered_aborts.push((id.clone(), Instant::now()));
                    }
                    st.unanswered.insert(id, None);
                }
            }
            st.aborting = true;
            self.cancel_dialogs(&mut st, |_| Some("cancelled"));
        }
        match kind {
            "agent_settled" => st.agent_running = false,
            "compaction_end" => st.compacting = false,
            _ => return,
        }
        st.last_activity = Instant::now();
        if !st.agent_running && !st.compacting {
            self.set_status(&mut st, Status::Idle);
        }
    }

    /// Closes the open dialogs for which `reason` gives a reason, and tells
    /// Pi, which ignores that for a dialog it has already dropped.
    fn cancel_dialogs(&self, st: &mut State, reason: impl Fn(&OpenDialog) -> Option<&'static str>) {
        for (id, dialog) in std::mem::take(&mut st.dialogs) {
            let Some(reason) = reason(&dialog) else {
                st.dialogs.push((id, dialog));
                continue;
            };
            let response =
                json!({"type": "extension_ui_response", "id": dialog.pi_id, "cancelled": true});
            self.write_to_pi(st, &response);
            st.last_activity = Instant::now();
            self.emit(st, ("dialogClosed", json!({"id": id, "reason": reason})));
        }
    }

    fn watch_dialogs(&self) {
        loop {
            thread::sleep(Duration::from_millis(25));
            let now = Instant::now();
            self.cancel_dialogs(&mut self.lock(), |d| {
                d.times_out
                    .is_some_and(|at| at <= now)
                    .then_some("timedOut")
            });
        }
    }

    /// Writes one line to Pi. Returns true if any of it reached Pi: a
    /// partly written command may still run, so it must not be retried.
    fn write_to_pi(&self, st: &mut State, value: &Value) -> bool {
        let Some(stdin) = st.pi_stdin.as_mut() else {
            return false;
        };
        let line = proto::encode(value);
        let mut bytes = line.as_bytes();
        let mut written = 0;
        while !bytes.is_empty() {
            match stdin.write(bytes) {
                Ok(0) => break,
                Ok(n) => {
                    written += n;
                    bytes = &bytes[n..];
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
        let _ = stdin.flush();
        written > 0
    }

    fn watch_idle(self: Arc<Self>) {
        let timeout = self
            .config
            .idle_timeout
            .expect("only started with a timeout");
        loop {
            thread::sleep(Duration::from_millis(25).min(timeout));
            let mut st = self.lock();
            if st.status == Status::Idle
                && st.dialogs.is_empty()
                && st.unanswered.is_empty()
                && !st.stopping
                && st.last_activity.elapsed() >= timeout
            {
                st.stopping = true;
                // Closing stdin asks Pi to shut down cleanly.
                st.pi_stdin = None;
                let child = st.pi_child.clone();
                drop(st);
                if let Some(child) = child {
                    thread::spawn(move || {
                        thread::sleep(Duration::from_secs(5));
                        let _ = child.lock().map(|mut c| c.kill());
                    });
                }
            }
        }
    }

    // ----- clients -----

    fn serve(self: Arc<Self>, stream: UnixStream, conn: u64) {
        let (tx, rx) = mpsc::channel::<String>();
        let Ok(mut writer) = stream.try_clone() else {
            return;
        };
        let writer_thread = thread::spawn(move || {
            for line in rx {
                if writer.write_all(line.as_bytes()).is_err() {
                    break;
                }
            }
            let _ = writer.shutdown(std::net::Shutdown::Both);
        });

        let mut client_id: Option<String> = None;
        let mut resumed = false;
        let mut reader = BufReader::new(stream);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {}
            }
            let text = String::from_utf8_lossy(&buf);
            let text = text.trim_end_matches('\n').trim_end_matches('\r');
            if text.is_empty() {
                continue;
            }
            let message: ClientMessage = match proto::decode(text) {
                Ok(m) => m,
                Err(e) => {
                    let _ = tx.send(error_line(&format!("not a valid client message: {e}")));
                    continue;
                }
            };
            match (message, &client_id) {
                (ClientMessage::HelloMessage(h), None) => {
                    let [lo, hi] = h.hello.protocol.0;
                    let chosen = hi.min(proto::PROTOCOL_MAX);
                    if chosen < lo.max(proto::PROTOCOL_MIN) {
                        let _ = tx.send(proto::encode(&json!({"refused": {
                            "reason": format!("this host speaks protocol {}-{}", proto::PROTOCOL_MIN, proto::PROTOCOL_MAX),
                            "supported": [proto::PROTOCOL_MIN, proto::PROTOCOL_MAX]}})));
                        break;
                    }
                    client_id = Some(h.hello.client.to_string());
                    let st = self.lock();
                    let welcome = json!({"welcome": {
                        "protocol": chosen,
                        "host": HOST_NAME,
                        "journal": st.journal_id,
                        "pi": st.pi_version,
                        "epoch": st.epoch,
                        "seq": st.seq,
                        "status": st.status,
                        "openDialogs": st.dialogs.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>(),
                    }});
                    let _ = tx.send(proto::encode(&welcome));
                }
                (ClientMessage::HelloMessage(_), Some(_)) => {
                    let _ = tx.send(error_line("hello was already sent on this connection"));
                }
                (_, None) => {
                    let _ = tx.send(error_line("the first message must be hello"));
                    break;
                }
                (ClientMessage::ResumeFromMessage(r), Some(_)) => {
                    if resumed {
                        let _ =
                            tx.send(error_line("resumeFrom was already sent on this connection"));
                        continue;
                    }
                    resumed = true;
                    let r = r.resume_from;
                    self.resume(conn, &tx, &r.journal, r.epoch, r.seq);
                }
                (ClientMessage::CommandMessage(c), Some(client)) => {
                    self.command(client, c.key.to_string(), c.command, &tx);
                }
                (ClientMessage::AnswerMessage(a), Some(_)) => {
                    if let Some(err) = self.answer(a.answer) {
                        let _ = tx.send(error_line(&err));
                    }
                }
            }
        }
        self.lock().subscribers.retain(|s| s.conn != conn);
        drop(tx);
        let _ = writer_thread.join();
    }

    /// Where a replay for a client at `(journal, epoch, seq)` starts, and
    /// whether the client must drop its whole cache.
    fn replay_start(st: &State, journal: &str, epoch: u64, seq: u64) -> (u64, bool) {
        let from_scratch = (1, true);
        if journal != st.journal_id {
            return from_scratch;
        }
        if epoch == 0 && seq == 0 {
            return (1, false); // A client with no cache.
        }
        if epoch == st.epoch {
            return if seq <= st.seq {
                (seq + 1, false)
            } else {
                from_scratch
            };
        }
        if !st.epoch_starts.iter().any(|(e, _)| *e == epoch) {
            return from_scratch;
        }
        // An older epoch: the client may hold messages past the end of that
        // epoch that this journal does not have (a host that lost its last
        // writes), so replay from the next epoch's start at the latest.
        let next_start = st
            .epoch_starts
            .iter()
            .find(|(e, _)| *e > epoch)
            .map_or(st.seq + 1, |(_, s)| *s);
        (seq.saturating_add(1).min(next_start), false)
    }

    fn resume(&self, conn: u64, tx: &Sender<String>, journal: &str, epoch: u64, seq: u64) {
        let mut st = self.lock();
        let (from, reset) = Self::replay_start(&st, journal, epoch, seq);
        let _ = tx.send(proto::encode(
            &json!({"replay": {"from": from, "reset": reset}}),
        ));
        for (seq, line) in &st.journal {
            if *seq >= from {
                let _ = tx.send(line.clone());
            }
        }
        for (_, d) in &st.dialogs {
            if d.seq < from {
                let _ = tx.send(d.line.clone());
            }
        }
        let _ = tx.send(proto::encode(
            &json!({"caughtUp": {"epoch": st.epoch, "seq": st.seq}}),
        ));
        st.subscribers.push(Subscriber {
            conn,
            tx: tx.clone(),
        });
    }

    /// Runs a command and sends its ack to the client. The ack is sent
    /// with the lock held, so it reaches the client before any numbered
    /// message the command causes.
    fn command(&self, client: &str, key: String, command: PiCommand, tx: &Sender<String>) {
        let mut st = self.lock();
        let now = Instant::now();
        st.keys
            .retain(|_, (_, at)| now.duration_since(*at) < proto::COMMAND_KEY_TTL);
        let slot = (client.to_owned(), key.clone());
        loop {
            match st.keys.get(&slot) {
                Some((Some(line), _)) => {
                    let _ = tx.send(line.clone());
                    return;
                }
                // The first command with this key is waiting for Pi (a
                // client that retried after its connection dropped): wait
                // for its outcome.
                Some((None, _)) => {
                    drop(st);
                    thread::sleep(Duration::from_millis(2));
                    st = self.lock();
                }
                None => break,
            }
        }
        st.keys.insert(slot.clone(), (None, now));
        if command.kind() == "abort" {
            st.aborts += 1;
            if st.unanswered_message.is_some() {
                // A dialog may be what keeps Pi from answering.
                st.aborting = true;
                self.cancel_dialogs(&mut st, |_| Some("cancelled"));
            }
        }
        let aborts = st.aborts;
        let ticket = st.next_ticket;
        st.next_ticket += 1;
        while st.now_serving != ticket {
            drop(st);
            thread::sleep(Duration::from_millis(2));
            st = self.lock();
        }
        let kind = command.kind().to_owned();
        let refuse =
            |code: &str, error: String| json!({"ack": {"key": key, "error": error, "code": code}});
        let ack = if proto::BLOCKED_COMMANDS.contains(&kind.as_str()) {
            refuse(
                "blocked",
                format!("{kind} is not allowed: it would replace the session under the host"),
            )
        } else {
            let is_message = matches!(&*kind, "prompt" | "steer" | "follow_up");
            let is_stop = matches!(&*kind, "clear_queue" | "abort");
            let withdrawn = |st: &State| is_message && st.aborts != aborts;
            if !is_stop || st.want_running && !st.stopping {
                st = self.wait_for_pi(st, withdrawn);
            }
            while (is_message || is_stop)
                && !withdrawn(&st)
                && let Some((_, at)) = &st.unanswered_message
                && at.elapsed() < Duration::from_secs(2)
            {
                drop(st);
                thread::sleep(Duration::from_millis(2));
                st = self.lock();
            }
            // Pi answers an abort when it has stopped.
            let since = |st: &State| st.unanswered_aborts.last().map(|(_, at)| at.elapsed());
            while is_message
                && !withdrawn(&st)
                && since(&st).is_some_and(|time| time < Duration::from_secs(30))
            {
                drop(st);
                thread::sleep(Duration::from_millis(2));
                st = self.lock();
            }
            if withdrawn(&st) {
                refuse("withdrawn", "Pi was stopped before it got this".into())
            } else if st.pi_stdin.is_none() || st.stopping {
                refuse(
                    "unavailable",
                    format!("Pi is not running (status: {})", status_name(st.status)),
                )
            } else {
                let id = format!("h-{}", st.next_command);
                st.next_command += 1;
                st.last_activity = Instant::now();
                let prompt = command.fields().get("message").and_then(Value::as_str);
                let prompt = prompt.filter(|_| kind == "prompt");
                let prompt = prompt.map(|text| (text.to_owned(), st.seq));
                let value = Value::Object(command.with_id(&id));
                // Pi's answer can only be emitted once this function
                // releases the lock, after the ack is on the client's
                // channel.
                let ack = json!({"ack":
                    {"key": key, "id": id, "epoch": st.epoch, "seq": st.seq}});
                // If only part of the line got through, Pi may still run
                // it (or exit, which the client sees): acknowledge it rather
                // than invite a retry that could run it twice.
                if self.write_to_pi(&mut st, &value) {
                    if is_message {
                        st.unanswered_message = Some((id.clone(), Instant::now()));
                        st.unanswered_messages.push((id.clone(), false));
                    }
                    if kind == "abort" {
                        st.unanswered_aborts.push((id.clone(), Instant::now()));
                        st.aborting = true;
                        for (_, stopped) in &mut st.unanswered_messages {
                            *stopped = true;
                        }
                    }
                    st.unanswered.insert(id, prompt);
                    ack
                } else {
                    refuse("unavailable", "could not write to Pi".into())
                }
            }
        };
        st.now_serving += 1;
        let line = proto::encode(&ack);
        let transient = ack["ack"]["code"] == "unavailable";
        if transient {
            // Not remembered: the next try with this key runs.
            st.keys.remove(&slot);
        } else {
            st.keys.insert(slot, (Some(line.clone()), now));
        }
        let _ = tx.send(line);
        if st.aborting {
            self.cancel_dialogs(&mut st, |_| Some("cancelled"));
        }
    }

    /// Makes sure Pi is up for a command: starts it again if it was stopped
    /// or had failed, and waits while it stops, starts or restarts. Returns
    /// with Pi's stdin set, or after ten seconds without it.
    /// Also returns once the command is `withdrawn`.
    fn wait_for_pi<'a>(
        &'a self,
        mut st: MutexGuard<'a, State>,
        withdrawn: impl Fn(&State) -> bool,
    ) -> MutexGuard<'a, State> {
        let deadline = Instant::now() + Duration::from_secs(10);
        let mut started = false;
        loop {
            if withdrawn(&st) || st.pi_stdin.is_some() && !st.stopping {
                return st;
            }
            if st.stopping {
                st.restart_after_stop = true;
                started = true;
            } else if !st.want_running {
                if started {
                    return st; // It was started for this command and gave up.
                }
                // Stopped by the idle timeout, or failed: start it again.
                if st.status == Status::Failed {
                    st.crashes.clear();
                }
                st.want_running = true;
                started = true;
                self.wake.notify_all();
            }
            if Instant::now() >= deadline {
                return st;
            }
            drop(st);
            thread::sleep(Duration::from_millis(10));
            st = self.lock();
        }
    }

    /// Answers a dialog. Returns an error text if it is not open.
    fn answer(&self, answer: proto::Answer) -> Option<String> {
        let mut st = self.lock();
        let Some(pos) = st.dialogs.iter().position(|(id, _)| *id == answer.dialog) else {
            return Some(format!("dialog {} is not open", answer.dialog));
        };
        if st.dialogs[pos].1.epoch != st.epoch {
            return Some(format!(
                "dialog {} belongs to an earlier Pi process",
                answer.dialog
            ));
        }
        if let Some(problem) = invalid_answer(&st.dialogs[pos].1, &answer) {
            return Some(format!("dialog {}: {problem}", answer.dialog));
        }
        let (id, dialog) = st.dialogs.remove(pos);
        let mut response = json!({"type": "extension_ui_response", "id": dialog.pi_id});
        let mut closed = json!({"id": id, "reason": "answered"});
        if let Some(v) = answer.value {
            response["value"] = json!(v);
            // Typed text can be a secret, and is not passed on.
            if dialog.method == "select" {
                closed["answer"] = json!({"value": v});
            }
        }
        if let Some(c) = answer.confirmed {
            response["confirmed"] = json!(c);
            closed["answer"] = json!({"confirmed": c});
        }
        if answer.cancelled == Some(true) {
            response["cancelled"] = json!(true);
            closed["answer"] = json!({"cancelled": true});
        }
        self.write_to_pi(&mut st, &response);
        st.last_activity = Instant::now();
        self.emit(&mut st, ("dialogClosed", closed));
        None
    }
}

/// Checks an answer against the dialog it answers. Returns the problem.
fn invalid_answer(dialog: &OpenDialog, answer: &proto::Answer) -> Option<String> {
    if answer.cancelled == Some(true) {
        return None;
    }
    match dialog.method.as_str() {
        "confirm" if answer.confirmed.is_none() => {
            Some("a confirm dialog needs confirmed or cancelled".into())
        }
        "confirm" => None,
        _ => match &answer.value {
            None => Some(format!(
                "a {} dialog needs value or cancelled",
                dialog.method
            )),
            Some(v) if dialog.method == "select" && !dialog.options.iter().any(|o| o == v) => Some(
                format!("{v:?} is not one of the options {:?}", dialog.options),
            ),
            Some(_) => None,
        },
    }
}

/// A random journal id: 128 bits from the system's random source.
fn new_journal_id() -> String {
    use std::io::Read;
    let mut bytes = [0u8; 16];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut bytes))
        .expect("read /dev/urandom");
    let hex: String = bytes.iter().map(|b| format!("{b:02x}")).collect();
    format!("j-{hex}")
}

fn status_name(s: Status) -> String {
    serde_json::to_value(s)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn error_line(message: &str) -> String {
    proto::encode(&json!({"error": {"message": message}}))
}
