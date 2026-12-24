//! The session API of one host.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::time::Duration;

use pi_session_protocol::{ApiError, ApiProblem, CreateSession, PiCheck, SessionInfo, SessionList};
use pi_session_wire as wire;
use serde::Deserialize;

/// How long the host may take to answer. It can have to read the user's
/// shell environment and ask Pi for its version first.
const PATIENCE: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum ApiFailure {
    #[error("Pi Desktop's background process does not answer: {0}")]
    Unreachable(String),
    #[error("{}", .0.message)]
    Refused(ApiProblem),
}

impl From<std::io::Error> for ApiFailure {
    fn from(e: std::io::Error) -> Self {
        Self::Unreachable(e.to_string())
    }
}

/// How to start the host on this device: `pi-host start`.
#[derive(Debug, Clone)]
pub struct Starter {
    pub pi_host: PathBuf,
    /// Where the sessions are kept.
    pub home: PathBuf,
    /// The macOS launch agent to run it as.
    pub launch_agent: Option<String>,
    /// Options for `pi-host serve`.
    pub serve_args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Host {
    socket: PathBuf,
    starter: Option<Arc<Starter>>,
}

impl Host {
    /// The host that listens on `socket`.
    pub fn at(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            starter: None,
        }
    }

    /// This device's host, started if it does not run yet, and again when it
    /// is found to be gone.
    pub fn start(starter: Starter) -> Result<Self, ApiFailure> {
        let mut host = Self {
            socket: PathBuf::new(),
            starter: Some(Arc::new(starter)),
        };
        host.socket = host.run_starter(false)?;
        Ok(host)
    }

    /// Starts the host again if it is gone.
    pub(crate) fn ensure(&self) -> Result<(), ApiFailure> {
        self.run_starter(true).map(|_| ())
    }

    /// Runs `pi-host start`, and returns where the host listens. It does
    /// nothing if the host is there. If that is another build, it is
    /// replaced, unless `any_build`.
    fn run_starter(&self, any_build: bool) -> Result<PathBuf, ApiFailure> {
        #[derive(Deserialize)]
        struct Started {
            socket: PathBuf,
        }
        let Some(s) = &self.starter else {
            return Ok(self.socket.clone());
        };
        let mut cmd = Command::new(&s.pi_host);
        cmd.arg("start").arg("--home").arg(&s.home);
        if let Some(label) = &s.launch_agent {
            cmd.args(["--launch-agent", label]);
        }
        if any_build {
            cmd.arg("--any-build");
        }
        let out = cmd
            .arg("--")
            .args(&s.serve_args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| ApiFailure::Unreachable(format!("{}: {e}", s.pi_host.display())))?;
        match serde_json::from_slice::<Started>(&out.stdout) {
            Ok(started) if out.status.success() => Ok(started.socket),
            _ => {
                let said = String::from_utf8_lossy(&out.stderr);
                Err(ApiFailure::Unreachable(said.trim().to_owned()))
            }
        }
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    pub(crate) fn live_path(session: &str) -> String {
        format!("/sessions/{session}/live")
    }

    /// The most recently changed first.
    pub fn sessions(&self) -> Result<Vec<SessionInfo>, ApiFailure> {
        self.call::<SessionList>("GET", "/sessions", "")
            .map(|l| l.sessions)
    }

    pub fn create(&self, request: &CreateSession) -> Result<SessionInfo, ApiFailure> {
        let body = serde_json::to_string(request).expect("serializes");
        self.call("POST", "/sessions", &body)
    }

    /// Stops the session's Pi. The next command starts it again.
    pub fn stop(&self, session: &str) -> Result<SessionInfo, ApiFailure> {
        self.call("POST", &format!("/sessions/{session}/stop"), "")
    }

    /// Deletes the session. The folder it worked in is not touched.
    pub fn delete(&self, session: &str) -> Result<(), ApiFailure> {
        self.call::<serde_json::Value>("DELETE", &format!("/sessions/{session}"), "")
            .map(|_| ())
    }

    /// Which Pi the host runs, and what is wrong with it. `look_again` after
    /// the user may have changed something.
    pub fn pi(&self, look_again: bool) -> Result<PiCheck, ApiFailure> {
        let path = if look_again {
            "/host/pi?refresh=1"
        } else {
            "/host/pi"
        };
        self.call("GET", path, "")
    }

    fn call<T: for<'a> Deserialize<'a>>(
        &self,
        method: &str,
        path: &str,
        body: &str,
    ) -> Result<T, ApiFailure> {
        let send = || wire::request(&self.socket, method, path, body, PATIENCE);
        let (status, answer) = match send() {
            // Nobody listens, so the request was not received either.
            Err(e) if is_gone(&e) && self.starter.is_some() => {
                self.ensure()?;
                send()?
            }
            result => result?,
        };
        if status >= 400 {
            return Err(refusal(status, &answer));
        }
        serde_json::from_slice(&answer).map_err(|e| ApiFailure::Unreachable(e.to_string()))
    }
}

pub(crate) fn is_gone(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::{ConnectionRefused, NotFound};
    matches!(e.kind(), ConnectionRefused | NotFound)
}

pub(crate) fn refusal(status: u16, body: &[u8]) -> ApiFailure {
    ApiFailure::Refused(match serde_json::from_slice::<ApiError>(body) {
        Ok(e) => e.error,
        Err(_) => ApiProblem {
            code: "unknown".into(),
            message: format!("the host answered with status {status}"),
            resources: Vec::new(),
        },
    })
}
