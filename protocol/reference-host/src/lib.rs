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
//! - A client gets numbered messages only after `resumeFrom`: first the
//!   journal after the given position, then open dialogs it may have missed,
//!   then `caughtUp`, then live messages. A position the host never reached
//!   (a lost journal) replays everything.
//! - Commands get a host id (`h-N`) and go to Pi in arrival order. A repeated
//!   key from the same client within ten minutes gets the first ack again
//!   and is not sent twice. Commands that would replace the session are
//!   refused.
//! - Pi's dialog requests become numbered `dialog` messages with host ids.
//!   The first answer wins; every client then gets `dialogClosed`. When Pi
//!   exits, open dialogs close with reason `piExited`.
//! - When Pi exits unexpectedly, the host starts it again in a new epoch,
//!   with back-off, and gives up (`failed`) after too many crashes in a
//!   minute. Sequence numbers keep counting across epochs.
//! - With an idle timeout set, the host stops Pi (`stopped`) once it has
//!   been idle that long with no open dialog; the next command starts it in
//!   a new epoch.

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
    epoch: u64,
    seq: u64,
    status: Status,
    /// Every numbered message, encoded, in order. In memory only.
    journal: Vec<(u64, String)>,
    subscribers: Vec<Subscriber>,
    /// (client id, key) -> (ack line, when).
    keys: HashMap<(String, String), (String, Instant)>,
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
                epoch: 0,
                seq: 0,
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
    fn emit(&self, st: &mut State, body: (&str, Value)) -> (u64, String) {
        st.seq += 1;
        let mut msg = serde_json::Map::new();
        msg.insert("epoch".into(), json!(st.epoch));
        msg.insert("seq".into(), json!(st.seq));
        msg.insert(body.0.into(), body.1);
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
            if st.stopping {
                st.stopping = false;
                st.want_running = false;
                self.set_status(&mut st, Status::Stopped);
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
        let kind = record["type"].as_str().unwrap_or_default();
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
            st.dialogs.push((
                id,
                OpenDialog {
                    pi_id,
                    epoch,
                    line,
                    seq,
                },
            ));
            return;
        }
        match kind {
            "agent_start" => self.set_status(&mut st, Status::Working),
            "agent_settled" => {
                st.last_activity = Instant::now();
            }
            _ => {}
        }
        let settled = kind == "agent_settled";
        self.emit(&mut st, ("record", record));
        if settled {
            self.set_status(&mut st, Status::Idle);
        }
    }

    fn write_to_pi(&self, st: &mut State, value: &Value) -> bool {
        let Some(stdin) = st.pi_stdin.as_mut() else {
            return false;
        };
        let line = proto::encode(value);
        stdin
            .write_all(line.as_bytes())
            .and_then(|_| stdin.flush())
            .is_ok()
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
                    self.resume(conn, &tx, r.resume_from.seq);
                }
                (ClientMessage::CommandMessage(c), Some(client)) => {
                    let line = self.command(client, c.key.to_string(), c.command);
                    let _ = tx.send(line);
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

    fn resume(&self, conn: u64, tx: &Sender<String>, from: u64) {
        let mut st = self.lock();
        // A position past the end means the host lost its journal (or the
        // client talked to another host): replay everything.
        let from = if from > st.seq { 0 } else { from };
        for (seq, line) in &st.journal {
            if *seq > from {
                let _ = tx.send(line.clone());
            }
        }
        for (_, d) in &st.dialogs {
            if d.seq <= from {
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

    /// Returns the ack line for a command.
    fn command(&self, client: &str, key: String, command: PiCommand) -> String {
        let mut st = self.lock();
        let now = Instant::now();
        st.keys
            .retain(|_, (_, at)| now.duration_since(*at) < proto::COMMAND_KEY_TTL);
        let slot = (client.to_owned(), key.clone());
        if let Some((line, _)) = st.keys.get(&slot) {
            return line.clone();
        }
        let kind = command.kind().to_owned();
        let ack = if proto::BLOCKED_COMMANDS.contains(&kind.as_str()) {
            json!({"ack": {"key": key, "error": format!("{kind} is not allowed: it would replace the session under the host")}})
        } else {
            if !st.want_running && st.status == Status::Stopped {
                // The idle timeout stopped Pi: start it again for this
                // command. It is written once Pi is up.
                st.want_running = true;
                self.wake.notify_all();
                st = self.wait_for_pi(st);
            }
            if st.pi_stdin.is_none() {
                json!({"ack": {"key": key, "error": format!("Pi is not running (status: {})", status_name(st.status))}})
            } else {
                let id = format!("h-{}", st.next_command);
                st.next_command += 1;
                st.last_activity = now;
                let value = Value::Object(command.with_id(&id));
                if self.write_to_pi(&mut st, &value) {
                    json!({"ack": {"key": key, "id": id}})
                } else {
                    json!({"ack": {"key": key, "error": "could not write to Pi"}})
                }
            }
        };
        let line = proto::encode(&ack);
        st.keys.insert(slot, (line.clone(), now));
        line
    }

    fn wait_for_pi<'a>(&'a self, mut st: MutexGuard<'a, State>) -> MutexGuard<'a, State> {
        let deadline = Instant::now() + Duration::from_secs(10);
        while st.pi_stdin.is_none() && st.want_running && Instant::now() < deadline {
            drop(st);
            thread::sleep(Duration::from_millis(10));
            st = self.lock();
        }
        st
    }

    /// Answers a dialog. Returns an error text if it is not open.
    fn answer(&self, answer: proto::Answer) -> Option<String> {
        let mut st = self.lock();
        let Some(pos) = st.dialogs.iter().position(|(id, _)| *id == answer.dialog) else {
            return Some(format!("dialog {} is not open", answer.dialog));
        };
        let (id, dialog) = st.dialogs.remove(pos);
        if dialog.epoch != st.epoch {
            return Some(format!("dialog {id} belongs to an earlier Pi process"));
        }
        let mut response = json!({"type": "extension_ui_response", "id": dialog.pi_id});
        if let Some(v) = answer.value {
            response["value"] = json!(v);
        }
        if let Some(c) = answer.confirmed {
            response["confirmed"] = json!(c);
        }
        if answer.cancelled == Some(true) {
            response["cancelled"] = json!(true);
        }
        self.write_to_pi(&mut st, &response);
        st.last_activity = Instant::now();
        self.emit(
            &mut st,
            ("dialogClosed", json!({"id": id, "reason": "answered"})),
        );
        None
    }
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
