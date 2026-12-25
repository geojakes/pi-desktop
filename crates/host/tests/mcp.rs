//! The user's MCP servers, with the real Pi: what counts here is that Pi uses
//! them, also in the terminal, and that nothing is left running.
//!
//! Needs `npm ci` in `protocol/recorder`. The servers, the model and the
//! browser are stand-ins on this computer.

#![cfg(unix)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::TcpStream;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{Receiver, channel};
use std::time::{Duration, Instant};

use host_conformance::{scratch_dir, write_program};
use pi_session::{
    Host, McpClient, McpIntent, McpServers, McpStep, McpUpdate, Room, SessionClient, Starter,
    Typed, Update, When, new_server,
};
use pi_session_protocol::{
    CreateSession, McpClientMessage, McpServer, McpServerState as State, NewMcpServer,
};
use serde_json::{Value, json};

const PATIENCE: Duration = Duration::from_secs(60);

/// A user with Pi, a model that uses tools, and no MCP servers.
struct Desk {
    dir: PathBuf,
    starter: Starter,
    others: Child,
    port: u16,
}

fn stand_in() -> String {
    format!("{}/tests/mcp/stand-in.mjs", env!("CARGO_MANIFEST_DIR"))
}

impl Desk {
    fn new() -> Self {
        Self::with(false)
    }

    fn with(keychain: bool) -> Self {
        let dir = scratch_dir().canonicalize().unwrap();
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
        // Pi opens the page itself.
        for name in ["open", "xdg-open"] {
            let script = format!("#!/bin/sh\necho \"$1\" >> '{}/opened'\n", dir.display());
            write_program(&dir.join("bin").join(name), &script);
        }
        let modules = "../../protocol/recorder/node_modules/@earendil-works/pi-coding-agent";
        let cli = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join(modules)
            .join("dist/cli.js");
        assert!(cli.exists(), "run `npm ci` in protocol/recorder first");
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
            write_program(&tool, include_str!("common/security.py"));
            serve_args.extend(["--security-tool".into(), tool.display().to_string()]);
        }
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

    fn host(&self) -> Host {
        Host::start(self.starter.clone()).unwrap()
    }

    fn config(&self) -> PathBuf {
        self.dir.join("agent/mcp.json")
    }

    fn read(&self, file: &str) -> Value {
        let text = std::fs::read(self.dir.join(file)).unwrap_or_default();
        serde_json::from_slice(&text).unwrap_or(Value::Null)
    }

    /// The keys in the Keychain.
    fn kept(&self) -> Vec<String> {
        let items = self.read("keychain.json");
        let items = items.as_object().cloned().unwrap_or_default();
        let mut kept: Vec<_> = items.values().map(|v| v.as_str().unwrap().into()).collect();
        kept.sort();
        kept
    }

    /// What Pi in the terminal says about its servers.
    fn terminal(&self) -> Vec<(String, String)> {
        let out = Command::new(self.dir.join("pi"))
            .args(["mcp", "list", "--json"])
            .current_dir(self.dir.join("user"))
            .output()
            .unwrap();
        let report: Value = serde_json::from_slice(&out.stdout).unwrap();
        let text = |v: &Value| v.as_str().unwrap().to_owned();
        let servers = report["servers"].as_array().unwrap().iter();
        servers
            .map(|s| (text(&s["name"]), text(&s["state"])))
            .collect()
    }

    /// The Pis that run `pi mcp` with this.
    fn helpers(&self, command: &str) -> usize {
        let started = std::fs::read_to_string(self.dir.join("pis.log")).unwrap_or_default();
        let word = format!(" mcp {command}");
        let mine = started.lines().filter(|l| l.contains(&word));
        mine.filter(|l| runs(l.split(' ').next().unwrap())).count()
    }

    /// How often Pi has been asked for its list.
    fn looks(&self) -> usize {
        let started = std::fs::read_to_string(self.dir.join("pis.log")).unwrap_or_default();
        started.lines().filter(|l| l.contains(" mcp list")).count()
    }

    /// Asks the server on the web.
    fn web(&self, path: &str) -> String {
        let mut stream = TcpStream::connect(("127.0.0.1", self.port)).unwrap();
        let head = "HTTP/1.1\r\nhost: x\r\nconnection: close\r\n\r\n";
        write!(stream, "GET {path} {head}").unwrap();
        let mut answer = String::new();
        stream.read_to_string(&mut answer).unwrap();
        let (_, body) = answer.split_once("\r\n\r\n").unwrap();
        // In chunks: the length, and then the body.
        body.lines().nth(1).unwrap_or_default().to_owned()
    }

    fn in_terminal(&self, args: &[&str]) {
        let mut pi = Command::new(self.dir.join("pi"));
        let out = pi.arg("mcp").args(args).current_dir(self.dir.join("user"));
        assert!(out.output().unwrap().status.success(), "{args:?}");
    }

    /// How often the server was started, and how many of it run.
    fn started(&self, notes: &str) -> (usize, usize) {
        let pids = std::fs::read_to_string(self.dir.join(notes)).unwrap_or_default();
        let running = pids.lines().filter(|pid| runs(pid)).count();
        (pids.lines().count(), running)
    }

    fn stop(&self) {
        let pid = std::fs::read_to_string(self.starter.home.join("host.lock")).unwrap();
        let _ = Command::new("kill").arg(pid.trim()).status();
        wait_until("the host is gone", || {
            !self.starter.home.join("host.sock").exists()
        });
    }
}

impl Drop for Desk {
    fn drop(&mut self) {
        if self.starter.home.join("host.sock").exists() {
            self.stop();
        }
        let _ = self.others.kill();
        let _ = self.others.wait();
        if !std::thread::panicking() {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }
}

fn runs(pid: &str) -> bool {
    let ps = Command::new("ps").args(["-o", "stat=", "-p", pid]).output();
    let stat = String::from_utf8_lossy(&ps.unwrap().stdout)
        .trim()
        .to_owned();
    !stat.is_empty() && !stat.starts_with('Z')
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + PATIENCE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting: {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Everything under a folder but Pi's own files.
fn everything_written(dir: &Path) -> String {
    let mut all = String::new();
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            all += &everything_written(&path);
        } else if !path.ends_with("mcp-auth.json") && !path.ends_with("keychain.json") {
            all += &String::from_utf8_lossy(&std::fs::read(&path).unwrap_or_default());
        }
    }
    all
}

/// The servers as a window shows them.
struct Screen {
    client: McpClient,
    updates: Receiver<McpUpdate>,
    shown: McpServers,
}

impl Screen {
    fn open(host: &Host, folder: Option<&Path>) -> Self {
        let (tx, updates) = channel();
        let client = McpClient::connect(host, move |u| drop(tx.send(u))).unwrap();
        let mut screen = Self {
            client,
            updates,
            shown: McpServers::default(),
        };
        screen.look(folder);
        screen
    }

    fn look(&mut self, folder: Option<&Path>) {
        let folder = folder.map(|f| f.to_str().unwrap());
        self.client.send(&McpServers::look(folder));
        self.shown.list = None;
        self.settled();
    }

    fn wait(&mut self, what: &str, done: impl Fn(&McpServers) -> bool) {
        let deadline = Instant::now() + PATIENCE;
        while !done(&self.shown) {
            let left = deadline.saturating_duration_since(Instant::now());
            match self.updates.recv_timeout(left) {
                Ok(update) => self.shown.apply(update),
                Err(e) => panic!("waiting for {what}: {e}: {:?}", self.shown),
            }
        }
    }

    /// Until Pi has said how the servers are.
    fn settled(&mut self) {
        self.wait("the list", |s| {
            let checking = |s: &McpServer| s.state == State::Checking;
            s.list.as_ref().is_some_and(|l| !l.iter().any(checking))
        });
    }

    fn state(&mut self, name: &str, state: State) -> McpServer {
        let is = |s: &McpServer| *s.name == *name && s.state == state;
        self.wait(&format!("{name} is {state}"), |s| {
            s.list.iter().flatten().any(is)
        });
        let mut all = self.shown.list.iter().flatten();
        all.find(|s| is(s)).unwrap().clone()
    }

    fn send(&mut self, message: Option<McpClientMessage>) {
        self.client.send(&message.expect("something to send"));
    }

    fn begin(&mut self, name: &str, intent: McpIntent) {
        let message = self.shown.want(name, intent);
        let message = message.or_else(|| self.shown.confirm());
        self.send(message);
    }

    /// Returns what the user is told, and whether that is a problem.
    fn finish(&mut self) -> (String, bool) {
        self.wait("the result", |s| s.step.is_none());
        let (_, note) = self.shown.note.clone().expect("a result");
        (note.text, note.is_problem)
    }

    fn want(&mut self, name: &str, intent: McpIntent) -> (String, bool) {
        self.begin(name, intent);
        self.finish()
    }

    fn add(&mut self, new: NewMcpServer) {
        let name = new.name.clone();
        let told = self.want(&name, McpIntent::Add(Box::new(new)));
        assert_eq!(told, (format!("Added {name}."), false));
    }

    fn sign_in(&mut self, name: &str) {
        self.begin(name, McpIntent::SignIn);
        let page = self.page();
        come_back(&page, "code=good");
        assert_eq!(self.finish(), (format!("Signed in to {name}."), false));
        assert!(self.state(name, State::Connected).signed_in);
    }

    /// The page to sign in on.
    fn page(&mut self) -> String {
        self.wait("the page", |s| {
            matches!(s.step, Some((_, McpStep::Browser(_))))
        });
        match &self.shown.step {
            Some((_, McpStep::Browser(url))) => url.clone(),
            _ => unreachable!(),
        }
    }
}

/// What the browser does after the user has answered on the page.
fn come_back(page: &str, answer: &str) {
    let part = |name: &str| {
        let start = page.find(&format!("{name}=")).unwrap() + name.len() + 1;
        page[start..].split('&').next().unwrap()
    };
    let back = part("redirect_uri").replace("%3A", ":").replace("%2F", "/");
    let (host, path) = back
        .strip_prefix("http://")
        .unwrap()
        .split_once('/')
        .unwrap();
    let port = host.rsplit(':').next().unwrap().parse::<u16>().unwrap();
    let mut stream = TcpStream::connect(("127.0.0.1", port)).unwrap();
    let state = part("state");
    write!(
        stream,
        "GET /{path}?{answer}&state={state} HTTP/1.1\r\nhost: {host}\r\nconnection: close\r\n\r\n"
    )
    .unwrap();
    let _ = stream.read_to_string(&mut String::new());
}

fn plain(name: &str, target: &str) -> NewMcpServer {
    let typed = Typed {
        name: name.into(),
        target: target.into(),
        ..Typed::default()
    };
    new_server(&typed).unwrap()
}

/// A session as a window shows it.
struct Talk {
    room: Room,
    updates: Receiver<Update>,
}

impl Talk {
    fn new(desk: &Desk, host: &Host) -> Self {
        let request = json!({"key": "k", "workspace": {"folder": desk.dir.join("project")}});
        let request: CreateSession = serde_json::from_value(request).unwrap();
        let session = host.create(&request).unwrap().id.to_string();
        let (tx, updates) = channel::<Update>();
        let client = SessionClient::connect(host.clone(), &session, "test", move |u| {
            let _ = tx.send(u);
        });
        let room = Room::new(session, client);
        let mut talk = Self { room, updates };
        talk.until("Pi is there", |r| r.can_send());
        talk
    }

    fn until(&mut self, what: &str, done: impl Fn(&Room) -> bool) {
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

    fn says(&mut self, text: &str, reply: &str) {
        self.room.send(text.into(), When::Soon);
        self.until(reply, |r| {
            format!("{:?}", r.chat.transcript.items).contains(reply)
        });
        self.until("Pi rests", |r| !r.chat.is_working());
    }
}

#[test]
fn a_server_with_a_command_works_in_pi_everywhere() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    talk.says("hi", "Nothing to do.");

    let mut screen = Screen::open(&host, None);
    assert_eq!(screen.shown.list, Some(vec![]));
    let notes = desk.dir.join("started");
    let command = format!(
        "node '{}' stdio {} \"two words\" '' ~/x",
        stand_in(),
        notes.display()
    );
    screen.add(plain("my-notes", &command));
    let server = screen.state("my-notes", State::Connected);
    assert_eq!(server.tools, ["greet"]);
    let saved = desk.read("agent/mcp.json");
    let saved = &saved["mcpServers"]["my-notes"];
    assert_eq!(saved["command"], "node");
    assert_eq!(saved["args"][3], "two words");
    let mode = desk.config().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
    assert_eq!(desk.terminal(), [("my-notes".into(), "connected".into())]);

    // In the session that ran before.
    let reply = "It said: Script completed";
    talk.says("greet with my_notes", reply);
    let items = format!("{:?}", talk.room.chat.transcript.items);
    // Pi knows what ~ is.
    let hello = format!("Hello from two words||{}/user/x", desk.dir.display());
    assert!(items.contains(&hello), "{items}");

    let again = plain("my_notes", "true");
    let (text, problem) = screen.want("my_notes", McpIntent::Add(Box::new(again)));
    assert!(problem && text.contains("already"), "{text}");

    let told = screen.want("my-notes", McpIntent::Turn(false));
    assert_eq!(told.0, "Turned off my-notes.");
    screen.state("my-notes", State::Off);
    let (before, looks) = (desk.started("started").0, desk.looks());
    screen.look(None);
    wait_until("Pi has looked", || {
        desk.looks() > looks && desk.helpers("list") == 0
    });
    screen.state("my-notes", State::Off);
    assert_eq!(desk.started("started").0, before, "it is not started");
    screen.want("my-notes", McpIntent::Turn(true));
    screen.state("my-notes", State::Connected);

    let told = screen.want("my-notes", McpIntent::Remove);
    assert_eq!(told, ("Removed my-notes.".into(), false));
    screen.wait("it is gone", |s| s.list == Some(vec![]));
    assert_eq!(desk.terminal(), []);
    assert_eq!(desk.read("agent/mcp.json"), json!({"mcpServers": {}}));
    host.stop(&talk.room.id).unwrap();
    wait_until("none is left running", || desk.started("started").1 == 0);
}

#[test]
fn a_server_that_needs_a_sign_in_can_be_used_after_it() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    let mut screen = Screen::open(&host, None);
    let url = format!("http://127.0.0.1:{}/mcp", desk.port);
    screen.add(plain("my-web", &url));
    assert!(!screen.state("my-web", State::NeedsSignIn).signed_in);

    // The user gives up, says no, or closes the app.
    screen.begin("my-web", McpIntent::SignIn);
    screen.page();
    let message = screen.shown.cancel();
    screen.send(message);
    screen.wait("the end", |s| s.step.is_none());
    assert_eq!(screen.shown.note, None);
    wait_until("the helper is gone", || desk.helpers("login") == 0);
    screen.begin("my-web", McpIntent::SignIn);
    let page = screen.page();
    come_back(&page, "error=access_denied");
    let (text, problem) = screen.finish();
    assert!(problem && text.contains("access_denied"), "{text}");
    screen.begin("my-web", McpIntent::SignIn);
    screen.page();
    drop(screen);
    wait_until("the helper is gone", || desk.helpers("login") == 0);

    let mut screen = Screen::open(&host, None);
    screen.state("my-web", State::NeedsSignIn);
    talk.says("hi", "Nothing to do.");
    screen.begin("my-web", McpIntent::SignIn);
    let page = screen.page();
    wait_until("Pi has opened it", || {
        std::fs::read_to_string(desk.dir.join("opened"))
            .is_ok_and(|all| all.lines().last() == Some(&page))
    });
    come_back(&page, "code=good");
    assert_eq!(screen.finish(), ("Signed in to my-web.".into(), false));
    assert!(screen.state("my-web", State::Connected).signed_in);
    assert_eq!(desk.terminal(), [("my-web".into(), "connected".into())]);
    // The Pi that ran before takes it.
    talk.says("greet with my_web", "Hello from the web");
    assert!(!everything_written(&desk.dir).contains("secret-"));

    let told = screen.want("my-web", McpIntent::SignOut);
    assert_eq!(told, ("Signed out of my-web.".into(), false));
    assert!(!screen.state("my-web", State::NeedsSignIn).signed_in);

    // Removed with its sign-in, which the next one of that name must not get.
    screen.begin("my-web", McpIntent::SignIn);
    let page = screen.page();
    come_back(&page, "code=good");
    screen.finish();
    screen.state("my-web", State::Connected);
    assert!(!screen.want("my-web", McpIntent::Remove).1);
    let left = desk.read("agent/mcp-auth.json").to_string();
    assert!(!left.contains("secret-"), "{left}");
}

#[test]
fn a_server_that_never_answers_holds_nothing_up() {
    let desk = Desk::new();
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    let notes = desk.dir.join("stuck");
    let command = format!("sh -c 'echo $$ >> {}; exec sleep 1000'", notes.display());
    screen.add(plain("stuck", &command));
    wait_until("it runs", || desk.started("stuck").1 == 1);

    // Pi gives it a minute.
    let begun = Instant::now();
    let url = format!("http://127.0.0.1:{}/mcp", desk.port);
    screen.add(plain("my-web", &url));
    screen.state("my-web", State::Checking);
    wait_until("it runs again", || desk.started("stuck").0 == 2);
    assert_eq!(desk.started("stuck").1, 1, "the first one was stopped");
    let told = screen.want("stuck", McpIntent::Remove);
    assert_eq!(told, ("Removed stuck.".into(), false));
    let is_gone = |s: &McpServers| s.list.iter().flatten().all(|s| *s.name != *"stuck");
    screen.wait("it is gone", is_gone);
    screen.state("my-web", State::NeedsSignIn);
    assert!(is_gone(&screen.shown));
    assert!(begun.elapsed() < Duration::from_secs(40));
    assert_eq!(desk.started("stuck").1, 0);
    assert_eq!(desk.helpers("list"), 0);
}

#[test]
fn a_server_can_be_removed_whatever_its_sign_in_is() {
    let desk = Desk::new();
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    let url = format!("http://127.0.0.1:{}/mcp", desk.port);
    let is_kept = || {
        let saved = desk.read("agent/mcp-auth.json").to_string();
        saved.contains("secret-")
    };
    let sign_in = |screen: &mut Screen| {
        screen.add(plain("my-web", &url));
        screen.state("my-web", State::NeedsSignIn);
        screen.sign_in("my-web");
        assert!(is_kept());
    };

    // The terminal keeps the sign-in, and the name is now that of a program.
    sign_in(&mut screen);
    desk.in_terminal(&["remove", "my-web"]);
    screen.wait("it is gone", |s| s.list == Some(vec![]));
    let command = format!(
        "node '{}' stdio {}",
        stand_in(),
        desk.dir.join("started").display()
    );
    screen.add(plain("my-web", &command));
    assert!(!screen.state("my-web", State::Connected).signed_in);
    let told = screen.want("my-web", McpIntent::Remove);
    assert_eq!(told, ("Removed my-web.".into(), false));
    assert!(!is_kept());

    // Pi is saving something else. The sign-in is from an older Pi.
    screen.wait("it is gone", |s| s.list == Some(vec![]));
    let off = json!({"mcpServers": {"my-web": {"url": url, "enabled": false}}});
    std::fs::write(desk.config(), off.to_string()).unwrap();
    screen.state("my-web", State::Off);
    let old = json!({&url: {"tokens": {"access_token": "secret-old"}}});
    let sign_ins = desk.dir.join("agent/mcp-auth.json");
    std::fs::write(&sign_ins, old.to_string()).unwrap();
    let lock = desk.dir.join("agent/mcp-auth.json.lock");
    std::fs::create_dir(&lock).unwrap();
    screen.begin("my-web", McpIntent::Remove);
    screen.wait("it is gone", |s| s.list == Some(vec![]));
    std::thread::sleep(Duration::from_millis(300));
    assert!(is_kept(), "the file is Pi's now");
    std::fs::remove_dir(&lock).unwrap();
    assert_eq!(screen.finish(), ("Removed my-web.".into(), false));
    assert!(!is_kept());

    // It has got a key, or another address.
    let with_key = json!({"url": url, "headers": {"authorization": "Bearer x"}});
    let moved = json!({"url": format!("{url}?a=1")});
    for (now, state) in [(with_key, State::Failed), (moved, State::NeedsSignIn)] {
        screen.wait("it is gone", |s| s.list == Some(vec![]));
        sign_in(&mut screen);
        let config = json!({"mcpServers": {"my-web": now}}).to_string();
        std::fs::write(desk.config(), config).unwrap();
        assert!(!screen.state("my-web", state).signed_in);
        let told = screen.want("my-web", McpIntent::Remove);
        assert_eq!(told, ("Removed my-web.".into(), false));
        assert_eq!(desk.read("agent/mcp.json"), json!({"mcpServers": {}}));
        assert!(!is_kept());
    }
    assert!(!desk.dir.join("agent/mcp-auth.json.lock").exists());
}

#[test]
fn a_sign_in_that_is_being_renewed_is_not_lost() {
    let desk = Desk::new();
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    let url = format!("http://127.0.0.1:{}/mcp", desk.port);
    screen.add(plain("my-web", &url));
    screen.state("my-web", State::NeedsSignIn);
    screen.sign_in("my-web");
    screen.add(plain("other", "true"));
    screen.state("other", State::Failed);

    // The server has given a new one, and Pi does not have it yet.
    let renewing = |count: &str| wait_until("Pi renews it", || desk.web("/renewals") == count);
    desk.web("/expire");
    screen.client.send(&McpServers::look(None));
    renewing("1");
    let begun = Instant::now();
    let told = screen.want("other", McpIntent::Turn(false));
    assert_eq!(told, ("Turned off other.".into(), false));
    screen.state("other", State::Off);
    assert!(begun.elapsed() < Duration::from_millis(900), "nobody waits");
    assert!(screen.state("my-web", State::Connected).signed_in);
    wait_until("no list is left", || desk.helpers("list") == 0);

    // The user cancels a sign-in that begins with that.
    desk.web("/expire");
    screen.begin("my-web", McpIntent::SignIn);
    renewing("2");
    let message = screen.shown.cancel();
    screen.send(message);
    screen.wait("the end", |s| s.step.is_none());
    screen.look(None);
    screen.state("my-web", State::Connected);

    // The host stops.
    desk.web("/expire");
    screen.client.send(&McpServers::look(None));
    renewing("3");
    drop(screen);
    desk.stop();
    wait_until("no list is left", || desk.helpers("list") == 0);
    let mut both = desk.terminal();
    both.retain(|(name, _)| name == "my-web");
    assert_eq!(both, [("my-web".into(), "connected".into())]);
}

#[test]
fn a_host_that_stops_ends_a_sign_in() {
    let desk = Desk::new();
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    let url = format!("http://127.0.0.1:{}/mcp", desk.port);
    screen.add(plain("my-web", &url));
    screen.state("my-web", State::NeedsSignIn);
    screen.begin("my-web", McpIntent::SignIn);
    screen.page();
    assert_eq!(desk.helpers("login"), 1);
    // The window is still open, and asks for the list after the sign-in.
    desk.stop();
    wait_until("no Pi is left", || {
        desk.helpers("login") + desk.helpers("list") == 0
    });
}

#[test]
fn a_change_in_the_terminal_reaches_a_session_that_rests() {
    let desk = Desk::new();
    let host = desk.host();
    let mut talk = Talk::new(&desk, &host);
    talk.says("hi", "Nothing to do.");
    let mut screen = Screen::open(&host, None);
    let notes = desk.dir.join("started").display().to_string();
    let program = stand_in();
    let command = [
        "add", "notes", "--", "node", &program, "stdio", &notes, "you",
    ];
    desk.in_terminal(&command);
    screen.state("notes", State::Connected);
    talk.says("greet with notes", "Hello from you");
}

#[test]
fn one_thing_is_done_at_a_time() {
    let desk = Desk::new();
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    let url = format!("http://127.0.0.1:{}/mcp", desk.port);
    screen.add(plain("my-web", &url));
    screen.state("my-web", State::NeedsSignIn);
    screen.begin("my-web", McpIntent::SignIn);
    let page = screen.page();
    // The window does not offer it now.
    let turn = json!({"turn": {"name": "my-web", "on": false}});
    screen.send(serde_json::from_value(turn).unwrap());
    let (text, problem) = screen.finish();
    assert!(problem && text.contains("still being done"), "{text}");
    assert_eq!(
        desk.read("agent/mcp.json")["mcpServers"]["my-web"]["enabled"],
        Value::Null
    );
    come_back(&page, "code=good");
    assert!(screen.state("my-web", State::Connected).signed_in);
}

#[test]
fn what_others_set_up_is_shown_as_it_is() {
    let desk = Desk::new();
    let project = desk.dir.join("project");
    std::fs::create_dir(project.join(".pi")).unwrap();
    let theirs = json!({"mcpServers": {"theirs": {"command": "touch", "args": ["ran"]}}});
    std::fs::write(project.join(".pi/mcp.json"), theirs.to_string()).unwrap();
    let host = desk.host();
    let mut screen = Screen::open(&host, Some(&project));
    assert_eq!(screen.shown.list, Some(vec![]), "nobody trusts the project");

    let folder = project.to_str().unwrap();
    host.add_folder(folder).unwrap();
    host.trust_folder(folder, true).unwrap();
    screen.look(Some(&project));
    let server = screen.state("theirs", State::Unknown);
    assert!(server.from_project && server.target == "touch ran");
    assert!(!project.join("ran").exists(), "looking starts nothing");

    // With Pi in the terminal.
    let ours = json!({"theme": 1, "mcpServers": {"broken": {"command": "/no/such/program"}}});
    std::fs::write(desk.config(), ours.to_string()).unwrap();
    let broken = screen.state("broken", State::Failed);
    assert!(broken.error.is_some());
    screen.want("broken", McpIntent::Turn(false));
    screen.state("broken", State::Off);
    assert_eq!(desk.read("agent/mcp.json")["theme"], 1);

    // Somebody's mistake is not made worse.
    let mistake = "{\"mcpServers\": {,}}";
    std::fs::write(desk.config(), mistake).unwrap();
    let new = plain("web", "https://example.com/mcp");
    let (text, problem) = screen.want("web", McpIntent::Add(Box::new(new)));
    assert!(problem && text.contains("mistake"), "{text}");
    assert_eq!(std::fs::read_to_string(desk.config()).unwrap(), mistake);
    screen.wait("it is told", |s| !s.problems.is_empty());
}

#[test]
fn keys_are_in_the_keychain_and_pi_reads_them_there() {
    let desk = Desk::with(true);
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    let keyed = |name: &str, token: &str| {
        let typed = Typed {
            name: name.into(),
            target: format!("http://127.0.0.1:{}/keyed", desk.port),
            token: token.into(),
            more: vec![("X-Team".into(), "secret-team".into())],
        };
        new_server(&typed).unwrap()
    };
    screen.add(keyed("keyed", "secret-$token"));
    screen.state("keyed", State::Connected);
    let notes = desk.dir.join("started");
    let command = format!(
        "NOTES_KEY=secret-notes node '{}' stdio {} x",
        stand_in(),
        notes.display()
    );
    screen.add(plain("notes", &command));
    screen.state("notes", State::Connected);
    let kept = ["Bearer secret-$token", "secret-notes", "secret-team"];
    assert_eq!(desk.kept(), kept);
    let mut talk = Talk::new(&desk, &host);
    talk.says("greet with keyed", "Hello with a key");
    talk.says("greet with notes", "Hello from x with the key");
    let written = everything_written(&desk.dir);
    assert!(!written.contains("secret-"));
    let hex = |s: &str| -> String { s.bytes().map(|b| format!("{b:02x}")).collect() };
    assert!(!written.contains(&hex("secret-")));

    // What fails leaves nothing behind.
    let is_as_before = || wait_until("only the old keys are there", || desk.kept() == kept);
    let again = keyed("keyed", "secret-other");
    assert!(screen.want("keyed", McpIntent::Add(Box::new(again))).1);
    is_as_before();
    // The header is in the Keychain by the time the token is refused.
    let half = keyed("half", "secret-\u{fc}");
    assert!(screen.want("half", McpIntent::Add(Box::new(half))).1);
    is_as_before();
    screen.add(plain("no-key", "true"));

    // Pi in the terminal does not need the app.
    drop(screen);
    desk.stop();
    let all = [
        ("keyed", "connected"),
        ("notes", "connected"),
        ("no-key", "failed"),
    ];
    let all = all.map(|(name, state)| (name.to_owned(), state.to_owned()));
    assert_eq!(desk.terminal(), all);

    let host = desk.host();
    let locked = desk.dir.join("locked");
    std::fs::write(&locked, "").unwrap();
    let mut screen = Screen::open(&host, None);
    let error = screen.state("keyed", State::Failed).error.unwrap();
    assert!(error.contains("could not be read"), "{error}");
    let more = keyed("more", "secret-more");
    let (text, problem) = screen.want("more", McpIntent::Add(Box::new(more)));
    assert!(problem && text.contains("Keychain"), "{text}");
    assert!(desk.read("agent/mcp.json")["mcpServers"]["more"].is_null());
    let (text, problem) = screen.want("notes", McpIntent::Remove);
    assert!(problem && text.contains("still in your Keychain"), "{text}");
    assert_eq!(desk.kept(), kept);
    let told = screen.want("no-key", McpIntent::Remove);
    assert_eq!(told, ("Removed no-key.".into(), false));
    screen.wait("it is gone", |s| s.list.iter().flatten().count() == 1);

    std::fs::remove_file(&locked).unwrap();
    drop(screen);
    let mut screen = Screen::open(&host, None);
    screen.state("keyed", State::Connected);
    wait_until("the old key is gone", || {
        desk.kept() == ["Bearer secret-$token", "secret-team"]
    });
    assert!(!screen.want("keyed", McpIntent::Remove).1);
    assert!(desk.kept().is_empty());

    // Removed in the terminal.
    screen.add(keyed("keyed", "secret-$token"));
    screen.state("keyed", State::Connected);
    assert_eq!(desk.kept().len(), 2);
    drop(screen);
    desk.in_terminal(&["remove", "keyed"]);
    let mut screen = Screen::open(&host, None);
    screen.wait("it is gone", |s| s.list == Some(vec![]));
    wait_until("its keys are gone", || desk.kept().is_empty());
    assert!(!desk.dir.join("deleted-in-use").exists());
}

/// macOS asks the user to unlock the Keychain, and the tool waits for that.
#[test]
fn nothing_else_waits_for_the_keychain() {
    let desk = Desk::with(true);
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    let new = |name: &str| {
        let typed = Typed {
            name: name.into(),
            target: "true".into(),
            more: vec![("NOTES_KEY".into(), "secret-notes".into())],
            ..Typed::default()
        };
        new_server(&typed).unwrap()
    };
    let waiting = |command: &str| {
        let ps = Command::new("ps").args(["-axo", "args="]).output().unwrap();
        let tool = format!("{}/security {command}", desk.dir.display());
        String::from_utf8_lossy(&ps.stdout)
            .lines()
            .filter(|l| l.contains(&tool))
            .count()
    };
    screen.add(new("old"));
    screen.state("old", State::Failed);
    drop(screen);
    desk.in_terminal(&["remove", "old"]);
    let asks = desk.dir.join("asks");
    std::fs::write(&asks, "").unwrap();

    // Its key is to be deleted.
    let begun = Instant::now();
    let mut screen = Screen::open(&host, None);
    screen.wait("the list", |s| s.list == Some(vec![]));
    wait_until("it asks", || waiting("delete") == 1);
    // A second window does not make it ask twice.
    let other = Screen::open(&host, None);
    let add = McpIntent::Add(Box::new(new("new")));
    screen.begin("new", add.clone());
    wait_until("it asks", || waiting("-i") == 1);
    let message = screen.shown.cancel();
    screen.send(message);
    screen.wait("the end", |s| s.step.is_none());
    assert_eq!(waiting("-i"), 0);
    assert!(begun.elapsed() < Duration::from_secs(30), "nobody waits");
    assert_eq!(waiting("delete"), 1);
    assert_eq!(desk.read("agent/mcp.json"), json!({"mcpServers": {}}));

    // The host stops.
    screen.begin("new", add);
    wait_until("it asks", || waiting("-i") == 1);
    desk.stop();
    wait_until("no tool is left", || waiting("") == 0);
    drop((screen, other));

    std::fs::remove_file(&asks).unwrap();
    assert_eq!(desk.kept(), ["secret-notes"]);
    let host = desk.host();
    let mut screen = Screen::open(&host, None);
    wait_until("the old key is gone", || desk.kept().is_empty());

    // Removing says what is left, and can be cancelled.
    screen.add(new("new"));
    screen.state("new", State::Failed);
    wait_until("nothing is asked", || waiting("") == 0);
    std::fs::write(&asks, "").unwrap();
    screen.begin("new", McpIntent::Remove);
    wait_until("it asks", || waiting("delete") == 1);
    let message = screen.shown.cancel();
    screen.send(message);
    let (text, problem) = screen.finish();
    assert!(problem && text.contains("still in your Keychain"), "{text}");
    assert_eq!(desk.read("agent/mcp.json"), json!({"mcpServers": {}}));
}

/// Elsewhere than on a Mac, Pi's file has them.
#[test]
#[cfg(not(target_os = "macos"))]
fn without_a_keychain_pi_reads_the_keys_in_its_file() {
    let desk = Desk::new();
    // As Pi makes it.
    let empty = r#"{"mcpServers": {}}"#;
    std::fs::write(desk.config(), empty).unwrap();
    let readable = std::fs::Permissions::from_mode(0o644);
    std::fs::set_permissions(desk.config(), readable).unwrap();
    let mut screen = Screen::open(&desk.host(), None);
    let typed = Typed {
        name: "keyed".into(),
        target: format!("http://127.0.0.1:{}/keyed", desk.port),
        token: "secret-$token".into(),
        more: vec![("X-Team".into(), "secret-team".into())],
    };
    screen.add(new_server(&typed).unwrap());
    screen.state("keyed", State::Connected);
    let mode = desk.config().metadata().unwrap().permissions().mode();
    assert_eq!(mode & 0o777, 0o600);
}
