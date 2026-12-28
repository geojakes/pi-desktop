//! The host conformance suite.
//!
//! It drives a session host as a black box: it starts the host as a separate
//! program with Fake Pi in place of Pi, connects to its socket as one or more
//! clients, and checks what comes back. Any host that follows the command
//! line contract below can be checked: the reference host now, pi-host in
//! L1, and pi-host inside a container later.
//!
//! Command line contract for a host under test:
//!
//! ```text
//! <host> --socket PATH --pi-bin FAKE_PI [--idle-timeout-ms N] [--max-restarts N]
//! ```
//!
//! The host must start Pi as `FAKE_PI --mode rpc ...` with the environment it
//! was given (Fake Pi reads its options from `FAKE_PI_*` variables), and
//! listen on `PATH` for the session protocol, one JSON object per LF-ended
//! line. With [`HostUnderTest::api`], the host serves the session API on
//! `PATH` instead. The suite then makes a session and talks to it over its
//! live WebSocket.
//!
//! Every message a host sends is also checked against the protocol schema.

use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use pi_platform::socket::UnixStream;
use serde_json::{Value, json};

mod cases;
pub use cases::CASES;

/// How to start the host under test.
#[derive(Debug, Clone)]
pub struct HostUnderTest {
    pub program: PathBuf,
    /// Extra arguments placed before the contract's own.
    pub args: Vec<String>,
    /// It serves the session API, not the bare protocol.
    pub api: bool,
}

/// Everything a case needs: the host and the Fake Pi binary.
#[derive(Debug, Clone)]
pub struct Harness {
    pub host: HostUnderTest,
    pub fake_pi: PathBuf,
}

/// Fake Pi settings and host options for one run.
#[derive(Debug, Clone, Default)]
pub struct Launch {
    /// `FAKE_PI_*` variables, such as `("RECORDING", "chat")`.
    pub fake_pi: Vec<(String, String)>,
    pub idle_timeout_ms: Option<u64>,
    pub max_restarts: Option<u32>,
    /// Other environment variables for the host.
    pub env: Vec<(String, String)>,
}

impl Launch {
    pub fn recording(name: &str) -> Self {
        Self::default().fake("RECORDING", name).fake("SPEED", "0")
    }
    pub fn fake(mut self, key: &str, value: &str) -> Self {
        self.fake_pi.retain(|(k, _)| k != key);
        self.fake_pi.push((key.into(), value.into()));
        self
    }
}

/// Where a session is reached.
#[derive(Debug, Clone)]
pub struct Address {
    socket: PathBuf,
    /// The path of the session's live WebSocket, in the session API.
    live: Option<String>,
}

impl std::ops::Deref for Address {
    type Target = Path;
    fn deref(&self) -> &Path {
        &self.socket
    }
}

/// A running host. Dropping it kills the host and removes its folder.
pub struct RunningHost {
    child: Child,
    pub socket: Address,
    pub dir: PathBuf,
}

impl Drop for RunningHost {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        if !self.dir.as_os_str().is_empty() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

/// Writes a program for a test. Another process does it: if this one had the
/// file open, a child that another thread forks at that moment would have it
/// open too until its exec, and nothing can run a file that is open for writing.
/// For the same reason it takes the place of an older one in one step.
pub fn write_program(path: &Path, text: impl AsRef<[u8]>) {
    if cfg!(windows) {
        std::fs::write(path, text).expect("write the program");
        return;
    }
    let mut sh = Command::new("/bin/sh")
        .args([
            "-c",
            "cat > \"$1.new\" && chmod 755 \"$1.new\" && mv \"$1.new\" \"$1\"",
            "sh",
        ])
        .arg(path)
        .stdin(Stdio::piped())
        .spawn()
        .expect("start sh");
    let mut stdin = sh.stdin.take().expect("piped");
    stdin.write_all(text.as_ref()).expect("write the program");
    drop(stdin);
    assert!(sh.wait().expect("wait for sh").success(), "{path:?}");
}

/// A fresh folder for one run. Under /tmp on Unix, because socket paths are
/// limited to about 100 bytes and macOS's temp folder is long.
pub fn scratch_dir() -> PathBuf {
    static N: AtomicU64 = AtomicU64::new(0);
    let base = if cfg!(unix) {
        PathBuf::from("/tmp")
    } else {
        std::env::temp_dir()
    };
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .subsec_nanos();
    let dir = base.join(format!(
        "pihc-{}-{}-{nanos}",
        std::process::id(),
        N.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::create_dir_all(&dir).expect("create scratch folder");
    dir
}

impl RunningHost {
    /// Kills the host without warning and keeps its folder, for a second
    /// host to start in.
    pub fn crash(mut self) -> PathBuf {
        let _ = self.child.kill();
        let _ = self.child.wait();
        std::mem::take(&mut self.dir)
    }

    pub fn pid(&self) -> u32 {
        self.child.id()
    }

    /// Waits for the host to exit by itself.
    pub fn wait(&mut self) -> std::process::ExitStatus {
        self.child.wait().expect("wait for the host")
    }
}

impl Harness {
    pub fn start(&self, launch: &Launch) -> RunningHost {
        self.start_in(scratch_dir(), launch)
    }

    /// Starts a host in a folder that an earlier one may have used.
    pub fn start_in(&self, dir: PathBuf, launch: &Launch) -> RunningHost {
        let socket = dir.join("host.sock");
        let mut cmd = Command::new(&self.host.program);
        cmd.args(&self.host.args)
            .arg("--socket")
            .arg(&socket)
            .arg("--pi-bin")
            .arg(&self.fake_pi)
            .current_dir(&dir)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(if std::env::var_os("CONFORMANCE_HOST_LOGS").is_some() {
                Stdio::inherit()
            } else {
                Stdio::null()
            });
        if let Some(ms) = launch.idle_timeout_ms {
            cmd.arg("--idle-timeout-ms").arg(ms.to_string());
        }
        if let Some(n) = launch.max_restarts {
            cmd.arg("--max-restarts").arg(n.to_string());
        }
        for (k, v) in &launch.fake_pi {
            cmd.env(format!("FAKE_PI_{k}"), v);
        }
        for (k, v) in &launch.env {
            cmd.env(k, v);
        }
        let child = cmd
            .spawn()
            .unwrap_or_else(|e| panic!("could not start {}: {e}", self.host.program.display()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while UnixStream::connect(&socket).is_err() {
            assert!(
                Instant::now() < deadline,
                "the host did not listen on {} within 10 s",
                socket.display()
            );
            thread::sleep(Duration::from_millis(10));
        }
        let live = self.host.api.then(|| make_session(&socket, &dir));
        RunningHost {
            child,
            socket: Address { socket, live },
            dir,
        }
    }
}

/// Makes a session in `folder` and returns the path to its messages.
fn make_session(socket: &Path, folder: &Path) -> String {
    let body = json!({"key": "conformance", "workspace": {"folder": folder}}).to_string();
    let (status, answer) =
        pi_session_wire::request(socket, "POST", "/sessions", &body, TIMEOUT).expect("an answer");
    let info: Value = serde_json::from_slice(&answer).expect("JSON");
    assert_eq!(status, 201, "{info}");
    assert_valid(&json!({ "sessionInfo": info }));
    format!("/sessions/{}/live", info["id"].as_str().unwrap())
}

fn validator() -> &'static jsonschema::Validator {
    static V: OnceLock<jsonschema::Validator> = OnceLock::new();
    V.get_or_init(|| {
        let schema: Value = serde_json::from_str(pi_session_protocol::SCHEMA).unwrap();
        jsonschema::validator_for(&schema).unwrap()
    })
}

/// Panics if `message` is not a valid host message.
pub fn assert_valid_host_message(message: &Value) {
    assert_valid(&json!({ "host": message }));
}

/// Panics if `wrapped`, such as `{"sessionInfo": ...}`, breaks the schema.
pub fn assert_valid(wrapped: &Value) {
    let errors: Vec<String> = validator()
        .iter_errors(wrapped)
        .map(|e| e.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "the host sent a message that breaks the schema: {wrapped}\n{errors:#?}"
    );
}

pub const TIMEOUT: Duration = Duration::from_secs(10);

/// One connection to the host.
pub struct Client {
    out: Out,
    rx: Receiver<Value>,
    /// Set when the host closed the connection.
    closed: Arc<std::sync::atomic::AtomicBool>,
    /// The journal id from `welcome`.
    pub journal: String,
}

enum Out {
    Lines(UnixStream),
    Live(Box<pi_session_wire::Sender>),
}

/// What `resumeFrom` returned.
#[derive(Debug, Clone)]
pub struct Replay {
    /// The seq the replay starts at.
    pub from: u64,
    /// The host told the client to drop its cache.
    pub reset: bool,
    /// The numbered messages between `replay` and `caughtUp`.
    pub messages: Vec<Value>,
    /// The `caughtUp` position.
    pub caught_up: Value,
}

impl Client {
    pub fn connect(host: &Address) -> Self {
        // Reads the next message; `None` once the host is gone.
        let mut next: Box<dyn FnMut() -> Option<Vec<u8>> + Send>;
        let out = match &host.live {
            None => {
                let stream = UnixStream::connect(&host.socket).expect("connect to the host");
                let mut reader = BufReader::new(stream.try_clone().unwrap());
                next = Box::new(move || {
                    let mut buf = Vec::new();
                    if reader.read_until(b'\n', &mut buf).ok()? == 0 {
                        return None;
                    }
                    assert_eq!(buf.pop(), Some(b'\n'), "every host message ends with LF");
                    Some(buf)
                });
                Out::Lines(stream)
            }
            Some(live) => {
                let (mut receiver, sender) = pi_session_wire::open(&host.socket, live)
                    .expect("connect to the host")
                    .unwrap_or_else(|(status, body)| {
                        panic!("{status}: {}", String::from_utf8_lossy(&body))
                    });
                next = Box::new(move || Some(receiver.receive().ok()??.into_bytes()));
                Out::Live(Box::new(sender))
            }
        };
        let (tx, rx) = mpsc::channel();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed2 = closed.clone();
        thread::spawn(move || {
            while let Some(buf) = next() {
                let value: Value = serde_json::from_slice(&buf).unwrap_or_else(|e| {
                    panic!(
                        "the host sent a message that is not JSON ({e}): {}",
                        String::from_utf8_lossy(&buf)
                    )
                });
                assert_valid_host_message(&value);
                if tx.send(value).is_err() {
                    break;
                }
            }
            closed2.store(true, Ordering::SeqCst);
        });
        Self {
            out,
            rx,
            closed,
            journal: String::new(),
        }
    }

    /// Connects and completes `hello`; returns the welcome.
    pub fn hello(host: &Address, client: &str) -> (Self, Value) {
        let mut c = Self::connect(host);
        c.send(&json!({"hello": {"protocol": [1, 1], "client": client}}));
        let welcome = c.recv();
        assert!(
            welcome.get("welcome").is_some(),
            "expected welcome, got {welcome}"
        );
        c.journal = welcome["welcome"]["journal"]
            .as_str()
            .expect("welcome has a journal id")
            .to_owned();
        (c, welcome["welcome"].clone())
    }

    /// Connects, says hello, and resumes from the start. Returns the client
    /// and the replayed numbered messages.
    pub fn join(host: &Address, client: &str) -> (Self, Vec<Value>) {
        let (mut c, _) = Self::hello(host, client);
        let replay = c.resume(0, 0);
        (c, replay)
    }

    pub fn send(&mut self, message: &Value) {
        self.send_raw(&format!("{message}\n"));
    }

    pub fn send_raw(&mut self, text: &str) {
        match &mut self.out {
            Out::Lines(stream) => stream.write_all(text.as_bytes()),
            Out::Live(sender) => sender.send([text]),
        }
        .expect("write to the host");
    }

    pub fn recv(&mut self) -> Value {
        self.recv_within(TIMEOUT)
            .unwrap_or_else(|| panic!("no message from the host within {TIMEOUT:?}"))
    }

    pub fn recv_within(&mut self, timeout: Duration) -> Option<Value> {
        match self.rx.recv_timeout(timeout) {
            Ok(v) => Some(v),
            Err(RecvTimeoutError::Timeout) | Err(RecvTimeoutError::Disconnected) => None,
        }
    }

    /// True once the host has closed this connection (waits up to `timeout`).
    pub fn is_closed_within(&mut self, timeout: Duration) -> bool {
        let deadline = Instant::now() + timeout;
        while Instant::now() < deadline {
            if self.closed.load(Ordering::SeqCst) {
                return true;
            }
            thread::sleep(Duration::from_millis(10));
        }
        false
    }

    /// Resumes in this connection's journal and returns the numbered
    /// messages up to `caughtUp`. Checks that the host did not ask for a
    /// reset, except for a client with no cache.
    pub fn resume(&mut self, epoch: u64, seq: u64) -> Vec<Value> {
        let journal = self.journal.clone();
        let r = self.resume_in(&journal, epoch, seq);
        assert!(!r.reset, "resuming in the same journal must not reset");
        r.messages
    }

    /// Sends `resumeFrom` for any journal id and returns everything up to
    /// `caughtUp`.
    pub fn resume_in(&mut self, journal: &str, epoch: u64, seq: u64) -> Replay {
        self.send(&json!({"resumeFrom": {"journal": journal, "epoch": epoch, "seq": seq}}));
        let first = self.recv();
        let replay = first.get("replay").unwrap_or_else(|| {
            panic!("resumeFrom must be answered with replay first, got {first}")
        });
        let from = replay["from"].as_u64().unwrap();
        let reset = replay["reset"].as_bool().unwrap();
        let mut messages = Vec::new();
        loop {
            let m = self.recv();
            if m.get("caughtUp").is_some() {
                return Replay {
                    from,
                    reset,
                    messages,
                    caught_up: m["caughtUp"].clone(),
                };
            }
            assert!(
                m.get("seq").is_some(),
                "only numbered messages may come between replay and caughtUp, got {m}"
            );
            messages.push(m);
        }
    }

    /// Sends a command and returns the ack, collecting any numbered messages
    /// that arrive before it into `seen`.
    pub fn command(&mut self, key: &str, command: Value, seen: &mut Vec<Value>) -> Value {
        self.send(&json!({"command": command, "key": key}));
        loop {
            let m = self.recv();
            if m.get("ack").is_some() {
                assert_eq!(m["ack"]["key"], key, "ack for the wrong key");
                return m["ack"].clone();
            }
            seen.push(m);
        }
    }

    /// Collects messages until `done` returns true for one (included).
    pub fn until(&mut self, mut done: impl FnMut(&Value) -> bool) -> Vec<Value> {
        let mut out = Vec::new();
        loop {
            let m = self.recv();
            let stop = done(&m);
            out.push(m);
            if stop {
                return out;
            }
        }
    }

    /// Collects messages until the session status becomes `status`.
    pub fn until_status(&mut self, status: &str) -> Vec<Value> {
        self.until(|m| m["status"] == status)
    }
}

/// The `type` of a numbered record message, or "".
pub fn record_type(m: &Value) -> &str {
    m["record"]["type"].as_str().unwrap_or("")
}

/// True for a streaming delta, which a host may delete from its journal once
/// the turn has settled. Replays may leave these out; live clients get them.
pub fn is_delta(m: &Value) -> bool {
    matches!(record_type(m), "message_update" | "tool_execution_update")
}

/// The messages that every replay must contain.
pub fn lasting(messages: &[Value]) -> Vec<Value> {
    messages.iter().filter(|m| !is_delta(m)).cloned().collect()
}

/// Runs every case; returns the names of the ones that failed.
pub fn run_all(harness: &Harness, filter: Option<&str>) -> Vec<&'static str> {
    let mut failed = Vec::new();
    for (name, case) in CASES {
        if filter.is_some_and(|f| !name.contains(f)) {
            continue;
        }
        let h = harness.clone();
        let result = thread::spawn(move || case(&h)).join();
        match result {
            Ok(()) => println!("ok    {name}"),
            Err(_) => {
                println!("FAIL  {name}");
                failed.push(*name);
            }
        }
    }
    failed
}

/// Writes one `#[test]` per case, run against the [`Harness`] that the
/// given expression makes.
#[macro_export]
macro_rules! conformance_tests {
    ($harness:expr) => {
        $crate::conformance_tests! { @cases $harness;
            handshake_welcome,
            handshake_refuses_unknown_versions,
            first_message_must_be_hello,
            invalid_message_gets_an_error,
            numbered_messages_wait_for_resume,
            prompt_streams_numbered_records_in_order,
            replay_matches_what_live_clients_saw,
            resume_from_an_unknown_position_replays_everything,
            resume_with_another_journal_id_resets,
            resume_from_an_older_epoch_stops_at_the_next_epoch,
            replay_and_caught_up_come_even_with_nothing_to_replay,
            two_clients_see_the_same_stream,
            duplicate_key_runs_the_command_once,
            a_retry_while_the_first_try_waits_runs_once,
            ack_comes_before_the_commands_output,
            keys_are_scoped_to_the_client,
            session_replacement_is_refused,
            command_with_an_id_is_rejected,
            pi_crash_restarts_in_a_new_epoch,
            an_ack_says_when_pi_got_the_command,
            a_command_that_died_with_pi_can_be_told,
            crash_loop_gives_up,
            a_command_after_failed_starts_pi,
            an_unavailable_refusal_is_not_remembered,
            dialog_is_resent_and_first_answer_wins,
            dialogs_close_when_pi_exits,
            dialog_confirm_false_reaches_pi,
            dialog_cancel_reaches_pi,
            dialog_select_value_reaches_pi,
            invalid_answers_are_refused,
            fire_and_forget_ui_is_a_plain_record,
            idle_timeout_stops_pi_and_a_command_starts_it,
            a_command_during_the_idle_stop_is_delivered,
            compaction_counts_as_working,
            host_survives_bad_lines_from_pi,
            session_outlives_its_clients,
            an_abort_that_pi_never_answered_ends_with_that_pi,
            a_command_that_pi_never_answered_ends_with_that_pi,
            a_dialog_closes_when_its_timeout_passes,
            a_dialog_closes_when_pi_withdraws_it,
            a_dialog_times_out_while_another_stays_open,
            abort_cancels_dialogs_until_pi_has_stopped,
            a_commands_dialog_outlives_the_turn,
            an_unanswered_command_keeps_pi_running,
            pi_gets_one_message_at_a_time,
            an_abort_takes_back_the_messages_that_wait,
            a_message_after_an_abort_waits_until_pi_has_stopped,
            an_abort_that_waits_for_a_message_cancels_its_dialog,
            a_stop_does_not_start_pi,
            a_message_that_begins_after_the_abort_is_stopped,
            a_client_that_joins_mid_turn_gets_the_turn_so_far,
        }
    };
    (@cases $harness:expr; $($name:ident),* $(,)?) => {
        $( #[test] fn $name() {
            let (_, case) = $crate::CASES
                .iter()
                .find(|(n, _)| *n == stringify!($name))
                .expect("case exists");
            case(&$harness);
        } )*

        #[test]
        fn every_case_has_a_test() {
            let listed = [$(stringify!($name)),*];
            for (name, _) in $crate::CASES {
                assert!(listed.contains(name), "add {name} to conformance_tests!");
            }
        }
    };
}
