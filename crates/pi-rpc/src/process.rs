//! Starting Pi and moving records in and out of it.

use std::io::{BufRead, BufReader, Write};
use std::path::PathBuf;
use std::process::{Child, ChildStdin, Command as ProcessCommand, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::thread;

use crate::protocol::{Command, Incoming, parse_record};

/// How to start Pi.
#[derive(Debug, Clone)]
pub struct PiConfig {
    /// The `pi` executable, usually from [`crate::find_pi`].
    pub program: PathBuf,
    /// Extra arguments placed before `--mode rpc`. Tests use this to run a
    /// fake Pi through `node`.
    pub leading_args: Vec<String>,
    /// Extra Pi options after `--mode rpc`, such as `--model` or `--no-session`.
    pub extra_args: Vec<String>,
    /// The folder Pi works in. Pi's tools read and write files here.
    pub cwd: PathBuf,
}

impl PiConfig {
    pub fn new(program: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            leading_args: Vec::new(),
            extra_args: Vec::new(),
            cwd: cwd.into(),
        }
    }
}

#[derive(Debug, thiserror::Error)]
pub enum SpawnError {
    #[error("could not start {program}: {source}")]
    Start {
        program: String,
        source: std::io::Error,
    },
}

/// A running `pi --mode rpc` child process.
///
/// Records from Pi arrive on background threads and are handed to the
/// callback given to [`PiProcess::spawn`]. Dropping the value closes Pi's
/// stdin, which asks Pi to shut down cleanly.
pub struct PiProcess {
    child: Arc<Mutex<Child>>,
    stdin: Mutex<Option<ChildStdin>>,
    next_id: AtomicU64,
}

impl PiProcess {
    /// Starts Pi. `on_record` runs on a reader thread for every record, stderr
    /// line, and finally once with [`Incoming::Exited`].
    pub fn spawn(
        config: &PiConfig,
        on_record: impl Fn(Incoming) + Send + Sync + 'static,
    ) -> Result<Self, SpawnError> {
        let mut child = ProcessCommand::new(&config.program)
            .args(&config.leading_args)
            .args(["--mode", "rpc"])
            .args(&config.extra_args)
            .current_dir(&config.cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|source| SpawnError::Start {
                program: config.program.display().to_string(),
                source,
            })?;

        let stdout = child.stdout.take().expect("stdout is piped");
        let stderr = child.stderr.take().expect("stderr is piped");
        let stdin = child.stdin.take();
        let child = Arc::new(Mutex::new(child));
        let on_record = Arc::new(on_record);

        {
            let on_record = on_record.clone();
            thread::Builder::new()
                .name("pi-stderr".into())
                .spawn(move || {
                    for line in BufReader::new(stderr).lines() {
                        match line {
                            Ok(line) => on_record(Incoming::Stderr(line)),
                            Err(_) => break,
                        }
                    }
                })
                .expect("spawn stderr thread");
        }
        {
            let child = child.clone();
            thread::Builder::new()
                .name("pi-stdout".into())
                .spawn(move || {
                    // `read_until(b'\n')` splits on the LF byte only. Unicode
                    // separators such as U+2028 are multi-byte sequences and
                    // can never match, so they stay inside their JSON string.
                    let mut reader = BufReader::new(stdout);
                    let mut buf = Vec::new();
                    loop {
                        buf.clear();
                        match reader.read_until(b'\n', &mut buf) {
                            Ok(0) | Err(_) => break,
                            Ok(_) => {
                                if buf.last() == Some(&b'\n') {
                                    buf.pop();
                                }
                                if buf.is_empty() {
                                    continue;
                                }
                                let line = String::from_utf8_lossy(&buf);
                                on_record(parse_record(&line));
                            }
                        }
                    }
                    on_record(Incoming::Exited {
                        code: wait_for_exit(&child),
                    });
                })
                .expect("spawn stdout thread");
        }

        Ok(Self {
            child,
            stdin: Mutex::new(stdin),
            next_id: AtomicU64::new(1),
        })
    }

    /// Returns a fresh request id (`req-1`, `req-2`, ...).
    pub fn next_id(&self) -> String {
        format!("req-{}", self.next_id.fetch_add(1, Ordering::Relaxed))
    }

    /// Writes one command to Pi's stdin.
    pub fn send(&self, command: &Command) -> std::io::Result<()> {
        let mut guard = self.stdin.lock().expect("stdin lock poisoned");
        let stdin = guard.as_mut().ok_or_else(|| {
            std::io::Error::new(std::io::ErrorKind::BrokenPipe, "Pi's stdin is closed")
        })?;
        stdin.write_all(command.to_record().as_bytes())?;
        stdin.flush()
    }

    /// Sends a prompt with a fresh id and returns that id.
    pub fn prompt(&self, message: impl Into<String>) -> std::io::Result<String> {
        let id = self.next_id();
        self.send(&Command::Prompt {
            id: Some(id.clone()),
            message: message.into(),
            streaming_behavior: None,
        })?;
        Ok(id)
    }

    /// Asks Pi to stop the current run.
    pub fn abort(&self) -> std::io::Result<()> {
        self.send(&Command::Abort {
            id: Some(self.next_id()),
        })
    }

    /// Closes stdin, which starts Pi's orderly shutdown.
    pub fn shutdown(&self) {
        self.stdin.lock().expect("stdin lock poisoned").take();
    }

    /// Closes stdin, and kills Pi if it has not exited after `grace`. Pi
    /// does not always exit on a closed stdin while a tool runs, and an old
    /// Pi must not keep working in a folder the user left.
    pub fn shutdown_then_kill(self: &Arc<Self>, grace: std::time::Duration) {
        self.shutdown();
        let pi = self.clone();
        thread::Builder::new()
            .name("pi-reaper".into())
            .spawn(move || {
                let deadline = std::time::Instant::now() + grace;
                while std::time::Instant::now() < deadline {
                    if pi.has_exited() {
                        return;
                    }
                    thread::sleep(std::time::Duration::from_millis(25));
                }
                pi.kill();
            })
            .expect("spawn reaper thread");
    }

    /// Closes stdin and waits up to `grace` for Pi to exit, then kills it.
    /// Blocks the caller; for quitting, when no thread may outlive the app.
    pub fn stop_blocking(&self, grace: std::time::Duration) {
        self.shutdown();
        let deadline = std::time::Instant::now() + grace;
        while std::time::Instant::now() < deadline {
            if self.has_exited() {
                return;
            }
            thread::sleep(std::time::Duration::from_millis(20));
        }
        self.kill();
    }

    /// True once the process has exited.
    pub fn has_exited(&self) -> bool {
        self.child
            .lock()
            .map(|mut c| !matches!(c.try_wait(), Ok(None)))
            .unwrap_or(true)
    }

    /// Kills the process without waiting for Pi to finish its work.
    pub fn kill(&self) {
        self.shutdown();
        if let Ok(mut child) = self.child.lock() {
            let _ = child.kill();
        }
    }
}

/// Waits for the child after its stdout closed, without holding the lock for
/// long, so [`PiProcess::kill`] can still get in.
fn wait_for_exit(child: &Mutex<Child>) -> Option<i32> {
    for _ in 0..200 {
        match child.lock().ok()?.try_wait() {
            Ok(Some(status)) => return status.code(),
            Ok(None) => thread::sleep(std::time::Duration::from_millis(25)),
            Err(_) => return None,
        }
    }
    None
}

impl Drop for PiProcess {
    fn drop(&mut self) {
        self.shutdown();
    }
}
