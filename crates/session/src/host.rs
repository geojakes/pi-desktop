//! The session API of one host.

use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use pi_session_protocol::{
    ApiError, ApiProblem, ChangeFolder, ChangeSession, CreateSession, FindFiles, Folder,
    ForkSession, FoundFiles, HostInfo, PiCheck, SessionChanges, SessionInfo, SessionList,
};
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

impl Starter {
    /// Where the host writes its log.
    pub fn log(&self) -> PathBuf {
        self.home.join("pi-host.log")
    }
}

#[derive(Debug, Clone)]
pub struct Host {
    socket: PathBuf,
    starter: Option<Arc<Starter>>,
    /// It is of another build, and stays while a session is busy.
    outdated: Arc<AtomicBool>,
}

impl Host {
    /// The host that listens on `socket`.
    pub fn at(socket: impl Into<PathBuf>) -> Self {
        Self {
            socket: socket.into(),
            starter: None,
            outdated: Arc::default(),
        }
    }

    /// This device's host, started if it does not run yet, and again when it
    /// is found to be gone.
    pub fn start(starter: Starter) -> Result<Self, ApiFailure> {
        let mut host = Self {
            socket: PathBuf::new(),
            starter: Some(Arc::new(starter)),
            outdated: Arc::default(),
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
            outdated: bool,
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
        let out = pi_platform::no_window(&mut cmd)
            .arg("--")
            .args(&s.serve_args)
            .stdin(Stdio::null())
            .output()
            .map_err(|e| ApiFailure::Unreachable(format!("{}: {e}", s.pi_host.display())))?;
        match serde_json::from_slice::<Started>(&out.stdout) {
            Ok(started) if out.status.success() => {
                if !any_build {
                    self.outdated.store(started.outdated, Ordering::Relaxed);
                }
                Ok(started.socket)
            }
            _ => {
                let said = String::from_utf8_lossy(&out.stderr);
                Err(ApiFailure::Unreachable(said.trim().to_owned()))
            }
        }
    }

    /// Whether the host was busy the last time that it was to be replaced by
    /// the one of this build.
    pub fn is_outdated(&self) -> bool {
        self.outdated.load(Ordering::Relaxed)
    }

    /// Replaces a host of another build, if it is not busy.
    pub fn update(&self) -> Result<(), ApiFailure> {
        self.run_starter(false).map(|_| ())
    }

    pub(crate) fn socket(&self) -> &Path {
        &self.socket
    }

    pub(crate) fn live_path(session: &str) -> String {
        format!("/sessions/{session}/live")
    }

    /// Also the archived ones, the most recently changed first.
    pub fn sessions(&self) -> Result<Vec<SessionInfo>, ApiFailure> {
        self.list().map(|l| l.sessions)
    }

    /// The sessions and folders. [`crate::ListClient`] says when they change.
    pub fn list(&self) -> Result<SessionList, ApiFailure> {
        self.call("GET", "/sessions", "")
    }

    /// Renames, archives or restores a session.
    pub fn change(&self, session: &str, change: &ChangeSession) -> Result<SessionInfo, ApiFailure> {
        let body = serde_json::to_string(change).expect("serializes");
        self.call("PATCH", &format!("/sessions/{session}"), &body)
    }

    /// Lists a folder.
    pub fn add_folder(&self, path: &str) -> Result<Folder, ApiFailure> {
        self.call("POST", "/folders", &folder_body(path, None)?)
    }

    /// Changes the user's answer about the folder's own Pi settings.
    pub fn trust_folder(&self, path: &str, trust: bool) -> Result<Folder, ApiFailure> {
        self.call("PATCH", "/folders", &folder_body(path, Some(trust))?)
    }

    /// Takes a folder off the list and archives its sessions. The folder
    /// itself is not touched.
    pub fn remove_folder(&self, path: &str) -> Result<(), ApiFailure> {
        self.call::<serde_json::Value>("DELETE", "/folders", &folder_body(path, None)?)
            .map(|_| ())
    }

    pub fn create(&self, request: &CreateSession) -> Result<SessionInfo, ApiFailure> {
        let body = serde_json::to_string(request).expect("serializes");
        self.call("POST", "/sessions", &body)
    }

    /// Makes a session that goes on from this one.
    pub fn fork(&self, session: &str, request: &ForkSession) -> Result<SessionInfo, ApiFailure> {
        let body = serde_json::to_string(request).expect("serializes");
        self.call("POST", &format!("/sessions/{session}/fork"), &body)
    }

    /// Looks for files in the session's folder by a part of their path.
    pub fn find_files(&self, session: &str, text: &str) -> Result<FoundFiles, ApiFailure> {
        let body = FindFiles { text: text.into() };
        let body = serde_json::to_string(&body).expect("serializes");
        self.call("POST", &format!("/sessions/{session}/files"), &body)
    }

    /// What is different in the session's folder since it started.
    pub fn changes(&self, session: &str) -> Result<SessionChanges, ApiFailure> {
        self.call("GET", &format!("/sessions/{session}/changes"), "")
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

    /// The host program itself.
    pub fn info(&self) -> Result<HostInfo, ApiFailure> {
        self.call("GET", "/host", "")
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

fn folder_body(path: &str, trust: Option<bool>) -> Result<String, ApiFailure> {
    let path = path.parse().map_err(|_| {
        ApiFailure::Refused(ApiProblem {
            code: "invalid".into(),
            message: "The folder has no name.".into(),
            resources: Vec::new(),
        })
    })?;
    Ok(serde_json::to_string(&ChangeFolder { path, trust }).expect("serializes"))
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
