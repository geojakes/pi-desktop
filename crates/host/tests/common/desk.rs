//! A user with the real Pi. Needs `npm ci` in `protocol/recorder`. The model
//! and the servers are stand-ins on this computer.

#![allow(dead_code)]

use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use host_conformance::scratch_dir;
#[cfg(unix)]
use host_conformance::write_program;
use pi_platform::files::canonical;
use pi_session::{Host, Room, SessionClient, Starter, Update, When};
use pi_session_protocol::CreateSession;
use serde_json::{Value, json};

#[path = "os.rs"]
pub mod os;

pub const PATIENCE: Duration = Duration::from_secs(60);

/// A user with Pi, a model that uses tools, and no MCP servers.
pub struct Desk {
    pub dir: PathBuf,
    pub starter: Starter,
    pub others: Child,
    pub port: u16,
}

pub fn stand_in() -> String {
    format!("{}/tests/mcp/stand-in.mjs", env!("CARGO_MANIFEST_DIR"))
}

impl Desk {
    pub fn new() -> Self {
        Self::with(false)
    }

    pub fn with(keychain: bool) -> Self {
        let dir = canonical(&scratch_dir()).unwrap();
        for folder in ["agent", "user", "project", "bin"] {
            std::fs::create_dir(dir.join(folder)).unwrap();
        }
        let mut others = Command::new("node")
            .args([&stand_in(), "http"])
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut port = String::new();
        let out = others.stdout.take().unwrap();
        BufReader::new(out).read_line(&mut port).unwrap();
        let port: u16 = port.trim().parse().unwrap();
        let models = json!({"providers": {"mock": {"api": "openai-completions", "apiKey": "x",
            "baseUrl": format!("http://127.0.0.1:{port}/v1"),
            "models": [{"id": "mock", "name": "Mock", "contextWindow": 200000, "maxTokens": 8000}]}}});
        std::fs::write(dir.join("agent/models.json"), models.to_string()).unwrap();
        let modules = "../../protocol/recorder/node_modules/@earendil-works/pi-coding-agent";
        let cli = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(modules)
            .join("dist/cli.js");
        assert!(cli.exists(), "run `npm ci` in protocol/recorder first");
        let (pi_host, serve_args) = programs(&dir, &cli, keychain);
        let starter = Starter {
            pi_host,
            home: dir.join("home"),
            launch_agent: None,
            serve_args,
        };
        Self {
            dir,
            starter,
            others,
            port,
        }
    }

    /// What runs Pi in the terminal.
    pub fn pi(&self) -> PathBuf {
        self.dir.join(if cfg!(windows) { "pi.cmd" } else { "pi" })
    }

    /// The script that runs it, to put another one in its place.
    pub fn pis_code(&self) -> PathBuf {
        match cfg!(windows) {
            true => self.dir.join("node_modules/pi/cli.mjs"),
            false => self.pi(),
        }
    }

    pub fn host_pid(&self) -> String {
        os::host_pid(&self.starter.home).unwrap()
    }

    pub fn host(&self) -> Host {
        Host::start(self.starter.clone()).unwrap()
    }

    pub fn read(&self, file: &str) -> Value {
        let text = std::fs::read(self.dir.join(file)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or(Value::Null)
    }

    pub fn stop(&self) {
        os::ask_to_stop(&self.starter.home);
        wait_until("the host is gone", || {
            !self.starter.home.join("host.sock").exists()
        });
    }
}

/// Makes Pi and pi-host for one user, with none of the developer's own
/// settings. Returns pi-host and its options.
#[cfg(unix)]
fn programs(dir: &Path, cli: &Path, keychain: bool) -> (PathBuf, Vec<String>) {
    // Pi opens the page itself.
    for name in ["open", "xdg-open"] {
        let script = format!("#!/bin/sh\necho \"$1\" >> '{}/opened'\n", dir.display());
        write_program(&dir.join("bin").join(name), &script);
    }
    // None of the developer's own settings.
    let env = format!(
        "exec env -i PATH=\"{dir}/bin:$PATH\" HOME='{dir}/user' PI_OFFLINE=1 \
         PI_CODING_AGENT_DIR='{dir}/agent'",
        dir = dir.display()
    );
    let (pi, cli) = (dir.join("pi"), cli.display());
    let log = dir.join("pis.log");
    let script = format!(
        "#!/bin/sh\necho \"$$ $*\" >> '{}'\n{env} node '{cli}' \"$@\"\n",
        log.display()
    );
    write_program(&pi, &script);
    // It looks for `mcp.json` itself.
    let pi_host = dir.join("pi-host");
    let program = env!("CARGO_BIN_EXE_pi-host");
    write_program(&pi_host, format!("#!/bin/sh\n{env} '{program}' \"$@\"\n"));
    let mut serve_args = vec!["--pi-bin".into(), pi.display().to_string()];
    // Not given, macOS would use the real one.
    if keychain || cfg!(target_os = "macos") {
        let tool = dir.join("security");
        write_program(&tool, include_str!("security.py"));
        serve_args.extend(["--security-tool".into(), tool.display().to_string()]);
    }
    (pi_host, serve_args)
}

/// The same on Windows, which has no such Keychain.
#[cfg(windows)]
fn programs(dir: &Path, cli: &Path, keychain: bool) -> (PathBuf, Vec<String>) {
    assert!(!keychain);
    let user = dir.join("user").display().to_string();
    let env = [
        ("USERPROFILE", user.clone()),
        ("HOME", user),
        ("PI_OFFLINE", "1".to_owned()),
        (
            "PI_CODING_AGENT_DIR",
            dir.join("agent").display().to_string(),
        ),
    ];
    let pi = os::npm_pi(dir, cli, &env, "");
    // It looks for `mcp.json` itself.
    let pi_host = os::with_env(dir, "pi-host", env!("CARGO_BIN_EXE_pi-host"), &env);
    (pi_host, vec!["--pi-bin".into(), pi.display().to_string()])
}

impl Drop for Desk {
    fn drop(&mut self) {
        if self.starter.home.join("host.sock").exists() {
            self.stop();
        }
        let _ = self.others.kill();
        let _ = self.others.wait();
        if std::thread::panicking() {
            let log = std::fs::read_to_string(self.starter.home.join("pi-host.log"));
            println!("pi-host.log:\n{}", log.unwrap_or_default());
        } else {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

pub fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// A session as a window shows it.
pub struct Talk {
    pub room: Room,
    pub updates: Receiver<Update>,
}

impl Talk {
    pub fn new(desk: &Desk, host: &Host) -> Self {
        let request = json!({"key": "k", "workspace": {"folder": desk.dir.join("project")}});
        let request: CreateSession = serde_json::from_value(request).unwrap();
        let session = host.create(&request).unwrap().id;
        Self::open(host, &session)
    }

    pub fn open(host: &Host, session: &str) -> Self {
        let session = session.to_owned();
        let (tx, updates) = channel::<Update>();
        let client = SessionClient::connect(host.clone(), &session, "test", move |u| {
            let _ = tx.send(u);
        });
        let room = Room::new(session, client);
        let mut talk = Self { room, updates };
        talk.until("Pi is there", |r| r.can_send());
        talk
    }

    pub fn until(&mut self, what: &str, done: impl Fn(&Room) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(&self.room) {
            let left = deadline.saturating_duration_since(Instant::now());
            let update = self.updates.recv_timeout(left);
            let update = update.unwrap_or_else(|_| {
                panic!("waiting: {what}: {:?}", self.room.chat.transcript.items)
            });
            self.room.apply([update]);
        }
    }

    pub fn says(&mut self, text: &str, reply: &str) {
        self.room.send(text.into(), When::Soon);
        self.until(reply, |r| {
            format!("{:?}", r.chat.transcript.items).contains(reply)
        });
        self.until("Pi rests", |r| !r.chat.is_working());
    }
}
