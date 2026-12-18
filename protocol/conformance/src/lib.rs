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
//! line.
//!
//! Every message a host sends is also checked against the protocol schema.

use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError};
use std::sync::{Arc, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

mod cases;
pub use cases::CASES;

/// How to start the host under test.
#[derive(Debug, Clone)]
pub struct HostUnderTest {
    pub program: PathBuf,
    /// Extra arguments placed before the contract's own.
    pub args: Vec<String>,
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

/// A running host. Dropping it kills the host and removes its folder.
pub struct RunningHost {
    child: Child,
    pub socket: PathBuf,
    pub dir: PathBuf,
}

impl Drop for RunningHost {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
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

impl Harness {
    pub fn start(&self, launch: &Launch) -> RunningHost {
        let dir = scratch_dir();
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
        RunningHost { child, socket, dir }
    }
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
    let wrapped = json!({ "host": message });
    let errors: Vec<String> = validator()
        .iter_errors(&wrapped)
        .map(|e| e.to_string())
        .collect();
    assert!(
        errors.is_empty(),
        "the host sent a message that breaks the schema: {message}\n{errors:#?}"
    );
}

pub const TIMEOUT: Duration = Duration::from_secs(10);

/// One connection to the host.
pub struct Client {
    stream: UnixStream,
    rx: Receiver<Value>,
    /// Set when the host closed the connection.
    closed: Arc<std::sync::atomic::AtomicBool>,
    /// The journal id from `welcome`.
    pub journal: String,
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
    pub fn connect(socket: &Path) -> Self {
        let stream = UnixStream::connect(socket).expect("connect to the host");
        let reader = stream.try_clone().unwrap();
        let (tx, rx) = mpsc::channel();
        let closed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let closed2 = closed.clone();
        thread::spawn(move || {
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            loop {
                buf.clear();
                match reader.read_until(b'\n', &mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(_) => {}
                }
                assert_eq!(buf.last(), Some(&b'\n'), "every host message ends with LF");
                buf.pop();
                let value: Value = serde_json::from_slice(&buf).unwrap_or_else(|e| {
                    panic!(
                        "the host sent a line that is not JSON ({e}): {}",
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
            stream,
            rx,
            closed,
            journal: String::new(),
        }
    }

    /// Connects and completes `hello`; returns the welcome.
    pub fn hello(socket: &Path, client: &str) -> (Self, Value) {
        let mut c = Self::connect(socket);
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
    pub fn join(socket: &Path, client: &str) -> (Self, Vec<Value>) {
        let (mut c, _) = Self::hello(socket, client);
        let replay = c.resume(0, 0);
        (c, replay)
    }

    pub fn send(&mut self, message: &Value) {
        self.send_raw(&format!("{message}\n"));
    }

    pub fn send_raw(&mut self, text: &str) {
        self.stream
            .write_all(text.as_bytes())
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
